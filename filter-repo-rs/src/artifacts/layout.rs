//! Shared selection for writability checks, staging, publication and archival.
use filter_repo_core::plan::{OutputPolicy, RewriteResult};

#[derive(Clone, Copy)]
pub(crate) enum ReportFile {
    WindowsPaths,
    Text,
    Json,
}

impl ReportFile {
    pub(super) const ALL: [Self; 3] = [Self::WindowsPaths, Self::Text, Self::Json];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::WindowsPaths => "windows-path-report.txt",
            Self::Text => "report.txt",
            Self::Json => "report.json",
        }
    }

    pub(super) fn requested(self, output: &OutputPolicy, result: &RewriteResult) -> bool {
        match self {
            Self::WindowsPaths => {
                let paths = &result.summary.path_compat;
                paths.sanitized != 0 || paths.skipped != 0
            }
            Self::Text => output.write_report,
            Self::Json => output.write_report_json,
        }
    }

    pub(crate) fn selected<'a>(
        output: &'a OutputPolicy,
        result: &'a RewriteResult,
    ) -> impl Iterator<Item = Self> + 'a {
        Self::ALL
            .into_iter()
            .filter(move |f| f.requested(output, result))
    }
}
