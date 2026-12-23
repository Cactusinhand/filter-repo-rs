//! Bind the validated plan to the live repository and its adapters.
use std::cell::OnceCell;
use std::io;
use std::path::{Path, PathBuf};

use crate::artifacts::{self, Artifacts, RecoveryJournal, SavedMarker};
use crate::git_cleanup::GitCleanup;
use crate::git_refs::GitRefs;
use crate::gitutil::{common_directory, git_dir, object_format};
use crate::import::Import;
use crate::inventory::Inventory;
use crate::pipes::{self, GitHistory, GitSettings};
use crate::publication::{PublicationGuard, TargetSnapshot};
use crate::report_files::FileReports;
use crate::strip_ids::StripShaLookup;
use crate::RewriteResult;
use crate::{
    backup, migrate, sanity, FilterRepoError, FilterRepoResult, Interaction, ValidatedRewritePlan,
};
use filter_repo_core::application;
use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::{RefSnapshot, RewritePlan};
use filter_repo_core::ports::{EventSink, PreviousMap, RewritePorts, RewriteRepository};
use filter_repo_core::rewrite_error::{AtStage, Stage};

/// Repository-owned state is observed at execution, before backup or fetch.
struct PreparedRewrite<'a> {
    debug_dir: PathBuf,
    target_git_dir: PathBuf,
    format: ObjectFormat,
    same_repo: bool,
    previous_map: PreviousMap,
    history: GitHistory<'a>,
    original: Option<TargetSnapshot>,
}

fn prepare(plan: &ValidatedRewritePlan) -> io::Result<PreparedRewrite<'_>> {
    let inputs = plan.inputs();
    let git = GitSettings {
        source: plan.source(),
        target: plan.target(),
        caps: &inputs.caps,
        stream_override: inputs.stream_override.as_deref(),
    };
    let target_git_dir = git_dir(git.target)
        .map_err(|e| io::Error::other(format!("Target {:?} is not a git repo: {e}", git.target)))?;
    let debug_dir = artifacts::directory(&target_git_dir, plan.safety_policy.dry_run);
    artifacts::validate_destination(&debug_dir, plan.safety_policy.dry_run)?;
    let format = object_format(git.source)?;
    if git.source != git.target && object_format(git.target)? != format {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source and target Git object formats must match",
        ));
    }

    let same_repo = git.source == git.target
        || git_dir(git.source)?.canonicalize()? == target_git_dir.canonicalize()?;
    // Reports count exported payloads and raw dumps may be replayed. Preserve
    // their historical behavior, including ID-only size and strip filters.
    let output = &plan.output_policy;
    let wants_payloads = output.write_report || output.write_report_json || output.dump_streams;
    let filters_by_id = plan.blob_policy.max_size.is_some() || inputs.strip_ids.is_some();
    let mut export = plan.export.clone();
    export.no_data |= same_repo && !inputs.text_requested && (!wants_payloads || filters_by_id);

    // A failed input or capability check must not create a backup, fetch
    // into the current branch or migrate the source's remote-tracking refs.
    if let Some(ids) = &inputs.strip_ids {
        ids.validate_format(format)?;
    }
    let previous_map = artifacts::snapshot_previous_map(&debug_dir)?;
    let history = GitHistory::prepare(git, &export, &plan.scope.refs, &plan.output_policy)?
        .with_pack_defaults(same_repo);
    let original = if plan.safety_policy.dry_run {
        None
    } else {
        Some(GitRefs(git.target).read_target()?)
    };
    Ok(PreparedRewrite {
        debug_dir,
        target_git_dir,
        format,
        same_repo,
        previous_map,
        history,
        original,
    })
}

pub(crate) fn run(
    plan: &ValidatedRewritePlan,
    interaction: Interaction,
    emit: EventSink<'_>,
) -> FilterRepoResult<RewriteResult> {
    crate::gitutil::require_repository_environment().at(Stage::Prepare)?;
    let inputs = plan.inputs();
    sanity::check(
        &inputs.preflight,
        plan.target(),
        plan.output_policy.debug_mode,
        interaction,
    )?;
    let PreparedRewrite {
        debug_dir,
        target_git_dir,
        format,
        same_repo,
        previous_map,
        history,
        original,
    } = prepare(plan).at(Stage::Prepare)?;
    let empty = StripShaLookup::empty();
    let strip_ids = inputs.strip_ids.as_ref().unwrap_or(&empty);
    let repo = Repository::new(plan, &debug_dir, same_repo, interaction);
    let result = application::run_with_context(plan, &repo, emit, |context, events| {
        let plan = context.plan();
        let artifacts = Artifacts::prepare(&debug_dir, plan.safety_policy.dry_run, format)
            .at(Stage::Prepare)?;
        let staged = repo.staged.get();
        let source = staged.map_or(repo.source, |s| s.path());
        let shared = same_repo && !staged.is_some_and(migrate::FetchedRefs::fetched);
        let inventory = inputs
            .stream_override
            .is_none()
            .then(|| Inventory::read(source, plan, shared))
            .transpose()
            .at(Stage::Prepare)?;
        let import = artifacts
            .staging_dir()
            .zip(original.as_ref())
            .map(|(dir, original)| {
                Import::new(
                    dir,
                    &repo,
                    format,
                    original,
                    staged.filter(|_| same_repo),
                    inventory.as_ref(),
                    plan,
                )
            })
            .transpose()
            .at(Stage::Prepare)?;
        let history = history
            .with_source(source, shared)
            .with_marks(artifacts.marks_path())
            .with_import(
                import.as_ref().map(Import::path),
                format,
                inventory.as_ref(),
            );
        let live = GitRefs(repo.target);
        let refs: &dyn filter_repo_core::ports::RefStore = match &import {
            Some(staged) => staged,
            None => &live,
        };
        let ports = RewritePorts {
            events,
            history: &history,
            artifacts: &artifacts,
            refs,
            reports: &FileReports(&artifacts),
            cleanup: &GitCleanup {
                git_dir: &target_git_dir,
                target: repo.target,
                same_repo,
            },
            strip_ids,
        };
        context.execute(ports, previous_map)
    })
    .map_err(|err| FilterRepoError::from_application(err, |err| repo.journal.failure(err)))?;
    Ok(RewriteResult {
        commit_map: result.commit_map,
        ref_map: result.ref_map,
        statistics: result.statistics,
        summary: result.summary,
        preview: result.preview,
        warnings: result.warnings,
        backup_path: repo.saved_backup.into_inner(),
    })
}

struct Repository<'a> {
    journal: RecoveryJournal<'a>,
    verified: OnceCell<TargetSnapshot>,
    plan: &'a RewritePlan,
    same_repo: bool,
    staged: OnceCell<migrate::FetchedRefs>,
    source: &'a Path,
    target: &'a Path,
    backup_path: Option<&'a Path>,
    saved_backup: OnceCell<PathBuf>,
    interaction: Interaction,
}

impl<'a> Repository<'a> {
    fn new(
        plan: &'a ValidatedRewritePlan,
        debug_dir: &'a Path,
        same_repo: bool,
        interaction: Interaction,
    ) -> Self {
        Self {
            journal: RecoveryJournal::new(debug_dir),
            verified: OnceCell::new(),
            plan: plan.as_plan(),
            staged: OnceCell::new(),
            same_repo,
            source: plan.source(),
            target: plan.target(),
            backup_path: plan.backup_path(),
            saved_backup: OnceCell::new(),
            interaction,
        }
    }

    fn stage(&self, staged: migrate::FetchedRefs) -> io::Result<()> {
        crate::ref_guard::validate_staged(staged.path(), self.source, self.target, self.plan)?;
        self.staged
            .set(staged)
            .map_err(|_| io::Error::other("export source already prepared"))
    }
}

impl PublicationGuard for Repository<'_> {
    type SavedMarker = SavedMarker;

    fn target(&self) -> &Path {
        self.target
    }

    fn recheck_worktree(&self) -> io::Result<()> {
        sanity::recheck_worktree(self.target)
    }

    fn begin(
        &self,
        original: &TargetSnapshot,
        after: &RefSnapshot,
        head: Option<&str>,
    ) -> io::Result<Self::SavedMarker> {
        self.journal.begin(original, after, head)
    }

    fn abort_unchanged(&self, saved: Self::SavedMarker) -> io::Result<()> {
        self.journal.abort_unchanged(saved)
    }

    fn verified(&self, snapshot: TargetSnapshot) -> io::Result<()> {
        self.verified
            .set(snapshot)
            .map_err(|_| io::Error::other("ref snapshot already verified"))
    }
}

impl RewriteRepository for Repository<'_> {
    fn validate_refs(&self, refs: &[String]) -> io::Result<()> {
        pipes::validate_refs(self.source, refs)?;
        if !self.plan.safety_policy.dry_run {
            migrate::require_complete_history(self.source)?;
            if !self.same_repo {
                migrate::require_complete_history(self.target)?;
                if common_directory(self.source)? == common_directory(self.target)? {
                    return Err(io::Error::other(
                        "source and target worktrees share refs. Use independent clones",
                    ));
                }
            } else if !self.plan.scope.sensitive && !self.plan.scope.partial {
                migrate::validate_origin_removal(self.target)?;
            }
        }
        crate::ref_guard::validate(self.source, self.target, self.plan)
    }

    fn backup(&self, refs: &[String]) -> io::Result<String> {
        let path = backup::create_backup(self.source, self.target, refs, self.backup_path)?;
        let display = path.display().to_string();
        self.saved_backup
            .set(path)
            .map_err(|_| io::Error::other("backup already saved"))?;
        Ok(display)
    }

    fn has_origin(&self) -> io::Result<bool> {
        migrate::has_origin(self.source)
    }

    fn fetch_origin(&self) -> io::Result<()> {
        let staged = migrate::FetchedRefs::from_origin(self.source, self.interaction)?;
        self.stage(staged)
    }

    fn migrate_origin(&self) -> io::Result<()> {
        if self.staged.get().is_none()
            && (!self.same_repo || migrate::has_tracking_refs(self.source)?)
        {
            self.stage(migrate::FetchedRefs::local(self.source)?)?;
        }
        Ok(())
    }

    fn mark_success(&self) -> io::Result<()> {
        let marker = sanity::AlreadyRanChecker::new(self.target)?;
        // Teardown of the private import and writing the pending marker can
        // take time. Compare again immediately before publishing the timestamp.
        marker.mark_if_unchanged(|| {
            if !self.journal.active()
                || self.verified.get() != Some(&GitRefs(self.target).read_target()?)
            {
                return Err(io::Error::other(
                    "published refs or HEAD changed before completion",
                ));
            }
            Ok(())
        })?;
        if let Err(error) = self.journal.complete() {
            marker.clear_ran_marker()?;
            return Err(error);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    #[test]
    fn a_head_change_during_teardown_blocks_success() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(repo)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        };
        git(&["init", "-q", "--bare"]);
        git(&["symbolic-ref", "HEAD", "refs/heads/first"]);
        let dir = repo.join("filter-repo");
        fs::create_dir(&dir).unwrap();
        let plan = crate::Options {
            source: repo.into(),
            target: repo.into(),
            ..crate::Options::default()
        }
        .validated_rewrite_plan()
        .unwrap();
        let publication = Repository::new(&plan, &dir, true, Interaction::Silent);
        let initial = GitRefs(repo).read_target().unwrap();
        assert!(publication
            .begin(&initial, &initial.refs, initial.head.as_deref())
            .unwrap()
            .is_none());
        publication.verified(initial).unwrap();
        git(&["symbolic-ref", "HEAD", "refs/heads/other"]);
        let error = publication.mark_success().unwrap_err();
        assert_eq!(
            error.to_string(),
            "published refs or HEAD changed before completion"
        );
        assert!(dir.join("recovery.json").is_file());
        assert!(!dir.join("already_ran").exists());
        git(&["symbolic-ref", "HEAD", "refs/heads/first"]);
        publication.mark_success().unwrap();
        assert!(dir.join("already_ran").is_file());
        assert!(!dir.join("recovery.json").exists());
    }
}
