//! ID lists for --strip-blobs-with-ids. Keep only the lookup table on disk for large lists.
use std::cell::RefCell;
use std::cmp::Ordering;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::time::{SystemTime, UNIX_EPOCH};

use filter_repo_core::ports::StripIds;

const SHA_HEX_LEN: usize = 40;
const SHA_BIN_LEN: usize = 20;
const STRIP_SHA_ON_DISK_THRESHOLD: usize = 10_000;

type ShaBytes = [u8; SHA_BIN_LEN];

static TEMP_FILE_COUNTER: AtomicUsize = AtomicUsize::new(0);

pub(crate) enum StripShaLookup {
    Empty,
    InMemory(Vec<ShaBytes>),
    OnDisk(TempSortedFile),
}

// Sorting and deduplication still happen in memory before the optional spill.
impl StripShaLookup {
    pub(crate) fn empty() -> Self {
        StripShaLookup::Empty
    }

    pub(crate) fn from_path(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let reader = BufReader::new(file);
        let mut entries: Vec<ShaBytes> = Vec::new();
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                continue;
            }
            match parse_sha_line(&line) {
                Some(bytes) => entries.push(bytes),
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid SHA entry in {}: {line}", path.display()),
                    ))
                }
            }
        }
        if entries.is_empty() {
            return Ok(StripShaLookup::Empty);
        }
        entries.sort_unstable();
        entries.dedup();
        if entries.len() > STRIP_SHA_ON_DISK_THRESHOLD {
            TempSortedFile::from_entries(entries).map(StripShaLookup::OnDisk)
        } else {
            Ok(StripShaLookup::InMemory(entries))
        }
    }
}

impl StripIds for StripShaLookup {
    fn contains_hex(&self, sha_hex: &[u8]) -> io::Result<bool> {
        let needle = match parse_sha_bytes(sha_hex) {
            Some(bytes) => bytes,
            None => return Ok(false),
        };
        match self {
            StripShaLookup::Empty => Ok(false),
            StripShaLookup::InMemory(entries) => Ok(entries.binary_search(&needle).is_ok()),
            StripShaLookup::OnDisk(file) => file.contains(&needle),
        }
    }
}

pub(crate) struct TempSortedFile {
    path: PathBuf,
    file: RefCell<File>,
    entries: u64,
}

impl TempSortedFile {
    fn from_entries(entries: Vec<ShaBytes>) -> io::Result<Self> {
        let (path, file) = create_temp_file("filter-repo-strip-sha")?;
        // Own the path before writing so errors also trigger cleanup.
        let mut lookup = Self {
            path,
            file: RefCell::new(file),
            entries: entries.len() as u64,
        };
        let file = lookup.file.get_mut();
        for entry in entries {
            file.write_all(&entry)?;
        }
        file.flush()?;
        Ok(lookup)
    }

    fn contains(&self, needle: &ShaBytes) -> io::Result<bool> {
        let mut file = self.file.borrow_mut();
        let mut left: u64 = 0;
        let mut right: u64 = self.entries;
        let mut buf: ShaBytes = [0u8; SHA_BIN_LEN];
        while left < right {
            let mid = (left + right) / 2;
            file.seek(SeekFrom::Start(mid.saturating_mul(SHA_BIN_LEN as u64)))?;
            file.read_exact(&mut buf)?;
            match buf.cmp(needle) {
                Ordering::Less => left = mid + 1,
                Ordering::Greater => right = mid,
                Ordering::Equal => return Ok(true),
            }
        }
        Ok(false)
    }
}

impl Drop for TempSortedFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn create_temp_file(prefix: &str) -> io::Result<(PathBuf, File)> {
    let temp_dir = std::env::temp_dir();
    for attempt in 0..1000 {
        let counter = TEMP_FILE_COUNTER.fetch_add(1, AtomicOrdering::Relaxed) + attempt;
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let name = format!(
            "{}-{}-{}",
            prefix,
            std::process::id(),
            timestamp + counter as u128
        );
        let path = temp_dir.join(name);
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.read(true).write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed to create temporary sha lookup file",
    ))
}

fn parse_sha_line(line: &str) -> Option<ShaBytes> {
    parse_sha_bytes(line.trim().as_bytes())
}

fn parse_sha_bytes(bytes: &[u8]) -> Option<ShaBytes> {
    if bytes.len() != SHA_HEX_LEN {
        return None;
    }
    let mut out = [0u8; SHA_BIN_LEN];
    for (i, chunk) in bytes.chunks_exact(2).enumerate() {
        let hi = hex_val(chunk[0])?;
        let lo = hex_val(chunk[1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_list_uses_sorted_lookup_and_removes_its_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("ids");
        let mut writer = std::io::BufWriter::new(File::create(&list).unwrap());
        for id in (0..=STRIP_SHA_ON_DISK_THRESHOLD).rev() {
            writeln!(writer, "{id:040x}").unwrap();
        }
        writer.flush().unwrap();
        let lookup = StripShaLookup::from_path(&list).unwrap();
        let StripShaLookup::OnDisk(file) = &lookup else {
            panic!("expected on-disk lookup");
        };
        let path = file.path.clone();
        for id in [0, 127, STRIP_SHA_ON_DISK_THRESHOLD] {
            assert!(lookup
                .contains_hex(format!("{id:040X}").as_bytes())
                .unwrap());
        }
        assert!(!lookup.contains_hex(&[b'f'; SHA_HEX_LEN]).unwrap());
        drop(lookup);
        assert!(!path.exists());
    }
}
