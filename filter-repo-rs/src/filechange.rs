use crate::opts::Options;
use crate::pathutil::{
    dequote_c_style_bytes, encode_path_for_fi_with_policy, needs_c_style_quote, PathCompatEvent,
};
use crate::plan::PathPolicy;

#[derive(Debug)]
enum FileChange {
    DeleteAll,
    Modify {
        mode: Vec<u8>,
        id: Vec<u8>,
        path: Vec<u8>,
    },
    Delete {
        path: Vec<u8>,
    },
    Copy {
        src: Vec<u8>,
        dst: Vec<u8>,
    },
    Rename {
        src: Vec<u8>,
        dst: Vec<u8>,
    },
}

impl FileChange {
    fn selected(&self, policy: &PathPolicy) -> bool {
        match self {
            Self::DeleteAll => true,
            Self::Modify { path, .. } | Self::Delete { path } => policy.should_keep(&[path]),
            Self::Copy { src, dst } | Self::Rename { src, dst } => policy.should_keep(&[src, dst]),
        }
    }
}

/// Observe the original change, before blob limits can turn a modification
/// into a deletion. One copy or rename is one change even if both paths match.
pub(crate) fn selected_change(line: &[u8], policy: &PathPolicy) -> Option<bool> {
    match parse_file_change_line(line)? {
        FileChange::DeleteAll => None,
        change => Some(change.selected(policy)),
    }
}

// Parse a fast-export filechange line we care about. Returns None if the line
// is not recognized as a supported filechange directive.
fn parse_file_change_line(line: &[u8]) -> Option<FileChange> {
    if line == b"deleteall\n" || line == b"deleteall\r\n" || line == b"deleteall" {
        return Some(FileChange::DeleteAll);
    }
    if line.len() < 2 {
        return None;
    }
    match line[0] {
        b'M' => {
            if line.get(1).copied() != Some(b' ') {
                return None;
            }
            let rest = &line[2..];
            let space1 = rest.iter().position(|&b| b == b' ')?;
            let mode = rest[..space1].to_vec();
            let rest = &rest[space1 + 1..];
            let space2 = rest.iter().position(|&b| b == b' ')?;
            let id = rest[..space2].to_vec();
            let rest = &rest[space2 + 1..];
            let (path, tail) = parse_path(rest)?;
            if !is_line_end(tail) {
                return None;
            }
            Some(FileChange::Modify { mode, id, path })
        }
        b'D' => {
            if line.get(1).copied() != Some(b' ') {
                return None;
            }
            let rest = &line[2..];
            let (path, tail) = parse_path(rest)?;
            if !is_line_end(tail) {
                return None;
            }
            Some(FileChange::Delete { path })
        }
        b'C' => {
            if line.get(1).copied() != Some(b' ') {
                return None;
            }
            let rest = &line[2..];
            let (src, tail) = parse_path(rest)?;
            let tail = tail.strip_prefix(b" ")?;
            let (dst, tail) = parse_path(tail)?;
            if !is_line_end(tail) {
                return None;
            }
            Some(FileChange::Copy { src, dst })
        }
        b'R' => {
            if line.get(1).copied() != Some(b' ') {
                return None;
            }
            let rest = &line[2..];
            let (src, tail) = parse_path(rest)?;
            let tail = tail.strip_prefix(b" ")?;
            let (dst, tail) = parse_path(tail)?;
            if !is_line_end(tail) {
                return None;
            }
            Some(FileChange::Rename { src, dst })
        }
        _ => None,
    }
}

fn parse_path(input: &[u8]) -> Option<(Vec<u8>, &[u8])> {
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
                return Some((decoded, rest));
            }
            idx += 1;
        }
        None
    } else {
        let mut idx = 0usize;
        while idx < input.len() {
            let b = input[idx];
            if b == b' ' || b == b'\n' || b == b'\r' {
                return Some((input[..idx].to_vec(), &input[idx..]));
            }
            idx += 1;
        }
        Some((input.to_vec(), &input[input.len()..]))
    }
}

fn is_line_end(rest: &[u8]) -> bool {
    if rest.is_empty() {
        return true;
    }
    matches!(rest, b"\n" | b"\r\n" | b"\r")
}

// Return Some(new_line) if the filechange should be kept (possibly rebuilt), None to drop.
pub struct HandleFileChangeOutcome {
    pub line: Option<Vec<u8>>,
    pub path_compat_events: Vec<PathCompatEvent>,
}

fn encode_path_with_policy(
    path: &[u8],
    policy: &PathPolicy,
    path_compat_events: &mut Vec<PathCompatEvent>,
) -> Result<Option<Vec<u8>>, String> {
    let (encoded, event) = encode_path_for_fi_with_policy(path, policy.path_compat_policy)?;
    if let Some(e) = event {
        path_compat_events.push(e);
    }
    Ok(encoded)
}

fn is_plain_fast_import_path(path: &[u8]) -> bool {
    !path.is_empty() && path.first() != Some(&b'"') && !needs_c_style_quote(path)
}

fn can_passthrough_file_change_line(line: &[u8], policy: &PathPolicy) -> bool {
    if cfg!(windows) || !policy.can_passthrough() {
        return false;
    }

    let Some(body) = line.strip_suffix(b"\n") else {
        return false;
    };
    if body.ends_with(b"\r") {
        return false;
    }
    if body == b"deleteall" {
        return true;
    }

    let mut parts = body.split(|b| *b == b' ');
    match parts.next() {
        Some(b"M") => {
            let Some(mode) = parts.next() else {
                return false;
            };
            let Some(id) = parts.next() else {
                return false;
            };
            let Some(path) = parts.next() else {
                return false;
            };
            !mode.is_empty()
                && !id.is_empty()
                && is_plain_fast_import_path(path)
                && parts.next().is_none()
        }
        Some(b"D") => {
            let Some(path) = parts.next() else {
                return false;
            };
            is_plain_fast_import_path(path) && parts.next().is_none()
        }
        Some(b"C" | b"R") => {
            let Some(src) = parts.next() else {
                return false;
            };
            let Some(dst) = parts.next() else {
                return false;
            };
            is_plain_fast_import_path(src)
                && is_plain_fast_import_path(dst)
                && parts.next().is_none()
        }
        _ => false,
    }
}

// Return Some(new_line) if the filechange should be kept (possibly rebuilt), None to drop.
pub(crate) fn handle_file_change_with_policy(
    line: &[u8],
    policy: &PathPolicy,
) -> Result<HandleFileChangeOutcome, String> {
    if can_passthrough_file_change_line(line, policy) {
        return Ok(HandleFileChangeOutcome {
            line: Some(line.to_vec()),
            path_compat_events: Vec::new(),
        });
    }

    let parsed = match parse_file_change_line(line) {
        Some(p) => p,
        None => {
            return Ok(HandleFileChangeOutcome {
                line: Some(line.to_vec()),
                path_compat_events: Vec::new(),
            });
        }
    };

    if !parsed.selected(policy) {
        return Ok(HandleFileChangeOutcome {
            line: None,
            path_compat_events: Vec::new(),
        });
    }

    let mut path_compat_events = Vec::new();
    match parsed {
        FileChange::DeleteAll => Ok(HandleFileChangeOutcome {
            line: Some(line.to_vec()),
            path_compat_events,
        }),
        FileChange::Modify { mode, id, path } => {
            let new_path = policy.rewrite(path);
            let enc = match encode_path_with_policy(&new_path, policy, &mut path_compat_events)? {
                Some(enc) => enc,
                None => {
                    return Ok(HandleFileChangeOutcome {
                        line: None,
                        path_compat_events,
                    });
                }
            };
            let mut rebuilt = Vec::with_capacity(line.len() + new_path.len());
            rebuilt.extend_from_slice(b"M ");
            rebuilt.extend_from_slice(&mode);
            rebuilt.push(b' ');
            rebuilt.extend_from_slice(&id);
            rebuilt.push(b' ');
            rebuilt.extend_from_slice(&enc);
            rebuilt.push(b'\n');
            Ok(HandleFileChangeOutcome {
                line: Some(rebuilt),
                path_compat_events,
            })
        }
        FileChange::Delete { path } => {
            let new_path = policy.rewrite(path);
            let enc = match encode_path_with_policy(&new_path, policy, &mut path_compat_events)? {
                Some(enc) => enc,
                None => {
                    return Ok(HandleFileChangeOutcome {
                        line: None,
                        path_compat_events,
                    });
                }
            };
            let mut rebuilt = Vec::with_capacity(2 + new_path.len() + 2);
            rebuilt.extend_from_slice(b"D ");
            rebuilt.extend_from_slice(&enc);
            rebuilt.push(b'\n');
            Ok(HandleFileChangeOutcome {
                line: Some(rebuilt),
                path_compat_events,
            })
        }
        FileChange::Copy { src, dst } => {
            let new_src = policy.rewrite(src);
            let new_dst = policy.rewrite(dst);
            let enc_src = match encode_path_with_policy(&new_src, policy, &mut path_compat_events)?
            {
                Some(enc) => enc,
                None => {
                    return Ok(HandleFileChangeOutcome {
                        line: None,
                        path_compat_events,
                    });
                }
            };
            let enc_dst = match encode_path_with_policy(&new_dst, policy, &mut path_compat_events)?
            {
                Some(enc) => enc,
                None => {
                    return Ok(HandleFileChangeOutcome {
                        line: None,
                        path_compat_events,
                    });
                }
            };
            let mut rebuilt = Vec::with_capacity(line.len() + new_src.len() + new_dst.len());
            rebuilt.extend_from_slice(b"C ");
            rebuilt.extend_from_slice(&enc_src);
            rebuilt.push(b' ');
            rebuilt.extend_from_slice(&enc_dst);
            rebuilt.push(b'\n');
            Ok(HandleFileChangeOutcome {
                line: Some(rebuilt),
                path_compat_events,
            })
        }
        FileChange::Rename { src, dst } => {
            let new_src = policy.rewrite(src);
            let new_dst = policy.rewrite(dst);
            let enc_src = match encode_path_with_policy(&new_src, policy, &mut path_compat_events)?
            {
                Some(enc) => enc,
                None => {
                    return Ok(HandleFileChangeOutcome {
                        line: None,
                        path_compat_events,
                    });
                }
            };
            let enc_dst = match encode_path_with_policy(&new_dst, policy, &mut path_compat_events)?
            {
                Some(enc) => enc,
                None => {
                    return Ok(HandleFileChangeOutcome {
                        line: None,
                        path_compat_events,
                    });
                }
            };
            let mut rebuilt = Vec::with_capacity(line.len() + new_src.len() + new_dst.len());
            rebuilt.extend_from_slice(b"R ");
            rebuilt.extend_from_slice(&enc_src);
            rebuilt.push(b' ');
            rebuilt.extend_from_slice(&enc_dst);
            rebuilt.push(b'\n');
            Ok(HandleFileChangeOutcome {
                line: Some(rebuilt),
                path_compat_events,
            })
        }
    }
}

/// Compatibility wrapper for callers that still provide the legacy options DTO.
#[doc(hidden)]
pub fn handle_file_change_line(
    line: &[u8],
    opts: &Options,
) -> Result<HandleFileChangeOutcome, String> {
    handle_file_change_with_policy(line, &opts.path_policy())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Passthrough is intentionally disabled on Windows (paths always require
    // sanitization), so this acceptance case only holds on other platforms.
    #[cfg(not(windows))]
    #[test]
    fn passthrough_accepts_simple_modify_when_no_path_rules() {
        let policy = Options::default().path_policy();
        assert!(can_passthrough_file_change_line(
            b"M 100644 :42 src/main.rs\n",
            &policy
        ));
    }

    #[cfg(windows)]
    #[test]
    fn passthrough_disabled_on_windows_even_without_path_rules() {
        let policy = Options::default().path_policy();
        assert!(!can_passthrough_file_change_line(
            b"M 100644 :42 src/main.rs\n",
            &policy
        ));
    }

    #[test]
    fn passthrough_rejects_quoted_path() {
        let policy = Options::default().path_policy();
        assert!(!can_passthrough_file_change_line(
            b"M 100644 :42 \"src/my module.rs\"\n",
            &policy
        ));
    }

    #[test]
    fn passthrough_rejects_crlf_that_would_be_normalized() {
        let policy = Options::default().path_policy();
        assert!(!can_passthrough_file_change_line(
            b"M 100644 :42 src/main.rs\r\n",
            &policy
        ));
    }

    #[test]
    fn passthrough_rejects_when_path_rules_are_configured() {
        let opts = Options {
            paths: vec![b"src/".to_vec()],
            ..Options::default()
        };
        let policy = opts.path_policy();
        assert!(!can_passthrough_file_change_line(
            b"M 100644 :42 src/main.rs\n",
            &policy
        ));
    }
}
