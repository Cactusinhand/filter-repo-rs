//! File operations for rewrite maps and stream dumps. Plain previews need no output directory.
mod maps;

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};

use filter_repo_core::plan::{CommitMap, RefMap, TargetMarks};
use filter_repo_core::ports::{ArtifactStore, EventSink, RewriteEvent, StreamDumps};

pub(crate) fn directory(git_dir: &Path, preview: bool) -> PathBuf {
    let mut dir = git_dir.join("filter-repo");
    if preview {
        dir.push("preview");
    }
    dir
}

pub(crate) fn create_file(path: impl AsRef<Path>) -> io::Result<File> {
    let path = path.as_ref();
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing artifact directory"))?;
    // Never follow an old preview/debug link back into the real rewrite artifacts.
    for dir in parent.ancestors() {
        if dir.is_symlink() {
            return Err(io::Error::other("refusing a linked artifact directory"));
        }
        if dir.ends_with("filter-repo") {
            break;
        }
    }
    fs::create_dir_all(parent)?;
    if let Ok(meta) = path.symlink_metadata() {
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
    }
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.write(true).create(true).truncate(true).open(path)
}

pub(crate) struct Artifacts<'a>(pub &'a Path);

impl ArtifactStore for Artifacts<'_> {
    fn open_dumps(&self, events: EventSink<'_>) -> io::Result<StreamDumps> {
        let dir = self.0.join("debug");
        events(RewriteEvent::DumpStreams(dir.display().to_string()));
        let dump = |name: &str| create_file(dir.join(name)).map(BufWriter::new);
        Ok(StreamDumps {
            filtered: Box::new(dump("fast-export.filtered")?),
            original: Box::new(dump("fast-export.original")?),
        })
    }

    fn read_marks(&self) -> io::Result<TargetMarks> {
        maps::read_marks(self.0)
    }

    fn write_maps(&self, commits: &CommitMap, refs: &RefMap) -> io::Result<()> {
        maps::write_maps(self.0, commits, refs)
    }
}
