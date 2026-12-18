//! Collision and checkout safety must hold even with --force.
#[allow(dead_code)]
mod common;

use common::{cli_command, run_git, write_file};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn git(repo: &Path, args: &[&str]) -> String {
    let (code, stdout, err) = run_git(repo, args);
    assert_eq!(code, 0, "{args:?} {err}");
    stdout.trim_end().to_owned()
}

fn setup() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q"]);
    git(repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(repo, &["config", "user.name", "Test"]);
    git(repo, &["config", "user.email", "test@example.org"]);
    write_file(repo, ".gitignore", "ignored*\n");
    write_file(repo, "src/a", "kept");
    commit(repo, "initial");
    dir
}

fn commit(repo: &Path, msg: &str) {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "--no-gpg-sign", "-qm", msg]);
}

fn reject(repo: &Path, args: &[&str]) {
    let before = git(repo, &["show-ref", "--head"]);
    let out = cli_command().current_dir(repo).args(args).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
    assert!(
        stderr.contains("path") && (stderr.contains("conflict") || stderr.contains("overwrite")),
        "{stderr}"
    );
    assert!(!stderr.contains("New history written"));
    assert_eq!(before, git(repo, &["show-ref", "--head"]));
    assert!(!repo.join(".git/filter-repo/already_ran").exists());
    if args.contains(&"--preview-json") {
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["status"],
            "error"
        );
    }
}

fn accept(repo: &Path, args: &[&str]) {
    let out = cli_command().current_dir(repo).args(args).output().unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn same_target_paths_fail_during_preview_and_before_publication() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "dst/a", "other");
    commit(repo, "second");
    for mode in ["--preview-json", "--force"] {
        reject(repo, &[mode, "--path-rename", "src/:dst/"]);
    }
    assert_eq!(git(repo, &["show", "HEAD:dst/a"]), "other");
}

#[test]
fn distinct_sources_added_together_cannot_be_folded_into_one_destination() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "left", "one");
    write_file(repo, "right", "two");
    commit(repo, "pair");
    reject(
        repo,
        &[
            "--force",
            "--path-rename",
            "left:out",
            "--path-rename",
            "right:out",
        ],
    );
}

#[test]
fn directory_file_collisions_are_checked_in_both_directions() {
    for path in ["dst", "dst/a/sub"] {
        let dir = setup();
        let repo = dir.path();
        write_file(repo, path, "other");
        commit(repo, "later");
        reject(repo, &["--force", "--path-rename", "src/:dst/"]);
    }
}

#[test]
fn old_path_can_be_reused_after_removal() {
    let dir = setup();
    let repo = dir.path();
    fs::remove_file(repo.join("src/a")).unwrap();
    commit(repo, "remove");
    write_file(repo, "dst/a", "new owner");
    commit(repo, "add");
    accept(repo, &["--force", "--path-rename", "src/:dst/"]);
    assert_eq!(git(repo, &["show", "HEAD:dst/a"]), "new owner");
    assert_eq!(git(repo, &["show", "HEAD~2:dst/a"]), "kept");
}

#[test]
fn disjoint_branch_snapshots_do_not_collide() {
    let dir = setup();
    let repo = dir.path();
    git(repo, &["branch", "side"]);
    fs::remove_file(repo.join("src/a")).unwrap();
    write_file(repo, "dst/a", "other");
    commit(repo, "different owner");
    git(repo, &["checkout", "-q", "side"]);
    write_file(repo, "src/a", "updated");
    commit(repo, "side");
    accept(repo, &["--force", "--path-rename", "src/:dst/"]);
    assert_eq!(git(repo, &["show", "main:dst/a"]), "other");
    assert_eq!(git(repo, &["show", "side:dst/a"]), "updated");
}

#[test]
fn suppressed_update_cannot_delete_a_different_owner() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "dst/a", &"x".repeat(1000));
    commit(repo, "would delete existing file");
    reject(
        repo,
        &[
            "--force",
            "--path-rename",
            "src/:dst/",
            "--max-blob-size",
            "100",
        ],
    );
}

#[test]
fn ignored_checkout_files_and_directories_are_never_overwritten() {
    for (local, target) in [
        ("ignored", "ignored"),
        ("ignored/x", "ignored"),
        ("ignored", "ignored/y"),
    ] {
        let dir = setup();
        let repo = dir.path();
        write_file(repo, local, "local only");
        reject(repo, &["--path-rename", &format!("src/a:{target}")]);
        assert_eq!(fs::read(repo.join(local)).unwrap(), b"local only");
    }
}

#[test]
fn force_cannot_overwrite_an_untracked_destination_or_backup() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "local", "local only");
    reject(repo, &["--force", "--path-rename", "src/a:local"]);
    assert_eq!(fs::read(repo.join("local")).unwrap(), b"local only");
    reject(
        repo,
        &[
            "--force",
            "--backup",
            "--backup-path",
            "saved.bundle",
            "--path-rename",
            "src/a:saved.bundle",
        ],
    );
    if repo.join("saved.bundle").exists() {
        git(repo, &["bundle", "verify", "saved.bundle"]);
    }
}

#[test]
fn deleted_tracked_file_cannot_be_selected_as_backup_destination() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "deleted.bundle", "tracked");
    commit(repo, "add tracked file");
    fs::remove_file(repo.join("deleted.bundle")).unwrap();
    reject(
        repo,
        &[
            "--force",
            "--backup",
            "--backup-path",
            "deleted.bundle",
            "--path-rename",
            "src/:dst/",
        ],
    );
    assert!(!repo.join("deleted.bundle").exists());
}

#[test]
fn unrelated_untracked_files_are_preserved() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "dst/stray", "local");
    accept(repo, &["--force", "--path-rename", "src/:dst/"]);
    assert_eq!(fs::read(repo.join("dst/stray")).unwrap(), b"local");
    assert_eq!(git(repo, &["show", "HEAD:dst/a"]), "kept");
}

#[test]
fn missing_or_truncated_path_inventories_block_publication() {
    for (command, code, stdout) in [
        ("ls-files --others --full-name", 1, ""),
        ("ls-tree --full-tree", 0, "truncated"),
    ] {
        let dir = setup();
        let repo = dir.path();
        write_file(repo, "ignored", "local");
        let before = git(repo, &["show-ref", "--head"]);
        let (out, _) = common::run_cli_with_git_fault(
            repo,
            &["--force", "--path-rename", "src/:dst/"],
            command,
            code,
            stdout,
        );
        assert!(!out.status.success(), "{command} {out:?}");
        assert_eq!(git(repo, &["show-ref", "--head"]), before);
        assert_eq!(fs::read(repo.join("ignored")).unwrap(), b"local");
        assert!(!repo.join(".git/filter-repo/already_ran").exists());
    }
}

#[test]
fn excluded_parent_destinations_are_still_occupied_on_range_rewrites() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "dst/a", "old owner");
    commit(repo, "base");
    write_file(repo, "src/a", "new owner");
    commit(repo, "change");
    reject(
        repo,
        &[
            "--force",
            "--refs",
            "HEAD^..refs/heads/main",
            "--path-rename",
            "src/:dst/",
        ],
    );
}

#[test]
fn a_filtered_out_owner_does_not_reserve_its_destination() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "dst/a", "other");
    commit(repo, "unselected");
    accept(
        repo,
        &[
            "--force",
            "--path-regex",
            "^dst/",
            "--invert-paths",
            "--path-rename",
            "src/:dst/",
        ],
    );
    assert_eq!(git(repo, &["show", "HEAD:dst/a"]), "kept");
}

#[test]
fn empty_file_destinations_are_rejected_during_preview() {
    let dir = setup();
    let repo = dir.path();
    let out = cli_command()
        .current_dir(repo)
        .args(["--preview-json", "--path-rename", "src/a:"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("path"));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["status"],
        "error"
    );
}

#[test]
fn unicode_aliases_cannot_destroy_ignored_files_or_the_new_backup() {
    for (local, dest) in [
        ("ignored-Straße.txt", "ignored-strasse.txt"),
        ("ignored-Σ.txt", "ignored-ς.txt"),
        ("ignored-µ.txt", "ignored-μ.txt"),
        ("ignored-ſ.txt", "ignored-s.txt"),
    ] {
        let dir = setup();
        let repo = dir.path();
        git(repo, &["config", "core.ignorecase", "true"]);
        write_file(repo, local, "local only");
        reject(
            repo,
            &["--force", "--path-rename", &format!("src/a:{dest}")],
        );
        assert_eq!(fs::read(repo.join(local)).unwrap(), b"local only");
    }
    let dir = setup();
    let repo = dir.path();
    git(repo, &["config", "core.ignorecase", "true"]);
    reject(
        repo,
        &[
            "--force",
            "--backup",
            "--backup-path",
            "Straße.bundle",
            "--path-rename",
            "src/a:strasse.bundle",
        ],
    );
    git(repo, &["bundle", "verify", "Straße.bundle"]);
}

#[test]
fn moving_to_a_case_insensitive_volume_cannot_disable_local_checks() {
    let dir = setup();
    let repo = dir.path();
    if !repo.join(".git/head").exists() {
        return;
    }
    git(repo, &["config", "core.ignorecase", "false"]);
    write_file(repo, "ignored-LOCAL", "local only");
    reject(repo, &["--force", "--path-rename", "src/a:ignored-local"]);
    assert_eq!(fs::read(repo.join("ignored-LOCAL")).unwrap(), b"local only");
}

#[test]
fn a_case_insensitive_checkout_cannot_publish_filenames_that_alias() {
    let dir = setup();
    let repo = dir.path();
    git(repo, &["config", "core.ignorecase", "true"]);
    write_file(repo, "dst/a", "already tracked");
    commit(repo, "second");
    reject(repo, &["--force", "--path-rename", "src/:DST/"]);
}

#[test]
fn a_precomposing_checkout_cannot_publish_unicode_aliases() {
    let dir = setup();
    let repo = dir.path();
    git(repo, &["config", "core.precomposeunicode", "true"]);
    write_file(repo, "dst/é", "already tracked");
    commit(repo, "second");
    reject(repo, &["--force", "--path-rename", "src/a:dst/e\u{301}"]);
}

#[test]
fn filesystem_name_equivalence_is_only_required_for_the_checkout() {
    let dir = setup();
    let repo = dir.path();
    git(repo, &["config", "core.ignorecase", "true"]);
    git(repo, &["checkout", "-qb", "other"]);
    write_file(repo, "dst/a", "other");
    commit(repo, "other branch");
    git(repo, &["checkout", "-q", "main"]);
    accept(repo, &["--force", "--path-rename", "src/:DST/"]);
    assert_eq!(git(repo, &["show", "main:DST/a"]), "kept");
    assert_eq!(git(repo, &["show", "other:DST/a"]), "kept");
    assert_eq!(git(repo, &["show", "other:dst/a"]), "other");
}

#[cfg(unix)]
#[test]
fn control_byte_sanitization_cannot_overwrite_an_underscore_path() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "x_a", "tracked");
    write_file(repo, "x\ta", "other");
    commit(repo, "unsafe paths");
    reject(repo, &["--force", "--path-rename", ":prefix/"]);
}

#[test]
fn merge_cannot_introduce_a_second_owner_of_an_unchanged_first_parent_path() {
    let dir = setup();
    let repo = dir.path();
    git(repo, &["branch", "other"]);
    write_file(repo, "left", "left");
    commit(repo, "left");
    git(repo, &["checkout", "-q", "other"]);
    write_file(repo, "right", "right");
    commit(repo, "right");
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "--no-ff", "-qm", "merge", "other"]);
    reject(repo, &["--force", "--path-rename", "right:left"]);
}
