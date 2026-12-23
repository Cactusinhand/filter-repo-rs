//! A private recovery record doubles as an exclusive publication claim.
//! Keep it on failure, including interruption after changing refs and before
//! writing the success marker. A preview never claims the target.
use std::cell::Cell;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use filter_repo_core::plan::RefSnapshot;
use filter_repo_core::rewrite_error::ApplicationError;
use serde::Serialize;
use tempfile::{NamedTempFile, TempPath};

use crate::fileutil::{occupied, validate_directory, validate_file};
use crate::publication::TargetSnapshot;

const RECORD: &str = "recovery.json";
const UNFINISHED: &str = "another rewrite is publishing or stopped before completion. Inspect filter-repo/recovery.json and the repository before retrying in a fresh clone";

pub(super) fn require_idle(dir: &Path) -> io::Result<()> {
    if occupied(&dir.join(RECORD))? {
        return Err(io::Error::other(UNFINISHED));
    }
    Ok(())
}

pub(crate) type SavedMarker = Option<TempPath>;

pub(crate) struct RecoveryJournal<'a> {
    dir: &'a Path,
    active: Cell<bool>,
}

#[derive(Serialize)]
struct Recovery<'a> {
    schema_version: u8,
    original_head: Option<&'a str>,
    proposed_head: Option<&'a str>,
    original_refs: &'a RefSnapshot,
    original_aliases: &'a RefSnapshot,
    proposed_refs: &'a RefSnapshot,
}

impl<'a> RecoveryJournal<'a> {
    pub fn new(dir: &'a Path) -> Self {
        Self {
            dir,
            active: Cell::new(false),
        }
    }

    pub fn begin(
        &self,
        original: &TargetSnapshot,
        after: &RefSnapshot,
        head: Option<&str>,
    ) -> io::Result<SavedMarker> {
        validate_directory(self.dir)?;
        let mut pending = NamedTempFile::new_in(self.dir)?;
        let state = Recovery {
            schema_version: 1,
            original_head: original.head.as_deref(),
            proposed_head: head,
            original_refs: &original.refs,
            original_aliases: &original.aliases,
            proposed_refs: after,
        };
        {
            let mut out = io::BufWriter::new(pending.as_file_mut());
            serde_json::to_writer(&mut out, &state)?;
            out.flush()?;
        }
        pending.as_file().sync_all()?;
        pending
            .persist_noclobber(self.dir.join(RECORD))
            .map_err(|e| {
                if e.error.kind() == io::ErrorKind::AlreadyExists {
                    io::Error::other(UNFINISHED)
                } else {
                    e.error
                }
            })?;
        self.active.set(true);
        let marker = self.dir.join("already_ran");
        validate_file(&marker)?;
        if !occupied(&marker)? {
            return Ok(None);
        }
        // Keep the original bytes and timestamp until the ref transaction
        // and any HEAD switch are known to have succeeded.
        let saved = NamedTempFile::new_in(self.dir)?.into_temp_path();
        fs::rename(marker, &saved)?;
        Ok(Some(saved))
    }

    /// Only the pre-checkout path can prove a failed publication left
    /// the target untouched. Never overwrite a concurrently created marker.
    pub fn abort_unchanged(&self, saved: SavedMarker) -> io::Result<()> {
        if let Some(marker) = saved {
            validate_directory(self.dir)?;
            validate_file(&marker)?;
            marker
                .persist_noclobber(self.dir.join("already_ran"))
                .map_err(|e| e.error)?;
        }
        self.complete()
    }

    pub fn active(&self) -> bool {
        self.active.get()
    }

    pub fn complete(&self) -> io::Result<()> {
        if self.active.get() {
            validate_directory(self.dir)?;
            validate_file(&self.dir.join(RECORD))?;
            fs::remove_file(self.dir.join(RECORD))?;
            self.active.set(false);
        }
        Ok(())
    }

    pub fn failure(&self, error: ApplicationError) -> io::Error {
        if !self.active.get() {
            return error.into_compat_io();
        }
        // Never copy a command, path or error message into the journal.
        let stage = error
            .stage()
            .map_or_else(|| "Publication".to_owned(), |stage| format!("{stage:?}"));
        let save = || -> io::Result<()> {
            validate_directory(self.dir)?;
            let path = self.dir.join(RECORD);
            validate_file(&path)?;
            let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
            record["failed_stage"] = serde_json::Value::String(stage.clone());
            let mut pending = NamedTempFile::new_in(self.dir)?;
            pending.write_all(&serde_json::to_vec(&record)?)?;
            pending.as_file().sync_all()?;
            pending.persist(path).map_err(|e| e.error)?;
            Ok(())
        };
        let suffix = if save().is_ok() {
            ""
        } else {
            " Could not update the recovery record."
        };
        io::Error::new(error.kind(), format!("{error}\nStopped at {stage}. Inspect filter-repo/recovery.json before retrying.{suffix}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_claim_and_marker_restoration_never_replace_concurrent_files() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("filter-repo");
        fs::create_dir(&dir).unwrap();
        let marker = dir.join("already_ran");
        fs::write(&marker, "123").unwrap();
        let journal = RecoveryJournal::new(&dir);
        let other = RecoveryJournal::new(&dir);
        let original = TargetSnapshot {
            refs: RefSnapshot::new(),
            head: Some("refs/heads/old".into()),
            aliases: RefSnapshot::new(),
        };
        let saved = journal.begin(&original, &original.refs, None).unwrap();
        assert!(!marker.exists());
        let claim = fs::read(dir.join(RECORD)).unwrap();
        assert_eq!(
            other
                .begin(&original, &original.refs, None)
                .unwrap_err()
                .to_string(),
            UNFINISHED
        );
        assert!(!other.active());
        fs::write(&marker, "456").unwrap();
        assert!(journal.abort_unchanged(saved).is_err());
        assert!(journal.active());
        assert_eq!(fs::read(marker).unwrap(), b"456");
        assert_eq!(fs::read(dir.join(RECORD)).unwrap(), claim);
    }
}
