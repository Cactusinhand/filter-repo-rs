//! Publication is an application step. Git commands, files and presentation
//! belong to the adapters. A failure stops publication, without rolling back
//! operations that the importer or an earlier stage has already completed.
use std::io;

use crate::error_core::stage_error;
use crate::plan::{
    CleanupPolicy, CommitMap, RefChanges, RefSnapshot, RefUpdates, RewritePlan, RewriteResult,
    TargetMarks,
};
use crate::ports::{RefStore, RewritePorts};

pub(crate) fn publish(
    plan: &RewritePlan,
    ports: &RewritePorts<'_>,
    mut changes: RefChanges,
    mut result: RewriteResult,
) -> io::Result<RewriteResult> {
    if plan.safety_policy.dry_run {
        ports
            .reports
            .write_reports(&plan.output_policy, true, &result)
            .map_err(|e| stage_error("writing preview report", e))?;
        return Ok(result);
    }

    let marks = ports
        .artifacts
        .read_marks()
        .map_err(|e| stage_error("reading target-marks", e))?;
    result.commit_map = resolve_commits(std::mem::take(&mut changes.commit_pairs), &marks)?;
    let refs_after = apply_ref_updates(ports.refs, &changes, &marks)
        .map_err(|e| stage_error("ref update", e))?;
    drop(marks);
    update_head(ports.refs, &changes, &refs_after).map_err(|e| stage_error("HEAD update", e))?;

    result.ref_map = changes.ref_renames;
    result.statistics.refs_rewritten = result.ref_map.len();
    ports
        .artifacts
        .write_maps(&result.commit_map, &result.ref_map)
        .map_err(|e| stage_error("writing rewrite maps", e))?;

    // A reset must see the new branch. Reports must succeed before removing
    // origin or expiring reflogs, even when the user requested aggressive GC.
    if plan.safety_policy.reset {
        ports.cleanup.reset_worktree(plan.output_policy.quiet)?;
    }
    ports
        .reports
        .write_reports(&plan.output_policy, false, &result)
        .map_err(|e| stage_error("writing rewrite report", e))?;
    if !plan.scope.sensitive && !plan.scope.partial {
        ports.cleanup.remove_origin()?;
    }
    match plan.safety_policy.cleanup {
        CleanupPolicy::None => {}
        CleanupPolicy::Standard => ports.cleanup.cleanup(false)?,
        CleanupPolicy::Aggressive => ports.cleanup.cleanup(true)?,
    }
    Ok(result)
}

/// Resolve all retained commits before the first ref mutation. A pruned
/// commit and a missing import mark must never be treated as equivalent.
fn resolve_commits(
    pairs: Vec<(Vec<u8>, Option<u32>)>,
    marks: &TargetMarks,
) -> io::Result<CommitMap> {
    pairs
        .into_iter()
        .map(|(old, mark)| {
            let target = match mark {
                Some(number) => Some(marks.get(&number).cloned().ok_or_else(|| {
                    io::Error::other("target-marks validation failed: missing commit mark")
                })?),
                None => None,
            };
            Ok((old, target))
        })
        .collect()
}

fn apply_ref_updates(
    refs: &dyn RefStore,
    changes: &RefChanges,
    marks: &TargetMarks,
) -> io::Result<RefSnapshot> {
    let mut updates = RefUpdates::default();
    for (name, target) in &changes.branch_reset_targets {
        let oid = resolve_reset_target(target, marks, refs)?;
        updates.set.insert(name.clone(), oid);
    }
    let before = refs.snapshot()?;
    updates
        .plan_deletes(&before, &changes.ref_renames)
        .map_err(io::Error::other)?;
    if !updates.set.is_empty() || !updates.delete.is_empty() {
        refs.apply(&updates)?;
    }
    Ok(updates.apply_to(before))
}

fn update_head(refs: &dyn RefStore, changes: &RefChanges, after: &RefSnapshot) -> io::Result<()> {
    let current = refs.symbolic_head()?;
    if let Some(target) = changes.head_target(current.as_deref(), after) {
        refs.set_head(target)?;
    }
    Ok(())
}

fn resolve_reset_target(
    target: &[u8],
    mark_to_id: &TargetMarks,
    refs: &dyn RefStore,
) -> io::Result<Vec<u8>> {
    if target.is_empty() {
        return Err(io::Error::other("empty ref update target"));
    }
    if let Some(mark) = target.strip_prefix(b":") {
        return std::str::from_utf8(mark)
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .and_then(|number| mark_to_id.get(&number).map(|oid| oid.to_vec()))
            .ok_or_else(|| io::Error::other("missing target mark for ref update"));
    }
    if matches!(target.len(), 40 | 64) && target.iter().all(u8::is_ascii_hexdigit) {
        return Ok(target.to_ascii_lowercase());
    }
    refs.resolve_revision(target)
}
