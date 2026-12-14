pub mod analysis;
mod analysis_output;
mod analyze;
mod application;
mod artifacts;
mod backup;
mod blob;
#[path = "commit.rs"]
mod commit_policy;
mod compat;
#[doc(hidden)]
pub mod detect;
mod detection_output;
pub mod error;
mod error_core;
#[path = "filechange.rs"]
mod file_changes;
mod finalize;
mod git_cleanup;
pub mod git_config;
mod git_inspect;
mod git_objects;
mod git_reader;
mod git_refs;
mod git_session;
pub mod gitutil;
mod identity;
mod inspection;
#[cfg(test)]
mod inspection_tests;
mod limits;
#[doc(hidden)]
pub mod message;
mod migrate;
pub mod opts;
pub mod pathutil;
mod pipes;
mod plan;
mod ports;
mod preflight_error;
mod preflight_output;
mod preview;
mod refs;
mod reports;
mod rewrite;
mod rewrite_error;
mod rewrite_output;
#[cfg(test)]
mod rewrite_tests;
pub mod sanity;
mod scanner;
mod stream;
mod stream_io;
mod strip_ids;
mod tag;

// Preserve the original module paths for library callers and benchmarks.
// The engine imports the policy modules directly, without the CLI wrappers.
#[doc(hidden)]
pub mod commit {
    pub use crate::commit_policy::{
        build_alias, parse_from_mark, parse_mark_number, CommitAction, ParentKind, ParentLine,
    };
    pub use crate::compat::{
        handle_commit_data, rename_commit_header_ref, should_keep_commit, start_commit,
    };
    pub use crate::identity::{
        rewrite_author_line, rewrite_email_line, rewrite_mailmap_line, AuthorRewriter,
        MailmapRewriter,
    };
}

#[doc(hidden)]
pub mod filechange {
    pub use crate::compat::handle_file_change_line;
    pub use crate::file_changes::HandleFileChangeOutcome;
}

pub use self::error::{FilterRepoError, Result as FilterRepoResult};
#[doc(hidden)]
pub use compat::{
    benchmark_rewrite_commit_identity_line, benchmark_rewrite_commit_identity_line_cow,
    benchmark_rewrite_timestamp_line,
};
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
