//! The old and rewritten tips can agree even when intermediate trees do not.
#[allow(dead_code)]
mod common;

use common::{cli_command, run_git, write_file};
use std::fs;
use std::path::Path;

fn git(repo: &Path, args: &[&str]) -> String {
    let (code, stdout, stderr) = run_git(repo, args);
    assert_eq!(code, 0, "git {args:?}: {stderr}");
    stdout.trim_end().to_owned()
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q"]);
    git(repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(repo, &["config", "user.name", "Test"]);
    git(repo, &["config", "user.email", "test@example.invalid"]);
    write_file(repo, "main.txt", "main");
    commit(repo, "main");
    dir
}

fn commit(repo: &Path, description: &str) -> String {
    git(repo, &["add", "-A"]);
    git(
        repo,
        &[
            "commit",
            "--allow-empty",
            "--no-gpg-sign",
            "-qm",
            description,
        ],
    );
    git(repo, &["rev-parse", "HEAD"])
}

fn mapped(repo: &Path, oid: &str) -> String {
    fs::read_to_string(repo.join(".git/filter-repo/commit-map"))
        .unwrap()
        .lines()
        .find_map(|l| {
            l.split_once(' ')
                .filter(|(old, _)| *old == oid)
                .map(|(_, new)| new.to_owned())
        })
        .unwrap()
}

#[test]
fn a_tag_spanning_independent_roots_does_not_graft_them_together() {
    let seed = fixture();
    let repo = seed.path();
    // Only the tag is left pointing at this unrelated merge. Git therefore
    // reuses one temporary refs/tags/... name for both parentless commits.
    let mut roots = vec![];
    for name in ["left", "right"] {
        git(repo, &["checkout", "--orphan", name]);
        git(repo, &["rm", "-qrf", "."]);
        write_file(repo, name, name);
        roots.push(commit(repo, name));
    }
    git(
        repo,
        &[
            "merge",
            "--allow-unrelated-histories",
            "--no-ff",
            "-m",
            "merge",
            "left",
        ],
    );
    git(repo, &["tag", "-a", "release", "-m", "release"]);
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["branch", "-D", "left", "right"]);
    let dir = tempfile::tempdir().unwrap();
    git(
        repo,
        &[
            "clone",
            "--no-local",
            "-q",
            ".",
            dir.path().to_str().unwrap(),
        ],
    );
    let repo = dir.path();
    let result = cli_command()
        .current_dir(repo)
        .args(["--path-rename", ":moved/", "--tag-rename", "release:v1"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        git(repo, &["rev-list", "--all", "--max-parents=0", "--count"]),
        "3"
    );
    for (old, name) in roots.iter().zip(["left", "right"]) {
        let id = mapped(repo, old);
        assert_eq!(git(repo, &["show", "-s", "--format=%P", &id]), "");
        assert_eq!(
            git(repo, &["ls-tree", "-r", "--name-only", &id]),
            format!("moved/{name}")
        );
    }
    assert_eq!(
        git(repo, &["show", "-s", "--format=%P", "v1^{}"]),
        format!("{} {}", mapped(repo, &roots[1]), mapped(repo, &roots[0]))
    );
    git(repo, &["fsck", "--full", "--no-dangling"]);
}

#[test]
fn auto_pruning_keeps_a_preexisting_empty_release_commit_but_drops_newly_empty_changes() {
    let seed = fixture();
    let repo = seed.path();
    let release = commit(repo, "publish release");
    git(repo, &["tag", "-a", "release", "-m", "release"]);
    write_file(repo, "drop.tmp", "filtered");
    let filtered = commit(repo, "drop");
    let out = cli_command()
        .current_dir(repo)
        .args([
            "--force",
            "--path",
            "main.txt",
            "--path-rename",
            "main.txt:renamed",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        git(repo, &["show", "-s", "--format=%s", "release^{}"]),
        "publish release"
    );
    assert_eq!(
        git(repo, &["rev-parse", "release^{}"]),
        mapped(repo, &release)
    );
    assert_eq!(mapped(repo, &filtered), "0".repeat(filtered.len()));
    assert_eq!(git(repo, &["rev-list", "--count", "HEAD"]), "2");
}

#[test]
fn path_pruning_collapses_only_newly_redundant_merge_parents() {
    for (extra, prune) in [
        (&[][..], true),
        (&["--prune-degenerate", "always"], true),
        (&["--prune-degenerate", "never"], false),
        (&["--no-ff"], false),
    ] {
        let dir = fixture();
        let repo = dir.path();
        let root = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "-qb", "side"]);
        write_file(repo, "drop", "off scope");
        let hidden = commit(repo, "hidden side");
        git(repo, &["checkout", "-q", "main"]);
        write_file(repo, "main.txt", "still here");
        let first = commit(repo, "survives");
        git(repo, &["merge", "--no-ff", "-qm", "merge side", "side"]);
        let merge = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["tag", "-a", "point", "-m", "merged"]);
        git(repo, &["branch", "also"]);
        let out = cli_command()
            .current_dir(repo)
            .args(["--force", "--path", "main.txt"])
            .args(extra)
            .output()
            .unwrap();
        assert!(out.status.success(), "{extra:?} {out:?}");
        let head = git(repo, &["rev-parse", "HEAD"]);
        let zero = "0".repeat(merge.len());
        assert_eq!(mapped(repo, &hidden), zero);
        assert_eq!(git(repo, &["rev-parse", "side"]), mapped(repo, &root));
        if prune {
            assert_eq!(mapped(repo, &merge), zero, "{extra:?}");
            assert_eq!(head, mapped(repo, &first));
        } else {
            assert_eq!(mapped(repo, &merge), head);
            assert_eq!(
                git(repo, &["show", "-s", "--format=%P", "HEAD"]),
                format!("{} {}", mapped(repo, &first), mapped(repo, &root))
            );
        }
        assert_eq!(git(repo, &["rev-parse", "point^{}"]), head);
        assert_eq!(git(repo, &["rev-parse", "also"]), head);
        assert_eq!(git(repo, &["show", "HEAD:main.txt"]), "still here");
        git(repo, &["fsck", "--full", "--no-dangling"]);
    }
}

#[test]
fn an_unchanged_tree_does_not_discard_a_side_with_independent_history() {
    let dir = fixture();
    let repo = dir.path();
    git(repo, &["checkout", "-qb", "side"]);
    write_file(repo, "main.txt", "side");
    let kept = commit(repo, "independent side change");
    write_file(repo, "unselected", "last change disappears");
    commit(repo, "side noise");
    git(repo, &["checkout", "-q", "main"]);
    write_file(repo, "main.txt", "first");
    let first = commit(repo, "main survives");
    git(
        repo,
        &["merge", "-s", "ours", "-qm", "intentional merge", "side"],
    );
    let merge = git(repo, &["rev-parse", "HEAD"]);
    let out = cli_command()
        .current_dir(repo)
        .args(["--force", "--path", "main.txt"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(git(repo, &["rev-parse", "HEAD"]), mapped(repo, &merge));
    assert_eq!(
        git(repo, &["show", "-s", "--format=%P", "HEAD"]),
        format!("{} {}", mapped(repo, &first), mapped(repo, &kept))
    );
    assert_eq!(git(repo, &["show", "HEAD:main.txt"]), "first");
    assert_eq!(git(repo, &["show", "HEAD^2:main.txt"]), "side");
}

#[test]
fn octopus_pruning_requires_every_side_to_be_covered_by_the_first_parent() {
    for independent in [false, true] {
        let dir = fixture();
        let repo = dir.path();
        let root = git(repo, &["rev-parse", "HEAD"]);
        let mut sides = Vec::new();
        for side in ["one", "two"] {
            git(repo, &["checkout", "-qb", side, &root]);
            if independent && side == "two" {
                write_file(repo, "main.txt", "side");
                commit(repo, "independent");
            }
            write_file(repo, side, "ignored");
            sides.push(commit(repo, "ignored change"));
            git(repo, &["checkout", "-q", "main"]);
        }
        write_file(repo, "main.txt", "first");
        let first = commit(repo, "survives");
        git(
            repo,
            &["merge", "-s", "ours", "-qm", "octopus", "one", "two"],
        );
        let merge = git(repo, &["rev-parse", "HEAD"]);
        let out = cli_command()
            .current_dir(repo)
            .args(["--force", "--path", "main.txt", "--write-report-json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let zero = "0".repeat(merge.len());
        assert!(sides.iter().all(|old| mapped(repo, old) == zero));
        let head = git(repo, &["rev-parse", "HEAD"]);
        if independent {
            assert_eq!(mapped(repo, &merge), head);
            assert_eq!(git(repo, &["show", "two:main.txt"]), "side");
            git(repo, &["merge-base", "--is-ancestor", "two", "HEAD"]);
        } else {
            assert_eq!(mapped(repo, &merge), zero);
            assert_eq!(head, mapped(repo, &first));
        }
        assert_eq!(git(repo, &["show", "HEAD:main.txt"]), "first");
        git(repo, &["fsck", "--full", "--no-dangling"]);
    }
}

#[test]
fn output_ref_lock_leaves_every_original_ref_and_head_untouched() {
    let seed = fixture();
    let p = seed.path();
    git(p, &["tag", "before"]);
    let old = git(p, &["show-ref", "--head"]);
    write_file(p, ".git/refs/tags/before.lock", "blocked");
    let r = cli_command()
        .current_dir(p)
        .args([
            "--force",
            "--tag-rename",
            "before:after",
            "--path-rename",
            "main.txt:moved",
        ])
        .output()
        .unwrap();
    assert!(!r.status.success(), "{r:?}");
    assert_eq!(git(p, &["show-ref", "--head"]), old);
    assert_eq!(git(p, &["status", "--porcelain"]), "");
    assert!(!p.join(".git/filter-repo/already_ran").exists());
}

#[test]
fn unrelated_git_environment_cannot_redirect_a_rewrite() {
    let a = fixture();
    let b = fixture();
    let old = git(b.path(), &["show-ref", "--head"]);
    let res = cli_command()
        .current_dir(a.path())
        .args(["--force", "--path-rename", "main.txt:changed"])
        .env("GIT_DIR", b.path().join(".git"))
        .output()
        .unwrap();
    assert!(!res.status.success(), "{res:?}");
    assert_eq!(git(b.path(), &["show-ref", "--head"]), old);
    assert!(a.path().join("main.txt").exists());
}

#[test]
fn an_export_failure_cannot_publish_an_already_completed_import() {
    let seed = fixture();
    let p = seed.path();
    let old = git(p, &["show-ref", "--head"]);
    let input="feature done\ncommit refs/heads/added\nmark :1\ncommitter Example <test@example.org> 1600000000 +0000\ndata 5\ntest\n\ndone\n";
    let (out, _) =
        common::run_cli_with_git_fault(p, &["--force", "--quiet"], "fast-export --all", 128, input);
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(git(p, &["show-ref", "--head"]), old);
    assert!(!p.join(".git/filter-repo/already_ran").exists());
}

#[test]
fn nested_tags_keep_both_layers_and_messages_after_a_rename() {
    let seed = fixture();
    let p = seed.path();
    git(p, &["tag", "-a", "-m", "leaf", "v1"]);
    git(p, &["tag", "-a", "-m", "outer", "v2", "v1"]);
    let out = cli_command()
        .current_dir(p)
        .args([
            "--force",
            "--tag-rename",
            "v:new-",
            "--path-rename",
            "main.txt:changed",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let tag = git(p, &["cat-file", "-p", "refs/tags/new-2"]);
    assert!(
        tag.contains("\ntype tag\n") && tag.ends_with("outer"),
        "{tag}"
    );
    assert_eq!(
        git(p, &["rev-parse", "new-2^{}"]),
        git(p, &["rev-parse", "HEAD"])
    );
}

#[test]
fn a_successful_but_truncated_export_is_never_a_successful_preview_or_rewrite() {
    let repo = fixture();
    let p = repo.path();
    let before = git(p, &["show-ref", "--head"]);
    for flags in [&["--force", "--preview-json"][..], &["--force"]] {
        let (out, _) =
            common::run_cli_with_git_fault(p, flags, "fast-export --all", 0, "feature done\n");
        assert!(!out.status.success(), "{out:?}");
        assert_eq!(git(p, &["show-ref", "--head"]), before);
        assert!(!p.join(".git/filter-repo/already_ran").exists());
    }
}

#[test]
fn a_broken_ref_is_not_an_empty_source_even_when_forced() {
    let repo = fixture();
    let p = repo.path();
    let before = git(p, &["rev-parse", "main"]);
    write_file(p, ".git/refs/tags/broken", "not an object id\n");
    let out = cli_command()
        .current_dir(p)
        .args(["--force", "--path-rename", "main.txt:lost"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(git(p, &["rev-parse", "main"]), before);
    assert!(!p.join(".git/filter-repo/already_ran").exists());
}

#[test]
fn an_unusual_origin_fetch_mapping_cannot_delete_other_remote_refs() {
    let repo = fixture();
    let p = repo.path();
    git(p, &["remote", "add", "origin", "."]);
    git(
        p,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/archive/*",
        ],
    );
    git(p, &["update-ref", "refs/remotes/archive/pinned", "HEAD"]);
    let before = git(p, &["show-ref", "--head"]);
    let out = cli_command()
        .current_dir(p)
        .args(["--force", "--path-rename", "main.txt:new"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(git(p, &["show-ref", "--head"]), before);
    assert_eq!(git(p, &["remote"]), "origin");
}

#[test]
fn a_direct_origin_head_does_not_disappear_during_migration() {
    let repo = fixture();
    let p = repo.path();
    git(p, &["update-ref", "refs/remotes/origin/HEAD", "HEAD"]);
    write_file(p, "file", "data");
    commit(p, "post");
    let before = git(p, &["show-ref", "--head"]);
    let out = cli_command()
        .current_dir(p)
        .args(["--force", "--path-rename", "main.txt:new"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(git(p, &["show-ref", "--head"]), before);
}

#[test]
fn a_shallow_boundary_or_graft_cannot_be_silently_baked_into_history() {
    for file in [".git/shallow", ".git/info/grafts"] {
        let repo = fixture();
        let p = repo.path();
        let head = git(p, &["rev-parse", "HEAD"]);
        write_file(p, file, &format!("{head}\n"));
        let out = cli_command()
            .current_dir(p)
            .args(["--force", "--partial", "--path-rename", "main.txt:lost"])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert_eq!(git(p, &["rev-parse", "HEAD"]), head);
        assert!(!p.join(".git/filter-repo/already_ran").exists());
    }
}

#[test]
fn a_successful_update_ref_exit_without_the_updates_is_not_success() {
    let dir = fixture();
    let p = dir.path();
    let before = git(p, &["show-ref", "--head"]);
    let (out, _) = common::run_cli_with_git_fault(
        p,
        &["--force", "--path-rename", "main.txt:new"],
        "update-ref --no-deref --stdin",
        0,
        "",
    );
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(git(p, &["show-ref", "--head"]), before);
    assert!(!p.join(".git/filter-repo/already_ran").exists());
    assert!(!p.join(".git/filter-repo/commit-map").exists());
}

#[test]
fn a_selector_with_no_positive_ref_cannot_report_success() {
    for selector in ["^HEAD", "HEAD:main.txt"] {
        let repo = fixture();
        let p = repo.path();
        let out = cli_command()
            .current_dir(p)
            .args([
                "--force",
                "--ref",
                selector,
                "--path-rename",
                "main.txt:new",
            ])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{selector} {out:?}");
        assert!(!p.join(".git/filter-repo/already_ran").exists());
    }
}

#[test]
fn a_tracked_edit_during_export_blocks_publication() {
    let src = fixture();
    let clone = tempfile::tempdir().unwrap();
    let p = clone.path();
    git(
        src.path(),
        &["clone", "--no-local", "-q", ".", p.to_str().unwrap()],
    );
    let before = git(p, &["show-ref", "--head"]);
    // The spy forwards a real export, but simulates an editor saving during it.
    let (out, log) = common::run_cli_with_concurrent_edit(
        p,
        &["--path-rename", "main.txt:new"],
        &p.join("main.txt"),
    );
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(fs::read(p.join("main.txt")).unwrap(), b"concurrent edit");
    assert_eq!(git(p, &["show-ref", "--head"]), before);
    assert!(!p.join(".git/filter-repo/already_ran").exists());
    assert!(common::find_git_command(&common::git_commands_for_repo(p, &log), "reset").is_none());
}

#[test]
fn a_partial_clone_cannot_be_published_as_complete() {
    let repo = fixture();
    let p = repo.path();
    write_file(p, ".git/objects/pack/pack-fixture.promisor", "");
    let before = git(p, &["show-ref", "--head"]);
    let out = cli_command()
        .current_dir(p)
        .args(["--force", "--no-fetch", "--path-rename", "main.txt:new"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(git(p, &["show-ref", "--head"]), before);
    assert!(!p.join(".git/filter-repo/already_ran").exists());
}

#[test]
fn large_ref_publication_preserves_aliases_pruned_tips_and_renames() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let repo = fixture();
    let p = repo.path();
    let root = git(p, &["rev-parse", "HEAD"]);
    write_file(p, "new", "retained");
    let middle = commit(p, "changed");
    write_file(p, "excluded", "filtered");
    let end = commit(p, "to prune");
    git(p, &["tag", "-a", "-m", "top", "v0"]);
    git(p, &["tag", "-a", "-m", "outer", "v1", "v0"]);
    let mut payload = Vec::new();
    for i in 0..150 {
        let key = if i % 2 == 0 { "heads/work" } else { "tags/v" };
        let target = [&root, &middle, &end][i % 3];
        writeln!(payload, "create refs/{key}-{i} {target}").unwrap();
    }
    let mut proc = Command::new("git")
        .current_dir(p)
        .args(["update-ref", "--stdin"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    proc.stdin.take().unwrap().write_all(&payload).unwrap();
    assert!(proc.wait().unwrap().success());
    let out = cli_command()
        .current_dir(p)
        .args([
            "--force",
            "--partial",
            "--tag-rename",
            "v:t",
            "--branch-rename",
            "work:branch",
            "--path",
            "main.txt",
            "--path",
            "new",
            "--path-rename",
            "main.txt:renamed",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let root = mapped(p, &root);
    let middle = mapped(p, &middle);
    assert_eq!(mapped(p, &end), "0".repeat(40));
    assert_eq!(git(p, &["rev-parse", "main"]), middle);
    let refs = git(p, &["show-ref"]);
    assert_eq!(refs.lines().count(), 153);
    for i in 0..150 {
        let key = if i % 2 == 0 { "heads/branch" } else { "tags/t" };
        let expected = if i % 3 == 0 { &root } else { &middle };
        assert!(
            refs.lines()
                .any(|s| s == format!("{expected} refs/{key}-{i}")),
            "{i}: {refs}"
        );
    }
    assert_eq!(git(p, &["rev-parse", "t1^{}"]), middle);
    assert!(git(p, &["cat-file", "tag", "t1"])
        .starts_with(&format!("object {}\n", git(p, &["rev-parse", "t0"]))));
    git(p, &["fsck", "--full", "--no-dangling"]);
}

#[test]
fn missing_required_blob_does_not_survive_an_id_only_export() {
    let repo = fixture();
    let p = repo.path();
    let before = git(p, &["rev-parse", "HEAD"]);
    let oid = git(p, &["rev-parse", "HEAD:main.txt"]);
    let loose = p.join(".git/objects").join(&oid[..2]).join(&oid[2..]);
    fs::remove_file(loose).unwrap();
    let out = cli_command()
        .current_dir(p)
        .args(["--force", "--partial", "--path-rename", "main.txt:new"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(git(p, &["rev-parse", "HEAD"]), before);
    assert!(!p.join(".git/filter-repo/already_ran").exists());
}

#[test]
fn shared_common_directory_cannot_masquerade_as_an_independent_target() {
    let repo = fixture();
    let p = repo.path();
    let before = git(p, &["show-ref", "--head"]);
    let target = tempfile::tempdir().unwrap();
    let admin = target.path().join(".git");
    fs::create_dir(&admin).unwrap();
    fs::write(
        admin.join("commondir"),
        format!("{}\n", p.join(".git").display()),
    )
    .unwrap();
    fs::write(admin.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    assert_eq!(
        git(target.path(), &["rev-parse", "HEAD"]),
        git(p, &["rev-parse", "HEAD"])
    );
    let out = cli_command()
        .current_dir(p)
        .args([
            "--force",
            "--target",
            target.path().to_str().unwrap(),
            "--path-rename",
            "main.txt:new",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("share refs"),
        "{out:?}"
    );
    assert_eq!(git(p, &["show-ref", "--head"]), before);
    assert!(!admin.join("filter-repo").exists());
}
