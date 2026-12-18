//! A private recovery record doubles as an exclusive publication claim.
//! Keep it on failure, including interruption after changing refs and before
//! writing the success marker. A preview never claims the target.
use std::cell::{Cell, OnceCell};
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use filter_repo_core::plan::RefSnapshot;
use filter_repo_core::rewrite_error::ApplicationError;
use serde::Serialize;
use tempfile::{NamedTempFile, TempPath};

use super::{occupied, validate_directory, validate_file};
use crate::inventory::Target;

const RECORD: &str = "recovery.json";
const UNFINISHED: &str = "another rewrite is publishing or stopped before completion. Inspect filter-repo/recovery.json and the repository before retrying in a fresh clone";

pub(super) fn require_idle(dir: &Path) -> io::Result<()> {
    if occupied(&dir.join(RECORD))? {
        return Err(io::Error::other(UNFINISHED));
    }
    Ok(())
}

pub(crate) struct Publication<'a> {
    dir: &'a Path,
    active: Cell<bool>,
    verified: OnceCell<Target>,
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

impl<'a> Publication<'a> {
    pub fn new(dir: &'a Path) -> Self {
        Self {
            dir,
            active: Cell::new(false),
            verified: OnceCell::new(),
        }
    }

    pub fn begin(
        &self,
        original: &Target,
        after: &RefSnapshot,
        head: Option<&str>,
    ) -> io::Result<Option<TempPath>> {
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
    pub fn abort_unchanged(&self, saved: Option<TempPath>) -> io::Result<()> {
        if let Some(marker) = saved {
            validate_directory(self.dir)?;
            validate_file(&marker)?;
            marker
                .persist_noclobber(self.dir.join("already_ran"))
                .map_err(|e| e.error)?;
        }
        self.complete()
    }

    pub fn verified(&self, snapshot: Target) -> io::Result<()> {
        self.verified
            .set(snapshot)
            .map_err(|_| io::Error::other("ref snapshot already verified"))
    }

    /// The private import can take time to clean up after the application
    /// returns. Close that window before publishing the success timestamp.
    pub fn check_success(&self, repo: &Path) -> io::Result<()> {
        if !self.active.get() || self.verified.get() != Some(&Target::read(repo)?) {
            return Err(io::Error::other(
                "published refs or HEAD changed before completion",
            ));
        }
        Ok(())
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
        let phase = match &error {
            ApplicationError::Partial(cause) => cause.as_ref(),
            other => other,
        };
        let stage = match phase {
            ApplicationError::Adapter(adapter) => format!("{:?}", adapter.stage),
            _ => "Publication".to_owned(),
        };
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
    use std::process::Command;

    #[test]
    fn a_head_change_during_teardown_blocks_success() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(repo)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        };
        git(&["init", "-q", "--bare"]);
        git(&["symbolic-ref", "HEAD", "refs/heads/first"]);
        let dir = repo.join("filter-repo");
        fs::create_dir(&dir).unwrap();
        let publication = Publication::new(&dir);
        let initial = Target::read(repo).unwrap();
        assert!(publication
            .begin(&initial, &initial.refs, initial.head.as_deref())
            .unwrap()
            .is_none());
        publication.verified(initial).unwrap();
        publication.check_success(repo).unwrap();
        git(&["symbolic-ref", "HEAD", "refs/heads/other"]);
        assert!(publication.check_success(repo).is_err());
        assert!(dir.join(RECORD).is_file());
        assert!(!dir.join("already_ran").exists());
    }
}
