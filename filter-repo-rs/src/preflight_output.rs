//! Human diagnostics for preflight failures. Keep formatting available through
//! the public error's Display implementation, outside the error model.
use std::fmt;
use std::io::{self, IsTerminal, Write};

use colored::{ColoredString, Colorize};

use crate::preflight_error::{ConflictType, SanityCheckError};

pub(crate) fn confirm_old_run(age_hours: u64) -> io::Result<bool> {
    // Never interpret a pipeline's data as permission to rewrite history.
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Ok(false);
    }
    eprintln!(
        "Filter-repo-rs was previously run on this repository {} hours ago.",
        age_hours
    );
    eprintln!("The repository may be in an intermediate state.");
    eprint!("Do you want to continue with the existing state? [y/N]: ");
    io::stderr().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let response = input.trim().to_lowercase();
    Ok(matches!(response.as_str(), "y" | "yes"))
}

fn highlight_flag(s: &str) -> ColoredString {
    s.yellow().bold()
}

fn highlight_cmd(s: &str) -> ColoredString {
    s.cyan().bold()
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
                let show_examples = matches!(
                    std::env::var("FRRS_DEBUG").as_deref(),
                    Ok("1" | "true" | "yes")
                );
                write_reflog_error(f, problematic_reflogs, show_examples)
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
                ..
            } => {
                writeln!(f, "Filter-repo-rs has already been run on this repository.")?;
                writeln!(f, "Found marker file: {}", ran_file.display())?;
                writeln!(f, "Last run was {} hours ago.", age_hours)?;
                write!(
                    f,
                    "Continuation requires confirmation in an interactive terminal (stdin and stderr). Review the previous rewrite or use a fresh clone."
                )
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

fn write_reflog_error(
    f: &mut impl fmt::Write,
    problematic_reflogs: &[(String, usize)],
    show_examples: bool,
) -> fmt::Result {
    let total = problematic_reflogs.len();
    writeln!(
        f,
        "Repository is not fresh (multiple reflog entries detected in {} refs).",
        total
    )?;
    if show_examples && total > 0 {
        let limit = 20usize.min(total);
        writeln!(f, "Examples ({} of {}):", limit, total)?;
        for (name, cnt) in problematic_reflogs.iter().take(limit) {
            writeln!(f, "  {}: {} entries", name, cnt)?;
        }
    }
    writeln!(f, "Expected a fresh clone (at most one entry per reflog).",)?;
    let cmd1 = highlight_cmd("git reflog expire --expire=now --all");
    let cmd2 = highlight_cmd("git gc --prune=now");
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

impl SanityCheckError {
    /// Only remote names are available here. Recommend a non-local clone for
    /// path-like names or multiple remotes without ever looking up their URLs.
    pub(crate) fn detect_local_clone(remotes: &[String]) -> bool {
        match remotes {
            [] => false,
            [name] => {
                name.contains(['/', '\\']) || (name.len() > 2 && name.chars().nth(1) == Some(':'))
            }
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflog_names_are_hidden_by_default_and_debug_output_is_bounded() {
        let entries: Vec<_> = (1..=21)
            .map(|n| (format!("refs/heads/branch-{n}"), n + 1))
            .collect();
        let mut text = String::new();
        write_reflog_error(&mut text, &entries, false).unwrap();
        assert!(text.contains("multiple reflog entries detected in 21 refs"));
        assert!(text.contains("Set FRRS_DEBUG=1 to see example refs."));
        assert!(!text.contains("refs/heads/"));

        text.clear();
        write_reflog_error(&mut text, &entries, true).unwrap();
        assert!(text.contains("Examples (20 of 21):"));
        assert!(text.contains("  refs/heads/branch-20: 21 entries\n"));
        assert!(!text.contains("refs/heads/branch-21"));
        assert!(!text.contains("Set FRRS_DEBUG"));
    }
}
