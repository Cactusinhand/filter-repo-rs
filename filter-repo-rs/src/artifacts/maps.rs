//! Disk formats for importer marks and published rewrite maps.
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use super::create_file;
use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::{CommitMap, RefMap, TargetMarks};

pub(super) fn read_marks(path: &Path, format: ObjectFormat) -> io::Result<TargetMarks> {
    let mut marks = TargetMarks::new();
    let mut reader = BufReader::new(File::open(path)?);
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
        if ObjectFormat::from_hex(oid.as_bytes()) != Some(format) || oid.bytes().all(|b| b == b'0')
        {
            return Err(io::Error::other("invalid target object ID"));
        }
        if marks.insert(number, oid.as_bytes().into()).is_some() {
            return Err(io::Error::other("duplicate target mark number"));
        }
        line.clear();
    }
    Ok(marks)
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
    for (old, new) in commits {
        const ZERO_ID: [u8; ObjectFormat::Sha256.hex_len()] =
            [b'0'; ObjectFormat::Sha256.hex_len()];
        let oid = new.as_deref().unwrap_or_else(|| {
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
            assert_eq!(&*marks[&1], id.as_bytes());
            assert_eq!(&*marks[&2], id.as_bytes());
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
    fn current_maps_preserve_bytes_and_ignore_stale_dumps() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("filter-repo");
        let refs = RefMap::from([(b"refs/heads/\xff".to_vec(), b"refs/heads/\xfe".to_vec())]);
        let commits = vec![
            (vec![b'a'; 40], None),
            (vec![b'b'; 40], Some(vec![b'c'; 64].into())),
        ];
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
        write_maps(&dir, &vec![], &RefMap::new()).unwrap();
        assert!(fs::read(dir.join("commit-map")).unwrap().is_empty());
        assert_eq!(
            fs::read(dir.join("ref-map")).unwrap(),
            b"refs/heads/\xff refs/heads/\xfe\n"
        );
    }
}
