//! File operations for rewrite maps and stream dumps. Plain previews need no output directory.
mod maps;
pub(crate) use maps::read_marks;
mod publication;
pub(crate) use publication::Publication;

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};

use crate::reports::{self, Reports};
use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::{
    CommitMap, OutputPolicy, RefMap, RewritePlan, RewriteResult, TargetMarks,
};
use filter_repo_core::ports::{ArtifactStore, EventSink, ReportSink, RewriteEvent, StreamDumps};
use tempfile::TempDir;

const TARGET_MARKS: &str = "target-marks";

pub(crate) fn directory(git_dir: &Path, preview: bool) -> PathBuf {
    let mut dir = git_dir.join("filter-repo");
    if preview {
        dir.push("preview");
    }
    dir
}

pub(crate) fn validate_directory(parent: &Path) -> io::Result<()> {
    // Never follow an old preview/debug link back into the real rewrite artifacts.
    for dir in parent.ancestors() {
        match dir.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => {
                return Err(io::Error::other("refusing a linked artifact directory"));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(io::Error::other("expected an artifact directory"));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if dir.ends_with("filter-repo") {
            break;
        }
    }
    Ok(())
}

pub(crate) fn validate_file(path: &Path) -> io::Result<()> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !meta.is_file() {
        return Err(io::Error::other("expected a regular artifact file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() > 1 {
            return Err(io::Error::other("refusing a linked artifact file"));
        }
    }
    Ok(())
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

pub(crate) fn create_file(path: impl AsRef<Path>) -> io::Result<File> {
    let path = path.as_ref();
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing artifact directory"))?;
    validate_directory(parent)?;
    fs::create_dir_all(parent)?;
    // Truncating an existing file would retain its possibly public mode.
    // A private inode also avoids writing through a swapped destination.
    check_writable(path)?;
    tempfile::NamedTempFile::new_in(parent)?
        .persist(path)
        .map_err(|e| e.error)
}

pub(crate) struct Artifacts<'a> {
    dir: &'a Path,
    target: &'a Path,
    same_repo: bool,
    import: Option<TempDir>,
    format: ObjectFormat,
}

impl<'a> Artifacts<'a> {
    pub(crate) fn prepare(
        dir: &'a Path,
        dry_run: bool,
        format: ObjectFormat,
        target: &'a Path,
        same_repo: bool,
    ) -> io::Result<Self> {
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
            target,
            same_repo,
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

    fn import_dir(&self) -> io::Result<&Path> {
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
        let names = reports::ALL
            .into_iter()
            .filter(|name| !reports::files(output, result).any(|current| current == *name))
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

    fn check_locks(&self, plan: &RewritePlan) -> io::Result<()> {
        let git_dir = self
            .dir
            .parent()
            .ok_or_else(|| io::Error::other("missing Git directory"))?;
        if plan.safety_policy.reset
            && occupied(&git_dir.join("index.lock"))?
            && !crate::gitutil::is_bare_repository(self.target)?
        {
            return Err(io::Error::other("git reset --hard blocked by index.lock"));
        }
        if self.same_repo && !plan.scope.partial && !plan.scope.sensitive {
            let common = if git_dir.join("commondir").try_exists()? {
                crate::migrate::common_directory(self.target)?
            } else {
                git_dir.to_path_buf()
            };
            if occupied(&common.join("config.lock"))? && crate::migrate::has_origin(self.target)? {
                return Err(io::Error::other(
                    "git remote rm origin blocked by config.lock",
                ));
            }
        }
        Ok(())
    }
}

fn occupied(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

// A report or marker may already exist. Check write access without truncating
// it before we know the ref transaction can be committed.
fn check_writable(path: &Path) -> io::Result<()> {
    validate_file(path)?;
    if occupied(path)? {
        OpenOptions::new().write(true).open(path)?;
    }
    Ok(())
}

impl ReportSink for Artifacts<'_> {
    fn write_reports(
        &self,
        output: &OutputPolicy,
        dry_run: bool,
        result: &RewriteResult,
        events: EventSink<'_>,
    ) -> io::Result<()> {
        if dry_run {
            return Reports(self.dir).write_reports(output, true, result, events);
        }
        for name in reports::files(output, result) {
            self.publish(name)?;
        }
        self.retire_unused(output, result)?;
        Reports(self.dir).published(result, events);
        Ok(())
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
        maps::read_marks(&path, self.format)
    }

    fn prepare_publication(&self, plan: &RewritePlan, result: &RewriteResult) -> io::Result<()> {
        self.check_locks(plan)?;
        validate_destination(self.dir, false)?;
        self.obsolete_outputs(&plan.output_policy, result)?;
        let refs = (!result.ref_map.is_empty()).then_some("ref-map");
        let outputs = reports::files(&plan.output_policy, result)
            .chain(refs)
            .chain(["commit-map", "already_ran"]);
        for name in outputs {
            check_writable(&self.dir.join(name))
                .map_err(|e| io::Error::new(e.kind(), format!("cannot write {name}: {e}")))?;
        }
        // Commit maps may span millions of rows. Detect a full filesystem
        // while the import is private, preserving the previous run's maps.
        let dir = self.import_dir()?;
        maps::write_maps(dir, &result.commit_map, &result.ref_map)?;
        Reports(dir).write_reports(&plan.output_policy, false, result, &|_| {})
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
        let store = Artifacts::prepare(&dir, false, ObjectFormat::Sha1, temp.path(), true).unwrap();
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
