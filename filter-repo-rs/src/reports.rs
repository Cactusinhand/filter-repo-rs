//! Encode report data into caller-supplied writers, without choosing files.
use filter_repo_core::plan::{RewriteResult, RewriteWarning};
use serde::Serialize;
use std::io::{self, Write};

const REPORT_SCHEMA_VERSION: u8 = 1;

// Keep the existing wire format independent of the domain's byte-oriented
// path samples and any additional result fields.
#[derive(Serialize)]
struct Summary {
    blobs_stripped_by_size: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    oversize_updates_skipped: Option<std::num::NonZeroUsize>,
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
struct ReportWarning {
    code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<usize>,
}

impl From<&RewriteWarning> for ReportWarning {
    fn from(warning: &RewriteWarning) -> Self {
        Self {
            code: warning.code(),
            count: match warning {
                RewriteWarning::DroppedBlobTags(count) => Some(*count),
                _ => None,
            },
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
pub(crate) struct ReportData {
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

pub(crate) fn build_report(result: &RewriteResult, timestamp: String) -> ReportData {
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
            oversize_updates_skipped: std::num::NonZeroUsize::new(summary.oversize_updates_skipped),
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
            timestamp,
        },
    }
}

impl ReportData {
    pub(crate) fn write_json(&self, out: &mut dyn Write) -> io::Result<()> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| io::Error::other(format!("JSON serialization failed: {e}")))?;
        out.write_all(json.as_bytes())
    }

    pub(crate) fn write_windows(&self, out: &mut dyn Write) -> io::Result<()> {
        let windows = self
            .windows_path
            .as_ref()
            .ok_or_else(|| io::Error::other("no path compatibility changes"))?;
        writeln!(out, "=== Windows Path Compatibility Report ===")?;
        windows.write(out, "Sanitized paths", "Skipped paths")
    }

    pub(crate) fn write_text(&self, out: &mut dyn Write, dry_run: bool) -> io::Result<()> {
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
        if let Some(count) = self.summary.oversize_updates_skipped {
            writeln!(out, "Oversized file updates skipped: {count}")?;
        }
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
            // Keep each filename on one line, even when Git quoted a control byte.
            if path.chars().any(char::is_control) {
                let quoted =
                    filter_repo_core::pathutil::format_path_bytes_for_report(path.as_bytes());
                writeln!(out, "{quoted}")?;
            } else {
                writeln!(out, "{path}")?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn removed_blob_tags_are_reported_only_for_nonzero_counts() {
        let mut result = RewriteResult::default();
        result.summary.blob_tags_removed = 2;
        let report = build_report(&result, "123".to_string());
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
}
