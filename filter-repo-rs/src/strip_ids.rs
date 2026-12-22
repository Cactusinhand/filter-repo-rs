//! ID lists for --strip-blobs-with-ids. Keep only the lookup table on disk for large lists.
use std::cell::RefCell;
use std::cmp::Ordering;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::ports::StripIds;
use tempfile::NamedTempFile;

const STRIP_SHA_ON_DISK_THRESHOLD: usize = 10_000;

pub(crate) enum StripShaLookup {
    Empty,
    Sha1(SortedIds<{ ObjectFormat::Sha1.hex_len() / 2 }>),
    Sha256(SortedIds<{ ObjectFormat::Sha256.hex_len() / 2 }>),
}

// Each row uses the repository's exact binary width, in memory and on disk.
pub(crate) enum SortedIds<const N: usize> {
    InMemory(Vec<[u8; N]>),
    OnDisk {
        file: RefCell<NamedTempFile>,
        offsets: Box<[usize]>,
    },
}

impl StripShaLookup {
    pub(crate) fn empty() -> Self {
        Self::Empty
    }

    /// Infer the width from the first ID. Open the input only once, even
    /// when the repository will be inspected much later.
    pub(crate) fn from_path(path: &Path) -> io::Result<Self> {
        let mut rows = BufReader::new(File::open(path)?)
            .lines()
            .enumerate()
            .filter(|(_, line)| {
                !line
                    .as_ref()
                    .is_ok_and(|s| s.trim().is_empty() || s.trim_start().starts_with('#'))
            });
        let Some((index, first)) = rows.next() else {
            return Ok(Self::Empty);
        };
        let first = first?;
        let width = first.trim().len();
        let rows = std::iter::once((index, Ok(first))).chain(rows);
        match width {
            40 => Self::load(rows).map(Self::Sha1),
            64 => Self::load(rows).map(Self::Sha256),
            _ => Err(invalid_entry(index, "40 or 64")),
        }
    }

    pub(crate) fn validate_format(&self, format: ObjectFormat) -> io::Result<()> {
        match (self, format) {
            (Self::Empty, _)
            | (Self::Sha1(_), ObjectFormat::Sha1)
            | (Self::Sha256(_), ObjectFormat::Sha256) => Ok(()),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "--strip-blobs-with-ids: source repository requires {} hex digits per ID",
                    format.hex_len()
                ),
            )),
        }
    }

    // Sorting and deduplication still happen in memory before the optional spill.
    fn load<const N: usize>(
        rows: impl Iterator<Item = (usize, io::Result<String>)>,
    ) -> io::Result<SortedIds<N>> {
        let mut entries = Vec::<[u8; N]>::new();
        for (index, line) in rows {
            entries.push(
                parse_sha_bytes(line?.trim().as_bytes())
                    .ok_or_else(|| invalid_entry(index, N * 2))?,
            );
        }
        entries.sort_unstable();
        entries.dedup();
        if entries.len() <= STRIP_SHA_ON_DISK_THRESHOLD {
            entries.shrink_to_fit();
            return Ok(SortedIds::InMemory(entries));
        }

        let mut file = tempfile::Builder::new()
            .prefix("filter-repo-strip-sha-")
            .tempfile()?;
        file.write_all(entries.as_flattened())?;
        file.flush()?;
        // Index ranges by the first two bytes. Most misses require no
        // disk read, and an ordinary bucket fits in a single small read.
        let mut offsets = vec![0usize; 65537];
        for id in &entries {
            offsets[bucket(id) + 1] += 1;
        }
        for i in 1..offsets.len() {
            offsets[i] += offsets[i - 1];
        }
        Ok(SortedIds::OnDisk {
            file: RefCell::new(file),
            offsets: offsets.into_boxed_slice(),
        })
    }
}

fn invalid_entry(index: usize, width: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "invalid SHA entry at line {}, expected {width} hex digits",
            index + 1
        ),
    )
}

impl StripIds for StripShaLookup {
    fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }
    fn contains_hex(&self, sha_hex: &[u8]) -> io::Result<bool> {
        match self {
            Self::Empty => Ok(false),
            Self::Sha1(ids) => ids.contains_hex(sha_hex),
            Self::Sha256(ids) => ids.contains_hex(sha_hex),
        }
    }
}

fn bucket(id: &[u8]) -> usize {
    usize::from(u16::from_be_bytes([id[0], id[1]]))
}

impl<const N: usize> SortedIds<N> {
    fn contains_hex(&self, sha_hex: &[u8]) -> io::Result<bool> {
        let needle = parse_sha_bytes::<N>(sha_hex).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid object ID for strip lookup",
            )
        })?;
        match self {
            Self::InMemory(entries) => Ok(entries.binary_search(&needle).is_ok()),
            Self::OnDisk { file, offsets } => {
                let key = bucket(&needle);
                let mut left = offsets[key];
                let mut right = offsets[key + 1];
                if left == right {
                    return Ok(false);
                }
                let mut file = file.borrow_mut();
                if right - left <= 64 {
                    let mut rows = [[0u8; N]; 64];
                    let block = &mut rows[..right - left];
                    file.seek(SeekFrom::Start((left * N) as u64))?;
                    file.read_exact(block.as_flattened_mut())?;
                    return Ok(block.binary_search(&needle).is_ok());
                }
                let mut buf = [0; N];
                while left < right {
                    let mid = left + (right - left) / 2;
                    file.seek(SeekFrom::Start((mid * N) as u64))?;
                    file.read_exact(&mut buf)?;
                    match buf.cmp(&needle) {
                        Ordering::Less => left = mid + 1,
                        Ordering::Greater => right = mid,
                        Ordering::Equal => return Ok(true),
                    }
                }
                Ok(false)
            }
        }
    }
}

pub(crate) fn parse_sha_bytes<const N: usize>(bytes: &[u8]) -> Option<[u8; N]> {
    if bytes.len() != N * 2 {
        return None;
    }
    let mut out = [0; N];
    for (byte, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        *byte = (hex_val(pair[0])? << 4) | hex_val(pair[1])?;
    }
    Some(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMATS: [ObjectFormat; 2] = [ObjectFormat::Sha1, ObjectFormat::Sha256];

    #[test]
    fn in_memory_lookup_matches_all_digits_and_deduplicates_case_insensitively() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ids");
        for format in FORMATS {
            let id = "ab".repeat(format.hex_len() / 2);
            let different_suffix = format!("{}c", &id[..id.len() - 1]);
            std::fs::write(
                &path,
                format!(" # comment\n\t{id}\r\n{}\n", id.to_uppercase()),
            )
            .unwrap();
            let lookup = StripShaLookup::from_path(&path).unwrap();
            let count = match &lookup {
                StripShaLookup::Sha1(SortedIds::InMemory(ids)) => ids.len(),
                StripShaLookup::Sha256(SortedIds::InMemory(ids)) => ids.len(),
                _ => panic!("expected in-memory lookup"),
            };
            assert_eq!(count, 1);
            assert!(lookup.contains_hex(id.as_bytes()).unwrap());
            assert!(lookup.contains_hex(id.to_uppercase().as_bytes()).unwrap());
            assert!(!lookup.contains_hex(different_suffix.as_bytes()).unwrap());
        }
    }

    #[test]
    fn empty_or_comment_only_list_disables_lookup() {
        assert!(!StripShaLookup::empty().contains_hex(b"").unwrap());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ids");
        for input in ["", "  \n\t # only a comment\r\n"] {
            std::fs::write(&path, input).unwrap();
            let lookup = StripShaLookup::from_path(&path).unwrap();
            assert!(matches!(lookup, StripShaLookup::Empty));
            assert!(!lookup.contains_hex(b"").unwrap());
            for format in FORMATS {
                lookup.validate_format(format).unwrap();
            }
        }
    }

    #[test]
    fn repository_format_controls_the_entire_list_and_lookups() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ids");
        for format in FORMATS {
            let other = FORMATS.into_iter().find(|f| *f != format).unwrap();
            let id = "a".repeat(format.hex_len());
            std::fs::write(&path, &id).unwrap();
            let lookup = StripShaLookup::from_path(&path).unwrap();
            lookup.validate_format(format).unwrap();
            assert!(lookup.validate_format(other).is_err());
            for invalid in [
                String::new(),
                "a".repeat(other.hex_len()),
                "g".repeat(format.hex_len()),
            ] {
                let err = lookup.contains_hex(invalid.as_bytes()).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            }
        }
    }

    #[test]
    fn malformed_and_mixed_lists_report_line_without_echoing_rule_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ids");
        for format in FORMATS {
            let width = format.hex_len();
            let valid = "a".repeat(width);
            let other = FORMATS.into_iter().find(|f| *f != format).unwrap();
            for invalid in [
                "z".repeat(width),
                "c".repeat(width - 1),
                "c".repeat(width + 1),
                "b".repeat(other.hex_len()),
            ] {
                std::fs::write(&path, format!("# comment\n{valid}\n{invalid}\n")).unwrap();
                let err = StripShaLookup::from_path(&path).err().expect("invalid ID");
                assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
                assert!(err.to_string().contains("line 3"));
                assert!(!err.to_string().contains(&invalid));
            }
        }
    }

    #[test]
    fn prefix_ranges_on_disk_are_exact_for_both_id_widths() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("spread");
        for format in FORMATS {
            let tail = format.hex_len() - 4;
            let mut writer = std::io::BufWriter::new(File::create(&list).unwrap());
            for key in 0..=STRIP_SHA_ON_DISK_THRESHOLD {
                writeln!(writer, "{key:04X}{key:0tail$x}").unwrap();
            }
            writeln!(writer, "ffff{:0tail$x}", 9).unwrap();
            writer.flush().unwrap();
            let lookup = StripShaLookup::from_path(&list).unwrap();
            for key in [0, 1, 256, 2317, STRIP_SHA_ON_DISK_THRESHOLD] {
                assert!(lookup
                    .contains_hex(format!("{key:04x}{key:0tail$X}").as_bytes())
                    .unwrap());
                assert!(!lookup
                    .contains_hex(format!("{key:04x}{:0tail$x}", key + 1).as_bytes())
                    .unwrap());
            }
            assert!(lookup
                .contains_hex(format!("ffff{:0tail$x}", 9).as_bytes())
                .unwrap());
        }
    }

    #[test]
    fn large_list_uses_sorted_lookup_and_removes_its_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("ids");
        for format in FORMATS {
            let width = format.hex_len();
            let mut writer = std::io::BufWriter::new(File::create(&list).unwrap());
            for id in (0..=STRIP_SHA_ON_DISK_THRESHOLD).rev() {
                writeln!(writer, "{id:0width$x}").unwrap();
            }
            writeln!(writer, "{:0width$X}", 127).unwrap();
            writer.flush().unwrap();
            let lookup = StripShaLookup::from_path(&list).unwrap();
            let file = match &lookup {
                StripShaLookup::Sha1(SortedIds::OnDisk { file, .. })
                | StripShaLookup::Sha256(SortedIds::OnDisk { file, .. }) => file,
                _ => panic!("expected on-disk lookup"),
            };
            let path = file.borrow().path().to_owned();
            assert_eq!(
                std::fs::metadata(&path).unwrap().len(),
                ((STRIP_SHA_ON_DISK_THRESHOLD + 1) * width / 2) as u64
            );
            for id in [0, 127, STRIP_SHA_ON_DISK_THRESHOLD] {
                assert!(lookup
                    .contains_hex(format!("{id:0width$X}").as_bytes())
                    .unwrap());
            }
            assert!(!lookup.contains_hex(&vec![b'f'; width]).unwrap());
            file.borrow().as_file().set_len(0).unwrap();
            assert_eq!(
                lookup.contains_hex(&vec![b'0'; width]).unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof
            );
            drop(lookup);
            assert!(!path.exists());
        }
    }
}
