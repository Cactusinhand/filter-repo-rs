//! Guard the façade, adapter and preflight boundaries in filter-repo-rs.
use proc_macro2::{Span, TokenStream, TokenTree};
use regex::Regex;

fn assert_boundary(module: &str, forbidden: &[&Regex]) {
    let source =
        std::fs::read_to_string(format!("{}/src/{module}.rs", env!("CARGO_MANIFEST_DIR"))).unwrap();
    if let Some(idx) = first_violation(&source, forbidden) {
        let line = source.lines().nth(idx).unwrap();
        panic!(
            "{module}.rs:{} crosses its dependency boundary: {line}",
            idx + 1
        );
    }
}

// New adapters inherit the default restrictions, including nested modules.
fn for_each_module(check: impl Fn(&str)) {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut dirs = vec![root.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let module = path.strip_prefix(&root).unwrap().with_extension("");
                let module = module.to_str().unwrap().replace('\\', "/");
                if !matches!(
                    module.as_str(),
                    "inspection_tests" | "sanity/tests" | "sanity/preflight_tests"
                ) {
                    check(&module);
                }
            }
        }
    }
}

fn first_violation(source: &str, forbidden: &[&Regex]) -> Option<usize> {
    let mut code: Vec<_> = source
        .bytes()
        .map(|b| if b == b'\n' { b } else { b' ' })
        .collect();
    retain_code(source.parse().unwrap(), source, &mut code);
    let code = std::str::from_utf8(&code).unwrap();
    forbidden
        .iter()
        .filter_map(|re| re.find(code).map(|m| m.start()))
        .min()
        .map(|offset| code[..offset].bytes().filter(|&b| b == b'\n').count())
}

// Keep token locations so a multiline match still identifies the source
// line. Rust's lexer handles raw strings, comments and balanced module bodies.
fn retain_code(stream: TokenStream, source: &str, code: &mut [u8]) {
    use TokenTree::{Group, Ident, Literal, Punct};
    let copy = |span: Span, code: &mut [u8]| {
        let range = span.byte_range();
        let token = &source[range.clone()];
        // Doc comments expand to synthetic attribute tokens at the same span.
        if !token.starts_with("//") && !token.starts_with("/*") {
            code[range].copy_from_slice(token.as_bytes());
        }
    };
    let tokens: Vec<_> = stream.into_iter().collect();
    let mut rest = tokens.as_slice();
    while let Some((token, tail)) = rest.split_first() {
        // Skip exactly this module, whether its body is inline or in a file.
        if let [Punct(hash), Group(attr), Ident(keyword), Ident(_), _, after @ ..] = rest {
            if hash.as_char() == '#' && keyword == "mod" {
                let cfg = attr.stream().to_string().replace(' ', "");
                if cfg == "cfg(test)" || cfg.starts_with("cfg(all(test,") {
                    rest = after;
                    continue;
                }
            }
        }
        match token {
            Literal(_) => {}
            Group(group) => {
                copy(group.span_open(), code);
                retain_code(group.stream(), source, code);
                copy(group.span_close(), code);
            }
            _ => copy(token.span(), code),
        }
        rest = tail;
    }
}

#[test]
fn boundary_scan_resumes_after_test_modules_and_ignores_example_text() {
    let process = Regex::new(r"\bCommand\b").unwrap();
    for fixture in [
        "#[cfg(test)]\nmod tests;",
        "#[cfg(test)]\nmod tests {\n    fn example() { Command::new(\"git\"); }\n}",
        "#[cfg(all(test, unix))]\nmod fixtures { use std::process::Command; }",
        "/* use std::process::Command; */",
        "/// Example using std::process::Command",
        "//! Example using std::process::Command",
        "const EXAMPLE: &str = \"路径提示\";",
        r##"const USAGE: &str = r#"Command::new("git")"#;"##,
    ] {
        let source = format!("{fixture}\nuse std::process::Command;");
        assert_eq!(
            first_violation(&source, &[&process]),
            Some(fixture.lines().count()),
            "{source}"
        );
    }
    let io = Regex::new(r"\bstd\s*::\s*fs\b").unwrap();
    assert_eq!(first_violation("use std::\n    fs;", &[&io]), Some(0));
    assert_eq!(
        first_violation("fn f() { let _ = \"//\"; std::fs::read(\"a\"); }", &[&io]),
        Some(0)
    );
    assert_eq!(
        first_violation("#[cfg(not(test))]\nmod live { use std::fs; }", &[&io]),
        Some(1)
    );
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
        r"|\b(?:warnings|help|cli)\s*::(?:present|parse_args(?:_with_policy)?|print_help|print_version)\s*\(",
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
    let cli = Regex::new(
        r"\b(?:Options|opts|OversizePolicy|parse_args(?:_with_policy)?|to_rewrite_plan|validated_rewrite_plan(?:_with_oversize_policy)?)\b",
    ).unwrap();
    let terminal = Regex::new(r"\b(?:e?print(?:ln)?|dbg)\s*!").unwrap();
    for_each_module(|module| {
        let accepts_options = module.starts_with("opts/")
            || matches!(
                module,
                "lib"
                    | "main"
                    | "opts"
                    | "analysis"
                    | "analysis_output"
                    | "detect"
                    | "compat"
                    | "sanity"
                    | "sanity/sensitive"
            );
        let presents_output = matches!(
            module,
            "main"
                | "opts/help"
                | "opts/warnings"
                | "analysis_output"
                | "detection_output"
                | "preview"
                | "rewrite_output"
                | "preflight_output"
                | "sanity/debug"
        );
        match (accepts_options, presents_output) {
            (false, false) => assert_boundary(module, &[&cli, &terminal]),
            (false, true) => assert_boundary(module, &[&cli]),
            (true, false) => assert_boundary(module, &[&terminal]),
            (true, true) => {}
        }
    });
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
        r"\b(?:rules|RuleFiles|load_policies|new_with_policies_prepared|validated_rewrite_plan(?:_with_oversize_policy)?)\b",
    )
    .unwrap();
    assert_boundary("rewrite", &[&reload]);
    let previous_results =
        Regex::new(r"\b(?:PreviousMap|ShortHashMapper|snapshot_previous_map|artifacts)\b").unwrap();
    assert_boundary("rules", &[&previous_results]);
}

#[test]
fn observing_git_and_reading_markers_require_no_terminal() {
    let ui = Regex::new(concat!(
        r"\b(?:DebugOutputManager|Interaction|preflight_output|IsTerminal|prompt_user_for_old_run)\b",
        r"|\b(?:stdin|stdout|stderr)\s*\(|\b(?:e?print(?:ln)?|dbg)\s*!",
    ))
    .unwrap();
    for module in ["sanity/repository", "sanity/already_ran"] {
        assert_boundary(module, &[&ui]);
    }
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
        r"\b(?:colored|comfy_table|rewrite_output|parse_args(?:_with_policy)?|print_help|print_version)\b",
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
        "gitutil/diagnostic",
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
    for_each_module(|module| {
        let root = module.split('/').next().unwrap();
        if root.starts_with("git_")
            || matches!(
                root,
                "gitutil"
                    | "backup"
                    | "import"
                    | "import_marks"
                    | "inventory"
                    | "migrate"
                    | "path_guard"
                    | "ref_guard"
                    | "pipes"
                    | "signatures"
            )
        {
            assert_boundary(module, &[&edges]);
        }
    });
}

#[test]
fn git_transports_do_not_depend_on_higher_level_rewrite_operations() {
    let orchestration = Regex::new(concat!(
        r"\b(?:ref_guard|migrate|Import|PublicationGuard|strip_ids|StripShaLookup)\b",
        r"|\b(?:import|inventory)\s*::|\buse\b[^;]*\b(?:import|inventory)\b",
    ))
    .unwrap();
    assert!(orchestration.is_match("use crate::{gitutil, import, import_marks};"));
    assert!(!orchestration.is_match("let index = self.inventory.as_ref();"));
    for module in [
        "gitutil",
        "git_config",
        "git_refs",
        "git_reader",
        "git_reader/catalog",
        "git_reader/change_ids",
        "git_reader/headers",
        "git_reader/metadata_pack",
        "git_inspect",
        "git_objects",
        "git_session",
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
        r"|\bstd\s*::\s*path\b|\bPath\b|\b(?:e?print(?:ln)?|dbg)\s*!",
    ))
    .unwrap();
    assert!(storage.is_match("use std::path::Path;"));
    assert_eq!(
        first_violation(
            r#"writeln!(out, "Windows Path Compatibility Report")"#,
            &[&storage]
        ),
        None
    );
    assert_boundary("reports", &[&storage]);
}
