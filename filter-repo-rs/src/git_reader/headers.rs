//! Check the original metadata that fast-export cannot carry. Use the IDs
//! from the completed export, including pruned commits. This avoids a second
//! graph walk and keeps exclusions and selected revision ranges exact.
use std::collections::BTreeMap;
use std::io::{self, BufRead, Read};

use super::{read_header, GitReader, ObjectFormat, Query};
use filter_repo_core::plan::CommitRecords;

#[derive(Default)]
pub(crate) struct Metadata {
    pub merge_tag: bool,
    /// Positions in the ordered export, not Git mark numbers.
    pub change_ids: BTreeMap<usize, Vec<u8>>,
}

impl GitReader<'_> {
    pub(crate) fn check_commit_metadata(&self, originals: &CommitRecords) -> io::Result<Metadata> {
        if originals.is_empty() {
            return Ok(Metadata::default());
        }
        if originals
            .iter()
            .any(|(id, _)| ObjectFormat::from_hex(id).is_none())
        {
            return Err(io::Error::other(
                "invalid original commit ID in fast-export",
            ));
        }
        let ids = originals
            .iter()
            .map(|(id, _)| std::str::from_utf8(id).expect("validated hex ID"));
        self.query(Query::CommitMetadata, ids.clone(), |reader| {
            check_commits(reader, ids)
        })
    }
}

fn check_commits<'a>(
    reader: &mut dyn BufRead,
    ids: impl Iterator<Item = &'a str>,
) -> io::Result<Metadata> {
    let bad = || io::Error::other("invalid commit metadata batch response");
    let mut header = String::new();
    let mut line = Vec::new();
    let mut metadata = Metadata::default();
    for (index, id) in ids.enumerate() {
        let Some(("commit", size)) = read_header(reader, &mut header, id, Query::CommitMetadata)?
        else {
            return Err(bad());
        };
        let mut payload = reader.take(size);
        let (merge_tag, change_id) = check_payload(&mut payload, &mut line, Kind::Commit)?;
        metadata.merge_tag |= merge_tag;
        if let Some(value) = change_id {
            metadata.change_ids.insert(index, value);
        }
        if payload.limit() != 0 || !reader.fill_buf()?.starts_with(b"\n") {
            return Err(bad());
        }
        reader.consume(1);
    }
    if !reader.fill_buf()?.is_empty() {
        return Err(bad());
    }
    Ok(metadata)
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Commit,
    Tag,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Tag => "annotated tag",
        }
    }
}

/// An annotated tag's mandatory object, type, and name were already read
/// by the inventory. Historical tags can omit the tagger. Both commits and
/// tags can legitimately end right after the last header with no message.
pub(super) fn check_payload(
    reader: &mut dyn BufRead,
    line: &mut Vec<u8>,
    kind: Kind,
) -> io::Result<(bool, Option<Vec<u8>>)> {
    let mut continuation = false;
    let mut merge_tag = false;
    let mut change_id = None;
    let mut has_actor = false;
    loop {
        line.clear();
        // Only the field name is needed. A long identity or signature
        // must neither require a huge buffer nor be mistaken for a header.
        read_line_prefix(reader, line)?;
        if line.is_empty() || line == b"\n" {
            break;
        }
        if continuation && line.starts_with(b" ") {
            continue;
        }
        let name = line.split(|&b| b == b' ').next().unwrap_or_default();
        continuation = match (kind, name) {
            (Kind::Tag, b"tagger") | (Kind::Commit, b"committer") if !has_actor => {
                has_actor = true;
                false
            }
            (Kind::Commit, b"tree" | b"parent" | b"author" | b"encoding") => false,
            (Kind::Commit, b"gpgsig" | b"gpgsig-sha256") => true,
            (Kind::Commit, b"change-id") if has_actor && change_id.is_none() => {
                // Only accept a complete single line. read_line_prefix caps
                // retained header bytes and drains longer lines separately.
                let value = line
                    .strip_prefix(b"change-id ")
                    .and_then(|s| s.strip_suffix(b"\n"))
                    .filter(|s| !s.is_empty() && s.iter().all(u8::is_ascii_graphic))
                    .ok_or_else(|| io::Error::other("invalid change-id header: expected 1 to 245 non-space ASCII graphic bytes"))?;
                change_id = Some(value.to_vec());
                false
            }
            (Kind::Commit, b"mergetag") => {
                merge_tag = true;
                true
            }
            _ => {
                return Err(io::Error::other(format!(
                    "selected {} has an unsupported extended header that git fast-export would discard",
                    kind.label()
                )));
            }
        };
    }
    if matches!(kind, Kind::Commit) && !has_actor {
        return Err(io::Error::other("missing commit metadata"));
    }
    // Fast-export can silently truncate a message at the first NUL byte.
    // Inspect the entire length-delimited payload without materializing it.
    loop {
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            return Ok((merge_tag, change_id));
        }
        if bytes.contains(&0) {
            return Err(io::Error::other(format!(
                "selected {} contains a NUL byte that git fast-export would truncate",
                kind.label()
            )));
        }
        let len = bytes.len();
        reader.consume(len);
    }
}

fn read_line_prefix(reader: &mut dyn BufRead, line: &mut Vec<u8>) -> io::Result<()> {
    const PREFIX: usize = 256;
    let bad = || io::Error::other("incomplete or invalid object header");
    reader.take(PREFIX as u64).read_until(b'\n', line)?;
    if line.contains(&0) {
        return Err(bad());
    }
    if line.is_empty() || line.ends_with(b"\n") {
        return Ok(());
    }
    loop {
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            return Err(bad());
        }
        let newline = bytes.iter().position(|&b| b == b'\n');
        let len = newline.map_or(bytes.len(), |i| i + 1);
        if bytes[..len].contains(&0) {
            return Err(bad());
        }
        reader.consume(len);
        if newline.is_some() {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    fn response(id: &str, payload: &str) -> String {
        format!("{id} commit {}\n{payload}\n", payload.len())
    }

    #[test]
    fn commit_batch_checks_the_complete_response_including_ids_and_separators() {
        let id = "a".repeat(40);
        let commit = response(&id, "committer test\n\nbody\n");
        for input in [
            commit.replace(&id, &"b".repeat(40)),
            commit.replace(" commit ", " blob "),
            format!("{id} missing\n"),
            commit.trim_end().to_owned(),
            commit[..commit.len() - 1].to_owned(),
            format!("{commit}{commit}"),
            response(&id, "committer test\n\nbefore\0after"),
            response(&id, "committer test\ngpgsig sig\n x\nx-build private\n\n"),
            response(&id, "committer test\n unexpected continuation\n\n"),
            response(&id, "committer test\nx-build missing-newline"),
            response(&id, "committer test\nmergetag merge\n private\0data\n\n"),
            response(&id, &format!("committer {}\0\n\n", "x".repeat(2048))),
        ] {
            assert!(check_commits(&mut input.as_bytes(), [id.as_str()].into_iter()).is_err());
        }
    }

    #[test]
    fn change_id_validation_accepts_only_a_single_complete_supported_header() {
        let id = "a".repeat(40);
        let make = |value: &str| {
            response(
                &id,
                &format!("committer test\nchange-id {value}\n\nsubject\n"),
            )
        };
        let valid = "x".repeat(245);
        let metadata =
            check_commits(&mut make(&valid).as_bytes(), [id.as_str()].into_iter()).unwrap();
        assert_eq!(metadata.change_ids[&0], valid.as_bytes());
        for value in ["", "x y", "x\nchange-id z", "x\n y", &"x".repeat(246)] {
            assert!(check_commits(&mut make(value).as_bytes(), [id.as_str()].into_iter()).is_err());
        }
    }

    #[test]
    fn header_scan_is_bounded_for_long_fields_and_does_not_parse_message_contents() {
        let id = "a".repeat(64);
        let mut line = Vec::new();
        let payload = format!(
            "committer {}\nencoding UTF-8\ngpgsig-sha256 test\n {}\n\nx-custom test\nmergetag value\n",
            "x".repeat(131072), "y".repeat(131072),
        );
        let mut reader = BufReader::with_capacity(127, payload.as_bytes());
        assert_eq!(
            check_payload(&mut reader, &mut line, Kind::Commit).unwrap(),
            (false, None)
        );
        assert!(line.capacity() < 1024);

        let mut batch = response(&id, "committer test\n");
        batch.push_str(&response(&id, "committer test\nmergetag abc\n value\n\n"));
        batch.push_str(&response(&id, &payload));
        let mut reader = BufReader::with_capacity(17, batch.as_bytes());
        assert!(
            check_commits(&mut reader, [id.as_str(); 3].into_iter())
                .unwrap()
                .merge_tag
        );
    }
}
