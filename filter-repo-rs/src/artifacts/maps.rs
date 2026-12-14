//! Disk formats for importer marks and published rewrite maps.
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use super::create_file;
use filter_repo_core::plan::{CommitMap, RefMap, TargetMarks};

pub(super) fn read_marks(debug_dir: &Path) -> io::Result<TargetMarks> {
    let mut marks = TargetMarks::new();
    let mut reader = BufReader::new(File::open(debug_dir.join("target-marks"))?);
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 {
        let (mark, oid) = line
            .trim_end()
            .split_once(' ')
            .ok_or_else(|| io::Error::other("invalid target mark record"))?;
        let number = mark
            .strip_prefix(':')
            .and_then(|s| s.parse::<u32>().ok())
            .ok_or_else(|| io::Error::other("invalid target mark number"))?;
        if !matches!(oid.len(), 40 | 64) || !oid.as_bytes().iter().all(u8::is_ascii_hexdigit) {
            return Err(io::Error::other("invalid target object ID"));
        }
        marks.insert(number, oid.as_bytes().into());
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
        let oid = new
            .as_deref()
            .unwrap_or(b"0000000000000000000000000000000000000000");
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
        fs::write(
            &path,
            format!(":1 {}\r\n:2 {}\n", "a".repeat(40), "B".repeat(64)),
        )
        .unwrap();
        let marks = read_marks(tmp.path()).unwrap();
        assert_eq!(&*marks[&1], &[b'a'; 40]);
        assert_eq!(&*marks[&2], &[b'B'; 64]);
        for (line, error) in [
            ("bad", "invalid target mark record"),
            ("x value", "invalid target mark number"),
            (":3 1234", "invalid target object ID"),
            (
                ":4 gggggggggggggggggggggggggggggggggggggggg",
                "invalid target object ID",
            ),
        ] {
            fs::write(&path, line).unwrap();
            assert_eq!(read_marks(tmp.path()).unwrap_err().to_string(), error);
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
