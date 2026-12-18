//! Pure preflight rules. The caller supplies a snapshot and the observations
//! that are only needed after cheap checks have passed.
use caseless::Caseless;
use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization;

use crate::preflight_error::{ConflictType, SanityCheckError, UnpushedBranch};

/// Only the facts shared by the ref and freshness checks. In particular
/// neither the repository path nor remote URLs enter the rules.
#[derive(Default)]
pub(super) struct RepositorySnapshot {
    pub is_bare: bool,
    pub ignore_case: bool,
    pub precompose_unicode: bool,
    pub refs: HashMap<String, String>,
    pub replace_refs_count: usize,
}

#[derive(Debug, Default)]
pub(super) struct SensitiveInputs {
    pub override_stream: bool,
    pub custom_source: Option<String>,
    pub custom_target: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SensitiveConflict {
    Stream,
    Source(String),
    Target(String),
}

impl SensitiveInputs {
    pub fn validate(&self) -> Result<(), SensitiveConflict> {
        if self.override_stream {
            return Err(SensitiveConflict::Stream);
        }
        if let Some(source) = &self.custom_source {
            return Err(SensitiveConflict::Source(source.clone()));
        }
        if let Some(target) = &self.custom_target {
            return Err(SensitiveConflict::Target(target.clone()));
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Worktree {
    pub staged: bool,
    pub unstaged: bool,
}

impl Worktree {
    pub fn validate(self) -> Result<(), SanityCheckError> {
        if self.staged || self.unstaged {
            return Err(SanityCheckError::WorkingTreeNotClean {
                staged_dirty: self.staged,
                unstaged_dirty: self.unstaged,
            });
        }
        Ok(())
    }
}

pub(super) fn untracked(files: Vec<String>) -> Result<(), SanityCheckError> {
    if files.is_empty() {
        Ok(())
    } else {
        Err(SanityCheckError::UntrackedFiles { files })
    }
}

pub(super) fn remotes(remotes: Vec<String>) -> Result<(), SanityCheckError> {
    if remotes.is_empty() || remotes == ["origin"] {
        return Ok(());
    }
    Err(SanityCheckError::InvalidRemotes { remotes })
}

pub(super) fn worktrees(count: usize) -> Result<(), SanityCheckError> {
    if count > 1 {
        Err(SanityCheckError::MultipleWorktrees { count })
    } else {
        Ok(())
    }
}

pub(super) fn stash(present: bool) -> Result<(), SanityCheckError> {
    if present {
        Err(SanityCheckError::StashedChanges)
    } else {
        Ok(())
    }
}

pub(super) fn reflogs(entries: Vec<(String, usize)>) -> Result<(), SanityCheckError> {
    let problematic_reflogs: Vec<_> = entries
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .collect();
    if problematic_reflogs.is_empty() {
        Ok(())
    } else {
        Err(SanityCheckError::ReflogTooManyEntries {
            problematic_reflogs,
        })
    }
}

pub(super) fn structure(is_bare: bool, mismatch: Option<String>) -> Result<(), SanityCheckError> {
    if let Some(actual) = mismatch {
        let expected = if is_bare { "." } else { ".git" }.to_string();
        return Err(SanityCheckError::GitDirStructure {
            expected,
            actual,
            is_bare,
        });
    }
    Ok(())
}

pub(super) fn reference_conflicts(ctx: &RepositorySnapshot) -> Result<(), SanityCheckError> {
    if ctx.ignore_case {
        check_case_insensitive_conflicts(&ctx.refs, ctx.precompose_unicode)?;
    }
    if ctx.precompose_unicode {
        check_unicode_normalization_conflicts(&ctx.refs)?;
    }
    Ok(())
}

pub(super) fn check_case_insensitive_conflicts(
    refs: &HashMap<String, String>,
    precompose: bool,
) -> Result<(), SanityCheckError> {
    conflicts(refs, ConflictType::CaseInsensitive, |name| {
        // Git for Windows usually enables ignorecase without precomposition.
        // Keep the same equivalence rules as the destination ref check.
        if precompose {
            name.nfd().default_case_fold().nfd().collect()
        } else {
            name.chars().default_case_fold().collect()
        }
    })
}

pub(super) fn check_unicode_normalization_conflicts(
    refs: &HashMap<String, String>,
) -> Result<(), SanityCheckError> {
    conflicts(refs, ConflictType::UnicodeNormalization, |name| {
        name.nfc().collect()
    })
}

fn conflicts(
    refs: &HashMap<String, String>,
    conflict_type: ConflictType,
    normalize: impl Fn(&str) -> String,
) -> Result<(), SanityCheckError> {
    let mut groups: HashMap<String, Vec<&str>> = HashMap::new();
    for name in refs.keys() {
        groups.entry(normalize(name)).or_default().push(name);
    }
    let conflicts: Vec<_> = groups
        .into_iter()
        .filter(|(_, names)| names.len() > 1)
        .map(|(key, names)| (key, names.into_iter().map(str::to_owned).collect()))
        .collect();
    if conflicts.is_empty() {
        Ok(())
    } else {
        Err(SanityCheckError::ReferenceConflict {
            conflict_type,
            conflicts,
        })
    }
}

pub(super) fn unpushed_changes(ctx: &RepositorySnapshot) -> Result<(), SanityCheckError> {
    const ORIGIN: &str = "refs/remotes/origin/";
    if ctx.is_bare || !ctx.refs.keys().any(|name| name.starts_with(ORIGIN)) {
        return Ok(());
    }

    // The snapshot is already indexed by full ref name. Only copy names and
    // object IDs for branches that need to appear in the failure report.
    let mut unpushed_branches = Vec::new();
    for (branch, local_hash) in &ctx.refs {
        let Some(name) = branch.strip_prefix("refs/heads/") else {
            continue;
        };
        let remote_hash = ctx.refs.get(&format!("{ORIGIN}{name}"));
        if remote_hash != Some(local_hash) {
            unpushed_branches.push(UnpushedBranch {
                branch_name: branch.clone(),
                local_hash: local_hash.clone(),
                remote_hash: remote_hash.cloned(),
            });
        }
    }
    if unpushed_branches.is_empty() {
        Ok(())
    } else {
        Err(SanityCheckError::UnpushedChanges { unpushed_branches })
    }
}

pub(super) fn freshly_packed(
    replace_refs_count: usize,
    packs: usize,
    loose_count: usize,
) -> Result<(), SanityCheckError> {
    // Replace refs account for loose objects even in a freshly packed clone.
    let other_loose = loose_count.saturating_sub(replace_refs_count);
    if (packs == 1 && other_loose == 0) || (packs == 0 && other_loose < 100) {
        return Ok(());
    }
    Err(SanityCheckError::NotFreshlyPacked {
        packs,
        loose_count,
        replace_refs_count,
    })
}
