//! Git operations performed after ref publication. The application
//! chooses which steps run; repository-specific checks stay here.
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::fileutil::occupied;
use crate::gitutil::{is_bare_repository, run_required, write_status};
use crate::migrate::has_origin;
use filter_repo_core::ports::{Cleanup, EventSink, RewriteEvent};

/// A required smudge filter can fail after removing old files but before
/// committing the index. Only recreate missing paths from the verified old
/// index. Never run a second forced reset over a partially changed checkout.
pub(crate) fn restore_missing(
    target: &Path,
    verify: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    use std::io::Seek;
    if is_bare_repository(target)? {
        return Ok(());
    }
    let git = || {
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(target)
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1");
        cmd
    };
    run_required(
        git().args(["diff", "--cached", "--quiet", "--no-ext-diff", "HEAD", "--"]),
        "checking the original index",
    )?;
    let mut missing = tempfile::tempfile()?;
    let status = git()
        .args(["ls-files", "--deleted", "--full-name", "-z", "--", ":/"])
        .stdout(Stdio::from(missing.try_clone()?))
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(io::Error::other("failed to list missing tracked files"));
    }
    if missing.stream_position()? > 0 {
        missing.rewind()?;
        let root = crate::path_guard::worktree_root(target)?;
        run_required(
            Command::new("git")
                .arg("-C")
                .arg(root)
                .env("GIT_NO_REPLACE_OBJECTS", "1")
                .env("GIT_NO_LAZY_FETCH", "1")
                .args(["checkout-index", "--stdin", "-z"])
                .stdin(Stdio::from(missing)),
            "restoring missing tracked files",
        )?;
    }
    verify()
}

pub(crate) struct GitCleanup<'a> {
    pub target: &'a Path,
    pub git_dir: &'a Path,
    pub same_repo: bool,
}

impl Cleanup for GitCleanup<'_> {
    fn check_locks(&self, reset: bool, remove_origin: bool) -> io::Result<()> {
        let git_dir = self.git_dir;
        if reset && occupied(&git_dir.join("index.lock"))? && !is_bare_repository(self.target)? {
            return Err(io::Error::other("git reset --hard blocked by index.lock"));
        }
        if self.same_repo && remove_origin {
            let common = if git_dir.join("commondir").try_exists()? {
                crate::gitutil::common_directory(self.target)?
            } else {
                git_dir.to_path_buf()
            };
            if occupied(&common.join("config.lock"))? && has_origin(self.target)? {
                return Err(io::Error::other(
                    "git remote rm origin blocked by config.lock",
                ));
            }
        }
        Ok(())
    }

    fn reset_worktree(&self, quiet: bool) -> io::Result<()> {
        if is_bare_repository(self.target)? {
            return Ok(());
        }
        let mut reset = Command::new("git");
        reset.arg("-C").arg(self.target).arg("reset");
        if quiet {
            reset.arg("--quiet");
        }
        run_required(
            reset.arg("--hard").env("GIT_NO_LAZY_FETCH", "1"),
            "git reset --hard",
        )
    }

    fn remove_origin(&self, events: EventSink<'_>) -> io::Result<()> {
        if !self.same_repo || !has_origin(self.target)? {
            return Ok(());
        }
        // The staged transaction retired the original tracking refs.
        // Newly fetched tips must survive a concurrent remote update.
        if crate::migrate::has_tracking_refs(self.target)? {
            return Err(io::Error::other(
                "origin tracking refs changed before remote removal",
            ));
        }
        crate::migrate::validate_origin_removal(self.target)?;
        events(RewriteEvent::RemovingOrigin);
        let (status, cause) = write_status(
            Command::new("git")
                .arg("-C")
                .arg(self.target)
                .args(["remote", "rm", "origin"])
                .stdout(Stdio::null()),
        )
        .map_err(|e| io::Error::other(format!("failed to run git remote rm origin: {e}")))?;
        if !status.success() {
            return Err(cause.annotate(format!(
                "git remote rm origin failed with non-zero exit status ({status})"
            )));
        }
        Ok(())
    }

    fn cleanup(&self, aggressive: bool) -> io::Result<()> {
        self.cleanup_checked(aggressive, &|| Ok(()))
    }

    fn cleanup_checked(
        &self,
        aggressive: bool,
        guard: &dyn Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        let mut reflog = Command::new("git");
        reflog
            .arg("-C")
            .arg(self.target)
            .args(["reflog", "expire", "--expire=now"]);
        if aggressive {
            reflog.arg("--expire-unreachable=now");
        }
        run_required(reflog.arg("--all"), "git reflog expire")?;

        let mut gc = Command::new("git");
        gc.arg("-C").arg(self.target);
        crate::git_config::PackDefaults::read(self.target).apply_gc_limits(&mut gc);
        guard()?;
        gc.args(["gc", "--prune=now", "--quiet"]);
        if aggressive {
            gc.arg("--aggressive");
        }
        run_required(&mut gc, "git gc")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(repo: &Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(repo)
            .args(args)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed: {status}");
    }

    #[test]
    fn reset_skips_bare_repositories() {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "--bare", "--quiet"]);
        GitCleanup {
            target: repo.path(),
            git_dir: &repo.path().join(".git"),
            same_repo: true,
        }
        .reset_worktree(true)
        .unwrap();
        restore_missing(repo.path(), || {
            panic!("a bare repo has no worktree to recheck")
        })
        .unwrap();
    }

    #[test]
    fn remove_origin_leaves_other_remotes_alone_and_accepts_missing_origin() {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "--quiet"]);
        git(repo.path(), &["remote", "add", "origin", "."]);
        git(repo.path(), &["remote", "add", "upstream", "."]);
        let cleanup = GitCleanup {
            target: repo.path(),
            git_dir: &repo.path().join(".git"),
            same_repo: true,
        };
        let events = std::cell::RefCell::new(Vec::new());
        let record = |event| events.borrow_mut().push(event);
        cleanup.remove_origin(&record).unwrap();
        assert!(!has_origin(repo.path()).unwrap());
        cleanup.remove_origin(&record).unwrap();
        assert_eq!(events.take(), [RewriteEvent::RemovingOrigin]);
        git(repo.path(), &["config", "--get", "remote.upstream.url"]);
    }

    #[test]
    fn remove_origin_returns_error_on_rm_failure() {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "--quiet"]);
        git(repo.path(), &["remote", "add", "origin", "."]);
        std::fs::create_dir(repo.path().join(".git/config.lock")).unwrap();
        let err = GitCleanup {
            target: repo.path(),
            git_dir: &repo.path().join(".git"),
            same_repo: true,
        }
        .remove_origin(&|_| {})
        .unwrap_err();
        assert!(err.to_string().contains("non-zero exit status"), "{err}");
        assert!(has_origin(repo.path()).unwrap());
    }

    #[test]
    fn cleanup_propagates_git_errors() {
        let repo = tempfile::tempdir().unwrap();
        let cleanup = GitCleanup {
            target: repo.path(),
            git_dir: &repo.path().join(".git"),
            same_repo: true,
        };
        for aggressive in [false, true] {
            let err = cleanup.cleanup(aggressive).unwrap_err();
            assert!(
                err.to_string().starts_with("git reflog expire failed:"),
                "{err}"
            );
        }
        git(repo.path(), &["init", "--quiet"]);
        git(
            repo.path(),
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "commit",
                "--allow-empty",
                "-qm",
                "seed",
            ],
        );
        let error = cleanup
            .cleanup_checked(false, &|| Err(io::Error::other("concurrent ref update")))
            .unwrap_err();
        assert_eq!(error.to_string(), "concurrent ref update");
        cleanup.cleanup(false).unwrap();
        cleanup.cleanup(true).unwrap();
    }
}
