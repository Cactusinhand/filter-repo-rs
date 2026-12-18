//! Simultaneous literal redaction for generated detection drafts.
//! Order-sensitive, hand-written replacements use a separate algorithm.
use aho_corasick::AhoCorasick;
use std::io::{self, Read, Write};

use crate::message::REDACTION;

const BLOCK: usize = 64 * 1024;

/// Emit the union of all overlapping matches, including matches that start
/// inside earlier matches. Hold back only the bytes where a future match
/// could start. A chain of overlaps can span arbitrarily many blocks.
pub(crate) fn redact(
    matcher: &AhoCorasick,
    input: &mut dyn Read,
    output: &mut dyn Write,
) -> io::Result<bool> {
    let overlap = matcher.max_pattern_len() - 1;
    let mut bytes = vec![0; BLOCK + overlap];
    let mut carried = 0;
    let mut covered = 0;
    let mut changed = false;
    let mut lengths = Vec::new();
    loop {
        let mut count = carried;
        while count < bytes.len() {
            match input.read(&mut bytes[count..]) {
                Ok(0) => break,
                Ok(n) => count += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        let last = count < bytes.len();
        let emit = if last { count } else { BLOCK };
        // Match discovery is ordered by end, not start. Storing the longest
        // match per start bounds the scratch space even for dense overlaps.
        lengths.clear();
        for hit in matcher.find_overlapping_iter(&bytes[..count]) {
            if hit.start() < emit {
                if lengths.is_empty() {
                    lengths.resize(emit, 0u16);
                }
                let slot = &mut lengths[hit.start()];
                *slot = (*slot).max(hit.len() as u16);
            }
        }
        for (start, &len) in lengths.iter().enumerate() {
            if len == 0 {
                continue;
            }
            if start >= covered {
                output.write_all(&bytes[covered..start])?;
                output.write_all(REDACTION.as_bytes())?;
                changed = true;
            }
            covered = covered.max(start + usize::from(len));
        }
        if covered < emit {
            output.write_all(&bytes[covered..emit])?;
        }
        if last {
            return Ok(changed);
        }
        covered = covered.saturating_sub(emit);
        carried = count - emit;
        bytes.copy_within(emit..count, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crossing_and_nested_hits_survive_all_block_alignments() {
        let matcher = AhoCorasick::new(["ABC", "ABCDE", "CDEFG", "BC", "FGH", "H"]).unwrap();
        for n in BLOCK - 10..=BLOCK + 1 {
            let mut data = vec![b'x'; n];
            data.extend_from_slice(b"ABCDEFGH!ABCABC");
            let mut out = Vec::new();
            assert!(redact(&matcher, &mut data.as_slice(), &mut out).unwrap());
            assert_eq!(&out[..n], &data[..n]);
            assert_eq!(&out[n..], b"***REMOVED***!***REMOVED******REMOVED***");
        }
    }

    #[test]
    fn a_single_covered_interval_can_span_many_blocks() {
        let matcher = AhoCorasick::new(["aaaa", "aa"]).unwrap();
        for n in [BLOCK, BLOCK * 3, BLOCK * 3 + 3] {
            let mut out = Vec::new();
            assert!(redact(&matcher, &mut io::repeat(b'a').take(n as u64), &mut out).unwrap());
            assert_eq!(out, REDACTION.as_bytes());
        }
    }
}
