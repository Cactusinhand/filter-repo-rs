//! Pure decisions for materialized blobs and their references. Object and
//! exclusion-list lookups belong to the caller, never to the policy.
use std::io;

use crate::message::{
    buffered_replacements, parse_regex_rules, LiteralMatcher, LiteralRule, RegexRule,
};

#[derive(Default)]
pub struct BlobPolicy {
    pub max_size: Option<usize>,
    /// Skip size-only updates, leaving the rewritten first-parent entry intact.
    pub keep_last_small_blob: bool,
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

impl BlobPolicy {
    pub fn new(max_size: Option<usize>) -> Self {
        Self {
            max_size,
            ..Self::default()
        }
    }

    pub fn from_bytes(max_size: Option<usize>, rules: &[u8]) -> io::Result<Self> {
        let mut policy = Self::new(max_size);
        policy.set_replacements(rules)?;
        Ok(policy)
    }

    /// Compile replacement rules without resetting size policy.
    pub fn set_replacements(&mut self, rules: &[u8]) -> io::Result<()> {
        let (literal, pairs) = LiteralMatcher::try_compile_policy(rules)?;
        self.patterns = parse_regex_rules(rules, true)?;
        self.literal = literal;
        self.pairs = pairs;
        Ok(())
    }

    pub fn has_replacements(&self) -> bool {
        !self.pairs.is_empty() || !self.patterns.is_empty()
    }

    /// An inherited file can only be reused if no rule applies. The first
    /// matching rule necessarily matches the original bytes, even in a cascade.
    pub(crate) fn has_match(&self, data: &[u8]) -> bool {
        self.literal.would_change(&self.pairs, data)
            || self.patterns.iter().any(|(regex, ..)| regex.is_match(data))
    }

    /// Ordered literal passes can operate on a bounded window. Glob and
    /// regex rules may inspect the entire value and must remain buffered.
    pub(crate) fn streaming_literals(&self) -> Option<&[LiteralRule]> {
        self.patterns.is_empty().then_some(self.pairs.as_slice())
    }

    pub(crate) fn literal_prefilter(&self) -> Option<&aho_corasick::AhoCorasick> {
        self.literal.automaton()
    }

    pub(crate) fn redactor(&self) -> Option<&aho_corasick::AhoCorasick> {
        self.literal.redactor()
    }

    pub(crate) fn exceeds_limit(&self, size: u64) -> bool {
        self.max_size.is_some_and(|limit| size > limit as u64)
    }

    /// Apply the same ordered literal, regex and glob passes as messages.
    /// On a miss the input is borrowed and no replacement is allocated.
    fn replacements(&self, input: &[u8]) -> io::Result<Option<Vec<u8>>> {
        buffered_replacements(input, &self.literal, &self.pairs, &self.patterns)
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
