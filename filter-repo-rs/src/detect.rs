//! Compatibility entry points for secret detection and its benchmarks.
use crate::error::{FilterRepoError, Result as FilterRepoResult};
use crate::git_reader::GitReader;
use crate::{Interaction, Options};
use filter_repo_core::scanner::{self, DetectPlan, PatternError, ScanError};

pub use filter_repo_core::scanner::{
    collect_blob_detections, Detection, DetectionKind, DetectionReport, SecretPattern,
};

const MAX_OBJECT_SIZE: &str = "FRRS_DETECT_MAX_OBJECT_SIZE";

/// Scan and write a private detection draft without terminal output.
pub fn run(opts: &Options) -> FilterRepoResult<()> {
    run_with(opts, Interaction::Silent)
}

pub(crate) fn run_with(opts: &Options, interaction: Interaction) -> FilterRepoResult<()> {
    let report = generate_report(opts)?;
    crate::detection_output::present(&opts.source, &report, interaction)
        .map_err(|e| FilterRepoError::detect("failed to write detection draft", e))
}

/// Scan the selected repository and return structured findings without
/// writing `detected-secrets.txt`, printing progress, or mutating Git state.
///
/// Use [`run`] to also write the draft.
pub fn generate_report(opts: &Options) -> FilterRepoResult<DetectionReport> {
    opts.validate_detection()?;
    opts.validate_detection_target(false)?;
    crate::gitutil::require_repository_environment()
        .map_err(|e| FilterRepoError::detect("checking detection repository", e))?;
    let mut plan = DetectPlan::new(&opts.detect_patterns).map_err(|err| {
        let source = match err {
            PatternError::Builtin(error) => error,
            PatternError::InvalidCustom(index) => {
                std::io::Error::other(format!("invalid --detect-pattern #{index}"))
            }
        };
        FilterRepoError::detect("failed to build detect patterns", source)
    })?;
    if let Some(value) = std::env::var_os(MAX_OBJECT_SIZE) {
        plan = value
            .to_str()
            .and_then(|raw| crate::opts::parse_size_bytes(raw).ok())
            .and_then(|size| plan.with_max_object_size(size).ok())
            .ok_or_else(|| FilterRepoError::invalid_options(format!(
                "{MAX_OBJECT_SIZE} expects a positive number of bytes that fits in memory (optional K, M or G suffix)"
            )))?;
    }
    let source = GitReader::detection(&opts.source);
    scanner::scan(&source, &plan).map_err(|err| match err {
        ScanError::Inventory(e) if e.kind() == std::io::ErrorKind::FileTooLarge => {
            FilterRepoError::detect(
                format!("scan stopped at the object size limit. Set {MAX_OBJECT_SIZE} to raise the limit if memory permits"),
                e,
            )
        }
        ScanError::Inventory(e) => {
            FilterRepoError::detect("failed to collect blob candidates for secret detection", e)
        }
        ScanError::Scan(e) => {
            FilterRepoError::detect("failed to scan blob candidates for secrets", e)
        }
    })
}
