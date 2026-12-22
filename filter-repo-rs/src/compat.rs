//! Compatibility entry points for existing library clients and benchmarks.
//! Production stream processing uses the policy-based functions directly.
use crate::message::{msg_regex, MessageReplacer, ShortHashMapper};
use crate::pipes::GitSettings;
use crate::rewrite::RewriteInputs;
use crate::rules::{self, RuleFiles};
use crate::Options;
use filter_repo_core::compat as engine;
use filter_repo_core::identity::{self, rewrite_commit_identity_line, rewrite_timestamp_line};
use filter_repo_core::message::rewrite_message;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::ChildStdout;

// Borrow external locations once at the compatibility boundary. Behavior
// and the selected refs come exclusively from the validated plan.
impl<'a> From<&'a Options> for RewriteInputs<'a> {
    fn from(opts: &'a Options) -> Self {
        Self {
            git: GitSettings {
                source: &opts.source,
                target: &opts.target,
                caps: &opts.git_caps,
                stream_override: opts.fe_stream_override.as_deref(),
            },
            backup_path: opts.backup_path.as_deref(),
            rules: RuleFiles {
                message: opts.replace_message_file.as_deref(),
                text: opts.replace_text_file.as_deref(),
                author: opts.author_rewrite_file.as_deref(),
                committer: opts.committer_rewrite_file.as_deref(),
                email: opts.email_rewrite_file.as_deref(),
                mailmap: opts.mailmap_file.as_deref(),
                strip_ids: opts.strip_blobs_with_ids.as_deref(),
            },
        }
    }
}

pub fn rename_commit_header_ref(
    line: &[u8],
    opts: &Options,
    ref_renames: &mut BTreeSet<(Vec<u8>, Vec<u8>)>,
) -> Vec<u8> {
    engine::rename_header(line, &opts.ref_policy(), ref_renames)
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
    opts.commit_policy().should_keep(
        commit_has_changes,
        commit_mark,
        engine::Parents {
            count: parent_count,
            first_mark: first_parent_mark,
        },
        was_merge && is_degenerate,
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
    engine::transform_data(header_line, fe_out, orig_file, commit_buf, |data| {
        rewrite_message(
            data,
            replacer.as_ref().map(MessageReplacer::parts),
            msg_regex.map_or(&[], |r| r.rules.as_slice()),
            short_mapper.map(|m| &m.0),
        )
    })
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
    parent_lines: &mut Vec<engine::ParentLine>,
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
) -> Result<engine::HandleFileChangeOutcome, String> {
    let policy = opts
        .normalized_path_policy()
        .map_err(|err| err.to_string())?;
    engine::handle_file_change_with_policy(line, &policy)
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
    benchmark_rewrite_commit_identity_line_cow(
        line,
        opts,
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
        author_rewriter.map(|r| &r.0),
        committer_rewriter.map(|r| &r.0),
        email_rewriter.map(|r| &r.0),
        mailmap_rewriter.map(|r| &r.0),
    )
}

#[derive(Clone)]
pub struct AuthorRewriter(identity::AuthorRewriter);

impl AuthorRewriter {
    pub fn from_file<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        rules::load_author(path.as_ref()).map(Self)
    }

    pub fn from_reader<R: BufRead>(reader: R) -> io::Result<Self> {
        identity::AuthorRewriter::from_reader(reader).map(Self)
    }

    pub fn rewrite(&self, text: &[u8]) -> Vec<u8> {
        self.0.rewrite(text)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Clone)]
pub struct MailmapRewriter(identity::MailmapRewriter);

impl MailmapRewriter {
    pub fn from_file<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        rules::load_mailmap(path.as_ref()).map(Self)
    }

    pub fn from_reader<R: BufRead>(reader: R) -> io::Result<Self> {
        identity::MailmapRewriter::from_reader(reader).map(Self)
    }

    pub fn rewrite_line(&self, line: &[u8]) -> Vec<u8> {
        self.0.rewrite_line(line)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

pub fn rewrite_author_line(line: &[u8], rewriter: Option<&AuthorRewriter>) -> Vec<u8> {
    identity::rewrite_author_line(line, rewriter.map(|r| &r.0))
}

pub fn rewrite_email_line(line: &[u8], rewriter: Option<&AuthorRewriter>) -> Vec<u8> {
    identity::rewrite_email_line(line, rewriter.map(|r| &r.0))
}

pub fn rewrite_mailmap_line(line: &[u8], rewriter: Option<&MailmapRewriter>) -> Vec<u8> {
    identity::rewrite_mailmap_line(line, rewriter.map(|r| &r.0))
}
