use std::borrow::Cow;

use crate::pathutil::{
    dequote_c_style_bytes, encode_path_for_fi_with_policy, enquote_c_style_bytes,
    needs_c_style_quote, PathCompatEvent,
};
use crate::plan::PathPolicy;

#[derive(Debug)]
pub(crate) enum FileChange<'a> {
    DeleteAll,
    Modify {
        mode: &'a [u8],
        id: &'a [u8],
        path: Cow<'a, [u8]>,
    },
    Delete {
        path: Cow<'a, [u8]>,
    },
    Copy {
        src: Cow<'a, [u8]>,
        dst: Cow<'a, [u8]>,
    },
    Rename {
        src: Cow<'a, [u8]>,
        dst: Cow<'a, [u8]>,
    },
}

impl FileChange<'_> {
    fn selected(&self, policy: &PathPolicy) -> Option<bool> {
        match self {
            Self::DeleteAll => None,
            Self::Modify { path, .. } | Self::Delete { path } => Some(policy.should_keep(&[path])),
            Self::Copy { src, dst } | Self::Rename { src, dst } => {
                Some(policy.should_keep(&[src, dst]))
            }
        }
    }
}

/// The final path extends to the end of the record, including unquoted
/// spaces. Keep the original encoded bytes available to the stream handler.
pub(crate) fn modify_fields(line: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let mut fields = line.strip_prefix(b"M ")?.splitn(3, |&b| b == b' ');
    Some((fields.next()?, fields.next()?, fields.next()?))
}

pub(crate) fn final_path(input: &[u8]) -> Option<Cow<'_, [u8]>> {
    if input.starts_with(b"\"") {
        let (path, tail) = parse_path(input)?;
        return is_line_end(tail).then_some(path);
    }
    let path = input.strip_suffix(b"\n").unwrap_or(input);
    let path = path.strip_suffix(b"\r").unwrap_or(path);
    (!path.is_empty()).then_some(Cow::Borrowed(path))
}

pub(crate) fn submodule_error() -> std::io::Error {
    std::io::Error::other(concat!(
        "path conflict: rewriting a submodule without its matching .gitmodules entry is unsafe. ",
        "Keep the submodule and .gitmodules at their original paths or exclude both."
    ))
}

/// Git stores the submodule path inside the configuration blob. Moving a
/// gitlink alone leaves a broken checkout, even though Git's fsck succeeds.
pub(crate) fn compatible_gitlink(path: &[u8], target: Option<&[u8]>, policy: &PathPolicy) -> bool {
    let modules = b".gitmodules";
    let keep_modules = policy.should_keep(&[modules]);
    match target {
        Some(new) => path == new && keep_modules && policy.rewrite(modules.to_vec()) == modules,
        None => !keep_modules,
    }
}

// Parse a fast-export filechange line we care about. Returns None if the line
// is not recognized as a supported filechange directive.
pub(crate) fn parse_file_change_line(line: &[u8]) -> Option<FileChange<'_>> {
    if line == b"deleteall\n" || line == b"deleteall\r\n" || line == b"deleteall" {
        return Some(FileChange::DeleteAll);
    }
    if line.len() < 2 {
        return None;
    }
    match line[0] {
        b'M' => {
            let (mode, id, path) = modify_fields(line)?;
            Some(FileChange::Modify {
                mode,
                id,
                path: final_path(path)?,
            })
        }
        b'D' => Some(FileChange::Delete {
            path: final_path(line.strip_prefix(b"D ")?)?,
        }),
        b'C' | b'R' => {
            let (src, tail) = parse_path(line[1..].strip_prefix(b" ")?)?;
            let dst = final_path(tail.strip_prefix(b" ")?)?;
            Some(if line[0] == b'C' {
                FileChange::Copy { src, dst }
            } else {
                FileChange::Rename { src, dst }
            })
        }
        _ => None,
    }
}

fn parse_path(input: &[u8]) -> Option<(Cow<'_, [u8]>, &[u8])> {
    if input.is_empty() {
        return None;
    }
    if input[0] == b'"' {
        let mut idx = 1usize;
        while idx < input.len() {
            if input[idx] == b'"' {
                let mut backslashes = 0usize;
                let mut j = idx;
                while j > 0 && input[j - 1] == b'\\' {
                    backslashes += 1;
                    j -= 1;
                }
                if backslashes % 2 == 1 {
                    idx += 1;
                    continue;
                }
                let decoded = dequote_c_style_bytes(&input[1..idx]);
                let rest = &input[idx + 1..];
                return Some((Cow::Owned(decoded), rest));
            }
            idx += 1;
        }
        None
    } else {
        let mut idx = 0usize;
        while idx < input.len() {
            let b = input[idx];
            if b == b' ' || b == b'\n' || b == b'\r' {
                return Some((Cow::Borrowed(&input[..idx]), &input[idx..]));
            }
            idx += 1;
        }
        Some((Cow::Borrowed(input), &input[input.len()..]))
    }
}

fn is_line_end(rest: &[u8]) -> bool {
    if rest.is_empty() {
        return true;
    }
    matches!(rest, b"\n" | b"\r\n" | b"\r")
}

pub struct HandleFileChangeOutcome {
    pub line: Option<Vec<u8>>,
    pub path_compat_events: Vec<PathCompatEvent>,
}

/// Quoting is sufficient for existing Git names on Unix. Only an explicit
/// rename or the Windows compatibility policy may change their raw bytes.
pub(crate) fn project_path(
    path: &[u8],
    policy: &PathPolicy,
) -> Result<(Option<Vec<u8>>, Option<PathCompatEvent>), String> {
    let rewritten = policy.rewrite(path.to_vec());
    if !cfg!(windows) {
        if !needs_c_style_quote(&rewritten) {
            return Ok((Some(rewritten), None));
        }
        if rewritten == path && !path.contains(&0) {
            return Ok((Some(enquote_c_style_bytes(path)), None));
        }
    }
    encode_path_for_fi_with_policy(&rewritten, policy.path_compat_policy)
}

fn encode_path_with_policy(
    path: &[u8],
    policy: &PathPolicy,
    path_compat_events: &mut Vec<PathCompatEvent>,
) -> Result<Option<Vec<u8>>, String> {
    let (encoded, event) = project_path(path, policy)?;
    if let Some(e) = event {
        path_compat_events.push(e);
    }
    Ok(encoded)
}

/// An unquoted path can be reused only if fast-import accepts it unchanged.
/// Quoted input may require normalization even when the decoded name is plain.
fn reusable_encoding(change: &FileChange<'_>, line: &[u8], policy: &PathPolicy) -> bool {
    if cfg!(windows)
        || !policy.path_renames.is_empty()
        || !line.ends_with(b"\n")
        || line.ends_with(b"\r\n")
    {
        return false;
    }
    let plain =
        |path: &Cow<'_, [u8]>| matches!(path, Cow::Borrowed(bytes) if !needs_c_style_quote(bytes));
    match change {
        FileChange::Modify { path, .. } | FileChange::Delete { path } => plain(path),
        FileChange::Copy { src, dst } | FileChange::Rename { src, dst } => plain(src) && plain(dst),
        FileChange::DeleteAll => true,
    }
}

/// Public compatibility helpers return an owned line. The stream can borrow
/// unchanged input until it appends that line to the commit.
pub fn handle_file_change_with_policy(
    line: &[u8],
    policy: &PathPolicy,
) -> Result<HandleFileChangeOutcome, String> {
    let change = filter_change(line, policy)?;
    Ok(HandleFileChangeOutcome {
        line: change.line.map(Cow::into_owned),
        path_compat_events: change.path_compat_events,
    })
}

pub(crate) struct FilteredChange<'a> {
    pub line: Option<Cow<'a, [u8]>>,
    pub path_compat_events: Vec<PathCompatEvent>,
    /// Selection of the original change, before compatibility or blob rules.
    /// A copy or rename counts once. A deleteall directive has no pathname.
    pub selected: Option<bool>,
}

pub(crate) fn filter_change<'a>(
    line: &'a [u8],
    policy: &PathPolicy,
) -> Result<FilteredChange<'a>, String> {
    let mut result = FilteredChange {
        line: Some(Cow::Borrowed(line)),
        path_compat_events: Vec::new(),
        selected: None,
    };
    let Some(change) = parse_file_change_line(line) else {
        return Ok(result);
    };
    result.selected = change.selected(policy);
    if result.selected == Some(false) {
        result.line = None;
        return Ok(result);
    }
    if reusable_encoding(&change, line, policy) {
        return Ok(result);
    }
    let mut encode =
        |path: &[u8]| encode_path_with_policy(path, policy, &mut result.path_compat_events);
    let rebuilt = match change {
        FileChange::DeleteAll => return Ok(result),
        FileChange::Modify { mode, id, path } => {
            encode(&path)?.map(|p| [b"M ".as_slice(), mode, b" ", id, b" ", &p, b"\n"].concat())
        }
        FileChange::Delete { path } => {
            encode(&path)?.map(|p| [b"D ".as_slice(), &p, b"\n"].concat())
        }
        FileChange::Copy { src, dst } | FileChange::Rename { src, dst } => {
            if let Some(src) = encode(&src)? {
                encode(&dst)?.map(|dst| [&line[..2], &src, b" ", &dst, b"\n"].concat())
            } else {
                None
            }
        }
    };
    result.line = rebuilt.map(Cow::Owned);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn can_passthrough_file_change_line(line: &[u8], policy: &PathPolicy) -> bool {
        matches!(
            filter_change(line, policy).unwrap().line,
            Some(Cow::Borrowed(_))
        )
    }

    // Passthrough is intentionally disabled on Windows (paths always require
    // sanitization), so this acceptance case only holds on other platforms.
    #[cfg(not(windows))]
    #[test]
    fn passthrough_accepts_simple_modify_when_no_path_rules() {
        let policy = PathPolicy::default();
        assert!(can_passthrough_file_change_line(
            b"M 100644 :42 src/main.rs\n",
            &policy
        ));
    }

    #[cfg(windows)]
    #[test]
    fn passthrough_disabled_on_windows_even_without_path_rules() {
        let policy = PathPolicy::default();
        assert!(!can_passthrough_file_change_line(
            b"M 100644 :42 src/main.rs\n",
            &policy
        ));
    }

    #[test]
    fn passthrough_rejects_quoted_path() {
        let policy = PathPolicy::default();
        assert!(!can_passthrough_file_change_line(
            b"M 100644 :42 \"src/my module.rs\"\n",
            &policy
        ));
    }

    #[test]
    fn passthrough_rejects_crlf_that_would_be_normalized() {
        let policy = PathPolicy::default();
        assert!(!can_passthrough_file_change_line(
            b"M 100644 :42 src/main.rs\r\n",
            &policy
        ));
    }

    #[test]
    fn a_plain_path_still_requires_selection_and_renaming() {
        let mut policy = PathPolicy {
            paths: vec![b"src/".to_vec()],
            ..PathPolicy::default()
        };
        assert!(filter_change(b"D docs/readme\n", &policy)
            .unwrap()
            .line
            .is_none());
        let line = b"M 100644 :42 src/main.rs\n";
        assert_eq!(
            can_passthrough_file_change_line(line, &policy),
            !cfg!(windows)
        );
        policy
            .path_renames
            .push((b"src/".to_vec(), b"lib/".to_vec()));
        let out = filter_change(line, &policy).unwrap();
        assert_eq!(
            out.line.as_deref(),
            Some(b"M 100644 :42 lib/main.rs\n".as_slice())
        );
    }
}
