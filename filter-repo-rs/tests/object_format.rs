//! Check object widths against Git itself, including the raw-ID fast-export path.
#[allow(dead_code)]
mod common;

use common::{cli_command, run_cli_with_git_fault, run_git, write_file};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn git(repo: &Path, args: &[&str]) -> String {
    let (code, stdout, err) = run_git(repo, args);
    assert_eq!(code, 0, "{args:?}: {err}");
    stdout.trim_end().to_string()
}

fn fixture(format: &str) -> Option<TempDir> {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let (code, _, stderr) = run_git(repo, &["init", "-q", &format!("--object-format={format}")]);
    if code != 0 && (stderr.contains("unknown option") || stderr.contains("unknown hash algorithm"))
    {
        if format == "sha256" {
            eprintln!("installed Git cannot create SHA-256 repositories, skipping");
            return None;
        }
        git(repo, &["init", "-q"]);
    } else {
        assert_eq!(code, 0, "{stderr}");
    }
    git(repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(repo, &["config", "user.name", "Test"]);
    git(repo, &["config", "user.email", "user@example.org"]);
    write_file(repo, "keep", "tiny");
    write_file(repo, "large", "reviewmarker-xyz\n");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "both"]);
    let width = if format == "sha256" { 64 } else { 40 };
    assert_eq!(git(repo, &["rev-parse", "HEAD"]).len(), width);
    Some(dir)
}

fn cli(repo: &Path, args: &[&str]) -> String {
    let out = cli_command().current_dir(repo).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn report_counts_only_new_blob_records_across_a_range_in_both_object_formats() {
    for format in ["sha1", "sha256"] {
        let Some(dir) = fixture(format) else { continue };
        let repo = dir.path();
        write_file(repo, "change", "new");
        write_file(repo, "duplicate", "new");
        git(repo, &["add", "."]);
        git(repo, &["commit", "-qm", "only one new object"]);
        cli(
            repo,
            &["--dry-run", "--ref", "HEAD^..HEAD", "--write-report-json"],
        );
        let report: serde_json::Value = serde_json::from_slice(
            &fs::read(repo.join(".git/filter-repo/preview/report.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(report["statistics"]["blobs_processed"], 1, "{format}");
    }
}

#[test]
fn detector_matches_real_sha256_blobs_and_preserves_preview() {
    let Some(dir) = fixture("sha256") else { return };
    let repo = dir.path();
    let oid = git(repo, &["rev-parse", "HEAD:large"]);
    cli(
        repo,
        &[
            "--detect-secrets",
            "--detect-pattern",
            "(reviewmarker-xyz)",
            "--dry-run",
        ],
    );
    let draft = fs::read_to_string(repo.join("detected-secrets.txt")).unwrap();
    assert!(
        draft.contains("reviewmarker-xyz") && draft.contains(&oid[..12]),
        "{draft}"
    );
    assert_eq!(git(repo, &["rev-parse", "HEAD:large"]), oid);
    assert!(!repo.join(".git/filter-repo/already_ran").exists());
}

#[test]
fn sha256_filters_remove_only_the_requested_blob_with_and_without_data() {
    for method in ["size", "id", "materialized"] {
        let Some(dir) = fixture("sha256") else { return };
        let repo = dir.path();
        let old = git(repo, &["rev-parse", "HEAD"]);
        let oid = git(repo, &["rev-parse", "HEAD:large"]);
        write_file(repo, ".git/ids", &format!("{}\n", oid.to_uppercase()));
        write_file(repo, ".git/rules", "unused==>changed\n");
        let mut flags = vec!["--force"];
        if method == "size" {
            flags.extend(["--max-blob-size", "8"]);
        } else {
            flags.extend(["--strip-blobs-with-ids", ".git/ids"]);
            if method == "materialized" {
                flags.extend(["--replace-text", ".git/rules"]);
            } else {
                flags.push("--no-data");
            }
        }
        cli(repo, &flags);
        assert_eq!(
            git(repo, &["ls-tree", "--name-only", "HEAD"]),
            "keep",
            "{method}"
        );
        let new = git(repo, &["rev-parse", "HEAD"]);
        assert_ne!(old, new);
        assert_eq!(
            fs::read_to_string(repo.join(".git/filter-repo/commit-map")).unwrap(),
            format!("{old} {new}\n")
        );
        git(repo, &["fsck", "--no-dangling"]);
    }
}

#[test]
fn pruned_ids_match_the_repository_width() {
    for format in ["sha1", "sha256"] {
        let Some(dir) = fixture(format) else { continue };
        let repo = dir.path();
        git(repo, &["commit", "--allow-empty", "-qm", "empty"]);
        let empty = git(repo, &["rev-parse", "HEAD"]);
        cli(repo, &["--force", "--prune-empty", "always"]);
        let map = fs::read_to_string(repo.join(".git/filter-repo/commit-map")).unwrap();
        let expected = format!("{empty} {}", "0".repeat(empty.len()));
        assert!(map.lines().any(|l| l == expected), "{map}");
    }
}

#[test]
fn wrong_width_list_fails_before_backup_or_source_changes() {
    for (format, invalid_width) in [("sha1", 64), ("sha256", 40)] {
        let Some(dir) = fixture(format) else { continue };
        let repo = dir.path();
        let old = git(repo, &["rev-parse", "HEAD"]);
        let oid = git(repo, &["rev-parse", "HEAD:large"]);
        write_file(
            repo,
            ".git/ids",
            &format!("{oid}\n{}\n", "a".repeat(invalid_width)),
        );
        let out = cli_command()
            .current_dir(repo)
            .args([
                "--force",
                "--backup",
                "--backup-path",
                "old.bundle",
                "--strip-blobs-with-ids",
                ".git/ids",
            ])
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{err}");
        assert!(
            err.contains("--strip-blobs-with-ids") && err.contains("line 2"),
            "{err}"
        );
        assert_eq!(git(repo, &["rev-parse", "HEAD"]), old);
        assert!(!repo.join("old.bundle").exists());
        assert!(!repo.join(".git/filter-repo").exists());
    }
}

#[test]
fn library_plan_owns_the_id_index_and_validates_it_against_the_live_source() {
    use filter_repo_rs::{run_plan, Options, Stage};
    for format in ["sha1", "sha256"] {
        let Some(dir) = fixture(format) else { continue };
        let repo = dir.path();
        let old = git(repo, &["rev-parse", "HEAD"]);
        let oid = git(repo, &["rev-parse", "HEAD:large"]);
        let ids = repo.join(".git/ids");
        let options = Options {
            source: repo.into(),
            target: repo.into(),
            backup: true,
            backup_path: Some("before.bundle".into()),
            strip_blobs_with_ids: Some(ids.clone()),
            force: true,
            ..Options::default()
        };
        let other_width = if oid.len() == 40 { 64 } else { 40 };
        fs::write(&ids, "b".repeat(other_width)).unwrap();
        let wrong = options.validated_rewrite_plan().unwrap();

        // Cross the spill threshold on both object formats. Only the
        // original index can still recognize the selected blob.
        let mut list = format!("# selected\n{}\r\n", oid.to_ascii_uppercase());
        for n in 1..=10_001 {
            use std::fmt::Write;
            writeln!(list, "{n:0width$x}", width = oid.len()).unwrap();
        }
        fs::write(&ids, list).unwrap();
        let correct = options.validated_rewrite_plan().unwrap();
        fs::remove_file(&ids).unwrap();
        let err = run_plan(wrong).unwrap_err();
        assert!(err.to_string().contains("--strip-blobs-with-ids"));
        assert_eq!(err.application_stage(), Some(Stage::Prepare));
        assert!(!repo.join("before.bundle").exists());
        assert!(!repo.join(".git/filter-repo").exists());
        assert_eq!(git(repo, &["rev-parse", "HEAD"]), old);

        let result = run_plan(correct).unwrap();
        assert_eq!(git(repo, &["ls-tree", "--name-only", "HEAD"]), "keep");
        assert_eq!(result.summary.stripped_by_sha, 1);
        assert_eq!(result.commit_map.len(), 1);
        let (from, to) = result.commit_map.iter().next().unwrap();
        assert_eq!(from, old.as_bytes());
        assert_eq!(to.unwrap(), git(repo, &["rev-parse", "HEAD"]).as_bytes());
        assert!(result.backup_path.unwrap().is_file());
    }
}

#[test]
fn mixed_repository_formats_are_rejected_before_writing_either_repository() {
    let Some(source) = fixture("sha256") else {
        return;
    };
    let target = fixture("sha1").unwrap();
    let before = |repo| git(repo, &["show-ref", "--head"]);
    let old = before(source.path());
    let other = before(target.path());
    let out = cli_command()
        .current_dir(source.path())
        .args([
            "--force",
            "--backup",
            "--backup-path",
            "before.bundle",
            "--target",
        ])
        .arg(target.path())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("object format"), "{err}");
    assert_eq!(before(source.path()), old);
    assert_eq!(before(target.path()), other);
    assert!(!source.path().join("before.bundle").exists());
    for repo in [source.path(), target.path()] {
        assert!(!repo.join(".git/filter-repo").exists());
    }
}

#[test]
fn unavailable_or_unknown_repository_format_cannot_start_a_rewrite() {
    let dir = fixture("sha1").unwrap();
    for (status, answer) in [(128, ""), (0, ""), (0, "other\n")] {
        let (out, _) = run_cli_with_git_fault(
            dir.path(),
            &["--force", "--backup", "--path", "keep"],
            "rev-parse --show-object-format",
            status,
            answer,
        );
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{err}");
        assert!(err.contains("object format"), "{err}");
        assert!(!dir.path().join(".git/filter-repo").exists());
        assert_eq!(
            git(dir.path(), &["ls-tree", "--name-only", "HEAD"]),
            "keep\nlarge"
        );
    }
}

#[test]
fn a_shortened_batch_response_does_not_look_like_a_clean_scan() {
    let Some(dir) = fixture("sha256") else { return };
    let repo = dir.path();
    let inventory = git(repo, &["rev-list", "--objects", "--all"]);
    let wrong: String = inventory
        .lines()
        .map(|line| format!("{} blob 0\n", &line[..40]))
        .collect();
    let (out, _) = run_cli_with_git_fault(
        repo,
        &["--detect-secrets", "--dry-run"],
        "cat-file --batch-check",
        0,
        &wrong,
    );
    assert!(!out.status.success(), "{out:?}");
    assert!(!repo.join("detected-secrets.txt").exists());
}

#[test]
fn a_second_sha256_rewrite_updates_full_and_abbreviated_ids_in_messages_and_tags() {
    let Some(dir) = fixture("sha256") else { return };
    let repo = dir.path();
    let initial = git(repo, &["rev-parse", "HEAD"]);
    let cite = |id: &str| format!("references {id} and {}", &id[..41]);
    write_file(repo, "keep", "changed");
    git(repo, &["commit", "-qam", &cite(&initial)]);
    git(repo, &["tag", "-a", "-m", &cite(&initial), "v1"]);

    cli(repo, &["--force", "--path", "keep"]);
    let first = git(repo, &["rev-parse", "HEAD^"]);
    assert_ne!(first, initial);
    cli(repo, &["--force", "--path", "keep"]);
    assert_eq!(git(repo, &["log", "-1", "--format=%B"]), cite(&first));
    assert!(git(repo, &["cat-file", "-p", "refs/tags/v1"]).ends_with(&cite(&first)));
    git(repo, &["fsck", "--no-dangling"]);
}
