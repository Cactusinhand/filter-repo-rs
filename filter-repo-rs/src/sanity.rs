//! Sanity check functionality for Git repository filtering operations
//!
//! This module provides comprehensive validation of Git repository state before
//! performing potentially destructive filtering operations. It implements various
//! checks to ensure repository safety and prevent data loss.
//!
//! # Overview
//!
//! The sanity check system validates multiple aspects of repository state:
//!
//! * **Repository Structure**: Validates Git directory structure for bare/non-bare repos
//! * **Reference Conflicts**: Detects case-insensitive and Unicode normalization conflicts
//! * **Repository Freshness**: Ensures repository is freshly cloned or properly packed
//! * **Unpushed Changes**: Verifies local branches match their remote counterparts
//! * **Working Tree State**: Checks for uncommitted changes, untracked files, stashes
//! * **Replace References**: Handles Git replace references in freshness calculations
//!
//! # Check order
//!
//! [`preflight()`] selects checks according to the safety flags. Preview
//! validates the marker, sensitive options and target. A full rewrite checks
//! the worktree before loading a [`SanityCheckContext`], shares the ref
//! snapshot across rules, then checks the worktree again before returning.
//!
//! # Handling failures
//!
//! ```rust,no_run
//! use filter_repo_rs::{FilterRepoError, Options, sanity::{preflight, SanityCheckError}};
//!
//! match preflight(&Options::default()) {
//!     Ok(()) => println!("Repository ready for filtering"),
//!     Err(FilterRepoError::Sanity(SanityCheckError::UntrackedFiles { files })) => {
//!         eprintln!("Found {} untracked files", files.len());
//!     }
//!     Err(err) => eprintln!("{err}"),
//! }
//! ```

use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use crate::error_core::Result as FilterRepoResult;
use crate::git_config::GitConfig;
use crate::opts::Options;
pub use crate::preflight_error::{ConflictType, SanityCheckError, UnpushedBranch};
use crate::Interaction;
use filter_repo_core::plan::SafetyPolicy;

mod already_ran;
mod checks;
mod command;
mod debug;
mod preflight;
mod repository;
mod sensitive;

#[cfg(test)]
mod preflight_tests;
#[cfg(test)]
mod tests;

pub use already_ran::{AlreadyRanChecker, AlreadyRanState};
pub use command::{GitCommandError, GitCommandExecutor};
pub use debug::DebugOutputManager;
use preflight::Mode;
pub(crate) use preflight::PreflightPlan;
pub use sensitive::SensitiveModeValidator;

/// Context structure to hold repository state and configuration for sanity checks
///
/// This holds the configuration and refs read together during a full check.
/// Mutable worktree state is queried separately.
///
/// # Fields
///
/// * `repo_path` - Path to the Git repository being checked
/// * `is_bare` - Whether the repository is a bare repository
/// * `config` - Git configuration settings relevant to sanity checks
/// * `refs` - All references in the repository (branches, tags, etc.)
/// * `replace_refs` - Set of replace reference object IDs
///
/// # Examples
///
/// ```rust,no_run
/// use std::path::Path;
/// use filter_repo_rs::sanity::SanityCheckContext;
///
/// let ctx = SanityCheckContext::new(Path::new(".")).unwrap();
/// println!("Repository has {} references", ctx.refs.len());
/// ```
pub struct SanityCheckContext {
    pub repo_path: std::path::PathBuf,
    pub is_bare: bool,
    pub config: GitConfig,
    pub refs: HashMap<String, String>,
    pub replace_refs: std::collections::HashSet<String>,
}

impl PreflightPlan {
    pub(crate) fn new(
        safety: &SafetyPolicy,
        sensitive: bool,
        source: &Path,
        target: &Path,
        override_stream: bool,
    ) -> Self {
        let mode = if safety.force || !safety.enforce_sanity {
            Mode::Skip
        } else if safety.dry_run {
            Mode::Preview
        } else {
            Mode::Rewrite
        };
        Self {
            mode,
            sensitive: SensitiveModeValidator::inputs(
                sensitive && mode != Mode::Skip,
                source,
                target,
                override_stream,
            ),
        }
    }
}

/// Perform comprehensive sanity checks on a Git repository before filtering
///
/// This function validates that a Git repository is in a safe state for
/// filtering operations. It performs multiple checks including repository
/// structure validation, reference conflict detection, freshness verification,
/// and working tree cleanliness.
///
/// # Arguments
///
/// * `opts` - Options containing repository path and control flags
///
/// # Returns
///
/// * `Ok(())` - Repository passed all sanity checks
/// * `Err(FilterRepoError::Sanity(_))` - The first failed check
///
/// # Behavior
///
/// * If `opts.force` is true, all checks are bypassed
/// * If `opts.enforce_sanity` is false, all checks are bypassed (not recommended)
/// * Dry runs validate the Git repository, marker format and sensitive mode
///   options without prompting or requiring a fresh clone.
/// * Otherwise, performs comprehensive validation including:
///   - Git directory structure validation
///   - Reference name conflict detection
///   - Repository freshness checks
///   - Unpushed changes detection
///   - Working tree cleanliness verification
///   - Multiple worktree detection
///
/// # Examples
///
/// ```rust,no_run
/// use filter_repo_rs::{Options, sanity::preflight};
/// use std::path::PathBuf;
///
/// let opts = Options {
///     target: PathBuf::from("."),
///     force: false,
///     enforce_sanity: true,
///     ..Default::default()
/// };
///
/// match preflight(&opts) {
///     Ok(()) => println!("Repository is ready for filtering"),
///     Err(e) => eprintln!("Sanity check failed: {}", e),
/// }
/// ```
pub fn preflight(opts: &Options) -> FilterRepoResult<()> {
    // Standalone preflight deliberately accepts callers without a complete
    // or valid rewrite, for example when only the repository is being checked.
    let plan = PreflightPlan::new(
        &opts.safety_policy(),
        opts.sensitive,
        &opts.source,
        &opts.target,
        opts.fe_stream_override.is_some(),
    );
    check(&plan, &opts.target, opts.debug_mode, Interaction::Silent)?;
    Ok(())
}

pub(crate) fn check(
    plan: &PreflightPlan,
    target: &Path,
    debug_mode: bool,
    interaction: Interaction,
) -> Result<(), SanityCheckError> {
    let start = Instant::now();
    let debug = DebugOutputManager::new(debug_mode && interaction == Interaction::Terminal);
    let repo = repository::GitRepository::new(target, &debug, interaction);
    let count = preflight::run(plan, &repo, |event| debug.observe(event))?;
    if count > 0 {
        debug.log_preflight_summary(start.elapsed(), count);
    }
    Ok(())
}

/// The export can outlive the initial preflight by hours. Check the live
/// index and tracked worktree once more before moving the branch.
pub(crate) fn recheck_worktree(target: &Path) -> std::io::Result<()> {
    use preflight::Repository;
    let debug = DebugOutputManager::new(false);
    let repo = repository::GitRepository::new(target, &debug, Interaction::Silent);
    if !repo.is_bare()? {
        repo.worktree()?.validate().map_err(|_| {
            std::io::Error::other("tracked files or the index changed during rewrite")
        })?;
    }
    Ok(())
}
