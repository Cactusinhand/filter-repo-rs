//! File-based compatibility API. All matching and parsing is in the engine.
use std::fs;
use std::io;
use std::path::Path;

use filter_repo_core::message::{self, LiteralMatcher, LiteralRule};
pub use filter_repo_core::message::{expand_bytes_template, find_subslice, replace_all_bytes};

#[derive(Clone, Debug, Default)]
pub struct MessageReplacer {
    pub pairs: Vec<LiteralRule>,
    matcher: LiteralMatcher,
}

impl MessageReplacer {
    pub fn from_file(path: &Path) -> io::Result<Self> {
        let (matcher, pairs) = LiteralMatcher::try_compile(&fs::read(path)?)?;
        Ok(Self { pairs, matcher })
    }

    pub(crate) fn parts(&self) -> (&LiteralMatcher, &[LiteralRule]) {
        (&self.matcher, &self.pairs)
    }

    pub fn apply(&self, data: Vec<u8>) -> Vec<u8> {
        self.apply_with_change(data).0
    }

    pub fn would_change(&self, data: &[u8]) -> bool {
        self.matcher.would_change(&self.pairs, data)
    }

    pub fn apply_with_change(&self, data: Vec<u8>) -> (Vec<u8>, bool) {
        self.matcher.apply_with_change(&self.pairs, data)
    }
}

pub struct ShortHashMapper(pub(crate) message::ShortHashMapper);

impl ShortHashMapper {
    pub fn from_debug_dir(dir: &Path) -> io::Result<Option<Self>> {
        Ok(crate::artifacts::load_previous_map(dir)?.map(Self))
    }

    pub fn rewrite(&self, data: Vec<u8>) -> Vec<u8> {
        self.0.rewrite(data)
    }

    pub fn update_mapping(&mut self, old_full: &[u8], new_full: &[u8]) {
        self.0.update_mapping(old_full, new_full)
    }
}

pub mod blob_regex {
    use super::*;

    #[derive(Clone, Debug, Default)]
    pub struct RegexReplacer {
        pub rules: Vec<message::RegexRule>,
    }

    impl RegexReplacer {
        pub fn from_file(path: &Path) -> io::Result<Option<Self>> {
            let rules = message::parse_regex_rules(&fs::read(path)?, true)?;
            Ok((!rules.is_empty()).then_some(Self { rules }))
        }

        pub fn apply_regex_with_change(&self, data: Vec<u8>) -> (Vec<u8>, bool) {
            message::apply_regex_rules(&self.rules, data)
        }
    }
}

pub mod msg_regex {
    use super::*;

    #[derive(Clone, Debug, Default)]
    pub struct RegexReplacer {
        pub rules: Vec<message::RegexRule>,
    }

    impl RegexReplacer {
        pub fn from_file(path: &Path) -> io::Result<Option<Self>> {
            let rules = message::parse_regex_rules(&fs::read(path)?, false)?;
            Ok((!rules.is_empty()).then_some(Self { rules }))
        }

        pub fn apply_regex(&self, data: Vec<u8>) -> Vec<u8> {
            message::apply_regex_rules(&self.rules, data).0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prior_map_is_optional_but_other_read_errors_are_propagated() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ShortHashMapper::from_debug_dir(dir.path())
            .unwrap()
            .is_none());
        fs::create_dir(dir.path().join("commit-map")).unwrap();
        assert!(ShortHashMapper::from_debug_dir(dir.path()).is_err());
    }
}
