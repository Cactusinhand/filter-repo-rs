//! Report only the presence of signatures removed by fast-export. Neither
//! signature material, object IDs nor arbitrary Git diagnostics are forwarded.
use std::io::{self, BufRead, BufReader, Read};
use std::process::{ChildStderr, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::SignatureWarning;

static COMMIT_WARNINGS: OnceLock<bool> = OnceLock::new();

/// One bounded collection per export. Only the pipe reader and the main
/// thread contribute, and only recognized kinds cross the adapter boundary.
#[derive(Clone, Default)]
pub(crate) struct Warnings(Arc<Mutex<Vec<SignatureWarning>>>);

impl Warnings {
    pub(crate) fn record(&self, warning: SignatureWarning) {
        let mut warnings = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }

    pub(crate) fn take(&self) -> Vec<SignatureWarning> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

pub(crate) fn remember(help: &str) {
    let _ = COMMIT_WARNINGS.set(supports_commit_warnings(help));
}

fn supports_commit_warnings(help: &str) -> bool {
    help.contains("--signed-commits") || help.contains("--[no-]signed-commits")
}

pub(crate) fn configure(export: &mut Command, warnings: &Warnings) {
    // The CLI already captured fast-export help. Library callers can
    // supply GitCapabilities directly, so probe once in that case.
    let commits = *COMMIT_WARNINGS.get_or_init(|| {
        Command::new("git")
            .args(["fast-export", "-h"])
            .output()
            .is_ok_and(|out| {
                [out.stdout, out.stderr]
                    .iter()
                    .any(|part| supports_commit_warnings(&String::from_utf8_lossy(part)))
            })
    });
    export
        .arg("--signed-tags=warn-strip")
        .env("LC_ALL", "C")
        .env("LANGUAGE", "C")
        .stderr(Stdio::piped());
    if commits {
        export.arg("--signed-commits=warn-strip");
    } else {
        warnings.record(SignatureWarning::CommitCheckUnavailable);
    }
}

/// Drain the entire pipe concurrently, even after both kinds have been seen.
/// Never join a reader before the exporter exits or from a drop path.
pub(crate) fn drain(
    stderr: Option<ChildStderr>,
    warnings: Warnings,
) -> io::Result<Option<JoinHandle<io::Result<()>>>> {
    let Some(stderr) = stderr else {
        return Ok(None);
    };
    thread::Builder::new()
        .name("signature-notices".into())
        .spawn(move || read_warnings(BufReader::new(stderr), |kind| warnings.record(kind)))
        .map(Some)
}

fn read_warnings(
    mut reader: impl BufRead,
    mut warn: impl FnMut(SignatureWarning),
) -> io::Result<()> {
    let mut commit = false;
    let mut tag = false;
    let mut line = Vec::with_capacity(192);
    let mut continuation = false;
    loop {
        line.clear();
        if reader.by_ref().take(192).read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        let truncated = continuation;
        continuation = !line.ends_with(b"\n");
        if truncated || continuation {
            continue;
        }
        let line = line.trim_ascii_end();
        let Some(msg) = line.strip_prefix(b"warning: stripping signature") else {
            continue;
        };
        let msg = msg.strip_prefix(b"(s)").unwrap_or(msg);
        let Some(body) = msg.strip_prefix(b" from ") else {
            continue;
        };
        for (kind, warning, seen) in [
            ("tag", SignatureWarning::Tags, &mut tag),
            ("commit", SignatureWarning::Commits, &mut commit),
        ] {
            if !*seen
                && body
                    .strip_prefix(kind.as_bytes())
                    .and_then(|r| r.strip_prefix(b" "))
                    .and_then(ObjectFormat::from_hex)
                    .is_some()
            {
                *seen = true;
                warn(warning);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_capability_spellings_are_detected() {
        assert!(supports_commit_warnings("--signed-commits <mode>"));
        assert!(supports_commit_warnings("--[no-]signed-commits <mode>"));
        assert!(!supports_commit_warnings("--signed-tags <mode>"));
    }

    #[test]
    fn ignores_untrusted_diagnostics_and_counts_each_kind_once() {
        let tag = format!("warning: stripping signature from tag {}\n", "f".repeat(40));
        let commit = format!(
            "warning: stripping signature(s) from commit {}\r\n",
            "A".repeat(64)
        );
        let mut seen = Vec::new();
        let noise = format!(
            "{}{}warning: stripping signature from tag invalid-name\n",
            "x".repeat(192 * 8192),
            tag
        );
        let text = format!("{noise}{commit}{commit}{tag}{tag}");
        read_warnings(text.as_bytes(), |kind| seen.push(kind)).unwrap();
        assert_eq!(seen, [SignatureWarning::Commits, SignatureWarning::Tags]);
    }
}
