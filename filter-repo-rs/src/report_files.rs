//! Stage requested reports in the private import, publishing only after checkout.
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::artifacts::{Artifacts, ReportFile};
use crate::fileutil::PendingFile;
use crate::reports::build_report;
use filter_repo_core::plan::{OutputPolicy, RewriteResult};
use filter_repo_core::ports::{EventSink, ReportSink, RewriteEvent};

pub(crate) struct FileReports<'a>(pub &'a Artifacts<'a>);

impl ReportSink for FileReports<'_> {
    fn stage_reports(&self, output: &OutputPolicy, result: &RewriteResult) -> io::Result<()> {
        ReportDirectory(self.0.import_dir()?).render(output, false, result)
    }

    fn write_reports(
        &self,
        output: &OutputPolicy,
        dry_run: bool,
        result: &RewriteResult,
        events: EventSink<'_>,
    ) -> io::Result<()> {
        let destination = ReportDirectory(self.0.destination());
        if dry_run {
            destination.render(output, true, result)?;
        } else {
            self.0.publish_reports(output, result)?;
        }
        destination.published(result, events);
        Ok(())
    }
}

struct ReportDirectory<'a>(&'a Path);

impl ReportDirectory<'_> {
    fn render(
        &self,
        output: &OutputPolicy,
        dry_run: bool,
        result: &RewriteResult,
    ) -> io::Result<()> {
        let mut files = ReportFile::selected(output, result).peekable();
        if files.peek().is_none() {
            return Ok(());
        }
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs().to_string())
            .unwrap_or_default();
        let report = build_report(result, timestamp);
        let mut pending = Vec::new();
        for file in files {
            pending.push(PendingFile::render(
                self.0.join(file.name()),
                |out| match file {
                    ReportFile::Text => report.write_text(out, dry_run),
                    ReportFile::Json => report.write_json(out),
                    ReportFile::WindowsPaths => report.write_windows(out),
                },
            )?);
        }
        for file in pending {
            file.publish()?;
        }
        Ok(())
    }

    fn published(&self, result: &RewriteResult, events: EventSink<'_>) {
        let paths = &result.summary.path_compat;
        if paths.sanitized != 0 || paths.skipped != 0 {
            events(RewriteEvent::PathCompatibility {
                policy: paths.policy.clone(),
                sanitized: paths.sanitized,
                skipped: paths.skipped,
                report: self
                    .0
                    .join(ReportFile::WindowsPaths.name())
                    .display()
                    .to_string(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filter_repo_core::object_id::ObjectFormat;
    use filter_repo_core::plan::RewriteWarning;
    use serde_json::{json, Value};
    use std::fs;

    fn output(text: bool, json: bool) -> OutputPolicy {
        OutputPolicy {
            quiet: true,
            write_report: text,
            write_report_json: json,
            dump_streams: false,
            preview_json: false,
            debug_mode: false,
        }
    }

    #[test]
    fn real_reports_stay_private_until_publication_and_notify_once() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("filter-repo");
        let store = Artifacts::prepare(&target, false, ObjectFormat::Sha1).unwrap();
        let reports = FileReports(&store);
        let policy = output(true, true);
        let mut result = RewriteResult::default();
        result.summary.path_compat.sanitized = 1;
        fs::write(target.join("report.json"), "previous").unwrap();
        reports.stage_reports(&policy, &result).unwrap();
        let staged = store.import_dir().unwrap();
        let bytes = fs::read(staged.join("report.json")).unwrap();
        assert_eq!(fs::read(target.join("report.json")).unwrap(), b"previous");
        assert!(!target.join("report.txt").exists());
        assert!(!target.join("windows-path-report.txt").exists());
        let events = std::cell::RefCell::new(Vec::new());
        reports
            .write_reports(&policy, false, &result, &|e| events.borrow_mut().push(e))
            .unwrap();
        assert_eq!(fs::read(target.join("report.json")).unwrap(), bytes);
        assert!(!staged.join("report.json").exists());
        assert!(target.join("report.txt").is_file());
        assert!(
            matches!(events.take().as_slice(), [RewriteEvent::PathCompatibility { report, .. }]
            if Path::new(report) == target.join("windows-path-report.txt"))
        );
    }

    #[test]
    fn text_and_json_share_counts_and_samples_without_exposing_raw_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("filter-repo");
        let mut result = RewriteResult::default();
        result.statistics.commits_processed = 10;
        result.statistics.blobs_processed = 20;
        result.statistics.refs_rewritten = 5;
        result.summary.stripped_by_size = 2;
        result.summary.stripped_by_sha = 1;
        result.summary.modified = 3;
        result.summary.size_samples.push(b"size.bin".to_vec());
        result.summary.modified_samples.push(b"new\xff".to_vec());
        let paths = &mut result.summary.path_compat;
        paths.policy = "sanitize".into();
        paths.sanitized = 1;
        paths.sanitized_samples.push("bad? -> bad_".into());

        ReportDirectory(&target)
            .render(&output(true, true), false, &result)
            .unwrap();
        let text = fs::read_to_string(target.join("report.txt")).unwrap();
        assert_eq!(
            text,
            "\
=== Summary ===
Blobs stripped by size: 2
Blobs stripped by SHA: 1
Blobs modified by replace-text: 3

=== Statistics ===
Total commits processed: 10
Total blobs processed: 20
Total refs rewritten: 5

=== Sample paths (size) ===
size.bin

=== Sample paths (modified) ===
new\u{fffd}

=== Windows path compatibility ===
Policy: sanitize
Sanitized: 1
Skipped: 0

=== Sample paths (path-compat sanitized) ===
bad? -> bad_
"
        );
        let bytes = fs::read(target.join("report.json")).unwrap();
        let report: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(report["schema_version"], 1);
        let timestamp = report["metadata"]["timestamp"].as_str().unwrap();
        assert!(timestamp.parse::<u64>().is_ok());
        assert_eq!(
            report,
            json!({
                "schema_version": 1,
                "summary": {"blobs_stripped_by_size": 2, "blobs_stripped_by_sha": 1, "blobs_modified": 3},
                "statistics": {"commits_processed": 10, "blobs_processed": 20, "refs_rewritten": 5},
                "samples": {"by_size": ["size.bin"], "modified": ["new\u{fffd}"]},
                "windows_path": {
                    "summary": {"policy": "sanitize", "sanitized": 1, "skipped": 0},
                    "samples": {"sanitized": ["bad? -> bad_"]},
                },
                "metadata": {"version": env!("CARGO_PKG_VERSION"), "timestamp": timestamp},
            })
        );
    }

    #[test]
    fn structured_warnings_are_written_as_stable_codes_without_payloads() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("filter-repo");
        let result = RewriteResult {
            warnings: vec![
                RewriteWarning::PartialSensitive,
                RewriteWarning::MissingOrigin,
                RewriteWarning::PathBlobTags,
                RewriteWarning::DroppedBlobTags(3),
            ],
            ..RewriteResult::default()
        };

        ReportDirectory(&target)
            .render(&output(false, true), false, &result)
            .unwrap();
        let report: Value =
            serde_json::from_slice(&fs::read(target.join("report.json")).unwrap()).unwrap();
        assert_eq!(
            report["warnings"],
            json!([
                {"code": "partial_sensitive"},
                {"code": "missing_origin"},
                {"code": "path_blob_tags"},
                {"code": "dropped_blob_tags", "count": 3},
            ])
        );
    }

    #[test]
    fn only_path_hits_produce_files_when_reports_are_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("filter-repo/preview");
        let store = Artifacts::prepare(&target, true, ObjectFormat::Sha1).unwrap();
        let reports = FileReports(&store);
        let mut result = RewriteResult::default();
        let policy = output(false, false);
        let events = std::cell::RefCell::new(Vec::new());
        let record = |event| events.borrow_mut().push(event);
        reports
            .write_reports(&policy, true, &result, &record)
            .unwrap();
        assert!(events.borrow().is_empty());
        assert!(!target.exists());
        let paths = &mut result.summary.path_compat;
        paths.policy = "skip".into();
        paths.skipped = 1;
        paths.skipped_samples.push("bad?".into());
        reports
            .write_reports(&policy, true, &result, &record)
            .unwrap();
        assert_eq!(
            events.take(),
            [RewriteEvent::PathCompatibility {
                policy: "skip".into(),
                sanitized: 0,
                skipped: 1,
                report: target.join("windows-path-report.txt").display().to_string(),
            }]
        );
        let text = fs::read_to_string(target.join("windows-path-report.txt")).unwrap();
        assert_eq!(text, "=== Windows Path Compatibility Report ===\nPolicy: skip\nSanitized: 0\nSkipped: 1\n\n=== Skipped paths ===\nbad?\n");
        assert!(!target.join("report.json").exists());
        assert!(!target.join("report.txt").exists());
    }

    #[test]
    fn preview_omits_inactive_sections_and_empty_path_samples() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("filter-repo/preview");
        let reports = ReportDirectory(&target);
        let mut result = RewriteResult::default();
        let read_json = || {
            serde_json::from_slice::<Value>(&fs::read(target.join("report.json")).unwrap()).unwrap()
        };
        reports.render(&output(true, true), true, &result).unwrap();
        assert!(fs::read_to_string(target.join("report.txt"))
            .unwrap()
            .starts_with("Preview (dry run). No history written.\n=== Summary ===\n"));
        let report = read_json();
        assert!(report.get("windows_path").is_none());
        assert_eq!(report["samples"], json!({}));
        result.summary.path_compat.skipped = 1;
        reports.render(&output(false, true), true, &result).unwrap();
        let windows = &read_json()["windows_path"];
        assert_eq!(windows["summary"]["skipped"], 1);
        assert!(windows.get("samples").is_none());
    }
}
