//! Write the small, non-delta pack of commits and tags that need corrected
//! headers. Git validates the archive and indexes it in the private import.
//! One pack avoids a loose object write and a file copy per descendant.
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use filter_repo_core::object_id::ObjectFormat;
use flate2::{write::ZlibEncoder, Compression};
use sha1::{Digest, Sha1};
use sha2::Sha256;

pub(super) struct MetadataPack {
    data: BufWriter<File>,
    format: ObjectFormat,
    written: HashSet<String>,
}

impl MetadataPack {
    pub fn new(format: ObjectFormat) -> io::Result<Self> {
        let mut data = BufWriter::new(tempfile::tempfile()?);
        data.write_all(b"PACK\0\0\0\x02\0\0\0\0")?;
        Ok(Self {
            data,
            format,
            written: HashSet::new(),
        })
    }

    pub fn store(&mut self, kind: &str, bytes: &[u8]) -> io::Result<String> {
        let object_type = match kind {
            "commit" => 1,
            "tag" => 4,
            _ => return Err(io::Error::other("unexpected metadata object")),
        };
        let header = format!("{kind} {}\0", bytes.len());
        let id = match self.format {
            ObjectFormat::Sha1 => format!(
                "{:x}",
                Sha1::new()
                    .chain_update(&header)
                    .chain_update(bytes)
                    .finalize()
            ),
            ObjectFormat::Sha256 => format!(
                "{:x}",
                Sha256::new()
                    .chain_update(&header)
                    .chain_update(bytes)
                    .finalize()
            ),
        };
        if self.written.insert(id.clone()) {
            // PACK v2 uses four low length bits in the type byte, then
            // seven more per continuation byte, least significant first.
            let mut len = bytes.len();
            let mut byte = (object_type << 4) | (len as u8 & 15);
            len >>= 4;
            while len != 0 {
                self.data.write_all(&[byte | 128])?;
                byte = len as u8 & 127;
                len >>= 7;
            }
            self.data.write_all(&[byte])?;
            let mut compressed = ZlibEncoder::new(&mut self.data, Compression::fast());
            compressed.write_all(bytes)?;
            compressed.finish()?;
        }
        Ok(id)
    }

    pub fn install(self, repo: &Path) -> io::Result<()> {
        let count = u32::try_from(self.written.len())
            .map_err(|_| io::Error::other("too many rewritten metadata objects"))?;
        if count == 0 {
            return Ok(());
        }
        let mut data = self.data.into_inner().map_err(|err| err.into_error())?;
        data.seek(SeekFrom::Start(8))?;
        data.write_all(&count.to_be_bytes())?;
        data.rewind()?;
        let digest = match self.format {
            ObjectFormat::Sha1 => checksum::<Sha1>(&mut data)?,
            ObjectFormat::Sha256 => checksum::<Sha256>(&mut data)?,
        };
        data.write_all(&digest)?;
        data.rewind()?;
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .args(["index-pack", "--stdin", "--strict"])
            .stdin(Stdio::from(data))
            .stderr(Stdio::null())
            .output()?;
        let actual = out
            .stdout
            .strip_prefix(b"pack\t")
            .and_then(|s| s.strip_suffix(b"\n"));
        let expected = digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        if !out.status.success() || actual != Some(expected.as_bytes()) {
            return Err(io::Error::other(
                "Git could not verify the corrected metadata pack",
            ));
        }
        Ok(())
    }
}

fn checksum<D: Digest>(input: &mut File) -> io::Result<Vec<u8>> {
    let mut digest = D::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            return Ok(digest.finalize().to_vec());
        }
        digest.update(&buf[..n]);
    }
}
