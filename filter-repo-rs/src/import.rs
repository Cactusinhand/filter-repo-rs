//! Import into an independent ref namespace. Only verified results may
//! replace the target refs. Object reads can reuse the target's object store.
use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, BufReader, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::git_refs::{edits, update_refs, GitRefs};
use crate::inventory::Inventory;
use crate::publication::{PublicationGuard, TargetSnapshot};
use crate::{gitutil, migrate, path_guard};
use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::{RefSnapshot, RefUpdates, RewritePlan};
use filter_repo_core::ports::{RefStore, StripIds};

fn loose_directory(name: &[u8]) -> bool {
    name.len() == 2 && name.iter().all(u8::is_ascii_hexdigit)
}

fn check_object_directory(dir: &Path) -> io::Result<()> {
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("linked object directory"));
    }
    Ok(())
}

/// Git maintenance can prune an empty loose-object directory between
/// enumeration and publication. Recreate only that single component and
/// recheck the destination. A missing source or pack stays an error.
fn link_object(src: &Path, dst: &Path) -> io::Result<()> {
    let dir = dst
        .parent()
        .ok_or_else(|| io::Error::other("missing object directory"))?;
    let link = || {
        check_object_directory(dir)?;
        match fs::hard_link(src, dst) {
            Ok(()) => Ok(()),
            Err(e)
                if e.kind() == io::ErrorKind::AlreadyExists
                    && dst.symlink_metadata()?.is_file() =>
            {
                Ok(())
            }
            Err(e) => Err(e),
        }
    };
    match link() {
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && dir
                    .file_name()
                    .is_some_and(|n| loose_directory(n.as_encoded_bytes()))
                && src.symlink_metadata()?.is_file() =>
        {
            check_object_directory(
                dir.parent()
                    .ok_or_else(|| io::Error::other("missing object store"))?,
            )?;
            match fs::create_dir(dir) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
            link()
        }
        result => result,
    }
}

pub(crate) struct Import<'a, G> {
    target: &'a Path,
    publication: &'a G,
    path: PathBuf,
    objects: PathBuf,
    original: &'a TargetSnapshot,
    inventory: Option<&'a Inventory>,
    next_head: RefCell<Option<String>>,
    tracking: Option<&'a migrate::FetchedRefs>,
    plan: &'a RewritePlan,
}

impl<'a, G: PublicationGuard> Import<'a, G> {
    pub(crate) fn new(
        parent: &Path,
        publication: &'a G,
        format: ObjectFormat,
        original: &'a TargetSnapshot,
        tracking: Option<&'a migrate::FetchedRefs>,
        inventory: Option<&'a Inventory>,
        plan: &'a RewritePlan,
    ) -> io::Result<Self> {
        let target = publication.target();
        let path = parent.join("repository");
        fs::create_dir(&path)?;
        let objects =
            migrate::initialize_alternate(&path, &gitutil::common_directory(target)?, format)?;
        Ok(Self {
            target,
            publication,
            path,
            objects,
            original,
            inventory,
            next_head: RefCell::new(None),
            tracking,
            plan,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    fn check_target(&self) -> io::Result<()> {
        if &GitRefs(self.target).read_target()? != self.original {
            return Err(io::Error::other(
                "target refs or HEAD changed during rewrite",
            ));
        }
        Ok(())
    }

    fn verify_objects(
        &self,
        repo: &Path,
        after: &RefSnapshot,
        excluded: &HashSet<Vec<u8>>,
        requested: &dyn StripIds,
        inherited: &HashSet<Vec<u8>>,
    ) -> io::Result<()> {
        let limit = self
            .plan
            .blob_policy
            .max_size
            .filter(|_| self.plan.scope.partial);
        if !self.plan.scope.sensitive
            && excluded.is_empty()
            && requested.is_empty()
            && limit.is_none()
        {
            return Ok(());
        }
        // Use the proposed tips, including resets and lightweight tags not
        // present in fast-import. An anonymous file avoids argv and pipe limits.
        let roots: HashSet<&[u8]> =
            if let Some(inventory) = self.inventory.filter(|_| self.plan.scope.partial) {
                inventory
                    .selected_ids(after)
                    .map(String::as_bytes)
                    .collect()
            } else {
                after.values().map(String::as_bytes).collect()
            };
        // Size rules apply to original blobs. In a range the exporter never
        // visits unchanged ancestors. Check those original trees separately
        // if replacements can legitimately expand a new blob past the limit.
        if self.plan.blob_policy.has_replacements() {
            if limit.is_some() && !inherited.is_empty() {
                Self::check_reachable(
                    repo,
                    inherited.iter().map(Vec::as_slice).collect(),
                    excluded,
                    requested,
                    limit,
                )?;
            }
            Self::check_reachable(repo, roots, excluded, requested, None)
        } else {
            Self::check_reachable(repo, roots, excluded, requested, limit)
        }
    }

    fn check_reachable(
        repo: &Path,
        mut roots: HashSet<&[u8]>,
        excluded: &HashSet<Vec<u8>>,
        requested: &dyn StripIds,
        limit: Option<usize>,
    ) -> io::Result<()> {
        if roots.is_empty() {
            return Ok(());
        }
        let mut tips = tempfile::tempfile()?;
        {
            let mut input = io::BufWriter::new(&mut tips);
            for id in &roots {
                input.write_all(id)?;
                input.write_all(b"\n")?;
            }
            input.flush()?;
        }
        tips.rewind()?;
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(repo)
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .args([
                "rev-list",
                "--objects",
                "--no-object-names",
                "--missing=error",
                "--stdin",
            ]);
        if let Some(limit) = limit.and_then(|n| n.checked_add(1)) {
            cmd.arg(format!("--filter=blob:limit={limit}"))
                .arg("--filter-print-omitted");
        }
        let mut child = gitutil::ChildGuard::new(
            cmd.stdin(Stdio::from(tips))
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?,
        );
        let mut reader = BufReader::new(
            child
                .child_mut()
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("missing verification pipe"))?,
        );
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? != 0 {
            if line.starts_with(b"~") {
                return Err(io::Error::other(
                    "an oversized blob is still reachable from the proposed refs",
                ));
            }
            let id = line
                .strip_suffix(b"\n")
                .filter(|id| ObjectFormat::from_hex(id).is_some())
                .ok_or_else(|| io::Error::other("incomplete reachability response"))?;
            if !roots.is_empty() {
                roots.remove(id);
            }
            if excluded.contains(id) || requested.contains_hex(id)? {
                return Err(io::Error::other(
                    "a filtered blob is still reachable from the proposed refs",
                ));
            }
            line.clear();
        }
        if !child.wait()?.success() || !roots.is_empty() {
            return Err(io::Error::other(
                "could not verify rewritten object reachability",
            ));
        }
        Ok(())
    }

    fn check_published(
        &self,
        after: &RefSnapshot,
        head: Option<&String>,
    ) -> io::Result<TargetSnapshot> {
        let actual = GitRefs(self.target).read_target()?;
        let expected_alias = |name: &str| {
            self.original
                .aliases
                .get(name)
                .filter(|_| after.contains_key(name))
        };
        let matches = actual.refs.len() == after.len()
            && after.iter().all(|(name, oid)| {
                let alias = expected_alias(name);
                let expected = alias.and_then(|dest| after.get(dest)).unwrap_or(oid);
                actual.refs.get(name) == Some(expected) && actual.aliases.get(name) == alias
            });
        if !matches || actual.head.as_ref() != head {
            return Err(io::Error::other(
                "published refs or HEAD differ from the verified rewrite",
            ));
        }
        Ok(actual)
    }

    fn restore_refs(&self, after: &RefSnapshot) -> io::Result<()> {
        let mut direct = self.original.refs.clone();
        // Retired remote HEAD aliases must be restored as symbolic refs.
        for name in self
            .original
            .aliases
            .keys()
            .filter(|k| !after.contains_key(*k))
        {
            direct.remove(name);
        }
        update_refs(self.target, &edits(after, &direct)?)?;
        for (name, dest) in self
            .original
            .aliases
            .iter()
            .filter(|(k, _)| !after.contains_key(*k))
        {
            gitutil::run_required(
                Command::new("git")
                    .arg("-C")
                    .arg(self.target)
                    .args(["symbolic-ref", name, dest]),
                "restoring symbolic ref",
            )?;
        }
        Ok(())
    }

    fn promote_objects(&self) -> io::Result<()> {
        // The temporary Git directory is a sibling of the marks file on
        // the target filesystem. Publish pack contents before their indices.
        check_object_directory(&self.objects)?;
        let mut files = Vec::new();
        for entry in fs::read_dir(self.path.join("objects"))? {
            let entry = entry?;
            let name = entry.file_name();
            let key = name.as_encoded_bytes();
            if key == b"info" {
                continue;
            }
            if !entry.file_type()?.is_dir() || !(key == b"pack" || loose_directory(key)) {
                return Err(io::Error::other("unexpected staged object directory"));
            }
            let dst = self.objects.join(&name);
            if key == b"pack" {
                fs::create_dir_all(&dst)?;
                check_object_directory(&dst)?;
            }
            for item in fs::read_dir(entry.path())? {
                let item = item?;
                if !item.file_type()?.is_file() {
                    return Err(io::Error::other("invalid staged object"));
                }
                files.push((item.path(), dst.join(item.file_name())));
            }
        }
        files.sort_by_key(|(path, _)| path.extension().is_some_and(|e| e == "idx"));
        for (src, dst) in files {
            link_object(&src, &dst)?;
        }
        Ok(())
    }
}

impl<G: PublicationGuard> RefStore for Import<'_, G> {
    fn resolve_revision(&self, name: &[u8]) -> io::Result<Vec<u8>> {
        GitRefs(self.target).resolve_revision(name)
    }
    fn snapshot(&self) -> io::Result<RefSnapshot> {
        self.before_updates(&RefUpdates::default())
    }
    fn before_updates(&self, updates: &RefUpdates) -> io::Result<RefSnapshot> {
        let imported = gitutil::get_all_refs(&self.path)?;
        if let Some(inventory) = self.inventory {
            inventory.check(&imported, updates)?;
        }
        let mut merged = self.original.refs.clone();
        if let Some(stage) = self.tracking {
            stage.retire_tracking(&mut merged)?;
        }
        merged.extend(imported);
        Ok(merged)
    }
    fn apply(&self, _updates: &RefUpdates) -> io::Result<()> {
        // The application folds all edits into the snapshot passed to publish.
        Ok(())
    }
    fn symbolic_head(&self) -> io::Result<Option<String>> {
        Ok(self.original.head.clone())
    }
    fn set_head(&self, name: &str) -> io::Result<()> {
        self.next_head.replace(Some(name.to_string()));
        Ok(())
    }
    fn publish(
        &self,
        after: &RefSnapshot,
        excluded: &HashSet<Vec<u8>>,
        requested: &dyn StripIds,
        inherited: &HashSet<Vec<u8>>,
    ) -> io::Result<()> {
        self.original
            .validate_aliases(after, self.tracking.is_some())?;
        self.verify_objects(&self.path, after, excluded, requested, inherited)?;
        let next = self.next_head.borrow();
        let head = next.as_ref().or(self.original.head.as_ref());
        if self.plan.safety_policy.reset {
            if let Some(oid) = head.and_then(|k| after.get(k)) {
                path_guard::protect_checkout(self.target, &self.path, oid)?;
            }
        }
        let batch = edits(&self.original.refs, after)?;
        if !batch.is_empty() {
            self.promote_objects()?;
        }
        self.check_target()?;
        let safety = &self.plan.safety_policy;
        if safety.reset && safety.enforce_sanity && !safety.force {
            self.publication.recheck_worktree()?;
        }
        let marker = self
            .publication
            .begin(self.original, after, head.map(String::as_str))?;
        if !batch.is_empty() {
            if let Err(err) = update_refs(self.target, &batch) {
                if self.check_target().is_ok() {
                    self.publication.abort_unchanged(marker)?;
                }
                return Err(err);
            }
        }
        if let Some(name) = next.as_deref() {
            if let Err(err) = GitRefs(self.target).set_head(name) {
                // A failed command can have side effects. Only roll back if the
                // refs still match this transaction and HEAD never switched.
                self.check_published(after, self.original.head.as_ref())?;
                self.restore_refs(after)?;
                self.check_target()?;
                self.publication.abort_unchanged(marker)?;
                return Err(err);
            }
        }
        if !batch.is_empty() || next.is_some() {
            self.check_published(after, head)?;
        }
        Ok(())
    }

    fn verify_published(&self, after: &RefSnapshot) -> io::Result<()> {
        let next = self.next_head.borrow();
        self.check_published(after, next.as_ref().or(self.original.head.as_ref()))
            .map(drop)
    }

    fn verify_result(
        &self,
        after: &RefSnapshot,
        excluded: &HashSet<Vec<u8>>,
        requested: &dyn StripIds,
        inherited: &HashSet<Vec<u8>>,
    ) -> io::Result<()> {
        // The private import may still own objects pruned from the live
        // repository. Verify the target itself, then catch ref drift during
        // this potentially long traversal before reporting success.
        self.verify_objects(self.target, after, excluded, requested, inherited)?;
        let next = self.next_head.borrow();
        let actual = self.check_published(after, next.as_ref().or(self.original.head.as_ref()))?;
        self.publication.verified(actual)
    }

    fn recover_checkout(&self, after: &RefSnapshot) -> io::Result<()> {
        let next = self.next_head.borrow();
        let published = next.as_ref().or(self.original.head.as_ref());
        self.check_published(after, published)?;
        // update-ref uses the published IDs as the expected old values. Do
        // not unconditionally reset a branch or replace a concurrent commit.
        self.restore_refs(after)?;
        if published != self.original.head.as_ref() {
            let refs = GitRefs(self.target);
            if refs.symbolic_head()?.as_ref() != published {
                return Err(io::Error::other("HEAD changed during checkout recovery"));
            }
            let original = self
                .original
                .head
                .as_deref()
                .ok_or_else(|| io::Error::other("missing original HEAD"))?;
            refs.set_head(original)?;
        }
        self.check_target()?;
        let safety = &self.plan.safety_policy;
        if safety.enforce_sanity
            && !safety.force
            && self
                .original
                .head
                .as_ref()
                .is_some_and(|name| self.original.refs.contains_key(name))
        {
            crate::git_cleanup::restore_missing(self.target, || {
                self.publication.recheck_worktree()
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strip_ids::StripShaLookup;

    #[test]
    fn promotion_recreates_a_loose_object_directory_pruned_after_inventory() {
        let repo = tempfile::tempdir().unwrap();
        let object = repo.path().join("staged");
        fs::write(&object, b"staged object").unwrap();
        let fanout = repo.path().join("ab");
        let dest = fanout.join("1".repeat(38));
        fs::create_dir(&fanout).unwrap();
        // Concurrent Git maintenance unlinks packed objects and removes
        // their empty directories while the private import is still open.
        fs::remove_dir(&fanout).unwrap();
        link_object(&object, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"staged object");
        link_object(&object, &dest).unwrap();
        assert_eq!(fs::read(&object).unwrap(), b"staged object");
    }

    #[cfg(unix)]
    #[test]
    fn promotion_rejects_a_redirected_fanout_directory() {
        let repo = tempfile::tempdir().unwrap();
        let elsewhere = repo.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let object = repo.path().join("staged");
        fs::write(&object, b"staged object").unwrap();
        let target = repo.path().join("ab");
        std::os::unix::fs::symlink(&elsewhere, &target).unwrap();
        assert!(link_object(&object, &target.join("1".repeat(38))).is_err());
        assert_eq!(fs::read_dir(elsewhere).unwrap().count(), 0);
    }

    #[test]
    fn missing_sources_stores_and_packs_are_not_recovered_as_loose_directories() {
        let repo = tempfile::tempdir().unwrap();
        let src = repo.path().join("staged");
        let fanout = repo.path().join("ab");
        assert_eq!(
            link_object(&src, &fanout.join("x")).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(!fanout.exists());
        fs::write(&src, b"object").unwrap();
        for name in ["missing/ab", "pack", "zz"] {
            let dir = repo.path().join(name);
            assert!(link_object(&src, &dir.join("x")).is_err());
            assert!(!dir.exists());
        }
    }

    struct Guard<'a> {
        target: &'a Path,
        dirty: std::cell::Cell<bool>,
        steps: RefCell<Vec<&'static str>>,
    }

    impl PublicationGuard for Guard<'_> {
        type SavedMarker = ();

        fn target(&self) -> &Path {
            self.target
        }

        fn recheck_worktree(&self) -> io::Result<()> {
            self.steps.borrow_mut().push("recheck");
            if self.dirty.get() {
                return Err(io::Error::other("worktree changed"));
            }
            Ok(())
        }

        fn begin(&self, _: &TargetSnapshot, _: &RefSnapshot, _: Option<&str>) -> io::Result<()> {
            self.steps.borrow_mut().push("begin");
            Ok(())
        }

        fn abort_unchanged(&self, _: ()) -> io::Result<()> {
            self.steps.borrow_mut().push("abort");
            Ok(())
        }

        fn verified(&self, _: TargetSnapshot) -> io::Result<()> {
            self.steps.borrow_mut().push("verified");
            Ok(())
        }
    }

    #[test]
    fn worktree_recheck_precedes_the_claim_and_verification_follows_publication() {
        let repo = tempfile::tempdir().unwrap();
        let staging = tempfile::tempdir().unwrap();
        let status = Command::new("git")
            .current_dir(repo.path())
            .args(["init", "--quiet", "--bare"])
            .status()
            .unwrap();
        assert!(status.success());
        let guard = Guard {
            target: repo.path(),
            dirty: std::cell::Cell::new(true),
            steps: RefCell::default(),
        };
        let initial = GitRefs(repo.path()).read_target().unwrap();
        let plan = crate::Options::default().validated_rewrite_plan().unwrap();
        let import = Import::new(
            staging.path(),
            &guard,
            gitutil::object_format(repo.path()).unwrap(),
            &initial,
            None,
            None,
            &plan,
        )
        .unwrap();
        let empty = HashSet::new();
        let ids = StripShaLookup::empty();
        let error = import
            .publish(&initial.refs, &empty, &ids, &empty)
            .unwrap_err();
        assert_eq!(error.to_string(), "worktree changed");
        assert_eq!(guard.steps.take(), ["recheck"]);

        guard.dirty.set(false);
        import.publish(&initial.refs, &empty, &ids, &empty).unwrap();
        assert_eq!(guard.steps.take(), ["recheck", "begin"]);
        import
            .verify_result(&initial.refs, &empty, &ids, &empty)
            .unwrap();
        assert_eq!(guard.steps.take(), ["verified"]);
    }
}
