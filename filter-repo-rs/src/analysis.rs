//! Compatibility entry points for the repository health report.
use std::io;

use crate::analysis_output::{self, ReportFiles};
use crate::git_reader::GitReader;
use crate::{Interaction, Mode, Options};
use filter_repo_core::analyze::{self, AnalysisStage, AnalyzePlan};

pub use filter_repo_core::analyze::{
    AnalysisReport, CommitMessageStat, DirectoryStat, FileStat, ObjectStat, PathStat,
    RepositoryMetrics, Warning, WarningLevel,
};

/// Return the report silently without publishing files in the repository.
/// The Git reader uses private temporary storage for object requests.
pub fn generate_report(opts: &Options) -> io::Result<AnalysisReport> {
    analyze_with(opts, false, |_| {})
}

fn analyze_with(
    opts: &Options,
    verbose: bool,
    progress: impl FnMut(AnalysisStage),
) -> io::Result<AnalysisReport> {
    crate::gitutil::require_repository_environment()?;
    let plan = AnalyzePlan {
        top: opts.analyze.top,
        thresholds: &opts.analyze.thresholds,
    };
    analyze::run(&GitReader::analysis(&opts.source, verbose), plan, progress)
}

/// Analyze silently, writing only the requested report files.
pub fn run(opts: &Options) -> io::Result<()> {
    run_with(opts, Interaction::Silent)
}

pub(crate) fn run_with(opts: &Options, interaction: Interaction) -> io::Result<()> {
    debug_assert_eq!(opts.mode, Mode::Analyze);
    let report = match interaction {
        Interaction::Terminal => analyze_with(opts, true, analysis_output::progress)?,
        Interaction::Silent => generate_report(opts)?,
    };
    let directory = if opts.write_report || opts.write_report_json {
        let git_dir = crate::gitutil::git_dir(&opts.target)?;
        Some(crate::artifacts::directory(&git_dir, opts.dry_run))
    } else {
        None
    };
    let files = directory.as_deref().map(|directory| ReportFiles {
        directory,
        text: opts.write_report,
        json: opts.write_report_json,
    });
    analysis_output::present(&report, &opts.analyze, files, interaction)
}
