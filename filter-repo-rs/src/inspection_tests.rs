//! Exercise the non-presenting entry points with the real Git adapter.
use std::fs;
use std::process::Command;

use crate::{analysis, detect, Mode, Options};

#[test]
fn collecting_reports_does_not_publish_files_or_overwrite_a_draft() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    git(&["init", "-q"]);
    fs::write(repo.join("fixture.txt"), "fixture:review-001\n").unwrap();
    git(&["add", "fixture.txt"]);
    git(&[
        "-c",
        "user.name=Tester",
        "-c",
        "user.email=test@example.org",
        "commit",
        "--no-gpg-sign",
        "-qm",
        "fixture",
    ]);
    let draft = repo.join("detected-secrets.txt");
    fs::write(&draft, "prior review\n").unwrap();

    let opts = Options {
        source: repo.into(),
        target: repo.into(),
        mode: Mode::Analyze,
        write_report: true,
        write_report_json: true,
        ..Default::default()
    };
    let analysis = analysis::generate_report(&opts).unwrap();
    assert_eq!(analysis.metrics.checkout_files, 1);
    assert!(!repo.join(".git/filter-repo").exists());

    let scan = detect::generate_report(&Options {
        mode: Mode::Filter,
        detect_secrets: true,
        detect_patterns: vec![r"fixture:(review-\d+)".into()],
        ..opts
    })
    .unwrap();
    assert_eq!(scan.detections.len(), 1);
    assert_eq!(scan.detections[0].path.as_deref(), Some("fixture.txt"));
    assert_eq!(fs::read_to_string(draft).unwrap(), "prior review\n");
}
