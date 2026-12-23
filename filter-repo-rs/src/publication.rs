//! The importer's view of the target and the checks around its ref transaction.
use std::io;
use std::path::Path;

use filter_repo_core::plan::RefSnapshot;

/// Include symbolic aliases as well as their resolved values. An unchanged
/// object ID alone does not prove that a ref is still safe to replace.
#[derive(PartialEq)]
pub(crate) struct TargetSnapshot {
    pub refs: RefSnapshot,
    pub head: Option<String>,
    pub aliases: RefSnapshot,
}

impl TargetSnapshot {
    pub fn validate_aliases(&self, after: &RefSnapshot, migrated: bool) -> io::Result<()> {
        for (alias, dest) in &self.aliases {
            if migrated && alias == "refs/remotes/origin/HEAD" {
                continue;
            }
            if after.get(alias) != self.refs.get(alias) || !after.contains_key(dest) {
                return Err(io::Error::other("unsafe update of a symbolic ref"));
            }
        }
        Ok(())
    }
}

/// A claim spans the ref transaction, checkout and final verification.
/// Only a proven no-op or rollback may restore a previous success marker.
pub(crate) trait PublicationGuard {
    type SavedMarker;

    fn target(&self) -> &Path;
    fn recheck_worktree(&self) -> io::Result<()>;
    fn begin(
        &self,
        original: &TargetSnapshot,
        after: &RefSnapshot,
        head: Option<&str>,
    ) -> io::Result<Self::SavedMarker>;
    fn abort_unchanged(&self, saved: Self::SavedMarker) -> io::Result<()>;
    fn verified(&self, snapshot: TargetSnapshot) -> io::Result<()>;
}
