//! Report only the presence of signatures removed by fast-export. Neither
//! signature material, object IDs nor arbitrary Git diagnostics are forwarded.
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{ChildStderr, Command, Stdio};
use std::sync::OnceLock;
use std::thread::{self, JoinHandle};

use filter_repo_core::object_id::ObjectFormat;

static COMMIT_WARNINGS: OnceLock<bool> = OnceLock::new();

/// An embedded tag authenticates the original merge parent. Git discards
/// this header independently of its signed-commit and signed-tag notices.
pub(crate) fn warn_mergetag(preview: bool) {
    let action = if preview { "would strip" } else { "strips" };
    let _ = writeln!(
        io::stderr(),
        "WARNING: this rewrite {action} embedded merge tags (mergetag headers). Keep the original history to verify the merged tags."
    );
}

pub(crate) fn remember(help: &str) {
    let _ = COMMIT_WARNINGS.set(supports_commit_warnings(help));
}

fn supports_commit_warnings(help: &str) -> bool {
    help.contains("--signed-commits") || help.contains("--[no-]signed-commits")
}

pub(crate) fn configure(export: &mut Command) {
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
        let _ = writeln!(
            io::stderr(),
            "WARNING: this Git cannot report signed commits. A rewrite may strip commit signatures."
        );
    }
}

/// Drain the entire pipe concurrently, even after both kinds have been seen.
/// Never join a reader before the exporter exits or from a drop path.
pub(crate) fn drain(
    stderr: Option<ChildStderr>,
    preview: bool,
) -> io::Result<Option<JoinHandle<io::Result<()>>>> {
    let Some(stderr) = stderr else {
        return Ok(None);
    };
    let action = if preview { "would strip" } else { "strips" };
    thread::Builder::new()
        .name("signature-notices".into())
        .spawn(move||{
            read_warnings(BufReader::new(stderr), |kind|{
                let _=writeln!(io::stderr(),
                    "WARNING: this rewrite {action} {kind} signatures. Re-sign published objects after verification."
                );
            })
        }).map(Some)
}

fn read_warnings(mut reader: impl BufRead, mut warn: impl FnMut(&'static str)) -> io::Result<()> {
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
        for (kind, seen) in [("tag", &mut tag), ("commit", &mut commit)] {
            if !*seen
                && body
                    .strip_prefix(kind.as_bytes())
                    .and_then(|r| r.strip_prefix(b" "))
                    .and_then(ObjectFormat::from_hex)
                    .is_some()
            {
                *seen = true;
                warn(kind);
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
        assert_eq!(seen, ["commit", "tag"]);
    }
}
