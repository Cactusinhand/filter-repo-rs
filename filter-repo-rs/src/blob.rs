//! Pure decisions for materialized blobs and their references. Object and
//! exclusion-list lookups belong to the caller, never to the policy.
use std::io;

use crate::message::{blob_regex::RegexReplacer, MessageReplacer};

#[derive(Default)]
pub(crate) struct BlobPolicy {
    pub max_size: Option<usize>,
    literal: MessageReplacer,
    patterns: Option<RegexReplacer>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Suppression {
    Size,
    Id,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BlobRewrite {
    Drop(Suppression),
    Keep { data: Vec<u8>, modified: bool },
}

impl BlobPolicy {
    pub(crate) fn new(max_size: Option<usize>) -> Self {
        Self {
            max_size,
            ..Self::default()
        }
    }

    pub(crate) fn from_bytes(max_size: Option<usize>, rules: &[u8]) -> io::Result<Self> {
        Ok(Self {
            max_size,
            literal: MessageReplacer::from_bytes(rules)?,
            patterns: RegexReplacer::from_bytes(rules)?,
        })
    }

    pub(crate) fn exceeds_limit(&self, size: usize) -> bool {
        self.max_size.is_some_and(|limit| size > limit)
    }

    /// Match against the original size and ID before doing replacements. If
    /// both apply to a materialized blob, the size limit takes precedence.
    pub(crate) fn rewrite(&self, data: Vec<u8>, excluded: bool) -> BlobRewrite {
        if self.exceeds_limit(data.len()) {
            return BlobRewrite::Drop(Suppression::Size);
        }
        if excluded {
            return BlobRewrite::Drop(Suppression::Id);
        }
        let (data, modified) = self.literal.apply_with_change(data);
        let Some(patterns) = &self.patterns else {
            return BlobRewrite::Keep { data, modified };
        };
        let (data, matched) = patterns.apply_regex_with_change(data);
        BlobRewrite::Keep {
            data,
            modified: modified || matched,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_uses_original_length_and_precedes_id_and_replacement_rules() {
        let policy = BlobPolicy::from_bytes(Some(3), b"x==>long\n").unwrap();
        assert_eq!(
            policy.rewrite(b"x\0x".to_vec(), false),
            BlobRewrite::Keep {
                data: b"long\0long".to_vec(),
                modified: true
            },
        );
        assert_eq!(
            policy.rewrite(b"xxxx".to_vec(), true),
            BlobRewrite::Drop(Suppression::Size),
        );
        assert_eq!(
            policy.rewrite(b"x".to_vec(), true),
            BlobRewrite::Drop(Suppression::Id),
        );
    }

    #[test]
    fn literals_feed_patterns_in_order_and_preserve_arbitrary_bytes() {
        let policy =
            BlobPolicy::from_bytes(None, b"X==>abc\nregex:a(b)c==>Z$1\nglob:kk?==>k$\n").unwrap();
        assert_eq!(
            policy.rewrite(b"\xffX\0kkX".to_vec(), false),
            BlobRewrite::Keep {
                data: b"\xffZb\0k$b".to_vec(),
                modified: true
            }
        );
        assert_eq!(
            policy.rewrite(b"missing".to_vec(), false),
            BlobRewrite::Keep {
                data: b"missing".to_vec(),
                modified: false
            }
        );
    }
}
