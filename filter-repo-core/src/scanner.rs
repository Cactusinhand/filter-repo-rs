//! Detect potential secrets without retaining an entire history of blob data.
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

use aho_corasick::AhoCorasick;
use rayon::prelude::*;
use regex::bytes::Regex;

use crate::inspection::{Object, ObjectReader};

// Regexes can span any part of a payload. Fail explicitly rather than split
// the input at arbitrary boundaries or silently omit large objects.
const MAX_OBJECT_BYTES: u64 = 128 * 1024 * 1024;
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
    value: String,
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
        Ok(Self { patterns })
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

struct Payload {
    oid: String,
    path: Option<Arc<str>>,
    kind: DetectionKind,
    data: Vec<u8>,
    start: usize,
}

fn content_kind(object: &Object) -> io::Result<Option<DetectionKind>> {
    let kind = match object.kind.as_str() {
        "blob" => DetectionKind::Blob,
        "commit" => DetectionKind::CommitMessage,
        "tag" => DetectionKind::TagMessage,
        "tree" => return Ok(None),
        _ => return Err(io::Error::other("incomplete scan: unknown object type")),
    };
    if object.size > MAX_OBJECT_BYTES {
        return Err(io::Error::other(
            "incomplete scan: a reachable object exceeds 128 MiB",
        ));
    }
    Ok(Some(kind))
}

pub fn scan(source: &dyn ObjectReader, plan: &DetectPlan) -> Result<DetectionReport, ScanError> {
    let mut scanner = Scanner::default();
    source.visit_selected(
        &|object| Ok(content_kind(object)?.is_some() && object.size > 0),
        &mut |object, data| scanner.push(object, data, plan),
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
    hits: BTreeMap<String, Detection>,
}

impl Scanner {
    fn push(&mut self, obj: &Object, data: Vec<u8>, plan: &DetectPlan) -> io::Result<()> {
        let Some(kind) = content_kind(obj)? else {
            return Ok(());
        };
        if obj.size != data.len() as u64 {
            return Err(io::Error::other("incomplete scan: object size mismatch"));
        }
        if self.batch.len() == BATCH_LIMIT || self.bytes + data.len() > BATCH_BYTES {
            self.flush(plan)?;
        }
        let (path, start) = match kind {
            DetectionKind::Blob => {
                self.report.blobs += 1;
                (obj.paths.first().map(|p| Arc::from(p.as_str())), 0)
            }
            DetectionKind::CommitMessage | DetectionKind::TagMessage => {
                // Ignore object headers (author, tree IDs, tagger and signatures).
                let start = data
                    .windows(2)
                    .position(|pair| pair == b"\n\n")
                    .ok_or_else(|| io::Error::other("incomplete scan: invalid message object"))?
                    + 2;
                if kind == DetectionKind::CommitMessage {
                    self.report.commits += 1;
                } else {
                    self.report.tags += 1;
                }
                (None, start)
            }
        };
        self.bytes += data.len();
        self.batch.push(Payload {
            data,
            kind,
            start,
            path,
            oid: obj.oid.clone(),
        });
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
                for (value, pattern) in matches_in(&item.data[item.start..], &plan.patterns) {
                    if value.len() > MAX_VALUE_BYTES {
                        return Err(io::Error::other(
                            "incomplete scan: matched value exceeds 4096 bytes",
                        ));
                    }
                    let value=std::str::from_utf8(value).map_err(|_| io::Error::other(
                        "incomplete scan: a match is not UTF-8 and cannot be encoded as a draft rule"
                    ))?;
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
                if self.hits.contains_key(value) {
                    continue;
                }
                self.value_bytes += value.len();
                if self.hits.len() >= MAX_UNIQUE_VALUES || self.value_bytes > MAX_TOTAL_VALUE_BYTES
                {
                    return Err(too_many());
                }
                self.hits.insert(
                    value.to_owned(),
                    Detection {
                        value: value.to_owned(),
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
            r#"(?i)\baws(?:_|-)?secret(?:_|-)?access(?:_|-)?key\b\s*[:=]\s*["']?([A-Za-z0-9/+=]{40})["']?"#,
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
            r#"(?i)\b(?:gemini|google[_-]?ai|anthropic|claude|xai|grok|deepseek|z\.?ai|glm|minimax|moonshot|kimi|qwen|dashscope)(?:[_-]?(?:api|access))?[_-]?(?:key|token)\b\s*[:=]\s*["']?([A-Za-z0-9._-]{16,256})["']?"#,
        )
        .map_err(|e| io::Error::other(format!("invalid llm_vendor_key_assignment regex: {e}")))?,
        capture_group: Some(1),
        prefilter: None,
    });
    patterns.push(SecretPattern {
        name: "azure_storage_account_key".to_string(),
        regex: Regex::new(r#"(?i)\baccountkey\b\s*[:=]\s*["']?([A-Za-z0-9+/]{40,120}={0,2})["']?"#)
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
            r#"(?i)\b(?:api[_-]?key|token|secret|password|passwd)\b\s*[:=]\s*["']?([A-Za-z0-9_./+=:@-]{8,256})["']?"#,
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
        .filter_map(|(value, pattern)| {
            Some(Detection {
                value: std::str::from_utf8(value).ok()?.to_owned(),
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
) -> impl Iterator<Item = (&'a [u8], &'a SecretPattern)> {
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
                .filter_map(move |captures| {
                    let bytes = captures.get(pattern.capture_group.unwrap_or(0))?.as_bytes();
                    (!bytes.is_empty()).then_some((bytes, pattern))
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
