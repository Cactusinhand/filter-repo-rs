//! Compatibility entry points for existing library clients and benchmarks.
//! Production stream processing uses the policy-based functions directly.
use crate::commit_policy as commit;
use crate::file_changes::{self, HandleFileChangeOutcome};
use crate::identity::{
    rewrite_commit_identity_line, rewrite_timestamp_line, AuthorRewriter, MailmapRewriter,
};
use crate::message::{blob_regex, msg_regex, rewrite_message, MessageReplacer, ShortHashMapper};
use crate::pipes::GitSettings;
use crate::rewrite::{RewriteInputs, RuleFiles};
use crate::Options;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufReader, Write};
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
    opts.commit_policy().should_keep(
        commit_has_changes,
        commit_mark,
        commit::Parents {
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
    let mut input = crate::stream_io::StreamInput {
        reader: fe_out,
        original: orig_file,
    };
    if header_line.starts_with(b"data ") {
        let payload = rewrite_message(
            input.read_data(header_line)?,
            replacer.as_ref(),
            msg_regex,
            short_mapper,
        );
        crate::stream_io::write_data(commit_buf, &payload)?;
    }
    Ok(())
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
    file_changes::handle_file_change_with_policy(line, &opts.path_policy())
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

// Keep the original file constructors callable without coupling rule parsing
// and evaluation to the filesystem.
impl MessageReplacer {
    pub fn from_file(path: &Path) -> io::Result<Self> {
        Self::from_bytes(&fs::read(path)?)
    }
}

impl blob_regex::RegexReplacer {
    pub fn from_file(path: &Path) -> io::Result<Option<Self>> {
        Self::from_bytes(&fs::read(path)?)
    }
}

impl msg_regex::RegexReplacer {
    pub fn from_file(path: &Path) -> io::Result<Option<Self>> {
        Self::from_bytes(&fs::read(path)?)
    }
}

impl ShortHashMapper {
    pub fn from_debug_dir(dir: &Path) -> io::Result<Option<Self>> {
        match File::open(dir.join("commit-map")) {
            Ok(file) => Self::from_reader(BufReader::new(file)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl AuthorRewriter {
    pub fn from_file<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        Self::from_reader(BufReader::new(File::open(path)?))
    }
}

impl MailmapRewriter {
    pub fn from_file<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        Self::from_reader(BufReader::new(File::open(path)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prior_map_is_optional_but_other_read_errors_are_propagated() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ShortHashMapper::from_debug_dir(dir.path())
            .unwrap()
            .is_none());
        fs::create_dir(dir.path().join("commit-map")).unwrap();
        assert!(ShortHashMapper::from_debug_dir(dir.path()).is_err());
    }
}
