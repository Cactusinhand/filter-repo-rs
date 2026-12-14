//! Size filtering for objects referenced by ID (e.g. fast-export --no-data).
use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};

use crate::gitutil::{format_child_stderr, join_reader, spawn_reader, ChildGuard};
use filter_repo_core::ports::{BlobSizes, EventSink, RewriteEvent};

pub(crate) struct BlobSizeTracker<'a> {
    events: EventSink<'a>,
    source: PathBuf,
    max_blob_size: Option<usize>,
    oversize: HashSet<Vec<u8>>,
    prefetch_ok: bool,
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
            events,
            source: source.to_path_buf(),
            max_blob_size,
            oversize: HashSet::new(),
            prefetch_ok: false,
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
            _child: child,
            stdin: BufWriter::new(stdin),
            stdout: BufReader::new(stdout),
        });
        Ok(())
    }

    fn query_size_via_batch(&mut self, sha: &[u8]) -> io::Result<usize> {
        self.ensure_batch()?;
        let batch = self
            .batch
            .as_mut()
            .ok_or_else(|| io::Error::other("batch process not initialized before query"))?;
        // Write request (sha + newline)
        batch.stdin.write_all(sha)?;
        batch.stdin.write_all(b"\n")?;
        batch.stdin.flush()?;
        // Read one line: "<sha> <type> <size>"
        let mut line = Vec::with_capacity(64);
        batch.stdout.read_until(b'\n', &mut line)?;
        // Trim CRLF
        while line.last().copied() == Some(b'\n') || line.last().copied() == Some(b'\r') {
            line.pop();
        }
        let mut it = line.split(|b| *b == b' ');
        let _sha_out = it.next();
        let kind = it.next().unwrap_or(b"");
        if kind != b"blob" {
            // Non-blob objects are not counted towards size limits
            return Ok(0);
        }
        let size_bytes = it.next().unwrap_or(b"0");
        let size = std::str::from_utf8(size_bytes)
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or_else(|| {
                (self.events)(RewriteEvent::InvalidBlobSize(sha.to_vec()));
                0
            });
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
            .stderr(Stdio::piped());
        let mut child = ChildGuard::new(
            cmd.spawn()
                .map_err(|e| io::Error::other(format!("failed to run git cat-file batch: {e}")))?,
        );
        let stdout = child
            .child_mut()
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing stdout from git cat-file batch"))?;
        let stderr = child
            .child_mut()
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("missing stderr from git cat-file batch"))?;
        let stderr_reader = spawn_reader(stderr);
        let status = self
            .read_oversize(BufReader::new(stdout), max)
            .and_then(|_| child.wait());
        // If reading or waiting failed, stop the process before joining its stderr reader.
        drop(child);
        let stderr_buf = join_reader(stderr_reader, "git cat-file batch stderr");
        let status = status?;
        let stderr_buf = stderr_buf?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "git cat-file batch failed: {}",
                format_child_stderr(&stderr_buf)
            )));
        }
        self.prefetch_ok = true;
        Ok(())
    }

    fn read_oversize(&mut self, mut reader: impl BufRead, max: usize) -> io::Result<()> {
        let mut line = Vec::with_capacity(128);
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            if line.ends_with(b"\n") {
                line.pop();
                if line.ends_with(b"\r") {
                    line.pop();
                }
            }
            if line.is_empty() {
                continue;
            }
            let mut it = line.split(|b| *b == b' ');
            let sha = match it.next() {
                Some(s) if !s.is_empty() => s,
                _ => continue,
            };
            let kind = match it.next() {
                Some(s) => s,
                None => continue,
            };
            if kind != b"blob" {
                continue;
            }
            let size_bytes = match it.next() {
                Some(s) => s,
                None => continue,
            };
            let size = std::str::from_utf8(size_bytes)
                .ok()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if size > max {
                self.oversize.insert(sha.to_vec());
            }
        }
        Ok(())
    }
}

impl BlobSizes for BlobSizeTracker<'_> {
    fn is_oversize(&mut self, sha: &[u8]) -> bool {
        let max = match self.max_blob_size {
            Some(m) => m,
            None => return false,
        };
        if self.oversize.contains(sha) {
            return true;
        }
        if self.prefetch_ok {
            return false;
        }
        let size = self.query_size_via_batch(sha).unwrap_or_default();
        if size > max {
            self.oversize.insert(sha.to_vec());
            true
        } else {
            false
        }
    }
}

struct BatchCat {
    _child: ChildGuard,
    stdin: BufWriter<ChildStdin>,
    stdout: BufReader<ChildStdout>,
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
    fn test_blob_size_tracker_empty_repo() {
        let repo = TempDir::new().unwrap();
        git(repo.path(), &["init", "--bare"]);
        let mut tracker = BlobSizeTracker::new(repo.path(), Some(1024), false, &|_| {});
        assert!(tracker.prefetch_ok);
        assert!(!tracker.is_oversize(b"0000000000000000000000000000000000000000"));
    }

    #[test]
    fn test_blob_size_tracker_batch_mode_query() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().join("source");
        // Start without a repository so prefetch fails and the cache really is empty.
        let mut tracker = BlobSizeTracker::new(&repo, Some(1024), true, &|_| {});
        assert!(!tracker.prefetch_ok);
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init"]);
        let large = store_blob(&repo, 8192);
        let at_limit = store_blob(&repo, 1024);
        assert!(tracker.is_oversize(&large));
        assert!(!tracker.is_oversize(&at_limit));
    }

    #[test]
    fn test_blob_size_tracker_detects_large_blob() {
        let repo = TempDir::new().unwrap();
        git(repo.path(), &["init"]);
        let large = store_blob(repo.path(), 4096);
        let small = store_blob(repo.path(), 5);
        let mut tracker = BlobSizeTracker::new(repo.path(), Some(2048), false, &|_| {});
        assert!(tracker.prefetch_ok);
        assert!(tracker.is_oversize(&large));
        assert!(!tracker.is_oversize(&small));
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
            assert!(!tracker.prefetch_ok);
            assert!(!tracker.is_oversize(b"0000000000000000000000000000000000000000"));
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
