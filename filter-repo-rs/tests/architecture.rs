//! Guard the application and policy boundaries in the existing single-crate CI suite.
use regex::Regex;

#[test]
fn core_use_cases_have_no_cli_process_or_presentation_dependencies() {
    let adapters = Regex::new(concat!(
        r"\b(Options|opts|gitutil|git_session|git_objects|git_cleanup|git_refs|git_reader|git_inspect|pipes|",
        r"colored|comfy_table|serde_json|Command|Child|ChildStdin|ChildStdout|Stdio)\b",
        r"|\b(?:e?print(?:ln)?|dbg)\s*!|\b(?:stdin|stdout|stderr)\s*\(",
        r"|crate\s*::\s*(?:reports|rewrite|preview|migrate|backup|sanity|artifacts|analysis_output|detection_output|analysis|detect)\b",
    ))
    .unwrap();
    let files = Regex::new(r"\b(fs|File|OpenOptions|PathBuf)\b|::from_(file|debug_dir)\b").unwrap();

    let engine =
        Regex::new(r"crate\s*::\s*(?:application|finalize|stream|stream_io|ports|tag)\b").unwrap();

    for module in [
        "plan",
        "ports",
        "application",
        "analyze",
        "scanner",
        "inspection",
        "finalize",
        "stream",
        "stream_io",
        "tag",
        "filechange",
        "pathutil",
        "commit",
        "message",
        "blob",
        "identity",
        "refs",
    ] {
        let source =
            std::fs::read_to_string(format!("{}/src/{module}.rs", env!("CARGO_MANIFEST_DIR")))
                .unwrap();
        let policy = matches!(
            module,
            "plan"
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
        for (idx, line) in source.lines().enumerate() {
            let code = line.split("//").next().unwrap();
            let violation = adapters.is_match(code)
                || files.is_match(code)
                || (policy && engine.is_match(code));
            assert!(
                !violation,
                "{module}.rs:{} crosses the application boundary: {line}",
                idx + 1
            );
        }
    }
}
