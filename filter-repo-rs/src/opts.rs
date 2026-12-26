//! Public compatibility options and conversion into internal execution plans.
mod cli;
mod config;
mod help;
mod parser;
mod values;
mod warnings;

pub use cli::{parse_args, parse_args_with_policy};
pub use help::{print_help, print_version};
pub(crate) use values::parse_size_bytes;

use regex::bytes::Regex;
use std::path::PathBuf;

use crate::error::FilterRepoError;
use crate::gitutil::GitCapabilities;
use crate::pathutil::{normalize_path_bytes, PathCompatPolicy};
use crate::plan::PlanInputs;
use crate::rules::RuleFiles;
use crate::ValidatedRewritePlan;
use filter_repo_core::plan::{
    CleanupPolicy, CommitPolicy, DatePolicy, ExportPolicy, OutputPolicy, PathPolicy, RefPolicy,
    RefScope, SafetyPolicy,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupMode {
    None,
    Standard,
    Aggressive,
}

impl From<CleanupMode> for CleanupPolicy {
    fn from(value: CleanupMode) -> Self {
        match value {
            CleanupMode::None => CleanupPolicy::None,
            CleanupMode::Standard => CleanupPolicy::Standard,
            CleanupMode::Aggressive => CleanupPolicy::Aggressive,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Filter,
    Analyze,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PruneMode {
    Always,
    Auto,
    Never,
}

/// How to handle a file update exceeding [`Options::max_blob_size`].
/// Explicit blob ID exclusions always remove the path.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum OversizePolicy {
    /// Delete the path when an update exceeds the limit.
    #[default]
    Delete,
    /// Skip the update, keeping the rewritten first parent's version if present.
    /// This can leave earlier content reachable and is forbidden in sensitive mode.
    KeepLastSmallBlob,
}

pub use filter_repo_core::analyze::AnalyzeThresholds;

#[derive(Debug, Clone)]
pub struct AnalyzeConfig {
    pub json: bool,
    pub top: usize,
    pub thresholds: AnalyzeThresholds,
}

impl Default for AnalyzeConfig {
    fn default() -> Self {
        Self {
            json: false,
            top: 10,
            thresholds: AnalyzeThresholds::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    /// Repository to read. Both repository paths default independently to `.`.
    pub source: PathBuf,
    /// Repository to update. Set both paths to the same clone for an
    /// in-place rewrite outside the current directory.
    pub target: PathBuf,
    /// Revisions to export. Any selection other than the default `["--all"]`
    /// implies a partial rewrite, skipping origin migration and removal.
    /// Set `partial` explicitly for the equivalent of CLI `--refs --all`.
    pub refs: Vec<String>,
    pub date_order: bool,
    pub no_data: bool,
    pub quiet: bool,
    pub reset: bool,
    pub replace_message_file: Option<PathBuf>,
    pub replace_text_file: Option<PathBuf>,
    // Author/committer rewriting
    pub mailmap_file: Option<PathBuf>,
    pub author_rewrite_file: Option<PathBuf>,
    pub committer_rewrite_file: Option<PathBuf>,
    pub email_rewrite_file: Option<PathBuf>,
    pub paths: Vec<Vec<u8>>,
    pub invert_paths: bool,
    pub path_globs: Vec<Vec<u8>>,
    pub path_regexes: Vec<Regex>,
    pub path_renames: Vec<(Vec<u8>, Vec<u8>)>,
    pub tag_rename: Option<(Vec<u8>, Vec<u8>)>,
    pub branch_rename: Option<(Vec<u8>, Vec<u8>)>,
    pub max_blob_size: Option<usize>,
    pub strip_blobs_with_ids: Option<PathBuf>,
    pub write_report: bool,
    pub write_report_json: bool,
    /// Explicit opt-in: both streams can contain unredacted history.
    pub dump_streams: bool,
    pub path_compat_policy: PathCompatPolicy,
    pub cleanup: CleanupMode,
    pub reencode: bool,
    pub reencode_requested: Option<bool>,
    pub quotepath: bool,
    pub mark_tags: bool,
    pub mark_tags_requested: Option<bool>,
    pub fe_stream_override: Option<PathBuf>,
    pub force: bool,
    pub enforce_sanity: bool,
    /// Preview without importing history, backing up, fetching or cleaning up.
    pub dry_run: bool,
    /// With `dry_run`, collect selector counts in [`crate::RewriteResult::preview`].
    /// Only the CLI renders the preview as JSON.
    pub preview_json: bool,
    pub detect_secrets: bool,
    pub detect_patterns: Vec<String>,
    pub partial: bool,
    pub sensitive: bool,
    pub no_fetch: bool,
    pub backup: bool,
    /// Optional bundle destination relative to the source unless absolute.
    /// Set `backup` to enable creation.
    pub backup_path: Option<PathBuf>,
    pub mode: Mode,
    pub analyze: AnalyzeConfig,
    pub debug_mode: bool,
    pub git_caps: GitCapabilities,
    // Pruning & merge behavior
    pub prune_empty: PruneMode,
    pub prune_degenerate: PruneMode,
    pub no_ff: bool,
    pub date_shift: Option<i64>,
    pub date_set: Option<i64>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            source: PathBuf::from("."),
            target: PathBuf::from("."),
            refs: vec!["--all".to_string()],
            date_order: false,
            no_data: false,
            quiet: false,
            reset: true,
            replace_message_file: None,
            replace_text_file: None,
            mailmap_file: None,
            author_rewrite_file: None,
            committer_rewrite_file: None,
            email_rewrite_file: None,
            paths: Vec::new(),
            invert_paths: false,
            path_globs: Vec::new(),
            path_regexes: Vec::new(),
            path_renames: Vec::new(),
            tag_rename: None,
            branch_rename: None,
            max_blob_size: None,
            strip_blobs_with_ids: None,
            write_report: false,
            write_report_json: false,
            dump_streams: false,
            path_compat_policy: PathCompatPolicy::default(),
            cleanup: CleanupMode::None,
            reencode: true,
            reencode_requested: None,
            quotepath: true,
            mark_tags: true,
            mark_tags_requested: None,
            fe_stream_override: None,
            force: false,
            enforce_sanity: true,
            dry_run: false,
            preview_json: false,
            detect_secrets: false,
            detect_patterns: Vec::new(),
            partial: false,
            sensitive: false,
            no_fetch: false,
            backup: false,
            backup_path: None,
            mode: Mode::Filter,
            analyze: AnalyzeConfig::default(),
            debug_mode: false,
            git_caps: GitCapabilities::default(),
            prune_empty: PruneMode::Auto,
            prune_degenerate: PruneMode::Auto,
            no_ff: false,
            date_shift: None,
            date_set: None,
        }
    }
}

fn guard_debug(flag: &str, debug_mode: bool) -> Result<(), FilterRepoError> {
    if !debug_mode {
        return Err(FilterRepoError::invalid_options(format!(
            "{flag} is gated behind debug mode. Set FRRS_DEBUG=1 or pass --debug-mode to access debug-only flags."
        )));
    }
    Ok(())
}

fn validate_options(opts: &Options, oversize: OversizePolicy) -> Result<(), FilterRepoError> {
    opts.validate_blob_inputs(oversize)?;
    if opts.fe_stream_override.is_some() {
        guard_debug("--fe_stream_override", opts.debug_mode)?;
    }
    if opts.refs.is_empty() || opts.refs.iter().any(|r| !valid_ref_argument(r)) {
        return Err(FilterRepoError::invalid_options(
            "expected at least one non-empty ref or --all",
        ));
    }
    if !opts.detect_secrets && !opts.detect_patterns.is_empty() {
        return Err(FilterRepoError::invalid_options(
            "--detect-pattern requires --detect-secrets",
        ));
    }

    if let Some(max) = opts.max_blob_size {
        if max == 0 || max == usize::MAX {
            return Err(FilterRepoError::invalid_options(
                "max-blob-size must be greater than zero and smaller than usize::MAX",
            ));
        }
    }

    const MAX_PATH_BYTES: usize = 4096;
    for entry in &opts.paths {
        if entry.len() > MAX_PATH_BYTES {
            return Err(FilterRepoError::invalid_options(
                "path filter entries exceed supported length",
            ));
        }
    }

    for (old, new_) in &opts.path_renames {
        if old.len() > MAX_PATH_BYTES || new_.len() > MAX_PATH_BYTES {
            return Err(FilterRepoError::invalid_options(
                "path rename entries exceed supported length",
            ));
        }
    }

    Ok(())
}

impl Options {
    // Direct library callers can select revisions without going through
    // the CLI parser. Only the default all-refs scope may be full.
    fn is_partial_rewrite(&self) -> bool {
        self.partial || self.refs != ["--all"]
    }

    // Detection always traverses all reachable local objects. Refusing
    // selectors here also covers library callers that bypass the CLI.
    pub(crate) fn validate_detection(&self) -> Result<(), FilterRepoError> {
        self.validate_detection_with_policy(OversizePolicy::Delete)
    }

    fn validate_detection_with_policy(
        &self,
        oversize: OversizePolicy,
    ) -> Result<(), FilterRepoError> {
        if self.sensitive {
            return Err(FilterRepoError::invalid_options(
                "--detect-secrets scans local history only and never fetches remote refs. Use --sensitive separately when rewriting.",
            ));
        }
        if self.backup || self.backup_path.is_some() {
            return Err(FilterRepoError::invalid_options(
                "--detect-secrets does not create backups. Use --backup and --backup-path when rewriting.",
            ));
        }
        if self.is_partial_rewrite()
            || !self.paths.is_empty()
            || !self.path_globs.is_empty()
            || !self.path_regexes.is_empty()
            || !self.path_renames.is_empty()
            || self.invert_paths
            || self.no_data
            || self.max_blob_size.is_some()
            || oversize == OversizePolicy::KeepLastSmallBlob
            || self.strip_blobs_with_ids.is_some()
        {
            return Err(FilterRepoError::invalid_options(
                "--detect-secrets scans all reachable local history and cannot be combined with --ref/--refs, --partial, --path filters, path renames or blob filters",
            ));
        }
        if self.mode != Mode::Filter
            || self.replace_text_file.is_some()
            || self.replace_message_file.is_some()
            || self.branch_rename.is_some()
            || self.tag_rename.is_some()
            || self.mailmap_file.is_some()
            || self.author_rewrite_file.is_some()
            || self.committer_rewrite_file.is_some()
            || self.email_rewrite_file.is_some()
            || self.date_shift.is_some()
            || self.date_set.is_some()
        {
            return Err(FilterRepoError::invalid_options(
                "--detect-secrets scans local history only. Run analysis and history rewrites separately.",
            ));
        }
        Ok(())
    }

    // Called both by argument resolution and by direct library users.
    fn validate_blob_inputs(&self, oversize: OversizePolicy) -> Result<(), FilterRepoError> {
        if oversize == OversizePolicy::KeepLastSmallBlob {
            if self.sensitive {
                return Err(FilterRepoError::invalid_options(
                    "--keep-last-small-blob cannot be combined with --sensitive because earlier contents may remain",
                ));
            }
            if self.max_blob_size.is_none() || self.mode != Mode::Filter {
                return Err(FilterRepoError::invalid_options(
                    "--keep-last-small-blob requires --max-blob-size in filter mode",
                ));
            }
        }
        if self.no_data && self.replace_text_file.is_some() {
            return Err(FilterRepoError::invalid_options(
                "--no-data cannot be combined with --replace-text because replacement requires blob contents",
            ));
        }
        Ok(())
    }

    pub(crate) fn ref_policy(&self) -> RefPolicy {
        RefPolicy {
            tag_rename: self.tag_rename.clone(),
            branch_rename: self.branch_rename.clone(),
        }
    }

    pub(crate) fn commit_policy(&self) -> CommitPolicy {
        CommitPolicy {
            keep_empty: self.prune_empty == PruneMode::Never,
            preserve_original_empty: self.prune_empty == PruneMode::Auto,
            keep_degenerate: self.no_ff || self.prune_degenerate == PruneMode::Never,
        }
    }

    pub(crate) fn date_policy(&self) -> DatePolicy {
        match (self.date_set, self.date_shift) {
            (Some(timestamp), _) => DatePolicy::Set(timestamp),
            (_, Some(offset)) => DatePolicy::Shift(offset),
            _ => DatePolicy::Preserve,
        }
    }

    pub(crate) fn normalized_path_policy(&self) -> Result<PathPolicy, FilterRepoError> {
        let normalize = |value: &[u8], allow_empty: bool, flag: &str| {
            normalize_path_bytes(value, allow_empty).map_err(|reason| {
                FilterRepoError::invalid_options(format!(
                    "invalid {flag} path '{}': {reason}",
                    String::from_utf8_lossy(value)
                ))
            })
        };
        let mut path_renames = Vec::with_capacity(self.path_renames.len());
        for (old, new) in &self.path_renames {
            let old = normalize(old, true, "--path-rename")?;
            let new = normalize(new, true, "--path-rename")?;
            if old == new {
                return Err(FilterRepoError::invalid_options(
                    "path rename source and destination must differ",
                ));
            }
            path_renames.push((old, new));
        }
        Ok(PathPolicy {
            paths: self
                .paths
                .iter()
                .map(|p| normalize(p, false, "--path"))
                .collect::<Result<_, _>>()?,
            path_globs: self
                .path_globs
                .iter()
                .map(|p| normalize(p, false, "--path-glob"))
                .collect::<Result<_, _>>()?,
            path_regexes: self.path_regexes.clone(),
            invert_paths: self.invert_paths,
            path_renames,
            path_compat_policy: self.path_compat_policy,
        })
    }

    pub(crate) fn safety_policy(&self) -> SafetyPolicy {
        SafetyPolicy {
            force: self.force,
            enforce_sanity: self.enforce_sanity,
            dry_run: self.dry_run,
            backup: self.backup,
            reset: self.reset,
            cleanup: self.cleanup.into(),
        }
    }

    /// Resolve paths and compile rewrite rules without starting Git or writing
    /// repository artifacts. Oversized updates delete their paths by default.
    /// Pass the returned value to [`crate::run_plan`].
    pub fn validated_rewrite_plan(&self) -> Result<ValidatedRewritePlan, FilterRepoError> {
        self.validated_rewrite_plan_with_oversize_policy(OversizePolicy::Delete)
    }

    /// Bind an explicit oversize policy to this plan without changing the options.
    /// Keeping earlier content requires a size limit and is rejected for sensitive
    /// rewrites and their previews.
    ///
    /// ```
    /// use filter_repo_rs::{Options, OversizePolicy};
    ///
    /// let opts = Options { max_blob_size: Some(5 * 1024 * 1024), ..Default::default() };
    /// let plan = opts.validated_rewrite_plan_with_oversize_policy(
    ///     OversizePolicy::KeepLastSmallBlob,
    /// )?;
    /// assert!(plan.as_plan().blob_policy.keep_last_small_blob);
    /// # Ok::<(), filter_repo_rs::FilterRepoError>(())
    /// ```
    pub fn validated_rewrite_plan_with_oversize_policy(
        &self,
        oversize: OversizePolicy,
    ) -> Result<ValidatedRewritePlan, FilterRepoError> {
        if self.mode != Mode::Filter || self.detect_secrets {
            return Err(FilterRepoError::invalid_options(
                "rewrite plan requires filter mode without secret detection",
            ));
        }

        validate_options(self, oversize)?;
        if self.preview_json && !self.dry_run {
            return Err(FilterRepoError::invalid_options(
                "selector preview requires dry-run filter mode",
            ));
        }
        let mut blob_policy = filter_repo_core::plan::BlobPolicy::new(self.max_blob_size);
        blob_policy.keep_last_small_blob = oversize == OversizePolicy::KeepLastSmallBlob;
        let plan = filter_repo_core::plan::RewritePlan {
            ref_policy: self.ref_policy(),
            commit_policy: self.commit_policy(),
            date_policy: self.date_policy(),
            blob_policy,
            message_policy: Default::default(),
            identity_policy: Default::default(),
            export: self.export_policy()?,
            scope: RefScope {
                refs: self.refs.clone(),
                partial: self.is_partial_rewrite(),
                sensitive: self.sensitive,
                no_fetch: self.no_fetch,
            },
            path_policy: self.normalized_path_policy()?,
            safety_policy: self.safety_policy(),
            output_policy: OutputPolicy {
                quiet: self.quiet,
                write_report: self.write_report,
                write_report_json: self.write_report_json,
                dump_streams: self.dump_streams,
                preview_json: self.preview_json,
                debug_mode: self.debug_mode,
            },
        };
        let rules = RuleFiles {
            message: self.replace_message_file.as_deref(),
            text: self.replace_text_file.as_deref(),
            author: self.author_rewrite_file.as_deref(),
            committer: self.committer_rewrite_file.as_deref(),
            email: self.email_rewrite_file.as_deref(),
            mailmap: self.mailmap_file.as_deref(),
            strip_ids: self.strip_blobs_with_ids.as_deref(),
        };
        PlanInputs {
            source: &self.source,
            target: &self.target,
            caps: &self.git_caps,
            stream_override: self.fe_stream_override.as_deref(),
            backup_path: self.backup_path.as_deref(),
            rules,
        }
        .bind(plan)
    }

    pub fn apply_git_capabilities(&mut self, caps: GitCapabilities) -> Result<(), FilterRepoError> {
        self.git_caps = caps;
        let export = self.export_policy()?;
        self.reencode = export.reencode;
        self.mark_tags = export.mark_tags;
        Ok(())
    }

    // Direct library callers can populate git_caps without going through
    // CLI resolution. Apply identical fallbacks before freezing intent.
    fn export_policy(&self) -> Result<ExportPolicy, FilterRepoError> {
        if !self.git_caps.diff_tree_combined_all_paths {
            return Err(FilterRepoError::invalid_options(
                "need git >= 2.22.0: git diff-tree lacks --combined-all-paths",
            ));
        }

        if !self.git_caps.fast_export_reencode && self.reencode_requested == Some(true) {
            return Err(FilterRepoError::invalid_options(
                "need git >= 2.23.0: git fast-export lacks --reencode",
            ));
        }

        if !self.git_caps.fast_export_mark_tags && self.mark_tags_requested == Some(true) {
            return Err(FilterRepoError::invalid_options(
                "need git >= 2.24.0: git fast-export lacks --mark-tags",
            ));
        }

        if self.sensitive && !self.git_caps.cat_file_batch_command {
            return Err(FilterRepoError::invalid_options(
                "need git >= 2.36.0: --sensitive requires 'git cat-file --batch-command'",
            ));
        }

        Ok(ExportPolicy {
            date_order: self.date_order,
            // Automatic reuse depends on actual repository identity.
            no_data: self.no_data,
            quotepath: self.quotepath,
            reencode: self.reencode && self.git_caps.fast_export_reencode,
            require_reencode: self.reencode_requested == Some(true),
            mark_tags: self.mark_tags && self.git_caps.fast_export_mark_tags,
            require_mark_tags: self.mark_tags_requested == Some(true),
        })
    }
}

pub(crate) fn valid_ref_argument(value: &str) -> bool {
    value == "--all"
        || (!value.trim().is_empty() && !value.starts_with('-') && !value.contains('\0'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_git_capabilities_disables_defaults() {
        let mut opts = Options::default();
        let caps = GitCapabilities {
            fast_export_mark_tags: false,
            fast_export_reencode: false,
            ..GitCapabilities::default()
        };

        assert!(opts.apply_git_capabilities(caps.clone()).is_ok());
        assert!(!opts.mark_tags);
        assert!(!opts.reencode);
        assert_eq!(opts.git_caps, caps);
    }

    #[test]
    fn apply_git_capabilities_errors_when_mark_tags_requested() {
        let mut opts = Options {
            mark_tags_requested: Some(true),
            ..Options::default()
        };
        let caps = GitCapabilities {
            fast_export_mark_tags: false,
            ..GitCapabilities::default()
        };

        let err = opts
            .apply_git_capabilities(caps)
            .expect_err("mark-tags request should fail");
        let err_msg = err.to_string();
        assert!(
            err_msg.contains("git >= 2.24.0"),
            "unexpected error: {err_msg}"
        );
    }

    #[test]
    fn apply_git_capabilities_errors_for_sensitive_mode() {
        let mut opts = Options {
            sensitive: true,
            ..Options::default()
        };
        let caps = GitCapabilities {
            cat_file_batch_command: false,
            ..GitCapabilities::default()
        };

        let err = opts
            .apply_git_capabilities(caps)
            .expect_err("sensitive should require batch-command");
        let err_msg = err.to_string();
        assert!(
            err_msg.contains("git >= 2.36.0"),
            "unexpected error: {err_msg}"
        );
    }

    #[test]
    fn rewrite_plan_maps_path_and_safety_options() {
        let opts = Options {
            paths: vec![b"src/".to_vec()],
            path_renames: vec![(b"src/".to_vec(), b"app/".to_vec())],
            dry_run: true,
            force: true,
            ..Options::default()
        };

        let plan = opts.validated_rewrite_plan().expect("build rewrite plan");
        assert!(plan.path_policy.matches(b"src/lib.rs"));
        assert_eq!(
            plan.path_policy.rewrite(b"src/lib.rs".to_vec()),
            b"app/lib.rs"
        );
        assert!(plan.safety_policy.dry_run);
        assert!(plan.safety_policy.force);
    }

    #[test]
    fn library_paths_use_the_same_repository_relative_contract_as_cli() {
        for path in [
            b"./keep".as_slice(),
            b"/keep".as_slice(),
            b"dir/../keep".as_slice(),
        ] {
            let opts = Options {
                paths: vec![path.to_vec()],
                ..Default::default()
            };
            assert!(opts.validated_rewrite_plan().is_err(), "{path:?}");
        }
        let opts = Options {
            paths: vec![b"dir\\second".to_vec()],
            ..Default::default()
        };
        assert_eq!(
            opts.validated_rewrite_plan().unwrap().path_policy.paths,
            vec![b"dir/second".to_vec()]
        );
    }

    #[test]
    fn partial_scope_preserves_explicit_policies_and_the_default_all_refs_scope() {
        let default = Options::default().validated_rewrite_plan().unwrap();
        assert_eq!(default.scope.refs, ["--all"]);
        assert!(!default.scope.partial);
        for (refs, explicit) in [
            (vec!["--all".into()], true),
            (vec!["refs/heads/main".into()], false),
            (vec!["main".into(), "topic".into()], false),
            (vec!["--all".into(), "^topic".into()], false),
        ] {
            let opts = Options {
                refs,
                partial: explicit,
                cleanup: CleanupMode::Standard,
                sensitive: true,
                no_fetch: true,
                ..Options::default()
            };
            let plan = opts.validated_rewrite_plan().unwrap();
            assert_eq!(plan.scope.refs, opts.refs);
            assert!(plan.scope.partial && plan.scope.sensitive && plan.scope.no_fetch);
            assert_eq!(plan.safety_policy.cleanup, CleanupPolicy::Standard);
        }
    }

    #[test]
    fn rewrite_plan_leaves_automatic_reuse_to_the_repository_adapter() {
        let dir = tempfile::tempdir().unwrap();
        let rules = dir.path().join("rules");
        std::fs::write(&rules, b"fixture==>redacted\n").unwrap();
        let mut opts = Options {
            max_blob_size: Some(1024),
            ..Options::default()
        };
        let plan = opts.validated_rewrite_plan().unwrap();
        assert_eq!(plan.blob_policy.max_size, Some(1024));
        assert!(!plan.export.no_data);

        opts.replace_text_file = Some(rules);
        assert!(!opts.validated_rewrite_plan().unwrap().export.no_data);
        opts.replace_text_file = None;
        opts.target = "other".into();
        assert!(!opts.validated_rewrite_plan().unwrap().export.no_data);
        opts.no_data = true;
        assert!(opts.validated_rewrite_plan().unwrap().export.no_data);
    }

    #[test]
    fn invalid_library_inputs_cannot_create_a_plan() {
        for invalid in [
            Options {
                refs: vec![],
                ..Options::default()
            },
            Options {
                preview_json: true,
                ..Options::default()
            },
            Options {
                max_blob_size: Some(0),
                ..Options::default()
            },
            Options {
                path_renames: vec![(b"a".to_vec(), b"a".to_vec())],
                ..Options::default()
            },
        ] {
            assert!(matches!(
                invalid.validated_rewrite_plan(),
                Err(FilterRepoError::InvalidOptions(_))
            ));
        }
    }

    #[test]
    fn rewrite_plan_rejects_non_filter_commands() {
        let analyze = Options {
            mode: Mode::Analyze,
            ..Options::default()
        };
        assert!(analyze.validated_rewrite_plan().is_err());

        let detect = Options {
            detect_secrets: true,
            ..Options::default()
        };
        assert!(detect.validated_rewrite_plan().is_err());
    }

    #[test]
    fn library_defaults_keep_cleanup_explicit() {
        let default = Options::default().validated_rewrite_plan().unwrap();
        assert_eq!(default.safety_policy.cleanup, CleanupPolicy::None);

        let explicit = Options {
            cleanup: CleanupMode::Standard,
            ..Options::default()
        };
        assert_eq!(
            explicit
                .validated_rewrite_plan()
                .unwrap()
                .safety_policy
                .cleanup,
            CleanupPolicy::Standard
        );
    }
}
