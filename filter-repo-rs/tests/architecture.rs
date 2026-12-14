//! Guard the application and policy boundaries in the existing single-crate CI suite.
use regex::Regex;

fn assert_boundary(module: &str, forbidden: &[&Regex]) {
    let source =
        std::fs::read_to_string(format!("{}/src/{module}.rs", env!("CARGO_MANIFEST_DIR"))).unwrap();
    for (idx, line) in source.lines().enumerate() {
        let code = line.split("//").next().unwrap();
        assert!(
            !forbidden.iter().any(|re| re.is_match(code)),
            "{module}.rs:{} crosses its dependency boundary: {line}",
            idx + 1
        );
    }
}

#[test]
fn core_use_cases_have_no_cli_process_or_presentation_dependencies() {
    let adapters = Regex::new(concat!(
        r"\b(Options|opts|gitutil|git_session|git_objects|git_cleanup|git_refs|git_reader|git_inspect|pipes|",
        r"colored|comfy_table|serde_json|Command|Child|ChildStdin|ChildStdout|Stdio|",
        r"GitRepository|GitCommandExecutor|SanityCheckContext|DebugOutputManager|",
        r"rewrite_output|preflight_output|FilterRepoError|error_core|git_config|env)\b",
        r"|\b(?:e?print(?:ln)?|dbg)\s*!|\b(?:stdin|stdout|stderr)\s*\(",
        r"|crate\s*::\s*(?:compat|commit|filechange|reports|rewrite|preview|migrate|backup|sanity|artifacts|analysis_output|detection_output|analysis|detect)\b",
    ))
    .unwrap();
    let files = Regex::new(r"\b(fs|File|OpenOptions|PathBuf)\b|::from_(file|debug_dir)\b").unwrap();

    let engine =
        Regex::new(r"crate\s*::\s*(?:application|finalize|stream|stream_io|ports|tag)\b").unwrap();

    for module in [
        "preflight_error",
        "sanity/preflight",
        "sanity/checks",
        "rewrite_error",
        "rewrite_tests",
        "plan",
        "ports",
        "application",
        "analyze",
        "scanner",
        "inspection",
        "finalize",
        "stream",
        "stream_io",
        "limits",
        "tag",
        "filechange",
        "pathutil",
        "commit",
        "message",
        "blob",
        "identity",
        "refs",
    ] {
        let policy = matches!(
            module,
            "plan"
                | "sanity/checks"
                | "preflight_error"
                | "filechange"
                | "pathutil"
                | "commit"
                | "message"
                | "blob"
                | "identity"
                | "refs"
                | "analyze"
                | "scanner"
                | "inspection"
        );
        let mut forbidden = vec![&adapters];
        // The public AlreadyRan variant carries the marker path as data.
        if module != "preflight_error" {
            forbidden.push(&files);
        }
        if policy {
            forbidden.push(&engine);
        }
        assert_boundary(module, &forbidden);
    }
}

#[test]
fn argument_decoding_and_config_merging_do_not_touch_the_process() {
    let effects = Regex::new(concat!(
        r"\b(?:env|fs|File|OpenOptions|Command|Stdio|colored|comfy_table|probe_git_capabilities)\b",
        r"|\b(?:e?print(?:ln)?|dbg)\s*!|\b(?:stdin|stdout|stderr)\s*\(",
        r"|\b(?:warnings|help|cli)\s*::(?:present|parse_args|print_help|print_version)\s*\(",
    ))
    .unwrap();
    let git = Regex::new(r"\b(?:gitutil|GitCapabilities|git_config)\b").unwrap();
    // The compatibility DTO stores the resolved capabilities.
    assert_boundary("opts", &[&effects]);
    for module in ["opts/parser", "opts/values", "opts/config"] {
        assert_boundary(module, &[&effects, &git]);
    }
}

#[test]
fn preflight_errors_and_rules_are_independent_of_adapters() {
    let adapters = Regex::new(concat!(
        r"\b(?:fs|File|OpenOptions|GitCommandError|AlreadyRanChecker|GitConfig|GitRepository)\b",
        r"|\b(?:repository|already_ran|sensitive|command|debug)\s*::",
        r"|::(?:from_file|read_from_repo|log_message|log_sanity_check)\b"
    ))
    .unwrap();
    for module in ["preflight_error", "sanity/checks", "sanity/preflight"] {
        assert_boundary(module, &[&adapters]);
    }
    let preflight_facade =
        Regex::new(r"\b(?:sanity|preflight_output|opts|colored|Command)\b").unwrap();
    assert_boundary("error_core", &[&preflight_facade]);
}

#[test]
fn rewrite_adapters_receive_only_their_own_inputs() {
    let cli = Regex::new(r"\b(?:Options|opts|parse_args|to_rewrite_plan)\b").unwrap();
    for module in [
        "backup",
        "migrate",
        "pipes",
        "rewrite",
        "git_session",
        "git_objects",
        "git_refs",
        "git_cleanup",
        "artifacts",
        "strip_ids",
        "reports",
    ] {
        assert_boundary(module, &[&cli]);
    }
    let terminal = Regex::new(r"\b(?:e?print(?:ln)?|dbg)\s*!").unwrap();
    for module in [
        "backup",
        "migrate",
        "pipes",
        "rewrite",
        "git_cleanup",
        "lib",
        "git_objects",
        "artifacts",
        "reports",
    ] {
        assert_boundary(module, &[&terminal]);
    }
    let operations = Regex::new(
        r"\b(?:migrate|backup|pipes|AlreadyRanChecker|GitHistory|GitCleanup|application)\s*::",
    )
    .unwrap();
    assert_boundary("lib", &[&operations]);
}
