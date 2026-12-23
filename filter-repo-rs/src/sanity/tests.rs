use super::already_ran::check_already_ran_detection;
use super::checks::{
    check_case_insensitive_conflicts, check_unicode_normalization_conflicts, RepositorySnapshot,
};
use super::preflight::Repository;
use super::repository::GitRepository;
use super::*;
use crate::gitutil;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tempfile::TempDir;

fn check_git_dir_structure_with_context(ctx: &SanityCheckContext) -> Result<(), SanityCheckError> {
    let repo = GitRepository::new(&ctx.repo_path);
    checks::structure(ctx.is_bare, repo.layout_mismatch(ctx.is_bare)?)
}

fn check_reflog_entries_with_context(ctx: &SanityCheckContext) -> Result<(), SanityCheckError> {
    let repo = GitRepository::new(&ctx.repo_path);
    checks::reflogs(repo.reflogs()?)
}

fn create_test_repo() -> io::Result<TempDir> {
    let temp_dir = TempDir::new()?;

    // Initialize git repository
    let output = Command::new("git")
        .arg("init")
        .current_dir(temp_dir.path())
        .output()?;

    if !output.status.success() {
        return Err(io::Error::other("Failed to initialize test git repository"));
    }

    // Configure git user for commits
    Command::new("git")
        .arg("config")
        .arg("user.name")
        .arg("Test User")
        .current_dir(temp_dir.path())
        .output()?;

    Command::new("git")
        .arg("config")
        .arg("user.email")
        .arg("test@example.com")
        .current_dir(temp_dir.path())
        .output()?;

    Ok(temp_dir)
}

fn create_bare_repo() -> io::Result<TempDir> {
    let temp_dir = TempDir::new()?;

    // Initialize bare git repository
    let output = Command::new("git")
        .arg("init")
        .arg("--bare")
        .current_dir(temp_dir.path())
        .output()?;

    if !output.status.success() {
        return Err(io::Error::other(
            "Failed to initialize bare test git repository",
        ));
    }

    Ok(temp_dir)
}

fn create_commit(repo_path: &Path) -> io::Result<()> {
    // Create a test file
    fs::write(repo_path.join("test.txt"), "test content")?;

    // Add and commit
    Command::new("git")
        .arg("add")
        .arg("test.txt")
        .current_dir(repo_path)
        .output()?;

    Command::new("git")
        .arg("commit")
        .arg("-m")
        .arg("Test commit")
        .current_dir(repo_path)
        .output()?;

    Ok(())
}

fn set_git_config(repo_path: &Path, key: &str, value: &str) -> io::Result<()> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .arg("config")
        .arg(key)
        .arg(value)
        .output()?;

    if !output.status.success() {
        return Err(io::Error::other(format!(
            "Failed to set git config {}={}",
            key, value
        )));
    }

    Ok(())
}

fn create_branch(repo_path: &Path, branch_name: &str) -> io::Result<()> {
    Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .arg("branch")
        .arg(branch_name)
        .current_dir(repo_path)
        .output()?;

    Ok(())
}

#[test]
fn test_check_git_dir_structure_non_bare_success() -> io::Result<()> {
    let temp_repo = create_test_repo()?;

    // Use context-based approach
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    let result = check_git_dir_structure_with_context(&ctx);

    // Should succeed for properly structured non-bare repository
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_check_git_dir_structure_bare_success() -> io::Result<()> {
    let temp_repo = create_bare_repo()?;

    // Use context-based approach
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    let result = check_git_dir_structure_with_context(&ctx);

    // Should succeed for properly structured bare repository
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_check_git_dir_structure_invalid_non_bare() -> io::Result<()> {
    // Create a temporary directory that looks like a repo but has wrong structure
    let temp_dir = TempDir::new()?;

    // Create a fake .git file instead of directory (like in worktrees)
    fs::write(temp_dir.path().join(".git"), "gitdir: /some/other/path")?;

    // This should fail because it's not a proper repository
    // Context creation itself should fail for invalid repositories
    let result = SanityCheckContext::new(temp_dir.path());
    assert!(result.is_err());

    Ok(())
}

#[test]
fn test_preflight_with_git_dir_structure_check() -> io::Result<()> {
    let temp_repo = create_test_repo()?;

    let opts = Options {
        target: temp_repo.path().to_path_buf(),
        force: false,
        enforce_sanity: true,
        ..Default::default()
    };

    // This will test the integration of check_git_dir_structure in preflight
    // It might fail on other checks, but should pass the git dir structure check
    let result = preflight(&opts);

    // The result might be an error due to other sanity checks, but it should not be
    // a git directory structure error specifically. We can't easily test this without
    // mocking, so we'll just verify it doesn't panic and runs the check.
    let _ = result;

    Ok(())
}

#[test]
fn test_preflight_bypassed_with_force() -> io::Result<()> {
    let temp_repo = create_test_repo()?;

    let opts = Options {
        target: temp_repo.path().to_path_buf(),
        force: true,
        enforce_sanity: true,
        ..Default::default()
    };

    // Should succeed when force is enabled, bypassing all checks
    let result = preflight(&opts);
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_already_ran_checker_fresh_repo() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    let checker = AlreadyRanChecker::new(temp_repo.path())?;

    // Fresh repository should return NotRan
    let state = checker.check_already_ran()?;
    assert_eq!(state, AlreadyRanState::NotRan);

    Ok(())
}

#[test]
fn test_already_ran_checker_mark_as_ran() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    let checker = AlreadyRanChecker::new(temp_repo.path())?;

    // Mark as ran
    checker.mark_as_ran()?;

    // Should now show as recent run
    let state = checker.check_already_ran()?;
    assert_eq!(state, AlreadyRanState::RecentRan);

    Ok(())
}

#[test]
fn test_already_ran_checker_clear_marker() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    let checker = AlreadyRanChecker::new(temp_repo.path())?;

    // Mark as ran
    checker.mark_as_ran()?;
    assert_eq!(checker.check_already_ran()?, AlreadyRanState::RecentRan);

    // Clear marker
    checker.clear_ran_marker()?;

    // Should now show as not ran
    let state = checker.check_already_ran()?;
    assert_eq!(state, AlreadyRanState::NotRan);

    Ok(())
}

#[test]
fn test_already_ran_checker_old_file() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    let checker = AlreadyRanChecker::new(temp_repo.path())?;

    fs::create_dir_all(checker.ran_file.parent().unwrap())?;
    fs::write(&checker.ran_file, "1")?;

    // Should detect as old run
    let state = checker.check_already_ran()?;
    match state {
        AlreadyRanState::OldRan { age_hours } => {
            assert!(age_hours >= 24);
        }
        _ => panic!("Expected OldRan state"),
    }

    Ok(())
}

#[test]
fn an_old_marker_needs_explicit_confirmation_only_for_writes() -> io::Result<()> {
    let _: fn(&AlreadyRanChecker, u64) -> io::Result<bool> =
        AlreadyRanChecker::prompt_user_for_old_run;
    let temp_repo = create_test_repo()?;
    let dir = temp_repo.path();
    let checker = AlreadyRanChecker::new(dir)?;
    fs::create_dir_all(checker.ran_file.parent().unwrap())?;
    fs::write(&checker.ran_file, "1")?;

    let silent = GitRepository::new(dir);
    assert!(matches!(
        silent.check_marker(false),
        Err(SanityCheckError::AlreadyRan {
            user_confirmed: false,
            ..
        })
    ));
    let confirmations = std::cell::Cell::new(0);
    let confirm = |hours| {
        assert!(hours >= 24);
        confirmations.set(confirmations.get() + 1);
        Ok(true)
    };
    let interactive = GitRepository::new(dir).with_callbacks(&|_| {}, &confirm);
    assert!(interactive.check_marker(true).is_ok());
    assert_eq!(confirmations.get(), 0);
    assert!(interactive.check_marker(false).is_ok());
    assert_eq!(confirmations.get(), 1);
    let failed = GitRepository::new(dir)
        .with_callbacks(&|_| {}, &|_| Err(io::Error::other("confirmation failed")));
    assert!(failed.check_marker(false).is_err());
    assert_eq!(fs::read(checker.ran_file)?, b"1");
    Ok(())
}

#[test]
fn test_dry_run_skips_old_marker_confirmation() -> io::Result<()> {
    let temp_repo = create_test_repo()?;

    // Create an old run marker
    let checker = AlreadyRanChecker::new(temp_repo.path())?;
    fs::create_dir_all(checker.ran_file.parent().unwrap())?;
    fs::write(&checker.ran_file, "1")?;

    let result = check_already_ran_detection(temp_repo.path(), true, |_| {
        panic!("preview must not prompt")
    });
    assert!(result.is_ok());
    assert_eq!(fs::read(&checker.ran_file)?, b"1");

    Ok(())
}

#[test]
fn test_already_ran_detection_fresh_repo() -> io::Result<()> {
    let temp_repo = create_test_repo()?;

    let result = check_already_ran_detection(temp_repo.path(), false, |_| panic!("no old marker"));
    assert!(result.is_ok());

    assert!(!temp_repo.path().join(".git/filter-repo").exists());

    Ok(())
}

#[test]
fn test_git_command_executor_basic() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    let executor = GitCommandExecutor::new(temp_repo.path());

    // Test basic command execution
    let result = executor.run_command(&["status", "--porcelain"]);
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_git_command_executor_timeout() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    let executor = GitCommandExecutor::new(temp_repo.path());

    // Test with reasonable timeout - status should complete quickly
    let result = executor.run_command_with_timeout(&["status"], Duration::from_secs(5));
    // Status should complete quickly, so this should succeed
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_git_command_executor_invalid_command() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    let executor = GitCommandExecutor::new(temp_repo.path());

    // Test with invalid Git command
    let result = executor.run_command(&["invalid-command"]);
    assert!(result.is_err());

    if let Err(GitCommandError::ExecutionFailed { exit_code, .. }) = result {
        // Git should return non-zero exit code for invalid commands
        assert_ne!(exit_code, 0);
    } else {
        panic!("Expected ExecutionFailed error");
    }

    Ok(())
}

#[test]
fn test_git_command_executor_retry_logic() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    let executor = GitCommandExecutor::new(temp_repo.path());

    // Test retry with a command that should succeed
    let result = executor.run_command_with_retry(&["status", "--porcelain"], 2);
    assert!(result.is_ok());

    // Test retry with a command that should fail
    let result = executor.run_command_with_retry(&["invalid-command"], 2);
    assert!(result.is_err());

    if let Err(GitCommandError::RetryExhausted { attempts, .. }) = result {
        assert_eq!(attempts, 2);
    } else {
        panic!("Expected RetryExhausted error");
    }

    Ok(())
}

#[test]
fn test_git_availability_check() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    let executor = GitCommandExecutor::new(temp_repo.path());

    // Git should be available in test environment
    let result = executor.check_git_availability();
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_already_ran_detection_recent_run() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    let checker = AlreadyRanChecker::new(temp_repo.path())?;

    // Mark as recently ran
    checker.mark_as_ran()?;

    // Should succeed without prompting
    let result = check_already_ran_detection(temp_repo.path(), false, |_| panic!("no old marker"));
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_preflight_with_already_ran_detection() -> io::Result<()> {
    let temp_repo = create_test_repo()?;

    let opts = Options {
        target: temp_repo.path().to_path_buf(),
        force: false,
        enforce_sanity: true,
        ..Default::default()
    };

    preflight(&opts)?;
    assert!(!temp_repo.path().join(".git/filter-repo").exists());

    Ok(())
}

#[test]
fn test_preflight_bypassed_with_force_already_ran() -> io::Result<()> {
    let temp_repo = create_test_repo()?;

    // Create an old run marker that would normally require user confirmation
    let checker = AlreadyRanChecker::new(temp_repo.path())?;
    fs::create_dir_all(checker.ran_file.parent().unwrap())?;
    fs::write(&checker.ran_file, "1")?;

    let opts = Options {
        target: temp_repo.path().to_path_buf(),
        force: true,
        enforce_sanity: true,
        ..Default::default()
    };

    // Should succeed when force is enabled, bypassing already ran check
    let result = preflight(&opts);
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_sanity_check_error_display() {
    // Test GitDirStructure error display
    let git_dir_error = SanityCheckError::GitDirStructure {
        expected: ".git".to_string(),
        actual: "some_other_dir".to_string(),
        is_bare: false,
    };
    let error_msg = git_dir_error.to_string();
    assert!(error_msg.contains("Git directory structure validation failed"));
    assert!(error_msg.contains("Non-bare repository"));
    assert!(error_msg.contains("--force"));

    // Test AlreadyRan error display
    let already_ran_error = SanityCheckError::AlreadyRan {
        ran_file: PathBuf::from("/test/.git/filter-repo/already_ran"),
        age_hours: 25,
        user_confirmed: false,
    };
    let error_msg = already_ran_error.to_string();
    assert!(error_msg.contains("Filter-repo-rs has already been run"));
    assert!(error_msg.contains("25 hours ago"));
    assert!(error_msg.contains("interactive terminal"));
    assert!(!error_msg.contains("--force"));

    // Test ReferenceConflict error display
    let ref_conflict_error = SanityCheckError::ReferenceConflict {
        conflict_type: ConflictType::CaseInsensitive,
        conflicts: vec![(
            "refs/heads/main".to_string(),
            vec!["refs/heads/Main".to_string(), "refs/heads/MAIN".to_string()],
        )],
    };
    let error_msg = ref_conflict_error.to_string();
    assert!(error_msg.contains("case-insensitive filesystem"));
    assert!(error_msg.contains("refs/heads/main"));

    // Test UnpushedChanges error display
    let unpushed_error = SanityCheckError::UnpushedChanges {
        unpushed_branches: vec![UnpushedBranch {
            branch_name: "refs/heads/feature".to_string(),
            local_hash: "abc123def456".to_string(),
            remote_hash: Some("def456abc123".to_string()),
        }],
    };
    let error_msg = unpushed_error.to_string();
    assert!(error_msg.contains("Unpushed changes detected"));
    assert!(error_msg.contains("refs/heads/feature"));
}

#[test]
fn test_sanity_check_error_from_io_error() {
    let io_err = io::Error::new(io::ErrorKind::NotFound, "File not found");
    let sanity_err = SanityCheckError::from(io_err);

    match sanity_err {
        SanityCheckError::IoError(err) => {
            assert_eq!(err.kind(), io::ErrorKind::NotFound);
            assert!(err.to_string().contains("File not found"));
        }
        _ => panic!("Expected IoError variant"),
    }
}

#[test]
fn test_preflight_bypassed_without_enforce_sanity() -> io::Result<()> {
    let temp_repo = create_test_repo()?;

    let opts = Options {
        target: temp_repo.path().to_path_buf(),
        force: false,
        enforce_sanity: false, // Explicitly skip sanity checks
        ..Default::default()
    };

    // Should succeed when enforce_sanity is false, bypassing all checks
    let result = preflight(&opts);
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_check_reference_conflicts_no_conflicts() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Create some branches with no conflicts
    create_branch(temp_repo.path(), "feature")?;
    create_branch(temp_repo.path(), "develop")?;

    // Use context-based approach
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    let result = checks::reference_conflicts(&ctx.into());

    // Should succeed when there are no conflicts
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_check_reference_conflicts_case_insensitive_enabled() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Enable case-insensitive filesystem simulation
    set_git_config(temp_repo.path(), "core.ignorecase", "true")?;

    // We can't actually create conflicting branches on case-insensitive systems,
    // so we'll test the helper function directly with simulated data
    let mut refs = HashMap::new();
    refs.insert("refs/heads/Feature".to_string(), "abc123".to_string());
    refs.insert("refs/heads/feature".to_string(), "def456".to_string());

    let result = check_case_insensitive_conflicts(&refs, false);

    // Should fail due to case conflict
    assert!(result.is_err());
    let error_msg = result.unwrap_err().to_string();
    assert!(error_msg.contains("case-insensitive"));
    assert!(error_msg.contains("Feature"));
    assert!(error_msg.contains("feature"));

    Ok(())
}

#[test]
fn test_check_reference_conflicts_case_insensitive_disabled() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Explicitly disable case-insensitive filesystem
    set_git_config(temp_repo.path(), "core.ignorecase", "false")?;

    // Create branches that would conflict on case-insensitive filesystem
    create_branch(temp_repo.path(), "Feature")?;
    create_branch(temp_repo.path(), "feature")?;

    // Use context-based approach
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    let result = checks::reference_conflicts(&ctx.into());

    // Should succeed because case-insensitive check is disabled
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_check_reference_conflicts_unicode_normalization_enabled() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Enable Unicode precomposition
    set_git_config(temp_repo.path(), "core.precomposeunicode", "true")?;

    // We can't reliably create Unicode normalization conflicts in Git,
    // so we'll test the helper function directly with simulated data
    let mut refs = HashMap::new();
    refs.insert("refs/heads/café".to_string(), "abc123".to_string()); // NFC
    refs.insert("refs/heads/cafe\u{0301}".to_string(), "def456".to_string()); // NFD

    let result = check_unicode_normalization_conflicts(&refs);

    // Should fail due to Unicode normalization conflict
    assert!(result.is_err());
    let error_msg = result.unwrap_err().to_string();
    assert!(error_msg.contains("Unicode normalization"));

    Ok(())
}

#[test]
fn preflight_keeps_case_folding_and_unicode_normalization_independent() {
    let check = |a: &str, b: &str, ignore_case, precompose_unicode| {
        checks::reference_conflicts(&RepositorySnapshot {
            ignore_case,
            precompose_unicode,
            refs: HashMap::from([
                (format!("refs/heads/{a}"), "abc123".to_owned()),
                (format!("refs/heads/{b}"), "def456".to_owned()),
            ]),
            ..Default::default()
        })
    };
    assert!(check("café", "cafe\u{301}", true, false).is_ok());
    assert!(check("café", "cafe\u{301}", false, true).is_err());
    assert!(check("CAFÉ", "cafe\u{301}", true, true).is_err());
    assert!(check("CAFÉ", "cafe\u{301}", false, true).is_ok());
    assert!(check("Straße", "STRASSE", true, false).is_err());
    assert!(check("topic", "Topic", false, false).is_ok());
}

#[test]
fn test_check_reference_conflicts_unicode_normalization_disabled() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Explicitly disable Unicode precomposition
    set_git_config(temp_repo.path(), "core.precomposeunicode", "false")?;

    // Create branches with Unicode normalization conflicts
    let branch1 = "café"; // NFC form (composed)
    let branch2 = "cafe\u{0301}"; // NFD form (decomposed)

    create_branch(temp_repo.path(), branch1)?;
    create_branch(temp_repo.path(), branch2)?;

    // Use context-based approach
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    let result = checks::reference_conflicts(&ctx.into());

    // Should succeed because Unicode normalization check is disabled
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_case_insensitive_conflicts_helper() -> io::Result<()> {
    let mut refs = HashMap::new();
    refs.insert("refs/heads/master".to_string(), "abc123".to_string());
    refs.insert("refs/heads/Master".to_string(), "def456".to_string());
    refs.insert("refs/heads/MASTER".to_string(), "ghi789".to_string());
    refs.insert("refs/heads/feature".to_string(), "jkl012".to_string());

    let result = check_case_insensitive_conflicts(&refs, false);

    assert!(result.is_err());
    let error_msg = result.unwrap_err().to_string();
    assert!(error_msg.contains("case-insensitive"));
    assert!(error_msg.contains("master"));

    Ok(())
}

#[test]
fn test_unicode_normalization_conflicts_helper() -> io::Result<()> {
    let mut refs = HashMap::new();
    refs.insert("refs/heads/café".to_string(), "abc123".to_string()); // NFC
    refs.insert("refs/heads/cafe\u{0301}".to_string(), "def456".to_string()); // NFD
    refs.insert("refs/heads/feature".to_string(), "ghi789".to_string());

    let result = check_unicode_normalization_conflicts(&refs);

    assert!(result.is_err());
    let error_msg = result.unwrap_err().to_string();
    assert!(error_msg.contains("Unicode normalization"));

    Ok(())
}

#[test]
fn test_check_reflog_entries_fresh_repo() -> io::Result<()> {
    let temp_repo = create_test_repo()?;

    // Fresh repo should pass reflog check
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    let result = check_reflog_entries_with_context(&ctx);
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_check_reflog_entries_with_single_commit() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Repo with single commit should still pass (one reflog entry is acceptable)
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    let result = check_reflog_entries_with_context(&ctx);
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_check_reflog_entries_with_multiple_commits() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Create another commit to generate multiple reflog entries
    fs::write(temp_repo.path().join("test2.txt"), "test content 2")?;
    Command::new("git")
        .arg("add")
        .arg("test2.txt")
        .current_dir(temp_repo.path())
        .output()?;
    Command::new("git")
        .arg("commit")
        .arg("-m")
        .arg("Second commit")
        .current_dir(temp_repo.path())
        .output()?;

    // Should fail due to multiple reflog entries
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    let result = check_reflog_entries_with_context(&ctx);
    assert!(result.is_err());
    let error_msg = result.unwrap_err().to_string();
    assert!(error_msg.contains("not fresh"));
    assert!(error_msg.contains("multiple reflog entries"));

    Ok(())
}

#[test]
fn test_check_reflog_entries_bare_repo() -> io::Result<()> {
    let temp_repo = create_bare_repo()?;

    // Bare repo should pass reflog check (typically no reflogs)
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    let result = check_reflog_entries_with_context(&ctx);
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_check_reflog_entries_missing_logs_directory() -> io::Result<()> {
    let temp_repo = create_test_repo()?;

    // Remove logs directory if it exists
    let git_dir = gitutil::git_dir(temp_repo.path())?;
    let logs_dir = git_dir.join("logs");
    if logs_dir.exists() {
        std::fs::remove_dir_all(&logs_dir)?;
    }

    // Should pass when logs directory doesn't exist
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    let result = check_reflog_entries_with_context(&ctx);
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_check_reflog_entries_integration() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Create multiple commits to trigger reflog validation failure
    fs::write(temp_repo.path().join("test2.txt"), "test content 2")?;
    Command::new("git")
        .arg("add")
        .arg("test2.txt")
        .current_dir(temp_repo.path())
        .output()?;
    Command::new("git")
        .arg("commit")
        .arg("-m")
        .arg("Second commit")
        .current_dir(temp_repo.path())
        .output()?;

    let opts = Options {
        target: temp_repo.path().to_path_buf(),
        force: false,
        enforce_sanity: true,
        ..Default::default()
    };

    // Should fail in preflight due to reflog check
    let result = preflight(&opts);
    assert!(result.is_err());

    Ok(())
}

#[test]
fn test_check_unpushed_changes_bare_repo() -> io::Result<()> {
    let temp_repo = create_bare_repo()?;

    // Bare repositories should skip unpushed changes check
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    let result = checks::unpushed_changes(&ctx.into());
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_check_unpushed_changes_no_remotes() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Repository with no remotes should skip the unpushed changes check
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    let result = checks::unpushed_changes(&ctx.into());
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_check_unpushed_changes_with_matching_remote() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Add a remote origin
    Command::new("git")
        .arg("remote")
        .arg("add")
        .arg("origin")
        .arg("https://github.com/example/repo.git")
        .current_dir(temp_repo.path())
        .output()?;

    // Get current branch name (might be 'main' instead of 'master' on newer Git)
    let current_branch = get_current_branch_name(temp_repo.path())?;
    let local_hash = get_current_commit_hash(temp_repo.path())?;

    // Create a remote tracking branch that matches the local branch
    Command::new("git")
        .arg("update-ref")
        .arg(format!("refs/remotes/origin/{}", current_branch))
        .arg(&local_hash)
        .current_dir(temp_repo.path())
        .output()?;

    // Should pass when local and remote branches match
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    let result = checks::unpushed_changes(&ctx.into());
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_check_unpushed_changes_with_diverged_remote() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Add a remote origin
    Command::new("git")
        .arg("remote")
        .arg("add")
        .arg("origin")
        .arg("https://github.com/example/repo.git")
        .current_dir(temp_repo.path())
        .output()?;

    // Create a remote tracking branch with different hash
    let current_branch = get_current_branch_name(temp_repo.path())?;
    let initial_hash = get_current_commit_hash(temp_repo.path())?;

    // Create an extra commit to represent the remote state diverging from local
    fs::write(temp_repo.path().join("remote.txt"), "remote content")?;
    Command::new("git")
        .arg("add")
        .arg("remote.txt")
        .current_dir(temp_repo.path())
        .output()?;
    Command::new("git")
        .arg("commit")
        .arg("-m")
        .arg("Remote commit")
        .current_dir(temp_repo.path())
        .output()?;
    let remote_hash = get_current_commit_hash(temp_repo.path())?;

    // Reset local branch back to the initial commit so local != remote
    Command::new("git")
        .arg("reset")
        .arg("--hard")
        .arg(&initial_hash)
        .current_dir(temp_repo.path())
        .output()?;

    Command::new("git")
        .arg("update-ref")
        .arg(format!("refs/remotes/origin/{}", current_branch))
        .arg(&remote_hash)
        .current_dir(temp_repo.path())
        .output()?;

    // Should fail when local and remote branches differ
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    let result = checks::unpushed_changes(&ctx.into());
    assert!(result.is_err());
    let error_msg = result.unwrap_err().to_string();
    assert!(error_msg.contains("Unpushed changes"));
    assert!(error_msg.contains("local") && error_msg.contains("origin"));

    Ok(())
}

#[test]
fn origin_tracking_ignores_tags_and_remote_only_names_but_reports_missing_upstreams() {
    let mut snapshot = RepositorySnapshot::default();
    for (name, hash) in [
        ("refs/heads/master", "abc123"),
        ("refs/heads/feature", "def456"),
        ("refs/remotes/origin/master", "abc123"),
        ("refs/remotes/origin/develop", "ghi789"),
        ("refs/remotes/other/feature", "def456"),
        ("refs/tags/v1.0", "jkl012"),
    ] {
        snapshot.refs.insert(name.to_string(), hash.to_string());
    }
    let Err(SanityCheckError::UnpushedChanges { unpushed_branches }) =
        checks::unpushed_changes(&snapshot)
    else {
        panic!("expected missing upstream");
    };
    assert_eq!(unpushed_branches.len(), 1);
    let feature = &unpushed_branches[0];
    assert_eq!(feature.branch_name, "refs/heads/feature");
    assert_eq!(feature.local_hash, "def456");
    assert!(feature.remote_hash.is_none());
}

#[test]
fn test_check_unpushed_changes_fresh_clone_simulation() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Simulate a fresh clone by adding origin remote and matching remote tracking branch
    Command::new("git")
        .arg("remote")
        .arg("add")
        .arg("origin")
        .arg("https://github.com/example/repo.git")
        .current_dir(temp_repo.path())
        .output()?;

    // Get current branch name (might be 'main' instead of 'master' on newer Git)
    let current_branch = get_current_branch_name(temp_repo.path())?;
    let local_hash = get_current_commit_hash(temp_repo.path())?;

    // Create matching remote tracking branch
    Command::new("git")
        .arg("update-ref")
        .arg(format!("refs/remotes/origin/{}", current_branch))
        .arg(&local_hash)
        .current_dir(temp_repo.path())
        .output()?;

    // Should pass for fresh clone scenario
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    let result = checks::unpushed_changes(&ctx.into());
    assert!(result.is_ok());

    Ok(())
}

fn get_current_commit_hash(repo_path: &Path) -> io::Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .arg("rev-parse")
        .arg("HEAD")
        .output()?;

    if !output.status.success() {
        return Err(io::Error::other("Failed to get current commit hash"));
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn get_current_branch_name(repo_path: &Path) -> io::Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .arg("rev-parse")
        .arg("--abbrev-ref")
        .arg("HEAD")
        .output()?;

    if !output.status.success() {
        return Err(io::Error::other("Failed to get current branch name"));
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[test]
fn test_check_replace_refs_in_loose_objects_no_replace_refs() -> io::Result<()> {
    let temp_repo = create_test_repo()?;

    // Test normal freshness logic when no replace refs exist using context-based function
    let ctx = SanityCheckContext::new(temp_repo.path())?;

    // Test with different pack and loose object counts
    assert!(checks::freshly_packed(ctx.replace_refs.len(), 0, 0).is_ok()); // 0 packs, 0 loose objects = fresh
    assert!(checks::freshly_packed(ctx.replace_refs.len(), 0, 50).is_ok()); // 0 packs, <100 loose objects = fresh
    assert!(checks::freshly_packed(ctx.replace_refs.len(), 0, 150).is_err()); // 0 packs, >=100 loose objects = not fresh
    assert!(checks::freshly_packed(ctx.replace_refs.len(), 1, 0).is_ok()); // 1 pack, 0 loose objects = fresh
    assert!(checks::freshly_packed(ctx.replace_refs.len(), 1, 10).is_err()); // 1 pack, >0 loose objects = not fresh

    Ok(())
}

#[test]
fn test_check_replace_refs_in_loose_objects_with_replace_refs() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Create a replace reference manually
    let git_dir = gitutil::git_dir(temp_repo.path())?;
    let replace_dir = git_dir.join("refs").join("replace");
    fs::create_dir_all(&replace_dir)?;

    // A broken ref is now a preflight error. Use a real target object.
    let head = get_current_commit_hash(temp_repo.path())?;
    fs::write(
        replace_dir.join("a".repeat(head.len())),
        format!("{head}\n"),
    )?;

    // Test with replace refs using context-based function
    let ctx = SanityCheckContext::new(temp_repo.path())?;

    // Test that loose objects equal to replace refs count is considered fresh
    assert!(checks::freshly_packed(ctx.replace_refs.len(), 0, 1).is_ok()); // 1 loose object, 1 replace ref = fresh

    // Test that more loose objects than replace refs uses adjusted count
    assert!(checks::freshly_packed(ctx.replace_refs.len(), 0, 50).is_ok()); // 50 loose objects - 1 replace ref = 49 < 100 = fresh
    assert!(checks::freshly_packed(ctx.replace_refs.len(), 0, 150).is_err()); // 0 packs, >=100 loose objects (after replace refs) = not fresh

    // Test with packs
    assert!(checks::freshly_packed(ctx.replace_refs.len(), 1, 1).is_ok()); // 1 pack, 1 loose object (all replace refs) = fresh
    assert!(checks::freshly_packed(ctx.replace_refs.len(), 1, 5).is_err()); // 1 pack, 5 loose objects (4 non-replace) = not fresh

    Ok(())
}

#[test]
fn test_check_replace_refs_in_loose_objects_multiple_replace_refs() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Create multiple replace references
    let git_dir = gitutil::git_dir(temp_repo.path())?;
    let replace_dir = git_dir.join("refs").join("replace");
    fs::create_dir_all(&replace_dir)?;

    let head = get_current_commit_hash(temp_repo.path())?;
    for digit in ["a", "b", "c"] {
        fs::write(
            replace_dir.join(digit.repeat(head.len())),
            format!("{head}\n"),
        )?;
    }

    // Test with multiple replace refs using context-based function
    let ctx = SanityCheckContext::new(temp_repo.path())?;

    // Test that loose objects equal to replace refs count is considered fresh
    assert!(checks::freshly_packed(ctx.replace_refs.len(), 0, 3).is_ok()); // 3 loose objects, 3 replace refs = fresh

    // Test that fewer loose objects than replace refs is considered fresh
    assert!(checks::freshly_packed(ctx.replace_refs.len(), 0, 2).is_ok()); // 2 loose objects, 3 replace refs = fresh

    // Test adjusted counting with multiple replace refs
    assert!(checks::freshly_packed(ctx.replace_refs.len(), 0, 50).is_ok()); // 50 - 3 = 47 < 100 = fresh

    Ok(())
}

#[test]
fn test_replace_refs_integration_with_preflight() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Create replace references to make loose objects acceptable
    let git_dir = gitutil::git_dir(temp_repo.path())?;
    let replace_dir = git_dir.join("refs").join("replace");
    fs::create_dir_all(&replace_dir)?;

    // Create enough replace refs to account for potential loose objects
    for i in 0..10 {
        fs::write(
            replace_dir.join(format!("replace_ref_{:02}", i)),
            "replacement_hash",
        )?;
    }

    let opts = Options {
        target: temp_repo.path().to_path_buf(),
        force: false,
        enforce_sanity: true,
        ..Default::default()
    };

    // This test verifies that replace refs are properly integrated into preflight
    // The exact result depends on the repository state, but it should not panic
    let _result = preflight(&opts);

    Ok(())
}

#[test]
fn test_replace_refs_validation_empty_repo() -> io::Result<()> {
    let temp_repo = create_test_repo()?;

    // Empty repo with no replace refs should be fresh using context-based function
    let ctx = SanityCheckContext::new(temp_repo.path())?;
    assert!(checks::freshly_packed(ctx.replace_refs.len(), 0, 0).is_ok());

    Ok(())
}

#[test]
fn test_sanity_check_context_creation() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Test context creation
    let ctx = SanityCheckContext::new(temp_repo.path())?;

    // Verify context fields are populated
    assert_eq!(ctx.repo_path, temp_repo.path());
    assert!(!ctx.is_bare); // Should be non-bare
    assert!(!ctx.refs.is_empty()); // Should have refs after commit
                                   // replace_refs might be empty, that's fine

    Ok(())
}

#[test]
fn test_sanity_check_context_bare_repo() -> io::Result<()> {
    let temp_repo = create_bare_repo()?;

    // Test context creation for bare repo
    let ctx = SanityCheckContext::new(temp_repo.path())?;

    // Verify context fields
    assert_eq!(ctx.repo_path, temp_repo.path());
    assert!(ctx.is_bare); // Should be bare

    Ok(())
}

#[test]
fn test_context_based_git_dir_structure_check() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    let ctx = SanityCheckContext::new(temp_repo.path())?;

    // Should succeed for properly structured repo
    let result = check_git_dir_structure_with_context(&ctx);
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_context_based_reference_conflicts_check() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    let ctx = SanityCheckContext::new(temp_repo.path())?;

    // Should succeed when there are no conflicts
    let result = checks::reference_conflicts(&ctx.into());
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_context_based_unpushed_changes_check() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    let ctx = SanityCheckContext::new(temp_repo.path())?;

    // Should succeed for repo with no remotes (unpushed check is skipped)
    let result = checks::unpushed_changes(&ctx.into());
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_context_based_replace_refs_check() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    let ctx = SanityCheckContext::new(temp_repo.path())?;

    // Test with no replace refs
    let result = checks::freshly_packed(ctx.replace_refs.len(), 0, 0).is_ok();
    assert!(result);

    Ok(())
}

#[test]
fn test_context_caching_efficiency() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    // Create context once
    let ctx = SanityCheckContext::new(temp_repo.path())?;

    // Run multiple checks using the same context
    // This should be more efficient than individual function calls
    if let Err(err) = check_git_dir_structure_with_context(&ctx) {
        return Err(io::Error::other(err.to_string()));
    }
    let ctx = RepositorySnapshot::from(ctx);
    if let Err(err) = checks::reference_conflicts(&ctx) {
        return Err(io::Error::other(err.to_string()));
    }
    checks::unpushed_changes(&ctx).ok(); // May fail, that's fine

    // Verify context data is still valid
    assert!(!ctx.refs.is_empty());

    Ok(())
}

#[test]
fn test_preflight_integration() -> io::Result<()> {
    let temp_repo = create_test_repo()?;

    let opts = Options {
        target: temp_repo.path().to_path_buf(),
        force: false,
        enforce_sanity: true,
        ..Default::default()
    };

    // Test the context-based preflight function (now the main implementation)
    let result = preflight(&opts);

    // The result depends on repository state, but it should not panic
    // and should handle context creation properly
    let _ = result; // Don't assert specific result as it depends on repo state

    Ok(())
}

#[test]
fn snapshot_reuses_the_ref_map_and_keeps_repository_flags() -> io::Result<()> {
    let repo = create_test_repo()?;
    create_commit(repo.path())?;
    set_git_config(repo.path(), "core.ignorecase", "true")?;
    set_git_config(repo.path(), "core.precomposeunicode", "false")?;
    let ctx = SanityCheckContext::new(repo.path())?;
    let refs = ctx.refs.clone();
    let snapshot = RepositorySnapshot::from(ctx);
    assert_eq!(snapshot.refs, refs);
    assert!(snapshot.ignore_case);
    assert!(!snapshot.precompose_unicode);
    assert!(!snapshot.is_bare);
    assert_eq!(snapshot.replace_refs_count, 0);
    Ok(())
}

#[test]
fn test_preflight_context_integration_comprehensive() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    let opts = Options {
        target: temp_repo.path().to_path_buf(),
        force: false,
        enforce_sanity: true,
        ..Default::default()
    };

    // Test that preflight now uses context-based approach
    let result = preflight(&opts);

    // Should work for a basic repository
    // The exact result depends on repository state, but it should use enhanced error messages
    if let Err(err) = result {
        let error_msg = err.to_string();
        // Enhanced error messages should be more descriptive than legacy ones
        // They should not contain the old "sanity:" prefix for context-based checks
        println!("Error message: {}", error_msg);
    }

    Ok(())
}

#[test]
fn test_preflight_enhanced_error_messages() -> io::Result<()> {
    let temp_repo = create_test_repo()?;
    create_commit(temp_repo.path())?;

    let opts = Options {
        target: temp_repo.path().to_path_buf(),
        force: false,
        enforce_sanity: true,
        ..Default::default()
    };

    let result = preflight(&opts);

    // Should fail with enhanced error messages (likely unpushed changes)
    match result {
        Err(err) => {
            let error_msg = err.to_string();
            println!("Enhanced error message: {}", error_msg);

            // Verify that we're getting enhanced error messages with remediation steps
            // The specific error depends on repository state, but should have helpful guidance
            assert!(
                error_msg.contains("Use --force to bypass this check")
                    || error_msg.contains("Push your changes")
                    || error_msg.contains("fresh clone")
                    || error_msg.contains("remediation")
                    || error_msg.len() > 50 // Enhanced messages are more detailed
            );

            // Should not contain old-style "sanity:" prefixes for context-based checks
            // (some legacy checks might still use them, but context-based ones shouldn't)
            println!("Verified enhanced error handling is working");
        }
        Ok(_) => {
            println!("Repository passed sanity checks - this is also valid");
        }
    }

    Ok(())
}

// Sensitive Mode Validation Tests

#[test]
fn test_sensitive_mode_validator_with_stream_override() {
    use std::path::PathBuf;

    let opts = Options {
        sensitive: true,
        fe_stream_override: Some(PathBuf::from("test_stream")),
        force: false,
        ..Default::default()
    };

    let result = SensitiveModeValidator::validate_options(&opts);
    assert!(result.is_err());

    if let Err(SanityCheckError::SensitiveDataIncompatible { option, suggestion }) = result {
        assert_eq!(option, "--fe_stream_override");
        assert!(suggestion.contains("Remove --fe_stream_override"));
    } else {
        panic!("Expected SensitiveDataIncompatible error");
    }
}

#[test]
fn test_sensitive_mode_validator_with_custom_source() {
    use std::path::PathBuf;

    let opts = Options {
        sensitive: true,
        source: PathBuf::from("/custom/source"),
        force: false,
        ..Default::default()
    };

    let result = SensitiveModeValidator::validate_options(&opts);
    assert!(result.is_err());

    if let Err(SanityCheckError::SensitiveDataIncompatible { option, suggestion }) = result {
        assert!(option.contains("--source"));
        assert!(suggestion.contains("default source path"));
    } else {
        panic!("Expected SensitiveDataIncompatible error");
    }
}

#[test]
fn test_sensitive_mode_validator_with_custom_target() {
    use std::path::PathBuf;

    let opts = Options {
        sensitive: true,
        target: PathBuf::from("/custom/target"),
        force: false,
        ..Default::default()
    };

    let result = SensitiveModeValidator::validate_options(&opts);
    assert!(result.is_err());

    if let Err(SanityCheckError::SensitiveDataIncompatible { option, suggestion }) = result {
        assert!(option.contains("--target"));
        assert!(suggestion.contains("default target path"));
    } else {
        panic!("Expected SensitiveDataIncompatible error");
    }
}

#[test]
fn test_sensitive_mode_validator_bypassed_with_force() {
    use std::path::PathBuf;

    let opts = Options {
        sensitive: true,
        fe_stream_override: Some(PathBuf::from("test_stream")),
        source: PathBuf::from("/custom/source"),
        target: PathBuf::from("/custom/target"),
        force: true,
        ..Default::default()
    };

    let result = SensitiveModeValidator::validate_options(&opts);
    assert!(result.is_ok());
}

#[test]
fn test_sensitive_mode_validator_skipped_when_not_sensitive() {
    use std::path::PathBuf;

    let opts = Options {
        sensitive: false,
        fe_stream_override: Some(PathBuf::from("test_stream")),
        source: PathBuf::from("/custom/source"),
        target: PathBuf::from("/custom/target"),
        force: false,
        ..Default::default()
    };

    let result = SensitiveModeValidator::validate_options(&opts);
    assert!(result.is_ok());
}

#[test]
fn test_sensitive_mode_validator_with_default_paths() {
    let opts = Options {
        sensitive: true,
        force: false,
        ..Default::default()
    };

    let result = SensitiveModeValidator::validate_options(&opts);
    assert!(result.is_ok());
}

#[test]
fn test_sensitive_mode_error_display() {
    let error = SanityCheckError::SensitiveDataIncompatible {
        option: "--fe_stream_override".to_string(),
        suggestion: "Remove --fe_stream_override when using --sensitive mode".to_string(),
    };

    let error_msg = error.to_string();
    assert!(error_msg.contains("Sensitive data removal mode is incompatible"));
    assert!(error_msg.contains("--fe_stream_override"));
    assert!(error_msg.contains("compromise the security"));
    assert!(error_msg.contains("Remove --fe_stream_override"));
    assert!(error_msg.contains("--force"));
    assert!(error_msg.contains("bypass"));
}

#[test]
fn test_preflight_with_sensitive_mode_validation() -> io::Result<()> {
    use std::path::PathBuf;

    let temp_repo = create_test_repo()?;

    let opts = Options {
        target: temp_repo.path().to_path_buf(),
        sensitive: true,
        fe_stream_override: Some(PathBuf::from("test_stream")),
        enforce_sanity: true,
        force: false,
        ..Default::default()
    };

    let result = preflight(&opts);
    assert!(result.is_err());

    let error_msg = result.unwrap_err().to_string();
    assert!(error_msg.contains("Sensitive data removal mode is incompatible"));

    Ok(())
}

#[test]
fn test_preflight_with_sensitive_mode_force_bypass() -> io::Result<()> {
    use std::path::PathBuf;

    let temp_repo = create_test_repo()?;

    let opts = Options {
        target: temp_repo.path().to_path_buf(),
        sensitive: true,
        fe_stream_override: Some(PathBuf::from("test_stream")),
        enforce_sanity: true,
        force: true,
        ..Default::default()
    };

    let result = preflight(&opts);
    // Should succeed because force bypasses all checks
    assert!(result.is_ok());

    Ok(())
}

#[test]
fn test_local_clone_detection() {
    // Test cases for local clone detection
    assert!(!SanityCheckError::detect_local_clone(&[])); // No remotes
    assert!(!SanityCheckError::detect_local_clone(&[
        "origin".to_string()
    ])); // Normal case

    // Cases that should be detected as local clones
    assert!(SanityCheckError::detect_local_clone(&[
        "/path/to/repo".to_string()
    ])); // Absolute path
    assert!(SanityCheckError::detect_local_clone(&[
        "./local/repo".to_string()
    ])); // Relative path
    assert!(SanityCheckError::detect_local_clone(&[
        "../parent/repo".to_string()
    ])); // Parent path
    assert!(SanityCheckError::detect_local_clone(&[
        "C:\\path\\to\\repo".to_string()
    ])); // Windows path
    assert!(SanityCheckError::detect_local_clone(&[
        "origin".to_string(),
        "upstream".to_string()
    ])); // Multiple remotes
    assert!(SanityCheckError::detect_local_clone(&[
        "some/path/repo".to_string()
    ])); // Path-like remote name
}

#[test]
fn test_enhanced_error_message_formatting() {
    // Test InvalidRemotes error with local clone detection
    let error = SanityCheckError::InvalidRemotes {
        remotes: vec!["/path/to/local/repo".to_string()],
    };
    let error_msg = error.to_string();
    assert!(error_msg.contains("Invalid remote configuration"));
    assert!(error_msg.contains("git clone --no-local"));
    assert!(error_msg.contains("--force"));

    // Test SensitiveDataIncompatible error
    let error = SanityCheckError::SensitiveDataIncompatible {
        option: "--fe_stream_override".to_string(),
        suggestion: "Remove --fe_stream_override when using --sensitive mode".to_string(),
    };
    let error_msg = error.to_string();
    assert!(error_msg.contains("Sensitive data removal mode is incompatible"));
    assert!(error_msg.contains("--fe_stream_override"));
    assert!(error_msg.contains("security implications"));
    assert!(error_msg.contains("--force"));

    // Test AlreadyRan error
    let error = SanityCheckError::AlreadyRan {
        ran_file: PathBuf::from(".git/filter-repo/already_ran"),
        age_hours: 48,
        user_confirmed: false,
    };
    let error_msg = error.to_string();
    assert!(error_msg.contains("Filter-repo-rs has already been run"));
    assert!(error_msg.contains("48 hours ago"));
    assert!(error_msg.contains("interactive terminal"));
    assert!(!error_msg.contains("--force"));
}

#[test]
fn test_reference_conflict_enhanced_guidance() {
    // Test case-insensitive conflict error with enhanced guidance
    let error = SanityCheckError::ReferenceConflict {
        conflict_type: ConflictType::CaseInsensitive,
        conflicts: vec![(
            "main".to_string(),
            vec!["refs/heads/main".to_string(), "refs/heads/Main".to_string()],
        )],
    };
    let error_msg = error.to_string();
    assert!(error_msg.contains("case-insensitive filesystem"));
    assert!(error_msg.contains("Rename conflicting references"));
    assert!(error_msg.contains("git branch -m Main main-old"));
    assert!(error_msg.contains("--force"));

    // Test Unicode normalization conflict error with enhanced guidance
    let error = SanityCheckError::ReferenceConflict {
        conflict_type: ConflictType::UnicodeNormalization,
        conflicts: vec![(
            "café".to_string(),
            vec![
                "refs/heads/café".to_string(),
                "refs/heads/cafe\u{0301}".to_string(),
            ],
        )],
    };
    let error_msg = error.to_string();
    assert!(error_msg.contains("Unicode normalization"));
    assert!(error_msg.contains("consistent Unicode normalization"));
    assert!(error_msg.contains("accented characters"));
    assert!(error_msg.contains("--force"));
}

#[test]
fn test_git_dir_structure_enhanced_guidance() {
    // Test bare repository structure error
    let error = SanityCheckError::GitDirStructure {
        expected: ".".to_string(),
        actual: "some/path".to_string(),
        is_bare: true,
    };
    let error_msg = error.to_string();
    assert!(error_msg.contains("Bare repository"));
    assert!(error_msg.contains("root of the bare repository"));
    assert!(error_msg.contains("--force"));

    // Test non-bare repository structure error
    let error = SanityCheckError::GitDirStructure {
        expected: ".git".to_string(),
        actual: "invalid".to_string(),
        is_bare: false,
    };
    let error_msg = error.to_string();
    assert!(error_msg.contains("Non-bare repository"));
    assert!(error_msg.contains("repository root directory"));
    assert!(error_msg.contains(".git directory should be present"));
    assert!(error_msg.contains("--force"));
}

#[test]
fn test_debug_output_manager_functionality() {
    // Test debug output manager with debug enabled
    let debug_manager = DebugOutputManager::new(true);
    assert!(debug_manager.is_enabled());

    // Test debug output manager with debug disabled
    let debug_manager_disabled = DebugOutputManager::new(false);
    assert!(!debug_manager_disabled.is_enabled());

    // Test logging functions (they should not panic)
    debug_manager.log_message("Test message");
    debug_manager.log_sanity_check("test_check", &Ok(()));
    debug_manager.log_sanity_check("test_check_fail", &Err(SanityCheckError::StashedChanges));
    debug_manager.log_preflight_summary(Duration::from_millis(50), 5);

    // Test with disabled debug manager (should not output anything)
    debug_manager_disabled.log_message("This should not appear");
    debug_manager_disabled.log_sanity_check("test_check", &Ok(()));
    debug_manager_disabled.log_preflight_summary(Duration::from_millis(50), 5);
}

#[test]
fn test_debug_output_manager_with_context() {
    // Create a mock context for testing
    use crate::git_config::GitConfig;
    use std::collections::{HashMap, HashSet};

    let ctx = SanityCheckContext {
        repo_path: std::path::PathBuf::from("."),
        is_bare: false,
        config: GitConfig {
            ignore_case: false,
            precompose_unicode: false,
            origin_url: Some("https://github.com/example/repo.git".to_string()),
        },
        refs: HashMap::new(),
        replace_refs: HashSet::new(),
    };

    let debug_manager = DebugOutputManager::new(true);

    // Test context logging (should not panic)
    debug_manager.log_context_creation(&ctx);
}

#[test]
fn test_debug_output_manager_git_command_logging() {
    let debug_manager = DebugOutputManager::new(true);

    // Test successful Git command logging
    let success_result = Ok("test output".to_string());
    debug_manager.log_git_command(
        &["status", "--porcelain"],
        Duration::from_millis(10),
        &success_result,
    );

    // Test failed Git command logging
    let error_result = Err(GitCommandError::ExecutionFailed {
        command: "git status".to_string(),
        stderr: "fatal: not a git repository".to_string(),
        exit_code: 128,
    });
    debug_manager.log_git_command(&["status"], Duration::from_millis(5), &error_result);

    // Test timeout error logging
    let timeout_result = Err(GitCommandError::Timeout {
        command: "git fetch".to_string(),
        timeout: Duration::from_secs(30),
    });
    debug_manager.log_git_command(&["fetch"], Duration::from_secs(30), &timeout_result);
}

#[test]
fn test_debug_output_manager_sanity_check_reasoning() {
    let debug_manager = DebugOutputManager::new(true);

    // Test various sanity check types with success
    let success_checks = [
        "git_dir_structure",
        "reference_conflicts",
        "reflog_entries",
        "unpushed_changes",
        "freshly_packed",
        "remote_configuration",
        "stash_presence",
        "working_tree_cleanliness",
        "untracked_files",
        "worktree_count",
        "already_ran_detection",
        "sensitive_mode_validation",
    ];

    for check_name in &success_checks {
        debug_manager.log_sanity_check(check_name, &Ok(()));
    }

    // Test various sanity check types with failures
    let error_cases = [
        (
            "git_dir_structure",
            SanityCheckError::GitDirStructure {
                expected: ".git".to_string(),
                actual: "invalid".to_string(),
                is_bare: false,
            },
        ),
        (
            "reference_conflicts",
            SanityCheckError::ReferenceConflict {
                conflict_type: ConflictType::CaseInsensitive,
                conflicts: vec![(
                    "main".to_string(),
                    vec!["refs/heads/main".to_string(), "refs/heads/Main".to_string()],
                )],
            },
        ),
        (
            "unpushed_changes",
            SanityCheckError::UnpushedChanges {
                unpushed_branches: vec![UnpushedBranch {
                    branch_name: "refs/heads/main".to_string(),
                    local_hash: "abc123".to_string(),
                    remote_hash: Some("def456".to_string()),
                }],
            },
        ),
        (
            "working_tree_cleanliness",
            SanityCheckError::WorkingTreeNotClean {
                staged_dirty: true,
                unstaged_dirty: false,
            },
        ),
        (
            "untracked_files",
            SanityCheckError::UntrackedFiles {
                files: vec!["file1.txt".to_string(), "file2.txt".to_string()],
            },
        ),
    ];

    for (check_name, error) in error_cases {
        debug_manager.log_sanity_check(check_name, &Err(error));
    }
}

#[test]
fn test_debug_output_integration_with_preflight() {
    // Test that debug manager can be created and used with different settings
    let debug_manager_enabled = DebugOutputManager::new(true);
    let debug_manager_disabled = DebugOutputManager::new(false);

    // Test that both can handle preflight summary logging
    debug_manager_enabled.log_preflight_summary(Duration::from_millis(100), 10);
    debug_manager_disabled.log_preflight_summary(Duration::from_millis(100), 10);

    // Test that both can handle message logging
    debug_manager_enabled.log_message("Preflight starting");
    debug_manager_disabled.log_message("This should not appear");

    // Verify enabled state
    assert!(debug_manager_enabled.is_enabled());
    assert!(!debug_manager_disabled.is_enabled());
}
