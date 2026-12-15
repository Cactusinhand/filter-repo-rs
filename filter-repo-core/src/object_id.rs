//! Full Git object IDs. Abbreviated revisions are resolved separately.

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
