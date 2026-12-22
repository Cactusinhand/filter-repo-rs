//! Query original object names and sizes without reading their contents.
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};

use crate::gitutil::ChildGuard;
use crate::strip_ids::parse_sha_bytes;
use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::ports::{BlobSizes, EventSink, RewriteEvent};

// Cache only explicit observations. A missing ID is never proof that a
// blob is small. Keep the packed index and the on-demand cache bounded.
const MAX_INDEX_BYTES: usize = 30 * 1024 * 1024;
const MAX_CACHED_QUERIES: usize = 8_192;
// 64 hex digits, type, decimal size, separators and CRLF fit comfortably.
const MAX_SIZE_RECORD: u64 = 128;

type Row<const N: usize> = ([u8; N], bool);

enum SizeIndex {
    Sha1(Vec<Row<20>>),
    Sha256(Vec<Row<32>>),
}

impl SizeIndex {
    fn get(&self, hex: &[u8]) -> Option<bool> {
        fn lookup<const N: usize>(rows: &[Row<N>], hex: &[u8]) -> Option<bool> {
            let id = parse_sha_bytes::<N>(hex)?;
            let index = rows.binary_search_by_key(&id, |row| row.0).ok()?;
            Some(rows[index].1)
        }
        match self {
            Self::Sha1(rows) => lookup(rows, hex),
            Self::Sha256(rows) => lookup(rows, hex),
        }
    }
}

fn read_record(reader: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<bool> {
    line.clear();
    Ok(reader.take(MAX_SIZE_RECORD).read_until(b'\n', line)? != 0)
}

/// The first line establishes the repository's object width. Sort binary
/// keys once, allowing Git to emit records in pack order.
fn build_index<const N: usize>(
    mut reader: impl BufRead,
    mut line: Vec<u8>,
    max: usize,
    budget: usize,
) -> io::Result<Vec<Row<N>>> {
    let capacity = budget / std::mem::size_of::<Row<N>>();
    let mut rows = Vec::<Row<N>>::new();
    let conflicting = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "conflicting git cat-file size records",
        )
    };
    loop {
        let (oid, kind, size) = parse_object(&line)?;
        if kind == b"blob" {
            let id = parse_sha_bytes::<N>(oid).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "mixed Git object formats")
            })?;
            let over = size > max as u64;
            if rows.len() < capacity {
                if rows.len() == rows.capacity() {
                    // Avoid crossing the byte budget on the final doubling.
                    let additional = rows.len().max(16).min(capacity - rows.len());
                    rows.try_reserve_exact(additional)
                        .map_err(io::Error::other)?;
                }
                rows.push((id, over));
                if rows.len() == capacity {
                    rows.sort_unstable();
                }
            } else if let Ok(i) = rows.binary_search_by_key(&id, |row| row.0) {
                if rows[i].1 != over {
                    return Err(conflicting());
                }
            }
        }
        if !read_record(&mut reader, &mut line)? {
            break;
        }
    }
    if rows.len() < capacity {
        rows.sort_unstable();
    }
    if rows
        .windows(2)
        .any(|w| w[0].0 == w[1].0 && w[0].1 != w[1].1)
    {
        return Err(conflicting());
    }
    Ok(rows)
}

pub(crate) struct BlobSizeTracker<'a> {
    events: Option<EventSink<'a>>,
    source: PathBuf,
    max_blob_size: Option<usize>,
    inventory: Option<SizeIndex>,
    prefetch_failed: bool,
    oversize: HashMap<Box<[u8]>, bool>,
    batch: Option<BatchCat>,
}

impl<'a> BlobSizeTracker<'a> {
    pub(crate) fn new(
        source: &Path,
        max_blob_size: Option<usize>,
        quiet: bool,
        events: EventSink<'a>,
    ) -> Self {
        let mut tracker = Self {
            events: (!quiet).then_some(events),
            source: source.to_path_buf(),
            max_blob_size,
            inventory: None,
            prefetch_failed: false,
            oversize: HashMap::new(),
            batch: None,
        };
        if let Some(max) = max_blob_size {
            if let Err(e) = tracker.prefetch_oversize(max) {
                tracker.inventory = None;
                tracker.prefetch_failed = true;
                if !quiet {
                    events(RewriteEvent::BlobSizeFallback(e.to_string()));
                }
            }
        }
        tracker
    }

    fn query_size_via_batch(&mut self, sha: &[u8]) -> io::Result<u64> {
        let line = BatchCat::query(&mut self.batch, &self.source, sha)?;
        let (oid, kind, size) = parse_object(&line).inspect_err(|error| {
            if let Some(events) = self
                .events
                .filter(|_| error.kind() == io::ErrorKind::InvalidData)
            {
                events(RewriteEvent::InvalidBlobSize(sha.to_vec()));
            }
        })?;
        if !oid.eq_ignore_ascii_case(sha) || kind != b"blob" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "git cat-file response does not match the requested blob",
            ));
        }
        Ok(size)
    }

    fn prefetch_oversize(&mut self, max: usize) -> io::Result<()> {
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(&self.source)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .arg("cat-file")
            .arg("--batch-all-objects")
            .arg("--unordered")
            .arg("--batch-check=%(objectname) %(objecttype) %(objectsize)")
            .stdout(Stdio::piped())
            // Git diagnostics can contain remote URLs or object contents.
            .stderr(Stdio::null());
        let mut child = ChildGuard::new(
            cmd.spawn()
                .map_err(|e| io::Error::other(format!("failed to run git cat-file batch: {e}")))?,
        );
        let stdout = child
            .child_mut()
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing stdout from git cat-file batch"))?;
        self.read_oversize(BufReader::new(stdout), max)?;
        let status = child.wait()?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "git cat-file batch failed: {status}"
            )));
        }
        Ok(())
    }

    fn read_oversize(&mut self, mut reader: impl BufRead, max: usize) -> io::Result<()> {
        let mut line = Vec::with_capacity(MAX_SIZE_RECORD as usize);
        if !read_record(&mut reader, &mut line)? {
            return Ok(());
        }
        let (oid, _, _) = parse_object(&line)?;
        self.inventory = Some(if oid.len() == ObjectFormat::Sha1.hex_len() {
            SizeIndex::Sha1(build_index(reader, line, max, MAX_INDEX_BYTES)?)
        } else {
            SizeIndex::Sha256(build_index(reader, line, max, MAX_INDEX_BYTES)?)
        });
        Ok(())
    }
}

impl BlobSizes for BlobSizeTracker<'_> {
    fn used_fallback(&self) -> bool {
        // A successful batch on an empty repository also has no index.
        self.prefetch_failed
    }

    fn is_oversize(&mut self, sha: &[u8]) -> io::Result<bool> {
        let max = match self.max_blob_size {
            Some(m) => m,
            None => return Ok(false),
        };
        if let Some(oversize) = self.inventory.as_ref().and_then(|index| index.get(sha)) {
            return Ok(oversize);
        }
        if let Some(&oversize) = self.oversize.get(sha) {
            return Ok(oversize);
        }
        let size = self.query_size_via_batch(sha).map_err(size_error)?;
        let oversize = size > max as u64;
        if self.oversize.len() < MAX_CACHED_QUERIES {
            self.oversize.insert(sha.into(), oversize);
        }
        Ok(oversize)
    }

    fn finish(&mut self) -> io::Result<()> {
        if let Some(batch) = self.batch.take() {
            batch.finish().map_err(size_error)?;
        }
        Ok(())
    }
}

fn size_error(e: io::Error) -> io::Error {
    io::Error::new(
        e.kind(),
        format!("failed to query blob size with git cat-file: {e}"),
    )
}

/// Git's machine-readable format is `<oid> <type> <decimal size>\n`.
/// Never echo malformed output, which may contain repository content.
pub(crate) fn parse_object(line: &[u8]) -> io::Result<(&[u8], &[u8], u64)> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid git cat-file size record",
        )
    };
    let line = line.strip_suffix(b"\n").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "incomplete git cat-file size record",
        )
    })?;
    let mut fields = line
        .strip_suffix(b"\r")
        .unwrap_or(line)
        .split(|b| *b == b' ');
    let oid = fields.next().ok_or_else(invalid)?;
    if ObjectFormat::from_hex(oid).is_none() {
        return Err(invalid());
    }
    let kind = fields.next().ok_or_else(invalid)?;
    if kind == b"missing" {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "git cat-file reported a missing object",
        ));
    }
    if !matches!(kind, b"blob" | b"commit" | b"tree" | b"tag") {
        return Err(invalid());
    }
    let size = fields.next().ok_or_else(invalid)?;
    if fields.next().is_some() || !size.iter().all(u8::is_ascii_digit) {
        return Err(invalid());
    }
    let size = std::str::from_utf8(size)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(invalid)?;
    Ok((oid, kind, size))
}

struct BatchCat {
    child: ChildGuard,
    stdin: BufWriter<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl BatchCat {
    fn open(source: &Path) -> io::Result<Self> {
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(source)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .arg("cat-file")
            .arg("--batch-check=%(objectname) %(objecttype) %(objectsize)")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = ChildGuard::new(cmd.spawn().map_err(|e| {
            io::Error::other(format!("failed to spawn git cat-file --batch-check: {e}"))
        })?);
        let stdin = child
            .child_mut()
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("missing stdin for cat-file batch"))?;
        let stdout = child
            .child_mut()
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing stdout for cat-file batch"))?;
        Ok(Self {
            child,
            stdin: BufWriter::new(stdin),
            stdout: BufReader::new(stdout),
        })
    }

    fn query(batch: &mut Option<Self>, source: &Path, id: &[u8]) -> io::Result<Vec<u8>> {
        if batch.is_none() {
            *batch = Some(Self::open(source)?);
        }
        batch.as_mut().expect("initialized above").read_object(id)
    }

    fn read_object(&mut self, sha: &[u8]) -> io::Result<Vec<u8>> {
        // Write request (sha + newline)
        self.stdin.write_all(sha)?;
        self.stdin.write_all(b"\n")?;
        self.stdin.flush()?;
        let mut line = Vec::with_capacity(MAX_SIZE_RECORD as usize);
        self.stdout
            .by_ref()
            .take(MAX_SIZE_RECORD)
            .read_until(b'\n', &mut line)?;
        Ok(line)
    }

    fn finish(mut self) -> io::Result<()> {
        // Each query flushed its request and consumed one line. Closing input
        // lets Git exit. Any extra response is a protocol error, so stop the
        // producer with ChildGuard instead of waiting with a full pipe.
        drop(self.stdin);
        if !self.stdout.fill_buf()?.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected extra git cat-file response",
            ));
        }
        let status = self.child.wait()?;
        if !status.success() {
            return Err(io::Error::other(format!("batch exited with {status}")));
        }
        Ok(())
    }
}

/// The stream index only sees earlier commits. Ask the original repository
/// about matching abbreviations, including later commits and other objects.
/// Keep a single child for the rewrite and bound the repeated-query cache.
pub(crate) struct SourceAbbreviations {
    source: PathBuf,
    batch: Option<BatchCat>,
    cache: HashMap<Box<[u8]>, PrefixResult>,
}

enum PrefixResult {
    Missing,
    Ambiguous,
    Found(Box<[u8]>),
}

impl SourceAbbreviations {
    pub(crate) fn new(source: &Path) -> Self {
        Self {
            source: source.to_owned(),
            batch: None,
            cache: HashMap::new(),
        }
    }

    fn resolve(&mut self, prefix: &[u8]) -> io::Result<PrefixResult> {
        if !(7..64).contains(&prefix.len()) || !prefix.iter().all(u8::is_ascii_hexdigit) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid commit abbreviation",
            ));
        }
        let row = BatchCat::query(&mut self.batch, &self.source, prefix)?;
        if let Some(suffix) = row.strip_prefix(prefix) {
            match suffix {
                b" missing\n" | b" missing\r\n" => return Ok(PrefixResult::Missing),
                b" ambiguous\n" | b" ambiguous\r\n" => return Ok(PrefixResult::Ambiguous),
                _ => {}
            }
        }
        let (id, kind, _) = parse_object(&row)?;
        if kind != b"commit" || !id.starts_with(prefix) {
            return Ok(PrefixResult::Ambiguous);
        }
        Ok(PrefixResult::Found(id.into()))
    }
}

impl filter_repo_core::ports::AbbreviationLookup for SourceAbbreviations {
    fn matches(&mut self, prefix: &[u8], original: &[u8], historical: bool) -> io::Result<bool> {
        let result;
        let found = if let Some(found) = self.cache.get(prefix) {
            found
        } else {
            result = self.resolve(prefix)?;
            if self.cache.len() < MAX_CACHED_QUERIES {
                self.cache.entry(prefix.into()).or_insert(result)
            } else {
                &result
            }
        };
        Ok(match found {
            PrefixResult::Missing => historical,
            PrefixResult::Ambiguous => false,
            PrefixResult::Found(id) => id.eq_ignore_ascii_case(original),
        })
    }

    fn finish(mut self: Box<Self>) -> io::Result<()> {
        if let Some(batch) = self.batch.take() {
            batch.finish()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filter_repo_core::ports::AbbreviationLookup;
    use tempfile::TempDir;

    fn git(repo: &Path, args: &[&str]) -> Vec<u8> {
        let output = Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn store_blob(repo: &Path, size: usize) -> Vec<u8> {
        std::fs::write(repo.join("data.bin"), vec![b'a'; size]).unwrap();
        let output = git(repo, &["hash-object", "-w", "--no-filters", "data.bin"]);
        std::str::from_utf8(&output)
            .unwrap()
            .trim()
            .as_bytes()
            .to_vec()
    }

    #[test]
    fn abbreviated_commit_lookup_checks_the_source_and_allows_collected_history() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path();
        git(repo, &["init", "-q"]);
        let blob = store_blob(repo, 100);
        let mut lookup = Box::new(SourceAbbreviations::new(repo));
        assert!(lookup.matches(b"bad\ninput", &blob, true).is_err());
        assert!(lookup.batch.is_none());
        // A blob with that prefix in the current object store must not
        // silently turn into a historical commit reference.
        assert!(!lookup.matches(&blob[..12], &blob, true).unwrap());
        let missing = b"abcd12345";
        assert!(!lookup.matches(missing, &[], false).unwrap());
        assert!(lookup.matches(missing, &[], true).unwrap());
        assert_eq!(lookup.cache.len(), 2);
        lookup.finish().unwrap();
    }

    #[test]
    fn disabled_size_filter_does_not_query_the_repository() {
        let dir = TempDir::new().unwrap();
        let mut tracker = BlobSizeTracker::new(&dir.path().join("missing"), None, false, &|_| {
            panic!("disabled size filter attempted to prefetch");
        });
        assert!(!tracker.is_oversize(&[b'a'; 40]).unwrap());
        tracker.finish().unwrap();
    }

    #[test]
    fn size_inventory_accepts_both_id_widths_and_strictly_numeric_sizes() {
        for width in [40, 64] {
            let oid = "b".repeat(width);
            for kind in ["blob", "tree", "commit", "tag"] {
                let line = format!("{oid} {kind} 18446744073709551615\r\n");
                assert_eq!(
                    parse_object(line.as_bytes()).unwrap(),
                    (oid.as_bytes(), kind.as_bytes(), u64::MAX)
                );
            }
            let line = format!("{oid} blob 0\n");
            assert_eq!(parse_object(line.as_bytes()).unwrap().2, 0);
            for invalid in ["", "-1", "+1", "NaN", "1 trailing", "18446744073709551616"] {
                let line = format!("{oid} blob {invalid}\n");
                let err = parse_object(line.as_bytes()).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                assert!(!err.to_string().contains(&oid));
            }
        }
    }

    #[test]
    fn inventory_after_65536_blobs_uses_the_full_id_without_another_git_query() {
        let repo = TempDir::new().unwrap();
        git(repo.path(), &["init", "--bare"]);
        for width in [40, 64] {
            let mut tracker = BlobSizeTracker::new(repo.path(), Some(10), true, &|_| {});
            let mut records = Vec::new();
            for id in (1..=70_000).rev() {
                writeln!(records, "{id:0width$x} blob {}", 10 + id % 2).unwrap();
            }
            tracker.read_oversize(records.as_slice(), 10).unwrap();
            for id in [1, 2, 3, 4_464, 69_999, 70_000] {
                assert_eq!(
                    tracker
                        .is_oversize(format!("{id:0width$x}").as_bytes())
                        .unwrap(),
                    id % 2 == 1,
                );
            }
            assert!(tracker.batch.is_none());
            // A shared prefix cannot establish that a never-seen value is small.
            assert!(tracker.is_oversize(&vec![b'0'; width]).is_err());
            tracker.finish().unwrap();
        }
    }

    #[test]
    fn index_budget_caps_storage_and_checks_even_the_tail_of_the_inventory() {
        let first = format!("{:040x} blob 100\n", 2).into_bytes();
        let budget = 2 * std::mem::size_of::<Row<20>>();
        let tail = format!("{:040x} blob 11\n{:040x} blob 10\n", 1, 3);
        let rows = build_index::<20>(tail.as_bytes(), first.clone(), 11, budget).unwrap();
        assert!(rows.capacity() * std::mem::size_of::<Row<20>>() <= budget);
        let index = SizeIndex::Sha1(rows);
        assert_eq!(index.get(format!("{:040x}", 1).as_bytes()), Some(false));
        assert_eq!(index.get(format!("{:040x}", 2).as_bytes()), Some(true));
        assert_eq!(index.get(format!("{:040x}", 3).as_bytes()), None);
        let conflict = format!("{tail}{:040x} blob 100\n", 1);
        assert!(build_index::<20>(conflict.as_bytes(), first.clone(), 11, budget).is_err());
        let truncated = format!("{tail}{:040x} blob 11", 4);
        assert!(build_index::<20>(truncated.as_bytes(), first, 11, budget).is_err());
    }

    #[test]
    fn test_blob_size_tracker_empty_repo() {
        let repo = TempDir::new().unwrap();
        git(repo.path(), &["init", "--bare"]);
        let mut tracker = BlobSizeTracker::new(repo.path(), Some(1024), false, &|_| {});
        assert!(tracker.inventory.is_none());
        assert!(tracker
            .is_oversize(b"0000000000000000000000000000000000000000")
            .is_err());
    }

    #[test]
    fn test_blob_size_tracker_batch_mode_query() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().join("source");
        // Start without a repository so prefetch fails and the cache really is empty.
        let mut tracker = BlobSizeTracker::new(&repo, Some(1024), true, &|_| {});
        assert!(tracker.inventory.is_none());
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init"]);
        let large = store_blob(&repo, 8192);
        let at_limit = store_blob(&repo, 1024);
        assert!(tracker.is_oversize(&large).unwrap());
        assert!(!tracker.is_oversize(&at_limit).unwrap());
        tracker.finish().unwrap();
    }

    #[test]
    fn test_blob_size_tracker_detects_large_blob() {
        let repo = TempDir::new().unwrap();
        git(repo.path(), &["init"]);
        let large = store_blob(repo.path(), 4096);
        let small = store_blob(repo.path(), 5);
        let mut tracker = BlobSizeTracker::new(repo.path(), Some(2048), false, &|_| {});
        assert!(tracker.is_oversize(&large).unwrap());
        assert!(!tracker.is_oversize(&small).unwrap());
        assert!(tracker.batch.is_none());
    }

    #[test]
    fn test_blob_size_tracker_handles_invalid_repo() {
        let dir = TempDir::new().unwrap();
        for quiet in [true, false] {
            let events = std::cell::RefCell::new(Vec::new());
            let record = |event| events.borrow_mut().push(event);
            let mut tracker =
                BlobSizeTracker::new(&dir.path().join("missing"), Some(100), quiet, &record);
            assert!(tracker.inventory.is_none());
            assert!(tracker.used_fallback());
            assert!(tracker
                .is_oversize(b"0000000000000000000000000000000000000000")
                .is_err());
            if quiet {
                assert!(events.borrow().is_empty());
            } else {
                assert!(matches!(
                    events.take().as_slice(),
                    [RewriteEvent::BlobSizeFallback(_)]
                ));
            }
        }
    }
}
