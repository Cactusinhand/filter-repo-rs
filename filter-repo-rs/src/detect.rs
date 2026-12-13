use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::thread;

use aho_corasick::AhoCorasick;
use rayon::prelude::*;
use regex::bytes::Regex;

use crate::error::{FilterRepoError, Result as FilterRepoResult};
use crate::Options;

const OUTPUT_FILE_NAME: &str = "detected-secrets.txt";
const REDACTION: &str = "***REMOVED***";
const MAX_SCAN_BLOB_BYTES: u64 = 2 * 1024 * 1024;
const MAX_DETECTED_VALUES: usize = 500;

#[doc(hidden)]
pub struct SecretPattern {
    pub name: String,
    pub regex: Regex,
    pub capture_group: Option<usize>,
    pub prefilter: Option<AhoCorasick>,
}

#[derive(Debug, Clone)]
struct BlobCandidate {
    oid: String,
    path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Detection {
    value: String,
    pattern: String,
    oid: String,
    path: Option<String>,
}

fn map_detect_err<T>(stage: &str, result: io::Result<T>) -> FilterRepoResult<T> {
    result.map_err(|err| FilterRepoError::detect(stage, err))
}

fn build_prefilter(literals: &[&[u8]]) -> io::Result<Option<AhoCorasick>> {
    if literals.is_empty() {
        return Ok(None);
    }
    AhoCorasick::new(literals)
        .map(Some)
        .map_err(|e| io::Error::other(format!("invalid detect prefilter: {e}")))
}

pub fn run(opts: &Options) -> FilterRepoResult<()> {
    let patterns = map_detect_err("failed to build detect patterns", build_patterns(opts))?;
    let candidates = map_detect_err(
        "failed to collect blob candidates for secret detection",
        collect_blob_candidates(&opts.source),
    )?;
    let detections = map_detect_err(
        "failed to scan blob candidates for secrets",
        scan_blob_candidates(&opts.source, &candidates, &patterns),
    )?;
    let output_path = map_detect_err(
        "failed to write detection draft",
        write_detection_draft(&opts.source, &detections),
    )?;

    println!(
        "Detected {} potential secrets, wrote {}",
        detections.len(),
        output_path.display()
    );

    Ok(())
}

fn build_patterns(opts: &Options) -> io::Result<Vec<SecretPattern>> {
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

    for (idx, raw) in opts.detect_patterns.iter().enumerate() {
        let regex = Regex::new(raw)
            .map_err(|_| io::Error::other(format!("invalid --detect-pattern #{}", idx + 1)))?;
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
    Ok(patterns)
}

fn collect_blob_candidates(repo: &Path) -> io::Result<Vec<BlobCandidate>> {
    let rev_list = run_git_capture(repo, &["rev-list", "--objects", "--all"])?;
    if !rev_list.status.success() {
        let stderr = String::from_utf8_lossy(&rev_list.stderr);
        return Err(io::Error::other(format!(
            "git rev-list --objects --all failed: {}",
            stderr.trim()
        )));
    }

    let mut seen = HashSet::new();
    let mut object_lines = Vec::new();
    let mut path_by_oid: HashMap<String, Option<String>> = HashMap::new();

    for line in String::from_utf8_lossy(&rev_list.stdout).lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (oid, path) = if let Some((oid, path)) = trimmed.split_once(' ') {
            (oid, Some(path.to_string()))
        } else {
            (trimmed, None)
        };
        if !is_hex_oid(oid) {
            continue;
        }
        if seen.insert(oid.to_string()) {
            object_lines.push(oid.to_string());
            path_by_oid.insert(oid.to_string(), path);
        }
    }

    if object_lines.is_empty() {
        return Ok(Vec::new());
    }

    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .arg("cat-file")
        .arg("--batch-check=%(objectname) %(objecttype) %(objectsize)")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("failed to open git cat-file stdin"))?;
    let writer = spawn_oid_writer(stdin, object_lines);
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("failed to read git cat-file stderr"))?;
    let stderr_reader = crate::gitutil::spawn_reader(stderr);

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("failed to read git cat-file stdout"))?;
    let mut reader = BufReader::new(stdout);
    let mut blobs = Vec::new();
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 {
        let entry = line.trim_end();
        if !entry.is_empty() {
            let mut parts = entry.split_whitespace();
            let oid = parts.next().unwrap_or_default();
            let object_type = parts.next().unwrap_or_default();
            let size = parts.next().unwrap_or_default().parse::<u64>().unwrap_or(0);
            if object_type == "blob" && size > 0 && size <= MAX_SCAN_BLOB_BYTES {
                blobs.push(BlobCandidate {
                    oid: oid.to_string(),
                    path: path_by_oid.get(oid).cloned().flatten(),
                });
            }
        }
        line.clear();
    }

    let status = child.wait()?;
    let writer_result = join_oid_writer(writer, "git cat-file --batch-check");
    let stderr = crate::gitutil::join_reader(stderr_reader, "git cat-file --batch-check")?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "git cat-file --batch-check failed while collecting blob metadata: {}",
            crate::gitutil::format_child_stderr(&stderr)
        )));
    }
    writer_result?;

    Ok(blobs)
}

fn scan_blob_candidates(
    repo: &Path,
    candidates: &[BlobCandidate],
    patterns: &[SecretPattern],
) -> io::Result<Vec<Detection>> {
    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .arg("cat-file")
        .arg("--batch")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("failed to open git cat-file stdin"))?;
    let candidate_oids: Vec<String> = candidates
        .iter()
        .map(|candidate| candidate.oid.clone())
        .collect();
    let writer = spawn_oid_writer(stdin, candidate_oids);
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("failed to read git cat-file stderr"))?;
    let stderr_reader = crate::gitutil::spawn_reader(stderr);

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("failed to read git cat-file stdout"))?;
    let mut reader = BufReader::new(stdout);

    let mut blob_payloads: Vec<(String, Option<String>, Vec<u8>)> = Vec::new();

    for candidate in candidates {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 {
            break;
        }
        let header = header.trim_end();
        if header.ends_with(" missing") {
            continue;
        }

        let mut header_parts = header.split_whitespace();
        let oid = header_parts.next().unwrap_or_default();
        let object_type = header_parts.next().unwrap_or_default();
        let size = header_parts
            .next()
            .unwrap_or_default()
            .parse::<usize>()
            .unwrap_or(0);

        let mut payload = vec![0u8; size];
        reader.read_exact(&mut payload)?;
        let mut _delimiter = [0u8; 1];
        reader.read_exact(&mut _delimiter)?;

        if object_type != "blob" || looks_binary_blob(&payload) {
            continue;
        }

        blob_payloads.push((oid.to_string(), candidate.path.clone(), payload));
    }

    let status = child.wait()?;
    let writer_result = join_oid_writer(writer, "git cat-file --batch");
    let stderr = crate::gitutil::join_reader(stderr_reader, "git cat-file --batch")?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "git cat-file --batch failed while scanning blobs: {}",
            crate::gitutil::format_child_stderr(&stderr)
        )));
    }
    writer_result?;

    let detections: Vec<Detection> = blob_payloads
        .into_par_iter()
        .flat_map(|(oid, path, payload)| {
            collect_blob_detections(&payload, &oid, path.as_deref(), patterns)
        })
        .collect();

    let mut dedup = HashSet::new();
    let mut unique_detections = Vec::new();
    for detection in detections {
        if dedup.insert(detection.value.clone()) {
            unique_detections.push(detection);
        }
    }

    unique_detections.sort_by(|a, b| a.value.cmp(&b.value));
    Ok(unique_detections)
}

fn spawn_oid_writer(
    mut stdin: ChildStdin,
    oids: Vec<String>,
) -> thread::JoinHandle<io::Result<()>> {
    thread::spawn(move || {
        for oid in oids {
            stdin.write_all(oid.as_bytes())?;
            stdin.write_all(b"\n")?;
        }
        Ok(())
    })
}

fn join_oid_writer(
    writer: thread::JoinHandle<io::Result<()>>,
    command_name: &str,
) -> io::Result<()> {
    writer
        .join()
        .map_err(|_| io::Error::other(format!("{command_name} writer thread panicked")))?
}

pub fn collect_blob_detections(
    payload: &[u8],
    oid: &str,
    path: Option<&str>,
    patterns: &[SecretPattern],
) -> Vec<Detection> {
    let mut detections = Vec::new();
    for pattern in patterns {
        if let Some(prefilter) = &pattern.prefilter {
            if prefilter.find(payload).is_none() {
                continue;
            }
        }
        for captures in pattern.regex.captures_iter(payload) {
            let matched = if let Some(group_idx) = pattern.capture_group {
                captures.get(group_idx)
            } else {
                captures.get(0)
            };
            let Some(matched) = matched else {
                continue;
            };

            let Some(value) = normalize_detected_value(matched.as_bytes()) else {
                continue;
            };
            if detections.len() >= MAX_DETECTED_VALUES {
                break;
            }

            detections.push(Detection {
                value,
                pattern: pattern.name.clone(),
                oid: oid.to_string(),
                path: path.map(ToOwned::to_owned),
            });
        }
    }
    detections
}

fn normalize_detected_value(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 8 || bytes.len() > 256 {
        return None;
    }
    if bytes
        .iter()
        .any(|&b| b == b'\n' || b == b'\r' || b == b'\t' || b == b' ')
    {
        return None;
    }
    let value = std::str::from_utf8(bytes)
        .ok()?
        .trim_matches('"')
        .trim_matches('\'')
        .to_string();
    if value.len() < 8 || value.len() > 256 {
        return None;
    }

    let lowercase = value.to_ascii_lowercase();
    let obvious_placeholders = [
        "example",
        "sample",
        "placeholder",
        "changeme",
        "your_token",
        "your_key",
        "dummy",
    ];
    if obvious_placeholders
        .iter()
        .any(|needle| lowercase.contains(needle))
    {
        return None;
    }
    Some(value)
}

fn looks_binary_blob(payload: &[u8]) -> bool {
    if payload.contains(&0) {
        return true;
    }
    let sample = &payload[..payload.len().min(4096)];
    if sample.is_empty() {
        return false;
    }
    let non_text = sample
        .iter()
        .filter(|&&b| !(b == b'\n' || b == b'\r' || b == b'\t' || (32..=126).contains(&b)))
        .count();
    non_text * 5 > sample.len()
}

fn write_detection_draft(repo: &Path, detections: &[Detection]) -> io::Result<PathBuf> {
    let output_path = repo.join(OUTPUT_FILE_NAME);
    let mut out = std::fs::File::create(&output_path)?;

    writeln!(out, "# Auto-generated by filter-repo-rs --detect-secrets")?;
    writeln!(
        out,
        "# Review each entry before using: filter-repo-rs --replace-text {} --sensitive",
        OUTPUT_FILE_NAME
    )?;

    if detections.is_empty() {
        writeln!(out, "# No potential secrets detected.")?;
        return Ok(output_path);
    }

    writeln!(out)?;
    for detection in detections {
        let short_oid = &detection.oid[..detection.oid.len().min(12)];
        let location = detection.path.as_deref().unwrap_or("<unknown-path>");
        writeln!(
            out,
            "# {} @ {} ({})",
            detection.pattern, location, short_oid
        )?;
        writeln!(out, "{}==>{}", detection.value, REDACTION)?;
    }

    Ok(output_path)
}

fn is_hex_oid(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn run_git_capture(repo: &Path, args: &[&str]) -> io::Result<std::process::Output> {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(prefix: &[u8], fill: u8, fill_len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(prefix.len() + fill_len);
        out.extend_from_slice(prefix);
        out.extend(std::iter::repeat_n(fill, fill_len));
        out
    }

    #[test]
    fn prefiltered_default_patterns_still_detect_matching_values() {
        let patterns = build_patterns(&Options::default()).expect("build default detect patterns");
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
