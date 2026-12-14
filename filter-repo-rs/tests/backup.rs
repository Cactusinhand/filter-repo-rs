use std::fs;
use std::path::{Path, PathBuf};

mod common;
use common::*;

fn find_bundles_in(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .expect("failed to read backup directory")
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("bundle") {
                Some(path)
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn backup_creates_bundle_in_filter_repo_directory() {
    let repo = init_repo();
    run_tool_expect_success(&repo, |o| {
        o.backup = true;
        o.no_data = true;
    });

    let backup_dir = repo.join(".git").join("filter-repo");
    assert!(
        backup_dir.exists(),
        "backup directory should exist at {:?}",
        backup_dir
    );

    let bundles = find_bundles_in(&backup_dir);
    assert!(
        !bundles.is_empty(),
        "expected at least one bundle in {:?}, entries: {:?}",
        backup_dir,
        bundles
    );
}

#[test]
fn backup_respects_directory_override() {
    let repo = init_repo();
    let custom_dir = PathBuf::from("custom-backups");
    run_tool_expect_success(&repo, |o| {
        o.backup = true;
        o.no_data = true;
        o.backup_path = Some(custom_dir.clone());
    });

    let backup_dir = repo.join(&custom_dir);
    assert!(
        backup_dir.exists(),
        "backup directory should exist at {:?}",
        backup_dir
    );

    let bundles = find_bundles_in(&backup_dir);
    assert!(
        !bundles.is_empty(),
        "expected at least one bundle in {:?}, entries: {:?}",
        backup_dir,
        bundles
    );
}

#[test]
fn backup_honors_explicit_file_path() {
    let repo = init_repo();
    let rel_path = PathBuf::from("custom/custom-bundle.bundle");
    let expected_path = repo.join(&rel_path);
    run_tool_expect_success(&repo, |o| {
        o.backup = true;
        o.no_data = true;
        o.backup_path = Some(rel_path.clone());
    });

    assert!(
        expected_path.exists(),
        "expected bundle to exist at {:?}",
        expected_path
    );
}

#[test]
fn invalid_revision_and_backup_failure_stop_before_repository_changes() {
    for (name, flags) in [
        ("revision", vec!["--ref", "refs/heads/missing"]),
        ("backup", vec!["--backup-path", "README.md/blocked.bundle"]),
    ] {
        let repo = init_repo();
        let head = run_git(&repo, &["rev-parse", "HEAD"]).1;
        let mut args = vec!["--force", "--backup"];
        args.extend(flags);
        let (out, log) = run_cli_with_git_spy(&repo, &args);
        assert_eq!(out.status.code(), Some(1), "{name}: {out:?}");
        assert!(out.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains("partially rewritten"), "{stderr}");
        if name == "revision" {
            assert!(stderr.contains("ref validation failed"), "{stderr}");
        }
        let commands = git_commands_for_repo(&repo, &log);
        for command in [
            "bundle",
            "fetch",
            "update-ref",
            "fast-export",
            "fast-import",
        ] {
            assert!(
                find_git_command(&commands, command).is_none(),
                "{name}: {command}"
            );
        }
        assert!(!repo.join(".git/filter-repo/already_ran").exists());
        assert_eq!(run_git(&repo, &["rev-parse", "HEAD"]).1, head);
    }
}

#[test]
fn backup_uses_selected_source_refs_and_success_marker_belongs_to_target() {
    let source = init_repo();
    let target = tempfile::tempdir().unwrap();
    assert_eq!(run_git(target.path(), &["init", "--bare", "--quiet"]).0, 0);
    assert_eq!(run_git(&source, &["branch", "chosen"]).0, 0);
    let path = "bundles/selected.bundle";
    let output = cli_command()
        .current_dir(&source)
        .args([
            "--force",
            "--quiet",
            "--ref",
            "refs/heads/chosen",
            "--backup",
            "--backup-path",
            path,
            "--target",
        ])
        .arg(target.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("Backup bundle saved to "));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("New history written"));
    let (status, heads, err) = run_git(&source, &["bundle", "list-heads", path]);
    assert_eq!(status, 0, "{err}");
    assert_eq!(heads.lines().count(), 1);
    assert!(heads.trim_end().ends_with(" refs/heads/chosen"));
    assert!(!source.join(".git/filter-repo/already_ran").exists());
    assert!(!target.path().join(path).exists());
    assert!(target.path().join("filter-repo/already_ran").is_file());
}
