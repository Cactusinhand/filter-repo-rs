mod common;

use common::*;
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
    assert!(repo.join(".git/filter-repo/target-marks").exists());
    assert!(!repo.join(".git/filter-repo/already_ran").exists());
    assert_eq!(git(repo, &["remote"]).trim(), "origin");
    commands
}

#[test]
fn locked_old_tag_fails_after_import_without_reset_cleanup_or_remote_removal() {
    let clone = fresh_clone();
    let repo = clone.path();
    write_file(repo, ".git/refs/tags/old-1.lock", "");
    let commands = assert_failed_before_cleanup(
        repo,
        &[
            "--tag-rename",
            "old-:new-",
            "--invert-paths",
            "--path",
            "drop",
        ],
        "git update-ref",
    );

    assert!(find_git_command(&commands, "update-ref").is_some());
    assert!(find_git_command(&commands, "reset").is_none());
    assert!(find_git_command(&commands, "rm").is_none());
    assert!(repo.join("drop").exists());
    // The importer made changes before deleting the old tag failed.
    assert_eq!(
        git(repo, &["tag"]).lines().collect::<Vec<_>>(),
        ["new-1", "old-1"]
    );
}

#[test]
fn failed_origin_removal_is_fatal_and_never_prints_the_remote_url() {
    let clone = fresh_clone();
    let repo = clone.path();
    git(repo, &["remote", "set-url", "origin", "/synthetic-token"]);
    write_file(repo, ".git/config.lock", "");
    let commands = assert_failed_before_cleanup(repo, &[], "git remote rm origin");
    assert!(find_git_command(&commands, "rm").is_some());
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
    assert!(find_git_command(&commands, "reset").is_some());
    assert!(find_git_command(&commands, "rm").is_none());
    assert!(repo.join("drop").exists());
}
