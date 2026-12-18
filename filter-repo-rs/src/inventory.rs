//! Check Git's actual export scope independently of the output stream. In
//! particular, a successful exporter can omit tags which name trees or blobs.
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Seek};
use std::path::Path;
use std::process::{Command, Stdio};

use filter_repo_core::plan::{RefSnapshot, RefUpdates, RewritePlan};
use filter_repo_core::ports::{RefStore, TagBinding, TaggedBlob};

use crate::git_reader::GitReader;
use crate::git_refs::GitRefs;
use crate::{gitutil, ref_guard};

#[derive(PartialEq)]
pub(crate) struct Target {
    pub refs: RefSnapshot,
    pub head: Option<String>,
    pub(crate) aliases: RefSnapshot,
}

impl Target {
    pub fn read(repo: &Path) -> io::Result<Self> {
        let mut refs = HashMap::new();
        let mut aliases = HashMap::new();
        gitutil::for_each_ref(repo, |name, oid, _, sym| {
            if refs.insert(name.to_owned(), oid.to_owned()).is_some() {
                return Err(io::Error::other("duplicate target ref"));
            }
            if !sym.is_empty() {
                aliases.insert(name.to_owned(), sym.to_owned());
            }
            Ok(())
        })?;
        let head = GitRefs(repo).symbolic_head()?;
        Ok(Self {
            refs,
            head,
            aliases,
        })
    }

    pub fn validate_aliases(&self, after: &RefSnapshot, migrated: bool) -> io::Result<()> {
        for (alias, dest) in &self.aliases {
            if migrated && alias == "refs/remotes/origin/HEAD" {
                continue;
            }
            if after.get(alias) != self.refs.get(alias) || !after.contains_key(dest) {
                return Err(io::Error::other("unsafe update of a symbolic ref"));
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Inventory {
    /// Original and final ref names, without symbolic aliases.
    expected: HashMap<String, String>,
    /// Selected annotated tag names and their direct (unpeeled) object IDs.
    annotations: HashMap<String, String>,
    /// Actual short name to write into each distinct tag object.
    tag_names: HashMap<String, String>,
    pub blobs: Vec<TaggedBlob>,
}

impl Inventory {
    /// Small jobs benefit little from avoiding a second loose-ref write.
    pub fn many_refs(&self) -> bool {
        self.expected.len() >= 128
    }
    pub fn read(repo: &Path, plan: &RewritePlan, shared: bool) -> io::Result<Self> {
        let selected = ref_guard::selected_refs(repo, &plan.scope.refs)?;
        let mut inventory = Self::default();
        let mut peel = Vec::new();
        let mut names = Vec::new();
        gitutil::for_each_ref(repo, |name, oid, kind, sym| {
            if selected.as_ref().is_some_and(|s| !s.contains(name)) {
                return Ok(());
            }
            // Notes use the *old* object IDs as paths. Applying ordinary
            // path policies can delete notes or leave them on obsolete IDs.
            if name.starts_with("refs/notes/") {
                return Err(io::Error::other(
                    "selected Git notes cannot be safely rewritten. Preserve the original history and use --ref to exclude refs/notes/*, then migrate the notes separately",
                ));
            }
            if !sym.is_empty() {
                if !name.starts_with("refs/remotes/")
                    || !name.ends_with("/HEAD")
                    || !sym.starts_with("refs/remotes/")
                {
                    return Err(io::Error::other("unsupported symbolic ref in export scope"));
                }
                return Ok(());
            }
            let new = plan
                .ref_policy
                .rename_ref(name.as_bytes())
                .map(String::from_utf8)
                .transpose()
                .map_err(io::Error::other)?
                .unwrap_or_else(|| name.to_owned());
            if let Some(short) = name.strip_prefix("refs/tags/").filter(|_| kind == "tag") {
                inventory
                    .annotations
                    .insert(short.to_owned(), oid.to_owned());
            }
            if inventory.expected.insert(name.to_owned(), new).is_some() {
                return Err(io::Error::other("duplicate source ref"));
            }
            if kind != "commit" {
                names.push((name.to_owned(), kind == "tag"));
                peel.push(format!("{oid}^{{}}"));
            }
            Ok(())
        })?;

        let reader = GitReader::detection(repo);
        reader.peel_refs(&peel, |i, oid, kind, size| {
            let (name, annotated) = &names[i];
            match kind {
                b"commit" => Ok(()),
                b"blob" if name.starts_with("refs/tags/") => {
                    inventory.blobs.push(TaggedBlob {
                        name: name.as_bytes().to_vec(),
                        oid: oid.to_vec(),
                        size,
                        annotated: *annotated,
                        shared,
                    });
                    Ok(())
                }
                b"tree" => Err(io::Error::other(
                    "selected ref points directly to a tree, which git fast-export cannot safely rewrite",
                )),
                _ => Err(io::Error::other("unsupported non-commit ref in export scope")),
            }
        })?;
        inventory.index_annotations(&reader)?;
        Ok(inventory)
    }

    /// Read each distinct annotation once, in batches by nesting depth.
    /// A hidden inner object may have no ref, or only a lightweight alias.
    fn index_annotations(&mut self, reader: &GitReader<'_>) -> io::Result<()> {
        let mut seen: HashSet<_> = self.annotations.values().cloned().collect();
        let mut ids: Vec<_> = seen.iter().cloned().collect();
        let destinations: HashSet<_> = self.expected.values().collect();
        while !ids.is_empty() {
            let mut pending = Vec::new();
            reader.tag_headers(&ids, |oid, name, inner| {
                let full = format!("refs/tags/{name}");
                if !ref_guard::valid_name(&full) {
                    return Err(io::Error::other("invalid embedded tag name"));
                }
                // Only rename an annotation when the canonical ref itself is
                // selected. Never reuse an unrelated occupied destination.
                let dest = if self.annotations.get(name).is_some_and(|id| id == oid) {
                    self.expected[&full]
                        .strip_prefix("refs/tags/")
                        .ok_or_else(|| io::Error::other("invalid nested tag destination"))?
                } else {
                    if destinations.contains(&full) {
                        return Err(io::Error::other(
                            "nested tag name conflicts with an unrelated tag",
                        ));
                    }
                    name
                };
                self.tag_names.insert(oid.to_owned(), dest.to_owned());
                if let Some(id) = inner {
                    if seen.insert(id.to_owned()) {
                        pending.push(id.to_owned());
                    }
                }
                Ok(())
            })?;
            ids = pending;
        }
        Ok(())
    }

    pub(crate) fn tag_binding(&self, name: &[u8], oid: &[u8]) -> io::Result<TagBinding<'_>> {
        let short = std::str::from_utf8(name).map_err(io::Error::other)?;
        let id = std::str::from_utf8(oid).map_err(io::Error::other)?;
        let expected = self
            .annotations
            .get(short)
            .ok_or_else(|| io::Error::other("unexpected tag in export"))?;
        let dest = self
            .tag_names
            .get(id)
            .ok_or_else(|| io::Error::other("unexpected tag object in export"))?;
        if id != expected {
            Ok(TagBinding::Nested(dest.as_bytes()))
        } else if self.expected[&format!("refs/tags/{short}")].strip_prefix("refs/tags/")
            == Some(dest)
        {
            Ok(TagBinding::Direct)
        } else {
            Ok(TagBinding::Alias(dest.as_bytes()))
        }
    }

    /// Unchanged target refs must not mask missing importer results.
    pub fn check(&self, imported: &RefSnapshot, updates: &RefUpdates) -> io::Result<()> {
        let removed: HashSet<_> = updates.delete.iter().map(Vec::as_slice).collect();
        let mut destinations = HashSet::with_capacity(self.expected.len());
        for (name, new) in &self.expected {
            if removed.contains(name.as_bytes()) {
                continue;
            }
            if !imported.contains_key(new) && !updates.set.contains_key(new.as_bytes()) {
                return Err(io::Error::other(
                    "fast-import did not produce every selected ref",
                ));
            }
            if !destinations.insert(new.as_str()) {
                return Err(io::Error::other("duplicate ref destination"));
            }
        }
        if imported.keys().any(|k| !destinations.contains(k.as_str()))
            || updates
                .set
                .keys()
                .any(|k| !std::str::from_utf8(k).is_ok_and(|n| destinations.contains(n)))
        {
            return Err(io::Error::other(
                "unexpected ref outside the selected export scope",
            ));
        }
        Ok(())
    }

    pub fn selected_ids<'a>(&'a self, after: &'a RefSnapshot) -> impl Iterator<Item = &'a String> {
        self.expected.values().filter_map(|name| after.get(name))
    }
}

/// This exceptional case is a lightweight tag whose object is absent
/// from the exporter. Reuse the ordinary streaming blob rewrite path.
pub(crate) fn open_blob(repo: &Path, oid: &[u8], size: u64) -> io::Result<Box<dyn BufRead>> {
    let mut data = tempfile::tempfile()?;
    let id = std::str::from_utf8(oid).map_err(io::Error::other)?;
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(["cat-file", "blob", id])
        .stdout(Stdio::from(data.try_clone()?))
        .stderr(Stdio::null())
        .status()?;
    if !status.success() || data.metadata()?.len() != size {
        return Err(io::Error::other("cannot read directly tagged blob"));
    }
    data.rewind()?;
    Ok(Box::new(BufReader::new(data)))
}
