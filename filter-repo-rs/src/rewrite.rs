//! Composition root for the real repository and external rewrite rules.
use std::io;
use std::path::Path;

use crate::artifacts::{self, Artifacts};
use crate::git_cleanup::GitCleanup;
use crate::git_refs::GitRefs;
use crate::gitutil::git_dir;
use crate::pipes::{self, GitHistory, GitSettings};
use crate::reports::Reports;
use crate::rules::RuleFiles;
use crate::{backup, migrate, rewrite_output, sanity, FilterRepoResult};
use filter_repo_core::application;
use filter_repo_core::plan::{RewritePlan, RewriteResult};
use filter_repo_core::ports::{EventSink, RewritePorts, RewriteRepository};
use filter_repo_core::rewrite_error::{ApplicationError, AtStage, Stage};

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
    let repo = Repository {
        source: git.source,
        target: git.target,
        backup_path: inputs.backup_path,
    };
    let result = application::run(&mut plan, &repo, &rewrite_output::event, |plan, events| {
        run_stream(plan, inputs, events)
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

fn run_stream(
    plan: &mut RewritePlan,
    inputs: RewriteInputs<'_>,
    events: EventSink<'_>,
) -> Result<RewriteResult, ApplicationError> {
    let git = inputs.git;
    let target_git_dir = git_dir(git.target)
        .map_err(|e| io::Error::other(format!("Target {:?} is not a git repo: {e}", git.target)))
        .at(Stage::Prepare)?;
    git_dir(git.source)
        .map_err(|e| io::Error::other(format!("Source {:?} is not a git repo: {e}", git.source)))
        .at(Stage::Prepare)?;
    let debug_dir = artifacts::directory(&target_git_dir, plan.safety_policy.dry_run);
    if !plan.safety_policy.dry_run {
        std::fs::create_dir_all(&debug_dir).at(Stage::Prepare)?;
    }
    let (previous_map, strip_ids) = inputs.rules.load(plan, &debug_dir).at(Stage::Prepare)?;
    let history = GitHistory::prepare(
        git,
        &target_git_dir,
        &plan.export,
        &plan.scope.refs,
        &plan.output_policy,
    )
    .at(Stage::Prepare)?;
    let ports = RewritePorts {
        events,
        history: &history,
        artifacts: &Artifacts(&debug_dir),
        refs: &GitRefs(git.target),
        reports: &Reports(&debug_dir),
        cleanup: &GitCleanup(git.target),
        strip_ids: &strip_ids,
    };
    application::execute(plan, ports, previous_map)
}
