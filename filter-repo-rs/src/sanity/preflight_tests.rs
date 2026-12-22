//! Exercise the actual check sequence without opening a repository.
use std::cell::{Cell, RefCell};
use std::io;

use super::checks::{self, RepositorySnapshot, Worktree};
use super::preflight::{self, Check, Event, Mode, PreflightPlan, Repository};
use super::SanityCheckError;
use crate::Options;
use std::path::Path;

#[derive(Default)]
struct Fake {
    calls: RefCell<Vec<&'static str>>,
    dirty_on: Option<usize>,
    reads: Cell<usize>,
    bare: bool,
    bare_error: bool,
    packing_error: bool,
}

impl Fake {
    fn record(&self, name: &'static str) {
        self.calls.borrow_mut().push(name);
    }
}

impl Repository for Fake {
    fn check_marker(&self, preview: bool) -> Result<(), SanityCheckError> {
        self.record(if preview { "preview_marker" } else { "marker" });
        Ok(())
    }

    fn verify_repository(&self) -> io::Result<()> {
        self.record("repository");
        Ok(())
    }

    fn is_bare(&self) -> io::Result<bool> {
        self.record("bare");
        if self.bare_error {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(self.bare)
    }

    fn worktree(&self) -> io::Result<Worktree> {
        self.record("tracked");
        self.reads.set(self.reads.get() + 1);
        Ok(Worktree {
            staged: false,
            unstaged: self.dirty_on == Some(self.reads.get()),
        })
    }

    fn untracked(&self) -> io::Result<Vec<String>> {
        self.record("untracked");
        Ok(Vec::new())
    }

    fn snapshot(&self) -> io::Result<RepositorySnapshot> {
        self.record("snapshot");
        Ok(RepositorySnapshot {
            is_bare: self.bare,
            ..Default::default()
        })
    }

    fn layout_mismatch(&self, bare: bool) -> io::Result<Option<String>> {
        self.record("layout");
        assert_eq!(bare, self.bare);
        Ok(None)
    }

    fn reflogs(&self) -> io::Result<Vec<(String, usize)>> {
        self.record("reflogs");
        Ok(Vec::new())
    }

    fn packing(&self) -> io::Result<(usize, usize)> {
        self.record("packing");
        if self.packing_error {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok((1, 0))
    }

    fn remotes(&self) -> io::Result<Vec<String>> {
        self.record("remotes");
        Ok(vec!["origin".into()])
    }

    fn has_stash(&self) -> io::Result<bool> {
        self.record("stash");
        Ok(false)
    }

    fn worktree_count(&self) -> io::Result<usize> {
        self.record("worktrees");
        Ok(1)
    }
}

fn rewrite() -> PreflightPlan {
    PreflightPlan {
        mode: Mode::Rewrite,
        sensitive: Default::default(),
    }
}

#[test]
fn bypass_has_no_observations_or_events() {
    let repo = Fake::default();
    for (force, enforce_sanity) in [(true, true), (false, false)] {
        let mut safety = Options::default().safety_policy();
        safety.force = force;
        safety.enforce_sanity = enforce_sanity;
        let plan = PreflightPlan::new(&safety, true, Path::new("src"), Path::new("dst"), true);
        let count = preflight::run(&plan, &repo, |_| panic!("unexpected event")).unwrap();
        assert_eq!(count, 0);
    }
    assert!(repo.calls.borrow().is_empty());
}

#[test]
fn preview_checks_marker_and_sensitive_flags_without_a_full_scan() {
    let repo = Fake::default();
    let mut safety = Options::default().safety_policy();
    safety.dry_run = true;
    let plan = |sensitive| {
        PreflightPlan::new(
            &safety,
            sensitive,
            Path::new("source"),
            Path::new("target"),
            false,
        )
    };
    assert_eq!(preflight::run(&plan(false), &repo, |_| {}).unwrap(), 3);
    assert_eq!(repo.calls.take(), ["preview_marker", "repository"]);
    let result = preflight::run(&plan(true), &repo, |_| {});
    assert!(
        matches!(result, Err(SanityCheckError::SensitiveDataIncompatible {option, ..}) if option == "--source source")
    );
    assert_eq!(repo.calls.take(), ["preview_marker"]);
}

#[test]
fn dirty_worktree_stops_before_heavy_reads_or_after_a_concurrent_change() {
    for (read, expected) in [(1, Check::Worktree), (2, Check::Tracked)] {
        let repo = Fake {
            dirty_on: Some(read),
            ..Default::default()
        };
        let failed = Cell::new(None);
        let result = preflight::run(&rewrite(), &repo, |event| {
            if let Event::Checked(stage, Err(_)) = event {
                failed.set(Some(stage));
            }
        });
        assert!(matches!(
            result,
            Err(SanityCheckError::WorkingTreeNotClean {
                staged_dirty: false,
                unstaged_dirty: true
            })
        ));
        assert_eq!(failed.get(), Some(expected));
        let calls = repo.calls.take();
        assert_eq!(calls.last(), Some(&"tracked"));
        assert_eq!(calls.contains(&"snapshot"), read == 2);
        assert_eq!(calls.contains(&"reflogs"), read == 2);
    }
}

#[test]
fn rewrite_reads_refs_once_and_skips_worktree_checks_in_bare_repositories() {
    for bare in [false, true] {
        let repo = Fake {
            bare,
            ..Default::default()
        };
        assert_eq!(preflight::run(&rewrite(), &repo, |_| {}).unwrap(), 14);
        let calls = repo.calls.take();
        let count = |name| calls.iter().filter(|&&call| call == name).count();
        assert_eq!(count("snapshot"), 1);
        assert_eq!(count("untracked"), if bare { 0 } else { 2 });
        assert_eq!(count("tracked"), if bare { 0 } else { 2 });
        assert_eq!(calls.last(), Some(&"worktrees"));
    }
}

#[test]
fn read_failure_preserves_io_kind_and_stops_the_sequence() {
    let repo = Fake {
        packing_error: true,
        ..Default::default()
    };
    let result = preflight::run(&rewrite(), &repo, |_| {});
    assert!(
        matches!(result, Err(SanityCheckError::IoError(e)) if e.kind() == io::ErrorKind::PermissionDenied)
    );
    assert_eq!(repo.calls.take().last(), Some(&"packing"));
}

#[test]
fn freshness_counts_only_non_replacement_objects_but_reports_raw_counts() {
    for n in 0..=2 {
        assert!(checks::freshly_packed(n, 0, n + 99).is_ok());
        assert!(matches!(checks::freshly_packed(n, 0, n + 100),
            Err(SanityCheckError::NotFreshlyPacked {packs:0, loose_count, replace_refs_count})
                if loose_count == n + 100 && replace_refs_count == n));
        assert!(checks::freshly_packed(n, 1, n).is_ok());
        assert!(checks::freshly_packed(n, 1, n + 1).is_err());
        assert!(checks::freshly_packed(n, 2, 0).is_err());
    }
}

#[test]
fn a_failed_initial_bare_probe_stops_before_worktree_queries() {
    let repo = Fake {
        bare_error: true,
        ..Default::default()
    };
    let result = preflight::run(&rewrite(), &repo, |_| {});
    assert!(
        matches!(result, Err(SanityCheckError::IoError(e)) if e.kind() == io::ErrorKind::PermissionDenied)
    );
    assert_eq!(repo.calls.take(), ["marker", "repository", "bare"]);
}
