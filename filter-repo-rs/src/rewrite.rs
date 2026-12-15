//! Composition root for the real repository and external rewrite rules.
use std::io;
use std::path::Path;

use crate::artifacts::{self, Artifacts};
use crate::git_cleanup::GitCleanup;
use crate::git_refs::GitRefs;
use crate::gitutil::{git_dir, object_format};
use crate::pipes::{self, GitHistory, GitSettings};
use crate::reports::Reports;
use crate::rules::RuleFiles;
use crate::{backup, migrate, rewrite_output, sanity, FilterRepoResult};
use filter_repo_core::application;
use filter_repo_core::plan::RewritePlan;
use filter_repo_core::ports::{RewritePorts, RewriteRepository};
use filter_repo_core::rewrite_error::{AtStage, Stage};

pub(crate) struct RewriteInputs<'a> {
    pub git: GitSettings<'a>,
    pub backup_path: Option<&'a Path>,
    pub rules: RuleFiles<'a>,
}

pub(crate) fn run(mut plan: RewritePlan, inputs: RewriteInputs<'_>) -> FilterRepoResult<()> {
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

    // A failed input or capability check must not create a backup, fetch
    // into the current branch or migrate the source's remote-tracking refs.
    let (previous_map, strip_ids) = inputs.rules.load(&mut plan, &debug_dir, format)?;
    let history = GitHistory::prepare(git, &plan.export, &plan.scope.refs, &plan.output_policy)?;
    let repo = Repository {
        source: git.source,
        target: git.target,
        backup_path: inputs.backup_path,
    };
    let result = application::run(&plan, &repo, &rewrite_output::event, |plan, events| {
        let artifacts = Artifacts::prepare(&debug_dir, plan.safety_policy.dry_run, format)
            .at(Stage::Prepare)?;
        let history = history.with_marks(artifacts.marks_path());
        let ports = RewritePorts {
            events,
            history: &history,
            artifacts: &artifacts,
            refs: &GitRefs(git.target),
            reports: &Reports(&debug_dir),
            cleanup: &GitCleanup(git.target),
            strip_ids: &strip_ids,
        };
        application::execute(plan, ports, previous_map)
    })?;
    if plan.safety_policy.dry_run {
        crate::preview::present(&plan, result);
    }
    Ok(())
}

struct Repository<'a> {
    source: &'a Path,
    target: &'a Path,
    backup_path: Option<&'a Path>,
}

impl RewriteRepository for Repository<'_> {
    fn validate_refs(&self, refs: &[String]) -> io::Result<()> {
        pipes::validate_refs(self.source, refs)
    }

    fn backup(&self, refs: &[String]) -> io::Result<String> {
        let path = backup::create_backup(self.source, refs, self.backup_path)?;
        Ok(path.display().to_string())
    }

    fn has_origin(&self) -> io::Result<bool> {
        migrate::has_origin(self.source)
    }

    fn fetch_origin(&self) -> io::Result<()> {
        migrate::fetch_all_refs(self.source)
    }

    fn migrate_origin(&self) -> io::Result<()> {
        migrate::migrate_origin_to_heads(self.source)
    }

    fn mark_success(&self) -> io::Result<()> {
        sanity::AlreadyRanChecker::new(self.target)?.mark_as_ran()
    }
}
