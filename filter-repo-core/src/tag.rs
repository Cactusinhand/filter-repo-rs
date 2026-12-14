//! Protocol handling for annotated tags and deferred lightweight tag resets.
use std::collections::{BTreeSet, HashSet};
use std::io::{self, Write};

use crate::message::{MessagePolicy, ShortHashMapper};
use crate::plan::RefPolicy;
use crate::stream_io::{write_data, StreamInput};

pub(crate) struct TagProcessContext<'a> {
    pub output: &'a mut dyn Write,
    pub messages: &'a MessagePolicy,
    pub short_mapper: Option<&'a ShortHashMapper>,
    pub policy: &'a RefPolicy,
    pub annotated_tag_refs: &'a mut BTreeSet<Vec<u8>>,
    pub ref_renames: &'a mut BTreeSet<(Vec<u8>, Vec<u8>)>,
    pub emitted_marks: &'a mut HashSet<u32>,
}

fn short_name(line: &[u8]) -> Option<&[u8]> {
    let name = line.strip_prefix(b"tag ")?;
    Some(name.strip_suffix(b"\n").unwrap_or(name))
}

pub(crate) fn precheck_duplicate_tag(
    line: &[u8],
    policy: &RefPolicy,
    annotated: &BTreeSet<Vec<u8>>,
) -> bool {
    let Some(name) = short_name(line) else {
        return false;
    };
    policy.tag_rename.is_some()
        && annotated.contains(&[b"refs/tags/".as_slice(), policy.tag_name(name).as_ref()].concat())
}

pub(crate) fn process_tag_block(
    first_line: &[u8],
    input: &mut StreamInput<'_, '_>,
    ctx: TagProcessContext<'_>,
) -> io::Result<()> {
    let Some(name) = short_name(first_line) else {
        return Ok(());
    };
    let mut headers = Vec::new();
    let payload = loop {
        let mut line = Vec::with_capacity(256);
        if input.read_line(&mut line)? == 0 {
            return Ok(());
        }
        if line.starts_with(b"data ") {
            break input.read_data(&line)?;
        }
        headers.push(line);
    };

    let renamed = ctx.policy.tag_name(name);
    let target = [b"refs/tags/".as_slice(), renamed.as_ref()].concat();
    if !ctx.annotated_tag_refs.insert(target.clone()) {
        return Ok(());
    }
    if renamed.as_ref() != name {
        let original = [b"refs/tags/".as_slice(), name].concat();
        ctx.ref_renames.insert((original, target));
    }

    ctx.output.write_all(b"tag ")?;
    ctx.output.write_all(&renamed)?;
    ctx.output.write_all(b"\n")?;
    for header in headers {
        ctx.output.write_all(&header)?;
        if let Some(mark) = crate::commit_policy::parse_mark_number(&header) {
            ctx.emitted_marks.insert(mark);
        }
    }
    let payload = ctx.messages.rewrite(payload, ctx.short_mapper);
    write_data(ctx.output, &payload)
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
