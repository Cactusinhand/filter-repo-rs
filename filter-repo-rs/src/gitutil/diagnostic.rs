//! Classify a failed Git write without putting repository data into an error.
use std::io::{self, BufRead, BufReader, Read};
use std::process::{ChildStderr, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) enum Cause {
    #[default]
    Unknown,
    DiskFull,
}

impl Cause {
    pub(crate) fn failure(self, stage: &str, status: ExitStatus) -> io::Error {
        self.annotate(format!("{stage} failed: {status}"))
    }

    pub(crate) fn annotate(self, message: String) -> io::Error {
        match self {
            Self::Unknown => io::Error::other(message),
            Self::DiskFull => io::Error::new(
                io::ErrorKind::StorageFull,
                format!("{message}. No space left on device"),
            ),
        }
    }
}

// Match whole Git diagnostics. In particular, a path, a commit subject or a
// line printed by fast-import's crash reporter can contain arbitrary text.
fn disk_error(line: &[u8]) -> bool {
    let Some(body) = line
        .strip_prefix(b"fatal: ")
        .or_else(|| line.strip_prefix(b"error: "))
    else {
        return false;
    };
    if let Some(action) = body.strip_suffix(b": No space left on device") {
        let action = action
            .strip_prefix(b"cannot lock ref '")
            .and_then(|s| s.iter().position(|&b| b == b'\'').map(|i| &s[i..]))
            .and_then(|s| s.strip_prefix(b"': "))
            .unwrap_or(action);
        return matches!(
            action,
            b"unable to write symref for HEAD" | b"write error" | b"unable to write new index file"
        ) || [
            b"unable to write file '".as_slice(),
            b"unable to create temporary file '",
            b"Unable to create '",
            b"could not write to '",
        ]
        .iter()
        .any(|prefix| {
            action
                .strip_prefix(*prefix)
                .and_then(|name| name.strip_suffix(b"'"))
                .is_some_and(|name| !name.is_empty())
        });
    }
    [b"sha1 file '".as_slice(), b"sha256 file '"]
        .iter()
        .any(|prefix| {
            body.strip_prefix(*prefix)
                .and_then(|s| s.strip_suffix(b"' write error. Out of diskspace"))
                .is_some_and(|path| !path.is_empty())
        })
}

// A badly behaved child can write an arbitrarily long line. Skip overlong
// records in chunks and keep consuming stderr after recognizing an error.
fn read(mut reader: impl BufRead) -> io::Result<Cause> {
    const LIMIT: u64 = 8192;
    let mut line = Vec::new();
    let mut continuation = false;
    loop {
        line.clear();
        let n = reader.by_ref().take(LIMIT).read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(Cause::Unknown);
        }
        let complete = line.ends_with(b"\n");
        if !continuation && (complete || n < LIMIT as usize) && disk_error(line.trim_ascii_end()) {
            io::copy(&mut reader, &mut io::sink())?;
            return Ok(Cause::DiskFull);
        }
        continuation = !complete;
    }
}

pub(crate) fn capture(command: &mut Command) -> &mut Command {
    command
        .env("LC_ALL", "C")
        .env("LANGUAGE", "C")
        .stderr(Stdio::piped())
}

pub(crate) struct Reader(Receiver<Cause>);

impl Reader {
    pub(crate) fn start(stderr: ChildStderr) -> io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("git-write-diagnostics".into())
            .spawn(move || {
                let _ = tx.send(read(BufReader::new(stderr)).unwrap_or_default());
            })?;
        Ok(Self(rx))
    }

    // Only called after the direct child has exited. A descendant may have
    // inherited stderr. Never let that delay recovery indefinitely.
    pub(crate) fn cause(self) -> Cause {
        finish(self.0, Duration::from_secs(1))
    }
}

fn finish(reader: Receiver<Cause>, timeout: Duration) -> Cause {
    reader.recv_timeout(timeout).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_do_not_wait_forever_for_a_pipe_inherited_by_a_descendant() {
        let (_open_writer, receiver) = std::sync::mpsc::channel();
        assert_eq!(finish(receiver, std::time::Duration::ZERO), Cause::Unknown);
    }

    #[test]
    fn reads_split_binary_diagnostics_and_drains_the_complete_pipe() {
        let mut input = vec![b'x'; 128 * 1024];
        input
            .extend_from_slice(b"\nfatal: sha1 file '/tmp/\xff' write error. Out of diskspace\r\n");
        input.extend(std::iter::repeat_n(b'z', 256 * 1024));
        let mut data = input.as_slice();
        assert_eq!(
            read(BufReader::with_capacity(7, &mut data)).unwrap(),
            Cause::DiskFull
        );
        assert!(data.is_empty());
        assert_eq!(
            read(&b"error: write error: No space left on device"[..]).unwrap(),
            Cause::DiskFull
        );
    }

    #[test]
    fn a_continuation_or_quoted_message_is_not_a_git_failure() {
        let mut line = vec![b'x'; 8192];
        line.extend_from_slice(b"fatal: write error: No space left on device\n");
        line.extend_from_slice(
            b"fatal: Unsupported command: fatal: write error: No space left on device\n",
        );
        line.extend_from_slice(
            b"error: unable to write file 'No space left on device': Permission denied\n",
        );
        line.extend_from_slice(b"error: unknown ref: No space left on device\n");
        assert_eq!(read(&line[..]).unwrap(), Cause::Unknown);
    }
}
