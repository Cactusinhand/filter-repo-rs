//! Private on-disk records used to verify the order of Git batch responses.
use filter_repo_core::object_id::parse_sha_bytes;
use std::fs::File;
use std::io::{self, BufRead, BufWriter, Seek, Write};

/// Build text input only for the active Git query. The next catalog can grow
/// while we read responses, but its text file need not coexist with this one.
pub(super) fn git_input(reader: &mut (impl BufRead + Seek), records: u64) -> io::Result<File> {
    let mut out = BufWriter::new(tempfile::tempfile()?);
    scan(reader, records, |id, _| {
        out.write_all(id.as_bytes())?;
        out.write_all(b"\n")
    })?;
    let mut ids = out.into_inner().map_err(|err| err.into_error())?;
    ids.rewind()?;
    reader.rewind()?;
    Ok(ids)
}

// A raw ID can itself contain a space or newline. Prefix it with its byte
// width and use line framing only for the path and optional payload metadata.
pub(super) fn write_id(out: &mut impl Write, oid: &str) -> io::Result<()> {
    let bytes = oid.as_bytes();
    if let Some(id) = parse_sha_bytes::<20>(bytes) {
        out.write_all(&[20])?;
        out.write_all(&id)
    } else if let Some(id) = parse_sha_bytes::<32>(bytes) {
        out.write_all(&[32])?;
        out.write_all(&id)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid catalog object ID",
        ))
    }
}

pub(super) fn scan(
    reader: &mut impl BufRead,
    records: u64,
    mut visit: impl FnMut(&str, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut id = [0u8; 32];
    let mut hex = [0u8; 64];
    let mut line = Vec::new();
    for _ in 0..records {
        let mut width = [0];
        reader.read_exact(&mut width)?;
        if !matches!(width[0], 20 | 32) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid catalog ID width",
            ));
        }
        let raw = &mut id[..usize::from(width[0])];
        reader.read_exact(raw)?;
        let text = &mut hex[..raw.len() * 2];
        for (&byte, pair) in raw.iter().zip(text.chunks_exact_mut(2)) {
            pair[0] = HEX[(byte >> 4) as usize];
            pair[1] = HEX[(byte & 15) as usize];
        }
        line.clear();
        reader.read_until(b'\n', &mut line)?;
        let metadata = line.strip_suffix(b"\n").ok_or_else(|| {
            io::Error::new(io::ErrorKind::UnexpectedEof, "incomplete scan catalog")
        })?;
        visit(std::str::from_utf8(text).expect("hex ID"), metadata)?;
    }
    if !reader.fill_buf()?.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "extra scan catalog data",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_receives_only_text_ids_and_the_catalog_is_rewound_for_validation() {
        use std::io::{Cursor, Read};
        let sha1 = "000a".repeat(10);
        let sha256 = "ff20".repeat(16);
        let mut records = Vec::new();
        for oid in [&sha1, &sha256] {
            write_id(&mut records, oid).unwrap();
            records.extend_from_slice(b"private path\n");
        }
        let mut reader = Cursor::new(records);
        let mut input = git_input(&mut reader, 2).unwrap();
        let mut text = String::new();
        input.read_to_string(&mut text).unwrap();
        assert_eq!(text, format!("{sha1}\n{sha256}\n"));
        assert_eq!(reader.position(), 0);
        assert!(git_input(&mut reader, 3).is_err());
    }

    #[test]
    fn binary_ids_can_contain_delimiters_and_paths_remain_byte_exact() {
        let sha1 = "0a0020ff".repeat(5);
        let sha256 = "ff20000a".repeat(8);
        let rows = [
            (sha1.as_str(), b"  a \xff \t".as_slice()),
            (sha256.as_str(), b""),
            (sha1.as_str(), b"tree 32 another path"),
        ];
        let mut file = Vec::new();
        for (id, path) in rows {
            let start = file.len();
            write_id(&mut file, id).unwrap();
            assert_eq!(file.len() - start, id.len() / 2 + 1);
            file.extend_from_slice(path);
            file.push(b'\n');
        }
        let mut actual = Vec::new();
        scan(&mut file.as_slice(), 3, |id, path| {
            actual.push((id.to_owned(), path.to_vec()));
            Ok(())
        })
        .unwrap();
        assert_eq!(
            actual,
            rows.map(|(id, path)| (id.to_owned(), path.to_vec()))
        );
    }

    #[test]
    fn partial_and_extra_records_cannot_look_like_a_complete_catalog() {
        let mut file = Vec::new();
        write_id(&mut file, &"a".repeat(40)).unwrap();
        file.extend_from_slice(b"metadata\n");
        for n in 0..file.len() {
            assert!(scan(&mut &file[..n], 1, |_, _| unreachable!()).is_err());
        }
        assert!(scan(&mut file.as_slice(), 2, |_, _| Ok(())).is_err());
        assert!(scan(&mut file.as_slice(), 0, |_, _| unreachable!()).is_err());
        file[0] = 0xff;
        assert!(scan(&mut file.as_slice(), 1, |_, _| unreachable!()).is_err());
    }

    #[test]
    fn a_catalog_write_failure_keeps_its_io_kind() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        assert_eq!(
            write_id(&mut Full, &"a".repeat(40)).unwrap_err().kind(),
            io::ErrorKind::StorageFull
        );
        for invalid in ["x".repeat(40), "a".repeat(41), String::new()] {
            assert_eq!(
                write_id(&mut io::sink(), &invalid).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }
}
