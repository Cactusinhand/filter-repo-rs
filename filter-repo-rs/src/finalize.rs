use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use serde::Serialize;

use crate::artifacts::create_file;
use crate::error::Result;
use crate::gitutil;
use crate::migrate;
use crate::opts::Options;

#[derive(Debug, Serialize)]
pub struct Summary {
    pub blobs_stripped_by_size: usize,
    pub blobs_stripped_by_sha: usize,
    pub blobs_modified: usize,
}

#[derive(Debug, Serialize)]
pub struct Statistics {
    pub commits_processed: usize,
    pub blobs_processed: usize,
    pub refs_rewritten: usize,
}

#[derive(Debug, Serialize)]
pub struct Samples {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub by_size: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub by_sha: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub modified: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct WindowsPathSummary {
    pub policy: String,
    pub sanitized: usize,
    pub skipped: usize,
}

#[derive(Debug, Serialize)]
pub struct WindowsPathSamples {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sanitized: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct WindowsPathReport {
    pub summary: WindowsPathSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub samples: Option<WindowsPathSamples>,
}

#[derive(Debug, Serialize)]
pub struct Metadata {
    pub version: String,
    pub timestamp: String,
}

#[derive(Debug, Serialize)]
pub struct ReportData {
    pub summary: Summary,
    pub statistics: Statistics,
    pub samples: Samples,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows_path: Option<WindowsPathReport>,
    pub metadata: Metadata,
}

pub struct FinalizeContext<'a> {
    pub opts: &'a Options,
    pub debug_dir: &'a Path,
    pub ref_renames: BTreeSet<(Vec<u8>, Vec<u8>)>,
    pub commit_pairs: Vec<(Vec<u8>, Option<u32>)>,
    pub buffered_tag_resets: Vec<(Vec<u8>, Vec<u8>)>,
    pub annotated_tag_refs: BTreeSet<Vec<u8>>,
    pub updated_branch_refs: BTreeSet<Vec<u8>>,
    pub branch_reset_targets: Vec<(Vec<u8>, Vec<u8>)>,
    pub import_broken: bool,
    pub allow_flush_tag_resets: bool,
}

// Flush buffered lightweight tag resets to outputs prior to sending 'done'.
pub fn flush_lightweight_tag_resets(
    buffered_tag_resets: &mut Vec<(Vec<u8>, Vec<u8>)>,
    annotated_tag_refs: &BTreeSet<Vec<u8>>,
    filt_file: &mut dyn Write,
    mut fi_in: Option<&mut dyn Write>,
    import_broken: &mut bool,
) -> io::Result<()> {
    if buffered_tag_resets.is_empty() {
        return Ok(());
    }
    let mut emitted: BTreeSet<Vec<u8>> = BTreeSet::new();
    let items = std::mem::take(buffered_tag_resets);
    for (ref_full, from_line) in items.into_iter() {
        if annotated_tag_refs.contains(&ref_full) {
            continue;
        }
        if emitted.contains(&ref_full) {
            continue;
        }
        let mut reset_line = Vec::with_capacity(7 + ref_full.len() + 1);
        reset_line.extend_from_slice(b"reset ");
        reset_line.extend_from_slice(&ref_full);
        reset_line.push(b'\n');
        filt_file.write_all(&reset_line)?;
        filt_file.write_all(&from_line)?;
        if let Some(ref mut fi) = fi_in {
            if let Err(e) = fi.write_all(&reset_line) {
                if e.kind() == io::ErrorKind::BrokenPipe {
                    *import_broken = true;
                } else {
                    return Err(e);
                }
            }
            if let Err(e) = fi.write_all(&from_line) {
                if e.kind() == io::ErrorKind::BrokenPipe {
                    *import_broken = true;
                } else {
                    return Err(e);
                }
            }
        }

        emitted.insert(ref_full);
    }
    Ok(())
}

pub fn finalize(
    mut ctx: FinalizeContext<'_>,
    filt_file: &mut dyn Write,
    mut fi_in: Option<Box<dyn Write>>,
    fe: &mut Child,
    fi: Option<&mut Child>,
    report: Option<ReportData>,
) -> Result<()> {
    let opts = ctx.opts;
    if ctx.allow_flush_tag_resets {
        flush_lightweight_tag_resets(
            &mut ctx.buffered_tag_resets,
            &ctx.annotated_tag_refs,
            filt_file,
            fi_in.as_mut().map(|w| w.as_mut() as &mut dyn Write),
            &mut ctx.import_broken,
        )?;
    }

    // Explicitly flush before closing stdin. A BufWriter drop discards errors.
    let flushed = fi_in.map(|mut stdin| stdin.flush()).transpose();
    if ctx.import_broken || flushed.is_err() {
        let _ = fe.kill();
    }
    let export_status = fe.wait();
    let import_status = fi.map(Child::wait).transpose();
    let export_status = export_status.map_err(|e| stage_error("waiting for fast-export", e))?;
    let import_status = import_status.map_err(|e| stage_error("waiting for fast-import", e))?;
    if !export_status.success() && !ctx.import_broken && flushed.is_ok() {
        return Err(io::Error::other(format!("fast-export failed: {export_status}")).into());
    }
    if let Some(status) = import_status {
        if !status.success() {
            return Err(io::Error::other(format!("fast-import failed: {status}")).into());
        }
    }
    flushed.map_err(|e| stage_error("flushing fast-import", e))?;
    if ctx.import_broken {
        return Err(io::Error::other("fast-import failed: broken pipe").into());
    }
    filt_file
        .flush()
        .map_err(|e| stage_error("flushing debug stream", e))?;

    if opts.dry_run {
        write_reports(opts, ctx.debug_dir, report.as_ref())
            .map_err(|e| stage_error("writing preview report", e))?;
        return Ok(());
    }

    let marks = read_marks(ctx.debug_dir).map_err(|e| stage_error("reading target-marks", e))?;
    if ctx
        .commit_pairs
        .iter()
        .filter_map(|(_, mark)| *mark)
        .any(|mark| !marks.contains_key(&mark))
    {
        return Err(io::Error::other("target-marks validation failed: missing commit mark").into());
    }
    let refs_after = apply_ref_updates(&ctx, &marks).map_err(|e| stage_error("ref update", e))?;
    finalize_head(&ctx, &refs_after).map_err(|e| stage_error("HEAD update", e))?;
    write_maps(&ctx, &marks).map_err(|e| stage_error("writing rewrite maps", e))?;

    // Resolve HEAD before resetting so a renamed branch is checked out correctly.
    if opts.reset && !gitutil::is_bare_repository(&opts.target)? {
        let mut reset = Command::new("git");
        reset.arg("-C").arg(&opts.target).arg("reset");
        if opts.quiet {
            reset.arg("--quiet");
        }
        run_required(reset.arg("--hard"), "git reset --hard")?;
    }
    write_reports(opts, ctx.debug_dir, report.as_ref())
        .map_err(|e| stage_error("writing rewrite report", e))?;
    migrate::remove_origin_remote_if_applicable(opts)?;
    match opts.cleanup {
        crate::opts::CleanupMode::None => {}
        crate::opts::CleanupMode::Standard => run_repo_cleanup(&opts.target, false)?,
        crate::opts::CleanupMode::Aggressive => run_repo_cleanup(&opts.target, true)?,
    }
    Ok(())
}

fn stage_error(stage: &str, err: io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("{stage} failed: {err}"))
}

fn run_required(command: &mut Command, stage: &str) -> io::Result<()> {
    // In particular, reset --hard normally prints the new commit subject.
    let status = command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| stage_error(stage, e))?;
    if !status.success() {
        return Err(io::Error::other(format!("{stage} failed: {status}")));
    }
    Ok(())
}

fn read_marks(debug_dir: &Path) -> io::Result<HashMap<u32, Vec<u8>>> {
    let mut marks = HashMap::new();
    let mut reader = BufReader::new(File::open(debug_dir.join("target-marks"))?);
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 {
        let (mark, oid) = line
            .trim_end()
            .split_once(' ')
            .ok_or_else(|| io::Error::other("invalid target mark record"))?;
        let number = mark
            .strip_prefix(':')
            .and_then(|s| s.parse::<u32>().ok())
            .ok_or_else(|| io::Error::other("invalid target mark number"))?;
        if !matches!(oid.len(), 40 | 64) || !oid.as_bytes().iter().all(u8::is_ascii_hexdigit) {
            return Err(io::Error::other("invalid target object ID"));
        }
        marks.insert(number, oid.as_bytes().to_vec());
        line.clear();
    }
    Ok(marks)
}

fn apply_ref_updates(
    ctx: &FinalizeContext<'_>,
    marks: &HashMap<u32, Vec<u8>>,
) -> io::Result<HashMap<String, String>> {
    let mut updates = BTreeMap::new();
    for (refname, target) in &ctx.branch_reset_targets {
        let oid = resolve_reset_target(target, marks, ctx.opts)?;
        updates.insert(refname.clone(), oid);
    }
    let before = gitutil::get_all_refs(&ctx.opts.target)?;
    let mut payload = Vec::new();
    let mut deleted = Vec::new();
    for (refname, oid) in &updates {
        payload.extend_from_slice(b"update ");
        payload.extend_from_slice(refname);
        payload.push(b' ');
        payload.extend_from_slice(oid);
        payload.push(b'\n');
    }
    for (old, new) in &ctx.ref_renames {
        // The original ref can be absent when importing to another repository.
        let old_ref = String::from_utf8_lossy(old);
        if old == new || !before.contains_key(old_ref.as_ref()) {
            continue;
        }
        if !before.contains_key(String::from_utf8_lossy(new).as_ref()) && !updates.contains_key(new)
        {
            return Err(io::Error::other(
                "ref rename failed: missing replacement ref",
            ));
        }
        payload.extend_from_slice(b"delete ");
        payload.extend_from_slice(old);
        payload.push(b'\n');
        deleted.push(old_ref.into_owned());
    }
    migrate::update_refs(&ctx.opts.target, &payload)?;
    // Only derive the next snapshot after Git confirms the entire batch.
    Ok(derive_refs_after(&before, &updates, &deleted))
}

fn write_maps(ctx: &FinalizeContext<'_>, marks: &HashMap<u32, Vec<u8>>) -> io::Result<()> {
    if !ctx.ref_renames.is_empty() {
        let mut f = create_file(ctx.debug_dir.join("ref-map"))?;
        for (old, new) in &ctx.ref_renames {
            f.write_all(old)?;
            f.write_all(b" ")?;
            f.write_all(new)?;
            f.write_all(b"\n")?;
        }
    }

    // Only current stream pairs are authoritative. A debug export may be stale.
    let mut f = create_file(ctx.debug_dir.join("commit-map"))?;
    for (old, mark) in &ctx.commit_pairs {
        f.write_all(old)?;
        f.write_all(b" ")?;
        if let Some(m) = mark {
            f.write_all(&marks[m])?;
        } else {
            f.write_all(b"0000000000000000000000000000000000000000")?;
        }
        f.write_all(b"\n")?;
    }
    Ok(())
}

fn write_reports(opts: &Options, debug_dir: &Path, report: Option<&ReportData>) -> io::Result<()> {
    // Always emit windows path compatibility report when policy had hits.
    if let Some(r) = report {
        if let Some(ref wp) = r.windows_path {
            let total_hits = wp.summary.sanitized + wp.summary.skipped;
            if total_hits > 0 {
                let path_report = debug_dir.join("windows-path-report.txt");
                let mut f = create_file(&path_report)?;
                writeln!(f, "=== Windows Path Compatibility Report ===")?;
                writeln!(f, "Policy: {}", wp.summary.policy)?;
                writeln!(f, "Sanitized: {}", wp.summary.sanitized)?;
                writeln!(f, "Skipped: {}", wp.summary.skipped)?;
                if let Some(samples) = &wp.samples {
                    if !samples.sanitized.is_empty() {
                        writeln!(f, "\n=== Sanitized paths ===")?;
                        for s in &samples.sanitized {
                            writeln!(f, "{}", s)?;
                        }
                    }
                    if !samples.skipped.is_empty() {
                        writeln!(f, "\n=== Skipped paths ===")?;
                        for s in &samples.skipped {
                            writeln!(f, "{}", s)?;
                        }
                    }
                }
                eprintln!(
                    "warning: path compatibility policy '{}' (sanitized: {}, skipped: {}); details: {}",
                    wp.summary.policy,
                    wp.summary.sanitized,
                    wp.summary.skipped,
                    path_report.display()
                );
            }
        }
    }

    // Optional reporting (use only stream-collected data; no rescans)
    if opts.write_report || opts.write_report_json {
        // Write text report
        if opts.write_report {
            let mut f = create_file(debug_dir.join("report.txt"))?;
            if let Some(r) = report {
                if opts.dry_run {
                    writeln!(f, "Preview (dry run). No history written.")?;
                }
                writeln!(f, "=== Summary ===")?;
                writeln!(
                    f,
                    "Blobs stripped by size: {}",
                    r.summary.blobs_stripped_by_size
                )?;
                writeln!(
                    f,
                    "Blobs stripped by SHA: {}",
                    r.summary.blobs_stripped_by_sha
                )?;
                writeln!(
                    f,
                    "Blobs modified by replace-text: {}",
                    r.summary.blobs_modified
                )?;
                writeln!(f, "\n=== Statistics ===")?;
                writeln!(
                    f,
                    "Total commits processed: {}",
                    r.statistics.commits_processed
                )?;
                writeln!(f, "Total blobs processed: {}", r.statistics.blobs_processed)?;
                writeln!(f, "Total refs rewritten: {}", r.statistics.refs_rewritten)?;
                if !r.samples.by_size.is_empty() {
                    writeln!(f, "\n=== Sample paths (size) ===")?;
                    for p in &r.samples.by_size {
                        writeln!(f, "{}", p)?;
                    }
                }
                if !r.samples.by_sha.is_empty() {
                    writeln!(f, "\n=== Sample paths (sha) ===")?;
                    for p in &r.samples.by_sha {
                        writeln!(f, "{}", p)?;
                    }
                }
                if !r.samples.modified.is_empty() {
                    writeln!(f, "\n=== Sample paths (modified) ===")?;
                    for p in &r.samples.modified {
                        writeln!(f, "{}", p)?;
                    }
                }
                if let Some(ref wp) = r.windows_path {
                    let total_hits = wp.summary.sanitized + wp.summary.skipped;
                    if total_hits > 0 {
                        writeln!(f, "\n=== Windows path compatibility ===")?;
                        writeln!(f, "Policy: {}", wp.summary.policy)?;
                        writeln!(f, "Sanitized: {}", wp.summary.sanitized)?;
                        writeln!(f, "Skipped: {}", wp.summary.skipped)?;
                        if let Some(samples) = &wp.samples {
                            if !samples.sanitized.is_empty() {
                                writeln!(f, "\n=== Sample paths (path-compat sanitized) ===")?;
                                for p in &samples.sanitized {
                                    writeln!(f, "{}", p)?;
                                }
                            }
                            if !samples.skipped.is_empty() {
                                writeln!(f, "\n=== Sample paths (path-compat skipped) ===")?;
                                for p in &samples.skipped {
                                    writeln!(f, "{}", p)?;
                                }
                            }
                        }
                    }
                }
            } else {
                writeln!(f, "No report data collected.")?;
            }
        }
        // Write JSON report
        if opts.write_report_json {
            let json_path = debug_dir.join("report.json");
            let mut f = create_file(json_path)?;
            if let Some(r) = report {
                let json = serde_json::to_string_pretty(r)
                    .map_err(|e| io::Error::other(format!("JSON serialization failed: {e}")))?;
                f.write_all(json.as_bytes())?;
            } else {
                let empty = serde_json::to_string_pretty(&serde_json::json!({
                    "error": "No report data collected"
                }))
                .map_err(|e| io::Error::other(format!("JSON serialization failed: {e}")))?;
                f.write_all(empty.as_bytes())?;
            }
        }
    }

    Ok(())
}

fn finalize_head(ctx: &FinalizeContext<'_>, refs: &HashMap<String, String>) -> io::Result<()> {
    let head = Command::new("git")
        .arg("-C")
        .arg(&ctx.opts.target)
        .args(["symbolic-ref", "-q", "HEAD"])
        .output()?;
    let replacement = match head.status.code() {
        Some(0) => {
            let current = String::from_utf8_lossy(&head.stdout);
            if refs.contains_key(current.trim()) {
                return Ok(());
            }
            ctx.ref_renames
                .iter()
                .find(|(old, _)| old.as_slice() == current.trim().as_bytes())
                .map(|(_, new)| String::from_utf8_lossy(new).into_owned())
        }
        Some(1) => None, // Detached HEAD, not a Git failure.
        _ => {
            return Err(io::Error::other(format!(
                "git symbolic-ref failed: {}",
                head.status
            )))
        }
    };
    let fallback = replacement
        .filter(|name| refs.contains_key(name))
        .or_else(|| {
            ctx.updated_branch_refs
                .iter()
                .map(|name| String::from_utf8_lossy(name).into_owned())
                .find(|name| refs.contains_key(name))
        })
        .or_else(|| {
            // A detached checkout with no rewritten branches must stay detached.
            if !head.status.success() {
                return None;
            }
            refs.keys()
                .filter(|name| name.starts_with("refs/heads/"))
                .min()
                .cloned()
        });
    if let Some(branch) = fallback {
        run_required(
            Command::new("git").arg("-C").arg(&ctx.opts.target).args([
                "symbolic-ref",
                "HEAD",
                &branch,
            ]),
            "git symbolic-ref HEAD",
        )?;
    }
    Ok(())
}

fn run_repo_cleanup(target: &Path, aggressive: bool) -> io::Result<()> {
    let mut reflog = Command::new("git");
    reflog
        .arg("-C")
        .arg(target)
        .arg("reflog")
        .arg("expire")
        .arg("--expire=now");
    if aggressive {
        reflog.arg("--expire-unreachable=now");
    }
    reflog.arg("--all");
    run_required(&mut reflog, "git reflog expire")?;

    let mut gc = Command::new("git");
    gc.arg("-C")
        .arg(target)
        .arg("gc")
        .arg("--prune=now")
        .arg("--quiet");
    if aggressive {
        gc.arg("--aggressive");
    }
    run_required(&mut gc, "git gc")
}

fn resolve_reset_target(
    target: &[u8],
    mark_to_id: &HashMap<u32, Vec<u8>>,
    opts: &Options,
) -> io::Result<Vec<u8>> {
    if target.is_empty() {
        return Err(io::Error::other("empty ref update target"));
    }
    if let Some(mark) = target.strip_prefix(b":") {
        return std::str::from_utf8(mark)
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .and_then(|number| mark_to_id.get(&number).cloned())
            .ok_or_else(|| io::Error::other("missing target mark for ref update"));
    }
    if matches!(target.len(), 40 | 64) && target.iter().all(u8::is_ascii_hexdigit) {
        return Ok(target.to_ascii_lowercase());
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(&opts.target)
        .args(["rev-parse", "--verify"])
        .arg(String::from_utf8_lossy(target).as_ref())
        .output()
        .map_err(|e| stage_error("git rev-parse", e))?;
    let oid = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || oid.trim().is_empty() {
        return Err(io::Error::other(
            "git rev-parse could not resolve ref update target",
        ));
    }
    Ok(oid.trim().as_bytes().to_vec())
}

/// Derive the post-update ref set from the pre-update snapshot plus the applied
/// updates and deletes. This mirrors what a fresh `git for-each-ref` would
/// report after a successful `git update-ref --stdin`, letting HEAD
/// finalization avoid a second full ref scan. Updates insert/overwrite a ref;
/// deletes remove it (applied after updates, matching update-ref's in-order
/// processing where an update + delete of the same ref nets to deleted).
fn derive_refs_after(
    before: &HashMap<String, String>,
    updates: &BTreeMap<Vec<u8>, Vec<u8>>,
    deleted: &[String],
) -> HashMap<String, String> {
    let mut after = before.clone();
    for (refname, oid) in updates {
        after.insert(
            String::from_utf8_lossy(refname).into_owned(),
            String::from_utf8_lossy(oid).into_owned(),
        );
    }
    for name in deleted {
        after.remove(name);
    }
    after
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn refs_map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn derive_refs_after_applies_updates_and_deletes() {
        let before = refs_map(&[
            ("refs/heads/main", "aaa"),
            ("refs/heads/old", "bbb"),
            ("refs/tags/v1", "ccc"),
        ]);
        let mut updates: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        updates.insert(b"refs/heads/main".to_vec(), b"ddd".to_vec()); // overwrite
        updates.insert(b"refs/heads/new".to_vec(), b"eee".to_vec()); // insert
        let deleted = vec!["refs/heads/old".to_string()];

        let after = derive_refs_after(&before, &updates, &deleted);

        assert_eq!(
            after.get("refs/heads/main").map(String::as_str),
            Some("ddd")
        );
        assert_eq!(after.get("refs/heads/new").map(String::as_str), Some("eee"));
        assert_eq!(after.get("refs/tags/v1").map(String::as_str), Some("ccc"));
        assert!(!after.contains_key("refs/heads/old"));
        assert_eq!(after.len(), 3);
    }

    #[test]
    fn derive_refs_after_update_then_delete_same_ref_nets_to_deleted() {
        // update-ref processes updates before deletes; deletes win.
        let before = refs_map(&[("refs/heads/x", "aaa")]);
        let mut updates: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        updates.insert(b"refs/heads/x".to_vec(), b"bbb".to_vec());
        let deleted = vec!["refs/heads/x".to_string()];

        let after = derive_refs_after(&before, &updates, &deleted);

        assert!(!after.contains_key("refs/heads/x"));
        assert!(after.is_empty());
    }

    #[test]
    fn derive_refs_after_no_changes_equals_before() {
        let before = refs_map(&[("refs/heads/main", "aaa")]);
        let after = derive_refs_after(&before, &BTreeMap::new(), &[]);
        assert_eq!(after, before);
    }

    struct BrokenPipeWriter;

    impl Write for BrokenPipeWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "simulated broken pipe",
            ))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn run_git(repo: &Path, args: &[&str]) -> std::process::ExitStatus {
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .expect("git command should execute")
    }

    fn git_output(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("git command should execute");
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    fn init_repo() -> TempDir {
        let dir = tempfile::tempdir().expect("create tempdir");
        assert!(run_git(dir.path(), &["init"]).success());
        assert!(run_git(dir.path(), &["config", "user.name", "Finalize Test"]).success());
        assert!(run_git(dir.path(), &["config", "user.email", "finalize@test"]).success());
        std::fs::write(dir.path().join("README.md"), "seed\n").expect("write README");
        assert!(run_git(dir.path(), &["add", "README.md"]).success());
        assert!(run_git(dir.path(), &["commit", "-m", "seed"]).success());
        dir
    }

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
        let mut import_broken = false;

        flush_lightweight_tag_resets(
            &mut buffered,
            &annotated,
            &mut out,
            None,
            &mut import_broken,
        )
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
        assert!(!import_broken);
    }

    #[test]
    fn flush_lightweight_tag_resets_marks_import_broken_on_broken_pipe() {
        let mut buffered = vec![(b"refs/tags/v1".to_vec(), b"from :1\n".to_vec())];
        let annotated = BTreeSet::new();
        let mut out = Vec::new();
        let mut pipe = BrokenPipeWriter;
        let mut import_broken = false;

        flush_lightweight_tag_resets(
            &mut buffered,
            &annotated,
            &mut out,
            Some(&mut pipe),
            &mut import_broken,
        )
        .expect("broken pipe should not fail flush");

        assert!(import_broken, "broken pipe should be tracked");
    }

    #[test]
    fn resolve_reset_target_handles_mark_hex_and_empty_inputs() {
        let repo = init_repo();
        let opts = Options {
            target: repo.path().to_path_buf(),
            ..Options::default()
        };
        let mark_map =
            HashMap::from([(7_u32, b"1234567890abcdef1234567890abcdef12345678".to_vec())]);

        assert!(resolve_reset_target(b"", &mark_map, &opts).is_err());

        let by_mark = resolve_reset_target(b":7", &mark_map, &opts).expect("mark should resolve");
        assert_eq!(
            by_mark,
            b"1234567890abcdef1234567890abcdef12345678".to_vec()
        );

        assert!(resolve_reset_target(b":999", &mark_map, &opts).is_err());

        let by_hex = resolve_reset_target(
            b"ABCDEFABCDEFABCDEFABCDEFABCDEFABCDEFABCD",
            &mark_map,
            &opts,
        )
        .expect("hex target should resolve");
        assert_eq!(by_hex, b"abcdefabcdefabcdefabcdefabcdefabcdefabcd".to_vec());
    }

    #[test]
    fn resolve_reset_target_resolves_refspec_with_rev_parse() {
        let repo = init_repo();
        let opts = Options {
            target: repo.path().to_path_buf(),
            ..Options::default()
        };
        let mark_map = HashMap::new();

        let head = git_output(repo.path(), &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let resolved =
            resolve_reset_target(b"HEAD", &mark_map, &opts).expect("HEAD should produce oid");
        assert_eq!(String::from_utf8_lossy(&resolved), head);

        assert!(resolve_reset_target(b"refs/heads/does-not-exist", &mark_map, &opts).is_err());
    }

    #[test]
    fn run_repo_cleanup_propagates_git_errors() {
        let non_repo = tempfile::tempdir().expect("create tempdir");
        assert!(run_repo_cleanup(non_repo.path(), false).is_err());
        assert!(run_repo_cleanup(non_repo.path(), true).is_err());

        let repo = init_repo();
        run_repo_cleanup(repo.path(), false).unwrap();
        run_repo_cleanup(repo.path(), true).unwrap();
    }

    #[test]
    fn finalize_writes_only_reports_in_dry_run_mode() {
        let repo = init_repo();
        let debug_dir = repo.path().join(".git/filter-repo");
        std::fs::create_dir_all(&debug_dir).unwrap();

        let old1 = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_vec();
        let old2 = b"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_vec();
        std::fs::write(debug_dir.join("target-marks"), "intentionally invalid")
            .expect("write target marks");
        let opts = Options {
            source: repo.path().to_path_buf(),
            target: repo.path().to_path_buf(),
            dry_run: true,
            quiet: true,
            write_report: true,
            write_report_json: true,
            ..Default::default()
        };

        let report = ReportData {
            summary: Summary {
                blobs_stripped_by_size: 2,
                blobs_stripped_by_sha: 1,
                blobs_modified: 3,
            },
            statistics: Statistics {
                commits_processed: 10,
                blobs_processed: 20,
                refs_rewritten: 5,
            },
            samples: Samples {
                by_size: vec!["path/size.bin".to_string()],
                by_sha: vec!["path/sha.bin".to_string()],
                modified: vec!["path/modified.bin".to_string()],
            },
            windows_path: None,
            metadata: Metadata {
                version: "0.2.0".to_string(),
                timestamp: "1234567890".to_string(),
            },
        };

        let mut fe = Command::new("git")
            .arg("--version")
            .stdout(Stdio::null())
            .spawn()
            .expect("spawn git --version");
        let mut filtered = Vec::<u8>::new();
        finalize(
            FinalizeContext {
                opts: &opts,
                debug_dir: &debug_dir,
                ref_renames: BTreeSet::from([(
                    b"refs/heads/old".to_vec(),
                    b"refs/heads/new".to_vec(),
                )]),
                commit_pairs: vec![(old1.clone(), Some(1)), (old2.clone(), None)],
                buffered_tag_resets: vec![(b"refs/tags/v1".to_vec(), b"from :1\n".to_vec())],
                annotated_tag_refs: BTreeSet::new(),
                updated_branch_refs: BTreeSet::new(),
                branch_reset_targets: Vec::new(),
                import_broken: false,
                allow_flush_tag_resets: true,
            },
            &mut filtered,
            Some(Box::new(Vec::<u8>::new())),
            &mut fe,
            None,
            Some(report),
        )
        .expect("finalize should succeed");

        assert!(!debug_dir.join("commit-map").exists());
        assert!(!debug_dir.join("ref-map").exists());

        let report_txt =
            std::fs::read_to_string(debug_dir.join("report.txt")).expect("read report.txt");
        assert!(report_txt.contains("=== Summary ==="));
        assert!(report_txt.contains("Blobs stripped by size: 2"));
        assert!(report_txt.contains("=== Sample paths (modified) ==="));

        let report_json =
            std::fs::read_to_string(debug_dir.join("report.json")).expect("read report.json");
        assert!(report_json.contains("\"blobs_stripped_by_size\": 2"));
        assert!(report_json.contains("\"samples\""));
        assert!(report_json.contains("\"modified\""));

        let filtered_out = String::from_utf8(filtered).expect("filtered bytes should be utf8");
        assert!(filtered_out.contains("reset refs/tags/v1\nfrom :1\n"));
    }

    #[test]
    fn finalize_ignores_stale_filtered_stream_when_commit_pairs_empty() {
        let repo = init_repo();
        let debug_dir = repo.path().join(".git/filter-repo");
        std::fs::create_dir_all(&debug_dir).unwrap();

        let old = "cccccccccccccccccccccccccccccccccccccccc";
        let new_id = "2222222222222222222222222222222222222222";
        std::fs::write(debug_dir.join("target-marks"), format!(":7 {new_id}\n"))
            .expect("write target marks");

        let filtered_stream =
            format!("commit refs/heads/main\nmark :7\noriginal-oid {old}\ndata 5\nhello\n\n");
        std::fs::write(
            debug_dir.join("fast-export.filtered"),
            filtered_stream.as_bytes(),
        )
        .expect("write filtered stream");

        let opts = Options {
            source: repo.path().to_path_buf(),
            target: repo.path().to_path_buf(),
            dry_run: false,
            quiet: true,
            ..Default::default()
        };

        let mut fe = Command::new("git")
            .arg("--version")
            .stdout(Stdio::null())
            .spawn()
            .expect("spawn git --version");
        let mut filtered_out = Vec::<u8>::new();
        finalize(
            FinalizeContext {
                opts: &opts,
                debug_dir: &debug_dir,
                ref_renames: BTreeSet::new(),
                commit_pairs: Vec::new(),
                buffered_tag_resets: Vec::new(),
                annotated_tag_refs: BTreeSet::new(),
                updated_branch_refs: BTreeSet::new(),
                branch_reset_targets: Vec::new(),
                import_broken: false,
                allow_flush_tag_resets: false,
            },
            &mut filtered_out,
            None,
            &mut fe,
            None,
            None,
        )
        .expect("finalize should succeed");

        let commit_map =
            std::fs::read_to_string(debug_dir.join("commit-map")).expect("read commit-map");
        assert!(commit_map.is_empty());
    }
}
