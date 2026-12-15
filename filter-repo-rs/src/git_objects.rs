//! Size filtering for objects referenced by ID (e.g. fast-export --no-data).
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};

use crate::gitutil::ChildGuard;
use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::ports::{BlobSizes, EventSink, RewriteEvent};

// Cache only explicit observations. Oversized IDs alone cannot distinguish a
// small object from an object omitted by --batch-all-objects (e.g. a partial
// clone). Bound the cache independently of repository size, and reuse one
// persistent Git process for any IDs that did not fit.
const MAX_CACHED_BLOBS: usize = 65_536;
// 64 hex digits, type, decimal size, separators and CRLF fit comfortably.
const MAX_SIZE_RECORD: u64 = 128;

pub(crate) struct BlobSizeTracker<'a> {
    events: Option<EventSink<'a>>,
    source: PathBuf,
    max_blob_size: Option<usize>,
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
            oversize: HashMap::new(),
            batch: None,
        };
        if let Some(max) = max_blob_size {
            if let Err(e) = tracker.prefetch_oversize(max) {
                tracker.oversize.clear();
                if !quiet {
                    events(RewriteEvent::BlobSizeFallback(e.to_string()));
                }
            }
        }
        tracker
    }

    fn ensure_batch(&mut self) -> io::Result<()> {
        if self.batch.is_some() {
            return Ok(());
        }
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(&self.source)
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
        self.batch = Some(BatchCat {
            child,
            stdin: BufWriter::new(stdin),
            stdout: BufReader::new(stdout),
        });
        Ok(())
    }

    fn query_size_via_batch(&mut self, sha: &[u8]) -> io::Result<u64> {
        self.ensure_batch()?;
        let batch = self
            .batch
            .as_mut()
            .ok_or_else(|| io::Error::other("batch process not initialized before query"))?;
        // Write request (sha + newline)
        batch.stdin.write_all(sha)?;
        batch.stdin.write_all(b"\n")?;
        batch.stdin.flush()?;
        let mut line = Vec::with_capacity(MAX_SIZE_RECORD as usize);
        batch
            .stdout
            .by_ref()
            .take(MAX_SIZE_RECORD)
            .read_until(b'\n', &mut line)?;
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
            .arg("cat-file")
            .arg("--batch-all-objects")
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

    fn cache(&mut self, oid: &[u8], oversize: bool) -> io::Result<()> {
        if let Some(&cached) = self.oversize.get(oid) {
            if cached != oversize {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "conflicting git cat-file size records",
                ));
            }
        } else if self.oversize.len() < MAX_CACHED_BLOBS {
            self.oversize.insert(oid.into(), oversize);
        }
        Ok(())
    }

    fn read_oversize(&mut self, mut reader: impl BufRead, max: usize) -> io::Result<()> {
        let mut line = Vec::with_capacity(MAX_SIZE_RECORD as usize);
        loop {
            line.clear();
            if reader
                .by_ref()
                .take(MAX_SIZE_RECORD)
                .read_until(b'\n', &mut line)?
                == 0
            {
                break;
            }
            let (oid, kind, size) = parse_object(&line)?;
            if kind == b"blob" {
                self.cache(oid, size > max as u64)?;
            }
        }
        Ok(())
    }
}

impl BlobSizes for BlobSizeTracker<'_> {
    fn is_oversize(&mut self, sha: &[u8]) -> io::Result<bool> {
        let max = match self.max_blob_size {
            Some(m) => m,
            None => return Ok(false),
        };
        if let Some(&oversize) = self.oversize.get(sha) {
            return Ok(oversize);
        }
        let size = self.query_size_via_batch(sha).map_err(size_error)?;
        let oversize = size > max as u64;
        self.cache(sha, oversize)?;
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
fn parse_object(line: &[u8]) -> io::Result<(&[u8], &[u8], u64)> {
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

#[cfg(test)]
mod tests {
    use super::*;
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
    fn test_blob_size_tracker_empty_repo() {
        let repo = TempDir::new().unwrap();
        git(repo.path(), &["init", "--bare"]);
        let mut tracker = BlobSizeTracker::new(repo.path(), Some(1024), false, &|_| {});
        assert!(tracker.oversize.is_empty());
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
        assert!(tracker.oversize.is_empty());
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
            assert!(tracker.oversize.is_empty());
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
