//! Translate compatibility options and report the original CLI spelling.

use super::checks::{SensitiveConflict, SensitiveInputs};
use super::SanityCheckError;
use crate::opts::Options;

pub struct SensitiveModeValidator;

impl SensitiveModeValidator {
    pub fn validate_options(opts: &Options) -> Result<(), SanityCheckError> {
        SensitiveInputs::from_paths(
            opts.sensitive && !opts.force,
            &opts.source,
            &opts.target,
            opts.fe_stream_override.is_some(),
        )
        .validate()
        .map_err(Into::into)
    }
}

impl From<SensitiveConflict> for SanityCheckError {
    fn from(conflict: SensitiveConflict) -> Self {
        let (option, suggestion) = match conflict {
            SensitiveConflict::Stream => (
                "--fe_stream_override".to_owned(),
                "Remove --fe_stream_override when using --sensitive mode, or use separate operations",
            ),
            SensitiveConflict::Source(path) => (
                format!("--source {path}"),
                "Use default source path (current directory) when in --sensitive mode",
            ),
            SensitiveConflict::Target(path) => (
                format!("--target {path}"),
                "Use default target path (current directory) when in --sensitive mode",
            ),
        };
        Self::SensitiveDataIncompatible {
            option,
            suggestion: suggestion.to_owned(),
        }
    }
}
