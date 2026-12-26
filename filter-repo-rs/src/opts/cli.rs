//! CLI composition: capture process state once, then decode, load and probe.
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::error::FilterRepoError;
use crate::gitutil::{self, GitCapabilities};

use super::parser::{self, Action, Arguments, Settings};
use super::{config, help, warnings, AnalyzeConfig, CleanupMode, Mode, Options, OversizePolicy};

/// Stage-3 toggle: set to `false` to error out instead of accepting legacy cleanup syntax.
const LEGACY_CLEANUP_SYNTAX_ALLOWED: bool = true;
/// Stage-3 toggle: set to `false` to disable legacy --analyze-*-warn overrides entirely.
const LEGACY_ANALYZE_THRESHOLD_FLAGS_ALLOWED: bool = true;
const LEGACY_CLEANUP_STAGE3_ENV: &str = "FRRS_STAGE3_DISABLE_LEGACY_CLEANUP";
const LEGACY_ANALYZE_STAGE3_ENV: &str = "FRRS_STAGE3_DISABLE_LEGACY_ANALYZE_FLAGS";

/// Parse process arguments into the original 1.2 options type. Use
/// [`parse_args_with_policy`] for `--keep-last-small-blob`. This entry point
/// rejects the flag so that callers cannot silently lose the opt-in.
pub fn parse_args() -> Result<Options, FilterRepoError> {
    legacy_options(process_arguments()?)
}

fn legacy_options(args: Arguments) -> Result<Options, FilterRepoError> {
    if args.oversize != OversizePolicy::Delete {
        return Err(FilterRepoError::invalid_options(
            "--keep-last-small-blob requires opts::parse_args_with_policy()",
        ));
    }
    resolve_command(args).map(|(options, _)| options)
}

/// Parse process arguments with the explicit oversize policy. For rewrites,
/// pass it to [`Options::validated_rewrite_plan_with_oversize_policy`].
pub fn parse_args_with_policy() -> Result<(Options, OversizePolicy), FilterRepoError> {
    resolve_command(process_arguments()?)
}

fn process_arguments() -> Result<Arguments, FilterRepoError> {
    let settings = Settings {
        debug: enabled("FRRS_DEBUG"),
        disable_legacy_cleanup: !LEGACY_CLEANUP_SYNTAX_ALLOWED
            || enabled(LEGACY_CLEANUP_STAGE3_ENV),
        disable_legacy_thresholds: !LEGACY_ANALYZE_THRESHOLD_FLAGS_ALLOWED
            || enabled(LEGACY_ANALYZE_STAGE3_ENV),
    };
    let args = std::env::args().skip(1).collect();
    match parser::parse(args, &settings, warnings::present)? {
        Action::Help { debug } => help::print_help(debug),
        Action::Version => help::print_version(),
        Action::Run(args) => return Ok(*args),
    }
    Err(FilterRepoError::exit(0))
}

fn resolve_command(args: Arguments) -> Result<(Options, OversizePolicy), FilterRepoError> {
    let config = std::env::var("FILTER_REPO_RS_CONFIG")
        .ok()
        .map(PathBuf::from);
    resolve(args, config, gitutil::probe_git_capabilities)
}

fn resolve(
    args: Arguments,
    env_config: Option<PathBuf>,
    probe: impl FnOnce() -> std::io::Result<GitCapabilities>,
) -> Result<(Options, OversizePolicy), FilterRepoError> {
    let Arguments {
        options: mut opts,
        oversize,
        explicit_target,
        config: explicit,
        overrides,
        cleanup,
    } = args;
    let config = explicit.or(env_config);
    opts.analyze = load_config(&opts.source, config.as_deref(), opts.debug_mode)?;
    if opts.preview_json && (opts.mode != Mode::Filter || opts.detect_secrets) {
        return Err(FilterRepoError::invalid_options(
            "--preview-json cannot be combined with analysis or secret detection",
        ));
    }

    if opts.detect_secrets {
        opts.validate_detection_with_policy(oversize)?;
        opts.validate_detection_target(explicit_target)?;
    } else if opts.mode == Mode::Filter || oversize != OversizePolicy::Delete {
        opts.validate_blob_inputs(oversize)?;
    }
    overrides.apply(&mut opts.analyze);
    let caps = probe().map_err(|err| {
        FilterRepoError::invalid_options(format!("failed to probe git capabilities: {err}"))
    })?;
    opts.apply_git_capabilities(caps)?;

    opts.cleanup = cleanup.unwrap_or_else(|| {
        if !opts.is_partial_rewrite() && !opts.dry_run && same_directory(&opts.source, &opts.target)
        {
            CleanupMode::Standard
        } else {
            CleanupMode::None
        }
    });
    Ok((opts, oversize))
}

impl Options {
    // A plain --source keeps the historical "." target default. Library
    // callers also use "." as the default when scanning another directory.
    pub(crate) fn validate_detection_target(&self, explicit: bool) -> Result<(), FilterRepoError> {
        if (explicit || self.target != Path::new("."))
            && !same_directory(&self.source, &self.target)
        {
            return Err(FilterRepoError::invalid_options(
                "--detect-secrets writes its draft in --source and cannot use a separate --target",
            ));
        }
        Ok(())
    }
}

fn same_directory(source: &Path, target: &Path) -> bool {
    source == target
        || matches!(
            (source.canonicalize(), target.canonicalize()),
            (Ok(source), Ok(target)) if source == target
        )
}

/// Missing defaults are optional; a path selected by the caller is required.
fn load_config(
    source: &Path,
    explicit: Option<&Path>,
    debug: bool,
) -> Result<AnalyzeConfig, FilterRepoError> {
    let default_path;
    let path = match explicit {
        Some(path) => path,
        None => {
            default_path = source.join(".filter-repo-rs.toml");
            &default_path
        }
    };
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if explicit.is_none() && err.kind() == ErrorKind::NotFound => {
            return Ok(AnalyzeConfig::default());
        }
        Err(err) => {
            return Err(FilterRepoError::invalid_options(format!(
                "failed to read config at {}: {}",
                path.display(),
                err
            )))
        }
    };
    config::parse(&raw, debug).map_err(|err| match err {
        FilterRepoError::InvalidOptions(msg) => FilterRepoError::invalid_options(format!(
            "failed to parse config at {}: {}",
            path.display(),
            msg
        )),
        other => other,
    })
}

fn enabled(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| {
        !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no" | "off"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::parser::Warning;
    use super::*;

    fn arguments(flags: &[&str]) -> Arguments {
        let args = flags.iter().map(|s| s.to_string()).collect();
        match parser::parse(args, &Settings::default(), |_| {}).unwrap() {
            Action::Run(args) => *args,
            _ => panic!("expected a runnable command"),
        }
    }

    #[test]
    fn legacy_parser_cannot_discard_the_requested_policy() {
        let args = arguments(&[
            "--config",
            "missing",
            "--keep-last-small-blob",
            "--max-blob-size",
            "5",
        ]);
        let err = legacy_options(args).unwrap_err();
        assert!(err.to_string().contains("parse_args_with_policy"));
    }

    #[test]
    fn explicit_oversize_policy_is_preserved_and_validated_before_git() {
        for flags in [
            &["--max-blob-size", "5", "--keep-last-small-blob"][..],
            &["--keep-last-small-blob", "--max-blob-size", "5"],
        ] {
            let (opts, policy) =
                resolve(arguments(flags), None, || Ok(GitCapabilities::default())).unwrap();
            assert_eq!(policy, OversizePolicy::KeepLastSmallBlob);
            assert_eq!(opts.max_blob_size, Some(5));
        }

        for flags in [
            &["--keep-last-small-blob", "--detect-secrets"][..],
            &[
                "--max-blob-size",
                "5",
                "--keep-last-small-blob",
                "--analyze",
            ],
            &[
                "--max-blob-size",
                "5",
                "--keep-last-small-blob",
                "--sensitive",
                "--preview-json",
            ],
        ] {
            let err =
                resolve(arguments(flags), None, || panic!("unexpected Git probe")).unwrap_err();
            assert!(
                matches!(err, FilterRepoError::InvalidOptions(_)),
                "{flags:?}"
            );
        }
    }

    #[test]
    fn source_then_environment_then_last_explicit_config_then_cli() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let env = dir.path().join("env.toml");
        let named = dir.path().join("named.toml");
        std::fs::write(
            dir.path().join(".filter-repo-rs.toml"),
            "[analyze]\ntop = 2",
        )
        .unwrap();
        std::fs::write(&env, "[analyze]\ntop = 3").unwrap();
        std::fs::write(&named, "[analyze]\ntop = 4\njson = true").unwrap();
        let probe = || Ok(GitCapabilities::default());
        let source = || arguments(&["--source", root]);
        let (opts, _) = resolve(source(), None, probe).unwrap();
        assert_eq!(opts.mode, Mode::Filter);
        assert_eq!(opts.analyze.top, 2);
        let (opts, _) = resolve(source(), Some(env.clone()), probe).unwrap();
        assert_eq!(opts.analyze.top, 3);
        let explicit = [
            "--source",
            root,
            "--config=missing",
            "--config",
            named.to_str().unwrap(),
        ];
        let (opts, _) = resolve(arguments(&explicit), Some(env.clone()), probe).unwrap();
        assert_eq!((opts.mode, opts.analyze.top), (Mode::Filter, 4));
        let cli = [explicit.as_slice(), &["--analyze-top", "5"]].concat();
        let (opts, _) = resolve(arguments(&cli), Some(env), probe).unwrap();
        assert_eq!((opts.mode, opts.analyze.top), (Mode::Analyze, 5));
        assert!(opts.analyze.json);
    }

    #[test]
    fn config_and_preview_validation_complete_before_git_probe() {
        let dir = tempfile::tempdir().unwrap();
        let args = || {
            arguments(&[
                "--source",
                dir.path().to_str().unwrap(),
                "--preview-json",
                "--analyze",
            ])
        };
        let probe = || panic!("invalid invocation reached the Git probe");
        let err = resolve(args(), Some(dir.path().join("missing")), probe).unwrap_err();
        assert!(err.to_string().starts_with("failed to read config at "));
        let err = resolve(args(), None, probe).unwrap_err();
        assert!(err
            .to_string()
            .starts_with("--preview-json cannot be combined"));
    }

    #[test]
    fn decoded_options_are_resolved_against_injected_capabilities() {
        let dir = tempfile::tempdir().unwrap();
        let args = arguments(&["--source", dir.path().to_str().unwrap(), "--refs", "main"]);
        let (opts, _) = resolve(args, None, || {
            Ok(GitCapabilities {
                fast_export_reencode: false,
                fast_export_mark_tags: false,
                ..Default::default()
            })
        })
        .unwrap();
        assert!(!opts.reencode && !opts.mark_tags);
        assert!(opts.partial);
        assert_eq!(opts.cleanup, CleanupMode::None);
    }

    #[test]
    fn decoding_reports_legacy_flags_in_order_and_honors_late_debug_flag() {
        let args = [
            "--cleanup=none",
            "--analyze-ref-warn",
            "12",
            "--help",
            "--debug-mode",
        ];
        let mut warnings = Vec::new();
        let action = parser::parse(
            args.map(String::from).into(),
            &Settings::default(),
            |warning| {
                warnings.push(match warning {
                    Warning::Cleanup(mode) => mode.to_owned(),
                    Warning::Threshold { config_key, .. } => config_key.to_owned(),
                });
            },
        )
        .unwrap();
        assert!(matches!(action, Action::Help { debug: true }));
        assert_eq!(warnings, ["none", "analyze.thresholds.warn_ref_count"]);
    }
}
