//! Git process transport for preflight checks.
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::gitutil::{join_optional_reader, spawn_reader, ChildGuard};

#[derive(Debug, Clone)]
pub enum GitCommandError {
    NotFound,
    ExecutionFailed {
        command: String,
        stderr: String,
        exit_code: i32,
    },
    Timeout {
        command: String,
        timeout: Duration,
    },
    IoError(String),
    RetryExhausted {
        command: String,
        attempts: u32,
        last_error: Box<GitCommandError>,
    },
}

impl fmt::Display for GitCommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GitCommandError::NotFound => {
                writeln!(f, "Git executable not found on PATH.")?;
                writeln!(
                    f,
                    "Please install Git and ensure it's available in your PATH."
                )?;
                write!(
                    f,
                    "Visit https://git-scm.com/downloads for installation instructions."
                )
            }
            GitCommandError::ExecutionFailed {
                command,
                stderr,
                exit_code,
            } => {
                writeln!(f, "Git command failed: {}", command)?;
                writeln!(f, "Exit code: {}", exit_code)?;
                if !stderr.is_empty() {
                    write!(f, "Error output: {}", stderr)
                } else {
                    write!(f, "No error output available.")
                }
            }
            GitCommandError::Timeout { command, timeout } => {
                writeln!(f, "Git command timed out after {:?}: {}", timeout, command)?;
                writeln!(f, "The operation may be taking longer than expected.")?;
                write!(
                    f,
                    "Consider checking your repository size or network connectivity."
                )
            }
            GitCommandError::IoError(msg) => {
                write!(f, "IO error during Git command execution: {}", msg)
            }
            GitCommandError::RetryExhausted {
                command,
                attempts,
                last_error,
            } => {
                writeln!(
                    f,
                    "Git command failed after {} attempts: {}",
                    attempts, command
                )?;
                write!(f, "Last error: {}", last_error)
            }
        }
    }
}

impl std::error::Error for GitCommandError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            GitCommandError::RetryExhausted { last_error, .. } => Some(last_error.as_ref()),
            _ => None,
        }
    }
}

impl From<io::Error> for GitCommandError {
    fn from(err: io::Error) -> Self {
        GitCommandError::IoError(err.to_string())
    }
}

pub struct GitCommandExecutor {
    repo_path: PathBuf,
    default_timeout: Duration,
    default_retry_count: u32,
}

impl GitCommandExecutor {
    pub fn new(repo_path: &Path) -> Self {
        Self::with_settings(repo_path, Duration::from_secs(30), 3)
    }

    pub fn with_settings(repo_path: &Path, timeout: Duration, retry_count: u32) -> Self {
        GitCommandExecutor {
            repo_path: repo_path.to_path_buf(),
            default_timeout: timeout,
            default_retry_count: retry_count,
        }
    }

    pub fn run_command(&self, args: &[&str]) -> Result<String, GitCommandError> {
        self.run_command_with_timeout(args, self.default_timeout)
    }

    pub fn run_command_with_timeout(
        &self,
        args: &[&str],
        timeout: Duration,
    ) -> Result<String, GitCommandError> {
        self.run_raw(args, timeout)
            .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned())
    }

    /// NUL-delimited paths may include whitespace and arbitrary bytes.
    pub(super) fn nul_records(&self, args: &[&str]) -> Result<Vec<String>, GitCommandError> {
        let bytes = self.run_raw(args, self.default_timeout)?;
        if bytes.is_empty() {
            return Ok(Vec::new());
        }
        let records = bytes.strip_suffix(b"\0").ok_or_else(|| {
            GitCommandError::IoError("incomplete NUL-delimited Git response".into())
        })?;
        records
            .split(|&b| b == 0)
            .map(|record| {
                if record.is_empty() {
                    return Err(GitCommandError::IoError(
                        "empty path in Git response".into(),
                    ));
                }
                Ok(String::from_utf8_lossy(record).into_owned())
            })
            .collect()
    }

    fn run_raw(&self, args: &[&str], timeout: Duration) -> Result<Vec<u8>, GitCommandError> {
        self.check_git_availability()?;
        let command_str = format!("git -C {} {}", self.repo_path.display(), args.join(" "));
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(&self.repo_path).args(args);
        let start_time = Instant::now();
        let result = self.execute_with_timeout(cmd, timeout);
        match result {
            Ok(output) => {
                if output.status.success() {
                    Ok(output.stdout)
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                    let exit_code = output.status.code().unwrap_or(-1);
                    Err(GitCommandError::ExecutionFailed {
                        command: command_str,
                        stderr,
                        exit_code,
                    })
                }
            }
            Err(e) => {
                if start_time.elapsed() >= timeout {
                    Err(GitCommandError::Timeout {
                        command: command_str,
                        timeout,
                    })
                } else {
                    Err(GitCommandError::IoError(e.to_string()))
                }
            }
        }
    }

    pub fn run_command_with_retry(
        &self,
        args: &[&str],
        max_retries: u32,
    ) -> Result<String, GitCommandError> {
        let mut last_error = None;
        let mut backoff_ms = 100;
        for attempt in 1..=max_retries {
            let err = match self.run_command(args) {
                Ok(output) => return Ok(output),
                Err(err) => err,
            };
            let permanent = matches!(
                err,
                GitCommandError::NotFound
                    | GitCommandError::ExecutionFailed {
                        exit_code: 128 | 129,
                        ..
                    }
            );
            last_error = Some(err);
            if permanent || attempt == max_retries {
                break;
            }
            thread::sleep(Duration::from_millis(backoff_ms));
            backoff_ms = (backoff_ms * 2).min(5000);
        }
        let command_str = format!("git -C {} {}", self.repo_path.display(), args.join(" "));
        Err(GitCommandError::RetryExhausted {
            command: command_str,
            attempts: max_retries,
            last_error: Box::new(last_error.unwrap_or_else(|| {
                GitCommandError::IoError(format!("no error captured (max_retries={})", max_retries))
            })),
        })
    }

    pub fn run_command_with_default_retry(&self, args: &[&str]) -> Result<String, GitCommandError> {
        self.run_command_with_retry(args, self.default_retry_count)
    }

    pub fn check_git_availability(&self) -> Result<(), GitCommandError> {
        match Command::new("git").arg("--version").output() {
            Ok(output) if output.status.success() => Ok(()),
            _ => Err(GitCommandError::NotFound),
        }
    }

    fn execute_with_timeout(
        &self,
        mut cmd: Command,
        timeout: Duration,
    ) -> Result<std::process::Output, io::Error> {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = ChildGuard::new(cmd.spawn()?);
        let stdout = child.child_mut().stdout.take().map(spawn_reader);
        let stderr = child.child_mut().stderr.take().map(spawn_reader);
        let start_time = Instant::now();
        let status = loop {
            match child.child_mut().try_wait() {
                // Child caches the exit status. Let the guard record the reap.
                Ok(Some(_)) => break child.wait(),
                Err(err) => break Err(err),
                Ok(None) => match next_poll(start_time.elapsed(), timeout) {
                    Some(interval) => thread::sleep(interval),
                    None => {
                        break Err(io::Error::new(io::ErrorKind::TimedOut, "Command timed out"))
                    }
                },
            }
        };
        // On timeout or poll failure, kill and reap before joining. Drain both
        // streams even if one reader failed, preserving the process error first.
        drop(child);
        let stdout = join_optional_reader(stdout, "stdout");
        let stderr = join_optional_reader(stderr, "stderr");
        Ok(std::process::Output {
            status: status?,
            stdout: stdout?,
            stderr: stderr?,
        })
    }
}

// Most preflight queries finish in a few milliseconds. Back off for slower
// operations, keeping the old 50 ms ceiling and respecting short timeouts.
fn next_poll(elapsed: Duration, timeout: Duration) -> Option<Duration> {
    if elapsed >= timeout {
        return None;
    }
    let interval = (elapsed / 8).clamp(Duration::from_millis(1), Duration::from_millis(50));
    Some(interval.min(timeout - elapsed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_poll_interval_is_short_at_startup_and_bounded_by_the_deadline() {
        let timeout = Duration::from_secs(30);
        let ms = Duration::from_millis;
        assert_eq!(next_poll(Duration::ZERO, timeout), Some(ms(1)));
        assert_eq!(next_poll(ms(5), timeout), Some(ms(1)));
        assert_eq!(next_poll(ms(1000), timeout), Some(ms(50)));
        assert_eq!(next_poll(timeout - ms(3), timeout), Some(ms(3)));
        assert_eq!(next_poll(timeout, timeout), None);
        assert_eq!(next_poll(ms(5), Duration::ZERO), None);
    }

    #[cfg(unix)]
    #[test]
    fn timeout_closes_the_blocked_childs_input_before_returning() {
        use std::io::Read;
        use std::os::{fd::OwnedFd, unix::net::UnixStream};

        let (mut peer, input) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        let mut cmd = Command::new("cat");
        cmd.stdin(Stdio::from(OwnedFd::from(input)));
        let executor = GitCommandExecutor::new(Path::new("."));
        let err = executor
            .execute_with_timeout(cmd, Duration::from_millis(10))
            .unwrap_err();

        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match peer.read(&mut [0]) {
                Ok(0) => break,
                Ok(_) => panic!("unexpected data on the closed child input"),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "child input was not closed")
                }
                Err(error) => panic!("reading child input failed: {error}"),
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(unix)]
    #[test]
    fn execute_with_timeout_drains_stdout_while_child_is_running() {
        let executor = GitCommandExecutor::new(Path::new("."));
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(
            "i=0; while [ \"$i\" -lt 80000 ]; do printf '0123456789abcdef\\n'; i=$((i + 1)); done",
        );

        let output = executor
            .execute_with_timeout(cmd, Duration::from_secs(30))
            .expect("large stdout command should finish without pipe backpressure timeout");

        assert!(output.status.success(), "child command should succeed");
        assert!(
            output.stdout.len() > 1024 * 1024,
            "expected large stdout capture, got {} bytes",
            output.stdout.len()
        );
    }
}
