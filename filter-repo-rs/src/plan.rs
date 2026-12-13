//! Validated rewrite intent and pure path policy primitives.
//!
//! The command-line `Options` type is kept as a compatibility DTO.  The
//! application layer consumes the smaller, validated types in this module so
//! policy code does not need to know about argument parsing or Git processes.

use regex::bytes::Regex;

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
    pub backup_path: Option<std::path::PathBuf>,
    pub cleanup: CleanupPolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CleanupPolicy {
    None,
    Standard,
    Aggressive,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OutputPolicy {
    pub quiet: bool,
    pub write_report: bool,
    pub write_report_json: bool,
    pub dump_streams: bool,
    pub preview_json: bool,
    pub debug_mode: bool,
    pub path_compat_policy: PathCompatPolicy,
}

#[derive(Debug, Clone)]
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

#[derive(Debug, Clone)]
pub(crate) struct RewritePlan {
    pub scope: RefScope,
    pub path_policy: PathPolicy,
    pub safety_policy: SafetyPolicy,
    pub output_policy: OutputPolicy,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RewriteStatistics {
    pub commits_processed: usize,
    pub blobs_processed: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RewriteResult {
    pub statistics: RewriteStatistics,
    pub preview: Option<crate::preview::Preview>,
    pub warnings: Vec<String>,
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
        let plan = RewritePlan {
            scope: RefScope {
                refs: vec!["refs/heads/main".to_string()],
                partial: true,
                sensitive: false,
                no_fetch: false,
            },
            path_policy: PathPolicy {
                paths: Vec::new(),
                path_globs: Vec::new(),
                path_regexes: Vec::new(),
                invert_paths: false,
                path_renames: Vec::new(),
                path_compat_policy: PathCompatPolicy::default(),
            },
            safety_policy: SafetyPolicy {
                force: true,
                enforce_sanity: true,
                dry_run: true,
                backup: false,
                backup_path: None,
                cleanup: CleanupPolicy::None,
            },
            output_policy: OutputPolicy {
                quiet: false,
                write_report: false,
                write_report_json: false,
                dump_streams: false,
                preview_json: false,
                debug_mode: false,
                path_compat_policy: PathCompatPolicy::default(),
            },
        };
        assert_eq!(plan.scope.refs, vec!["refs/heads/main"]);
        assert!(plan.scope.partial);
        assert!(plan.safety_policy.dry_run);
        assert!(plan.safety_policy.force);
    }
}
