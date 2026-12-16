mod common;

use common::*;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn git(repo: &Path, args: &[&str]) -> String {
    let (code, stdout, stderr) = run_git(repo, args);
    assert_eq!(code, 0, "git {args:?}: {stderr}");
    stdout
}

fn fresh_clone() -> TempDir {
    let source = init_repo();
    write_file(&source, "drop", "synthetic-body");
    git(&source, &["add", "drop"]);
    git(&source, &["commit", "-qm", "synthetic-subject"]);
    git(&source, &["tag", "old-1"]);
    let dest = tempfile::tempdir().unwrap();
    git(
        &source,
        &[
            "clone",
            "--no-local",
            "-q",
            ".",
            dest.path().to_str().unwrap(),
        ],
    );
    dest
}

fn assert_failed_before_cleanup(repo: &Path, args: &[&str], stage: &str) -> Vec<Vec<String>> {
    let before = git(repo, &["show-ref", "--head"]);
    let head = git(repo, &["symbolic-ref", "HEAD"]);
    let meta = repo.join(".git/filter-repo");
    fs::create_dir_all(&meta).unwrap();
    fs::write(meta.join("target-marks"), "previous marks").unwrap();
    let prior_map = fs::read(meta.join("commit-map")).ok();
    let (out, invocations) = run_cli_with_git_spy(repo, args);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(stage), "{stderr}");
    assert!(stderr.contains("partial"), "{stderr}");
    for message in [
        "New history written",
        "synthetic-subject",
        "synthetic-body",
        "synthetic-token",
    ] {
        assert!(!stderr.contains(message), "{stderr}");
        assert!(!String::from_utf8_lossy(&out.stdout).contains(message));
    }
    let commands = git_commands_for_repo(repo, &invocations);
    assert!(find_git_command(&commands, "fast-import").is_some());
    assert!(find_git_command(&commands, "gc").is_none());
    assert!(find_git_command(&commands, "expire").is_none());
    assert_eq!(git(repo, &["show-ref", "--head"]), before);
    assert_eq!(git(repo, &["symbolic-ref", "HEAD"]), head);
    assert_eq!(
        fs::read(meta.join("target-marks")).unwrap(),
        b"previous marks"
    );
    assert_eq!(fs::read(meta.join("commit-map")).ok(), prior_map);
    assert!(!meta.join("already_ran").exists());
    assert!(!fs::read_dir(meta).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".import-")));
    assert_eq!(git(repo, &["remote"]).trim(), "origin");
    commands
}

#[test]
fn locked_old_tag_fails_after_import_without_reset_cleanup_or_remote_removal() {
    let clone = fresh_clone();
    let repo = clone.path();
    write_file(repo, ".git/refs/tags/old-1.lock", "");
    let meta = repo.join(".git/filter-repo");
    let tip = git(repo, &["rev-parse", "HEAD"]);
    let id = tip.trim();
    write_file(&meta, "commit-map", &format!("{id} {id}\n"));
    write_file(&meta, "ref-map", "previous refs");
    write_file(&meta, "report.json", "previous report");
    let commands = assert_failed_before_cleanup(
        repo,
        &[
            "--tag-rename",
            "old-:new-",
            "--invert-paths",
            "--path",
            "drop",
            "--write-report-json",
        ],
        "git update-ref",
    );

    assert!(find_git_command(&commands, "update-ref").is_some());
    assert!(find_git_command(&commands, "reset").is_none());
    assert!(find_git_command(&commands, "rm").is_none());
    assert!(repo.join("drop").exists());
    assert_eq!(git(repo, &["tag"]).trim(), "old-1");
    assert_eq!(fs::read(meta.join("ref-map")).unwrap(), b"previous refs");
    assert_eq!(
        fs::read(meta.join("report.json")).unwrap(),
        b"previous report"
    );
}

#[test]
fn failed_origin_removal_is_fatal_and_never_prints_the_remote_url() {
    let clone = fresh_clone();
    let repo = clone.path();
    git(repo, &["remote", "set-url", "origin", "/synthetic-token"]);
    write_file(repo, ".git/config.lock", "");
    let commands = assert_failed_before_cleanup(
        repo,
        &["--invert-paths", "--path", "drop"],
        "git remote rm origin",
    );
    assert!(find_git_command(&commands, "rm").is_none());
    assert!(find_git_command(&commands, "reset").is_none());
    assert!(repo.join("drop").exists());
}

#[test]
fn locked_index_makes_required_worktree_reset_fail() {
    let clone = fresh_clone();
    let repo = clone.path();
    write_file(repo, ".git/index.lock", "");
    let commands = assert_failed_before_cleanup(
        repo,
        &["--invert-paths", "--path", "drop"],
        "git reset --hard",
    );
    assert!(find_git_command(&commands, "reset").is_none());
    assert!(find_git_command(&commands, "rm").is_none());
    assert!(repo.join("drop").exists());
}

#[test]
fn map_write_failure_stops_before_reset_and_reports() {
    let clone = fresh_clone();
    let repo = clone.path();
    // Occupy the output path with a directory, independently of user permissions.
    let meta = repo.join(".git/filter-repo");
    std::fs::create_dir_all(meta.join("ref-map")).unwrap();
    let commands = assert_failed_before_cleanup(
        repo,
        &[
            "--tag-rename",
            "old-:new-",
            "--invert-paths",
            "--path",
            "drop",
            "--write-report-json",
        ],
        "ref-map",
    );
    assert!(find_git_command(&commands, "reset").is_none());
    assert!(find_git_command(&commands, "rm").is_none());
    assert!(!meta.join("report.json").exists());
    assert!(repo.join("drop").exists());
    assert_eq!(git(repo, &["tag"]).trim(), "old-1");
}

#[test]
fn blocked_report_preserves_refs_maps_and_checkout() {
    let clone = fresh_clone();
    let repo = clone.path();
    let meta = repo.join(".git/filter-repo");
    std::fs::create_dir_all(meta.join("report.json")).unwrap();
    let commands = assert_failed_before_cleanup(
        repo,
        &["--invert-paths", "--path", "drop", "--write-report-json"],
        "report.json",
    );
    assert!(find_git_command(&commands, "reset").is_none());
    assert!(find_git_command(&commands, "rm").is_none());
    assert!(repo.join("drop").exists());
}

#[test]
fn unused_destinations_and_locks_do_not_block_publication_or_preview() {
    let clone = fresh_clone();
    let repo = clone.path();
    let meta = repo.join(".git/filter-repo");
    for name in ["report.json", "ref-map", "windows-path-report.txt"] {
        fs::create_dir_all(meta.join(name)).unwrap();
    }
    for lock in [".git/index.lock", ".git/config.lock"] {
        write_file(repo, lock, "");
    }
    for args in [
        &["--dry-run", "--write-report-json"][..],
        &["--partial", "--no-reset", "--debug-mode"][..],
    ] {
        let out = cli_command().current_dir(repo).args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    assert!(meta.join("preview/report.json").is_file());
    assert!(meta.join("commit-map").is_file());
    assert_eq!(git(repo, &["remote"]).trim(), "origin");
}

#[cfg(unix)]
#[test]
fn linked_outputs_cannot_redirect_writes_or_leave_changed_refs() {
    use std::os::unix::fs::symlink;
    for name in ["report.txt", "report.json", "ref-map"] {
        let clone = fresh_clone();
        let repo = clone.path();
        let external = tempfile::tempdir().unwrap();
        let sentinel = external.path().join("existing");
        fs::write(&sentinel, b"prior data").unwrap();
        let meta = repo.join(".git/filter-repo");
        fs::create_dir_all(&meta).unwrap();
        symlink(&sentinel, meta.join(name)).unwrap();
        let commands = assert_failed_before_cleanup(
            repo,
            &[
                "--tag-rename",
                "old-:new-",
                "--write-report",
                "--write-report-json",
            ],
            name,
        );
        assert!(find_git_command(&commands, "reset").is_none());
        assert_eq!(fs::read(&sentinel).unwrap(), b"prior data");
        assert!(!meta.join("report.txt").is_file() || name == "report.txt");
    }
}

#[cfg(unix)]
#[test]
fn replaced_reports_and_debug_dumps_are_private_even_if_prior_files_were_public() {
    use std::os::unix::fs::PermissionsExt;
    let clone = fresh_clone();
    let repo = clone.path();
    let meta = repo.join(".git/filter-repo");
    let names = [
        "target-marks",
        "report.txt",
        "report.json",
        "debug/fast-export.original",
        "debug/fast-export.filtered",
    ];
    for name in names {
        write_file(&meta, name, "old");
        fs::set_permissions(meta.join(name), fs::Permissions::from_mode(0o644)).unwrap();
    }
    let out = cli_command()
        .current_dir(repo)
        .args(["--write-report", "--write-report-json", "--dump-streams"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    for name in names {
        let path = meta.join(name);
        assert_ne!(fs::read(&path).unwrap(), b"old");
        assert_eq!(
            path.metadata().unwrap().permissions().mode() & 0o077,
            0,
            "{name}"
        );
    }
}
