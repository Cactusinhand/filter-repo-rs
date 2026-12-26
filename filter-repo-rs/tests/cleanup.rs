mod common;
use common::*;

fn contains_seq(cmd: &[String], seq: &[&str]) -> bool {
    if seq.is_empty() {
        return true;
    }
    let mut i = 0usize;
    for part in cmd {
        if part == seq[i] {
            i += 1;
            if i == seq.len() {
                return true;
            }
        }
    }
    false
}

fn any_cmd_contains_seq(cmds: &[Vec<String>], seq: &[&str]) -> bool {
    cmds.iter().any(|c| contains_seq(c, seq))
}

#[test]
fn delta_base_cache_default_is_scoped_to_gc_and_respects_existing_settings() {
    let key = "core.deltaBaseCacheLimit";
    for configured in [
        None,
        Some((key, "8m")),
        Some((key, "128m")),
        Some(("core.packedGitWindowSize", "16m")),
        Some(("core.packedGitLimit", "64m")),
    ] {
        let repo = init_repo();
        if let Some((name, value)) = configured {
            assert_eq!(run_git(&repo, &["config", name, value]).0, 0);
        }
        let before = run_git(&repo, &["config", "--local", "--get", key]);
        let has_read_budget = [key, "core.packedGitLimit", "core.packedGitWindowSize"]
            .iter()
            .any(|name| run_git(&repo, &["config", "--get", name]).0 == 0);
        let (out, log) = run_cli_with_git_spy(
            &repo,
            &["--force", "--cleanup", "--path-rename", "README.md:moved"],
        );
        assert!(out.status.success(), "{out:?}");
        let commands = git_commands_for_repo(&repo, &log);
        let gc = find_git_command(&commands, "gc").expect("cleanup must run");
        let overrides: Vec<_> = log
            .iter()
            .flat_map(|cmd| &cmd.args)
            .filter(|arg| arg.starts_with("core.deltaBaseCacheLimit="))
            .collect();
        assert_eq!(overrides.len(), usize::from(!has_read_budget));
        if !has_read_budget {
            assert!(contains_seq(
                gc,
                &["-c", "core.deltaBaseCacheLimit=32m", "gc"]
            ));
        }
        assert_eq!(run_git(&repo, &["config", "--local", "--get", key]), before);
    }
}

#[test]
fn explicit_none_preserves_reflogs_and_old_history_on_full_rewrites() {
    for flags in [
        &["--cleanup=none"][..],
        &["--cleanup", "none"],
        &["--cleanup", "--cleanup=none"],
    ] {
        let repo = init_repo();
        let old = run_git(&repo, &["rev-parse", "HEAD"]).1;
        let args = [&["--force", "--path-rename", "README.md:moved"][..], flags].concat();
        let (out, log) = run_cli_with_git_spy(&repo, &args);
        assert!(out.status.success(), "{flags:?}: {out:?}");
        let cmds = git_commands_for_repo(&repo, &log);
        assert!(
            !any_cmd_contains_seq(&cmds, &["reflog", "expire"]),
            "{flags:?}"
        );
        assert!(!any_cmd_contains_seq(&cmds, &["gc"]), "{flags:?}");
        assert_ne!(run_git(&repo, &["rev-parse", "HEAD"]).1, old);
        assert!(run_git(&repo, &["reflog", "--format=%H"])
            .1
            .contains(old.trim()));
        assert_eq!(
            run_git(&repo, &["cat-file", "-t", old.trim()]).1.trim(),
            "commit"
        );
        assert!(!String::from_utf8_lossy(&out.stderr).contains("simply omit"));
    }
}

#[test]
fn distinct_targets_receive_objects_without_implicit_cleanup() {
    let source = init_repo();
    let target = tempfile::tempdir().unwrap();
    assert_eq!(run_git(target.path(), &["init", "--bare", "-q"]).0, 0);
    let target = target.path().canonicalize().unwrap();
    let (out, log) =
        run_cli_with_git_spy(&source, &["--force", "--target", target.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    let cmds = git_commands_for_repo(&target, &log);
    assert!(find_git_command(&cmds, "fast-import").is_some());
    assert!(!any_cmd_contains_seq(&cmds, &["reflog", "expire"]));
    assert!(!any_cmd_contains_seq(&cmds, &["gc"]));
    let file = format!("refs/heads/{}:README.md", current_branch(&source));
    assert_eq!(run_git(&target, &["show", &file]).1, "hello");
}

#[test]
fn default_cleanup_runs_standard() {
    let repo = init_repo();
    let (out, inv) = run_cli_with_git_spy(&repo, &[]);
    assert!(out.status.success(), "run should succeed");
    let cmds = git_commands_for_repo(&repo, &inv);

    // Expect reflog expire --expire=now --all
    assert!(
        any_cmd_contains_seq(&cmds, &["reflog", "expire", "--expire=now", "--all"]),
        "expected reflog expire in cleanup; cmds: {:?}",
        cmds
    );
    // Expect git gc --prune=now (quiet flag may be present)
    assert!(
        any_cmd_contains_seq(&cmds, &["gc", "--prune=now"])
            || any_cmd_contains_seq(&cmds, &["gc", "--prune=now", "--quiet"])
            || any_cmd_contains_seq(&cmds, &["gc", "--quiet", "--prune=now"]),
        "expected git gc --prune=now in cleanup; cmds: {:?}",
        cmds
    );
    // Should not be aggressive by default
    assert!(
        !any_cmd_contains_seq(&cmds, &["gc", "--aggressive"]),
        "did not expect aggressive gc by default; cmds: {:?}",
        cmds
    );
}

#[test]
fn cleanup_aggressive_runs_when_requested() {
    let repo = init_repo();
    // --cleanup-aggressive is gated behind debug-mode
    let (out, inv) = run_cli_with_git_spy(&repo, &["--debug-mode", "--cleanup-aggressive"]);
    assert!(out.status.success(), "run should succeed");
    let cmds = git_commands_for_repo(&repo, &inv);

    // Aggressive should include extra expire-unreachable and gc --aggressive
    assert!(
        any_cmd_contains_seq(
            &cmds,
            &[
                "reflog",
                "expire",
                "--expire=now",
                "--expire-unreachable=now",
                "--all"
            ]
        ),
        "expected aggressive reflog expire; cmds: {:?}",
        cmds
    );
    assert!(
        any_cmd_contains_seq(&cmds, &["gc", "--prune=now", "--aggressive"])
            || any_cmd_contains_seq(&cmds, &["gc", "--aggressive", "--prune=now"]),
        "expected gc --aggressive; cmds: {:?}",
        cmds
    );
}

#[test]
fn cleanup_disabled_with_refs_by_default() {
    let repo = init_repo();
    // Using --refs should imply --partial, so default cleanup is disabled
    let (out, inv) = run_cli_with_git_spy(&repo, &["--refs", "--all"]);
    assert!(out.status.success(), "run should succeed");
    let cmds = git_commands_for_repo(&repo, &inv);

    assert!(
        !any_cmd_contains_seq(&cmds, &["reflog", "expire"])
            && !any_cmd_contains_seq(&cmds, &["gc"]),
        "cleanup should not run when --refs is provided by default; cmds: {:?}",
        cmds
    );
}

#[test]
fn cleanup_can_be_forced_with_refs() {
    let repo = init_repo();
    // Even though --refs implies partial, an explicit --cleanup should still run
    let (out, inv) = run_cli_with_git_spy(&repo, &["--refs", "--all", "--cleanup"]);
    assert!(out.status.success(), "run should succeed");
    let cmds = git_commands_for_repo(&repo, &inv);

    assert!(
        any_cmd_contains_seq(&cmds, &["reflog", "expire", "--expire=now", "--all"]),
        "expected reflog expire when forcing --cleanup with --refs; cmds: {:?}",
        cmds
    );
    assert!(
        any_cmd_contains_seq(&cmds, &["gc", "--prune=now"])
            || any_cmd_contains_seq(&cmds, &["gc", "--prune=now", "--quiet"])
            || any_cmd_contains_seq(&cmds, &["gc", "--quiet", "--prune=now"]),
        "expected git gc --prune=now when forcing --cleanup with --refs; cmds: {:?}",
        cmds
    );
}

#[test]
fn cleanup_disabled_on_dry_run() {
    let repo = init_repo();
    let (out, inv) = run_cli_with_git_spy(&repo, &["--dry-run"]);
    // dry-run returns success; we only check that no cleanup ran
    assert!(out.status.success(), "dry-run should succeed");
    let cmds = git_commands_for_repo(&repo, &inv);
    assert!(
        !any_cmd_contains_seq(&cmds, &["reflog", "expire"])
            && !any_cmd_contains_seq(&cmds, &["gc"]),
        "cleanup should not run on dry-run; cmds: {:?}",
        cmds
    );
}

#[test]
fn cleanup_disabled_on_partial() {
    let repo = init_repo();
    let (out, inv) = run_cli_with_git_spy(&repo, &["--partial"]);
    assert!(out.status.success(), "partial run should succeed");
    let cmds = git_commands_for_repo(&repo, &inv);
    assert!(
        !any_cmd_contains_seq(&cmds, &["reflog", "expire"])
            && !any_cmd_contains_seq(&cmds, &["gc"]),
        "cleanup should not run on partial; cmds: {:?}",
        cmds
    );
}
