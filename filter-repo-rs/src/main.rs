use filter_repo_rs as fr;
use std::error::Error;
use std::process;

fn fail(err: fr::FilterRepoError, code: i32, preview: bool) -> ! {
    if preview {
        let stage = match (&err, code) {
            (_, 2) | (fr::FilterRepoError::InvalidOptions(_), _) => "arguments",
            (fr::FilterRepoError::Sanity(_), _) => "preflight",
            _ => "preview",
        };
        // Never include arbitrary Git output, replacement rules or config in JSON.
        println!(
            "{}",
            serde_json::json!({
                "schema_version": 1, "status": "error", "stage": stage,
            })
        );
    }
    eprintln!("{err}");
    if matches!(&err, fr::FilterRepoError::Io(e) | fr::FilterRepoError::Detect { source: e, .. }
        if e.kind() == std::io::ErrorKind::StorageFull)
    {
        eprintln!("Free space on the affected volume. Check the repository, temporary and backup directories, and inspect refs and any recovery record before retrying.");
    }
    let mut source = err.source();
    if matches!(err, fr::FilterRepoError::Io(_)) {
        // Display already printed the wrapped io::Error.
        source = source.and_then(Error::source);
    }
    while let Some(cause) = source {
        eprintln!("Caused by: {cause}");
        source = cause.source();
    }
    process::exit(code);
}

fn main() {
    let (opts, oversize) = match fr::opts::parse_args_with_policy() {
        Ok(args) => args,
        Err(fr::FilterRepoError::Exit(code)) => process::exit(code),
        Err(err) => fail(
            err,
            2,
            std::env::args_os().any(|arg| arg == "--preview-json"),
        ),
    };
    if let Err(err) = fr::run_cli_with_policy(&opts, oversize) {
        fail(err, 1, opts.preview_json);
    }
}
