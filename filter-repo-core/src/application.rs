//! Run the stream once, then publish its results only after the importer succeeds.
use std::cell::Cell;

use crate::plan::{RewritePlan, RewriteResult};
use crate::ports::{EventSink, PreviousMap, RewriteEvent, RewritePorts, RewriteRepository};
use crate::rewrite_error::{ApplicationError, AtStage, Stage};
use crate::stream::{self, StreamOutcome};

/// Run with an immutable, fully prepared plan. Delay stream files and
/// processes until repository validation, backup and migration succeed.
pub fn run(
    plan: &RewritePlan,
    repository: &impl RewriteRepository,
    events: EventSink<'_>,
    rewrite: impl FnOnce(&RewritePlan, EventSink<'_>) -> Result<RewriteResult, ApplicationError>,
) -> Result<RewriteResult, ApplicationError> {
    repository
        .validate_refs(&plan.scope.refs)
        .at(Stage::ValidateRefs)?;
    if plan.scope.partial && plan.scope.sensitive {
        events(RewriteEvent::PartialSensitive);
    }
    if plan.safety_policy.dry_run {
        let mut result = rewrite(plan, events)?;
        if plan.scope.partial && plan.scope.sensitive {
            result
                .warnings
                .push(crate::plan::RewriteWarning::PartialSensitive);
        }
        return Ok(result);
    }
    if plan.safety_policy.backup {
        let bundle = repository.backup(&plan.scope.refs).at(Stage::Backup)?;
        events(RewriteEvent::BackupSaved(bundle));
    }

    // The source can change as soon as fetch or migration starts. Preserve
    // the partial-write warning on all later failures, including marker I/O.
    let missing_origin = Cell::new(false);
    let write = || {
        if plan.scope.sensitive && !plan.scope.partial && !plan.scope.no_fetch {
            if repository.has_origin().at(Stage::Fetch)? {
                events(RewriteEvent::FetchingOrigin);
                repository.fetch_origin().at(Stage::Fetch)?;
            } else {
                missing_origin.set(true);
                events(RewriteEvent::MissingOrigin);
            }
        }
        if !plan.scope.partial {
            repository.migrate_origin().at(Stage::Migrate)?;
        }
        let result = rewrite(plan, events)?;
        repository.mark_success().at(Stage::MarkSuccess)?;
        Ok(result)
    };
    let mut result = write().map_err(ApplicationError::partial)?;
    if plan.scope.partial && plan.scope.sensitive {
        result
            .warnings
            .push(crate::plan::RewriteWarning::PartialSensitive);
    }
    if missing_origin.get() {
        result
            .warnings
            .push(crate::plan::RewriteWarning::MissingOrigin);
    }
    if !plan.output_policy.quiet {
        events(RewriteEvent::Completed);
    }
    Ok(result)
}

pub fn execute(
    plan: &RewritePlan,
    ports: RewritePorts<'_>,
    previous_map: impl Into<PreviousMap>,
) -> Result<RewriteResult, ApplicationError> {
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
        result,
        changes,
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
        .validate_commits(
            &changes.commit_pairs,
            &changes.links,
            result.statistics.commits_processed,
            plan.safety_policy.dry_run,
        )
        .at(Stage::FinishSession)?;
    crate::finalize::publish(plan, &ports, changes, result)
}
