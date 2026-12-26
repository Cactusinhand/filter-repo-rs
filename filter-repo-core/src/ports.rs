//! Dependencies of a single rewrite. No process handles cross this boundary.
use std::io::{self, BufRead, Write};

use crate::message::ShortHashMapper;
use crate::plan::{
    CommitMap, CommitRecords, OutputPolicy, RefMap, RefSnapshot, RefUpdates, RewritePlan,
    RewriteResult, SignatureWarning, TargetMarks,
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
    PathBlobTags,
    Signature {
        warning: SignatureWarning,
        preview: bool,
    },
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

/// The original bytes of a file or gitlink inherited across a revision boundary.
pub struct ParentEntry<'a> {
    pub mode: &'a [u8],
    pub oid: &'a [u8],
    pub path: &'a [u8],
}

/// Resolve short IDs against the source, including objects that the stream
/// has not reached yet. Previous maps can reference objects removed by GC.
pub trait AbbreviationLookup {
    fn matches(&mut self, prefix: &[u8], original: &[u8], historical: bool) -> io::Result<bool>;
    fn finish(self: Box<Self>) -> io::Result<()>;
}

pub trait HistorySource {
    /// The exporter substituted object IDs for blob records for this report.
    /// Count distinct source objects, including those on filtered paths.
    fn count_blob_ids(&self) -> bool {
        false
    }

    /// Drained after the exporter exits and metadata checks have completed.
    fn take_signature_warnings(&self) -> Vec<SignatureWarning> {
        Vec::new()
    }

    fn abbreviations(&self) -> Option<Box<dyn AbbreviationLookup>> {
        None
    }

    /// Check that the source objects can be represented by the export.
    /// The original ID and optional destination mark are retained even
    /// for a preview or a commit whose changes were all pruned.
    fn validate_commits(
        &self,
        _originals: &[(Vec<u8>, Option<u32>)],
        _links: &crate::plan::ImportLinks,
        _expected: usize,
        _dry_run: bool,
    ) -> io::Result<()> {
        Ok(())
    }

    /// Validate borrowed records without expanding the ID buffer. Existing
    /// adapters that implement only `validate_commits` keep receiving owned IDs.
    fn validate_commit_records(
        &self,
        originals: &CommitRecords,
        links: &crate::plan::ImportLinks,
        expected: usize,
        dry_run: bool,
    ) -> io::Result<()> {
        let rows: Vec<_> = originals
            .iter()
            .map(|(id, mark)| (id.to_vec(), mark))
            .collect();
        self.validate_commits(&rows, links, expected, dry_run)
    }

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
    /// Range rewrites need modes and IDs to move inherited, unmodified files.
    fn parent_entries(
        &self,
        _oid: &[u8],
        _visit: &mut dyn FnMut(ParentEntry<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "external parent entries unavailable",
        ))
    }
    /// Deliver exactly one complete, length-delimited blob per requested ID.
    fn visit_inherited_blobs(
        &self,
        _ids: &std::collections::HashSet<Vec<u8>>,
        _visit: &mut dyn FnMut(u64, &mut dyn BufRead) -> io::Result<()>,
    ) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "inherited blob contents unavailable",
        ))
    }
    fn blob_sizes<'a>(
        &self,
        max_size: Option<usize>,
        events: EventSink<'a>,
    ) -> Box<dyn BlobSizes + 'a>;
}

pub trait BlobSizes {
    /// Whether the batch inventory failed and sizing fell back to live queries.
    fn used_fallback(&self) -> bool {
        false
    }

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

/// Accept in-memory mappings as well as a checked, private snapshot. The
/// snapshot can be discarded without building an index on a reference-free run.
pub enum PreviousMap {
    Prepared(Option<ShortHashMapper>),
    Deferred(Box<dyn BufRead>),
}

impl From<Option<ShortHashMapper>> for PreviousMap {
    fn from(map: Option<ShortHashMapper>) -> Self {
        Self::Prepared(map)
    }
}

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
        _inherited: &std::collections::HashSet<Vec<u8>>,
    ) -> io::Result<()> {
        Ok(())
    }
    /// Verify the live refs and HEAD still match the published state.
    fn verify_published(&self, _after: &RefSnapshot) -> io::Result<()> {
        Ok(())
    }
    /// Recheck excluded objects on the real target, after checkout and cleanup.
    fn verify_result(
        &self,
        after: &RefSnapshot,
        _excluded: &std::collections::HashSet<Vec<u8>>,
        _requested: &dyn StripIds,
        _inherited: &std::collections::HashSet<Vec<u8>>,
    ) -> io::Result<()> {
        self.verify_published(after)
    }
    /// Undo publication only while refs still match our proposed snapshot.
    /// The adapter must never overwrite concurrent edits during recovery.
    fn recover_checkout(&self, _after: &RefSnapshot) -> io::Result<()> {
        Ok(())
    }
}

pub trait ReportSink {
    /// Prepare real-run reports before refs move. Direct sinks that only
    /// consume completed results need no staging. Previews skip this step.
    fn stage_reports(&self, _output: &OutputPolicy, _result: &RewriteResult) -> io::Result<()> {
        Ok(())
    }

    /// Publish the prepared reports after checkout, or render a preview.
    fn write_reports(
        &self,
        output: &OutputPolicy,
        dry_run: bool,
        result: &RewriteResult,
        events: EventSink<'_>,
    ) -> io::Result<()>;
}

pub trait Cleanup {
    /// Check prerequisites for the planned checkout and remote removal
    /// before publishing any live refs. A store without locks has no work.
    fn check_locks(&self, _reset: bool, _remove_origin: bool) -> io::Result<()> {
        Ok(())
    }

    fn reset_worktree(&self, quiet: bool) -> io::Result<()>;
    fn remove_origin(&self, events: EventSink<'_>) -> io::Result<()>;
    fn cleanup(&self, aggressive: bool) -> io::Result<()>;
    /// Multi-step implementations should call the guard between destructive steps.
    fn cleanup_checked(
        &self,
        aggressive: bool,
        _guard: &dyn Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        self.cleanup(aggressive)
    }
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
