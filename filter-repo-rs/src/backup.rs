//! Create a Git bundle without consulting command-line or execution flags.
use std::fs;
use std::io::{self, BufRead, BufReader, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use time::macros::format_description;

use crate::{gitutil, path_guard, ref_guard};
use filter_repo_core::plan::RefSnapshot;

/// A revision range passed straight to bundle create produces an incremental
/// bundle. Save the complete history of every selected positive ref instead,
/// including the named branch when the caller selects HEAD.
fn backup_scope(source: &Path, refs: &[String]) -> io::Result<(Vec<String>, RefSnapshot)> {
    if refs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no refs specified for backup",
        ));
    }
    let mut expected = gitutil::get_all_refs(source)?;
    let Some(selected) = ref_guard::selected_refs(source, refs)? else {
        return Ok((refs.to_owned(), expected));
    };
    expected.retain(|key, _| selected.contains(key));
    if expected.is_empty() || expected.len() != selected.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "backup requires named source refs",
        ));
    }
    let mut names: Vec<_> = selected.into_iter().collect();
    names.sort_unstable();
    Ok((names, expected))
}

fn verify_bundle(source: &Path, path: &Path, mut expected: RefSnapshot) -> io::Result<()> {
    let path = std::path::absolute(path)?;
    let bundle_arg = gitutil::git_path(&path)?;
    gitutil::run_required(
        Command::new("git")
            .arg("-C")
            .arg(source)
            .args(["bundle", "verify"])
            .arg(&bundle_arg),
        "git bundle verify",
    )?;
    let heads = Command::new("git")
        .arg("-C")
        .arg(source)
        .args(["bundle", "list-heads"])
        .arg(&bundle_arg)
        .output()?;
    let mismatch = || io::Error::other("backup bundle refs do not match the original selection");
    if !heads.status.success() {
        return Err(io::Error::other("git bundle list-heads failed"));
    }
    for line in std::str::from_utf8(&heads.stdout)
        .map_err(|_| mismatch())?
        .lines()
    {
        let (id, name) = line.split_once(' ').ok_or_else(mismatch)?;
        if name != "HEAD" && expected.remove(name).as_deref() != Some(id) {
            return Err(mismatch());
        }
    }
    if !expected.is_empty() {
        return Err(mismatch());
    }
    // bundle verify inspects only the header and prerequisites. Check the
    // compressed pack and trailer too, without importing the old history.
    let mut reader = BufReader::new(fs::File::open(&path)?);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 || line.starts_with(b"-") {
            return Err(io::Error::other("expected a complete backup bundle"));
        }
        if line == b"\n" {
            break;
        }
    }
    // Reconcile BufReader's lookahead with the inherited file descriptor.
    let offset = reader.stream_position()?;
    let mut pack = reader.into_inner();
    pack.seek(io::SeekFrom::Start(offset))?;
    let status = Command::new("git")
        .arg("-C")
        .arg(source)
        .args(["unpack-objects", "-n", "-q"])
        .stdin(pack)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(io::Error::other("invalid or truncated backup pack"));
    }
    Ok(())
}

/// Bundle the selected source refs. The caller decides when a backup is needed.
pub(crate) fn create_backup(
    source: &Path,
    target: &Path,
    refs: &[String],
    destination: Option<&Path>,
) -> io::Result<PathBuf> {
    let git_dir = gitutil::git_dir(source).map_err(|e| {
        io::Error::other(format!("failed to resolve git dir for {:?}: {e}", source))
    })?;
    let (refs, expected) = backup_scope(source, refs)?;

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
            let resolved = source.join(path);
            if resolved.is_dir() || resolved.extension().is_none() {
                resolved.join(&bundle_name)
            } else {
                resolved
            }
        }
        None => {
            let dest = git_dir.join("filter-repo");
            crate::artifacts::validate_directory(&dest)?;
            dest.join(&bundle_name)
        }
    };

    // Stream the bundle into a private sibling. Git itself can replace a
    // file supplied as an argument. Never let it open the final destination.
    let resolved = if destination.is_some() {
        let path = path_guard::backup_destination(&bundle_path)?;
        path_guard::protect_backup(source, &path)?;
        if target != source {
            path_guard::protect_backup(target, &path)?;
        }
        path
    } else {
        bundle_path.clone()
    };
    if resolved.symlink_metadata().is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "backup destination already exists",
        ));
    }
    let parent = resolved
        .parent()
        .ok_or_else(|| io::Error::other("missing backup directory"))?;
    fs::create_dir_all(parent)?;
    let pending = tempfile::Builder::new()
        .prefix(".backup-")
        .tempfile_in(parent)?;
    let status = Command::new("git")
        .arg("-C")
        .arg(source)
        .args(["bundle", "create", "-"])
        .args(refs)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .stdout(Stdio::from(pending.reopen()?))
        .stderr(Stdio::null())
        .status()
        .map_err(|e| io::Error::other(format!("failed to run git bundle create: {e}")))?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "git bundle create failed with status {status}"
        )));
    }
    pending.as_file().sync_all()?;
    verify_bundle(source, pending.path(), expected)?;
    pending.persist_noclobber(&resolved).map_err(|e| e.error)?;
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
        let err =
            create_backup(repo.path(), repo.path(), &[], None).expect_err("empty refs should fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("no refs specified"));
    }

    #[test]
    fn create_backup_errors_for_non_git_source() {
        let dir = tempfile::tempdir().expect("create tempdir");
        let err = create_backup(dir.path(), dir.path(), &["--all".into()], None)
            .expect_err("non-git source should fail");
        assert!(
            err.to_string().contains("failed to resolve git dir"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn create_backup_rejects_unknown_refs() {
        let repo = init_repo_with_commit();
        let err = create_backup(
            repo.path(),
            repo.path(),
            &["refs/heads/does-not-exist".into()],
            None,
        )
        .expect_err("invalid refs should fail backup");
        assert!(
            err.to_string().contains("ref validation failed"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn create_backup_bundle_name_uses_numeric_timestamp() {
        let repo = init_repo_with_commit();
        let bundle = create_backup(repo.path(), repo.path(), &["--all".into()], None)
            .expect("backup should succeed");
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
        let bundle = create_backup(
            repo.path(),
            repo.path(),
            &["--all".into()],
            Some(&target_dir),
        )
        .expect("backup should succeed");
        assert!(
            bundle.starts_with(&target_dir),
            "bundle path should be under override directory"
        );
        assert!(bundle.exists(), "bundle should exist: {:?}", bundle);
    }
}
