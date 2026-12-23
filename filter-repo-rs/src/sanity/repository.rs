//! Git-backed observations for preflight. These functions interpret command
//! exit codes and output without deciding if a rewrite should proceed.
mod reflogs;

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use super::already_ran::check_already_ran_detection;
use super::checks::{RepositorySnapshot, Worktree};
use super::preflight::Repository;
use super::{GitCommandError, GitCommandExecutor, SanityCheckContext, SanityCheckError};
use crate::git_config::GitConfig;
use crate::gitutil;
use filter_repo_core::object_id::ObjectFormat;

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

/// Diagnostics need the repository path, counts and flags. Never forward
/// remote URLs, ref names, raw arguments or command output.
pub(super) struct ContextSummary<'a> {
    pub repo_path: &'a Path,
    pub is_bare: bool,
    pub ref_count: usize,
    pub replace_ref_count: usize,
    pub ignore_case: bool,
    pub precompose_unicode: bool,
}

impl<'a> From<&'a SanityCheckContext> for ContextSummary<'a> {
    fn from(ctx: &'a SanityCheckContext) -> Self {
        Self {
            repo_path: &ctx.repo_path,
            is_bare: ctx.is_bare,
            ref_count: ctx.refs.len(),
            replace_ref_count: ctx.replace_refs.len(),
            ignore_case: ctx.config.ignore_case,
            precompose_unicode: ctx.config.precompose_unicode,
        }
    }
}

pub(super) enum Observation<'a> {
    Context(ContextSummary<'a>),
    Command {
        name: &'static str,
        duration: Duration,
        succeeded: bool,
    },
}

pub(super) struct GitRepository<'a> {
    dir: &'a Path,
    executor: GitCommandExecutor,
    observe: &'a dyn Fn(Observation<'_>),
    confirm: &'a dyn Fn(u64) -> io::Result<bool>,
}

impl<'a> GitRepository<'a> {
    pub fn new(dir: &'a Path) -> Self {
        Self {
            dir,
            executor: GitCommandExecutor::new(dir),
            observe: &|_| {},
            confirm: &|_| Ok(false),
        }
    }

    pub fn with_callbacks(
        mut self,
        observe: &'a dyn Fn(Observation<'_>),
        confirm: &'a dyn Fn(u64) -> io::Result<bool>,
    ) -> Self {
        self.observe = observe;
        self.confirm = confirm;
        self
    }

    fn dirty(&self, args: &[&str], kind: &str) -> io::Result<bool> {
        match self.executor.run_command(args) {
            Ok(_) => Ok(false),
            Err(GitCommandError::ExecutionFailed { exit_code: 1, .. }) => Ok(true),
            Err(e) => Err(query_error(&format!("check {kind} changes"), e)),
        }
    }
}

// A failed observation is never evidence that the repository is clean.
// Keep raw command diagnostics (potentially containing private data) out
// of preflight reports.
fn query_error(operation: &str, error: GitCommandError) -> io::Error {
    match error {
        GitCommandError::ExecutionFailed { exit_code, .. } => io::Error::other(format!(
            "Failed to {operation}: git exited with status {exit_code}"
        )),
        other => io::Error::other(format!("Failed to {operation}: {other}")),
    }
}

impl Repository for GitRepository<'_> {
    fn check_marker(&self, preview: bool) -> Result<(), SanityCheckError> {
        check_already_ran_detection(self.dir, preview, self.confirm)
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
        self.executor
            .nul_records(&["ls-files", "-o", "--exclude-standard", "--directory", "-z"])
            .map_err(|e| query_error("check untracked files", e))
    }

    fn snapshot(&self) -> io::Result<RepositorySnapshot> {
        let ctx = SanityCheckContext::new(self.dir)?;
        (self.observe)(Observation::Context((&ctx).into()));
        Ok(ctx.into())
    }

    fn layout_mismatch(&self, bare: bool) -> io::Result<Option<String>> {
        match gitutil::validate_git_dir_structure(self.dir, bare) {
            Ok(()) => return Ok(None),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {}
            Err(error) => return Err(error),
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
        reflogs::counts(self.dir)
    }

    fn packing(&self) -> io::Result<(usize, usize)> {
        let args = ["count-objects", "-v"];
        let start = Instant::now();
        let result = self.executor.run_command(&args);
        (self.observe)(Observation::Command {
            name: args[0],
            duration: start.elapsed(),
            succeeded: result.is_ok(),
        });
        let output = result.map_err(|e| query_error("count objects", e))?;
        let count = |prefix: &str| {
            let mut values = output.lines().filter_map(|line| line.strip_prefix(prefix));
            match (
                values.next().and_then(|v| v.trim().parse::<usize>().ok()),
                values.next(),
            ) {
                (Some(value), None) => Ok(value),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Invalid git count-objects response for {prefix}"),
                )),
            }
        };
        Ok((count("packs:")?, count("count:")?))
    }

    fn remotes(&self) -> io::Result<Vec<String>> {
        match self.executor.run_command(&["remote"]) {
            Ok(output) => Ok(output.trim().lines().map(|s| s.trim().to_owned()).collect()),
            Err(e) => Err(query_error("get remote configuration", e)),
        }
    }

    fn has_stash(&self) -> io::Result<bool> {
        match self
            .executor
            .run_command(&["rev-parse", "--verify", "--quiet", "refs/stash"])
        {
            Ok(_) => Ok(true),
            // Only a quiet miss is a valid negative response.
            Err(GitCommandError::ExecutionFailed {
                exit_code: 1,
                stderr,
                ..
            }) if stderr.is_empty() => Ok(false),
            Err(e) => Err(query_error("check stash status", e)),
        }
    }

    fn worktree_count(&self) -> io::Result<usize> {
        let output = self
            .executor
            .run_command(&["worktree", "list", "--porcelain"])
            .map_err(|e| query_error("check worktree count", e))?;
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid git worktree list response",
            )
        };
        let mut count = 0;
        // Porcelain entries start with the checkout path followed by
        // either "bare" or the HEAD record. A partial entry proves nothing.
        let mut lines = output.lines().filter(|line| !line.is_empty());
        while let Some(line) = lines.next() {
            if !line.starts_with("worktree ") {
                if count == 0 {
                    return Err(invalid());
                }
                continue;
            }
            let state = lines.next().ok_or_else(invalid)?;
            if state != "bare"
                && state
                    .strip_prefix("HEAD ")
                    .and_then(|id| ObjectFormat::from_hex(id.as_bytes()))
                    .is_none()
            {
                return Err(invalid());
            }
            count += 1;
        }
        if count == 0 {
            return Err(invalid());
        }
        Ok(count)
    }
}
