//! Dependencies of a single rewrite. No process handles cross this boundary.
use std::io::{self, BufRead, Write};

use crate::plan::{
    CommitMap, OutputPolicy, RefMap, RefSnapshot, RefUpdates, RewritePlan, RewriteResult,
    TargetMarks,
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
    PartialSensitive,
    DroppedBlobTags(usize),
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

/// An object ref whose ultimate target is a blob, including those
/// Git omits from the export stream entirely.
pub struct TaggedBlob {
    pub name: Vec<u8>,
    pub oid: Vec<u8>,
    pub size: u64,
    pub annotated: bool,
    pub shared: bool,
}

/// An export header can name a ref other than the annotation's embedded name.
pub enum TagBinding<'a> {
    Direct,
    Nested(&'a [u8]),
    Alias(&'a [u8]),
}

pub trait HistorySource {
    /// An isolated importer can leave ref writes to the final transaction.
    fn defer_tips(&self) -> bool {
        false
    }
    fn tag_binding(&self, _name: &[u8], _oid: &[u8]) -> io::Result<TagBinding<'_>> {
        Ok(TagBinding::Direct)
    }
    fn tagged_blobs(&self) -> &[TaggedBlob] {
        &[]
    }
    fn open_tagged_blob(&self, _oid: &[u8], _size: u64) -> io::Result<Box<dyn BufRead>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "tagged blob unavailable",
        ))
    }
    fn requires_done(&self) -> bool {
        false
    }
    fn open(&self, dry_run: bool) -> io::Result<Box<dyn RewriteSession>>;
    /// A range export can inherit an untouched tree outside the stream.
    fn parent_paths(
        &self,
        _oid: &[u8],
        _visit: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "external parent paths unavailable",
        ))
    }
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

/// Private scratch storage used only while framing a large replacement.
pub trait BlobSpool: io::Read + Write + io::Seek {}
impl<T: io::Read + Write + io::Seek> BlobSpool for T {}

pub trait ArtifactStore {
    fn temporary_blob(&self) -> io::Result<Box<dyn BlobSpool>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "temporary blob storage unavailable",
        ))
    }

    fn open_dumps(&self, events: EventSink<'_>) -> io::Result<StreamDumps>;
    fn read_marks(&self) -> io::Result<TargetMarks>;
    /// Stage the maps and validate the remaining destinations before changing refs.
    fn prepare_publication(&self, _plan: &RewritePlan, _result: &RewriteResult) -> io::Result<()> {
        Ok(())
    }
    /// Publish this import's marks only after resolving commits and resets.
    fn publish_marks(&self) -> io::Result<()>;
    fn write_maps(&self, commits: &CommitMap, refs: &RefMap) -> io::Result<()>;
}

pub trait RefStore {
    fn resolve_revision(&self, name: &[u8]) -> io::Result<Vec<u8>>;
    fn snapshot(&self) -> io::Result<RefSnapshot>;
    /// Ref updates computed from marks can supplement the importer's
    /// snapshot. Validate both before merging with any untouched targets.
    fn before_updates(&self, _updates: &RefUpdates) -> io::Result<RefSnapshot> {
        self.snapshot()
    }
    fn apply(&self, updates: &RefUpdates) -> io::Result<()>;
    /// None means detached HEAD, not a failure to read the repository.
    fn symbolic_head(&self) -> io::Result<Option<String>>;
    fn set_head(&self, name: &str) -> io::Result<()>;
    /// Validate the complete staged result and publish the selected refs.
    /// In-memory stores can apply their updates directly.
    fn publish(
        &self,
        _after: &RefSnapshot,
        _excluded: &std::collections::HashSet<Vec<u8>>,
        _requested: &dyn StripIds,
    ) -> io::Result<()> {
        Ok(())
    }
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
