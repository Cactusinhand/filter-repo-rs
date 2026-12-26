//! Commit framing and parent resolution. The stream owns the transport;
//! the policy decides whether the resulting commit belongs in the history.
mod ancestry;
pub(crate) use ancestry::Ancestry;

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::plan::{CommitPolicy, CommitRecords, ImportLinks, RefPolicy};

/// Most fast-export streams allocate consecutive positive marks. Keep the
/// initial run in one counter. Omitted blobs, delayed tags and arbitrary marks
/// must leave gaps, so store exceptions without allocating up to the largest ID.
#[derive(Default)]
pub(crate) struct EmittedMarks {
    through: u32,
    sparse: HashSet<u32>,
}

impl EmittedMarks {
    pub(crate) fn insert(&mut self, mark: u32) {
        if self.through.checked_add(1) == Some(mark) {
            self.through = mark;
        } else {
            self.sparse.insert(mark);
        }
    }

    fn contains(&self, mark: u32) -> bool {
        (1..=self.through).contains(&mark) || self.sparse.contains(&mark)
    }

    pub(crate) fn highest(&self) -> u32 {
        self.sparse.iter().copied().fold(self.through, u32::max)
    }
}

pub fn rename_header(
    line: &[u8],
    policy: &RefPolicy,
    ref_renames: &mut BTreeSet<(Vec<u8>, Vec<u8>)>,
) -> Vec<u8> {
    let Some(name) = line.strip_prefix(b"commit ") else {
        return line.to_vec();
    };
    let name = name.strip_suffix(b"\n").unwrap_or(name);
    let Some(renamed) = policy.rename_ref(name) else {
        return line.to_vec();
    };
    let header = [b"commit ".as_slice(), &renamed, b"\n"].concat();
    ref_renames.insert((name.to_vec(), renamed));
    header
}

pub enum CommitAction {
    Consumed,
    Ended,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentLine {
    start: usize,
    end: usize,
    mark: Option<u32>,
    kind: ParentKind,
}

impl ParentLine {
    fn new(start: usize, end: usize, mark: Option<u32>, kind: ParentKind) -> Self {
        Self {
            start,
            end,
            mark,
            kind,
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ParentKind {
    From,
    Merge,
}

/// Per-commit state. Parent offsets always refer to the buffered header,
/// including any rewritten message and identity lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Commit {
    pub mark: Option<u32>,
    pub header: Vec<u8>,
    pub has_changes: bool,
    pub had_file_changes: bool,
    pub name: Vec<u8>,
    pub(crate) oid: Option<Vec<u8>>,
    parents: Vec<ParentLine>,
}

impl Commit {
    pub(crate) fn new(header: Vec<u8>) -> Self {
        let name = &header[b"commit ".len()..];
        Self {
            name: name.strip_suffix(b"\n").unwrap_or(name).to_vec(),
            header,
            mark: None,
            has_changes: false,
            had_file_changes: false,
            oid: None,
            parents: Vec::new(),
        }
    }

    pub(crate) fn push_header(&mut self, line: &[u8]) {
        let start = self.header.len();
        self.header.extend_from_slice(line);
        if let Some(mark) = parse_mark_number(line) {
            self.mark = Some(mark);
        } else if let Some(oid) = line.strip_prefix(b"original-oid ") {
            self.oid = Some(oid.strip_suffix(b"\n").unwrap_or(oid).to_vec());
        } else if line.starts_with(b"from ") {
            self.parents.push(ParentLine::new(
                start,
                self.header.len(),
                parse_from_mark(line),
                ParentKind::From,
            ));
        } else if line.starts_with(b"merge ") {
            self.parents.push(ParentLine::new(
                start,
                self.header.len(),
                parse_merge_mark(line),
                ParentKind::Merge,
            ));
        }
    }

    pub(crate) fn push_change(&mut self, line: &[u8]) {
        self.header.extend_from_slice(line);
        self.has_changes = true;
    }

    /// Return either a complete commit or an alias/reset for a pruned commit.
    /// This only updates in-memory bookkeeping; emitting bytes belongs to the stream.
    pub(crate) fn finish(
        mut self,
        policy: CommitPolicy,
        emitted: &EmittedMarks,
        links: &mut ImportLinks,
        pairs: &mut CommitRecords,
        ancestry: &mut Option<Ancestry>,
    ) -> Vec<u8> {
        let was_merge = self.parents.len() >= 2;
        if ancestry.as_mut().is_some_and(|g| g.record(&self).is_none()) {
            *ancestry = None;
        }
        let start = links.parents.len();
        let mut parents = resolve_parents(
            &mut self.header,
            &self.parents,
            emitted,
            &links.aliases,
            &mut links.parents,
        );
        if parents.count > 1
            && !policy.keep_degenerate
            && !self.has_changes
            && ancestry
                .as_ref()
                .is_some_and(|g| g.redundant_sides(&self, &links.aliases) == Some(true))
        {
            // No projected changes: aliasing to the first parent preserves
            // both the exact tree and every surviving side's reachability.
            parents.count = 1;
            links.parents.truncate(start + 1);
        }
        links.ends.push(links.parents.len());
        if let Some(mark) = self.mark {
            links.tip(&self.name, mark);
        }
        // A single-parent empty commit may carry a release or other
        // intentional marker. Auto prunes only changes made empty by us.
        let preserve = policy.preserve_original_empty && !self.had_file_changes && !was_merge;
        let keep = policy.should_keep(
            self.has_changes || preserve,
            self.mark,
            parents,
            was_merge && parents.count < 2,
        );
        if keep {
            self.header.push(b'\n');
            if let (Some(old), Some(mark)) = (self.oid, self.mark) {
                pairs.push(&old, Some(mark));
            }
            return self.header;
        }
        if let Some(old) = self.oid {
            pairs.push(&old, None);
        }
        let (Some(mark), Some(parent)) = (self.mark, parents.first_mark) else {
            return Vec::new();
        };
        // The first surviving parent is already canonical and emitted.
        links.aliases.insert(mark, parent);
        let mut out = build_alias(mark, parent);
        // An alias resolves later marks but doesn't itself move the branch or tag.
        out.extend_from_slice(b"reset ");
        out.extend_from_slice(&self.name);
        out.extend_from_slice(format!("\nfrom :{parent}\n\n").as_bytes());
        out
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Parents {
    pub first_mark: Option<u32>,
    pub count: usize,
}

impl CommitPolicy {
    pub fn should_keep(
        self,
        changed: bool,
        mark: Option<u32>,
        parents: Parents,
        degenerate_merge: bool,
    ) -> bool {
        // Roots, external first parents and unmarked commits cannot be aliased.
        if changed || mark.is_none() || parents.first_mark.is_none() || parents.count >= 2 {
            return true;
        }
        if degenerate_merge {
            self.keep_degenerate
        } else {
            self.keep_empty
        }
    }
}

pub(crate) fn parse_mark_value(line: &[u8], prefix_len: usize) -> Option<u32> {
    let mut num: u32 = 0;
    let mut seen = false;
    for &b in line[prefix_len..].iter() {
        if b.is_ascii_digit() {
            seen = true;
            num = num.saturating_mul(10).saturating_add((b - b'0') as u32);
        } else {
            break;
        }
    }
    if seen {
        Some(num)
    } else {
        None
    }
}

pub fn parse_mark_number(line: &[u8]) -> Option<u32> {
    if !line.starts_with(b"mark :") {
        return None;
    }
    parse_mark_value(line, b"mark :".len())
}

pub fn parse_from_mark(line: &[u8]) -> Option<u32> {
    if !line.starts_with(b"from ") {
        return None;
    }
    if line.get(b"from ".len()).copied() != Some(b':') {
        return None;
    }
    parse_mark_value(line, b"from :".len())
}

fn parse_merge_mark(line: &[u8]) -> Option<u32> {
    if !line.starts_with(b"merge ") {
        return None;
    }
    if line.get(b"merge ".len()).copied() != Some(b':') {
        return None;
    }
    parse_mark_value(line, b"merge :".len())
}

// Build an alias stanza to map an old mark to its first parent mark
pub fn build_alias(old_mark: u32, first_parent_mark: u32) -> Vec<u8> {
    format!("alias\nmark :{}\nto :{}\n\n", old_mark, first_parent_mark).into_bytes()
}

/// Resolve aliases and deduplicate surviving parents in their original order.
/// Preserve raw object IDs; the first surviving merge must become a "from".
fn resolve_parents(
    header: &mut Vec<u8>,
    lines: &[ParentLine],
    emitted: &EmittedMarks,
    aliases: &HashMap<u32, u32>,
    edges: &mut Vec<u32>,
) -> Parents {
    let mut parents = Parents::default();
    if lines.is_empty() {
        return parents;
    }
    // Most commits have a single, already canonical parent. Retain the
    // existing framed bytes and avoid rebuilding the entire file-change list.
    if let [line] = lines {
        if line.kind == ParentKind::From
            && line
                .mark
                .is_none_or(|m| emitted.contains(m) && !aliases.contains_key(&m))
        {
            edges.push(line.mark.unwrap_or(0));
            return Parents {
                first_mark: line.mark,
                count: 1,
            };
        }
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(header.len());
    let mut cursor = 0;
    for line in lines {
        out.extend_from_slice(&header[cursor..line.start]);
        cursor = line.end;
        if let Some(mark) = line.mark {
            let canonical = resolve_canonical_mark(mark, aliases);
            if !emitted.contains(canonical) || !seen.insert(canonical) {
                continue;
            }
            let kind = if parents.count == 0 {
                parents.first_mark = Some(canonical);
                ParentKind::From
            } else {
                line.kind
            };
            edges.push(canonical);
            out.extend_from_slice(&rebuild_parent_line(kind, canonical));
        } else {
            edges.push(0);
            let raw = &header[line.start..line.end];
            if parents.count == 0 && raw.starts_with(b"merge ") {
                out.extend_from_slice(b"from ");
                out.extend_from_slice(&raw[b"merge ".len()..]);
            } else {
                out.extend_from_slice(raw);
            }
        }
        parents.count += 1;
    }
    out.extend_from_slice(&header[cursor..]);
    *header = out;
    parents
}

fn rebuild_parent_line(kind: ParentKind, mark: u32) -> Vec<u8> {
    match kind {
        ParentKind::From => format!("from :{}\n", mark).into_bytes(),
        ParentKind::Merge => format!("merge :{}\n", mark).into_bytes(),
    }
}

fn resolve_canonical_mark(mark: u32, alias_map: &HashMap<u32, u32>) -> u32 {
    let mut current = mark;
    let mut seen = std::collections::HashSet::new();
    while let Some(&next) = alias_map.get(&current) {
        if !seen.insert(current) {
            break;
        }
        if next == current {
            break;
        }
        current = next;
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finalize_promotes_first_remaining_merge_to_from() {
        let mut header = b"from :1\nmerge :2\n".to_vec();
        let split = b"from :1\n".len();
        let lines = [
            ParentLine::new(0, split, Some(1), ParentKind::From),
            ParentLine::new(split, header.len(), Some(2), ParentKind::Merge),
        ];
        let mut edges = Vec::new();
        let mut emitted = EmittedMarks::default();
        emitted.insert(2);
        let parents = resolve_parents(&mut header, &lines, &emitted, &HashMap::new(), &mut edges);
        assert_eq!(edges, [2]);
        assert_eq!(parents.count, 1);
        assert_eq!(header, b"from :2\n");
        assert_eq!(parents.first_mark, Some(2));
    }

    #[test]
    fn finalize_promotes_raw_merge_to_from() {
        let mut header = b"merge deadbeefdeadbeefdeadbeefdeadbeefdeadbeef\n".to_vec();
        let lines = [ParentLine::new(0, header.len(), None, ParentKind::Merge)];
        let mut edges = Vec::new();
        let parents = resolve_parents(
            &mut header,
            &lines,
            &EmittedMarks::default(),
            &HashMap::new(),
            &mut edges,
        );
        assert_eq!(edges, [0]);
        assert_eq!(parents.count, 1);
        assert_eq!(header, b"from deadbeefdeadbeefdeadbeefdeadbeefdeadbeef\n");
        assert_eq!(parents.first_mark, None);
    }

    #[test]
    fn aliases_collapse_a_merge_before_the_pruning_decision() {
        let mut commit = Commit::new(b"commit refs/heads/topic\n".to_vec());
        commit.push_header(b"mark :4\n");
        commit.push_header(b"original-oid abc\n");
        commit.push_header(b"from :3\n");
        commit.push_header(b"merge :1\n");
        let mut links = ImportLinks {
            aliases: HashMap::from([(3, 2), (2, 1)]),
            ..Default::default()
        };
        let mut emitted = EmittedMarks::default();
        emitted.insert(1);
        let mut pairs = CommitRecords::default();
        let kept = commit.clone().finish(
            CommitPolicy {
                preserve_original_empty: true,
                keep_degenerate: true,
                keep_empty: false,
            },
            &emitted,
            &mut links,
            &mut pairs,
            &mut None,
        );
        assert!(kept.ends_with(b"from :1\n\n"));
        assert_eq!(pairs.get(0), Some((b"abc".as_slice(), Some(4))));
        let alias = commit.finish(
            CommitPolicy {
                preserve_original_empty: true,
                keep_degenerate: false,
                keep_empty: true,
            },
            &emitted,
            &mut links,
            &mut pairs,
            &mut None,
        );
        assert_eq!(
            alias,
            b"alias\nmark :4\nto :1\n\nreset refs/heads/topic\nfrom :1\n\n"
        );
        assert_eq!(links.aliases.get(&4), Some(&1));
        assert_eq!(pairs.get(1), Some((b"abc".as_slice(), None)));
    }
}
