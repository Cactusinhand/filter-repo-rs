//! Disk formats for published rewrite maps.
use std::io::{self, BufWriter, Write};
use std::path::Path;

use crate::fileutil::create_file;
use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::{CommitMap, RefMap};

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

    use filter_repo_core::plan::TargetMarks;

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
