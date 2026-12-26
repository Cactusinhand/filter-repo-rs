mod common;
use common::*;

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let (code, out, err) = run_git(repo, args);
    assert_eq!(code, 0, "{args:?}: {err}");
    out.trim_end().to_owned()
}

fn commit(repo: &std::path::Path, message: &str) {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", message]);
}

#[test]
fn oversize_update_deletes_by_default_and_can_leave_the_last_small_version_after_rename() {
    for keep in [false, true] {
        let repo = init_repo();
        write_file(&repo, "README.md", "larger");
        write_file(&repo, "new", "larger");
        write_file(&repo, "other", "x");
        commit(&repo, "grow");
        let large = git(&repo, &["rev-parse", "HEAD:README.md"]);
        git(&repo, &["tag", "-a", "oversize", "-m", "blob", &large]);
        let mut args = vec![
            "--force",
            "--max-blob-size",
            "5",
            "--path-rename",
            "README.md:docs/file",
            "--write-report-json",
        ];
        if keep {
            args.push("--keep-last-small-blob");
        }
        let out = cli_command()
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let files = git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"]);
        if keep {
            assert_eq!(files, "docs/file\nother");
            assert_eq!(git(&repo, &["show", "HEAD:docs/file"]), "hello");
        } else {
            assert_eq!(files, "other");
        }
        assert!(git(&repo, &["tag", "-l"]).is_empty());
        assert!(!git(&repo, &["rev-list", "--objects", "--all"]).contains(&large));
        let report: serde_json::Value = serde_json::from_slice(
            &std::fs::read(repo.join(".git/filter-repo/report.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(report["summary"]["blobs_stripped_by_size"], 1);
        assert_eq!(report["summary"]["blob_tags_removed"], 1);
        assert_eq!(
            report["summary"]["oversize_updates_skipped"].as_u64(),
            keep.then_some(2)
        );
        git(&repo, &["fsck", "--no-dangling"]);
    }
}

#[test]
fn oversize_fallback_neither_resurrects_deleted_files_nor_ignores_explicit_id_deletions() {
    for with_rules in [false, true] {
        let repo = init_repo();
        write_file(&repo, "removed", "tiny");
        write_file(&repo, "blocked", "small");
        commit(&repo, "add");
        std::fs::remove_file(repo.join("removed")).unwrap();
        commit(&repo, "delete");
        write_file(&repo, "removed", "too big");
        write_file(&repo, "README.md", "too big");
        write_file(&repo, "blocked", "also too big");
        commit(&repo, "grow");
        let blocked = git(&repo, &["rev-parse", "HEAD:blocked"]);
        write_file(&repo, ".git/ids", &format!("{blocked}\n"));
        write_file(&repo, ".git/rules", "hello==>safe\n");
        let mut args = vec![
            "--force",
            "--max-blob-size",
            "5",
            "--keep-last-small-blob",
            "--strip-blobs-with-ids",
            ".git/ids",
        ];
        if with_rules {
            args.extend(["--replace-text", ".git/rules"]);
        }
        let out = cli_command()
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(git(&repo, &["ls-tree", "--name-only", "HEAD"]), "README.md");
        assert_eq!(
            git(&repo, &["show", "HEAD:README.md"]),
            if with_rules { "safe" } else { "hello" }
        );
        assert!(!git(&repo, &["rev-list", "--objects", "--all"]).contains(&blocked));
    }
}

#[test]
fn oversize_fallback_is_bound_to_the_plan_and_follows_the_rewritten_first_parent() {
    use filter_repo_rs::{run_plan, Options, OversizePolicy};
    let repo = init_repo();
    git(&repo, &["checkout", "-qb", "other"]);
    write_file(&repo, "README.md", "side");
    commit(&repo, "side");
    git(&repo, &["checkout", "-q", "-"]);
    write_file(&repo, "README.md", "main");
    commit(&repo, "main");
    git(&repo, &["merge", "--no-commit", "-s", "ours", "other"]);
    write_file(&repo, "README.md", "oversize");
    commit(&repo, "merge");
    let mut opts = Options {
        source: repo.clone(),
        target: repo.clone(),
        force: true,
        max_blob_size: Some(5),
        ..Default::default()
    };
    let plan = opts
        .validated_rewrite_plan_with_oversize_policy(OversizePolicy::KeepLastSmallBlob)
        .unwrap();
    assert!(plan.as_plan().blob_policy.keep_last_small_blob);
    assert!(
        !opts
            .validated_rewrite_plan()
            .unwrap()
            .as_plan()
            .blob_policy
            .keep_last_small_blob
    );
    opts.max_blob_size = None;
    let result = run_plan(plan).unwrap();
    assert_eq!(result.summary.oversize_updates_skipped, 1);
    assert_eq!(git(&repo, &["show", "HEAD:README.md"]), "main");
    assert_eq!(git(&repo, &["show", "HEAD^2:README.md"]), "side");
    opts.max_blob_size = Some(5);
    opts.sensitive = true;
    let before = git(&repo, &["show-ref", "--head"]);
    assert!(opts
        .validated_rewrite_plan_with_oversize_policy(OversizePolicy::KeepLastSmallBlob)
        .unwrap_err()
        .to_string()
        .contains("--sensitive"));
    assert_eq!(git(&repo, &["show-ref", "--head"]), before);
}

#[test]
fn library_fallback_requires_a_limit_and_rejects_sensitive_previews() {
    use filter_repo_rs::{FilterRepoError, Mode, Options, OversizePolicy};
    for options in [
        Options::default(),
        Options {
            sensitive: true,
            max_blob_size: Some(5),
            dry_run: true,
            preview_json: true,
            ..Default::default()
        },
        Options {
            mode: Mode::Analyze,
            max_blob_size: Some(5),
            ..Default::default()
        },
        Options {
            detect_secrets: true,
            max_blob_size: Some(5),
            ..Default::default()
        },
    ] {
        assert!(matches!(
            options.validated_rewrite_plan_with_oversize_policy(OversizePolicy::KeepLastSmallBlob),
            Err(FilterRepoError::InvalidOptions(_))
        ));
    }
}

#[test]
fn oversize_fallback_requires_a_limit_and_is_rejected_before_sensitive_preflight() {
    for extra in [
        &["--force", "--backup"][..],
        &["--max-blob-size", "5", "--sensitive", "--force", "--backup"],
        &[
            "--max-blob-size",
            "5",
            "--sensitive-data-removal",
            "--preview-json",
        ],
    ] {
        let repo = init_repo();
        let before = git(&repo, &["show-ref", "--head"]);
        let mut args = vec!["--keep-last-small-blob"];
        args.extend_from_slice(extra);
        let (out, commands) = run_cli_in_repo_with_git_spy(&repo, &args);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("--keep-last-small-blob")
                && err.contains(if extra.contains(&"--max-blob-size") {
                    "--sensitive"
                } else {
                    "--max-blob-size"
                }),
            "{err}"
        );
        assert!(commands.is_empty(), "{commands:?}");
        assert_eq!(git(&repo, &["show-ref", "--head"]), before);
        assert!(!repo.join(".git/filter-repo").exists());
    }
}

#[test]
fn max_blob_size_drops_large_blobs() {
    let repo = init_repo();
    let big = vec![b'A'; 4096];
    let small = vec![b'B'; 10];
    std::fs::write(repo.join("big.bin"), &big).unwrap();
    std::fs::write(repo.join("small.bin"), &small).unwrap();
    run_git(&repo, &["add", "."]);
    assert_eq!(run_git(&repo, &["commit", "-q", "-m", "add blobs"]).0, 0);
    run_tool_expect_success(&repo, |o| {
        o.max_blob_size = Some(1024);
        o.no_data = false;
    });
    let (_c2, tree, _e2) = run_git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(tree.contains("small.bin"));
    assert!(!tree.contains("big.bin"));
}

#[test]
fn max_blob_size_threshold_boundary() {
    let repo = init_repo();
    let exact_content = vec![b'X'; 1024];
    let just_over = vec![b'Y'; 1025];
    std::fs::write(repo.join("exact.txt"), &exact_content).unwrap();
    std::fs::write(repo.join("over.txt"), &just_over).unwrap();
    run_git(&repo, &["add", "."]);
    assert_eq!(
        run_git(&repo, &["commit", "-q", "-m", "add boundary test files"]).0,
        0
    );
    run_tool_expect_success(&repo, |o| {
        o.max_blob_size = Some(1024);
    });
    let (_c2, tree, _e2) = run_git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(tree.contains("exact.txt"));
    assert!(!tree.contains("over.txt"));
}
