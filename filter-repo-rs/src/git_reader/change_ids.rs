//! Repair metadata in the private import. Two distinct marks can temporarily
//! have the same Git ID, including an ID owned by an excluded ancestor.
//! Resolve edges, messages, tips and alias marks by their original provenance.
use super::metadata_pack::MetadataPack;
use super::{read_header, read_payload, GitReader, ObjectFormat, Query};
use crate::{gitutil, import, import_marks, migrate};
use filter_repo_core::plan::{ImportLinks, TargetMarks};
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;

struct Repair<'a> {
    marks: &'a TargetMarks,
    links: &'a ImportLinks,
    corrected: HashMap<u32, String>,
    pack: MetadataPack,
}

fn inconsistent() -> io::Error {
    io::Error::other("inconsistent mark or parent during metadata restoration")
}

impl GitReader<'_> {
    pub(crate) fn restore_change_ids(
        &self,
        marks_path: &Path,
        format: ObjectFormat,
        originals: &[(Vec<u8>, Option<u32>)],
        links: &ImportLinks,
        mut headers: BTreeMap<usize, Vec<u8>>,
    ) -> io::Result<()> {
        headers.retain(|&i, _| originals[i].1.is_some());
        let Some((&first, _)) = headers.first_key_value() else {
            return Ok(());
        };
        crate::fileutil::validate_file(marks_path)?;
        let marks = import_marks::read_marks(marks_path, format)?;
        let mut repair = Repair {
            marks: &marks,
            links,
            corrected: HashMap::new(),
            pack: MetadataPack::new(format)?,
        };
        let commits = originals
            .iter()
            .enumerate()
            .skip(first)
            .filter_map(|(index, (_, mark))| mark.map(|m| (index, m)));
        repair.translate(self, commits, "commit", &headers)?;
        repair.translate(
            self,
            links
                .tags
                .iter()
                .enumerate()
                .map(|(i, &(mark, _))| (i, mark)),
            "tag",
            &BTreeMap::new(),
        )?;
        repair.pack.install(self.repo)?;

        let before = gitutil::get_all_refs(self.repo)?;
        let mut after = before.clone();
        for (name, oid) in &mut after {
            let mark = *links.tips.get(name.as_bytes()).ok_or_else(inconsistent)?;
            if mark == 0 {
                continue; // A reset to an external raw ID.
            }
            if marks.get(&mark) != Some(oid.as_bytes()) {
                return Err(inconsistent());
            }
            let canonical = links.aliases.get(&mark).unwrap_or(&mark);
            if let Some(new) = repair.corrected.get(canonical) {
                oid.clone_from(new);
            }
        }
        migrate::update_refs(self.repo, &import::edits(&before, &after)?)?;
        if gitutil::get_all_refs(self.repo)? != after {
            return Err(io::Error::other(
                "incomplete metadata ref update in the isolated import",
            ));
        }
        translate_marks(marks_path, &repair.corrected, links)
    }
}

impl Repair<'_> {
    fn translate(
        &mut self,
        repo: &GitReader<'_>,
        entries: impl Iterator<Item = (usize, u32)> + Clone + Send,
        kind: &str,
        headers: &BTreeMap<usize, Vec<u8>>,
    ) -> io::Result<()> {
        let mut entries = entries.peekable();
        if entries.peek().is_none() {
            return Ok(());
        }
        let marks = self.marks;
        let oid = |mark: u32| {
            marks
                .get(&mark)
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
        };
        if entries.clone().any(|(_, mark)| oid(mark).is_none()) {
            return Err(inconsistent());
        }
        let ids = entries
            .clone()
            .map(|(_, mark)| oid(mark).expect("validated mark"));
        repo.query(Query::CommitMetadata, ids, |reader| {
            let mut header = String::new();
            for (index, mark) in entries {
                let object = oid(mark).ok_or_else(inconsistent)?;
                let Some((actual, size)) =
                    read_header(reader, &mut header, object, Query::CommitMetadata)?
                else {
                    return Err(io::Error::other("missing imported object"));
                };
                if actual != kind || size > 512 * 1024 * 1024 {
                    return Err(io::Error::other(
                        "unexpected imported metadata type or size",
                    ));
                }
                let mut bytes = read_payload(reader, size)?;
                if !reader.fill_buf()?.starts_with(b"\n") {
                    return Err(io::Error::other("incomplete metadata response"));
                }
                reader.consume(1);
                let (field, edges): (&[u8], &[u32]) = if kind == "commit" {
                    (
                        b"parent ",
                        self.links.parents_of(index).ok_or_else(inconsistent)?,
                    )
                } else {
                    (b"object ", std::slice::from_ref(&self.links.tags[index].1))
                };
                if self.rewrite_links(&mut bytes, mark, field, edges, headers.get(&index))? {
                    let new = self.pack.store(kind, &bytes)?;
                    if self.corrected.insert(mark, new).is_some() {
                        return Err(inconsistent());
                    }
                }
            }
            if !reader.fill_buf()?.is_empty() {
                return Err(io::Error::other("unexpected metadata response"));
            }
            Ok(())
        })
    }

    // Validate even an unchanged link. A mismatch must stop before any
    // target ref changes. Original IDs without a mark are never remapped.
    fn patch(&self, bytes: &mut [u8], mark: u32, abbreviated: bool) -> io::Result<bool> {
        if mark == 0 {
            return Ok(false);
        }
        let original = self.marks.get(&mark).ok_or_else(inconsistent)?;
        if (!abbreviated && original.len() != bytes.len()) || !original.starts_with(bytes) {
            return Err(inconsistent());
        }
        let canonical = self.links.aliases.get(&mark).unwrap_or(&mark);
        let Some(next) = self.corrected.get(canonical) else {
            return Ok(false);
        };
        bytes.copy_from_slice(
            next.as_bytes()
                .get(..bytes.len())
                .ok_or_else(inconsistent)?,
        );
        Ok(true)
    }

    fn rewrite_links(
        &self,
        data: &mut Vec<u8>,
        mark: u32,
        field: &[u8],
        parents: &[u32],
        change_id: Option<&Vec<u8>>,
    ) -> io::Result<bool> {
        let end = data
            .windows(2)
            .position(|w| w == b"\n\n")
            .ok_or_else(|| io::Error::other("invalid imported object header"))?;
        let mut changed = false;
        if let Some(refs) = self.links.messages.get(&mark) {
            for reference in refs {
                let text = data[end + 2..]
                    .get_mut(reference.offset as usize..)
                    .and_then(|s| s.get_mut(..usize::from(reference.width)))
                    .ok_or_else(inconsistent)?;
                changed |= self.patch(text, reference.target, true)?;
            }
        }
        let mut edges = parents.iter();
        for line in data[..end].split_mut(|&c| c == b'\n') {
            if line.starts_with(field) {
                let edge = edges.next().ok_or_else(inconsistent)?;
                changed |= self.patch(&mut line[field.len()..], *edge, false)?;
            }
        }
        if edges.next().is_some() {
            return Err(inconsistent());
        }
        if let Some(value) = change_id {
            data.splice(end..end, b"\nchange-id ".iter().chain(value).copied());
            changed = true;
        }
        Ok(changed)
    }
}

fn translate_marks(
    path: &Path,
    translated: &HashMap<u32, String>,
    links: &ImportLinks,
) -> io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().ok_or_else(inconsistent)?)?;
    {
        let mut writer = BufWriter::new(tmp.as_file_mut());
        let mut reader = BufReader::new(File::open(path)?);
        let mut line = String::new();
        while reader.read_line(&mut line)? != 0 {
            let (mark, old) = line
                .trim_ascii_end()
                .split_once(' ')
                .ok_or_else(inconsistent)?;
            let id: u32 = mark
                .strip_prefix(':')
                .and_then(|s| s.parse().ok())
                .ok_or_else(inconsistent)?;
            let canonical = links.aliases.get(&id).unwrap_or(&id);
            writeln!(
                writer,
                "{mark} {}",
                translated.get(canonical).map_or(old, String::as_str)
            )?;
            line.clear();
        }
        writer.flush()?;
    }
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}
