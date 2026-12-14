//! The order of observations is part of preflight behavior. Keep expensive
//! scans behind the first worktree check and recheck immediately before use.
use std::io;

use super::checks::{self, RepositorySnapshot, SensitiveInputs, Worktree};
use crate::preflight_error::SanityCheckError;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Skip,
    Preview,
    Rewrite,
}

pub(super) struct PreflightPlan {
    pub mode: Mode,
    pub sensitive: SensitiveInputs,
}

type Outcome = Result<(), SanityCheckError>;

pub(super) trait Repository {
    fn check_marker(&self, preview: bool) -> Outcome;
    fn verify_repository(&self) -> io::Result<()>;
    fn is_bare(&self) -> io::Result<bool>;
    fn worktree(&self) -> io::Result<Worktree>;
    fn untracked(&self) -> io::Result<Vec<String>>;
    fn snapshot(&self) -> io::Result<RepositorySnapshot>;
    fn layout_mismatch(&self, bare: bool) -> io::Result<Option<String>>;
    fn reflogs(&self) -> io::Result<Vec<(String, usize)>>;
    fn packing(&self) -> io::Result<(usize, usize)>;
    fn remotes(&self) -> io::Result<Vec<String>>;
    fn has_stash(&self) -> io::Result<bool>;
    fn worktree_count(&self) -> io::Result<usize>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Check {
    Marker,
    Sensitive,
    Repository,
    Worktree,
    Layout,
    References,
    Reflogs,
    Unpushed,
    Packing,
    Remotes,
    Stash,
    Tracked,
    Untracked,
    Worktrees,
}

pub(super) enum Event<'a> {
    Start,
    Checking(Check),
    Checked(Check, &'a Outcome),
    ReadingSnapshot,
}

pub(super) fn run(
    plan: PreflightPlan,
    repo: &impl Repository,
    observe: impl Fn(Event<'_>),
) -> Result<usize, SanityCheckError> {
    if plan.mode == Mode::Skip {
        return Ok(0);
    }
    observe(Event::Start);
    let preview = plan.mode == Mode::Preview;
    let mut count = 0;
    let mut check = |stage, run: &dyn Fn() -> Outcome| {
        observe(Event::Checking(stage));
        let result = run();
        observe(Event::Checked(stage, &result));
        count += 1;
        result
    };

    check(Check::Marker, &|| repo.check_marker(preview))?;
    check(Check::Sensitive, &|| {
        plan.sensitive.validate().map_err(Into::into)
    })?;
    check(Check::Repository, &|| Ok(repo.verify_repository()?))?;
    if preview {
        return Ok(count);
    }

    check(Check::Worktree, &|| early_worktree(repo))?;
    observe(Event::ReadingSnapshot);
    let ctx = repo.snapshot()?;
    check(Check::Layout, &|| {
        checks::structure(ctx.is_bare, repo.layout_mismatch(ctx.is_bare)?)
    })?;
    check(Check::References, &|| checks::reference_conflicts(&ctx))?;
    check(Check::Reflogs, &|| checks::reflogs(repo.reflogs()?))?;
    check(Check::Unpushed, &|| checks::unpushed_changes(&ctx))?;
    check(Check::Packing, &|| {
        let (packs, loose) = repo.packing()?;
        checks::freshly_packed(ctx.replace_refs_count, packs, loose)
    })?;
    check(Check::Remotes, &|| checks::remotes(repo.remotes()?))?;
    check(Check::Stash, &|| checks::stash(repo.has_stash()?))?;
    check(Check::Tracked, &|| repo.worktree()?.validate())?;
    check(Check::Untracked, &|| {
        if ctx.is_bare {
            Ok(())
        } else {
            checks::untracked(repo.untracked()?)
        }
    })?;
    check(Check::Worktrees, &|| {
        checks::worktrees(repo.worktree_count()?)
    })?;
    Ok(count)
}

fn early_worktree(repo: &impl Repository) -> Outcome {
    // A failed fast probe falls back to the normal checks. The snapshot
    // later requires a definitive answer about repository type.
    if repo.is_bare().unwrap_or(false) {
        return Ok(());
    }
    repo.worktree()?.validate()?;
    checks::untracked(repo.untracked()?)
}
