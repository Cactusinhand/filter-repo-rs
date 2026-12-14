mod common;
use common::*;

#[test]
fn help_hides_debug_sections_without_debug_mode() {
    let output = cli_command()
        .arg("--help")
        .output()
        .expect("run filter-repo-rs --help");

    assert!(output.status.success(), "help should exit successfully");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("--analyze-top"),
        "baseline help should mention analyze-top"
    );
    assert!(
        stdout.contains("--detect-secrets"),
        "baseline help should mention detect-secrets"
    );
    assert!(
        stdout.contains("--detect-pattern"),
        "baseline help should mention detect-pattern"
    );
    assert!(
        stdout.contains("--debug-mode"),
        "baseline help should mention debug-mode toggle"
    );
    assert!(
        !stdout.contains("--analyze-total-warn"),
        "baseline help should hide threshold overrides"
    );
    assert!(
        !stdout.contains("Debug / fast-export passthrough"),
        "baseline help should hide fast-export passthrough header"
    );
    assert!(
        !stdout.contains("--no-reencode"),
        "baseline help should hide fast-export passthrough flags"
    );
    assert!(
        !stdout.contains("--date-order"),
        "baseline help should hide date-order toggle"
    );
    assert!(
        !stdout.contains("--no-reset"),
        "baseline help should hide cleanup debug flag"
    );
    assert!(
        !stdout.contains("--cleanup-aggressive"),
        "baseline help should hide aggressive cleanup toggle"
    );
    assert!(
        !stdout.contains("--fe_stream_override"),
        "baseline help should hide stream override"
    );
    assert!(
        !stdout.contains("Debug / cleanup behavior"),
        "baseline help should hide cleanup debug section"
    );
    assert!(
        !stdout.contains("Debug / stream overrides"),
        "baseline help should hide stream override section"
    );
}

#[test]
fn help_format_follows_cli_conventions() {
    let output = cli_command()
        .arg("--help")
        .output()
        .expect("run filter-repo-rs --help");

    assert!(output.status.success(), "help should exit successfully");
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        stdout.contains("-f, --force"),
        "help should list short option before long option for force"
    );
    assert!(
        !stdout.contains("--force, -f"),
        "help should not list long option before short option for force"
    );
    assert!(
        stdout.contains("Examples:"),
        "help should include an examples section"
    );
    assert!(
        stdout.contains("Source Git working directory (default: .)"),
        "default values should use consistent '(default: value)' style"
    );
    assert!(
        stdout.contains("Ref to export. Repeatable. Defaults to --all."),
        "repeatable options should use consistent sentence style"
    );
    assert!(
        stdout.contains("Number of largest blobs/trees to show (default: 10)"),
        "default value formatting should be consistent for numeric defaults"
    );
    assert!(
        stdout.contains("--path-compat-policy"),
        "help should mention path compatibility policy flag"
    );
}

#[test]
fn help_shows_debug_sections_in_debug_mode() {
    let output = cli_command()
        .arg("--debug-mode")
        .arg("--help")
        .output()
        .expect("run filter-repo-rs --debug-mode --help");

    assert!(
        output.status.success(),
        "debug help should exit successfully"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Debug / analysis thresholds"),
        "debug section header missing"
    );
    assert!(
        stdout.contains("Configure analyze.thresholds.* via"),
        "debug help should mention config guidance for thresholds"
    );
    assert!(
        stdout.contains("Legacy --analyze-*-warn CLI flags remain for compatibility"),
        "debug help should include legacy compatibility note"
    );
    assert!(
        !stdout.contains("--analyze-total-warn"),
        "debug help should omit direct legacy flag listing"
    );
    assert!(
        stdout.contains("Debug / fast-export passthrough"),
        "debug help should list fast-export passthrough header"
    );
    assert!(
        stdout.contains("--no-reencode"),
        "debug help should list fast-export passthrough flags"
    );
    assert!(
        stdout.contains("--date-order"),
        "debug help should also list date-order toggle"
    );
    assert!(
        stdout.contains("Debug / cleanup behavior"),
        "debug help should list cleanup debug section"
    );
    assert!(
        stdout.contains("--no-reset"),
        "debug help should surface no-reset flag"
    );
    assert!(
        stdout.contains("--cleanup-aggressive"),
        "debug help should list cleanup-aggressive flag"
    );
    assert!(
        stdout.contains("Debug / stream overrides"),
        "debug help should list stream override section"
    );
    assert!(
        stdout.contains("--fe_stream_override"),
        "debug help should list stream override flag"
    );
}

#[test]
fn max_blob_size_accepts_numeric_underscores() {
    let output = cli_command()
        .arg("--max-blob-size")
        .arg("2_120_000")
        .arg("--help")
        .output()
        .expect("run filter-repo-rs --max-blob-size with underscores");

    assert!(
        output.status.success(),
        "max-blob-size with underscores should succeed"
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Usage: filter-repo-rs"),
        "help output should be printed when requesting --help; got: {}",
        stdout
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("expects an integer"),
        "unexpected parse error in stderr: {}",
        stderr
    );
}

#[test]
fn max_blob_size_accepts_size_suffixes() {
    let valid_cases = &["5M", "1k", "1_000G", "2g"];

    for &case in valid_cases {
        let output = cli_command()
            .arg("--max-blob-size")
            .arg(case)
            .arg("--help")
            .output()
            .expect("run filter-repo-rs --max-blob-size with suffixes");

        assert!(
            output.status.success(),
            "max-blob-size with suffix '{}' should succeed",
            case
        );

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("expects an integer"),
            "unexpected parse error for '{}' in stderr: {}",
            case,
            stderr
        );
    }
}

#[test]
fn max_blob_size_rejects_invalid_suffix() {
    let invalid_cases = &["10T", "1.5M", "K", ""];

    for &case in invalid_cases {
        let output = cli_command()
            .arg("--max-blob-size")
            .arg(case)
            .arg("--help")
            .output()
            .expect("run filter-repo-rs --max-blob-size with invalid input");

        assert!(
            !output.status.success(),
            "max-blob-size with invalid input '{}' should fail",
            case
        );

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("--max-blob-size expects an integer number of bytes"),
            "expected parse error for '{}' in stderr; got: {}",
            case,
            stderr
        );
    }
}

#[test]
fn missing_option_value_reports_error_instead_of_panicking() {
    let output = cli_command()
        .arg("--path")
        .output()
        .expect("run filter-repo-rs with missing --path value");

    assert!(
        !output.status.success(),
        "missing value should fail with non-zero exit"
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--path requires value"),
        "stderr should explain missing value: {}",
        stderr
    );
    assert!(
        !stderr.contains("panicked at"),
        "missing value should be handled without panic: {}",
        stderr
    );
}

#[test]
fn missing_option_values_do_not_panic_for_common_flags() {
    let cases = [
        ("--source", "--source requires value"),
        ("--target", "--target requires value"),
        ("--mailmap", "--mailmap requires file"),
        ("--detect-pattern", "--detect-pattern requires REGEX"),
        ("--analyze-top", "--analyze-top requires COUNT"),
    ];

    for (flag, expected_msg) in cases {
        let output = cli_command()
            .arg(flag)
            .output()
            .unwrap_or_else(|e| panic!("run filter-repo-rs with missing value for {flag}: {e}"));

        assert!(
            !output.status.success(),
            "missing value for {flag} should fail with non-zero exit"
        );

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(expected_msg),
            "stderr should include missing-value guidance for {flag}: {}",
            stderr
        );
        assert!(
            !stderr.contains("panicked at"),
            "missing value for {flag} should not panic: {}",
            stderr
        );
    }
}

#[test]
fn env_toggle_enables_debug_help() {
    let output = cli_command()
        .env("FRRS_DEBUG", "1")
        .arg("--help")
        .output()
        .expect("run filter-repo-rs FRRS_DEBUG=1 --help");

    assert!(
        output.status.success(),
        "help should exit successfully with FRRS_DEBUG"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Debug / cleanup behavior"),
        "environment debug toggle should expose cleanup section"
    );
    assert!(
        stdout.contains("--cleanup-aggressive"),
        "environment debug toggle should surface aggressive cleanup flag"
    );
    assert!(
        stdout.contains("Debug / fast-export passthrough"),
        "environment debug toggle should expose passthrough section"
    );
}

#[test]
fn debug_help_mentions_env_toggle() {
    let output = cli_command()
        .arg("--debug-mode")
        .arg("--help")
        .output()
        .expect("run filter-repo-rs --debug-mode --help");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("FRRS_DEBUG=1"),
        "debug help should mention FRRS_DEBUG environment toggle"
    );
    assert!(
        stdout.contains("same as FRRS_DEBUG=1"),
        "debug help should clarify CLI/env parity"
    );
}

#[test]
fn analysis_threshold_flags_require_debug_mode() {
    let output = cli_command()
        .arg("--analyze-total-warn")
        .arg("1")
        .output()
        .expect("run filter-repo-rs with gated flag");

    assert_eq!(
        Some(2),
        output.status.code(),
        "gated flag should exit with code 2"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("FRRS_DEBUG"),
        "gated message should mention FRRS_DEBUG"
    );
}

#[test]
fn debug_only_flags_require_debug_mode() {
    let gated_cases: &[(&[&str], &str)] = &[
        (&["--date-order"], "--date-order"),
        (&["--no-reencode"], "--no-reencode"),
        (&["--no-quotepath"], "--no-quotepath"),
        (&["--no-mark-tags"], "--no-mark-tags"),
        (&["--mark-tags"], "--mark-tags"),
        (&["--no-reset"], "--no-reset"),
        (&["--cleanup-aggressive"], "--cleanup-aggressive"),
        (&["--fe_stream_override", "dummy"], "--fe_stream_override"),
    ];

    for &(args, flag) in gated_cases {
        let output = cli_command().args(args).output().unwrap_or_else(|e| {
            panic!(
                "failed to run filter-repo-rs with gated flag {}: {}",
                flag, e
            )
        });

        assert_eq!(
            Some(2),
            output.status.code(),
            "gated flag '{}' should exit with code 2",
            flag
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("FRRS_DEBUG"),
            "gated message for flag '{}' should mention FRRS_DEBUG",
            flag
        );
    }
}

#[test]
fn debug_mode_allows_debug_only_flags() {
    let gated_cases: &[(&[&str], &str)] = &[
        (&["--date-order"], "--date-order"),
        (&["--no-reencode"], "--no-reencode"),
        (&["--no-quotepath"], "--no-quotepath"),
        (&["--no-mark-tags"], "--no-mark-tags"),
        (&["--mark-tags"], "--mark-tags"),
        (&["--no-reset"], "--no-reset"),
        (&["--cleanup-aggressive"], "--cleanup-aggressive"),
        (&["--fe_stream_override", "dummy"], "--fe_stream_override"),
    ];

    for &(args, flag) in gated_cases {
        let output = cli_command()
            .arg("--debug-mode")
            .args(args)
            .arg("--help")
            .output()
            .unwrap_or_else(|e| {
                panic!(
                    "failed to run filter-repo-rs --debug-mode with flag {}: {}",
                    flag, e
                )
            });

        assert!(
            output.status.success(),
            "debug mode should allow flag '{}'",
            flag
        );
    }
}

#[test]
fn debug_mode_allows_analysis_threshold_flags() {
    let repo = init_repo();
    let output = cli_command()
        .arg("--debug-mode")
        .arg("--date-order")
        .arg("--analyze")
        .arg("--analyze-total-warn")
        .arg("1")
        .current_dir(&repo)
        .output()
        .expect("run filter-repo-rs analyze in debug mode");

    assert!(
        output.status.success(),
        "debug mode should allow threshold overrides"
    );
}

#[test]
fn cleanup_flag_supports_new_and_legacy_syntax() {
    let repo = init_repo();

    let legacy_eq = cli_command()
        .arg("--cleanup=standard")
        .arg("--dry-run")
        .current_dir(&repo)
        .output()
        .expect("run filter-repo-rs with legacy cleanup syntax (--cleanup=standard)");

    assert!(
        legacy_eq.status.success(),
        "legacy cleanup syntax should still run"
    );
    let stderr_eq = String::from_utf8_lossy(&legacy_eq.stderr);
    assert!(
        stderr_eq.contains("deprecated"),
        "legacy --cleanup= mode should emit deprecation warning: {}",
        stderr_eq
    );
    assert!(
        stderr_eq.contains("--cleanup"),
        "deprecation warning should mention --cleanup guidance: {}",
        stderr_eq
    );

    let legacy_split = cli_command()
        .arg("--cleanup")
        .arg("none")
        .arg("--dry-run")
        .current_dir(&repo)
        .output()
        .expect("run filter-repo-rs with legacy cleanup syntax (--cleanup none)");

    assert!(
        legacy_split.status.success(),
        "legacy split cleanup syntax should run"
    );
    let stderr_split = String::from_utf8_lossy(&legacy_split.stderr);
    assert!(
        stderr_split.contains("deprecated"),
        "legacy split syntax should emit deprecation warning: {}",
        stderr_split
    );

    let legacy_agg = cli_command()
        .arg("--debug-mode")
        .arg("--cleanup=aggressive")
        .arg("--dry-run")
        .current_dir(&repo)
        .output()
        .expect("run filter-repo-rs with legacy cleanup syntax (--cleanup=aggressive)");

    assert!(
        legacy_agg.status.success(),
        "legacy aggressive cleanup syntax should run"
    );
    let stderr_agg = String::from_utf8_lossy(&legacy_agg.stderr);
    assert!(
        stderr_agg.contains("deprecated"),
        "legacy --cleanup=aggressive mode should emit deprecation warning: {}",
        stderr_agg
    );
    assert!(
        stderr_agg.contains("--cleanup-aggressive"),
        "deprecation warning for aggressive should mention --cleanup-aggressive: {}",
        stderr_agg
    );

    let new_flag = cli_command()
        .arg("--cleanup")
        .arg("--dry-run")
        .current_dir(&repo)
        .output()
        .expect("run filter-repo-rs with boolean --cleanup");

    assert!(
        new_flag.status.success(),
        "boolean --cleanup should succeed"
    );
    let stderr_new = String::from_utf8_lossy(&new_flag.stderr);
    assert!(
        !stderr_new.contains("deprecated"),
        "boolean --cleanup should not emit deprecation warning: {}",
        stderr_new
    );
}

#[test]
fn cleanup_legacy_syntax_can_be_disabled_with_stage3_toggle_env() {
    let repo = init_repo();
    let output = cli_command()
        .env("FRRS_STAGE3_DISABLE_LEGACY_CLEANUP", "1")
        .arg("--cleanup=standard")
        .arg("--dry-run")
        .current_dir(&repo)
        .output()
        .expect("run filter-repo-rs with stage-3 cleanup toggle");

    assert_eq!(
        Some(2),
        output.status.code(),
        "legacy cleanup syntax should fail when stage-3 toggle is enabled"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("legacy --cleanup=<mode> syntax has been removed"),
        "expected explicit stage-3 cleanup removal message: {}",
        stderr
    );
}

#[test]
fn analyze_legacy_threshold_flag_can_be_disabled_with_stage3_toggle_env() {
    let output = cli_command()
        .env("FRRS_STAGE3_DISABLE_LEGACY_ANALYZE_FLAGS", "1")
        .arg("--debug-mode")
        .arg("--analyze-total-warn")
        .arg("1")
        .output()
        .expect("run filter-repo-rs with stage-3 analyze toggle");

    assert_eq!(
        Some(2),
        output.status.code(),
        "legacy analyze threshold flag should fail when stage-3 toggle is enabled"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--analyze-total-warn is no longer accepted"),
        "expected explicit stage-3 analyze removal message: {}",
        stderr
    );
}

#[test]
fn cli_returns_exit_code_2_for_parse_errors() {
    let output = cli_command()
        .arg("--definitely-not-a-real-flag")
        .output()
        .expect("run filter-repo-rs with invalid flag");

    assert_eq!(
        Some(2),
        output.status.code(),
        "parse errors should exit with 2"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Unknown argument"),
        "parse error should mention unknown argument: {}",
        stderr
    );
}

#[test]
fn path_compat_policy_accepts_known_values() {
    let repo = init_repo();
    for value in ["sanitize", "skip", "error"] {
        let output = cli_command()
            .arg("--path-compat-policy")
            .arg(value)
            .arg("--dry-run")
            .current_dir(&repo)
            .output()
            .expect("run filter-repo-rs with --path-compat-policy");
        assert!(
            output.status.success(),
            "expected --path-compat-policy={} to parse successfully: stderr={}",
            value,
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn path_compat_policy_rejects_unknown_value() {
    let repo = init_repo();
    let output = cli_command()
        .arg("--path-compat-policy")
        .arg("maybe")
        .arg("--dry-run")
        .current_dir(&repo)
        .output()
        .expect("run filter-repo-rs with invalid --path-compat-policy value");
    assert_eq!(
        Some(2),
        output.status.code(),
        "invalid policy value should fail parse with exit code 2"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--path-compat-policy expects one of sanitize|skip|error"),
        "expected invalid value guidance in stderr: {}",
        stderr
    );
}

#[test]
fn windows_path_policy_flag_is_rejected() {
    let repo = init_repo();
    let output = cli_command()
        .arg("--windows-path-policy")
        .arg("sanitize")
        .arg("--dry-run")
        .current_dir(&repo)
        .output()
        .expect("run filter-repo-rs with legacy windows policy flag");
    assert_eq!(
        Some(2),
        output.status.code(),
        "legacy --windows-path-policy should be rejected"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Unknown argument: --windows-path-policy"),
        "expected unknown-argument error for removed flag: {}",
        stderr
    );
}

#[test]
fn cli_returns_exit_code_1_for_runtime_failures() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let output = cli_command()
        .current_dir(temp.path())
        .output()
        .expect("run filter-repo-rs in non-git directory");

    assert_eq!(
        Some(1),
        output.status.code(),
        "runtime failures should exit with 1"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("not a git repository") || stderr.contains("fresh clone"),
        "runtime error should explain preflight failure: {}",
        stderr
    );
    assert!(
        stderr.contains("Caused by:"),
        "runtime error path should include chained cause output: {}",
        stderr
    );
}

#[test]
fn detect_pattern_requires_detect_secrets() {
    let output = cli_command()
        .arg("--detect-pattern")
        .arg("SECRET_[A-Z0-9]{8,}")
        .output()
        .expect("run filter-repo-rs with detect-pattern only");

    assert_eq!(
        Some(1),
        output.status.code(),
        "using --detect-pattern without --detect-secrets should exit with 1"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--detect-pattern requires --detect-secrets"),
        "runtime error should explain option dependency: {}",
        stderr
    );
}

#[test]
fn detect_pattern_runtime_failure_keeps_cause_chain() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let output = cli_command()
        .arg("--detect-secrets")
        .arg("--detect-pattern")
        .arg("[")
        .arg("--dry-run")
        .current_dir(temp.path())
        .output()
        .expect("run detect-secrets with invalid detect pattern");

    assert_eq!(
        Some(1),
        output.status.code(),
        "invalid detect pattern should exit with runtime failure"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("failed to build detect patterns"),
        "runtime error should include detect stage context: {}",
        stderr
    );
    assert!(
        stderr.contains("Caused by:"),
        "runtime detect error should keep cause chain: {}",
        stderr
    );
    assert!(
        stderr.contains("invalid --detect-pattern"),
        "runtime detect error should expose regex failure detail: {}",
        stderr
    );
}

#[test]
fn help_and_version_exit_before_loading_config_or_probing_git() {
    let dir = tempfile::tempdir().unwrap();
    for flag in ["--help", "--version"] {
        let output = cli_command()
            .current_dir(dir.path())
            .env("PATH", dir.path())
            .args([flag, "--config", "missing.toml"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{flag}: {output:?}");
        assert!(!output.stdout.is_empty());
        assert!(output.stderr.is_empty());
    }
}
