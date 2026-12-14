//! Git-backed observations for preflight. These functions interpret command
//! exit codes and output without deciding if a rewrite should proceed.
use std::io;
use std::path::Path;
use std::time::Instant;

use super::already_ran::check_already_ran_detection;
use super::checks::{RepositorySnapshot, Worktree};
use super::preflight::Repository;
use super::{
    DebugOutputManager, GitCommandError, GitCommandExecutor, SanityCheckContext, SanityCheckError,
};
use crate::git_config::GitConfig;
use crate::gitutil;

impl SanityCheckContext {
    /// Create a new sanity check context from a repository path
    ///
    /// Initializes a context by gathering all necessary repository information
    /// in a single operation. This includes determining repository type, reading
    /// Git configuration, collecting all references, and identifying replace refs.
    ///
    /// # Arguments
    ///
    /// * `repo_path` - Path to the Git repository
    ///
    /// # Returns
    ///
    /// Returns a fully initialized `SanityCheckContext` or an IO error if
    /// repository information cannot be gathered.
    ///
    /// # Errors
    ///
    /// This function will return an error if:
    /// * The path is not a valid Git repository
    /// * Git commands fail to execute
    /// * Repository state cannot be determined
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use std::path::Path;
    /// use filter_repo_rs::sanity::SanityCheckContext;
    ///
    /// match SanityCheckContext::new(Path::new(".")) {
    ///     Ok(ctx) => {
    ///         println!("Repository type: {}", if ctx.is_bare { "bare" } else { "non-bare" });
    ///         println!("Case-insensitive: {}", ctx.config.ignore_case);
    ///     }
    ///     Err(e) => eprintln!("Failed to create context: {}", e),
    /// }
    /// ```
    pub fn new(repo_path: &Path) -> io::Result<Self> {
        // Determine if repository is bare
        let is_bare = gitutil::is_bare_repository(repo_path)?;

        // Read Git configuration
        let config = GitConfig::read_from_repo(repo_path)?;

        // Get all references
        let refs = gitutil::get_all_refs(repo_path)?;

        // Get replace references
        let replace_refs = gitutil::get_replace_refs(repo_path)?;

        Ok(SanityCheckContext {
            repo_path: repo_path.to_path_buf(),
            is_bare,
            config,
            refs,
            replace_refs,
        })
    }
}

impl From<SanityCheckContext> for RepositorySnapshot {
    fn from(ctx: SanityCheckContext) -> Self {
        Self {
            is_bare: ctx.is_bare,
            ignore_case: ctx.config.ignore_case,
            precompose_unicode: ctx.config.precompose_unicode,
            refs: ctx.refs,
            replace_refs_count: ctx.replace_refs.len(),
        }
    }
}

pub(super) struct GitRepository<'a> {
    dir: &'a Path,
    debug: &'a DebugOutputManager,
    executor: GitCommandExecutor,
}

impl<'a> GitRepository<'a> {
    pub fn new(dir: &'a Path, debug: &'a DebugOutputManager) -> Self {
        Self {
            dir,
            debug,
            executor: GitCommandExecutor::new(dir),
        }
    }

    fn dirty(&self, args: &[&str], kind: &str) -> io::Result<bool> {
        match self.executor.run_command(args) {
            Ok(_) => Ok(false),
            Err(GitCommandError::ExecutionFailed { exit_code: 1, .. }) => Ok(true),
            Err(e) => Err(io::Error::other(format!(
                "Failed to check {kind} changes: {e}"
            ))),
        }
    }
}

impl Repository for GitRepository<'_> {
    fn check_marker(&self, preview: bool) -> Result<(), SanityCheckError> {
        check_already_ran_detection(self.dir, preview)
    }

    fn verify_repository(&self) -> io::Result<()> {
        gitutil::git_dir(self.dir).map(|_| ())
    }

    fn is_bare(&self) -> io::Result<bool> {
        gitutil::is_bare_repository(self.dir)
    }

    fn worktree(&self) -> io::Result<Worktree> {
        Ok(Worktree {
            staged: self.dirty(&["diff", "--staged", "--quiet"], "staged")?,
            unstaged: self.dirty(&["diff", "--quiet"], "unstaged")?,
        })
    }

    fn untracked(&self) -> io::Result<Vec<String>> {
        match self
            .executor
            .run_command(&["ls-files", "-o", "--exclude-standard", "--directory"])
        {
            Ok(output) => Ok(output
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()),
            Err(GitCommandError::ExecutionFailed { .. }) => Ok(Vec::new()),
            Err(e) => Err(io::Error::other(format!(
                "Failed to check untracked files: {e}"
            ))),
        }
    }

    fn snapshot(&self) -> io::Result<RepositorySnapshot> {
        let ctx = SanityCheckContext::new(self.dir)?;
        self.debug.log_context_creation(&ctx);
        Ok(ctx.into())
    }

    fn layout_mismatch(&self, bare: bool) -> io::Result<Option<String>> {
        if gitutil::validate_git_dir_structure(self.dir, bare).is_ok() {
            return Ok(None);
        }
        let path = gitutil::git_dir(self.dir)?;
        let actual = if bare {
            path.display().to_string()
        } else {
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("unknown")
                .to_owned()
        };
        Ok(Some(actual))
    }

    fn reflogs(&self) -> io::Result<Vec<(String, usize)>> {
        gitutil::list_all_reflogs(self.dir)?
            .into_iter()
            .map(|name| {
                let entries = gitutil::get_reflog_entries(self.dir, &name)?;
                Ok((name, entries.len()))
            })
            .collect()
    }

    fn packing(&self) -> io::Result<(usize, usize)> {
        let args = ["count-objects", "-v"];
        let start = Instant::now();
        let result = self.executor.run_command(&args);
        self.debug.log_git_command(&args, start.elapsed(), &result);
        let output =
            result.map_err(|e| io::Error::other(format!("Failed to count objects: {e}")))?;
        let mut packs = 0;
        let mut loose = 0;
        for line in output.lines() {
            if let Some(value) = line.strip_prefix("packs: ") {
                packs = value.trim().parse().unwrap_or(0);
            }
            if let Some(value) = line.strip_prefix("count: ") {
                loose = value.trim().parse().unwrap_or(0);
            }
        }
        Ok((packs, loose))
    }

    fn remotes(&self) -> io::Result<Vec<String>> {
        match self.executor.run_command(&["remote"]) {
            Ok(output) => Ok(output.trim().lines().map(|s| s.trim().to_owned()).collect()),
            Err(GitCommandError::ExecutionFailed { stderr, .. }) if stderr.is_empty() => {
                Ok(Vec::new())
            }
            Err(e) => Err(io::Error::other(format!(
                "Failed to get remote configuration: {e}"
            ))),
        }
    }

    fn has_stash(&self) -> io::Result<bool> {
        match self
            .executor
            .run_command(&["rev-parse", "--verify", "--quiet", "refs/stash"])
        {
            Ok(_) => Ok(true),
            Err(GitCommandError::ExecutionFailed { exit_code, .. }) if exit_code != 0 => Ok(false),
            Err(e) => Err(io::Error::other(format!(
                "Failed to check stash status: {e}"
            ))),
        }
    }

    fn worktree_count(&self) -> io::Result<usize> {
        match self.executor.run_command(&["worktree", "list"]) {
            Ok(output) => Ok(output.lines().count()),
            Err(GitCommandError::ExecutionFailed { .. }) => Ok(0),
            Err(e) => Err(io::Error::other(format!(
                "Failed to check worktree count: {e}"
            ))),
        }
    }
}
