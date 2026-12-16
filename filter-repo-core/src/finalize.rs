//! Publication is an application step. Git commands, files and presentation
//! belong to the adapters. A failure stops publication, without rolling back
//! operations that the importer or an earlier stage has already completed.
use std::io;

use crate::plan::{
    CleanupPolicy, RefChanges, RefSnapshot, RefUpdates, RewritePlan, RewriteResult, TargetMarks,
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
    ports
        .artifacts
        .prepare_publication(plan, &result)
        .at(Stage::PreparePublication)?;
    ports
        .refs
        .publish(&after, &changes.excluded_blobs, ports.strip_ids)
        .at(Stage::UpdateRefs)?;
    ports.artifacts.publish_marks().at(Stage::PublishMarks)?;
    ports
        .artifacts
        .write_maps(&result.commit_map, &result.ref_map)
        .at(Stage::WriteMaps)?;

    // A reset must see the new branch. Reports must succeed before removing
    // origin or expiring reflogs, even when the user requested aggressive GC.
    if plan.safety_policy.reset {
        ports
            .cleanup
            .reset_worktree(plan.output_policy.quiet)
            .at(Stage::Reset)?;
    }
    ports
        .reports
        .write_reports(&plan.output_policy, false, &result, ports.events)
        .at(Stage::Report)?;
    if !plan.scope.sensitive && !plan.scope.partial {
        ports
            .cleanup
            .remove_origin(ports.events)
            .at(Stage::RemoveOrigin)?;
    }
    let cleanup = plan.safety_policy.cleanup;
    if cleanup != CleanupPolicy::None {
        ports
            .cleanup
            .cleanup(cleanup == CleanupPolicy::Aggressive)
            .at(Stage::Cleanup)?;
    }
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
