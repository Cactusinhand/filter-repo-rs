//! Run the stream once, then publish its results only after the importer succeeds.
use crate::plan::{RewritePlan, RewriteResult, RewriteWarning};
use crate::ports::{EventSink, PreviousMap, RewriteEvent, RewritePorts, RewriteRepository};
use crate::rewrite_error::{ApplicationError, AtStage, Stage};
use crate::stream::{self, StreamOutcome};

// Low-level callers can supply a raw plan without using a validated façade.
fn check_blob_policy(plan: &RewritePlan) -> Result<(), ApplicationError> {
    plan.validate_blob_policy()
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))
        .at(Stage::Prepare)
}

/// Compatibility entry point for custom callbacks that return their own result.
/// Use [run_with_context] when the callback publishes reports during execution.
pub fn run(
    plan: &RewritePlan,
    repository: &impl RewriteRepository,
    events: EventSink<'_>,
    rewrite: impl FnOnce(&RewritePlan, EventSink<'_>) -> Result<RewriteResult, ApplicationError>,
) -> Result<RewriteResult, ApplicationError> {
    run_with_context(plan, repository, events, |context, events| {
        let mut result = rewrite(plan, events)?;
        result.warnings.extend(context.warnings);
        Ok(result)
    })
}

/// Repository warnings must reach the report before it is staged. Keep
/// them with the immutable plan until the stream ports are available.
pub struct RewriteContext<'a> {
    plan: &'a RewritePlan,
    warnings: Vec<RewriteWarning>,
}

/// Delay stream files and processes until repository validation, backup
/// and migration succeed. Consume the context once to run the stream.
pub fn run_with_context(
    plan: &RewritePlan,
    repository: &impl RewriteRepository,
    events: EventSink<'_>,
    rewrite: impl FnOnce(RewriteContext<'_>, EventSink<'_>) -> Result<RewriteResult, ApplicationError>,
) -> Result<RewriteResult, ApplicationError> {
    check_blob_policy(plan)?;
    repository
        .validate_refs(&plan.scope.refs)
        .at(Stage::ValidateRefs)?;
    let mut context = RewriteContext {
        plan,
        warnings: Vec::new(),
    };
    if plan.scope.partial && plan.scope.sensitive {
        context.warnings.push(RewriteWarning::PartialSensitive);
        events(RewriteEvent::PartialSensitive);
    }
    if plan.safety_policy.dry_run {
        return rewrite(context, events);
    }
    if plan.safety_policy.backup {
        let bundle = repository.backup(&plan.scope.refs).at(Stage::Backup)?;
        events(RewriteEvent::BackupSaved(bundle));
    }

    // The source can change as soon as fetch or migration starts. Preserve
    // the partial-write warning on all later failures, including marker I/O.
    let write = || {
        if plan.scope.sensitive && !plan.scope.partial && !plan.scope.no_fetch {
            if repository.has_origin().at(Stage::Fetch)? {
                events(RewriteEvent::FetchingOrigin);
                repository.fetch_origin().at(Stage::Fetch)?;
            } else {
                context.warnings.push(RewriteWarning::MissingOrigin);
                events(RewriteEvent::MissingOrigin);
            }
        }
        if !plan.scope.partial {
            repository.migrate_origin().at(Stage::Migrate)?;
        }
        let result = rewrite(context, events)?;
        repository.mark_success().at(Stage::MarkSuccess)?;
        Ok(result)
    };
    let result = write().map_err(ApplicationError::partial)?;
    if !plan.output_policy.quiet {
        events(RewriteEvent::Completed);
    }
    Ok(result)
}

/// Run a standalone stream without repository preparation.
pub fn execute(
    plan: &RewritePlan,
    ports: RewritePorts<'_>,
    previous_map: impl Into<PreviousMap>,
) -> Result<RewriteResult, ApplicationError> {
    check_blob_policy(plan)?;
    RewriteContext {
        plan,
        warnings: Vec::new(),
    }
    .execute(ports, previous_map)
}

impl<'a> RewriteContext<'a> {
    pub fn plan(&self) -> &'a RewritePlan {
        self.plan
    }

    pub fn execute(
        self,
        ports: RewritePorts<'_>,
        previous_map: impl Into<PreviousMap>,
    ) -> Result<RewriteResult, ApplicationError> {
        let Self { plan, mut warnings } = self;
        let mut dumps = plan
            .output_policy
            .dump_streams
            .then(|| ports.artifacts.open_dumps(ports.events))
            .transpose()
            .at(Stage::OpenDumps)?;
        let mut session = ports
            .history
            .open(plan.safety_policy.dry_run)
            .at(Stage::OpenSession)?;
        let mut sizes = ports
            .history
            .blob_sizes(plan.blob_policy.max_size, ports.events);
        let StreamOutcome {
            mut result,
            mut changes,
            import_broken,
        } = stream::process(
            plan,
            previous_map.into(),
            session.split(),
            &ports,
            sizes.as_mut(),
            dumps.as_mut(),
        )
        .map_err(ApplicationError::Stream)?;

        if dumps.is_some() {
            warnings.push(RewriteWarning::DumpStreams);
        }
        if sizes.used_fallback() {
            warnings.push(RewriteWarning::BlobSizeFallback);
        }
        drop(sizes);
        if let Some(dumps) = &mut dumps {
            dumps.original.flush().at(Stage::FlushOriginal)?;
        }
        session.finish(import_broken).at(Stage::FinishSession)?;
        if let Some(dumps) = &mut dumps {
            dumps.filtered.flush().at(Stage::FlushFiltered)?;
        }
        ports
            .history
            .validate_commit_records(
                &changes.commit_pairs,
                &changes.links,
                result.statistics.commits_processed,
                plan.safety_policy.dry_run,
            )
            .at(Stage::FinishSession)?;
        // Metadata repair is the last consumer of parent edges, aliases and
        // message references. Release them before loading the target marks.
        changes.links = Default::default();
        for warning in ports.history.take_signature_warnings() {
            (ports.events)(RewriteEvent::Signature {
                warning,
                preview: plan.safety_policy.dry_run,
            });
            warnings.push(RewriteWarning::Signature(warning));
        }
        let paths = &result.summary.path_compat;
        if paths.sanitized != 0 || paths.skipped != 0 {
            warnings.push(RewriteWarning::PathCompatibility);
        }
        if !warnings.is_empty() {
            warnings.append(&mut result.warnings);
            result.warnings = warnings;
        }
        crate::finalize::publish(plan, &ports, changes, result)
    }
}
