//! Transform a fast-export stream using prepared rules and borrowed I/O.
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{self, Write};

use crate::blob::{BlobPolicy, BlobRewrite, Suppression};
use crate::commit_policy::{self as commit, Commit};
use crate::file_changes::{
    compatible_gitlink, final_path, handle_file_change_with_policy, modify_fields, submodule_error,
};
use crate::message::{MessagePolicy, ShortHashMapper};
use crate::object_id::{parse_sha_bytes, ObjectFormat};
use crate::plan::{
    PathCompatStats, PathPolicy, Preview, RefChanges, RewritePlan, RewriteResult,
    RewriteStatistics, RewriteWarning, StreamSummary,
};
use crate::ports::{BlobSizes, PreviousMap, RewriteStreams, StreamDumps, StripIds};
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
    PassThrough,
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
        } else if kind == ResetStateKind::Tag {
            ResetDispatch::ClearTag(ref_name)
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
    ClearTag(Vec<u8>),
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

fn record_path_compat_event(stats: &mut PathCompatStats, event: &crate::pathutil::PathCompatEvent) {
    match event.action {
        crate::pathutil::PathCompatAction::Sanitized => {
            stats.sanitized += 1;
            if stats.sanitized_samples.len() < REPORT_SAMPLE_LIMIT {
                stats
                    .sanitized_samples
                    .push(path_compat_sample_label(event));
            }
        }
        crate::pathutil::PathCompatAction::Skipped => {
            stats.skipped += 1;
            if stats.skipped_samples.len() < REPORT_SAMPLE_LIMIT {
                stats.skipped_samples.push(path_compat_sample_label(event));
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
        if let Some(selected) = crate::file_changes::selected_change(line, policy) {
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

/// Store exact binary names only for reports substituting IDs for payloads.
/// One set stays empty in a single-format repository.
#[derive(Default)]
struct ReportedBlobs {
    sha1: HashSet<[u8; 20]>,
    sha256: HashSet<[u8; 32]>,
}

impl ReportedBlobs {
    fn record(&mut self, id: &[u8]) -> io::Result<()> {
        if let Some(key) = parse_sha_bytes::<20>(id) {
            self.sha1.insert(key);
        } else if let Some(key) = parse_sha_bytes::<32>(id) {
            self.sha256.insert(key);
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid blob object ID in export",
            ));
        }
        Ok(())
    }
}

#[derive(Default)]
struct BlobTracker {
    reported_ids: Option<ReportedBlobs>,
    by_size: Suppressed,
    by_id: Suppressed,
    // Only index objects that are actually pinned by a tag. The number of
    // paths in the history should not determine the cost of this check.
    tagged: HashSet<Vec<u8>>,
    tagged_marks: HashMap<u32, Vec<u8>>,
    removed_tagged: HashSet<Vec<u8>>,
    inherited: HashSet<Vec<u8>>,
    modified_marks: HashMap<u32, Option<Vec<u8>>>,
    modified_inline: HashSet<Vec<u8>>,
    summary: StreamSummary,
}

impl BlobTracker {
    fn removed_path(&mut self, id: &[u8]) {
        if self.tagged.is_empty() {
            return;
        }
        let oid = if id.starts_with(b":") {
            commit::parse_mark_value(id, 1).and_then(|mark| self.tagged_marks.get(&mark))
        } else {
            self.tagged.get(id)
        };
        if let Some(oid) = oid {
            self.removed_tagged.insert(oid.clone());
        }
    }

    fn finish(&mut self) -> StreamSummary {
        self.summary.stripped_by_size += self.by_size.count();
        self.summary.stripped_by_sha = self.by_id.count();
        self.summary.modified = self.modified_marks.len() + self.modified_inline.len();
        std::mem::take(&mut self.summary)
    }

    fn record_blob(&mut self, rewrite: &BlobRewrite<()>, mark: Option<u32>, id: Option<Vec<u8>>) {
        if let (Some(mark), Some(oid)) = (mark, &id) {
            if !self.tagged.is_empty() && self.tagged.contains(oid) {
                self.tagged_marks.insert(mark, oid.clone());
            }
        }
        match rewrite {
            BlobRewrite::Drop(Suppression::Size) => self.by_size.record(mark, id),
            BlobRewrite::Drop(Suppression::Id) => self.by_id.record(mark, id),
            BlobRewrite::Keep { modified: true, .. } => {
                if let Some(mark) = mark {
                    self.modified_marks.insert(mark, id);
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
    ) -> io::Result<Option<Suppression>> {
        if id.starts_with(b":") {
            let Some(mark) = commit::parse_mark_value(id, 1) else {
                return Ok(None);
            };
            if self.modified_marks.contains_key(&mark) {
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
            return Ok(reference_suppression(by_id, by_size));
        }
        if ObjectFormat::from_hex(id).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid blob object ID in export",
            ));
        }
        let by_id = lookups.strip_ids.contains_hex(id)?;
        let by_size = lookups.sizes.is_oversize(id)?;
        if by_id {
            self.by_id.ids.insert(id.to_vec());
        }
        if by_size {
            self.by_size.ids.insert(id.to_vec());
            add_sample(&mut self.summary.size_samples, path);
        } else if by_id {
            add_sample(&mut self.summary.sha_samples, path);
        }
        Ok(reference_suppression(by_id, by_size))
    }
}

fn reference_suppression(by_id: bool, by_size: bool) -> Option<Suppression> {
    if by_id {
        Some(Suppression::Id)
    } else {
        by_size.then_some(Suppression::Size)
    }
}

struct BlobLookups<'a> {
    strip_ids: &'a dyn StripIds,
    sizes: &'a mut dyn BlobSizes,
}

impl BlobLookups<'_> {
    fn suppression(
        &self,
        policy: &BlobPolicy,
        size: u64,
        oid: Option<&[u8]>,
    ) -> io::Result<Option<Suppression>> {
        let oversized = policy.exceeds_limit(size);
        if oversized && !policy.keep_last_small_blob {
            return Ok(Some(Suppression::Size));
        }
        let excluded = oid
            .map(|id| self.strip_ids.contains_hex(id))
            .transpose()?
            .unwrap_or(false);
        Ok(reference_suppression(excluded, oversized))
    }
}

/// Reuse the selected, renamed, fast-import encoded destination. Passing the
/// destination through the policy again could rename it a second time.
fn delete_destination(commit: &mut Commit, change: &[u8]) -> io::Result<()> {
    let (_, _, destination) = modify_fields(change)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid modify record"))?;
    commit.push_change(b"D ");
    commit.header.extend_from_slice(destination);
    Ok(())
}

/// Process a single change or header; commit boundaries are handled by the
/// outer parser. Preview counts always reflect the original file change.
struct CommitContext<'a> {
    plan: &'a RewritePlan,
    paths: crate::path_guard::PathGuard,
    blobs: BlobTracker,
    lookups: BlobLookups<'a>,
    preview: Option<Preview>,
}

impl CommitContext<'_> {
    fn skip_oversize(&mut self, source: &[u8], change: &[u8]) -> io::Result<()> {
        self.blobs.summary.oversize_updates_skipped += 1;
        self.paths.retain_previous(source, change)
    }

    fn push(
        &mut self,
        commit: &mut Commit,
        line: &[u8],
        input: &mut StreamInput<'_, '_>,
        output: &mut StreamOutput<'_, '_>,
    ) -> io::Result<()> {
        let paths = &self.plan.path_policy;
        if let Some(preview) = &mut self.preview {
            preview.observe_change(line, paths);
        }

        if line.starts_with(b"data ") {
            let payload = input.read_data(line)?;
            let message =
                output.rewrite_message(&self.plan.message_policy, payload, commit.mark)?;
            return write_data(&mut commit.header, &message);
        }
        if !matches!(line, [b'M' | b'D' | b'C' | b'R', b' ', ..] | b"deleteall\n") {
            if self.plan.scope.partial
                && self.plan.blob_policy.max_size.is_some()
                && self.plan.blob_policy.has_replacements()
            {
                if let Some(id) = line
                    .strip_prefix(b"from ")
                    .or_else(|| line.strip_prefix(b"merge "))
                {
                    let id = id.trim_ascii_end();
                    if ObjectFormat::from_hex(id).is_some() {
                        self.blobs.inherited.insert(id.to_vec());
                    }
                }
            }
            let header = self
                .plan
                .identity_policy
                .rewrite(line, self.plan.date_policy);
            commit.push_header(&header);
            return Ok(());
        }

        commit.had_file_changes = true;
        self.paths.observe_source(line)?;
        let outcome = handle_file_change_with_policy(line, paths).map_err(io::Error::other)?;
        for event in outcome.path_compat_events {
            record_path_compat_event(&mut self.blobs.summary.path_compat, &event);
        }
        let change = outcome.line.as_deref();
        if let Some((mode, id, path)) = modify_fields(line) {
            if mode != b"160000" {
                if let Some(ids) = &mut self.blobs.reported_ids {
                    ids.record(id)?;
                }
            }
            if mode == b"160000" {
                let source = final_path(path).ok_or_else(submodule_error)?;
                let target = change
                    .map(|line| {
                        modify_fields(line)
                            .and_then(|(_, _, p)| final_path(p))
                            .ok_or_else(submodule_error)
                    })
                    .transpose()?;
                if !compatible_gitlink(&source, target.as_deref(), paths) {
                    return Err(submodule_error());
                }
            }
            if change.is_none() && mode != b"160000" {
                self.blobs.removed_path(id);
            }
            // An inline payload belongs to this record. Consume it even for
            // excluded paths, without interpreting it as a commit message.
            if id == b"inline" {
                let mut header = Vec::new();
                input.read_line(&mut header)?;
                let data = input.read_data(&header)?;
                if let Some(change) = change {
                    let path = path.strip_suffix(b"\n").unwrap_or(path);
                    self.inline_data(commit, change, path, data)?;
                }
                return Ok(());
            }
            // A gitlink names a commit which need not exist locally.
            if let Some(change) = change {
                let reason = if mode == b"160000" {
                    None
                } else {
                    self.blobs.suppress_reference(id, path, &mut self.lookups)?
                };
                if reason == Some(Suppression::Size) && self.plan.blob_policy.keep_last_small_blob {
                    return self.skip_oversize(path, change);
                }
                if !self
                    .paths
                    .modify(commit.header.len(), path, change, reason.is_none())?
                {
                    return Ok(());
                }
                if reason.is_some() {
                    return delete_destination(commit, change);
                }
            }
        } else if let Some(change) = change {
            if !self.paths.other(commit.header.len(), line, change)? {
                return Ok(());
            }
        }
        if let Some(change) = change {
            commit.push_change(change);
        }
        Ok(())
    }

    fn inline_data(
        &mut self,
        commit: &mut Commit,
        change: &[u8],
        path: &[u8],
        data: Vec<u8>,
    ) -> io::Result<()> {
        let rewrite = self.plan.blob_policy.rewrite(data, false)?;
        if let BlobRewrite::Drop(Suppression::Size) = rewrite {
            self.blobs.summary.stripped_by_size += 1;
            add_sample(&mut self.blobs.summary.size_samples, path);
            if self.plan.blob_policy.keep_last_small_blob {
                return self.skip_oversize(path, change);
            }
        }
        let emit = self.paths.modify(
            commit.header.len(),
            path,
            change,
            matches!(rewrite, BlobRewrite::Keep { .. }),
        )?;
        match rewrite {
            BlobRewrite::Drop(_) => {
                if emit {
                    delete_destination(commit, change)?;
                }
            }
            BlobRewrite::Keep { data, modified } => {
                commit.push_change(change);
                write_data(&mut commit.header, &data)?;
                if modified {
                    add_sample(&mut self.blobs.summary.modified_samples, path);
                    self.blobs.modified_inline.insert(path.to_vec());
                }
            }
        }
        Ok(())
    }
}

impl StreamOutput<'_, '_> {
    pub(crate) fn rewrite_message(
        &mut self,
        policy: &MessagePolicy,
        data: Vec<u8>,
        owner: Option<u32>,
    ) -> io::Result<Vec<u8>> {
        let data = policy.rewrite(data, None)?;
        let Some(mapper) = self.mapper.as_mut() else {
            return Ok(data);
        };
        if self.previous.is_some() {
            if !mapper.has_candidate(&data, self.import.is_some()) {
                return Ok(data);
            }
            if let Some(reader) = self.previous.take() {
                mapper.read_rows(reader)?;
            }
        }
        match &mut self.import {
            Some(import) => mapper.rewrite_tracked(
                data,
                &mut self.commits,
                Some(
                    &mut |key, original, historical| match &mut self.abbreviations {
                        Some(lookup) => lookup.matches(key, original, historical),
                        None => Ok(true),
                    },
                ),
                |mark| import.resolve_mark(mark),
                |reference| {
                    if let Some(owner) = owner {
                        self.links
                            .messages
                            .entry(owner)
                            .or_default()
                            .push(reference);
                    }
                },
            ),
            None => Ok(mapper.rewrite(data)),
        }
    }
}

/// Private imports can defer branch and lightweight tag writes to the
/// final transaction. Keep one real tip to detect an empty import, and
/// never change a stream that may be replayed outside the application.
#[derive(Default)]
struct DeferredTips {
    first: Option<Vec<u8>>,
    marks: HashMap<Vec<u8>, u32>,
}

impl DeferredTips {
    fn record(&mut self, commit: &Commit) {
        let Some(n) = commit.mark else { return };
        let name = &commit.name;
        if !(name.starts_with(b"refs/heads/") || name.starts_with(b"refs/tags/"))
            || self.first.get_or_insert_with(|| name.clone()) == name
        {
            return;
        }
        if let Some(tip) = self.marks.get_mut(name) {
            *tip = n;
        } else {
            self.marks.insert(name.clone(), n);
        }
    }

    fn finish(
        mut self,
        output: &mut dyn Write,
        resets: &mut Vec<(Vec<u8>, Vec<u8>)>,
        lightweight: &[(Vec<u8>, Vec<u8>)],
        annotations: &BTreeSet<Vec<u8>>,
    ) -> io::Result<()> {
        // Explicit resets and annotations take precedence over the last
        // commit written through the same temporary name.
        for (name, _) in resets.iter().chain(lightweight) {
            self.marks.remove(name);
        }
        for (name, mark) in self.marks {
            if annotations.contains(&name) {
                continue;
            }
            clear_import_tip(output, &name)?;
            resets.push((name, format!(":{mark}").into_bytes()));
        }
        Ok(())
    }
}

fn clear_import_tip(output: &mut dyn Write, name: &[u8]) -> io::Result<()> {
    output.write_all(b"reset ")?;
    output.write_all(name)?;
    output.write_all(b"\n\n")
}

pub(crate) fn process(
    plan: &RewritePlan,
    previous_map: PreviousMap,
    streams: RewriteStreams<'_>,
    ports: &crate::ports::RewritePorts<'_>,
    blob_size_tracker: &mut dyn BlobSizes,
    dumps: Option<&mut StreamDumps>,
) -> io::Result<StreamOutcome> {
    let (mapper, previous) = match previous_map {
        PreviousMap::Prepared(None) if streams.import.is_some() => {
            (Some(ShortHashMapper::empty()?), None)
        }
        PreviousMap::Prepared(map) => (map, None),
        PreviousMap::Deferred(reader) => (Some(ShortHashMapper::empty()?), Some(reader)),
    };
    let strip_sha_lookup = ports.strip_ids;
    let artifacts = ports.artifacts;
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
        links: Default::default(),
        commits: Default::default(),
        mapper,
        previous,
        abbreviations: ports.history.abbreviations(),
    };
    let mut context = CommitContext {
        plan,
        paths: crate::path_guard::PathGuard::new(plan, !strip_sha_lookup.is_empty()),
        blobs: BlobTracker::default(),
        lookups: BlobLookups {
            strip_ids: strip_sha_lookup,
            sizes: blob_size_tracker,
        },
        preview: plan.output_policy.preview_json.then(Preview::default),
    };
    context.blobs.summary.path_compat.policy =
        plan.path_policy.path_compat_policy.as_str().to_string();
    if ports.history.count_blob_ids() {
        let mut ids = ReportedBlobs::default();
        // Git emits a blob record for annotated targets even without a
        // matching file change. Lightweight tags alone emit no such record.
        for tag in ports.history.tagged_blobs().iter().filter(|t| t.annotated) {
            ids.record(&tag.oid)?;
        }
        context.blobs.reported_ids = Some(ids);
    }
    let mut tags =
        crate::tagged_blobs::BlobTags::prepare(ports.history, &plan.blob_policy, strip_sha_lookup)?;
    context.blobs.by_id.ids = std::mem::take(&mut tags.by_id);
    context.blobs.by_size.ids = std::mem::take(&mut tags.by_size);
    context.blobs.summary.blob_tags_removed = tags.dropped.len();
    if plan.path_policy.has_selectors()
        || (cfg!(windows)
            && plan.path_policy.path_compat_policy == crate::pathutil::PathCompatPolicy::Skip)
    {
        for tag in ports.history.tagged_blobs() {
            if !tags.dropped.contains(&tag.name) {
                context.blobs.tagged.insert(tag.oid.clone());
            }
        }
    }
    if let Some(preview) = &mut context.preview {
        for tag in ports.history.tagged_blobs() {
            preview
                .refs
                .insert(String::from_utf8_lossy(&tag.name).into_owned());
        }
    }
    let mut state = ParseState::Idle;
    let mut emitted_marks = HashSet::new();
    // A pure rename never needs a second graph. Only selectors and skipped
    // updates can empty an entire side of a merge under automatic pruning.
    let mut ancestry = (!plan.commit_policy.keep_degenerate
        && !plan.commit_policy.keep_empty
        && (plan.path_policy.has_selectors() || plan.blob_policy.keep_last_small_blob))
        .then(commit::Ancestry::default);
    let mut ref_renames = BTreeSet::new();
    let mut annotated_tag_refs = BTreeSet::new();
    let mut updated_branch_refs = BTreeSet::new();
    let mut branch_reset_targets = Vec::new();
    let mut buffered_tag_resets = Vec::new();
    let mut deferred =
        (ports.history.defer_tips() && output.import.is_some() && output.filtered.is_none())
            .then(DeferredTips::default);
    let mut last_blob_orig_sha: Option<Vec<u8>> = None;
    let mut statistics = RewriteStatistics::default();
    let mut current_line = Vec::with_capacity(8192);
    let mut replay = false;
    let mut done = false;
    let mut needs_done = ports.history.requires_done();

    while !output.broken {
        if !replay && input.read_line(&mut current_line)? == 0 {
            break;
        }
        replay = false;

        if done {
            if current_line == b"\n" {
                continue;
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected input after done",
            ));
        }
        if matches!(state, ParseState::SkippingTagBlock) {
            if state.consumes_tag_data_header(&current_line) {
                input.read_data(&current_line)?;
                state = ParseState::Idle;
            }
            continue;
        }
        if !matches!(state, ParseState::InCommit(_))
            && (tags.skip_tag(&current_line)
                || crate::tag::precheck_duplicate_tag(
                    &current_line,
                    &plan.ref_policy,
                    &annotated_tag_refs,
                ))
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
                            // Git may reuse the same name to construct an
                            // annotated tag of another annotated tag.
                            if ObjectFormat::from_hex(&target).is_some()
                                && target.iter().all(|&b| b == b'0')
                            {
                                annotated_tag_refs.remove(&ref_name);
                                output.write_all(b"reset ")?;
                                output.write_all(&ref_name)?;
                                output.write_all(b"\nfrom ")?;
                                output.write_all(&target)?;
                                output.write_all(b"\n")?;
                                continue;
                            }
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
                        ResetStateKind::PassThrough => {
                            // Custom and remote refs are written directly by
                            // the importer. Keep their mark for later repairs.
                            output.links.tip(
                                &ref_name,
                                commit::parse_from_mark(&current_line).unwrap_or(0),
                            );
                            output.write_all(&current_line)?;
                        }
                    }
                    continue;
                }
                ResetDispatch::ClearTag(name) => {
                    // A reset without "from" clears the importer's current
                    // branch state, even when fast-export is using a tag
                    // name for independent roots. Never defer this reset.
                    output.write_all(b"reset ")?;
                    output.write_all(&name)?;
                    output.write_all(b"\n")?;
                }
                ResetDispatch::Replay => {
                    // The line after the reset header is not `from ...`; fall through
                    // so the Idle dispatcher can classify it (commit/tag/blob/...).
                    // input already recorded this line above, so we continue inline
                    // without reading it a second time.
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
                    // Fast-export may have used this name as a temporary
                    // branch. Its commit mark survives clearing the branch.
                    if let Some(tips) = &mut deferred {
                        let short = current_line[4..].trim_ascii_end();
                        let full = [
                            b"refs/tags/".as_slice(),
                            plan.ref_policy.tag_name(short).as_ref(),
                        ]
                        .concat();
                        if tips.marks.remove(&full).is_some() {
                            clear_import_tip(&mut output, &full)?;
                        }
                    }
                    crate::tag::process_tag_block(
                        &current_line,
                        &mut input,
                        crate::tag::TagProcessContext {
                            output: &mut output,
                            history: ports.history,
                            resets: &mut branch_reset_targets,
                            messages: &plan.message_policy,
                            policy: &plan.ref_policy,
                            annotated_tag_refs: &mut annotated_tag_refs,
                            ref_renames: &mut ref_renames,
                            emitted_marks: &mut emitted_marks,
                        },
                    )?;
                    ParseState::Idle
                } else if current_line.starts_with(b"commit ") {
                    statistics.commits_processed += 1;
                    let hdr =
                        commit::rename_header(&current_line, &plan.ref_policy, &mut ref_renames);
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
                    done = true;
                    ParseState::Idle
                } else if let Some(name) = current_line.strip_prefix(b"reset ") {
                    let name = name.strip_suffix(b"\n").unwrap_or(name);
                    if tags.dropped.contains(name) {
                        // fast-export clears the intermediate tag while
                        // constructing a nested annotation under the same name.
                        let mut from = Vec::new();
                        input.read_line(&mut from)?;
                        if !from
                            .strip_prefix(b"from ")
                            .and_then(|s| s.strip_suffix(b"\n"))
                            .is_some_and(|id| {
                                ObjectFormat::from_hex(id).is_some()
                                    && id.iter().all(|b| *b == b'0')
                            })
                        {
                            return Err(io::Error::other(
                                "unexpected reset for a removed blob tag",
                            ));
                        }
                        state = ParseState::Idle;
                        continue;
                    }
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
                        ParseState::InReset {
                            ref_name: name.to_vec(),
                            kind: ResetStateKind::PassThrough,
                        }
                    }
                } else {
                    needs_done |= current_line == b"feature done\n";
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
                    let size = crate::limits::parse_blob_size(&current_line)?;
                    let oid = last_blob_orig_sha.take();
                    let suppression =
                        context
                            .lookups
                            .suppression(&plan.blob_policy, size, oid.as_deref())?;
                    // An explicit ID deletion takes precedence over skipping
                    // the update, but the object still counts for both rules.
                    if suppression == Some(Suppression::Id) && plan.blob_policy.exceeds_limit(size)
                    {
                        context.blobs.by_size.record(mark, oid.clone());
                    }
                    let rewrite = input.transfer_blob(
                        size,
                        suppression,
                        &plan.blob_policy,
                        &header_lines,
                        &mut output,
                        || artifacts.temporary_blob(),
                    )?;
                    if let Some(id) = &oid {
                        tags.record(id, mark);
                    }
                    context.blobs.record_blob(&rewrite, mark, oid);
                    if let BlobRewrite::Keep { .. } = rewrite {
                        if let Some(mark) = mark {
                            emitted_marks.insert(mark);
                        }
                    }
                    ParseState::Idle
                } else {
                    header_lines.push(current_line.clone());
                    ParseState::InBlob { mark, header_lines }
                }
            }
            ParseState::InCommit(mut commit) => {
                if should_end_commit || current_line == b"\n" {
                    if should_end_commit {
                        // Replay the next object header, but don't mirror it twice.
                        replay = true;
                    }
                    let mark = commit.mark;
                    if let Some(tips) = &mut deferred {
                        tips.record(&commit);
                    }
                    let inherited = context.paths.project_boundary(&mut commit, |event| {
                        record_path_compat_event(&mut context.blobs.summary.path_compat, event);
                    })?;
                    if let Some(preview) = &mut context.preview {
                        preview.inherited_path_changes += inherited;
                    }
                    context.paths.finish(&mut commit)?;
                    let bytes = commit.finish(
                        plan.commit_policy,
                        &emitted_marks,
                        &mut output.links,
                        &mut output.commits.pairs,
                        &mut ancestry,
                    );
                    output.write_all(&bytes)?;
                    if let Some(mark) = mark {
                        emitted_marks.insert(mark);
                    }
                    ParseState::Idle
                } else {
                    context.paths.parent(
                        &current_line,
                        ports.history,
                        &plan.path_policy,
                        &mut |id| context.blobs.removed_path(id),
                    )?;
                    context.push(&mut commit, &current_line, &mut input, &mut output)?;
                    ParseState::InCommit(commit)
                }
            }
            ParseState::SkippingTagBlock => unreachable!(),
        };
    }

    // A size provider may fail on exit after returning a valid final row.
    // Never send the importer's completion command until it has succeeded.
    // A broken importer takes precedence and is diagnosed by session.finish.
    if !output.broken {
        if (needs_done && !done)
            || matches!(
                state,
                ParseState::InBlob { .. } | ParseState::SkippingTagBlock
            )
        {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete fast-export stream, missing done or object data",
            ));
        }
        context.lookups.sizes.finish()?;
        if let Some(lookup) = output.abbreviations.take() {
            lookup.finish()?;
        }
        context
            .paths
            .validate_inherited(ports.history, &plan.blob_policy)?;
        tags.finish(crate::tagged_blobs::TagOutput {
            history: ports.history,
            artifacts,
            policy: &plan.blob_policy,
            refs: &plan.ref_policy,
            output: &mut output,
            marks: &mut emitted_marks,
            modified: &mut context.blobs.modified_marks,
            renames: &mut ref_renames,
            resets: &mut branch_reset_targets,
        })?;
    }
    if let Some(tips) = deferred {
        tips.finish(
            &mut output,
            &mut branch_reset_targets,
            &buffered_tag_resets,
            &annotated_tag_refs,
        )?;
    }
    // The first eligible reset wins, as in flush_lightweight_tag_resets.
    for (name, from) in buffered_tag_resets.iter().rev() {
        if !annotated_tag_refs.contains(name) {
            output
                .links
                .tip(name, commit::parse_from_mark(from).unwrap_or(0));
        }
    }
    crate::tag::flush_lightweight_tag_resets(
        &mut buffered_tag_resets,
        &annotated_tag_refs,
        &mut output,
    )?;
    if done {
        output.write_all(b"done\n")?;
    }
    if let Some(ids) = context.blobs.reported_ids.take() {
        statistics.blobs_processed = ids.sha1.len() + ids.sha256.len();
    }
    let summary = context.blobs.finish();
    let mut excluded_blobs = context.blobs.by_id.ids;
    excluded_blobs.extend(context.blobs.by_size.ids);
    let mut warnings = Vec::new();
    if !context.blobs.removed_tagged.is_empty() {
        if plan.scope.sensitive {
            if !plan.blob_policy.has_replacements() {
                return Err(io::Error::other("a selected tag points to a blob removed by path. Use --strip-blobs-with-ids or --replace-text to remove the original content"));
            }
            // A rule might not match, or replace a value with itself. Check
            // the exact original IDs against the proposed tips after import.
            excluded_blobs.extend(context.blobs.removed_tagged);
        } else {
            (ports.events)(crate::ports::RewriteEvent::PathBlobTags);
            warnings.push(RewriteWarning::PathBlobTags);
        }
    }
    if let Some(preview) = &mut context.preview {
        let policy = &plan.path_policy;
        preview.matched = if policy.invert_paths && policy.has_selectors() {
            preview.total - preview.selected
        } else {
            preview.selected
        };
    }
    Ok(StreamOutcome {
        result: RewriteResult {
            preview: context.preview,
            statistics,
            summary,
            warnings,
            ..RewriteResult::default()
        },
        changes: RefChanges {
            links: output.links,
            dropped_tags: tags.dropped,
            excluded_blobs,
            inherited: context.blobs.inherited,
            modified_blobs: context.blobs.modified_marks,
            ref_renames,
            commit_pairs: output.commits.pairs,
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
