//! Fast-export framing and mirroring shared by commit, tag and blob handlers.
use std::io::{self, BufRead, BufWriter, Read, Seek, Write};

use crate::blob::{BlobPolicy, BlobRewrite, Suppression};
use crate::limits::{parse_data_size_header, MAX_DATA_BLOCK_SIZE};
use crate::ports::{BlobSpool, ImportChannel};
use aho_corasick::AhoCorasick;

/// Only mirror bytes consumed from the input. Replayed parser lines must not
/// appear a second time in the original dump.
pub(crate) struct StreamInput<'a, 'dump> {
    pub reader: &'a mut dyn BufRead,
    pub original: Option<&'dump mut dyn Write>,
}

impl StreamInput<'_, '_> {
    pub fn read_line(&mut self, line: &mut Vec<u8>) -> io::Result<usize> {
        line.clear();
        let read = self.reader.read_until(b'\n', line)?;
        if let Some(original) = &mut self.original {
            original.write_all(line)?;
        }
        Ok(read)
    }

    pub fn read_data(&mut self, header: &[u8]) -> io::Result<Vec<u8>> {
        let mut payload = vec![0; parse_data_size_header(header)?];
        self.reader.read_exact(&mut payload)?;
        if let Some(original) = &mut self.original {
            original.write_all(&payload)?;
        }
        Ok(payload)
    }
}

// Small blobs need no temporary storage. Large replacements with an unknown
// output length must finish before we can write the data header.
const LITERAL_MEMORY_WINDOW: u64 = 8 * 1024 * 1024;

struct Payload<'a, 'reader, 'dump> {
    input: &'a mut StreamInput<'reader, 'dump>,
    remaining: u64,
}

impl Read for Payload<'_, '_, '_> {
    fn read(&mut self, dest: &mut [u8]) -> io::Result<usize> {
        let limit = self.remaining.min(dest.len() as u64) as usize;
        if limit == 0 {
            return Ok(0);
        }
        let n = self.input.reader.read(&mut dest[..limit])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete blob payload",
            ));
        }
        if let Some(original) = &mut self.input.original {
            original.write_all(&dest[..n])?;
        }
        self.remaining -= n as u64;
        Ok(n)
    }
}

impl StreamInput<'_, '_> {
    /// Only ordinary blobs may bypass the limit for in-memory data blocks.
    /// Consume every byte, including dropped blobs and requested raw dumps.
    pub(crate) fn transfer_blob(
        &mut self,
        size: u64,
        suppress: Option<Suppression>,
        policy: &BlobPolicy,
        headers: &[Vec<u8>],
        output: &mut dyn Write,
        temporary: impl FnMut() -> io::Result<Box<dyn BlobSpool>>,
    ) -> io::Result<BlobRewrite<()>> {
        let mut source = Payload {
            input: self,
            remaining: size,
        };
        if let Some(reason) = suppress {
            io::copy(&mut source, &mut io::sink())?;
            return Ok(BlobRewrite::Drop(reason));
        }
        for header in headers {
            output.write_all(header)?;
        }
        let modified = match policy.streaming_literals() {
            Some([]) => {
                writeln!(output, "data {size}")?;
                io::copy(&mut source, output)?;
                false
            }
            Some([(from, to)])
                if size > LITERAL_MEMORY_WINDOW
                    && !from.is_empty()
                    && from.len() == to.len()
                    && policy.redactor().is_none() =>
            {
                // A single, non-overlapping replacement preserves the length.
                // The payload reader enforces the original record boundary.
                writeln!(output, "data {size}")?;
                stream_fixed(&mut source, output, from, to)?
            }
            Some(_) if size > LITERAL_MEMORY_WINDOW => stream_literals(
                &mut source,
                output,
                policy,
                temporary,
                size.saturating_mul(4).max(MAX_DATA_BLOCK_SIZE as u64),
            )?,
            _ => {
                if size > MAX_DATA_BLOCK_SIZE as u64 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "blob exceeds the 500 MiB regex/glob buffer limit; narrow the rules or use literal replacements",
                    ));
                }
                let mut payload = Vec::new();
                payload
                    .try_reserve_exact(size as usize)
                    .map_err(io::Error::other)?;
                payload.resize(size as usize, 0);
                source.read_exact(&mut payload)?;
                let BlobRewrite::Keep { data, modified } = policy.rewrite(payload, false)? else {
                    unreachable!("size and exclusion checks precede materialization")
                };
                write_data(output, &data)?;
                modified
            }
        };
        Ok(BlobRewrite::Keep { data: (), modified })
    }
}

/// Refuse pathological cascades before they consume all scratch space.
/// The bound is per intermediate value and is relative to the original
/// input, never to an already expanded pass.
struct SpoolWriter<'a> {
    target: &'a mut dyn BlobSpool,
    remaining: u64,
    probe: Option<NextRule<'a>>,
}

impl Write for SpoolWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            return Err(io::Error::new(io::ErrorKind::InvalidData,
                "blob replacement exceeds the scratch limit (500 MiB or 4x the original size, whichever is greater)"));
        }
        let n = self.target.write(bytes)?;
        if let Some(probe) = &mut self.probe {
            probe.observe(&bytes[..n]);
        }
        self.remaining -= n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.target.flush()
    }
}

/// Find the first applicable rule in *file order* on the bytes of this
/// pass, including matches created by a replacement or joined by a deletion.
/// Overlapping hits matter. A higher-priority rule may start inside a match.
/// A probe may conservatively choose an earlier rule, never a later one.
struct NextRule<'a> {
    matcher: &'a AhoCorasick,
    start: usize,
    next: usize,
    tail: Vec<u8>,
}

impl NextRule<'_> {
    fn observe(&mut self, bytes: &[u8]) {
        if self.next == self.start || bytes.is_empty() {
            return;
        }
        let overlap = self.matcher.max_pattern_len() - 1;
        let scan = |data: &[u8], next: &mut usize| {
            // Nested prefixes can generate one hit per pattern at every
            // byte. If discovery gets expensive, try the first remaining
            // rule in order and probe its output again, including on a miss.
            const HIT_BUDGET: usize = 1024;
            for (seen, hit) in self.matcher.find_overlapping_iter(data).enumerate() {
                if seen == HIT_BUDGET {
                    *next = self.start;
                    break;
                }
                let i = hit.pattern().as_usize();
                if i >= self.start && i < *next {
                    *next = i;
                    if i == self.start {
                        break;
                    }
                }
            }
        };
        if !self.tail.is_empty() {
            self.tail
                .extend_from_slice(&bytes[..overlap.min(bytes.len())]);
            scan(&self.tail, &mut self.next);
        }
        if bytes.len() < overlap {
            if self.tail.is_empty() {
                self.tail.extend_from_slice(bytes);
            } else if self.tail.len() > overlap {
                self.tail.drain(..self.tail.len() - overlap);
            }
        } else {
            self.tail.clear();
            self.tail.extend_from_slice(&bytes[bytes.len() - overlap..]);
        }
        if self.next != self.start {
            scan(bytes, &mut self.next);
        }
    }
}

fn literal_matcher(from: &[u8]) -> io::Result<AhoCorasick> {
    crate::message::literal_automaton([from])
        .map_err(|_| io::Error::other("cannot prepare streamed literal rule"))
}

// Search contiguous slices so the matcher's single-pattern prefilter can
// skip misses. Equal byte lengths let us edit in place and write once per
// block even if every byte matches.
fn stream_fixed(
    input: &mut Payload<'_, '_, '_>,
    output: &mut dyn Write,
    from: &[u8],
    to: &[u8],
) -> io::Result<bool> {
    const BLOCK: usize = 64 * 1024;
    if from.len() as u64 > input.remaining {
        io::copy(input, output)?;
        return Ok(false);
    }
    let matcher = literal_matcher(from)?;
    if from.len() > BLOCK / 2 {
        // Avoid rescanning most of a block for very long patterns.
        return stream_literal(input, output, &matcher, to);
    }
    let mut bytes = vec![0; BLOCK];
    let mut pending = 0;
    let mut changed = false;
    while input.remaining != 0 {
        let len = pending + input.remaining.min((BLOCK - pending) as u64) as usize;
        input.read_exact(&mut bytes[pending..len])?;
        let mut start = 0;
        while let Some(hit) = matcher.find(&bytes[start..len]) {
            let end = start + hit.end();
            bytes[start + hit.start()..end].copy_from_slice(to);
            start = end;
            changed = true;
        }
        // Never reconsider a replacement. Only unmatched suffixes shorter
        // than the needle can begin a match in the following block.
        let ready = if input.remaining == 0 {
            len
        } else {
            start.max(len - (from.len() - 1))
        };
        output.write_all(&bytes[..ready])?;
        bytes.copy_within(ready..len, 0);
        pending = len - ready;
    }
    Ok(changed)
}

fn stream_literal(
    input: &mut dyn Read,
    output: &mut dyn Write,
    matcher: &AhoCorasick,
    to: &[u8],
) -> io::Result<bool> {
    let mut matched = false;
    matcher.try_stream_replace_all_with(input, output, |_, _, out| {
        matched = true;
        out.write_all(to)
    })?;
    Ok(matched)
}

/// For a generated draft, merge all matching intervals in one pass. For
/// ordered rules, select the next matching rule while writing the current
/// spool. At most two spools are open, regardless of the number of rules.
fn stream_literals(
    input: &mut dyn Read,
    output: &mut dyn Write,
    policy: &BlobPolicy,
    mut temporary: impl FnMut() -> io::Result<Box<dyn BlobSpool>>,
    limit: u64,
) -> io::Result<bool> {
    let rules = policy.streaming_literals().expect("literal-only policy");
    let redactor = policy.redactor();
    let prefilter = policy.literal_prefilter().filter(|_| redactor.is_none());
    let mut previous: Option<(Box<dyn BlobSpool>, u64)> = None;
    let mut changed = false;
    // A prefilter pass both preserves input and discovers the lowest rule
    // index anywhere in the stream. Small rule sets start with rule zero.
    let mut rule = (prefilter.is_none() && redactor.is_none()).then_some(0);
    loop {
        let mut next = temporary()?;
        let start = rule.map_or(0, |index| index + 1);
        let probe = prefilter
            .filter(|_| start < rules.len())
            .map(|matcher| NextRule {
                matcher,
                start,
                next: rules.len(),
                tail: Vec::new(),
            });
        let len = {
            let mut writer = BufWriter::with_capacity(
                64 * 1024,
                SpoolWriter {
                    target: next.as_mut(),
                    remaining: limit,
                    probe,
                },
            );
            let reader: &mut dyn Read = match &mut previous {
                Some((prior, _)) => prior,
                None => input,
            };
            if let Some(ac) = redactor {
                changed = crate::redaction::redact(ac, reader, &mut writer)?;
            } else if let Some(index) = rule {
                let (from, to) = &rules[index];
                changed |= stream_literal(reader, &mut writer, &literal_matcher(from)?, to)?;
            } else {
                io::copy(reader, &mut writer)?;
            }
            writer.flush()?;
            let published = writer.get_ref();
            let index = published.probe.as_ref().map_or(start, |probe| probe.next);
            rule = (redactor.is_none() && index < rules.len()).then_some(index);
            limit - published.remaining
        };
        if let Some((prior, expected)) = &mut previous {
            if prior.stream_position()? != *expected {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "incomplete intermediate blob",
                ));
            }
        }
        next.rewind()?;
        if rule.is_none() {
            writeln!(output, "data {len}")?;
            if io::copy(&mut next, output)? != len {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "incomplete rewritten blob",
                ));
            }
            return Ok(changed);
        }
        previous = Some((next, len));
    }
}

/// Frame a materialized payload by byte count, including binary data.
pub(crate) fn write_data(output: &mut dyn Write, payload: &[u8]) -> io::Result<()> {
    writeln!(output, "data {}", payload.len())?;
    output.write_all(payload)
}

/// Frame a single legacy data block without exposing the internal parser.
pub fn transform_data(
    header: &[u8],
    reader: &mut dyn BufRead,
    original: Option<&mut dyn Write>,
    output: &mut dyn Write,
    transform: impl FnOnce(Vec<u8>) -> Vec<u8>,
) -> io::Result<()> {
    if header.starts_with(b"data ") {
        let payload = StreamInput { reader, original }.read_data(header)?;
        write_data(output, &transform(payload))?;
    }
    Ok(())
}

/// Keep the debug output separate from importer control commands (get-mark).
/// On a broken pipe, stop processing and let finish report the Git exit status.
pub(crate) struct StreamOutput<'a, 'dump> {
    pub import: Option<&'a mut dyn ImportChannel>,
    pub filtered: Option<&'dump mut dyn Write>,
    pub broken: bool,
    pub links: crate::plan::ImportLinks,
    pub commits: crate::message::CommitIndex,
    pub mapper: Option<crate::message::ShortHashMapper>,
    pub previous: Option<Box<dyn BufRead>>,
    pub abbreviations: Option<Box<dyn crate::ports::AbbreviationLookup>>,
}

impl Write for StreamOutput<'_, '_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(filtered) = &mut self.filtered {
            filtered.write_all(buf)?;
        }
        if let Some(import) = &mut self.import {
            if !self.broken {
                if let Err(e) = import.write_all(buf) {
                    if e.kind() != io::ErrorKind::BrokenPipe {
                        return Err(e);
                    }
                    self.broken = true;
                }
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(import) = &mut self.import {
            import.flush()?;
        }
        if let Some(filtered) = &mut self.filtered {
            filtered.flush()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn spool() -> io::Result<Box<dyn BlobSpool>> {
        Ok(Box::new(Cursor::new(Vec::<u8>::new())))
    }

    #[derive(Default)]
    struct ByteCount {
        total: u64,
        max_chunk: usize,
        writes: usize,
    }

    impl Write for ByteCount {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.total += data.len() as u64;
            self.max_chunk = self.max_chunk.max(data.len());
            self.writes += 1;
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn pass_and_drop_large_blobs_without_whole_payload_buffers_or_spools() {
        const SIZE: u64 = MAX_DATA_BLOCK_SIZE as u64 + 1;
        for reason in [None, Some(Suppression::Size), Some(Suppression::Id)] {
            let mut reader = io::BufReader::new(io::repeat(0).take(SIZE).chain(b"next".as_slice()));
            let mut dump = ByteCount::default();
            let mut input = StreamInput {
                reader: &mut reader,
                original: Some(&mut dump),
            };
            let mut out = ByteCount::default();
            let policy = if reason.is_some() {
                BlobPolicy::from_bytes(None, b"regex:foo==>bar\n").unwrap()
            } else {
                BlobPolicy::default()
            };
            let decision = input
                .transfer_blob(
                    SIZE,
                    reason,
                    &policy,
                    &[b"blob\n".to_vec()],
                    &mut out,
                    || panic!("no spool expected"),
                )
                .unwrap();
            let mut next = String::new();
            reader.read_to_string(&mut next).unwrap();
            assert_eq!(next, "next");
            assert_eq!(dump.total, SIZE);
            assert!(dump.max_chunk <= 128 * 1024);
            assert!(out.max_chunk <= 128 * 1024);
            if let Some(reason) = reason {
                assert_eq!(decision, BlobRewrite::Drop(reason));
                assert_eq!(out.total, 0);
            } else {
                assert_eq!(
                    decision,
                    BlobRewrite::Keep {
                        data: (),
                        modified: false
                    }
                );
                assert_eq!(
                    out.total,
                    SIZE + format!("blob\ndata {SIZE}\n").len() as u64
                );
            }
        }
    }

    #[test]
    fn numeric_overflow_does_not_turn_a_blob_into_an_empty_record() {
        for header in [
            b"data 18446744073709551616\n".as_slice(),
            b"data +1\n",
            b"data -1\n",
            b"data 1 more\n",
        ] {
            assert!(crate::limits::parse_blob_size(header).is_err());
        }
    }

    #[test]
    fn one_equal_width_literal_needs_no_spool_and_keeps_both_mirrors_framed() {
        let policy = BlobPolicy::from_bytes(None, b"aba==>XYZ\n").unwrap();
        let size = LITERAL_MEMORY_WINDOW as usize + 11;
        for hit in [false, true] {
            let mut bytes = vec![b'k'; size];
            let mut expected = bytes.clone();
            if hit {
                // Split a match, then exercise adjacent and overlapping matches
                // and a final match immediately before the next record.
                for start in [8191, 65535, 131067, 196601] {
                    bytes[start..start + 5].copy_from_slice(b"ababa");
                    expected[start..start + 5].copy_from_slice(b"XYZba");
                }
                bytes[size - 11..].copy_from_slice(b"abaaba\0\xffaba");
                expected[size - 11..].copy_from_slice(b"XYZXYZ\0\xffXYZ");
                bytes[..5].copy_from_slice(b"ababa");
                expected[..5].copy_from_slice(b"XYZba");
            }
            bytes.extend_from_slice(b"\nnext\n");
            let mut reader = bytes.as_slice();
            let mut original = Vec::new();
            let mut filtered = Vec::new();
            let mut input = StreamInput {
                reader: &mut reader,
                original: Some(&mut original),
            };
            let decision = input
                .transfer_blob(
                    size as u64,
                    None,
                    &policy,
                    &[b"blob\n".to_vec()],
                    &mut filtered,
                    || Err(io::ErrorKind::StorageFull.into()),
                )
                .unwrap();
            assert_eq!(
                decision,
                BlobRewrite::Keep {
                    data: (),
                    modified: hit
                }
            );
            assert_eq!(reader, b"\nnext\n");
            assert!(original == bytes[..size]);
            let header = format!("blob\ndata {size}\n");
            assert!(filtered.strip_prefix(header.as_bytes()) == Some(expected.as_slice()));
        }
    }

    #[test]
    fn a_fixed_match_crossing_the_window_is_replaced_exactly_once() {
        // Cover the in-place window, a one-byte needle, and the long-pattern
        // streaming fallback. Replacements themselves contain the needle's prefix.
        for width in [1, 2, 3, 31, 32 * 1024, 32 * 1024 + 1] {
            let mut from = vec![b'a'; width];
            from[width - 1] = b'b';
            let to = vec![b'a'; width];
            let mut bytes = vec![0xff; 65_535];
            bytes.extend_from_slice(&from);
            bytes.extend_from_slice(&from);
            bytes.extend_from_slice(&from[..width - 1]);
            let mut expected = bytes.clone();
            expected[65_535..].fill(b'a');
            let mut reader = bytes.as_slice();
            let mut input = StreamInput {
                reader: &mut reader,
                original: None,
            };
            let mut payload = Payload {
                input: &mut input,
                remaining: bytes.len() as u64,
            };
            let mut out = Vec::new();
            assert!(stream_fixed(&mut payload, &mut out, &from, &to).unwrap());
            assert!(out == expected, "needle length {width}");
            assert_eq!(payload.remaining, 0);
        }
    }

    #[test]
    fn dense_equal_width_matches_are_written_in_blocks() {
        let size = LITERAL_MEMORY_WINDOW + 1;
        let policy =
            BlobPolicy::from_bytes(None, b"aaaaaaaaaaaaaaaa==>bbbbbbbbbbbbbbbb\n").unwrap();
        let mut out = ByteCount::default();
        let mut reader = io::BufReader::new(io::repeat(b'a').take(size));
        let decision = StreamInput {
            reader: &mut reader,
            original: None,
        }
        .transfer_blob(size, None, &policy, &[], &mut out, || {
            panic!("unexpected spool")
        })
        .unwrap();
        assert_eq!(
            decision,
            BlobRewrite::Keep {
                data: (),
                modified: true
            }
        );
        assert_eq!(out.total, size + format!("data {size}\n").len() as u64);
        assert!(out.writes < 512, "{} writes for {size} bytes", out.writes);
    }

    #[test]
    fn direct_literal_stream_propagates_truncation_and_write_errors() {
        let policy = BlobPolicy::from_bytes(None, b"ab==>cd\n").unwrap();
        let size = LITERAL_MEMORY_WINDOW + 1;
        let transfer = |reader: &mut dyn BufRead, output: &mut dyn Write| {
            StreamInput {
                reader,
                original: None,
            }
            .transfer_blob(size, None, &policy, &[], output, || {
                panic!("unexpected spool")
            })
            .unwrap_err()
            .kind()
        };
        assert_eq!(
            transfer(&mut &b"ab"[..], &mut io::sink()),
            io::ErrorKind::UnexpectedEof
        );
        let mut reader = io::BufReader::new(io::repeat(b'x').take(size));
        let mut buf = [0; 64];
        assert_eq!(
            transfer(&mut reader, &mut &mut buf[..]),
            io::ErrorKind::WriteZero
        );
    }

    #[test]
    fn streamed_cascades_length_changes_and_generated_redactions_still_require_storage() {
        for rules in [
            b"ab==>c\n".as_slice(),
            b"ab==>cd\ncd==>ef\n",
            b"# filter-repo-rs: redact-overlaps-v1\n1234567890123==>***REMOVED***\n",
        ] {
            let policy = BlobPolicy::from_bytes(None, rules).unwrap();
            let mut out = Vec::new();
            let err = StreamInput {
                reader: &mut &b""[..],
                original: None,
            }
            .transfer_blob(
                LITERAL_MEMORY_WINDOW + 1,
                None,
                &policy,
                &[],
                &mut out,
                || Err(io::ErrorKind::StorageFull.into()),
            )
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::StorageFull);
            assert!(out.is_empty());
        }
    }

    #[test]
    fn streamed_literal_rules_keep_the_exact_order_of_buffered_rules() {
        let rules = b"abc==>ab\nabab==>e\ne==>Q\nX==>\nzzz==>xyz\n";
        let policy = BlobPolicy::from_bytes(None, rules).unwrap();
        for input in [
            b"abcabcX\xff\0zzz".as_slice(),
            b"abcabcabcX",
            b"zzz",
            b"X",
            b"empty miss",
            b"",
        ] {
            let mut writer = Vec::new();
            let changed =
                stream_literals(&mut &input[..], &mut writer, &policy, spool, 128).unwrap();
            let BlobRewrite::Keep { data, modified } =
                policy.rewrite(input.to_vec(), false).unwrap()
            else {
                panic!("unexpected drop")
            };
            let mut expected = Vec::new();
            write_data(&mut expected, &data).unwrap();
            assert_eq!((writer, changed), (expected, modified));
        }
    }

    #[test]
    fn sparse_rules_skip_misses_but_find_matches_created_across_spool_boundaries() {
        let mut rules = String::from("BCD==>x\nAB==>wrong\n");
        for i in 0..64 {
            rules.push_str(&format!("missing-{i}==>y\n"));
        }
        rules.push_str("AxE==>done\n");
        let policy = BlobPolicy::from_bytes(None, rules.as_bytes()).unwrap();
        for boundary in [1, 2, 3, 4, 5] {
            let mut data = vec![b'z'; 65536 - boundary];
            data.extend_from_slice(b"ABCDE");
            let mut output = Vec::new();
            let mut count = 0;
            let changed = stream_literals(
                &mut data.as_slice(),
                &mut output,
                &policy,
                || {
                    count += 1;
                    spool()
                },
                100_000,
            )
            .unwrap();
            assert!(changed);
            assert_eq!(count, 3, "one discovery pass and two matching rules");
            let mut expected = vec![b'z'; 65536 - boundary];
            expected.extend_from_slice(b"done");
            let mut framed = Vec::new();
            write_data(&mut framed, &expected).unwrap();
            assert_eq!(output, framed);
        }
    }

    #[test]
    fn ordered_replacement_probes_are_independent_of_output_write_sizes() {
        let patterns = ["ABC", "BCDE", "CDE", "DEFG", "ABCDEF", "12345"];
        let matcher = AhoCorasick::new(patterns).unwrap();
        let bytes = b"\xffABCDEFG\x0012345A";
        for start in 0..patterns.len() {
            for size in 1..=bytes.len() {
                let mut probe = NextRule {
                    matcher: &matcher,
                    start,
                    next: patterns.len(),
                    tail: Vec::new(),
                };
                for block in bytes.chunks(size) {
                    probe.observe(block);
                }
                assert_eq!(probe.next, start, "start {start} block size {size}");
            }
        }
    }

    #[test]
    fn dense_matches_fall_back_without_skipping_late_priority_or_cascades() {
        let policy = BlobPolicy::from_bytes(None, b"Z==>a\na==>x\naa==>wrong\nxx==>Q\n").unwrap();
        let input = [vec![b'a'; 65536], b"Za".to_vec()].concat();
        let mut probe = NextRule {
            matcher: policy.literal_prefilter().unwrap(),
            start: 0,
            next: 4,
            tail: Vec::new(),
        };
        probe.observe(&input[..65536]);
        assert_eq!(probe.next, 0, "dense prefix must stop discovery early");
        for bytes in [input.as_slice(), &input[..65536]] {
            let mut out = Vec::new();
            assert!(stream_literals(&mut &*bytes, &mut out, &policy, spool, 100_000).unwrap());
            let mut expected = Vec::new();
            write_data(&mut expected, &vec![b'Q'; bytes.len() / 2]).unwrap();
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn long_repeated_prefix_is_matched_across_spool_writes() {
        let needle = [vec![b'X'; 65541], b"LAST".to_vec()].concat();
        let rules = [b"never==>no\n".as_slice(), &needle, b"==>AB\nAB==>Z\n"].concat();
        let policy = BlobPolicy::from_bytes(None, &rules).unwrap();
        assert_eq!(
            policy.literal_prefilter().unwrap().kind(),
            aho_corasick::AhoCorasickKind::ContiguousNFA
        );
        let mut out = Vec::new();
        let data = [b"start-".as_slice(), &needle, b"-end"].concat();
        assert!(stream_literals(&mut data.as_slice(), &mut out, &policy, spool, 100_000).unwrap());
        assert_eq!(out, b"data 11\nstart-Z-end");
    }

    #[test]
    fn a_many_rule_miss_uses_a_single_spool() {
        let policy =
            BlobPolicy::from_bytes(None, b"abc==>ab\nabab==>e\ne==>Q\nX==>\nzzz==>xyz\n").unwrap();
        let mut output = Vec::new();
        let mut spools = 0;
        let changed = stream_literals(
            &mut b"noop".as_slice(),
            &mut output,
            &policy,
            || {
                spools += 1;
                spool()
            },
            128,
        )
        .unwrap();
        assert_eq!(spools, 1);
        assert!(!changed);
        assert_eq!(output, b"data 4\nnoop");
    }

    #[test]
    fn consumed_blob_payload_stops_before_the_next_record_and_mirrors_only_the_input() {
        let mut reader = b"abcabc\nnext\n".as_slice();
        let mut dump = Vec::new();
        let mut input = StreamInput {
            reader: &mut reader,
            original: Some(&mut dump),
        };
        let mut payload = Payload {
            input: &mut input,
            remaining: 6,
        };
        let mut output = Vec::new();
        let policy = BlobPolicy::from_bytes(None, b"abc==>ab\nabab==>done\n").unwrap();
        assert!(stream_literals(&mut payload, &mut output, &policy, spool, 128).unwrap());
        assert_eq!(reader, b"\nnext\n");
        assert_eq!(output, b"data 4\ndone");
        assert_eq!(dump, b"abcabc");
    }

    #[test]
    fn an_intermediate_expansion_cannot_exhaust_the_spool() {
        let mut output = Vec::new();
        let policy = BlobPolicy::from_bytes(None, b"a==>zz\nzz==>b\n").unwrap();
        let err =
            stream_literals(&mut b"aaa".as_slice(), &mut output, &policy, spool, 5).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(output.is_empty());
    }

    #[test]
    fn replacement_storage_failure_stops_before_emitting_a_length() {
        let mut output = Vec::new();
        let policy = BlobPolicy::from_bytes(None, b"x==>y\n").unwrap();
        let result = stream_literals(
            &mut b"xx".as_slice(),
            &mut output,
            &policy,
            || Err(io::ErrorKind::PermissionDenied.into()),
            128,
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(output.is_empty());
    }
}
