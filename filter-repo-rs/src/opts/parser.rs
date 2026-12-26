//! Argument decoding only. Environment, config I/O, Git and presentation
//! belong to the caller, so a help request can finish before opening a file.
use std::path::PathBuf;

use regex::bytes::Regex;

use super::config::AnalyzeOverrides;
use super::values::{parse_duration, parse_size_bytes, parse_timestamp, parse_u64, parse_usize};
use super::{
    guard_debug, valid_ref_argument, CleanupMode, Mode, Options, OversizePolicy, PruneMode,
};
use crate::error::FilterRepoError;
use crate::pathutil::{normalize_cli_glob_str, normalize_cli_path_str, PathCompatPolicy};

#[derive(Default)]
pub(super) struct Settings {
    pub debug: bool,
    pub disable_legacy_cleanup: bool,
    pub disable_legacy_thresholds: bool,
}

pub(super) enum Warning<'a> {
    Cleanup(&'a str),
    Threshold {
        flag: &'a str,
        config_key: &'static str,
    },
}

pub(super) enum Action {
    Help { debug: bool },
    Version,
    Run(Box<Arguments>),
}

pub(super) struct Arguments {
    pub options: Options,
    pub oversize: OversizePolicy,
    pub explicit_target: bool,
    pub config: Option<PathBuf>,
    pub overrides: AnalyzeOverrides,
    // An omitted flag and an explicit CleanupMode::None have different defaults.
    pub cleanup: Option<CleanupMode>,
}

type Args = std::iter::Peekable<std::vec::IntoIter<String>>;

pub(super) fn parse(
    args: Vec<String>,
    settings: &Settings,
    mut warn: impl FnMut(Warning<'_>),
) -> Result<Action, FilterRepoError> {
    let (args, config) = extract_config(args)?;
    let mut opts = Options {
        debug_mode: settings.debug || args.iter().any(|arg| arg == "--debug-mode"),
        refs: Vec::new(),
        ..Options::default()
    };
    let mut overrides = AnalyzeOverrides::default();
    let mut explicit_target = false;
    let mut cleanup = None;
    let mut oversize = OversizePolicy::default();
    let mut it = args.into_iter().peekable();
    while let Some(arg) = it.next() {
        let flag = arg.as_str();
        // All legacy threshold options have the same gating, warning and
        // precedence. Only their field, value type and missing-value hint differ.
        macro_rules! threshold {
            ($field:ident, $parse:ident, $unit:literal) => {{
                if settings.disable_legacy_thresholds {
                    return Err(FilterRepoError::invalid_options(format!(
                        "{flag} is no longer accepted; configure analyze.thresholds.* in .filter-repo-rs.toml at the repo root, or in the file passed via --config, instead."
                    )));
                }
                guard_debug(flag, opts.debug_mode)?;
                warn(Warning::Threshold { flag, config_key: concat!("analyze.thresholds.", stringify!($field)) });
                let value = require_arg_value(&mut it, &format!("{flag} requires {}", $unit))?;
                overrides.thresholds.$field = Some($parse(&value, flag)?);
            }};
        }

        match flag {
            "--analyze" => opts.mode = Mode::Analyze,
            "--analyze-json" => overrides.json = Some(true),
            "--analyze-top" => {
                let value = require_arg_value(&mut it, "--analyze-top requires COUNT")?;
                overrides.top = Some(parse_usize(&value, flag)?);
            }
            "--analyze-total-warn" => threshold!(warn_total_bytes, parse_u64, "BYTES"),
            "--analyze-total-critical" => threshold!(crit_total_bytes, parse_u64, "BYTES"),
            "--analyze-large-blob" => threshold!(warn_blob_bytes, parse_u64, "BYTES"),
            "--analyze-ref-warn" => threshold!(warn_ref_count, parse_usize, "COUNT"),
            "--analyze-object-warn" => threshold!(warn_object_count, parse_usize, "COUNT"),
            "--analyze-tree-entries" => threshold!(warn_tree_entries, parse_usize, "COUNT"),
            "--analyze-path-length" => threshold!(warn_path_length, parse_usize, "LENGTH"),
            "--analyze-duplicate-paths" => threshold!(warn_duplicate_paths, parse_usize, "COUNT"),
            "--analyze-commit-msg-warn" => threshold!(warn_commit_msg_bytes, parse_usize, "BYTES"),
            "--analyze-max-parents-warn" => threshold!(warn_max_parents, parse_usize, "COUNT"),
            "--debug-mode" => continue,
            "--source" => {
                opts.source = PathBuf::from(require_arg_value(&mut it, "--source requires value")?)
            }
            "--target" => {
                explicit_target = true;
                opts.target = PathBuf::from(require_arg_value(&mut it, "--target requires value")?)
            }
            "--ref" | "--refs" => {
                // Preserve the explicit selection even for --refs --all,
                // whose revision list alone looks like the default.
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
                let norm = normalize_cli_path_str(&raw, /*allow_empty=*/ false).map_err(|msg| {
                    FilterRepoError::invalid_options(format!("invalid --path '{}': {}", raw, msg))
                })?;
                opts.paths.push(norm);
            }
            "--invert-paths" => {
                opts.invert_paths = true;
            }
            "--path-glob" => {
                let raw = require_arg_value(&mut it, "--path-glob requires value")?;
                let norm = normalize_cli_glob_str(&raw).map_err(|msg| {
                    FilterRepoError::invalid_options(format!(
                        "invalid --path-glob '{}': {}",
                        raw, msg
                    ))
                })?;
                opts.path_globs.push(norm);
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
                let (old, new_) = v.split_once(':').ok_or_else(|| {
                    FilterRepoError::invalid_options("--path-rename expects OLD:NEW")
                })?;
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
            "--subdirectory-filter" | "--to-subdirectory-filter" => {
                let dir = require_arg_value(&mut it, &format!("{flag} requires DIRECTORY"))?;
                let mut path = normalize_cli_path_str(&dir, false).map_err(|e| {
                    FilterRepoError::invalid_options(format!("invalid {flag} '{dir}': {e}"))
                })?;
                if !path.ends_with(b"/") {
                    path.push(b'/');
                }
                if flag == "--subdirectory-filter" {
                    opts.paths.push(path.clone());
                    opts.path_renames.push((path, Vec::new()));
                } else {
                    opts.path_renames.push((Vec::new(), path));
                }
            }
            "--tag-rename" | "--branch-rename" => {
                let value = require_arg_value(
                    &mut it,
                    &format!("{flag} requires OLD:NEW (either may be empty)"),
                )?;
                let (old, new) = value.split_once(':').ok_or_else(|| {
                    FilterRepoError::invalid_options(format!("{flag} expects OLD:NEW"))
                })?;
                let rename = Some((old.as_bytes().to_vec(), new.as_bytes().to_vec()));
                if flag == "--tag-rename" {
                    opts.tag_rename = rename;
                } else {
                    opts.branch_rename = rename;
                }
            }
            "--max-blob-size" => {
                let v = require_arg_value(&mut it, "--max-blob-size requires BYTES")?;
                let n = parse_size_bytes(&v).map_err(|_| {
                    FilterRepoError::invalid_options(
                        "--max-blob-size expects an integer number of bytes (optionally suffixed with K, M, or G)",
                    )
                })?;
                opts.max_blob_size = Some(n);
            }
            "--keep-last-small-blob" => oversize = OversizePolicy::KeepLastSmallBlob,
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
                cleanup = Some(
                    if let Some(value) =
                        it.next_if(|s| matches!(s.as_str(), "none" | "standard" | "aggressive"))
                    {
                        legacy_cleanup(&value, settings, opts.debug_mode, &mut warn)?
                    } else {
                        CleanupMode::Standard
                    },
                );
            }
            arg if arg.starts_with("--cleanup=") => {
                let value = &arg[10..];
                if value.is_empty() {
                    return Err(FilterRepoError::invalid_options(
                        "--cleanup= requires a value of none|standard|aggressive",
                    ));
                }
                cleanup = Some(legacy_cleanup(value, settings, opts.debug_mode, &mut warn)?);
            }
            "--cleanup-aggressive" => {
                guard_debug("--cleanup-aggressive", opts.debug_mode)?;
                cleanup = Some(CleanupMode::Aggressive);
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
            "--prune-empty" | "--prune-degenerate" => {
                let value = require_arg_value(
                    &mut it,
                    &format!("{flag} requires MODE (always|auto|never)"),
                )?;
                let mode = match value.as_str() {
                    "always" => PruneMode::Always,
                    "auto" => PruneMode::Auto,
                    "never" => PruneMode::Never,
                    _ => {
                        return Err(FilterRepoError::invalid_options(format!(
                            "{flag} expects one of always|auto|never"
                        )))
                    }
                };
                if flag == "--prune-empty" {
                    opts.prune_empty = mode;
                } else {
                    opts.prune_degenerate = mode;
                }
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
                return Ok(Action::Help {
                    debug: opts.debug_mode,
                })
            }
            "-V" | "--version" => return Ok(Action::Version),
            other => {
                return Err(FilterRepoError::invalid_options(format!(
                    "Unknown argument: {other}"
                )))
            }
        }
    }
    if opts.refs.is_empty() {
        opts.refs.push("--all".into());
    }
    if overrides.any_set() {
        opts.mode = Mode::Analyze;
    }
    Ok(Action::Run(Box::new(Arguments {
        options: opts,
        oversize,
        explicit_target,
        config,
        overrides,
        cleanup,
    })))
}

/// Pull out config flags before interpreting the remaining arguments. Preserve
/// the historical last-path-wins rule, including flags following --help.
fn extract_config(args: Vec<String>) -> Result<(Vec<String>, Option<PathBuf>), FilterRepoError> {
    let mut config = None;
    let mut rest = Vec::with_capacity(args.len());
    let mut it = args.into_iter().peekable();
    while let Some(arg) = it.next() {
        if arg == "--config" {
            config = Some(require_arg_value(&mut it, "--config requires a file path")?.into());
        } else if let Some(path) = arg.strip_prefix("--config=") {
            if path.is_empty() {
                return Err(FilterRepoError::invalid_options(
                    "--config= requires a file path",
                ));
            }
            config = Some(path.into());
        } else {
            rest.push(arg);
        }
    }
    Ok((rest, config))
}

fn legacy_cleanup(
    value: &str,
    settings: &Settings,
    debug: bool,
    warn: &mut impl FnMut(Warning<'_>),
) -> Result<CleanupMode, FilterRepoError> {
    if settings.disable_legacy_cleanup {
        return Err(FilterRepoError::invalid_options(
            "legacy --cleanup=<mode> syntax has been removed; use --cleanup or --cleanup-aggressive.",
        ));
    }
    warn(Warning::Cleanup(value));
    match value {
        "none" => Ok(CleanupMode::None),
        "standard" => Ok(CleanupMode::Standard),
        "aggressive" => {
            guard_debug("--cleanup aggressive", debug)?;
            Ok(CleanupMode::Aggressive)
        }
        other => Err(FilterRepoError::invalid_options(format!(
            "--cleanup: unknown mode '{other}'"
        ))),
    }
}

fn looks_like_option(value: &str) -> bool {
    value.starts_with("--") || matches!(value, "-f" | "-h" | "-V")
}

fn require_arg_value(it: &mut Args, message: &str) -> Result<String, FilterRepoError> {
    it.next()
        .filter(|value| !looks_like_option(value))
        .ok_or_else(|| FilterRepoError::invalid_options(message))
}
