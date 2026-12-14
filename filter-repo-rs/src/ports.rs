//! Dependencies of a single rewrite. No process handles cross this boundary.
use std::io::{self, BufRead, Write};

use crate::plan::{RefChanges, RewritePlan, RewriteResult};
pub(crate) trait ImportChannel: Write {
    /// Query the same live importer that received the commit, not the source repo.
    fn resolve_mark(&mut self, mark: u32) -> io::Result<Option<Vec<u8>>>;
}

pub(crate) struct RewriteStreams<'a> {
    pub export: &'a mut dyn BufRead,
    pub import: Option<&'a mut dyn ImportChannel>,
}

pub(crate) trait RewriteSession {
    fn split(&mut self) -> RewriteStreams<'_>;
    /// Success requires both ends to finish. Dropping an unfinished session aborts it.
    fn finish(self: Box<Self>, import_broken: bool) -> io::Result<()>;
}

pub(crate) trait HistorySource {
    fn open(&self, plan: &RewritePlan) -> io::Result<Box<dyn RewriteSession>>;
    fn blob_sizes(&self, plan: &RewritePlan) -> Box<dyn BlobSizes>;
}

pub(crate) trait BlobSizes {
    fn is_oversize(&mut self, sha: &[u8]) -> bool;
}

pub(crate) trait StripIds {
    fn contains_hex(&self, sha_hex: &[u8]) -> io::Result<bool>;
}

pub(crate) struct StreamDumps {
    pub original: Box<dyn Write>,
    pub filtered: Box<dyn Write>,
}

pub(crate) trait ArtifactStore {
    fn open_dumps(&self) -> io::Result<StreamDumps>;
}

pub(crate) trait Finalizer {
    fn finalize(
        &self,
        plan: &RewritePlan,
        changes: RefChanges,
        result: &RewriteResult,
    ) -> io::Result<()>;
}
