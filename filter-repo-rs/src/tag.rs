use std::collections::BTreeSet;
use std::io::{self, Write};

use crate::message::{msg_regex, MessageReplacer, ShortHashMapper};
use crate::plan::RefPolicy;
use crate::stream_io::StreamInput;

pub struct TagProcessContext<'a> {
    pub output: &'a mut dyn Write,
    pub replacer: &'a Option<MessageReplacer>,
    pub msg_regex: Option<&'a msg_regex::RegexReplacer>,
    pub short_mapper: Option<&'a ShortHashMapper>,
    pub policy: &'a RefPolicy,
    pub updated_refs: &'a mut BTreeSet<Vec<u8>>,
    pub annotated_tag_refs: &'a mut BTreeSet<Vec<u8>>,
    pub ref_renames: &'a mut BTreeSet<(Vec<u8>, Vec<u8>)>,
    pub emitted_marks: &'a mut std::collections::HashSet<u32>,
}

pub fn precheck_duplicate_tag(
    line: &[u8],
    policy: &RefPolicy,
    updated_refs: &BTreeSet<Vec<u8>>,
) -> bool {
    if !line.starts_with(b"tag ") {
        return false;
    }
    if let Some((ref old, ref new_)) = policy.tag_rename {
        let mut name = &line[b"tag ".len()..];
        if let Some(&last) = name.last() {
            if last == b'\n' {
                name = &name[..name.len() - 1];
            }
        }
        let mut renamed = name.to_vec();
        if renamed.starts_with(&old[..]) {
            let mut v = new_.to_vec();
            v.extend_from_slice(&renamed[old.len()..]);
            renamed = v;
        }
        let target_ref = [b"refs/tags/".as_ref(), renamed.as_slice()].concat();
        return updated_refs.contains(&target_ref);
    }
    false
}

pub fn process_tag_block(
    first_line: &[u8],
    input: &mut StreamInput<'_, '_>,
    ctx: TagProcessContext<'_>,
) -> io::Result<()> {
    // Extract tag name
    let mut tagname = &first_line[b"tag ".len()..];
    if let Some(&last) = tagname.last() {
        if last == b'\n' {
            tagname = &tagname[..tagname.len() - 1];
        }
    }

    // Buffer header lines until data
    let mut hdrs: Vec<Vec<u8>> = Vec::new();
    loop {
        let mut l = Vec::with_capacity(256);
        if input.read_line(&mut l)? == 0 {
            break;
        }
        if l.starts_with(b"data ") {
            let payload = input.read_data(&l)?;
            // Rename tag name
            let mut renamed = tagname.to_vec();
            if let Some((ref old, ref new_)) = ctx.policy.tag_rename {
                if renamed.starts_with(&old[..]) {
                    let mut v = new_.clone();
                    v.extend_from_slice(&renamed[old.len()..]);
                    renamed = v;
                }
            }
            let target_ref = [b"refs/tags/".as_ref(), renamed.as_slice()].concat();

            // Dedupe annotated tags
            if ctx.updated_refs.contains(&target_ref) {
                return Ok(()); // skip emitting
            }
            ctx.updated_refs.insert(target_ref.clone());
            ctx.annotated_tag_refs.insert(target_ref.clone());
            if renamed != tagname {
                let old_full = [b"refs/tags/".as_ref(), tagname].concat();
                ctx.ref_renames.insert((old_full, target_ref.clone()));
            }

            // Emit to filtered/import streams
            let mut out = Vec::with_capacity(5 + renamed.len() + 1);
            out.extend_from_slice(b"tag ");
            out.extend_from_slice(&renamed);
            out.push(b'\n');
            ctx.output.write_all(&out)?;
            for h in hdrs.into_iter() {
                ctx.output.write_all(&h)?;
                // Record emitted tag mark
                if h.starts_with(b"mark :") {
                    let mut num: u32 = 0;
                    let mut seen = false;
                    for &b in h[b"mark :".len()..].iter() {
                        if b.is_ascii_digit() {
                            seen = true;
                            num = num.saturating_mul(10).saturating_add((b - b'0') as u32);
                        } else {
                            break;
                        }
                    }
                    if seen {
                        ctx.emitted_marks.insert(num);
                    }
                }
            }

            if ctx.replacer.is_none() && ctx.msg_regex.is_none() && ctx.short_mapper.is_none() {
                // No modifications needed; forward header and payload without cloning
                let header = format!("data {}\n", payload.len());
                ctx.output.write_all(header.as_bytes())?;
                ctx.output.write_all(&payload)?;
            } else {
                let mut new_payload = if let Some(r) = ctx.replacer {
                    r.apply(payload)
                } else {
                    payload
                };
                if let Some(rr) = ctx.msg_regex {
                    new_payload = rr.apply_regex(new_payload);
                }
                if let Some(mapper) = ctx.short_mapper {
                    new_payload = mapper.rewrite(new_payload);
                }
                let header = format!("data {}\n", new_payload.len());
                ctx.output.write_all(header.as_bytes())?;
                ctx.output.write_all(&new_payload)?;
            }
            return Ok(());
        } else {
            hdrs.push(l.clone());
        }
    }
    Ok(())
}

/// Classify a `reset refs/tags/<name>` header.
///
/// Returns `Some(ref_full)` when the line targets a tag ref (already rewritten
/// through `--tag-rename`); the caller is then responsible for parking in the
/// lightweight-tag reset state and waiting for the follow-up `from ...` line.
/// Returns `None` for non-reset or non-tag-reset lines.
pub fn process_reset_header(
    line: &[u8],
    policy: &RefPolicy,
    ref_renames: &mut BTreeSet<(Vec<u8>, Vec<u8>)>,
) -> Option<Vec<u8>> {
    if !line.starts_with(b"reset ") {
        return None;
    }
    let mut name = &line[b"reset ".len()..];
    if let Some(&last) = name.last() {
        if last == b'\n' {
            name = &name[..name.len() - 1];
        }
    }
    if !name.starts_with(b"refs/tags/") {
        return None;
    }
    let mut ref_full = name.to_vec();
    if let Some((ref old, ref new_)) = policy.tag_rename {
        let tagname = &name[b"refs/tags/".len()..];
        if tagname.starts_with(&old[..]) {
            let new_full = [b"refs/tags/".as_ref(), new_, &tagname[old.len()..]].concat();
            ref_renames.insert((name.to_vec(), new_full.clone()));
            ref_full = new_full;
        }
    }
    Some(ref_full)
}

/// Emit at most one lightweight reset per ref, never overriding an annotated tag.
/// Called before `done` and also at EOF for streams without a done feature.
pub(crate) fn flush_lightweight_tag_resets(
    buffered: &mut Vec<(Vec<u8>, Vec<u8>)>,
    annotated: &BTreeSet<Vec<u8>>,
    output: &mut dyn Write,
) -> io::Result<()> {
    let mut emitted = BTreeSet::new();
    for (name, from) in buffered.drain(..) {
        if annotated.contains(&name) || emitted.contains(&name) {
            continue;
        }
        output.write_all(b"reset ")?;
        output.write_all(&name)?;
        output.write_all(b"\n")?;
        output.write_all(&from)?;
        emitted.insert(name);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn flush_lightweight_tag_resets_deduplicates_and_skips_annotated_tags() {
        let mut buffered = vec![
            (b"refs/tags/v1".to_vec(), b"from :1\n".to_vec()),
            (b"refs/tags/v1".to_vec(), b"from :2\n".to_vec()),
            (b"refs/tags/v2".to_vec(), b"from :3\n".to_vec()),
            (b"refs/tags/v3".to_vec(), b"from :4\n".to_vec()),
        ];
        let annotated = BTreeSet::from([b"refs/tags/v2".to_vec()]);
        let mut out = Vec::new();

        flush_lightweight_tag_resets(&mut buffered, &annotated, &mut out)
            .expect("flush should succeed");

        assert!(buffered.is_empty(), "buffer should be consumed");
        let text = String::from_utf8(out).expect("output should be utf8");
        assert!(text.contains("reset refs/tags/v1\nfrom :1\n"));
        assert!(
            !text.contains("from :2\n"),
            "duplicate reset should be suppressed"
        );
        assert!(
            !text.contains("refs/tags/v2"),
            "annotated tag should be skipped"
        );
        assert!(text.contains("reset refs/tags/v3\nfrom :4\n"));
    }
}
