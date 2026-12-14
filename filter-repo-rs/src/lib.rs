pub mod analysis;
mod analysis_output;
mod analyze;
mod application;
mod artifacts;
mod backup;
mod blob;
#[doc(hidden)]
pub mod commit;
mod compat;
#[doc(hidden)]
pub mod detect;
mod detection_output;
pub mod error;
mod error_core;
#[doc(hidden)]
pub mod filechange;
mod finalize;
mod git_cleanup;
pub mod git_config;
mod git_inspect;
mod git_objects;
mod git_reader;
mod git_refs;
mod git_session;
pub mod gitutil;
mod identity;
mod inspection;
#[cfg(test)]
mod inspection_tests;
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
mod preflight_output;
mod preview;
mod refs;
mod reports;
mod rewrite;
mod rewrite_error;
#[cfg(test)]
mod rewrite_tests;
pub mod sanity;
mod scanner;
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
                return crate::rewrite::run(opts, plan);
            }

            // From ref migration onward, failures may leave a partially updated clone.
            let rewrite = || -> FilterRepoResult<()> {
                crate::migrate::fetch_all_refs_if_needed(opts)?;
                crate::migrate::migrate_origin_to_heads(opts)?;
                crate::rewrite::run(opts, plan)?;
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
