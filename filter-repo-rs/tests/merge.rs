use std::fs;
use std::process::{Command, Stdio};

mod common;
use common::*;

#[test]
fn pruning_both_tips_retains_side_files_and_the_merge_resolution() {
    let repo = init_repo();
    let git = |args: &[&str]| {
        let (code, stdout, stderr) = run_git(&repo, args);
        assert_eq!(code, 0, "git {args:?}: {stderr}");
        stdout
    };
    let commit = |name, value| {
        write_file(&repo, name, value);
        git(&["add", "-A"]);
        git(&["commit", "-qm", value]);
    };
    let branch = current_branch(&repo);
    let root = git(&["rev-parse", "HEAD"]);
    git(&["branch", "side"]);
    commit("src/main", "prune main");
    git(&["checkout", "-q", "side"]);
    write_file(&repo, "added", "shared");
    commit("README.md", "side edit");
    commit("src/side", "prune side");
    git(&["checkout", "-q", &branch]);
    git(&["merge", "--no-ff", "--no-commit", "side"]);
    commit("resolution", "merge edit");
    git(&["tag", "-am", "joined", "joined"]);
    let expected = git(&["ls-tree", "-r", "HEAD", "README.md", "added", "resolution"]);
    let removed = git(&["rev-parse", "HEAD:src/main"]);
    let shared = git(&["rev-parse", "HEAD:added"]);
    // Retain the same object under another name in the excluded directory.
    write_file(&repo, "src/copy", "shared");
    git(&["add", "src/copy"]);
    git(&["commit", "-qm", "prune shared copy"]);
    run_tool_expect_success(&repo, |o| {
        o.sensitive = true;
        o.no_fetch = true;
        o.paths.push(b"src/".to_vec());
        o.invert_paths = true;
    });
    assert_eq!(git(&["ls-tree", "-r", "HEAD"]), expected);
    assert_eq!(git(&["rev-parse", "HEAD^1"]), root);
    assert_eq!(git(&["rev-parse", "HEAD^2"]), git(&["rev-parse", "side"]));
    assert_eq!(
        git(&["rev-parse", "joined^{}"]),
        git(&["rev-parse", "HEAD"])
    );
    let reachable = git(&["rev-list", "--objects", "--no-object-names", "--all"]);
    assert!(!reachable.lines().any(|id| id == removed.trim()));
    assert!(reachable.lines().any(|id| id == shared.trim()));
}

#[test]
fn merge_parents_dedup_when_side_branch_pruned() {
    let repo = init_repo();
    let base_branch = current_branch(&repo);

    write_file(&repo, "keep.txt", "base");
    assert_eq!(run_git(&repo, &["add", "keep.txt"]).0, 0);
    assert_eq!(run_git(&repo, &["commit", "-m", "add keep path"]).0, 0);

    assert_eq!(run_git(&repo, &["checkout", "-b", "feature-branch"]).0, 0);
    write_file(&repo, "drop.txt", "side change");
    assert_eq!(run_git(&repo, &["add", "drop.txt"]).0, 0);
    assert_eq!(run_git(&repo, &["commit", "-m", "side branch change"]).0, 0);

    assert_eq!(run_git(&repo, &["checkout", &base_branch]).0, 0);
    assert_eq!(
        run_git(
            &repo,
            &["merge", "--no-ff", "--no-commit", "feature-branch"]
        )
        .0,
        0,
        "expected merge to succeed",
    );
    write_file(&repo, "keep.txt", "merge resolution");
    assert_eq!(run_git(&repo, &["add", "keep.txt"]).0, 0);
    assert_eq!(
        run_git(&repo, &["commit", "-m", "merge feature branch"]).0,
        0
    );

    run_tool_expect_success(&repo, |opts| {
        opts.dump_streams = true;
        opts.paths.push(b"keep.txt".to_vec());
    });

    let filtered_path = repo
        .join(".git")
        .join("filter-repo")
        .join("debug/fast-export.filtered");

    let import_repo = mktemp("fr_rs_merge_import");
    fs::create_dir_all(&import_repo).expect("create import repo directory");
    assert_eq!(run_git(&import_repo, &["init"]).0, 0, "git init failed");

    let stream = fs::File::open(&filtered_path).expect("open filtered fast-export stream");
    let status = Command::new("git")
        .current_dir(&import_repo)
        .arg("fast-import")
        .stdin(Stdio::from(stream))
        .status()
        .expect("run git fast-import");
    assert!(status.success(), "git fast-import failed: {status:?}");

    let (code, parents, stderr) = run_git(
        &import_repo,
        &["log", "--grep=merge feature branch", "-1", "--pretty=%P"],
    );
    assert_eq!(code, 0, "git log failed: {}", stderr);
    let parents: Vec<_> = parents
        .split_whitespace()
        .filter(|p| !p.is_empty())
        .collect();
    assert_eq!(
        parents.len(),
        1,
        "expected single parent after filtering, got: {:?}",
        parents
    );
}
