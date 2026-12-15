//! File operations for rewrite maps and stream dumps. Plain previews need no output directory.
mod maps;

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};

use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::{CommitMap, RefMap, TargetMarks};
use filter_repo_core::ports::{ArtifactStore, EventSink, RewriteEvent, StreamDumps};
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
    validate_file(path)?;
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.write(true).create(true).truncate(true).open(path)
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

    pub(crate) fn marks_path(&self) -> Option<PathBuf> {
        self.import
            .as_ref()
            .map(|temp| temp.path().join(TARGET_MARKS))
    }
}

impl ArtifactStore for Artifacts<'_> {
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
        maps::read_marks(&path, self.format)
    }

    fn publish_marks(&self) -> io::Result<()> {
        let path = self
            .marks_path()
            .ok_or_else(|| io::Error::other("preview has no importer marks"))?;
        fs::rename(path, self.dir.join(TARGET_MARKS))
    }

    fn write_maps(&self, commits: &CommitMap, refs: &RefMap) -> io::Result<()> {
        maps::write_maps(self.dir, commits, refs)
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
