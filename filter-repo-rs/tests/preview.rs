//! Exercise the public CLI in independent local clones, including the real importer.
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn cli(repo: &Path, args: &[&str], expected: i32) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_filter-repo-rs"))
        .current_dir(repo)
        .env_remove("FRRS_DEBUG")
        .env_remove("FILTER_REPO_RS_CONFIG")
        .stdin(Stdio::null())
        .args(args)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(expected), "{args:?}: {out:?}");
    out
}

fn commit(repo: &Path, subject: &str) {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", subject]);
}

fn fixture() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("seed");
    fs::create_dir(&src).unwrap();
    git(&src, &["init", "-q"]);
    git(&src, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(&src, &["config", "user.name", "Preview"]);
    git(&src, &["config", "user.email", "test@example.invalid"]);
    fs::create_dir(src.join("docs")).unwrap();
    fs::write(src.join("keep"), "keep").unwrap();
    fs::write(src.join("docs/name"), "fixture-private-content").unwrap();
    fs::write(src.join("docs/name.bak"), "history only").unwrap();
    commit(&src, "fixture-private-subject");
    git(&src, &["branch", "control"]);
    fs::write(src.join("docs/name"), "v2").unwrap();
    fs::remove_file(src.join("docs/name.bak")).unwrap();
    commit(&src, "second version");
    git(&src, &["tag", "old-tag"]);
    git(&src, &["checkout", "-qb", "topic"]);
    fs::write(src.join("topic only"), "other branch").unwrap();
    commit(&src, "topic file");
    git(&src, &["checkout", "-q", "main"]);
    fs::write(src.join("keep"), "descendant").unwrap();
    commit(&src, "descendant");
    git(root.path(), &["clone", "--no-local", "-q", "seed", "clone"]);
    root
}

fn snapshot(repo: &Path) -> (String, String, String, Vec<u8>, Vec<u8>, Vec<u8>) {
    (
        git(repo, &["show-ref", "--head"]),
        git(repo, &["symbolic-ref", "HEAD"]),
        git(repo, &["status", "--porcelain", "--untracked-files=all"]),
        fs::read(repo.join(".git/config")).unwrap(),
        fs::read(repo.join("docs/name")).unwrap(),
        fs::read(repo.join("keep")).unwrap(),
    )
}

fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.path().is_file())
        .map(|entry| {
            (
                entry.file_name().into_string().unwrap(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect()
}

#[test]
fn repeated_previews_never_publish_rewrite_artifacts() {
    let root = fixture();
    let repo = root.path().join("clone");
    let meta = repo.join(".git/filter-repo");
    let before = snapshot(&repo);
    cli(&repo, &["--dry-run", "--backup", "--cleanup"], 0);
    assert!(!meta.exists());
    let args = [
        "--dry-run",
        "--tag-rename",
        "old-:new-",
        "--write-report",
        "--write-report-json",
    ];
    for _ in 0..2 {
        let out = cli(&repo, &args, 0);
        assert!(!String::from_utf8_lossy(&out.stderr).contains("New history written"));
        assert_eq!(snapshot(&repo), before);
        assert!(files(&meta).is_empty());
        assert_eq!(files(&meta.join("preview")).len(), 2);
        let report: Value =
            serde_json::from_slice(&fs::read(meta.join("preview/report.json")).unwrap()).unwrap();
        assert_eq!(report["statistics"]["refs_rewritten"], 0);
    }

    cli(
        &repo,
        &[
            "--tag-rename",
            "old-:new-",
            "--write-report",
            "--write-report-json",
            "--path",
            "docs/",
            "--invert-paths",
        ],
        0,
    );
    let real = files(&meta);
    assert_eq!(
        git(&repo, &["rev-parse", "new-tag"]),
        git(&repo, &["rev-parse", "control"])
    );
    assert_eq!(git(&repo, &["tag"]).trim(), "new-tag");
    for key in [
        "already_ran",
        "commit-map",
        "ref-map",
        "target-marks",
        "report.txt",
        "report.json",
    ] {
        assert!(!real[key].is_empty(), "{key}");
    }
    assert_eq!(real.len(), 6);
    let refs = git(&repo, &["show-ref", "--head"]);
    assert!(git(&repo, &["remote"]).is_empty());
    for _ in 0..2 {
        cli(&repo, &args, 0);
        assert_eq!(files(&meta), real);
        assert_eq!(git(&repo, &["show-ref", "--head"]), refs);
    }
    assert_ne!(
        files(&meta.join("preview"))["report.json"],
        real["report.json"]
    );
}

#[test]
fn raw_streams_require_separate_explicit_permission() {
    let root = fixture();
    let repo = root.path().join("clone");
    let meta = repo.join(".git/filter-repo");
    fs::write(
        root.path().join("rules"),
        "fixture-private-content==>redacted\n",
    )
    .unwrap();
    let args = [
        "--debug-mode",
        "--replace-text",
        "../rules",
        "--write-report",
        "--write-report-json",
    ];
    let mut preview = args.to_vec();
    preview.push("--dry-run");
    cli(&repo, &preview, 0);
    assert!(!meta.join("preview/debug").exists());
    preview.push("--dump-streams");
    let dump = cli(&repo, &preview, 0);
    assert!(String::from_utf8_lossy(&dump.stderr).contains("sensitive"));
    let streams = files(&meta.join("preview/debug"));
    assert!(String::from_utf8_lossy(&streams["fast-export.original"])
        .contains("fixture-private-content"));
    assert!(!String::from_utf8_lossy(&streams["fast-export.filtered"])
        .contains("fixture-private-content"));
    let out = cli(&repo, &args, 0);
    assert!(!meta.join("debug").exists());
    assert_eq!(files(&meta.join("preview/debug")), streams);
    for data in files(&meta)
        .values()
        .chain(files(&meta.join("preview")).values())
        .chain([&out.stdout, &out.stderr])
    {
        assert!(!String::from_utf8_lossy(data).contains("fixture-private"));
    }
}

fn preview(repo: &Path, args: &[&str]) -> Value {
    let mut flags = vec!["--preview-json"];
    flags.extend_from_slice(args);
    let out = cli(repo, &flags, 0);
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["count_unit"], "file_change");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("fixture-private"));
    report
}

#[test]
fn inverted_preview_status_tracks_matches_even_when_selection_is_empty() {
    let root = fixture();
    let repo = root.path().join("clone");
    let before = snapshot(&repo);
    let main = "refs/heads/main";
    let topic = "refs/remotes/origin/topic";
    for (pattern, status, matched, selected) in [
        ("^absent/", "no_match", 0, 7),
        ("^docs/", "matched", 4, 3),
        (".*", "matched", 7, 0),
    ] {
        let report = preview(
            &repo,
            &[
                "--ref",
                main,
                "--ref",
                topic,
                "--path-regex",
                pattern,
                "--invert-paths",
            ],
        );
        assert_eq!(report["scope"]["refs"], json!([main, topic]));
        assert_eq!(report["scope"]["effective_refs"], json!([main, topic]));
        assert_eq!(report["scope"]["partial"], true);
        assert_eq!(report["scope"]["local_only"], true);
        assert_eq!(report["status"], status);
        assert_eq!(
            report["counts"],
            json!({"total": 7, "matched": matched, "selected": selected})
        );
        assert!(report.get("inherited_path_changes").is_none());
        assert_eq!(snapshot(&repo), before);
        assert!(!repo.join(".git/filter-repo").exists());
    }
}

#[test]
fn a_range_preview_distinguishes_inherited_edits_from_exported_matches() {
    let root = fixture();
    let repo = root.path().join("clone");
    let before = snapshot(&repo);
    let args = ["--ref", "HEAD^..HEAD", "--path", "docs/", "--invert-paths"];
    let report = preview(&repo, &args);
    assert_eq!(report["status"], "no_match");
    assert_eq!(
        report["counts"],
        json!({"total":1,"matched":0,"selected":1})
    );
    assert_eq!(report["inherited_path_changes"], 1);
    assert_eq!(report["scope"]["refs"], json!(["HEAD^..HEAD"]));
    assert_eq!(
        report["scope"]["effective_refs"],
        json!(["refs/heads/main"])
    );
    let plan = filter_repo_rs::Options {
        source: repo.clone(),
        target: repo.clone(),
        refs: vec!["HEAD^..HEAD".into()],
        paths: vec![b"docs/".to_vec()],
        invert_paths: true,
        dry_run: true,
        preview_json: true,
        ..Default::default()
    }
    .validated_rewrite_plan()
    .unwrap();
    let counts = filter_repo_rs::run_plan(plan).unwrap().preview.unwrap();
    assert_eq!(report["counts"]["matched"], counts.matched);
    assert_eq!(report["counts"]["selected"], counts.selected);
    assert_eq!(
        report["inherited_path_changes"],
        counts.inherited_path_changes
    );
    assert_eq!(snapshot(&repo), before);
    assert!(!repo.join(".git/filter-repo").exists());
    let rename = preview(
        &repo,
        &["--ref", "HEAD^..HEAD", "--path-rename", "docs/:dst/"],
    );
    assert_eq!(rename["inherited_path_changes"], 1);
    let untouched = preview(
        &repo,
        &["--ref", "HEAD^..HEAD", "--path-rename", "missing/:dst/"],
    );
    assert!(untouched.get("inherited_path_changes").is_none());
    assert_eq!(snapshot(&repo), before);
    cli(&repo, &args, 0);
    assert_eq!(
        git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"]),
        "keep\n"
    );
    assert_eq!(git(&repo, &["show", "HEAD^:docs/name"]), "v2");
}

#[test]
fn path_matches_are_scoped_to_exported_history_before_inversion_and_renames() {
    let root = fixture();
    let repo = root.path().join("clone");
    let before = snapshot(&repo);
    let main = "refs/heads/main";
    let topic = "refs/remotes/origin/topic";
    // Debug diagnostics must still leave stdout as a single JSON object.
    let all = preview(&repo, &["--debug-mode", "--path", "topic only"]);
    assert_eq!(all["status"], "matched");
    assert_eq!(all["scope"]["refs"], json!(["--all"]));
    assert_eq!(all["scope"]["partial"], false);
    assert!(all["scope"]["effective_refs"]
        .as_array()
        .unwrap()
        .contains(&json!(topic)));
    let miss = preview(&repo, &["--refs", main, "--path", "topic only"]);
    assert_eq!(miss["status"], "no_match");
    assert_eq!(miss["counts"]["matched"], 0);

    let report = preview(
        &repo,
        &[
            "--ref",
            main,
            "--refs",
            topic,
            "--path",
            "docs/name",
            "--invert-paths",
        ],
    );
    assert_eq!(report["scope"]["effective_refs"], json!([main, topic]));
    assert_eq!(report["scope"]["refs"], json!([main, topic]));
    assert_eq!(report["scope"]["partial"], true);
    assert_eq!(report["selectors"]["path_rule"], "byte_prefix");
    assert_eq!(report["selectors"]["invert_paths"], true);
    // Two modifications to name and an add + delete of the historical .bak.
    assert_eq!(
        report["counts"],
        json!({"total":7, "matched":4, "selected":3})
    );
    assert_eq!(report["commits_processed"], 4);
    let exact = preview(
        &repo,
        &[
            "--refs",
            main,
            "--path-regex",
            "^docs/name$",
            "--path-rename",
            "docs/:new/",
        ],
    );
    assert_eq!(exact["counts"]["matched"], 2);
    assert_eq!(
        exact["selectors"]["path_renames"],
        json!([["docs/", "new/"]])
    );
    let history = preview(&repo, &["--refs", main, "--path-glob", "docs/*.bak"]);
    assert_eq!(history["counts"]["matched"], 2);
    assert_eq!(snapshot(&repo), before);
    assert!(!repo.join(".git/filter-repo").exists());
}

#[test]
fn real_rewrite_restricts_both_refs_and_preserves_historical_same_prefix_file() {
    let root = fixture();
    let repo = root.path().join("clone");
    git(&repo, &["branch", "topic", "origin/topic"]);
    let control = git(&repo, &["rev-parse", "origin/control"]);
    let main = "refs/heads/main";
    let topic = "refs/heads/topic";
    let args = [
        "--refs",
        main,
        "--ref",
        topic,
        "--path-regex",
        "^docs/name$",
        "--invert-paths",
    ];
    let report = preview(&repo, &args);
    assert_eq!(report["scope"]["effective_refs"], json!([main, topic]));
    cli(&repo, &args, 0);
    for name in [main, topic] {
        assert!(git(&repo, &["rev-list", name, "--", "docs/name"]).is_empty());
        assert_eq!(
            git(&repo, &["rev-list", "--count", name, "--", "docs/name.bak"]).trim(),
            "2"
        );
    }
    assert_eq!(git(&repo, &["rev-parse", "origin/control"]), control);
    assert_eq!(
        git(&repo, &["show", "origin/control:docs/name"]),
        "fixture-private-content"
    );
}

#[test]
fn library_revision_selection_preserves_the_same_refs_and_origin_as_the_cli() {
    let main = "refs/heads/main";
    let topic = "refs/heads/topic";
    for refs in [&[main][..], &[main, topic][..]] {
        let root = fixture();
        let cli_repo = root.path().join("clone");
        let library_repo = root.path().join("library");
        git(
            root.path(),
            &["clone", "--no-local", "-q", "seed", "library"],
        );
        if refs.contains(&topic) {
            for repo in [&cli_repo, &library_repo] {
                git(repo, &["branch", "topic", "origin/topic"]);
            }
        }
        let remotes = [
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/remotes",
        ];
        let before = git(&library_repo, &remotes);
        assert!(before.contains("refs/remotes/origin/control "));

        let mut args = vec!["--path-rename", "docs/:renamed/"];
        for name in refs {
            args.extend(["--ref", *name]);
        }
        cli(&cli_repo, &args, 0);
        let opts = filter_repo_rs::Options {
            source: library_repo.clone(),
            target: library_repo.clone(),
            refs: refs.iter().map(|name| name.to_string()).collect(),
            path_renames: vec![(b"docs/".to_vec(), b"renamed/".to_vec())],
            ..Default::default()
        };
        filter_repo_rs::run(&opts).unwrap();

        assert_eq!(git(&library_repo, &["remote"]).trim(), "origin");
        assert_eq!(git(&library_repo, &remotes), before);
        assert_eq!(
            git(&library_repo, &["show-ref"]),
            git(&cli_repo, &["show-ref"])
        );
        for name in refs {
            assert_eq!(
                git(&library_repo, &["show", &format!("{name}:renamed/name")]),
                "v2"
            );
        }
    }
}

#[test]
fn sensitive_scope_warnings_reach_the_cli_and_library_reports_before_publication() {
    for (partial, dry_run, warning) in [
        (true, true, Some("partial_sensitive")),
        (true, false, Some("partial_sensitive")),
        (false, true, None),
        (false, false, Some("missing_origin")),
    ] {
        let root = fixture();
        let cli_repo = root.path().join("clone");
        let library_repo = root.path().join("library");
        git(
            root.path(),
            &["clone", "--no-local", "-q", "seed", "library"],
        );
        // No real remote is contacted. Full previews skip the origin lookup.
        if !partial {
            for repo in [&cli_repo, &library_repo] {
                git(repo, &["remote", "remove", "origin"]);
            }
        }
        let before = dry_run.then(|| (snapshot(&cli_repo), snapshot(&library_repo)));
        let mut args = vec!["--sensitive", "--force", "--quiet", "--write-report-json"];
        if partial {
            args.extend(["--ref", "refs/heads/main"]);
        }
        if dry_run {
            args.push("--dry-run");
        }
        let out = cli(&cli_repo, &args, 0);
        let opts = filter_repo_rs::Options {
            source: library_repo.clone(),
            target: library_repo.clone(),
            refs: vec![if partial { "refs/heads/main" } else { "--all" }.into()],
            sensitive: true,
            force: true,
            quiet: true,
            dry_run,
            write_report_json: true,
            cleanup: if partial || dry_run {
                filter_repo_rs::opts::CleanupMode::None
            } else {
                filter_repo_rs::opts::CleanupMode::Standard
            },
            ..Default::default()
        };
        let result = filter_repo_rs::run_plan(opts.validated_rewrite_plan().unwrap()).unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        let mut codes: Vec<_> = warning.into_iter().collect();
        // Older exporters cannot detect signed commits even on unsigned
        // repositories. The CLI and the result must report that limit too.
        if stderr.contains("this Git cannot report signed commits") {
            codes.push("commit_signature_check_unavailable");
        }
        assert_eq!(
            result.warnings.iter().map(|w| w.code()).collect::<Vec<_>>(),
            codes
        );
        let expected = (!codes.is_empty())
            .then(|| Value::Array(codes.iter().map(|code| json!({"code": code})).collect()));
        let report = |repo: &Path| {
            let meta = repo.join(".git/filter-repo");
            let file = if dry_run {
                "preview/report.json"
            } else {
                "report.json"
            };
            let mut report: Value =
                serde_json::from_slice(&fs::read(meta.join(file)).unwrap()).unwrap();
            assert_eq!(report.get("warnings"), expected.as_ref(), "{args:?}");
            assert_eq!(meta.join("already_ran").exists(), !dry_run);
            assert_eq!(meta.join("commit-map").exists(), !dry_run);
            report["metadata"]
                .as_object_mut()
                .unwrap()
                .remove("timestamp");
            report
        };
        assert_eq!(report(&cli_repo), report(&library_repo));
        assert_eq!(
            stderr
                .matches("limited to the selected local revisions")
                .count(),
            usize::from(partial)
        );
        assert_eq!(
            stderr.matches("no 'origin' remote found").count(),
            usize::from(!partial && !dry_run)
        );
        if let Some((cli_before, library_before)) = before {
            assert_eq!(snapshot(&cli_repo), cli_before);
            assert_eq!(snapshot(&library_repo), library_before);
        } else {
            assert_eq!(
                git(&cli_repo, &["show-ref", "--head"]),
                git(&library_repo, &["show-ref", "--head"])
            );
            let map = ".git/filter-repo/commit-map";
            assert_eq!(
                fs::read(cli_repo.join(map)).unwrap(),
                fs::read(library_repo.join(map)).unwrap()
            );
        }
    }
}

#[test]
fn library_preview_preserves_the_report_failure_stage_without_touching_history() {
    let root = fixture();
    let repo = root.path().join("clone");
    let before = snapshot(&repo);
    fs::create_dir_all(repo.join(".git/filter-repo/preview/report.json")).unwrap();
    let out = cli(&repo, &["--preview-json", "--write-report-json"], 1);
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!({"schema_version":1,"status":"error","stage":"preview"})
    );
    let error = filter_repo_rs::run(&filter_repo_rs::Options {
        source: repo.clone(),
        target: repo.clone(),
        dry_run: true,
        preview_json: true,
        write_report_json: true,
        ..Default::default()
    })
    .unwrap_err();
    assert_eq!(
        error.application_stage(),
        Some(filter_repo_rs::Stage::Preview)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains(&error.to_string()));
    assert_eq!(snapshot(&repo), before);
    assert!(files(&repo.join(".git/filter-repo")).is_empty());
}

#[test]
fn malformed_scope_is_an_error_never_a_fallback_or_a_miss() {
    let root = fixture();
    let repo = root.path().join("clone");
    let before = snapshot(&repo);
    for args in [
        &["--refs"][..],
        &["--refs", "--dry-run"],
        &["--ref", ""],
        &["--refs", " "],
        &["--path", "--dry-run"],
        &["--refs", "main", "topic"],
        &["--analyze-json"],
        &["--detect-secrets"],
    ] {
        let mut flags = vec!["--preview-json"];
        flags.extend_from_slice(args);
        let out = cli(&repo, &flags, 2);
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            report,
            json!({"schema_version":1,"status":"error","stage":"arguments"})
        );
    }
    for arg in ["no-such-ref", "keep"] {
        let out = cli(&repo, &["--preview-json", "--ref", arg], 1);
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["status"], "error");
        assert_eq!(report["stage"], "preview");
        let error = filter_repo_rs::run(&filter_repo_rs::Options {
            source: repo.clone(),
            target: repo.clone(),
            refs: vec![arg.into()],
            dry_run: true,
            preview_json: true,
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(
            error.application_stage(),
            Some(filter_repo_rs::Stage::ValidateRefs)
        );
    }
    cli(&repo, &["--refs", "--preview-json"], 2);
    cli(&repo, &["--path", "--dry-run"], 2);
    assert_eq!(snapshot(&repo), before);
    assert!(!repo.join(".git/filter-repo").exists());
}

#[test]
fn invalid_rules_never_echo_sensitive_patterns_or_open_streams() {
    let root = fixture();
    let repo = root.path().join("clone");
    let rule = "fixture-private-value[";
    fs::write(
        root.path().join("bad-rules"),
        format!("# private\nregex:{rule}==>x\n"),
    )
    .unwrap();
    for arg in ["--replace-text", "--replace-message", "--path-regex"] {
        let (value, exit) = if arg == "--path-regex" {
            (rule, 2)
        } else {
            ("../bad-rules", 1)
        };
        let out = cli(
            &repo,
            &["--preview-json", "--dump-streams", arg, value],
            exit,
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap()["status"],
            "error"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(arg));
        assert!(!stderr.contains("fixture-private"));
        assert!(!repo.join(".git/filter-repo").exists());
    }
}

#[cfg(unix)]
#[test]
fn a_linked_preview_directory_cannot_redirect_reports_into_real_metadata() {
    let root = fixture();
    let repo = root.path().join("clone");
    let meta = repo.join(".git/filter-repo");
    fs::create_dir(&meta).unwrap();
    fs::write(meta.join("report.txt"), "previous").unwrap();
    std::os::unix::fs::symlink(".", meta.join("preview")).unwrap();
    let out = cli(&repo, &["--preview-json", "--write-report"], 1);
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["status"],
        "error"
    );
    assert_eq!(fs::read(meta.join("report.txt")).unwrap(), b"previous");
}

#[test]
fn an_empty_library_ref_list_fails_without_writing() {
    let root = fixture();
    let repo = root.path().join("clone");
    let opts = filter_repo_rs::Options {
        refs: vec![],
        source: repo.clone(),
        target: repo.clone(),
        ..Default::default()
    };
    let before = snapshot(&repo);
    assert!(filter_repo_rs::run(&opts)
        .unwrap_err()
        .to_string()
        .contains("non-empty ref"));
    assert_eq!(snapshot(&repo), before);
    assert!(!repo.join(".git/filter-repo").exists());
}
