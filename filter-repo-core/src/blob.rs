//! Pure decisions for materialized blobs and their references. Object and
//! exclusion-list lookups belong to the caller, never to the policy.
use std::io::{self, Write};

use crate::limits::MAX_DATA_BLOCK_SIZE;
use crate::message::{
    expand_bytes_template_into, find_subslice, parse_regex_rules, LiteralMatcher, LiteralRule,
    RegexRule,
};

#[derive(Default)]
pub struct BlobPolicy {
    pub max_size: Option<usize>,
    literal: LiteralMatcher,
    pairs: Vec<LiteralRule>,
    patterns: Vec<RegexRule>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Suppression {
    Size,
    Id,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BlobRewrite<T = Vec<u8>> {
    Drop(Suppression),
    Keep { data: T, modified: bool },
}

/// A small input may expand far beyond the input limit. Enforce the same
/// ceiling on each buffered pass, including individual capture expansions.
struct BoundedBytes(Vec<u8>);

impl Write for BoundedBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_DATA_BLOCK_SIZE - self.0.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "blob replacement exceeds the 500 MiB buffer limit",
            ));
        }
        let required = self.0.len() + bytes.len();
        if required > self.0.capacity() {
            let capacity = required
                .max(self.0.capacity().saturating_mul(2))
                .min(MAX_DATA_BLOCK_SIZE);
            self.0
                .try_reserve_exact(capacity - self.0.len())
                .map_err(io::Error::other)?;
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl BlobPolicy {
    pub fn new(max_size: Option<usize>) -> Self {
        Self {
            max_size,
            ..Self::default()
        }
    }

    pub fn from_bytes(max_size: Option<usize>, rules: &[u8]) -> io::Result<Self> {
        let (literal, pairs) = LiteralMatcher::compile(rules);
        Ok(Self {
            max_size,
            literal,
            pairs,
            patterns: parse_regex_rules(rules, true)?,
        })
    }

    pub fn has_replacements(&self) -> bool {
        !self.pairs.is_empty() || !self.patterns.is_empty()
    }

    /// Ordered literal passes can operate on a bounded window. Glob and
    /// regex rules may inspect the entire value and must remain buffered.
    pub(crate) fn streaming_literals(&self) -> Option<&[LiteralRule]> {
        self.patterns.is_empty().then_some(self.pairs.as_slice())
    }

    pub(crate) fn literal_prefilter(&self) -> Option<&aho_corasick::AhoCorasick> {
        self.literal.automaton()
    }

    pub(crate) fn exceeds_limit(&self, size: u64) -> bool {
        self.max_size.is_some_and(|limit| size > limit as u64)
    }

    /// Apply the same ordered literal, regex and glob passes as messages.
    /// On a miss the input is borrowed and no replacement is allocated.
    fn replacements(&self, input: &[u8]) -> io::Result<Option<Vec<u8>>> {
        if input.len() > MAX_DATA_BLOCK_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "blob exceeds the 500 MiB buffer limit",
            ));
        }
        let mut result: Option<Vec<u8>> = None;
        if self.literal.would_change(&self.pairs, input) {
            for (from, to) in &self.pairs {
                let mut rest = result.as_deref().unwrap_or(input);
                let mut out = BoundedBytes(Vec::new());
                let mut matched = false;
                while let Some(offset) = find_subslice(rest, from) {
                    matched = true;
                    out.write_all(&rest[..offset])?;
                    out.write_all(to)?;
                    rest = &rest[offset + from.len()..];
                }
                if matched {
                    out.write_all(rest)?;
                    result = Some(out.0);
                }
            }
        }
        for (regex, replacement, expand) in &self.patterns {
            let bytes = result.as_deref().unwrap_or(input);
            let mut out = BoundedBytes(Vec::new());
            let mut end = None;
            for caps in regex.captures_iter(bytes) {
                let hit = caps.get(0).expect("whole match");
                out.write_all(&bytes[end.unwrap_or(0)..hit.start()])?;
                if *expand {
                    expand_bytes_template_into(replacement, &caps, &mut out)?;
                } else {
                    out.write_all(replacement)?;
                }
                end = Some(hit.end());
            }
            if let Some(end) = end {
                out.write_all(&bytes[end..])?;
                result = Some(out.0);
            }
        }
        Ok(result)
    }

    /// Match against the original size and ID before doing replacements.
    pub(crate) fn rewrite(&self, data: Vec<u8>, excluded: bool) -> io::Result<BlobRewrite> {
        if self.exceeds_limit(data.len() as u64) {
            return Ok(BlobRewrite::Drop(Suppression::Size));
        }
        if excluded {
            return Ok(BlobRewrite::Drop(Suppression::Id));
        }
        let result = self.replacements(&data)?;
        Ok(BlobRewrite::Keep {
            modified: result.is_some(),
            data: result.unwrap_or(data),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_rules_use_the_final_bytes_of_ordered_passes() {
        let empty = BlobPolicy::from_bytes(None, b"# comment\n").unwrap();
        assert!(!empty.has_replacements());
        let literal = BlobPolicy::from_bytes(None, b"x==>y\ny==>x\n").unwrap();
        assert!(literal.has_replacements());
        assert_eq!(literal.replacements(b"x").unwrap(), Some(b"x".to_vec()));
        assert_eq!(
            literal.replacements(b"\xffy").unwrap(),
            Some(b"\xffx".to_vec())
        );
        let regex = BlobPolicy::from_bytes(None, b"regex:a(b)c==>$$$1\n").unwrap();
        assert_eq!(regex.replacements(b"abc").unwrap(), Some(b"$b".to_vec()));
    }

    #[test]
    fn limit_uses_original_length_and_precedes_id_and_replacement_rules() {
        let policy = BlobPolicy::from_bytes(Some(3), b"x==>long\n").unwrap();
        assert_eq!(
            policy.rewrite(b"x\0x".to_vec(), false).unwrap(),
            BlobRewrite::Keep {
                data: b"long\0long".to_vec(),
                modified: true
            },
        );
        assert_eq!(
            policy.rewrite(b"xxxx".to_vec(), true).unwrap(),
            BlobRewrite::Drop(Suppression::Size),
        );
        assert_eq!(
            policy.rewrite(b"x".to_vec(), true).unwrap(),
            BlobRewrite::Drop(Suppression::Id),
        );
    }

    #[test]
    fn literals_feed_patterns_in_order_and_preserve_arbitrary_bytes() {
        let policy =
            BlobPolicy::from_bytes(None, b"X==>abc\nregex:a(b)c==>Z$1\nglob:kk?==>k$\n").unwrap();
        assert_eq!(
            policy.rewrite(b"\xffX\0kkX".to_vec(), false).unwrap(),
            BlobRewrite::Keep {
                data: b"\xffZb\0k$b".to_vec(),
                modified: true
            }
        );
        assert_eq!(
            policy.rewrite(b"missing".to_vec(), false).unwrap(),
            BlobRewrite::Keep {
                data: b"missing".to_vec(),
                modified: false
            }
        );
    }
}
