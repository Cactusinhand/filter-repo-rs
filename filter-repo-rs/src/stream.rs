//! Transform a fast-export stream using prepared rules and borrowed I/O.
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{self, Write};

use crate::blob::{BlobPolicy, BlobRewrite, Suppression};
use crate::commit::{self, Commit};
use crate::message::ShortHashMapper;
use crate::plan::{
    PathCompatStats, PathPolicy, Preview, RefChanges, RewritePlan, RewriteResult,
    RewriteStatistics, StreamSummary,
};
use crate::ports::{BlobSizes, RewriteStreams, StreamDumps, StripIds};
use crate::stream_io::{write_data, StreamInput, StreamOutput};

const REPORT_SAMPLE_LIMIT: usize = 20;

/// Add a path sample to the collection if under limit and not already present.
fn add_sample(samples: &mut Vec<Vec<u8>>, path: &[u8]) {
    if samples.len() < REPORT_SAMPLE_LIMIT && !samples.iter().any(|p| p == path) {
        samples.push(path.to_vec());
    }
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
    InCommit(Commit),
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

        if let Some(number) = commit::parse_mark_number(line) {
            mark = Some(number);
        }
        header_lines.push(line.to_vec());
        Some(Self::InBlob { mark, header_lines })
    }

    fn should_end_commit_before(&self, line: &[u8]) -> bool {
        matches!(self, Self::InCommit(_))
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

/// Track suppressed objects separately by ID and mark. fast-export can
/// reference one object both ways; a repeated path change is not a new blob.
#[derive(Default)]
struct Suppressed {
    marks: HashSet<u32>,
    ids: HashSet<Vec<u8>>,
}

impl Suppressed {
    fn record(&mut self, mark: Option<u32>, id: Option<Vec<u8>>) {
        if let Some(mark) = mark {
            self.marks.insert(mark);
        }
        if let Some(id) = id {
            self.ids.insert(id);
        }
    }

    fn count(&self) -> usize {
        self.ids.len().max(self.marks.len())
    }
}

#[derive(Default)]
struct BlobTracker {
    by_size: Suppressed,
    by_id: Suppressed,
    modified_marks: HashSet<u32>,
    modified_inline: HashSet<Vec<u8>>,
    summary: StreamSummary,
}

impl BlobTracker {
    fn finish(mut self) -> StreamSummary {
        self.summary.stripped_by_size = self.by_size.count();
        self.summary.stripped_by_sha = self.by_id.count();
        self.summary.modified = self.modified_marks.len() + self.modified_inline.len();
        self.summary
    }

    fn record_blob(&mut self, rewrite: &BlobRewrite, mark: Option<u32>, id: Option<Vec<u8>>) {
        match rewrite {
            BlobRewrite::Drop(Suppression::Size) => self.by_size.record(mark, id),
            BlobRewrite::Drop(Suppression::Id) => self.by_id.record(mark, id),
            BlobRewrite::Keep { modified: true, .. } => {
                if let Some(mark) = mark {
                    self.modified_marks.insert(mark);
                }
            }
            BlobRewrite::Keep {
                modified: false, ..
            } => {}
        }
    }

    /// For a raw ID the report tracks both hits, with the size sample taking
    /// priority. Marked exclusions historically also appear in size samples.
    fn suppress_reference(
        &mut self,
        id: &[u8],
        path: &[u8],
        lookups: &mut BlobLookups<'_>,
    ) -> io::Result<bool> {
        if id.starts_with(b":") {
            let Some(mark) = commit::parse_mark_value(id, 1) else {
                return Ok(false);
            };
            if self.modified_marks.contains(&mark) {
                add_sample(&mut self.summary.modified_samples, path);
            }
            let by_size = self.by_size.marks.contains(&mark);
            let by_id = self.by_id.marks.contains(&mark);
            if by_size || by_id {
                add_sample(&mut self.summary.size_samples, path);
            }
            if by_id && !by_size {
                add_sample(&mut self.summary.sha_samples, path);
            }
            return Ok(by_size || by_id);
        }
        if id.len() != 40 || !id.iter().all(u8::is_ascii_hexdigit) {
            return Ok(false);
        }
        let by_id = lookups.strip_ids.contains_hex(id)?;
        let by_size = lookups.sizes.is_oversize(id);
        if by_id {
            self.by_id.ids.insert(id.to_vec());
        }
        if by_size {
            self.by_size.ids.insert(id.to_vec());
            add_sample(&mut self.summary.size_samples, path);
        } else if by_id {
            add_sample(&mut self.summary.sha_samples, path);
        }
        Ok(by_id || by_size)
    }
}

struct BlobLookups<'a> {
    strip_ids: &'a dyn StripIds,
    sizes: &'a mut dyn BlobSizes,
}

impl BlobLookups<'_> {
    fn rewrite(
        &self,
        policy: &BlobPolicy,
        data: Vec<u8>,
        oid: Option<&[u8]>,
    ) -> io::Result<BlobRewrite> {
        // Oversize blobs used to short-circuit even a disk-backed exclusion list.
        let excluded = !policy.exceeds_limit(data.len())
            && oid
                .map(|id| self.strip_ids.contains_hex(id))
                .transpose()?
                .unwrap_or(false);
        Ok(policy.rewrite(data, excluded))
    }
}

fn replace_with_deletion(
    commit: &mut Commit,
    path: &[u8],
    paths: &PathPolicy,
    stats: &mut PathCompatStats,
) -> io::Result<()> {
    let decoded = crate::pathutil::decode_fast_export_path_bytes(path);
    let (encoded, event) =
        crate::pathutil::encode_path_for_fi_with_policy(&decoded, paths.path_compat_policy)
            .map_err(io::Error::other)?;
    if let Some(event) = event {
        record_path_compat_event(stats, event);
    }
    if let Some(encoded) = encoded {
        commit.push_change(b"D ");
        commit.header.extend_from_slice(&encoded);
        commit.header.push(b'\n');
    }
    Ok(())
}

struct PendingInline {
    offset: usize,
    path: Vec<u8>,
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

/// Process a single change or header; commit boundaries are handled by the
/// outer parser. Preview counts always reflect the original file change.
struct CommitContext<'a> {
    plan: &'a RewritePlan,
    blobs: BlobTracker,
    lookups: BlobLookups<'a>,
    preview: Option<Preview>,
    inline: Option<PendingInline>,
}

impl CommitContext<'_> {
    fn push(
        &mut self,
        commit: &mut Commit,
        line: &[u8],
        input: &mut StreamInput<'_, '_>,
        mapper: Option<&ShortHashMapper>,
    ) -> io::Result<()> {
        let paths = &self.plan.path_policy;
        if let Some(preview) = &mut self.preview {
            preview.observe_change(line, paths);
        }

        if line.starts_with(b"data ") {
            let payload = input.read_data(line)?;
            if let Some(pending) = self.inline.take() {
                return self.inline_data(commit, pending, payload);
            }
            let message = self.plan.message_policy.rewrite(payload, mapper);
            return write_data(&mut commit.header, &message);
        }
        if line.starts_with(b"M ") {
            let (id, path) = parse_commit_m_line_id_and_path(line);
            if id == b"inline" {
                self.inline = Some(PendingInline {
                    offset: commit.header.len(),
                    path: path.strip_suffix(b"\n").unwrap_or(path).to_vec(),
                });
            } else if self.blobs.suppress_reference(id, path, &mut self.lookups)? {
                return replace_with_deletion(
                    commit,
                    path,
                    paths,
                    &mut self.blobs.summary.path_compat,
                );
            }
        }

        let line = self
            .plan
            .identity_policy
            .rewrite(line, self.plan.date_policy);
        let line = line.as_ref();
        if matches!(line, [b'M' | b'D' | b'C' | b'R', b' ', ..] | b"deleteall\n") {
            let outcome = crate::filechange::handle_file_change_with_policy(line, paths)
                .map_err(io::Error::other)?;
            for event in outcome.path_compat_events {
                record_path_compat_event(&mut self.blobs.summary.path_compat, event);
            }
            if let Some(change) = outcome.line {
                commit.push_change(&change);
            }
        } else {
            commit.push_header(line);
        }
        Ok(())
    }

    fn inline_data(
        &mut self,
        commit: &mut Commit,
        pending: PendingInline,
        data: Vec<u8>,
    ) -> io::Result<()> {
        let summary = &mut self.blobs.summary;
        match self.plan.blob_policy.rewrite(data, false) {
            BlobRewrite::Drop(_) => {
                commit.header.truncate(pending.offset);
                replace_with_deletion(
                    commit,
                    &pending.path,
                    &self.plan.path_policy,
                    &mut summary.path_compat,
                )?;
                add_sample(&mut summary.size_samples, &pending.path);
            }
            BlobRewrite::Keep { data, modified } => {
                write_data(&mut commit.header, &data)?;
                commit.has_changes = true;
                if modified {
                    add_sample(&mut summary.modified_samples, &pending.path);
                    self.blobs.modified_inline.insert(pending.path);
                }
            }
        }
        Ok(())
    }
}

fn record_emitted_commit_mark(
    emitted_marks: &mut HashSet<u32>,
    mapper: &mut Option<ShortHashMapper>,
    output: &mut StreamOutput<'_, '_>,
    commit_pairs: &[(Vec<u8>, Option<u32>)],
    commit_mark: Option<u32>,
) -> io::Result<()> {
    let Some(mark) = commit_mark else {
        return Ok(());
    };
    emitted_marks.insert(mark);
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
    mut short_hash_mapper: Option<ShortHashMapper>,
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
    let mut context = CommitContext {
        plan,
        blobs: BlobTracker::default(),
        lookups: BlobLookups {
            strip_ids: strip_sha_lookup,
            sizes: blob_size_tracker,
        },
        preview: plan.output_policy.preview_json.then(Preview::default),
        inline: None,
    };
    context.blobs.summary.path_compat.policy =
        plan.path_policy.path_compat_policy.as_str().to_string();
    let mut state = ParseState::Idle;
    let mut commit_pairs = Vec::new();
    let mut alias_map = HashMap::new();
    let mut emitted_marks = HashSet::new();
    let mut ref_renames = BTreeSet::new();
    let mut annotated_tag_refs = BTreeSet::new();
    let mut updated_branch_refs = BTreeSet::new();
    let mut branch_reset_targets = Vec::new();
    let mut buffered_tag_resets = Vec::new();
    let mut last_blob_orig_sha: Option<Vec<u8>> = None;
    let mut statistics = RewriteStatistics::default();
    let mut line = Vec::with_capacity(8192);
    let mut replay_line: Option<Vec<u8>> = None;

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
        if crate::tag::precheck_duplicate_tag(&current_line, &plan.ref_policy, &annotated_tag_refs)
        {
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
                if let Some(preview) = &mut context.preview {
                    preview.observe_ref(&current_line);
                }
                if current_line == b"blob\n" {
                    statistics.blobs_processed += 1;
                    ParseState::enter_blob(&current_line)
                } else if current_line.starts_with(b"tag ") {
                    let short_mapper = short_hash_mapper.as_ref();
                    crate::tag::process_tag_block(
                        &current_line,
                        &mut input,
                        crate::tag::TagProcessContext {
                            output: &mut output,
                            messages: &plan.message_policy,
                            short_mapper,
                            policy: &plan.ref_policy,
                            annotated_tag_refs: &mut annotated_tag_refs,
                            ref_renames: &mut ref_renames,
                            emitted_marks: &mut emitted_marks,
                        },
                    )?;
                    ParseState::Idle
                } else if current_line.starts_with(b"commit ") {
                    statistics.commits_processed += 1;
                    let hdr = crate::commit::rename_header(
                        &current_line,
                        &plan.ref_policy,
                        &mut ref_renames,
                    );
                    let commit = Commit::new(hdr);
                    if commit.name.starts_with(b"refs/heads/") {
                        updated_branch_refs.insert(commit.name.clone());
                    }
                    ParseState::InCommit(commit)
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
                } else if let Some(name) = current_line.strip_prefix(b"reset ") {
                    let name = name.strip_suffix(b"\n").unwrap_or(name);
                    let renamed = plan.ref_policy.rename_ref(name);
                    if let Some(new) = &renamed {
                        ref_renames.insert((name.to_vec(), new.clone()));
                    }
                    if name.starts_with(b"refs/tags/") {
                        ParseState::InReset {
                            ref_name: renamed.unwrap_or_else(|| name.to_vec()),
                            kind: ResetStateKind::Tag,
                        }
                    } else if name.starts_with(b"refs/heads/") {
                        let target = if let Some(new) = renamed {
                            output.write_all(b"reset ")?;
                            output.write_all(&new)?;
                            output.write_all(b"\n")?;
                            new
                        } else {
                            output.write_all(&current_line)?;
                            name.to_vec()
                        };
                        updated_branch_refs.insert(target.clone());
                        ParseState::InReset {
                            ref_name: target,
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
            ParseState::InBlob {
                mark,
                mut header_lines,
            } => {
                if let Some(oid) = current_line.strip_prefix(b"original-oid ") {
                    last_blob_orig_sha =
                        Some(oid.strip_suffix(b"\n").unwrap_or(oid).to_ascii_lowercase());
                    ParseState::InBlob { mark, header_lines }
                } else if current_line.starts_with(b"mark :") {
                    ParseState::InBlob { mark, header_lines }
                        .record_blob_mark(&current_line)
                        .expect("blob mark header")
                } else if current_line.starts_with(b"data ") {
                    let payload = input.read_data(&current_line)?;
                    let oid = last_blob_orig_sha.take();
                    let rewrite =
                        context
                            .lookups
                            .rewrite(&plan.blob_policy, payload, oid.as_deref())?;
                    context.blobs.record_blob(&rewrite, mark, oid);
                    if let BlobRewrite::Keep { data, .. } = rewrite {
                        for header in header_lines {
                            output.write_all(&header)?;
                        }
                        write_data(&mut output, &data)?;
                        if let Some(mark) = mark {
                            emitted_marks.insert(mark);
                        }
                    }
                    ParseState::Idle
                } else {
                    header_lines.push(current_line);
                    ParseState::InBlob { mark, header_lines }
                }
            }
            ParseState::InCommit(mut commit) => {
                if should_end_commit || current_line == b"\n" {
                    if should_end_commit {
                        // Replay the next object header, but don't mirror it twice.
                        replay_line = Some(current_line);
                    }
                    let mark = commit.mark;
                    let bytes = commit.finish(
                        plan.commit_policy,
                        &emitted_marks,
                        &mut alias_map,
                        &mut commit_pairs,
                    );
                    output.write_all(&bytes)?;
                    record_emitted_commit_mark(
                        &mut emitted_marks,
                        &mut short_hash_mapper,
                        &mut output,
                        &commit_pairs,
                        mark,
                    )?;
                    ParseState::Idle
                } else {
                    context.push(
                        &mut commit,
                        &current_line,
                        &mut input,
                        short_hash_mapper.as_ref(),
                    )?;
                    ParseState::InCommit(commit)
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
            preview: context.preview,
            statistics,
            summary: context.blobs.finish(),
            ..RewriteResult::default()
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
        let commit = Commit::new(b"commit refs/heads/main\n".to_vec());
        assert_eq!(commit.name, b"refs/heads/main");
        assert_eq!(commit.header, b"commit refs/heads/main\n");
        assert!(!commit.has_changes);
        assert!(commit.mark.is_none());
    }

    #[test]
    fn parse_state_in_commit_detects_object_boundaries() {
        let state = ParseState::InCommit(Commit::new(b"commit refs/heads/main\n".to_vec()));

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
