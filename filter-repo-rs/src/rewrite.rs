//! Composition root for the real repository and external rewrite rules.
use std::cell::OnceCell;
use std::io;
use std::path::Path;

use crate::artifacts::{self, Artifacts, Publication};
use crate::git_cleanup::GitCleanup;
use crate::git_refs::GitRefs;
use crate::gitutil::{git_dir, object_format};
use crate::import::Import;
use crate::inventory::{Inventory, Target};
use crate::pipes::{self, GitHistory, GitSettings};
use crate::rules::RuleFiles;
use crate::{backup, migrate, rewrite_output, sanity, FilterRepoError, FilterRepoResult};
use filter_repo_core::application;
use filter_repo_core::plan::{RewritePlan, ValidatedRewritePlan};
use filter_repo_core::ports::{RewritePorts, RewriteRepository};
use filter_repo_core::rewrite_error::{AtStage, Stage};

pub(crate) struct RewriteInputs<'a> {
    pub git: GitSettings<'a>,
    pub backup_path: Option<&'a Path>,
    pub rules: RuleFiles<'a>,
}

pub(crate) fn run(plan: ValidatedRewritePlan, inputs: RewriteInputs<'_>) -> FilterRepoResult<()> {
    let policies_prepared = plan.policies_prepared();
    let mut plan: RewritePlan = plan.into_inner();
    crate::gitutil::require_repository_environment()?;
    let git = inputs.git;
    sanity::check(
        &plan.safety_policy,
        plan.scope.sensitive,
        git.source,
        git.target,
        git.stream_override.is_some(),
        plan.output_policy.debug_mode,
    )?;
    let target_git_dir = git_dir(git.target)
        .map_err(|e| io::Error::other(format!("Target {:?} is not a git repo: {e}", git.target)))?;
    let debug_dir = artifacts::directory(&target_git_dir, plan.safety_policy.dry_run);
    artifacts::validate_destination(&debug_dir, plan.safety_policy.dry_run)?;
    let format = object_format(git.source)?;
    if git.source != git.target && object_format(git.target)? != format {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source and target Git object formats must match",
        )
        .into());
    }

    let same_repo = git.source == git.target
        || git_dir(git.source)?.canonicalize()? == target_git_dir.canonicalize()?;
    // Reports count exported payloads and raw dumps may be replayed. Preserve
    // their historical behavior, including ID-only size and strip filters.
    let output = &plan.output_policy;
    let wants_payloads = output.write_report || output.write_report_json || output.dump_streams;
    let filters_by_id = plan.blob_policy.max_size.is_some() || inputs.rules.strip_ids.is_some();
    plan.export.no_data |=
        same_repo && inputs.rules.text.is_none() && (!wants_payloads || filters_by_id);

    // A failed input or capability check must not create a backup, fetch
    // into the current branch or migrate the source's remote-tracking refs.
    let (previous_map, strip_ids) =
        inputs
            .rules
            .load(&mut plan, &debug_dir, format, policies_prepared)?;
    let history = GitHistory::prepare(git, &plan.export, &plan.scope.refs, &plan.output_policy)?
        .with_pack_defaults(same_repo);
    let original = if plan.safety_policy.dry_run {
        None
    } else {
        Some(Target::read(git.target)?)
    };
    let repo = Repository {
        publication: Publication::new(&debug_dir),
        plan: &plan,
        staged: OnceCell::new(),
        same_repo,
        source: git.source,
        target: git.target,
        backup_path: inputs.backup_path,
    };
    let emit = &rewrite_output::event;
    let result = application::run_with_context(&plan, &repo, emit, |context, events| {
        let plan = context.plan();
        let artifacts = Artifacts::prepare(
            &debug_dir,
            plan.safety_policy.dry_run,
            format,
            git.target,
            same_repo,
        )
        .at(Stage::Prepare)?;
        let staged = repo.staged.get();
        let source = staged.map_or(git.source, |s| s.path());
        let shared = same_repo && !staged.is_some_and(migrate::FetchedRefs::fetched);
        let inventory = git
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
                    (git.target, &repo.publication),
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
        let live = GitRefs(git.target);
        let refs: &dyn filter_repo_core::ports::RefStore = match &import {
            Some(staged) => staged,
            None => &live,
        };
        let ports = RewritePorts {
            events,
            history: &history,
            artifacts: &artifacts,
            refs,
            reports: &artifacts,
            cleanup: &GitCleanup {
                target: git.target,
                same_repo,
            },
            strip_ids: &strip_ids,
        };
        context.execute(ports, previous_map)
    })
    .map_err(|err| FilterRepoError::from_application(err, |err| repo.publication.failure(err)))?;
    if plan.safety_policy.dry_run {
        crate::preview::present(&plan, result);
    }
    Ok(())
}

struct Repository<'a> {
    publication: Publication<'a>,
    plan: &'a RewritePlan,
    same_repo: bool,
    staged: OnceCell<migrate::FetchedRefs>,
    source: &'a Path,
    target: &'a Path,
    backup_path: Option<&'a Path>,
}

impl Repository<'_> {
    fn stage(&self, staged: migrate::FetchedRefs) -> io::Result<()> {
        crate::ref_guard::validate_staged(staged.path(), self.source, self.target, self.plan)?;
        self.staged
            .set(staged)
            .map_err(|_| io::Error::other("export source already prepared"))
    }
}

impl RewriteRepository for Repository<'_> {
    fn validate_refs(&self, refs: &[String]) -> io::Result<()> {
        pipes::validate_refs(self.source, refs)?;
        if !self.plan.safety_policy.dry_run {
            migrate::require_complete_history(self.source)?;
            if !self.same_repo {
                migrate::require_complete_history(self.target)?;
                if migrate::common_directory(self.source)?
                    == migrate::common_directory(self.target)?
                {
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
        Ok(path.display().to_string())
    }

    fn has_origin(&self) -> io::Result<bool> {
        migrate::has_origin(self.source)
    }

    fn fetch_origin(&self) -> io::Result<()> {
        let staged = migrate::FetchedRefs::from_origin(self.source)?;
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
        marker.mark_if_unchanged(|| self.publication.check_success(self.target))?;
        if let Err(error) = self.publication.complete() {
            marker.clear_ran_marker()?;
            return Err(error);
        }
        Ok(())
    }
}
