//! Guard the rewrite boundary in the existing single-crate CI suite.
use regex::Regex;

#[test]
fn rewrite_core_has_no_cli_process_or_presentation_dependencies() {
    let adapters = Regex::new(concat!(
        r"\b(Options|opts|gitutil|git_session|git_objects|pipes|",
        r"colored|comfy_table|serde_json|Command|Child|ChildStdin|ChildStdout|Stdio)\b",
        r"|\b(?:e?print(?:ln)?|dbg)\s*!|\b(?:stdin|stdout|stderr)\s*\(",
        r"|crate\s*::\s*(?:finalize|rewrite|preview|migrate|backup|sanity|artifacts)\b",
    ))
    .unwrap();
    let files = Regex::new(r"\b(fs|File|OpenOptions|PathBuf)\b|::from_(file|debug_dir)\b").unwrap();

    for module in [
        "plan",
        "ports",
        "application",
        "stream",
        "stream_io",
        "tag",
        "filechange",
        "pathutil",
        "commit",
        "message",
    ] {
        let source =
            std::fs::read_to_string(format!("{}/src/{module}.rs", env!("CARGO_MANIFEST_DIR")))
                .unwrap();
        // Existing public file-based rule constructors are compatibility APIs;
        // production orchestration and the engine may never invoke them directly.
        let has_rule_constructors = matches!(module, "commit" | "message");
        for (idx, line) in source.lines().enumerate() {
            let code = line.split("//").next().unwrap();
            let violation =
                adapters.is_match(code) || (!has_rule_constructors && files.is_match(code));
            assert!(
                !violation,
                "{module}.rs:{} crosses the rewrite boundary: {line}",
                idx + 1
            );
        }
    }
}
