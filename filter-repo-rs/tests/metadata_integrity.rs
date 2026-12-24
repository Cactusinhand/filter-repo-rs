//! Git can export a syntactically valid stream while silently omitting
//! unrepresentable metadata. Exercise that boundary with real objects.
#[allow(dead_code)]
mod common;

use common::{cli_command, run_cli_with_git_fault, run_git};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const ACTOR: &str = "Example <test@example.invalid> 1700000000 +0000";

fn object_commit(
    repo: &Path,
    tree: &str,
    parents: &[&str],
    extra: &str,
    msg: &str,
    name: &str,
) -> String {
    let edges = parents
        .iter()
        .map(|p| format!("parent {p}\n"))
        .collect::<String>();
    let body = format!("tree {tree}\n{edges}author {ACTOR}\ncommitter {ACTOR}\n{extra}\n{msg}\n");
    raw(repo, "commit", &body, name)
}

#[test]
fn restoring_metadata_preserves_external_merge_parents() {
    for format in ["sha1", "sha256"] {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let (rc, _, err) = run_git(p, &["init", "-q", &format!("--object-format={format}")]);
        if rc != 0 && (err.contains("unknown option") || err.contains("unknown hash algorithm")) {
            if format == "sha256" {
                continue;
            }
            git(p, &["init", "-q"]);
        } else {
            assert_eq!(rc, 0, "{err}");
        }
        git(p, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        std::fs::write(p.join("new"), b"one").unwrap();
        git(p, &["add", "new"]);
        let external_tree = git(p, &["write-tree"]);
        let external = object_commit(p, &external_tree, &[], "", "root", "refs/heads/base");
        git(p, &["mv", "new", "old"]);
        let inside_tree = git(p, &["write-tree"]);
        let inside = object_commit(
            p,
            &inside_tree,
            &[],
            "change-id root-identity\n",
            "root",
            "refs/heads/main",
        );
        std::fs::write(p.join("keep"), b"two").unwrap();
        git(p, &["add", "keep"]);
        let child_tree = git(p, &["write-tree"]);
        let child = object_commit(p, &child_tree, &[&inside], "", "child", "refs/heads/main");
        object_commit(
            p,
            &child_tree,
            &[&child, &external],
            "",
            "merge",
            "refs/heads/main",
        );
        let out = run(p, &["--ref", "base..main", "--path-rename", "old:new"]);
        assert!(out.status.success(), "{format}: {out:?}");
        assert_eq!(git(p, &["rev-parse", "main^2"]), external);
        assert_eq!(git(p, &["rev-parse", "base"]), external);
        assert_ne!(git(p, &["rev-parse", "main^1^"]), external);
        assert!(git(p, &["cat-file", "commit", "main^1^"]).contains("\nchange-id root-identity\n"));
        assert_eq!(git(p, &["show", "main:new"]), "one");
        git(p, &["fsck", "--strict", "--full", "--no-dangling"]);
    }
}

#[test]
fn identical_intermediate_commits_keep_their_own_parents_tips_and_tags() {
    let dir = fixture();
    let p = dir.path();
    let tree = git(p, &["write-tree"]);
    let one = object_commit(p, &tree, &[], "change-id one\n", "same", "refs/heads/main");
    let two = object_commit(p, &tree, &[], "change-id two\n", "same", "refs/heads/other");
    git(p, &["tag", "-a", "one", "-m", "annotation", &one]);
    git(p, &["tag", "two", &two]);
    git(p, &["tag", "-a", "nested", "-m", "outer", "one"]);
    let left = object_commit(p, &tree, &[&one], "", "tip", "refs/heads/main");
    let right = object_commit(p, &tree, &[&two], "", "tip", "refs/heads/other");
    let result = run(p, &["--path-rename", "old:new"]);
    assert!(result.status.success(), "{result:?}");
    let map = std::fs::read_to_string(p.join(".git/filter-repo/commit-map")).unwrap();
    let find = |oid: &str| {
        map.lines()
            .find_map(|row| row.strip_prefix(&format!("{oid} ")))
            .unwrap()
    };
    assert_ne!(find(&left), find(&right));
    for (branch, tag, parent, tip, value) in [
        ("main", "one^{}", &one, &left, "one"),
        ("other", "two", &two, &right, "two"),
    ] {
        assert_eq!(git(p, &["rev-parse", branch]), find(tip));
        assert_eq!(git(p, &["rev-parse", &format!("{branch}^")]), find(parent));
        assert_eq!(git(p, &["rev-parse", tag]), find(parent));
        assert!(git(p, &["cat-file", "commit", find(parent)])
            .contains(&format!("\nchange-id {value}\n")));
    }
    assert_eq!(git(p, &["rev-parse", "nested^{}"]), find(&one));
    git(p, &["fsck", "--strict", "--full", "--no-dangling"]);
}

#[test]
fn message_links_follow_first_and_subsequent_rewrites() {
    let dir = fixture();
    let p = dir.path();
    let tree = git(p, &["write-tree"]);
    let root = object_commit(
        p,
        &tree,
        &[],
        "change-id first\n",
        "initial",
        "refs/heads/main",
    );
    let cite = |id: &str| format!("see {id} and {}", &id[..12]);
    object_commit(p, &tree, &[&root], "", &cite(&root), "refs/heads/main");
    git(p, &["tag", "-a", "top", "-m", &cite(&root)]);
    for rule in ["old:middle", "middle:new"] {
        let out = run(p, &["--path-rename", rule]);
        assert!(out.status.success(), "{out:?}");
        let parent = git(p, &["rev-parse", "HEAD^"]);
        assert_ne!(parent, root);
        assert_eq!(git(p, &["log", "-1", "--format=%s"]), cite(&parent));
        assert!(git(p, &["cat-file", "tag", "top"]).ends_with(&cite(&parent)));
        git(p, &["fsck", "--strict", "--full", "--no-dangling"]);
    }
}

#[test]
fn ambiguous_abbreviations_are_preserved_even_if_the_other_commit_is_exported_later() {
    for order in [["main", "other"], ["other", "main"]] {
        let dir = fixture();
        let p = dir.path();
        let tree = git(p, &["write-tree"]);
        // Two SHA-1 roots with the same eight leading digits. The first
        // reference is made by a descendant of only one of the roots.
        let left = object_commit(p, &tree, &[], "", "sample 11449", "refs/heads/main");
        let right = object_commit(p, &tree, &[], "", "sample 16677", "refs/heads/other");
        assert_eq!(&left[..8], "e58b819b");
        assert_eq!(&right[..8], &left[..8]);
        let cite = |id: &str| format!("commit e58b819b and {id} and {}", &id[..12]);
        object_commit(p, &tree, &[&left], "", &cite(&left), "refs/heads/main");
        let result = run(
            p,
            &[
                "--ref",
                order[0],
                "--ref",
                order[1],
                "--path-rename",
                "old:new",
            ],
        );
        assert!(result.status.success(), "{result:?}");
        let parent = git(p, &["rev-parse", "main^"]);
        assert_ne!(parent, left);
        assert_eq!(git(p, &["log", "-1", "--format=%s", "main"]), cite(&parent));
    }
}

#[test]
fn seeded_map_does_not_turn_decimal_counters_into_references() {
    let dir = fixture();
    let p = dir.path();
    let tree = git(p, &["write-tree"]);
    let id = object_commit(p, &tree, &[], "", "sample 46", "refs/heads/main");
    assert_eq!(&id[..8], "82402537");
    let msg = "chore 82402537, issue #82402537, commit 82402537";
    object_commit(p, &tree, &[&id], "", msg, "refs/heads/main");
    let meta = p.join(".git/filter-repo");
    std::fs::create_dir_all(&meta).unwrap();
    std::fs::write(meta.join("commit-map"), format!("{id} {id}\n")).unwrap();
    let out = run(p, &["--path-rename", "old:new"]);
    assert!(out.status.success(), "{out:?}");
    let parent = git(p, &["rev-parse", "HEAD^"]);
    assert_ne!(parent, id);
    assert_eq!(
        git(p, &["log", "-1", "--format=%s"]),
        format!("chore 82402537, issue #82402537, commit {}", &parent[..8])
    );
}

#[test]
fn decimal_git_citations_survive_rename_without_rewriting_issue_numbers_and_counters() {
    let dir = fixture();
    let repo = dir.path();
    let tree = git(repo, &["write-tree"]);
    let id = object_commit(repo, &tree, &[], "", "sample 46", "refs/heads/main");
    assert_eq!(&id[..8], "82402537");
    let message = |short: &str| {
        format!(
            "Introduced in {short}.\n\nRegression introduced by {short} (v1).\n\
         Compare {short}...abcdef12 and abcdef12..{short}.\n\
         In {short} (sample 46, 2023-11-14)\n\
         As of {short} (sample\n46), not 82402537 (sample 47).\n\
         Issue 82402537 (sample 46) is still an issue.\n\
         Follow-up to {short}. Merge commit '{short}'.\n\
         https://example.invalid/project/commit/{short}#commitcomment-82402537\n\
         {short} (sample 46, 2023-11-14)\n\
         chore 82402537, fixes #82402537, issue 82402537, in 82402537, build 82402537"
        )
    };
    let old = message(&id[..8]);
    object_commit(repo, &tree, &[&id], "", &old, "refs/heads/main");
    git(repo, &["tag", "-a", "release", "-m", &old]);
    let out = run(repo, &["--path-rename", "old:new"]);
    assert!(out.status.success(), "{out:?}");
    let new = git(repo, &["rev-parse", "HEAD^"]);
    assert_ne!(new, id);
    let expected = message(&new[..8]);
    assert_eq!(git(repo, &["log", "-1", "--format=%B"]), expected);
    assert!(git(repo, &["cat-file", "tag", "release"]).ends_with(&expected));
}

#[test]
fn historical_message_ids_follow_the_current_import_and_custom_ref_tips() {
    let dir = fixture();
    let p = dir.path();
    let tree = git(p, &["write-tree"]);
    let id = object_commit(p, &tree, &[], "change-id kept\n", "root", "refs/heads/main");
    let old = "a".repeat(40);
    let cite = |id: &str| format!("commit {id} and {}", &id[..12]);
    let child = object_commit(p, &tree, &[&id], "", &cite(&old), "refs/heads/main");
    git(p, &["update-ref", "refs/custom/saved", &child]);
    git(p, &["update-ref", "refs/custom/copy", &child]);
    git(p, &["tag", "-a", "top", "-m", &cite(&old)]);
    let meta = p.join(".git/filter-repo");
    std::fs::create_dir_all(&meta).unwrap();
    // Put the historical reference at the tail of a map large enough to
    // exercise the deferred reader through both commits and tags.
    let mut map = std::io::BufWriter::new(std::fs::File::create(meta.join("commit-map")).unwrap());
    for i in 1..=13_000 {
        writeln!(map, "{i:040x} {i:040x}").unwrap();
    }
    writeln!(map, "{old} {id}").unwrap();
    map.flush().unwrap();
    drop(map);
    let out = run(p, &["--path-rename", "old:new"]);
    assert!(out.status.success(), "{out:?}");
    let parent = git(p, &["rev-parse", "HEAD^"]);
    assert_ne!(parent, id);
    assert_eq!(git(p, &["log", "-1", "--format=%s"]), cite(&parent));
    assert!(git(p, &["cat-file", "tag", "top"]).ends_with(&cite(&parent)));
    for reference in ["refs/custom/saved", "refs/custom/copy"] {
        assert_eq!(
            git(p, &["rev-parse", reference]),
            git(p, &["rev-parse", "HEAD"])
        );
    }
    git(p, &["fsck", "--strict", "--full", "--no-dangling"]);
}

#[test]
fn temporary_message_collision_does_not_merge_independent_branches() {
    let dir = fixture();
    let p = dir.path();
    let tree = git(p, &["write-tree"]);
    let plain = object_commit(p, &tree, &[], "", "root", "refs/heads/main");
    let actual = object_commit(
        p,
        &tree,
        &[],
        "change-id original\n",
        "root",
        "refs/heads/main",
    );
    let left = object_commit(
        p,
        &tree,
        &[],
        "",
        &format!("see {actual}"),
        "refs/heads/left",
    );
    let right = object_commit(
        p,
        &tree,
        &[],
        "",
        &format!("see {plain}"),
        "refs/heads/right",
    );
    for _ in 0..2 {
        let out = run(p, &["--max-blob-size", "10M"]);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(git(p, &["rev-parse", "left"]), left);
        assert_eq!(git(p, &["rev-parse", "right"]), right);
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let (rc, out, error) = run_git(repo, args);
    assert_eq!(rc, 0, "{args:?} {error}");
    out.trim_end().to_owned()
}

fn fixture() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let p = temp.path();
    git(p, &["init", "-q"]);
    git(p, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(p, &["config", "user.name", "Test"]);
    git(p, &["config", "user.email", "example@example.invalid"]);
    git(p, &["config", "core.autocrlf", "false"]);
    std::fs::write(p.join("keep"), b"one\n").unwrap();
    std::fs::write(p.join("old"), b"two\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "--no-gpg-sign", "-qm", "base"]);
    temp
}

fn raw(repo: &Path, kind: &str, body: &str, reference: &str) -> String {
    let mut child = Command::new("git")
        .current_dir(repo)
        .args(["hash-object", "-w", "-t", kind, "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(body.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let id = String::from_utf8(out.stdout).unwrap().trim().to_owned();
    git(repo, &["update-ref", reference, &id]);
    id
}

fn run(repo: &Path, flags: &[&str]) -> Output {
    cli_command()
        .current_dir(repo)
        .env_remove("FRRS_DEBUG")
        .env_remove("FILTER_REPO_RS_CONFIG")
        .args(["--force", "--quiet"])
        .args(flags)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn reject(repo: &Path, flags: &[&str], why: &str) {
    let before = git(repo, &["show-ref", "--head"]);
    for preview in [true, false] {
        let mut args = flags.to_vec();
        if preview {
            args.push("--preview-json");
        }
        let out = run(repo, &args);
        assert!(!out.status.success(), "{args:?} {out:?}");
        let msg = String::from_utf8_lossy(&out.stderr);
        assert!(msg.contains(why), "{args:?} {msg}");
        assert!(!msg.contains("private-"), "{msg}");
        if preview {
            let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(json["status"], "error");
        }
        assert_eq!(git(repo, &["show-ref", "--head"]), before);
        assert_eq!(git(repo, &["status", "--porcelain"]), "");
        assert!(!repo.join(".git/filter-repo/already_ran").exists());
        assert!(!repo.join(".git/filter-repo/commit-map").exists());
    }
}

#[test]
fn selected_notes_are_never_processed_as_ordinary_paths() {
    let temp = fixture();
    let p = temp.path();
    git(p, &["notes", "--ref=review", "add", "-m", "private-note"]);
    let notes = git(p, &["rev-parse", "refs/notes/review"]);
    let old = git(p, &["rev-parse", "HEAD"]);
    reject(p, &["--path", "keep"], "Git notes");
    reject(p, &["--path-rename", "old:new"], "Git notes");
    reject(p, &["--ref", "refs/notes/review"], "Git notes");
    let out = run(p, &["--ref", "main", "--path-rename", "old:new"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(git(p, &["rev-parse", "refs/notes/review"]), notes);
    assert_eq!(
        git(p, &["notes", "--ref=review", "show", &old]),
        "private-note"
    );
    assert_eq!(git(p, &["show", "HEAD:new"]), "two");
}

#[test]
fn a_hidden_annotation_cannot_lose_a_suffix_at_nul() {
    let temp = fixture();
    let p = temp.path();
    let head = git(p, &["rev-parse", "HEAD"]);
    let body = format!(
        "object {head}\ntype commit\ntag inner\ntagger {ACTOR}\n\n{}\0private-tail\n",
        "a".repeat(65536)
    );
    let inner = raw(p, "tag", &body, "refs/tags/inner");
    git(p, &["tag", "-a", "outer", "-m", "outer", "inner"]);
    git(p, &["tag", "-d", "inner"]);
    reject(p, &["--ref", "refs/tags/outer"], "NUL byte");
    let backup_dir = tempfile::tempdir().unwrap();
    let bundle = backup_dir.path().join("original.bundle");
    let out = run(p, &["--backup", "--backup-path", bundle.to_str().unwrap()]);
    assert!(!out.status.success(), "{out:?}");
    git(p, &["bundle", "verify", bundle.to_str().unwrap()]);
    let restored = backup_dir.path().join("restored.git");
    git(
        p,
        &[
            "clone",
            "--mirror",
            bundle.to_str().unwrap(),
            restored.to_str().unwrap(),
        ],
    );
    assert_eq!(
        git(&restored, &["cat-file", "tag", &inner]),
        body.trim_end()
    );
    let out = run(p, &["--ref", "main", "--path-rename", "old:new"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(git(p, &["cat-file", "tag", &inner]), body.trim_end());
}

#[test]
fn unknown_tag_and_commit_headers_never_disappear_silently() {
    let temp = fixture();
    let p = temp.path();
    let tree = git(p, &["rev-parse", "HEAD^{tree}"]);
    let head = git(p, &["rev-parse", "HEAD"]);
    let tag = format!("object {head}\ntype commit\ntag example\ntagger {ACTOR}\nx-build private-label\n\nrelease\n");
    raw(p, "tag", &tag, "refs/tags/example");
    reject(
        p,
        &["--path-rename", "old:new"],
        "annotated tag has an unsupported",
    );
    let commit = format!("tree {tree}\nparent {head}\nauthor {ACTOR}\ncommitter {ACTOR}\nx-build private-label\n\nrelease\n");
    let id = raw(p, "commit", &commit, "refs/heads/main");
    reject(
        p,
        &["--ref", "main", "--path-rename", "old:new"],
        "commit has an unsupported",
    );

    // An excluded parent still contributes its tree but is not rewritten.
    std::fs::write(p.join("keep"), b"next\n").unwrap();
    git(p, &["commit", "--no-gpg-sign", "-qam", "tip"]);
    let out = run(p, &["--ref", "HEAD^..HEAD", "--write-report-json"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(git(p, &["rev-parse", "HEAD^"]), id);
    assert_eq!(git(p, &["cat-file", "commit", &id]), commit.trim_end());
}

#[test]
fn change_id_is_preserved_through_descendants_tags_aliases_and_marks() {
    let temp = fixture();
    let p = temp.path();
    let base = git(p, &["rev-parse", "HEAD"]);
    let tree = git(p, &["rev-parse", "HEAD^{tree}"]);
    let body = format!("tree {tree}\nparent {base}\nauthor {ACTOR}\ncommitter {ACTOR}\nchange-id abcdefghijklmnopqrstuvwxyz\n\nrelease\n");
    let middle = raw(p, "commit", &body, "refs/heads/main");
    git(p, &["tag", "mid"]);
    git(p, &["tag", "-a", "anno", "-m", "metadata"]);
    git(p, &["tag", "-a", "nested", "-m", "outer", "anno"]);
    git(p, &["tag", "alias", "nested"]);
    std::fs::write(p.join("keep"), b"changed").unwrap();
    git(p, &["commit", "-qam", "new tip", "--no-gpg-sign"]);
    let tip = git(p, &["rev-parse", "HEAD"]);
    git(p, &["tag", "-a", "top", "-m", "descendant"]);
    let out = run(p, &["--path-rename", "old:new"]);
    assert!(out.status.success(), "{out:?}");
    let current = git(p, &["rev-parse", "HEAD"]);
    let parent = git(p, &["rev-parse", "HEAD^"]);
    assert_ne!(current, tip);
    assert_ne!(parent, middle);
    let data = git(p, &["cat-file", "commit", "HEAD^"]);
    assert!(
        data.contains("\nchange-id abcdefghijklmnopqrstuvwxyz\n\nrelease"),
        "{data}"
    );
    assert_eq!(git(p, &["show", "HEAD^:new"]), "two");
    assert_eq!(git(p, &["rev-parse", "top^{}"]), current);
    for target in ["mid", "anno^{}", "nested^{}", "alias^{}"] {
        assert_eq!(git(p, &["rev-parse", target]), parent);
    }
    let map = std::fs::read_to_string(p.join(".git/filter-repo/commit-map")).unwrap();
    assert!(map.lines().any(|s| s == format!("{tip} {current}")));
    assert!(map.lines().any(|s| s == format!("{middle} {parent}")));
    git(p, &["fsck", "--strict", "--full", "--no-dangling"]);
}

#[test]
fn live_message_ids_use_final_change_id_targets_even_for_cached_abbreviations() {
    let dir = fixture();
    let p = dir.path();
    let tree = git(p, &["rev-parse", "HEAD^{tree}"]);
    let body =
        format!("tree {tree}\nauthor {ACTOR}\ncommitter {ACTOR}\nchange-id unique-id\n\nfirst\n");
    let original = raw(p, "commit", &body, "refs/heads/main");
    let message = format!("see {original} {} literal deadbeef", &original[..12]);
    git(
        p,
        &["commit", "--no-gpg-sign", "--allow-empty", "-qm", &message],
    );
    git(p, &["tag", "-a", "top", "-m", &message]);
    let meta = p.join(".git/filter-repo");
    std::fs::create_dir_all(&meta).unwrap();
    std::fs::write(meta.join("commit-map"), format!("{original} {original}\n")).unwrap();
    let out = run(p, &["--path-rename", "old:new"]);
    assert!(out.status.success(), "{out:?}");
    let parent = git(p, &["rev-parse", "HEAD^"]);
    let expected = format!("see {parent} {} literal deadbeef", &parent[..12]);
    assert_eq!(git(p, &["log", "-1", "--format=%s"]), expected);
    assert!(git(p, &["cat-file", "tag", "top"]).ends_with(&expected));
    assert_eq!(
        git(p, &["rev-parse", "top^{}"]),
        git(p, &["rev-parse", "HEAD"])
    );
}

#[test]
fn sha256_change_id_survives_large_metadata_and_deferred_branch_tips() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let (rc, _, error) = run_git(p, &["init", "-q", "--object-format=sha256"]);
    if rc != 0 && (error.contains("unknown option") || error.contains("unknown hash algorithm")) {
        return;
    }
    assert_eq!(rc, 0, "{error}");
    git(p, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(p, &["config", "user.name", "Test"]);
    git(p, &["config", "user.email", "example@example.invalid"]);
    std::fs::write(p.join("old"), "test").unwrap();
    git(p, &["add", "."]);
    let tree = git(p, &["write-tree"]);
    let message = "abcdefghijk".repeat(28000);
    let body = format!(
        "tree {tree}\nauthor {ACTOR}\ncommitter {ACTOR}\nchange-id test-sha-256\n\n{message}\n"
    );
    let original = raw(p, "commit", &body, "refs/heads/main");
    for i in 0..130 {
        git(p, &["branch", &format!("topic-{i}")]);
    }
    git(p, &["tag", "-a", "-m", "annotated", "feature"]);
    let result = run(p, &["--path-rename", "old:new"]);
    assert!(result.status.success(), "{result:?}");
    let head = git(p, &["rev-parse", "HEAD"]);
    assert_ne!(head, original);
    assert_eq!(head.len(), 64);
    assert_eq!(git(p, &["rev-parse", "feature^{}"]), head);
    assert_eq!(git(p, &["rev-parse", "topic-129"]), head);
    assert_eq!(
        git(p, &["cat-file", "commit", "HEAD"]),
        body.replacen(&tree, &git(p, &["rev-parse", "HEAD^{tree}"]), 1)
            .trim_end()
    );
    git(p, &["fsck", "--strict", "--full", "--no-dangling"]);
}

#[test]
fn rejected_metadata_pack_never_reaches_target_refs_or_maps() {
    let dir = fixture();
    let p = dir.path();
    let tree = git(p, &["rev-parse", "HEAD^{tree}"]);
    let body =
        format!("tree {tree}\nauthor {ACTOR}\ncommitter {ACTOR}\nchange-id unique-id\n\ncommit\n");
    let old = raw(p, "commit", &body, "refs/heads/main");
    for status in [0, 1] {
        let (out, _) = run_cli_with_git_fault(
            p,
            &["--force", "--path-rename", "old:new"],
            "index-pack --stdin --strict",
            status,
            "",
        );
        assert!(!out.status.success(), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("metadata pack"));
        assert_eq!(git(p, &["rev-parse", "HEAD"]), old);
        assert!(!p.join(".git/filter-repo/commit-map").exists());
        assert!(!p.join(".git/filter-repo/already_ran").exists());
    }
}

#[test]
fn embedded_merge_tags_warn_without_echoing_the_envelope() {
    let temp = fixture();
    let p = temp.path();
    let tree = git(p, &["rev-parse", "HEAD^{tree}"]);
    let left = git(p, &["rev-parse", "HEAD"]);
    let right = git(p, &["commit-tree", &tree, "-m", "right"]);
    let body = format!("tree {tree}\nparent {left}\nparent {right}\nauthor {ACTOR}\ncommitter {ACTOR}\nmergetag object {right}\n type commit\n tag release\n tagger {ACTOR}\n \n private-envelope\n\nmerge\n");
    raw(p, "commit", &body, "refs/heads/main");
    let plan = filter_repo_rs::Options {
        source: p.into(),
        target: p.into(),
        dry_run: true,
        ..Default::default()
    }
    .validated_rewrite_plan()
    .unwrap();
    let result = filter_repo_rs::run_plan(plan).unwrap();
    assert_eq!(
        result
            .warnings
            .iter()
            .filter(|w| w.code() == "embedded_merge_tags")
            .count(),
        1
    );
    for flags in [&["--dry-run"][..], &["--path-rename", "old:new"]] {
        let out = run(p, flags);
        let msg = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(msg.matches("mergetag").count(), 1, "{msg}");
        assert!(!msg.contains("private-"), "{msg}");
    }
}

#[test]
fn a_closed_metadata_pipe_preserves_the_incomplete_cat_file_diagnostic() {
    let dir = fixture();
    let repo = dir.path();
    // More than 1 MiB of IDs. The test reader exits successfully without
    // consuming any input, so the writer can fail before we observe EOF.
    let mut importer = Command::new("git")
        .current_dir(repo)
        .args(["fast-import", "--quiet", "--done"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = std::io::BufWriter::new(importer.stdin.take().unwrap());
    for _ in 0..32768 {
        writeln!(
            input,
            "commit refs/heads/batch\ncommitter {ACTOR}\ndata 1\nx\n"
        )
        .unwrap();
    }
    writeln!(input, "done").unwrap();
    input.flush().unwrap();
    drop(input);
    assert!(importer.wait().unwrap().success());
    assert_eq!(git(repo, &["rev-list", "--count", "batch"]), "32768");
    let before = git(repo, &["show-ref", "--head"]);
    let (out, _) = run_cli_with_git_fault(
        repo,
        &["--force", "--dry-run", "--write-report-json"],
        "cat-file --buffer --batch",
        0,
        "",
    );
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("incomplete cat-file batch response"),
        "{out:?}"
    );
    assert_eq!(git(repo, &["show-ref", "--head"]), before);
    assert!(!repo.join(".git/filter-repo/preview/report.json").exists());
}

#[test]
fn a_short_metadata_batch_or_failed_reader_cannot_publish() {
    let temp = fixture();
    let p = temp.path();
    let refs = git(p, &["show-ref", "--head"]);
    for status in [0, 128] {
        let (out, _) = run_cli_with_git_fault(
            p,
            &["--force", "--path-rename", "old:new"],
            "cat-file --buffer --batch",
            status,
            "",
        );
        assert!(!out.status.success(), "{out:?}");
        let expected = if status == 0 {
            "incomplete cat-file batch response"
        } else {
            "git cat-file --buffer --batch failed"
        };
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(expected),
            "{out:?}"
        );
        assert_eq!(git(p, &["show-ref", "--head"]), refs);
        assert!(!p.join(".git/filter-repo/already_ran").exists());
    }
}
