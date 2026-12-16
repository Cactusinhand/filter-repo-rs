use std::io;

/// Maximum allocation for an individual buffered block. Streamed blobs
/// consume exactly the declared length without allocating it.
pub const MAX_DATA_BLOCK_SIZE: usize = 500 * 1024 * 1024; // 500 MiB

pub(crate) fn parse_blob_size(line: &[u8]) -> io::Result<u64> {
    let size_bytes = line
        .strip_prefix(b"data ")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid data header"))?;
    std::str::from_utf8(size_bytes)
        .ok()
        .map(|s| s.trim())
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid data header"))
}

pub fn parse_data_size_header(line: &[u8]) -> io::Result<usize> {
    let n = parse_blob_size(line)?;
    if n > MAX_DATA_BLOCK_SIZE as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "blob size {} exceeds maximum allowed size {}",
                n, MAX_DATA_BLOCK_SIZE
            ),
        ));
    }
    Ok(n as usize)
}
