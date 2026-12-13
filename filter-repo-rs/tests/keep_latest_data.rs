#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::Command;

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn shell_example_preserves_the_whole_tree_and_only_rewrites_local_main() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source repo");
    let jobs = root.path().join("temporary clones");
    fs::create_dir(&jobs).unwrap();
    let data = source.join("data");
    fs::create_dir_all(&data).unwrap();
    git(&source, &["init", "-q"]);
    git(&source, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(&source, &["config", "user.name", "Fixture"]);
    git(
        &source,
        &["config", "user.email", "fixture@example.invalid"],
    );
    fs::write(source.join("README.md"), "keep me").unwrap();
    fs::write(data.join(".hidden"), "old snapshot").unwrap();
    git(&source, &["add", "."]);
    git(&source, &["commit", "-qm", "old data"]);
    git(&source, &["branch", "other"]);
    let other = git(&source, &["rev-parse", "other"]);

    fs::write(data.join(".hidden"), "latest snapshot").unwrap();
    fs::write(data.join("regular file"), "payload").unwrap();
    let script = data.join("run me.sh");
    fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(script, fs::Permissions::from_mode(0o755)).unwrap();
    symlink(".hidden", data.join("link")).unwrap();
    git(&source, &["add", "."]);
    git(&source, &["commit", "-qm", "latest data"]);
    let original = git(&source, &["rev-parse", "main"]);
    let tree = git(&source, &["rev-parse", "main^{tree}"]);
    let refs = git(&source, &["show-ref"]);

    let output = Command::new("sh")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/keep-latest-data.sh"))
        .arg(env!("CARGO_BIN_EXE_filter-repo-rs"))
        .arg(&source)
        .env("TMPDIR", &jobs)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let preview: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(preview["status"], "matched");
    assert_eq!(
        preview["scope"]["effective_refs"],
        serde_json::json!(["refs/heads/main"])
    );

    let clone = fs::read_dir(jobs).unwrap().next().unwrap().unwrap().path();
    assert_eq!(git(&source, &["show-ref"]), refs);
    assert_eq!(git(&clone, &["rev-parse", "origin/main"]), original);
    assert_eq!(git(&clone, &["rev-parse", "origin/other"]), other);
    assert_eq!(git(&clone, &["rev-parse", "main^{tree}"]), tree);
    assert_eq!(
        git(&clone, &["rev-list", "main", "--", "data/"]),
        git(&clone, &["rev-parse", "main"])
    );
    assert!(git(&clone, &["ls-tree", "main^", "--", "data"]).is_empty());
    assert!(git(&clone, &["status", "--porcelain"]).is_empty());
}
