//! Safe local file operations shared by rewrite, backup and inspection adapters.
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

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

fn checked_parent(path: &Path) -> io::Result<&Path> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing artifact directory"))?;
    validate_directory(parent)?;
    Ok(parent)
}

fn prepare_file(path: &Path) -> io::Result<NamedTempFile> {
    let parent = checked_parent(path)?;
    fs::create_dir_all(parent)?;
    // Truncating an existing file would retain its possibly public mode.
    // A private inode also avoids writing through a swapped destination.
    check_writable(path)?;
    NamedTempFile::new_in(parent)
}

pub(crate) fn create_file(path: impl AsRef<Path>) -> io::Result<File> {
    let path = path.as_ref();
    prepare_file(path)?.persist(path).map_err(|e| e.error)
}

/// Render all requested reports before replacing any previous result.
/// Each replacement uses a private file on the destination filesystem.
pub(crate) struct PendingFile {
    path: PathBuf,
    file: NamedTempFile,
}

impl PendingFile {
    pub(crate) fn render(
        path: PathBuf,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<Self> {
        let mut file = prepare_file(&path)?;
        write(file.as_file_mut())?;
        file.as_file().sync_all()?;
        Ok(Self { path, file })
    }

    pub(crate) fn publish(self) -> io::Result<PathBuf> {
        // The destination may have changed while rendering another report.
        checked_parent(&self.path)?;
        check_writable(&self.path)?;
        self.file.persist(&self.path).map_err(|e| e.error)?;
        Ok(self.path)
    }
}

pub(crate) fn occupied(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

// A report or marker may already exist. Check write access without truncating
// it before we know the ref transaction can be committed.
pub(crate) fn check_writable(path: &Path) -> io::Result<()> {
    validate_file(path)?;
    if occupied(path)? {
        OpenOptions::new().write(true).open(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[cfg(unix)]
    #[test]
    fn a_link_created_while_rendering_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        // Match the artifact root so validation stops before symlinks in the system temp path.
        let path = dir.path().join("filter-repo").join("report.json");
        let other = dir.path().join("existing");
        fs::write(&other, b"existing").unwrap();
        let file = PendingFile::render(path.clone(), |out| out.write_all(b"new")).unwrap();
        fs::hard_link(&other, &path).unwrap();
        assert!(file.publish().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"existing");
        assert_eq!(fs::read(&other).unwrap(), b"existing");
    }

    #[test]
    fn failing_after_a_partial_write_never_exposes_the_new_report() {
        let dir = tempfile::tempdir().unwrap();
        let reports = dir.path().join("filter-repo");
        let path = reports.join("report.json");
        for existing in [false, true] {
            if existing {
                fs::write(&path, b"previous").unwrap();
            }
            let err = PendingFile::render(path.clone(), |out| {
                out.write_all(b"partial")?;
                Err(io::ErrorKind::StorageFull.into())
            });
            assert!(matches!(err, Err(e) if e.kind() == io::ErrorKind::StorageFull));
            assert_eq!(
                fs::read_dir(&reports).unwrap().count(),
                usize::from(existing)
            );
            if existing {
                assert_eq!(fs::read(&path).unwrap(), b"previous");
            }
        }
    }
}
