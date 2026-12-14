//! Git transport for source ref migration and atomic ref batches.
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::gitutil;

pub(crate) fn has_origin(repo: &Path) -> io::Result<bool> {
    let remotes = Command::new("git")
        .arg("-C")
        .arg(repo)
        .arg("remote")
        .output()
        .map_err(|e| io::Error::other(format!("failed to run git remote: {e}")))?;
    if !remotes.status.success() {
        return Err(io::Error::other(format!(
            "git remote failed: {}",
            remotes.status
        )));
    }
    Ok(String::from_utf8_lossy(&remotes.stdout)
        .lines()
        .any(|name| name.trim() == "origin"))
}

pub(crate) fn fetch_all_refs(source: &Path) -> io::Result<()> {
    let mut fetch = Command::new("git");
    fetch.arg("-C").arg(source).args([
        "fetch",
        "-q",
        "--prune",
        "--update-head-ok",
        "--refmap",
        "",
        "origin",
        "+refs/*:refs/*",
    ]);
    if !io::stdin().is_terminal() {
        fetch
            .stdin(Stdio::null())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env("SSH_ASKPASS_REQUIRE", "never");
    }
    // Git's own errors may include credentials embedded in the remote URL.
    let status = fetch
        .stderr(Stdio::null())
        .status()
        .map_err(|e| io::Error::other(format!("failed to run git fetch: {e}")))?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "git fetch from origin failed with non-zero exit status ({status}). Check connectivity and credentials"
        )));
    }
    Ok(())
}

/// Apply one batch. Always reap the process, including on a broken input pipe.
pub(crate) fn update_refs(repo: &Path, payload: &[u8]) -> io::Result<()> {
    if payload.is_empty() {
        return Ok(());
    }
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["update-ref", "--no-deref", "--stdin"])
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| io::Error::other(format!("failed to run git update-ref: {e}")))?;
    let written = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("missing input pipe"))
        .and_then(|mut stdin| stdin.write_all(payload));
    let status = child
        .wait()
        .map_err(|e| io::Error::other(format!("failed to wait for git update-ref: {e}")))?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "git update-ref failed ({status}). Inspect ref locks and the current refs"
        )));
    }
    written.map_err(|e| io::Error::other(format!("failed to write to git update-ref: {e}")))
}

pub(crate) fn migrate_origin_to_heads(source: &Path) -> io::Result<()> {
    let refs = gitutil::get_all_refs(source)?;
    let mut payload = Vec::new();
    for (refname, hash) in &refs {
        let Some(suffix) = refname.strip_prefix("refs/remotes/origin/") else {
            continue;
        };
        let newref = format!("refs/heads/{suffix}");
        if suffix != "HEAD" && !refs.contains_key(&newref) {
            writeln!(payload, "create {newref} {hash}")?;
        }
        writeln!(payload, "delete {refname} {hash}")?;
    }
    update_refs(source, &payload)
        .map_err(|e| io::Error::other(format!("origin ref migration failed: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn git_status(repo: &std::path::Path, args: &[&str]) -> std::process::ExitStatus {
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .expect("git command should execute")
    }

    fn git_output(repo: &std::path::Path, args: &[&str]) -> (i32, String, String) {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("git command should execute");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }

    fn init_repo_with_commit() -> TempDir {
        let dir = tempfile::tempdir().expect("create tempdir");
        assert!(git_status(dir.path(), &["init"]).success());
        assert!(git_status(dir.path(), &["config", "user.name", "Migrate Test"]).success());
        assert!(git_status(dir.path(), &["config", "user.email", "migrate@test"]).success());
        std::fs::write(dir.path().join("README.md"), "seed\n").expect("write README");
        assert!(git_status(dir.path(), &["add", "README.md"]).success());
        assert!(git_status(dir.path(), &["commit", "-m", "seed"]).success());
        dir
    }

    #[test]
    fn fetch_all_refs_returns_error_when_fetch_fails() {
        let repo = init_repo_with_commit();
        assert!(git_status(
            repo.path(),
            &["remote", "add", "origin", "/path/that/does/not/exist"]
        )
        .success());

        let err = fetch_all_refs(repo.path()).expect_err("fetch should fail");
        assert!(
            err.to_string().contains("non-zero exit status"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn migrate_origin_to_heads_moves_remote_tracking_refs() {
        let repo = init_repo_with_commit();
        let (_code, head, _err) = git_output(repo.path(), &["rev-parse", "HEAD"]);
        let head = head.trim();
        assert!(git_status(
            repo.path(),
            &["update-ref", "refs/remotes/origin/feature", head]
        )
        .success());
        assert!(git_status(
            repo.path(),
            &["update-ref", "refs/remotes/origin/HEAD", head]
        )
        .success());

        migrate_origin_to_heads(repo.path()).expect("migration should succeed");

        let (feature_code, _, _) = git_output(repo.path(), &["show-ref", "refs/heads/feature"]);
        assert_eq!(feature_code, 0, "expected refs/heads/feature to be created");

        let (remote_code, _, _) =
            git_output(repo.path(), &["show-ref", "refs/remotes/origin/feature"]);
        assert_ne!(remote_code, 0, "remote-tracking ref should be removed");
        let (head_code, _, _) = git_output(repo.path(), &["show-ref", "refs/remotes/origin/HEAD"]);
        assert_ne!(head_code, 0, "origin/HEAD should be removed");
    }

    #[test]
    fn migrate_origin_to_heads_fails_if_ref_inventory_is_unavailable() {
        let dir = tempfile::tempdir().expect("create tempdir");
        assert!(migrate_origin_to_heads(dir.path()).is_err());
    }
}
