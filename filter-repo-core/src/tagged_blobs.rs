//! Lightweight tags can name blobs which are absent from fast-export.
//! Resolve them using the same stream, policies and import marks as files.
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{self, Write};

use crate::blob::{BlobPolicy, BlobRewrite, Suppression};
use crate::plan::RefMap;
use crate::ports::{ArtifactStore, HistorySource, StripIds};
use crate::stream_io::StreamInput;

#[derive(Default)]
pub(crate) struct BlobTags {
    pub dropped: BTreeSet<Vec<u8>>,
    pub by_size: HashSet<Vec<u8>>,
    pub by_id: HashSet<Vec<u8>>,
    targets: HashMap<Vec<u8>, Option<u32>>,
}

impl BlobTags {
    pub fn prepare(
        history: &dyn HistorySource,
        policy: &BlobPolicy,
        ids: &dyn StripIds,
    ) -> io::Result<Self> {
        let mut tags = Self::default();
        for tag in history.tagged_blobs() {
            let oversized = policy.exceeds_limit(tag.size);
            let excluded = ids.contains_hex(&tag.oid)?;
            if oversized {
                tags.by_size.insert(tag.oid.clone());
            }
            if excluded {
                tags.by_id.insert(tag.oid.clone());
            }
            if oversized || excluded {
                tags.dropped.insert(tag.name.clone());
            } else if !tag.annotated {
                tags.targets.insert(tag.oid.clone(), None);
            }
        }
        Ok(tags)
    }

    pub fn record(&mut self, id: &[u8], mark: Option<u32>) {
        if let Some(dest) = self.targets.get_mut(id) {
            *dest = mark;
        }
    }

    pub fn skip_tag(&self, line: &[u8]) -> bool {
        if self.dropped.is_empty() {
            return false;
        }
        line.strip_prefix(b"tag ").is_some_and(|short| {
            let name = short.strip_suffix(b"\n").unwrap_or(short);
            self.dropped
                .contains(&[b"refs/tags/".as_slice(), name].concat())
        })
    }

    /// A mark emitted here follows all exporter marks. No commit/alias
    /// can subsequently reuse it. Never feed a blob mark to a Git reset,
    /// which accepts commits only.
    pub fn finish(&mut self, context: TagOutput<'_>) -> io::Result<()> {
        let TagOutput {
            history,
            artifacts,
            policy,
            output,
            marks,
            modified,
            renames,
            resets,
            refs,
        } = context;
        let mut max_mark = None;
        for tag in history.tagged_blobs() {
            if tag.annotated || self.dropped.contains(&tag.name) {
                continue;
            }
            let mark = self.targets.get_mut(&tag.oid).expect("prepared tag");
            if mark.is_none() && (!tag.shared || policy.has_replacements()) {
                let number = max_mark
                    .unwrap_or_else(|| marks.iter().copied().max().unwrap_or_default())
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("no available import mark for tag"))?;
                let mut reader = history.open_tagged_blob(&tag.oid, tag.size)?;
                let mut input = StreamInput {
                    reader: &mut reader,
                    original: None,
                };
                let headers = [b"blob\n".to_vec(), format!("mark :{number}\n").into_bytes()];
                let changed =
                    match input.transfer_blob(tag.size, None, policy, &headers, output, || {
                        artifacts.temporary_blob()
                    })? {
                        BlobRewrite::Keep { modified, .. } => modified,
                        BlobRewrite::Drop(Suppression::Id | Suppression::Size) => {
                            return Err(io::Error::other("unexpected blob suppression"))
                        }
                    };
                if !reader.fill_buf()?.is_empty() {
                    return Err(io::Error::other("unexpected tagged blob size"));
                }
                output.write_all(b"\n")?;
                max_mark = Some(number);
                marks.insert(number);
                *mark = Some(number);
                if changed {
                    modified.insert(number, Some(tag.oid.clone()));
                }
            }
            let dest = if let Some(new) = refs.rename_ref(&tag.name) {
                renames.insert((tag.name.clone(), new.clone()));
                new
            } else {
                tag.name.clone()
            };
            let target = mark
                .map(|n| format!(":{n}").into_bytes())
                .unwrap_or_else(|| tag.oid.clone());
            resets.push((dest, target));
        }
        Ok(())
    }
}

pub(crate) struct TagOutput<'a> {
    pub history: &'a dyn HistorySource,
    pub artifacts: &'a dyn ArtifactStore,
    pub policy: &'a BlobPolicy,
    pub refs: &'a crate::plan::RefPolicy,
    pub output: &'a mut dyn Write,
    pub marks: &'a mut HashSet<u32>,
    pub modified: &'a mut HashMap<u32, Option<Vec<u8>>>,
    pub renames: &'a mut RefMap,
    pub resets: &'a mut Vec<(Vec<u8>, Vec<u8>)>,
}
