mod common;
use common::*;
#[cfg(unix)]
use std::{
    path::Path,
    process::{Child, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

#[cfg(unix)]
fn wait_with_timeout(mut child: Child, timeout: Duration) -> Output {
    let start = Instant::now();
    loop {
        if child
            .try_wait()
            .expect("poll filter-repo-rs child process")
            .is_some()
        {
            return child
                .wait_with_output()
                .expect("collect filter-repo-rs child output");
        }

        if start.elapsed() >= timeout {
            let _ = child.kill();
            let output = child
                .wait_with_output()
                .expect("collect timed-out filter-repo-rs output");
            panic!(
                "filter-repo-rs timed out after {:?}\nstdout:\n{}\nstderr:\n{}",
                timeout,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }

        thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
fn find_git_on_path() -> String {
    std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join("git"))
                .find(|candidate| candidate.is_file())
        })
        .expect("git should be on PATH")
        .to_string_lossy()
        .into_owned()
}

#[cfg(unix)]
fn prepend_path(command: &mut std::process::Command, dir: &Path) {
    let current_path = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![dir.to_path_buf()];
    paths.extend(std::env::split_paths(&current_path));
    command.env("PATH", std::env::join_paths(paths).expect("join PATH"));
}

#[cfg(unix)]
fn write_fake_git(repo: &Path, script: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let bin_dir = repo.join("fake-git-bin");
    std::fs::create_dir_all(&bin_dir).expect("create fake git dir");
    let git_path = bin_dir.join("git");
    std::fs::write(&git_path, script).expect("write fake git");
    let mut perms = std::fs::metadata(&git_path)
        .expect("fake git metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&git_path, perms).expect("make fake git executable");
    bin_dir
}

#[cfg(unix)]
fn write_batch_all_objects_stderr_flood_git(repo: &Path) -> std::path::PathBuf {
    write_fake_git(
        repo,
        r#"#!/bin/sh
saw_cat_file=0
saw_batch_all=0
for arg in "$@"; do
  if [ "$arg" = "cat-file" ]; then
    saw_cat_file=1
  fi
  if [ "$arg" = "--batch-all-objects" ]; then
    saw_batch_all=1
  fi
done
if [ "$saw_cat_file" = "1" ] && [ "$saw_batch_all" = "1" ]; then
  i=0
  while [ "$i" -lt 5000 ]; do
    printf 'batch-all stderr flood %05d 0123456789abcdef0123456789abcdef\n' "$i" >&2
    i=$((i + 1))
  done
  exit 1
fi
exec "$FRRS_REAL_GIT" "$@"
"#,
    )
}

#[test]
fn max_blob_size_edge_cases() {
    let repo = init_repo();
    write_file(&repo, "empty.txt", "");
    write_file(&repo, "tiny.txt", "A");
    let threshold_content = vec![b'X'; 100];
    std::fs::write(repo.join("threshold.bin"), &threshold_content).unwrap();
    let over_content = vec![b'Y'; 101];
    std::fs::write(repo.join("over.bin"), &over_content).unwrap();
    let large_content = vec![b'Z'; 10000];
    std::fs::write(repo.join("large.bin"), &large_content).unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "add edge case files"]);
    run_tool_expect_success(&repo, |o| {
        o.max_blob_size = Some(100);
    });
    let (_c2, tree, _e2) = run_git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(tree.contains("empty.txt"));
    assert!(tree.contains("tiny.txt"));
    assert!(tree.contains("threshold.bin"));
    assert!(!tree.contains("over.bin"));
    assert!(!tree.contains("large.bin"));
}

#[test]
fn max_blob_size_with_path_filtering() {
    let repo = init_repo();
    std::fs::create_dir_all(repo.join("keep")).unwrap();
    std::fs::create_dir_all(repo.join("drop")).unwrap();
    let large_content = vec![b'A'; 2000];
    std::fs::write(repo.join("keep/large.bin"), &large_content).unwrap();
    std::fs::write(repo.join("drop/large.bin"), &large_content).unwrap();
    std::fs::write(repo.join("keep/small.txt"), "small content").unwrap();
    std::fs::write(repo.join("drop/small.txt"), "small content").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(
        &repo,
        &["commit", "-m", "add files in different directories"],
    );
    run_tool_expect_success(&repo, |o| {
        o.max_blob_size = Some(1000);
        o.paths.push(b"keep/".to_vec());
    });
    let (_c2, tree, _e2) = run_git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(tree.contains("keep/small.txt"));
    assert!(!tree.contains("drop/"));
    assert!(!tree.contains("keep/large.bin"));
}

#[test]
fn max_blob_size_with_strip_blobs_by_sha() {
    let repo = init_repo();
    let content1 = "test content 1";
    let content2 = "test content 2";
    std::fs::write(repo.join("file1.txt"), content1).unwrap();
    std::fs::write(repo.join("file2.txt"), content2).unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "add test files"]);
    let (_c1, sha1_output, _e1) = run_git(&repo, &["hash-object", "file1.txt"]);
    let (_c2, sha2_output, _e2) = run_git(&repo, &["hash-object", "file2.txt"]);
    let sha1 = sha1_output.trim();
    let sha2 = sha2_output.trim();
    let sha_list_content = format!("{}\n{}", sha1, sha2);
    std::fs::write(repo.join("sha_list.txt"), &sha_list_content).unwrap();
    run_git(&repo, &["add", "sha_list.txt"]);
    run_git(&repo, &["commit", "-m", "add sha list"]);
    run_tool_expect_success(&repo, |o| {
        o.max_blob_size = Some(1000);
        o.strip_blobs_with_ids = Some(repo.join("sha_list.txt"));
    });
    let (_c2, tree, _e2) = run_git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(!tree.contains("file1.txt"));
    assert!(!tree.contains("file2.txt"));
}

#[test]
fn max_blob_size_empty_repository() {
    let repo = init_repo();
    run_tool_expect_success(&repo, |o| {
        o.max_blob_size = Some(1000);
    });
    let (_c2, tree, _e2) = run_git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(tree.contains("README.md"));
}

#[test]
fn a_successful_empty_size_inventory_does_not_report_a_fallback() {
    use filter_repo_rs::{run_plan, Options, RewriteWarning};
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    assert_eq!(run_git(repo, &["init", "--quiet"]).0, 0);
    let result = run_plan(
        Options {
            source: repo.into(),
            target: repo.into(),
            dry_run: true,
            quiet: true,
            max_blob_size: Some(1000),
            dump_streams: true,
            write_report_json: true,
            ..Options::default()
        }
        .validated_rewrite_plan()
        .unwrap(),
    )
    .unwrap();
    assert!(result.warnings.contains(&RewriteWarning::DumpStreams));
    assert!(!result.warnings.contains(&RewriteWarning::BlobSizeFallback));
    let report =
        std::fs::read_to_string(repo.join(".git/filter-repo/preview/report.json")).unwrap();
    assert!(report.contains("dump_streams") && !report.contains("blob_size_fallback"));
}

#[test]
fn max_blob_size_mixed_blob_types() {
    let repo = init_repo();
    write_file(&repo, "text.txt", &"a".repeat(1500));
    std::fs::write(repo.join("binary.bin"), vec![0u8; 1500]).unwrap();
    write_file(&repo, "utf8.txt", &"浣犲ソ".repeat(500));
    std::fs::write(repo.join("zeroes.bin"), vec![0u8; 500]).unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "add mixed content types"]);
    run_tool_expect_success(&repo, |o| {
        o.max_blob_size = Some(1000);
    });
    let (_c2, tree, _e2) = run_git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(tree.contains("zeroes.bin"));
    assert!(!tree.contains("text.txt"));
    assert!(!tree.contains("binary.bin"));
    assert!(!tree.contains("utf8.txt"));
}

#[test]
fn max_blob_size_batch_optimization_verification() {
    let repo = init_repo();
    for i in 0..100 {
        let content = format!("file content {}", i);
        write_file(&repo, &format!("file{}.txt", i), &content);
    }
    write_file(&repo, "large1.bin", &"a".repeat(2000));
    write_file(&repo, "large2.bin", &"b".repeat(3000));
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "add many files for batch test"]);
    run_tool_expect_success(&repo, |o| {
        o.max_blob_size = Some(1500);
    });
    let (_c2, tree, _e2) = run_git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"]);
    for i in 0..100 {
        assert!(tree.contains(&format!("file{}.txt", i)));
    }
    assert!(!tree.contains("large1.bin"));
    assert!(!tree.contains("large2.bin"));
}

#[cfg(unix)]
#[test]
fn max_blob_size_uses_late_inventory_entries_without_a_second_query() {
    use std::io::Write;
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@example.invalid"],
    ] {
        assert_eq!(run_git(repo, args).0, 0);
    }
    write_file(repo, "large", &"x".repeat(200));
    write_file(repo, "keep", "short");
    assert_eq!(run_git(repo, &["add", "large", "keep"]).0, 0);
    assert_eq!(
        run_git(repo, &["commit", "--no-gpg-sign", "-qm", "seed"]).0,
        0
    );
    let catalog = repo.join(".git/catalog");
    let mut inventory = std::io::BufWriter::new(std::fs::File::create(&catalog).unwrap());
    let width = run_git(repo, &["rev-parse", "HEAD"]).1.trim().len();
    for i in 0..65_536 {
        writeln!(inventory, "{i:0width$x} blob 12").unwrap();
    }
    inventory.flush().unwrap();
    let bin = write_fake_git(
        repo,
        r#"#!/bin/sh
case " $* " in
  *" cat-file --batch-all-objects "*) cat "$FRRS_CATALOG" || exit 1 ;;
  *" cat-file --batch-check="*) exit 128 ;;
esac
exec "$FRRS_REAL_GIT" "$@"
"#,
    );
    let mut cmd = cli_command();
    cmd.current_dir(repo)
        .args(["--force", "--max-blob-size", "100"])
        .env("FRRS_CATALOG", catalog)
        .env("FRRS_REAL_GIT", find_git_on_path());
    prepend_path(&mut cmd, &bin);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        run_git(repo, &["ls-tree", "--name-only", "HEAD"]).1.trim(),
        "keep"
    );
}

#[cfg(unix)]
#[test]
fn max_blob_size_prefetch_drains_cat_file_stderr_before_fallback() {
    let repo = init_repo();
    write_file(&repo, "small.txt", "small content\n");
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "add small file"]);

    let fake_git_dir = write_batch_all_objects_stderr_flood_git(&repo);
    let mut command = cli_command();
    command
        .arg("--max-blob-size")
        .arg("1024")
        .arg("--dry-run")
        .arg("--write-report-json")
        .arg("--force")
        .current_dir(&repo)
        .env("FRRS_REAL_GIT", find_git_on_path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    prepend_path(&mut command, &fake_git_dir);

    let child = command.spawn().expect("spawn filter-repo-rs");
    let output = wait_with_timeout(child, Duration::from_secs(10));

    assert!(
        output.status.success(),
        "prefetch failure should fall back without hanging\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("falling back to on-demand sizing"));
    assert!(!stderr.contains("batch-all stderr flood"));
    let report =
        std::fs::read_to_string(repo.join(".git/filter-repo/preview/report.json")).unwrap();
    assert!(report.contains("blob_size_fallback"));
    assert!(!report.contains("batch-all stderr flood"));
}

#[test]
fn failed_size_lookup_aborts_before_publication_even_when_quiet() {
    for quiet in [true, false] {
        let seed = init_repo();
        write_file(&seed, "large.bin", &"x".repeat(4096));
        assert_eq!(run_git(&seed, &["add", "large.bin"]).0, 0);
        assert_eq!(run_git(&seed, &["commit", "-qm", "large"]).0, 0);
        let clone = tempfile::tempdir().unwrap();
        let repo = clone.path();
        let (code, _, err) = run_git(
            &seed,
            &["clone", "--no-local", "-q", ".", repo.to_str().unwrap()],
        );
        assert_eq!(code, 0, "{err}");
        let mut args = vec!["--max-blob-size", "100", "--write-report"];
        if quiet {
            args.push("--quiet");
        }
        let (out, _) = run_cli_with_git_fault(repo, &args, "cat-file --batch", 128, "");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("blob size"), "{stderr}");
        assert!(!stderr.contains("New history written"), "{stderr}");
        assert_eq!(run_git(repo, &["remote"]).1.trim(), "origin");
        for file in ["already_ran", "commit-map", "report.txt"] {
            assert!(!repo.join(".git/filter-repo").join(file).exists(), "{file}");
        }
    }
}

#[test]
fn incomplete_or_malformed_size_inventory_retries_with_exact_object_queries() {
    // A zero exit code alone cannot prove the inventory covered the exported IDs.
    for fault in ["missing", "malformed", "truncated", "conflicting"] {
        let repo = init_repo();
        write_file(&repo, "large.bin", &"x".repeat(4096));
        assert_eq!(run_git(&repo, &["add", "large.bin"]).0, 0);
        assert_eq!(run_git(&repo, &["commit", "-qm", "large"]).0, 0);
        let large = run_git(&repo, &["rev-parse", "HEAD:large.bin"]).1;
        let large = large.trim();
        let inventory = match fault {
            "missing" => String::new(),
            // Discard the earlier partial cache after a malformed record.
            "malformed" => format!("{large} blob 10\n{large} blob invalid\n"),
            "conflicting" => format!("{large} blob 4096\n{large} blob 10\n"),
            _ => format!("{large} blob 10"),
        };
        let (out, _) = run_cli_with_git_fault(
            &repo,
            &["--force", "--max-blob-size", "100"],
            "cat-file --batch-all-objects",
            0,
            &inventory,
        );
        assert!(out.status.success(), "{fault}: {out:?}");
        assert_eq!(
            run_git(&repo, &["ls-tree", "--name-only", "HEAD"]).1.trim(),
            "README.md",
            "{fault}"
        );
    }
}

#[test]
fn invalid_size_responses_cannot_be_reported_as_clean_previews() {
    let repo = init_repo();
    let oid = run_git(&repo, &["rev-parse", "HEAD:README.md"]).1;
    let oid = oid.trim();
    let other = run_git(&repo, &["rev-parse", "HEAD"]).1;
    // The injected process responds to both the inventory and the fallback
    // query. An unrelated valid row is not evidence about README.md.
    for response in [
        format!("{oid} missing\n"),
        format!("{oid} commit 5\n"),
        format!("{oid} blob invalid\n"),
        format!("{oid} blob 5"),
        format!("{oid} blob +5\n"),
        format!("{oid} blob 5 trailing\n"),
        format!("{oid} blob 18446744073709551616\n"),
        format!("{} blob 5\n", other.trim()),
    ] {
        let (out, _) = run_cli_with_git_fault(
            &repo,
            &["--preview-json", "--max-blob-size", "100", "--quiet"],
            "cat-file --batch",
            0,
            &response,
        );
        assert_eq!(out.status.code(), Some(1), "{response:?}: {out:?}");
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["status"], "error");
        assert_eq!(report["stage"], "preview");
        assert!(String::from_utf8_lossy(&out.stderr).contains("blob size"));
    }
}

#[cfg(unix)]
#[test]
fn size_lookup_process_must_exit_successfully_after_the_last_response() {
    let repo = init_repo();
    let bin = write_fake_git(
        &repo,
        r#"#!/bin/sh
case " $* " in
  *" cat-file --batch-all-objects "*) exit 128 ;;
  *" cat-file --batch-check="*)
    "$FRRS_REAL_GIT" "$@" || exit 1
    exit 128 ;;
esac
exec "$FRRS_REAL_GIT" "$@"
"#,
    );
    let mut command = cli_command();
    command
        .current_dir(&repo)
        .args([
            "--force",
            "--max-blob-size",
            "100",
            "--write-report",
            "--quiet",
        ])
        .env("FRRS_REAL_GIT", find_git_on_path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    prepend_path(&mut command, &bin);
    let out = wait_with_timeout(command.spawn().unwrap(), Duration::from_secs(10));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("blob size") && stderr.contains("128"),
        "{stderr}"
    );
    assert!(!repo.join(".git/filter-repo/already_ran").exists());
    assert!(!repo.join(".git/filter-repo/report.txt").exists());
}

#[test]
fn max_blob_size_fallback_behavior() {
    let repo = tempfile::TempDir::new().unwrap();
    let repo_path = repo.path();
    let (c, _o, e) = run_git(repo_path, &["init"]);
    assert_eq!(c, 0, "git init failed: {}", e);
    run_git(repo_path, &["config", "user.name", "A U Thor"]);
    run_git(repo_path, &["config", "user.email", "a.u.thor@example.com"]);
    write_file(repo_path, "test.txt", "hello");
    run_git(repo_path, &["add", "."]);
    run_git(repo_path, &["commit", "-m", "add test file"]);
    run_tool_expect_success(repo_path, |o| {
        o.max_blob_size = Some(1000);
    });
    let (_c2, tree, _e2) = run_git(
        repo_path,
        &[
            "-c",
            "core.quotepath=false",
            "ls-tree",
            "-r",
            "--name-only",
            "HEAD",
        ],
    );
    assert!(tree.contains("test.txt"));
}

#[test]
fn max_blob_size_no_git_objects() {
    let repo = tempfile::TempDir::new().unwrap();
    let repo_path = repo.path();
    let (c, _o, e) = run_git(repo_path, &["init"]);
    assert_eq!(c, 0, "git init failed: {}", e);
    run_git(repo_path, &["config", "user.name", "test"]);
    run_git(repo_path, &["config", "user.email", "test@example.com"]);
    run_git(
        repo_path,
        &["commit", "--allow-empty", "-q", "-m", "empty commit 1"],
    );
    run_git(
        repo_path,
        &["commit", "--allow-empty", "-q", "-m", "empty commit 2"],
    );
    run_tool_expect_success(repo_path, |o| {
        o.max_blob_size = Some(1000);
    });
    let (_c2, tree, _e2) = run_git(
        repo_path,
        &[
            "-c",
            "core.quotepath=false",
            "ls-tree",
            "-r",
            "--name-only",
            "HEAD",
        ],
    );
    assert!(tree.is_empty());
}

#[test]
fn max_blob_size_corrupted_git_output() {
    let repo = init_repo();
    write_file(&repo, "test.txt", "test content");
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "add test file"]);
    run_tool_expect_success(&repo, |o| {
        o.max_blob_size = Some(5);
    });
    let (_c2, tree, _e2) = run_git(
        &repo,
        &[
            "-c",
            "core.quotepath=false",
            "ls-tree",
            "-r",
            "--name-only",
            "HEAD",
        ],
    );
    assert!(!tree.contains("test.txt"));
}

#[test]
fn max_blob_size_extreme_threshold_values() {
    let repo = init_repo();
    write_file(&repo, "tiny.txt", "x");
    write_file(&repo, "small.txt", &"x".repeat(100));
    write_file(&repo, "medium.txt", &"x".repeat(10000));
    write_file(&repo, "large.txt", &"x".repeat(100000));
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "add various sized files"]);
    run_tool_expect_success(&repo, |o| {
        o.max_blob_size = Some(1);
    });
    let (_c2, tree1, _e2) = run_git(
        &repo,
        &[
            "-c",
            "core.quotepath=false",
            "ls-tree",
            "-r",
            "--name-only",
            "HEAD",
        ],
    );
    assert!(tree1.contains("tiny.txt"));
    assert!(!tree1.contains("small.txt"));
    assert!(!tree1.contains("medium.txt"));
    assert!(!tree1.contains("large.txt"));
    let repo2 = init_repo();
    write_file(&repo2, "tiny.txt", "x");
    write_file(&repo2, "small.txt", &"x".repeat(100));
    write_file(&repo2, "medium.txt", &"x".repeat(10000));
    write_file(&repo2, "large.txt", &"x".repeat(100000));
    run_git(&repo2, &["add", "."]);
    run_git(&repo2, &["commit", "-m", "add various sized files"]);
    run_tool_expect_success(&repo2, |o| {
        o.max_blob_size = Some(1000000);
    });
    let (_c2, tree2, _e2) = run_git(
        &repo2,
        &[
            "-c",
            "core.quotepath=false",
            "ls-tree",
            "-r",
            "--name-only",
            "HEAD",
        ],
    );
    assert!(tree2.contains("tiny.txt"));
    assert!(tree2.contains("small.txt"));
    assert!(tree2.contains("medium.txt"));
    assert!(tree2.contains("large.txt"));
}

#[test]
fn max_blob_size_precise_threshold_handling() {
    let repo = init_repo();
    std::fs::write(repo.join("exactly_100_bytes.txt"), b"a".repeat(100)).unwrap();
    std::fs::write(repo.join("exactly_101_bytes.txt"), b"b".repeat(101)).unwrap();
    std::fs::write(repo.join("just_under_100.txt"), b"c".repeat(99)).unwrap();
    std::fs::write(repo.join("just_over_100.txt"), b"d".repeat(101)).unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "add boundary test files"]);
    run_tool_expect_success(&repo, |o| {
        o.max_blob_size = Some(100);
    });
    let (_c2, tree, _e2) = run_git(
        &repo,
        &[
            "-c",
            "core.quotepath=false",
            "ls-tree",
            "-r",
            "--name-only",
            "HEAD",
        ],
    );
    assert!(tree.contains("exactly_100_bytes.txt"));
    assert!(tree.contains("just_under_100.txt"));
    assert!(!tree.contains("exactly_101_bytes.txt"));
    assert!(!tree.contains("just_over_100.txt"));
}
