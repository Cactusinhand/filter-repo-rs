//! Protocol handling for annotated tags and deferred lightweight tag resets.
use std::collections::BTreeSet;
use std::io::{self, Write};

use crate::commit_policy::EmittedMarks;
use crate::message::MessagePolicy;
use crate::object_id::ObjectFormat;
use crate::plan::RefPolicy;
use crate::ports::{HistorySource, TagBinding};
use crate::stream_io::{write_data, StreamInput, StreamOutput};

pub(crate) struct TagProcessContext<'a, 'io, 'dump> {
    pub output: &'a mut StreamOutput<'io, 'dump>,
    pub history: &'a dyn HistorySource,
    pub resets: &'a mut Vec<(Vec<u8>, Vec<u8>)>,
    pub messages: &'a MessagePolicy,
    pub policy: &'a RefPolicy,
    pub annotated_tag_refs: &'a mut BTreeSet<Vec<u8>>,
    pub ref_renames: &'a mut BTreeSet<(Vec<u8>, Vec<u8>)>,
    pub emitted_marks: &'a mut EmittedMarks,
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
    ctx: TagProcessContext<'_, '_, '_>,
) -> io::Result<()> {
    let Some(name) = short_name(first_line) else {
        return Ok(());
    };
    let mut headers = Vec::new();
    let payload = loop {
        let mut line = Vec::with_capacity(256);
        if input.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete tag payload",
            ));
        }
        if line.starts_with(b"data ") {
            break input.read_data(&line)?;
        }
        headers.push(line);
    };

    let original_id = headers
        .iter()
        .find_map(|line| line.strip_prefix(b"original-oid ")?.strip_suffix(b"\n"));
    // fast-export repeats an outer tag's name on each intermediate
    // annotation. fast-import embeds that name in the object itself.
    let binding = match original_id {
        Some(oid) => ctx.history.tag_binding(name, oid)?,
        None => TagBinding::Direct,
    };
    let renamed = ctx.policy.tag_name(name);
    let tag_name = match binding {
        TagBinding::Direct => renamed.as_ref(),
        TagBinding::Alias(destination) | TagBinding::Nested(destination) => destination,
    };
    let mark = headers
        .iter()
        .find_map(|header| crate::commit_policy::parse_mark_number(header));
    let temporary = !matches!(binding, TagBinding::Direct);
    if temporary && mark.is_none() {
        return Err(io::Error::other(
            "nested or aliased annotations need git fast-export --mark-tags (Git 2.24 or newer)",
        ));
    }
    if !matches!(binding, TagBinding::Nested(_)) {
        let target = [b"refs/tags/".as_slice(), renamed.as_ref()].concat();
        if !ctx.annotated_tag_refs.insert(target.clone()) {
            return Ok(());
        }
        if let (TagBinding::Alias(_), Some(mark)) = (&binding, mark) {
            // Git reset only accepts commit marks. Resolve an alias to the
            // rewritten tag mark during normal ref publication instead.
            ctx.resets
                .push((target.clone(), format!(":{mark}").into_bytes()));
        }
        if renamed.as_ref() != name {
            let original = [b"refs/tags/".as_slice(), name].concat();
            ctx.ref_renames.insert((original, target));
        }
    }

    // get-mark is a top-level command. Resolve message references before
    // writing even the first header of this tag.
    let payload = ctx.output.rewrite_message(ctx.messages, payload, mark)?;
    ctx.output.write_all(b"tag ")?;
    ctx.output.write_all(tag_name)?;
    ctx.output.write_all(b"\n")?;
    for header in &headers {
        ctx.output.write_all(header)?;
    }
    if let Some(mark) = mark {
        ctx.emitted_marks.insert(mark);
        let target = headers
            .iter()
            .find_map(|line| crate::commit_policy::parse_from_mark(line))
            .unwrap_or(0);
        ctx.output.links.tags.push((mark, target));
        if !temporary {
            ctx.output
                .links
                .tip(&[b"refs/tags/".as_slice(), tag_name].concat(), mark);
        }
    }
    write_data(ctx.output, &payload)?;
    if temporary {
        // Keep the mark for the following layer, but do not publish an
        // additional ref. A selected inner tag has its own export record.
        let width = original_id
            .and_then(ObjectFormat::from_hex)
            .ok_or_else(|| io::Error::other("invalid nested tag object ID"))?
            .hex_len();
        ctx.output.write_all(b"\nreset refs/tags/")?;
        ctx.output.write_all(tag_name)?;
        writeln!(ctx.output, "\nfrom {:0width$}", 0)?;
    }
    Ok(())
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
