use std::fmt;
use std::io;
use std::path::PathBuf;

use colored::*;

fn highlight_flag(s: &str) -> ColoredString {
    s.yellow().bold()
}

fn highlight_cmd(s: &str) -> ColoredString {
    s.cyan().bold()
}

/// Comprehensive error types for sanity check failures
///
/// This enum provides detailed error information for various sanity check failures,
/// with each variant containing specific context about the problem and suggested
/// remediation steps when displayed.
///
/// # Error Categories
///
/// * **Structure Errors**: Git directory structure issues
/// * **Conflict Errors**: Reference name conflicts on filesystem
/// * **Freshness Errors**: Repository not in fresh/clean state
/// * **State Errors**: Working tree or repository state issues
/// * **Configuration Errors**: Invalid remote or worktree configuration
///
/// # Display Format
///
/// Each error variant implements detailed display formatting that includes:
/// * Clear problem description
/// * Specific details about what was found
/// * Suggested remediation steps
/// * Information about `--force` bypass option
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

impl fmt::Display for SanityCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SanityCheckError::GitDirStructure {
                expected,
                actual,
                is_bare,
            } => {
                writeln!(f, "Git directory structure validation failed.")?;
                if *is_bare {
                    writeln!(
                        f,
                        "Bare repository GIT_DIR should be '{}', but found '{}'.",
                        expected, actual
                    )?;
                    writeln!(f, "Ensure you're running filter-repo-rs from the root of the bare repository.")?;
                } else {
                    writeln!(
                        f,
                        "Non-bare repository GIT_DIR should be '{}', but found '{}'.",
                        expected, actual
                    )?;
                    writeln!(
                        f,
                        "Ensure you're running filter-repo-rs from the repository root directory."
                    )?;
                    writeln!(
                        f,
                        "The .git directory should be present in the current directory."
                    )?;
                }
                writeln!(f, "This indicates an improperly structured repository.")?;
                write!(f, "Use {} to bypass this check.", highlight_flag("--force"))
            }
            SanityCheckError::ReferenceConflict {
                conflict_type,
                conflicts,
            } => {
                match conflict_type {
                    ConflictType::CaseInsensitive => {
                        writeln!(
                            f,
                            "Reference name conflicts detected (case-insensitive filesystem):"
                        )?;
                    }
                    ConflictType::UnicodeNormalization => {
                        writeln!(
                            f,
                            "Reference name conflicts detected (Unicode normalization):"
                        )?;
                    }
                }
                for (normalized, conflicting_refs) in conflicts {
                    writeln!(
                        f,
                        "  Conflicting references for '{}': {}",
                        normalized,
                        conflicting_refs.join(", ")
                    )?;
                }
                writeln!(f, "These conflicts could cause issues on this filesystem.")?;
                match conflict_type {
                    ConflictType::CaseInsensitive => {
                        writeln!(
                            f,
                            "Rename conflicting references to have unique case-insensitive names."
                        )?;
                        writeln!(
                            f,
                            "Example: {} to resolve Main/main conflicts.",
                            highlight_cmd("git branch -m Main main-old")
                        )?;
                    }
                    ConflictType::UnicodeNormalization => {
                        writeln!(
                            f,
                            "Rename references to use consistent Unicode normalization."
                        )?;
                        writeln!(
                            f,
                            "This typically occurs with accented characters in reference names."
                        )?;
                    }
                }
                write!(f, "Use {} to bypass this check.", highlight_flag("--force"))
            }
            SanityCheckError::ReflogTooManyEntries {
                problematic_reflogs,
            } => {
                let total = problematic_reflogs.len();
                writeln!(
                    f,
                    "Repository is not fresh (multiple reflog entries detected in {} refs).",
                    total
                )?;
                // Only show examples in debug mode to avoid overwhelming output
                let show_examples = std::env::var("FRRS_DEBUG")
                    .ok()
                    .map(|v| matches!(v.as_str(), "1" | "true" | "yes"))
                    .unwrap_or(false);
                if show_examples && total > 0 {
                    let limit = 20usize.min(total);
                    writeln!(f, "Examples ({} of {}):", limit, total)?;
                    for (name, cnt) in problematic_reflogs.iter().take(limit) {
                        writeln!(f, "  {}: {} entries", name, cnt)?;
                    }
                }
                writeln!(f, "Expected a fresh clone (at most one entry per reflog).",)?;
                let cmd1 = "git reflog expire --expire=now --all".cyan().bold();
                let cmd2 = "git gc --prune=now".cyan().bold();
                writeln!(
                    f,
                    "Consider using a fresh clone, or run {} and {}.",
                    cmd1, cmd2,
                )?;
                if !show_examples {
                    writeln!(f, "Set FRRS_DEBUG=1 to see example refs.")?;
                }
                write!(f, "Use {} to bypass this check.", highlight_flag("--force"))
            }
            SanityCheckError::UnpushedChanges { unpushed_branches } => {
                writeln!(f, "Unpushed changes detected:")?;
                for branch in unpushed_branches {
                    match &branch.remote_hash {
                        Some(remote_hash) if remote_hash != "missing" => {
                            writeln!(
                                f,
                                "  {}: local {} != origin {}",
                                branch.branch_name,
                                &branch.local_hash[..8.min(branch.local_hash.len())],
                                &remote_hash[..8.min(remote_hash.len())]
                            )?;
                        }
                        _ => {
                            writeln!(
                                f,
                                "  {}: exists locally but not on origin",
                                branch.branch_name
                            )?;
                        }
                    }
                }
                writeln!(
                    f,
                    "All local branches should match their origin counterparts."
                )?;
                writeln!(f, "Push your changes or use a fresh clone.")?;
                write!(f, "Use {} to bypass this check.", highlight_flag("--force"))
            }
            SanityCheckError::NotFreshlyPacked {
                packs,
                loose_count,
                replace_refs_count,
            } => {
                writeln!(f, "Repository is not freshly packed.")?;
                write!(
                    f,
                    "Found {} pack(s) and {} loose object(s)",
                    packs, loose_count
                )?;
                if *replace_refs_count > 0 {
                    write!(f, " ({} are replace refs)", replace_refs_count)?;
                }
                writeln!(f, ".")?;
                writeln!(
                    f,
                    "Expected freshly packed repository (≤1 pack and <100 loose objects)."
                )?;
                writeln!(
                    f,
                    "Run {} to pack the repository or use a fresh clone.",
                    highlight_cmd("git gc")
                )?;
                write!(f, "Use {} to bypass this check.", highlight_flag("--force"))
            }
            SanityCheckError::MultipleWorktrees { count } => {
                writeln!(f, "Multiple worktrees found ({} total).", count)?;
                writeln!(
                    f,
                    "Repository filtering should be performed on a single worktree."
                )?;
                writeln!(f, "Remove additional worktrees or use the main worktree.")?;
                write!(f, "Use {} to bypass this check.", highlight_flag("--force"))
            }
            SanityCheckError::StashedChanges => {
                writeln!(f, "Stashed changes present.")?;
                writeln!(f, "Repository should have a clean state before filtering.")?;
                writeln!(
                    f,
                    "Apply or drop stashed changes: {} or {}.",
                    highlight_cmd("git stash pop"),
                    highlight_cmd("git stash drop")
                )?;
                write!(f, "Use {} to bypass this check.", highlight_flag("--force"))
            }
            SanityCheckError::WorkingTreeNotClean {
                staged_dirty,
                unstaged_dirty,
            } => {
                writeln!(f, "Working tree is not clean.")?;
                if *staged_dirty {
                    writeln!(f, "  - Staged changes detected")?;
                }
                if *unstaged_dirty {
                    writeln!(f, "  - Unstaged changes detected")?;
                }
                writeln!(f, "Commit or stash your changes before filtering.")?;
                write!(f, "Use {} to bypass this check.", highlight_flag("--force"))
            }
            SanityCheckError::UntrackedFiles { files } => {
                writeln!(f, "Untracked files present:")?;
                for file in files.iter().take(10) {
                    // Show first 10 files
                    writeln!(f, "  {}", file)?;
                }
                if files.len() > 10 {
                    writeln!(f, "  ... and {} more files", files.len() - 10)?;
                }
                writeln!(
                    f,
                    "Add, commit, or remove untracked files before filtering."
                )?;
                write!(f, "Use {} to bypass this check.", highlight_flag("--force"))
            }
            SanityCheckError::InvalidRemotes { remotes } => {
                writeln!(f, "Invalid remote configuration.")?;

                // Context-aware guidance for local clone detection
                if Self::detect_local_clone(remotes) {
                    writeln!(
                        f,
                        "Note: when cloning local repositories, use {}",
                        highlight_cmd("git clone --no-local")
                    )?;
                    writeln!(f, "to avoid filesystem-specific issues.")?;
                }

                writeln!(
                    f,
                    "Expected one remote 'origin' or no remotes, but found: {}",
                    remotes.join(", ")
                )?;
                writeln!(f, "Use a repository with proper remote configuration.")?;
                write!(f, "Use {} to bypass this check.", highlight_flag("--force"))
            }
            SanityCheckError::AlreadyRan {
                ran_file,
                age_hours,
                user_confirmed,
            } => {
                writeln!(f, "Filter-repo-rs has already been run on this repository.")?;
                writeln!(f, "Found marker file: {}", ran_file.display())?;
                writeln!(f, "Last run was {} hours ago.", age_hours)?;
                if !user_confirmed {
                    write!(
                        f,
                        "Use {} to bypass this check or confirm continuation when prompted.",
                        highlight_flag("--force")
                    )
                } else {
                    write!(f, "User declined to continue with existing state.")
                }
            }
            SanityCheckError::SensitiveDataIncompatible { option, suggestion } => {
                writeln!(
                    f,
                    "Sensitive data removal mode is incompatible with {}.",
                    option
                )?;
                writeln!(
                    f,
                    "This combination could compromise the security of sensitive data removal."
                )?;
                writeln!(f, "Suggestion: {}", suggestion)?;
                write!(
                    f,
                    "Use {} to bypass this check if you understand the security implications.",
                    highlight_flag("--force")
                )
            }
            SanityCheckError::IoError(err) => {
                write!(f, "IO error during sanity check: {err}")
            }
        }
    }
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

impl SanityCheckError {
    /// Detect if the remote configuration indicates a local clone
    ///
    /// Local clones often have filesystem paths as remote URLs, which can
    /// cause issues during repository filtering operations. This method
    /// analyzes the remote configuration to detect common local clone patterns.
    ///
    /// # Arguments
    ///
    /// * `remotes` - List of remote names found in the repository
    ///
    /// # Returns
    ///
    /// Returns `true` if the remote configuration suggests a local clone that
    /// should use `git clone --no-local` for proper operation.
    pub(crate) fn detect_local_clone(remotes: &[String]) -> bool {
        // We need to check the actual remote URLs, not just names
        // For now, we use heuristics based on common local clone issues

        // If there are no remotes, it's not necessarily a local clone issue
        if remotes.is_empty() {
            return false;
        }

        // The main indicator of problematic local clones is having remotes
        // with names that aren't 'origin' or having multiple remotes when
        // we expect just 'origin' or none

        // If we have exactly one remote named 'origin', it's likely fine
        if remotes.len() == 1 && remotes[0] == "origin" {
            return false;
        }

        // If we have multiple remotes or remotes with unusual names,
        // it might indicate a local clone that wasn't done with --no-local
        if remotes.len() > 1 || (remotes.len() == 1 && remotes[0] != "origin") {
            // Check for patterns that suggest filesystem paths as remote names
            for remote in remotes {
                // Skip 'origin' as it's expected
                if remote == "origin" {
                    continue;
                }

                // Local clones sometimes create remotes with filesystem paths as names
                if remote.contains('/') || remote.contains('\\') {
                    return true;
                }

                // Check for absolute path patterns
                if remote.starts_with('/') || remote.starts_with("./") || remote.starts_with("../")
                {
                    return true;
                }

                // Check for Windows-style paths
                if remote.len() > 2 && remote.chars().nth(1) == Some(':') {
                    return true;
                }
            }

            // If we have multiple remotes but none match filesystem patterns,
            // it's still potentially a local clone issue
            return remotes.len() > 1;
        }

        false
    }
}
