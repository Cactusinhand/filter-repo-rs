//! Create a Git bundle without consulting command-line or execution flags.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use time::macros::format_description;

use crate::gitutil::git_dir;

/// Bundle the selected source refs. The caller decides when a backup is needed.
pub(crate) fn create_backup(
    source: &Path,
    refs: &[String],
    destination: Option<&Path>,
) -> io::Result<PathBuf> {
    let git_dir = git_dir(source).map_err(|e| {
        io::Error::other(format!("failed to resolve git dir for {:?}: {e}", source))
    })?;

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_else(|_| Duration::from_secs(0));
    let nanos = timestamp.subsec_nanos();
    let datetime = time::OffsetDateTime::from_unix_timestamp(timestamp.as_secs() as i64)
        .unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    let date_str = datetime
        .format(format_description!(
            "[year][month][day]-[hour][minute][second]"
        ))
        .expect("date format is valid");
    let formatted = format!("{}-{:09}", date_str, nanos);
    let bundle_name = format!("backup-{formatted}.bundle");

    let bundle_path = match destination {
        Some(path) => {
            let resolved = if path.is_absolute() {
                path.to_path_buf()
            } else {
                source.join(path)
            };
            if resolved.is_dir() || resolved.extension().is_none() {
                fs::create_dir_all(&resolved)?;
                resolved.join(&bundle_name)
            } else {
                if let Some(parent) = resolved.parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent)?;
                    }
                }
                resolved
            }
        }
        None => {
            let dest = git_dir.join("filter-repo");
            crate::artifacts::validate_directory(&dest)?;
            fs::create_dir_all(&dest)?;
            dest.join(&bundle_name)
        }
    };

    if refs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no refs specified for backup",
        ));
    }

    let status = Command::new("git")
        .arg("-C")
        .arg(source)
        .arg("bundle")
        .arg("create")
        // Git changes cwd to the source. Preserve the user-facing path but
        // pass Git the same absolute location used by our filesystem calls.
        .arg(std::path::absolute(&bundle_path)?)
        .args(refs)
        .status()
        .map_err(|e| io::Error::other(format!("failed to run git bundle create: {e}")))?;

    if !status.success() {
        return Err(io::Error::other(format!(
            "git bundle create failed with status {status}"
        )));
    }

    Ok(bundle_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn run_git(repo: &std::path::Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .expect("git command should run");
        assert!(status.success(), "git command failed: {:?}", args);
    }

    fn init_repo_with_commit() -> TempDir {
        let dir = tempfile::tempdir().expect("create tempdir");
        run_git(dir.path(), &["init"]);
        run_git(dir.path(), &["config", "user.name", "Backup Test"]);
        run_git(dir.path(), &["config", "user.email", "backup@test"]);
        std::fs::write(dir.path().join("README.md"), "seed\n").expect("write file");
        run_git(dir.path(), &["add", "README.md"]);
        run_git(dir.path(), &["commit", "-m", "seed"]);
        dir
    }

    #[test]
    fn create_backup_errors_when_refs_are_empty() {
        let repo = init_repo_with_commit();
        let err = create_backup(repo.path(), &[], None).expect_err("empty refs should fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("no refs specified"));
    }

    #[test]
    fn create_backup_errors_for_non_git_source() {
        let dir = tempfile::tempdir().expect("create tempdir");
        let err = create_backup(dir.path(), &["--all".into()], None)
            .expect_err("non-git source should fail");
        assert!(
            err.to_string().contains("failed to resolve git dir"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn create_backup_errors_when_git_bundle_fails() {
        let repo = init_repo_with_commit();
        let err = create_backup(repo.path(), &["refs/heads/does-not-exist".into()], None)
            .expect_err("invalid refs should fail backup");
        assert!(
            err.to_string().contains("git bundle create failed"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn create_backup_bundle_name_uses_numeric_timestamp() {
        let repo = init_repo_with_commit();
        let bundle =
            create_backup(repo.path(), &["--all".into()], None).expect("backup should succeed");
        let name = bundle
            .file_name()
            .and_then(|n| n.to_str())
            .expect("bundle name should be utf-8");

        assert!(
            name.starts_with("backup-"),
            "bundle name should start with backup-: {name}"
        );
        assert!(
            name.ends_with(".bundle"),
            "bundle name should end with .bundle: {name}"
        );
        let stem = name
            .strip_prefix("backup-")
            .and_then(|s| s.strip_suffix(".bundle"))
            .expect("strip prefix/suffix");
        assert!(
            !stem.contains('%'),
            "bundle stem must not contain unexpanded format specifiers: {stem}"
        );

        let mut chunks = stem.split('-');
        let date_part = chunks.next().expect("date chunk");
        let time_part = chunks.next().expect("time chunk");
        let nanos_part = chunks.next().expect("nanos chunk");
        assert_eq!(chunks.next(), None, "no extra chunks: {stem}");
        assert_eq!(date_part.len(), 8, "yyyymmdd: {date_part}");
        assert_eq!(time_part.len(), 6, "HHMMSS: {time_part}");
        assert_eq!(nanos_part.len(), 9, "nanos: {nanos_part}");
        assert!(
            date_part.chars().all(|c| c.is_ascii_digit()),
            "date should be digits: {date_part}"
        );
        assert!(
            time_part.chars().all(|c| c.is_ascii_digit()),
            "time should be digits: {time_part}"
        );
        assert!(
            nanos_part.chars().all(|c| c.is_ascii_digit()),
            "nanos should be digits: {nanos_part}"
        );
    }

    #[test]
    fn create_backup_supports_absolute_directory_override() {
        let repo = init_repo_with_commit();
        let out_dir = tempfile::tempdir().expect("create output dir");
        let target_dir = out_dir.path().join("bundles");
        let bundle = create_backup(repo.path(), &["--all".into()], Some(&target_dir))
            .expect("backup should succeed");
        assert!(
            bundle.starts_with(&target_dir),
            "bundle path should be under override directory"
        );
        assert!(bundle.exists(), "bundle should exist: {:?}", bundle);
    }
}
