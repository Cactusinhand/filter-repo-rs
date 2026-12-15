use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::git_objects::BlobSizeTracker;
use crate::git_session::GitRewriteSession;
use crate::gitutil::GitCapabilities;
use filter_repo_core::plan::{ExportPolicy, OutputPolicy};
use filter_repo_core::ports::{BlobSizes, EventSink, HistorySource, RewriteSession};

/// fast-export may treat a misspelled revision as a path if a file has that
/// name, even with a final `--`. Validate the revision list without walking it.
pub(crate) fn validate_refs(source: &Path, refs: &[String]) -> io::Result<()> {
    if refs == ["--all"] {
        return Ok(());
    }
    let status = Command::new("git")
        .arg("-C")
        .arg(source)
        .args(["rev-list", "--max-count=0"])
        .args(refs)
        .arg("--")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(io::Error::other(
            "ref validation failed: check that each --ref/--refs revision exists locally",
        ));
    }
    Ok(())
}

/// Transport details stay outside the path-free rewrite plan.
#[derive(Clone, Copy)]
pub(crate) struct GitSettings<'a> {
    pub source: &'a Path,
    pub target: &'a Path,
    pub caps: &'a GitCapabilities,
    pub stream_override: Option<&'a Path>,
}

pub(crate) struct GitHistory<'a> {
    git: GitSettings<'a>,
    marks_path: Option<PathBuf>,
    policy: &'a ExportPolicy,
    refs: &'a [String],
    quiet: bool,
}

impl HistorySource for GitHistory<'_> {
    fn open(&self, dry_run: bool) -> io::Result<Box<dyn RewriteSession>> {
        let export = self.fast_export();
        let import = if dry_run {
            None
        } else {
            let path = self
                .marks_path
                .as_deref()
                .ok_or_else(|| io::Error::other("missing import marks path"))?;
            Some(self.fast_import(path))
        };
        Ok(Box::new(GitRewriteSession::open(export, import)?))
    }

    fn blob_sizes<'a>(
        &self,
        max_size: Option<usize>,
        events: EventSink<'a>,
    ) -> Box<dyn BlobSizes + 'a> {
        Box::new(BlobSizeTracker::new(
            self.git.source,
            max_size,
            self.quiet,
            events,
        ))
    }
}

impl<'a> GitHistory<'a> {
    // Reject invalid command settings before any debug files are opened.
    pub fn prepare(
        git: GitSettings<'a>,
        policy: &'a ExportPolicy,
        refs: &'a [String],
        output: &OutputPolicy,
    ) -> io::Result<Self> {
        if let Some(stream) = git.stream_override {
            if !output.debug_mode {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    concat!(
                        "error: --fe_stream_override is gated behind debug mode. ",
                        "Set FRRS_DEBUG=1 or pass --debug-mode to access debug-only flags."
                    ),
                ));
            }
            if !stream.metadata().is_ok_and(|meta| meta.is_file())
                || std::fs::File::open(stream).is_err()
            {
                return Err(io::Error::other("cannot read --fe_stream_override file"));
            }
        } else {
            if (policy.reencode || policy.require_reencode)
                && !(policy.reencode && git.caps.fast_export_reencode)
            {
                return Err(io::Error::other(
                    "error: git fast-export lacks --reencode; need git >= 2.23.0",
                ));
            }
            if policy.require_mark_tags && !(policy.mark_tags && git.caps.fast_export_mark_tags) {
                return Err(io::Error::other(
                    "error: git fast-export lacks --mark-tags; need git >= 2.24.0",
                ));
            }
        }
        Ok(Self {
            git,
            marks_path: None,
            policy,
            refs,
            quiet: output.quiet,
        })
    }

    /// Attach the current run's private marks file only when opening the stream.
    pub fn with_marks(mut self, path: Option<PathBuf>) -> Self {
        self.marks_path = path;
        self
    }

    fn fast_export(&self) -> Command {
        let policy = self.policy;
        // Test override: if provided, read a prebuilt stream from that file
        if let Some(stream_path) = self.git.stream_override {
            #[cfg(windows)]
            let mut cmd = {
                let mut cmd = Command::new("cmd");
                cmd.args(["/C", "type"]);
                cmd
            };
            #[cfg(not(windows))]
            let mut cmd = Command::new("cat");
            cmd.arg(stream_path);
            cmd.stdout(Stdio::piped());
            cmd.stderr(if self.quiet {
                Stdio::null()
            } else {
                Stdio::inherit()
            });
            return cmd;
        }
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(self.git.source);
        if policy.quotepath {
            cmd.arg("-c").arg("core.quotepath=false");
        }
        cmd.arg("fast-export");
        cmd.args(self.refs);
        cmd.arg("--show-original-ids")
            .arg("--signed-tags=strip")
            .arg("--tag-of-filtered-object=rewrite")
            .arg("--fake-missing-tagger")
            .arg("--reference-excluded-parents")
            .arg("--use-done-feature");
        if policy.date_order {
            cmd.arg("--date-order");
        }
        if policy.no_data {
            cmd.arg("--no-data");
        }
        if policy.reencode {
            cmd.arg("--reencode=yes");
        }
        if policy.mark_tags && self.git.caps.fast_export_mark_tags {
            cmd.arg("--mark-tags");
        }
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::null());
        cmd
    }

    fn fast_import(&self, marks_path: &Path) -> Command {
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(self.git.target);
        // Config overrides must precede subcommand
        cmd.arg("-c").arg("core.ignorecase=false");
        cmd.arg("fast-import");
        cmd.arg("--force").arg("--quiet");
        if self.git.caps.fast_export_anonymize_map {
            cmd.arg("--date-format=raw-permissive");
        }
        let mut export_marks = OsString::from("--export-marks=");
        export_marks.push(marks_path);
        cmd.arg(export_marks);
        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        // A raw importer diagnostic can quote the failing line of history.
        cmd.stderr(Stdio::null());
        cmd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(caps: &GitCapabilities) -> GitSettings<'_> {
        GitSettings {
            source: Path::new("source"),
            target: Path::new("target"),
            caps,
            stream_override: None,
        }
    }

    fn export(policy: &ExportPolicy, caps: &GitCapabilities) -> io::Result<Command> {
        Ok(GitHistory::prepare(
            git(caps),
            policy,
            &["--all".into()],
            &OutputPolicy::default(),
        )?
        .fast_export())
    }

    fn has_arg(command: &Command, name: &str) -> bool {
        command.get_args().any(|arg| arg == name)
    }

    #[test]
    fn fast_export_skips_flags_without_capability() {
        let caps = GitCapabilities {
            fast_export_reencode: false,
            fast_export_mark_tags: false,
            ..Default::default()
        };
        let policy = ExportPolicy {
            mark_tags: true,
            ..Default::default()
        };
        let cmd = export(&policy, &caps).unwrap();
        assert!(!has_arg(&cmd, "--reencode=yes"));
        assert!(!has_arg(&cmd, "--mark-tags"));
    }

    #[test]
    fn fast_export_errors_when_mark_tags_requested_without_support() {
        let caps = GitCapabilities {
            fast_export_mark_tags: false,
            ..Default::default()
        };
        let policy = ExportPolicy {
            mark_tags: true,
            require_mark_tags: true,
            ..Default::default()
        };
        let err = export(&policy, &caps).unwrap_err();
        assert!(err.to_string().contains("git >= 2.24.0"), "{err}");
    }

    #[test]
    fn fast_export_errors_when_reencode_requested_without_support() {
        let caps = GitCapabilities {
            fast_export_reencode: false,
            ..Default::default()
        };
        let policy = ExportPolicy {
            reencode: true,
            require_reencode: true,
            ..Default::default()
        };
        let err = export(&policy, &caps).unwrap_err();
        assert!(err.to_string().contains("git >= 2.23.0"), "{err}");
    }

    #[test]
    fn stream_override_requires_debug_and_bypasses_git_export_checks() {
        let caps = GitCapabilities {
            fast_export_reencode: false,
            ..Default::default()
        };
        let input = tempfile::NamedTempFile::new().unwrap();
        let transport = GitSettings {
            stream_override: Some(input.path()),
            ..git(&caps)
        };
        let policy = ExportPolicy {
            reencode: true,
            ..Default::default()
        };
        let prepare = |debug_mode| {
            GitHistory::prepare(
                transport,
                &policy,
                &[],
                &OutputPolicy {
                    debug_mode,
                    ..Default::default()
                },
            )
        };
        assert!(matches!(prepare(false), Err(e) if e.kind()==io::ErrorKind::PermissionDenied));
        let export = prepare(true).unwrap().fast_export();
        assert!(export.get_args().any(|arg| arg == input.path()));
        assert!(!has_arg(&export, "fast-export"));
    }

    #[test]
    fn fast_import_respects_raw_permissive_capability() {
        let refs = ["refs/heads/a".into(), "refs/heads/b".into()];
        let policy = ExportPolicy::default();
        let marks = Path::new("resolved-target")
            .join("filter-repo")
            .join("unique")
            .join("target-marks");
        for enabled in [true, false] {
            let caps = GitCapabilities {
                fast_export_anonymize_map: enabled,
                ..Default::default()
            };
            let history = GitHistory::prepare(git(&caps), &policy, &refs, &OutputPolicy::default())
                .unwrap()
                .with_marks(Some(marks.clone()));
            let export = history.fast_export();
            assert!(has_arg(&export, "source"));
            for name in &refs {
                assert!(has_arg(&export, name));
            }
            let import = history.fast_import(history.marks_path.as_deref().unwrap());
            assert!(has_arg(&import, "target"));
            assert_eq!(has_arg(&import, "--date-format=raw-permissive"), enabled);
            assert!(has_arg(
                &import,
                &format!("--export-marks={}", marks.display())
            ));
        }
    }
}
