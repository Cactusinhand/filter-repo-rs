//! Engine and in-memory contracts for filter-repo-rs.
//!
//! Callers supply validated policies, readers, and the ports used to publish
//! results. Repository access, file locations and rendering live with callers.
//! The public items here are shared between workspace packages and evolve
//! together. The supported command and library façade remain in filter-repo-rs.
#![forbid(unsafe_code)]

pub mod analyze;
pub mod application;
mod blob;
mod commit_policy;
mod file_changes;
mod finalize;
pub mod identity;
pub mod inspection;
mod limits;
pub mod message;
pub mod object_id;
mod path_guard;
pub mod pathutil;
pub mod plan;
pub mod ports;
mod redaction;
mod refs;
pub mod rewrite_error;
#[cfg(test)]
mod rewrite_tests;
pub mod scanner;
mod stream;
mod stream_io;
mod tag;
mod tagged_blobs;

/// Low-level helpers for the original library and benchmark entry points.
#[doc(hidden)]
pub mod compat {
    pub use crate::commit_policy::{
        build_alias, parse_from_mark, parse_mark_number, rename_header, CommitAction, ParentKind,
        ParentLine, Parents,
    };
    pub use crate::file_changes::{handle_file_change_with_policy, HandleFileChangeOutcome};
    pub use crate::stream_io::transform_data;
}
