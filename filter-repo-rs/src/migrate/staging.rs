//! Private export source for sensitive fetches and full cross-repo rewrites.
//! No remote URL, raw Git diagnostic, or ref name is included in errors here.
use std::ffi::OsString;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::RefSnapshot;
use tempfile::TempDir;

use super::{update_refs, TRACKING};
use crate::{gitutil, Interaction};

#[derive(Debug)]
pub(crate) struct FetchedRefs {
    temp: TempDir,
    tracking: RefSnapshot,
    fetched: bool,
}

impl FetchedRefs {
    /// Drop only the original, already exported refs from the proposed
    /// snapshot. A concurrent fetch invalidates the transaction.
    pub(crate) fn retire_tracking(&self, refs: &mut RefSnapshot) -> io::Result<()> {
        if refs
            .keys()
            .filter(|name| name.starts_with(TRACKING))
            .count()
            != self.tracking.len()
            || self
                .tracking
                .iter()
                .any(|(name, oid)| refs.get(name) != Some(oid))
        {
            return Err(io::Error::other("tracking refs changed during rewrite"));
        }
        refs.retain(|name, _| !name.starts_with(TRACKING));
        Ok(())
    }

    pub(crate) fn path(&self) -> &Path {
        self.temp.path()
    }

    /// A local snapshot contains only objects from the original repository.
    pub(crate) fn fetched(&self) -> bool {
        self.fetched
    }

    pub(crate) fn local(source: &Path) -> io::Result<Self> {
        Self::prepare(source, None)
    }

    pub(crate) fn from_origin(source: &Path, interaction: Interaction) -> io::Result<Self> {
        Self::prepare(source, Some(interaction))
    }

    fn prepare(source: &Path, remote: Option<Interaction>) -> io::Result<Self> {
        let mut temp = tempfile::Builder::new();
        temp.prefix("filter-repo-export-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.permissions(fs::Permissions::from_mode(0o700));
        }
        let temp = temp.tempdir()?;
        let path = temp.path();
        let common = common_directory(source)?;
        super::check_graph(&common)?;
        initialize_alternate(path, &common, gitutil::object_format(source)?)?;
        if let Some(interaction) = remote {
            fetch(source, path, &common, interaction)?;
            super::check_graph(path)?;
        }
        let mut local = RefSnapshot::new();
        let mut primary = None;
        gitutil::for_each_ref(source, |name, oid, _, sym| {
            if name == "refs/remotes/origin/HEAD" {
                if !sym.starts_with(TRACKING) {
                    return Err(io::Error::other(
                        "ref conflict: origin/HEAD is not a tracking alias",
                    ));
                }
                primary = Some(sym.to_owned());
            } else if !sym.is_empty() {
                return Err(io::Error::other(
                    "ref conflict: cannot migrate a symbolic ref without its alias",
                ));
            }
            if local.insert(name.to_owned(), oid.to_owned()).is_some() {
                return Err(io::Error::other("duplicate local ref"));
            }
            Ok(())
        })?;
        if primary.is_some_and(|refname| !local.contains_key(&refname)) {
            return Err(io::Error::other("missing origin/HEAD target"));
        }
        let fetched = gitutil::get_all_refs(path)?;
        if fetched.keys().any(|name| name.starts_with(TRACKING)) {
            return Err(io::Error::other(
                "ref conflict: remote advertises the local origin tracking namespace",
            ));
        }
        let mut combined = fetched.clone();
        let mut tracking = RefSnapshot::new();
        for (name, oid) in local {
            if let Some(short) = name.strip_prefix(TRACKING) {
                if short != "HEAD" {
                    integrate(path, &mut combined, &format!("refs/heads/{short}"), &oid)?;
                }
                tracking.insert(name, oid);
            } else {
                integrate(path, &mut combined, &name, &oid)?;
            }
        }

        let mut edits = Vec::new();
        for (name, oid) in &combined {
            match fetched.get(name) {
                Some(old) if old == oid => {}
                Some(old) => writeln!(edits, "update {name} {oid} {old}")?,
                None => writeln!(edits, "create {name} {oid}")?,
            }
        }
        update_refs(path, &edits)
            .map_err(|e| io::Error::other(format!("isolated ref conflict: {e}")))?;
        if gitutil::get_all_refs(path)? != combined {
            return Err(io::Error::other(
                "isolated ref migration produced an incomplete snapshot",
            ));
        }
        Ok(Self {
            temp,
            tracking,
            fetched: remote.is_some(),
        })
    }
}

/// Share existing objects for reads only. Every ref and every new
/// object is local to the private bare repository until publication.
pub(crate) fn initialize_alternate(
    path: &Path,
    common: &Path,
    format: ObjectFormat,
) -> io::Result<PathBuf> {
    let mut init = Command::new("git");
    init.arg("-C")
        .arg(path)
        .args(["init", "--bare", "--quiet", "--template="]);
    match format {
        ObjectFormat::Sha1 => {
            init.env("GIT_DEFAULT_HASH", "sha1");
        }
        ObjectFormat::Sha256 => {
            init.arg("--object-format=sha256");
        }
    }
    gitutil::run_required(&mut init, "initializing isolated Git repository")?;
    let objects = common.join("objects").canonicalize()?;
    let alternate = gitutil::git_path(&objects)?;
    let raw = alternate.as_os_str().as_encoded_bytes();
    if raw.contains(&b'\n') || raw.contains(&b'\r') {
        return Err(io::Error::other("invalid alternate object directory"));
    }
    fs::create_dir_all(path.join("objects/info"))?;
    fs::write(path.join("objects/info/alternates"), [raw, b"\n"].concat())?;
    Ok(objects)
}

pub(crate) fn common_directory(source: &Path) -> io::Result<PathBuf> {
    let git_dir = gitutil::git_dir(source)?;
    match fs::read(git_dir.join("commondir")) {
        Ok(line) => {
            let line = line.strip_suffix(b"\n").unwrap_or(&line);
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let relative = std::str::from_utf8(line)
                .map_err(|_| io::Error::other("invalid Git common directory"))?;
            git_dir.join(relative).canonicalize()
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => git_dir.canonicalize(),
        Err(e) => Err(e),
    }
}

fn fetch(source: &Path, scratch: &Path, common: &Path, interaction: Interaction) -> io::Result<()> {
    // Keep the original working directory so relative remote URLs resolve
    // identically. Include the local transport settings without copying them
    // (or a potentially credential-bearing URL) into the scratch repo.
    let mut local_config = OsString::from("include.path=");
    local_config.push(gitutil::git_path(&common.join("config"))?);
    let mut fetch = Command::new("git");
    fetch
        .arg("-C")
        .arg(source)
        .arg("--git-dir")
        .arg(scratch)
        .arg("-c")
        .arg(local_config)
        .args([
            "-c",
            "core.bare=true",
            "-c",
            "remote.origin.mirror=false",
            "fetch",
            "-q",
            "--no-prune",
            "--no-tags",
            "--no-recurse-submodules",
            "--refmap=",
            "origin",
            "+refs/*:refs/*",
        ]);
    if interaction == Interaction::Silent {
        // A library call must not launch a caller's interactive askpass UI.
        fetch.env("GIT_ASKPASS", "").env("SSH_ASKPASS", "");
    }
    if interaction == Interaction::Silent || !io::stdin().is_terminal() {
        fetch
            .stdin(Stdio::null())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env("SSH_ASKPASS_REQUIRE", "never");
    }
    let status = fetch
        .stdout(Stdio::null())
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

/// Matching tags must point at the exact same object. For branches keep
/// the newer tip if it contains the other history. Never silently choose
/// one side of a divergent pair, even when sanity checks were bypassed.
fn integrate(repo: &Path, refs: &mut RefSnapshot, name: &str, oid: &str) -> io::Result<()> {
    if let Some(current) = refs.get(name) {
        if oid == current {
            return Ok(());
        }
        if !name.starts_with("refs/heads/") {
            return Err(io::Error::other(
                "ref conflict: origin and local references disagree",
            ));
        }
        if ancestor(repo, oid, current)? {
            return Ok(());
        }
        if !ancestor(repo, current, oid)? {
            return Err(io::Error::other(
                "ref conflict: origin and local branches have diverged",
            ));
        }
    }
    refs.insert(name.to_owned(), oid.to_owned());
    Ok(())
}

fn ancestor(repo: &Path, older: &str, newer: &str) -> io::Result<bool> {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "--no-replace-objects",
            "merge-base",
            "--is-ancestor",
            older,
            newer,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(io::Error::other(
            "cannot verify origin and local ref ancestry",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gitutil::get_all_refs;

    fn git(repo: &Path, args: &[&str]) -> String {
        let p = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(p.status.success(), "{args:?}: {p:?}");
        String::from_utf8(p.stdout).unwrap().trim().to_string()
    }

    fn repos() -> TempDir {
        let base = tempfile::tempdir().unwrap();
        git(base.path(), &["init", "-q", "upstream"]);
        let remote = base.path().join("upstream");
        git(&remote, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        git(&remote, &["config", "user.name", "test"]);
        git(&remote, &["config", "user.email", "test@example.org"]);
        fs::write(remote.join("file"), "initial").unwrap();
        git(&remote, &["add", "file"]);
        git(&remote, &["commit", "--no-gpg-sign", "-qm", "initial"]);
        git(&remote, &["branch", "side"]);
        git(&remote, &["tag", "payload", "HEAD:file"]);
        git(
            base.path(),
            &["clone", "--no-local", "-q", "upstream", "checkout"],
        );
        let repo = base.path().join("checkout");
        git(&repo, &["remote", "set-url", "origin", "../upstream"]);
        git(&repo, &["tag", "local"]);
        fs::write(remote.join("file"), "new").unwrap();
        git(&remote, &["commit", "--no-gpg-sign", "-qam", "next"]);
        git(&remote, &["branch", "only-remote"]);
        base
    }

    #[test]
    fn scratch_sees_local_objects_new_remote_tips_and_relative_urls_without_source_updates() {
        let base = repos();
        let src = base.path().join("checkout");
        let before = get_all_refs(&src).unwrap();
        let staged = FetchedRefs::from_origin(&src, crate::Interaction::Silent).unwrap();
        let tmp = staged.path().to_owned();
        let after = get_all_refs(&tmp).unwrap();
        assert_eq!(before, get_all_refs(&src).unwrap());
        assert!(!src.join(".git/FETCH_HEAD").exists());
        assert_eq!(after.len(), 5);
        assert_eq!(after["refs/tags/local"], before["refs/heads/main"]);
        assert_eq!(after["refs/heads/side"], before["refs/remotes/origin/side"]);
        assert_eq!(after["refs/heads/main"], after["refs/heads/only-remote"]);
        assert_ne!(after["refs/heads/main"], before["refs/heads/main"]);
        assert_eq!(git(&tmp, &["show", "main:file"]), "new");
        assert_eq!(git(&tmp, &["show", "payload"]), "initial");
        assert_eq!(git(&tmp, &["remote"]), "");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(tmp.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        drop(staged);
        assert!(!tmp.exists());
    }

    #[test]
    fn local_stage_never_fetches_or_writes_tracking_refs() {
        let base = repos();
        let src = base.path().join("checkout");
        let before = get_all_refs(&src).unwrap();
        let staged = FetchedRefs::local(&src).unwrap();
        let after = get_all_refs(staged.path()).unwrap();
        assert_eq!(before, get_all_refs(&src).unwrap());
        assert_eq!(after.len(), 4);
        assert_eq!(after["refs/heads/main"], before["refs/heads/main"]);
        assert_eq!(after["refs/heads/side"], before["refs/remotes/origin/side"]);
        assert!(!after.contains_key("refs/heads/only-remote"));
        assert_eq!(git(staged.path(), &["show", "payload"]), "initial");
    }

    #[test]
    fn diverged_local_and_remote_tips_require_manual_resolution() {
        let base = repos();
        let src = base.path().join("checkout");
        git(
            &src,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.org",
                "commit",
                "--no-gpg-sign",
                "-qm",
                "local",
                "--allow-empty",
            ],
        );
        let before = get_all_refs(&src).unwrap();
        let err = FetchedRefs::from_origin(&src, crate::Interaction::Silent).unwrap_err();
        assert!(err.to_string().contains("ref conflict"), "{err}");
        assert_eq!(before, get_all_refs(&src).unwrap());
    }

    #[test]
    fn scoped_removal_preserves_local_heads_and_leaves_no_dangling_symbolic_ref() {
        let base = repos();
        let src = base.path().join("checkout");
        let before = get_all_refs(&src).unwrap();
        let staged = FetchedRefs::local(&src).unwrap();
        let mut after = before.clone();
        staged.retire_tracking(&mut after).unwrap();
        assert_eq!(before, get_all_refs(&src).unwrap());
        assert_eq!(after.len(), 3);
        assert_eq!(after["refs/heads/main"], before["refs/heads/main"]);
        assert!(!after.contains_key("refs/heads/side"));
        git(&src, &["fsck", "--full", "--no-dangling"]);
    }

    #[test]
    fn stale_tracking_state_cannot_remove_refs_advanced_during_import() {
        let base = repos();
        let src = base.path().join("checkout");
        let staged = FetchedRefs::local(&src).unwrap();
        git(&src, &["update-ref", "refs/remotes/origin/new", "HEAD"]);
        let before = get_all_refs(&src).unwrap();
        let mut snapshot = before.clone();
        let result = staged.retire_tracking(&mut snapshot);
        assert_eq!(before, snapshot);
        assert_eq!(before, get_all_refs(&src).unwrap());
        assert!(result.unwrap_err().to_string().contains("changed"));
    }

    #[test]
    fn divergent_tracking_history_cannot_disappear_into_a_local_branch() {
        let base = repos();
        let src = base.path().join("checkout");
        let other = git(
            &src,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.org",
                "commit-tree",
                "HEAD^{tree}",
                "-m",
                "unrelated",
            ],
        );
        git(&src, &["update-ref", "refs/remotes/origin/main", &other]);
        let before = get_all_refs(&src).unwrap();
        assert!(FetchedRefs::local(&src)
            .unwrap_err()
            .to_string()
            .contains("conflict"));
        assert_eq!(before, get_all_refs(&src).unwrap());
    }

    #[test]
    fn remote_tracking_namespace_is_not_silently_dropped() {
        let base = repos();
        let src = base.path().join("checkout");
        let remote = base.path().join("upstream");
        git(
            &remote,
            &["update-ref", "refs/remotes/origin/unrelated", "HEAD"],
        );
        let before = get_all_refs(&src).unwrap();
        assert!(FetchedRefs::from_origin(&src, crate::Interaction::Silent)
            .unwrap_err()
            .to_string()
            .contains("conflict"));
        assert_eq!(before, get_all_refs(&src).unwrap());
    }

    #[test]
    fn shallow_history_cannot_be_exported_as_a_complete_snapshot() {
        let base = repos();
        git(
            base.path(),
            &[
                "clone",
                "--depth=1",
                "--no-local",
                "-q",
                "upstream",
                "shallow",
            ],
        );
        let src = base.path().join("shallow");
        let before = get_all_refs(&src).unwrap();
        assert!(FetchedRefs::local(&src)
            .unwrap_err()
            .to_string()
            .contains("shallow"));
        assert_eq!(before, get_all_refs(&src).unwrap());
    }
}
