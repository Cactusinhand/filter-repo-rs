//! A materialized blob is length-framed and may be larger than a message.
#[allow(dead_code)]
mod common;
use common::{cli_command, run_git};
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::{tempdir, TempDir};

fn git(repo: &Path, args: &[&str]) -> String {
    let (code, stdout, stderr) = run_git(repo, args);
    assert_eq!(code, 0, "git {args:?}: {stderr}");
    stdout.trim_end().to_string()
}

fn repo() -> TempDir {
    let dir = tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["config", "user.name", "Test"]);
    git(dir.path(), &["config", "user.email", "test@example.org"]);
    fs::write(dir.path().join("keep"), b"keep").unwrap();
    git(dir.path(), &["add", "keep"]);
    git(dir.path(), &["commit", "--no-gpg-sign", "-qm", "base"]);
    dir
}

#[test]
fn an_oversized_discard_still_requires_the_declared_payload() {
    let temp = repo();
    let path = temp.path();
    let oid = git(path, &["rev-parse", "HEAD:keep"]);
    fs::write(
        path.join(".git/stream"),
        format!("blob\nmark :1\noriginal-oid {oid}\ndata 524288001\nshort"),
    )
    .unwrap();
    fs::write(path.join(".git/ids"), &oid).unwrap();
    fs::write(path.join(".git/rules"), b"a==>b\n").unwrap();
    for filter in [
        vec![],
        vec!["--max-blob-size", "100"],
        vec!["--strip-blobs-with-ids", ".git/ids"],
        vec!["--replace-text", ".git/rules"],
    ] {
        let out = cli_command()
            .current_dir(path)
            .args([
                "--force",
                "--debug-mode",
                "--dry-run",
                "--fe_stream_override",
                ".git/stream",
                "--write-report",
            ])
            .args(&filter)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{filter:?}: {err}");
        assert!(err.contains("incomplete blob payload"), "{filter:?}: {err}");
        assert!(!path.join(".git/filter-repo/preview/report.txt").exists());
    }
}

#[test]
fn large_literal_replacements_are_ordered_binary_safe_and_length_framed() {
    let temp = repo();
    let path = temp.path();
    let mut data = vec![b'z'; 16 * 1024 * 1024 - 2];
    let mut expected = data.clone();
    data.extend_from_slice(b"XYzz\x00\xffotherXY");
    expected.extend_from_slice(b"maskedzz\x00\xffmasked");
    fs::write(path.join("binary.dat"), &data).unwrap();
    git(path, &["add", "binary.dat"]);
    git(path, &["commit", "--no-gpg-sign", "-qm", "binary"]);
    fs::write(
        path.join(".git/rules"),
        b"XY==>middle\nmiddle==>masked\nother==>\n",
    )
    .unwrap();
    let out = cli_command()
        .current_dir(path)
        .args([
            "--force",
            "--replace-text",
            ".git/rules",
            "--write-report-json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let head = Command::new("git")
        .current_dir(path)
        .args(["show", "HEAD:binary.dat"])
        .output()
        .unwrap();
    assert!(head.status.success());
    assert_eq!(head.stdout.len(), expected.len());
    assert!(head.stdout == expected);
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(path.join(".git/filter-repo/report.json")).unwrap())
            .unwrap();
    assert_eq!(report["summary"]["blobs_modified"], 1);
    assert_eq!(git(path, &["show", "HEAD:keep"]), "keep");
}

#[test]
fn oversized_regex_data_has_an_explicit_error_and_never_runs_partial_rules() {
    let temp = repo();
    let path = temp.path();
    fs::write(
        path.join(".git/stream"),
        b"blob\nmark :1\ndata 524288001\nshort",
    )
    .unwrap();
    fs::write(path.join(".git/rules"), b"regex:private-pattern==>z\n").unwrap();
    let out = cli_command()
        .current_dir(path)
        .args([
            "--force",
            "--debug-mode",
            "--dry-run",
            "--fe_stream_override",
            ".git/stream",
            "--replace-text",
            ".git/rules",
        ])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1));
    assert!(err.contains("regex/glob"), "{err}");
    assert!(!err.contains("private-pattern"));
}

#[test]
fn isolated_import_does_not_repack_unchanged_content() {
    let temp = repo();
    let p = temp.path();
    for i in 0..160 {
        fs::write(p.join(format!("file{i}")), format!("fixture {i}")).unwrap();
    }
    git(p, &["add", "."]);
    git(p, &["commit", "--no-gpg-sign", "-qm", "bodies"]);
    git(p, &["gc", "--quiet"]);
    let objects = || -> usize {
        git(p, &["count-objects", "-v"])
            .lines()
            .filter_map(|l| {
                l.strip_prefix("in-pack: ")
                    .or_else(|| l.strip_prefix("count: "))
            })
            .map(|n| n.parse::<usize>().unwrap())
            .sum()
    };
    let before = objects();
    fs::write(p.join(".git/rules"), b"no_match_here==>changed\n").unwrap();
    let out = cli_command()
        .current_dir(p)
        .args([
            "--force",
            "--partial",
            "--path-rename",
            "keep:new",
            "--replace-text",
            ".git/rules",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        objects() <= before + 6,
        "{} objects before, {} after",
        before,
        objects()
    );
    assert_eq!(git(p, &["show", "HEAD:file159"]), "fixture 159");
}
