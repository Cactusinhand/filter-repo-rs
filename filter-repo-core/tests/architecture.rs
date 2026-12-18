//! Check every engine module, including newly added files. This test lives
//! outside src so its own access to source files stays outside the engine.
use regex::Regex;
use std::path::Path;

fn visit_rs(dir: &Path, inspect: &impl Fn(&Path)) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            visit_rs(&path, inspect);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            inspect(&path);
        }
    }
}

#[test]
fn engine_accepts_readers_and_ports_without_cli_git_or_file_adapters() {
    let adapters = Regex::new(concat!(
        r"\b(?:filter_repo_rs|Options|opts|gitutil|git_session|git_objects|git_cleanup|git_refs|git_reader|git_inspect|pipes|",
        r"colored|comfy_table|serde_json|toml|Command|Child|ChildStdin|ChildStdout|Stdio|",
        r"GitRepository|GitCommandExecutor|SanityCheckContext|DebugOutputManager|",
        r"rewrite_output|preflight_output|FilterRepoError|error_core|git_config|env|fs|File|PathBuf|OpenOptions)\b",
        r"|\b(?:e?print(?:ln)?|dbg)\s*!|\b(?:stdin|stdout|stderr)\s*\(",
        r"|\bstd\s*::\s*(?:process|path)\b|::from_(?:file|debug_dir)\b",
        r"|\bcrate\s*::\s*(?:compat|reports|rewrite|preview|migrate|backup|sanity|artifacts|analysis_output|detection_output|analysis|detect)\b",
    )).unwrap();
    let engine = Regex::new(
        r"\b(?:crate|super)\s*::\s*(?:application|finalize|stream|stream_io|ports|tag)\b",
    )
    .unwrap();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    visit_rs(&src, &|path| {
        let policy = matches!(
            path.file_stem().unwrap().to_str().unwrap(),
            "plan"
                | "file_changes"
                | "pathutil"
                | "commit_policy"
                | "message"
                | "object_id"
                | "blob"
                | "redaction"
                | "identity"
                | "refs"
                | "analyze"
                | "scanner"
                | "inspection"
        );
        let source = std::fs::read_to_string(path).unwrap();
        for (idx, line) in source.lines().enumerate() {
            let code = line.split("//").next().unwrap();
            assert!(
                !(adapters.is_match(code) || policy && engine.is_match(code)),
                "{}:{} crosses the engine boundary: {line}",
                path.display(),
                idx + 1
            );
        }
    });
}
