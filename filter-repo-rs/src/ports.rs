//! Dependencies of a single rewrite. No process handles cross this boundary.
use std::io::{self, BufRead, Write};

use crate::plan::{
    CommitMap, OutputPolicy, RefMap, RefSnapshot, RefUpdates, RewritePlan, RewriteResult,
    TargetMarks,
};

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
    fn read_marks(&self) -> io::Result<TargetMarks>;
    fn write_maps(&self, commits: &CommitMap, refs: &RefMap) -> io::Result<()>;
}

pub(crate) trait RefStore {
    fn resolve_revision(&self, name: &[u8]) -> io::Result<Vec<u8>>;
    fn snapshot(&self) -> io::Result<RefSnapshot>;
    fn apply(&self, updates: &RefUpdates) -> io::Result<()>;
    /// None means detached HEAD, not a failure to read the repository.
    fn symbolic_head(&self) -> io::Result<Option<String>>;
    fn set_head(&self, name: &str) -> io::Result<()>;
}

pub(crate) trait ReportSink {
    fn write_reports(
        &self,
        output: &OutputPolicy,
        dry_run: bool,
        result: &RewriteResult,
    ) -> io::Result<()>;
}

pub(crate) trait Cleanup {
    fn reset_worktree(&self, quiet: bool) -> io::Result<()>;
    fn remove_origin(&self) -> io::Result<()>;
    fn cleanup(&self, aggressive: bool) -> io::Result<()>;
}

pub(crate) struct RewritePorts<'a> {
    pub history: &'a dyn HistorySource,
    pub artifacts: &'a dyn ArtifactStore,
    pub refs: &'a dyn RefStore,
    pub reports: &'a dyn ReportSink,
    pub cleanup: &'a dyn Cleanup,
    pub strip_ids: &'a dyn StripIds,
}
