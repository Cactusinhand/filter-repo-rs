use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::git_objects::BlobSizeTracker;
use crate::git_session::GitRewriteSession;
use crate::gitutil::GitCapabilities;
use crate::opts::Options;
use crate::plan::RewritePlan;
use crate::ports::{BlobSizes, HistorySource, RewriteSession};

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

pub(crate) struct GitHistory<'a> {
    source: &'a Path,
    target: &'a Path,
    target_git_dir: &'a Path,
    caps: &'a GitCapabilities,
    stream_override: Option<&'a Path>,
}

impl HistorySource for GitHistory<'_> {
    fn open(&self, plan: &RewritePlan) -> io::Result<Box<dyn RewriteSession>> {
        let export = self.fast_export(plan);
        let import = (!plan.safety_policy.dry_run).then(|| self.fast_import());
        Ok(Box::new(GitRewriteSession::open(export, import)?))
    }

    fn blob_sizes(&self, plan: &RewritePlan) -> Box<dyn BlobSizes> {
        Box::new(BlobSizeTracker::new(
            self.source,
            plan.blob_policy.max_size,
            plan.output_policy.quiet,
        ))
    }
}

impl<'a> GitHistory<'a> {
    // Reject invalid command settings before any debug files are opened.
    pub fn prepare(
        opts: &'a Options,
        target_git_dir: &'a Path,
        plan: &RewritePlan,
    ) -> io::Result<Self> {
        if opts.fe_stream_override.is_some() {
            if !plan.output_policy.debug_mode {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    concat!(
                        "error: --fe_stream_override is gated behind debug mode. ",
                        "Set FRRS_DEBUG=1 or pass --debug-mode to access debug-only flags."
                    ),
                ));
            }
        } else {
            let policy = &plan.export;
            if (policy.reencode || policy.require_reencode)
                && !(policy.reencode && opts.git_caps.fast_export_reencode)
            {
                return Err(io::Error::other(
                    "error: git fast-export lacks --reencode; need git >= 2.23.0",
                ));
            }
            if policy.require_mark_tags
                && !(policy.mark_tags && opts.git_caps.fast_export_mark_tags)
            {
                return Err(io::Error::other(
                    "error: git fast-export lacks --mark-tags; need git >= 2.24.0",
                ));
            }
        }
        Ok(Self {
            source: &opts.source,
            target: &opts.target,
            target_git_dir,
            caps: &opts.git_caps,
            stream_override: opts.fe_stream_override.as_deref(),
        })
    }

    fn fast_export(&self, plan: &RewritePlan) -> Command {
        let policy = &plan.export;
        // Test override: if provided, read a prebuilt stream from that file
        if let Some(stream_path) = self.stream_override {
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
            cmd.stderr(if plan.output_policy.quiet {
                Stdio::null()
            } else {
                Stdio::inherit()
            });
            return cmd;
        }
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(self.source);
        if policy.quotepath {
            cmd.arg("-c").arg("core.quotepath=false");
        }
        cmd.arg("fast-export");
        for r in &plan.scope.refs {
            cmd.arg(r);
        }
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
        if policy.mark_tags && self.caps.fast_export_mark_tags {
            cmd.arg("--mark-tags");
        }
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::null());
        cmd
    }

    fn fast_import(&self) -> Command {
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(self.target);
        // Config overrides must precede subcommand
        cmd.arg("-c").arg("core.ignorecase=false");
        cmd.arg("fast-import");
        cmd.arg("--force").arg("--quiet");
        if self.caps.fast_export_anonymize_map {
            cmd.arg("--date-format=raw-permissive");
        }
        // Export marks so we can build commit-map without in-stream get-mark.
        // The caller passes the already-resolved target git dir to avoid an extra
        // `git rev-parse --git-dir` spawn.
        let marks_path = self.target_git_dir.join("filter-repo").join("target-marks");
        cmd.arg(format!("--export-marks={}", marks_path.to_string_lossy()));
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
    use crate::opts::Options;
    use tempfile::TempDir;

    fn build_fast_export_cmd(opts: &Options) -> io::Result<Command> {
        let plan = opts.to_rewrite_plan().unwrap();
        Ok(GitHistory::prepare(opts, Path::new("."), &plan)?.fast_export(&plan))
    }

    fn args_as_strings(cmd: &Command) -> Vec<String> {
        cmd.get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn fast_export_skips_flags_without_capability() {
        let opts = Options {
            reencode: false,
            mark_tags: true,
            git_caps: crate::gitutil::GitCapabilities {
                fast_export_reencode: false,
                fast_export_mark_tags: false,
                ..Default::default()
            },
            ..Options::default()
        };

        let cmd = build_fast_export_cmd(&opts).expect("command");
        let args = args_as_strings(&cmd);
        assert!(
            !args.iter().any(|arg| arg == "--reencode=yes"),
            "expected --reencode=yes to be omitted"
        );
        assert!(
            !args.iter().any(|arg| arg == "--mark-tags"),
            "expected --mark-tags to be omitted"
        );
    }

    #[test]
    fn fast_export_errors_when_mark_tags_requested_without_support() {
        let mut opts = Options::default();
        opts.git_caps.fast_export_mark_tags = false;
        opts.mark_tags_requested = Some(true);

        let err = build_fast_export_cmd(&opts).expect_err("should fail");
        let msg = err.to_string();
        assert!(msg.contains("git >= 2.24.0"), "unexpected msg: {msg}");
    }

    #[test]
    fn fast_export_errors_when_reencode_requested_without_support() {
        let mut opts = Options::default();
        opts.git_caps.fast_export_reencode = false;
        opts.reencode_requested = Some(true);

        let err = build_fast_export_cmd(&opts).expect_err("should fail");
        let msg = err.to_string();
        assert!(msg.contains("git >= 2.23.0"), "unexpected msg: {msg}");
    }

    #[test]
    fn fast_import_respects_raw_permissive_capability() {
        let temp = TempDir::new().unwrap();
        std::process::Command::new("git")
            .arg("init")
            .arg(".")
            .current_dir(temp.path())
            .status()
            .expect("git init");

        let opts = Options {
            target: temp.path().to_path_buf(),
            git_caps: crate::gitutil::GitCapabilities {
                fast_export_anonymize_map: true,
                ..Default::default()
            },
            ..Options::default()
        };
        let git_dir = crate::gitutil::git_dir(temp.path()).expect("resolve git dir");
        let with_cap = GitHistory::prepare(&opts, &git_dir, &opts.to_rewrite_plan().unwrap())
            .unwrap()
            .fast_import();
        let args_with = args_as_strings(&with_cap);
        assert!(
            args_with
                .iter()
                .any(|arg| arg == "--date-format=raw-permissive"),
            "expected raw-permissive when supported"
        );

        let mut opts_without = opts.clone();
        opts_without.git_caps.fast_export_anonymize_map = false;
        let without_cap = GitHistory::prepare(
            &opts_without,
            &git_dir,
            &opts_without.to_rewrite_plan().unwrap(),
        )
        .unwrap()
        .fast_import();
        let args_without = args_as_strings(&without_cap);
        assert!(
            !args_without
                .iter()
                .any(|arg| arg == "--date-format=raw-permissive"),
            "expected raw-permissive to be skipped"
        );
    }
}
