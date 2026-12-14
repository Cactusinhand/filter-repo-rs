//! Byte-oriented replacement policies for messages and blob content.
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{self, BufRead};
#[cfg(test)]
use std::io::{Read, Write};

use aho_corasick::AhoCorasick;
use regex::bytes::{Captures, NoExpand, Regex, RegexBuilder};

/// Commit and annotated-tag messages share the same literal and regex rules.
/// The short-hash mapping evolves as the importer assigns object IDs.
#[derive(Default)]
pub(crate) struct MessagePolicy {
    literal: MessageReplacer,
    regex: Option<msg_regex::RegexReplacer>,
}

impl MessagePolicy {
    pub(crate) fn from_bytes(content: &[u8]) -> io::Result<Self> {
        Ok(Self {
            literal: MessageReplacer::from_bytes(content)?,
            regex: msg_regex::RegexReplacer::from_bytes(content)?,
        })
    }

    pub(crate) fn rewrite(&self, data: Vec<u8>, mapper: Option<&ShortHashMapper>) -> Vec<u8> {
        rewrite_message(data, Some(&self.literal), self.regex.as_ref(), mapper)
    }
}

pub(crate) fn rewrite_message(
    mut data: Vec<u8>,
    literal: Option<&MessageReplacer>,
    regex: Option<&msg_regex::RegexReplacer>,
    mapper: Option<&ShortHashMapper>,
) -> Vec<u8> {
    if let Some(rules) = literal {
        data = rules.apply(data);
    }
    if let Some(rules) = regex {
        data = rules.apply_regex(data);
    }
    if let Some(mapper) = mapper {
        data = mapper.rewrite(data);
    }
    data
}

pub fn expand_bytes_template(tpl: &[u8], caps: &Captures) -> Vec<u8> {
    let mut out = Vec::with_capacity(tpl.len() + 16);
    let mut i = 0;
    while i < tpl.len() {
        let b = tpl[i];
        if b == b'$' {
            i += 1;
            if i < tpl.len() {
                let nb = tpl[i];
                if nb == b'$' {
                    out.push(b'$');
                    i += 1;
                    continue;
                }
                let mut num: usize = 0;
                let mut seen = false;
                while i < tpl.len() {
                    let c = tpl[i];
                    if c.is_ascii_digit() {
                        seen = true;
                        num = num * 10 + (c - b'0') as usize;
                        i += 1;
                    } else {
                        break;
                    }
                }
                if seen && num > 0 {
                    if let Some(m) = caps.get(num) {
                        out.extend_from_slice(m.as_bytes());
                    }
                    continue;
                }
                out.push(b'$');
                out.push(nb);
                i += 1;
                continue;
            } else {
                out.push(b'$');
                break;
            }
        } else {
            out.push(b);
            i += 1;
        }
    }
    out
}

const AHO_CORASICK_THRESHOLD: usize = 3;

#[cfg(test)]
pub const STREAMING_THRESHOLD: usize = 1024 * 1024;

#[derive(Clone, Debug, Default)]
pub struct MessageReplacer {
    pub pairs: Vec<(Vec<u8>, Vec<u8>)>,
    ac: Option<AhoCorasick>,
    #[cfg_attr(not(test), allow(dead_code))]
    replacements: Vec<Vec<u8>>,
}

fn split_rule(raw: &[u8]) -> (&[u8], &[u8]) {
    match find_subslice(raw, b"==>") {
        Some(pos) => (&raw[..pos], &raw[pos + 3..]),
        None => (raw, b"***REMOVED***"),
    }
}

impl MessageReplacer {
    pub(crate) fn from_bytes(content: &[u8]) -> io::Result<Self> {
        // Preserve the historical literal pass over every rule, including
        // lines whose prefixes are also recognized by the regex pass.
        let pairs: Vec<_> = content
            .split(|&b| b == b'\n')
            .filter(|raw| !raw.starts_with(b"#"))
            .map(split_rule)
            .filter(|(from, _)| !from.is_empty())
            .map(|(from, to)| (from.to_vec(), to.to_vec()))
            .collect();

        let (ac, replacements) = if pairs.len() >= AHO_CORASICK_THRESHOLD {
            let patterns: Vec<&[u8]> = pairs.iter().map(|(p, _)| p.as_slice()).collect();
            let replacements: Vec<Vec<u8>> = pairs.iter().map(|(_, r)| r.clone()).collect();
            let ac = AhoCorasick::new(&patterns).ok();
            (ac, replacements)
        } else {
            (None, Vec::new())
        };

        Ok(Self {
            pairs,
            ac,
            replacements,
        })
    }

    pub fn apply(&self, data: Vec<u8>) -> Vec<u8> {
        self.apply_with_change(data).0
    }

    fn apply_replacements(&self, data: Vec<u8>) -> Vec<u8> {
        let mut result = data;
        for (from, to) in &self.pairs {
            result = replace_all_bytes(&result, from, to);
        }
        result
    }

    pub fn would_change(&self, data: &[u8]) -> bool {
        if let Some(ref ac) = self.ac {
            return ac.find(data).is_some();
        }
        self.pairs
            .iter()
            .any(|(from, _)| !from.is_empty() && find_subslice(data, from).is_some())
    }

    pub fn apply_with_change(&self, data: Vec<u8>) -> (Vec<u8>, bool) {
        if !self.would_change(&data) {
            return (data, false);
        }
        (self.apply_replacements(data), true)
    }

    #[cfg(test)]
    pub fn supports_streaming(&self) -> bool {
        self.ac.is_some()
    }

    #[cfg(test)]
    pub fn apply_streaming<R: Read, W: Write>(
        &self,
        reader: &mut R,
        writer: &mut W,
    ) -> io::Result<bool> {
        let Some(ref ac) = self.ac else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "streaming not supported for simple byte replacement",
            ));
        };

        let mut changed = false;
        ac.try_stream_replace_all_with(reader, writer, |mat, _matched, wtr| {
            changed = true;
            let idx = mat.pattern().as_usize();
            wtr.write_all(
                self.replacements
                    .get(idx)
                    .expect("replacement index should exist"),
            )
        })?;

        Ok(changed)
    }
}

const MIN_SHORT_HASH_LEN: usize = 7;

const NULL_OID: &[u8] = b"0000000000000000000000000000000000000000";

pub struct ShortHashMapper {
    lookup: HashMap<Vec<u8>, Option<Vec<u8>>>,
    prefix_index: HashMap<Vec<u8>, Vec<Vec<u8>>>,
    cache: RefCell<HashMap<Vec<u8>, Option<Vec<u8>>>>,
    regex: regex::bytes::Regex,
}

impl ShortHashMapper {
    pub(crate) fn from_reader(mut rdr: impl BufRead) -> io::Result<Option<Self>> {
        let mut lookup: HashMap<Vec<u8>, Option<Vec<u8>>> = HashMap::new();
        let mut prefix_index: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
        let mut line = Vec::with_capacity(128);
        let mut has_any = false;
        while rdr.read_until(b'\n', &mut line)? > 0 {
            while line.last().copied() == Some(b'\n') || line.last().copied() == Some(b'\r') {
                line.pop();
            }
            if line.is_empty() {
                line.clear();
                continue;
            }
            let mut parts = line.splitn(2, |&b| b == b' ');
            let old = match parts.next() {
                Some(v) if !v.is_empty() => v,
                _ => {
                    line.clear();
                    continue;
                }
            };
            let new = match parts.next() {
                Some(v) if !v.is_empty() => v,
                _ => {
                    line.clear();
                    continue;
                }
            };
            let old_norm = old.to_ascii_lowercase();
            let new_entry = if new == NULL_OID {
                None
            } else {
                Some(new.to_ascii_lowercase())
            };
            prefix_index
                .entry(old_norm[..MIN_SHORT_HASH_LEN.min(old_norm.len())].to_vec())
                .or_default()
                .push(old_norm.clone());
            lookup.insert(old_norm, new_entry);
            has_any = true;
            line.clear();
        }
        if !has_any {
            return Ok(None);
        }
        let regex = RegexBuilder::new(r"(?i)\b[0-9a-f]{7,40}\b")
            .size_limit(10 << 20)
            .dfa_size_limit(10 << 20)
            .build()
            .map_err(|e| io::Error::other(format!("invalid short-hash regex: {e}")))?;
        Ok(Some(Self {
            lookup,
            prefix_index,
            cache: RefCell::new(HashMap::new()),
            regex,
        }))
    }

    pub fn rewrite(&self, data: Vec<u8>) -> Vec<u8> {
        self.regex
            .replace_all(&data, |caps: &regex::bytes::Captures| {
                let m = caps.get(0).expect("short hash match");
                self.translate(m.as_bytes())
                    .unwrap_or_else(|| m.as_bytes().to_vec())
            })
            .into_owned()
    }

    fn translate(&self, candidate: &[u8]) -> Option<Vec<u8>> {
        if candidate.len() < MIN_SHORT_HASH_LEN {
            return None;
        }
        let key = candidate.to_ascii_lowercase();
        let mut cache = self.cache.borrow_mut();
        if let Some(entry) = cache.get(&key) {
            return entry.clone();
        }
        let resolved = if candidate.len() == 40 {
            self.lookup.get(&key).cloned().flatten()
        } else {
            self.lookup_prefix(&key, candidate.len())
        };
        cache.insert(key, resolved.clone());
        resolved
    }

    pub fn update_mapping(&mut self, old_full: &[u8], new_full: &[u8]) {
        if old_full.is_empty() || new_full.is_empty() {
            return;
        }
        let old_norm = old_full.to_ascii_lowercase();
        let new_norm = new_full.to_ascii_lowercase();
        let prefix_len = MIN_SHORT_HASH_LEN.min(old_norm.len());
        let prefix = old_norm[..prefix_len].to_vec();
        let entry = self.prefix_index.entry(prefix).or_default();
        if !entry.iter().any(|existing| existing == &old_norm) {
            entry.push(old_norm.clone());
        }
        self.lookup.insert(old_norm, Some(new_norm));
        self.cache.borrow_mut().clear();
    }

    fn lookup_prefix(&self, short: &[u8], orig_len: usize) -> Option<Vec<u8>> {
        if short.len() < MIN_SHORT_HASH_LEN {
            return None;
        }
        let key = short[..MIN_SHORT_HASH_LEN].to_vec();
        let entries = self.prefix_index.get(&key)?;
        let mut matches_iter = entries
            .iter()
            .filter(|full| full.len() >= orig_len && &full[..orig_len] == short);
        let full_old = matches_iter.next()?;
        if matches_iter.next().is_some() {
            return None;
        }
        match self.lookup.get(full_old) {
            Some(Some(new_full)) => Some(new_full[..orig_len].to_vec()),
            _ => None,
        }
    }
}

pub fn find_subslice(h: &[u8], n: &[u8]) -> Option<usize> {
    if n.is_empty() {
        return Some(0);
    }
    h.windows(n.len()).position(|w| w == n)
}

pub fn replace_all_bytes(h: &[u8], n: &[u8], r: &[u8]) -> Vec<u8> {
    if n.is_empty() {
        return h.to_vec();
    }
    let mut out = Vec::with_capacity(h.len());
    let mut i = 0;
    while i + n.len() <= h.len() {
        if &h[i..i + n.len()] == n {
            out.extend_from_slice(r);
            i += n.len();
        } else {
            out.push(h[i]);
            i += 1;
        }
    }
    out.extend_from_slice(&h[i..]);
    out
}

const REGEX_SIZE_LIMIT: usize = 10 << 20;
const DFA_SIZE_LIMIT: usize = 10 << 20;
type RegexRule = (Regex, Vec<u8>, bool);

/// Blob globs are unanchored and treat dollar signs literally in replacements.
fn glob_pattern(glob: &str) -> String {
    let mut pattern = String::with_capacity(glob.len() + 8);
    for ch in glob.chars() {
        match ch {
            '*' => pattern.push_str(".*"),
            '?' => pattern.push('.'),
            '.' | '+' | '(' | ')' | '|' | '{' | '}' | '[' | ']' | '^' | '$' | '\\' => {
                pattern.push('\\');
                pattern.push(ch);
            }
            _ => pattern.push(ch),
        }
    }
    pattern
}

fn parse_regex_rules(content: &[u8], allow_globs: bool) -> io::Result<Vec<RegexRule>> {
    let mut rules = Vec::new();
    for (index, raw) in content.split(|&b| b == b'\n').enumerate() {
        let (rule, glob) = if let Some(rest) = raw.strip_prefix(b"regex:") {
            (rest, false)
        } else if let Some(rest) = raw.strip_prefix(b"glob:").filter(|_| allow_globs) {
            (rest, true)
        } else {
            continue;
        };
        let (pattern, replacement) = split_rule(rule);
        let pattern = std::str::from_utf8(pattern).map_err(|e| {
            let kind = if glob { "glob" } else { "regex" };
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid UTF-8 in {kind} rule: {e}"),
            )
        })?;
        let pattern = if glob {
            Cow::Owned(glob_pattern(pattern))
        } else {
            Cow::Borrowed(pattern)
        };
        let regex = RegexBuilder::new(&pattern)
            .size_limit(REGEX_SIZE_LIMIT)
            .dfa_size_limit(DFA_SIZE_LIMIT)
            .build()
            .map_err(|_| {
                // Rules may contain sensitive literals. Never include the pattern itself.
                let kind = if glob {
                    "glob-derived regex"
                } else {
                    "regex pattern"
                };
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid {kind} on line {}", index + 1),
                )
            })?;
        let expand = !glob && replacement.contains(&b'$');
        rules.push((regex, replacement.to_vec(), expand));
    }
    Ok(rules)
}

fn apply_regex_rules(rules: &[RegexRule], mut data: Vec<u8>) -> (Vec<u8>, bool) {
    let mut changed = false;
    for (regex, replacement, expand) in rules {
        let result = if *expand {
            regex.replace_all(&data, |caps: &Captures| {
                expand_bytes_template(replacement, caps)
            })
        } else {
            regex.replace_all(&data, NoExpand(replacement))
        };
        // replace_all borrows the input on a miss. A match counts even if
        // the replacement is byte-identical to the original.
        if let Cow::Owned(bytes) = result {
            changed = true;
            data = bytes;
        }
    }
    (data, changed)
}

pub mod blob_regex {
    use super::*;

    #[derive(Clone, Debug, Default)]
    pub struct RegexReplacer {
        pub rules: Vec<(Regex, Vec<u8>, bool)>,
    }

    impl RegexReplacer {
        pub(crate) fn from_bytes(content: &[u8]) -> io::Result<Option<Self>> {
            let rules = parse_regex_rules(content, true)?;
            Ok((!rules.is_empty()).then_some(Self { rules }))
        }

        #[cfg(test)]
        pub fn apply_regex(&self, data: Vec<u8>) -> Vec<u8> {
            self.apply_regex_with_change(data).0
        }

        pub fn apply_regex_with_change(&self, data: Vec<u8>) -> (Vec<u8>, bool) {
            apply_regex_rules(&self.rules, data)
        }
    }
}

pub mod msg_regex {
    use super::*;

    #[derive(Clone, Debug, Default)]
    pub struct RegexReplacer {
        pub rules: Vec<(Regex, Vec<u8>, bool)>,
    }

    impl RegexReplacer {
        pub(crate) fn from_bytes(content: &[u8]) -> io::Result<Option<Self>> {
            let rules = parse_regex_rules(content, false)?;
            Ok((!rules.is_empty()).then_some(Self { rules }))
        }

        pub fn apply_regex(&self, data: Vec<u8>) -> Vec<u8> {
            apply_regex_rules(&self.rules, data).0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex40(ch: u8) -> Vec<u8> {
        vec![ch; 40]
    }

    #[test]
    fn message_replacer_parses_rules_and_applies_defaults() {
        let replacer = MessageReplacer::from_bytes(b"# comment\nFOO==>BAR\nBAZ\n==>IGNORED\n\n")
            .expect("parse rules");
        assert_eq!(replacer.pairs.len(), 2);
        assert_eq!(replacer.pairs[0], (b"FOO".to_vec(), b"BAR".to_vec()));
        assert_eq!(
            replacer.pairs[1],
            (b"BAZ".to_vec(), b"***REMOVED***".to_vec())
        );

        let out = replacer.apply(b"FOO + BAZ".to_vec());
        assert_eq!(out, b"BAR + ***REMOVED***".to_vec());
    }

    #[test]
    fn replace_all_bytes_handles_empty_and_multiple_matches() {
        assert_eq!(replace_all_bytes(b"abcdef", b"", b"X"), b"abcdef".to_vec());
        assert_eq!(
            replace_all_bytes(b"foo foo foo", b"foo", b"bar"),
            b"bar bar bar".to_vec()
        );
    }

    #[test]
    fn message_replacer_aho_corasick_preserves_non_utf8_bytes_without_match() {
        let replacer = MessageReplacer::from_bytes(b"foo==>bar\nbaz==>qux\nhello==>world\n")
            .expect("parse rules");
        assert!(
            replacer.supports_streaming(),
            "3+ rules should enable aho-corasick path"
        );

        let input = vec![0xff, 0x00, 0xfe, b'A', 0x80, b'B', b'C'];
        let out = replacer.apply(input.clone());
        assert_eq!(out, input, "non-utf8 bytes should remain byte-identical");
    }

    #[test]
    fn message_replacer_streaming_matches_across_chunk_boundary() {
        const CHUNK_SIZE: usize = 64 * 1024;
        let replacer = MessageReplacer::from_bytes(b"ABCDE==>Z\nunused1==>u\nunused2==>v\n")
            .expect("parse rules");
        assert!(
            replacer.supports_streaming(),
            "3+ rules should enable aho-corasick path"
        );

        let mut input = vec![b'x'; CHUNK_SIZE - 2];
        input.extend_from_slice(b"ABCDE-end");
        let mut reader = std::io::Cursor::new(input);
        let mut out = Vec::new();

        let changed = replacer
            .apply_streaming(&mut reader, &mut out)
            .expect("streaming replacement should succeed");
        assert!(
            changed,
            "cross-chunk replacement should mark content as changed"
        );

        let mut expected = vec![b'x'; CHUNK_SIZE - 2];
        expected.extend_from_slice(b"Z-end");
        assert_eq!(
            out, expected,
            "pattern split across read boundary should still be replaced"
        );
    }

    #[test]
    fn message_replacer_apply_preserves_rule_order_cascades() {
        let replacer =
            MessageReplacer::from_bytes(b"a==>b\nb==>c\nunused==>x\n").expect("parse rules");
        assert!(replacer.supports_streaming());

        let out = replacer.apply(b"a".to_vec());
        assert_eq!(out, b"c".to_vec());
    }

    #[test]
    fn short_hash_mapper_ignores_empty_and_malformed_maps() {
        assert!(ShortHashMapper::from_reader(&b"\nnot-a-pair\n"[..])
            .expect("empty map should not fail")
            .is_none());
    }

    #[test]
    fn short_hash_mapper_rewrites_full_and_unique_short_hashes() {
        let old_a = hex40(b'a');
        let new_b = hex40(b'b');
        let old_c = hex40(b'c');
        let map = format!(
            "{} {}\n{} {}\n",
            String::from_utf8_lossy(&old_a),
            String::from_utf8_lossy(&new_b),
            String::from_utf8_lossy(&old_c),
            String::from_utf8_lossy(NULL_OID),
        );
        let mapper = ShortHashMapper::from_reader(map.as_bytes())
            .expect("load map")
            .expect("mapper should exist");

        let input = format!(
            "full={} short={} removed={}",
            String::from_utf8_lossy(&old_a),
            String::from_utf8_lossy(&old_a[..7]),
            String::from_utf8_lossy(&old_c[..7]),
        );
        let out = mapper.rewrite(input.into_bytes());
        let out = String::from_utf8(out).expect("utf8 output");
        let new_b_full = String::from_utf8_lossy(&new_b);
        let new_b_short = String::from_utf8_lossy(&new_b[..7]);
        let old_c_short = String::from_utf8_lossy(&old_c[..7]);
        assert!(out.contains(new_b_full.as_ref()));
        assert!(out.contains(new_b_short.as_ref()));
        assert!(
            out.contains(old_c_short.as_ref()),
            "null target should remain unchanged"
        );
    }

    #[test]
    fn short_hash_mapper_keeps_ambiguous_prefix_and_updates_cache() {
        let old1 = b"1111111aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_vec();
        let old2 = b"1111111bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_vec();
        let new1 = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_vec();
        let new2 = b"cccccccccccccccccccccccccccccccccccccccc".to_vec();
        let map = format!(
            "{} {}\n{} {}\n",
            String::from_utf8_lossy(&old1),
            String::from_utf8_lossy(&new1),
            String::from_utf8_lossy(&old2),
            String::from_utf8_lossy(&new2),
        );
        let mut mapper = ShortHashMapper::from_reader(map.as_bytes())
            .expect("load mapper")
            .expect("mapper should exist");

        let ambiguous = mapper.rewrite(b"1111111".to_vec());
        assert_eq!(ambiguous, b"1111111".to_vec());

        let old_unique = b"2222222aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_vec();
        let first_new = b"dddddddddddddddddddddddddddddddddddddddd".to_vec();
        let second_new = b"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".to_vec();
        mapper.update_mapping(&old_unique, &first_new);
        let first = mapper.rewrite(b"2222222".to_vec());
        assert_eq!(first, b"ddddddd".to_vec());

        mapper.update_mapping(&old_unique, &second_new);
        let second = mapper.rewrite(b"2222222".to_vec());
        assert_eq!(second, b"eeeeeee".to_vec());
    }

    #[test]
    fn blob_regex_parses_rules_and_expands_templates() {
        let replacer = blob_regex::RegexReplacer::from_bytes(
            b"regex:(foo)(bar)==>$2-$1\n\
glob:sec*et==>REDACTED\n\
glob:cash$==>$100\n",
        )
        .expect("parse blob regex rules")
        .expect("rules should exist");
        let out = replacer.apply_regex(b"foobar secret cash$".to_vec());
        assert_eq!(out, b"bar-foo REDACTED $100".to_vec());
    }

    #[test]
    fn blob_regex_ignores_non_regex_lines_and_reports_invalid_input() {
        assert!(blob_regex::RegexReplacer::from_bytes(b"FOO==>BAR\n")
            .expect("parse should succeed")
            .is_none());

        let err =
            blob_regex::RegexReplacer::from_bytes(b"regex:\xFF==>x\n").expect_err("invalid utf8");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn msg_regex_expands_captures_literal_dollar_and_trailing_dollar() {
        let replacer = msg_regex::RegexReplacer::from_bytes(
            b"regex:(ID)-(\\d+)==>$1:$2:$$:$x\nregex:foo==>bar$\n",
        )
        .expect("parse msg regex rules")
        .expect("rules should exist");
        let out = replacer.apply_regex(b"ID-42 and foo".to_vec());
        assert_eq!(out, b"ID:42:$:$x and bar$".to_vec());
    }

    #[test]
    fn msg_regex_returns_none_without_regex_rules() {
        assert!(
            msg_regex::RegexReplacer::from_bytes(b"glob:foo==>bar\nFOO==>BAR\n")
                .expect("parse should succeed")
                .is_none()
        );
    }

    #[test]
    fn message_policy_applies_literals_then_backreferences_then_live_hashes() {
        let policy =
            MessagePolicy::from_bytes(b"issue==>id:aaaaaaa\nregex:id:([a-f]+)==>commit $1\n")
                .unwrap();
        let mut mapper = ShortHashMapper::from_reader(
            &b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n"
                [..],
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            policy.rewrite(b"\xffissue".to_vec(), Some(&mapper)),
            b"\xffcommit bbbbbbb"
        );
        mapper.update_mapping(&hex40(b'a'), &hex40(b'c'));
        assert_eq!(
            policy.rewrite(b"issue".to_vec(), Some(&mapper)),
            b"commit ccccccc"
        );
    }

    #[test]
    fn prefixed_lines_still_participate_in_the_literal_pass() {
        let policy = MessagePolicy::from_bytes(b"regex:foo==>bar\nglob:ab*==>x\n").unwrap();
        assert_eq!(
            policy.rewrite(b"regex:foo foo glob:ab* abc".to_vec(), None),
            b"bar bar x abc"
        );
    }

    #[test]
    fn invalid_regex_reports_original_line_without_the_pattern() {
        let rules = b"# comment\n\nliteral==>ok\nregex:private[\n";
        for err in [
            msg_regex::RegexReplacer::from_bytes(rules).unwrap_err(),
            blob_regex::RegexReplacer::from_bytes(rules).unwrap_err(),
        ] {
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(err.to_string(), "invalid regex pattern on line 4");
        }
    }

    #[test]
    fn blob_regex_counts_identical_replacements_but_not_misses() {
        let rules = blob_regex::RegexReplacer::from_bytes(b"regex:(xyz)==>$1\n")
            .unwrap()
            .unwrap();
        assert_eq!(
            rules.apply_regex_with_change(b"xyz".to_vec()),
            (b"xyz".to_vec(), true)
        );
        assert_eq!(
            rules.apply_regex_with_change(b"abc".to_vec()),
            (b"abc".to_vec(), false)
        );
    }
}
