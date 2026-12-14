use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use regex::bytes::Regex;
use serde::Deserialize;

use crate::error::FilterRepoError;
use crate::gitutil::{self, GitCapabilities};
use crate::pathutil::{normalize_cli_glob_str, normalize_cli_path_str, PathCompatPolicy};
use crate::plan::{
    CleanupPolicy, CommitPolicy, DatePolicy, ExportPolicy, OutputPolicy, PathPolicy, RefPolicy,
    RefScope, RewritePlan, SafetyPolicy,
};

/// Stage-3 toggle: set to `false` to error out instead of accepting legacy cleanup syntax.
const LEGACY_CLEANUP_SYNTAX_ALLOWED: bool = true;
/// Stage-3 toggle: set to `false` to disable legacy --analyze-*-warn overrides entirely.
const LEGACY_ANALYZE_THRESHOLD_FLAGS_ALLOWED: bool = true;
const LEGACY_CLEANUP_STAGE3_ENV: &str = "FRRS_STAGE3_DISABLE_LEGACY_CLEANUP";
const LEGACY_ANALYZE_STAGE3_ENV: &str = "FRRS_STAGE3_DISABLE_LEGACY_ANALYZE_FLAGS";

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

#[derive(Debug, Clone)]
pub struct AnalyzeThresholds {
    pub warn_total_bytes: u64,
    pub crit_total_bytes: u64,
    pub warn_blob_bytes: u64,
    pub warn_ref_count: usize,
    pub warn_object_count: usize,
    pub warn_tree_entries: usize,
    pub warn_path_length: usize,
    pub warn_duplicate_paths: usize,
    pub warn_commit_msg_bytes: usize,
    pub warn_max_parents: usize,
}

impl Default for AnalyzeThresholds {
    fn default() -> Self {
        Self {
            warn_total_bytes: 1024 * 1024 * 1024,
            crit_total_bytes: 5 * 1024 * 1024 * 1024,
            warn_blob_bytes: 10 * 1024 * 1024,
            warn_ref_count: 20_000,
            warn_object_count: 10_000_000,
            warn_tree_entries: 2_000,
            warn_path_length: 200,
            warn_duplicate_paths: 1_000,
            warn_commit_msg_bytes: 10_000,
            warn_max_parents: 8,
        }
    }
}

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

#[derive(Debug, Default, Deserialize)]
struct FileAnalyzeConfig {
    json: Option<bool>,
    top: Option<usize>,
    thresholds: Option<AnalyzeThresholdOverrides>,
}

#[derive(Debug, Default, Deserialize)]
struct FileConfig {
    analyze: Option<FileAnalyzeConfig>,
}

#[derive(Debug, Default, Deserialize)]
struct AnalyzeThresholdOverrides {
    warn_total_bytes: Option<u64>,
    crit_total_bytes: Option<u64>,
    warn_blob_bytes: Option<u64>,
    warn_ref_count: Option<usize>,
    warn_object_count: Option<usize>,
    warn_tree_entries: Option<usize>,
    warn_path_length: Option<usize>,
    warn_duplicate_paths: Option<usize>,
    warn_commit_msg_bytes: Option<usize>,
    warn_max_parents: Option<usize>,
}

macro_rules! apply_threshold_field {
    ($dest:expr, $src:expr, $field:ident) => {
        if let Some(value) = $src.$field {
            $dest.$field = value;
        }
    };
}

impl AnalyzeThresholdOverrides {
    fn apply(&self, thresholds: &mut AnalyzeThresholds) {
        apply_threshold_field!(thresholds, self, warn_total_bytes);
        apply_threshold_field!(thresholds, self, crit_total_bytes);
        apply_threshold_field!(thresholds, self, warn_blob_bytes);
        apply_threshold_field!(thresholds, self, warn_ref_count);
        apply_threshold_field!(thresholds, self, warn_object_count);
        apply_threshold_field!(thresholds, self, warn_tree_entries);
        apply_threshold_field!(thresholds, self, warn_path_length);
        apply_threshold_field!(thresholds, self, warn_duplicate_paths);
        apply_threshold_field!(thresholds, self, warn_commit_msg_bytes);
        apply_threshold_field!(thresholds, self, warn_max_parents);
    }

    fn any_set(&self) -> bool {
        self.warn_total_bytes.is_some()
            || self.crit_total_bytes.is_some()
            || self.warn_blob_bytes.is_some()
            || self.warn_ref_count.is_some()
            || self.warn_object_count.is_some()
            || self.warn_tree_entries.is_some()
            || self.warn_path_length.is_some()
            || self.warn_duplicate_paths.is_some()
            || self.warn_commit_msg_bytes.is_some()
            || self.warn_max_parents.is_some()
    }
}

#[derive(Default)]
struct AnalyzeOverrides {
    json: Option<bool>,
    top: Option<usize>,
    thresholds: AnalyzeThresholdOverrides,
}

impl AnalyzeOverrides {
    fn apply(&self, analyze: &mut AnalyzeConfig) {
        if let Some(json) = self.json {
            analyze.json = json;
        }
        if let Some(top) = self.top {
            analyze.top = top;
        }
        self.thresholds.apply(&mut analyze.thresholds);
    }

    /// True when any analyze-only CLI flag was supplied. These options only
    /// affect read-only analysis output, so their presence implies analyze
    /// mode rather than a history rewrite.
    fn any_set(&self) -> bool {
        self.json.is_some() || self.top.is_some() || self.thresholds.any_set()
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    pub source: PathBuf,
    pub target: PathBuf,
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
    pub dry_run: bool,
    pub preview_json: bool,
    pub detect_secrets: bool,
    pub detect_patterns: Vec<String>,
    pub partial: bool,
    pub sensitive: bool,
    pub no_fetch: bool,
    pub backup: bool,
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

fn validate_options(opts: &Options) -> Result<(), FilterRepoError> {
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
        if old == new_ {
            return Err(FilterRepoError::invalid_options(
                "path rename source and destination must differ",
            ));
        }
        if old.len() > MAX_PATH_BYTES || new_.len() > MAX_PATH_BYTES {
            return Err(FilterRepoError::invalid_options(
                "path rename entries exceed supported length",
            ));
        }
    }

    Ok(())
}

impl Options {
    pub(crate) fn ref_policy(&self) -> RefPolicy {
        RefPolicy {
            tag_rename: self.tag_rename.clone(),
            branch_rename: self.branch_rename.clone(),
        }
    }

    pub(crate) fn commit_policy(&self) -> CommitPolicy {
        CommitPolicy {
            keep_empty: self.prune_empty == PruneMode::Never,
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

    pub(crate) fn path_policy(&self) -> PathPolicy {
        PathPolicy {
            paths: self.paths.clone(),
            path_globs: self.path_globs.clone(),
            path_regexes: self.path_regexes.clone(),
            invert_paths: self.invert_paths,
            path_renames: self.path_renames.clone(),
            path_compat_policy: self.path_compat_policy,
        }
    }

    pub(crate) fn to_rewrite_plan(&self) -> Result<RewritePlan, FilterRepoError> {
        if self.mode != Mode::Filter || self.detect_secrets {
            return Err(FilterRepoError::invalid_options(
                "rewrite plan requires filter mode without secret detection",
            ));
        }

        validate_options(self)?;
        if self.preview_json && !self.dry_run {
            return Err(FilterRepoError::invalid_options(
                "selector preview requires dry-run filter mode",
            ));
        }
        // References are sufficient when the original object store is available
        // and filtering doesn't require inspecting the blob contents.
        let auto_no_data = self.source == self.target
            && self.replace_text_file.is_none()
            && (self.max_blob_size.is_some() || self.strip_blobs_with_ids.is_some());

        Ok(RewritePlan {
            ref_policy: self.ref_policy(),
            commit_policy: self.commit_policy(),
            date_policy: self.date_policy(),
            blob_policy: crate::blob::BlobPolicy::new(self.max_blob_size),
            message_policy: Default::default(),
            identity_policy: Default::default(),
            export: ExportPolicy {
                date_order: self.date_order,
                no_data: self.no_data || auto_no_data,
                quotepath: self.quotepath,
                reencode: self.reencode,
                require_reencode: self.reencode_requested == Some(true),
                mark_tags: self.mark_tags,
                require_mark_tags: self.mark_tags_requested == Some(true),
            },
            scope: RefScope {
                refs: self.refs.clone(),
                partial: self.partial,
                sensitive: self.sensitive,
                no_fetch: self.no_fetch,
            },
            path_policy: self.path_policy(),
            safety_policy: SafetyPolicy {
                force: self.force,
                enforce_sanity: self.enforce_sanity,
                dry_run: self.dry_run,
                backup: self.backup,
                reset: self.reset,
                cleanup: self.cleanup.into(),
            },
            output_policy: OutputPolicy {
                quiet: self.quiet,
                write_report: self.write_report,
                write_report_json: self.write_report_json,
                dump_streams: self.dump_streams,
                preview_json: self.preview_json,
                debug_mode: self.debug_mode,
            },
        })
    }

    pub fn apply_git_capabilities(&mut self, caps: GitCapabilities) -> Result<(), FilterRepoError> {
        self.git_caps = caps;

        if !self.git_caps.diff_tree_combined_all_paths {
            return Err(FilterRepoError::invalid_options(
                "need git >= 2.22.0: git diff-tree lacks --combined-all-paths",
            ));
        }

        if !self.git_caps.fast_export_reencode {
            if matches!(self.reencode_requested, Some(true)) {
                return Err(FilterRepoError::invalid_options(
                    "need git >= 2.23.0: git fast-export lacks --reencode",
                ));
            }
            self.reencode = false;
        }

        if !self.git_caps.fast_export_mark_tags {
            if matches!(self.mark_tags_requested, Some(true)) {
                return Err(FilterRepoError::invalid_options(
                    "need git >= 2.24.0: git fast-export lacks --mark-tags",
                ));
            }
            self.mark_tags = false;
        }

        if self.sensitive && !self.git_caps.cat_file_batch_command {
            return Err(FilterRepoError::invalid_options(
                "need git >= 2.36.0: --sensitive requires 'git cat-file --batch-command'",
            ));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_timestamp_accepts_unix_seconds_and_iso_8601_variants() {
        // Unix integer seconds.
        assert_eq!(parse_timestamp("1704067200").unwrap(), 1704067200);
        // RFC3339 with explicit zone.
        assert_eq!(parse_timestamp("2024-01-01T00:00:00Z").unwrap(), 1704067200);
        assert_eq!(
            parse_timestamp("2024-01-01T00:00:00+08:00").unwrap(),
            1704038400
        );
        // Naive datetime forms (assumed UTC).
        assert_eq!(parse_timestamp("2024-01-01 00:00:00").unwrap(), 1704067200);
        assert_eq!(parse_timestamp("2024-01-01T00:00:00").unwrap(), 1704067200);
        assert_eq!(parse_timestamp("2024-01-01 00:00").unwrap(), 1704067200);
        assert_eq!(parse_timestamp("2024/01/01 00:00:00").unwrap(), 1704067200);
        // Date-only forms (midnight UTC).
        assert_eq!(parse_timestamp("2024-01-01").unwrap(), 1704067200);
        assert_eq!(parse_timestamp("2024/01/01").unwrap(), 1704067200);
    }

    #[test]
    fn parse_timestamp_requires_zero_padded_components() {
        // After the chrono -> time migration single-digit month/day/hour are no
        // longer accepted. Documented format requires `YYYY-MM-DD ...`. This test
        // pins the contract so any future relaxation is intentional.
        assert!(parse_timestamp("2024-1-1").is_err());
        assert!(parse_timestamp("2024-1-1 0:0:0").is_err());
    }

    #[test]
    fn parse_timestamp_rejects_garbage() {
        assert!(parse_timestamp("not-a-date").is_err());
        assert!(parse_timestamp("").is_err());
    }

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

        let plan = opts.to_rewrite_plan().expect("build rewrite plan");
        assert!(plan.path_policy.matches(b"src/lib.rs"));
        assert_eq!(
            plan.path_policy.rewrite(b"src/lib.rs".to_vec()),
            b"app/lib.rs"
        );
        assert!(plan.safety_policy.dry_run);
        assert!(plan.safety_policy.force);
    }

    #[test]
    fn rewrite_plan_keeps_blob_data_when_content_or_another_repository_needs_it() {
        let mut opts = Options {
            max_blob_size: Some(1024),
            ..Options::default()
        };
        let plan = opts.to_rewrite_plan().unwrap();
        assert_eq!(plan.blob_policy.max_size, Some(1024));
        assert!(plan.export.no_data);

        opts.replace_text_file = Some("rules".into());
        assert!(!opts.to_rewrite_plan().unwrap().export.no_data);
        opts.replace_text_file = None;
        opts.target = "other".into();
        assert!(!opts.to_rewrite_plan().unwrap().export.no_data);
        opts.no_data = true;
        assert!(opts.to_rewrite_plan().unwrap().export.no_data);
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
                invalid.to_rewrite_plan(),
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
        assert!(analyze.to_rewrite_plan().is_err());

        let detect = Options {
            detect_secrets: true,
            ..Options::default()
        };
        assert!(detect.to_rewrite_plan().is_err());
    }
}

pub fn parse_args() -> Result<Options, FilterRepoError> {
    use std::env;
    let mut args: Vec<String> = env::args().skip(1).collect();
    let mut config_override = env::var("FILTER_REPO_RS_CONFIG").ok().map(PathBuf::from);

    let mut idx = 0;
    while idx < args.len() {
        if args[idx] == "--config" {
            if idx + 1 >= args.len() || looks_like_option(&args[idx + 1]) {
                return Err(FilterRepoError::invalid_options(
                    "--config requires a file path",
                ));
            }
            config_override = Some(PathBuf::from(args.remove(idx + 1)));
            args.remove(idx);
            continue;
        } else if let Some(path) = args[idx].strip_prefix("--config=") {
            if path.is_empty() {
                return Err(FilterRepoError::invalid_options(
                    "--config= requires a file path",
                ));
            }
            config_override = Some(PathBuf::from(path));
            args.remove(idx);
            continue;
        }
        idx += 1;
    }

    let mut opts = Options {
        debug_mode: debug_mode_enabled(&args),
        refs: Vec::new(),
        ..Options::default()
    };
    let mut overrides = AnalyzeOverrides::default();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--analyze" => opts.mode = Mode::Analyze,
            "--analyze-json" => {
                opts.analyze.json = true;
                overrides.json = Some(true);
            }
            "--analyze-top" => {
                let v = require_arg_value(&mut it, "--analyze-top requires COUNT")?;
                let n = parse_usize(&v, "--analyze-top")?;
                let top = n.max(1);
                opts.analyze.top = top;
                overrides.top = Some(top);
            }
            "--analyze-total-warn" => {
                enforce_legacy_analyze_flag_allowed("--analyze-total-warn", opts.debug_mode)?;
                warn_legacy_analyze_threshold(
                    "--analyze-total-warn",
                    "analyze.thresholds.warn_total_bytes",
                );
                let v = require_arg_value(&mut it, "--analyze-total-warn requires BYTES")?;
                let parsed = parse_u64(&v, "--analyze-total-warn")?;
                opts.analyze.thresholds.warn_total_bytes = parsed;
                overrides.thresholds.warn_total_bytes = Some(parsed);
            }
            "--analyze-total-critical" => {
                enforce_legacy_analyze_flag_allowed("--analyze-total-critical", opts.debug_mode)?;
                warn_legacy_analyze_threshold(
                    "--analyze-total-critical",
                    "analyze.thresholds.crit_total_bytes",
                );
                let v = require_arg_value(&mut it, "--analyze-total-critical requires BYTES")?;
                let parsed = parse_u64(&v, "--analyze-total-critical")?;
                opts.analyze.thresholds.crit_total_bytes = parsed;
                overrides.thresholds.crit_total_bytes = Some(parsed);
            }
            "--analyze-large-blob" => {
                enforce_legacy_analyze_flag_allowed("--analyze-large-blob", opts.debug_mode)?;
                warn_legacy_analyze_threshold(
                    "--analyze-large-blob",
                    "analyze.thresholds.warn_blob_bytes",
                );
                let v = require_arg_value(&mut it, "--analyze-large-blob requires BYTES")?;
                let parsed = parse_u64(&v, "--analyze-large-blob")?;
                opts.analyze.thresholds.warn_blob_bytes = parsed;
                overrides.thresholds.warn_blob_bytes = Some(parsed);
            }
            "--analyze-ref-warn" => {
                enforce_legacy_analyze_flag_allowed("--analyze-ref-warn", opts.debug_mode)?;
                warn_legacy_analyze_threshold(
                    "--analyze-ref-warn",
                    "analyze.thresholds.warn_ref_count",
                );
                let v = require_arg_value(&mut it, "--analyze-ref-warn requires COUNT")?;
                let parsed = parse_usize(&v, "--analyze-ref-warn")?;
                opts.analyze.thresholds.warn_ref_count = parsed;
                overrides.thresholds.warn_ref_count = Some(parsed);
            }
            "--analyze-object-warn" => {
                enforce_legacy_analyze_flag_allowed("--analyze-object-warn", opts.debug_mode)?;
                warn_legacy_analyze_threshold(
                    "--analyze-object-warn",
                    "analyze.thresholds.warn_object_count",
                );
                let v = require_arg_value(&mut it, "--analyze-object-warn requires COUNT")?;
                let parsed = parse_usize(&v, "--analyze-object-warn")?;
                opts.analyze.thresholds.warn_object_count = parsed;
                overrides.thresholds.warn_object_count = Some(parsed);
            }
            "--analyze-tree-entries" => {
                enforce_legacy_analyze_flag_allowed("--analyze-tree-entries", opts.debug_mode)?;
                warn_legacy_analyze_threshold(
                    "--analyze-tree-entries",
                    "analyze.thresholds.warn_tree_entries",
                );
                let v = require_arg_value(&mut it, "--analyze-tree-entries requires COUNT")?;
                let parsed = parse_usize(&v, "--analyze-tree-entries")?;
                opts.analyze.thresholds.warn_tree_entries = parsed;
                overrides.thresholds.warn_tree_entries = Some(parsed);
            }
            "--analyze-path-length" => {
                enforce_legacy_analyze_flag_allowed("--analyze-path-length", opts.debug_mode)?;
                warn_legacy_analyze_threshold(
                    "--analyze-path-length",
                    "analyze.thresholds.warn_path_length",
                );
                let v = require_arg_value(&mut it, "--analyze-path-length requires LENGTH")?;
                let parsed = parse_usize(&v, "--analyze-path-length")?;
                opts.analyze.thresholds.warn_path_length = parsed;
                overrides.thresholds.warn_path_length = Some(parsed);
            }
            "--analyze-duplicate-paths" => {
                enforce_legacy_analyze_flag_allowed("--analyze-duplicate-paths", opts.debug_mode)?;
                warn_legacy_analyze_threshold(
                    "--analyze-duplicate-paths",
                    "analyze.thresholds.warn_duplicate_paths",
                );
                let v = require_arg_value(&mut it, "--analyze-duplicate-paths requires COUNT")?;
                let parsed = parse_usize(&v, "--analyze-duplicate-paths")?;
                opts.analyze.thresholds.warn_duplicate_paths = parsed;
                overrides.thresholds.warn_duplicate_paths = Some(parsed);
            }
            "--analyze-commit-msg-warn" => {
                enforce_legacy_analyze_flag_allowed("--analyze-commit-msg-warn", opts.debug_mode)?;
                warn_legacy_analyze_threshold(
                    "--analyze-commit-msg-warn",
                    "analyze.thresholds.warn_commit_msg_bytes",
                );
                let v = require_arg_value(&mut it, "--analyze-commit-msg-warn requires BYTES")?;
                let parsed = parse_usize(&v, "--analyze-commit-msg-warn")?;
                opts.analyze.thresholds.warn_commit_msg_bytes = parsed;
                overrides.thresholds.warn_commit_msg_bytes = Some(parsed);
            }
            "--analyze-max-parents-warn" => {
                enforce_legacy_analyze_flag_allowed("--analyze-max-parents-warn", opts.debug_mode)?;
                warn_legacy_analyze_threshold(
                    "--analyze-max-parents-warn",
                    "analyze.thresholds.warn_max_parents",
                );
                let v = require_arg_value(&mut it, "--analyze-max-parents-warn requires COUNT")?;
                let parsed = parse_usize(&v, "--analyze-max-parents-warn")?;
                opts.analyze.thresholds.warn_max_parents = parsed;
                overrides.thresholds.warn_max_parents = Some(parsed);
            }
            "--debug-mode" => {
                opts.debug_mode = true;
                continue;
            }
            "--source" => {
                opts.source = PathBuf::from(require_arg_value(&mut it, "--source requires value")?)
            }
            "--target" => {
                opts.target = PathBuf::from(require_arg_value(&mut it, "--target requires value")?)
            }
            "--ref" | "--refs" => {
                // --refs implies a partial rewrite
                // so we do not run remote/cleanup behaviors by default.
                let value = it
                    .next()
                    .filter(|value| valid_ref_argument(value))
                    .ok_or_else(|| {
                        FilterRepoError::invalid_options(
                            "--ref/--refs requires one non-empty ref per occurrence",
                        )
                    })?;
                opts.refs.push(value);
                opts.partial = true;
            }
            "--date-order" => {
                guard_debug("--date-order", opts.debug_mode)?;
                opts.date_order = true;
            }
            "--no-data" => opts.no_data = true,
            "--quiet" => opts.quiet = true,
            "--no-reset" => {
                guard_debug("--no-reset", opts.debug_mode)?;
                opts.reset = false;
            }
            "--replace-message" => {
                let p = require_arg_value(&mut it, "--replace-message requires file")?;
                opts.replace_message_file = Some(PathBuf::from(p));
            }
            "--replace-text" => {
                let p = require_arg_value(&mut it, "--replace-text requires file")?;
                opts.replace_text_file = Some(PathBuf::from(p));
            }
            "--mailmap" => {
                let p = require_arg_value(&mut it, "--mailmap requires file")?;
                opts.mailmap_file = Some(PathBuf::from(p));
            }
            "--author-rewrite" => {
                let p = require_arg_value(&mut it, "--author-rewrite requires file")?;
                opts.author_rewrite_file = Some(PathBuf::from(p));
            }
            "--committer-rewrite" => {
                let p = require_arg_value(&mut it, "--committer-rewrite requires file")?;
                opts.committer_rewrite_file = Some(PathBuf::from(p));
            }
            "--email-rewrite" => {
                let p = require_arg_value(&mut it, "--email-rewrite requires file")?;
                opts.email_rewrite_file = Some(PathBuf::from(p));
            }
            "--path" => {
                let raw = require_arg_value(&mut it, "--path requires value")?;
                let mut norm =
                    normalize_cli_path_str(&raw, /*allow_empty=*/ false).map_err(|msg| {
                        FilterRepoError::invalid_options(format!(
                            "invalid --path '{}': {}",
                            raw, msg
                        ))
                    })?;
                opts.paths.push(std::mem::take(&mut norm));
            }
            "--invert-paths" => {
                opts.invert_paths = true;
            }
            "--path-glob" => {
                let raw = require_arg_value(&mut it, "--path-glob requires value")?;
                let mut norm = normalize_cli_glob_str(&raw).map_err(|msg| {
                    FilterRepoError::invalid_options(format!(
                        "invalid --path-glob '{}': {}",
                        raw, msg
                    ))
                })?;
                opts.path_globs.push(std::mem::take(&mut norm));
            }
            "--path-regex" => {
                let p = require_arg_value(&mut it, "--path-regex requires value")?;
                let re = Regex::new(&p).map_err(|_| {
                    FilterRepoError::invalid_options(format!(
                        "invalid --path-regex #{}",
                        opts.path_regexes.len() + 1
                    ))
                })?;
                opts.path_regexes.push(re);
            }
            "--path-rename" => {
                let v = require_arg_value(&mut it, "--path-rename requires OLD:NEW")?;
                let parts: Vec<&str> = v.splitn(2, ':').collect();
                if parts.len() != 2 {
                    return Err(FilterRepoError::invalid_options(
                        "--path-rename expects OLD:NEW",
                    ));
                }
                let old = parts[0];
                let new_ = parts[1];
                let rename = normalize_cli_path_str(old, /*allow_empty=*/ true)
                    .and_then(|old_n| {
                        normalize_cli_path_str(new_, /*allow_empty=*/ true)
                            .map(|new_n| (old_n, new_n))
                    })
                    .map_err(|m| {
                        FilterRepoError::invalid_options(format!(
                            "invalid --path-rename '{}': {}",
                            v, m
                        ))
                    })?;
                opts.path_renames.push(rename);
            }
            "--subdirectory-filter" => {
                let dir = require_arg_value(&mut it, "--subdirectory-filter requires DIRECTORY")?;
                let mut d = normalize_cli_path_str(&dir, /*allow_empty=*/ false).map_err(|m| {
                    FilterRepoError::invalid_options(format!(
                        "invalid --subdirectory-filter '{}': {}",
                        dir, m
                    ))
                })?;
                if !d.ends_with(b"/") {
                    d.push(b'/');
                }
                opts.paths.push(d.clone());
                opts.path_renames.push((d, Vec::new()));
            }
            "--to-subdirectory-filter" => {
                let dir =
                    require_arg_value(&mut it, "--to-subdirectory-filter requires DIRECTORY")?;
                let mut d = normalize_cli_path_str(&dir, /*allow_empty=*/ false).map_err(|m| {
                    FilterRepoError::invalid_options(format!(
                        "invalid --to-subdirectory-filter '{}': {}",
                        dir, m
                    ))
                })?;
                if !d.ends_with(b"/") {
                    d.push(b'/');
                }
                opts.path_renames.push((Vec::new(), d));
            }
            "--tag-rename" => {
                let v = require_arg_value(
                    &mut it,
                    "--tag-rename requires OLD:NEW (either may be empty)",
                )?;
                let parts: Vec<&str> = v.splitn(2, ':').collect();
                if parts.len() != 2 {
                    return Err(FilterRepoError::invalid_options(
                        "--tag-rename expects OLD:NEW",
                    ));
                }
                opts.tag_rename =
                    Some((parts[0].as_bytes().to_vec(), parts[1].as_bytes().to_vec()));
            }
            "--branch-rename" => {
                let v = require_arg_value(
                    &mut it,
                    "--branch-rename requires OLD:NEW (either may be empty)",
                )?;
                let parts: Vec<&str> = v.splitn(2, ':').collect();
                if parts.len() != 2 {
                    return Err(FilterRepoError::invalid_options(
                        "--branch-rename expects OLD:NEW",
                    ));
                }
                opts.branch_rename =
                    Some((parts[0].as_bytes().to_vec(), parts[1].as_bytes().to_vec()));
            }
            "--max-blob-size" => {
                let v = require_arg_value(&mut it, "--max-blob-size requires BYTES")?;
                let n = parse_max_blob_size(&v).map_err(|_| {
                    FilterRepoError::invalid_options(
                        "--max-blob-size expects an integer number of bytes (optionally suffixed with K, M, or G)",
                    )
                })?;
                opts.max_blob_size = Some(n);
            }
            "--strip-blobs-with-ids" => {
                let p = require_arg_value(&mut it, "--strip-blobs-with-ids requires FILE")?;
                opts.strip_blobs_with_ids = Some(PathBuf::from(p));
            }
            "--write-report" => {
                opts.write_report = true;
            }
            "--write-report-json" => {
                opts.write_report_json = true;
            }
            "--path-compat-policy" => {
                let v = require_arg_value(&mut it, "--path-compat-policy requires MODE")?;
                opts.path_compat_policy = PathCompatPolicy::parse(&v).ok_or_else(|| {
                    FilterRepoError::invalid_options(
                        "--path-compat-policy expects one of sanitize|skip|error",
                    )
                })?;
            }
            "--cleanup" => {
                if let Some(next) = it.clone().next() {
                    if matches!(next.as_str(), "none" | "standard" | "aggressive") {
                        let legacy = require_arg_value(&mut it, "--cleanup legacy value consumed")?;
                        parse_legacy_cleanup_value(&legacy, &mut opts)?;
                        continue;
                    }
                }
                opts.cleanup = CleanupMode::Standard;
            }
            arg if arg.starts_with("--cleanup=") => {
                let value = &arg[10..];
                if value.is_empty() {
                    return Err(FilterRepoError::invalid_options(
                        "--cleanup= requires a value of none|standard|aggressive",
                    ));
                }
                parse_legacy_cleanup_value(value, &mut opts)?;
            }
            "--cleanup-aggressive" => {
                guard_debug("--cleanup-aggressive", opts.debug_mode)?;
                opts.cleanup = CleanupMode::Aggressive;
            }
            "--no-reencode" => {
                guard_debug("--no-reencode", opts.debug_mode)?;
                opts.reencode = false;
                opts.reencode_requested = Some(false);
            }
            "--no-quotepath" => {
                guard_debug("--no-quotepath", opts.debug_mode)?;
                opts.quotepath = false;
            }
            "--no-mark-tags" => {
                guard_debug("--no-mark-tags", opts.debug_mode)?;
                opts.mark_tags = false;
                opts.mark_tags_requested = Some(false);
            }
            "--mark-tags" => {
                guard_debug("--mark-tags", opts.debug_mode)?;
                opts.mark_tags = true;
                opts.mark_tags_requested = Some(true);
            }
            "--force" | "-f" => {
                opts.force = true;
            }
            "--enforce-sanity" => {
                opts.enforce_sanity = true;
            }
            "--dry-run" => {
                opts.dry_run = true;
            }
            "--dump-streams" => opts.dump_streams = true,
            "--preview-json" => {
                opts.preview_json = true;
                opts.dry_run = true;
            }
            "--detect-secrets" => {
                opts.detect_secrets = true;
            }
            "--detect-pattern" => {
                let p = require_arg_value(&mut it, "--detect-pattern requires REGEX")?;
                opts.detect_patterns.push(p);
            }
            "--prune-empty" => {
                let v =
                    require_arg_value(&mut it, "--prune-empty requires MODE (always|auto|never)")?;
                opts.prune_empty = match v.as_str() {
                    "always" => PruneMode::Always,
                    "auto" => PruneMode::Auto,
                    "never" => PruneMode::Never,
                    _ => {
                        return Err(FilterRepoError::invalid_options(
                            "--prune-empty expects one of always|auto|never",
                        ));
                    }
                };
            }
            "--prune-degenerate" => {
                let v = require_arg_value(
                    &mut it,
                    "--prune-degenerate requires MODE (always|auto|never)",
                )?;
                opts.prune_degenerate = match v.as_str() {
                    "always" => PruneMode::Always,
                    "auto" => PruneMode::Auto,
                    "never" => PruneMode::Never,
                    _ => {
                        return Err(FilterRepoError::invalid_options(
                            "--prune-degenerate expects one of always|auto|never",
                        ));
                    }
                };
            }
            "--no-ff" => {
                opts.no_ff = true;
            }
            "--partial" => {
                opts.partial = true;
            }
            "--sensitive" | "--sensitive-data-removal" => {
                opts.sensitive = true;
            }
            "--no-fetch" => {
                opts.no_fetch = true;
            }
            "--backup" => {
                opts.backup = true;
            }
            "--backup-path" => {
                opts.backup_path = Some(PathBuf::from(require_arg_value(
                    &mut it,
                    "--backup-path requires a value",
                )?));
            }
            "--date-shift" => {
                let v = require_arg_value(&mut it, "--date-shift requires DURATION")?;
                opts.date_shift = Some(parse_duration(&v)?);
            }
            "--date-set" => {
                let v = require_arg_value(&mut it, "--date-set requires TIMESTAMP")?;
                opts.date_set = Some(parse_timestamp(&v)?);
            }
            "--fe_stream_override" => {
                guard_debug("--fe_stream_override", opts.debug_mode)?;
                let p = require_arg_value(&mut it, "--fe_stream_override requires FILE")?;
                opts.fe_stream_override = Some(PathBuf::from(p));
            }
            "-h" | "--help" => {
                print_help(opts.debug_mode);
                return Err(FilterRepoError::exit(0));
            }
            "-V" | "--version" => {
                print_version();
                return Err(FilterRepoError::exit(0));
            }
            other => {
                return Err(FilterRepoError::invalid_options(format!(
                    "Unknown argument: {}",
                    other
                )));
            }
        }
    }

    if opts.refs.is_empty() {
        opts.refs.push("--all".into());
    }
    let config_target = if let Some(path) = config_override {
        Some((path, true))
    } else {
        Some((opts.source.join(".filter-repo-rs.toml"), false))
    };

    if let Some((path, explicit)) = config_target {
        match apply_config_from_file(&mut opts, &path) {
            Ok(()) => {}
            Err(FilterRepoError::Io(err)) => {
                use std::io::ErrorKind;
                if explicit || err.kind() != ErrorKind::NotFound {
                    return Err(FilterRepoError::invalid_options(format!(
                        "failed to read config at {}: {}",
                        path.display(),
                        err
                    )));
                }
            }
            Err(FilterRepoError::InvalidOptions(msg)) => {
                return Err(FilterRepoError::invalid_options(format!(
                    "failed to parse config at {}: {}",
                    path.display(),
                    msg
                )));
            }
            Err(other) => return Err(other),
        }
    }

    // Analyze-only CLI flags (e.g. --analyze-top, --analyze-json, thresholds)
    // imply analyze mode: they have no effect on a rewrite, and analysis is a
    // read-only operation that must not fall through to the write path (which
    // is gated by already-ran detection).
    if overrides.any_set() {
        opts.mode = Mode::Analyze;
    }
    if opts.preview_json && (opts.mode != Mode::Filter || opts.detect_secrets) {
        return Err(FilterRepoError::invalid_options(
            "--preview-json cannot be combined with analysis or secret detection",
        ));
    }

    overrides.apply(&mut opts.analyze);
    let caps = gitutil::probe_git_capabilities().map_err(|err| {
        FilterRepoError::invalid_options(format!("failed to probe git capabilities: {err}"))
    })?;
    opts.apply_git_capabilities(caps)?;

    // Default cleanup behavior: align with git-filter-repo semantics
    // Run post-import cleanup (reflog expire + git gc) by default unless
    // doing a partial rewrite or in dry-run. If the user explicitly
    // requested a cleanup mode, that takes precedence.
    if matches!(opts.cleanup, CleanupMode::None) && !opts.partial && !opts.dry_run {
        opts.cleanup = CleanupMode::Standard;
    }

    Ok(opts)
}

pub(crate) fn valid_ref_argument(value: &str) -> bool {
    value == "--all" || (!value.trim().is_empty() && !value.starts_with('-'))
}

fn looks_like_option(value: &str) -> bool {
    value.starts_with("--") || matches!(value, "-f" | "-h" | "-V")
}

fn require_arg_value(
    it: &mut std::vec::IntoIter<String>,
    message: &'static str,
) -> Result<String, FilterRepoError> {
    it.next()
        .filter(|value| !looks_like_option(value))
        .ok_or_else(|| FilterRepoError::invalid_options(message))
}

fn apply_config_from_file(opts: &mut Options, path: &Path) -> Result<(), FilterRepoError> {
    let raw = fs::read_to_string(path)?;
    let config: FileConfig = toml::from_str(&raw).map_err(|err| {
        let location = err
            .span()
            .map(|span| {
                let line = raw.as_bytes()[..span.start]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
                    + 1;
                format!(" near line {line}")
            })
            .unwrap_or_default();
        FilterRepoError::invalid_options(format!(
            "invalid TOML configuration{location}\n{}",
            config_assignment_note("analyze.thresholds.warn_total_bytes")
        ))
    })?;

    if let Some(analyze) = config.analyze {
        if let Some(json) = analyze.json {
            opts.analyze.json = json;
        }
        if let Some(top) = analyze.top {
            opts.analyze.top = top.max(1);
        }
        if let Some(thresholds) = analyze.thresholds {
            guard_debug("analyze.thresholds.*", opts.debug_mode)?;
            thresholds.apply(&mut opts.analyze.thresholds);
        }
    }

    Ok(())
}

fn parse_legacy_cleanup_value(value: &str, opts: &mut Options) -> Result<(), FilterRepoError> {
    enforce_legacy_cleanup_allowed()?;
    warn_legacy_cleanup_usage(value);
    opts.cleanup = match value {
        "none" => CleanupMode::None,
        "standard" => CleanupMode::Standard,
        "aggressive" => {
            guard_debug("--cleanup aggressive", opts.debug_mode)?;
            CleanupMode::Aggressive
        }
        other => {
            return Err(FilterRepoError::invalid_options(format!(
                "--cleanup: unknown mode '{}'",
                other
            )));
        }
    };
    Ok(())
}

fn warn_legacy_cleanup_usage(mode: &str) {
    if !legacy_warning_once(&format!("cleanup:{mode}")) {
        return;
    }

    match mode {
        "none" => {
            eprintln!(
        "warning: --cleanup=none is deprecated; simply omit --cleanup to keep cleanup disabled."
      );
        }
        "standard" => {
            eprintln!(
        "warning: --cleanup=standard is deprecated; use --cleanup (boolean) to request standard cleanup."
      );
        }
        "aggressive" => {
            eprintln!(
        "warning: --cleanup=aggressive is deprecated; use --cleanup-aggressive in debug mode if you need the old aggressive behavior."
      );
        }
        _ => {
            eprintln!(
        "warning: --cleanup with an explicit value is deprecated; use --cleanup or --cleanup-aggressive instead."
      );
        }
    }
    eprintln!("note: use --cleanup for standard cleanup; --cleanup-aggressive remains debug-only.");
}

fn legacy_warning_once(key: &str) -> bool {
    static WARNED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let warned_set = WARNED.get_or_init(|| Mutex::new(HashSet::new()));
    let mut warned = warned_set.lock().expect("Mutex poisoned");
    warned.insert(key.to_string())
}

fn enforce_legacy_cleanup_allowed() -> Result<(), FilterRepoError> {
    if LEGACY_CLEANUP_SYNTAX_ALLOWED && !stage3_env_toggle_enabled(LEGACY_CLEANUP_STAGE3_ENV) {
        return Ok(());
    }

    Err(FilterRepoError::invalid_options(
        "legacy --cleanup=<mode> syntax has been removed; use --cleanup or --cleanup-aggressive.",
    ))
}

fn enforce_legacy_analyze_flag_allowed(
    flag: &str,
    debug_mode: bool,
) -> Result<(), FilterRepoError> {
    if !LEGACY_ANALYZE_THRESHOLD_FLAGS_ALLOWED
        || stage3_env_toggle_enabled(LEGACY_ANALYZE_STAGE3_ENV)
    {
        return Err(FilterRepoError::invalid_options(format!(
            "{flag} is no longer accepted; configure analyze.thresholds.* in .filter-repo-rs.toml at the repo root, or in the file passed via --config, instead."
        )));
    }
    guard_debug(flag, debug_mode)
}

fn warn_legacy_analyze_threshold(flag: &str, config_key: &str) {
    if !legacy_warning_once(flag) {
        return;
    }

    eprintln!(
    "warning: {flag} is deprecated; set {config_key} in your .filter-repo-rs.toml (or --config) file instead."
  );
    eprintln!("{}", config_assignment_note(config_key));
}

fn config_assignment_note(config_key: &str) -> String {
    format!(
        "note: put `{}` in `.filter-repo-rs.toml` at the repo root, or in the file passed via `--config`.",
        config_assignment_example(config_key)
    )
}

fn config_assignment_example(config_key: &str) -> String {
    let example_value = if config_key.ends_with("_bytes") {
        "1048576"
    } else {
        "1"
    };
    format!("{config_key} = {example_value}")
}

fn debug_mode_enabled(args: &[String]) -> bool {
    use std::env;
    if matches!(env::var("FRRS_DEBUG"), Ok(val) if debug_env_flag_enabled(&val)) {
        return true;
    }
    args.iter().any(|arg| arg == "--debug-mode")
}

fn debug_env_flag_enabled(raw: &str) -> bool {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    !matches!(normalized.as_str(), "0" | "false" | "no" | "off")
}

fn stage3_env_toggle_enabled(var: &str) -> bool {
    matches!(std::env::var(var), Ok(val) if debug_env_flag_enabled(&val))
}

fn guard_debug(flag: &str, debug_mode: bool) -> Result<(), FilterRepoError> {
    if !debug_mode {
        return Err(FilterRepoError::invalid_options(format!(
            "{flag} is gated behind debug mode. Set FRRS_DEBUG=1 or pass --debug-mode to access debug-only flags."
        )));
    }
    Ok(())
}

fn parse_integer_allowing_underscores<T>(s: &str) -> Result<T, T::Err>
where
    T: std::str::FromStr,
{
    let normalized: Cow<'_, str> = if s.contains('_') {
        Cow::Owned(s.replace('_', ""))
    } else {
        Cow::Borrowed(s)
    };

    normalized.parse::<T>()
}

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;

fn parse_max_blob_size(s: &str) -> Result<usize, ()> {
    if s.is_empty() {
        return Err(());
    }

    let (number, multiplier) = match s.chars().last().map(|ch| ch.to_ascii_uppercase()) {
        Some('K') => (&s[..s.len() - 1], KIB),
        Some('M') => (&s[..s.len() - 1], MIB),
        Some('G') => (&s[..s.len() - 1], GIB),
        Some(ch) if ch.is_ascii_alphabetic() => return Err(()),
        _ => (s, 1u64),
    };

    if number.is_empty() {
        return Err(());
    }

    let value = parse_integer_allowing_underscores::<u64>(number).map_err(|_| ())?;
    let scaled = value.checked_mul(multiplier).ok_or(())?;

    usize::try_from(scaled).map_err(|_| ())
}

fn parse_u64(s: &str, flag: &str) -> Result<u64, FilterRepoError> {
    parse_integer_allowing_underscores::<u64>(s).map_err(|_| {
        FilterRepoError::invalid_options(format!("{} expects an integer number", flag))
    })
}

fn parse_usize(s: &str, flag: &str) -> Result<usize, FilterRepoError> {
    parse_integer_allowing_underscores::<usize>(s).map_err(|_| {
        FilterRepoError::invalid_options(format!("{} expects an integer number", flag))
    })
}

fn parse_duration(s: &str) -> Result<i64, FilterRepoError> {
    let s = s.trim();
    let (sign, rest) = if let Some(stripped) = s.strip_prefix('+') {
        (1, stripped)
    } else if let Some(stripped) = s.strip_prefix('-') {
        (-1, stripped)
    } else {
        (1, s)
    };

    let parts: Vec<&str> = rest.split_whitespace().collect();
    let mut total_seconds: i64 = 0;

    for i in (0..parts.len()).step_by(2) {
        if i + 1 >= parts.len() {
            return Err(FilterRepoError::invalid_options(
                "--date-shift expects format like '+2 hours' or '-1 day 3 hours'",
            ));
        }

        let value = parse_integer_allowing_underscores::<i64>(parts[i]).map_err(|_| {
            FilterRepoError::invalid_options(format!("--date-shift: invalid number '{}'", parts[i]))
        })?;

        let unit = parts[i + 1].to_lowercase();
        let multiplier = match unit.as_str() {
            "second" | "seconds" | "s" => 1,
            "minute" | "minutes" | "min" | "mins" | "m" => 60,
            "hour" | "hours" | "h" => 3600,
            "day" | "days" | "d" => 86400,
            "week" | "weeks" | "w" => 604800,
            "month" | "months" | "mo" => 2592000,
            "year" | "years" | "y" => 31536000,
            _ => {
                return Err(FilterRepoError::invalid_options(format!(
                    "--date-shift: unknown unit '{}'",
                    parts[i + 1]
                )));
            }
        };

        total_seconds = total_seconds.saturating_add(value.saturating_mul(multiplier));
    }

    Ok(total_seconds.saturating_mul(sign))
}

fn parse_timestamp(s: &str) -> Result<i64, FilterRepoError> {
    let s = s.trim();

    if let Ok(ts) = s.parse::<i64>() {
        return Ok(ts);
    }

    if let Ok(ts) = parse_integer_allowing_underscores::<i64>(s) {
        return Ok(ts);
    }

    if let Ok(dt) = time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339) {
        return Ok(dt.unix_timestamp());
    }

    for fmt in [
        "[year]-[month]-[day] [hour]:[minute]:[second]",
        "[year]-[month]-[day]T[hour]:[minute]:[second]",
        "[year]-[month]-[day] [hour]:[minute]",
        "[year]-[month]-[day]",
        "[year]/[month]/[day] [hour]:[minute]:[second]",
        "[year]/[month]/[day]",
    ] {
        if let Ok(desc) = time::format_description::parse(fmt) {
            if let Ok(pdt) = time::PrimitiveDateTime::parse(s, &desc) {
                return Ok(pdt.assume_utc().unix_timestamp());
            }
            // Also try as date-only (for formats like "[year]-[month]-[day]")
            if let Ok(date) = time::Date::parse(s, &desc) {
                return Ok(date.midnight().assume_utc().unix_timestamp());
            }
        }
    }

    Err(FilterRepoError::invalid_options(format!(
        "--date-set: invalid timestamp '{}'. Expected: Unix timestamp (e.g., '1700000000') or ISO 8601 (e.g., '2024-01-01T00:00:00Z')",
        s
    )))
}

#[derive(Debug, Clone)]
struct HelpOption {
    name: String,
    description: Vec<String>,
}

#[derive(Debug, Clone)]
struct HelpSection {
    title: String,
    options: Vec<HelpOption>,
}

/// ANSI escape codes for terminal styling
const ANSI_BOLD_BRIGHT_BLUE: &str = "\x1b[1;94m";
const ANSI_RESET: &str = "\x1b[0m";
const ANSI_DIM: &str = "\x1b[2m";

/// Check if color output should be disabled
fn color_disabled() -> bool {
    std::env::var("NO_COLOR").is_ok() || std::env::var("TERM").unwrap_or_default() == "dumb"
}

/// Known parameter placeholder keywords to highlight
const PARAM_KEYWORDS: &[&str] = &[
    "FILE",
    "DIR",
    "PATH",
    "REF",
    "PREFIX",
    "GLOB",
    "REGEX",
    "BYTES",
    "DURATION",
    "TIMESTAMP",
    "OLD",
    "NEW",
    "D",
    "N",
    "MODE",
    "COUNT",
    "LENGTH",
    "DAYS",
    "HOURS",
    "MINUTES",
    "SECONDS",
    "DURATION",
    "SIZE",
    "ID",
    "IDS",
    "EMAIL",
    "NAME",
    "REASON",
    "VARIANT",
    "COMMIT",
    "GIT_DIR",
    "GIT_WORK_TREE",
];

/// Highlight parameter placeholders in option names
/// Examples:
///   "--replace-text FILE" -> "--replace-text \x1b[1mFILE\x1b[0m"
///   "--prune-empty {always|auto|never}" -> "--prune-empty \x1b[2m{always|auto|never}\x1b[0m"
fn highlight_option_name(name: &str) -> String {
    // Only highlight if it looks like a CLI option (starts with -)
    if !name.starts_with('-') || color_disabled() {
        return name.to_string();
    }

    let mut result = name.to_string();

    // Highlight braced options like {always|auto|never}
    result = highlight_braced_options(&result);

    // Highlight known parameter keywords
    for keyword in PARAM_KEYWORDS {
        result = highlight_keyword(&result, keyword);
    }

    result
}

/// Highlight content within braces like {always|auto|never}
fn highlight_braced_options(s: &str) -> String {
    let mut result = String::new();
    let chars = s.chars().peekable();
    let mut in_braces = false;
    let mut brace_buffer = String::new();

    for ch in chars {
        if ch == '{' && !in_braces {
            in_braces = true;
            brace_buffer.push(ch);
        } else if ch == '}' && in_braces {
            brace_buffer.push(ch);
            result.push_str(ANSI_DIM);
            result.push_str(&brace_buffer);
            result.push_str(ANSI_RESET);
            brace_buffer.clear();
            in_braces = false;
        } else if in_braces {
            brace_buffer.push(ch);
        } else {
            result.push(ch);
        }
    }

    // Unclosed braces - still highlight them
    if in_braces && !brace_buffer.is_empty() {
        result.push_str(ANSI_DIM);
        result.push_str(&brace_buffer);
        result.push_str(ANSI_RESET);
    }

    result
}

/// Highlight a specific keyword in the string (using bold blue color)
fn highlight_keyword(s: &str, keyword: &str) -> String {
    let pattern = format!(" {} ", keyword);
    let replacement = format!(" {}{}{} ", ANSI_BOLD_BRIGHT_BLUE, keyword, ANSI_RESET);

    // Handle keyword at end of string or before specific separators
    let mut result = s.replace(&pattern, &replacement);

    // Handle keyword followed by common separators like : ) ]
    for sep in [':', ')', ']', ',', '.'] {
        let pattern2 = format!(" {}{}", keyword, sep);
        let replacement2 = format!(" {}{}{}{}", ANSI_BOLD_BRIGHT_BLUE, keyword, ANSI_RESET, sep);
        result = result.replace(&pattern2, &replacement2);
    }

    // Handle keyword at end of string
    if result.ends_with(keyword) {
        let replacement_end = format!("{}{}{}", ANSI_BOLD_BRIGHT_BLUE, keyword, ANSI_RESET);
        result = format!(
            "{}{}",
            &result[..result.len() - keyword.len()],
            replacement_end
        );
    }

    result
}

fn format_help_option(option: &HelpOption, _align_width: usize) -> String {
    let mut result = String::new();
    let indent = "  ";
    let desc_indent = "    "; // 4 spaces for description alignment

    if option.description.is_empty() {
        return format!("{}{}", indent, highlight_option_name(&option.name));
    }

    // Handle empty name (description-only lines)
    if option.name.is_empty() {
        for line in &option.description {
            result.push_str(&format!("{}{}\n", desc_indent, line));
        }
        return result;
    }

    // Option name on its own line (with highlighted parameters)
    result.push_str(&format!(
        "{}{}\n",
        indent,
        highlight_option_name(&option.name)
    ));

    // All description lines with consistent indentation
    for line in &option.description {
        result.push_str(&format!("{}{}\n", desc_indent, line));
    }

    result
}

fn format_help_section(section: &HelpSection) -> String {
    if section.options.is_empty() {
        return format!("{}\n", section.title);
    }

    // Calculate the maximum width needed for alignment
    let max_name_width = section
        .options
        .iter()
        .map(|opt| opt.name.len())
        .max()
        .unwrap_or(0);

    // Ensure minimum alignment width for readability
    let align_width = (max_name_width + 2).max(25);

    let mut result = String::new();
    result.push_str(&format!("{}\n", section.title));

    for option in &section.options {
        result.push_str(&format_help_option(option, align_width));
    }

    result.push('\n');
    result
}

fn get_base_help_sections() -> Vec<HelpSection> {
    vec![
        HelpSection {
            title: "Repository & ref selection:".to_string(),
            options: vec![
                HelpOption {
                    name: "--source DIR".to_string(),
                    description: vec!["Source Git working directory (default: .)".to_string()],
                },
                HelpOption {
                    name: "--target DIR".to_string(),
                    description: vec!["Target Git working directory (default: .)".to_string()],
                },
                HelpOption {
                    name: "--ref, --refs REF".to_string(),
                    description: vec![
                        "Ref to export. Repeatable. Defaults to --all.".to_string(),
                        "One value per flag. Replaces the default and implies --partial."
                            .to_string(),
                    ],
                },
                HelpOption {
                    name: "--no-data".to_string(),
                    description: vec!["Do not include blob data in fast-export".to_string()],
                },
            ],
        },
        HelpSection {
            title: "Path selection & rewriting:".to_string(),
            options: vec![
                HelpOption {
                    name: "--path PREFIX".to_string(),
                    description: vec![
                        "Match a byte prefix, including longer filenames. Repeatable.".to_string(),
                    ],
                },
                HelpOption {
                    name: "--path-glob GLOB".to_string(),
                    description: vec!["Include by glob. Repeatable.".to_string()],
                },
                HelpOption {
                    name: "--path-regex REGEX".to_string(),
                    description: vec!["Include by Rust regex. Repeatable.".to_string()],
                },
                HelpOption {
                    name: "--invert-paths".to_string(),
                    description: vec!["Invert path selection (drop matches)".to_string()],
                },
                HelpOption {
                    name: "--path-rename OLD:NEW".to_string(),
                    description: vec!["Rename path prefix in file changes".to_string()],
                },
                HelpOption {
                    name: "--subdirectory-filter D".to_string(),
                    description: vec!["Equivalent to --path D/ --path-rename D/:".to_string()],
                },
                HelpOption {
                    name: "--to-subdirectory-filter D".to_string(),
                    description: vec!["Equivalent to --path-rename :D/".to_string()],
                },
            ],
        },
        HelpSection {
            title: "Blob filtering & redaction:".to_string(),
            options: vec![
                HelpOption {
                    name: "--replace-text FILE".to_string(),
                    description: vec![
                        "Literal/regex (feature-gated) replacements for blobs".to_string()
                    ],
                },
                HelpOption {
                    name: "--max-blob-size BYTES".to_string(),
                    description: vec!["Drop blobs larger than BYTES".to_string()],
                },
                HelpOption {
                    name: "--strip-blobs-with-ids FILE".to_string(),
                    description: vec!["Drop blobs by 40-hex id (one per line)".to_string()],
                },
            ],
        },
        HelpSection {
            title: "Commit, tag & ref updates:".to_string(),
            options: vec![
                HelpOption {
                    name: "--replace-message FILE".to_string(),
                    description: vec!["Literal replacements in commit/tag messages".to_string()],
                },
                HelpOption {
                    name: "--mailmap FILE".to_string(),
                    description: vec![
                        "Use mailmap file to rewrite author/committer names and emails".to_string(),
                        "Format: New Name <new@email> <old@email>".to_string(),
                        "(see git-filter-repo and git-shortlog documentation)".to_string(),
                    ],
                },
                HelpOption {
                    name: "--author-rewrite FILE".to_string(),
                    description: vec![
                        "Rewrite author name/email using rules file".to_string(),
                        "Format: oldName==>newName (one per line)".to_string(),
                    ],
                },
                HelpOption {
                    name: "--committer-rewrite FILE".to_string(),
                    description: vec![
                        "Rewrite committer name/email using rules file".to_string(),
                        "Format: oldName==>newName (one per line)".to_string(),
                    ],
                },
                HelpOption {
                    name: "--email-rewrite FILE".to_string(),
                    description: vec![
                        "Rewrite email addresses using rules file".to_string(),
                        "Format: oldEmail==>newEmail (one per line)".to_string(),
                    ],
                },
                HelpOption {
                    name: "--tag-rename OLD:NEW".to_string(),
                    description: vec!["Rename tags with given prefix".to_string()],
                },
                HelpOption {
                    name: "--branch-rename OLD:NEW".to_string(),
                    description: vec!["Rename branches with given prefix".to_string()],
                },
                HelpOption {
                    name: "--date-shift DURATION".to_string(),
                    description: vec![
                        "Shift all commit timestamps by duration".to_string(),
                        "Format: \"+2 hours\", \"-1 day 3 hours\", \"+30 minutes\"".to_string(),
                    ],
                },
                HelpOption {
                    name: "--date-set TIMESTAMP".to_string(),
                    description: vec![
                        "Set all commit timestamps to fixed value".to_string(),
                        "Format: Unix timestamp or ISO 8601 (e.g., 2024-01-01T00:00:00Z)"
                            .to_string(),
                    ],
                },
            ],
        },
        HelpSection {
            title: "Commit pruning & merges:".to_string(),
            options: vec![
                HelpOption {
                    name: "--prune-empty {always|auto|never}".to_string(),
                    description: vec![
                        "Control pruning of empty non-merge commits (default: auto)".to_string(),
                        "  always: Always prune empty commits".to_string(),
                        "  auto: Prune empty commits (smart defaults)".to_string(),
                        "  never: Keep all empty commits".to_string(),
                    ],
                },
                HelpOption {
                    name: "--prune-degenerate {always|auto|never}".to_string(),
                    description: vec![
                        "Control pruning of empty degenerate merges (default: auto)".to_string(),
                        "  Degenerate merge: Merge that becomes <2 parents after filtering"
                            .to_string(),
                        "  always: Always prune degenerate merges".to_string(),
                        "  auto: Prune degenerate merges unless --no-ff is set".to_string(),
                        "  never: Keep all degenerate merges".to_string(),
                    ],
                },
                HelpOption {
                    name: "--no-ff".to_string(),
                    description: vec![
                        "Keep degenerate merges (do not fast-forward merges)".to_string(),
                        "Overrides --prune-degenerate=auto for merge commits".to_string(),
                    ],
                },
            ],
        },
        HelpSection {
            title: "Execution behavior & output:".to_string(),
            options: vec![
                HelpOption {
                    name: "--write-report".to_string(),
                    description: vec![
                        "Write report.txt under .git/filter-repo/ (preview/ for dry runs)"
                            .to_string(),
                    ],
                },
                HelpOption {
                    name: "--write-report-json".to_string(),
                    description: vec![
                        "Write report.json beside the text summary. No stream dumps.".to_string(),
                    ],
                },
                HelpOption {
                    name: "--path-compat-policy {sanitize|skip|error}".to_string(),
                    description: vec![
                        "Windows path compatibility policy for rebuilt paths".to_string(),
                        "Current scope: enforced only when running on Windows hosts".to_string(),
                    ],
                },
                HelpOption {
                    name: "--cleanup".to_string(),
                    description: vec![
                        "Run post-import cleanup (reflog expire + git gc)".to_string(),
                        "Defaults to on for full rewrites; disabled with --partial or --dry-run."
                            .to_string(),
                    ],
                },
                HelpOption {
                    name: "--quiet".to_string(),
                    description: vec!["Reduce output noise".to_string()],
                },
                HelpOption {
                    name: "-f, --force".to_string(),
                    description: vec![
                        "Bypass safety prompts and checks where applicable".to_string()
                    ],
                },
                HelpOption {
                    name: "--enforce-sanity".to_string(),
                    description: vec![
                        "Explicitly enable safety checks (default behavior)".to_string()
                    ],
                },
                HelpOption {
                    name: "--dry-run".to_string(),
                    description: vec![
                        "Preview local history without importing or updating rewrite metadata"
                            .to_string(),
                    ],
                },
                HelpOption {
                    name: "--preview-json".to_string(),
                    description: vec![
                        "Dry-run with one JSON result on stdout for path selector matches."
                            .to_string(),
                        "Counts file changes before path renaming, not rewritten commits."
                            .to_string(),
                    ],
                },
                HelpOption {
                    name: "--dump-streams".to_string(),
                    description: vec![
                        "Save original and filtered exports in debug/. Both may contain secrets."
                            .to_string(),
                    ],
                },
                HelpOption {
                    name: "--detect-secrets".to_string(),
                    description: vec![
                        "Detect likely secret values in reachable history".to_string(),
                        "and write matches to detected-secrets.txt".to_string(),
                    ],
                },
                HelpOption {
                    name: "--detect-pattern REGEX".to_string(),
                    description: vec![
                        "Additional regex pattern for --detect-secrets".to_string(),
                        "Repeatable. First capture group is used when present.".to_string(),
                    ],
                },
                HelpOption {
                    name: "--partial".to_string(),
                    description: vec!["Only rewrite current repo; skip remote cleanup".to_string()],
                },
                HelpOption {
                    name: "--sensitive".to_string(),
                    description: vec![
                        "Enable sensitive-history mode (fetch all refs,".to_string(),
                        "avoid remote cleanup; see --no-fetch)".to_string(),
                    ],
                },
                HelpOption {
                    name: "--no-fetch".to_string(),
                    description: vec![
                        "In sensitive mode, skip fetching refs from origin".to_string()
                    ],
                },
            ],
        },
        HelpSection {
            title: "Safety & backup:".to_string(),
            options: vec![
                HelpOption {
                    name: "--backup".to_string(),
                    description: vec![
                        "Create a backup bundle of selected refs before".to_string(),
                        "rewriting (skipped with --dry-run)".to_string(),
                    ],
                },
                HelpOption {
                    name: "--backup-path PATH".to_string(),
                    description: vec![
                        "Destination directory or file for the bundle.".to_string(),
                        "If PATH is a directory, a timestamped filename".to_string(),
                        "is generated. If PATH has an extension, that".to_string(),
                        "exact file is written. Defaults to".to_string(),
                        ".git/filter-repo/backup-<timestamp>.bundle".to_string(),
                    ],
                },
            ],
        },
        HelpSection {
            title: "Repository analysis:".to_string(),
            options: vec![
                HelpOption {
                    name: "--analyze".to_string(),
                    description: vec!["Collect repository metrics instead of rewriting".to_string()],
                },
                HelpOption {
                    name: "--analyze-json".to_string(),
                    description: vec!["Emit JSON-formatted analysis report".to_string()],
                },
                HelpOption {
                    name: "--analyze-top N".to_string(),
                    description: vec![
                        "Number of largest blobs/trees to show (default: 10)".to_string()
                    ],
                },
            ],
        },
    ]
}

fn get_debug_help_sections() -> Vec<HelpSection> {
    vec![
        HelpSection {
            title: "Debug / fast-export passthrough (require --debug-mode or FRRS_DEBUG=1):"
                .to_string(),
            options: vec![
                HelpOption {
                    name: "--date-order".to_string(),
                    description: vec![
                        "Request date-order traversal from git fast-export".to_string()
                    ],
                },
                HelpOption {
                    name: "--no-reencode".to_string(),
                    description: vec!["Disable re-encoding of commit/tag messages".to_string()],
                },
                HelpOption {
                    name: "--no-quotepath".to_string(),
                    description: vec!["Disable Git's path quoting for non-ASCII".to_string()],
                },
                HelpOption {
                    name: "--no-mark-tags".to_string(),
                    description: vec!["Do not mark annotated tags in fast-export".to_string()],
                },
                HelpOption {
                    name: "--mark-tags".to_string(),
                    description: vec!["Explicitly mark annotated tags in fast-export".to_string()],
                },
            ],
        },
        HelpSection {
            title: "Debug / analysis thresholds (require --debug-mode or FRRS_DEBUG=1):"
                .to_string(),
            options: vec![HelpOption {
                name: "".to_string(), // Empty name for description-only line
                description: vec![
                    "Configure analyze.thresholds.* via .filter-repo-rs.toml or --config."
                        .to_string(),
                    "Legacy --analyze-*-warn CLI flags remain for compatibility but emit warnings."
                        .to_string(),
                ],
            }],
        },
        HelpSection {
            title: "Debug / cleanup behavior (require --debug-mode or FRRS_DEBUG=1):".to_string(),
            options: vec![
                HelpOption {
                    name: "--no-reset".to_string(),
                    description: vec!["Skip final 'git reset --hard' in target".to_string()],
                },
                HelpOption {
                    name: "--cleanup-aggressive".to_string(),
                    description: vec![
                        "Extend cleanup with git gc --aggressive and".to_string(),
                        "--expire-unreachable=now".to_string(),
                    ],
                },
            ],
        },
        HelpSection {
            title: "Debug / stream overrides (require --debug-mode or FRRS_DEBUG=1):".to_string(),
            options: vec![HelpOption {
                name: "--fe_stream_override FILE".to_string(),
                description: vec!["Read fast-export stream from FILE instead of git".to_string()],
            }],
        },
    ]
}

fn get_misc_help_section() -> HelpSection {
    HelpSection {
        title: "Misc:".to_string(),
        options: vec![
            HelpOption {
                name: "--config FILE".to_string(),
                description: vec![
                    "Load options from TOML config file (default: <source>/.filter-repo-rs.toml)"
                        .to_string(),
                ],
            },
            HelpOption {
                name: "--debug-mode".to_string(),
                description: vec!["Enable debug/test flags (same as FRRS_DEBUG=1)".to_string()],
            },
            HelpOption {
                name: "-h, --help".to_string(),
                description: vec!["Show this help message".to_string()],
            },
            HelpOption {
                name: "-V, --version".to_string(),
                description: vec!["Show version information".to_string()],
            },
        ],
    }
}

fn get_examples_help_section() -> HelpSection {
    HelpSection {
        title: "Examples:".to_string(),
        options: vec![
            HelpOption {
                name: "Analyze only".to_string(),
                description: vec!["filter-repo-rs --analyze --analyze-top 20".to_string()],
            },
            HelpOption {
                name: "Preview moving src/ to the repository root".to_string(),
                description: vec![
                    "filter-repo-rs --preview-json --path src/ --path-rename src/:".to_string(),
                ],
            },
            HelpOption {
                name: "Dry-run secret detection".to_string(),
                description: vec!["filter-repo-rs --detect-secrets --dry-run".to_string()],
            },
        ],
    }
}

pub fn print_version() {
    println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
}

pub fn print_help(debug_mode: bool) {
    println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    println!("Usage: filter-repo-rs [options]");
    println!();

    // Print base help sections
    for section in get_base_help_sections() {
        print!("{}", format_help_section(&section));
    }

    // Print debug sections if in debug mode
    if debug_mode {
        for section in get_debug_help_sections() {
            print!("{}", format_help_section(&section));
        }
    }

    // Print misc section
    print!("{}", format_help_section(&get_misc_help_section()));

    // Print usage examples
    print!("{}", format_help_section(&get_examples_help_section()));
}
