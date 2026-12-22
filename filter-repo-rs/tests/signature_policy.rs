//! Synthetic signature envelopes exercise stripping without a keyring or signing agent.
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn git(dir: &Path, args: &[&str], bytes: &[u8]) -> String {
    let mut proc = Command::new("git")
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    proc.stdin.take().unwrap().write_all(bytes).unwrap();
    let p = proc.wait_with_output().unwrap();
    assert!(p.status.success(), "{args:?} {p:?}");
    String::from_utf8(p.stdout).unwrap().trim().to_owned()
}

fn fixture(signed_commit: bool, signed_tags: bool) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    git(d, &["init", "-q"], &[]);
    git(d, &["symbolic-ref", "HEAD", "refs/heads/main"], &[]);
    let tree = git(d, &["mktree"], &[]);
    let actor = "Test <test@example.org> 1700000000 +0000";
    let sig = if signed_commit {
        "gpgsig -----BEGIN PGP SIGNATURE-----\n \n private-commit-envelope\n -----END PGP SIGNATURE-----\n"
    } else {
        ""
    };
    let commit =
        format!("tree {tree}\nauthor {actor}\ncommitter {actor}\n{sig}\nprivate-subject\n");
    let id = git(
        d,
        &["hash-object", "-wt", "commit", "--stdin"],
        commit.as_bytes(),
    );
    git(d, &["update-ref", "refs/heads/main", &id], &[]);
    if signed_tags {
        for tag in ["private-tag-name", "private-tag-two"] {
            let obj=format!("object {id}\ntype commit\ntag {tag}\ntagger {actor}\n\nprivate-release\n-----BEGIN PGP SIGNATURE-----\nprivate-tag-envelope\n-----END PGP SIGNATURE-----\n");
            let signed = git(d, &["hash-object", "-wt", "tag", "--stdin"], obj.as_bytes());
            git(
                d,
                &["update-ref", &format!("refs/tags/{tag}"), &signed],
                &[],
            );
        }
    }
    tmp
}

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_filter-repo-rs"))
        .current_dir(dir)
        .env_remove("FRRS_DEBUG")
        .env_remove("FILTER_REPO_RS_CONFIG")
        .args(["--force", "--quiet"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn commit_warnings_available() -> bool {
    let result = Command::new("git")
        .args(["fast-export", "-h"])
        .output()
        .unwrap();
    [result.stderr, result.stdout]
        .iter()
        .any(|msg| String::from_utf8_lossy(msg).contains("signed-commits"))
}

fn notice(out: &Output) -> String {
    let err = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(
        !err.contains("private-"),
        "signature warnings must not include raw object data"
    );
    // --preview-json intentionally includes effective refs, never payloads.
    for text in [
        "private-subject",
        "private-commit-envelope",
        "private-tag-envelope",
        "private-release",
    ] {
        assert!(!stdout.contains(text));
    }
    assert!(!err.contains("BEGIN PGP"));
    err.into_owned()
}

#[test]
fn quiet_rewrite_warns_once_for_each_affected_signature_kind() {
    let repo = fixture(true, true);
    let out = run(repo.path(), &["--path-rename", "a:b"]);
    let msg = notice(&out);
    assert_eq!(msg.matches("tag signatures").count(), 1, "{msg}");
    assert_eq!(msg.matches("commit signatures").count(), 1, "{msg}");
    assert!(msg.contains("strip"), "{msg}");
    assert!(out.stdout.is_empty());
    assert!(!git(repo.path(), &["cat-file", "-p", "HEAD"], &[]).contains("gpgsig"));
    assert!(!git(
        repo.path(),
        &["cat-file", "-p", "refs/tags/private-tag-name"],
        &[]
    )
    .contains("BEGIN PGP"));
}

#[test]
fn preview_provides_warnings_on_stderr_without_changing_signed_objects() {
    let repo = fixture(true, true);
    let before = git(repo.path(), &["show-ref", "--head"], &[]);
    let out = run(repo.path(), &["--preview-json"]);
    let msg = notice(&out);
    assert!(
        msg.contains("tag signatures") && msg.contains("would strip"),
        "{msg}"
    );
    assert!(msg.contains("commit signatures"), "{msg}");
    serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap();
    assert_eq!(before, git(repo.path(), &["show-ref", "--head"], &[]));
    assert!(!repo.path().join(".git/filter-repo").exists());
}

#[test]
fn signed_tags_outside_revision_scope_do_not_warn() {
    let repo = fixture(false, true);
    let msg = notice(&run(
        repo.path(),
        &["--refs", "refs/heads/main", "--dry-run"],
    ));
    assert!(!msg.contains("tag signatures"), "{msg}");
    if commit_warnings_available() {
        assert!(msg.is_empty(), "{msg}");
    }
}

#[test]
fn unsigned_history_receives_no_false_positive() {
    let repo = fixture(false, false);
    let msg = notice(&run(repo.path(), &["--dry-run"]));
    assert!(!msg.contains("tag signatures"), "{msg}");
    if commit_warnings_available() {
        assert!(msg.is_empty(), "{msg}");
    } else {
        assert!(msg.contains("may strip"), "{msg}");
    }
}

#[test]
fn library_signature_warnings_are_structured_private_and_scoped_to_one_run() {
    use filter_repo_rs::{run_plan, Options};
    const CHILD: &str = "FRRS_SIGNED_PLAN_PROBE";
    if std::env::var_os(CHILD).is_none() {
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "library_signature_warnings_are_structured_private_and_scoped_to_one_run",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        return;
    }
    let dir = fixture(true, true);
    let repo = dir.path();
    let mut options = Options {
        source: repo.into(),
        target: repo.into(),
        force: true,
        quiet: true,
        dry_run: true,
        write_report_json: true,
        ..Options::default()
    };
    let commit_code = if commit_warnings_available() {
        "commit_signatures"
    } else {
        "commit_signature_check_unavailable"
    };
    for dry_run in [true, false] {
        options.dry_run = dry_run;
        let result = run_plan(options.validated_rewrite_plan().unwrap()).unwrap();
        let mut codes: Vec<_> = result.warnings.iter().map(|w| w.code()).collect();
        codes.sort_unstable();
        assert_eq!(codes, [commit_code, "tag_signatures"]);
        let dir = repo.join(".git/filter-repo");
        let report = fs::read_to_string(dir.join(if dry_run {
            "preview/report.json"
        } else {
            "report.json"
        }))
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&report).unwrap();
        let mut reported: Vec<_> = parsed["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["code"].as_str().unwrap())
            .collect();
        reported.sort_unstable();
        assert_eq!(reported, codes);
        assert!(!report.contains("private-"));
    }
    options.dry_run = true;
    let result = run_plan(options.validated_rewrite_plan().unwrap()).unwrap();
    assert!(result
        .warnings
        .iter()
        .all(|w| w.code() == "commit_signature_check_unavailable"));
}
