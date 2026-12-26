//! Validated rewrite intent and pure path policy primitives.
//!
//! The command-line `Options` type is kept as a compatibility DTO.  The
//! application layer consumes the smaller, validated types in this module so
//! policy code does not need to know about argument parsing or Git processes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use regex::bytes::Regex;

pub use crate::blob::BlobPolicy;
pub use crate::identity::{DatePolicy, IdentityPolicy};
pub use crate::message::MessagePolicy;
use crate::pathutil::PathCompatPolicy;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefScope {
    pub refs: Vec<String>,
    pub partial: bool,
    pub sensitive: bool,
    pub no_fetch: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafetyPolicy {
    pub force: bool,
    pub enforce_sanity: bool,
    pub dry_run: bool,
    pub backup: bool,
    pub reset: bool,
    pub cleanup: CleanupPolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupPolicy {
    None,
    Standard,
    Aggressive,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutputPolicy {
    pub quiet: bool,
    pub write_report: bool,
    pub write_report_json: bool,
    pub dump_streams: bool,
    pub preview_json: bool,
    pub debug_mode: bool,
}

#[derive(Debug, Clone, Default)]
pub struct PathPolicy {
    pub paths: Vec<Vec<u8>>,
    pub path_globs: Vec<Vec<u8>>,
    pub path_regexes: Vec<Regex>,
    pub invert_paths: bool,
    pub path_renames: Vec<(Vec<u8>, Vec<u8>)>,
    pub path_compat_policy: PathCompatPolicy,
}

impl PathPolicy {
    pub fn matches(&self, path: &[u8]) -> bool {
        (!self.paths.is_empty() && self.paths.iter().any(|prefix| path.starts_with(prefix)))
            || (!self.path_globs.is_empty()
                && self
                    .path_globs
                    .iter()
                    .any(|glob| crate::pathutil::glob_match_bytes(glob, path)))
            || (!self.path_regexes.is_empty()
                && self.path_regexes.iter().any(|regex| regex.is_match(path)))
    }

    pub fn has_selectors(&self) -> bool {
        !self.paths.is_empty() || !self.path_globs.is_empty() || !self.path_regexes.is_empty()
    }

    pub(crate) fn should_keep(&self, paths: &[&[u8]]) -> bool {
        !self.has_selectors()
            || (self.invert_paths ^ paths.iter().copied().any(|path| self.matches(path)))
    }

    pub fn rewrite(&self, mut path: Vec<u8>) -> Vec<u8> {
        for (old, new_) in &self.path_renames {
            if path.starts_with(old) {
                let mut rewritten = new_.clone();
                rewritten.extend_from_slice(&path[old.len()..]);
                path = rewritten;
            }
        }
        path
    }

    pub(crate) fn can_passthrough(&self) -> bool {
        self.path_compat_policy == PathCompatPolicy::Sanitize
            && self.paths.is_empty()
            && self.path_globs.is_empty()
            && self.path_regexes.is_empty()
            && self.path_renames.is_empty()
    }
}

#[derive(Debug, Clone, Default)]
pub struct RefPolicy {
    pub tag_rename: Option<(Vec<u8>, Vec<u8>)>,
    pub branch_rename: Option<(Vec<u8>, Vec<u8>)>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CommitPolicy {
    pub keep_empty: bool,
    pub preserve_original_empty: bool,
    pub keep_degenerate: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ExportPolicy {
    pub date_order: bool,
    pub no_data: bool,
    pub quotepath: bool,
    pub reencode: bool,
    pub require_reencode: bool,
    pub mark_tags: bool,
    pub require_mark_tags: bool,
}

pub struct RewritePlan {
    pub scope: RefScope,
    pub path_policy: PathPolicy,
    pub ref_policy: RefPolicy,
    pub commit_policy: CommitPolicy,
    pub date_policy: DatePolicy,
    pub blob_policy: BlobPolicy,
    pub message_policy: MessagePolicy,
    pub identity_policy: IdentityPolicy,
    pub export: ExportPolicy,
    pub safety_policy: SafetyPolicy,
    pub output_policy: OutputPolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanValidationError {
    EmptyRefs,
    EmptyRefName,
    PreviewRequiresDryRun,
    UnsafeSizeFallback,
}

impl fmt::Display for PlanValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::EmptyRefs => "rewrite plan requires at least one ref",
            Self::EmptyRefName => "rewrite plan contains an empty ref",
            Self::PreviewRequiresDryRun => "selector preview requires dry-run filter mode",
            Self::UnsafeSizeFallback => {
                "keeping the previous blob requires a size limit and a non-sensitive rewrite"
            }
        })
    }
}

impl std::error::Error for PlanValidationError {}

impl RewritePlan {
    pub(crate) fn validate_blob_policy(&self) -> Result<(), PlanValidationError> {
        if self.blob_policy.keep_last_small_blob
            && (self.scope.sensitive || self.blob_policy.max_size.is_none())
        {
            return Err(PlanValidationError::UnsafeSizeFallback);
        }
        Ok(())
    }
}

/// A plan that has passed domain-level invariants and can cross the
/// compatibility façade into the application layer.
pub struct ValidatedRewritePlan(RewritePlan, bool);

impl ValidatedRewritePlan {
    pub fn new(plan: RewritePlan) -> Result<Self, PlanValidationError> {
        Self::new_with_policy_state(plan, false)
    }

    pub fn new_with_policies_prepared(plan: RewritePlan) -> Result<Self, PlanValidationError> {
        Self::new_with_policy_state(plan, true)
    }

    fn new_with_policy_state(
        plan: RewritePlan,
        policies_prepared: bool,
    ) -> Result<Self, PlanValidationError> {
        if plan.scope.refs.is_empty() {
            return Err(PlanValidationError::EmptyRefs);
        }
        if plan.scope.refs.iter().any(String::is_empty) {
            return Err(PlanValidationError::EmptyRefName);
        }
        if plan.output_policy.preview_json && !plan.safety_policy.dry_run {
            return Err(PlanValidationError::PreviewRequiresDryRun);
        }
        plan.validate_blob_policy()?;
        Ok(Self(plan, policies_prepared))
    }

    pub fn as_plan(&self) -> &RewritePlan {
        &self.0
    }

    pub fn into_inner(self) -> RewritePlan {
        self.0
    }

    pub fn policies_prepared(&self) -> bool {
        self.1
    }
}

impl AsRef<RewritePlan> for ValidatedRewritePlan {
    fn as_ref(&self) -> &RewritePlan {
        self.as_plan()
    }
}

impl Deref for ValidatedRewritePlan {
    type Target = RewritePlan;

    fn deref(&self) -> &Self::Target {
        self.as_plan()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RewriteStatistics {
    pub commits_processed: usize,
    pub blobs_processed: usize,
    pub refs_rewritten: usize,
}

/// Warnings produced by the rewrite use case. Adapters may render these as
/// text, while library callers can inspect the stable structured values.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RewriteWarning {
    PartialSensitive,
    MissingOrigin,
    PathBlobTags,
    DroppedBlobTags(usize),
    Signature(SignatureWarning),
    DumpStreams,
    BlobSizeFallback,
    PathCompatibility,
}

/// Metadata stripped by the exporter, or a limit on its ability to detect it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureWarning {
    Commits,
    Tags,
    EmbeddedMergeTags,
    CommitCheckUnavailable,
}

impl RewriteWarning {
    /// Stable identifier shared with the JSON report. No repository data
    /// or external diagnostic is included in the code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::PartialSensitive => "partial_sensitive",
            Self::MissingOrigin => "missing_origin",
            Self::PathBlobTags => "path_blob_tags",
            Self::DroppedBlobTags(_) => "dropped_blob_tags",
            Self::Signature(SignatureWarning::Commits) => "commit_signatures",
            Self::Signature(SignatureWarning::Tags) => "tag_signatures",
            Self::Signature(SignatureWarning::EmbeddedMergeTags) => "embedded_merge_tags",
            Self::Signature(SignatureWarning::CommitCheckUnavailable) => {
                "commit_signature_check_unavailable"
            }
            Self::DumpStreams => "dump_streams",
            Self::BlobSizeFallback => "blob_size_fallback",
            Self::PathCompatibility => "path_compatibility",
        }
    }
}

/// One contiguous record per validated mark. The numeric mark is never
/// used to size the index: a sparse file containing u32::MAX is still small.
#[derive(Debug, Clone)]
pub struct TargetMarks(Arc<MarkRows>);

#[derive(Debug)]
enum MarkRows {
    Sha1(Vec<(u32, [u8; 40])>),
    Sha256(Vec<(u32, [u8; 64])>),
}

impl Default for TargetMarks {
    fn default() -> Self {
        Self(Arc::new(MarkRows::Sha1(Vec::new())))
    }
}

impl TargetMarks {
    pub fn sha1(mut rows: Vec<(u32, [u8; 40])>) -> Option<Self> {
        sort_unique(&mut rows)?;
        Some(Self(Arc::new(MarkRows::Sha1(rows))))
    }

    pub fn sha256(mut rows: Vec<(u32, [u8; 64])>) -> Option<Self> {
        sort_unique(&mut rows)?;
        Some(Self(Arc::new(MarkRows::Sha256(rows))))
    }

    pub fn get(&self, number: &u32) -> Option<&[u8]> {
        match &*self.0 {
            MarkRows::Sha1(rows) => lookup_mark(rows, *number),
            MarkRows::Sha256(rows) => lookup_mark(rows, *number),
        }
    }
}

fn sort_unique<const N: usize>(rows: &mut [(u32, [u8; N])]) -> Option<()> {
    // Git normally writes marks in increasing order. Other producers may
    // emit them out of order, but duplicates always signal a corrupt index.
    if !rows.is_sorted_by_key(|(number, _)| *number) {
        rows.sort_unstable_by_key(|(number, _)| *number);
    }
    (!rows.windows(2).any(|pair| pair[0].0 == pair[1].0)).then_some(())
}

fn lookup_mark<const N: usize>(rows: &[(u32, [u8; N])], number: u32) -> Option<&[u8]> {
    // Fast path for the dense, 1-based mark IDs of an unpruned export.
    let index = number.checked_sub(1)? as usize;
    if let Some((n, id)) = rows.get(index) {
        if *n == number {
            return Some(id);
        }
    }
    let found = rows.binary_search_by_key(&number, |(n, _)| *n).ok()?;
    Some(&rows[found].1)
}

/// Original object IDs and optional import marks in export order, including
/// pruned commits. IDs share a byte buffer instead of a heap allocation per row.
#[derive(Clone, Debug, Default)]
pub struct CommitRecords {
    ids: Vec<u8>,
    ends: Vec<(usize, Option<u32>)>,
}

impl CommitRecords {
    pub(crate) fn push(&mut self, id: &[u8], mark: Option<u32>) {
        self.ids.extend_from_slice(id);
        self.ends.push((self.ids.len(), mark));
    }

    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<(&[u8], Option<u32>)> {
        let &(end, mark) = self.ends.get(index)?;
        let start = if index == 0 {
            0
        } else {
            self.ends[index - 1].0
        };
        Some((&self.ids[start..end], mark))
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&[u8], Option<u32>)> + Clone {
        (0..self.len()).map(|index| self.get(index).expect("in-bounds commit record"))
    }
}

/// Keep stream order and reuse the pending entries and mark table directly.
/// A missing destination denotes a pruned commit.
#[derive(Debug, Clone, Default)]
pub struct CommitMap {
    entries: CommitRecords,
    marks: TargetMarks,
}

impl CommitMap {
    pub fn from_marks(entries: Vec<(Vec<u8>, Option<u32>)>, marks: &TargetMarks) -> Option<Self> {
        let mut records = CommitRecords::default();
        for (id, mark) in entries {
            records.push(&id, mark);
        }
        Self::from_records(records, marks)
    }

    pub(crate) fn from_records(entries: CommitRecords, marks: &TargetMarks) -> Option<Self> {
        if entries
            .iter()
            .filter_map(|(_, mark)| mark)
            .any(|mark| marks.get(&mark).is_none())
        {
            return None;
        }
        Some(Self {
            entries,
            marks: marks.clone(),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&[u8], Option<&[u8]>)> {
        self.entries
            .iter()
            .map(|(old, mark)| (old, mark.and_then(|n| self.marks.get(&n))))
    }
}

impl PartialEq for CommitMap {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl Eq for CommitMap {}

pub type RefMap = BTreeSet<(Vec<u8>, Vec<u8>)>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RewriteResult {
    pub commit_map: CommitMap,
    pub ref_map: RefMap,
    pub statistics: RewriteStatistics,
    pub summary: StreamSummary,
    pub preview: Option<Preview>,
    pub warnings: Vec<RewriteWarning>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PathCompatStats {
    pub policy: String,
    pub sanitized: usize,
    pub skipped: usize,
    pub sanitized_samples: Vec<String>,
    pub skipped_samples: Vec<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StreamSummary {
    pub blob_tags_removed: usize,
    pub stripped_by_size: usize,
    /// File updates skipped by size, including new files with no previous entry.
    pub oversize_updates_skipped: usize,
    pub stripped_by_sha: usize,
    pub modified: usize,
    /// Original repository path bytes before renaming. An object may match both filters.
    pub size_samples: Vec<Vec<u8>>,
    /// Original paths selected for removal by object ID.
    pub sha_samples: Vec<Vec<u8>>,
    /// Original paths whose contents changed through text replacement.
    pub modified_samples: Vec<Vec<u8>>,
    pub path_compat: PathCompatStats,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Preview {
    pub refs: BTreeSet<String>,
    pub total: usize,
    /// File changes matching the selectors before inversion.
    pub matched: usize,
    /// File changes kept after inversion, before applying blob filters.
    pub selected: usize,
    /// Inherited entries projected without a file-change record at a range boundary.
    pub inherited_path_changes: usize,
}

/// The importer writes the final object IDs only when it exits. Keep marks
/// and pending ref changes separate from committed repository state.
#[derive(Default)]
pub(crate) struct RefChanges {
    pub links: ImportLinks,
    pub dropped_tags: BTreeSet<Vec<u8>>,
    pub inherited: std::collections::HashSet<Vec<u8>>,
    pub excluded_blobs: std::collections::HashSet<Vec<u8>>,
    pub modified_blobs: HashMap<u32, Option<Vec<u8>>>,
    pub ref_renames: RefMap,
    pub commit_pairs: CommitRecords,
    pub updated_branch_refs: BTreeSet<Vec<u8>>,
    pub branch_reset_targets: Vec<(Vec<u8>, Vec<u8>)>,
}

pub type RefSnapshot = HashMap<String, String>;
pub type MessageReferences = HashMap<u32, Vec<crate::message::MessageReference>>;

/// Links as actually emitted to the importer, after pruning and alias
/// resolution. Two independent marks can temporarily name identical bytes.
/// A zero edge denotes a raw external object, never a mark to translate.
#[derive(Default)]
pub struct ImportLinks {
    pub messages: MessageReferences,
    pub tags: Vec<(u32, u32)>,
    pub tips: HashMap<Vec<u8>, u32>,
    pub aliases: HashMap<u32, u32>,
    pub(crate) parents: Vec<u32>,
    pub(crate) ends: Vec<usize>,
}

impl ImportLinks {
    pub fn parents_of(&self, index: usize) -> Option<&[u32]> {
        let start = if index == 0 {
            0
        } else {
            *self.ends.get(index - 1)?
        };
        self.parents.get(start..*self.ends.get(index)?)
    }

    pub(crate) fn tip(&mut self, name: &[u8], mark: u32) {
        if let Some(current) = self.tips.get_mut(name) {
            *current = mark;
        } else {
            self.tips.insert(name.to_vec(), mark);
        }
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct RefUpdates {
    pub set: BTreeMap<Vec<u8>, Vec<u8>>,
    pub delete: Vec<Vec<u8>>,
}

/// A full rewrite of all refs for tests that exercise the engine directly.
#[cfg(test)]
impl RewritePlan {
    pub(crate) fn for_test() -> Self {
        Self {
            scope: RefScope {
                refs: vec!["--all".into()],
                partial: false,
                sensitive: false,
                no_fetch: false,
            },
            safety_policy: SafetyPolicy {
                force: false,
                enforce_sanity: true,
                dry_run: false,
                backup: false,
                reset: true,
                cleanup: CleanupPolicy::None,
            },
            output_policy: OutputPolicy::default(),
            path_policy: PathPolicy::default(),
            ref_policy: RefPolicy::default(),
            commit_policy: CommitPolicy::default(),
            date_policy: DatePolicy::Preserve,
            blob_policy: BlobPolicy::default(),
            message_policy: MessagePolicy::default(),
            identity_policy: IdentityPolicy::default(),
            export: ExportPolicy {
                reencode: true,
                quotepath: true,
                mark_tags: true,
                ..Default::default()
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_path_policy_matches_prefix_and_rewrites_path() {
        let policy = PathPolicy {
            paths: vec![b"src/".to_vec()],
            path_globs: Vec::new(),
            path_regexes: Vec::new(),
            invert_paths: false,
            path_renames: vec![(b"src/".to_vec(), b"app/".to_vec())],
            path_compat_policy: PathCompatPolicy::default(),
        };
        assert!(policy.matches(b"src/main.rs"));
        assert!(!policy.matches(b"docs/main.rs"));
        assert!(policy.should_keep(&[b"src/main.rs"]));
        assert_eq!(policy.rewrite(b"src/main.rs".to_vec()), b"app/main.rs");
    }

    #[test]
    fn rewrite_plan_preserves_scope_and_safety_intent() {
        let mut plan = RewritePlan::for_test();
        plan.scope.refs = vec!["refs/heads/main".to_string()];
        plan.scope.partial = true;
        plan.safety_policy.force = true;
        plan.safety_policy.dry_run = true;
        assert_eq!(plan.scope.refs, vec!["refs/heads/main"]);
        assert!(plan.scope.partial);
        assert!(plan.safety_policy.dry_run);
        assert!(plan.safety_policy.force);
    }

    #[test]
    fn validated_plan_rejects_empty_refs_and_preview_without_dry_run() {
        let mut plan = RewritePlan::for_test();
        plan.scope.refs.clear();
        assert!(matches!(
            ValidatedRewritePlan::new(plan),
            Err(PlanValidationError::EmptyRefs)
        ));

        let mut plan = RewritePlan::for_test();
        plan.output_policy.preview_json = true;
        assert!(matches!(
            ValidatedRewritePlan::new(plan),
            Err(PlanValidationError::PreviewRequiresDryRun)
        ));
    }
}
