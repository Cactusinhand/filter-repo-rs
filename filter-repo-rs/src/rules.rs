//! Read external rewrite inputs at the adapter boundary. The same loaders
//! back the compatibility constructors and the production rewrite.
use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;

use filter_repo_core::identity;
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
    pub(crate) fn load_policies(
        &self,
        plan: &mut RewritePlan,
    ) -> io::Result<Option<StripShaLookup>> {
        let sensitive = plan.scope.sensitive;
        if let Some(path) = self.message {
            plan.message_policy = load_rules(
                path,
                "--replace-message",
                sensitive,
                MessagePolicy::from_bytes,
            )?;
        }
        if let Some(path) = self.text {
            plan.blob_policy = load_rules(path, "--replace-text", sensitive, |bytes| {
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
        self.strip_ids
            .map(StripShaLookup::from_path)
            .transpose()
            .map_err(|e| io::Error::other(format!("failed to load --strip-blobs-with-ids: {e}")))
    }
}

fn rule_error(flag: &str, e: io::Error) -> io::Error {
    io::Error::other(format!("failed to read {flag}: {e}"))
}

/// Compile both passes from one snapshot, before any stream can be opened.
fn load_rules<T>(
    path: &Path,
    flag: &str,
    sensitive: bool,
    compile: impl FnOnce(&[u8]) -> io::Result<T>,
) -> io::Result<T> {
    std::fs::read(path)
        .and_then(|bytes| {
            // Keep the compatibility API's byte-literal BOM outside sensitive
            // mode. An editor's encoding signature must not mask the first
            // rule in a sensitive cleanup.
            if sensitive
                && (bytes.starts_with(b"\xff\xfe")
                    || bytes.starts_with(b"\xfe\xff")
                    || bytes.starts_with(b"\0\0\xfe\xff"))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "save the replacement rules as UTF-8, not UTF-16 or UTF-32",
                ));
            }
            if sensitive {
                compile(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
            } else {
                compile(&bytes)
            }
        })
        .map_err(|e| rule_error(flag, e))
}

pub(crate) fn load_author(path: &Path) -> io::Result<identity::AuthorRewriter> {
    identity::AuthorRewriter::from_reader(BufReader::new(File::open(path)?))
}

pub(crate) fn load_mailmap(path: &Path) -> io::Result<identity::MailmapRewriter> {
    identity::MailmapRewriter::from_reader(BufReader::new(File::open(path)?))
}
