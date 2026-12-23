//! Opt-in diagnostics for preflight checks.
use std::time::{Duration, Instant};

use super::preflight::{Check, Event};
use super::repository::{ContextSummary, Observation};
use super::{GitCommandError, SanityCheckContext, SanityCheckError};

pub struct DebugOutputManager {
    enabled: bool,
    start_time: Instant,
}

impl DebugOutputManager {
    pub fn new(debug_enabled: bool) -> Self {
        DebugOutputManager {
            enabled: debug_enabled,
            start_time: Instant::now(),
        }
    }

    pub fn log_context_creation(&self, context: &SanityCheckContext) {
        self.context_summary(context.into());
    }

    fn context_summary(&self, context: ContextSummary<'_>) {
        if !self.enabled {
            return;
        }
        let elapsed = self.start_time.elapsed();
        eprintln!(
            "[DEBUG] [{:>8.2}ms] Context created for repository: {}",
            elapsed.as_secs_f64() * 1000.0,
            context.repo_path.display()
        );
        eprintln!(
            "[DEBUG] [{:>8.2}ms]   Repository type: {}",
            elapsed.as_secs_f64() * 1000.0,
            if context.is_bare { "bare" } else { "non-bare" }
        );
        eprintln!(
            "[DEBUG] [{:>8.2}ms]   References found: {}",
            elapsed.as_secs_f64() * 1000.0,
            context.ref_count
        );
        if context.replace_ref_count != 0 {
            eprintln!(
                "[DEBUG] [{:>8.2}ms]   Replace references: {}",
                elapsed.as_secs_f64() * 1000.0,
                context.replace_ref_count
            );
        }
        eprintln!(
            "[DEBUG] [{:>8.2}ms]   Case-insensitive filesystem: {}",
            elapsed.as_secs_f64() * 1000.0,
            context.ignore_case
        );
        if context.precompose_unicode {
            eprintln!(
                "[DEBUG] [{:>8.2}ms]   Unicode precomposition enabled",
                elapsed.as_secs_f64() * 1000.0
            );
        }
    }

    pub fn log_git_command(
        &self,
        args: &[&str],
        duration: Duration,
        result: &Result<String, GitCommandError>,
    ) {
        self.command_status(
            args.first().copied().unwrap_or(""),
            duration,
            result.is_ok(),
        );
    }

    pub(super) fn observe_repository(&self, observation: Observation<'_>) {
        match observation {
            Observation::Context(context) => self.context_summary(context),
            Observation::Command {
                name,
                duration,
                succeeded,
            } => {
                self.command_status(name, duration, succeeded);
            }
        }
    }

    fn command_status(&self, name: &str, duration: Duration, succeeded: bool) {
        if !self.enabled {
            return;
        }
        let elapsed = self.start_time.elapsed();
        // Command output and arguments may contain paths or credentials.
        let status = if succeeded { "succeeded" } else { "failed" };
        eprintln!(
            "[DEBUG] [{:>8.2}ms] Git command {} in {:>6.2}ms: git {}",
            elapsed.as_secs_f64() * 1000.0,
            status,
            duration.as_secs_f64() * 1000.0,
            name,
        );
    }

    pub fn log_sanity_check(&self, check_name: &str, result: &Result<(), SanityCheckError>) {
        if !self.enabled {
            return;
        }
        let elapsed = self.start_time.elapsed();
        match result {
            Ok(()) => {
                eprintln!(
                    "[DEBUG] [{:>8.2}ms] Sanity check PASSED: {}",
                    elapsed.as_secs_f64() * 1000.0,
                    check_name
                );
                match check_name {
                    "git_dir_structure" => eprintln!(
                        "[DEBUG] [{:>8.2}ms]   Reason: Git directory structure is valid",
                        elapsed.as_secs_f64() * 1000.0
                    ),
                    "reference_conflicts" => eprintln!(
                        "[DEBUG] [{:>8.2}ms]   Reason: No reference name conflicts detected",
                        elapsed.as_secs_f64() * 1000.0
                    ),
                    "reflog_entries" => eprintln!(
                        "[DEBUG] [{:>8.2}ms]   Reason: Repository appears fresh (acceptable reflog entries)",
                        elapsed.as_secs_f64() * 1000.0
                    ),
                    "unpushed_changes" => eprintln!(
                        "[DEBUG] [{:>8.2}ms]   Reason: All local branches match their remote counterparts",
                        elapsed.as_secs_f64() * 1000.0
                    ),
                    "freshly_packed" => eprintln!(
                        "[DEBUG] [{:>8.2}ms]   Reason: Repository is freshly packed with acceptable object count",
                        elapsed.as_secs_f64() * 1000.0
                    ),
                    "remote_configuration" => eprintln!(
                        "[DEBUG] [{:>8.2}ms]   Reason: Remote configuration is valid",
                        elapsed.as_secs_f64() * 1000.0
                    ),
                    "stash_presence" => eprintln!(
                        "[DEBUG] [{:>8.2}ms]   Reason: No stashed changes found",
                        elapsed.as_secs_f64() * 1000.0
                    ),
                    "working_tree_cleanliness" => eprintln!(
                        "[DEBUG] [{:>8.2}ms]   Reason: Working tree is clean",
                        elapsed.as_secs_f64() * 1000.0
                    ),
                    "untracked_files" => eprintln!(
                        "[DEBUG] [{:>8.2}ms]   Reason: No untracked files found",
                        elapsed.as_secs_f64() * 1000.0
                    ),
                    "worktree_count" => eprintln!(
                        "[DEBUG] [{:>8.2}ms]   Reason: Single worktree detected",
                        elapsed.as_secs_f64() * 1000.0
                    ),
                    "already_ran_detection" => eprintln!(
                        "[DEBUG] [{:>8.2}ms]   Reason: Already ran detection completed successfully",
                        elapsed.as_secs_f64() * 1000.0
                    ),
                    "sensitive_mode_validation" => eprintln!(
                        "[DEBUG] [{:>8.2}ms]   Reason: Sensitive mode options are compatible",
                        elapsed.as_secs_f64() * 1000.0
                    ),
                    _ => eprintln!(
                        "[DEBUG] [{:>8.2}ms]   Reason: Check completed successfully",
                        elapsed.as_secs_f64() * 1000.0
                    ),
                }
            }
            Err(e) => {
                eprintln!(
                    "[DEBUG] [{:>8.2}ms] Sanity check FAILED: {}",
                    elapsed.as_secs_f64() * 1000.0,
                    check_name
                );
                match e {
                    SanityCheckError::GitDirStructure {
                        expected,
                        actual,
                        is_bare,
                    } => {
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Reason: Git directory structure mismatch",
                            elapsed.as_secs_f64() * 1000.0
                        );
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Expected: {}, Found: {}, Bare: {}",
                            elapsed.as_secs_f64() * 1000.0,
                            expected,
                            actual,
                            is_bare
                        );
                    }
                    SanityCheckError::ReferenceConflict {
                        conflict_type,
                        conflicts,
                    } => {
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Reason: Reference name conflicts detected",
                            elapsed.as_secs_f64() * 1000.0
                        );
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Conflict type: {:?}, Count: {}",
                            elapsed.as_secs_f64() * 1000.0,
                            conflict_type,
                            conflicts.len()
                        );
                    }
                    SanityCheckError::ReflogTooManyEntries {
                        problematic_reflogs,
                    } => {
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Reason: Repository not fresh (too many reflog entries)",
                            elapsed.as_secs_f64() * 1000.0
                        );
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Problematic reflogs: {}",
                            elapsed.as_secs_f64() * 1000.0,
                            problematic_reflogs.len()
                        );
                    }
                    SanityCheckError::UnpushedChanges { unpushed_branches } => {
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Reason: Unpushed changes detected",
                            elapsed.as_secs_f64() * 1000.0
                        );
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Unpushed branches: {}",
                            elapsed.as_secs_f64() * 1000.0,
                            unpushed_branches.len()
                        );
                    }
                    SanityCheckError::NotFreshlyPacked {
                        packs,
                        loose_count,
                        replace_refs_count,
                    } => {
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Reason: Repository not freshly packed",
                            elapsed.as_secs_f64() * 1000.0
                        );
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Packs: {}, Loose objects: {}, Replace refs: {}",
                            elapsed.as_secs_f64() * 1000.0,
                            packs,
                            loose_count,
                            replace_refs_count
                        );
                    }
                    SanityCheckError::WorkingTreeNotClean {
                        staged_dirty,
                        unstaged_dirty,
                    } => {
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Reason: Working tree not clean",
                            elapsed.as_secs_f64() * 1000.0
                        );
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Staged dirty: {}, Unstaged dirty: {}",
                            elapsed.as_secs_f64() * 1000.0,
                            staged_dirty,
                            unstaged_dirty
                        );
                    }
                    SanityCheckError::UntrackedFiles { files } => {
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Reason: Untracked files present",
                            elapsed.as_secs_f64() * 1000.0
                        );
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Untracked file count: {}",
                            elapsed.as_secs_f64() * 1000.0,
                            files.len()
                        );
                    }
                    SanityCheckError::AlreadyRan { age_hours, .. } => {
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Reason: Already ran detection triggered",
                            elapsed.as_secs_f64() * 1000.0
                        );
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Age: {} hours",
                            elapsed.as_secs_f64() * 1000.0,
                            age_hours
                        );
                    }
                    SanityCheckError::SensitiveDataIncompatible { option, .. } => {
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Reason: Sensitive mode incompatibility",
                            elapsed.as_secs_f64() * 1000.0
                        );
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Incompatible option: {}",
                            elapsed.as_secs_f64() * 1000.0,
                            option
                        );
                    }
                    _ => {
                        eprintln!(
                            "[DEBUG] [{:>8.2}ms]   Reason: {}",
                            elapsed.as_secs_f64() * 1000.0,
                            e
                        );
                    }
                }
            }
        }
    }

    pub fn log_preflight_summary(&self, total_duration: Duration, checks_performed: usize) {
        if !self.enabled {
            return;
        }
        let elapsed = self.start_time.elapsed();
        eprintln!(
            "[DEBUG] [{:>8.2}ms] ========================================",
            elapsed.as_secs_f64() * 1000.0
        );
        eprintln!(
            "[DEBUG] [{:>8.2}ms] Preflight checks completed",
            elapsed.as_secs_f64() * 1000.0
        );
        eprintln!(
            "[DEBUG] [{:>8.2}ms]   Total duration: {:>6.2}ms",
            elapsed.as_secs_f64() * 1000.0,
            total_duration.as_secs_f64() * 1000.0
        );
        eprintln!(
            "[DEBUG] [{:>8.2}ms]   Checks performed: {}",
            elapsed.as_secs_f64() * 1000.0,
            checks_performed
        );
        if checks_performed > 0 {
            let avg_duration = total_duration.as_secs_f64() * 1000.0 / checks_performed as f64;
            eprintln!(
                "[DEBUG] [{:>8.2}ms]   Average check duration: {:>6.2}ms",
                elapsed.as_secs_f64() * 1000.0,
                avg_duration
            );
        }
        let total_ms = total_duration.as_secs_f64() * 1000.0;
        if total_ms > 100.0 {
            eprintln!(
                "[DEBUG] [{:>8.2}ms]   Performance: SLOW (>{:.0}ms threshold)",
                elapsed.as_secs_f64() * 1000.0,
                100.0
            );
        } else if total_ms > 50.0 {
            eprintln!(
                "[DEBUG] [{:>8.2}ms]   Performance: MODERATE (>{:.0}ms threshold)",
                elapsed.as_secs_f64() * 1000.0,
                50.0
            );
        } else {
            eprintln!(
                "[DEBUG] [{:>8.2}ms]   Performance: FAST (<{:.0}ms threshold)",
                elapsed.as_secs_f64() * 1000.0,
                50.0
            );
        }
        eprintln!(
            "[DEBUG] [{:>8.2}ms] ========================================",
            elapsed.as_secs_f64() * 1000.0
        );
    }

    pub fn log_message(&self, message: &str) {
        if !self.enabled {
            return;
        }
        let elapsed = self.start_time.elapsed();
        eprintln!(
            "[DEBUG] [{:>8.2}ms] {}",
            elapsed.as_secs_f64() * 1000.0,
            message
        );
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }
}

impl Check {
    fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::Marker => ("already_ran_detection", "Checking already ran detection"),
            Self::Sensitive => (
                "sensitive_mode_validation",
                "Validating sensitive mode options",
            ),
            Self::Repository => ("quick_repo_checks", "Validating target git repository"),
            Self::Worktree => (
                "early_worktree_checks",
                "Running quick worktree checks on target (cleanliness/untracked)",
            ),
            Self::Layout => ("git_dir_structure", "Checking Git directory structure"),
            Self::References => ("reference_conflicts", "Checking reference conflicts"),
            Self::Reflogs => ("reflog_entries", "Checking reflog entries"),
            Self::Unpushed => ("unpushed_changes", "Checking unpushed changes"),
            Self::Packing => (
                "freshly_packed",
                "Checking repository freshness (object packing)",
            ),
            Self::Remotes => ("remote_configuration", "Checking remote configuration"),
            Self::Stash => ("stash_presence", "Checking stash presence"),
            Self::Tracked => (
                "working_tree_cleanliness",
                "Checking working tree cleanliness",
            ),
            Self::Untracked => ("untracked_files", "Checking untracked files"),
            Self::Worktrees => ("worktree_count", "Checking worktree count"),
        }
    }
}

impl DebugOutputManager {
    pub(super) fn observe(&self, event: Event<'_>) {
        match event {
            Event::Start => self.log_message("Starting preflight checks"),
            Event::Checking(check) => self.log_message(check.labels().1),
            // The command logger has already reported count-objects failures.
            Event::Checked(Check::Packing, Err(SanityCheckError::IoError(_))) => {}
            Event::Checked(check, result) => self.log_sanity_check(check.labels().0, result),
            Event::ReadingSnapshot => self.log_message("Creating sanity check context"),
        }
    }
}
