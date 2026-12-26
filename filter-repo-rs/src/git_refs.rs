//! Git transport for resolved ref batches and symbolic HEAD operations.
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::gitutil;
use crate::gitutil::stage_error;
use crate::publication::TargetSnapshot;
use filter_repo_core::plan::{RefSnapshot, RefUpdates};
use filter_repo_core::ports::RefStore;

// Full refs are already prefixed with refs/heads/ or refs/tags/. Check the
// remaining git-check-ref-format restrictions without a process per ref.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("@{")
        && !name
            .bytes()
            .any(|b| b <= b' ' || b == 0x7f || b"~^:?*[\\".contains(&b))
        && name
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

/// Build an atomic batch guarded by the old object IDs.
pub(crate) fn edits(before: &RefSnapshot, after: &RefSnapshot) -> io::Result<Vec<u8>> {
    let mut payload = Vec::new();
    for (name, old) in before {
        match after.get(name) {
            Some(new) if new == old => {}
            Some(new) => writeln!(payload, "update {name} {new} {old}")?,
            None => writeln!(payload, "delete {name} {old}")?,
        }
    }
    for (name, new) in after {
        if !before.contains_key(name) {
            writeln!(payload, "create {name} {new}")?;
        }
    }
    Ok(payload)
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
    let (status, cause) = gitutil::write_status(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["update-ref", "--no-deref", "--stdin"])
            .stdin(Stdio::from(input))
            .stdout(Stdio::null()),
    )
    .map_err(|e| io::Error::other(format!("failed to run git update-ref: {e}")))?;
    if !status.success() {
        return Err(cause.annotate(format!(
            "git update-ref failed ({status}). Inspect ref locks and the current refs"
        )));
    }
    Ok(())
}

pub(crate) struct GitRefs<'a>(pub &'a Path);

impl GitRefs<'_> {
    pub(crate) fn read_target(&self) -> io::Result<TargetSnapshot> {
        let mut refs = RefSnapshot::new();
        let mut aliases = RefSnapshot::new();
        gitutil::for_each_ref(self.0, |name, oid, _, sym| {
            if refs.insert(name.to_owned(), oid.to_owned()).is_some() {
                return Err(io::Error::other("duplicate target ref"));
            }
            if !sym.is_empty() {
                aliases.insert(name.to_owned(), sym.to_owned());
            }
            Ok(())
        })?;
        let head = self.symbolic_head()?;
        Ok(TargetSnapshot {
            refs,
            head,
            aliases,
        })
    }
}

impl RefStore for GitRefs<'_> {
    fn snapshot(&self) -> io::Result<RefSnapshot> {
        gitutil::get_all_refs(self.0)
    }

    fn resolve_revision(&self, name: &[u8]) -> io::Result<Vec<u8>> {
        let output = Command::new("git")
            .arg("-C")
            .arg(self.0)
            .args(["rev-parse", "--verify"])
            .arg(String::from_utf8_lossy(name).as_ref())
            .output()
            .map_err(|e| stage_error("git rev-parse", e))?;
        let oid = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() || oid.trim().is_empty() {
            return Err(io::Error::other(
                "git rev-parse could not resolve ref update target",
            ));
        }
        Ok(oid.trim().as_bytes().to_vec())
    }

    fn apply(&self, updates: &RefUpdates) -> io::Result<()> {
        // Keep ref names byte-exact and submit all edits in one transaction.
        let mut payload = Vec::new();
        for (name, oid) in &updates.set {
            payload.extend_from_slice(b"update ");
            payload.extend_from_slice(name);
            payload.push(b' ');
            payload.extend_from_slice(oid);
            payload.push(b'\n');
        }
        for name in &updates.delete {
            payload.extend_from_slice(b"delete ");
            payload.extend_from_slice(name);
            payload.push(b'\n');
        }
        update_refs(self.0, &payload)
    }

    fn symbolic_head(&self) -> io::Result<Option<String>> {
        let head = Command::new("git")
            .arg("-C")
            .arg(self.0)
            .args(["symbolic-ref", "-q", "HEAD"])
            .output()?;
        match head.status.code() {
            Some(0) => {
                let name = std::str::from_utf8(head.stdout.trim_ascii_end())
                    .map_err(|_| io::Error::other("non-UTF-8 HEAD target"))?;
                if !name.starts_with("refs/") || !valid_name(name) {
                    return Err(io::Error::other("invalid symbolic HEAD target"));
                }
                Ok(Some(name.to_owned()))
            }
            Some(1) => Ok(None), // Detached HEAD, not a Git failure.
            _ => Err(io::Error::other(format!(
                "git symbolic-ref failed: {}",
                head.status
            ))),
        }
    }

    fn set_head(&self, name: &str) -> io::Result<()> {
        gitutil::run_required(
            Command::new("git")
                .arg("-C")
                .arg(self.0)
                .args(["symbolic-ref", "HEAD", name]),
            "git symbolic-ref HEAD",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(repo: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn init_repo() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q"]);
        git(repo.path(), &["symbolic-ref", "HEAD", "refs/heads/old"]);
        git(
            repo.path(),
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "commit",
                "--no-gpg-sign",
                "--allow-empty",
                "-qm",
                "seed",
            ],
        );
        repo
    }

    #[test]
    fn ref_batches_guard_changes_and_omit_unchanged_names() {
        let before = RefSnapshot::from([
            ("refs/heads/keep".into(), "same".into()),
            ("refs/heads/update".into(), "old".into()),
            ("refs/heads/drop".into(), "gone".into()),
        ]);
        assert!(edits(&before, &before).unwrap().is_empty());
        let after = RefSnapshot::from([
            ("refs/heads/keep".into(), "same".into()),
            ("refs/heads/update".into(), "new".into()),
            ("refs/heads/add".into(), "created".into()),
        ]);
        let batch = String::from_utf8(edits(&before, &after).unwrap()).unwrap();
        assert!(batch.ends_with('\n'));
        let mut lines: Vec<_> = batch.lines().collect();
        lines.sort_unstable();
        assert_eq!(
            lines,
            [
                "create refs/heads/add created",
                "delete refs/heads/drop gone",
                "update refs/heads/update new old",
            ]
        );
    }

    #[test]
    fn resolve_reset_target_resolves_refspec_with_rev_parse() {
        let repo = init_repo();
        let refs = GitRefs(repo.path());
        let expected = git(repo.path(), &["rev-parse", "HEAD"]);
        assert_eq!(refs.resolve_revision(b"HEAD").unwrap(), expected.as_bytes());
        let err = refs
            .resolve_revision(b"refs/heads/does-not-exist")
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "git rev-parse could not resolve ref update target"
        );
    }

    #[test]
    fn ref_batch_preserves_the_tip_and_head_can_be_retargeted_or_detached() {
        let repo = init_repo();
        let refs = GitRefs(repo.path());
        let old = refs.symbolic_head().unwrap().unwrap();
        let tip = refs.snapshot().unwrap().remove(&old).unwrap();
        let new = "refs/heads/new";
        refs.apply(&RefUpdates {
            set: [(new.as_bytes().to_vec(), tip.as_bytes().to_vec())].into(),
            delete: vec![old.as_bytes().to_vec()],
        })
        .unwrap();
        let snapshot = refs.snapshot().unwrap();
        assert!(!snapshot.contains_key(&old));
        assert_eq!(snapshot[new], tip);
        // Updating refs alone leaves HEAD pointing to the now-unborn old branch.
        assert_eq!(refs.symbolic_head().unwrap(), Some(old));
        refs.set_head(new).unwrap();
        assert_eq!(refs.symbolic_head().unwrap().as_deref(), Some(new));
        git(repo.path(), &["checkout", "--detach", "-q"]);
        assert_eq!(refs.symbolic_head().unwrap(), None);
    }
}
