mod common;
use common::*;

fn has_arg(cmd: &[String], needle: &str) -> bool {
    cmd.iter().any(|a| a == needle)
}

#[test]
fn early_untracked_fails_fast_and_skips_heavy_scans() {
    let repo = init_repo();
    // Create an untracked file
    write_file(&repo, "rs.txt", "x");

    // Run CLI with git-spy to capture invocations
    let (out, inv) = run_cli_with_git_spy(&repo, &["--max-blob-size", "1024", "--write-report"]);
    assert!(
        !out.status.success(),
        "expected preflight to fail on untracked files"
    );

    // Ensure we did not run heavy ref/reflog scans before failing
    let cmds = git_commands_for_repo(&repo, &inv);
    let ran_show_ref = cmds
        .iter()
        .any(|c| has_arg(c, "show-ref") || has_arg(c, "for-each-ref"));
    let ran_reflog = cmds.iter().any(|c| c.iter().any(|a| a == "reflog"));
    assert!(
        !ran_show_ref && !ran_reflog,
        "heavy scans should be skipped on early failure: {:?}",
        cmds
    );
}

#[test]
fn early_dirty_fails_fast() {
    let repo = init_repo();
    // Make unstaged modification
    write_file(&repo, "README.md", "dirty");

    let (out, inv) = run_cli_with_git_spy(&repo, &[]);
    assert!(
        !out.status.success(),
        "expected preflight to fail on unstaged changes"
    );
    let cmds = git_commands_for_repo(&repo, &inv);
    let ran_show_ref = cmds.iter().any(|c| c.iter().any(|a| a == "show-ref"));
    assert!(!ran_show_ref, "should fail before ref scans: {:?}", cmds);
}

#[test]
fn failed_untracked_query_never_overwrites_a_local_file() {
    let repo = init_repo();
    let before = run_git(&repo, &["show-ref", "--head"]).1;
    write_file(&repo, "renamed.txt", "local only");
    let (out, log) = run_cli_with_git_fault(
        &repo,
        &["--path-rename", "README.md:renamed.txt"],
        "ls-files -o",
        128,
        "",
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("untracked"), "{stderr}");
    assert_eq!(
        std::fs::read(repo.join("renamed.txt")).unwrap(),
        b"local only"
    );
    assert_eq!(run_git(&repo, &["show-ref", "--head"]).1, before);
    assert!(!repo.join(".git/filter-repo/already_ran").exists());
    let commands = git_commands_for_repo(&repo, &log);
    assert!(find_git_command(&commands, "fast-import").is_none());
}

fn assert_aborted_query(pattern: &str, code: i32, stdout: &str, hint: &str) {
    let repo = init_repo();
    let before = run_git(&repo, &["show-ref", "--head"]).1;
    let (out, log) = run_cli_with_git_fault(
        &repo,
        &["--backup", "--path-rename", "README.md:new.md"],
        pattern,
        code,
        stdout,
    );
    let commands = git_commands_for_repo(&repo, &log);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        commands.iter().any(|c| c.join(" ").contains(pattern)),
        "{pattern} not exercised: {commands:?}"
    );
    assert_eq!(out.status.code(), Some(1), "{pattern}: {stderr}");
    assert!(
        stderr.to_ascii_lowercase().contains(hint),
        "{pattern}: {stderr}"
    );
    assert!(!stderr.contains("partially rewritten"), "{stderr}");
    assert!(!stderr.contains("New history written"));
    for stage in [
        "bundle",
        "update-ref",
        "fast-export",
        "fast-import",
        "reset",
        "gc",
    ] {
        assert!(
            find_git_command(&commands, stage).is_none(),
            "{pattern}: {stage}"
        );
    }
    assert_eq!(run_git(&repo, &["show-ref", "--head"]).1, before);
    assert!(!repo.join(".git/filter-repo").exists());
    assert_eq!(std::fs::read(repo.join("README.md")).unwrap(), b"hello");
}

#[test]
fn stash_probe_distinguishes_absence_from_git_failure() {
    assert_aborted_query("rev-parse --verify --quiet refs/stash", 128, "", "stash");
}

#[test]
fn failed_worktree_list_cannot_look_like_a_single_checkout() {
    assert_aborted_query("worktree list", 128, "", "worktree");
}

#[test]
fn failed_remote_inventory_is_not_an_empty_remote_list() {
    assert_aborted_query("remote", 128, "", "remote");
}

#[test]
fn failed_reflog_query_cannot_mask_an_existing_log() {
    assert_aborted_query("reflog show", 128, "", "reflog");
}

#[test]
fn empty_worktree_inventory_is_not_a_successful_check() {
    assert_aborted_query("worktree list", 0, "", "worktree");
}

#[test]
fn malformed_freshness_data_cannot_pass_by_defaulting_to_zero() {
    assert_aborted_query(
        "count-objects -v",
        0,
        "count: bad\npacks: 0\n",
        "count-objects",
    );
    assert_aborted_query("count-objects -v", 0, "count: 10\n", "count-objects");
}

#[test]
fn invalid_repository_kind_is_not_a_non_bare_repository() {
    assert_aborted_query("rev-parse --is-bare-repository", 0, "unknown\n", "bare");
}

#[test]
fn malformed_ref_inventory_stops_before_backup() {
    assert_aborted_query("for-each-ref", 0, "refs/heads/topic\n", "for-each-ref");
}

#[test]
fn malformed_reflog_hash_cannot_prove_freshness() {
    assert_aborted_query("reflog show", 0, "not-an-object-id\n", "reflog");
}

#[cfg(unix)]
#[test]
fn untracked_whitespace_filename_is_not_discarded() {
    let repo = init_repo();
    write_file(&repo, "   ", "local");
    let (out, _) = run_cli_with_git_spy(&repo, &[]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("Untracked files"));
    assert!(!repo.join(".git/filter-repo/already_ran").exists());
}

#[test]
fn invalid_boolean_config_is_not_a_missing_key() {
    assert_aborted_query(
        "config --get --bool core.ignorecase",
        0,
        "invalid\n",
        "config",
    );
}

#[test]
fn invalid_repository_metadata_is_not_an_absent_directory() {
    for rel in ["logs/refs", "refs/replace"] {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        assert_eq!(run_git(repo, &["init", "--quiet"]).0, 0);
        let path = repo.join(".git").join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "not a directory").unwrap();
        let result = match rel {
            "logs/refs" => filter_repo_rs::gitutil::list_all_reflogs(repo).map(|_| ()),
            _ => filter_repo_rs::gitutil::get_replace_refs(repo).map(|_| ()),
        };
        assert!(result.is_err(), "invalid metadata at {rel} was ignored");
    }
}

#[test]
fn fresh_bare_clone_checks_refs_and_skips_only_worktree_operations() {
    let source = init_repo();
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("mirror.git");
    assert_eq!(
        run_git(
            &source,
            &[
                "clone",
                "--bare",
                "--no-local",
                "-q",
                ".",
                repo.to_str().unwrap()
            ]
        )
        .0,
        0
    );
    let (out, log) = run_cli_with_git_spy(&repo, &["--partial", "--path-rename", "README.md:new"]);
    assert!(out.status.success(), "{out:?}");
    let cmds = git_commands_for_repo(&repo, &log);
    assert!(find_git_command(&cmds, "for-each-ref").is_some());
    for op in ["diff", "ls-files", "reset"] {
        assert!(find_git_command(&cmds, op).is_none(), "{op}: {cmds:?}");
    }
    assert_eq!(run_git(&repo, &["show", "HEAD:new"]).1, "hello");
    assert!(repo.join("filter-repo/already_ran").is_file());
}

#[test]
fn incomplete_worktree_or_filename_list_does_not_pass_preflight() {
    assert_aborted_query("worktree list", 0, "worktree /tmp/fake\n", "worktree");
    assert_aborted_query("ls-files -o", 0, "unterminated", "untracked");
}
