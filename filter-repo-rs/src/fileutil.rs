//! Safe local file operations shared by rewrite, backup and inspection adapters.
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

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
