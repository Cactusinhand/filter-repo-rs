//! Guard the façade, adapter and preflight boundaries in filter-repo-rs.
use regex::Regex;

fn assert_boundary(module: &str, forbidden: &[&Regex]) {
    let source =
        std::fs::read_to_string(format!("{}/src/{module}.rs", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let mut pending_test_module = false;
    let mut in_test_module = false;
    for (idx, line) in source.lines().enumerate() {
        let code = line.split("//").next().unwrap();
        let trimmed = code.trim();
        if in_test_module {
            continue;
        }
        if trimmed == "#[cfg(test)]" {
            pending_test_module = true;
            continue;
        }
        if pending_test_module {
            if trimmed == "mod tests {" {
                in_test_module = true;
                continue;
            }
            pending_test_module = false;
        }
        assert!(
            !forbidden.iter().any(|re| re.is_match(code)),
            "{module}.rs:{} crosses its dependency boundary: {line}",
            idx + 1
        );
    }
}

#[test]
fn preflight_has_no_cli_process_or_presentation_dependencies() {
    let adapters = Regex::new(concat!(
        r"\b(Options|opts|gitutil|git_session|git_objects|git_cleanup|git_refs|git_reader|git_inspect|pipes|",
        r"colored|comfy_table|serde_json|Command|Child|ChildStdin|ChildStdout|Stdio|",
        r"GitRepository|GitCommandExecutor|SanityCheckContext|DebugOutputManager|",
        r"rewrite_output|preflight_output|FilterRepoError|error_core|git_config|env)\b",
        r"|\b(?:e?print(?:ln)?|dbg)\s*!|\b(?:stdin|stdout|stderr)\s*\(",
        r"|crate\s*::\s*(?:compat|commit|filechange|reports|rewrite|preview|migrate|backup|sanity|artifacts|analysis_output|detection_output|analysis|detect)\b",
        r"|filter_repo_core\s*::\s*(?:application|ports|compat)\b",
    ))
    .unwrap();
    let files = Regex::new(r"\b(fs|File|OpenOptions|PathBuf)\b|::from_(file|debug_dir)\b").unwrap();

    for module in ["sanity/preflight", "sanity/checks"] {
        assert_boundary(module, &[&adapters, &files]);
    }
    // The public AlreadyRan variant carries the marker path as data.
    assert_boundary("preflight_error", &[&adapters]);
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
    let terminal = Regex::new(r"\b(?:e?print(?:ln)?|dbg)\s*!").unwrap();
    for module in [
        "artifacts",
        "artifacts/layout",
        "artifacts/maps",
        "artifacts/publication",
        "backup",
        "fileutil",
        "git_cleanup",
        "git_config",
        "git_inspect",
        "git_objects",
        "git_reader",
        "git_reader/change_ids",
        "git_reader/headers",
        "git_reader/metadata_pack",
        "git_refs",
        "git_session",
        "gitutil",
        "import",
        "import_marks",
        "inventory",
        "message",
        "migrate",
        "migrate/staging",
        "oid",
        "path_guard",
        "pipes",
        "plan",
        "plan/prepare",
        "publication",
        "ref_guard",
        "report_files",
        "reports",
        "rewrite",
        "rules",
        "sanity/repository/reflogs",
        "signatures",
        "strip_ids",
    ] {
        assert_boundary(module, &[&cli, &terminal]);
    }
    assert_boundary("lib", &[&terminal]);
    let legacy =
        Regex::new(r"\b(?:crate|super)\s*::\s*(?:compat|message|commit|filechange)\b").unwrap();
    for module in ["rewrite", "rules", "plan/prepare"] {
        assert_boundary(module, &[&legacy]);
    }
    let operations = Regex::new(
        r"\b(?:migrate|backup|pipes|AlreadyRanChecker|GitHistory|GitCleanup|application)\s*::",
    )
    .unwrap();
    assert_boundary("lib", &[&operations]);
}

#[test]
fn public_plan_only_exposes_immutable_inspection() {
    let adapters = Regex::new(concat!(
        r"\b(?:gitutil|GitCapabilities|GitSettings|pipes|sanity|PreflightPlan|RuleFiles|rules|",
        r"StripShaLookup|strip_ids|load_policies|absolute|DerefMut|AsMut|fs|File|Command)\b",
    ))
    .unwrap();
    assert_boundary("plan", &[&adapters]);
}

#[test]
fn options_and_execution_do_not_share_transport_or_rule_loading() {
    let transport =
        Regex::new(r"\b(?:pipes|GitSettings|GitHistory|GitRewriteSession|load_policies)\b")
            .unwrap();
    assert_boundary("opts", &[&transport]);
    let execution = Regex::new(r"\b(?:pipes|GitSettings|GitHistory|GitRewriteSession|GitRefs|git_dir|object_format|artifacts|backup|snapshot_previous_map)\b").unwrap();
    assert_boundary("plan/prepare", &[&execution]);
    let reload = Regex::new(
        r"\b(?:rules|RuleFiles|load_policies|new_with_policies_prepared|validated_rewrite_plan)\b",
    )
    .unwrap();
    assert_boundary("rewrite", &[&reload]);
    let previous_results =
        Regex::new(r"\b(?:PreviousMap|ShortHashMapper|snapshot_previous_map|artifacts)\b").unwrap();
    assert_boundary("rules", &[&previous_results]);
}

#[test]
fn preflight_input_binding_is_independent_of_compatibility_options() {
    let compatibility = Regex::new(
        r"\b(?:Options|opts|SensitiveModeValidator|GitRepository|Command|fs|File|Interaction)\b",
    )
    .unwrap();
    let facade_implementation =
        Regex::new(r"\bimpl\s+(?:PreflightPlan|SensitiveInputs)\b").unwrap();
    for module in ["sanity", "sanity/sensitive"] {
        assert_boundary(module, &[&facade_implementation]);
    }
    assert_boundary("sanity/inputs", &[&compatibility]);
}

#[test]
fn executable_plans_and_the_rewrite_engine_have_no_terminal_access() {
    let terminal = Regex::new(concat!(
        r"\b(?:colored|comfy_table|rewrite_output|parse_args|print_help|print_version)\b",
        r"|\b(?:e?print(?:ln)?|dbg)\s*!|\b(?:std\s*::\s*)?io\s*::\s*(?:stdin|stdout|stderr)\s*\(",
        r"|\bStdio\s*::\s*inherit\s*\(",
    ))
    .unwrap();
    for module in [
        "plan",
        "plan/prepare",
        "rewrite",
        "rules",
        "git_session",
        "gitutil",
        "pipes",
        "signatures",
    ] {
        assert_boundary(module, &[&terminal]);
    }
    let processes =
        Regex::new(r"\b(?:Command|Stdio|Child|GitHistory|probe_git_capabilities)\b").unwrap();
    for module in ["plan", "plan/prepare", "rules", "strip_ids"] {
        assert_boundary(module, &[&processes]);
    }
}

#[test]
fn artifact_storage_has_no_git_or_report_format_dependencies() {
    let external = Regex::new(
        r"\b(?:gitutil|git_config|git_refs|migrate|sanity|reports|report_files|Reports|ReportSink|Command|Stdio|serde_json)\b",
    )
    .unwrap();
    for module in [
        "artifacts",
        "artifacts/maps",
        "artifacts/layout",
        "fileutil",
    ] {
        assert_boundary(module, &[&external]);
    }
}

#[test]
fn git_adapters_do_not_call_the_journal_preflight_or_presenters() {
    let edges = Regex::new(concat!(
        r"\b(?:artifacts|Artifacts|RecoveryJournal|AlreadyRanChecker|sanity|reports|report_files|",
        r"rewrite_output|preflight_output|ReportSink|TempPath)\b",
        r"|\b(?:crate|super)\s*::\s*rewrite\b",
    ))
    .unwrap();
    for module in [
        "backup",
        "import",
        "import_marks",
        "git_cleanup",
        "git_config",
        "git_inspect",
        "git_reader",
        "git_refs",
        "gitutil",
        "signatures",
        "git_reader/change_ids",
        "git_reader/headers",
        "git_reader/metadata_pack",
        "inventory",
        "migrate",
        "migrate/staging",
        "path_guard",
        "ref_guard",
        "pipes",
        "git_session",
        "git_objects",
    ] {
        assert_boundary(module, &[&edges]);
    }
}

#[test]
fn git_transports_do_not_depend_on_higher_level_rewrite_operations() {
    let orchestration = Regex::new(concat!(
        r"\b(?:ref_guard|migrate|Import|PublicationGuard|strip_ids|StripShaLookup)\b",
        r"|\b(?:import|inventory)\s*::|\buse\b.*\b(?:import|inventory)\b",
    ))
    .unwrap();
    assert!(orchestration.is_match("use crate::{gitutil, import, import_marks};"));
    assert!(!orchestration.is_match("let index = self.inventory.as_ref();"));
    for module in [
        "gitutil",
        "git_config",
        "git_refs",
        "git_reader",
        "git_reader/change_ids",
        "git_reader/headers",
        "git_reader/metadata_pack",
        "git_inspect",
        "git_objects",
        "git_session",
        "oid",
    ] {
        assert_boundary(module, &[&orchestration]);
    }
}

#[test]
fn recovery_journal_uses_supplied_snapshots_only() {
    let git = Regex::new(concat!(
        r"\b(?:inventory|gitutil|git_refs|GitRefs|git_cleanup|migrate|sanity|AlreadyRanChecker|",
        r"Command|Stdio|read_target)\b|\b(?:Target|TargetSnapshot)\s*::\s*read\b",
    ))
    .unwrap();
    assert_boundary("artifacts/publication", &[&git]);
    let files =
        Regex::new(r"\b(?:artifacts|fs|File|tempfile|serde_json|RecoveryJournal)\b").unwrap();
    assert_boundary("publication", &[&git, &files]);
}

#[test]
fn report_rendering_has_no_file_or_terminal_dependencies() {
    let storage = Regex::new(concat!(
        r"\b(?:artifacts|create_file|report_files|fs|File|PathBuf|ReportSink|EventSink|RewriteEvent|SystemTime|Command)\b",
        r"|\bstd\s*::\s*path\b|[&:]\s*Path\b|\bPath\s*::|\b(?:e?print(?:ln)?|dbg)\s*!",
    ))
    .unwrap();
    assert!(storage.is_match("use std::path::Path;"));
    assert!(!storage.is_match(r#"writeln!(out, "Windows Path Compatibility Report")"#));
    assert_boundary("reports", &[&storage]);
}
