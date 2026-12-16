//! Git operations performed after ref and map publication. The application
//! chooses which steps run; repository-specific checks stay here.
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::gitutil::{is_bare_repository, run_required};
use crate::migrate::has_origin;
use filter_repo_core::ports::{Cleanup, EventSink, RewriteEvent};

pub(crate) struct GitCleanup<'a> {
    pub target: &'a Path,
    pub same_repo: bool,
}

impl Cleanup for GitCleanup<'_> {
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
        let status = Command::new("git")
            .arg("-C")
            .arg(self.target)
            .args(["remote", "rm", "origin"])
            .stderr(Stdio::null())
            .status()
            .map_err(|e| io::Error::other(format!("failed to run git remote rm origin: {e}")))?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "git remote rm origin failed with non-zero exit status ({status})"
            )));
        }
        Ok(())
    }

    fn cleanup(&self, aggressive: bool) -> io::Result<()> {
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
        gc.arg("-C")
            .arg(self.target)
            .args(["gc", "--prune=now", "--quiet"]);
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
            same_repo: true,
        }
        .reset_worktree(true)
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
        cleanup.cleanup(false).unwrap();
        cleanup.cleanup(true).unwrap();
    }
}
