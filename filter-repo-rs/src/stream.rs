//! Transform a fast-export stream using prepared rules and borrowed I/O.
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{self, Write};

use crate::commit::{AuthorRewriter, MailmapRewriter};
use crate::message::blob_regex::RegexReplacer as BlobRegexReplacer;
use crate::message::msg_regex::RegexReplacer as MsgRegexReplacer;
use crate::message::{MessageReplacer, ShortHashMapper};
use crate::plan::{
    DatePolicy, PathCompatStats, PathPolicy, Preview, RefChanges, RewritePlan, RewriteResult,
    RewriteStatistics, StreamSummary,
};
use crate::ports::{BlobSizes, RewriteStreams, StreamDumps, StripIds};
use crate::stream_io::{StreamInput, StreamOutput};

const REPORT_SAMPLE_LIMIT: usize = 20;

pub(crate) fn rewrite_timestamp_line<'a>(line: &'a [u8], date: DatePolicy) -> Cow<'a, [u8]> {
    if matches!(date, DatePolicy::Preserve) {
        return Cow::Borrowed(line);
    }

    let line_str = match std::str::from_utf8(line) {
        Ok(s) => s,
        Err(_) => return Cow::Borrowed(line),
    };

    let prefix = if line_str.starts_with("author ") {
        "author "
    } else if line_str.starts_with("committer ") {
        "committer "
    } else {
        return Cow::Borrowed(line);
    };

    let rest = &line_str[prefix.len()..];

    let email_end = match rest.rfind('>') {
        Some(pos) => pos,
        None => return Cow::Borrowed(line),
    };

    let after_email = &rest[email_end + 1..].trim_start();

    let mut parts = after_email.split_whitespace();
    let timestamp_str = match parts.next() {
        Some(t) => t,
        None => return Cow::Borrowed(line),
    };
    let timezone = match parts.next() {
        Some(tz) => tz,
        None => return Cow::Borrowed(line),
    };

    let timestamp: i64 = match timestamp_str.parse() {
        Ok(t) => t,
        Err(_) => return Cow::Borrowed(line),
    };

    let new_timestamp = match date {
        DatePolicy::Set(ts) => ts,
        DatePolicy::Shift(offset) => timestamp.saturating_add(offset),
        DatePolicy::Preserve => timestamp,
    };

    let identity_part = &rest[..email_end + 1];
    Cow::Owned(
        format!(
            "{}{} {} {}\n",
            prefix, identity_part, new_timestamp, timezone
        )
        .into_bytes(),
    )
}

pub(crate) fn rewrite_commit_identity_line<'a>(
    line: &'a [u8],
    date: DatePolicy,
    author_rewriter: Option<&AuthorRewriter>,
    committer_rewriter: Option<&AuthorRewriter>,
    email_rewriter: Option<&AuthorRewriter>,
    mailmap_rewriter: Option<&MailmapRewriter>,
) -> Cow<'a, [u8]> {
    let is_author_line = line.starts_with(b"author ");
    let is_committer_line = line.starts_with(b"committer ");
    if !is_author_line && !is_committer_line {
        return Cow::Borrowed(line);
    }

    if author_rewriter.is_none()
        && committer_rewriter.is_none()
        && email_rewriter.is_none()
        && mailmap_rewriter.is_none()
    {
        return rewrite_timestamp_line(line, date);
    }

    let mut rewritten = line.to_vec();
    if let Some(mailmap) = mailmap_rewriter {
        rewritten = crate::commit::rewrite_mailmap_line(&rewritten, Some(mailmap));
    } else {
        if let Some(email_rw) = email_rewriter {
            rewritten = crate::commit::rewrite_email_line(&rewritten, Some(email_rw));
        }
        if is_author_line {
            if let Some(author_rw) = author_rewriter {
                rewritten = crate::commit::rewrite_author_line(&rewritten, Some(author_rw));
            }
        }
        if is_committer_line {
            if let Some(committer_rw) = committer_rewriter {
                rewritten = crate::commit::rewrite_author_line(&rewritten, Some(committer_rw));
            }
        }
    }

    Cow::Owned(rewrite_timestamp_line(&rewritten, date).into_owned())
}

/// Add a path sample to the collection if under limit and not already present.
fn add_sample(samples: &mut Vec<Vec<u8>>, path: &[u8]) {
    if samples.len() < REPORT_SAMPLE_LIMIT && !samples.iter().any(|p| p == path) {
        samples.push(path.to_vec());
    }
}

/// Rules loaded once by the caller, including the previous commit map if present.
#[derive(Default)]
pub(crate) struct Rewriters {
    pub replacer: Option<MessageReplacer>,
    pub msg_regex_replacer: Option<MsgRegexReplacer>,
    pub short_hash_mapper: Option<ShortHashMapper>,
    pub content_replacer: Option<MessageReplacer>,
    pub content_regex_replacer: Option<BlobRegexReplacer>,
    pub author_rewriter: Option<AuthorRewriter>,
    pub committer_rewriter: Option<AuthorRewriter>,
    pub email_rewriter: Option<AuthorRewriter>,
    pub mailmap_rewriter: Option<MailmapRewriter>,
}

pub(crate) struct StreamOutcome {
    pub result: RewriteResult,
    pub changes: RefChanges,
    pub import_broken: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResetStateKind {
    Tag,
    Branch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParseState {
    Idle,
    InBlob {
        mark: Option<u32>,
        header_lines: Vec<Vec<u8>>,
    },
    InCommit {
        mark: Option<u32>,
        header_buf: Vec<u8>,
        has_file_changes: bool,
        commit_ref: Vec<u8>,
    },
    SkippingTagBlock,
    InReset {
        ref_name: Vec<u8>,
        kind: ResetStateKind,
    },
}

impl ParseState {
    fn enter_blob(line: &[u8]) -> Self {
        Self::InBlob {
            mark: None,
            header_lines: vec![line.to_vec()],
        }
    }

    fn record_blob_mark(self, line: &[u8]) -> Option<Self> {
        let Self::InBlob {
            mut mark,
            mut header_lines,
        } = self
        else {
            return None;
        };

        if !line.starts_with(b"mark :") {
            return None;
        }

        let mut num: u32 = 0;
        let mut seen = false;
        for &b in line[b"mark :".len()..].iter() {
            if b.is_ascii_digit() {
                seen = true;
                num = num.saturating_mul(10).saturating_add((b - b'0') as u32);
            } else {
                break;
            }
        }
        if seen {
            mark = Some(num);
        }
        header_lines.push(line.to_vec());
        Some(Self::InBlob { mark, header_lines })
    }

    fn enter_commit(line: &[u8]) -> Self {
        let mut commit_ref = line[b"commit ".len()..].to_vec();
        if commit_ref.last() == Some(&b'\n') {
            commit_ref.pop();
        }
        Self::InCommit {
            mark: None,
            header_buf: line.to_vec(),
            has_file_changes: false,
            commit_ref,
        }
    }

    fn should_end_commit_before(&self, line: &[u8]) -> bool {
        matches!(self, Self::InCommit { .. })
            && (line.starts_with(b"commit ")
                || line.starts_with(b"tag ")
                || line.starts_with(b"reset ")
                || line.starts_with(b"blob")
                || line == b"done\n")
    }

    fn consumes_tag_data_header(&self, line: &[u8]) -> bool {
        matches!(self, Self::SkippingTagBlock) && line.starts_with(b"data ")
    }

    /// Classify the next line while persistently parked in `InReset`.
    ///
    /// The fast-export stream may place arbitrary content after a `reset` header
    /// (either a matching `from <target>` line or the start of the next object).
    /// This method consumes `self` so callers must handle both outcomes explicitly
    /// and cannot accidentally keep stale reset state.
    fn dispatch_reset_line(self, line: &[u8]) -> ResetDispatch {
        let Self::InReset { ref_name, kind } = self else {
            return ResetDispatch::Replay;
        };

        if line.starts_with(b"from ") {
            let mut target = line[b"from ".len()..].to_vec();
            if target.last() == Some(&b'\n') {
                target.pop();
            }
            ResetDispatch::Captured {
                ref_name,
                kind,
                target,
            }
        } else {
            ResetDispatch::Replay
        }
    }
}

#[derive(Debug)]
enum ResetDispatch {
    Captured {
        ref_name: Vec<u8>,
        kind: ResetStateKind,
        target: Vec<u8>,
    },
    Replay,
}

fn path_compat_sample_label(event: &crate::pathutil::PathCompatEvent) -> String {
    let original = crate::pathutil::format_path_bytes_for_report(&event.original);
    if let Some(ref rewritten) = event.rewritten {
        format!(
            "{} -> {} ({})",
            original,
            crate::pathutil::format_path_bytes_for_report(rewritten),
            event.reason
        )
    } else {
        format!("{} ({})", original, event.reason)
    }
}

fn record_path_compat_event(stats: &mut PathCompatStats, event: crate::pathutil::PathCompatEvent) {
    match event.action {
        crate::pathutil::PathCompatAction::Sanitized => {
            stats.sanitized += 1;
            if stats.sanitized_samples.len() < REPORT_SAMPLE_LIMIT {
                stats
                    .sanitized_samples
                    .push(path_compat_sample_label(&event));
            }
        }
        crate::pathutil::PathCompatAction::Skipped => {
            stats.skipped += 1;
            if stats.skipped_samples.len() < REPORT_SAMPLE_LIMIT {
                stats.skipped_samples.push(path_compat_sample_label(&event));
            }
        }
    }
}
impl Preview {
    fn observe_ref(&mut self, line: &[u8]) {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        if let Some(name) = line
            .strip_prefix(b"commit ")
            .or_else(|| line.strip_prefix(b"reset "))
        {
            self.refs.insert(String::from_utf8_lossy(name).into_owned());
        } else if let Some(name) = line.strip_prefix(b"tag ") {
            self.refs
                .insert(format!("refs/tags/{}", String::from_utf8_lossy(name)));
        }
    }

    fn observe_change(&mut self, line: &[u8], policy: &PathPolicy) {
        if let Some(selected) = crate::filechange::selected_change(line, policy) {
            self.total += 1;
            self.selected += usize::from(selected);
        }
    }
}

fn process_blob_content(
    payload: Vec<u8>,
    content_replacer: &Option<MessageReplacer>,
    content_regex_replacer: &Option<BlobRegexReplacer>,
) -> (Vec<u8>, bool) {
    if content_replacer.is_none() && content_regex_replacer.is_none() {
        return (payload, false);
    }

    let mut data = payload;
    let mut changed = false;
    if let Some(r) = content_replacer {
        let (tmp, did_change) = r.apply_with_change(data);
        changed = did_change;
        data = tmp;
    }
    if let Some(rr) = content_regex_replacer {
        let (tmp, did_change) = rr.apply_regex_with_change(data);
        changed = changed || did_change;
        data = tmp;
    }
    (data, changed)
}

/// Tracks which marks/shas were filtered and why (size vs sha-strip).
struct FilterTracker {
    oversize_marks: HashSet<u32>,
    oversize_shas: HashSet<Vec<u8>>,
    suppressed_marks_by_size: HashSet<u32>,
    suppressed_marks_by_sha: HashSet<u32>,
    suppressed_shas_by_size: HashSet<Vec<u8>>,
    suppressed_shas_by_sha: HashSet<Vec<u8>>,
    modified_marks: HashSet<u32>,
    emitted_marks: HashSet<u32>,
}

impl FilterTracker {
    fn new() -> Self {
        Self {
            oversize_marks: HashSet::new(),
            oversize_shas: HashSet::new(),
            suppressed_marks_by_size: HashSet::new(),
            suppressed_marks_by_sha: HashSet::new(),
            suppressed_shas_by_size: HashSet::new(),
            suppressed_shas_by_sha: HashSet::new(),
            modified_marks: HashSet::new(),
            emitted_marks: HashSet::new(),
        }
    }
}

/// Accumulates sample paths for the final report.
struct ReportSamples {
    size: Vec<Vec<u8>>,
    sha: Vec<Vec<u8>>,
    modified: Vec<Vec<u8>>,
    inline_modified_paths: HashSet<Vec<u8>>,
}

impl ReportSamples {
    fn new() -> Self {
        Self {
            size: Vec::new(),
            sha: Vec::new(),
            modified: Vec::new(),
            inline_modified_paths: HashSet::new(),
        }
    }
}

struct PendingInlineDataCtx<'a> {
    max_blob_size: Option<usize>,
    paths: &'a PathPolicy,
    commit_buf: &'a mut Vec<u8>,
    commit_has_changes: &'a mut bool,
    pending_inline: &'a mut Option<(usize, Vec<u8>)>,
    samples: &'a mut ReportSamples,
    path_compat_stats: &'a mut PathCompatStats,
    content_replacer: &'a Option<MessageReplacer>,
    content_regex_replacer: &'a Option<BlobRegexReplacer>,
}

fn process_pending_inline_data_line(
    line: &[u8],
    input: &mut StreamInput<'_, '_>,
    ctx: &mut PendingInlineDataCtx<'_>,
) -> io::Result<bool> {
    if !line.starts_with(b"data ") {
        return Ok(false);
    }
    let Some((pos, path_bytes)) = ctx.pending_inline.take() else {
        return Ok(false);
    };

    let payload = input.read_data(line)?;
    if ctx.max_blob_size.is_some_and(|max| payload.len() > max) {
        ctx.commit_buf.truncate(pos);
        let decoded = crate::pathutil::decode_fast_export_path_bytes(&path_bytes);
        let (enc, path_event) =
            crate::pathutil::encode_path_for_fi_with_policy(&decoded, ctx.paths.path_compat_policy)
                .map_err(io::Error::other)?;
        if let Some(event) = path_event {
            record_path_compat_event(ctx.path_compat_stats, event);
        }
        if let Some(enc) = enc {
            ctx.commit_buf.extend_from_slice(b"D ");
            ctx.commit_buf.extend_from_slice(&enc);
            ctx.commit_buf.push(b'\n');
            *ctx.commit_has_changes = true;
        }
        add_sample(&mut ctx.samples.size, &path_bytes);
        return Ok(true);
    }

    let (payload, changed) =
        process_blob_content(payload, ctx.content_replacer, ctx.content_regex_replacer);
    writeln!(ctx.commit_buf, "data {}", payload.len())?;
    ctx.commit_buf.extend_from_slice(&payload);
    if changed {
        add_sample(&mut ctx.samples.modified, &path_bytes);
        ctx.samples.inline_modified_paths.insert(path_bytes);
    }
    *ctx.commit_has_changes = true;
    Ok(true)
}

fn parse_commit_m_line_id_and_path(line: &[u8]) -> (&[u8], &[u8]) {
    let mut i = 2;
    while i < line.len() && line[i] != b' ' {
        i += 1;
    }
    if i < line.len() {
        i += 1;
    }
    let id_start = i;
    while i < line.len() && line[i] != b' ' {
        i += 1;
    }
    let id_end = i;
    let path_start = if i < line.len() { i + 1 } else { line.len() };
    (&line[id_start..id_end], &line[path_start..])
}

struct CommitMPrecheckCtx<'a> {
    max_blob_size: Option<usize>,
    paths: &'a PathPolicy,
    commit_buf: &'a mut Vec<u8>,
    commit_has_changes: &'a mut bool,
    pending_inline: &'a mut Option<(usize, Vec<u8>)>,
    tracker: &'a mut FilterTracker,
    samples: &'a mut ReportSamples,
    path_compat_stats: &'a mut PathCompatStats,
    strip_sha_lookup: &'a dyn StripIds,
    blob_size_tracker: &'a mut dyn BlobSizes,
}

fn process_commit_m_line_precheck(
    line: &[u8],
    ctx: &mut CommitMPrecheckCtx<'_>,
) -> io::Result<bool> {
    let tracker = &mut *ctx.tracker;
    let samples = &mut *ctx.samples;

    let (id, path_bytes) = parse_commit_m_line_id_and_path(line);
    if id == b"inline" {
        let mut p = path_bytes.to_vec();
        if let Some(last) = p.last() {
            if *last == b'\n' {
                p.pop();
            }
        }
        *ctx.pending_inline = Some((ctx.commit_buf.len(), p));
    }

    let mut drop_path = false;
    let mut reason_size = false;
    let mut reason_sha = false;
    if id.first().copied() == Some(b':') {
        let mut num: u32 = 0;
        let mut seen = false;
        let mut j = 1;
        while j < id.len() {
            let b = id[j];
            if b.is_ascii_digit() {
                seen = true;
                num = num.saturating_mul(10).saturating_add((b - b'0') as u32);
            } else {
                break;
            }
            j += 1;
        }
        if seen && tracker.oversize_marks.contains(&num) {
            drop_path = true;
            add_sample(&mut samples.size, path_bytes);
            reason_size = tracker.suppressed_marks_by_size.contains(&num);
            reason_sha = tracker.suppressed_marks_by_sha.contains(&num);
        }
        if seen && tracker.modified_marks.contains(&num) {
            add_sample(&mut samples.modified, path_bytes);
        }
    } else if id.len() == 40 && id.iter().all(|b| b.is_ascii_hexdigit()) {
        let sha = id.to_vec();
        if ctx.strip_sha_lookup.contains_hex(&sha)? {
            drop_path = true;
            reason_sha = true;
            tracker.suppressed_shas_by_sha.insert(sha.clone());
        }
        if ctx.blob_size_tracker.is_oversize(&sha) {
            tracker.oversize_shas.insert(sha.clone());
            tracker.suppressed_shas_by_size.insert(sha);
            drop_path = true;
            reason_size = true;
            let path_buf = path_bytes.to_vec();
            if samples.size.len() < REPORT_SAMPLE_LIMIT
                && !samples.size.iter().any(|p| p == &path_buf)
            {
                samples.size.push(path_buf);
            }
        }
    }

    if !drop_path {
        return Ok(false);
    }

    let decoded = crate::pathutil::decode_fast_export_path_bytes(path_bytes);
    let (enc, path_event) =
        crate::pathutil::encode_path_for_fi_with_policy(&decoded, ctx.paths.path_compat_policy)
            .map_err(io::Error::other)?;
    if let Some(event) = path_event {
        record_path_compat_event(ctx.path_compat_stats, event);
    }
    if let Some(enc) = enc {
        ctx.commit_buf.extend_from_slice(b"D ");
        ctx.commit_buf.extend_from_slice(&enc);
        ctx.commit_buf.push(b'\n');
        *ctx.commit_has_changes = true;
    }
    let (mut r_size, mut r_sha) = (reason_size, reason_sha);
    if !r_size && !r_sha {
        if ctx.max_blob_size.is_some() {
            r_size = true;
        } else {
            r_sha = true;
        }
    }
    if r_size {
        add_sample(&mut samples.size, path_bytes);
    } else if r_sha {
        add_sample(&mut samples.sha, path_bytes);
    }
    Ok(true)
}

struct BlobPayloadCtx<'a> {
    max_blob_size: Option<usize>,
    output: &'a mut dyn Write,
    content_replacer: &'a Option<MessageReplacer>,
    content_regex_replacer: &'a Option<BlobRegexReplacer>,
    in_blob: &'a mut bool,
    blob_buf: &'a mut Vec<Vec<u8>>,
    last_blob_mark: &'a mut Option<u32>,
    last_blob_orig_sha: &'a mut Option<Vec<u8>>,
    tracker: &'a mut FilterTracker,
    strip_sha_lookup: &'a dyn StripIds,
}

fn process_blob_data_payload(payload: Vec<u8>, ctx: &mut BlobPayloadCtx<'_>) -> io::Result<()> {
    let tracker = &mut *ctx.tracker;

    let n = payload.len();
    let mut skip_blob = false;
    let mut reason_size = false;
    let mut reason_sha = false;
    if let Some(max) = ctx.max_blob_size {
        if n > max {
            if let Some(m) = *ctx.last_blob_mark {
                tracker.oversize_marks.insert(m);
                tracker.suppressed_marks_by_size.insert(m);
            }
            if let Some(ref s) = *ctx.last_blob_orig_sha {
                tracker.oversize_shas.insert(s.clone());
                tracker.suppressed_shas_by_size.insert(s.clone());
            }
            skip_blob = true;
            reason_size = true;
        }
    }
    if !skip_blob {
        if let Some(ref s) = *ctx.last_blob_orig_sha {
            if ctx.strip_sha_lookup.contains_hex(s)? {
                skip_blob = true;
                reason_sha = true;
            }
        }
    }
    if skip_blob {
        if let Some(m) = ctx.last_blob_mark.take() {
            tracker.oversize_marks.insert(m);
            if reason_size {
                tracker.suppressed_marks_by_size.insert(m);
            } else if reason_sha {
                tracker.suppressed_marks_by_sha.insert(m);
            }
        }
        if let Some(sha) = ctx.last_blob_orig_sha.take() {
            tracker.oversize_shas.insert(sha.clone());
            if reason_size {
                tracker.suppressed_shas_by_size.insert(sha);
            } else if reason_sha {
                tracker.suppressed_shas_by_sha.insert(sha);
            }
        }
        *ctx.in_blob = false;
        ctx.blob_buf.clear();
        *ctx.last_blob_mark = None;
        return Ok(());
    }

    for h in ctx.blob_buf.drain(..) {
        ctx.output.write_all(&h)?;
    }
    let (payload, changed) =
        process_blob_content(payload, ctx.content_replacer, ctx.content_regex_replacer);
    let header = format!("data {}\n", payload.len());
    ctx.output.write_all(header.as_bytes())?;
    ctx.output.write_all(&payload)?;
    if let Some(m) = *ctx.last_blob_mark {
        if changed {
            tracker.modified_marks.insert(m);
        }
        tracker.emitted_marks.insert(m);
    }
    *ctx.in_blob = false;
    *ctx.last_blob_mark = None;

    Ok(())
}

fn record_emitted_commit_mark(
    tracker: &mut FilterTracker,
    mapper: &mut Option<ShortHashMapper>,
    output: &mut StreamOutput<'_, '_>,
    commit_pairs: &[(Vec<u8>, Option<u32>)],
    commit_mark: Option<u32>,
) -> io::Result<()> {
    let Some(mark) = commit_mark else {
        return Ok(());
    };
    tracker.emitted_marks.insert(mark);
    if output.broken {
        return Ok(());
    }
    if let (Some(mapper), Some(import), Some((old, Some(last)))) =
        (mapper, &mut output.import, commit_pairs.last())
    {
        if *last == mark {
            if let Some(new_id) = import.resolve_mark(mark)? {
                mapper.update_mapping(old, &new_id);
            }
        }
    }
    Ok(())
}

pub(crate) fn process(
    plan: &RewritePlan,
    rewriters: Rewriters,
    streams: RewriteStreams<'_>,
    strip_sha_lookup: &dyn StripIds,
    blob_size_tracker: &mut dyn BlobSizes,
    dumps: Option<&mut StreamDumps>,
) -> io::Result<StreamOutcome> {
    let (original, filtered) = match dumps {
        Some(dumps) => (
            Some(&mut dumps.original as &mut dyn Write),
            Some(&mut dumps.filtered as &mut dyn Write),
        ),
        None => (None, None),
    };
    let mut input = StreamInput {
        reader: streams.export,
        original,
    };
    let mut output = StreamOutput {
        import: streams.import,
        filtered,
        broken: false,
    };
    let path_policy = &plan.path_policy;
    let mut preview = plan.output_policy.preview_json.then(Preview::default);
    let Rewriters {
        replacer,
        msg_regex_replacer,
        mut short_hash_mapper,
        content_replacer,
        content_regex_replacer,
        author_rewriter,
        committer_rewriter,
        email_rewriter,
        mailmap_rewriter,
    } = rewriters;

    let mut state = ParseState::Idle;
    let mut first_parent_mark: Option<u32> = None;
    let mut commit_original_oid: Option<Vec<u8>> = None;
    let mut parent_count: usize = 0;
    let mut commit_pairs: Vec<(Vec<u8>, Option<u32>)> = Vec::new();
    let mut parent_lines: Vec<crate::commit::ParentLine> = Vec::new();
    let mut alias_map: HashMap<u32, u32> = HashMap::new();
    let mut ref_renames: BTreeSet<(Vec<u8>, Vec<u8>)> = BTreeSet::new();
    // Track which refs we have updated (to avoid multiple updates of same ref via tag blocks)
    let mut updated_refs: BTreeSet<Vec<u8>> = BTreeSet::new();
    // Prefer annotated tags: track which tag refs were created by `tag <name>` blocks
    let mut annotated_tag_refs: BTreeSet<Vec<u8>> = BTreeSet::new();
    // Track updated branch refs (refs/heads/*) to help finalize HEAD
    let mut updated_branch_refs: BTreeSet<Vec<u8>> = BTreeSet::new();
    // Track branch reset targets to feed finalize phase (ref -> mark/oid spec)
    let mut branch_reset_targets: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    // Buffer lightweight tag resets (ref, from-line)
    let mut buffered_tag_resets: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let mut last_blob_orig_sha: Option<Vec<u8>> = None;
    let mut tracker = FilterTracker::new();
    let mut samples = ReportSamples::new();
    // Statistics counters
    let mut total_commits: usize = 0;
    let mut total_blobs: usize = 0;
    let mut path_compat_stats = PathCompatStats {
        policy: path_policy.path_compat_policy.as_str().to_string(),
        ..PathCompatStats::default()
    };
    let mut line = Vec::with_capacity(8192);
    let mut replay_line: Option<Vec<u8>> = None;
    // Track if the previous M-line used inline content; store commit_buf position and path bytes
    let mut pending_inline: Option<(usize, Vec<u8>)> = None;

    while !output.broken {
        let current_line = if let Some(replayed) = replay_line.take() {
            replayed
        } else {
            if input.read_line(&mut line)? == 0 {
                break;
            }
            line.clone()
        };

        if matches!(state, ParseState::SkippingTagBlock) {
            if state.consumes_tag_data_header(&current_line) {
                input.read_data(&current_line)?;
                state = ParseState::Idle;
            }
            continue;
        }
        if crate::tag::precheck_duplicate_tag(&current_line, &plan.ref_policy, &updated_refs) {
            state = ParseState::SkippingTagBlock;
            continue;
        }

        if matches!(state, ParseState::InReset { .. }) {
            let parked = std::mem::replace(&mut state, ParseState::Idle);
            match parked.dispatch_reset_line(&current_line) {
                ResetDispatch::Captured {
                    ref_name,
                    kind,
                    target,
                } => {
                    match kind {
                        ResetStateKind::Tag => {
                            let mut from_line = b"from ".to_vec();
                            from_line.extend_from_slice(&target);
                            from_line.push(b'\n');
                            buffered_tag_resets.push((ref_name, from_line));
                        }
                        ResetStateKind::Branch => {
                            if !target.is_empty() {
                                branch_reset_targets.push((ref_name, target));
                            }
                        }
                    }
                    continue;
                }
                ResetDispatch::Replay => {
                    // The line after the reset header is not `from ...`; fall through
                    // so the Idle dispatcher can classify it (commit/tag/blob/...).
                    // input already recorded this line above, so we continue inline
                    // rather than re-queue via replay_line.
                }
            }
        }

        let should_end_commit = state.should_end_commit_before(&current_line);
        state = match state {
            ParseState::Idle | ParseState::InReset { .. } => {
                if let Some(preview) = &mut preview {
                    preview.observe_ref(&current_line);
                }
                if current_line == b"blob\n" {
                    total_blobs += 1;
                    ParseState::enter_blob(&current_line)
                } else if current_line.starts_with(b"tag ") {
                    let short_mapper = short_hash_mapper.as_ref();
                    crate::tag::process_tag_block(
                        &current_line,
                        &mut input,
                        crate::tag::TagProcessContext {
                            output: &mut output,
                            replacer: &replacer,
                            msg_regex: msg_regex_replacer.as_ref(),
                            short_mapper,
                            policy: &plan.ref_policy,
                            updated_refs: &mut updated_refs,
                            annotated_tag_refs: &mut annotated_tag_refs,
                            ref_renames: &mut ref_renames,
                            emitted_marks: &mut tracker.emitted_marks,
                        },
                    )?;
                    ParseState::Idle
                } else if current_line.starts_with(b"commit ") {
                    first_parent_mark = None;
                    commit_original_oid = None;
                    parent_count = 0;
                    parent_lines.clear();
                    total_commits += 1;
                    let hdr = crate::commit::rename_header(
                        &current_line,
                        &plan.ref_policy,
                        &mut ref_renames,
                    );
                    let next_state = ParseState::enter_commit(&hdr);
                    if let ParseState::InCommit { commit_ref, .. } = &next_state {
                        if commit_ref.starts_with(b"refs/heads/") {
                            updated_branch_refs.insert(commit_ref.clone());
                        }
                    }
                    next_state
                } else if current_line.starts_with(b"data ") {
                    let payload = input.read_data(&current_line)?;
                    output.write_all(&current_line)?;
                    output.write_all(&payload)?;
                    ParseState::Idle
                } else if current_line == b"done\n" {
                    crate::tag::flush_lightweight_tag_resets(
                        &mut buffered_tag_resets,
                        &annotated_tag_refs,
                        &mut output,
                    )?;
                    output.write_all(&current_line)?;
                    ParseState::Idle
                } else if let Some(tag_ref) = crate::tag::process_reset_header(
                    &current_line,
                    &plan.ref_policy,
                    &mut ref_renames,
                ) {
                    ParseState::InReset {
                        ref_name: tag_ref,
                        kind: ResetStateKind::Tag,
                    }
                } else if current_line.starts_with(b"reset ") {
                    let mut name = &current_line[b"reset ".len()..];
                    if let Some(&last) = name.last() {
                        if last == b'\n' {
                            name = &name[..name.len() - 1];
                        }
                    }
                    if name.starts_with(b"refs/heads/") {
                        let mut out = current_line.clone();
                        let mut final_ref = name.to_vec();
                        if let Some((ref old, ref new_)) = plan.ref_policy.branch_rename {
                            let bname = &name[b"refs/heads/".len()..];
                            if bname.starts_with(&old[..]) {
                                let mut rebuilt = Vec::with_capacity(
                                    7 + b"refs/heads/".len()
                                        + new_.len()
                                        + (bname.len() - old.len())
                                        + 1,
                                );
                                rebuilt.extend_from_slice(b"reset ");
                                rebuilt.extend_from_slice(b"refs/heads/");
                                rebuilt.extend_from_slice(new_);
                                rebuilt.extend_from_slice(&bname[old.len()..]);
                                rebuilt.push(b'\n');
                                let new_full =
                                    [b"refs/heads/".as_ref(), new_, &bname[old.len()..]].concat();
                                ref_renames.insert((name.to_vec(), new_full.clone()));
                                final_ref = new_full;
                                out = rebuilt;
                            }
                        }
                        updated_branch_refs.insert(final_ref.clone());
                        output.write_all(&out)?;
                        ParseState::InReset {
                            ref_name: final_ref,
                            kind: ResetStateKind::Branch,
                        }
                    } else {
                        output.write_all(&current_line)?;
                        ParseState::Idle
                    }
                } else {
                    if current_line != b"\n" {
                        output.write_all(&current_line)?;
                    }
                    ParseState::Idle
                }
            }
            ParseState::InBlob { mark, header_lines } => {
                let blob_state = ParseState::InBlob { mark, header_lines };
                if current_line.starts_with(b"original-oid ") {
                    let mut v = current_line[b"original-oid ".len()..].to_vec();
                    if let Some(last) = v.last() {
                        if *last == b'\n' {
                            v.pop();
                        }
                    }
                    for b in &mut v {
                        if *b >= b'A' && *b <= b'F' {
                            *b += 32;
                        }
                    }
                    last_blob_orig_sha = Some(v);
                    blob_state
                } else if current_line.starts_with(b"mark :") {
                    // `record_blob_mark` only matches `mark :` lines. Gate on a
                    // cheap prefix check so we consume `blob_state` in place
                    // instead of cloning the whole InBlob (incl.
                    // header_lines: Vec<Vec<u8>>) on every blob header line.
                    blob_state
                        .record_blob_mark(&current_line)
                        .unwrap_or_else(|| unreachable!("`mark :` line must record"))
                } else {
                    let ParseState::InBlob {
                        mark,
                        mut header_lines,
                    } = blob_state
                    else {
                        unreachable!();
                    };
                    if current_line.starts_with(b"data ") {
                        let payload = input.read_data(&current_line)?;
                        let mut in_blob = true;
                        let mut blob_buf = header_lines;
                        let mut last_blob_mark = mark;
                        let mut ctx = BlobPayloadCtx {
                            max_blob_size: plan.max_blob_size,
                            output: &mut output,
                            content_replacer: &content_replacer,
                            content_regex_replacer: &content_regex_replacer,
                            in_blob: &mut in_blob,
                            blob_buf: &mut blob_buf,
                            last_blob_mark: &mut last_blob_mark,
                            last_blob_orig_sha: &mut last_blob_orig_sha,
                            tracker: &mut tracker,
                            strip_sha_lookup,
                        };
                        process_blob_data_payload(payload, &mut ctx)?;
                        if in_blob {
                            ParseState::InBlob {
                                mark: last_blob_mark,
                                header_lines: blob_buf,
                            }
                        } else {
                            ParseState::Idle
                        }
                    } else {
                        header_lines.push(current_line.clone());
                        ParseState::InBlob { mark, header_lines }
                    }
                }
            }
            ParseState::InCommit {
                mut mark,
                mut header_buf,
                mut has_file_changes,
                commit_ref,
            } => {
                // Git can start the next object without an explicit blank
                // line. Finish the commit through the normal path and replay
                // the already mirrored header exactly once.
                let processed_line = if should_end_commit {
                    replay_line = Some(current_line);
                    Cow::Borrowed(&b"\n"[..])
                } else {
                    if let Some(preview) = &mut preview {
                        preview.observe_change(&current_line, path_policy);
                    }
                    let mut inline = PendingInlineDataCtx {
                        paths: path_policy,
                        max_blob_size: plan.max_blob_size,
                        commit_buf: &mut header_buf,
                        commit_has_changes: &mut has_file_changes,
                        pending_inline: &mut pending_inline,
                        samples: &mut samples,
                        path_compat_stats: &mut path_compat_stats,
                        content_replacer: &content_replacer,
                        content_regex_replacer: &content_regex_replacer,
                    };
                    if process_pending_inline_data_line(&current_line, &mut input, &mut inline)?
                        || (current_line.starts_with(b"M ") && {
                            let mut ctx = CommitMPrecheckCtx {
                                paths: path_policy,
                                max_blob_size: plan.max_blob_size,
                                commit_buf: &mut header_buf,
                                commit_has_changes: &mut has_file_changes,
                                pending_inline: &mut pending_inline,
                                tracker: &mut tracker,
                                samples: &mut samples,
                                path_compat_stats: &mut path_compat_stats,
                                strip_sha_lookup,
                                blob_size_tracker,
                            };
                            process_commit_m_line_precheck(&current_line, &mut ctx)?
                        })
                    {
                        state = ParseState::InCommit {
                            mark,
                            header_buf,
                            has_file_changes,
                            commit_ref,
                        };
                        continue;
                    }
                    rewrite_commit_identity_line(
                        &current_line,
                        plan.date_policy,
                        author_rewriter.as_ref(),
                        committer_rewriter.as_ref(),
                        email_rewriter.as_ref(),
                        mailmap_rewriter.as_ref(),
                    )
                };
                let mut path_events = Vec::new();
                let action = crate::commit::process_commit_line(
                    processed_line.as_ref(),
                    plan.commit_policy,
                    path_policy,
                    &mut input,
                    &mut output,
                    &replacer,
                    msg_regex_replacer.as_ref(),
                    short_hash_mapper.as_ref(),
                    &mut header_buf,
                    &mut has_file_changes,
                    &mut mark,
                    &mut first_parent_mark,
                    &mut commit_original_oid,
                    &mut parent_count,
                    &mut commit_pairs,
                    &mut parent_lines,
                    &mut alias_map,
                    &tracker.emitted_marks,
                    &mut path_events,
                )?;
                for event in path_events {
                    record_path_compat_event(&mut path_compat_stats, event);
                }
                match action {
                    crate::commit::CommitAction::Consumed => ParseState::InCommit {
                        mark,
                        header_buf,
                        has_file_changes,
                        commit_ref,
                    },
                    crate::commit::CommitAction::Ended => {
                        record_emitted_commit_mark(
                            &mut tracker,
                            &mut short_hash_mapper,
                            &mut output,
                            &commit_pairs,
                            mark,
                        )?;
                        ParseState::Idle
                    }
                }
            }
            ParseState::SkippingTagBlock => unreachable!(),
        };
    }

    crate::tag::flush_lightweight_tag_resets(
        &mut buffered_tag_resets,
        &annotated_tag_refs,
        &mut output,
    )?;
    Ok(StreamOutcome {
        result: RewriteResult {
            preview,
            statistics: RewriteStatistics {
                commits_processed: total_commits,
                blobs_processed: total_blobs,
            },
            summary: StreamSummary {
                stripped_by_size: tracker
                    .suppressed_shas_by_size
                    .len()
                    .max(tracker.suppressed_marks_by_size.len()),
                stripped_by_sha: tracker
                    .suppressed_shas_by_sha
                    .len()
                    .max(tracker.suppressed_marks_by_sha.len()),
                modified: tracker.modified_marks.len() + samples.inline_modified_paths.len(),
                size_samples: samples.size,
                sha_samples: samples.sha,
                modified_samples: samples.modified,
                path_compat: path_compat_stats,
            },
            warnings: Vec::new(),
        },
        changes: RefChanges {
            ref_renames,
            commit_pairs,
            updated_branch_refs,
            branch_reset_targets,
        },
        import_broken: output.broken,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_state_idle_enters_blob_with_header_buffered() {
        let state = ParseState::enter_blob(b"blob\n");

        assert_eq!(
            state,
            ParseState::InBlob {
                mark: None,
                header_lines: vec![b"blob\n".to_vec()],
            }
        );
    }

    #[test]
    fn parse_state_in_blob_records_mark_without_leaving_blob() {
        let state = ParseState::InBlob {
            mark: None,
            header_lines: vec![b"blob\n".to_vec()],
        }
        .record_blob_mark(b"mark :42\n")
        .expect("blob mark line should update state");

        assert_eq!(
            state,
            ParseState::InBlob {
                mark: Some(42),
                header_lines: vec![b"blob\n".to_vec(), b"mark :42\n".to_vec()],
            }
        );
    }

    #[test]
    fn parse_state_commit_header_tracks_ref_and_empty_change_set() {
        let state = ParseState::enter_commit(b"commit refs/heads/main\n");

        assert_eq!(
            state,
            ParseState::InCommit {
                mark: None,
                header_buf: b"commit refs/heads/main\n".to_vec(),
                has_file_changes: false,
                commit_ref: b"refs/heads/main".to_vec(),
            }
        );
    }

    #[test]
    fn parse_state_in_commit_detects_object_boundaries() {
        let state = ParseState::InCommit {
            mark: Some(7),
            header_buf: b"commit refs/heads/main\n".to_vec(),
            has_file_changes: true,
            commit_ref: b"refs/heads/main".to_vec(),
        };

        assert!(state.should_end_commit_before(b"blob\n"));
        assert!(state.should_end_commit_before(b"tag release-1\n"));
        assert!(state.should_end_commit_before(b"reset refs/heads/main\n"));
        assert!(state.should_end_commit_before(b"done\n"));
        assert!(!state.should_end_commit_before(b"author Tester <tester@example.com> 0 +0000\n"));
    }

    #[test]
    fn parse_state_skipping_tag_block_consumes_data_header() {
        assert!(ParseState::SkippingTagBlock.consumes_tag_data_header(b"data 12\n"));
        assert!(!ParseState::SkippingTagBlock.consumes_tag_data_header(b"from :1\n"));
    }

    #[test]
    fn parse_state_in_reset_consumes_from_line_and_returns_to_idle() {
        let state = ParseState::InReset {
            ref_name: b"refs/tags/v1".to_vec(),
            kind: ResetStateKind::Tag,
        };

        match state.dispatch_reset_line(b"from :3\n") {
            ResetDispatch::Captured {
                ref_name,
                kind,
                target,
            } => {
                assert_eq!(ref_name, b"refs/tags/v1");
                assert_eq!(kind, ResetStateKind::Tag);
                assert_eq!(target, b":3");
            }
            other => panic!("expected Captured, got {other:?}"),
        }
    }

    #[test]
    fn parse_state_in_reset_replays_non_from_line() {
        let state = ParseState::InReset {
            ref_name: b"refs/heads/main".to_vec(),
            kind: ResetStateKind::Branch,
        };

        match state.dispatch_reset_line(b"commit refs/heads/main\n") {
            ResetDispatch::Replay => {}
            other => panic!("expected Replay, got {other:?}"),
        }
    }
}
