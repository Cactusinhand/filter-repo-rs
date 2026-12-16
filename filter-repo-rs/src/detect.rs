//! Compatibility entry points for secret detection and its benchmarks.
use crate::error::{FilterRepoError, Result as FilterRepoResult};
use crate::git_reader::GitReader;
use crate::Options;
use filter_repo_core::scanner::{self, DetectPlan, DetectionReport, PatternError, ScanError};

pub use filter_repo_core::scanner::{collect_blob_detections, Detection, SecretPattern};

pub fn run(opts: &Options) -> FilterRepoResult<()> {
    let report = generate_report(opts)?;
    crate::detection_output::present(&opts.source, &report)
        .map_err(|e| FilterRepoError::detect("failed to write detection draft", e))
}

pub(crate) fn generate_report(opts: &Options) -> FilterRepoResult<DetectionReport> {
    crate::gitutil::require_repository_environment()
        .map_err(|e| FilterRepoError::detect("checking detection repository", e))?;
    let plan = DetectPlan::new(&opts.detect_patterns).map_err(|err| {
        let source = match err {
            PatternError::Builtin(error) => error,
            PatternError::InvalidCustom(index) => {
                std::io::Error::other(format!("invalid --detect-pattern #{index}"))
            }
        };
        FilterRepoError::detect("failed to build detect patterns", source)
    })?;
    let source = GitReader::detection(&opts.source);
    scanner::scan(&source, &plan).map_err(|err| match err {
        ScanError::Inventory(e) => {
            FilterRepoError::detect("failed to collect blob candidates for secret detection", e)
        }
        ScanError::Scan(e) => {
            FilterRepoError::detect("failed to scan blob candidates for secrets", e)
        }
    })
}
