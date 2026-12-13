use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::opts::Options;

/// fast-export may treat a misspelled revision as a path if a file has that
/// name, even with a final `--`. Validate the revision list without walking it.
pub(crate) fn validate_refs(opts: &Options) -> io::Result<()> {
    if opts.refs == ["--all"] {
        return Ok(());
    }
    let status = Command::new("git")
        .arg("-C")
        .arg(&opts.source)
        .args(["rev-list", "--max-count=0"])
        .args(&opts.refs)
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

pub fn build_fast_export_cmd(opts: &Options) -> io::Result<Command> {
    // Test override: if provided in opts, read a prebuilt stream from that file
    if let Some(stream_path) = &opts.fe_stream_override {
        if !opts.debug_mode {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "error: --fe_stream_override is gated behind debug mode. Set FRRS_DEBUG=1 or pass --debug-mode to access debug-only flags.",
            ));
        }
        #[cfg(windows)]
        {
            let mut cmd = Command::new("cmd");
            cmd.arg("/C").arg("type").arg(stream_path);
            cmd.stdout(Stdio::piped());
            cmd.stderr(if opts.quiet {
                Stdio::null()
            } else {
                Stdio::inherit()
            });
            return Ok(cmd);
        }
        #[cfg(not(windows))]
        {
            let mut cmd = Command::new("cat");
            cmd.arg(stream_path);
            cmd.stdout(Stdio::piped());
            cmd.stderr(if opts.quiet {
                Stdio::null()
            } else {
                Stdio::inherit()
            });
            return Ok(cmd);
        }
    }
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(&opts.source);
    if opts.quotepath {
        cmd.arg("-c").arg("core.quotepath=false");
    }
    cmd.arg("fast-export");
    for r in &opts.refs {
        cmd.arg(r);
    }
    cmd.arg("--show-original-ids")
        .arg("--signed-tags=strip")
        .arg("--tag-of-filtered-object=rewrite")
        .arg("--fake-missing-tagger")
        .arg("--reference-excluded-parents")
        .arg("--use-done-feature");
    if opts.date_order {
        cmd.arg("--date-order");
    }
    // Emit --no-data only when explicitly requested or clearly safe and useful
    // Safe auto-enable criteria:
    // - Writing back into the same repository (object store available)
    // - No blob content replacements requested
    // - Performing blob filtering by id/size (no need to see blob payloads)
    let auto_no_data = {
        let same_repo = opts.source == opts.target;
        let no_content_replace = opts.replace_text_file.is_none();
        let id_or_size_filters =
            opts.max_blob_size.is_some() || opts.strip_blobs_with_ids.is_some();
        same_repo && no_content_replace && id_or_size_filters
    };
    if opts.no_data || auto_no_data {
        cmd.arg("--no-data");
    }
    if opts.reencode {
        if opts.git_caps.fast_export_reencode {
            cmd.arg("--reencode=yes");
        } else {
            return Err(io::Error::other(
                "error: git fast-export lacks --reencode; need git >= 2.23.0",
            ));
        }
    } else if matches!(opts.reencode_requested, Some(true)) {
        return Err(io::Error::other(
            "error: git fast-export lacks --reencode; need git >= 2.23.0",
        ));
    }
    if opts.mark_tags {
        if opts.git_caps.fast_export_mark_tags {
            cmd.arg("--mark-tags");
        } else if matches!(opts.mark_tags_requested, Some(true)) {
            return Err(io::Error::other(
                "error: git fast-export lacks --mark-tags; need git >= 2.24.0",
            ));
        }
    } else if matches!(opts.mark_tags_requested, Some(true)) {
        return Err(io::Error::other(
            "error: git fast-export lacks --mark-tags; need git >= 2.24.0",
        ));
    }
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::null());
    Ok(cmd)
}

pub fn build_fast_import_cmd(opts: &Options, target_git_dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(&opts.target);
    // Config overrides must precede subcommand
    cmd.arg("-c").arg("core.ignorecase=false");
    cmd.arg("fast-import");
    cmd.arg("--force").arg("--quiet");
    if opts.git_caps.fast_export_anonymize_map {
        cmd.arg("--date-format=raw-permissive");
    }
    // Export marks so we can build commit-map without in-stream get-mark.
    // The caller passes the already-resolved target git dir to avoid an extra
    // `git rev-parse --git-dir` spawn.
    let marks_path = target_git_dir.join("filter-repo").join("target-marks");
    cmd.arg(format!("--export-marks={}", marks_path.to_string_lossy()));
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    // A raw importer diagnostic can quote the failing line of history.
    cmd.stderr(Stdio::null());
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opts::Options;
    use tempfile::TempDir;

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
        let with_cap = build_fast_import_cmd(&opts, &git_dir);
        let args_with = args_as_strings(&with_cap);
        assert!(
            args_with
                .iter()
                .any(|arg| arg == "--date-format=raw-permissive"),
            "expected raw-permissive when supported"
        );

        let mut opts_without = opts.clone();
        opts_without.git_caps.fast_export_anonymize_map = false;
        let without_cap = build_fast_import_cmd(&opts_without, &git_dir);
        let args_without = args_as_strings(&without_cap);
        assert!(
            !args_without
                .iter()
                .any(|arg| arg == "--date-format=raw-permissive"),
            "expected raw-permissive to be skipped"
        );
    }
}
