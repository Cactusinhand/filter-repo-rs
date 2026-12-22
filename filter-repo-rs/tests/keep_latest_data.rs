#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::Command;

use serde_json::json;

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
    verify_example(Some(("README.md", "keep me")), None);
}

#[test]
fn shell_example_ignores_a_relative_config_from_the_callers_directory() {
    verify_example(Some(("README.md", "keep me")), Some("caller settings.toml"));
}

#[test]
fn shell_example_preserves_an_invalid_tracked_config_without_loading_it() {
    verify_example(Some((".filter-repo-rs.toml", "[broken\n")), None);
}

#[test]
fn shell_example_restores_a_data_only_history_when_inversion_selects_nothing() {
    verify_example(None, None);
}

fn verify_example(extra_file: Option<(&str, &str)>, caller_config: Option<&str>) {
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
    if let Some((path, contents)) = extra_file {
        fs::write(source.join(path), contents).unwrap();
    }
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

    let mut command = Command::new("sh");
    command
        .current_dir(root.path())
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/keep-latest-data.sh"))
        .arg(env!("CARGO_BIN_EXE_filter-repo-rs"))
        .arg(&source)
        .env_remove("FILTER_REPO_RS_CONFIG")
        .env("TMPDIR", &jobs)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    if let Some(config) = caller_config {
        // Valid in the caller's working directory, absent in the disposable clone.
        fs::write(root.path().join(config), "[analyze]\ntop = 2\n").unwrap();
        command.env("FILTER_REPO_RS_CONFIG", config);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let preview: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(preview["schema_version"], 1);
    assert_eq!(preview["count_unit"], "file_change");
    assert_eq!(preview["status"], "matched");
    assert_eq!(preview["scope"]["refs"], json!(["refs/heads/main"]));
    assert_eq!(
        preview["scope"]["effective_refs"],
        json!(["refs/heads/main"])
    );
    assert_eq!(preview["scope"]["partial"], true);
    assert_eq!(preview["scope"]["local_only"], true);
    assert_eq!(preview["selectors"]["paths"], json!(["data/"]));
    assert_eq!(preview["selectors"]["invert_paths"], true);
    // Two versions of .hidden and three other entries under data/.
    let selected = usize::from(extra_file.is_some());
    assert_eq!(
        preview["counts"],
        json!({"matched": 5, "selected": selected, "total": 5 + selected})
    );

    let clone = fs::read_dir(jobs).unwrap().next().unwrap().unwrap().path();
    assert_eq!(git(&source, &["show-ref"]), refs);
    assert_eq!(git(&source, &["status", "--porcelain"]), "");
    assert_eq!(git(&clone, &["symbolic-ref", "HEAD"]), "refs/heads/main");
    assert_eq!(git(&clone, &["rev-parse", "origin/main"]), original);
    assert_eq!(git(&clone, &["rev-parse", "origin/other"]), other);
    assert_eq!(git(&clone, &["rev-parse", "main^{tree}"]), tree);
    assert_eq!(
        git(
            &clone,
            &["rev-list", "--full-history", "main", "--", "data/"]
        ),
        git(&clone, &["rev-parse", "main"])
    );
    assert!(git(&clone, &["ls-tree", "main^", "--", "data"]).is_empty());
    assert!(git(&clone, &["status", "--porcelain"]).is_empty());
}
