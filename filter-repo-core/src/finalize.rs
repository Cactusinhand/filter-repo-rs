//! Publication is an application step. Git commands, files and presentation
//! belong to the adapters. Recover a failed checkout before publishing maps
//! or attempting the irreversible cleanup steps.
use std::io;

use crate::plan::{
    CleanupPolicy, RefChanges, RefSnapshot, RefUpdates, RewritePlan, RewriteResult, RewriteWarning,
    TargetMarks,
};
use crate::ports::{RefStore, RewritePorts};
use crate::refs::{reset_target, ResetTarget};
use crate::rewrite_error::{ApplicationError, AtStage, Stage};

pub(crate) fn publish(
    plan: &RewritePlan,
    ports: &RewritePorts<'_>,
    mut changes: RefChanges,
    mut result: RewriteResult,
) -> Result<RewriteResult, ApplicationError> {
    if result.summary.blob_tags_removed > 0 {
        result.warnings.push(RewriteWarning::DroppedBlobTags(
            result.summary.blob_tags_removed,
        ));
        (ports.events)(crate::ports::RewriteEvent::DroppedBlobTags(
            result.summary.blob_tags_removed,
        ));
    }
    if plan.safety_policy.dry_run {
        ports
            .reports
            .write_reports(&plan.output_policy, true, &result, ports.events)
            .at(Stage::Preview)?;
        return Ok(result);
    }

    let marks = ports.artifacts.read_marks().at(Stage::ReadMarks)?;
    result.commit_map = changes.resolve_commits(&marks)?;
    let mut updates = resolve_resets(ports.refs, &changes, &marks)?;
    for (mark, old) in std::mem::take(&mut changes.modified_blobs) {
        if let Some(old) = old {
            if marks.get(&mark) != Some(old.as_slice()) {
                changes.excluded_blobs.insert(old);
            }
        }
    }
    drop(marks);
    updates
        .delete
        .extend(std::mem::take(&mut changes.dropped_tags));
    let before = ports.refs.before_updates(&updates).at(Stage::UpdateRefs)?;
    updates.plan_deletes(&before, &changes.ref_renames)?;
    if !updates.set.is_empty() || !updates.delete.is_empty() {
        ports.refs.apply(&updates).at(Stage::UpdateRefs)?;
    }
    let after = updates.apply_to(before);
    update_head(ports.refs, &changes, &after).at(Stage::UpdateHead)?;

    result.ref_map = changes.ref_renames;
    result.statistics.refs_rewritten = result.ref_map.len();
    let remove_origin = !plan.scope.sensitive && !plan.scope.partial;
    ports
        .cleanup
        .check_locks(plan.safety_policy.reset, remove_origin)
        .at(Stage::PreparePublication)?;
    ports
        .artifacts
        .prepare_publication(plan, &result)
        .at(Stage::PreparePublication)?;
    ports
        .reports
        .stage_reports(&plan.output_policy, &result)
        .at(Stage::PreparePublication)?;
    ports
        .refs
        .publish(
            &after,
            &changes.excluded_blobs,
            ports.strip_ids,
            &changes.inherited,
        )
        .at(Stage::UpdateRefs)?;
    let guard = || ports.refs.verify_published(&after);
    // A reset must see the new branch. Leave the previous maps in place
    // until it succeeds so a failed checkout cannot publish mixed results.
    if plan.safety_policy.reset {
        if let Err(error) = ports.cleanup.reset_worktree(plan.output_policy.quiet) {
            let error = match ports.refs.recover_checkout(&after) {
                Ok(()) => error,
                Err(recovery) => {
                    io::Error::other(format!("{error}. Recovery incomplete: {recovery}"))
                }
            };
            return Err(error).at(Stage::Reset);
        }
        // Checkout filters can mutate refs even when reset succeeds.
        guard().at(Stage::VerifyPublication)?;
    }
    ports.artifacts.publish_marks().at(Stage::PublishMarks)?;
    ports
        .artifacts
        .write_maps(&result.commit_map, &result.ref_map)
        .at(Stage::WriteMaps)?;
    ports
        .reports
        .write_reports(&plan.output_policy, false, &result, ports.events)
        .at(Stage::Report)?;
    if remove_origin {
        guard().at(Stage::VerifyPublication)?;
        ports
            .cleanup
            .remove_origin(ports.events)
            .at(Stage::RemoveOrigin)?;
    }
    let cleanup = plan.safety_policy.cleanup;
    if cleanup != CleanupPolicy::None {
        guard().at(Stage::VerifyPublication)?;
        ports
            .cleanup
            .cleanup_checked(cleanup == CleanupPolicy::Aggressive, &guard)
            .at(Stage::Cleanup)?;
    }
    ports
        .refs
        .verify_result(
            &after,
            &changes.excluded_blobs,
            ports.strip_ids,
            &changes.inherited,
        )
        .at(Stage::VerifyPublication)?;
    Ok(result)
}

fn resolve_resets(
    refs: &dyn RefStore,
    changes: &RefChanges,
    marks: &TargetMarks,
) -> Result<RefUpdates, ApplicationError> {
    let mut updates = RefUpdates::default();
    for (name, target) in &changes.branch_reset_targets {
        let oid = match reset_target(target, marks)? {
            ResetTarget::Object(oid) => oid,
            ResetTarget::Revision(name) => refs.resolve_revision(name).at(Stage::UpdateRefs)?,
        };
        updates.set.insert(name.clone(), oid);
    }
    Ok(updates)
}

fn update_head(refs: &dyn RefStore, changes: &RefChanges, after: &RefSnapshot) -> io::Result<()> {
    let current = refs.symbolic_head()?;
    if let Some(target) = changes.head_target(current.as_deref(), after) {
        refs.set_head(target)?;
    }
    Ok(())
}
