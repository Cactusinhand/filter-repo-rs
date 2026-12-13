pub mod analysis;
mod application;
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
    if opts.detect_secrets {
        return detect::run(opts);
    }

    match opts.mode {
        Mode::Filter => {
            validate_options(opts)?;
            let plan = opts.to_rewrite_plan()?;
            crate::sanity::preflight(opts)?;
            if opts.backup {
                if let Some(bundle_path) = crate::backup::create_backup(opts)? {
                    println!("Backup bundle saved to {}", bundle_path.display());
                }
            }
            crate::migrate::fetch_all_refs_if_needed(opts)?;
            crate::migrate::migrate_origin_to_heads(opts)?;
            let backend = crate::application::LegacyRewriteBackend::new(opts);
            let ports = crate::ports::RewritePorts::new(&backend);
            let _result = crate::application::execute(plan, &ports)?;
            Ok(())
        }
        Mode::Analyze => Ok(analysis::run(opts)?),
    }
}
