pub mod analysis;
mod application;
mod artifacts;
mod backup;
#[doc(hidden)]
pub mod commit;
mod compat;
#[doc(hidden)]
pub mod detect;
pub mod error;
mod error_core;
#[doc(hidden)]
pub mod filechange;
mod finalize;
pub mod git_config;
mod git_objects;
mod git_session;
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
mod rewrite;
#[cfg(test)]
mod rewrite_tests;
pub mod sanity;
mod stream;
mod stream_io;
mod strip_ids;
mod tag;

pub use self::error::{FilterRepoError, Result as FilterRepoResult};
#[doc(hidden)]
pub use compat::{
    benchmark_rewrite_commit_identity_line, benchmark_rewrite_commit_identity_line_cow,
    benchmark_rewrite_timestamp_line,
};
pub use opts::{AnalyzeConfig, AnalyzeThresholds, Mode, Options};
pub use pathutil::dequote_c_style_bytes;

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
            let plan = opts.to_rewrite_plan()?;
            crate::sanity::preflight(opts)?;
            crate::pipes::validate_refs(&opts.source, &plan.scope.refs)?;
            if plan.safety_policy.backup {
                if let Some(bundle_path) = crate::backup::create_backup(opts)? {
                    println!("Backup bundle saved to {}", bundle_path.display());
                }
            }
            if plan.safety_policy.dry_run {
                let result = crate::rewrite::run(opts, &plan)?;
                if let Some(preview) = result.preview {
                    println!(
                        "{}",
                        preview.report(&plan, result.statistics.commits_processed)
                    );
                } else if !plan.output_policy.quiet {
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
                crate::rewrite::run(opts, &plan)?;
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
            if !plan.output_policy.quiet {
                eprintln!("New history written ({}).", env!("CARGO_PKG_VERSION"));
            }
            Ok(())
        }
        Mode::Analyze => Ok(analysis::run(opts)?),
    }
}
