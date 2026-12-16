//! Import into an independent ref namespace. Only verified results may
//! replace the target refs. Object reads can reuse the target's object store.
use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, BufReader, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::git_refs::GitRefs;
use crate::inventory::{Inventory, Target};
use crate::{gitutil, migrate, path_guard};
use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::{RefSnapshot, RefUpdates, RewritePlan};
use filter_repo_core::ports::{RefStore, StripIds};

pub(crate) struct Import<'a> {
    target: &'a Path,
    path: PathBuf,
    objects: PathBuf,
    original: &'a Target,
    inventory: Option<&'a Inventory>,
    next_head: RefCell<Option<String>>,
    tracking: Option<&'a migrate::FetchedRefs>,
    plan: &'a RewritePlan,
}

impl<'a> Import<'a> {
    pub(crate) fn new(
        parent: &Path,
        target: &'a Path,
        format: ObjectFormat,
        original: &'a Target,
        tracking: Option<&'a migrate::FetchedRefs>,
        inventory: Option<&'a Inventory>,
        plan: &'a RewritePlan,
    ) -> io::Result<Self> {
        let path = parent.join("repository");
        fs::create_dir(&path)?;
        let objects =
            migrate::initialize_alternate(&path, &migrate::common_directory(target)?, format)?;
        Ok(Self {
            target,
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
        if &Target::read(self.target)? != self.original {
            return Err(io::Error::other(
                "target refs or HEAD changed during rewrite",
            ));
        }
        Ok(())
    }

    fn verify_objects(
        &self,
        after: &RefSnapshot,
        excluded: &HashSet<Vec<u8>>,
        requested: &dyn StripIds,
    ) -> io::Result<()> {
        // Use the proposed tips, including resets and lightweight tags not
        // present in fast-import. An anonymous file avoids argv and pipe limits.
        let mut roots: HashSet<&[u8]> =
            if let Some(inventory) = self.inventory.filter(|_| self.plan.scope.partial) {
                inventory
                    .selected_ids(after)
                    .map(String::as_bytes)
                    .collect()
            } else {
                after.values().map(String::as_bytes).collect()
            };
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
            .arg(&self.path)
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .args([
                "rev-list",
                "--objects",
                "--no-object-names",
                "--missing=error",
                "--stdin",
            ]);
        // A range can still inherit large objects from its excluded
        // parents. Enforce the limit on originals, not on replacement bytes.
        if self.plan.scope.partial && !self.plan.blob_policy.has_replacements() {
            if let Some(limit) = self
                .plan
                .blob_policy
                .max_size
                .and_then(|n| n.checked_add(1))
            {
                cmd.arg(format!("--filter=blob:limit={limit}"))
                    .arg("--filter-print-omitted");
            }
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

    fn check_published(&self, after: &RefSnapshot, head: Option<&String>) -> io::Result<()> {
        let actual = Target::read(self.target)?;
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
        Ok(())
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
        migrate::update_refs(self.target, &edits(after, &direct)?)?;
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
        let mut files = Vec::new();
        for entry in fs::read_dir(self.path.join("objects"))? {
            let entry = entry?;
            let name = entry.file_name();
            let key = name.as_encoded_bytes();
            if key == b"info" {
                continue;
            }
            if !entry.file_type()?.is_dir()
                || !(key == b"pack" || (key.len() == 2 && key.iter().all(u8::is_ascii_hexdigit)))
            {
                return Err(io::Error::other("unexpected staged object directory"));
            }
            let dst = self.objects.join(name);
            fs::create_dir_all(&dst)?;
            if !dst.symlink_metadata()?.is_dir() {
                return Err(io::Error::other("linked object directory"));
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
            match fs::hard_link(&src, &dst) {
                Ok(()) => {}
                Err(e)
                    if e.kind() == io::ErrorKind::AlreadyExists
                        && dst.symlink_metadata()?.is_file() => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

fn edits(before: &RefSnapshot, after: &RefSnapshot) -> io::Result<Vec<u8>> {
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

impl RefStore for Import<'_> {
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
    ) -> io::Result<()> {
        self.original
            .validate_aliases(after, self.tracking.is_some())?;
        if self.plan.scope.sensitive
            || !excluded.is_empty()
            || !requested.is_empty()
            || (self.plan.scope.partial && self.plan.blob_policy.max_size.is_some())
        {
            self.verify_objects(after, excluded, requested)?;
        }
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
            crate::sanity::recheck_worktree(self.target)?;
        }
        if !batch.is_empty() {
            migrate::update_refs(self.target, &batch)?;
        }
        if let Some(name) = next.as_deref() {
            if let Err(err) = GitRefs(self.target).set_head(name) {
                self.restore_refs(after)?;
                return Err(err);
            }
        }
        if !batch.is_empty() || next.is_some() {
            self.check_published(after, head)?;
        }
        Ok(())
    }
}
