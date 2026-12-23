//! Immutable public plan inspection and the result of a single rewrite.
mod prepare;

use prepare::ExecutionInputs;
pub(crate) use prepare::PlanInputs;

use std::fmt;
use std::ops::Deref;
use std::path::{Path, PathBuf};

use filter_repo_core::plan::{RewritePlan, ValidatedRewritePlan as CorePlan};

use crate::{CommitMap, Preview, RefMap, RewriteStatistics, RewriteWarning, StreamSummary};

/// The outcome of a successful [`crate::run_plan`] call. Preview runs have
/// empty maps and never create a backup.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RewriteResult {
    /// Original commit IDs in stream order. A pruned commit has no new ID.
    pub commit_map: CommitMap,
    /// Reference name changes, including renamed branches and tags.
    pub ref_map: RefMap,
    /// Stream counts. `refs_rewritten` counts reference name changes.
    pub statistics: RewriteStatistics,
    /// Blob and path compatibility counts and bounded samples.
    pub summary: StreamSummary,
    /// Selector counts when `preview_json` was requested for a dry run.
    pub preview: Option<Preview>,
    /// Warnings raised during this rewrite, including in quiet mode.
    pub warnings: Vec<RewriteWarning>,
    /// Actual bundle location, including an automatically generated name.
    pub backup_path: Option<PathBuf>,
}

// Debugging a large rewrite should not traverse every mark or expose
// repository paths, original IDs, or potentially sensitive samples.
impl fmt::Debug for RewriteResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RewriteResult")
            .field("statistics", &self.statistics)
            .field("warnings", &self.warnings)
            .field("has_backup", &self.backup_path.is_some())
            .finish_non_exhaustive()
    }
}

/// An immutable, single-use rewrite built by [`crate::Options::validated_rewrite_plan`].
///
/// The plan owns its compiled rules and repository locations. It does not
/// hold a lock or freeze history. [`crate::run_plan`] checks the live
/// repository and resolves the selected revisions at execution time.
///
/// ```compile_fail
/// let mut plan = filter_repo_rs::Options::default().validated_rewrite_plan().unwrap();
/// plan.safety_policy.force = true; // Policies are read-only.
/// ```
pub struct ValidatedRewritePlan {
    intent: CorePlan,
    inputs: ExecutionInputs,
}

impl fmt::Debug for ValidatedRewritePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidatedRewritePlan")
            .field("dry_run", &self.safety_policy.dry_run)
            .field("partial", &self.scope.partial)
            .field("sensitive", &self.scope.sensitive)
            .finish_non_exhaustive()
    }
}

impl ValidatedRewritePlan {
    /// Absolute location from which Git history will be read.
    pub fn source(&self) -> &Path {
        &self.inputs.source
    }

    /// Absolute location whose refs and artifacts will be updated.
    pub fn target(&self) -> &Path {
        &self.inputs.target
    }

    /// Inspect the normalized policies without granting mutable access.
    pub fn as_plan(&self) -> &RewritePlan {
        self.intent.as_plan()
    }

    /// Discard the Git bindings and extract the policies for inspection.
    /// Only the original validated value can be passed to [`crate::run_plan`].
    pub fn into_inner(self) -> RewritePlan {
        self.intent.into_inner()
    }

    #[doc(hidden)]
    pub fn policies_prepared(&self) -> bool {
        self.intent.policies_prepared()
    }

    pub(crate) fn backup_path(&self) -> Option<&Path> {
        self.inputs.backup_path.as_deref()
    }

    pub(crate) fn inputs(&self) -> &ExecutionInputs {
        &self.inputs
    }
}

impl AsRef<RewritePlan> for ValidatedRewritePlan {
    fn as_ref(&self) -> &RewritePlan {
        self.as_plan()
    }
}

impl Deref for ValidatedRewritePlan {
    type Target = RewritePlan;

    fn deref(&self) -> &Self::Target {
        self.as_plan()
    }
}
