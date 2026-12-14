//! Composition root for the real repository and external rewrite rules.
use std::io;
use std::path::Path;

use crate::application::RewritePorts;
use crate::artifacts::{self, Artifacts};
use crate::commit::{AuthorRewriter, MailmapRewriter};
use crate::finalize::RepositoryFinalizer;
use crate::gitutil::git_dir;
use crate::message::{
    blob_regex::RegexReplacer as BlobRegexReplacer, msg_regex::RegexReplacer as MsgRegexReplacer,
    MessageReplacer, ShortHashMapper,
};
use crate::pipes::GitHistory;
use crate::plan::{RewritePlan, RewriteResult};
use crate::stream::Rewriters;
use crate::strip_ids::StripShaLookup;
use crate::Options;

pub(crate) fn run(opts: &Options, plan: &RewritePlan) -> io::Result<RewriteResult> {
    let target_git_dir = git_dir(&opts.target).map_err(|e| {
        io::Error::other(format!("Target {:?} is not a git repo: {e}", opts.target))
    })?;
    git_dir(&opts.source).map_err(|e| {
        io::Error::other(format!("Source {:?} is not a git repo: {e}", opts.source))
    })?;
    let debug_dir = artifacts::directory(&target_git_dir, plan.safety_policy.dry_run);
    if !plan.safety_policy.dry_run {
        std::fs::create_dir_all(&debug_dir)?;
    }

    // Validate all rule files before opening dumps or starting either subprocess.
    let rewriters = load_rewriters(opts, &debug_dir)?;
    let strip_ids = match &opts.strip_blobs_with_ids {
        Some(path) => StripShaLookup::from_path(path)
            .map_err(|e| io::Error::other(format!("failed to load --strip-blobs-with-ids: {e}")))?,
        None => StripShaLookup::empty(),
    };
    let history = GitHistory::prepare(opts, &target_git_dir, plan)?;
    let ports = RewritePorts {
        history: &history,
        artifacts: &Artifacts(&debug_dir),
        finalizer: &RepositoryFinalizer {
            target: &opts.target,
            debug_dir: &debug_dir,
        },
        strip_ids: &strip_ids,
        rewriters,
    };
    crate::application::execute(plan, ports)
}

fn load_rewriters(files: &Options, debug_dir: &Path) -> io::Result<Rewriters> {
    let replacer = match &files.replace_message_file {
        Some(p) => Some(
            MessageReplacer::from_file(p)
                .map_err(|e| io::Error::other(format!("failed to read --replace-message: {e}")))?,
        ),
        None => None,
    };
    let msg_regex_replacer: Option<MsgRegexReplacer> = match &files.replace_message_file {
        Some(p) => MsgRegexReplacer::from_file(p)
            .map_err(|e| io::Error::other(format!("failed to read --replace-message: {e}")))?,
        None => None,
    };
    let short_hash_mapper = ShortHashMapper::from_debug_dir(debug_dir)?;
    let content_replacer = match &files.replace_text_file {
        Some(p) => Some(
            MessageReplacer::from_file(p)
                .map_err(|e| io::Error::other(format!("failed to read --replace-text: {e}")))?,
        ),
        None => None,
    };
    let content_regex_replacer: Option<BlobRegexReplacer> = match &files.replace_text_file {
        Some(p) => BlobRegexReplacer::from_file(p)
            .map_err(|e| io::Error::other(format!("failed to read --replace-text: {e}")))?,
        None => None,
    };

    let author_rewriter = match &files.author_rewrite_file {
        Some(p) => Some(
            AuthorRewriter::from_file(p)
                .map_err(|e| io::Error::other(format!("failed to read --author-rewrite: {e}")))?,
        ),
        None => None,
    };
    let committer_rewriter =
        match &files.committer_rewrite_file {
            Some(p) => Some(AuthorRewriter::from_file(p).map_err(|e| {
                io::Error::other(format!("failed to read --committer-rewrite: {e}"))
            })?),
            None => None,
        };
    let email_rewriter = match &files.email_rewrite_file {
        Some(p) => Some(
            AuthorRewriter::from_file(p)
                .map_err(|e| io::Error::other(format!("failed to read --email-rewrite: {e}")))?,
        ),
        None => None,
    };
    let mailmap_rewriter = match &files.mailmap_file {
        Some(p) => Some(
            MailmapRewriter::from_file(p)
                .map_err(|e| io::Error::other(format!("failed to read --mailmap: {e}")))?,
        ),
        None => None,
    };

    Ok(Rewriters {
        replacer,
        msg_regex_replacer,
        short_hash_mapper,
        content_replacer,
        content_regex_replacer,
        author_rewriter,
        committer_rewriter,
        email_rewriter,
        mailmap_rewriter,
    })
}
