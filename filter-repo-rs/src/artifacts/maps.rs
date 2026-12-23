//! Disk formats for published rewrite maps.
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Seek, Write};
use std::path::Path;

use crate::fileutil::create_file;
use filter_repo_core::message::ShortHashMapper;
use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::{CommitMap, RefMap};
use filter_repo_core::ports::PreviousMap;

fn previous_map_file(dir: &Path) -> io::Result<Option<File>> {
    match File::open(dir.join("commit-map")) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(crate) fn load_previous_map(dir: &Path) -> io::Result<Option<ShortHashMapper>> {
    match previous_map_file(dir)? {
        Some(file) => ShortHashMapper::from_reader(BufReader::new(file)),
        None => Ok(None),
    }
}

// Validate the complete input before any side effects. A private snapshot
// isolates subsequent lookups from changes to the published map while
// avoiding an in-memory index for histories without message references.
pub(crate) fn snapshot_previous_map(dir: &Path) -> io::Result<PreviousMap> {
    let Some(mut file) = previous_map_file(dir)? else {
        return Ok(PreviousMap::Prepared(None));
    };
    if file.metadata()?.len() < 1024 * 1024 {
        return ShortHashMapper::from_reader(BufReader::new(file)).map(PreviousMap::Prepared);
    }
    let mut snapshot = tempfile::tempfile()?;
    io::copy(&mut file, &mut snapshot)?;
    snapshot.rewind()?;
    Ok(PreviousMap::Deferred(Box::new(BufReader::new(snapshot))))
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

    #[test]
    fn large_previous_map_uses_a_private_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("commit-map");
        let mut file = io::BufWriter::new(File::create(&path).unwrap());
        for i in 1..=13_000 {
            writeln!(file, "{i:040x} {:040x}", i + 1).unwrap();
        }
        file.flush().unwrap();
        drop(file);
        let PreviousMap::Deferred(reader) = snapshot_previous_map(temp.path()).unwrap() else {
            panic!("expected a large map to be deferred");
        };
        std::fs::write(path, b"").unwrap();
        let mapper = ShortHashMapper::from_reader(reader).unwrap().unwrap();
        for n in [1, 6_500, 13_000] {
            assert_eq!(
                mapper.rewrite(format!("{n:040x}").into_bytes()),
                format!("{:040x}", n + 1).as_bytes()
            );
        }
    }
}
