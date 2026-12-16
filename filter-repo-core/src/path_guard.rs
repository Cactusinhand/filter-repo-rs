//! Track ownership of rewritten paths on each commit's first-parent tree.
//!
//! A live tree plus a reversible log avoids copying a full file list
//! for each mark. Changing the contents of an existing file needs no log entry.
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::rc::Rc;

use crate::commit_policy::{parse_from_mark, Commit};
use crate::file_changes::{modify_fields, parse_file_change_line, FileChange};
use crate::pathutil::decode_fast_export_path_bytes;
use crate::ports::HistorySource;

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

#[derive(Default)]
pub(crate) struct PathGuard {
    tree: Tree,
    // Keep only a compact index per mark, even for a sparse mark space.
    marks: Vec<(u32, u32)>,
    external: HashMap<Vec<u8>, usize>,
    parent: usize,
    changes: Vec<Pending>,
    sequential: bool,
}

impl PathGuard {
    pub(crate) fn parent(&mut self, line: &[u8], history: &dyn HistorySource) -> io::Result<()> {
        let Some(oid) = line.strip_prefix(b"from ") else {
            return Ok(());
        };
        self.parent = if let Some(mark) = parse_from_mark(line) {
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
            if let Some(parent) = self.external.get(oid) {
                *parent
            } else {
                self.tree.checkout(0);
                history.parent_paths(oid, &mut |path| {
                    let name = Name::from(path);
                    self.tree.edit(&Edit {
                        key: name.clone(),
                        source: name,
                        add: true,
                    })
                })?;
                self.external.insert(oid.to_vec(), self.tree.current);
                self.tree.current
            }
        };
        Ok(())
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
    ) -> io::Result<()> {
        let (_, _, dest) = modify_fields(change).ok_or_else(invalid)?;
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
        self.record(start, &decode(source), &decode(dest), add)
    }

    pub(crate) fn other(&mut self, start: usize, line: &[u8], output: &[u8]) -> io::Result<()> {
        use FileChange::*;
        let old = parse_file_change_line(line).ok_or_else(invalid)?;
        let new = parse_file_change_line(output).ok_or_else(invalid)?;
        match (old, new) {
            (Delete { path: a }, Delete { path: b }) => self.record(start, &a, &b, false),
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
                self.parent = 0;
                self.changes.clear();
                self.sequential = true;
                Ok(())
            }
            _ => Err(invalid()),
        }
    }

    pub(crate) fn finish(&mut self, commit: &mut Commit) -> io::Result<()> {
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
