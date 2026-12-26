#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PathCompatPolicy {
    #[default]
    Sanitize,
    Skip,
    Error,
}

impl PathCompatPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            PathCompatPolicy::Sanitize => "sanitize",
            PathCompatPolicy::Skip => "skip",
            PathCompatPolicy::Error => "error",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "sanitize" => Some(PathCompatPolicy::Sanitize),
            "skip" => Some(PathCompatPolicy::Skip),
            "error" => Some(PathCompatPolicy::Error),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathCompatAction {
    Sanitized,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathCompatEvent {
    pub action: PathCompatAction,
    pub original: Vec<u8>,
    pub rewritten: Option<Vec<u8>>,
    pub reason: String,
}

fn windows_path_compat_reasons(path: &[u8]) -> Vec<&'static str> {
    let mut reasons = Vec::new();
    if path
        .iter()
        .any(|b| matches!(*b, b'<' | b'>' | b':' | b'"' | b'|' | b'?' | b'*'))
    {
        reasons.push("contains one or more Windows-forbidden characters");
    }
    let trailing_invalid = path
        .rsplit(|&c| c == b'/')
        .next()
        .and_then(|comp| comp.last())
        .is_some_and(|c| *c == b'.' || *c == b' ');
    if trailing_invalid {
        reasons.push("final path component ends with '.' or space");
    }
    reasons
}

fn summarize_windows_path_compat_reason(path: &[u8]) -> String {
    let reasons = windows_path_compat_reasons(path);
    if reasons.is_empty() {
        "path is incompatible with Windows filename rules".to_string()
    } else {
        reasons.join("; ")
    }
}

pub fn format_path_bytes_for_report(path: &[u8]) -> String {
    let mut out = String::with_capacity(path.len() + 2);
    out.push('"');
    for &b in path {
        for c in std::ascii::escape_default(b) {
            out.push(c as char);
        }
    }
    out.push('"');
    out
}

pub fn apply_path_compat_policy(
    path: &[u8],
    policy: PathCompatPolicy,
) -> Result<(Option<Vec<u8>>, Option<PathCompatEvent>), String> {
    if !cfg!(windows) {
        return Ok((Some(path.to_vec()), None));
    }

    let sanitized = sanitize_invalid_windows_path_bytes(path);
    if sanitized == path {
        return Ok((Some(path.to_vec()), None));
    }

    let reason = summarize_windows_path_compat_reason(path);
    match policy {
        PathCompatPolicy::Sanitize => Ok((
            Some(sanitized.clone()),
            Some(PathCompatEvent {
                action: PathCompatAction::Sanitized,
                original: path.to_vec(),
                rewritten: Some(sanitized),
                reason,
            }),
        )),
        PathCompatPolicy::Skip => Ok((
            None,
            Some(PathCompatEvent {
                action: PathCompatAction::Skipped,
                original: path.to_vec(),
                rewritten: None,
                reason,
            }),
        )),
        PathCompatPolicy::Error => Err(format!(
            "--path-compat-policy=error rejected path {} ({})",
            format_path_bytes_for_report(path),
            reason
        )),
    }
}

#[allow(dead_code)]
#[cfg(windows)]
pub fn sanitize_invalid_windows_path_bytes(p: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(p.len());
    for &b in p {
        let nb = match b {
            b'<' | b'>' | b':' | b'"' | b'|' | b'?' | b'*' => b'_',
            _ => b,
        };
        out.push(nb);
    }
    if let Some(pos) = out
        .rsplit(|&c| c == b'/')
        .next()
        .map(|comp| out.len() - comp.len())
    {
        let (head, tail) = out.split_at(pos);
        let mut t = tail.to_vec();
        while t.last().is_some_and(|c| *c == b'.' || *c == b' ') {
            t.pop();
        }
        let mut combined = head.to_vec();
        combined.extend_from_slice(&t);
        return combined;
    }
    let mut o = out;
    while o.last().is_some_and(|c| *c == b'.' || *c == b' ') {
        o.pop();
    }
    o
}

#[allow(dead_code)]
#[cfg(not(windows))]
pub fn sanitize_invalid_windows_path_bytes(p: &[u8]) -> Vec<u8> {
    p.to_vec()
}

#[allow(dead_code)]
pub fn dequote_c_style_bytes(s: &[u8]) -> Vec<u8> {
    // Git quotes the ASCII control characters 7..=13 with single letters.
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0usize;
    while i < s.len() {
        let b = s[i];
        i += 1;
        if b != b'\\' {
            out.push(b);
            continue;
        }
        if i >= s.len() {
            out.push(b'\\');
            break;
        }
        let c = s[i];
        i += 1;
        match c {
            b'\\' => out.push(b'\\'),
            b'"' => out.push(b'"'),
            b'a' => out.push(0x07),
            b'b' => out.push(0x08),
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'v' => out.push(0x0b),
            b'f' => out.push(0x0c),
            b'r' => out.push(b'\r'),
            b'0'..=b'7' => {
                // up to 3 octal digits; we already consumed one
                let mut val: u32 = (c - b'0') as u32;
                let mut count = 0;
                while count < 2 && i < s.len() {
                    let d = s[i];
                    if !(b'0'..=b'7').contains(&d) {
                        break;
                    }
                    i += 1;
                    count += 1;
                    val = (val << 3) | (d - b'0') as u32;
                }
                out.push(val as u8);
            }
            other => {
                out.push(other);
            }
        }
    }
    out
}

#[allow(dead_code)]
pub fn enquote_c_style_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 2);
    out.push(b'"');
    for &b in bytes {
        match b {
            b'"' => {
                out.extend_from_slice(b"\\\"");
            }
            b'\\' => {
                out.extend_from_slice(b"\\\\");
            }
            b'\n' => {
                out.extend_from_slice(b"\\n");
            }
            b'\t' => {
                out.extend_from_slice(b"\\t");
            }
            b'\r' => {
                out.extend_from_slice(b"\\r");
            }
            0x00..=0x1F | 0x7F..=0xFF => {
                // use 3-digit octal
                let o1 = ((b >> 6) & 0x7) + b'0';
                let o2 = ((b >> 3) & 0x7) + b'0';
                let o3 = (b & 0x7) + b'0';
                out.push(b'\\');
                out.push(o1);
                out.push(o2);
                out.push(o3);
            }
            _ => out.push(b),
        }
    }
    out.push(b'"');
    out
}

enum PathLikeKind {
    Path,
    Glob,
}

impl PathLikeKind {
    fn empty_error(&self) -> &'static str {
        match self {
            PathLikeKind::Path => "empty path not allowed",
            PathLikeKind::Glob => "empty glob not allowed",
        }
    }

    fn absolute_windows_error(&self) -> &'static str {
        match self {
            PathLikeKind::Path => {
                "do not use absolute Windows drive paths; use repo-relative with '/'"
            }
            PathLikeKind::Glob => {
                "do not use absolute Windows drive paths in globs; use repo-relative with '/'"
            }
        }
    }

    fn absolute_prefix_error(&self) -> &'static str {
        match self {
            PathLikeKind::Path => {
                "do not use absolute paths; paths are relative to the repo toplevel and must not start with '/' or '//'"
            }
            PathLikeKind::Glob => "do not use absolute paths in globs; patterns are repo-relative",
        }
    }

    fn absolute_after_normalization_error(&self) -> &'static str {
        match self {
            PathLikeKind::Path => {
                "do not use absolute paths; paths are relative to the repo toplevel"
            }
            PathLikeKind::Glob => "do not use absolute paths in globs; patterns are repo-relative",
        }
    }

    fn dot_segment_error(&self) -> &'static str {
        match self {
            PathLikeKind::Path => {
                "do not use '.' or '..' in paths; specify repo-relative canonical paths"
            }
            PathLikeKind::Glob => {
                "do not use '.' or '..' in globs; specify repo-relative canonical patterns"
            }
        }
    }
}

fn normalize_path_like_bytes(
    bytes: &[u8],
    allow_empty: bool,
    kind: PathLikeKind,
) -> Result<Vec<u8>, String> {
    if bytes.is_empty() {
        if allow_empty {
            return Ok(Vec::new());
        }
        return Err(kind.empty_error().to_string());
    }

    if bytes.contains(&0) {
        return Err("Git paths cannot contain a NUL byte".to_string());
    }
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Err(kind.absolute_windows_error().to_string());
    }
    if bytes.starts_with(b"/") || bytes.starts_with(b"\\\\") {
        return Err(kind.absolute_prefix_error().to_string());
    }

    let out: Vec<u8> = bytes
        .iter()
        .map(|&b| if b == b'\\' { b'/' } else { b })
        .collect();

    if out.first() == Some(&b'/') {
        return Err(kind.absolute_after_normalization_error().to_string());
    }

    for seg in out.split(|&b| b == b'/') {
        if seg == b"." || seg == b".." {
            return Err(kind.dot_segment_error().to_string());
        }
    }

    Ok(out)
}

/// Normalize repository-relative selectors and rename prefixes without
/// requiring a UTF-8 representation. Leave paths read from Git untouched.
pub fn normalize_path_bytes(bytes: &[u8], allow_empty: bool) -> Result<Vec<u8>, String> {
    normalize_path_like_bytes(bytes, allow_empty, PathLikeKind::Path)
}

/// Normalize CLI-supplied path-like strings to Git's internal style.
///
/// Rules:
/// - Convert '\\' to '/' for all inputs (across platforms)
/// - Disallow absolute paths (leading '/', Windows drive letters like 'C:', or UNC '//'/'\\\\')
/// - Disallow any '.' or '..' segments
/// - Return normalized bytes on success
pub fn normalize_cli_path_str(s: &str, allow_empty: bool) -> Result<Vec<u8>, String> {
    normalize_path_bytes(s.as_bytes(), allow_empty)
}

/// Normalize CLI-supplied glob patterns.
///
/// We convert '\\' to '/' and reject absolute prefixes and '.'/'..' segments
/// similar to plain paths. Regex-specific escaping is not relevant here.
pub fn normalize_cli_glob_str(s: &str) -> Result<Vec<u8>, String> {
    normalize_path_like_bytes(
        s.as_bytes(),
        /*allow_empty=*/ false,
        PathLikeKind::Glob,
    )
}

/// Encode a repository path for git fast-import:
/// - Apply Windows filename sanitization (on Windows builds)
/// - Apply C-style quoting if needed (spaces, control, non-ASCII, quotes, backslashes)
#[allow(dead_code)]
pub fn encode_path_for_fi(bytes: &[u8]) -> Vec<u8> {
    quote_fast_import_path(sanitize_fast_import_path_bytes(bytes))
}

pub(crate) fn quote_fast_import_path(path: Vec<u8>) -> Vec<u8> {
    if needs_c_style_quote(&path) {
        enquote_c_style_bytes(&path)
    } else {
        path
    }
}

#[allow(dead_code)]
pub fn encode_path_for_fi_with_policy(
    bytes: &[u8],
    policy: PathCompatPolicy,
) -> Result<(Option<Vec<u8>>, Option<PathCompatEvent>), String> {
    let (maybe_path, event) = apply_path_compat_policy(bytes, policy)?;
    let encoded = maybe_path.map(|p| encode_path_for_fi(&p));
    Ok((encoded, event))
}
/// Legacy normalization for explicitly rewritten destinations. Existing
/// Unix names containing controls can be preserved with C-style quoting.
#[allow(dead_code)]
pub fn sanitize_fast_import_path_bytes(p: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(p.len());
    for &b in p {
        let mapped = match b {
            0x00..=0x1F | 0x7F => b'_',
            _ => b,
        };
        out.push(mapped);
    }
    out
}

#[allow(dead_code)]
pub fn sanitize_and_encode_path_for_import(path: &[u8]) -> Vec<u8> {
    encode_path_for_fi(path)
}

#[allow(dead_code)]
pub fn decode_fast_export_path_bytes(path: &[u8]) -> Vec<u8> {
    let mut trimmed = path;
    if let Some(last) = trimmed.last() {
        if *last == b'\n' {
            trimmed = &trimmed[..trimmed.len() - 1];
        }
    }
    if let (Some(first), Some(last)) = (trimmed.first(), trimmed.last()) {
        if *first == b'"' && *last == b'"' && trimmed.len() >= 2 {
            return dequote_c_style_bytes(&trimmed[1..trimmed.len() - 1]);
        }
    }
    if trimmed.first() == Some(&b'"') {
        return dequote_c_style_bytes(&trimmed[1..]);
    }
    trimmed.to_vec()
}

#[allow(dead_code)]
pub fn needs_c_style_quote(bytes: &[u8]) -> bool {
    // Quote conservatively for fast-import: any space/control/non-ASCII, backslash or quotes
    for &b in bytes {
        if b <= 0x20 || b >= 0x7F || b == b'"' || b == b'\\' {
            return true;
        }
    }
    false
}

/// Match repository bytes without recursion or a backtracking stack. A single
/// star and a question mark never cross a slash. A double star can, and the
/// slash immediately after it is optional, as in the original matcher.
pub fn glob_match_bytes(mut pat: &[u8], mut text: &[u8]) -> bool {
    if pat == text {
        return true;
    }
    // Most disjoint selectors fail before the first wildcard.
    while let [ch, rest @ ..] = pat {
        if matches!(ch, b'*' | b'?') {
            break;
        }
        if text.first() != Some(ch) {
            return false;
        }
        pat = rest;
        text = &text[1..];
    }

    // Only the latest star of each kind can extend a match. A later double
    // star can consume every byte that an earlier wildcard could have taken.
    let mut local = None;
    let mut recursive = None;
    loop {
        match pat {
            [b'*', b'*', rest @ ..] => {
                pat = rest.strip_prefix(b"/").unwrap_or(rest);
                // Common forms such as **/*.rs reduce to one suffix check.
                let suffix = pat.strip_prefix(b"*").unwrap_or(pat);
                if !suffix.iter().any(|b| matches!(b, b'*' | b'?')) {
                    return text.ends_with(suffix);
                }
                recursive = Some((pat, text));
                local = None;
            }
            [b'*', rest @ ..] => {
                if recursive.is_none() && !rest.iter().any(|b| matches!(b, b'*' | b'?')) {
                    return text
                        .strip_suffix(rest)
                        .is_some_and(|prefix| !prefix.contains(&b'/'));
                }
                pat = rest;
                local = Some((pat, text));
            }
            [ch, rest @ ..]
                if text
                    .first()
                    .is_some_and(|b| ch == b || (*ch == b'?' && *b != b'/')) =>
            {
                pat = rest;
                text = &text[1..];
            }
            [] if text.is_empty() => return true,
            _ => {
                if let Some((resume, [ch, tail @ ..])) = local {
                    if *ch != b'/' {
                        pat = resume;
                        text = tail;
                        local = Some((pat, text));
                        continue;
                    }
                }
                let Some((resume, start)) = recursive else {
                    return false;
                };
                // Once a local star was reached, it tried every later end in
                // its component. Shifting the double star within its starting
                // component cannot add a new end. Move past its next slash.
                text = if local.is_some() {
                    let Some(i) = start.iter().position(|&b| b == b'/') else {
                        return false;
                    };
                    &start[i + 1..]
                } else if let Some((_, tail)) = start.split_first() {
                    tail
                } else {
                    return false;
                };
                pat = resume;
                recursive = Some((pat, text));
                local = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::glob_match_bytes;

    #[test]
    fn wildcards_keep_byte_and_separator_semantics() {
        assert!(glob_match_bytes(b"src/?.rs", b"src/\xff.rs"));
        assert!(!glob_match_bytes(b"src/?.rs", b"src//.rs"));
        assert!(!glob_match_bytes(b"src/*.rs", b"src/a/b.rs"));
        assert!(glob_match_bytes(b"src/**/*.rs", b"src/file.rs"));
        assert!(glob_match_bytes(b"src/**/*.rs", b"src/a/b.rs"));
        // The optional slash after ** does not anchor the suffix to a basename.
        assert!(glob_match_bytes(b"**/main.rs", b"src/not-main.rs"));
        assert!(glob_match_bytes(b"**/a*/b?/*.rs", b"a1/x/ab/bc/file.rs"));
        assert!(!glob_match_bytes(b"**/a*/b?/*.rs", b"a1/x/ab/bc/d/file.rs"));
        assert!(glob_match_bytes(b"a**/b*c", b"a\nb\xff/bbc"));
        assert!(glob_match_bytes(b"", b""));
        assert!(!glob_match_bytes(b"", b"/"));
    }

    #[test]
    fn long_patterns_do_not_require_a_stack_frame_per_byte() {
        let pattern = vec![b'?'; 128 * 1024];
        assert!(glob_match_bytes(&pattern, &vec![b'x'; pattern.len()]));
    }

    #[test]
    fn repeated_wildcards_finish_on_a_near_miss() {
        let name = "a".repeat(48);
        for part in ["*a", "**/a", "**/*a"] {
            let pattern = format!("{}b", part.repeat(24));
            assert!(!glob_match_bytes(pattern.as_bytes(), name.as_bytes()));
            assert!(glob_match_bytes(
                pattern.as_bytes(),
                format!("{name}b").as_bytes()
            ));
        }
    }
}
