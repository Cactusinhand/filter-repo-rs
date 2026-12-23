//! Disk formats for importer marks and published rewrite maps.
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use crate::fileutil::create_file;
use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::{CommitMap, RefMap, TargetMarks};

pub(crate) fn read_marks(path: &Path, format: ObjectFormat) -> io::Result<TargetMarks> {
    let input = File::open(path)?;
    let marks = match format {
        ObjectFormat::Sha1 => TargetMarks::sha1(read_rows(input)?),
        ObjectFormat::Sha256 => TargetMarks::sha256(read_rows(input)?),
    };
    marks.ok_or_else(|| io::Error::other("duplicate target mark number"))
}

fn read_rows<const N: usize>(input: File) -> io::Result<Vec<(u32, [u8; N])>> {
    let mut rows = Vec::new();
    let mut reader = BufReader::new(input);
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 {
        let (mark, oid) = line
            .strip_suffix('\n')
            .ok_or_else(|| io::Error::other("incomplete target mark record"))?
            .trim_end_matches('\r')
            .split_once(' ')
            .ok_or_else(|| io::Error::other("invalid target mark record"))?;
        let number = mark
            .strip_prefix(':')
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&n| n > 0)
            .ok_or_else(|| io::Error::other("invalid target mark number"))?;
        let oid = oid.as_bytes();
        if !oid.iter().all(u8::is_ascii_hexdigit) || oid.iter().all(|&b| b == b'0') {
            return Err(io::Error::other("invalid target object ID"));
        }
        rows.push((
            number,
            oid.try_into()
                .map_err(|_| io::Error::other("invalid target object ID"))?,
        ));
        line.clear();
    }
    Ok(rows)
}

pub(super) fn write_maps(dir: &Path, commits: &CommitMap, refs: &RefMap) -> io::Result<()> {
    if !refs.is_empty() {
        let mut file = BufWriter::new(create_file(dir.join("ref-map"))?);
        for (old, new) in refs {
            write_pair(&mut file, old, new)?;
        }
        file.flush()?;
    }

    // Always replace commit-map, even when no commits survived. Never consult
    // debug dumps, which may belong to a different run.
    let mut file = BufWriter::new(create_file(dir.join("commit-map"))?);
    for (old, new) in commits.iter() {
        const ZERO_ID: [u8; ObjectFormat::Sha256.hex_len()] =
            [b'0'; ObjectFormat::Sha256.hex_len()];
        let oid = new.unwrap_or_else(|| {
            let format = ObjectFormat::from_hex(old).unwrap_or(ObjectFormat::Sha1);
            &ZERO_ID[..format.hex_len()]
        });
        write_pair(&mut file, old, oid)?;
    }
    file.flush()
}

fn write_pair(out: &mut impl Write, old: &[u8], new: &[u8]) -> io::Result<()> {
    out.write_all(old)?;
    out.write_all(b" ")?;
    out.write_all(new)?;
    out.write_all(b"\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn marks_accept_both_oid_widths_but_reject_invalid_records() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("target-marks");
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            let id = "B".repeat(format.hex_len());
            fs::write(&path, format!(":1 {id}\r\n:2 {id}\n")).unwrap();
            let marks = read_marks(&path, format).unwrap();
            assert_eq!(marks.get(&1).unwrap(), id.as_bytes());
            assert_eq!(marks.get(&2).unwrap(), id.as_bytes());
        }
        for (line, error) in [
            ("bad", "invalid target mark record"),
            ("x value", "invalid target mark number"),
            (":3 1234", "invalid target object ID"),
            (
                ":4 gggggggggggggggggggggggggggggggggggggggg",
                "invalid target object ID",
            ),
        ] {
            fs::write(&path, format!("{line}\n")).unwrap();
            assert_eq!(
                read_marks(&path, ObjectFormat::Sha1)
                    .unwrap_err()
                    .to_string(),
                error
            );
        }
    }

    #[test]
    fn sparse_unsorted_marks_keep_original_bytes_and_reject_late_duplicates() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("target-marks");
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            let mut content = String::new();
            let numbers = [1, 3, 4096, u32::MAX, 4, 2, 8000];
            for n in numbers {
                content.push_str(&format!(":{n} {n:0width$X}\n", width = format.hex_len()));
            }
            fs::write(&path, &content).unwrap();
            let marks = read_marks(&path, format).unwrap();
            for n in numbers {
                let expected = format!("{n:0width$X}", width = format.hex_len());
                assert_eq!(marks.get(&n).unwrap(), expected.as_bytes());
            }
            assert!(marks.get(&5).is_none());
            assert!(marks.get(&(u32::MAX - 1)).is_none());
            for n in [3, 2, u32::MAX] {
                let duplicate = format!(":{n} {}\n", "a".repeat(format.hex_len()));
                fs::write(&path, content.clone() + &duplicate).unwrap();
                assert_eq!(
                    read_marks(&path, format).unwrap_err().to_string(),
                    "duplicate target mark number"
                );
            }
        }
    }

    #[test]
    fn current_maps_preserve_bytes_and_ignore_stale_dumps() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("filter-repo");
        let refs = RefMap::from([(b"refs/heads/\xff".to_vec(), b"refs/heads/\xfe".to_vec())]);
        let marks = TargetMarks::sha256(vec![(2, [b'c'; 64])]).unwrap();
        let commits = CommitMap::from_marks(
            vec![(vec![b'a'; 40], None), (vec![b'b'; 40], Some(2))],
            &marks,
        )
        .unwrap();
        write_maps(&dir, &commits, &refs).unwrap();
        assert_eq!(
            fs::read(dir.join("ref-map")).unwrap(),
            b"refs/heads/\xff refs/heads/\xfe\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join("commit-map")).unwrap(),
            format!(
                "{} {}\n{} {}\n",
                "a".repeat(40),
                "0".repeat(40),
                "b".repeat(40),
                "c".repeat(64)
            )
        );

        fs::write(
            dir.join("fast-export.filtered"),
            format!(
                "commit refs/heads/main\nmark :7\noriginal-oid {}\ndata 5\nhello\n\n",
                "c".repeat(40)
            ),
        )
        .unwrap();
        write_maps(&dir, &CommitMap::default(), &RefMap::new()).unwrap();
        assert!(fs::read(dir.join("commit-map")).unwrap().is_empty());
        assert_eq!(
            fs::read(dir.join("ref-map")).unwrap(),
            b"refs/heads/\xff refs/heads/\xfe\n"
        );
    }
}
