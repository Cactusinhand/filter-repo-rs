//! Dependencies of a single rewrite. No process handles cross this boundary.
use std::io::{self, BufRead, Write};

use crate::plan::{
    CommitMap, OutputPolicy, RefMap, RefSnapshot, RefUpdates, RewriteResult, TargetMarks,
};

/// Repository operations around the stream. The caller owns all decisions
/// about preview, backup, partial rewrites and remote access.
pub trait RewriteRepository {
    fn validate_refs(&self, refs: &[String]) -> io::Result<()>;
    /// Return the display name of the bundle for the success notice.
    fn backup(&self, refs: &[String]) -> io::Result<String>;
    fn has_origin(&self) -> io::Result<bool>;
    fn fetch_origin(&self) -> io::Result<()>;
    fn migrate_origin(&self) -> io::Result<()>;
    fn mark_success(&self) -> io::Result<()>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum RewriteEvent {
    BackupSaved(String),
    DumpStreams(String),
    BlobSizeFallback(String),
    InvalidBlobSize(Vec<u8>),
    PathCompatibility {
        policy: String,
        sanitized: usize,
        skipped: usize,
        report: String,
    },
    FetchingOrigin,
    MissingOrigin,
    RemovingOrigin,
    Completed,
}

pub type EventSink<'a> = &'a dyn Fn(RewriteEvent);

pub trait ImportChannel: Write {
    /// Query the same live importer that received the commit, not the source repo.
    fn resolve_mark(&mut self, mark: u32) -> io::Result<Option<Vec<u8>>>;
}

pub struct RewriteStreams<'a> {
    pub export: &'a mut dyn BufRead,
    pub import: Option<&'a mut dyn ImportChannel>,
}

pub trait RewriteSession {
    fn split(&mut self) -> RewriteStreams<'_>;
    /// Success requires both ends to finish. Dropping an unfinished session aborts it.
    fn finish(self: Box<Self>, import_broken: bool) -> io::Result<()>;
}

pub trait HistorySource {
    fn open(&self, dry_run: bool) -> io::Result<Box<dyn RewriteSession>>;
    fn blob_sizes<'a>(
        &self,
        max_size: Option<usize>,
        events: EventSink<'a>,
    ) -> Box<dyn BlobSizes + 'a>;
}

pub trait BlobSizes {
    /// A required size that cannot be determined must abort the rewrite.
    fn is_oversize(&mut self, sha: &[u8]) -> io::Result<bool>;

    /// Complete any outstanding batch before the import is finalized.
    fn finish(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub trait StripIds {
    fn is_empty(&self) -> bool {
        false
    }
    fn contains_hex(&self, sha_hex: &[u8]) -> io::Result<bool>;
}

pub struct StreamDumps {
    pub original: Box<dyn Write>,
    pub filtered: Box<dyn Write>,
}

pub trait ArtifactStore {
    fn open_dumps(&self, events: EventSink<'_>) -> io::Result<StreamDumps>;
    fn read_marks(&self) -> io::Result<TargetMarks>;
    /// Publish this import's marks only after resolving commits and resets.
    fn publish_marks(&self) -> io::Result<()>;
    fn write_maps(&self, commits: &CommitMap, refs: &RefMap) -> io::Result<()>;
}

pub trait RefStore {
    fn resolve_revision(&self, name: &[u8]) -> io::Result<Vec<u8>>;
    fn snapshot(&self) -> io::Result<RefSnapshot>;
    fn apply(&self, updates: &RefUpdates) -> io::Result<()>;
    /// None means detached HEAD, not a failure to read the repository.
    fn symbolic_head(&self) -> io::Result<Option<String>>;
    fn set_head(&self, name: &str) -> io::Result<()>;
}

pub trait ReportSink {
    fn write_reports(
        &self,
        output: &OutputPolicy,
        dry_run: bool,
        result: &RewriteResult,
        events: EventSink<'_>,
    ) -> io::Result<()>;
}

pub trait Cleanup {
    fn reset_worktree(&self, quiet: bool) -> io::Result<()>;
    fn remove_origin(&self, events: EventSink<'_>) -> io::Result<()>;
    fn cleanup(&self, aggressive: bool) -> io::Result<()>;
}

pub struct RewritePorts<'a> {
    pub events: EventSink<'a>,
    pub history: &'a dyn HistorySource,
    pub artifacts: &'a dyn ArtifactStore,
    pub refs: &'a dyn RefStore,
    pub reports: &'a dyn ReportSink,
    pub cleanup: &'a dyn Cleanup,
    pub strip_ids: &'a dyn StripIds,
}
