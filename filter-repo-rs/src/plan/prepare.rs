//! Freeze user inputs once. No Git process or live repository state is needed.
use std::path::{absolute, Path, PathBuf};

use super::{CorePlan, RewritePlan, ValidatedRewritePlan};
use crate::gitutil::GitCapabilities;
use crate::rules::RuleFiles;
use crate::sanity::PreflightPlan;
use crate::strip_ids::StripShaLookup;
use crate::{FilterRepoError, FilterRepoResult};

/// Borrowed only while binding the normalized policies. Rule paths do not
/// survive this step, so execution cannot reopen changed input files.
pub(crate) struct PlanInputs<'a> {
    pub source: &'a Path,
    pub target: &'a Path,
    pub caps: &'a GitCapabilities,
    pub stream_override: Option<&'a Path>,
    pub backup_path: Option<&'a Path>,
    pub rules: RuleFiles<'a>,
}

/// Non-policy state owned by one validated plan. The history stream and
/// repository are intentionally read at execution, using these locations.
pub(crate) struct ExecutionInputs {
    pub(super) source: PathBuf,
    pub(super) target: PathBuf,
    pub(super) backup_path: Option<PathBuf>,
    pub caps: GitCapabilities,
    pub stream_override: Option<PathBuf>,
    pub preflight: PreflightPlan,
    pub strip_ids: Option<StripShaLookup>,
    pub text_requested: bool,
}

impl PlanInputs<'_> {
    pub(crate) fn bind(self, mut plan: RewritePlan) -> FilterRepoResult<ValidatedRewritePlan> {
        // Sensitive mode distinguishes the default "." from a custom location.
        // Make that decision before converting the paths to absolute ones.
        let preflight = PreflightPlan::new(
            &plan.safety_policy,
            plan.scope.sensitive,
            self.source,
            self.target,
            self.stream_override.is_some(),
        );
        let strip_ids = self
            .rules
            .load_policies(&mut plan)
            .map_err(|err| FilterRepoError::invalid_options(err.to_string()))?;
        let intent = CorePlan::new_with_policies_prepared(plan)
            .map_err(|err| FilterRepoError::invalid_options(err.to_string()))?;
        let inputs = ExecutionInputs {
            source: absolute(self.source)?,
            target: absolute(self.target)?,
            caps: self.caps.clone(),
            stream_override: self.stream_override.map(absolute).transpose()?,
            preflight,
            // The backup adapter resolves relative paths against the source.
            backup_path: self.backup_path.map(Path::to_path_buf),
            strip_ids,
            text_requested: self.rules.text.is_some(),
        };
        Ok(ValidatedRewritePlan { intent, inputs })
    }
}
