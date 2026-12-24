//! The CLI runs from the parent directory. Git changes its cwd via -C, so
//! paths passed to its subprocesses need an unambiguous reference point.
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
#[allow(dead_code)]
mod common;

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("work tree");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    git(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.org"]);
    fs::write(repo.join("old"), b"test content\n").unwrap();
    git(&repo, &["add", "old"]);
    git(&repo, &["commit", "--no-gpg-sign", "-qm", "initial"]);
    root
}

fn cli(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_filter-repo-rs"));
    cmd.current_dir(root)
        .env_remove("FRRS_DEBUG")
        .env_remove("FILTER_REPO_RS_CONFIG")
        .stdin(Stdio::null())
        .arg("--partial");
    cmd
}

fn successful(cmd: &mut Command) -> Output {
    let output = cmd.output().unwrap();
    assert!(output.status.success(), "{cmd:?}: {output:?}");
    output
}

#[test]
fn relative_repo_uses_this_import_for_the_commit_map() {
    let temp = fixture();
    let parent = temp.path();
    let repo = parent.join("work tree");
    let before = git(&repo, &["rev-parse", "HEAD"]);
    let dir = repo.join(".git/filter-repo");

    // Leave a genuine, valid marks file from a previous run.
    successful(&mut cli(&repo));
    let old_marks = fs::read_to_string(dir.join("target-marks")).unwrap();
    assert!(old_marks.contains(&before));

    successful(cli(parent).args([
        "--source",
        "work tree",
        "--target",
        "work tree",
        "--path-rename",
        "old:new",
    ]));
    let after = git(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(before, after);
    assert_eq!(git(&repo, &["ls-tree", "--name-only", "HEAD"]), "new");
    assert_eq!(
        fs::read_to_string(dir.join("commit-map")).unwrap(),
        format!("{before} {after}\n")
    );
    assert!(fs::read_to_string(dir.join("target-marks"))
        .unwrap()
        .contains(&after));
    assert!(!repo.join("work tree").exists());
}

#[test]
fn successful_exit_without_fresh_marks_cannot_publish_a_prior_run() {
    let temp = fixture();
    let repo = temp.path().join("work tree");
    let dir = repo.join(".git/filter-repo");
    fs::create_dir(&dir).unwrap();
    let before = git(&repo, &["rev-parse", "HEAD"]);
    let old = format!(":1 {before}\n:2 {before}\n");
    fs::write(dir.join("target-marks"), &old).unwrap();
    let (out, _) = common::run_cli_with_git_fault(
        &repo,
        &["--partial", "--force", "--path-rename", "old:new"],
        "fast-import --force",
        0,
        "",
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("reading target-marks failed"), "{stderr}");
    assert!(!stderr.contains("New history written"), "{stderr}");
    assert_eq!(fs::read_to_string(dir.join("target-marks")).unwrap(), old);
    assert_eq!(
        fs::read_dir(dir).unwrap().count(),
        1,
        "no temporary marks, maps or marker may remain"
    );
}

#[test]
fn backup_paths_resolve_once_from_the_relative_source_even_with_a_separate_target() {
    let temp = fixture();
    let parent = temp.path();
    let repo = parent.join("work tree");
    let head = git(&repo, &["rev-parse", "HEAD"]);
    git(parent, &["init", "--bare", "--quiet", "bare.git"]);
    let args = [
        "--source",
        "work tree",
        "--target",
        "bare.git",
        "--backup",
        "--force",
    ];
    for path in [Some("custom/before.bundle"), Some("custom-dir"), None] {
        let mut cmd = cli(parent);
        cmd.args(args);
        if let Some(path) = path {
            cmd.args(["--backup-path", path]);
        }
        let output = successful(&mut cmd);
        let line = String::from_utf8(output.stdout).unwrap();
        let bundle = Path::new(line.trim().strip_prefix("Backup bundle saved to ").unwrap());
        assert!(bundle.starts_with("work tree"), "{bundle:?}");
        let expected = repo.join(path.unwrap_or(".git/filter-repo"));
        let actual = parent.join(bundle);
        if expected.is_dir() {
            assert_eq!(actual.parent(), Some(expected.as_path()));
        } else {
            assert_eq!(actual, expected);
        }
        assert!(actual.is_file());
        assert!(git(parent, &["bundle", "list-heads", bundle.to_str().unwrap()]).contains(&head));
    }
    assert_eq!(
        git(&parent.join("bare.git"), &["rev-parse", "refs/heads/main"]),
        head
    );
    assert!(!repo.join(".git/filter-repo/target-marks").exists());
    assert!(parent.join("bare.git/filter-repo/target-marks").is_file());
}

#[cfg(unix)]
#[test]
fn a_linked_marks_destination_cannot_redirect_a_rewrite_or_backup() {
    use std::os::unix::fs::symlink;
    for linked_dir in [true, false] {
        let temp = fixture();
        let repo = temp.path().join("work tree");
        let meta = repo.join(".git/filter-repo");
        let external = temp.path().join("external");
        fs::create_dir(&external).unwrap();
        let sentinel = external.join("target-marks");
        fs::write(&sentinel, b"untouched").unwrap();
        if linked_dir {
            symlink(&external, &meta).unwrap();
        } else {
            fs::create_dir(&meta).unwrap();
            symlink(&sentinel, meta.join("target-marks")).unwrap();
        }
        git(&repo, &["update-ref", "refs/remotes/origin/check", "HEAD"]);
        let before = git(&repo, &["show-ref", "--head"]);
        let out = Command::new(env!("CARGO_BIN_EXE_filter-repo-rs"))
            .current_dir(&repo)
            .args(["--force", "--backup", "--path-rename", "old:new"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(
            !String::from_utf8_lossy(&out.stderr).contains("partially rewritten"),
            "{out:?}"
        );
        assert!(
            !String::from_utf8_lossy(&out.stdout).contains("Backup bundle saved"),
            "{out:?}"
        );
        assert_eq!(git(&repo, &["show-ref", "--head"]), before);
        assert_eq!(fs::read(&sentinel).unwrap(), b"untouched");
        assert_eq!(fs::read_dir(&external).unwrap().count(), 1);
        assert!(!meta.join("already_ran").exists());
    }
}

#[test]
fn missing_git_directory_response_never_redirects_artifacts_to_the_worktree() {
    let temp = fixture();
    let repo = temp.path().join("work tree");
    let before = git(&repo, &["show-ref", "--head"]);
    let (out, _) = common::run_cli_with_git_fault(
        &repo,
        &["--force", "--partial", "--path-rename", "old:new"],
        "rev-parse --git-dir",
        0,
        "\n",
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(git(&repo, &["show-ref", "--head"]), before);
    assert!(!repo.join("filter-repo").exists());
    assert!(!repo.join(".git/filter-repo").exists());
}

#[cfg(unix)]
#[test]
fn git_directory_preserves_trailing_spaces() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("metadata with trailing space ");
    let repo = tmp.path().join("repo");
    fs::create_dir(&repo).unwrap();
    let out = Command::new("git")
        .current_dir(&repo)
        .args(["init", "-q", "--separate-git-dir"])
        .arg(&dir)
        .arg(".")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let actual = filter_repo_rs::gitutil::git_dir(&repo).unwrap();
    assert_eq!(actual, dir.canonicalize().unwrap());
}

#[test]
fn relative_preview_never_publishes_or_replaces_import_marks() {
    let temp = fixture();
    let repo = temp.path().join("work tree");
    let meta = repo.join(".git/filter-repo");
    let args = [
        "--source",
        "work tree",
        "--target",
        "work tree",
        "--dry-run",
        "--backup",
    ];
    successful(cli(temp.path()).args(args));
    assert!(!meta.exists());

    fs::create_dir(&meta).unwrap();
    let prior = meta.join("target-marks");
    fs::write(&prior, b"prior run").unwrap();
    successful(cli(temp.path()).args(args).arg("--write-report-json"));
    assert_eq!(fs::read(&prior).unwrap(), b"prior run");
    assert!(meta.join("preview/report.json").exists());
    assert_eq!(fs::read_dir(&meta).unwrap().count(), 2);
    assert!(!repo.join("work tree").exists());
}

#[test]
fn importer_failure_preserves_prior_marks_and_does_not_publish_a_success_marker() {
    let temp = fixture();
    let repo = temp.path().join("work tree");
    let meta = repo.join(".git/filter-repo");
    fs::create_dir(&meta).unwrap();
    let prior = meta.join("target-marks");
    fs::write(&prior, b"prior run").unwrap();
    let (out, _) = common::run_cli_with_git_fault(
        &repo,
        &["--partial", "--force"],
        "fast-import --force",
        1,
        "",
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("fast-import failed"), "{stderr}");
    assert_eq!(fs::read(&prior).unwrap(), b"prior run");
    assert_eq!(fs::read_dir(&meta).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn linked_success_marker_or_input_map_aborts_before_migration_even_with_force() {
    for file in ["already_ran", "commit-map"] {
        for hardlink in [true, false] {
            let temp = fixture();
            let repo = temp.path().join("work tree");
            let meta = repo.join(".git/filter-repo");
            fs::create_dir(&meta).unwrap();
            let sentinel = temp.path().join("outside");
            fs::write(&sentinel, b"unchanged").unwrap();
            if hardlink {
                fs::hard_link(&sentinel, meta.join(file)).unwrap();
            } else {
                std::os::unix::fs::symlink(&sentinel, meta.join(file)).unwrap();
            }
            git(&repo, &["update-ref", "refs/remotes/origin/check", "HEAD"]);
            let before = git(&repo, &["show-ref", "--head"]);
            let out = common::cli_command()
                .current_dir(&repo)
                .args(["--force", "--backup", "--path-rename", "old:new"])
                .output()
                .unwrap();
            assert_eq!(fs::read(&sentinel).unwrap(), b"unchanged");
            assert_eq!(out.status.code(), Some(1), "{out:?}");
            assert_eq!(git(&repo, &["show-ref", "--head"]), before);
            assert_eq!(fs::read_dir(meta).unwrap().count(), 1);
        }
    }
}

#[test]
fn ambiguous_or_incomplete_marks_do_not_replace_the_last_valid_file() {
    let temp = fixture();
    let repo = temp.path().join("work tree");
    // A real replacement requires a blob before the commit. Reports alone
    // can reuse IDs, in which case mark 1 would already be the commit.
    let rules = temp.path().join("rules");
    fs::write(&rules, "test content==>rewritten\n").unwrap();
    let meta = repo.join(".git/filter-repo");
    fs::create_dir(&meta).unwrap();
    let prior = meta.join("target-marks");
    let width = git(&repo, &["rev-parse", "HEAD"]).len();
    let id = "a".repeat(width);
    let wrong = "f".repeat(if width == 40 { 64 } else { 40 });
    for replacement in [
        format!(":1 {id}\n:2 {id}\n:2 {id}\n"),
        format!(":1 {wrong}\n:2 {wrong}\n"),
        format!(":1 {id}\n"),
        format!(":1 {id}\n:2 {id}"),
    ] {
        fs::write(&prior, b"prior run").unwrap();
        let (out, log) = common::run_cli_with_git_fault(
            &repo,
            &[
                "--partial",
                "--force",
                "--replace-text",
                rules.to_str().unwrap(),
                "--write-report",
                "--path-rename",
                "old:new",
            ],
            "fast-import --force",
            0,
            &replacement,
        );
        let cmds = common::git_commands_for_repo(&repo, &log);
        let export = common::find_git_command(&cmds, "fast-export").unwrap();
        assert!(!export.iter().any(|arg| arg == "--no-data"), "{export:?}");
        assert_eq!(out.status.code(), Some(1), "{replacement}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("target-marks"),
            "{out:?}"
        );
        assert_eq!(fs::read(&prior).unwrap(), b"prior run");
        assert_eq!(fs::read_dir(&meta).unwrap().count(), 1);
    }
}

#[test]
fn complete_marks_without_imported_refs_cannot_publish_a_rewrite() {
    let temp = fixture();
    let repo = temp.path().join("work tree");
    let before = git(&repo, &["show-ref", "--head"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let meta = repo.join(".git/filter-repo");
    fs::create_dir(&meta).unwrap();
    let prior = meta.join("target-marks");
    fs::write(&prior, b"prior run").unwrap();

    // A valid, existing object and the right mark count are insufficient
    // when the importer did not write the branch it was given.
    let (out, log) = common::run_cli_with_git_fault(
        &repo,
        &["--force", "--path-rename", "old:new"],
        "fast-import --force",
        0,
        &format!(":1 {head}\n"),
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stderr).contains("New history written"));
    assert_eq!(git(&repo, &["show-ref", "--head"]), before);
    assert_eq!(fs::read(&prior).unwrap(), b"prior run");
    assert_eq!(fs::read_dir(meta).unwrap().count(), 1);
    let cmds = common::git_commands_for_repo(&repo, &log);
    for cmd in ["reset", "gc"] {
        assert!(
            common::find_git_command(&cmds, cmd).is_none(),
            "{cmd}: {cmds:?}"
        );
    }
}
