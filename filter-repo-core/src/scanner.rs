//! Detect potential secrets without retaining an entire history of blob data.
use std::collections::BTreeMap;
use std::io::{self, BufRead};
use std::sync::Arc;

use aho_corasick::AhoCorasick;
use rayon::prelude::*;
use regex::bytes::Regex;

use crate::inspection::{Object, ObjectReader};

// The budget applies to the complete logical object, including any headers.
const DEFAULT_MAX_OBJECT_BYTES: usize = 128 * 1024 * 1024;
const MAX_UNIQUE_VALUES: usize = 100_000;
const MAX_VALUE_BYTES: usize = 4096;
const MAX_TOTAL_VALUE_BYTES: usize = 32 * 1024 * 1024;

#[doc(hidden)]
pub struct SecretPattern {
    pub name: String,
    pub regex: Regex,
    pub capture_group: Option<usize>,
    pub prefilter: Option<AhoCorasick>,
}

#[derive(Clone)]
pub struct Detection {
    value: Arc<str>,
    pattern: String,
    oid: String,
    path: Option<Arc<str>>,
    kind: DetectionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectionKind {
    Blob,
    CommitMessage,
    TagMessage,
}

// A detection may be logged by a library caller. Neither the matched bytes
// nor an arbitrary path belong in diagnostics.
impl std::fmt::Debug for Detection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Detection")
            .field("kind", &self.kind)
            .field("oid", &self.oid)
            .finish_non_exhaustive()
    }
}

pub struct DetectPlan {
    patterns: Vec<SecretPattern>,
    max_object_bytes: usize,
    builtin_only: bool,
}

#[derive(Debug)]
pub enum PatternError {
    Builtin(io::Error),
    // Do not retain the supplied pattern in errors.
    InvalidCustom(usize),
}

impl Detection {
    /// Matched text for the draft writer. Avoid including it in diagnostics.
    pub fn value(&self) -> &str {
        &self.value
    }
    pub fn pattern(&self) -> &str {
        &self.pattern
    }
    pub fn oid(&self) -> &str {
        &self.oid
    }
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }
    pub fn kind(&self) -> DetectionKind {
        self.kind
    }
}

impl DetectPlan {
    pub fn new(custom: &[String]) -> Result<Self, PatternError> {
        let mut patterns = default_patterns().map_err(PatternError::Builtin)?;
        for (idx, raw) in custom.iter().enumerate() {
            let regex = Regex::new(raw).map_err(|_| PatternError::InvalidCustom(idx + 1))?;
            let capture_group = if regex.captures_len() > 1 {
                Some(1)
            } else {
                None
            };
            patterns.push(SecretPattern {
                name: format!("custom_pattern_{}", idx + 1),
                regex,
                capture_group,
                prefilter: None,
            });
        }
        Ok(Self {
            patterns,
            max_object_bytes: DEFAULT_MAX_OBJECT_BYTES,
            builtin_only: custom.is_empty(),
        })
    }

    /// Allow a different positive per-object limit. An unrestricted custom
    /// pattern can require one contiguous buffer for the entire object.
    pub fn with_max_object_size(mut self, bytes: usize) -> io::Result<Self> {
        if bytes == 0 || bytes > isize::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "object limit must be positive and fit in a single byte buffer",
            ));
        }
        self.max_object_bytes = bytes;
        Ok(self)
    }
}

#[derive(Default)]
pub struct DetectionReport {
    pub detections: Vec<Detection>,
    pub blobs: usize,
    pub commits: usize,
    pub tags: usize,
}

pub use crate::inspection::ObjectReadError as ScanError;

const BATCH_LIMIT: usize = 256;
const BATCH_BYTES: usize = 8 * 1024 * 1024;
const READ_BLOCK: usize = 1024 * 1024;

struct Payload {
    oid: String,
    path: Option<Arc<str>>,
    kind: DetectionKind,
    data: Vec<u8>,
}

// Skip author/committer/tagger fields and signatures without buffering them.
fn message_size(reader: &mut dyn BufRead, size: usize) -> io::Result<usize> {
    let mut remaining = size;
    let mut previous_lf = false;
    while remaining != 0 {
        let bytes = reader.fill_buf()?;
        let bytes = &bytes[..bytes.len().min(remaining)];
        if bytes.is_empty() {
            break;
        }
        let end = if previous_lf && bytes[0] == b'\n' {
            Some(1)
        } else {
            bytes
                .windows(2)
                .position(|pair| pair == b"\n\n")
                .map(|p| p + 2)
        };
        previous_lf = bytes.last() == Some(&b'\n');
        let consumed = end.unwrap_or(bytes.len());
        reader.consume(consumed);
        remaining -= consumed;
        if end.is_some() {
            return Ok(remaining);
        }
    }
    Err(io::Error::other("incomplete scan: invalid message object"))
}

/// Built-ins consume whitespace only around ':' / '=' or after 'bearer'.
/// Only a database URL can span NUL, and only after its first colon.
/// Keep the separator on the left to preserve word boundaries. Revisit
/// this proof when adding patterns. Recheck the last separator and its
/// neighbors when a buffer ends in whitespace.
fn builtin_boundary(data: &[u8], start: usize, has_colon: bool) -> Option<usize> {
    let first = start.saturating_sub(1).max(1);
    if !has_colon {
        if let Some(nul) = data[start..].iter().rposition(|&b| b == 0) {
            return Some(start + nul + 1);
        }
    }
    (first..data.len().saturating_sub(1)).rev().find_map(|i| {
        if !matches!(data[i], b' ' | b'\n' | b'\t') {
            return None;
        }
        let crlf = data[i] == b'\n' && data[i - 1] == b'\r';
        let left = data[i.saturating_sub(1 + usize::from(crlf))];
        let right = data[i + 1];
        (left.is_ascii_graphic()
            && right.is_ascii_graphic()
            && !matches!(left, b':' | b'=' | b'r' | b'R')
            && !matches!(right, b':' | b'='))
        .then_some(i + 1)
    })
}

fn content_kind(object: &Object, plan: &DetectPlan) -> io::Result<Option<DetectionKind>> {
    let kind = match object.kind.as_str() {
        "blob" => DetectionKind::Blob,
        "commit" => DetectionKind::CommitMessage,
        "tag" => DetectionKind::TagMessage,
        "tree" => return Ok(None),
        _ => return Err(io::Error::other("incomplete scan: unknown object type")),
    };
    if object.size > plan.max_object_bytes as u64 {
        let limit = if plan.max_object_bytes == DEFAULT_MAX_OBJECT_BYTES {
            "128 MiB".to_owned()
        } else {
            format!("{} bytes", plan.max_object_bytes)
        };
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("incomplete scan: a reachable object exceeds {limit}"),
        ));
    }
    Ok(Some(kind))
}

pub fn scan(source: &dyn ObjectReader, plan: &DetectPlan) -> Result<DetectionReport, ScanError> {
    let mut scanner = Scanner::default();
    source.visit_selected_stream(
        &|object| Ok(content_kind(object, plan)?.is_some() && object.size > 0),
        &mut |object, reader| scanner.read(object, reader, plan),
    )?;
    scanner.flush(plan).map_err(ScanError::Scan)?;
    scanner.report.detections = scanner.hits.into_values().collect();
    Ok(scanner.report)
}

#[derive(Default)]
struct Scanner {
    report: DetectionReport,
    batch: Vec<Payload>,
    bytes: usize,
    value_bytes: usize,
    hits: BTreeMap<Arc<str>, Detection>,
}

impl Scanner {
    fn read(
        &mut self,
        obj: &Object,
        reader: &mut dyn BufRead,
        plan: &DetectPlan,
    ) -> io::Result<()> {
        let Some(kind) = content_kind(obj, plan)? else {
            return Ok(());
        };
        let mut remaining = obj.size as usize;
        let path = match kind {
            DetectionKind::Blob => {
                self.report.blobs += 1;
                obj.paths.first().map(|p| Arc::from(p.as_str()))
            }
            DetectionKind::CommitMessage | DetectionKind::TagMessage => {
                remaining = message_size(reader, remaining)?;
                if kind == DetectionKind::CommitMessage {
                    self.report.commits += 1;
                } else {
                    self.report.tags += 1;
                }
                None
            }
        };
        // Preserve all bytes between proven boundaries. A custom expression
        // can match across any of them, so it always sees the entire body.
        let stream = plan.builtin_only && remaining > BATCH_BYTES;
        let mut data = Vec::new();
        let mut has_colon = false;
        while remaining != 0 {
            let n = if stream {
                remaining.min(READ_BLOCK)
            } else {
                remaining
            };
            let start = data.len();
            if data.capacity() - start < n {
                data.try_reserve_exact(start.max(n).min(remaining))
                    .map_err(io::Error::other)?;
            }
            data.resize(start + n, 0);
            reader.read_exact(&mut data[start..])?;
            remaining -= n;
            let tail = if remaining != 0 {
                has_colon |= data[start..].contains(&b':');
                let Some(end) = builtin_boundary(&data, start, has_colon) else {
                    continue;
                };
                has_colon = data[end..].contains(&b':');
                data.split_off(end)
            } else {
                Vec::new()
            };
            self.push(
                Payload {
                    data,
                    kind,
                    path: path.clone(),
                    oid: obj.oid.clone(),
                },
                plan,
            )?;
            data = tail;
        }
        Ok(())
    }

    fn push(&mut self, payload: Payload, plan: &DetectPlan) -> io::Result<()> {
        if self.batch.len() == BATCH_LIMIT || self.bytes + payload.data.len() > BATCH_BYTES {
            self.flush(plan)?;
        }
        self.bytes += payload.data.len();
        self.batch.push(payload);
        if self.bytes >= BATCH_BYTES {
            self.flush(plan)?;
        }
        Ok(())
    }

    fn flush(&mut self, plan: &DetectPlan) -> io::Result<()> {
        if self.batch.is_empty() {
            return Ok(());
        }
        // Borrow matches until this bounded batch is merged. A repeated value
        // in one payload or across commits retains only its first location.
        let rows: io::Result<Vec<_>> = self
            .batch
            .par_iter()
            .map(|item| {
                let mut found = BTreeMap::new();
                for hit in matches_in(&item.data, &plan.patterns) {
                    let (value, pattern) = hit?;
                    if value.len() > MAX_VALUE_BYTES {
                        return Err(io::Error::other(
                            "incomplete scan: matched value exceeds 4096 bytes",
                        ));
                    }
                    let value = std::str::from_utf8(value).map_err(|_| {
                        io::Error::other(
                            "incomplete scan: a match is not UTF-8 and cannot be encoded as a draft rule",
                        )
                    })?;
                    found.entry(value).or_insert(pattern);
                    if found.len() > MAX_UNIQUE_VALUES {
                        return Err(too_many());
                    }
                }
                Ok(found)
            })
            .collect();
        for (item, hits) in self.batch.iter().zip(rows?) {
            for (value, pattern) in hits {
                if let Some(prior) = self.hits.get_mut(value) {
                    // Whole-object scans visit patterns in declaration order.
                    // Apply the same priority across chunks, even when they
                    // span batches. A later object never replaces the first.
                    if prior.oid == item.oid
                        && prior.pattern != pattern.name
                        && plan
                            .patterns
                            .iter()
                            .take_while(|p| p.name != prior.pattern)
                            .any(|p| p.name == pattern.name)
                    {
                        prior.pattern.clone_from(&pattern.name);
                    }
                    continue;
                }
                self.value_bytes += value.len();
                if self.hits.len() >= MAX_UNIQUE_VALUES || self.value_bytes > MAX_TOTAL_VALUE_BYTES
                {
                    return Err(too_many());
                }
                // The index and its report share one copy of each secret.
                let value: Arc<str> = Arc::from(value);
                self.hits.insert(
                    value.clone(),
                    Detection {
                        value,
                        pattern: pattern.name.clone(),
                        oid: item.oid.clone(),
                        path: item.path.clone(),
                        kind: item.kind,
                    },
                );
            }
        }
        self.batch.clear();
        self.bytes = 0;
        Ok(())
    }
}

fn too_many() -> io::Error {
    io::Error::other("incomplete scan: more than 100000 unique results or 32 MiB of matched values")
}

fn build_prefilter(literals: &[&[u8]]) -> io::Result<Option<AhoCorasick>> {
    if literals.is_empty() {
        return Ok(None);
    }
    AhoCorasick::new(literals)
        .map(Some)
        .map_err(|e| io::Error::other(format!("invalid detect prefilter: {e}")))
}

fn default_patterns() -> io::Result<Vec<SecretPattern>> {
    // Assignment captures must include the entire value. An upper bound
    // here would publish a prefix and hide the suffix on a second scan.
    // Scanner::flush checks the actual match against MAX_VALUE_BYTES.
    let mut patterns = Vec::new();
    patterns.push(SecretPattern {
        name: "aws_access_key_id".to_string(),
        regex: Regex::new(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b")
            .map_err(|e| io::Error::other(format!("invalid aws_access_key_id regex: {e}")))?,
        capture_group: None,
        prefilter: build_prefilter(&[b"AKIA", b"ASIA"])?,
    });
    patterns.push(SecretPattern {
        name: "aws_secret_access_key".to_string(),
        regex: Regex::new(
            r#"(?i)\baws(?:_|-)?secret(?:_|-)?access(?:_|-)?key\b\s*[:=]\s*["']?([A-Za-z0-9/+=]{40,})["']?"#,
        )
        .map_err(|e| io::Error::other(format!("invalid aws_secret_access_key regex: {e}")))?,
        capture_group: Some(1),
        prefilter: None,
    });
    patterns.push(SecretPattern {
        name: "github_token".to_string(),
        regex: Regex::new(r"\bgh[pousr]_[A-Za-z0-9]{36}\b")
            .map_err(|e| io::Error::other(format!("invalid github_token regex: {e}")))?,
        capture_group: None,
        prefilter: build_prefilter(&[b"ghp_", b"gho_", b"ghu_", b"ghs_", b"ghr_"])?,
    });
    patterns.push(SecretPattern {
        name: "github_pat".to_string(),
        regex: Regex::new(r"\bgithub_pat_[A-Za-z0-9_]{20,255}\b")
            .map_err(|e| io::Error::other(format!("invalid github_pat regex: {e}")))?,
        capture_group: None,
        prefilter: build_prefilter(&[b"github_pat_"])?,
    });
    patterns.push(SecretPattern {
        name: "slack_token".to_string(),
        regex: Regex::new(r"\bxox[baprs]-[A-Za-z0-9-]{10,128}\b")
            .map_err(|e| io::Error::other(format!("invalid slack_token regex: {e}")))?,
        capture_group: None,
        prefilter: build_prefilter(&[b"xoxb-", b"xoxa-", b"xoxp-", b"xoxr-", b"xoxs-"])?,
    });
    patterns.push(SecretPattern {
        name: "slack_webhook_url".to_string(),
        regex: Regex::new(
            r"https://hooks\.slack\.com/services/T[A-Z0-9]{8,}/B[A-Z0-9]{8,}/[A-Za-z0-9]{24,}",
        )
        .map_err(|e| io::Error::other(format!("invalid slack_webhook_url regex: {e}")))?,
        capture_group: None,
        prefilter: build_prefilter(&[b"https://hooks.slack.com/services/"])?,
    });
    patterns.push(SecretPattern {
        name: "google_api_key".to_string(),
        regex: Regex::new(r"\bAIza[0-9A-Za-z_-]{35}\b")
            .map_err(|e| io::Error::other(format!("invalid google_api_key regex: {e}")))?,
        capture_group: None,
        prefilter: build_prefilter(&[b"AIza"])?,
    });
    patterns.push(SecretPattern {
        name: "google_oauth_refresh_token".to_string(),
        regex: Regex::new(r"\b1//[0-9A-Za-z_-]{20,}\b").map_err(|e| {
            io::Error::other(format!("invalid google_oauth_refresh_token regex: {e}"))
        })?,
        capture_group: None,
        prefilter: build_prefilter(&[b"1//"])?,
    });
    patterns.push(SecretPattern {
        name: "gitlab_pat".to_string(),
        regex: Regex::new(r"\bglpat-[0-9A-Za-z_-]{20,}\b")
            .map_err(|e| io::Error::other(format!("invalid gitlab_pat regex: {e}")))?,
        capture_group: None,
        prefilter: build_prefilter(&[b"glpat-"])?,
    });
    patterns.push(SecretPattern {
        name: "npm_token".to_string(),
        regex: Regex::new(r"\bnpm_[A-Za-z0-9]{36}\b")
            .map_err(|e| io::Error::other(format!("invalid npm_token regex: {e}")))?,
        capture_group: None,
        prefilter: build_prefilter(&[b"npm_"])?,
    });
    patterns.push(SecretPattern {
        name: "pypi_token".to_string(),
        regex: Regex::new(r"\bpypi-[A-Za-z0-9_-]{40,}\b")
            .map_err(|e| io::Error::other(format!("invalid pypi_token regex: {e}")))?,
        capture_group: None,
        prefilter: build_prefilter(&[b"pypi-"])?,
    });
    patterns.push(SecretPattern {
        name: "stripe_secret_or_restricted_key".to_string(),
        regex: Regex::new(r"\b(?:sk|rk)_(?:live|test)_[0-9A-Za-z]{16,}\b").map_err(|e| {
            io::Error::other(format!(
                "invalid stripe_secret_or_restricted_key regex: {e}"
            ))
        })?,
        capture_group: None,
        prefilter: build_prefilter(&[b"sk_live_", b"sk_test_", b"rk_live_", b"rk_test_"])?,
    });
    patterns.push(SecretPattern {
        name: "jwt".to_string(),
        regex: Regex::new(r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9._-]{10,}\.[A-Za-z0-9._-]{10,}\b")
            .map_err(|e| io::Error::other(format!("invalid jwt regex: {e}")))?,
        capture_group: None,
        prefilter: build_prefilter(&[b"eyJ"])?,
    });
    // OpenAI API keys: sk-... or sk-proj-...
    patterns.push(SecretPattern {
        name: "openai_api_key".to_string(),
        regex: Regex::new(r"\b(?:sk-|sk-proj-)[A-Za-z0-9_-]{20,200}\b")
            .map_err(|e| io::Error::other(format!("invalid openai_api_key regex: {e}")))?,
        capture_group: None,
        prefilter: build_prefilter(&[b"sk-"])?,
    });
    patterns.push(SecretPattern {
        name: "anthropic_api_key".to_string(),
        regex: Regex::new(r"\bsk-ant-[A-Za-z0-9_-]{16,256}\b")
            .map_err(|e| io::Error::other(format!("invalid anthropic_api_key regex: {e}")))?,
        capture_group: None,
        prefilter: build_prefilter(&[b"sk-ant-"])?,
    });
    patterns.push(SecretPattern {
        name: "xai_api_key".to_string(),
        regex: Regex::new(r"\bxai-[A-Za-z0-9_-]{16,256}\b")
            .map_err(|e| io::Error::other(format!("invalid xai_api_key regex: {e}")))?,
        capture_group: None,
        prefilter: build_prefilter(&[b"xai-"])?,
    });
    patterns.push(SecretPattern {
        name: "zai_api_key".to_string(),
        regex: Regex::new(r"\bzai-[A-Za-z0-9_-]{16,256}\b")
            .map_err(|e| io::Error::other(format!("invalid zai_api_key regex: {e}")))?,
        capture_group: None,
        prefilter: build_prefilter(&[b"zai-"])?,
    });
    patterns.push(SecretPattern {
        name: "llm_vendor_key_assignment".to_string(),
        regex: Regex::new(
            r#"(?i)\b(?:gemini|google[_-]?ai|anthropic|claude|xai|grok|deepseek|z\.?ai|glm|minimax|moonshot|kimi|qwen|dashscope)(?:[_-]?(?:api|access))?[_-]?(?:key|token)\b\s*[:=]\s*["']?([A-Za-z0-9._-]{16,})["']?"#,
        )
        .map_err(|e| io::Error::other(format!("invalid llm_vendor_key_assignment regex: {e}")))?,
        capture_group: Some(1),
        prefilter: None,
    });
    patterns.push(SecretPattern {
        name: "azure_storage_account_key".to_string(),
        regex: Regex::new(r#"(?i)\baccountkey\b\s*[:=]\s*["']?([A-Za-z0-9+/]{40,}={0,2})["']?"#)
            .map_err(|e| {
                io::Error::other(format!("invalid azure_storage_account_key regex: {e}"))
            })?,
        capture_group: Some(1),
        prefilter: None,
    });
    patterns.push(SecretPattern {
        name: "authorization_bearer".to_string(),
        regex: Regex::new(r"(?i)\bauthorization\b\s*[:=]\s*bearer\s+([A-Za-z0-9._-]{20,})")
            .map_err(|e| io::Error::other(format!("invalid authorization_bearer regex: {e}")))?,
        capture_group: Some(1),
        prefilter: None,
    });
    patterns.push(SecretPattern {
        name: "db_url_password".to_string(),
        regex: Regex::new(r"\b[a-z][a-z0-9+.-]*://[^/\s:@]+:([^/\s@]{8,})@[^/\s]+")
            .map_err(|e| io::Error::other(format!("invalid db_url_password regex: {e}")))?,
        capture_group: Some(1),
        prefilter: None,
    });
    patterns.push(SecretPattern {
        name: "assignment_value".to_string(),
        regex: Regex::new(
            r#"(?i)\b(?:api[_-]?key|token|secret|password|passwd)\b\s*[:=]\s*["']?([A-Za-z0-9_./+=:@-]{8,})["']?"#,
        )
        .map_err(|e| io::Error::other(format!("invalid assignment_value regex: {e}")))?,
        capture_group: Some(1),
        prefilter: None,
    });

    Ok(patterns)
}

pub fn collect_blob_detections(
    payload: &[u8],
    oid: &str,
    path: Option<&str>,
    patterns: &[SecretPattern],
) -> Vec<Detection> {
    let path: Option<Arc<str>> = path.map(Arc::from);
    matches_in(payload, patterns)
        // This legacy helper returns a Vec, with no error channel. The
        // report-producing scanner above always propagates invalid matches.
        .flatten()
        .filter_map(|(value, pattern)| {
            Some(Detection {
                value: Arc::from(std::str::from_utf8(value).ok()?),
                pattern: pattern.name.clone(),
                oid: oid.to_owned(),
                path: path.clone(),
                kind: DetectionKind::Blob,
            })
        })
        .collect()
}

fn matches_in<'a>(
    payload: &'a [u8],
    patterns: &'a [SecretPattern],
) -> impl Iterator<Item = io::Result<(&'a [u8], &'a SecretPattern)>> {
    patterns
        .iter()
        .filter(move |pattern| {
            pattern
                .prefilter
                .as_ref()
                .is_none_or(|ac| ac.find(payload).is_some())
        })
        .flat_map(move |pattern| {
            pattern
                .regex
                .captures_iter(payload)
                .map(move |captures| {
                    let group = pattern.capture_group.unwrap_or(0);
                    let bytes = captures.get(group).filter(|m| !m.is_empty()).ok_or_else(|| {
                        let index = pattern.name.strip_prefix("custom_pattern_").unwrap_or("?");
                        let part = if group == 0 { "match" } else { "first capture group" };
                        io::Error::other(format!(
                            "incomplete scan: --detect-pattern #{index} has an empty or missing {part}"
                        ))
                    })?;
                    Ok((bytes.as_bytes(), pattern))
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inspection::{Inventory, Object};

    enum Fixture {
        Mixed,
        BrokenInventory,
        BrokenStream,
    }

    impl ObjectReader for Fixture {
        fn inventory(&self) -> io::Result<Inventory> {
            if matches!(self, Self::BrokenInventory) {
                return Err(io::Error::other("inventory unavailable"));
            }
            let object = |id: usize, kind: &str, size: u64| Object {
                oid: id.to_string(),
                kind: kind.into(),
                size,
                paths: vec![format!("input-{id}"), "alias".into()],
            };
            let mut objects = vec![
                object(0, "commit", 17),
                object(1, "blob", 0),
                object(2, "tree", 17),
                object(3, "blob", 13),
            ];
            objects.extend((4..=4 + BATCH_LIMIT).map(|id| object(id, "blob", 12)));
            Ok(Inventory { objects })
        }

        fn visit_objects(
            &self,
            objects: &[&Object],
            visit: &mut dyn FnMut(&Object, Vec<u8>),
        ) -> io::Result<()> {
            assert_eq!(objects.len(), BATCH_LIMIT + 3);
            assert_eq!(objects[0].oid, "0");
            visit(objects[0], b"h x\n\nval:33333333".to_vec());
            assert_eq!(objects[1].oid, "3");
            visit(objects[1], b"val:00000000\0".to_vec());
            for object in &objects[2..] {
                let value = match object.oid.as_str() {
                    "5" => b"val:11111111",
                    _ => b"val:22222222",
                };
                visit(object, value.to_vec());
            }
            if matches!(self, Self::BrokenStream) {
                return Err(io::Error::other("incomplete read"));
            }
            Ok(())
        }
    }

    #[test]
    fn filters_objects_and_keeps_the_first_location_across_batches() {
        let plan = DetectPlan::new(&[r"val:(\d+)".to_owned()]).unwrap();
        let report = scan(&Fixture::Mixed, &plan).unwrap();
        let hits = report.detections;
        assert_eq!(hits.len(), 4);
        assert_eq!(hits[0].value(), "00000000");
        assert_eq!(hits[1].value(), "11111111");
        assert_eq!(hits[2].value(), "22222222");
        assert_eq!(hits[2].pattern(), "custom_pattern_1");
        assert_eq!(hits[2].oid(), "4");
        assert_eq!(hits[2].path(), Some("input-4"));
        assert_eq!(hits[3].value(), "33333333");
        assert_eq!(hits[3].path(), None);
        assert!(!format!("{hits:?}").contains("33333333"));
    }

    #[test]
    fn source_failures_preserve_the_stage_and_discard_partial_matches() {
        let plan = DetectPlan::new(&[r"val:(\d+)".to_owned()]).unwrap();
        assert!(
            matches!(scan(&Fixture::BrokenInventory, &plan), Err(ScanError::Inventory(e)) if e.to_string() == "inventory unavailable")
        );
        assert!(
            matches!(scan(&Fixture::BrokenStream, &plan), Err(ScanError::Scan(e)) if e.to_string() == "incomplete read")
        );
    }

    #[test]
    fn invalid_pattern_diagnostic_uses_only_the_one_based_index() {
        let err = DetectPlan::new(&["valid".to_owned(), "private[".to_owned()])
            .err()
            .unwrap();
        assert!(matches!(err, PatternError::InvalidCustom(2)));
    }

    #[test]
    fn check_budget_before_requesting_any_payload() {
        let plan = DetectPlan::new(&[])
            .unwrap()
            .with_max_object_size(16)
            .unwrap();
        // The fixture's visitor asserts all objects were requested. An
        // oversized commit must stop selection before invoking that visitor.
        assert!(
            matches!(scan(&Fixture::Mixed, &plan), Err(ScanError::Inventory(e)) if e.kind() == io::ErrorKind::FileTooLarge)
        );
        for n in [0, usize::MAX] {
            assert!(DetectPlan::new(&[])
                .unwrap()
                .with_max_object_size(n)
                .is_err());
        }
        let plan = DetectPlan::new(&[])
            .unwrap()
            .with_max_object_size(17)
            .unwrap();
        assert!(scan(&Fixture::Mixed, &plan).is_ok());
    }

    #[test]
    fn message_separator_can_span_two_reads() {
        let input = b"headers\ncontinued\n\nbody\n\n";
        for capacity in 1..=input.len() {
            let mut reader = io::BufReader::with_capacity(capacity, input.as_slice());
            assert_eq!(message_size(&mut reader, input.len()).unwrap(), 6);
            let mut body = Vec::new();
            io::Read::read_to_end(&mut reader, &mut body).unwrap();
            assert_eq!(body, b"body\n\n");
        }
        let mut malformed = &b"headers\n\n"[..];
        assert!(message_size(&mut malformed, 8).is_err());
        assert_eq!(malformed, b"\n");
    }

    #[test]
    fn builtin_boundaries_preserve_whitespace_and_word_checks() {
        let patterns = default_patterns().unwrap();
        let input = b"intro\n\
            token = ABCDEFGH Next\n\
            password\n:\nXXXXXXXX\n\
            authorization : bearer ABCDEFGH123456789012\n\
            AUTHORIZATION:\nBEARER\ncorrect-synthetic-example\n\
            sql://user:ABCDEFGH@server/path\n\
            token=firstvalue next\n\
            \xff token=lastvalue";
        let matches = |bytes: &[u8]| {
            let mut values = matches_in(bytes, &patterns)
                .map(Result::unwrap)
                .map(|(value, pat)| (value.to_vec(), pat.name.clone()))
                .collect::<Vec<_>>();
            values.sort();
            values
        };
        let all = matches(input);
        assert!(all.len() >= 7);
        let mut boundaries = 0;
        for end in 1..=input.len() {
            if let Some(split) =
                builtin_boundary(&input[..end], end - 1, input[..end].contains(&b':'))
            {
                let mut parts = matches(&input[..split]);
                parts.extend(matches(&input[split..]));
                parts.sort();
                assert_eq!(parts, all, "changed detection at byte {split}");
                boundaries += 1;
            }
        }
        assert!(boundaries >= 5);
    }

    #[test]
    fn builtin_boundaries_preserve_binary_and_crlf_database_and_assignment_values() {
        for line in [
            b"sql://u\0ser:ABCDEFGH@host".as_slice(),
            b"token\r\n=ABCDEFGH",
            b"token:\r\nABCDEFGH",
            b"Authorization:\tBearer\tABCDEFGH123456789012",
        ] {
            for end in 1..=line.len() {
                let prefix = &line[..end];
                assert_eq!(
                    builtin_boundary(prefix, end - 1, prefix.contains(&b':')),
                    None
                );
            }
        }
        assert_eq!(builtin_boundary(b"end\r\nnext", 5, false), Some(5));
        assert_eq!(builtin_boundary(b"\0\0\0", 0, false), Some(3));
    }

    #[test]
    fn builtin_scan_keeps_cross_block_matches_and_counts_each_object_once() {
        // Fill with separators, leaving a hit split across each read. The
        // final two blocks lack separators and must remain a single buffer.
        let mut data = b"nonsecret text\n".repeat(BATCH_BYTES / 15 + 1);
        data.resize(BATCH_BYTES + 512, b'.');
        for i in 1..BATCH_BYTES / READ_BLOCK {
            let value = format!("\ntoken=boundary{i:04}\n");
            let offset = i * READ_BLOCK - 11;
            data[offset..offset + value.len()].copy_from_slice(value.as_bytes());
        }
        data[BATCH_BYTES - READ_BLOCK + 64..].fill(b'.');
        let value = b"\nAuthorization: Bearer ABCDEF1234567890EXAMPLE\n";
        data[BATCH_BYTES - 17..BATCH_BYTES - 17 + value.len()].copy_from_slice(value);
        let plan = DetectPlan::new(&[]).unwrap();
        let mut scanner = Scanner::default();
        let obj = Object {
            oid: "id".into(),
            kind: "blob".into(),
            size: data.len() as u64,
            paths: vec!["example".into()],
        };
        scanner.read(&obj, &mut data.as_slice(), &plan).unwrap();
        scanner.flush(&plan).unwrap();
        assert_eq!(scanner.report.blobs, 1);
        assert_eq!(scanner.hits.len(), BATCH_BYTES / READ_BLOCK);
        assert!(scanner.hits.contains_key("ABCDEF1234567890EXAMPLE"));
        assert!(scanner.hits.contains_key("boundary0001"));
        assert!(scanner
            .hits
            .values()
            .all(|hit| hit.path() == Some("example")));
    }

    #[test]
    fn priority_within_one_object_is_independent_of_chunking() {
        let mut data = b"token=EXAMPLE_FAKE_VALUE_123456\n".to_vec();
        data.extend(b"ordinary words\n".repeat(BATCH_BYTES / 14 + 1));
        data.extend_from_slice(b"Authorization: Bearer EXAMPLE_FAKE_VALUE_123456\n");
        let object = Object {
            oid: "first".into(),
            kind: "blob".into(),
            size: data.len() as u64,
            paths: vec!["input".into()],
        };
        for patterns in [vec![], vec!["NO_MATCH_CUSTOM".to_string()]] {
            let plan = DetectPlan::new(&patterns).unwrap();
            let mut scanner = Scanner::default();
            scanner.read(&object, &mut data.as_slice(), &plan).unwrap();
            scanner.flush(&plan).unwrap();
            assert_eq!(scanner.hits.len(), 1);
            let hit = scanner.hits.get("EXAMPLE_FAKE_VALUE_123456").unwrap();
            assert_eq!(hit.pattern(), "authorization_bearer");
        }
    }

    #[test]
    fn custom_regex_can_span_arbitrary_read_boundaries() {
        let plan = DetectPlan::new(&[r"(?s)^START.*(final-value)$".into()]).unwrap();
        let mut data = b"START ".to_vec();
        data.extend(b"ordinary text\n".repeat(BATCH_BYTES / 14 + 1));
        data.extend(b"final-value");
        let obj = Object {
            oid: "id".into(),
            kind: "blob".into(),
            size: data.len() as u64,
            paths: vec![],
        };
        let mut scanner = Scanner::default();
        scanner.read(&obj, &mut data.as_slice(), &plan).unwrap();
        scanner.flush(&plan).unwrap();
        assert_eq!(scanner.hits.len(), 1);
        assert!(scanner.hits.contains_key("final-value"));
    }

    fn token(prefix: &[u8], fill: u8, fill_len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(prefix.len() + fill_len);
        out.extend_from_slice(prefix);
        out.extend(std::iter::repeat_n(fill, fill_len));
        out
    }

    #[test]
    fn prefiltered_default_patterns_still_detect_matching_values() {
        let patterns = default_patterns().expect("build default detect patterns");
        let oid = "0123456789abcdef0123456789abcdef01234567";
        let slack_webhook = [
            b"https://hooks" as &[u8],
            b".slack.com/services/T12345678/B12345678/",
            b"abcdefghijklmnopqrstuvwx",
        ]
        .concat();
        let jwt = [
            b"eyJ" as &[u8],
            b"AAAAAAAAAA",
            b".BBBBBBBBBB",
            b".CCCCCCCCCC",
        ]
        .concat();

        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("aws_access_key_id", token(b"AKIA", b'A', 16)),
            ("github_token", token(b"ghp_", b'A', 36)),
            ("github_pat", token(b"github_pat_", b'A', 20)),
            ("slack_token", token(b"xoxb-", b'A', 20)),
            ("slack_webhook_url", slack_webhook),
            ("google_api_key", token(b"AIza", b'A', 35)),
            ("google_oauth_refresh_token", token(b"1//", b'A', 20)),
            ("gitlab_pat", token(b"glpat-", b'A', 20)),
            ("npm_token", token(b"npm_", b'A', 36)),
            ("pypi_token", token(b"pypi-", b'A', 40)),
            (
                "stripe_secret_or_restricted_key",
                token(b"sk_live_", b'A', 16),
            ),
            ("jwt", jwt),
            ("openai_api_key", token(b"sk-", b'A', 20)),
            ("anthropic_api_key", token(b"sk-ant-", b'A', 16)),
            ("xai_api_key", token(b"xai-", b'A', 16)),
            ("zai_api_key", token(b"zai-", b'A', 16)),
        ];

        for (pattern_name, value) in cases {
            let detections = collect_blob_detections(&value, oid, Some("fixture.txt"), &patterns);
            assert!(
                detections.iter().any(|d| d.pattern == pattern_name),
                "{pattern_name} should detect {}",
                String::from_utf8_lossy(&value)
            );
        }
    }
}
