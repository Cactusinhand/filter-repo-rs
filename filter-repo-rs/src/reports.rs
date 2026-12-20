//! Text, JSON and path compatibility reports from the completed rewrite.
use std::io::{self, Write};
use std::path::Path;

use serde::Serialize;

use crate::artifacts::create_file;
use filter_repo_core::plan::{OutputPolicy, RewriteResult, RewriteWarning};
use filter_repo_core::ports::{EventSink, ReportSink, RewriteEvent};

pub(crate) struct Reports<'a>(pub &'a Path);

pub(crate) const REPORT_SCHEMA_VERSION: u8 = 1;
const WINDOWS: &str = "windows-path-report.txt";
const TEXT: &str = "report.txt";
const JSON: &str = "report.json";
pub(crate) const ALL: [&str; 3] = [WINDOWS, TEXT, JSON];

/// The same selection drives preflight and publication. Do not touch
/// destinations for optional reports that this run will never emit.
pub(crate) fn files(
    output: &OutputPolicy,
    result: &RewriteResult,
) -> impl Iterator<Item = &'static str> {
    let paths = &result.summary.path_compat;
    [
        (paths.sanitized != 0 || paths.skipped != 0).then_some(WINDOWS),
        output.write_report.then_some(TEXT),
        output.write_report_json.then_some(JSON),
    ]
    .into_iter()
    .flatten()
}

impl Reports<'_> {
    pub(crate) fn published(&self, result: &RewriteResult, events: EventSink<'_>) {
        let paths = &result.summary.path_compat;
        if paths.sanitized != 0 || paths.skipped != 0 {
            events(RewriteEvent::PathCompatibility {
                policy: paths.policy.clone(),
                sanitized: paths.sanitized,
                skipped: paths.skipped,
                report: self.0.join(WINDOWS).display().to_string(),
            });
        }
    }
}

impl ReportSink for Reports<'_> {
    fn write_reports(
        &self,
        output: &OutputPolicy,
        dry_run: bool,
        result: &RewriteResult,
        events: EventSink<'_>,
    ) -> io::Result<()> {
        if files(output, result).next().is_none() {
            return Ok(());
        }

        let report = build_report(result);
        // Path compatibility hits always get a dedicated report, including
        // quiet runs without either of the general report flags.
        if let Some(windows) = &report.windows_path {
            let path = self.0.join(WINDOWS);
            let mut file = create_file(&path)?;
            writeln!(file, "=== Windows Path Compatibility Report ===")?;
            windows.write(&mut file, "Sanitized paths", "Skipped paths")?;
        }
        if output.write_report {
            let mut file = create_file(self.0.join(TEXT))?;
            report.write_text(&mut file, dry_run)?;
        }
        if output.write_report_json {
            let mut file = create_file(self.0.join(JSON))?;
            let json = serde_json::to_string_pretty(&report)
                .map_err(|e| io::Error::other(format!("JSON serialization failed: {e}")))?;
            file.write_all(json.as_bytes())?;
        }
        self.published(result, events);
        Ok(())
    }
}

// Keep the existing wire format independent of the domain's byte-oriented
// path samples and any additional result fields.
#[derive(Serialize)]
struct Summary {
    blobs_stripped_by_size: usize,
    blobs_stripped_by_sha: usize,
    blobs_modified: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    blob_tags_removed: Option<std::num::NonZeroUsize>,
}

#[derive(Serialize)]
struct Statistics {
    commits_processed: usize,
    blobs_processed: usize,
    refs_rewritten: usize,
}

#[derive(Serialize)]
struct Samples {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    by_size: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    by_sha: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    modified: Vec<String>,
}

#[derive(Serialize)]
struct WindowsPathSummary {
    policy: String,
    sanitized: usize,
    skipped: usize,
}

#[derive(Serialize)]
struct WindowsPathSamples {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    sanitized: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    skipped: Vec<String>,
}

#[derive(Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
enum ReportWarning {
    PartialSensitive,
    MissingOrigin,
    PathBlobTags,
    DroppedBlobTags { count: usize },
}

impl From<&RewriteWarning> for ReportWarning {
    fn from(warning: &RewriteWarning) -> Self {
        match warning {
            RewriteWarning::PartialSensitive => Self::PartialSensitive,
            RewriteWarning::MissingOrigin => Self::MissingOrigin,
            RewriteWarning::PathBlobTags => Self::PathBlobTags,
            RewriteWarning::DroppedBlobTags(count) => Self::DroppedBlobTags { count: *count },
        }
    }
}

#[derive(Serialize)]
struct WindowsPathReport {
    summary: WindowsPathSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    samples: Option<WindowsPathSamples>,
}

#[derive(Serialize)]
struct Metadata {
    version: &'static str,
    timestamp: String,
}

#[derive(Serialize)]
struct ReportData {
    schema_version: u8,
    summary: Summary,
    statistics: Statistics,
    samples: Samples,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<ReportWarning>,
    #[serde(skip_serializing_if = "Option::is_none")]
    windows_path: Option<WindowsPathReport>,
    metadata: Metadata,
}

fn build_report(result: &RewriteResult) -> ReportData {
    let summary = &result.summary;
    let path_compat_stats = &summary.path_compat;
    let paths = |values: &[Vec<u8>]| {
        values
            .iter()
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect()
    };
    ReportData {
        schema_version: REPORT_SCHEMA_VERSION,
        summary: Summary {
            blobs_stripped_by_size: summary.stripped_by_size,
            blobs_stripped_by_sha: summary.stripped_by_sha,
            blobs_modified: summary.modified,
            blob_tags_removed: std::num::NonZeroUsize::new(summary.blob_tags_removed),
        },
        statistics: Statistics {
            commits_processed: result.statistics.commits_processed,
            blobs_processed: result.statistics.blobs_processed,
            refs_rewritten: result.statistics.refs_rewritten,
        },
        samples: Samples {
            by_size: paths(&summary.size_samples),
            by_sha: paths(&summary.sha_samples),
            modified: paths(&summary.modified_samples),
        },
        warnings: result.warnings.iter().map(ReportWarning::from).collect(),
        windows_path: if path_compat_stats.sanitized != 0 || path_compat_stats.skipped != 0 {
            Some(WindowsPathReport {
                summary: WindowsPathSummary {
                    policy: path_compat_stats.policy.clone(),
                    sanitized: path_compat_stats.sanitized,
                    skipped: path_compat_stats.skipped,
                },
                samples: if path_compat_stats.sanitized_samples.is_empty()
                    && path_compat_stats.skipped_samples.is_empty()
                {
                    None
                } else {
                    Some(WindowsPathSamples {
                        sanitized: path_compat_stats.sanitized_samples.clone(),
                        skipped: path_compat_stats.skipped_samples.clone(),
                    })
                },
            })
        } else {
            None
        },
        metadata: Metadata {
            version: env!("CARGO_PKG_VERSION"),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs().to_string())
                .unwrap_or_default(),
        },
    }
}

impl ReportData {
    fn write_text(&self, out: &mut dyn Write, dry_run: bool) -> io::Result<()> {
        if dry_run {
            writeln!(out, "Preview (dry run). No history written.")?;
        }
        writeln!(out, "=== Summary ===")?;
        writeln!(
            out,
            "Blobs stripped by size: {}",
            self.summary.blobs_stripped_by_size
        )?;
        writeln!(
            out,
            "Blobs stripped by SHA: {}",
            self.summary.blobs_stripped_by_sha
        )?;
        writeln!(
            out,
            "Blobs modified by replace-text: {}",
            self.summary.blobs_modified
        )?;
        if let Some(count) = self.summary.blob_tags_removed {
            writeln!(out, "Blob tags removed: {count}")?;
        }
        writeln!(out, "\n=== Statistics ===")?;
        writeln!(
            out,
            "Total commits processed: {}",
            self.statistics.commits_processed
        )?;
        writeln!(
            out,
            "Total blobs processed: {}",
            self.statistics.blobs_processed
        )?;
        writeln!(
            out,
            "Total refs rewritten: {}",
            self.statistics.refs_rewritten
        )?;
        write_samples(out, "Sample paths (size)", &self.samples.by_size)?;
        write_samples(out, "Sample paths (sha)", &self.samples.by_sha)?;
        write_samples(out, "Sample paths (modified)", &self.samples.modified)?;
        if let Some(windows) = &self.windows_path {
            writeln!(out, "\n=== Windows path compatibility ===")?;
            windows.write(
                out,
                "Sample paths (path-compat sanitized)",
                "Sample paths (path-compat skipped)",
            )?;
        }
        Ok(())
    }
}

impl WindowsPathReport {
    fn write(&self, out: &mut dyn Write, sanitized: &str, skipped: &str) -> io::Result<()> {
        writeln!(out, "Policy: {}", self.summary.policy)?;
        writeln!(out, "Sanitized: {}", self.summary.sanitized)?;
        writeln!(out, "Skipped: {}", self.summary.skipped)?;
        if let Some(samples) = &self.samples {
            write_samples(out, sanitized, &samples.sanitized)?;
            write_samples(out, skipped, &samples.skipped)?;
        }
        Ok(())
    }
}

fn write_samples(out: &mut dyn Write, title: &str, samples: &[String]) -> io::Result<()> {
    if !samples.is_empty() {
        writeln!(out, "\n=== {title} ===")?;
        for path in samples {
            writeln!(out, "{path}")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn removed_blob_tags_are_reported_only_for_nonzero_counts() {
        let mut result = RewriteResult::default();
        result.summary.blob_tags_removed = 2;
        let report = build_report(&result);
        assert_eq!(
            serde_json::to_value(&report).unwrap()["summary"]["blob_tags_removed"],
            2
        );
        let mut text = Vec::new();
        report.write_text(&mut text, false).unwrap();
        assert!(String::from_utf8(text)
            .unwrap()
            .contains("Blob tags removed: 2"));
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

        Reports(&target)
            .write_reports(&output(true, true), false, &result, &|_| {})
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

        Reports(&target)
            .write_reports(&output(false, true), false, &result, &|_| {})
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
        let reports = Reports(&target);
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
        let reports = Reports(&target);
        let mut result = RewriteResult::default();
        let read_json = || {
            serde_json::from_slice::<Value>(&fs::read(target.join("report.json")).unwrap()).unwrap()
        };
        reports
            .write_reports(&output(true, true), true, &result, &|_| {})
            .unwrap();
        assert!(fs::read_to_string(target.join("report.txt"))
            .unwrap()
            .starts_with("Preview (dry run). No history written.\n=== Summary ===\n"));
        let report = read_json();
        assert!(report.get("windows_path").is_none());
        assert_eq!(report["samples"], json!({}));
        result.summary.path_compat.skipped = 1;
        reports
            .write_reports(&output(false, true), true, &result, &|_| {})
            .unwrap();
        let windows = &read_json()["windows_path"];
        assert_eq!(windows["summary"]["skipped"], 1);
        assert!(windows.get("samples").is_none());
    }
}
