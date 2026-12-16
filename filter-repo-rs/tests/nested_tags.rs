//! A peeled tag alone cannot prove the identity of its intermediate objects.
#[allow(dead_code)]
mod common;

use common::{cli_command, run_git};
use std::fs;
use std::path::Path;

fn git(repo: &Path, args: &[&str]) -> String {
    let (status, stdout, stderr) = run_git(repo, args);
    assert_eq!(status, 0, "{args:?}: {stderr}");
    stdout.trim_end().to_owned()
}

fn fixture(blob: bool, names: &[&str]) -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    let p = repo.path();
    git(p, &["init", "-q"]);
    populate(p, blob, names);
    repo
}

fn populate(p: &Path, blob: bool, names: &[&str]) {
    git(p, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(p, &["config", "user.name", "Test"]);
    git(p, &["config", "user.email", "test@example.invalid"]);
    fs::write(p.join("old"), b"original\n").unwrap();
    git(p, &["add", "old"]);
    git(p, &["commit", "-qm", "root", "--no-gpg-sign"]);
    let mut target = git(p, &["rev-parse", if blob { "HEAD:old" } else { "HEAD" }]);
    for name in names {
        git(
            p,
            &["tag", "-a", "-m", &format!("message {name}"), name, &target],
        );
        target = git(p, &["rev-parse", &format!("refs/tags/{name}")]);
    }
}

fn rewrite(p: &Path, args: &[&str]) {
    let out = cli_command()
        .current_dir(p)
        .args([
            "--force",
            "--path-rename",
            "old:new",
            "--tag-rename",
            "v:new-",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    git(p, &["fsck", "--full", "--no-dangling"]);
}

fn direct_target(p: &Path, object: &str, kind: &str, name: &str, message: &str) -> String {
    let tag = git(p, &["cat-file", "tag", object]);
    let (first, body) = tag.split_once('\n').unwrap();
    assert!(
        body.starts_with(&format!("type {kind}\ntag {name}\n")),
        "{object}: {tag}"
    );
    assert!(
        body.ends_with(&format!("\n\nmessage {message}")),
        "{object}: {tag}"
    );
    first.strip_prefix("object ").unwrap().to_owned()
}

#[test]
fn nested_annotations_point_to_the_actual_renamed_tags_in_both_export_orders() {
    for names in [["v1", "v2", "v3"], ["v3", "v2", "v1"]] {
        let repo = fixture(false, &names);
        let p = repo.path();
        rewrite(p, &[]);
        assert_eq!(git(p, &["tag"]), "new-1\nnew-2\nnew-3");
        let mut expected = git(p, &["rev-parse", "HEAD"]);
        for (i, original) in names.iter().enumerate() {
            let renamed = original.replacen('v', "new-", 1);
            let id = git(p, &["rev-parse", &renamed]);
            assert_eq!(
                direct_target(
                    p,
                    &id,
                    if i == 0 { "commit" } else { "tag" },
                    &renamed,
                    original
                ),
                expected
            );
            expected = id;
        }
    }
}

#[test]
fn selecting_only_the_outer_tag_preserves_hidden_names_and_unselected_refs() {
    for orphan in [false, true] {
        let repo = fixture(false, &["v1", "v2", "v3"]);
        let p = repo.path();
        if orphan {
            git(p, &["tag", "-d", "v1", "v2"]);
        }
        let original = git(
            p,
            &["for-each-ref", "refs/heads", "refs/tags/v1", "refs/tags/v2"],
        );
        rewrite(p, &["--ref", "refs/tags/v3"]);
        assert_eq!(
            git(
                p,
                &["for-each-ref", "refs/heads", "refs/tags/v1", "refs/tags/v2"]
            ),
            original
        );
        assert_eq!(
            git(p, &["tag"]),
            if orphan { "new-3" } else { "new-3\nv1\nv2" }
        );
        let middle = direct_target(p, "new-3", "tag", "new-3", "v3");
        let inner = direct_target(p, &middle, "tag", "v2", "v2");
        let commit = direct_target(p, &inner, "commit", "v1", "v1");
        assert_eq!(git(p, &["show", &format!("{commit}:new")]), "original");
        let map = fs::read_to_string(p.join(".git/filter-repo/ref-map")).unwrap();
        assert_eq!(map.trim(), "refs/tags/v3 refs/tags/new-3");
    }
}

#[test]
fn replacing_the_tagged_blob_keeps_the_outer_tag_bound_to_the_rewritten_inner_tag() {
    let repo = fixture(true, &["v1", "v2"]);
    let p = repo.path();
    fs::write(p.join(".git/rules"), b"original==>updated\n").unwrap();
    rewrite(p, &["--replace-text", ".git/rules"]);
    assert_eq!(git(p, &["tag"]), "new-1\nnew-2");
    let inner = direct_target(p, "new-2", "tag", "new-2", "v2");
    assert_eq!(inner, git(p, &["rev-parse", "new-1"]));
    let blob = direct_target(p, &inner, "blob", "new-1", "v1");
    assert_eq!(blob, git(p, &["rev-parse", "HEAD:new"]));
    assert_eq!(git(p, &["cat-file", "blob", &blob]), "updated");
}

#[test]
fn unsupported_exporter_refuses_nested_tags_without_publishing() {
    let repo = fixture(false, &["v1", "v2"]);
    let p = repo.path();
    let before = git(p, &["show-ref", "--head"]);
    let out = cli_command()
        .current_dir(p)
        .args([
            "--force",
            "--debug-mode",
            "--no-mark-tags",
            "--path-rename",
            "old:new",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--mark-tags"),
        "{out:?}"
    );
    assert_eq!(git(p, &["show-ref", "--head"]), before);
    assert!(!p.join(".git/filter-repo/already_ran").exists());
}

#[test]
fn hidden_tag_cannot_hijack_a_selected_tag_with_an_unrelated_target() {
    let repo = fixture(false, &["old", "v2"]);
    let p = repo.path();
    git(p, &["tag", "-d", "old"]);
    git(p, &["tag", "-a", "-m", "other", "old", "HEAD"]);
    let before = git(p, &["show-ref", "--head"]);
    let out = cli_command()
        .current_dir(p)
        .args(["--force", "--path-rename", "old:new"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("nested tag name conflicts"),
        "{out:?}"
    );
    assert_eq!(git(p, &["show-ref", "--head"]), before);
    assert!(!p.join(".git/filter-repo/already_ran").exists());
}

#[test]
fn unrenamed_tags_keep_the_original_nested_object_ids_on_a_noop() {
    let repo = fixture(false, &["v3", "v2", "v1"]);
    let p = repo.path();
    git(p, &["tag", "alias", "v3"]);
    let before = git(p, &["show-ref", "--head"]);
    let out = cli_command()
        .current_dir(p)
        .arg("--force")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(git(p, &["show-ref", "--head"]), before);
    assert!(!p.join(".git/filter-repo/ref-map").exists());
}

#[test]
fn aliases_to_a_nested_annotation_keep_one_object_even_if_only_the_alias_is_selected() {
    for partial in [false, true] {
        let repo = fixture(false, &["v1", "v2"]);
        let p = repo.path();
        git(p, &["tag", "valias", "v1"]);
        let original = git(p, &["rev-parse", "v1"]);
        rewrite(
            p,
            if partial {
                &["--ref", "valias", "--ref", "v2"]
            } else {
                &[]
            },
        );
        let inner = direct_target(p, "new-2", "tag", "new-2", "v2");
        assert_eq!(inner, git(p, &["rev-parse", "new-alias"]));
        if partial {
            assert_eq!(original, git(p, &["rev-parse", "v1"]));
            direct_target(p, &inner, "commit", "v1", "v1");
        } else {
            assert_eq!(inner, git(p, &["rev-parse", "new-1"]));
            direct_target(p, &inner, "commit", "new-1", "v1");
        }
    }
}

#[test]
fn sha256_intermediate_resets_preserve_full_width_tag_marks() {
    let repo = tempfile::tempdir().unwrap();
    let p = repo.path();
    let (status, _, error) = run_git(p, &["init", "-q", "--object-format=sha256"]);
    if status != 0 && (error.contains("unknown option") || error.contains("unknown hash algorithm"))
    {
        return;
    }
    assert_eq!(status, 0, "{error}");
    populate(p, false, &["v1", "v2"]);
    rewrite(p, &[]);
    let inner = direct_target(p, "new-2", "tag", "new-2", "v2");
    assert_eq!(inner.len(), 64);
    assert_eq!(inner, git(p, &["rev-parse", "new-1"]));
    assert_eq!(git(p, &["tag"]), "new-1\nnew-2");
}

#[test]
fn renamed_ref_can_retain_an_annotation_whose_original_name_is_no_longer_a_ref() {
    // Some historical tags in git/git were renamed without recreating
    // their tag objects. Their objects still embed the original names.
    let repo = fixture(false, &["historical"]);
    let p = repo.path();
    git(p, &["tag", "v1", "historical"]);
    git(p, &["tag", "-d", "historical"]);
    rewrite(p, &[]);
    assert_eq!(git(p, &["tag"]), "new-1");
    let commit = direct_target(p, "new-1", "commit", "historical", "historical");
    assert_eq!(commit, git(p, &["rev-parse", "HEAD"]));
}
