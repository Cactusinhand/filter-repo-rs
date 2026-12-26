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

fn check_disk_full(pattern: &str, stage: &str, diagnostic: &str) {
    let clone = fresh_clone();
    let repo = clone.path();
    let before = git(repo, &["show-ref", "--head"]);
    let args = [
        "--quiet",
        "--path-rename",
        "drop:moved",
        "--write-report-json",
    ];
    let out = run_cli_with_git_error(repo, &args, pattern, diagnostic);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(stage), "{err}");
    assert!(err.contains("No space left on device"), "{err}");
    assert!(err.contains("Free space"), "{err}");
    assert!(out.stdout.is_empty(), "{out:?}");
    for forbidden in [
        "synthetic-token",
        "synthetic-subject",
        "tmp_pack_",
        "objects/pack",
    ] {
        assert!(!err.contains(forbidden), "{err}");
    }
    assert_eq!(git(repo, &["show-ref", "--head"]), before);
    assert_eq!(git(repo, &["remote"]).trim(), "origin");
    let meta = repo.join(".git/filter-repo");
    for name in [
        "already_ran",
        "commit-map",
        "target-marks",
        "report.json",
        "recovery.json",
    ] {
        assert!(!meta.join(name).exists(), "{name}");
    }
    let retry = cli_command().current_dir(repo).args(args).output().unwrap();
    assert!(retry.status.success(), "{retry:?}");
    assert_eq!(git(repo, &["show", "HEAD:moved"]).trim(), "synthetic-body");
}

#[test]
fn disk_full_before_import_reports_the_stage_without_disclosing_git_output() {
    check_disk_full(
        "init --bare",
        "initializing isolated Git repository",
        "synthetic-token\nerror: unable to write symref for HEAD: No space left on device\n",
    );
}

#[test]
fn disk_full_during_import_survives_a_closed_input_pipe() {
    check_disk_full(
        "fast-import --force",
        "fast-import failed",
        "fatal: sha1 file '/synthetic-token/objects/pack/tmp_pack_abc' write error. Out of diskspace\nsynthetic-subject\n",
    );
}

#[test]
fn backup_disk_full_never_publishes_a_partial_bundle() {
    let clone = fresh_clone();
    let repo = clone.path();
    let before = git(repo, &["show-ref", "--head"]);
    let backup = tempfile::tempdir().unwrap();
    let bundle = backup.path().join("safe.bundle");
    let out = run_cli_with_git_error(
        repo,
        &[
            "--backup",
            "--backup-path",
            bundle.to_str().unwrap(),
            "--path",
            "README.md",
        ],
        "bundle create",
        "fatal: write error: No space left on device\nsynthetic-token\n",
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("bundle create") && err.contains("No space left on device"),
        "{err}"
    );
    assert!(!err.contains("synthetic-token"));
    assert!(!bundle.exists());
    assert_eq!(git(repo, &["show-ref", "--head"]), before);
    assert_eq!(git(repo, &["remote"]).trim(), "origin");
}

#[test]
fn disk_full_in_gc_reports_recovery_after_the_new_refs_are_visible() {
    let clone = fresh_clone();
    let repo = clone.path();
    let out = run_cli_with_git_error(
        repo,
        &["--path-rename", "drop:moved"],
        "gc --prune=now",
        "fatal: unable to write file 'synthetic-token': No space left on device\n",
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    for expected in ["git gc", "No space left on device", "recovery.json"] {
        assert!(err.contains(expected), "{err}");
    }
    assert!(!err.contains("synthetic-token"));
    assert_eq!(git(repo, &["show", "HEAD:moved"]).trim(), "synthetic-body");
    let dir = repo.join(".git/filter-repo");
    assert!(!dir.join("already_ran").exists());
    let journal = fs::read_to_string(dir.join("recovery.json")).unwrap();
    assert!(!journal.contains("synthetic-token"));
    assert!(journal.contains("Cleanup"));
}

#[test]
fn report_preparation_failure_preserves_the_last_complete_preview_or_analysis() {
    for mode in ["--preview-json", "--analyze"] {
        let clone = fresh_clone();
        let repo = clone.path();
        let before = git(repo, &["show-ref", "--head"]);
        let mut destination = repo.join(".git/filter-repo");
        if mode == "--preview-json" {
            destination.push("preview");
        }
        fs::create_dir_all(destination.join("report.json")).unwrap();
        let text = destination.join("report.txt");
        fs::write(&text, b"previous report").unwrap();
        let out = cli_command()
            .current_dir(repo)
            .args([mode, "--write-report", "--write-report-json"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{mode}: {out:?}");
        assert_eq!(fs::read(&text).unwrap(), b"previous report", "{mode}");
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 2);
        assert_eq!(git(repo, &["show-ref", "--head"]), before);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains("report written to"), "{stderr}");
        if mode == "--preview-json" {
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(),
                serde_json::json!({"schema_version": 1, "status": "error", "stage": "preview"})
            );
        }
    }
}

#[test]
fn preview_failure_keeps_repository_text_out_of_json_and_stderr() {
    let clone = fresh_clone();
    let repo = clone.path();
    let before = git(repo, &["show-ref", "--head"]);
    let out = run_cli_with_git_error(
        repo,
        &[
            "--preview-json",
            "--path",
            "drop",
            "--refs",
            "refs/heads/main",
        ],
        "fast-export refs/heads/main",
        "fatal: Unsupported command: synthetic-token: No space left on device\n",
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(),
        serde_json::json!({"schema_version":1,"status":"error","stage":"preview"})
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !err.contains("synthetic-token") && !err.contains("No space left"),
        "{err}"
    );
    assert_eq!(git(repo, &["show-ref", "--head"]), before);
}

#[test]
fn repository_text_cannot_supply_a_disk_failure() {
    let clone = fresh_clone();
    let out = run_cli_with_git_error(
        clone.path(),
        &["--path", "README.md"],
        "fast-import --force",
        "fatal: Unsupported command: error: unable to write symref for HEAD: No space left on device\nfatal: path 'synthetic-token: No space left on device'\n",
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("fast-import failed"), "{err}");
    assert!(
        !err.contains("No space left") && !err.contains("synthetic-token"),
        "{err}"
    );
}

#[test]
fn disk_full_while_locking_a_ref_keeps_the_old_history_and_hides_git_paths() {
    check_disk_full(
        "update-ref --no-deref --stdin",
        "git update-ref",
        "fatal: cannot lock ref 'refs/heads/main': Unable to create '/synthetic-token/main.lock': No space left on device\n",
    );
}

#[test]
fn disk_full_during_origin_removal_keeps_the_recovery_notice_private() {
    let clone = fresh_clone();
    let repo = clone.path();
    let out = run_cli_with_git_error(
        repo,
        &["--path-rename", "drop:moved"],
        "remote rm origin",
        "error: write error: No space left on device\nsynthetic-token\n",
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("git remote rm origin") && err.contains("No space left on device"),
        "{err}"
    );
    assert!(
        err.contains("recovery.json") && !err.contains("synthetic-token"),
        "{err}"
    );
    assert_eq!(git(repo, &["remote"]).trim(), "origin");
    assert!(!repo.join(".git/filter-repo/already_ran").exists());
}

fn live_mark_failure(diagnostic: &str) -> String {
    let clone = fresh_clone();
    let repo = clone.path();
    let parent = git(repo, &["rev-parse", "HEAD"]);
    git(
        repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            &format!("commit {}", parent.trim()),
        ],
    );
    let before = git(repo, &["show-ref", "--head"]);
    let out = run_cli_with_git_error(
        repo,
        &["--force", "--path-rename", "drop:moved"],
        "fast-import --force",
        diagnostic,
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert_eq!(git(repo, &["show-ref", "--head"]), before);
    assert!(!repo.join(".git/filter-repo/already_ran").exists());
    String::from_utf8(out.stderr).unwrap()
}

#[test]
fn disk_full_during_a_live_mark_query_reaches_the_cli() {
    let err = live_mark_failure(
        "fatal: sha1 file 'objects/pack/tmp_pack_mock' write error. Out of diskspace\n",
    );
    assert!(
        err.contains("No space left on device") && err.contains("fast-import"),
        "{err}"
    );
    assert!(!err.contains("tmp_pack_mock"));
}

#[test]
fn importer_exit_during_a_live_mark_query_takes_priority_over_the_closed_pipe() {
    let err = live_mark_failure("fatal: unknown failure in synthetic-token\n");
    assert!(
        err.contains("fast-import failed") && err.contains("128"),
        "{err}"
    );
    assert!(
        !err.contains("synthetic-token") && !err.contains("No space left"),
        "{err}"
    );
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
fn failed_tag_transaction_preserves_the_original_confirmation_gate() {
    let clone = fresh_clone();
    let repo = clone.path();
    let meta = repo.join(".git/filter-repo");
    let before = git(repo, &["show-ref", "--head"]);
    let lock = repo.join(".git/refs/tags/old-1.lock");
    write_file(&meta, "already_ran", "1\n");
    write_file(repo, ".git/refs/tags/old-1.lock", "");
    let failed = cli_command()
        .current_dir(repo)
        .args(["--force", "--tag-rename", "old-:new-"])
        .output()
        .unwrap();
    assert!(!failed.status.success(), "{failed:?}");
    assert!(String::from_utf8_lossy(&failed.stderr).contains("git update-ref"));
    assert_eq!(git(repo, &["show-ref", "--head"]), before);
    assert!(!meta.join("recovery.json").exists());
    assert_eq!(fs::read(meta.join("already_ran")).unwrap(), b"1\n");
    fs::remove_file(lock).unwrap();
    let retry = cli_command()
        .current_dir(repo)
        .args(["--tag-rename", "old-:new-"])
        .output()
        .unwrap();
    assert!(!retry.status.success(), "{retry:?}");
    assert!(String::from_utf8_lossy(&retry.stderr).contains("confirmation"));
    assert_eq!(git(repo, &["show-ref", "--head"]), before);
    assert_eq!(git(repo, &["remote"]).trim(), "origin");
}

#[test]
fn failed_head_switch_restores_the_previous_marker_with_the_refs() {
    let clone = fresh_clone();
    let repo = clone.path();
    let meta = repo.join(".git/filter-repo");
    let branch = git(repo, &["symbolic-ref", "--short", "HEAD"]);
    let before = git(repo, &["show-ref", "--head"]);
    let alias = git(repo, &["symbolic-ref", "refs/remotes/origin/HEAD"]);
    write_file(&meta, "already_ran", "1\n");
    let (out, _) = run_cli_with_git_fault(
        repo,
        &[
            "--force",
            "--branch-rename",
            &format!("{}:next", branch.trim()),
        ],
        "symbolic-ref HEAD refs/heads/next",
        1,
        "",
    );
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("git symbolic-ref HEAD"));
    assert_eq!(git(repo, &["show-ref", "--head"]), before);
    assert_eq!(
        git(repo, &["symbolic-ref", "refs/remotes/origin/HEAD"]),
        alias
    );
    assert_eq!(fs::read(meta.join("already_ran")).unwrap(), b"1\n");
    assert!(!meta.join("recovery.json").exists());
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

    let before = git(repo, &["show-ref", "--head"]);
    let error = run_tool(repo, |options| {
        options.paths.push(b"drop".to_vec());
        options.invert_paths = true;
        options.write_report_json = true;
    })
    .unwrap_err();
    assert_eq!(
        error.application_stage(),
        Some(filter_repo_rs::Stage::PreparePublication)
    );
    assert!(error.to_string().contains("partially rewritten"));
    assert_eq!(git(repo, &["show-ref", "--head"]), before);
    assert!(repo.join("drop").exists());
    assert!(!meta.join("already_ran").exists());
    assert!(!meta.join("recovery.json").exists());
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

#[test]
fn repeated_runs_retire_unused_outputs_and_keep_archived_bytes() {
    let clone = fresh_clone();
    let repo = clone.path();
    let meta = repo.join(".git/filter-repo");
    let out = cli_command()
        .current_dir(repo)
        .args([
            "--tag-rename",
            "old-:new-",
            "--write-report-json",
            "--write-report",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let old: Vec<_> = ["ref-map", "report.json", "report.txt"]
        .into_iter()
        .map(|name| (name, fs::read(meta.join(name)).unwrap()))
        .collect();
    write_file(&meta, "saved.bundle", "untouched");
    let out = cli_command()
        .current_dir(repo)
        .args(["--path-rename", "drop:after"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let archive = fs::read_dir(&meta)
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| entry.file_name().to_string_lossy().starts_with("previous-"))
        .unwrap()
        .path();
    for (name, data) in old {
        assert!(!meta.join(name).exists());
        assert_eq!(fs::read(archive.join(name)).unwrap(), data);
    }
    assert_eq!(fs::read(meta.join("saved.bundle")).unwrap(), b"untouched");
    assert!(meta.join("already_ran").is_file());
    assert!(!meta.join("recovery.json").exists());
}

#[test]
fn failed_required_smudge_restores_refs_and_missing_files_before_maps() {
    let clone = fresh_clone();
    let repo = clone.path();
    let meta = repo.join(".git/filter-repo");
    let before = git(repo, &["show-ref", "--head"]);
    let branch = git(repo, &["symbolic-ref", "HEAD"]);
    let remote = git(repo, &["symbolic-ref", "refs/remotes/origin/HEAD"]);
    let id = git(repo, &["rev-parse", "HEAD"]).trim().to_owned();
    let map = format!("{id} {id}\n");
    write_file(&meta, "commit-map", &map);
    write_file(&meta, "target-marks", "prior");
    write_file(&meta, "report.json", "prior report");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    write_file(&meta, "already_ran", &now.to_string());
    git(repo, &["config", "filter.fixture.required", "true"]);
    git(repo, &["config", "filter.fixture.smudge", "false"]);
    write_file(repo, ".git/info/attributes", "after filter=fixture\n");
    let old_branch = branch.trim().strip_prefix("refs/heads/").unwrap();
    let out = cli_command()
        .current_dir(repo)
        .args([
            "--path-rename",
            "drop:after",
            "--branch-rename",
            &format!("{old_branch}:rewritten"),
            "--write-report-json",
        ])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        err.contains("git reset --hard") && err.contains("recovery.json"),
        "{err}"
    );
    assert!(!err.contains("Recovery incomplete"), "{err}");
    assert_eq!(git(repo, &["show-ref", "--head"]), before);
    assert_eq!(git(repo, &["symbolic-ref", "HEAD"]), branch);
    assert_eq!(
        git(repo, &["symbolic-ref", "refs/remotes/origin/HEAD"]),
        remote
    );
    assert_eq!(git(repo, &["status", "--porcelain"]), "");
    assert_eq!(fs::read(repo.join("drop")).unwrap(), b"synthetic-body");
    assert_eq!(fs::read(meta.join("target-marks")).unwrap(), b"prior");
    assert_eq!(fs::read(meta.join("commit-map")).unwrap(), map.as_bytes());
    assert_eq!(fs::read(meta.join("report.json")).unwrap(), b"prior report");
    assert!(!meta.join("already_ran").exists());
    let record = fs::read(meta.join("recovery.json")).unwrap();
    let journal: serde_json::Value = serde_json::from_slice(&record).unwrap();
    assert_eq!(journal["failed_stage"], "Reset");
    assert_eq!(journal["original_head"], branch.trim());
    assert_eq!(journal["proposed_head"], "refs/heads/rewritten");
    assert_eq!(journal["original_refs"][branch.trim()], id);
    assert!(!String::from_utf8_lossy(&record).contains("synthetic-body"));
    let retry = cli_command()
        .current_dir(repo)
        .arg("--force")
        .output()
        .unwrap();
    assert!(!retry.status.success(), "{retry:?}");
    assert_eq!(fs::read(meta.join("recovery.json")).unwrap(), record);
    assert_eq!(git(repo, &["show-ref", "--head"]), before);
}

#[test]
fn checkout_recovery_stops_if_a_concurrent_ref_appears() {
    let clone = fresh_clone();
    let repo = clone.path();
    let meta = repo.join(".git/filter-repo");
    let before = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["config", "filter.fixture.required", "true"]);
    git(
        repo,
        &[
            "config",
            "filter.fixture.smudge",
            "git update-ref refs/heads/concurrent HEAD && false",
        ],
    );
    write_file(repo, ".git/info/attributes", "after filter=fixture\n");
    let out = cli_command()
        .current_dir(repo)
        .args(["--path-rename", "drop:after"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        err.contains("Recovery incomplete") && err.contains("recovery.json"),
        "{err}"
    );
    let published = git(repo, &["rev-parse", "HEAD"]);
    assert_ne!(published, before);
    assert_eq!(
        git(repo, &["rev-parse", "--verify", "refs/heads/concurrent"]),
        published
    );
    assert!(meta.join("recovery.json").is_file());
    assert!(!meta.join("already_ran").exists());
}

#[test]
fn successful_checkout_cannot_reintroduce_an_excluded_blob_through_a_new_tag() {
    let clone = fresh_clone();
    let repo = clone.path();
    let meta = repo.join(".git/filter-repo");
    let blob = git(repo, &["rev-parse", "HEAD:drop"]);
    let ids = tempfile::NamedTempFile::new().unwrap();
    fs::write(ids.path(), &blob).unwrap();
    write_file(&meta, "already_ran", "1\n");
    write_file(&meta, "target-marks", "prior");
    git(repo, &["config", "filter.fixture.required", "true"]);
    git(
        repo,
        &[
            "config",
            "filter.fixture.smudge",
            &format!("git update-ref refs/tags/concurrent {} && cat", blob.trim()),
        ],
    );
    write_file(repo, ".git/info/attributes", "after filter=fixture\n");
    let (out, invocations) = run_cli_with_git_spy(
        repo,
        &[
            "--force",
            "--sensitive",
            "--no-fetch",
            "--strip-blobs-with-ids",
            ids.path().to_str().unwrap(),
            "--path-rename",
            "README.md:after",
        ],
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        err.contains("published refs or HEAD") && err.contains("recovery.json"),
        "{err}"
    );
    assert_eq!(git(repo, &["rev-parse", "refs/tags/concurrent"]), blob);
    assert!(repo.join("after").is_file());
    assert_eq!(fs::read(meta.join("target-marks")).unwrap(), b"prior");
    assert!(!meta.join("already_ran").exists());
    assert!(meta.join("recovery.json").is_file());
    let commands = git_commands_for_repo(repo, &invocations);
    assert!(find_git_command(&commands, "expire").is_none());
    assert!(find_git_command(&commands, "gc").is_none());
}

#[test]
fn success_marker_does_not_overwrite_a_concurrent_marker() {
    let clone = fresh_clone();
    let repo = clone.path();
    let meta = repo.join(".git/filter-repo");
    git(repo, &["config", "filter.fixture.required", "true"]);
    git(
        repo,
        &[
            "config",
            "filter.fixture.smudge",
            "printf 1234 > .git/filter-repo/already_ran && cat",
        ],
    );
    write_file(repo, ".git/info/attributes", "after filter=fixture\n");
    let out = cli_command()
        .current_dir(repo)
        .args(["--partial", "--path-rename", "drop:after"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(fs::read(meta.join("already_ran")).unwrap(), b"1234");
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(meta.join("recovery.json")).unwrap()).unwrap();
    assert_eq!(record["failed_stage"], "MarkSuccess");
}

#[test]
fn sensitive_rewrite_rechecks_objects_on_the_target_after_gc() {
    let clone = fresh_clone();
    let repo = clone.path();
    let (out, log) = run_cli_in_repo_with_git_spy(
        repo,
        &[
            "--sensitive",
            "--no-fetch",
            "--path",
            "drop",
            "--invert-paths",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let commands = git_commands_for_repo(repo, &log);
    let gc = commands
        .iter()
        .position(|args| args.iter().any(|s| s == "gc"))
        .unwrap();
    let verify = commands
        .iter()
        .rposition(|args| {
            args.windows(3)
                .any(|v| v == ["rev-list", "--objects", "--no-object-names"])
        })
        .expect("missing final reachability check on target");
    assert!(verify > gc);
    assert!(find_git_command(&commands[verify + 1..], "for-each-ref").is_some());
    assert!(find_git_command(&commands[verify + 1..], "symbolic-ref").is_some());
}

#[test]
fn failure_after_cleanup_begins_leaves_a_private_recovery_record() {
    let clone = fresh_clone();
    let repo = clone.path();
    write_file(repo, ".git/filter-repo/already_ran", "1\n");
    let (out, _) = run_cli_with_git_fault(
        repo,
        &["--force", "--path-rename", "drop:after"],
        "reflog expire",
        1,
        "",
    );
    assert!(!out.status.success(), "{out:?}");
    let meta = repo.join(".git/filter-repo");
    let file = meta.join("recovery.json");
    assert!(!meta.join("already_ran").exists());
    let log: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(log["failed_stage"], "Cleanup");
    assert_ne!(log["original_refs"], log["proposed_refs"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
}

#[cfg(unix)]
#[test]
fn hard_linked_old_report_is_rejected_before_changing_refs() {
    let clone = fresh_clone();
    let repo = clone.path();
    let meta = repo.join(".git/filter-repo");
    write_file(&meta, "original", "prior report");
    fs::hard_link(meta.join("original"), meta.join("report.json")).unwrap();
    let commands =
        assert_failed_before_cleanup(repo, &["--path-rename", "drop:after"], "linked artifact");
    assert!(find_git_command(&commands, "reset").is_none());
    for name in ["original", "report.json"] {
        assert_eq!(fs::read(meta.join(name)).unwrap(), b"prior report");
    }
    assert!(!meta.join("recovery.json").exists());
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
