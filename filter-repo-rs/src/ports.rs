//! Application boundary markers and the transitional rewrite backend seam.
//!
//! The first migration step keeps the existing Git subprocess implementation
//! behind one backend.  The marker traits make the intended split explicit;
//! their concrete operations will be introduced as the stream and finalize
//! paths move out of the legacy backend.

use crate::error::Result;
use crate::plan::{RewritePlan, RewriteResult};

pub(crate) trait FastExportPort {}
pub(crate) trait FastImportPort {}
pub(crate) trait RefStore {}
pub(crate) trait ArtifactStore {}
pub(crate) trait EventSink {}

pub(crate) trait RewriteBackend:
    FastExportPort + FastImportPort + RefStore + ArtifactStore + EventSink
{
    fn rewrite(&self, plan: &RewritePlan) -> Result<RewriteResult>;
}

pub(crate) struct RewritePorts<'a> {
    pub backend: &'a dyn RewriteBackend,
}

impl<'a> RewritePorts<'a> {
    pub(crate) fn new(backend: &'a dyn RewriteBackend) -> Self {
        Self { backend }
    }
}
