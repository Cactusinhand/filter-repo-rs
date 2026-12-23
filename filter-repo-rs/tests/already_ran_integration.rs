use std::fs;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

use filter_repo_rs::FilterRepoError;

fn create_test_repo() -> Result<TempDir, FilterRepoError> {
    let temp_dir = TempDir::new()?;

    // Initialize git repository
    let output = Command::new("git")
        .arg("init")
        .current_dir(temp_dir.path())
        .output()?;

    if !output.status.success() {
        return Err(FilterRepoError::from(std::io::Error::other(
            "Failed to initialize test git repository",
        )));
    }

    // Configure git user for commits
    let output = Command::new("git")
        .arg("config")
        .arg("user.name")
        .arg("Test User")
        .current_dir(temp_dir.path())
        .output()?;
    if !output.status.success() {
        return Err(FilterRepoError::from(std::io::Error::other(
            "Failed to configure git user.name",
        )));
    }

    Command::new("git")
        .arg("config")
        .arg("user.email")
        .arg("test@example.com")
        .current_dir(temp_dir.path())
        .output()?;

    // Create a test file and commit
    fs::write(temp_dir.path().join("test.txt"), "test content")?;

    Command::new("git")
        .arg("add")
        .arg("test.txt")
        .current_dir(temp_dir.path())
        .output()?;

    Command::new("git")
        .arg("commit")
        .arg("-m")
        .arg("Test commit")
        .current_dir(temp_dir.path())
        .output()?;

    Ok(temp_dir)
}

#[test]
fn test_already_ran_detection_integration() -> Result<(), FilterRepoError> {
    let temp_repo = create_test_repo()?;
    let repo_path = temp_repo.path();

    // Merely checking a fresh repository leaves it untouched.
    let checker = filter_repo_rs::sanity::AlreadyRanChecker::new(repo_path)?;
    let state = checker.check_already_ran()?;
    assert!(!repo_path.join(".git/filter-repo").exists());
    assert!(matches!(
        state,
        filter_repo_rs::sanity::AlreadyRanState::NotRan
    ));

    // Mark as ran
    checker.mark_as_ran()?;

    // Test 2: Recent run should be detected
    let state = checker.check_already_ran()?;
    assert!(matches!(
        state,
        filter_repo_rs::sanity::AlreadyRanState::RecentRan
    ));

    // Test 3: Verify marker file exists
    let marker_file = repo_path.join(".git/filter-repo/already_ran");
    assert!(marker_file.exists(), "Marker file should exist");

    // Test 4: Clear marker and verify
    checker.clear_ran_marker()?;
    assert!(!marker_file.exists(), "Marker file should be removed");
    let state = checker.check_already_ran()?;
    assert!(matches!(
        state,
        filter_repo_rs::sanity::AlreadyRanState::NotRan
    ));

    Ok(())
}

#[test]
fn test_already_ran_detection_with_preflight() -> Result<(), FilterRepoError> {
    let temp_repo = create_test_repo()?;

    let opts = filter_repo_rs::Options {
        target: temp_repo.path().to_path_buf(),
        force: false,
        enforce_sanity: true,
        ..Default::default()
    };

    fs::write(temp_repo.path().join("test.txt"), "uncommitted")?;
    let err = filter_repo_rs::sanity::preflight(&opts).unwrap_err();
    assert!(err.to_string().contains("Working tree is not clean"));
    assert!(!temp_repo.path().join(".git/filter-repo").exists());

    Ok(())
}

fn fresh_clone() -> Result<TempDir, FilterRepoError> {
    let source = create_test_repo()?;
    let clone = TempDir::new()?;
    let output = Command::new("git")
        .args(["clone", "--no-local"])
        .arg(source.path())
        .arg(clone.path())
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(clone.path().join("test.txt").exists());
    Ok(clone)
}

fn run_cli(repo: &TempDir, args: &[&str], stdin: Stdio) -> std::io::Result<Output> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_filter-repo-rs"))
        .current_dir(repo.path())
        .args(args)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Keep piped stdin open while waiting. A blocking read would hang without this deadline.
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            panic!("non-interactive CLI timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output()
}

#[test]
fn fresh_clone_runs_without_input_and_only_success_writes_a_marker() -> Result<(), FilterRepoError>
{
    let repo = fresh_clone()?;
    let marker = repo.path().join(".git/filter-repo/already_ran");
    let preview = run_cli(&repo, &["--dry-run"], Stdio::piped())?;
    assert!(preview.status.success(), "{preview:?}");
    assert!(!marker.exists());

    let rewrite = run_cli(&repo, &["--path-rename", "test.txt:new.txt"], Stdio::null())?;
    assert!(rewrite.status.success(), "{rewrite:?}");
    assert!(repo.path().join("new.txt").exists());
    assert!(fs::read_to_string(marker)?.parse::<u64>().is_ok());
    Ok(())
}

#[test]
fn old_marker_only_requires_confirmation_for_writes() -> Result<(), FilterRepoError> {
    let repo = fresh_clone()?;
    let dir = repo.path().join(".git/filter-repo");
    fs::create_dir_all(&dir)?;
    let marker = dir.join("already_ran");
    fs::write(&marker, b"1")?;
    let preview = run_cli(&repo, &["--dry-run"], Stdio::piped())?;
    assert!(preview.status.success(), "{preview:?}");
    assert_eq!(fs::read(&marker)?, b"1");

    let answer = dir.join("answer");
    fs::write(&answer, b"yes\n")?;
    for stdin in [
        Stdio::null(),
        Stdio::piped(),
        fs::File::open(answer)?.into(),
    ] {
        let output = run_cli(&repo, &["--path-rename", "test.txt:new.txt"], stdin)?;
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("interactive terminal"), "{stderr}");
        assert!(!stderr.contains("--force"));
        assert!(!stderr.contains("[y/N]"));
        assert_eq!(fs::read(&marker)?, b"1");
        assert!(repo.path().join("test.txt").exists());
        assert!(!dir.join("commit-map").exists());
    }
    Ok(())
}

#[test]
fn incompatible_or_corrupt_markers_fail_without_echoing_content() -> Result<(), FilterRepoError> {
    let repo = fresh_clone()?;
    let dir = repo.path().join(".git/filter-repo");
    fs::create_dir_all(&dir)?;
    let marker = dir.join("already_ran");
    for value in [
        &b"This file exists to allow you to filter again without --force,\nand to specify that metadata files should be updated instead\nof rewritten"[..],
        b"private-test-data\xff",
        b"",
    ] {
        fs::write(&marker, value)?;
        for args in [&["--dry-run"][..], &[]] {
            let output = run_cli(&repo, args, Stdio::null())?;
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("already_ran"), "{stderr}");
            assert!(stderr.contains("Python git-filter-repo"), "{stderr}");
            assert!(!stderr.contains("private-test-data"));
            assert!(!stderr.contains("--force"));
            assert_eq!(fs::read(&marker)?, value);
            assert!(!dir.join("commit-map").exists());
        }
    }
    Ok(())
}

#[test]
fn preflight_debug_messages_use_stderr_without_origin_url() -> Result<(), FilterRepoError> {
    let repo = fresh_clone()?;
    assert!(Command::new("git")
        .current_dir(repo.path())
        .args(["remote", "set-url", "origin", "/private-test-remote"])
        .status()?
        .success());
    let output = run_cli(&repo, &["--debug-mode", "--partial"], Stdio::null())?;
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[DEBUG]"), "{stderr}");
    assert!(stderr.contains("References found:"), "{stderr}");
    assert!(stderr.contains("git count-objects"), "{stderr}");
    assert!(!stderr.contains("private-test-remote"));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("[DEBUG]"));
    assert!(!stdout.contains("private-test-remote"));

    Ok(())
}
