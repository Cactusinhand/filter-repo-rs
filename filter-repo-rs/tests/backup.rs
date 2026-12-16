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

#[test]
fn a_preexisting_backup_is_never_replaced_even_with_force() {
    let repo = init_repo();
    let old = run_git(&repo, &["show-ref", "--head"]).1;
    std::fs::write(repo.join("archive.bundle"), "previous backup").unwrap();
    let out = cli_command()
        .current_dir(&repo)
        .args([
            "--force",
            "--backup",
            "--backup-path",
            "archive.bundle",
            "--path-rename",
            "README.md:new",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(run_git(&repo, &["show-ref", "--head"]).1, old);
    assert_eq!(
        std::fs::read(repo.join("archive.bundle")).unwrap(),
        b"previous backup"
    );
}

#[test]
fn broken_bundle_output_is_not_announced_or_published() {
    for (command, no_payload) in [
        ("bundle create", true),
        ("bundle create", false),
        ("bundle list-heads", false),
    ] {
        let repo = init_repo();
        let old = run_git(&repo, &["show-ref", "--head"]).1;
        // A header without a pack passes Git's ordinary bundle verify.
        let header = format!("# v2 git bundle\n{old}\n");
        let reply = if no_payload { header.as_str() } else { "" };
        let (out, _) = run_cli_with_git_fault(
            &repo,
            &[
                "--force",
                "--backup",
                "--backup-path",
                "archive.bundle",
                "--path-rename",
                "README.md:new",
            ],
            command,
            0,
            reply,
        );
        assert!(!out.status.success(), "{command}: {out:?}");
        assert!(!repo.join("archive.bundle").exists());
        assert!(out.stdout.is_empty());
        assert_eq!(run_git(&repo, &["show-ref", "--head"]).1, old);
        assert!(!fs::read_dir(&repo).unwrap().any(|f| f
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".backup-")));
    }
}

fn assert_backup_rejected(repo: &Path, destination: &Path) {
    let before = run_git(repo, &["show-ref", "--head"]).1;
    let out = cli_command()
        .current_dir(repo)
        .args([
            "--force",
            "--path-rename",
            "README.md:renamed",
            "--backup",
            "--backup-path",
        ])
        .arg(destination)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).is_empty(), "{out:?}");
    assert_eq!(run_git(repo, &["show-ref", "--head"]).1, before);
    assert!(!repo.join(".git/filter-repo/already_ran").exists());
}

#[test]
fn backup_rejects_reserved_git_destinations_before_creating_directories() {
    for path in [
        ".git/refs/heads/new/old.bundle",
        ".git/hooks/custom/run.bundle",
        ".git/objects/../refs/new/old.bundle",
        ".git/filter-repo/report.json",
    ] {
        let repo = init_repo();
        let dest = repo.join(path);
        assert_backup_rejected(&repo, &dest);
        assert!(!dest.exists());
        assert!(!dest.parent().unwrap().exists());
    }
}

#[cfg(unix)]
#[test]
fn backup_rejects_linked_parents_before_creating_directories() {
    use std::os::unix::fs::symlink;
    let outside = tempfile::tempdir().unwrap();
    let repo = init_repo();
    symlink(outside.path(), repo.join("link")).unwrap();
    for path in ["link/deeper/old.bundle", "link"] {
        assert_backup_rejected(&repo, Path::new(path));
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }
}

#[test]
fn backup_protects_bare_target_ref_storage_and_still_allows_custom_bundle_directory() {
    let repo = init_repo();
    let target = tempfile::tempdir().unwrap();
    assert_eq!(run_git(target.path(), &["init", "--bare", "--quiet"]).0, 0);
    let backup = |relative: &str| {
        cli_command()
            .current_dir(&repo)
            .args(["--force", "--target"])
            .arg(target.path())
            .args(["--backup", "--backup-path"])
            .arg(target.path().join(relative))
            .output()
            .unwrap()
    };
    for name in [
        "refs/heads/wrong/old.bundle",
        "config.lock",
        "shallow/archive.bundle",
        "packed-refs/archive.bundle",
    ] {
        let out = backup(name);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(!target.path().join(name).exists());
        assert!(!target.path().join("refs/heads/wrong").exists());
        assert!(!target.path().join("shallow").exists());
        assert!(!target.path().join("filter-repo/already_ran").exists());
    }
    let out = backup("archives/saved.bak");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        run_git(target.path(), &["bundle", "verify", "archives/saved.bak"]).0,
        0
    );
}

#[test]
fn shallow_source_cannot_claim_a_standalone_backup_even_when_forced() {
    let repo = init_repo();
    assert_eq!(
        run_git(&repo, &["commit", "-qm", "second", "--allow-empty"]).0,
        0
    );
    let temp = tempfile::tempdir().unwrap();
    let shallow = temp.path().join("shallow");
    let (code, _, err) = run_git(
        &repo,
        &[
            "clone",
            "--no-local",
            "--depth=1",
            ".",
            shallow.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    let before = run_git(&shallow, &["show-ref", "--head"]).1;
    let out = cli_command()
        .current_dir(&shallow)
        .args([
            "--force",
            "--partial",
            "--backup",
            "--backup-path",
            "old.bundle",
            "--path-rename",
            "README.md:new",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("shallow"),
        "{out:?}"
    );
    assert!(out.stdout.is_empty());
    assert!(!shallow.join("old.bundle").exists());
    assert_eq!(run_git(&shallow, &["show-ref", "--head"]).1, before);
}

#[test]
fn backup_restores_full_named_branch_for_head_and_revision_range() {
    for rev in ["HEAD", "HEAD~1..HEAD"] {
        let repo = init_repo();
        write_file(&repo, "another", "contents");
        assert_eq!(run_git(&repo, &["add", "another"]).0, 0);
        assert_eq!(run_git(&repo, &["commit", "-qm", "second"]).0, 0);
        let name = run_git(&repo, &["symbolic-ref", "HEAD"]).1;
        let before = run_git(&repo, &["rev-parse", "HEAD"]).1;
        let outside = tempfile::tempdir().unwrap();
        let bundle = outside.path().join("before.bundle");
        let out = cli_command()
            .current_dir(&repo)
            .args(["--force", "--ref", rev, "--backup", "--backup-path"])
            .arg(&bundle)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let (code, _, err) = run_git(
            outside.path(),
            &["clone", "--mirror", "before.bundle", "restored.git"],
        );
        assert_eq!(code, 0, "{err}");
        let restored = outside.path().join("restored.git");
        assert_eq!(run_git(&restored, &["rev-parse", name.trim()]).1, before);
        assert_eq!(
            run_git(&restored, &["rev-list", "--count", "--all"])
                .1
                .trim(),
            "2"
        );
        assert_eq!(run_git(&restored, &["fsck", "--full"]).0, 0);
    }
}
