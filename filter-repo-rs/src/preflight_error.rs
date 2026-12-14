//! Structured preflight failures and their underlying causes.
use std::io;
use std::path::PathBuf;

/// A failed repository preflight check.
#[derive(Debug)]
pub enum SanityCheckError {
    /// Git directory structure validation failed
    GitDirStructure {
        expected: String,
        actual: String,
        is_bare: bool,
    },
    /// Reference name conflicts detected
    ReferenceConflict {
        conflict_type: ConflictType,
        conflicts: Vec<(String, Vec<String>)>,
    },
    /// Reflog has too many entries (not fresh)
    ReflogTooManyEntries {
        problematic_reflogs: Vec<(String, usize)>,
    },
    /// Unpushed changes detected
    UnpushedChanges {
        unpushed_branches: Vec<UnpushedBranch>,
    },
    /// Repository not freshly packed
    NotFreshlyPacked {
        packs: usize,
        loose_count: usize,
        replace_refs_count: usize,
    },
    /// Multiple worktrees found
    MultipleWorktrees { count: usize },
    /// Stashed changes present
    StashedChanges,
    /// Working tree not clean
    WorkingTreeNotClean {
        staged_dirty: bool,
        unstaged_dirty: bool,
    },
    /// Untracked files present
    UntrackedFiles { files: Vec<String> },
    /// Invalid remote configuration
    InvalidRemotes { remotes: Vec<String> },
    /// Underlying IO error
    IoError(io::Error),
    /// Already ran detection error
    AlreadyRan {
        ran_file: PathBuf,
        age_hours: u64,
        user_confirmed: bool,
    },
    /// Sensitive data removal mode incompatibility error
    SensitiveDataIncompatible { option: String, suggestion: String },
}

/// Types of reference conflicts that can occur on different filesystems
///
/// Different filesystems have different characteristics that can cause
/// reference name conflicts during Git operations.
#[derive(Debug, Clone)]
pub enum ConflictType {
    /// Case-insensitive filesystem conflict
    ///
    /// Occurs when references differ only in case (e.g., "main" vs "Main")
    /// on filesystems that don't distinguish case in filenames.
    CaseInsensitive,

    /// Unicode normalization conflict
    ///
    /// Occurs when references have different Unicode normalization forms
    /// that would be treated as the same filename on some filesystems.
    UnicodeNormalization,
}

/// Information about a branch with unpushed changes
///
/// Represents a local branch that differs from its remote counterpart,
/// indicating potential data loss if filtering proceeds.
#[derive(Debug, Clone)]
pub struct UnpushedBranch {
    /// Name of the local branch (e.g., "refs/heads/main")
    pub branch_name: String,

    /// Hash of the local branch HEAD
    pub local_hash: String,

    /// Hash of the remote branch HEAD, or None if remote doesn't exist
    pub remote_hash: Option<String>,
}

impl std::error::Error for SanityCheckError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SanityCheckError::IoError(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for SanityCheckError {
    fn from(err: io::Error) -> Self {
        SanityCheckError::IoError(err)
    }
}
