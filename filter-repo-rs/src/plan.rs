//! Validated rewrite intent and pure path policy primitives.
//!
//! The command-line `Options` type is kept as a compatibility DTO.  The
//! application layer consumes the smaller, validated types in this module so
//! policy code does not need to know about argument parsing or Git processes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use regex::bytes::Regex;

use crate::blob::BlobPolicy;
pub(crate) use crate::identity::DatePolicy;
use crate::identity::IdentityPolicy;
use crate::message::MessagePolicy;
use crate::pathutil::PathCompatPolicy;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RefScope {
    pub refs: Vec<String>,
    pub partial: bool,
    pub sensitive: bool,
    pub no_fetch: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SafetyPolicy {
    pub force: bool,
    pub enforce_sanity: bool,
    pub dry_run: bool,
    pub backup: bool,
    pub reset: bool,
    pub cleanup: CleanupPolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CleanupPolicy {
    None,
    Standard,
    Aggressive,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OutputPolicy {
    pub quiet: bool,
    pub write_report: bool,
    pub write_report_json: bool,
    pub dump_streams: bool,
    pub preview_json: bool,
    pub debug_mode: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct PathPolicy {
    pub paths: Vec<Vec<u8>>,
    pub path_globs: Vec<Vec<u8>>,
    pub path_regexes: Vec<Regex>,
    pub invert_paths: bool,
    pub path_renames: Vec<(Vec<u8>, Vec<u8>)>,
    pub path_compat_policy: PathCompatPolicy,
}

impl PathPolicy {
    pub(crate) fn matches(&self, path: &[u8]) -> bool {
        (!self.paths.is_empty() && self.paths.iter().any(|prefix| path.starts_with(prefix)))
            || (!self.path_globs.is_empty()
                && self
                    .path_globs
                    .iter()
                    .any(|glob| crate::pathutil::glob_match_bytes(glob, path)))
            || (!self.path_regexes.is_empty()
                && self.path_regexes.iter().any(|regex| regex.is_match(path)))
    }

    pub(crate) fn has_selectors(&self) -> bool {
        !self.paths.is_empty() || !self.path_globs.is_empty() || !self.path_regexes.is_empty()
    }

    pub(crate) fn should_keep(&self, paths: &[&[u8]]) -> bool {
        !self.has_selectors()
            || (self.invert_paths ^ paths.iter().copied().any(|path| self.matches(path)))
    }

    pub(crate) fn rewrite(&self, mut path: Vec<u8>) -> Vec<u8> {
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
pub(crate) struct RefPolicy {
    pub tag_rename: Option<(Vec<u8>, Vec<u8>)>,
    pub branch_rename: Option<(Vec<u8>, Vec<u8>)>,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct CommitPolicy {
    pub keep_empty: bool,
    pub keep_degenerate: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ExportPolicy {
    pub date_order: bool,
    pub no_data: bool,
    pub quotepath: bool,
    pub reencode: bool,
    pub require_reencode: bool,
    pub mark_tags: bool,
    pub require_mark_tags: bool,
}

pub(crate) struct RewritePlan {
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RewriteStatistics {
    pub commits_processed: usize,
    pub blobs_processed: usize,
    pub refs_rewritten: usize,
}

/// Imported object IDs are shared with the marks index during resolution.
pub(crate) type TargetMarks = HashMap<u32, Arc<[u8]>>;
/// Preserve stream order. A missing destination denotes a pruned commit.
pub(crate) type CommitMap = Vec<(Vec<u8>, Option<Arc<[u8]>>)>;
pub(crate) type RefMap = BTreeSet<(Vec<u8>, Vec<u8>)>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RewriteResult {
    pub commit_map: CommitMap,
    pub ref_map: RefMap,
    pub statistics: RewriteStatistics,
    pub summary: StreamSummary,
    pub preview: Option<Preview>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct PathCompatStats {
    pub policy: String,
    pub sanitized: usize,
    pub skipped: usize,
    pub sanitized_samples: Vec<String>,
    pub skipped_samples: Vec<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct StreamSummary {
    pub stripped_by_size: usize,
    pub stripped_by_sha: usize,
    pub modified: usize,
    pub size_samples: Vec<Vec<u8>>,
    pub sha_samples: Vec<Vec<u8>>,
    pub modified_samples: Vec<Vec<u8>>,
    pub path_compat: PathCompatStats,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Preview {
    pub refs: BTreeSet<String>,
    pub total: usize,
    pub selected: usize,
}

/// The importer writes the final object IDs only when it exits. Keep marks
/// and pending ref changes separate from committed repository state.
#[derive(Default)]
pub(crate) struct RefChanges {
    pub ref_renames: RefMap,
    pub commit_pairs: Vec<(Vec<u8>, Option<u32>)>,
    pub updated_branch_refs: BTreeSet<Vec<u8>>,
    pub branch_reset_targets: Vec<(Vec<u8>, Vec<u8>)>,
}

pub(crate) type RefSnapshot = HashMap<String, String>;

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct RefUpdates {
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
}
