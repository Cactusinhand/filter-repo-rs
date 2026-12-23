//! Behavior at the public, one-shot library rewrite boundary.
#[allow(dead_code)]
mod common;

use filter_repo_rs::{run_plan, FilterRepoResult, Options, RewriteResult, ValidatedRewritePlan};
use std::fs;
use std::path::Path;
use std::process::Command;

fn git(repo: &Path, args: &[&str]) -> String {
    let (status, out, err) = common::run_git(repo, args);
    assert_eq!(status, 0, "{args:?}: {err}");
    out.trim_end().to_owned()
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q"]);
    git(repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(repo, &["config", "user.name", "Original"]);
    git(repo, &["config", "user.email", "old@example.org"]);
    common::write_file(repo, "src/data.txt", "old value");
    common::write_file(repo, "notes", "omit");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "issue 42"]);
    dir
}

#[test]
fn inspecting_normalized_policies_never_opens_the_bound_repositories() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("private-source");
    let target = temp.path().join("private-target");
    let mut options = Options {
        source: source.clone(),
        target: target.clone(),
        paths: vec![br"src\".to_vec()],
        refs: vec!["refs/heads/feature".into()],
        ..Options::default()
    };
    let plan = options.validated_rewrite_plan().unwrap();
    options.source.clear();
    options.target.clear();
    options.refs.clear();
    options.paths.clear();
    assert_eq!(plan.source(), source);
    assert_eq!(plan.target(), target);
    assert!(plan.policies_prepared());
    assert!(std::ptr::eq(plan.as_plan(), plan.as_ref()));
    assert!(std::ptr::eq(plan.as_plan(), &*plan));
    assert!(!format!("{plan:?}").contains("private-"));
    let policies = plan.into_inner();
    assert!(policies.scope.partial);
    assert_eq!(policies.scope.refs, ["refs/heads/feature"]);
    assert_eq!(policies.path_policy.paths, [b"src/"]);
    assert!(!source.exists() && !target.exists());
}

#[test]
fn executes_the_validated_policies_and_returns_the_published_maps() {
    let _: fn(ValidatedRewritePlan) -> FilterRepoResult<RewriteResult> = run_plan;
    let dir = fixture();
    let repo = dir.path();
    let old = git(repo, &["rev-parse", "HEAD"]);
    let message = repo.join(".git/message");
    let text = repo.join(".git/text");
    let author = repo.join(".git/author");
    let committer = repo.join(".git/committer");
    let email = repo.join(".git/email");
    fs::write(&message, b"regex:issue ([0-9]+)==>fixed #$1\n").unwrap();
    fs::write(&text, b"old==>new\n").unwrap();
    fs::write(&author, b"Original==>Updated\n").unwrap();
    fs::write(&committer, b"Original==>Reviewer\n").unwrap();
    fs::write(&email, b"old@example.org==>new@example.org\n").unwrap();
    let mut options = Options {
        source: repo.into(),
        target: repo.into(),
        paths: vec![br"src\".to_vec()],
        path_renames: vec![(b"src/".to_vec(), b"dst/".to_vec())],
        branch_rename: Some((b"main".to_vec(), b"stable".to_vec())),
        replace_message_file: Some(message.clone()),
        replace_text_file: Some(text.clone()),
        author_rewrite_file: Some(author.clone()),
        committer_rewrite_file: Some(committer.clone()),
        email_rewrite_file: Some(email.clone()),
        date_set: Some(1_700_000_000),
        force: true,
        ..Options::default()
    };
    let plan = options.validated_rewrite_plan().unwrap();
    let diagnostic = format!("{plan:?}");
    assert!(diagnostic.contains("ValidatedRewritePlan"));
    assert!(!diagnostic.contains("issue") && !diagnostic.contains("Updated"));
    assert!(!diagnostic.contains(&repo.display().to_string()));
    assert_eq!(plan.path_policy.paths, [b"src/"]);
    assert!(!repo.join(".git/filter-repo").exists());
    options.paths.clear();
    options.target = repo.join("wrong-target");
    drop(options);
    fs::remove_file(message).unwrap();
    fs::write(text, b"old==>changed after validation\n").unwrap();
    fs::remove_file(author).unwrap();
    fs::remove_file(committer).unwrap();
    fs::remove_file(email).unwrap();

    let result = run_plan(plan).unwrap();
    let new = git(repo, &["rev-parse", "HEAD"]);
    let diagnostic = format!("{result:?}");
    assert!(diagnostic.contains("commits_processed"));
    assert!(!diagnostic.contains("TargetMarks") && !diagnostic.contains("modified_samples"));
    assert_ne!(old, new);
    assert_eq!(git(repo, &["symbolic-ref", "HEAD"]), "refs/heads/stable");
    assert_eq!(
        git(repo, &["ls-tree", "-r", "--name-only", "HEAD"]),
        "dst/data.txt"
    );
    assert_eq!(git(repo, &["show", "HEAD:dst/data.txt"]), "new value");
    assert_eq!(
        git(repo, &["log", "-1", "--format=%an %ae %cn %ce %at %ct %s"]),
        "Updated new@example.org Reviewer new@example.org 1700000000 1700000000 fixed #42"
    );
    assert_eq!(result.statistics.commits_processed, 1);
    assert_eq!(result.statistics.refs_rewritten, 1);
    assert_eq!(result.summary.modified, 1);
    assert_eq!(
        result.commit_map.iter().collect::<Vec<_>>(),
        [(old.as_bytes(), Some(new.as_bytes()))]
    );
    assert!(result
        .ref_map
        .contains(&(b"refs/heads/main".to_vec(), b"refs/heads/stable".to_vec())));
    assert!(result.preview.is_none());
    assert!(repo.join(".git/filter-repo/already_ran").exists());
}

#[test]
fn a_separate_target_receives_current_history_using_the_original_mailmap() {
    let dir = fixture();
    let repo = dir.path();
    let target = tempfile::tempdir().unwrap();
    git(target.path(), &["init", "--bare", "--quiet"]);
    git(target.path(), &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let mailmap = repo.join(".git/names");
    fs::write(&mailmap, b"Mapped <mapped@example.org> <old@example.org>\n").unwrap();
    let plan = Options {
        source: repo.into(),
        target: target.path().into(),
        force: true,
        mailmap_file: Some(mailmap.clone()),
        ..Options::default()
    }
    .validated_rewrite_plan()
    .unwrap();
    fs::remove_file(mailmap).unwrap();
    common::write_file(repo, "notes", "added after validation");
    git(repo, &["commit", "-qam", "new tip"]);
    let original = git(repo, &["show-ref", "--head"]);
    let result = run_plan(plan).unwrap();
    assert_eq!(result.commit_map.len(), 2);
    assert_eq!(git(repo, &["show-ref", "--head"]), original);
    assert_eq!(git(repo, &["log", "-1", "--format=%an"]), "Original");
    assert!(!repo.join(".git/filter-repo").exists());
    assert_eq!(
        git(target.path(), &["show", "HEAD:notes"]),
        "added after validation"
    );
    assert_eq!(
        git(target.path(), &["log", "-1", "--format=%an %ce %s"]),
        "Mapped mapped@example.org new tip"
    );
    assert!(target.path().join("filter-repo/already_ran").exists());
    git(target.path(), &["fsck", "--full", "--no-dangling"]);
}

#[test]
fn library_calls_are_silent_and_bind_relative_paths_before_changing_directory() {
    const CHILD: &str = "FRRS_RUN_PLAN_OUTPUT_PROBE";
    if std::env::var_os(CHILD).is_none() {
        // Isolate cwd and observe real inherited process streams, including
        // writes that bypass the Rust test harness's output capture.
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "library_calls_are_silent_and_bind_relative_paths_before_changing_directory",
                // Parallel libtest prints a timer notice to stdout after
                // 60 seconds. Keep the measured stream exclusive to the probe.
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let probe = stdout
            .split_once("probe-begin")
            .unwrap()
            .1
            .split_once("probe-end")
            .unwrap()
            .0;
        assert_eq!(probe, "\n", "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
        return;
    }
    let cwd = std::env::current_dir().unwrap();
    let dir = fixture();
    let other = fixture();
    let untouched = git(other.path(), &["show-ref", "--head"]);
    std::env::set_current_dir(dir.path()).unwrap();
    println!("probe-begin");
    let preview = Options {
        paths: vec![b"src/".to_vec()],
        sensitive: true,
        dry_run: true,
        preview_json: true,
        debug_mode: true,
        ..Options::default()
    };
    filter_repo_rs::sanity::preflight(&preview).unwrap();
    filter_repo_rs::run(&preview).unwrap();
    filter_repo_rs::run(&Options {
        mode: filter_repo_rs::Mode::Analyze,
        dry_run: true,
        write_report_json: true,
        ..Options::default()
    })
    .unwrap();
    assert!(dir
        .path()
        .join(".git/filter-repo/preview/report.json")
        .is_file());
    filter_repo_rs::run(&Options {
        detect_secrets: true,
        ..Options::default()
    })
    .unwrap();
    assert!(dir.path().join("detected-secrets.txt").is_file());
    let preview = preview.validated_rewrite_plan().unwrap();
    let mut replay = Options {
        debug_mode: true,
        dry_run: true,
        fe_stream_override: Some(".git/input.stream".into()),
        ..Options::default()
    };
    let bound = replay.validated_rewrite_plan().unwrap();
    replay.fe_stream_override = None;
    drop(replay);
    // Bind the file name at validation and read its contents at execution.
    fs::write(".git/input.stream", b"done\n").unwrap();
    let rewrite = Options {
        paths: vec![b"src/".to_vec()],
        force: true,
        backup: true,
        backup_path: Some("original.bundle".into()),
        ..Options::default()
    }
    .validated_rewrite_plan()
    .unwrap();
    std::env::set_current_dir(other.path()).unwrap();
    assert_eq!(run_plan(bound).unwrap().statistics.commits_processed, 0);
    assert_eq!(run_plan(preview).unwrap().preview.unwrap().selected, 1);
    let backup = run_plan(rewrite).unwrap().backup_path.unwrap();
    assert_eq!(
        backup.canonicalize().unwrap(),
        dir.path().join("original.bundle").canonicalize().unwrap()
    );
    let invalid = tempfile::tempdir().unwrap();
    let options = Options {
        source: invalid.path().into(),
        target: invalid.path().into(),
        force: true,
        ..Options::default()
    };
    assert!(run_plan(options.validated_rewrite_plan().unwrap()).is_err());
    println!("probe-end");
    std::env::set_current_dir(cwd).unwrap();
    assert_eq!(git(other.path(), &["show-ref", "--head"]), untouched);
    assert!(!other.path().join("original.bundle").exists());
    assert!(dir.path().join("original.bundle").is_file());
    assert_eq!(
        git(dir.path(), &["ls-tree", "-r", "--name-only", "HEAD"]),
        "src/data.txt"
    );
}

#[test]
fn preview_matches_cli_counts_and_never_claims_published_changes() {
    let dir = fixture();
    let repo = dir.path();
    let before = git(repo, &["show-ref", "--head"]);
    for (paths, invert, matched, selected) in [
        (vec!["absent"], true, 0, 2),
        (vec!["src/", "notes"], true, 2, 0),
        (vec!["src/"], false, 1, 1),
        (vec![], true, 2, 2),
    ] {
        let mut cli = common::cli_command();
        cli.current_dir(repo)
            .env_remove("FILTER_REPO_RS_CONFIG")
            .args(["--preview-json", "--backup"]);
        for selector in &paths {
            cli.args(["--path", selector]);
        }
        if invert {
            cli.arg("--invert-paths");
        }
        let output = cli.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let result = run_plan(
            Options {
                source: repo.into(),
                target: repo.into(),
                paths: paths.iter().map(|s| s.as_bytes().to_vec()).collect(),
                invert_paths: invert,
                backup: true,
                preview_json: true,
                dry_run: true,
                ..Options::default()
            }
            .validated_rewrite_plan()
            .unwrap(),
        )
        .unwrap();
        let preview = result.preview.unwrap();
        assert_eq!(
            (preview.total, preview.matched, preview.selected),
            (2, matched, selected)
        );
        assert_eq!(
            report["counts"],
            serde_json::json!({
                "total": preview.total, "matched": preview.matched, "selected": preview.selected
            })
        );
        assert_eq!(
            report["scope"]["effective_refs"],
            serde_json::json!(preview.refs)
        );
        assert_eq!(
            report["commits_processed"],
            result.statistics.commits_processed
        );
        assert!(result.commit_map.is_empty() && result.ref_map.is_empty());
        assert!(result.backup_path.is_none());
        assert_eq!(git(repo, &["show-ref", "--head"]), before);
        assert!(!repo.join(".git/filter-repo").exists());
    }
}

#[test]
fn execution_checks_current_refs_worktree_and_previous_run_marker_before_backup() {
    use filter_repo_rs::{sanity::SanityCheckError, FilterRepoError, Stage};
    let dir = fixture();
    let repo = dir.path();
    let mut options = Options {
        source: repo.into(),
        target: repo.into(),
        backup: true,
        backup_path: Some("old.bundle".into()),
        ..Options::default()
    };
    let marker = repo.join(".git/filter-repo/already_ran");
    let old = git(repo, &["rev-parse", "HEAD"]);
    let plan = options.validated_rewrite_plan().unwrap();
    fs::write(repo.join("notes"), "unstaged").unwrap();
    assert!(matches!(
        run_plan(plan),
        Err(FilterRepoError::Sanity(
            SanityCheckError::WorkingTreeNotClean {
                unstaged_dirty: true,
                ..
            }
        ))
    ));
    assert_eq!(fs::read_to_string(repo.join("notes")).unwrap(), "unstaged");
    let plan = options.validated_rewrite_plan().unwrap();
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    fs::write(&marker, "1").unwrap();
    assert!(matches!(
        run_plan(plan),
        Err(FilterRepoError::Sanity(SanityCheckError::AlreadyRan {
            user_confirmed: false,
            ..
        }))
    ));
    options.force = true;
    git(repo, &["branch", "temporary"]);
    options.refs = vec!["refs/heads/temporary".into()];
    let plan = options.validated_rewrite_plan().unwrap();
    git(repo, &["branch", "-d", "temporary"]);
    let err = run_plan(plan).unwrap_err();
    assert_eq!(err.application_stage(), Some(Stage::ValidateRefs));
    assert_eq!(git(repo, &["rev-parse", "HEAD"]), old);
    assert_eq!(fs::read_to_string(marker).unwrap(), "1");
    assert!(!repo.join("old.bundle").exists());
    assert!(!repo.join(".git/filter-repo/commit-map").exists());
}

#[test]
fn cli_and_library_publish_identical_history_maps_backup_scope_and_reports() {
    use serde_json::{json, Value};
    let seed = fixture();
    let source = seed.path();
    git(source, &["branch", "topic"]);
    git(source, &["tag", "-a", "release-1", "-m", "release"]);
    common::write_file(source, "notes", "prune this commit");
    git(source, &["commit", "-qam", "notes only"]);
    let pruned = git(source, &["rev-parse", "HEAD"]);
    common::write_file(source, "src/data.txt", "updated");
    git(source, &["commit", "-qam", "second version"]);
    let root = tempfile::tempdir().unwrap();
    let clone = |name| {
        git(
            root.path(),
            &["clone", "--no-local", "-q", source.to_str().unwrap(), name],
        );
        root.path().join(name)
    };
    let cli = clone("cli");
    let library = clone("library");
    let options = Options {
        source: library.clone(),
        target: library.clone(),
        paths: vec![br"src\".to_vec()],
        path_renames: vec![(br"src\".to_vec(), b"pkg/".to_vec())],
        branch_rename: Some((b"main".to_vec(), b"stable".to_vec())),
        tag_rename: Some((b"release-".to_vec(), b"v".to_vec())),
        backup: true,
        write_report: true,
        write_report_json: true,
        ..Options::default()
    };
    let out = common::cli_command()
        .current_dir(&cli)
        .env_remove("FILTER_REPO_RS_CONFIG")
        .args([
            "--path",
            "src/",
            "--path-rename",
            "src/:pkg/",
            "--branch-rename",
            "main:stable",
            "--tag-rename",
            "release-:v",
            "--backup",
            "--write-report",
            "--write-report-json",
            "--cleanup=none",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let result = run_plan(options.validated_rewrite_plan().unwrap()).unwrap();
    let cli_bundle = String::from_utf8(out.stdout).unwrap();
    let cli_bundle = cli_bundle
        .trim()
        .strip_prefix("Backup bundle saved to ")
        .unwrap();
    let library_bundle = result.backup_path.as_deref().unwrap();
    assert!(library_bundle.is_absolute() && library_bundle.is_file());
    assert_eq!(
        git(&cli, &["bundle", "list-heads", cli_bundle]),
        git(
            &library,
            &["bundle", "list-heads", library_bundle.to_str().unwrap()]
        )
    );
    for args in [
        &["show-ref", "--head"][..],
        &["symbolic-ref", "HEAD"],
        &["status", "--porcelain"],
        &["remote"],
        &["log", "--all", "--format=%H %P %T"],
    ] {
        assert_eq!(git(&cli, args), git(&library, args), "{args:?}");
    }
    assert_eq!(
        git(&library, &["symbolic-ref", "HEAD"]),
        "refs/heads/stable"
    );
    assert!(git(&library, &["remote"]).is_empty());
    assert_eq!(git(&library, &["show", "v1:pkg/data.txt"]), "old value");
    assert_eq!(git(&library, &["show", "topic:pkg/data.txt"]), "old value");
    assert_eq!(fs::read(library.join("pkg/data.txt")).unwrap(), b"updated");
    assert!(result
        .commit_map
        .iter()
        .any(|(old, new)| old == pruned.as_bytes() && new.is_none()));
    assert_eq!(result.statistics.commits_processed, 3);
    assert_eq!(result.statistics.refs_rewritten, 2);
    let cli = cli.join(".git/filter-repo");
    let library = library.join(".git/filter-repo");
    for name in ["commit-map", "ref-map", "report.txt"] {
        assert_eq!(
            fs::read(cli.join(name)).unwrap(),
            fs::read(library.join(name)).unwrap(),
            "{name}"
        );
    }
    let read_report = |dir: &Path| {
        let mut report: Value =
            serde_json::from_slice(&fs::read(dir.join("report.json")).unwrap()).unwrap();
        report["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("timestamp");
        report
    };
    let report = read_report(&library);
    assert_eq!(read_report(&cli), report);
    assert_eq!(
        report["statistics"],
        json!({
            "commits_processed": result.statistics.commits_processed,
            "blobs_processed": result.statistics.blobs_processed,
            "refs_rewritten": result.statistics.refs_rewritten,
        })
    );
    assert!(library.join("already_ran").exists());
    assert!(!library.join("recovery.json").exists());
}
