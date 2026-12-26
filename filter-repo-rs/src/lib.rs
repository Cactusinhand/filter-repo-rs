//! Rewrite Git history from Rust. Build a plan with [`Options::validated_rewrite_plan`]
//! and execute it once with [`run_plan`]. Use [`run`] to execute fresh options
//! when you do not need the result. Both library entry points are silent.

pub mod analysis;
mod analysis_output;
mod artifacts;
mod backup;
mod compat;
#[doc(hidden)]
pub mod detect;
mod detection_output;
pub mod error;
mod error_core;
mod fileutil;
mod git_cleanup;
pub mod git_config;
mod git_inspect;
mod git_objects;
mod git_reader;
mod git_refs;
mod git_session;
pub mod gitutil;
mod import;
mod import_marks;
#[cfg(test)]
mod inspection_tests;
mod inventory;
#[doc(hidden)]
pub mod message;
mod migrate;
pub mod opts;
mod path_guard;
mod pipes;
mod plan;
mod preflight_error;
mod preflight_output;
mod preview;
mod publication;
mod ref_guard;
mod report_files;
mod reports;
mod rewrite;
mod rewrite_output;
mod rules;
pub mod sanity;
mod signatures;
mod strip_ids;

// Preserve the original module paths for library callers and benchmarks.
// The engine imports the policy modules directly, without the CLI wrappers.
#[doc(hidden)]
pub mod commit {
    pub use crate::compat::{
        handle_commit_data, rename_commit_header_ref, rewrite_author_line, rewrite_email_line,
        rewrite_mailmap_line, should_keep_commit, start_commit, AuthorRewriter, MailmapRewriter,
    };
    pub use filter_repo_core::compat::{
        build_alias, parse_from_mark, parse_mark_number, CommitAction, ParentKind, ParentLine,
    };
}

#[doc(hidden)]
pub mod filechange {
    pub use crate::compat::handle_file_change_line;
    pub use filter_repo_core::compat::HandleFileChangeOutcome;
}

pub use self::error::{FilterRepoError, Result as FilterRepoResult};
#[doc(hidden)]
pub use compat::{
    benchmark_rewrite_commit_identity_line, benchmark_rewrite_commit_identity_line_cow,
    benchmark_rewrite_timestamp_line,
};
pub use filter_repo_core::pathutil;
pub use filter_repo_core::plan::{
    CommitMap, PathCompatStats, Preview, RefMap, RewriteStatistics, RewriteWarning,
    SignatureWarning, StreamSummary,
};
pub use filter_repo_core::rewrite_error::Stage;
pub use opts::{AnalyzeConfig, AnalyzeThresholds, Mode, Options, OversizePolicy};
pub use pathutil::dequote_c_style_bytes;
pub use plan::{RewriteResult, ValidatedRewritePlan};

/// Terminal access is granted by the binary, independently of --quiet,
/// --debug-mode, and other options that can also be set by library users.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Interaction {
    Silent,
    Terminal,
}

/// Execute a previously validated rewrite once, using its original rules.
///
/// This consumes the plan. It rechecks the repository, performs any requested
/// writes, and returns warnings and statistics without printing or prompting.
/// A real rewrite can replace history, reset the checkout and remove `origin`.
/// Use an independent clone and verify your backup first.
///
/// Set both `dry_run` and `preview_json` to inspect selector counts in memory.
/// No JSON is printed. Explicit report and dump options still write files.
///
/// ```no_run
/// use filter_repo_rs::{run_plan, FilterRepoResult, Options};
///
/// fn main() -> FilterRepoResult<()> {
///     let options = Options {
///         paths: vec![b"src/".to_vec()],
///         dry_run: true,
///         preview_json: true,
///         ..Options::default()
///     };
///     let plan = options.validated_rewrite_plan()?;
///     let result = run_plan(plan)?;
///     if let Some(counts) = result.preview {
///         println!("{} of {} changes selected", counts.selected, counts.total);
///     }
///     for warning in result.warnings {
///         eprintln!("{}", warning.code());
///     }
///     Ok(())
/// }
/// ```
///
/// ```compile_fail
/// let plan = filter_repo_rs::Options::default().validated_rewrite_plan().unwrap();
/// filter_repo_rs::run_plan(plan).unwrap();
/// filter_repo_rs::run_plan(plan).unwrap(); // Already consumed.
/// ```
pub fn run_plan(plan: ValidatedRewritePlan) -> FilterRepoResult<RewriteResult> {
    rewrite::run(&plan, Interaction::Silent, &|_| {})
}

/// Execute fresh options silently. Requested reports, backups and detection
/// drafts are still written. Use [`run_plan`] for a structured rewrite result.
pub fn run(opts: &Options) -> FilterRepoResult<()> {
    dispatch(opts, OversizePolicy::Delete, Interaction::Silent)
}

/// Binary entry point, including terminal output and interactive preflight.
#[doc(hidden)]
pub fn run_cli(opts: &Options) -> FilterRepoResult<()> {
    run_cli_with_policy(opts, OversizePolicy::Delete)
}

#[doc(hidden)]
pub fn run_cli_with_policy(opts: &Options, oversize: OversizePolicy) -> FilterRepoResult<()> {
    dispatch(opts, oversize, Interaction::Terminal)
}

fn dispatch(
    opts: &Options,
    oversize: OversizePolicy,
    interaction: Interaction,
) -> FilterRepoResult<()> {
    if opts.preview_json && (!opts.dry_run || opts.detect_secrets || opts.mode != Mode::Filter) {
        return Err(FilterRepoError::invalid_options(
            "selector preview requires dry-run filter mode",
        ));
    }
    match (opts.mode, opts.detect_secrets, oversize) {
        (_, true, OversizePolicy::Delete) => detect::run_with(opts, interaction),
        (Mode::Analyze, false, OversizePolicy::Delete) => {
            Ok(analysis::run_with(opts, interaction)?)
        }
        _ => {
            let plan = opts.validated_rewrite_plan_with_oversize_policy(oversize)?;
            match interaction {
                Interaction::Silent => run_plan(plan).map(drop),
                Interaction::Terminal => rewrite_output::run(&plan, &opts.source, &opts.target),
            }
        }
    }
}
