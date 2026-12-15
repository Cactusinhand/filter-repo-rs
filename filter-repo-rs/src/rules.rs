//! Read external rewrite inputs at the adapter boundary. The same loaders
//! back the compatibility constructors and the production rewrite.
use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;

use filter_repo_core::identity;
use filter_repo_core::message::ShortHashMapper;
use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::{BlobPolicy, IdentityPolicy, MessagePolicy, RewritePlan};

use crate::strip_ids::StripShaLookup;

pub(crate) struct RuleFiles<'a> {
    pub message: Option<&'a Path>,
    pub text: Option<&'a Path>,
    pub author: Option<&'a Path>,
    pub committer: Option<&'a Path>,
    pub email: Option<&'a Path>,
    pub mailmap: Option<&'a Path>,
    pub strip_ids: Option<&'a Path>,
}

impl RuleFiles<'_> {
    /// Snapshot and compile each input once before any repository writes.
    pub(crate) fn load(
        self,
        plan: &mut RewritePlan,
        debug_dir: &Path,
        format: ObjectFormat,
    ) -> io::Result<(Option<ShortHashMapper>, StripShaLookup)> {
        if let Some(path) = self.message {
            plan.message_policy = load_rules(path, "--replace-message", MessagePolicy::from_bytes)?;
        }
        let previous_map = load_previous_map(debug_dir)?;
        if let Some(path) = self.text {
            plan.blob_policy = load_rules(path, "--replace-text", |bytes| {
                BlobPolicy::from_bytes(plan.blob_policy.max_size, bytes)
            })?;
        }
        let author_rules = |path: Option<&Path>, flag: &str| {
            path.map(|p| load_author(p).map_err(|e| rule_error(flag, e)))
                .transpose()
        };
        plan.identity_policy = IdentityPolicy {
            author: author_rules(self.author, "--author-rewrite")?,
            committer: author_rules(self.committer, "--committer-rewrite")?,
            email: author_rules(self.email, "--email-rewrite")?,
            mailmap: self
                .mailmap
                .map(|path| load_mailmap(path).map_err(|e| rule_error("--mailmap", e)))
                .transpose()?,
        };
        let strip_ids = match self.strip_ids {
            Some(path) => StripShaLookup::from_path(path, format).map_err(|e| {
                io::Error::other(format!("failed to load --strip-blobs-with-ids: {e}"))
            })?,
            None => StripShaLookup::empty(),
        };
        Ok((previous_map, strip_ids))
    }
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

pub(crate) fn load_author(path: &Path) -> io::Result<identity::AuthorRewriter> {
    identity::AuthorRewriter::from_reader(BufReader::new(File::open(path)?))
}

pub(crate) fn load_mailmap(path: &Path) -> io::Result<identity::MailmapRewriter> {
    identity::MailmapRewriter::from_reader(BufReader::new(File::open(path)?))
}

pub(crate) fn load_previous_map(dir: &Path) -> io::Result<Option<ShortHashMapper>> {
    match File::open(dir.join("commit-map")) {
        Ok(file) => ShortHashMapper::from_reader(BufReader::new(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
