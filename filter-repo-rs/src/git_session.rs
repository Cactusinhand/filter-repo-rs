//! Own the Git subprocesses for one rewrite, including partially opened sessions.
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::process::{ChildStdin, ChildStdout, Command};

use crate::gitutil::diagnostic;
use crate::gitutil::stage_error;
use crate::gitutil::ChildGuard;
use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::ports::{ImportChannel, RewriteSession, RewriteStreams};

pub(crate) struct GitRewriteSession {
    exporter: ChildGuard,
    warnings: Option<std::thread::JoinHandle<io::Result<()>>>,
    export: BufReader<ChildStdout>,
    import: Option<GitImportChannel>,
}

impl GitRewriteSession {
    /// Some Git versions load alternates lazily, after fast-import's
    /// duplicate check. Prime that lookup before sending any blob bodies.
    pub(crate) fn reuse_packed_objects(&mut self, format: ObjectFormat) {
        if let Some(channel) = &mut self.import {
            // Empty blob, never a null OID. Null OIDs bypass object lookup.
            // Its reply is bounded even when the blob exists in the target.
            channel.probe = Some(match format {
                ObjectFormat::Sha1 => "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391",
                ObjectFormat::Sha256 => {
                    "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813"
                }
            });
        }
    }

    pub(crate) fn open(
        mut export: Command,
        import: Option<Command>,
        notices: crate::signatures::Warnings,
    ) -> io::Result<Self> {
        let mut exporter = ChildGuard::new(
            export
                .spawn()
                .map_err(|e| io::Error::other(format!("failed to spawn git fast-export: {e}")))?,
        );
        let warnings = crate::signatures::drain(exporter.child_mut().stderr.take(), notices)?;
        let stdout = exporter
            .child_mut()
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("git fast-export produced no stdout"))?;
        let import = if let Some(mut command) = import {
            let mut importer =
                ChildGuard::new(command.spawn().map_err(|e| {
                    io::Error::other(format!("failed to spawn git fast-import: {e}"))
                })?);
            let diagnostics = importer
                .child_mut()
                .stderr
                .take()
                .map(diagnostic::Reader::start)
                .transpose()?;
            let input = importer
                .child_mut()
                .stdin
                .take()
                .ok_or_else(|| io::Error::other("git fast-import produced no stdin"))?;
            let output = importer
                .child_mut()
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("git fast-import produced no stdout"))?;
            Some(GitImportChannel {
                process: ImportProcess {
                    child: importer,
                    diagnostics,
                },
                input: BufWriter::new(input),
                output: BufReader::new(output),
                probe: None,
                pending: None,
            })
        } else {
            None
        };
        Ok(Self {
            exporter,
            warnings,
            export: BufReader::new(stdout),
            import,
        })
    }
}

impl Drop for GitRewriteSession {
    fn drop(&mut self) {
        // The stream processor aborted. Stop the importer before closing its
        // stdin, and don't let BufWriter publish a buffered, partial command.
        if let Some(channel) = self.import.take() {
            drop(channel.process);
            drop(channel.input.into_parts());
        }
    }
}

impl RewriteSession for GitRewriteSession {
    fn split(&mut self) -> RewriteStreams<'_> {
        RewriteStreams {
            export: &mut self.export,
            import: self
                .import
                .as_mut()
                .map(|channel| channel as &mut dyn ImportChannel),
        }
    }

    fn finish(mut self: Box<Self>, import_broken: bool) -> io::Result<()> {
        let (importer, flushed) = match self.import.take() {
            Some(mut channel) => {
                let result = channel.input.flush();
                // Close stdin before waiting; don't retry a failed flush on drop.
                drop(channel.input.into_parts());
                // A single bounded probe reply may still be in the pipe.
                // Keep it open until Git exits even if no get-mark followed.
                (Some((channel.process, channel.output)), result)
            }
            None => (None, Ok(())),
        };
        let stop_export = import_broken || flushed.is_err();
        if stop_export {
            let _ = self.exporter.child_mut().kill();
        }

        // Always reap both before reporting the first failure. An exporter
        // killed because of a broken importer must not hide the import error.
        let export_status = self.exporter.wait();
        let import_status = importer
            .map(|(mut child, _output)| child.wait())
            .transpose();
        let notices = self
            .warnings
            .take()
            .map(|thread| {
                thread
                    .join()
                    .map_err(|_| io::Error::other("signature warning reader failed"))?
            })
            .transpose();
        let export_status = export_status.map_err(|e| stage_error("waiting for fast-export", e))?;
        let import_status = import_status.map_err(|e| stage_error("waiting for fast-import", e))?;
        if !export_status.success() && !stop_export {
            return Err(io::Error::other(format!(
                "fast-export failed: {export_status}"
            )));
        }
        if let Some((status, cause)) = import_status {
            if !status.success() {
                return Err(cause.failure("fast-import", status));
            }
        }
        notices?;
        flushed.map_err(|e| stage_error("flushing fast-import", e))?;
        if import_broken {
            return Err(io::Error::other("fast-import failed: broken pipe"));
        }
        Ok(())
    }
}

struct ImportProcess {
    child: ChildGuard,
    diagnostics: Option<diagnostic::Reader>,
}

impl ImportProcess {
    fn wait(&mut self) -> io::Result<(std::process::ExitStatus, diagnostic::Cause)> {
        let status = self.child.wait()?;
        let cause = self
            .diagnostics
            .take()
            .filter(|_| !status.success())
            .map(diagnostic::Reader::cause)
            .unwrap_or_default();
        Ok((status, cause))
    }

    fn query_failure(&mut self) -> Option<io::Error> {
        // Git can close a pipe just before its exit status becomes available.
        // Never flush partial input or report a signal from our own teardown.
        // A still-running importer is stopped and reaped by the session guard.
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_millis(100);
        while self.child.child_mut().try_wait().ok()?.is_none() {
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let (status, cause) = self.wait().ok()?;
        (!status.success()).then(|| cause.failure("fast-import", status))
    }
}

struct GitImportChannel {
    process: ImportProcess,
    input: BufWriter<ChildStdin>,
    output: BufReader<ChildStdout>,
    probe: Option<&'static str>,
    pending: Option<&'static str>,
}

impl Write for GitImportChannel {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(oid) = self.probe.take() {
            // Real fast-export emits this complete header first. Keep
            // the private query out of replayable stream dumps.
            if buf == b"feature done\n" {
                self.input.write_all(buf)?;
                writeln!(self.input, "cat-blob {oid}")?;
                self.pending = Some(oid);
                return Ok(buf.len());
            }
        }
        self.input.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.input.flush()
    }
}

impl ImportChannel for GitImportChannel {
    fn resolve_mark(&mut self, mark: u32) -> io::Result<Option<Vec<u8>>> {
        let result = self.query_mark(mark);
        // A failed get-mark aborts the stream before session.finish().
        if !matches!(result, Ok(Some(_))) {
            if let Some(error) = self.process.query_failure() {
                return Err(error);
            }
        }
        result
    }
}

impl GitImportChannel {
    fn query_mark(&mut self, mark: u32) -> io::Result<Option<Vec<u8>>> {
        writeln!(self.input, "get-mark :{mark}")?;
        self.input.flush()?;
        let mut line = Vec::with_capacity(80);
        if let Some(oid) = self.pending.take() {
            self.output.read_until(b'\n', &mut line)?;
            let tail = line
                .strip_prefix(oid.as_bytes())
                .map(<[u8]>::trim_ascii_end);
            match tail {
                Some(b" missing") => {}
                Some(b" blob 0") => {
                    line.clear();
                    self.output.read_until(b'\n', &mut line)?;
                    if line != b"\n" {
                        return Err(io::Error::other("invalid empty blob response"));
                    }
                }
                _ => return Err(io::Error::other("invalid alternate object lookup response")),
            }
        }
        loop {
            line.clear();
            if self.output.read_until(b'\n', &mut line)? == 0 {
                return Ok(None);
            }
            while matches!(line.last(), Some(b'\n' | b'\r')) {
                line.pop();
            }
            if line.is_empty() {
                continue;
            }
            let oid = if let Some(rest) = line.strip_prefix(b"mark ") {
                let mut idx = 0;
                let mut value = 0_u32;
                while idx < rest.len() && rest[idx].is_ascii_digit() {
                    value = value
                        .saturating_mul(10)
                        .saturating_add((rest[idx] - b'0') as u32);
                    idx += 1;
                }
                if idx == 0 || value != mark {
                    continue;
                }
                while idx < rest.len() && rest[idx] == b' ' {
                    idx += 1;
                }
                &rest[idx..]
            } else {
                &line[..]
            };
            if ObjectFormat::from_hex(oid).is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid get-mark object ID",
                ));
            }
            return Ok(Some(oid.to_ascii_lowercase()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    // A portable command with no output and a predictable exit status.
    fn check_ref(name: &str) -> Command {
        let mut command = Command::new("git");
        command
            .args(["check-ref-format", name])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        command
    }

    #[test]
    #[cfg(unix)]
    fn an_invalid_mark_from_a_live_child_keeps_the_protocol_error() {
        let mut import = Command::new("sh");
        import
            .args(["-c", "read query; echo invalid; read more"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut session = GitRewriteSession::open(
            check_ref("refs/heads/main"),
            Some(import),
            Default::default(),
        )
        .unwrap();
        let err = session
            .import
            .as_mut()
            .unwrap()
            .resolve_mark(1)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("invalid get-mark"));
    }

    #[test]
    fn live_mark_lookup_and_buffered_done_reach_the_same_importer() {
        let repo = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let mut cmd = Command::new("git");
            cmd.current_dir(repo.path())
                .args(args)
                .stdout(Stdio::piped());
            cmd
        };
        assert!(git(&["init", "--quiet"]).status().unwrap().success());
        let expected = git(&["hash-object", "--stdin"]).output().unwrap();
        assert!(expected.status.success());
        let export = git(&["fast-export", "--all", "--use-done-feature"]);
        let mut import = git(&["fast-import", "--quiet"]);
        import.stdin(Stdio::piped());
        let mut session =
            GitRewriteSession::open(export, Some(import), Default::default()).unwrap();
        session.reuse_packed_objects(ObjectFormat::Sha1);
        let streams = session.split();
        let mut stream = String::new();
        streams.export.read_to_string(&mut stream).unwrap();
        assert!(stream.ends_with("done\n"));
        let channel = streams.import.unwrap();
        channel.write_all(b"feature done\n").unwrap();
        channel.write_all(b"blob\nmark :1\ndata 0\n\n").unwrap();
        let oid = channel.resolve_mark(1).unwrap().unwrap();
        assert_eq!(oid, expected.stdout.trim_ascii_end());
        // With 'feature done' fast-import fails on EOF if finish drops the buffer.
        channel.write_all(b"done\n").unwrap();
        Box::new(session).finish(false).unwrap();
    }

    #[test]
    fn preview_only_waits_for_export_and_reports_its_failure() {
        let mut session =
            GitRewriteSession::open(check_ref("invalid"), None, Default::default()).unwrap();
        assert!(session.split().import.is_none());
        let err = Box::new(session).finish(false).unwrap_err();
        assert!(err.to_string().starts_with("fast-export failed:"));
    }

    #[test]
    fn broken_import_reports_its_own_failure_not_the_stopped_exporter() {
        let session = GitRewriteSession::open(
            check_ref("refs/heads/main"),
            Some(check_ref("invalid")),
            Default::default(),
        )
        .unwrap();
        let err = Box::new(session).finish(true).unwrap_err();
        assert!(err.to_string().starts_with("fast-import failed:"));
        assert!(!err.to_string().contains("broken pipe"));
    }

    #[test]
    fn closed_pipe_is_not_lost_when_flushing_the_last_buffer() {
        let mut session = GitRewriteSession::open(
            check_ref("refs/heads/main"),
            Some(check_ref("refs/heads/main")),
            Default::default(),
        )
        .unwrap();
        // Force the reader to exit successfully before the buffered write.
        let channel = session.import.as_mut().unwrap();
        assert!(channel.process.child.wait().unwrap().success());
        channel.write_all(b"done\n").unwrap();
        let err = Box::new(session).finish(false).unwrap_err();
        assert!(err.to_string().starts_with("flushing fast-import failed:"));
    }

    #[cfg(unix)]
    #[test]
    fn failed_import_spawn_reaps_a_blocked_exporter_before_returning() {
        use std::io::Read;
        use std::os::{fd::OwnedFd, unix::net::UnixStream};

        // Keep the peer open so the exporter cannot finish by reading EOF.
        let (mut peer, input) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        let mut export = Command::new("git");
        export
            .args(["hash-object", "--stdin"])
            .stdin(Stdio::from(OwnedFd::from(input)))
            .stdout(Stdio::piped());
        // Some emulators report a missing executable as a child exiting
        // with status 127. A NUL makes spawn itself fail on every host.
        let mut import = Command::new("git");
        import.arg("fast-import\0");
        let err = GitRewriteSession::open(export, Some(import), Default::default())
            .err()
            .unwrap();
        assert!(
            err.to_string()
                .starts_with("failed to spawn git fast-import:"),
            "{err}"
        );
        // A stranded child would still hold the other end (WouldBlock).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match peer.read(&mut [0]) {
                Ok(0) => break,
                Ok(_) => panic!("unexpected data on the closed exporter input"),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "exporter input was not closed"
                    )
                }
                Err(error) => panic!("reading exporter input failed: {error}"),
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}
