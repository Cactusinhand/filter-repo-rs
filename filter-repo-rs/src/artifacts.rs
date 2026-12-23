//! File operations for rewrite maps and stream dumps. Plain previews need no output directory.
mod layout;
mod maps;
mod publication;

use std::fs;
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};

use crate::fileutil::{check_writable, create_file, validate_directory, validate_file};
use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::{
    CommitMap, OutputPolicy, RefMap, RewritePlan, RewriteResult, TargetMarks,
};
use filter_repo_core::ports::{ArtifactStore, EventSink, RewriteEvent, StreamDumps};
use tempfile::TempDir;

pub(crate) use layout::ReportFile;
pub(crate) use maps::{load_previous_map, snapshot_previous_map};
pub(crate) use publication::{RecoveryJournal, SavedMarker};

const TARGET_MARKS: &str = "target-marks";

pub(crate) fn directory(git_dir: &Path, preview: bool) -> PathBuf {
    let mut dir = git_dir.join("filter-repo");
    if preview {
        dir.push("preview");
    }
    dir
}

pub(crate) fn validate_destination(dir: &Path, dry_run: bool) -> io::Result<()> {
    validate_directory(dir)?;
    validate_file(&dir.join("commit-map"))?;
    if !dry_run {
        validate_file(&dir.join(TARGET_MARKS))?;
        validate_file(&dir.join("already_ran"))?;
        publication::require_idle(dir)?;
    }
    Ok(())
}

pub(crate) struct Artifacts<'a> {
    dir: &'a Path,
    import: Option<TempDir>,
    format: ObjectFormat,
}

impl<'a> Artifacts<'a> {
    pub(crate) fn prepare(dir: &'a Path, dry_run: bool, format: ObjectFormat) -> io::Result<Self> {
        let import = if dry_run {
            None
        } else {
            fs::create_dir_all(dir)?;
            // fast-import runs under git -C. Give it an absolute path to a
            // file that cannot already exist, even after an interrupted run.
            let mut temp = tempfile::Builder::new();
            temp.prefix(".import-");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                temp.permissions(fs::Permissions::from_mode(0o700));
            }
            Some(temp.tempdir_in(std::path::absolute(dir)?)?)
        };
        Ok(Self {
            dir,
            import,
            format,
        })
    }

    pub(crate) fn staging_dir(&self) -> Option<&Path> {
        self.import.as_ref().map(TempDir::path)
    }

    pub(crate) fn marks_path(&self) -> Option<PathBuf> {
        self.import
            .as_ref()
            .map(|temp| temp.path().join(TARGET_MARKS))
    }

    pub(crate) fn destination(&self) -> &Path {
        self.dir
    }

    pub(crate) fn import_dir(&self) -> io::Result<&Path> {
        self.staging_dir()
            .ok_or_else(|| io::Error::other("preview has no import directory"))
    }

    fn publish(&self, name: &str) -> io::Result<()> {
        let destination = self.dir.join(name);
        validate_directory(self.dir)?;
        validate_file(&destination)?;
        fs::rename(self.import_dir()?.join(name), destination)
    }

    // Check before publishing refs and again before archiving. An unrelated
    // directory or symlink is not a report. Never move a hard-linked file.
    fn obsolete_outputs(
        &self,
        output: &OutputPolicy,
        result: &RewriteResult,
    ) -> io::Result<Vec<&'static str>> {
        validate_directory(self.dir)?;
        let names = ReportFile::ALL
            .into_iter()
            .filter(|file| !file.requested(output, result))
            .map(ReportFile::name)
            .chain(result.ref_map.is_empty().then_some("ref-map"));
        let mut obsolete = Vec::new();
        for name in names {
            let path = self.dir.join(name);
            match path.symlink_metadata() {
                Ok(meta) if meta.is_file() => {}
                Ok(_) => continue,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            }
            validate_file(&path)
                .map_err(|e| io::Error::new(e.kind(), format!("cannot archive {name}: {e}")))?;
            obsolete.push(name);
        }
        Ok(obsolete)
    }

    // Keep manually edited maps and reports, including on a partial failure.
    fn retire_unused(&self, output: &OutputPolicy, result: &RewriteResult) -> io::Result<()> {
        let names = self.obsolete_outputs(output, result)?;
        if names.is_empty() {
            return Ok(());
        }
        let mut temp = tempfile::Builder::new();
        temp.prefix("previous-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.permissions(fs::Permissions::from_mode(0o700));
        }
        let archive = temp.tempdir_in(self.dir)?.keep();
        for name in names {
            let path = self.dir.join(name);
            validate_file(&path)?;
            fs::rename(path, archive.join(name))?;
        }
        Ok(())
    }

    pub(crate) fn publish_reports(
        &self,
        output: &OutputPolicy,
        result: &RewriteResult,
    ) -> io::Result<()> {
        for file in ReportFile::selected(output, result) {
            self.publish(file.name())?;
        }
        self.retire_unused(output, result)
    }
}

impl ArtifactStore for Artifacts<'_> {
    fn temporary_blob(&self) -> io::Result<Box<dyn filter_repo_core::ports::BlobSpool>> {
        Ok(Box::new(tempfile::tempfile()?))
    }

    fn open_dumps(&self, events: EventSink<'_>) -> io::Result<StreamDumps> {
        let dir = self.dir.join("debug");
        events(RewriteEvent::DumpStreams(dir.display().to_string()));
        let dump = |name: &str| create_file(dir.join(name)).map(BufWriter::new);
        Ok(StreamDumps {
            filtered: Box::new(dump("fast-export.filtered")?),
            original: Box::new(dump("fast-export.original")?),
        })
    }

    fn read_marks(&self) -> io::Result<TargetMarks> {
        let path = self
            .marks_path()
            .ok_or_else(|| io::Error::other("preview has no importer marks"))?;
        validate_file(&path)?;
        // Git follows the caller's umask. Keep object IDs private after the
        // file leaves the isolated import directory.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        }
        crate::import_marks::read_marks(&path, self.format)
    }

    fn prepare_publication(&self, plan: &RewritePlan, result: &RewriteResult) -> io::Result<()> {
        validate_destination(self.dir, false)?;
        self.obsolete_outputs(&plan.output_policy, result)?;
        let refs = (!result.ref_map.is_empty()).then_some("ref-map");
        let outputs = ReportFile::selected(&plan.output_policy, result)
            .map(ReportFile::name)
            .chain(refs)
            .chain(["commit-map", "already_ran"]);
        for name in outputs {
            check_writable(&self.dir.join(name))
                .map_err(|e| io::Error::new(e.kind(), format!("cannot write {name}: {e}")))?;
        }
        // Commit maps may span millions of rows. Detect a full filesystem
        // while the import is private, preserving the previous run's maps.
        let dir = self.import_dir()?;
        maps::write_maps(dir, &result.commit_map, &result.ref_map)
    }

    fn publish_marks(&self) -> io::Result<()> {
        self.publish(TARGET_MARKS)
    }

    fn write_maps(&self, _commits: &CommitMap, refs: &RefMap) -> io::Result<()> {
        if !refs.is_empty() {
            self.publish("ref-map")?;
        }
        self.publish("commit-map")
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn import_marks_start_in_an_empty_private_directory() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("filter-repo");
        let store = Artifacts::prepare(&dir, false, ObjectFormat::Sha1).unwrap();
        let marks = store.marks_path().unwrap();
        assert!(marks.is_absolute());
        assert!(!marks.exists());
        let parent = marks.parent().unwrap();
        assert_eq!(parent.metadata().unwrap().permissions().mode() & 0o077, 0);
        assert_eq!(fs::read_dir(parent).unwrap().count(), 0);
        drop(store);
        assert!(!parent.exists());
    }
}
