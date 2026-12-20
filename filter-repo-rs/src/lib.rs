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
mod git_cleanup;
pub mod git_config;
mod git_inspect;
mod git_objects;
mod git_reader;
mod git_refs;
mod git_session;
pub mod gitutil;
mod import;
#[cfg(test)]
mod inspection_tests;
mod inventory;
#[doc(hidden)]
pub mod message;
mod migrate;
pub mod opts;
mod path_guard;
mod pipes;
mod preflight_error;
mod preflight_output;
mod preview;
mod ref_guard;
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
pub use filter_repo_core::plan::ValidatedRewritePlan;
pub use filter_repo_core::rewrite_error::Stage;
pub use opts::{AnalyzeConfig, AnalyzeThresholds, Mode, Options};
pub use pathutil::dequote_c_style_bytes;

pub fn run(opts: &Options) -> FilterRepoResult<()> {
    if opts.preview_json && (!opts.dry_run || opts.detect_secrets || opts.mode != Mode::Filter) {
        return Err(FilterRepoError::invalid_options(
            "selector preview requires dry-run filter mode",
        ));
    }
    if opts.detect_secrets {
        return detect::run(opts);
    }

    match opts.mode {
        Mode::Filter => rewrite::run(opts.to_rewrite_plan()?, opts.into()),
        Mode::Analyze => Ok(analysis::run(opts)?),
    }
}
