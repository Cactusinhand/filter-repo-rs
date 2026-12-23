//! Convert the original path spellings and safety policy into preflight inputs.
use std::path::Path;

use filter_repo_core::plan::SafetyPolicy;

use super::checks::SensitiveInputs;
use super::preflight::{Mode, PreflightPlan};

impl PreflightPlan {
    pub(crate) fn new(
        safety: &SafetyPolicy,
        sensitive: bool,
        source: &Path,
        target: &Path,
        override_stream: bool,
    ) -> Self {
        let mode = if safety.force || !safety.enforce_sanity {
            Mode::Skip
        } else if safety.dry_run {
            Mode::Preview
        } else {
            Mode::Rewrite
        };
        Self {
            mode,
            sensitive: SensitiveInputs::from_paths(
                sensitive && mode != Mode::Skip,
                source,
                target,
                override_stream,
            ),
        }
    }
}

impl SensitiveInputs {
    pub(super) fn from_paths(
        enabled: bool,
        source: &Path,
        target: &Path,
        override_stream: bool,
    ) -> Self {
        if !enabled {
            return Self::default();
        }
        let custom_path = |p: &Path| (p != Path::new(".")).then(|| p.display().to_string());
        Self {
            override_stream,
            custom_source: custom_path(source),
            custom_target: custom_path(target),
        }
    }
}
