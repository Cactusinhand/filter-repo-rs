//! A range starts with its unmodified parent's tree. Test the resulting
//! snapshots, not just the individual changes carried by fast-export.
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
    write_file(repo, "old/a", "v1");
    write_file(repo, "keep", "unchanged");
    commit(repo, "base");
    dir
}

fn commit(repo: &Path, msg: &str) {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "--no-gpg-sign", "-qm", msg]);
}

fn rewrite(repo: &Path, args: &[&str]) {
    let result = cli_command()
        .current_dir(repo)
        .arg("--force")
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success(), "{args:?} {result:?}");
    git(repo, &["fsck", "--full", "--strict", "--no-dangling"]);
}

fn reject(repo: &Path, args: &[&str], expected: &str) {
    let before = git(repo, &["show-ref", "--head"]);
    let metadata = repo
        .join(git(repo, &["rev-parse", "--git-dir"]))
        .join("filter-repo");
    for mode in ["--preview-json", "--force"] {
        let out = cli_command()
            .current_dir(repo)
            .arg(mode)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?} {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(expected),
            "{args:?} {out:?}"
        );
        assert_eq!(before, git(repo, &["show-ref", "--head"]));
        assert!(!metadata.join("already_ran").exists());
    }
}

#[test]
fn oversize_update_at_the_range_boundary_retains_and_renames_the_original_small_file() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "old/a", &"x".repeat(100));
    commit(repo, "grow");
    rewrite(
        repo,
        &[
            "--ref",
            "HEAD^..HEAD",
            "--path-rename",
            "old/:new/",
            "--max-blob-size",
            "10",
            "--keep-last-small-blob",
        ],
    );
    assert_eq!(
        git(repo, &["ls-tree", "-r", "--name-only", "HEAD"]),
        "keep\nnew/a"
    );
    assert_eq!(git(repo, &["show", "HEAD:new/a"]), "v1");
}

#[test]
fn skipped_updates_still_check_inherited_text_and_keep_path_ownership() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "old/a", &"x".repeat(100));
    commit(repo, "grow");
    let rules = tempfile::NamedTempFile::new().unwrap();
    fs::write(rules.path(), "v1==>removed\n").unwrap();
    reject(
        repo,
        &[
            "--ref",
            "HEAD^..HEAD",
            "--max-blob-size",
            "10",
            "--keep-last-small-blob",
            "--replace-text",
            rules.path().to_str().unwrap(),
        ],
        "inherited",
    );
    write_file(repo, "new/a", "conflict");
    commit(repo, "occupy destination");
    reject(
        repo,
        &[
            "--max-blob-size",
            "10",
            "--keep-last-small-blob",
            "--path-rename",
            "old/:new/",
        ],
        "path conflict",
    );
}

#[test]
fn inherited_modified_and_deleted_paths_are_projected_at_the_boundary() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "old/unchanged file", "v1");
    write_file(repo, "old/gone", "old bytes");
    git(repo, &["add", "-A"]);
    git(repo, &["update-index", "--chmod=+x", "old/unchanged file"]);
    git(repo, &["commit", "--no-gpg-sign", "-qm", "executable"]);
    let base = git(repo, &["rev-parse", "HEAD"]);
    write_file(repo, "old/a", "v2");
    fs::remove_file(repo.join("old/gone")).unwrap();
    git(repo, &["add", "old/a", "old/gone"]);
    git(repo, &["commit", "--no-gpg-sign", "-qm", "edit"]);
    rewrite(
        repo,
        &["--ref", "HEAD^..HEAD", "--path-rename", "old/:new/"],
    );
    assert_eq!(git(repo, &["rev-parse", "HEAD^"]), base);
    assert_eq!(git(repo, &["show", "HEAD^:old/a"]), "v1");
    assert_eq!(git(repo, &["show", "HEAD:new/a"]), "v2");
    assert_eq!(git(repo, &["show", "HEAD:new/unchanged file"]), "v1");
    assert!(git(repo, &["ls-tree", "HEAD", "new/unchanged file"]).starts_with("100755 "));
    assert_eq!(
        git(repo, &["ls-tree", "-r", "--name-only", "HEAD"]),
        "keep\nnew/a\nnew/unchanged file"
    );
}

#[test]
fn range_filter_never_reintroduces_a_deleted_file() {
    for deleted in [true, false] {
        let dir = setup();
        let repo = dir.path();
        let before = git(repo, &["rev-parse", "HEAD"]);
        if deleted {
            fs::remove_file(repo.join("old/a")).unwrap();
        }
        write_file(repo, "keep", "current");
        commit(repo, "boundary");
        rewrite(
            repo,
            &[
                "--sensitive",
                "--ref",
                "HEAD^..HEAD",
                "--path",
                "old/",
                "--invert-paths",
            ],
        );
        assert_eq!(git(repo, &["rev-parse", "HEAD^"]), before);
        assert_eq!(git(repo, &["ls-tree", "-r", "--name-only", "HEAD"]), "keep");
        assert_eq!(git(repo, &["show", "HEAD:keep"]), "current");
        assert_eq!(git(repo, &["show", "HEAD^:old/a"]), "v1");
    }
}

#[test]
fn reused_external_parent_projects_each_branch_independently() {
    let dir = setup();
    let repo = dir.path();
    let base = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["branch", "side"]);
    write_file(repo, "old/a", "changed");
    commit(repo, "edit");
    git(repo, &["checkout", "-q", "side"]);
    write_file(repo, "keep", "side");
    commit(repo, "other");
    rewrite(
        repo,
        &[
            "--ref",
            "main",
            "--ref",
            "side",
            "--ref",
            &format!("^{base}"),
            "--path-rename",
            "old/:new/",
        ],
    );
    assert_eq!(git(repo, &["show", "main:new/a"]), "changed");
    assert_eq!(git(repo, &["show", "side:new/a"]), "v1");
    for name in ["main", "side"] {
        assert!(git(repo, &["ls-tree", name, "old"]).is_empty());
        assert_eq!(git(repo, &["rev-parse", &format!("{name}^")]), base);
    }
}

#[test]
fn a_renamed_inherited_blob_cannot_bypass_text_replacement() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "keep", "updated");
    commit(repo, "unrelated");
    let rules = tempfile::NamedTempFile::new().unwrap();
    fs::write(rules.path(), "v1==>removed\n").unwrap();
    reject(
        repo,
        &[
            "--ref",
            "HEAD^..HEAD",
            "--path-rename",
            "old/:new/",
            "--replace-text",
            rules.path().to_str().unwrap(),
        ],
        "inherited",
    );
}

#[test]
fn sensitive_boundary_rejects_only_inherited_text_that_would_be_rewritten() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "keep", "updated");
    commit(repo, "boundary");
    let rules = tempfile::NamedTempFile::new().unwrap();
    let path = rules.path().to_str().unwrap();
    for rule in ["v1==>removed", "regex:v[0-9]==>removed"] {
        fs::write(rules.path(), rule).unwrap();
        reject(
            repo,
            &[
                "--sensitive",
                "--ref",
                "HEAD^..HEAD",
                "--replace-text",
                path,
            ],
            "inherited",
        );
    }
    fs::write(rules.path(), "updated==>replaced").unwrap();
    rewrite(
        repo,
        &[
            "--sensitive",
            "--ref",
            "HEAD^..HEAD",
            "--replace-text",
            path,
            "--path-rename",
            "old/:new/",
        ],
    );
    assert_eq!(git(repo, &["show", "HEAD:new/a"]), "v1");
    assert_eq!(git(repo, &["show", "HEAD:keep"]), "replaced");
}

#[test]
fn large_inherited_literals_use_one_checked_batch_across_reused_parents() {
    let dir = setup();
    let repo = dir.path();
    let mut bytes = vec![b'x'; 9 * 1024 * 1024];
    bytes.extend_from_slice(b"TAIL_SENTINEL");
    fs::write(repo.join("old/a"), &bytes).unwrap();
    fs::write(repo.join("old/alias"), &bytes).unwrap();
    commit(repo, "large shared content");
    let oid = git(repo, &["rev-parse", "HEAD:old/a"]);
    git(repo, &["branch", "side"]);
    let parent = git(repo, &["rev-parse", "HEAD"]);
    write_file(repo, "old/a", "replacement");
    fs::remove_file(repo.join("old/alias")).unwrap();
    commit(repo, "overwritten on main");
    git(repo, &["checkout", "-q", "side"]);
    write_file(repo, "keep", "changed");
    commit(repo, "inherited on side");
    let rules = tempfile::NamedTempFile::new().unwrap();
    let excluded = format!("^{parent}");
    let args = [
        "--ref",
        "main",
        "--ref",
        "side",
        "--ref",
        &excluded,
        "--sensitive",
        "--replace-text",
        rules.path().to_str().unwrap(),
    ];
    fs::write(rules.path(), "TAIL_SENTINEL==>removed").unwrap();
    reject(repo, &args, "inherited");

    fs::write(rules.path(), "UNRELATED==>removed").unwrap();
    let mut flags = vec!["--force"];
    flags.extend_from_slice(&args);
    let (out, log) = common::run_cli_with_git_spy(repo, &flags);
    assert!(out.status.success(), "{out:?}");
    let commands = common::git_commands_for_repo(repo, &log);
    assert_eq!(
        commands
            .iter()
            .filter(|args| args == &&["cat-file", "--batch"])
            .count(),
        1,
        "{commands:?}"
    );
    assert_eq!(git(repo, &["rev-parse", "side:old/a"]), oid);
    assert_eq!(git(repo, &["rev-parse", "side:old/alias"]), oid);
    assert_eq!(git(repo, &["show", "main:old/a"]), "replacement");
}

#[test]
fn malformed_or_incomplete_inherited_blob_batch_aborts_publication() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "keep", "edited");
    commit(repo, "boundary");
    let oid = git(repo, &["rev-parse", "HEAD:old/a"]);
    let refs = git(repo, &["show-ref", "--head"]);
    let rules = tempfile::NamedTempFile::new().unwrap();
    fs::write(rules.path(), "unrelated==>new").unwrap();
    for (status, response) in [
        (0, format!("{oid} missing\n")),
        (0, format!("{oid} blob 2\nv")),
        (0, format!("{oid} blob 2\nv1!")),
        (0, format!("{oid} blob 2\nv1\nextra\n")),
        (1, format!("{oid} blob 2\nv1\n")),
    ] {
        let (out, _) = common::run_cli_with_git_fault(
            repo,
            &[
                "--force",
                "--sensitive",
                "--ref",
                "HEAD^..HEAD",
                "--replace-text",
                rules.path().to_str().unwrap(),
            ],
            "cat-file --batch",
            status,
            &response,
        );
        assert!(!out.status.success(), "{out:?}");
        assert_eq!(git(repo, &["show-ref", "--head"]), refs);
        assert!(!repo.join(".git/filter-repo/already_ran").exists());
    }
}

#[test]
fn sensitive_boundary_does_not_scan_removed_or_replaced_entries() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "old/exclude", "v1");
    write_file(repo, "gone", "v1");
    commit(repo, "parent");
    fs::remove_file(repo.join("gone")).unwrap();
    write_file(repo, "old/a", "later");
    commit(repo, "boundary");
    let rules = tempfile::NamedTempFile::new().unwrap();
    fs::write(rules.path(), "v1==>removed").unwrap();
    rewrite(
        repo,
        &[
            "--sensitive",
            "--ref",
            "HEAD^..HEAD",
            "--replace-text",
            rules.path().to_str().unwrap(),
            "--path",
            "old/a",
            "--path",
            "keep",
        ],
    );
    assert_eq!(git(repo, &["show", "HEAD:old/a"]), "later");
    assert_eq!(
        git(repo, &["ls-tree", "-r", "--name-only", "HEAD"]),
        "keep\nold/a"
    );
}

#[cfg(unix)]
#[test]
fn unrelated_range_rules_preserve_raw_path_bytes_in_every_snapshot() {
    for args in [
        &["--max-blob-size", "1M"][..],
        &["--path-rename", "missing/:new/"],
        &["--path", "old/", "--path", "keep"],
    ] {
        let dir = setup();
        let repo = dir.path();
        write_file(repo, "old/a\tb", "first");
        write_file(repo, "old/b\nc", "second");
        commit(repo, "parent");
        write_file(repo, "keep", "updated");
        commit(repo, "boundary");
        write_file(repo, "old/a\tb", "new text");
        fs::remove_file(repo.join("old/b\nc")).unwrap();
        commit(repo, "child");
        let before = git(repo, &["log", "-3", "--format=%T"]);
        let mut flags = vec!["--ref", "HEAD~2..HEAD"];
        flags.extend_from_slice(args);
        rewrite(repo, &flags);
        assert_eq!(git(repo, &["log", "-3", "--format=%T"]), before);
    }
}

/// Model history created on Unix. Git for Windows rejects the path in
/// fast-import, so build the two trees directly without a checkout.
fn compatibility_fixture() -> TempDir {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "--bare", "-q"]);
    git(repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(repo, &["config", "user.name", "Test"]);
    git(repo, &["config", "user.email", "test@example.invalid"]);
    let write = |args: &[&str], input: &str| {
        let mut child = Command::new("git")
            .args(args)
            .current_dir(repo)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{args:?} {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let blob = write(&["hash-object", "-w", "--stdin"], "value");
    let keep = write(&["hash-object", "-w", "--stdin"], "other");
    let inherited = format!("100644 blob {blob}\tbad?name\n");
    let first = write(&["mktree"], &inherited);
    let next = write(
        &["mktree"],
        &format!("{inherited}100644 blob {keep}\tkeep\n"),
    );
    let base = git(repo, &["commit-tree", &first, "-m", "base"]);
    let tip = git(repo, &["commit-tree", &next, "-p", &base, "-m", "child"]);
    git(repo, &["update-ref", "refs/heads/main", &tip]);
    git(repo, &["tag", "pinned", &blob]);
    assert_eq!(
        git(repo, &["ls-tree", "--name-only", "HEAD"]),
        "bad?name\nkeep"
    );
    assert_eq!(
        git(
            repo,
            &["diff-tree", "--no-commit-id", "--name-only", "HEAD"]
        ),
        "keep"
    );
    dir
}

#[test]
fn inherited_compatibility_changes_are_counted_once() {
    for (policy, count, expected) in [
        ("skip", "skipped", "keep"),
        ("sanitize", "sanitized", "bad_name\nkeep"),
    ] {
        let dir = compatibility_fixture();
        let repo = dir.path();
        rewrite(
            repo,
            &[
                "--ref",
                "HEAD^..HEAD",
                "--path-compat-policy",
                policy,
                "--write-report-json",
            ],
        );
        let meta = repo.join("filter-repo");
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(meta.join("report.json")).unwrap()).unwrap();
        let names = git(repo, &["ls-tree", "--name-only", "HEAD"]);
        if cfg!(windows) {
            assert_eq!(names, expected);
            assert_eq!(report["windows_path"]["summary"][count], 1);
            let detail = fs::read_to_string(meta.join("windows-path-report.txt")).unwrap();
            assert!(detail.contains("bad?name"));
        } else {
            assert_eq!(names, "bad?name\nkeep");
            assert!(report.get("windows_path").is_none());
            assert!(!meta.join("windows-path-report.txt").exists());
        }
    }
}

#[cfg(windows)]
#[test]
fn sensitive_skip_without_path_selectors_still_checks_direct_tags() {
    let dir = compatibility_fixture();
    reject(
        dir.path(),
        &["--sensitive", "--no-fetch", "--path-compat-policy", "skip"],
        "tag points to a blob",
    );
}

#[test]
fn deleting_a_source_at_the_boundary_does_not_delete_another_owner() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "new/a", "different owner");
    commit(repo, "occupied destination");
    fs::remove_file(repo.join("old/a")).unwrap();
    commit(repo, "drop old path");
    rewrite(
        repo,
        &["--ref", "HEAD^..HEAD", "--path-rename", "old/:new/"],
    );
    assert_eq!(git(repo, &["show", "HEAD:new/a"]), "different owner");
    assert!(git(repo, &["ls-tree", "HEAD", "old"]).is_empty());
}

#[test]
fn a_standalone_gitmodules_file_can_be_removed_by_size() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, ".gitmodules", "# no gitlinks in this tree\n");
    commit(repo, "plain config");
    rewrite(repo, &["--max-blob-size", "10"]);
    assert!(git(repo, &["ls-tree", "HEAD", ".gitmodules"]).is_empty());
}

#[test]
fn incomplete_boundary_inventories_block_publication() {
    let dir = setup();
    let repo = dir.path();
    write_file(repo, "keep", "changed");
    commit(repo, "next");
    let before = git(repo, &["show-ref", "--head"]);
    for (code, stdout) in [(1, ""), (0, "100644 blob truncated")] {
        let (out, _) = common::run_cli_with_git_fault(
            repo,
            &[
                "--force",
                "--ref",
                "HEAD^..HEAD",
                "--path-rename",
                "old/:new/",
            ],
            "ls-tree --full-tree -rz",
            code,
            stdout,
        );
        assert!(!out.status.success(), "{out:?}");
        assert_eq!(git(repo, &["show-ref", "--head"]), before);
        assert!(!repo.join(".git/filter-repo/already_ran").exists());
    }
}

#[cfg(unix)]
#[test]
fn quoted_git_controls_use_the_same_original_name_as_the_raw_parent_tree() {
    let dir = setup();
    let repo = dir.path();
    let names = ['\x07', '\x08', '\t', '\n', '\x0b', '\x0c', '\r'];
    for version in ["one", "two"] {
        for (n, c) in names.iter().enumerate() {
            write_file(repo, &format!("old/file{c}{n}"), version);
        }
        commit(repo, version);
    }
    rewrite(
        repo,
        &["--ref", "HEAD^..HEAD", "--path-rename", "old/:new/"],
    );
    assert!(git(repo, &["ls-tree", "HEAD", "old"]).is_empty());
    for (n, _) in names.iter().enumerate() {
        assert_eq!(git(repo, &["show", &format!("HEAD:new/file_{n}")]), "two");
    }
}

fn submodule(repo: &Path) {
    let id = git(repo, &["rev-parse", "HEAD"]);
    write_file(
        repo,
        ".gitmodules",
        "[submodule \"dep\"]\n\tpath = vendor/dep\n\turl = ../lib\n",
    );
    git(repo, &["add", ".gitmodules"]);
    git(
        repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            &id,
            "vendor/dep",
        ],
    );
    git(repo, &["commit", "--no-gpg-sign", "-qm", "add gitlink"]);
}

#[test]
fn gitlink_and_configuration_follow_a_single_path_policy() {
    let dir = setup();
    let repo = dir.path();
    submodule(repo);
    for args in [
        &["--path-rename", "vendor/:modules/"][..],
        &["--path-rename", ".gitmodules:new/config"],
        &["--path", "vendor/"],
        &["--path", "vendor/", "--invert-paths"],
        &["--max-blob-size", "10"],
    ] {
        reject(repo, args, ".gitmodules");
    }
    rewrite(repo, &["--path-rename", "old/:new/"]);
    assert!(git(repo, &["ls-tree", "HEAD", "vendor/dep"]).starts_with("160000 commit "));
    assert!(git(repo, &["submodule", "status"]).contains("vendor/dep"));
}

#[test]
fn submodule_and_configuration_can_be_excluded_together() {
    let dir = setup();
    let repo = dir.path();
    submodule(repo);
    rewrite(repo, &["--path", "old/"]);
    assert_eq!(
        git(repo, &["ls-tree", "-r", "--name-only", "HEAD"]),
        "old/a"
    );
}

#[test]
fn untouched_gitlink_is_validated_at_a_range_boundary() {
    let dir = setup();
    let repo = dir.path();
    submodule(repo);
    write_file(repo, "keep", "updated");
    git(repo, &["add", "keep"]);
    git(repo, &["commit", "--no-gpg-sign", "-qm", "next"]);
    reject(
        repo,
        &["--ref", "HEAD^..HEAD", "--path-rename", "vendor/:modules/"],
        ".gitmodules",
    );
    reject(
        repo,
        &["--ref", "HEAD^..HEAD", "--path", "vendor/"],
        ".gitmodules",
    );
    rewrite(repo, &["--ref", "HEAD^..HEAD", "--path", "keep"]);
    assert_eq!(git(repo, &["ls-tree", "-r", "--name-only", "HEAD"]), "keep");
}

#[test]
fn submodule_replaced_by_a_regular_file_can_move_at_a_range_boundary() {
    let dir = setup();
    let repo = dir.path();
    submodule(repo);
    git(repo, &["update-index", "--force-remove", "vendor/dep"]);
    fs::remove_file(repo.join(".gitmodules")).unwrap();
    write_file(repo, "vendor/dep", "ordinary file");
    commit(repo, "turn into a normal file");
    rewrite(
        repo,
        &["--ref", "HEAD^..HEAD", "--path-rename", "vendor/:modules/"],
    );
    assert_eq!(git(repo, &["show", "HEAD:modules/dep"]), "ordinary file");
    assert!(git(repo, &["ls-tree", "HEAD", "vendor"]).is_empty());
    assert!(git(repo, &["ls-tree", "HEAD^", "vendor/dep"]).starts_with("160000 commit "));
}

#[test]
fn a_later_size_filtered_gitmodules_cannot_orphan_an_inherited_gitlink() {
    let dir = setup();
    let repo = dir.path();
    submodule(repo);
    write_file(
        repo,
        ".gitmodules",
        &format!(
            "[submodule \"dep\"]\n\tpath = vendor/dep\n\turl = ../lib\n#{}",
            "x".repeat(100)
        ),
    );
    git(repo, &["add", ".gitmodules"]);
    git(repo, &["commit", "--no-gpg-sign", "-qm", "update config"]);
    reject(repo, &["--max-blob-size", "100"], ".gitmodules");
    reject(
        repo,
        &["--max-blob-size", "100", "--keep-last-small-blob"],
        ".gitmodules",
    );
    reject(
        repo,
        &["--ref", "HEAD^..HEAD", "--max-blob-size", "100"],
        ".gitmodules",
    );
}
