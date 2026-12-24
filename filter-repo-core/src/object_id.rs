//! Full Git object IDs. Abbreviated revisions are resolved separately.
use std::collections::HashSet;
use std::io;

/// Exact deduplication for large object walks. A single-format history
/// allocates only the table matching its binary object width.
#[derive(Default)]
pub struct ObjectIdSet {
    sha1: HashSet<[u8; 20]>,
    sha256: HashSet<[u8; 32]>,
}

impl ObjectIdSet {
    pub fn insert_hex(&mut self, id: &[u8]) -> io::Result<bool> {
        if let Some(key) = parse_sha_bytes::<20>(id) {
            Ok(self.sha1.insert(key))
        } else if let Some(key) = parse_sha_bytes::<32>(id) {
            Ok(self.sha256.insert(key))
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid object ID",
            ))
        }
    }

    pub fn len(&self) -> usize {
        self.sha1.len() + self.sha256.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sha1.is_empty() && self.sha256.is_empty()
    }
}

/// Decode an exact-width hexadecimal object name into its compact binary form.
pub fn parse_sha_bytes<const N: usize>(bytes: &[u8]) -> Option<[u8; N]> {
    if bytes.len() != N.checked_mul(2)? {
        return None;
    }
    let mut out = [0; N];
    for (byte, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        *byte = (hex_val(pair[0])? << 4) | hex_val(pair[1])?;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectFormat {
    Sha1,
    Sha256,
}

impl ObjectFormat {
    pub const fn hex_len(self) -> usize {
        match self {
            Self::Sha1 => 40,
            Self::Sha256 => 64,
        }
    }

    pub fn from_hex(id: &[u8]) -> Option<Self> {
        let format = match id.len() {
            40 => Self::Sha1,
            64 => Self::Sha256,
            _ => return None,
        };
        id.iter().all(u8::is_ascii_hexdigit).then_some(format)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplication_uses_full_binary_ids_and_distinguishes_both_widths() {
        let mut ids = ObjectIdSet::default();
        assert!(ids.is_empty());
        assert!(ids.insert_hex(&[b'a'; 40]).unwrap());
        assert!(!ids.insert_hex(&[b'A'; 40]).unwrap());
        let mut long = [b'a'; 64];
        assert!(ids.insert_hex(&long).unwrap());
        long[63] = b'b';
        assert!(ids.insert_hex(&long).unwrap());
        long[63] = b'z';
        assert!(ids.insert_hex(&long).is_err());
        assert!(ids.insert_hex(&long[..7]).is_err());
        assert_eq!(ids.len(), 3);
    }
}
