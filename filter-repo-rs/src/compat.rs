//! Compatibility entry points for existing library clients and benchmarks.
//! Production stream processing uses the policy-based functions directly.
use crate::commit::{self, AuthorRewriter, MailmapRewriter};
use crate::filechange::{self, HandleFileChangeOutcome};
use crate::message::{msg_regex, MessageReplacer, ShortHashMapper};
use crate::stream::{rewrite_commit_identity_line, rewrite_timestamp_line};
use crate::Options;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io::{self, BufReader, Write};
use std::process::ChildStdout;

pub fn rename_commit_header_ref(
    line: &[u8],
    opts: &Options,
    ref_renames: &mut BTreeSet<(Vec<u8>, Vec<u8>)>,
) -> Vec<u8> {
    commit::rename_header(line, &opts.ref_policy(), ref_renames)
}

pub fn should_keep_commit(
    commit_has_changes: bool,
    first_parent_mark: Option<u32>,
    commit_mark: Option<u32>,
    parent_count: usize,
    was_merge: bool,
    is_degenerate: bool,
    opts: &Options,
) -> bool {
    commit::should_keep(
        commit_has_changes,
        first_parent_mark,
        commit_mark,
        parent_count,
        was_merge,
        is_degenerate,
        opts.commit_policy(),
    )
}

pub fn handle_commit_data(
    header_line: &[u8],
    fe_out: &mut BufReader<ChildStdout>,
    orig_file: Option<&mut dyn Write>,
    commit_buf: &mut Vec<u8>,
    replacer: &Option<MessageReplacer>,
    msg_regex: Option<&msg_regex::RegexReplacer>,
    short_mapper: Option<&ShortHashMapper>,
) -> io::Result<()> {
    let mut input = crate::stream_io::StreamInput {
        reader: fe_out,
        original: orig_file,
    };
    commit::read_commit_data(
        header_line,
        &mut input,
        commit_buf,
        replacer,
        msg_regex,
        short_mapper,
    )
}

#[allow(dead_code, clippy::too_many_arguments)]
pub fn start_commit(
    line: &[u8],
    opts: &Options,
    ref_renames: &mut BTreeSet<(Vec<u8>, Vec<u8>)>,
    commit_buf: &mut Vec<u8>,
    commit_has_changes: &mut bool,
    commit_mark: &mut Option<u32>,
    first_parent_mark: &mut Option<u32>,
    parent_lines: &mut Vec<commit::ParentLine>,
) -> bool {
    if !line.starts_with(b"commit ") {
        return false;
    }
    *commit_has_changes = false;
    *commit_mark = None;
    *first_parent_mark = None;
    parent_lines.clear();
    commit_buf.clear();
    let hdr = rename_commit_header_ref(line, opts, ref_renames);
    commit_buf.extend_from_slice(&hdr);
    true
}

/// Compatibility wrapper for callers that still provide the legacy options DTO.
#[doc(hidden)]
pub fn handle_file_change_line(
    line: &[u8],
    opts: &Options,
) -> Result<HandleFileChangeOutcome, String> {
    filechange::handle_file_change_with_policy(line, &opts.path_policy())
}

#[doc(hidden)]
pub fn benchmark_rewrite_timestamp_line<'a>(line: &'a [u8], opts: &Options) -> Cow<'a, [u8]> {
    rewrite_timestamp_line(line, opts.date_policy())
}

#[doc(hidden)]
pub fn benchmark_rewrite_commit_identity_line(
    line: &[u8],
    opts: &Options,
    author_rewriter: Option<&AuthorRewriter>,
    committer_rewriter: Option<&AuthorRewriter>,
    email_rewriter: Option<&AuthorRewriter>,
    mailmap_rewriter: Option<&MailmapRewriter>,
) -> Vec<u8> {
    rewrite_commit_identity_line(
        line,
        opts.date_policy(),
        author_rewriter,
        committer_rewriter,
        email_rewriter,
        mailmap_rewriter,
    )
    .into_owned()
}

#[doc(hidden)]
pub fn benchmark_rewrite_commit_identity_line_cow<'a>(
    line: &'a [u8],
    opts: &Options,
    author_rewriter: Option<&AuthorRewriter>,
    committer_rewriter: Option<&AuthorRewriter>,
    email_rewriter: Option<&AuthorRewriter>,
    mailmap_rewriter: Option<&MailmapRewriter>,
) -> Cow<'a, [u8]> {
    rewrite_commit_identity_line(
        line,
        opts.date_policy(),
        author_rewriter,
        committer_rewriter,
        email_rewriter,
        mailmap_rewriter,
    )
}
