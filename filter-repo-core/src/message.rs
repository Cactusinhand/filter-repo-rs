//! Byte-oriented replacement policies for messages and blob content.
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io::{self, BufRead};
#[cfg(test)]
use std::io::{Read, Write};
use std::ops::Bound::{Included, Unbounded};

use aho_corasick::AhoCorasick;
use regex::bytes::{Captures, NoExpand, Regex, RegexBuilder};

use crate::object_id::ObjectFormat;

/// Commit and annotated-tag messages share the same literal and regex rules.
/// The short-hash mapping evolves as the importer assigns object IDs.
#[derive(Default)]
pub struct MessagePolicy {
    literal: MessageReplacer,
    regex: Vec<RegexRule>,
}

impl MessagePolicy {
    pub fn from_bytes(content: &[u8]) -> io::Result<Self> {
        Ok(Self {
            literal: MessageReplacer::from_bytes(content),
            regex: parse_regex_rules(content, false)?,
        })
    }

    pub(crate) fn rewrite(&self, data: Vec<u8>, mapper: Option<&ShortHashMapper>) -> Vec<u8> {
        rewrite_message(
            data,
            Some((&self.literal.matcher, &self.literal.pairs)),
            &self.regex,
            mapper,
        )
    }
}

/// Run the same ordered passes for parsed policies and legacy rule fields.
pub fn rewrite_message(
    mut data: Vec<u8>,
    literal: Option<(&LiteralMatcher, &[LiteralRule])>,
    regex: &[RegexRule],
    mapper: Option<&ShortHashMapper>,
) -> Vec<u8> {
    if let Some((matcher, rules)) = literal {
        data = matcher.apply_with_change(rules, data).0;
    }
    data = apply_regex_rules(regex, data).0;
    if let Some(mapper) = mapper {
        data = mapper.rewrite(data);
    }
    data
}

pub fn expand_bytes_template(tpl: &[u8], caps: &Captures) -> Vec<u8> {
    let mut out = Vec::with_capacity(tpl.len() + 16);
    expand_bytes_template_into(tpl, caps, &mut out).expect("writing to a Vec cannot fail");
    out
}

/// Share capture semantics with byte-limited blob output. A captured range
/// can be repeated many times, so callers must be able to stop mid-template.
pub(crate) fn expand_bytes_template_into(
    tpl: &[u8],
    caps: &Captures,
    out: &mut impl std::io::Write,
) -> io::Result<()> {
    let mut i = 0;
    while i < tpl.len() {
        let b = tpl[i];
        if b == b'$' {
            i += 1;
            if i < tpl.len() {
                let nb = tpl[i];
                if nb == b'$' {
                    out.write_all(b"$")?;
                    i += 1;
                    continue;
                }
                let mut num: usize = 0;
                let mut seen = false;
                while i < tpl.len() {
                    let c = tpl[i];
                    if c.is_ascii_digit() {
                        seen = true;
                        num = num.saturating_mul(10).saturating_add((c - b'0') as usize);
                        i += 1;
                    } else {
                        break;
                    }
                }
                if seen && num > 0 {
                    if let Some(m) = caps.get(num) {
                        out.write_all(m.as_bytes())?;
                    }
                    continue;
                }
                out.write_all(b"$")?;
                out.write_all(&[nb])?;
                i += 1;
                continue;
            } else {
                out.write_all(b"$")?;
                break;
            }
        } else {
            out.write_all(&[b])?;
            i += 1;
        }
    }
    Ok(())
}

const AHO_CORASICK_THRESHOLD: usize = 3;

pub type LiteralRule = (Vec<u8>, Vec<u8>);

/// The compatibility façade owns its public pairs field. Keep the search
/// index separate so both callers can use the same rules without cloning.
#[derive(Clone, Debug, Default)]
pub struct LiteralMatcher {
    ac: Option<AhoCorasick>,
}

#[derive(Default)]
pub(crate) struct MessageReplacer {
    pairs: Vec<LiteralRule>,
    matcher: LiteralMatcher,
}

fn split_rule(raw: &[u8]) -> (&[u8], &[u8]) {
    match find_subslice(raw, b"==>") {
        Some(pos) => (&raw[..pos], &raw[pos + 3..]),
        None => (raw, b"***REMOVED***"),
    }
}

impl LiteralMatcher {
    pub fn compile(content: &[u8]) -> (Self, Vec<LiteralRule>) {
        // Preserve the historical literal pass over every rule, including
        // lines whose prefixes are also recognized by the regex pass.
        let pairs: Vec<_> = content
            .split(|&b| b == b'\n')
            .filter(|raw| !raw.starts_with(b"#"))
            .map(split_rule)
            .filter(|(from, _)| !from.is_empty())
            .map(|(from, to)| (from.to_vec(), to.to_vec()))
            .collect();

        let ac = if pairs.len() >= AHO_CORASICK_THRESHOLD {
            AhoCorasick::new(pairs.iter().map(|(pattern, _)| pattern)).ok()
        } else {
            None
        };
        (Self { ac }, pairs)
    }

    pub(crate) fn automaton(&self) -> Option<&AhoCorasick> {
        self.ac.as_ref()
    }

    pub fn would_change(&self, pairs: &[LiteralRule], data: &[u8]) -> bool {
        if let Some(ac) = &self.ac {
            return ac.find(data).is_some();
        }
        pairs
            .iter()
            .any(|(from, _)| !from.is_empty() && find_subslice(data, from).is_some())
    }

    pub fn apply_with_change(&self, pairs: &[LiteralRule], mut data: Vec<u8>) -> (Vec<u8>, bool) {
        if !self.would_change(pairs, &data) {
            return (data, false);
        }
        for (from, to) in pairs {
            data = replace_all_bytes(&data, from, to);
        }
        (data, true)
    }
}

impl MessageReplacer {
    pub(crate) fn from_bytes(content: &[u8]) -> Self {
        let (matcher, pairs) = LiteralMatcher::compile(content);
        Self { pairs, matcher }
    }

    #[cfg(test)]
    pub(crate) fn apply_with_change(&self, data: Vec<u8>) -> (Vec<u8>, bool) {
        self.matcher.apply_with_change(&self.pairs, data)
    }

    #[cfg(test)]
    fn apply(&self, data: Vec<u8>) -> Vec<u8> {
        self.apply_with_change(data).0
    }

    #[cfg(test)]
    pub fn supports_streaming(&self) -> bool {
        self.matcher.ac.is_some()
    }

    #[cfg(test)]
    pub fn apply_streaming<R: Read, W: Write>(
        &self,
        reader: &mut R,
        writer: &mut W,
    ) -> io::Result<bool> {
        let Some(ref ac) = self.matcher.ac else {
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
                self.pairs
                    .get(idx)
                    .map(|(_, replacement)| replacement.as_slice())
                    .expect("replacement index should exist"),
            )
        })?;

        Ok(changed)
    }
}

const MIN_SHORT_HASH_LEN: usize = 7;

// Old maps may pair different object formats. Both fields must still be
// complete IDs so malformed records cannot shadow genuine prefixes.
fn valid_mapping(old: &[u8], new: &[u8]) -> bool {
    ObjectFormat::from_hex(old).is_some() && ObjectFormat::from_hex(new).is_some()
}

enum Target {
    Pruned,
    Known(Box<[u8]>),
    Pending(u32),
}

impl Target {
    fn known(new: &[u8]) -> Self {
        if new.iter().all(|&byte| byte == b'0') {
            Self::Pruned
        } else {
            Self::Known(new.to_ascii_lowercase().into_boxed_slice())
        }
    }
}

/// An ordered index handles both exact IDs and abbreviations. A prefix lookup
/// needs at most two adjacent entries, with no second copy of every key.
pub struct ShortHashMapper {
    lookup: BTreeMap<Box<[u8]>, RefCell<Target>>,
    regex: Regex,
}

impl ShortHashMapper {
    pub fn from_reader(mut rdr: impl BufRead) -> io::Result<Option<Self>> {
        let mut lookup = BTreeMap::new();
        let mut line = Vec::with_capacity(2 * ObjectFormat::Sha256.hex_len() + 3);
        while rdr.read_until(b'\n', &mut line)? > 0 {
            while matches!(line.last(), Some(b'\n' | b'\r')) {
                line.pop();
            }
            let mut parts = line.splitn(2, |&b| b == b' ');
            if let (Some(old), Some(new)) = (parts.next(), parts.next()) {
                if valid_mapping(old, new) {
                    lookup.insert(
                        old.to_ascii_lowercase().into_boxed_slice(),
                        RefCell::new(Target::known(new)),
                    );
                }
            }
            line.clear();
        }
        if lookup.is_empty() {
            return Ok(None);
        }
        let max_len = ObjectFormat::Sha256.hex_len();
        let pattern = format!(r"(?i)\b[0-9a-f]{{{MIN_SHORT_HASH_LEN},{max_len}}}\b");
        let regex = RegexBuilder::new(&pattern)
            .size_limit(10 << 20)
            .dfa_size_limit(10 << 20)
            .build()
            .map_err(|e| io::Error::other(format!("invalid short-hash regex: {e}")))?;
        Ok(Some(Self { lookup, regex }))
    }

    pub fn update_mapping(&mut self, old_full: &[u8], new_full: &[u8]) {
        if valid_mapping(old_full, new_full) {
            self.insert(old_full, Target::known(new_full));
        }
    }

    pub(crate) fn register_mark(&mut self, old: &[u8], mark: u32) {
        if ObjectFormat::from_hex(old).is_some() {
            // Supersede even a previously cached or pruned destination. Never
            // ask for the new object ID until it is actually referenced.
            self.insert(old, Target::Pending(mark));
        }
    }

    fn insert(&mut self, old: &[u8], target: Target) {
        self.lookup.insert(
            old.to_ascii_lowercase().into_boxed_slice(),
            RefCell::new(target),
        );
    }

    pub fn rewrite(&self, data: Vec<u8>) -> Vec<u8> {
        let Ok(out) = self.replace(data, |_, _| Ok::<_, Infallible>(None));
        out
    }

    pub(crate) fn rewrite_live(
        &self,
        data: Vec<u8>,
        mut query: impl FnMut(u32) -> io::Result<Option<Vec<u8>>>,
    ) -> io::Result<Vec<u8>> {
        self.replace(data, |mark, width| {
            let id = query(mark)?.ok_or_else(|| {
                io::Error::new(io::ErrorKind::UnexpectedEof, "missing live commit mark")
            })?;
            if id.len() != width
                || ObjectFormat::from_hex(&id).is_none()
                || id.iter().all(|&b| b == b'0')
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid live commit ID",
                ));
            }
            Ok(Some(id))
        })
    }

    fn replace<E>(
        &self,
        data: Vec<u8>,
        mut resolve: impl FnMut(u32, usize) -> Result<Option<Vec<u8>>, E>,
    ) -> Result<Vec<u8>, E> {
        let mut out = Vec::new();
        let mut cursor = 0;
        for hit in self.regex.find_iter(&data) {
            let key = hit.as_bytes().to_ascii_lowercase();
            let mut matches = self
                .lookup
                .range::<[u8], _>((Included(key.as_slice()), Unbounded));
            let Some((old, target)) = matches.next() else {
                continue;
            };
            if !old.starts_with(&key) {
                continue;
            }
            // A complete SHA-1 ID wins over a matching SHA-256 abbreviation.
            let exact = old.len() == key.len();
            if !exact
                && matches
                    .next()
                    .is_some_and(|(next, _)| next.starts_with(&key))
            {
                continue;
            }
            let mut target = target.borrow_mut();
            if let Target::Pending(mark) = *target {
                let Some(id) = resolve(mark, old.len())? else {
                    continue;
                };
                *target = Target::known(&id);
            }
            let Target::Known(new) = &*target else {
                continue;
            };
            let Some(replacement) = new.get(..if exact { new.len() } else { key.len() }) else {
                continue;
            };
            out.extend_from_slice(&data[cursor..hit.start()]);
            out.extend_from_slice(replacement);
            cursor = hit.end();
        }
        if cursor == 0 {
            return Ok(data);
        }
        out.extend_from_slice(&data[cursor..]);
        Ok(out)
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
pub type RegexRule = (Regex, Vec<u8>, bool);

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

pub fn parse_regex_rules(content: &[u8], allow_globs: bool) -> io::Result<Vec<RegexRule>> {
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

pub fn apply_regex_rules(rules: &[RegexRule], mut data: Vec<u8>) -> (Vec<u8>, bool) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn blob_rules(content: &[u8]) -> io::Result<Vec<RegexRule>> {
        parse_regex_rules(content, true)
    }

    fn message_rules(content: &[u8]) -> io::Result<Vec<RegexRule>> {
        parse_regex_rules(content, false)
    }

    fn hex40(ch: u8) -> Vec<u8> {
        vec![ch; 40]
    }

    #[test]
    fn message_replacer_parses_rules_and_applies_defaults() {
        let replacer = MessageReplacer::from_bytes(b"# comment\nFOO==>BAR\nBAZ\n==>IGNORED\n\n");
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
        let replacer = MessageReplacer::from_bytes(b"foo==>bar\nbaz==>qux\nhello==>world\n");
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
        let replacer = MessageReplacer::from_bytes(b"ABCDE==>Z\nunused1==>u\nunused2==>v\n");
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
        let replacer = MessageReplacer::from_bytes(b"a==>b\nb==>c\nunused==>x\n");
        assert!(replacer.supports_streaming());

        let out = replacer.apply(b"a".to_vec());
        assert_eq!(out, b"c".to_vec());
    }

    #[test]
    fn live_lookups_require_a_unique_candidate_and_an_id_from_the_same_format() {
        let old = format!("1234567{}", "a".repeat(33));
        let live = format!("1234567{}", "b".repeat(33));
        let map = format!("{old} {}\n", "0".repeat(40));
        let mut mapper = ShortHashMapper::from_reader(map.as_bytes())
            .unwrap()
            .unwrap();
        mapper.register_mark(live.as_bytes(), 17);
        let msg = b"1234567 ffffffff 1234567a";
        assert_eq!(
            mapper
                .rewrite_live(msg.to_vec(), |_| panic!("ambiguous, absent, or pruned"))
                .unwrap(),
            msg
        );
        for invalid in [vec![b'f'; 64], vec![b'0'; 40], vec![b'!'; 40]] {
            let err = mapper
                .rewrite_live(b"1234567b".to_vec(), |_| Ok(Some(invalid.clone())))
                .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        }
        let mut calls = 0;
        let output = mapper
            .rewrite_live(format!("1234567B {live}").into_bytes(), |mark| {
                assert_eq!(mark, 17);
                calls += 1;
                Ok(Some(vec![b'C'; 40]))
            })
            .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(output, format!("cccccccc {}", "c".repeat(40)).as_bytes());
        mapper.register_mark(live.as_bytes(), 21);
        assert_eq!(
            mapper
                .rewrite_live(b"1234567b".to_vec(), |mark| {
                    assert_eq!(mark, 21);
                    Ok(Some(vec![b'd'; 40]))
                })
                .unwrap(),
            b"dddddddd"
        );
    }

    #[test]
    fn short_hash_mapper_ignores_empty_and_malformed_maps() {
        assert!(ShortHashMapper::from_reader(&b"\nnot-a-pair\n"[..])
            .expect("empty map should not fail")
            .is_none());
    }

    #[test]
    fn short_hash_mapper_rewrites_sha256_full_ids_and_unique_prefixes_at_original_width() {
        let old = "a".repeat(64);
        let new = "B".repeat(64);
        let map = format!("{old} {new}\r\n");
        let mapper = ShortHashMapper::from_reader(map.as_bytes())
            .unwrap()
            .unwrap();
        for width in [64, 63, 41, 40, 12, 7] {
            let input = format!("see [{}]", "A".repeat(width));
            let expected = format!("see [{}]", "b".repeat(width));
            assert_eq!(
                mapper.rewrite(input.into_bytes()),
                expected.as_bytes(),
                "width {width}"
            );
        }
        for untouched in [
            "a".repeat(6),
            "a".repeat(65),
            format!("_{old}"),
            format!("{old}g"),
        ] {
            assert_eq!(
                mapper.rewrite(untouched.as_bytes().to_vec()),
                untouched.as_bytes()
            );
        }
    }

    #[test]
    fn short_hash_mapper_preserves_pruned_sha256_ids_and_treats_shared_prefixes_as_ambiguous() {
        let first = "1".repeat(64);
        let second = format!("{}2", "1".repeat(63));
        let removed = "3".repeat(64);
        let null = "0".repeat(64);
        let map = format!(
            "{first} {}\n{second} {null}\n{removed} {null}\n",
            "a".repeat(64)
        );
        let mut mapper = ShortHashMapper::from_reader(map.as_bytes())
            .unwrap()
            .unwrap();
        let unchanged = format!(
            "{} {} {second} {removed} 3333333",
            &first[..40],
            &first[..63]
        );
        assert_eq!(
            mapper.rewrite(unchanged.as_bytes().to_vec()),
            unchanged.as_bytes()
        );
        assert_eq!(mapper.rewrite(first.as_bytes().to_vec()), vec![b'a'; 64]);
        mapper.update_mapping(removed.as_bytes(), &[b'B'; 64]);
        assert_eq!(mapper.rewrite(b"3333333".to_vec()), b"bbbbbbb");
        mapper.update_mapping(removed.as_bytes(), null.as_bytes());
        assert_eq!(mapper.rewrite(b"3333333".to_vec()), b"3333333");
    }

    #[test]
    fn short_hash_mapper_uses_exact_ids_before_prefixes_in_mixed_maps() {
        let sha1 = "a".repeat(40);
        let sha256 = "a".repeat(64);
        let map = format!("{sha1} {}\n{sha256} {}\n", "c".repeat(64), "d".repeat(40));
        let mapper = ShortHashMapper::from_reader(map.as_bytes())
            .unwrap()
            .unwrap();
        assert_eq!(mapper.rewrite(sha1.into_bytes()), vec![b'c'; 64]);
        assert_eq!(mapper.rewrite(sha256.into_bytes()), vec![b'd'; 40]);
        assert_eq!(mapper.rewrite(vec![b'a'; 7]), vec![b'a'; 7]);
        // The destination cannot represent an abbreviation wider than its full ID.
        assert_eq!(mapper.rewrite(vec![b'a'; 41]), vec![b'a'; 41]);
    }

    #[test]
    fn short_hash_mapper_ignores_invalid_rows_and_updates_without_losing_valid_mappings() {
        let old = "a".repeat(64);
        let new = "b".repeat(64);
        let invalid = format!(
            "{old} short\n{old} {}\n{} {new}\n{old} {new} extra\n",
            "z".repeat(64),
            "a".repeat(63),
        );
        assert!(ShortHashMapper::from_reader(invalid.as_bytes())
            .unwrap()
            .is_none());
        let map = format!("{old} {new}\n{invalid}");
        let mut mapper = ShortHashMapper::from_reader(map.as_bytes())
            .unwrap()
            .unwrap();
        mapper.update_mapping(old.as_bytes(), b"bad");
        mapper.update_mapping(&[b'a'; 50], new.as_bytes());
        assert_eq!(mapper.rewrite(b"aaaaaaa".to_vec()), b"bbbbbbb");
        assert_eq!(mapper.rewrite(old.into_bytes()), new.as_bytes());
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
            "0".repeat(40),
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
        let replacer = blob_rules(
            b"regex:(foo)(bar)==>$2-$1\n\
glob:sec*et==>REDACTED\n\
glob:cash$==>$100\n",
        )
        .expect("parse blob regex rules");
        let out = apply_regex_rules(&replacer, b"foobar secret cash$".to_vec()).0;
        assert_eq!(out, b"bar-foo REDACTED $100".to_vec());
    }

    #[test]
    fn blob_regex_ignores_non_regex_lines_and_reports_invalid_input() {
        assert!(blob_rules(b"FOO==>BAR\n")
            .expect("parse should succeed")
            .is_empty());

        let err = blob_rules(b"regex:\xFF==>x\n").expect_err("invalid utf8");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn msg_regex_expands_captures_literal_dollar_and_trailing_dollar() {
        let replacer = message_rules(b"regex:(ID)-(\\d+)==>$1:$2:$$:$x\nregex:foo==>bar$\n")
            .expect("parse msg regex rules");
        let out = apply_regex_rules(&replacer, b"ID-42 and foo".to_vec()).0;
        assert_eq!(out, b"ID:42:$:$x and bar$".to_vec());
    }

    #[test]
    fn msg_regex_returns_empty_without_regex_rules() {
        assert!(message_rules(b"glob:foo==>bar\nFOO==>BAR\n")
            .expect("parse should succeed")
            .is_empty());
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
            message_rules(rules).unwrap_err(),
            blob_rules(rules).unwrap_err(),
        ] {
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(err.to_string(), "invalid regex pattern on line 4");
        }
    }

    #[test]
    fn blob_regex_counts_identical_replacements_but_not_misses() {
        let rules = blob_rules(b"regex:(xyz)==>$1\n").unwrap();
        assert_eq!(
            apply_regex_rules(&rules, b"xyz".to_vec()),
            (b"xyz".to_vec(), true)
        );
        assert_eq!(
            apply_regex_rules(&rules, b"abc".to_vec()),
            (b"abc".to_vec(), false)
        );
    }
}
