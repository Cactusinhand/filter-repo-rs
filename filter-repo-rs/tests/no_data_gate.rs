mod common;
use common::*;

fn has_arg(cmd: &[String], needle: &str) -> bool {
    cmd.iter().any(|a| a == needle)
}

#[test]
fn in_place_rewrites_and_previews_reuse_blob_ids_without_exporting_contents() {
    for flags in [
        &["--force"][..],
        &["--force", "--date-shift", "+1 hour"],
        &["--force", "--path-rename", "README.md:moved"],
        &["--preview-json", "--path", "README.md"],
        &["--dry-run"],
    ] {
        let repo = init_repo();
        let before = run_git(&repo, &["rev-parse", "HEAD:README.md"]).1;
        let (out, log) = run_cli_with_git_spy(&repo, flags);
        assert!(out.status.success(), "{flags:?}: {out:?}");
        let cmds = git_commands_for_repo(&repo, &log);
        let export = find_git_command(&cmds, "fast-export").unwrap();
        assert!(has_arg(export, "--no-data"), "{flags:?}: {export:?}");
        let path = if flags.contains(&"--path-rename") {
            "HEAD:moved"
        } else {
            "HEAD:README.md"
        };
        assert_eq!(run_git(&repo, &["rev-parse", path]).1, before);
    }
}

#[test]
fn different_paths_to_the_same_repository_still_reuse_ids() {
    let repo = init_repo();
    let absolute = repo.canonicalize().unwrap();
    let (out, log) = run_cli_in_repo_with_git_spy(
        &repo,
        &["--target", absolute.to_str().unwrap(), "--dry-run"],
    );
    assert!(out.status.success(), "{out:?}");
    let cmds = git_commands_for_repo(&repo, &log);
    // The capabilities probe also runs inside the repository here.
    let export = find_git_command(&cmds, "--show-original-ids").unwrap();
    assert!(has_arg(export, "--no-data"), "{export:?}");
}

#[test]
fn reports_count_distinct_exported_blobs_before_path_filtering_without_reading_contents() {
    for flag in ["--write-report", "--write-report-json"] {
        let repo = init_repo();
        write_file(&repo, "copy", "hello");
        write_file(&repo, "ignored", "other");
        assert_eq!(run_git(&repo, &["add", "."]).0, 0);
        assert_eq!(run_git(&repo, &["commit", "-qm", "two paths"]).0, 0);
        let (out, log) = run_cli_with_git_spy(&repo, &["--dry-run", "--path", "README.md", flag]);
        assert!(out.status.success(), "{flag}: {out:?}");
        let dir = repo.join(".git/filter-repo/preview");
        if flag == "--write-report" {
            let report = std::fs::read_to_string(dir.join("report.txt")).unwrap();
            assert!(report.contains("Total blobs processed: 2"), "{report}");
        } else {
            let report: serde_json::Value =
                serde_json::from_slice(&std::fs::read(dir.join("report.json")).unwrap()).unwrap();
            assert_eq!(report["statistics"]["blobs_processed"], 2);
        }
        let cmds = git_commands_for_repo(&repo, &log);
        let export = find_git_command(&cmds, "fast-export").unwrap();
        assert!(has_arg(export, "--no-data"), "{flag}: {export:?}");
    }
}

#[test]
fn id_reports_match_payload_counts_for_annotated_and_lightweight_blob_tags() {
    let repo = init_repo();
    for (name, annotated) in [("solo", true), ("light", false)] {
        write_file(&repo, name, name);
        let (code, id, _) = run_git(&repo, &["hash-object", "-w", name]);
        assert_eq!(code, 0);
        let mut args = vec!["tag", name, id.trim()];
        if annotated {
            args.extend(["-a", "-m", name]);
        }
        assert_eq!(run_git(&repo, &args).0, 0);
    }
    assert_eq!(
        run_git(
            &repo,
            &["tag", "-a", "duplicate", "HEAD:README.md", "-m", "tag"]
        )
        .0,
        0
    );
    for dump in [true, false] {
        let mut args = vec!["--dry-run", "--write-report-json"];
        if dump {
            args.push("--dump-streams");
        }
        let (out, log) = run_cli_with_git_spy(&repo, &args);
        assert!(out.status.success(), "{out:?}");
        let report: serde_json::Value = serde_json::from_slice(
            &std::fs::read(repo.join(".git/filter-repo/preview/report.json")).unwrap(),
        )
        .unwrap();
        // Git exports the annotated target and the regular file once each.
        // A lightweight blob tag alone produces no blob record.
        assert_eq!(report["statistics"]["blobs_processed"], 2);
        let cmds = git_commands_for_repo(&repo, &log);
        let export = find_git_command(&cmds, "fast-export").unwrap();
        assert_eq!(has_arg(export, "--no-data"), !dump, "{export:?}");
    }
}

#[test]
fn explicitly_id_only_and_size_filtered_reports_still_count_zero_payloads() {
    for extra in [&["--no-data"][..], &["--max-blob-size", "100"]] {
        let repo = init_repo();
        let mut args = vec!["--dry-run", "--write-report-json"];
        args.extend_from_slice(extra);
        let (out, _) = run_cli_with_git_spy(&repo, &args);
        assert!(out.status.success(), "{out:?}");
        let report: serde_json::Value = serde_json::from_slice(
            &std::fs::read(repo.join(".git/filter-repo/preview/report.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(report["statistics"]["blobs_processed"], 0);
    }
}

#[test]
fn auto_no_data_enabled_when_safe_and_useful() {
    let repo = init_repo();
    // Add a moderately large file so that --max-blob-size matters
    write_file(&repo, "large.bin", &"x".repeat(4096));
    run_git(&repo, &["add", "."]);
    assert_eq!(run_git(&repo, &["commit", "-m", "add large"]).0, 0);

    let (out, inv) = run_cli_with_git_spy(&repo, &["--max-blob-size", "1024", "--force"]);
    assert!(out.status.success(), "run should succeed");
    let cmds = git_commands_for_repo(&repo, &inv);
    // Find fast-export invocation
    let fe = cmds
        .iter()
        .find(|c| c.iter().any(|a| a == "fast-export"))
        .expect("fast-export was invoked");
    assert!(
        has_arg(fe, "--no-data"),
        "expected auto --no-data in fast-export args: {:?}",
        fe
    );
}

#[test]
fn explicit_no_data_cannot_silently_skip_blob_replacements() {
    let repo = init_repo();
    let head = run_git(&repo, &["rev-parse", "HEAD"]).1;
    let rules = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(rules.path(), b"hello==>changed\n").unwrap();
    let path = rules.path().to_str().unwrap();
    for flags in [
        vec!["--force", "--backup", "--no-data", "--replace-text", path],
        vec!["--replace-text", path, "--no-data", "--preview-json"],
    ] {
        let (out, log) = run_cli_with_git_spy(&repo, &flags);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{stderr}");
        assert!(
            stderr.contains("--no-data") && stderr.contains("--replace-text"),
            "{stderr}"
        );
        assert!(!stderr.contains(path));
        if flags.contains(&"--preview-json") {
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(),
                serde_json::json!({"schema_version":1, "status":"error", "stage":"arguments"})
            );
        }
        let cmds = git_commands_for_repo(&repo, &log);
        assert!(find_git_command(&cmds, "fast-export").is_none());
        assert!(find_git_command(&cmds, "bundle").is_none());
        assert_eq!(run_git(&repo, &["rev-parse", "HEAD"]).1, head);
        assert!(!repo.join(".git/filter-repo").exists());
    }
}

#[test]
fn invalid_library_no_data_combination_fails_before_opening_rules() {
    use filter_repo_rs::{FilterRepoError, Options};
    let options = Options {
        no_data: true,
        replace_text_file: Some("nonexistent-private-file".into()),
        source: "missing-source".into(),
        target: "missing-target".into(),
        ..Default::default()
    };
    let error = filter_repo_rs::run(&options).unwrap_err();
    assert!(
        matches!(error,FilterRepoError::InvalidOptions(ref msg)
        if msg.contains("--no-data") && msg.contains("--replace-text") && !msg.contains("private-file")),
        "{error}"
    );
}

#[test]
fn blob_replacements_keep_data_even_with_size_filtering() {
    let repo = init_repo();
    let rules = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(rules.path(), b"hello==>changed\n").unwrap();
    let (out, log) = run_cli_with_git_spy(
        &repo,
        &[
            "--force",
            "--max-blob-size",
            "100",
            "--replace-text",
            rules.path().to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let cmds = git_commands_for_repo(&repo, &log);
    assert!(!has_arg(
        find_git_command(&cmds, "fast-export").unwrap(),
        "--no-data"
    ));
    assert_eq!(run_git(&repo, &["show", "HEAD:README.md"]).1, "changed");
}
