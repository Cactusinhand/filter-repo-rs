//! Git can silently omit refs which do not name commits.
#[allow(dead_code)]
mod common;

use common::{cli_command, run_git, write_file};
use std::fs;
use std::path::Path;
use std::process::Output;

fn git(p: &Path, args: &[&str]) -> String {
    let (rc, out, err) = run_git(p, args);
    assert_eq!(rc, 0, "{args:?} {err}");
    out.trim_end().to_owned()
}

fn fixture(in_tree: bool) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q"]);
    git(p, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(p, &["config", "user.name", "Test"]);
    git(p, &["config", "user.email", "test@example.invalid"]);
    write_file(p, "keep", "kept");
    write_file(p, "data", "old payload\n");
    let oid = git(p, &["hash-object", "-w", "data"]);
    if !in_tree {
        fs::remove_file(p.join("data")).unwrap();
    }
    git(p, &["add", "."]);
    git(p, &["commit", "--no-gpg-sign", "-qm", "first"]);
    git(p, &["tag", "direct", &oid]);
    git(p, &["tag", "-a", "detail", "-m", "describe", &oid]);
    git(p, &["tag", "-a", "deep", "-m", "nested", "detail"]);
    git(p, &["tag", "release"]);
    (dir, oid)
}

fn run(p: &Path, args: &[&str]) -> Output {
    cli_command()
        .current_dir(p)
        .arg("--force")
        .args(args)
        .output()
        .unwrap()
}

fn assert_gone(p: &Path, id: &str) {
    assert!(
        !git(p, &["rev-list", "--all", "--objects", "--no-object-names"])
            .lines()
            .any(|v| v == id)
    );
    git(p, &["fsck", "--full", "--no-dangling"]);
}

#[test]
fn blob_reachable_only_through_tags_counts_once_per_matching_rule() {
    let (repo, oid) = fixture(false);
    let p = repo.path();
    let ids = tempfile::NamedTempFile::new().unwrap();
    fs::write(ids.path(), format!("{oid}\n")).unwrap();
    let output = run(
        p,
        &[
            "--max-blob-size",
            "8",
            "--strip-blobs-with-ids",
            ids.path().to_str().unwrap(),
            "--write-report-json",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(p.join(".git/filter-repo/report.json")).unwrap()).unwrap();
    assert_eq!(report["summary"]["blobs_stripped_by_size"], 1);
    assert_eq!(report["summary"]["blobs_stripped_by_sha"], 1);
    assert_eq!(report["summary"]["blob_tags_removed"], 3);
    assert_eq!(report["samples"], serde_json::json!({}));
    assert_gone(p, &oid);
}

#[test]
fn dropping_a_blob_also_retires_its_direct_and_nested_tags() {
    for in_tree in [false, true] {
        for by_size in [false, true] {
            let (repo, oid) = fixture(in_tree);
            let p = repo.path();
            let ids = tempfile::NamedTempFile::new().unwrap();
            fs::write(ids.path(), format!("{oid}\n")).unwrap();
            let rule = if by_size {
                ["--max-blob-size", "8"]
            } else {
                ["--strip-blobs-with-ids", ids.path().to_str().unwrap()]
            };
            let out = run(
                p,
                &[
                    rule[0],
                    rule[1],
                    "--write-report-json",
                    "--tag-rename",
                    "d:removed-",
                ],
            );
            assert!(out.status.success(), "{out:?}");
            assert_eq!(git(p, &["tag"]), "release");
            assert!(String::from_utf8_lossy(&out.stderr).contains("3 tag"));
            assert_eq!(git(p, &["ls-tree", "--name-only", "HEAD"]), "keep");
            let report: serde_json::Value =
                serde_json::from_slice(&fs::read(p.join(".git/filter-repo/report.json")).unwrap())
                    .unwrap();
            let field = if by_size {
                "blobs_stripped_by_size"
            } else {
                "blobs_stripped_by_sha"
            };
            assert_eq!(report["summary"][field], 1, "{report}");
            assert_eq!(report["summary"]["blob_tags_removed"], 3);
            assert_gone(p, &oid);
        }
    }
}

#[test]
fn tags_follow_replaced_blobs_without_flattening_annotations() {
    for in_tree in [false, true] {
        let (repo, oid) = fixture(in_tree);
        let p = repo.path();
        let rules = tempfile::NamedTempFile::new().unwrap();
        fs::write(rules.path(), b"old==>new\n").unwrap();
        let out = run(
            p,
            &[
                "--replace-text",
                rules.path().to_str().unwrap(),
                "--tag-rename",
                "d:x",
            ],
        );
        assert!(out.status.success(), "{out:?}");
        assert_eq!(git(p, &["tag"]), "release\nxeep\nxetail\nxirect");
        assert_eq!(git(p, &["cat-file", "-t", "xirect"]), "blob");
        assert_eq!(git(p, &["cat-file", "-t", "xetail"]), "tag");
        assert!(git(p, &["cat-file", "-p", "xeep"]).contains("type tag\n"));
        for name in ["xirect", "xetail^{}", "xeep^{}"] {
            assert_eq!(git(p, &["cat-file", "blob", name]), "new payload");
        }
        let map = fs::read_to_string(p.join(".git/filter-repo/ref-map")).unwrap();
        assert!(map.contains("refs/tags/direct refs/tags/xirect"), "{map}");
        assert_gone(p, &oid);
    }
}

#[test]
fn omitted_lightweight_tag_only_blob_can_be_transferred_to_an_empty_target() {
    let (repo, oid) = fixture(false);
    let p = repo.path();
    git(p, &["tag", "-d", "detail", "deep"]);
    let target = tempfile::tempdir().unwrap();
    let t = target.path();
    git(t, &["init", "-q", "--bare"]);
    let out = run(
        p,
        &[
            "--target",
            t.to_str().unwrap(),
            "--no-data",
            "--tag-rename",
            "direct:retained",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(git(t, &["rev-parse", "refs/tags/retained"]), oid);
    assert_eq!(git(t, &["cat-file", "blob", &oid]), "old payload");
    assert_eq!(git(p, &["rev-parse", "refs/tags/direct"]), oid);
    git(t, &["fsck", "--full", "--no-dangling"]);
}

#[test]
fn an_omitted_tag_only_blob_uses_the_same_text_rules_as_a_streamed_blob() {
    let (repo, oid) = fixture(false);
    let p = repo.path();
    git(p, &["tag", "-d", "detail", "deep"]);
    let rules = tempfile::NamedTempFile::new().unwrap();
    fs::write(rules.path(), b"old==>new\n").unwrap();
    let out = run(p, &["--replace-text", rules.path().to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(git(p, &["cat-file", "blob", "direct"]), "new payload");
    assert_gone(p, &oid);
}

#[test]
fn partial_sensitive_operation_leaves_unselected_tags_intact_and_warns() {
    let (repo, oid) = fixture(true);
    let p = repo.path();
    let out = run(p, &["--sensitive", "--max-blob-size", "8", "--ref", "main"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("outside"),
        "{out:?}"
    );
    assert_eq!(git(p, &["rev-parse", "detail^{}"]), oid);
    assert_eq!(git(p, &["ls-tree", "--name-only", "main"]), "keep");
}

#[test]
fn tree_tags_cannot_bypass_selected_blob_filtering() {
    let (repo, _) = fixture(true);
    let p = repo.path();
    git(p, &["tag", "archive", "HEAD^{tree}"]);
    let original = git(p, &["show-ref", "--head"]);
    let out = run(p, &["--max-blob-size", "8"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("tree"),
        "{out:?}"
    );
    assert_eq!(git(p, &["show-ref", "--head"]), original);
    assert!(!p.join(".git/filter-repo/already_ran").exists());
}

#[test]
fn a_range_with_an_excluded_id_in_the_inherited_tree_cannot_claim_success() {
    let (repo, oid) = fixture(true);
    let p = repo.path();
    write_file(p, "other", "another");
    git(p, &["add", "other"]);
    git(p, &["commit", "-qm", "unchanged target", "--no-gpg-sign"]);
    let ids = tempfile::NamedTempFile::new().unwrap();
    fs::write(ids.path(), format!("{oid}\n")).unwrap();
    let before = git(p, &["show-ref", "--head"]);
    let out = run(
        p,
        &[
            "--ref",
            "HEAD^..HEAD",
            "--strip-blobs-with-ids",
            ids.path().to_str().unwrap(),
            "--path-rename",
            "other:changed",
        ],
    );
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("still reachable"),
        "{out:?}"
    );
    assert_eq!(git(p, &["show-ref", "--head"]), before);
    assert!(!p.join(".git/filter-repo/already_ran").exists());
}

#[test]
fn a_short_reachability_result_cannot_authorize_publication() {
    let (repo, _) = fixture(true);
    let p = repo.path();
    let before = git(p, &["show-ref", "--head"]);
    let (out, _) = common::run_cli_with_git_fault(
        p,
        &["--force", "--max-blob-size", "8"],
        "rev-list --objects --no-object-names",
        0,
        "0000000000000000000000000000000000000000\n",
    );
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(git(p, &["show-ref", "--head"]), before);
    assert!(!p.join(".git/filter-repo/already_ran").exists());
}

#[test]
fn size_limits_also_check_unchanged_content_in_an_excluded_parent() {
    let (repo, _) = fixture(true);
    let p = repo.path();
    write_file(p, "other", "tiny");
    git(p, &["add", "other"]);
    git(p, &["commit", "-qm", "next", "--no-gpg-sign"]);
    let before = git(p, &["show-ref", "--head"]);
    let out = run(p, &["--ref", "HEAD^..HEAD", "--max-blob-size", "8"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("still reachable"),
        "{out:?}"
    );
    assert_eq!(git(p, &["show-ref", "--head"]), before);
}

#[test]
fn unrelated_text_rules_cannot_bypass_a_size_limit_at_a_range_boundary() {
    let (dir, _) = fixture(true);
    let p = dir.path();
    write_file(p, "other", "tiny");
    git(p, &["add", "other"]);
    git(p, &["commit", "-qm", "next", "--no-gpg-sign"]);
    let before = git(p, &["show-ref", "--head"]);
    let rules = tempfile::NamedTempFile::new().unwrap();
    for rule in ["miss==>new", "tiny==>an expanded value"] {
        fs::write(rules.path(), rule).unwrap();
        let out = run(
            p,
            &[
                "--ref",
                "HEAD^..HEAD",
                "--max-blob-size",
                "8",
                "--replace-text",
                rules.path().to_str().unwrap(),
                "--path-rename",
                "other:moved",
            ],
        );
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("oversized blob"),
            "{out:?}"
        );
        assert_eq!(git(p, &["show-ref", "--head"]), before);
        assert!(!p.join(".git/filter-repo/already_ran").exists());
    }
}

#[test]
fn size_limits_apply_to_originals_even_when_the_replacement_is_larger() {
    let (dir, _) = fixture(false);
    let p = dir.path();
    write_file(p, "other", "tiny");
    git(p, &["add", "other"]);
    git(p, &["commit", "-qm", "next", "--no-gpg-sign"]);
    let rules = tempfile::NamedTempFile::new().unwrap();
    fs::write(rules.path(), b"tiny==>an expanded value\n").unwrap();
    let out = run(
        p,
        &[
            "--ref",
            "HEAD^..HEAD",
            "--max-blob-size",
            "8",
            "--replace-text",
            rules.path().to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(git(p, &["show", "HEAD:other"]), "an expanded value");
}

#[test]
fn sensitive_path_removal_cannot_silently_leave_a_tag_on_the_original() {
    for mode in ["id", "report", "payload", "miss", "same", "preview"] {
        let (dir, oid) = fixture(true);
        let p = dir.path();
        let before = git(p, &["show-ref", "--head"]);
        let rules = tempfile::NamedTempFile::new().unwrap();
        let mut args = vec![
            "--sensitive",
            "--no-fetch",
            "--path",
            "data",
            "--invert-paths",
        ];
        match mode {
            "report" => args.push("--write-report"),
            "payload" => args.push("--dump-streams"),
            "miss" | "same" => {
                fs::write(
                    rules.path(),
                    if mode == "same" {
                        "old==>old"
                    } else {
                        "missing"
                    },
                )
                .unwrap();
                args.extend(["--replace-text", rules.path().to_str().unwrap()]);
            }
            "preview" => args.push("--preview-json"),
            _ => {}
        }
        let out = run(p, &args);
        assert!(!out.status.success(), "{mode}: {out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("tag") || err.contains("still reachable"),
            "{out:?}"
        );
        assert_eq!(git(p, &["show-ref", "--head"]), before);
        assert_eq!(git(p, &["rev-parse", "deep^{}"]), oid);
        assert!(!p.join(".git/filter-repo/already_ran").exists());
    }
}

#[test]
fn sensitive_tagged_paths_allow_actual_content_removal_and_unrelated_tags() {
    for action in ["strip", "replace", "unrelated", "ordinary"] {
        let (dir, oid) = fixture(action != "unrelated");
        let p = dir.path();
        let rules = tempfile::NamedTempFile::new().unwrap();
        let mut args = vec!["--path", "data", "--invert-paths"];
        if action != "ordinary" {
            args.extend(["--sensitive", "--no-fetch"]);
        }
        if action == "strip" || action == "replace" {
            let flag = if action == "strip" {
                fs::write(rules.path(), &oid).unwrap();
                "--strip-blobs-with-ids"
            } else {
                fs::write(rules.path(), "old==>new").unwrap();
                "--replace-text"
            };
            args.extend([flag, rules.path().to_str().unwrap()]);
        }
        let out = run(p, &args);
        assert!(out.status.success(), "{action}: {out:?}");
        if action == "strip" || action == "replace" {
            assert_gone(p, &oid);
        } else {
            assert_eq!(git(p, &["rev-parse", "deep^{}"]), oid);
            assert_eq!(
                String::from_utf8_lossy(&out.stderr).contains("tag points to a blob"),
                action == "ordinary"
            );
        }
    }
}
