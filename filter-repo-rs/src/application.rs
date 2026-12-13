//! Application use cases.

use crate::error::Result;
use crate::opts::Options;
use crate::plan::{CleanupPolicy, RewritePlan, RewriteResult};
use crate::ports::{
    ArtifactStore, EventSink, FastExportPort, FastImportPort, RefStore, RewriteBackend,
    RewritePorts,
};

/// Execute a validated rewrite plan through the selected ports.
pub(crate) fn execute(plan: RewritePlan, ports: &RewritePorts<'_>) -> Result<RewriteResult> {
    ports.backend.rewrite(&plan)
}

/// Transitional backend that preserves the existing Git stream implementation.
///
/// It is deliberately kept at the adapter edge: the application use case only
/// sees `RewritePlan`, while this adapter translates the plan back into the
/// compatibility `Options` DTO until the remaining policies are migrated.
pub(crate) struct LegacyRewriteBackend<'a> {
    options: &'a Options,
}

impl<'a> LegacyRewriteBackend<'a> {
    pub(crate) fn new(options: &'a Options) -> Self {
        Self { options }
    }
}

impl FastExportPort for LegacyRewriteBackend<'_> {}
impl FastImportPort for LegacyRewriteBackend<'_> {}
impl RefStore for LegacyRewriteBackend<'_> {}
impl ArtifactStore for LegacyRewriteBackend<'_> {}
impl EventSink for LegacyRewriteBackend<'_> {}

impl RewriteBackend for LegacyRewriteBackend<'_> {
    fn rewrite(&self, plan: &RewritePlan) -> Result<RewriteResult> {
        let mut options = self.options.clone();

        options.refs = plan.scope.refs.clone();
        options.partial = plan.scope.partial;
        options.sensitive = plan.scope.sensitive;
        options.no_fetch = plan.scope.no_fetch;

        options.paths = plan.path_policy.paths.clone();
        options.path_globs = plan.path_policy.path_globs.clone();
        options.path_regexes = plan.path_policy.path_regexes.clone();
        options.invert_paths = plan.path_policy.invert_paths;
        options.path_renames = plan.path_policy.path_renames.clone();
        options.path_compat_policy = plan.path_policy.path_compat_policy;

        options.force = plan.safety_policy.force;
        options.enforce_sanity = plan.safety_policy.enforce_sanity;
        options.dry_run = plan.safety_policy.dry_run;
        options.backup = plan.safety_policy.backup;
        options.backup_path = plan.safety_policy.backup_path.clone();
        options.cleanup = match plan.safety_policy.cleanup {
            CleanupPolicy::None => crate::opts::CleanupMode::None,
            CleanupPolicy::Standard => crate::opts::CleanupMode::Standard,
            CleanupPolicy::Aggressive => crate::opts::CleanupMode::Aggressive,
        };

        options.quiet = plan.output_policy.quiet;
        options.write_report = plan.output_policy.write_report;
        options.write_report_json = plan.output_policy.write_report_json;
        options.dump_streams = plan.output_policy.dump_streams;
        options.preview_json = plan.output_policy.preview_json;
        options.debug_mode = plan.output_policy.debug_mode;

        crate::stream::run(&options)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    struct SpyBackend {
        called: Cell<bool>,
    }

    impl FastExportPort for SpyBackend {}
    impl FastImportPort for SpyBackend {}
    impl RefStore for SpyBackend {}
    impl ArtifactStore for SpyBackend {}
    impl EventSink for SpyBackend {}

    impl RewriteBackend for SpyBackend {
        fn rewrite(&self, _plan: &RewritePlan) -> Result<RewriteResult> {
            self.called.set(true);
            Ok(RewriteResult::default())
        }
    }

    #[test]
    fn execute_delegates_validated_plan_to_backend() {
        let backend = SpyBackend {
            called: Cell::new(false),
        };
        let ports = RewritePorts::new(&backend);
        let plan = Options::default()
            .to_rewrite_plan()
            .expect("build rewrite plan");

        execute(plan, &ports).expect("execute rewrite plan");
        assert!(backend.called.get());
    }
}
