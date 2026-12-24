//! Repository analysis over a reachable object inventory. This module owns
//! the metrics and thresholds; presentation and data access are adapters.
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::io;

use serde::Serialize;

use crate::inspection::{HistoryVisitor, Object, RepositoryReader};

#[derive(Debug, Clone)]
pub struct AnalyzeThresholds {
    pub warn_total_bytes: u64,
    pub crit_total_bytes: u64,
    pub warn_blob_bytes: u64,
    pub warn_ref_count: usize,
    pub warn_object_count: usize,
    pub warn_tree_entries: usize,
    pub warn_path_length: usize,
    pub warn_duplicate_paths: usize,
    pub warn_commit_msg_bytes: usize,
    pub warn_max_parents: usize,
}

impl Default for AnalyzeThresholds {
    fn default() -> Self {
        Self {
            warn_total_bytes: 1024 * 1024 * 1024,
            crit_total_bytes: 5 * 1024 * 1024 * 1024,
            warn_blob_bytes: 10 * 1024 * 1024,
            warn_ref_count: 20_000,
            warn_object_count: 10_000_000,
            warn_tree_entries: 2_000,
            warn_path_length: 200,
            warn_duplicate_paths: 1_000,
            warn_commit_msg_bytes: 10_000,
            warn_max_parents: 8,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum WarningLevel {
    Info,
    Warning,
    Critical,
}

#[derive(Debug, Clone, Serialize)]
pub struct Warning {
    pub level: WarningLevel,
    pub message: String,
    pub recommendation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ObjectStat {
    pub oid: String,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct FileStat {
    pub path: String,
    pub size: u64,
    pub versions: usize,
    pub largest_oid: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DirectoryStat {
    pub path: String,
    pub entries: usize,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct PathStat {
    pub path: String,
    pub length: usize,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct CommitMessageStat {
    pub oid: String,
    pub length: usize,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct RepositoryMetrics {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    pub loose_objects: u64,
    pub loose_size_bytes: u64,
    pub packed_objects: u64,
    pub packed_size_bytes: u64,
    pub total_objects: u64,
    pub total_size_bytes: u64,
    pub object_types: BTreeMap<String, u64>,
    pub object_type_sizes: BTreeMap<String, u64>,
    pub tree_total_size_bytes: u64,
    pub total_tree_entries: u64,
    pub checkout_files: u64,
    pub checkout_directories: u64,
    pub checkout_total_size_bytes: u64,
    pub checkout_max_path_depth: usize,
    pub checkout_symlinks: u64,
    pub checkout_submodules: u64,
    pub refs_total: usize,
    pub refs_heads: usize,
    pub refs_tags: usize,
    pub refs_remotes: usize,
    pub refs_other: usize,
    pub largest_commits: Vec<ObjectStat>,
    pub largest_blobs: Vec<ObjectStat>,
    pub largest_files: Vec<FileStat>,
    pub largest_trees: Vec<ObjectStat>,
    pub largest_tags: Vec<ObjectStat>,
    pub max_tree_entries: Option<DirectoryStat>,
    pub blobs_over_threshold: Vec<ObjectStat>,
    pub directory_hotspots: Option<DirectoryStat>,
    pub longest_path: Option<PathStat>,
    pub max_commit_parents: usize,
    pub oversized_commit_messages: Vec<CommitMessageStat>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AnalysisReport {
    pub metrics: RepositoryMetrics,
    pub warnings: Vec<Warning>,
}

pub struct AnalyzePlan<'a> {
    pub top: usize,
    pub thresholds: &'a AnalyzeThresholds,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalysisStage {
    Start,
    Inventory,
    History,
    Checkout,
    Complete,
}

pub fn run(
    repo: &dyn RepositoryReader,
    plan: AnalyzePlan<'_>,
    mut progress: impl FnMut(AnalysisStage),
) -> io::Result<AnalysisReport> {
    progress(AnalysisStage::Start);
    progress(AnalysisStage::Inventory);
    let footprint = repo.footprint()?;
    let mut metrics = RepositoryMetrics {
        workdir: Some(repo.workdir()),
        loose_objects: footprint.loose_objects,
        loose_size_bytes: footprint.loose_size_bytes,
        packed_objects: footprint.packed_objects,
        packed_size_bytes: footprint.packed_size_bytes,
        ..Default::default()
    };
    for name in repo.refs()? {
        metrics.refs_total += 1;
        if name.starts_with("refs/heads/") {
            metrics.refs_heads += 1;
        } else if name.starts_with("refs/tags/") {
            metrics.refs_tags += 1;
        } else if name.starts_with("refs/remotes/") {
            metrics.refs_remotes += 1;
        } else {
            metrics.refs_other += 1;
        }
    }
    repo.visit_history(&mut History {
        metrics: &mut metrics,
        plan: &plan,
        rankings: Rankings::default(),
        progress: &mut progress,
    })?;
    metrics
        .oversized_commit_messages
        .sort_by(|a, b| b.length.cmp(&a.length).then_with(|| a.oid.cmp(&b.oid)));
    progress(AnalysisStage::Checkout);
    collect_checkout(repo, &mut metrics)?;
    let warnings = evaluate_warnings(&metrics, plan.thresholds);
    progress(AnalysisStage::Complete);
    Ok(AnalysisReport { metrics, warnings })
}

// Size, then OID, then the first known path.
type RankedObject = Reverse<(u64, String, Option<String>)>;

/// Clone an ID or path only when it enters a top list.
#[derive(Default)]
struct Largest(BinaryHeap<RankedObject>);

impl Largest {
    fn consider(&mut self, object: &Object, limit: usize) {
        if limit == 0 {
            return;
        }
        let path = object.paths.first();
        let entry = || Reverse((object.size, object.oid.clone(), path.cloned()));
        if self.0.len() < limit {
            self.0.push(entry());
        } else if let Some(mut smallest) = self.0.peek_mut() {
            let Reverse((size, oid, first)) = &*smallest;
            if (object.size, &object.oid, path) > (*size, oid, first.as_ref()) {
                *smallest = entry();
            }
        }
    }

    fn finish(self) -> Vec<ObjectStat> {
        self.0
            .into_sorted_vec()
            .into_iter()
            .map(|Reverse((size, oid, path))| ObjectStat { oid, size, path })
            .collect()
    }
}

#[derive(Default)]
struct Rankings {
    commits: Largest,
    trees: Largest,
    tags: Largest,
    blobs: Largest,
    hits: Largest,
    files: HashMap<String, (u64, String, usize)>,
}

impl Rankings {
    fn observe(
        &mut self,
        object: &Object,
        plan: &AnalyzePlan<'_>,
        metrics: &mut RepositoryMetrics,
    ) {
        metrics.total_objects += 1;
        let size = object.size;
        *metrics.object_types.entry(object.kind.clone()).or_default() += 1;
        *metrics
            .object_type_sizes
            .entry(object.kind.clone())
            .or_default() += size;
        metrics.total_size_bytes = metrics.total_size_bytes.saturating_add(size);
        match object.kind.as_str() {
            "commit" => self.commits.consider(object, plan.top),
            "tree" => {
                metrics.tree_total_size_bytes = metrics.tree_total_size_bytes.saturating_add(size);
                self.trees.consider(object, plan.top);
            }
            "tag" => self.tags.consider(object, plan.top),
            "blob" if !object.paths.is_empty() && plan.top > 0 => {
                self.blobs.consider(object, plan.top);
                if size >= plan.thresholds.warn_blob_bytes {
                    self.hits.consider(object, plan.top);
                }
                for path in &object.paths {
                    if let Some(file) = self.files.get_mut(path) {
                        if (size, &object.oid) > (file.0, &file.1) {
                            file.0 = size;
                            file.1.clone_from(&object.oid);
                        }
                        file.2 += 1;
                    } else {
                        self.files
                            .insert(path.clone(), (size, object.oid.clone(), 1));
                    }
                }
            }
            _ => {}
        }
    }
    fn finish(self, limit: usize, metrics: &mut RepositoryMetrics) {
        metrics.largest_commits = self.commits.finish();
        metrics.largest_trees = self.trees.finish();
        metrics.largest_tags = self.tags.finish();
        metrics.largest_blobs = self.blobs.finish();
        metrics.blobs_over_threshold = self.hits.finish();
        let mut ranked: Vec<_> = self
            .files
            .into_iter()
            .map(|(path, (size, oid, versions))| FileStat {
                path,
                size,
                largest_oid: oid,
                versions,
            })
            .collect();
        let compare =
            |a: &FileStat, b: &FileStat| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path));
        if limit < ranked.len() {
            ranked.select_nth_unstable_by(limit, compare);
            ranked.truncate(limit);
            ranked.shrink_to_fit();
        }
        ranked.sort_unstable_by(compare);
        metrics.largest_files = ranked;
    }
}

struct History<'a> {
    metrics: &'a mut RepositoryMetrics,
    plan: &'a AnalyzePlan<'a>,
    rankings: Rankings,
    progress: &'a mut dyn FnMut(AnalysisStage),
}

impl HistoryVisitor for History<'_> {
    fn select(&mut self, object: &Object) -> bool {
        self.rankings.observe(object, self.plan, self.metrics);
        matches!(object.kind.as_str(), "commit" | "tree")
    }
    fn begin_payloads(&mut self) {
        std::mem::take(&mut self.rankings).finish(self.plan.top, self.metrics);
        (self.progress)(AnalysisStage::History);
    }
    fn payload(&mut self, object: &Object, payload: &[u8]) {
        let metrics = &mut self.metrics;
        let threshold = self.plan.thresholds.warn_commit_msg_bytes;
        if object.kind == "tree" {
            let entries = count_tree_entries(payload, object.oid.len() / 2);
            metrics.total_tree_entries = metrics.total_tree_entries.saturating_add(entries);
            // Two trees can have the same entry count. Use the OID as
            // a tie-breaker instead of depending on inventory iteration order.
            if metrics.max_tree_entries.as_ref().is_none_or(|best| {
                (entries, object.oid.as_str()) > (best.entries as u64, best.path.as_str())
            }) {
                metrics.max_tree_entries = Some(DirectoryStat {
                    path: object.oid.clone(),
                    entries: entries as usize,
                });
            }
        } else {
            metrics.max_commit_parents = metrics
                .max_commit_parents
                .max(count_commit_parents(payload));
            if threshold > 0 {
                let length = commit_message_len(payload);
                if length >= threshold {
                    metrics.oversized_commit_messages.push(CommitMessageStat {
                        oid: object.oid.clone(),
                        length,
                    });
                }
            }
        }
    }
}

/// Count `parent ` header lines in a raw commit object (the parent count, which
/// matches `git rev-list --parents`). Header lines precede the first blank line.
fn count_commit_parents(payload: &[u8]) -> usize {
    let mut parents = 0;
    for line in payload.split(|&b| b == b'\n') {
        if line.is_empty() {
            break; // blank line terminates the header
        }
        if line.starts_with(b"parent ") {
            parents += 1;
        }
    }
    parents
}

/// Length in bytes of a raw commit object's message, i.e. everything after the
/// first empty header line. Equivalent to the byte length of `%B`.
fn commit_message_len(payload: &[u8]) -> usize {
    match payload.windows(2).position(|w| w == b"\n\n") {
        Some(pos) => payload.len() - (pos + 2),
        None => 0,
    }
}

/// Count the entries in a raw git tree payload. Each entry is
/// `<mode> <name>\0<raw-hash>`; `hash_len` is the raw hash width in bytes
/// (20 for SHA-1, 32 for SHA-256).
fn count_tree_entries(payload: &[u8], hash_len: usize) -> u64 {
    if hash_len == 0 {
        return 0;
    }
    let mut pos = 0usize;
    let mut count = 0u64;
    while pos < payload.len() {
        match payload[pos..].iter().position(|&b| b == 0) {
            Some(rel) => {
                pos += rel + 1 + hash_len;
                count += 1;
            }
            None => break,
        }
    }
    count
}

fn collect_checkout(
    repo: &dyn RepositoryReader,
    metrics: &mut RepositoryMetrics,
) -> io::Result<()> {
    let mut directories = HashSet::new();
    let mut directory_entries = HashMap::<String, usize>::new();
    repo.visit_checkout(&mut |entry| {
        if entry.mode == "160000" || entry.kind == "commit" {
            metrics.checkout_submodules += 1;
            return;
        }
        if entry.mode == "120000" {
            metrics.checkout_symlinks += 1;
        }
        if entry.kind == "blob" {
            metrics.checkout_files += 1;
            metrics.checkout_total_size_bytes = metrics
                .checkout_total_size_bytes
                .saturating_add(entry.size.unwrap_or(0));
        }

        let path = entry.path;
        if metrics
            .longest_path
            .as_ref()
            .is_none_or(|longest| path.len() > longest.length)
        {
            metrics.longest_path = Some(PathStat {
                path: path.to_owned(),
                length: path.len(),
            });
        }
        let mut depth = 1;
        for (i, _) in path.match_indices('/') {
            directories.insert(path[..i].to_owned());
            depth += 1;
        }
        metrics.checkout_max_path_depth = metrics.checkout_max_path_depth.max(depth);
        if let Some((parent, _)) = path.rsplit_once('/') {
            *directory_entries.entry(parent.to_string()).or_default() += 1;
        }
    })?;
    metrics.checkout_directories = directories.len() as u64;
    metrics.directory_hotspots = directory_entries
        .into_iter()
        .max_by(|(a, count_a), (b, count_b)| count_a.cmp(count_b).then_with(|| b.cmp(a)))
        .map(|(path, entries)| DirectoryStat { path, entries });
    Ok(())
}

fn evaluate_warnings(metrics: &RepositoryMetrics, thresholds: &AnalyzeThresholds) -> Vec<Warning> {
    let mut warnings = Vec::new();
    if metrics.total_size_bytes >= thresholds.crit_total_bytes {
        warnings.push(Warning {
            level: WarningLevel::Critical,
            message: format!(
                "Repository is {:.2} GiB (threshold {:.2} GiB).",
                to_gib(metrics.total_size_bytes),
                to_gib(thresholds.crit_total_bytes)
            ),
            recommendation: Some(
                "Avoid storing generated files or large media in Git; consider Git-LFS or external storage."
                    .to_string(),
            ),
        });
    } else if metrics.total_size_bytes >= thresholds.warn_total_bytes {
        warnings.push(Warning {
            level: WarningLevel::Warning,
            message: format!(
                "Repository is {:.2} GiB (warning threshold {:.2} GiB).",
                to_gib(metrics.total_size_bytes),
                to_gib(thresholds.warn_total_bytes)
            ),
            recommendation: Some(
                "Prune large assets or split the project to keep Git operations fast.".to_string(),
            ),
        });
    }
    if metrics.refs_total >= thresholds.warn_ref_count {
        warnings.push(Warning {
            level: WarningLevel::Warning,
            message: format!(
                "Repository has {} refs (warning threshold {}).",
                metrics.refs_total, thresholds.warn_ref_count
            ),
            recommendation: Some(
                "Delete stale branches/tags or move rarely-needed refs to a separate remote."
                    .to_string(),
            ),
        });
    }
    if metrics.total_objects as usize >= thresholds.warn_object_count {
        warnings.push(Warning {
            level: WarningLevel::Warning,
            message: format!(
                "Repository contains {} Git objects (warning threshold {}).",
                metrics.total_objects,
                thresholds.warn_object_count
            ),
            recommendation: Some(
                "Consider sharding the project or aggregating many tiny files to reduce object churn."
                    .to_string(),
            ),
        });
    }
    if let Some(dir) = &metrics.directory_hotspots {
        if dir.entries >= thresholds.warn_tree_entries {
            warnings.push(Warning {
                level: WarningLevel::Warning,
                message: format!(
                    "Directory '{}' has {} entries (threshold {}).",
                    dir.path, dir.entries, thresholds.warn_tree_entries
                ),
                recommendation: Some(
                    "Shard large directories into smaller subdirectories to keep tree traversals fast."
                        .to_string(),
                ),
            });
        }
    }
    if let Some(path) = &metrics.longest_path {
        if path.length >= thresholds.warn_path_length {
            warnings.push(Warning {
                level: WarningLevel::Warning,
                message: format!(
                    "Path '{}' is {} characters long (threshold {}).",
                    path.path, path.length, thresholds.warn_path_length
                ),
                recommendation: Some(
                    "Shorten deeply nested names to improve compatibility with tooling and filesystems."
                        .to_string(),
                ),
            });
        }
    }
    for blob in &metrics.blobs_over_threshold {
        warnings.push(Warning {
            level: WarningLevel::Warning,
            message: format!(
                "Blob {} is {:.2} MiB (threshold {:.2} MiB).",
                blob.oid,
                to_mib(blob.size),
                to_mib(thresholds.warn_blob_bytes)
            ),
            recommendation: Some(
                "Track large files with Git-LFS or store them outside the repository.".to_string(),
            ),
        });
    }
    if metrics.max_commit_parents > thresholds.warn_max_parents {
        warnings.push(Warning {
            level: WarningLevel::Info,
            message: format!(
                "Commit with {} parents detected (threshold {}). Octopus merges can complicate history.",
                metrics.max_commit_parents,
                thresholds.warn_max_parents
            ),
            recommendation: Some(
                "Consider rebasing large merge trains or splitting history to simplify traversal."
                    .to_string(),
            ),
        });
    }
    for msg in &metrics.oversized_commit_messages {
        warnings.push(Warning {
            level: WarningLevel::Info,
            message: format!(
                "Commit {} has a {} byte message (threshold {}).",
                msg.oid, msg.length, thresholds.warn_commit_msg_bytes
            ),
            recommendation: Some(
                "Store large logs or dumps outside Git; keep commit messages concise.".to_string(),
            ),
        });
    }
    if warnings.is_empty() {
        warnings.push(Warning {
            level: WarningLevel::Info,
            message: "No size-related issues detected above configured thresholds.".to_string(),
            recommendation: None,
        });
    }
    warnings
}

fn to_mib(bytes: u64) -> f64 {
    bytes as f64 / 1024.0 / 1024.0
}

fn to_gib(bytes: u64) -> f64 {
    bytes as f64 / 1024.0 / 1024.0 / 1024.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inspection::{CheckoutEntry, Footprint, Inventory, ObjectReader};

    fn sha1_tree_entry(mode: &str, name: &str, hash: [u8; 20]) -> Vec<u8> {
        let mut entry = Vec::new();
        entry.extend_from_slice(mode.as_bytes());
        entry.push(b' ');
        entry.extend_from_slice(name.as_bytes());
        entry.push(0);
        entry.extend_from_slice(&hash);
        entry
    }

    #[test]
    fn count_tree_entries_ignores_nul_bytes_inside_hashes() {
        // Two entries whose raw SHA-1 values both contain 0x00 bytes; a naive
        // NUL-byte count would overcount, the structured walk must return 2.
        let mut payload = Vec::new();
        payload.extend(sha1_tree_entry("100644", "a.txt", [0u8; 20]));
        let mut hash = [0xABu8; 20];
        hash[3] = 0x00;
        hash[9] = 0x00;
        payload.extend(sha1_tree_entry("100644", "b.txt", hash));

        assert_eq!(count_tree_entries(&payload, 20), 2);
    }

    #[test]
    fn count_tree_entries_handles_empty_payload_and_zero_hash_len() {
        assert_eq!(count_tree_entries(&[], 20), 0);
        assert_eq!(count_tree_entries(&[1, 2, 3], 0), 0);
    }

    fn commit_object(parents: usize, message: &str) -> Vec<u8> {
        let mut obj = Vec::new();
        obj.extend_from_slice(b"tree 1111111111111111111111111111111111111111\n");
        for _ in 0..parents {
            obj.extend_from_slice(b"parent 2222222222222222222222222222222222222222\n");
        }
        obj.extend_from_slice(b"author A <a@example.com> 0 +0000\n");
        obj.extend_from_slice(b"committer C <c@example.com> 0 +0000\n");
        obj.push(b'\n');
        obj.extend_from_slice(message.as_bytes());
        obj
    }

    #[test]
    fn count_commit_parents_counts_only_header_parent_lines() {
        assert_eq!(count_commit_parents(&commit_object(0, "msg\n")), 0);
        assert_eq!(count_commit_parents(&commit_object(1, "msg\n")), 1);
        // A "parent " occurrence inside the message must not be counted.
        assert_eq!(
            count_commit_parents(&commit_object(2, "parent of all\nbody\n")),
            2
        );
    }

    #[test]
    fn commit_message_len_matches_bytes_after_header_separator() {
        // Single-line message keeps its trailing newline (matching %B).
        assert_eq!(commit_message_len(&commit_object(0, "hello\n")), 6);
        // Multi-paragraph message: the internal blank line is part of the body.
        let msg = "subject\n\nbody\n";
        assert_eq!(commit_message_len(&commit_object(1, msg)), msg.len());
        // Non-ASCII bytes are counted by byte length, not chars.
        let utf8 = "日本語\n";
        assert_eq!(commit_message_len(&commit_object(0, utf8)), utf8.len());
        // Empty message => zero length.
        assert_eq!(commit_message_len(&commit_object(0, "")), 0);
    }

    struct Fixture {
        fail_history: bool,
    }

    impl ObjectReader for Fixture {
        fn inventory(&self) -> io::Result<Inventory> {
            let object = |id: &str, kind: &str, size: u64, paths: &[&str]| Object {
                oid: id.repeat(40),
                kind: kind.into(),
                size,
                paths: paths.iter().map(|p| p.to_string()).collect(),
            };
            Ok(Inventory {
                objects: vec![
                    object("a", "blob", 10, &["src/first"]),
                    object("b", "blob", 30, &["src/first"]),
                    object("c", "blob", 3, &["src/second"]),
                    object("d", "commit", 98, &[]),
                    object("e", "tree", 32, &[]),
                    object("f", "tree", 32, &["src"]),
                    object("1", "tag", 4, &[]),
                ],
            })
        }

        fn visit_objects(
            &self,
            objects: &[&Object],
            visit: &mut dyn FnMut(&Object, Vec<u8>),
        ) -> io::Result<()> {
            assert_eq!(objects.len(), 3);
            for obj in objects {
                let data = match obj.kind.as_str() {
                    "commit" => commit_object(2, "test\n"),
                    "tree" => sha1_tree_entry("100644", "item", [0; 20]),
                    other => panic!("unexpected payload request for {other}"),
                };
                visit(obj, data);
            }
            if self.fail_history {
                return Err(io::Error::other("history unavailable"));
            }
            Ok(())
        }
    }

    impl RepositoryReader for Fixture {
        fn workdir(&self) -> String {
            "fixture".to_owned()
        }
        fn footprint(&self) -> io::Result<Footprint> {
            Ok(Footprint {
                loose_objects: 38,
                packed_size_bytes: 4096,
                ..Default::default()
            })
        }
        fn refs(&self) -> io::Result<Vec<String>> {
            Ok([
                "refs/heads/main",
                "refs/tags/v1",
                "refs/remotes/origin/topic",
                "refs/notes/commits",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect())
        }
        fn visit_checkout(&self, visit: &mut dyn FnMut(CheckoutEntry<'_>)) -> io::Result<()> {
            assert!(!self.fail_history);
            for (mode, kind, path, size) in [
                ("100644", "blob", "src/first", Some(30)),
                ("120000", "blob", "src/links/link", Some(3)),
                ("160000", "commit", "src/modules/submodule", None),
            ] {
                visit(CheckoutEntry {
                    mode,
                    kind,
                    path,
                    size,
                });
            }
            Ok(())
        }
    }

    #[test]
    fn report_uses_reachable_sizes_and_applies_thresholds_without_git() {
        let thresholds = AnalyzeThresholds {
            warn_blob_bytes: 30,
            warn_commit_msg_bytes: 5,
            warn_max_parents: 1,
            ..Default::default()
        };
        let mut stages = Vec::new();
        let report = run(
            &Fixture {
                fail_history: false,
            },
            AnalyzePlan {
                top: 1,
                thresholds: &thresholds,
            },
            |stage| stages.push(stage),
        )
        .unwrap();
        let m = report.metrics;
        assert_eq!(
            stages,
            [
                AnalysisStage::Start,
                AnalysisStage::Inventory,
                AnalysisStage::History,
                AnalysisStage::Checkout,
                AnalysisStage::Complete
            ]
        );
        assert_eq!((m.total_objects, m.total_size_bytes), (7, 209));
        assert_eq!((m.loose_objects, m.packed_size_bytes), (38, 4096));
        assert_eq!(
            (
                m.refs_total,
                m.refs_tags,
                m.refs_heads,
                m.refs_other,
                m.refs_remotes
            ),
            (4, 1, 1, 1, 1)
        );
        assert_eq!(m.largest_files.len(), 1);
        assert_eq!(m.largest_files[0].versions, 2);
        assert_eq!(m.largest_files[0].largest_oid, "b".repeat(40));
        assert_eq!(m.blobs_over_threshold.len(), 1);
        assert_eq!(m.blobs_over_threshold[0].path.as_deref(), Some("src/first"));
        assert_eq!((m.max_commit_parents, m.total_tree_entries), (2, 2));
        assert_eq!(m.oversized_commit_messages[0].length, 5);
        assert_eq!(m.checkout_total_size_bytes, 33);
        assert_eq!(
            (
                m.checkout_symlinks,
                m.checkout_submodules,
                m.checkout_directories,
                m.checkout_max_path_depth
            ),
            (1, 1, 2, 3)
        );
        assert_eq!(report.warnings.len(), 3);
    }

    #[test]
    fn tied_tree_counts_choose_the_larger_oid_independently_of_map_iteration() {
        let report = run(
            &Fixture {
                fail_history: false,
            },
            AnalyzePlan {
                top: 0,
                thresholds: &AnalyzeThresholds::default(),
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(
            report.metrics.max_tree_entries.unwrap().path,
            "f".repeat(40)
        );
        assert!(report.metrics.largest_files.is_empty());
        assert!(report.metrics.largest_blobs.is_empty());
    }

    #[test]
    fn a_failed_history_read_stops_before_checkout_and_completion() {
        let mut stages = Vec::new();
        let err = run(
            &Fixture { fail_history: true },
            AnalyzePlan {
                top: 0,
                thresholds: &AnalyzeThresholds::default(),
            },
            |stage| stages.push(stage),
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "history unavailable");
        assert_eq!(stages.last(), Some(&AnalysisStage::History));
    }

    #[test]
    fn tied_top_entries_use_consistent_ids_and_paths() {
        let mut largest = Largest::default();
        let mut metrics = RepositoryMetrics::default();
        let inventory = Inventory {
            objects: ["b", "a", "c"]
                .into_iter()
                .map(|name| Object {
                    oid: name.repeat(40),
                    kind: "blob".into(),
                    size: 42,
                    paths: vec![name.into()],
                })
                .collect(),
        };
        for obj in &inventory.objects {
            largest.consider(obj, 1);
        }
        assert_eq!(largest.finish()[0].oid, "c".repeat(40));
        let mut rankings = Rankings::default();
        let plan = AnalyzePlan {
            top: 1,
            thresholds: &AnalyzeThresholds::default(),
        };
        for obj in &inventory.objects {
            rankings.observe(obj, &plan, &mut metrics);
        }
        rankings.finish(plan.top, &mut metrics);
        assert_eq!(metrics.largest_files[0].path, "a");
        assert_eq!(metrics.largest_blobs[0].path.as_deref(), Some("c"));
    }
}
