//! Read external rewrite inputs at the adapter boundary. The same loaders
//! back the compatibility constructors and the production rewrite.
use std::fs::File;
use std::io::{self, BufReader, Seek};
use std::path::Path;

use filter_repo_core::identity;
use filter_repo_core::message::ShortHashMapper;
use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::{BlobPolicy, IdentityPolicy, MessagePolicy, RewritePlan};
use filter_repo_core::ports::PreviousMap;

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
        policies_prepared: bool,
    ) -> io::Result<(PreviousMap, StripShaLookup)> {
        if !policies_prepared {
            self.load_policies(plan)?;
        }
        let previous_map = snapshot_previous_map(debug_dir)?;
        let strip_ids = match self.strip_ids {
            Some(path) => StripShaLookup::from_path(path, format).map_err(|e| {
                io::Error::other(format!("failed to load --strip-blobs-with-ids: {e}"))
            })?,
            None => StripShaLookup::empty(),
        };
        Ok((previous_map, strip_ids))
    }

    pub(crate) fn load_policies(&self, plan: &mut RewritePlan) -> io::Result<()> {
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
        Ok(())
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

fn previous_map_file(dir: &Path) -> io::Result<Option<File>> {
    match File::open(dir.join("commit-map")) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(crate) fn load_previous_map(dir: &Path) -> io::Result<Option<ShortHashMapper>> {
    match previous_map_file(dir)? {
        Some(file) => ShortHashMapper::from_reader(BufReader::new(file)),
        None => Ok(None),
    }
}

// Validate the complete input before any side effects. A private snapshot
// isolates subsequent lookups from changes to the published map while
// avoiding an in-memory index for histories without message references.
fn snapshot_previous_map(dir: &Path) -> io::Result<PreviousMap> {
    let Some(mut file) = previous_map_file(dir)? else {
        return Ok(PreviousMap::Prepared(None));
    };
    if file.metadata()?.len() < 1024 * 1024 {
        return ShortHashMapper::from_reader(BufReader::new(file)).map(PreviousMap::Prepared);
    }
    let mut snapshot = tempfile::tempfile()?;
    io::copy(&mut file, &mut snapshot)?;
    snapshot.rewind()?;
    Ok(PreviousMap::Deferred(Box::new(BufReader::new(snapshot))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn large_previous_map_uses_a_private_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("commit-map");
        let mut file = io::BufWriter::new(File::create(&path).unwrap());
        for i in 1..=13_000 {
            writeln!(file, "{i:040x} {:040x}", i + 1).unwrap();
        }
        file.flush().unwrap();
        drop(file);
        let PreviousMap::Deferred(reader) = snapshot_previous_map(temp.path()).unwrap() else {
            panic!("expected a large map to be deferred");
        };
        std::fs::write(path, b"").unwrap();
        let mapper = ShortHashMapper::from_reader(reader).unwrap().unwrap();
        for n in [1, 6_500, 13_000] {
            assert_eq!(
                mapper.rewrite(format!("{n:040x}").into_bytes()),
                format!("{:040x}", n + 1).as_bytes()
            );
        }
    }
}
