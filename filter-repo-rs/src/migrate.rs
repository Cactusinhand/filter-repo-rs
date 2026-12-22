//! Git transport for source ref migration and atomic ref batches.
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};

mod staging;
pub(crate) use staging::{common_directory, initialize_alternate, FetchedRefs};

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

/// git remote rm follows the configured fetch destinations. A custom
/// refspec must not silently remove refs outside the staged transaction.
pub(crate) fn validate_origin_removal(repo: &Path) -> io::Result<()> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["config", "--null", "--get-all", "remote.origin.fetch"])
        .output()?;
    if out.status.code() == Some(1) && out.stderr.is_empty() && out.stdout.is_empty() {
        return Ok(());
    }
    if !out.status.success() {
        return Err(io::Error::other("cannot read origin fetch mappings"));
    }
    let mut refs = None;
    for mapping in out.stdout.split(|b| *b == 0) {
        let Some(split) = mapping.iter().position(|b| *b == b':') else {
            continue;
        };
        let dest = &mapping[split + 1..];
        if dest.is_empty() || dest.starts_with(TRACKING.as_bytes()) {
            continue;
        }
        // A mirror has a broad mapping even when there is no unrelated
        // tracking namespace. Refuse only destinations actually at risk.
        let foreign = match &refs {
            Some(existing) => existing,
            None => refs.insert(crate::gitutil::get_all_refs(repo)?),
        };
        let overlaps = |name: &[u8]| {
            if let Some(star) = dest.iter().position(|b| *b == b'*') {
                name.starts_with(&dest[..star]) && name.ends_with(&dest[star + 1..])
            } else {
                name == dest
            }
        };
        if foreign.keys().any(|name| {
            name.starts_with("refs/remotes/")
                && !name.starts_with(TRACKING)
                && overlaps(name.as_bytes())
        }) {
            return Err(io::Error::other("ref conflict: origin fetch mapping could remove refs outside refs/remotes/origin/. Use --partial to preserve the remote"));
        }
    }
    Ok(())
}

pub(crate) fn require_complete_history(repo: &Path) -> io::Result<()> {
    check_graph(&common_directory(repo)?)
}

fn check_graph(common: &Path) -> io::Result<()> {
    let pack = common.join("objects/pack");
    if pack.try_exists()? {
        for entry in std::fs::read_dir(pack)? {
            if entry?
                .path()
                .extension()
                .is_some_and(|suffix| suffix == "promisor")
            {
                return Err(io::Error::other(
                    "cannot rewrite a partial clone. Use a complete clone",
                ));
            }
        }
    }
    if common.join("shallow").try_exists()? {
        return Err(io::Error::other(
            "cannot rewrite a shallow repository, use a complete clone",
        ));
    }
    if common.join("info/grafts").try_exists()? {
        return Err(io::Error::other(
            "cannot safely rewrite history with grafts",
        ));
    }
    Ok(())
}

/// Apply one batch without committing a prefix of the input.
pub(crate) fn update_refs(repo: &Path, payload: &[u8]) -> io::Result<()> {
    if payload.is_empty() {
        return Ok(());
    }
    // Git treats EOF as a request to commit the complete batch. Hand it
    // a finished file, so a failed write cannot commit a valid prefix.
    use std::io::Seek;
    let mut input = tempfile::tempfile()?;
    input.write_all(payload)?;
    input.rewind()?;
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["update-ref", "--no-deref", "--stdin"])
        .stdin(Stdio::from(input))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| io::Error::other(format!("failed to run git update-ref: {e}")))?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "git update-ref failed ({status}). Inspect ref locks and the current refs"
        )));
    }
    Ok(())
}

pub(crate) const TRACKING: &str = "refs/remotes/origin/";

/// A cheap, bounded probe keeps bare and local-only rewrites on the direct
/// stream path. Never infer absence from a failed Git invocation.
pub(crate) fn has_tracking_refs(source: &Path) -> io::Result<bool> {
    let output = Command::new("git")
        .arg("-C")
        .arg(source)
        .args(["for-each-ref", "--count=1", "--format=%(refname)", TRACKING])
        .output()?;
    if !output.status.success() || !output.stderr.is_empty() {
        return Err(io::Error::other(
            "git for-each-ref failed while checking origin tracking refs",
        ));
    }
    if output.stdout.is_empty() {
        return Ok(false);
    }
    if !output.stdout.starts_with(TRACKING.as_bytes()) {
        return Err(io::Error::other("invalid origin tracking ref response"));
    }
    Ok(true)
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
    fn staged_fetch_returns_error_when_fetch_fails() {
        let repo = init_repo_with_commit();
        assert!(git_status(
            repo.path(),
            &["remote", "add", "origin", "/path/that/does/not/exist"]
        )
        .success());

        let err = FetchedRefs::from_origin(repo.path(), crate::Interaction::Silent)
            .expect_err("fetch should fail");
        assert!(
            err.to_string().contains("non-zero exit status"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn stage_origin_heads_then_retire_tracking_refs() {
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
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/feature"
            ]
        )
        .success());

        assert!(has_tracking_refs(repo.path()).unwrap());
        let staged = FetchedRefs::local(repo.path()).unwrap();
        let mut proposed = crate::gitutil::get_all_refs(repo.path()).unwrap();
        staged.retire_tracking(&mut proposed).unwrap();
        assert!(has_tracking_refs(repo.path()).unwrap());

        let (feature_code, _, _) = git_output(staged.path(), &["show-ref", "refs/heads/feature"]);
        assert_eq!(feature_code, 0, "expected refs/heads/feature to be created");

        assert!(!proposed.keys().any(|name| name.starts_with(TRACKING)));
    }

    #[test]
    fn tracking_check_fails_if_ref_inventory_is_unavailable() {
        let dir = tempfile::tempdir().expect("create tempdir");
        assert!(has_tracking_refs(dir.path()).is_err());
    }
}
