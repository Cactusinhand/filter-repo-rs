//! Original commit ancestry for merges that changed shape during filtering.
//! Marks can be sparse (blob and tag records also consume marks).
use std::collections::{HashMap, HashSet};

use super::Commit;

#[derive(Default)]
pub(crate) struct Ancestry {
    marks: Vec<u32>,
    runs: Vec<Run>,
    edges: Vec<u32>,
}

/// Every subsequent commit in the run has just the preceding commit as
/// parent. Only the start of a run needs explicit edges.
struct Run {
    start: u32,
    generation: u32,
    edge_end: u32,
}

impl Ancestry {
    fn index(&self, mark: u32) -> Option<u32> {
        let index = if self.marks.last()? == &mark {
            self.marks.len() - 1
        } else {
            self.marks.binary_search(&mark).ok()?
        };
        u32::try_from(index).ok()
    }

    fn run(&self, index: u32) -> usize {
        self.runs.partition_point(|r| r.start <= index) - 1
    }

    fn generation(&self, index: u32) -> u32 {
        let run = &self.runs[self.run(index)];
        run.generation + (index - run.start)
    }

    /// Only reason about a closed, topologically ordered history. External
    /// parents and nonstandard debug streams retain the ordinary alias rules.
    pub(super) fn record(&mut self, commit: &Commit) -> Option<()> {
        let mark = commit.mark?;
        if self.marks.last().is_some_and(|&last| mark <= last) {
            return None;
        }
        let start = u32::try_from(self.marks.len()).ok()?;
        if let [parent] = commit.parents.as_slice() {
            if Some(parent.mark?) == self.marks.last().copied() {
                self.marks.push(mark);
                return Some(());
            }
        }
        let mut generation = 0;
        for parent in &commit.parents {
            let index = self.index(parent.mark?)?;
            generation = generation.max(self.generation(index).checked_add(1)?);
            self.edges.push(index);
        }
        self.marks.push(mark);
        self.runs.push(Run {
            start,
            generation,
            edge_end: u32::try_from(self.edges.len()).ok()?,
        });
        Some(())
    }

    fn is_ancestor(&self, ancestor: u32, tip: u32) -> Option<bool> {
        let target = self.index(ancestor)?;
        let depth = self.generation(target);
        let mut pending = vec![self.index(tip)?];
        let mut seen = HashSet::new();
        while let Some(index) = pending.pop() {
            if index < target {
                continue;
            }
            let run = self.run(index);
            let node = &self.runs[run];
            if node.start <= target {
                return Some(true);
            }
            if node.generation <= depth || !seen.insert(run) {
                continue;
            }
            // A run starting after the target cannot be the first run.
            let start = self.runs[run - 1].edge_end;
            pending.extend_from_slice(&self.edges[start as usize..node.edge_end as usize]);
        }
        Some(false)
    }

    /// An alias can make a formerly independent side redundant. A merge
    /// that already had an ancestor as a parent may be an intentional
    /// no-ff merge. Do not change it. Every prior collapse preserves the
    /// reachability of surviving commits, so one original graph suffices.
    pub(super) fn redundant_sides(
        &self,
        commit: &Commit,
        aliases: &HashMap<u32, u32>,
    ) -> Option<bool> {
        let original = commit.parents.first()?.mark?;
        let first = *aliases.get(&original).unwrap_or(&original);
        for side in &commit.parents[1..] {
            let old = side.mark?;
            let new = *aliases.get(&old).unwrap_or(&old);
            if new == first {
                continue;
            }
            if new == old || !self.is_ancestor(new, first)? || self.is_ancestor(old, original)? {
                return Some(false);
            }
        }
        Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(mark: u32, parents: &[u32]) -> Commit {
        let mut c = Commit::new(b"commit refs/heads/main\n".to_vec());
        c.push_header(format!("mark :{mark}\n").as_bytes());
        for (i, parent) in parents.iter().enumerate() {
            let prefix = if i == 0 { "from" } else { "merge" };
            c.push_header(format!("{prefix} :{parent}\n").as_bytes());
        }
        c
    }

    #[test]
    fn sparse_merge_history_matches_an_independent_transitive_closure() {
        let mut graph = Ancestry::default();
        let mut reachable = Vec::<u128>::new();
        let mark = |i: usize| 1 + (i as u32) * 1_000_000;
        for i in 0..128 {
            let mut closure = 1_u128 << i;
            let mut parents = Vec::new();
            if i > 0 && i % 17 != 0 {
                parents.push(i - 1);
                if i % 5 == 0 {
                    parents.push(i / 3);
                }
                if i % 13 == 0 {
                    parents.push(i / 4);
                }
            }
            for &p in &parents {
                closure |= reachable[p];
            }
            reachable.push(closure);
            graph
                .record(&commit(
                    mark(i),
                    &parents.into_iter().map(mark).collect::<Vec<_>>(),
                ))
                .unwrap();
        }
        for (tip, closure) in reachable.iter().enumerate() {
            for ancestor in 0..128 {
                assert_eq!(
                    graph.is_ancestor(mark(ancestor), mark(tip)),
                    Some(closure & (1_u128 << ancestor) != 0),
                    "{ancestor} -> {tip}"
                );
            }
        }
        assert_eq!(graph.is_ancestor(7, mark(127)), None);
    }

    #[test]
    fn long_linear_runs_do_not_require_a_walk_or_edge_per_commit() {
        let mut graph = Ancestry::default();
        graph.record(&commit(1, &[])).unwrap();
        for mark in 2..=10_000 {
            graph.record(&commit(mark, &[mark - 1])).unwrap();
        }
        assert_eq!(graph.is_ancestor(5_000, 10_000), Some(true));
        assert!(graph.edges.is_empty());
    }

    #[test]
    fn an_originally_redundant_parent_is_intentional_even_after_aliasing() {
        let mut graph = Ancestry::default();
        graph.record(&commit(1, &[])).unwrap();
        graph.record(&commit(3, &[1])).unwrap();
        graph.record(&commit(7, &[3])).unwrap();
        assert_eq!(
            graph.redundant_sides(&commit(9, &[7, 3]), &HashMap::from([(3, 1)])),
            Some(false)
        );
    }
}
