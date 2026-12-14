//! End-to-end output captured from v1.1.0 before extracting the Git session.
use serde_json::{json, Value};
use std::{fs, io::Write, process::Stdio};

#[allow(dead_code)] // The shared init_repo fixture uses wall-clock commit times.
mod common;

// Fixed identities, timestamps, modes and bytes keep the SHA-1 maps reproducible.
const HISTORY: &[u8] = b"commit refs/heads/main
mark :1
committer Tester <test@example.org> 1600000000 +0000
data 5
base
M 100644 inline src/file
data 1
a
M 100644 inline src/file.bak
data 1
b

commit refs/heads/main
mark :2
committer Tester <test@example.org> 1600000001 +0000
data 5
drop
from :1
M 100644 inline other
data 1
c

commit refs/heads/main
mark :3
committer Tester <test@example.org> 1600000002 +0000
data 4
tip
from :2
M 100644 inline src/file
data 1
d

tag v1
from :3
tagger Tester <test@example.org> 1600000003 +0000
data 3
v1
done
";

#[test]
fn byte_prefix_and_renames_preserve_history_maps_and_report() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    let git = |args: &[&str]| {
        let (code, out, err) = common::run_git(repo, args);
        assert_eq!(code, 0, "git {args:?}: {err}");
        out
    };
    git(&["-c", "init.defaultObjectFormat=sha1", "init", "-q"]);
    git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
    let mut seed = std::process::Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(repo)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    seed.stdin.take().unwrap().write_all(HISTORY).unwrap();
    assert!(seed.wait().unwrap().success());
    git(&["reset", "--hard"]);

    let out = common::cli_command()
        .current_dir(repo)
        .env_remove("FILTER_REPO_RS_CONFIG")
        .args([
            "--force",
            "--path",
            "src/file",
            "--path-rename",
            "src/:app/",
            "--branch-rename",
            "main:trunk",
            "--tag-rename",
            "v:release-",
            "--write-report-json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    let tip = "2f44d849accc7f85f3920901ea912a26513433a3";
    assert_eq!(git(&["symbolic-ref", "HEAD"]).trim(), "refs/heads/trunk");
    assert_eq!(git(&["rev-parse", "HEAD"]).trim(), tip);
    assert_eq!(git(&["rev-parse", "release-1^{}"]).trim(), tip);
    assert_eq!(
        git(&["ls-tree", "-r", "--name-only", "HEAD"]),
        "app/file\napp/file.bak\n"
    );
    let read = |name: &str| fs::read_to_string(repo.join(".git/filter-repo").join(name)).unwrap();
    assert_eq!(
        read("commit-map"),
        format!("88721b7a08cae606ef6f3d722fd5e49d20059fc2 027aa065282cb15dbcb222694136a953d9fe157c\n\
                 df1dc37fa3c8133807cd731f5f83d21ce8d6ae0c 0000000000000000000000000000000000000000\n\
                 d52fd0b4a63c9c01b37cfcc1a0fcabf7eb070303 {tip}\n")
    );
    assert_eq!(
        read("ref-map"),
        "refs/heads/main refs/heads/trunk\nrefs/tags/v1 refs/tags/release-1\n"
    );
    let report: Value = serde_json::from_str(&read("report.json")).unwrap();
    assert_eq!(
        report["statistics"],
        json!({"commits_processed":3,"blobs_processed":4,"refs_rewritten":2})
    );
}
