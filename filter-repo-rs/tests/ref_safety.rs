//! Ref and fetch safety checks use independent repositories and local Git transport.
#![allow(dead_code)]
mod common;
use common::{cli_command, run_cli_in_repo_with_git_spy, run_git};
use std::{fs, path::Path};
use tempfile::TempDir;

fn git(p: &Path, args: &[&str]) -> String {
    let (code, out, err) = run_git(p, args);
    assert_eq!(code, 0, "{args:?} {err}");
    out.trim().to_owned()
}

fn seed() -> TempDir {
    let base = tempfile::tempdir().unwrap();
    let p = base.path();
    git(p, &["init", "-q", "seed"]);
    let src = p.join("seed");
    git(&src, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(&src, &["config", "user.name", "Test"]);
    git(&src, &["config", "user.email", "test@example.org"]);
    fs::write(src.join("name"), "one\n").unwrap();
    git(&src, &["add", "name"]);
    git(&src, &["commit", "--no-gpg-sign", "-qm", "base"]);
    git(&src, &["branch", "holder"]);
    fs::write(src.join("name"), "two\n").unwrap();
    git(&src, &["commit", "--no-gpg-sign", "-qam", "next"]);
    git(&src, &["tag", "a", "HEAD^"]);
    git(&src, &["tag", "aa"]);
    git(&src, &["tag", "-a", "-m", "original", "note", "HEAD^"]);
    git(&src, &["tag", "-a", "-m", "existing", "release"]);
    git(&src, &["tag", "dir/item"]);
    git(p, &["clone", "--no-local", "-q", "seed", "clone"]);
    base
}

fn snapshot(repo: &Path) -> (String, String, String, String) {
    (
        git(repo, &["show-ref", "--head"]),
        git(repo, &["symbolic-ref", "HEAD"]),
        git(repo, &["remote", "-v"]),
        git(repo, &["status", "--porcelain"]),
    )
}

fn assert_no_write(repo: &Path, args: &[&str]) {
    let before = snapshot(repo);
    let (p, log) = run_cli_in_repo_with_git_spy(repo, args);
    let err = String::from_utf8_lossy(&p.stderr);
    assert_eq!(p.status.code(), Some(1), "{args:?} {p:?}");
    assert!(
        err.contains("ref") && err.contains("conflict"),
        "{args:?} {err}"
    );
    assert!(!err.contains("New history written"));
    assert_eq!(before, snapshot(repo), "{args:?}");
    assert!(!repo.join(".git/filter-repo/already_ran").exists());
    for item in log {
        if item.args.iter().any(|s| s == "-h") {
            continue;
        }
        assert!(
            !item.args.iter().any(|s| s == "fast-import"),
            "{:?}",
            item.args
        );
    }
}

#[test]
fn forced_scoped_branch_rename_cannot_replace_an_unselected_branch() {
    let fixture = seed();
    let p = fixture.path().join("clone");
    git(&p, &["branch", "holder", "origin/holder"]);
    assert_no_write(
        &p,
        &[
            "--force",
            "--refs",
            "refs/heads/main",
            "--branch-rename",
            "main:holder",
        ],
    );
}

#[test]
fn destination_conflict_fails_before_tracking_refs_are_migrated() {
    let fixture = seed();
    let p = fixture.path().join("clone");
    assert_no_write(&p, &["--branch-rename", "main:holder"]);
}

#[test]
fn tag_rename_rejects_existing_names_chains_and_prefixes() {
    for rule in [
        "a:aa",
        "note:release",
        "note:a",
        "a:note",
        "aa:dir",
        "aa:a/x",
        "a:folder/a",
    ] {
        let fixture = seed();
        let p = fixture.path().join("clone");
        if rule == "a:folder/a" {
            git(&p, &["tag", "folder"]);
        }
        assert_no_write(&p, &["--tag-rename", rule, "--force"]);
    }
}

#[test]
fn preview_refuses_ambiguous_output_before_writes() {
    let fixture = seed();
    let p = fixture.path().join("clone");
    assert_no_write(&p, &["--preview-json", "--tag-rename", "a:aa"]);
}

#[test]
fn scoped_sensitive_rewrite_does_not_touch_unselected_or_fetch_remote_refs() {
    let fixture = seed();
    let p = fixture.path().join("clone");
    git(&p, &["tag", "local-only", "HEAD^"]);
    let other = |path: &Path| git(path, &["for-each-ref", "refs/remotes", "refs/tags"]);
    let before = other(&p);
    git(&fixture.path().join("seed"), &["branch", "new-upstream"]);
    let (out, log) = run_cli_in_repo_with_git_spy(
        &p,
        &[
            "--sensitive",
            "--backup",
            "--refs",
            "refs/heads/main",
            "--path-rename",
            "name:changed",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(other(&p), before);
    assert!(log.iter().all(|c| !c.args.iter().any(|s| s == "fetch")));
    assert_eq!(
        git(&p, &["for-each-ref", "--format=%(refname)", "refs/heads"]),
        "refs/heads/main"
    );
    assert_eq!(git(&p, &["show", "HEAD:changed"]), "two");
    git(&p, &["fsck", "--full", "--no-dangling"]);
}

#[test]
fn full_sensitive_fetch_preserves_local_only_tags_and_updates_new_history() {
    let fixture = seed();
    let p = fixture.path().join("clone");
    let src = fixture.path().join("seed");
    git(&p, &["tag", "local-only", "HEAD^"]);
    fs::write(src.join("name"), "newest\n").unwrap();
    git(&src, &["commit", "-qam", "new upstream"]);
    git(&src, &["branch", "remote-only"]);
    let out = cli_command()
        .current_dir(&p)
        .args(["--sensitive", "--backup", "--path-rename", "name:changed"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(git(&p, &["show", "local-only:changed"]), "one");
    assert_eq!(git(&p, &["show", "remote-only:changed"]), "newest");
    assert_eq!(git(&p, &["show", "HEAD:changed"]), "newest");
    assert_eq!(git(&p, &["remote"]), "origin");
    assert_eq!(git(&p, &["for-each-ref", "refs/remotes/origin"]), "");
    git(&p, &["fsck", "--full", "--no-dangling"]);
}

#[test]
fn conflicting_remote_tag_never_replaces_the_local_tag() {
    let fixture = seed();
    let p = fixture.path().join("clone");
    git(&p, &["tag", "-f", "a", "HEAD"]);
    assert_no_write(&p, &["--sensitive", "--force"]);
}

#[test]
fn collision_discovered_during_sensitive_fetch_leaves_local_refs_intact() {
    let fixture = seed();
    let p = fixture.path().join("clone");
    git(&fixture.path().join("seed"), &["branch", "occupied"]);
    assert_no_write(&p, &["--sensitive", "--branch-rename", "main:occupied"]);
}

#[test]
fn unrelated_target_branch_cannot_be_deleted_or_overwritten_across_repositories() {
    let fixture = seed();
    let root = fixture.path();
    let source = root.join("clone");
    git(root, &["clone", "--no-local", "-q", "seed", "other"]);
    let target = root.join("other");
    git(&target, &["reset", "--hard", "HEAD^"]);
    let original = snapshot(&source);
    let original_target = snapshot(&target);
    for args in [
        &["--branch-rename", "main:branch"][..],
        &["--path-rename", "name:renamed"],
        &["--refs", "HEAD", "--path-rename", "name:renamed"],
    ] {
        let out = cli_command()
            .current_dir(&source)
            .args(["--force", "--backup", "--target"])
            .arg(&target)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("conflict"),
            "{args:?}: {out:?}"
        );
        assert_eq!(snapshot(&source), original);
        assert_eq!(snapshot(&target), original_target);
        assert!(!source.join(".git/filter-repo").exists());
        assert!(!target.join(".git/filter-repo").exists());
    }
}

#[test]
fn full_export_to_another_repository_never_consumes_source_tracking_refs() {
    let fixture = seed();
    let root = fixture.path();
    let source = root.join("clone");
    git(root, &["init", "--bare", "-q", "out.git"]);
    let target = root.join("out.git");
    let original = snapshot(&source);
    let out = cli_command()
        .current_dir(&source)
        .args(["--force", "--target"])
        .arg(&target)
        .args(["--path-rename", "name:renamed"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(snapshot(&source), original);
    assert_eq!(git(&target, &["show", "refs/heads/main:renamed"]), "two");
    assert_eq!(git(&target, &["show", "refs/heads/holder:renamed"]), "one");
    assert!(git(&target, &["for-each-ref", "refs/remotes"]).is_empty());
    git(&source, &["fsck", "--full", "--no-dangling"]);
    git(&target, &["fsck", "--full", "--no-dangling"]);
}

#[test]
fn scoped_rename_matches_exact_ref_not_similar_names() {
    let fixture = seed();
    let source = fixture.path().join("clone");
    git(&source, &["tag", "a1", "HEAD^"]);
    git(&source, &["tag", "x1"]);
    let out = cli_command()
        .current_dir(&source)
        .args(["--ref", "a", "--tag-rename", "a:x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(git(&source, &["show", "x:name"]), "one");
    assert_eq!(git(&source, &["show", "a1:name"]), "one");
    assert_eq!(git(&source, &["show", "x1:name"]), "two");
    git(&source, &["fsck", "--full", "--no-dangling"]);
}

#[test]
fn invalid_destination_or_case_folded_collision_is_not_a_force_override() {
    let fixture = seed();
    let p = fixture.path().join("clone");
    git(&p, &["config", "core.ignorecase", "true"]);
    for rule in [
        "main:Main",
        "main:main/child",
        "main:hoLDer",
        "main:bad..branch",
        "main:.invisible",
        "main:bad.lock",
        "main:space here",
        "main:",
    ] {
        assert_no_write(&p, &["--force", "--branch-rename", rule]);
    }
}

#[test]
fn incoming_case_insensitive_collisions_are_rejected_before_migration() {
    let fixture = seed();
    let p = fixture.path().join("clone");
    git(&p, &["config", "core.ignorecase", "true"]);
    git(&fixture.path().join("seed"), &["branch", "LoCal"]);
    git(&p, &["branch", "local", "HEAD^"]);
    assert_no_write(&p, &["--force", "--sensitive"]);
}

#[test]
fn failed_divergent_sensitive_fetch_keeps_branches_and_prior_remote_configuration() {
    let fixture = seed();
    let p = fixture.path().join("clone");
    git(
        &p,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "--no-gpg-sign",
            "-qm",
            "local change",
            "--allow-empty",
        ],
    );
    git(
        &fixture.path().join("seed"),
        &["commit", "--allow-empty", "-qm", "remote change"],
    );
    assert_no_write(&p, &["--force", "--sensitive"]);
}

#[test]
fn detached_head_with_an_unreachable_commit_is_never_discarded() {
    let fixture = seed();
    let p = fixture.path().join("clone");
    git(&p, &["checkout", "--detach", "-q"]);
    fs::write(p.join("detached"), "only here").unwrap();
    git(&p, &["add", "detached"]);
    git(
        &p,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "--no-gpg-sign",
            "-qm",
            "detached",
        ],
    );
    let before = git(&p, &["show-ref", "--head"]);
    let out = cli_command()
        .current_dir(&p)
        .args(["--force", "--backup", "--path-rename", "name:renamed"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("detached"),
        "{out:?}"
    );
    assert_eq!(before, git(&p, &["show-ref", "--head"]));
    assert_eq!(fs::read(p.join("detached")).unwrap(), b"only here");
    assert!(!p.join(".git/filter-repo").exists());
}

#[test]
fn a_failed_head_switch_restores_the_original_tracking_alias_and_refs() {
    let base = seed();
    let p = base.path().join("clone");
    let before = snapshot(&p);
    let sym = git(&p, &["symbolic-ref", "refs/remotes/origin/HEAD"]);
    let (out, _) = common::run_cli_with_git_fault(
        &p,
        &[
            "--force",
            "--branch-rename",
            "main:next",
            "--path-rename",
            "name:file",
        ],
        "symbolic-ref HEAD refs/heads/next",
        1,
        "",
    );
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(snapshot(&p), before);
    assert_eq!(git(&p, &["symbolic-ref", "refs/remotes/origin/HEAD"]), sym);
    assert!(!p.join(".git/filter-repo/already_ran").exists());
    git(&p, &["fsck", "--full", "--no-dangling"]);
}

#[test]
fn an_empty_staging_transaction_cannot_erase_tracking_history() {
    let base = seed();
    let p = base.path().join("clone");
    let before = snapshot(&p);
    let (out, _) = common::run_cli_with_git_fault(
        &p,
        &["--force", "--path-rename", "name:file"],
        "update-ref --no-deref --stdin",
        0,
        "",
    );
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(snapshot(&p), before);
    assert!(!p.join(".git/filter-repo/already_ran").exists());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("isolated"),
        "{out:?}"
    );
}

#[test]
fn mirror_fetch_refspec_without_unrelated_tracking_refs_can_be_rewritten() {
    let base = seed();
    let root = base.path();
    let mirror = root.join("mirror.git");
    git(
        root,
        &[
            "clone",
            "--quiet",
            "--mirror",
            "--no-local",
            "seed",
            "mirror.git",
        ],
    );
    let before = git(&mirror, &["for-each-ref", "--format=%(refname)"]);
    let out = cli_command()
        .current_dir(&mirror)
        .args(["--path-rename", "name:changed"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        git(&mirror, &["for-each-ref", "--format=%(refname)"]),
        before
    );
    assert_eq!(git(&mirror, &["show", "main:changed"]), "two");
    assert_eq!(git(&mirror, &["remote"]), "");
    git(&mirror, &["fsck", "--full", "--no-dangling"]);
}
