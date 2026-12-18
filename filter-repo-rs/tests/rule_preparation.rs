//! Rule and transport errors must precede any source or target mutation.
#[allow(dead_code)]
mod common;
use common::{git_commands_for_repo, run_cli_in_repo_with_git_spy, run_git, write_file};
use std::path::Path;

fn git(repo: &Path, args: &[&str]) -> String {
    let (code, stdout, err) = run_git(repo, args);
    assert_eq!(code, 0, "{args:?}: {err}");
    stdout
}

fn clone_with_pending_changes() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let origin = root.path().join("origin");
    git(root.path(), &["init", "-q", "origin"]);
    git(&origin, &["config", "user.name", "Test"]);
    git(&origin, &["config", "user.email", "user@example.org"]);
    git(&origin, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    write_file(&origin, "file", "before");
    git(&origin, &["add", "file"]);
    git(&origin, &["commit", "-qm", "old"]);
    git(&origin, &["branch", "topic"]);
    git(
        root.path(),
        &["clone", "--no-local", "-q", "origin", "clone"],
    );
    write_file(&origin, "file", "after");
    git(&origin, &["commit", "-qam", "new"]);
    root
}

#[test]
fn sensitive_replacement_rules_treat_editor_line_endings_consistently() {
    for (rule, expected) in [
        (b"before\r\n".as_slice(), "***REMOVED***"),
        (b"before==>after\r\n", "after"),
        (b"\xef\xbb\xbfregex:bef(ore)==>aft$1\r\n", "aftore"),
    ] {
        let root = clone_with_pending_changes();
        let repo = root.path().join("clone");
        let rules = root.path().join("rules");
        std::fs::write(&rules, rule).unwrap();
        git(
            &repo,
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "--allow-empty",
                "-qm",
                "before",
            ],
        );
        git(
            &repo,
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@example.invalid",
                "tag",
                "-a",
                "-m",
                "before",
                "marked",
            ],
        );
        let out = common::cli_command()
            .current_dir(&repo)
            .args(["--force", "--sensitive", "--no-fetch", "--replace-text"])
            .arg(&rules)
            .arg("--replace-message")
            .arg(&rules)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(git(&repo, &["show", "HEAD:file"]), expected);
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%s"]),
            format!("{expected}\n")
        );
        assert!(git(&repo, &["cat-file", "tag", "marked"]).ends_with(&format!("\n\n{expected}\n")));
    }
}

#[test]
fn invalid_drafts_and_utf16_cannot_start_a_sensitive_rewrite() {
    let root = clone_with_pending_changes();
    let repo = root.path().join("clone");
    for content in [
        b"\xff\xfeA\x00\r\x00\n\x00".as_slice(),
        b"# filter-repo-rs: redact-overlaps-v1\nrule-body-marker==>custom\n",
        b"# filter-repo-rs: redact-overlaps-v1\nregex:rule-body-marker\n",
    ] {
        let rules = root.path().join("rules");
        std::fs::write(&rules, content).unwrap();
        reject_before_writes(
            &repo,
            &["--sensitive", "--replace-text", rules.to_str().unwrap()],
            "--replace-text",
        );
    }
}

fn reject_before_writes(repo: &Path, flags: &[&str], diagnostic: &str) {
    let refs = git(repo, &["show-ref", "--head"]);
    let origin = git(repo, &["remote", "-v"]);
    let mut args = vec![
        "--backup",
        "--backup-path",
        "before.bundle",
        "--dump-streams",
    ];
    args.extend_from_slice(flags);
    let (out, log) = run_cli_in_repo_with_git_spy(repo, &args);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(diagnostic), "{stderr}");
    assert_eq!(git(repo, &["show-ref", "--head"]), refs, "{flags:?}");
    assert_eq!(git(repo, &["remote", "-v"]), origin);
    assert_eq!(std::fs::read(repo.join("file")).unwrap(), b"before");
    assert!(!repo.join("before.bundle").exists());
    assert!(!repo.join(".git/filter-repo").exists());
    assert!(git(repo, &["status", "--porcelain"]).is_empty());
    for unwanted in [
        "partially rewritten",
        "New history written",
        "rule-body-marker",
    ] {
        assert!(!stderr.contains(unwanted), "{stderr}");
    }
    let commands = git_commands_for_repo(repo, &log);
    for cmd in commands {
        if cmd.last().is_some_and(|arg| arg == "-h") {
            continue;
        }
        assert!(
            !cmd.iter().any(|arg| matches!(
                arg.as_str(),
                "bundle" | "update-ref" | "fetch" | "fast-export" | "fast-import" | "reset" | "gc"
            )),
            "{flags:?}: {cmd:?}"
        );
    }
}

#[test]
fn missing_files_do_not_migrate_origin_or_write_backups() {
    let root = clone_with_pending_changes();
    let repo = root.path().join("clone");
    for flag in [
        "--replace-message",
        "--replace-text",
        "--author-rewrite",
        "--committer-rewrite",
        "--email-rewrite",
        "--mailmap",
        "--strip-blobs-with-ids",
    ] {
        reject_before_writes(&repo, &[flag, "absent"], flag);
    }
}

#[test]
fn invalid_rules_cannot_fetch_into_the_checked_out_branch() {
    let root = clone_with_pending_changes();
    let repo = root.path().join("clone");
    for (flag, invalid) in [
        ("--strip-blobs-with-ids", "rule-body-marker"),
        ("--replace-text", "regex:[==>bad"),
        ("--replace-message", "regex:[==>bad"),
    ] {
        write_file(root.path(), "rules", invalid);
        reject_before_writes(&repo, &["--sensitive", flag, "../rules"], flag);
    }
}

#[test]
fn an_unreadable_debug_stream_cannot_start_a_write() {
    let root = clone_with_pending_changes();
    let repo = root.path().join("clone");
    reject_before_writes(
        &repo,
        &["--debug-mode", "--fe_stream_override", "absent"],
        "stream",
    );
}
