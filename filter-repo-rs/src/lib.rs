pub mod analysis;
mod application;
mod artifacts;
mod backup;
#[doc(hidden)]
pub mod commit;
#[doc(hidden)]
pub mod detect;
pub mod error;
mod error_core;
#[doc(hidden)]
pub mod filechange;
mod finalize;
pub mod git_config;
pub mod gitutil;
mod limits;
#[doc(hidden)]
pub mod message;
mod migrate;
pub mod opts;
pub mod pathutil;
mod pipes;
mod plan;
mod ports;
mod preflight_error;
mod preview;
pub mod sanity;
mod stream;
mod tag;

pub use self::error::{FilterRepoError, Result as FilterRepoResult};
pub use opts::{AnalyzeConfig, AnalyzeThresholds, Mode, Options};
pub use pathutil::dequote_c_style_bytes;
#[doc(hidden)]
pub use stream::{
    benchmark_rewrite_commit_identity_line, benchmark_rewrite_commit_identity_line_cow,
    benchmark_rewrite_timestamp_line,
};

fn validate_options(opts: &Options) -> FilterRepoResult<()> {
    if opts.refs.is_empty() || opts.refs.iter().any(|r| !opts::valid_ref_argument(r)) {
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

pub fn run(opts: &Options) -> FilterRepoResult<()> {
    if opts.preview_json && (!opts.dry_run || opts.detect_secrets || opts.mode != Mode::Filter) {
        return Err(FilterRepoError::invalid_options(
            "selector preview requires dry-run filter mode",
        ));
    }
    if opts.detect_secrets {
        return detect::run(opts);
    }

    match opts.mode {
        Mode::Filter => {
            validate_options(opts)?;
            let plan = opts.to_rewrite_plan()?;
            crate::sanity::preflight(opts)?;
            crate::pipes::validate_refs(opts)?;
            if opts.backup {
                if let Some(bundle_path) = crate::backup::create_backup(opts)? {
                    println!("Backup bundle saved to {}", bundle_path.display());
                }
            }
            let backend = crate::application::LegacyRewriteBackend::new(opts);
            let ports = crate::ports::RewritePorts::new(&backend);
            if opts.dry_run {
                let result = crate::application::execute(plan, &ports)?;
                if let Some(preview) = result.preview {
                    println!(
                        "{}",
                        preview.report(opts, result.statistics.commits_processed)
                    );
                } else if !opts.quiet {
                    eprintln!(
                        "Preview complete ({} commits). No history written.",
                        result.statistics.commits_processed
                    );
                }
                return Ok(());
            }

            // From ref migration onward, failures may leave a partially updated clone.
            let rewrite = || -> FilterRepoResult<()> {
                crate::migrate::fetch_all_refs_if_needed(opts)?;
                crate::migrate::migrate_origin_to_heads(opts)?;
                crate::application::execute(plan, &ports)?;
                sanity::AlreadyRanChecker::new(&opts.target)
                    .and_then(|checker| checker.mark_as_ran())
                    .map_err(|e| {
                        std::io::Error::other(format!("writing already_ran failed: {e}"))
                    })?;
                Ok(())
            };
            rewrite().map_err(|err| std::io::Error::other(format!(
                "{err}\nThe repository may be partially rewritten. Inspect refs and the working tree before continuing."
            )))?;
            if !opts.quiet {
                eprintln!("New history written ({}).", env!("CARGO_PKG_VERSION"));
            }
            Ok(())
        }
        Mode::Analyze => Ok(analysis::run(opts)?),
    }
}
