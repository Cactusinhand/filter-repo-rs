//! Composition root for the real repository and external rewrite rules.
use std::io;
use std::path::Path;

use crate::artifacts::{self, Artifacts};
use crate::git_cleanup::GitCleanup;
use crate::git_refs::GitRefs;
use crate::gitutil::git_dir;
use crate::identity::{AuthorRewriter, IdentityPolicy, MailmapRewriter};
use crate::message::{MessagePolicy, ShortHashMapper};
use crate::pipes::GitHistory;
use crate::plan::RewritePlan;
use crate::ports::RewritePorts;
use crate::reports::Reports;
use crate::strip_ids::StripShaLookup;
use crate::{FilterRepoResult, Options};

pub(crate) fn run(opts: &Options, mut plan: RewritePlan) -> FilterRepoResult<()> {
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
    if let Some(path) = &opts.replace_message_file {
        plan.message_policy = load_rules(path, "--replace-message", MessagePolicy::from_bytes)?;
    }
    let previous_map = ShortHashMapper::from_debug_dir(&debug_dir)?;
    if let Some(path) = &opts.replace_text_file {
        plan.blob_policy = load_rules(path, "--replace-text", |bytes| {
            crate::blob::BlobPolicy::from_bytes(plan.blob_policy.max_size, bytes)
        })?;
    }
    let author_rules = |path: Option<&Path>, flag: &str| {
        path.map(|p| AuthorRewriter::from_file(p).map_err(|e| rule_error(flag, e)))
            .transpose()
    };
    plan.identity_policy = IdentityPolicy {
        author: author_rules(opts.author_rewrite_file.as_deref(), "--author-rewrite")?,
        committer: author_rules(
            opts.committer_rewrite_file.as_deref(),
            "--committer-rewrite",
        )?,
        email: author_rules(opts.email_rewrite_file.as_deref(), "--email-rewrite")?,
        mailmap: opts
            .mailmap_file
            .as_deref()
            .map(|path| MailmapRewriter::from_file(path).map_err(|e| rule_error("--mailmap", e)))
            .transpose()?,
    };
    let strip_ids = match &opts.strip_blobs_with_ids {
        Some(path) => StripShaLookup::from_path(path)
            .map_err(|e| io::Error::other(format!("failed to load --strip-blobs-with-ids: {e}")))?,
        None => StripShaLookup::empty(),
    };
    let history = GitHistory::prepare(opts, &target_git_dir, &plan)?;
    let ports = RewritePorts {
        history: &history,
        artifacts: &Artifacts(&debug_dir),
        refs: &GitRefs(&opts.target),
        reports: &Reports(&debug_dir),
        cleanup: &GitCleanup(&opts.target),
        strip_ids: &strip_ids,
    };
    let result = crate::application::execute(&plan, ports, previous_map)?;
    if plan.safety_policy.dry_run {
        crate::preview::present(&plan, result);
    }
    Ok(())
}

fn rule_error(flag: &str, e: io::Error) -> io::Error {
    io::Error::other(format!("failed to read {flag}: {e}"))
}

/// Compile both passes from one snapshot, before any stream can be opened.
fn load_rules<T>(
    path: &Path,
    flag: &str,
    compile: impl FnOnce(&[u8]) -> io::Result<T>,
) -> io::Result<T> {
    std::fs::read(path)
        .and_then(|bytes| compile(&bytes))
        .map_err(|e| rule_error(flag, e))
}
