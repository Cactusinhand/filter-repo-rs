//! Track ownership of rewritten paths on each commit's first-parent tree.
//!
//! A live tree plus a reversible log avoids copying a full file list
//! for each mark. Changing the contents of an existing file needs no log entry.
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::rc::Rc;

use crate::commit_policy::{parse_from_mark, Commit};
use crate::file_changes::{
    compatible_gitlink, modify_fields, parse_file_change_line, project_path, submodule_error,
    FileChange,
};
use crate::pathutil::{decode_fast_export_path_bytes, enquote_c_style_bytes, PathCompatEvent};
use crate::plan::{BlobPolicy, PathPolicy, RewritePlan};
use crate::ports::{HistorySource, ParentEntry};

fn conflict() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "path conflict: distinct source paths would overwrite the same file or directory",
    )
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid path or parent in rewrite stream",
    )
}

type Name = Rc<[u8]>;
type Files = BTreeMap<Name, Name>;

#[derive(Clone)]
struct Edit {
    key: Name,
    source: Name,
    add: bool,
}

struct Node {
    parent: usize,
    depth: usize,
    edit: Edit,
}

#[derive(Default)]
struct Tree {
    files: Files,
    log: Vec<Node>,
    // Zero denotes the empty tree. Other values index log starting at 1.
    current: usize,
    replay: Vec<usize>,
    // A merge at every step can make Git alternate between distant tips.
    // Keep a few such trees to avoid replaying both histories per commit.
    tips: Vec<(usize, Files)>,
}

impl Tree {
    fn depth(&self, index: usize) -> usize {
        if index == 0 {
            0
        } else {
            self.log[index - 1].depth
        }
    }

    fn checkout(&mut self, mut requested: usize) {
        if self.current == requested {
            return;
        }
        if let Some(pos) = self.tips.iter().position(|(id, _)| *id == requested) {
            let (_, files) = self.tips.remove(pos);
            let old = std::mem::replace(&mut self.files, files);
            self.remember(old);
            self.current = requested;
            return;
        }
        // Find the common ancestor without mutating either tree.
        let mut base = self.current;
        while base != requested {
            if self.depth(base) >= self.depth(requested) {
                base = self.log[base - 1].parent;
            } else {
                self.replay.push(requested);
                requested = self.log[requested - 1].parent;
            }
        }
        let distance = self.depth(self.current) - self.depth(base) + self.replay.len();
        if distance > 64 + self.files.len() / 8 {
            // Only the index is copied. Its path bytes are reference-counted.
            self.remember(self.files.clone());
        }
        while self.current != base {
            let node = &self.log[self.current - 1];
            Self::apply(&mut self.files, &node.edit, !node.edit.add);
            self.current = node.parent;
        }
        while let Some(index) = self.replay.pop() {
            let e = &self.log[index - 1].edit;
            Self::apply(&mut self.files, e, e.add);
            self.current = index;
        }
    }

    fn remember(&mut self, files: Files) {
        // At most seven extra trees and 256K keys, or one larger tree.
        let mut keys = self.tips.iter().map(|(_, t)| t.len()).sum::<usize>() + files.len();
        while self.tips.len() >= 7 || (keys > 256 * 1024 && !self.tips.is_empty()) {
            keys -= self.tips.remove(0).1.len();
        }
        self.tips.push((self.current, files));
    }

    fn apply(files: &mut Files, edit: &Edit, add: bool) {
        if add {
            files.insert(edit.key.clone(), edit.source.clone());
        } else {
            files.remove(edit.key.as_ref());
        }
    }

    fn edit(&mut self, e: &Edit) -> io::Result<()> {
        if let Some(owner) = self.files.get(&e.key) {
            if owner != &e.source {
                return Err(conflict());
            }
            if e.add {
                return Ok(());
            }
        } else {
            // Both D and M on a directory can silently destroy descendants.
            if e.key
                .iter()
                .enumerate()
                .any(|(i, &b)| b == b'/' && self.files.contains_key(&e.key[..i]))
            {
                return Err(conflict());
            }
            let mut prefix = e.key.to_vec();
            prefix.push(b'/');
            if self
                .files
                .range::<[u8], _>((
                    std::ops::Bound::Included(&prefix[..]),
                    std::ops::Bound::Unbounded,
                ))
                .next()
                .is_some_and(|(k, _)| k.starts_with(&prefix))
            {
                return Err(conflict());
            }
            if !e.add {
                return Ok(());
            }
        }
        Self::apply(&mut self.files, e, e.add);
        self.log.push(Node {
            depth: self.depth(self.current) + 1,
            parent: self.current,
            edit: e.clone(),
        });
        self.current = self.log.len();
        Ok(())
    }
}

/// A pending record points into the output header, including inline payloads.
/// Only if path rewriting changed the delete/insert dependencies do we need
/// to rebuild that suffix of the commit.
struct Pending {
    start: usize,
    edit: Edit,
}

/// Only store the subset of an external tree that must be projected into
/// each first selected child. The old tree itself remains unmodified.
#[derive(Default)]
struct Boundary {
    tree: usize,
    modules: Modules,
    edits: Vec<Inherited>,
    // Exported changes supersede these original values independently on
    // each branch which inherits this parent.
    checks: Vec<(Name, Box<[u8]>)>,
}

struct Inherited {
    source: Name,
    moved: Option<Vec<u8>>,
    unsafe_gitlink: bool,
    delete_source: bool,
    event: Option<Box<PathCompatEvent>>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum TextCheck {
    #[default]
    None,
    Moved,
    Retained,
}

impl Boundary {
    fn project(
        &mut self,
        source: Name,
        entry: ParentEntry<'_>,
        policy: &PathPolicy,
        text_check: TextCheck,
        removed: &mut dyn FnMut(&[u8]),
    ) -> io::Result<()> {
        let path = entry.path;
        if entry.mode == b"160000" {
            self.modules.change(path, true, false);
        }
        let (target, event) = if policy.should_keep(&[path]) {
            project_path(path, policy).map_err(io::Error::other)?
        } else {
            (None, None)
        };
        let dest = target.as_deref().map(decode_fast_export_path_bytes);
        let unsafe_gitlink =
            entry.mode == b"160000" && !compatible_gitlink(path, dest.as_deref(), policy);
        let delete_source = dest.as_deref() != Some(path);
        if entry.mode != b"160000"
            && target.is_some()
            && (text_check == TextCheck::Retained
                || (delete_source && text_check == TextCheck::Moved))
        {
            self.checks.push((source.clone(), entry.oid.into()));
        }
        if !unsafe_gitlink && !delete_source {
            return Ok(());
        }
        if target.is_none() && entry.mode != b"160000" {
            removed(entry.oid);
        }
        let moved = target.map(|to| {
            [
                b"M ".as_slice(),
                entry.mode,
                b" ",
                entry.oid,
                b" ",
                &to,
                b"\n",
            ]
            .concat()
        });
        self.edits.push(Inherited {
            source,
            moved,
            unsafe_gitlink,
            delete_source,
            event: event.map(Box::new),
        });
        Ok(())
    }
}

/// Unlike a path selector, a size or ID rule can drop .gitmodules in only
/// some snapshots. Share each unchanged set of links across its descendants.
#[derive(Default, Clone)]
struct Modules {
    links: Option<Rc<HashSet<Name>>>,
    dropped_config: bool,
}

impl Modules {
    fn change(&mut self, path: &[u8], gitlink: bool, dropped_config: bool) {
        if path == b".gitmodules" {
            self.dropped_config = dropped_config;
        }
        if self.links.as_ref().is_some_and(|s| s.contains(path)) == gitlink {
            return;
        }
        let links = Rc::make_mut(self.links.get_or_insert_with(Default::default));
        if gitlink {
            links.insert(Name::from(path));
        } else {
            links.remove(path);
            if links.is_empty() {
                self.links = None;
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct PathGuard {
    tree: Tree,
    // Keep only a compact index per mark, even for a sparse mark space.
    marks: Vec<(u32, u32)>,
    external: HashMap<Vec<u8>, Rc<Boundary>>,
    boundary: Option<Rc<Boundary>>,
    check_modules: bool,
    text_check: TextCheck,
    inherited_blobs: HashSet<Vec<u8>>,
    modules: Modules,
    module_marks: HashMap<u32, Modules>,
    touched: HashSet<Vec<u8>>,
    parent: usize,
    changes: Vec<Pending>,
    sequential: bool,
}

impl PathGuard {
    pub(crate) fn new(plan: &RewritePlan, strip_ids: bool) -> Self {
        let text_check = if !plan.blob_policy.has_replacements() {
            TextCheck::None
        } else if plan.scope.sensitive || plan.blob_policy.keep_last_small_blob {
            TextCheck::Retained
        } else {
            TextCheck::Moved
        };
        Self {
            check_modules: plan.blob_policy.max_size.is_some() || strip_ids,
            text_check,
            ..Self::default()
        }
    }

    /// An excluded parent's unchanged files have no blob records in the
    /// stream. Check each retained object once and never emit its raw bytes.
    pub(crate) fn validate_inherited(
        &self,
        history: &dyn HistorySource,
        policy: &BlobPolicy,
    ) -> io::Result<()> {
        if self.inherited_blobs.is_empty() {
            return Ok(());
        }
        let fallback;
        let literals = if let Some(rules) = policy.streaming_literals() {
            Some(if let Some(index) = policy.literal_prefilter() {
                index
            } else {
                fallback = crate::message::literal_automaton(rules.iter().map(|(from, _)| from))
                    .map_err(io::Error::other)?;
                &fallback
            })
        } else {
            None
        };
        let mut data = Vec::new();
        history.visit_inherited_blobs(&self.inherited_blobs, &mut |size, reader| {
            let matched = if let Some(index) = literals.filter(|_| size > 64 * 1024) {
                index.try_stream_find_iter(reader).map_err(io::Error::other)?
                    .next().transpose()?.is_some()
            } else {
                if size > crate::limits::MAX_DATA_BLOCK_SIZE as u64 {
                    return Err(io::Error::other("inherited blob exceeds the 500 MiB regex/glob buffer limit"));
                }
                data.clear();
                data.try_reserve_exact(size as usize).map_err(io::Error::other)?;
                data.resize(size as usize, 0);
                reader.read_exact(&mut data)?;
                policy.has_match(&data)
            };
            if matched {
                return Err(io::Error::other(
                    "--replace-text matches an inherited file. Include the parent history in the rewrite",
                ));
            }
            Ok(())
        })
    }

    pub(crate) fn parent(
        &mut self,
        line: &[u8],
        history: &dyn HistorySource,
        policy: &PathPolicy,
        removed: &mut dyn FnMut(&[u8]),
    ) -> io::Result<()> {
        let Some(oid) = line.strip_prefix(b"from ") else {
            return Ok(());
        };
        self.parent = if let Some(mark) = parse_from_mark(line) {
            if !self.module_marks.is_empty() {
                self.modules = self.module_marks.get(&mark).cloned().unwrap_or_default();
            }
            if let Some(&(_, id)) = self.marks.last().filter(|&&(last, _)| last == mark) {
                id as usize
            } else {
                let i = self
                    .marks
                    .binary_search_by_key(&mark, |&(m, _)| m)
                    .map_err(|_| invalid())?;
                self.marks[i].1 as usize
            }
        } else {
            // Excluded parents keep their actual, unfiltered file paths.
            let oid = oid.trim_ascii_end();
            if !self.external.contains_key(oid) {
                self.tree.checkout(0);
                let mut boundary = Boundary::default();
                let mut insert = |path: &[u8]| {
                    let name = Name::from(path);
                    self.tree.edit(&Edit {
                        key: name.clone(),
                        source: name.clone(),
                        add: true,
                    })?;
                    Ok::<_, io::Error>(name)
                };
                if policy.can_passthrough()
                    && !cfg!(windows)
                    && !self.check_modules
                    && self.text_check != TextCheck::Retained
                {
                    history.parent_paths(oid, &mut |path| insert(path).map(drop))?;
                } else {
                    history.parent_entries(oid, &mut |entry| {
                        boundary.project(
                            insert(entry.path)?,
                            entry,
                            policy,
                            self.text_check,
                            removed,
                        )
                    })?;
                }
                boundary.tree = self.tree.current;
                self.external.insert(oid.to_vec(), Rc::new(boundary));
            }
            let parent = &self.external[oid];
            if self.check_modules {
                self.modules = parent.modules.clone();
            }
            self.boundary = Some(parent.clone());
            parent.tree
        };
        Ok(())
    }

    /// Reuse the exported change when a path is modified or deleted in the
    /// first selected commit. Never restore a stale object over a new version.
    pub(crate) fn observe_source(&mut self, line: &[u8]) -> io::Result<()> {
        if self
            .boundary
            .as_ref()
            .is_some_and(|b| !b.edits.is_empty() || !b.checks.is_empty())
        {
            match parse_file_change_line(line).ok_or_else(invalid)? {
                FileChange::Modify { path, .. } | FileChange::Delete { path } => {
                    self.touched.insert(path.into_owned());
                }
                FileChange::DeleteAll => self.boundary = None,
                // Real range exports use only M/D. Replaying R/C would
                // require an unambiguous pre-change source in the new tree.
                FileChange::Copy { .. } | FileChange::Rename { .. } => return Err(conflict()),
            }
        }
        Ok(())
    }

    /// A skipped M is an unchanged entry. At a range boundary the original
    /// path still needs projection and inherited-content checks.
    pub(crate) fn retain_previous(&mut self, source: &[u8], change: &[u8]) -> io::Result<()> {
        if self.boundary.is_some() {
            let path = crate::file_changes::final_path(source).ok_or_else(invalid)?;
            self.touched.remove(path.as_ref());
        }
        let (_, _, dest) = modify_fields(change).ok_or_else(invalid)?;
        if crate::file_changes::final_path(dest)
            .ok_or_else(invalid)?
            .as_ref()
            == b".gitmodules"
        {
            // Never silently keep stale configuration for active submodules.
            self.modules.dropped_config = true;
        }
        Ok(())
    }

    pub(crate) fn project_boundary(
        &mut self,
        commit: &mut Commit,
        mut record_event: impl FnMut(&PathCompatEvent),
    ) -> io::Result<usize> {
        let mut affected = 0;
        if let Some(parent) = self.boundary.take() {
            for (path, oid) in &parent.checks {
                if !self.touched.contains(path.as_ref())
                    && !self.inherited_blobs.contains(oid.as_ref())
                {
                    self.inherited_blobs.insert(oid.to_vec());
                }
            }
            for inherited in &parent.edits {
                let path = inherited.source.as_ref();
                let touched = self.touched.contains(path);
                if !touched {
                    if let Some(event) = inherited.event.as_deref() {
                        record_event(event);
                    }
                }
                // A touched gitlink may have become an ordinary file, or
                // disappeared at this boundary. Its current mode takes priority.
                if inherited.unsafe_gitlink && !touched {
                    return Err(submodule_error());
                }
                if !inherited.delete_source {
                    continue;
                }
                if !touched {
                    affected += 1;
                }
                if self.check_modules {
                    self.modules.change(path, false, false);
                }
                self.record(commit.header.len(), path, path, false)?;
                commit.push_change(b"D ");
                commit
                    .header
                    .extend_from_slice(&enquote_c_style_bytes(path));
                commit.header.push(b'\n');
                if !touched {
                    if let Some(change) = &inherited.moved {
                        let (_, _, target) = modify_fields(change).ok_or_else(invalid)?;
                        self.record(
                            commit.header.len(),
                            path,
                            &decode_fast_export_path_bytes(target),
                            true,
                        )?;
                        commit.push_change(change);
                    }
                }
            }
        }
        self.touched.clear();
        Ok(affected)
    }

    fn record(&mut self, start: usize, source: &[u8], target: &[u8], add: bool) -> io::Result<()> {
        // Most commits in long histories change the contents of a known
        // file. Keep the existing names, without allocating or cloning bytes.
        if let Some((key, owner)) = self.tree.files.get_key_value(target) {
            if source == owner.as_ref() {
                self.changes.push(Pending {
                    start,
                    edit: Edit {
                        key: key.clone(),
                        source: owner.clone(),
                        add,
                    },
                });
                return Ok(());
            }
        }
        if target
            .split(|&b| b == b'/')
            .any(|p| p.is_empty() || p == b"." || p == b".." || p.eq_ignore_ascii_case(b".git"))
        {
            return Err(invalid());
        }
        let key = Name::from(target);
        let source = if target == source {
            key.clone()
        } else {
            Name::from(source)
        };
        self.changes.push(Pending {
            start,
            edit: Edit { key, source, add },
        });
        Ok(())
    }

    pub(crate) fn modify(
        &mut self,
        start: usize,
        source: &[u8],
        change: &[u8],
        add: bool,
    ) -> io::Result<bool> {
        let (mode, _, dest) = modify_fields(change).ok_or_else(invalid)?;
        fn decode(p: &[u8]) -> Cow<'_, [u8]> {
            let p = p
                .strip_suffix(b"\r\n")
                .or_else(|| p.strip_suffix(b"\n"))
                .unwrap_or(p);
            if p.starts_with(b"\"") {
                Cow::Owned(decode_fast_export_path_bytes(p))
            } else {
                Cow::Borrowed(p)
            }
        }
        let (source, dest) = (decode(source), decode(dest));
        if !add && self.boundary.is_some() && source != dest {
            // The excluded parent has the original path only. Its projected
            // delete will be emitted at the boundary, not at an unrelated
            // destination where this source never existed.
            return Ok(false);
        }
        if self.check_modules {
            self.modules.change(&dest, mode == b"160000", !add);
        }
        self.record(start, &source, &dest, add)?;
        Ok(true)
    }

    pub(crate) fn other(&mut self, start: usize, line: &[u8], output: &[u8]) -> io::Result<bool> {
        use FileChange::*;
        let old = parse_file_change_line(line).ok_or_else(invalid)?;
        let new = parse_file_change_line(output).ok_or_else(invalid)?;
        match (old, new) {
            (Delete { path: a }, Delete { path: b }) if self.boundary.is_some() && a != b => {
                return Ok(false)
            }
            (Delete { path: a }, Delete { path: b }) => {
                if self.check_modules {
                    self.modules.change(&b, false, false);
                }
                self.record(start, &a, &b, false)
            }
            (Copy { dst: a, .. }, Copy { dst: b, .. }) => {
                self.sequential = true;
                self.record(start, &a, &b, true)
            }
            (Rename { src: a, dst: b }, Rename { src: c, dst: d }) => {
                self.sequential = true;
                self.record(start, &a, &c, false)?;
                self.record(start, &b, &d, true)
            }
            (DeleteAll, DeleteAll) => {
                self.modules = Modules::default();
                self.parent = 0;
                self.changes.clear();
                self.sequential = true;
                Ok(())
            }
            _ => Err(invalid()),
        }?;
        Ok(true)
    }

    pub(crate) fn finish(&mut self, commit: &mut Commit) -> io::Result<()> {
        if self.modules.dropped_config && self.modules.links.is_some() {
            return Err(submodule_error());
        }
        if self.modules.dropped_config || self.modules.links.is_some() {
            if let Some(mark) = commit.mark {
                self.module_marks
                    .insert(mark, std::mem::take(&mut self.modules));
            } else {
                self.modules = Modules::default();
            }
        }
        self.tree.checkout(self.parent);
        let initial = self.tree.current;
        if let Err(err) = self
            .changes
            .iter()
            .try_for_each(|change| self.tree.edit(&change.edit))
        {
            if self.sequential {
                return Err(err);
            }
            // fast-export orders D/M by *input* path. A replacement can
            // target an occupied name before its former owner is removed.
            self.tree.checkout(initial);
            let start = self.changes[0].start;
            let mut buffer = Vec::with_capacity(commit.header.len() - start);
            for add in [false, true] {
                for (i, pending) in self.changes.iter().enumerate() {
                    if pending.edit.add == add {
                        self.tree.edit(&pending.edit)?;
                        let end = self
                            .changes
                            .get(i + 1)
                            .map_or(commit.header.len(), |p| p.start);
                        buffer.extend_from_slice(&commit.header[pending.start..end]);
                    }
                }
            }
            commit.header.truncate(start);
            commit.header.extend_from_slice(&buffer);
        }
        if let Some(mark) = commit.mark {
            let pair = (
                mark,
                u32::try_from(self.tree.current)
                    .map_err(|_| io::Error::other("too many path ownership changes"))?,
            );
            if self.marks.last().is_none_or(|&(last, _)| last < mark) {
                self.marks.push(pair);
            } else {
                let pos = self
                    .marks
                    .binary_search_by_key(&mark, |&(m, _)| m)
                    .err()
                    .ok_or_else(invalid)?;
                self.marks.insert(pos, pair);
            }
        }
        self.parent = 0;
        self.changes.clear();
        self.sequential = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternating_first_parents_keep_both_tips_available() {
        let mut tree = Tree::default();
        let mut tips = [0, 0];
        for n in 0..2_000 {
            let tip = &mut tips[n % 2];
            tree.checkout(*tip);
            let path = Name::from(format!("file-{n}").into_bytes());
            tree.edit(&Edit {
                key: path.clone(),
                source: path,
                add: true,
            })
            .unwrap();
            *tip = tree.current;
        }
        for (branch, tip) in tips.into_iter().enumerate() {
            assert!(tree.tips.iter().any(|(id, _)| *id == tip));
            tree.checkout(tip);
            assert_eq!(tree.files.len(), 1_000);
            assert!(tree.files.contains_key(format!("file-{branch}").as_bytes()));
        }
    }

    #[test]
    fn content_updates_reuse_ownership_even_with_sparse_marks() {
        let mut guard = PathGuard::default();
        for mark in (1..=10_000).chain([u32::MAX]) {
            let mut commit = Commit::new(b"commit refs/heads/main\n".to_vec());
            commit.mark = Some(mark);
            guard.parent = guard.tree.current;
            guard.record(0, b"old", b"new", true).unwrap();
            guard.finish(&mut commit).unwrap();
        }
        assert_eq!(guard.marks.len(), 10_001);
        assert!(guard.marks.iter().all(|&(_, id)| id == 1));
        assert_eq!(guard.tree.log.len(), 1);
        assert!(guard.tree.tips.is_empty());
    }

    #[test]
    fn replacement_reorders_the_entire_inline_record_after_the_delete() {
        let mut guard = PathGuard::default();
        let mut commit = Commit::new(b"commit refs/heads/main\n".to_vec());
        guard.record(0, b"z", b"dst", true).unwrap();
        guard.finish(&mut commit).unwrap();
        guard.parent = guard.tree.current;
        let inline = b"M 100644 inline dst\ndata 3\na\0b\n";
        guard
            .record(commit.header.len(), b"a", b"dst", true)
            .unwrap();
        commit.push_change(inline);
        guard
            .record(commit.header.len(), b"z", b"dst", false)
            .unwrap();
        commit.push_change(b"D dst\n");
        guard.finish(&mut commit).unwrap();
        assert_eq!(
            commit.header,
            [b"commit refs/heads/main\nD dst\n".as_slice(), inline].concat()
        );
        assert_eq!(guard.tree.files[b"dst".as_slice()].as_ref(), b"a");
    }
}
