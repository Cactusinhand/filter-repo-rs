//! Run the production application and engine entirely in memory.
use std::cell::RefCell;
use std::io::{self, Write};
use std::rc::Rc;

use crate::application::execute;
use crate::plan::{
    CleanupPolicy, CommitMap, OutputPolicy, RefMap, RefSnapshot, RefUpdates, RewritePlan,
    RewriteResult, RewriteWarning, TargetMarks,
};
use crate::ports::*;
use crate::refs::DomainError;
use crate::rewrite_error::{ApplicationError, Stage};

// The reset also ends the preceding commit: replay it without duplicating
// bytes in the original dump. Payloads can contain arbitrary bytes.
const HISTORY: &[u8] = b"blob\nmark :1\ndata 3\na\0b\n\
commit refs/heads/main\nmark :2\noriginal-oid aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n\
committer Tester <tester@example.org> 1600000000 +0000\ndata 4\nmsg\n\
M 100644 :1 src/a\nM 100644 :1 private\nreset refs/tags/v1\nfrom :2\ndone\n";

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Fault {
    #[default]
    None,
    BrokenPipe,
    Finish,
    Publication(&'static str),
    ChangedAfter(&'static str),
    MissingMark,
    FailedSizeBatch,
    MissingLiveMark,
    RejectMetadata,
}

#[derive(Default, Clone)]
struct Buffer(Rc<RefCell<Vec<u8>>>);

impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct Memory {
    input: &'static [u8],
    fault: Fault,
    missing_origin: bool,
    defer_tips: bool,
    original: Buffer,
    filtered: Buffer,
    imported: Buffer,
    live_queries: Rc<RefCell<Vec<u32>>>,
    stages: Rc<RefCell<Vec<&'static str>>>,
    maps: RefCell<Option<(CommitMap, RefMap)>>,
    reported_warnings: RefCell<Vec<RewriteWarning>>,
    updates: RefCell<Option<RefUpdates>>,
    head: RefCell<Option<String>>,
}

impl Memory {
    fn record(&self, stage: &'static str) -> io::Result<()> {
        self.stages.borrow_mut().push(stage);
        if self.fault == Fault::Publication(stage) {
            return Err(io::Error::other(format!("injected {stage} failure")));
        }
        Ok(())
    }

    fn ports(&self) -> RewritePorts<'_> {
        RewritePorts {
            events: &|_| {},
            history: self,
            artifacts: self,
            refs: self,
            reports: self,
            cleanup: self,
            strip_ids: self,
        }
    }
}

struct Session {
    input: &'static [u8],
    import: Option<Importer>,
    fault: Fault,
    stages: Rc<RefCell<Vec<&'static str>>>,
    finished: bool,
}

struct Importer {
    buffer: Buffer,
    broken: bool,
    live_queries: Rc<RefCell<Vec<u32>>>,
    missing_live_mark: bool,
}

impl Write for Importer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.broken {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.buffer.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ImportChannel for Importer {
    fn resolve_mark(&mut self, mark: u32) -> io::Result<Option<Vec<u8>>> {
        self.live_queries.borrow_mut().push(mark);
        assert!(
            self.buffer.0.borrow().ends_with(b"\n\n"),
            "a mark query cannot interrupt an incomplete commit or tag command"
        );
        Ok((!self.missing_live_mark).then(|| vec![b'f'; 40]))
    }
}

impl RewriteSession for Session {
    fn split(&mut self) -> RewriteStreams<'_> {
        RewriteStreams {
            export: &mut self.input,
            import: self.import.as_mut().map(|i| i as &mut dyn ImportChannel),
        }
    }

    fn finish(mut self: Box<Self>, broken: bool) -> io::Result<()> {
        self.finished = true;
        self.stages.borrow_mut().push("finish");
        if broken {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if self.fault == Fault::Finish {
            return Err(io::Error::other("import rejected"));
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.finished {
            self.stages.borrow_mut().push("abort");
        }
    }
}

impl RewriteRepository for Memory {
    fn validate_refs(&self, refs: &[String]) -> io::Result<()> {
        assert_eq!(refs, ["refs/heads/main"]);
        self.record("validate")
    }

    fn backup(&self, refs: &[String]) -> io::Result<String> {
        assert_eq!(refs, ["refs/heads/main"]);
        self.record("backup")?;
        Ok("before.bundle".into())
    }

    fn has_origin(&self) -> io::Result<bool> {
        self.record("has_origin")?;
        Ok(!self.missing_origin)
    }

    fn fetch_origin(&self) -> io::Result<()> {
        self.record("fetch")
    }

    fn migrate_origin(&self) -> io::Result<()> {
        self.record("migrate")
    }

    fn mark_success(&self) -> io::Result<()> {
        self.record("marker")
    }
}

impl HistorySource for Memory {
    fn validate_commits(
        &self,
        originals: &[(Vec<u8>, Option<u32>)],
        links: &crate::plan::ImportLinks,
        expected: usize,
        dry_run: bool,
    ) -> io::Result<()> {
        if self.fault == Fault::RejectMetadata {
            assert_eq!(expected, 2);
            assert!(!dry_run);
            assert_eq!(
                originals,
                [(vec![b'a'; 40], Some(1)), (vec![b'b'; 64], None)]
            );
            assert_eq!(links.parents_of(1), Some([1].as_slice()));
            return Err(io::Error::other("metadata rejected"));
        }
        Ok(())
    }

    fn defer_tips(&self) -> bool {
        self.defer_tips
    }
    fn open(&self, dry_run: bool) -> io::Result<Box<dyn RewriteSession>> {
        self.stages.borrow_mut().push("open");
        Ok(Box::new(Session {
            input: self.input,
            import: (!dry_run).then(|| Importer {
                buffer: self.imported.clone(),
                broken: self.fault == Fault::BrokenPipe,
                live_queries: self.live_queries.clone(),
                missing_live_mark: self.fault == Fault::MissingLiveMark,
            }),
            stages: self.stages.clone(),
            fault: self.fault,
            finished: false,
        }))
    }

    fn blob_sizes<'a>(&self, _: Option<usize>, _: EventSink<'a>) -> Box<dyn BlobSizes + 'a> {
        Box::new(Sizes {
            fail_on_finish: self.fault == Fault::FailedSizeBatch,
        })
    }
}

struct Sizes {
    fail_on_finish: bool,
}
impl BlobSizes for Sizes {
    fn is_oversize(&mut self, sha: &[u8]) -> io::Result<bool> {
        Ok(sha == [b'b'; 40])
    }

    fn finish(&mut self) -> io::Result<()> {
        if self.fail_on_finish {
            Err(io::Error::other("size batch failed"))
        } else {
            Ok(())
        }
    }
}

impl StripIds for Memory {
    fn contains_hex(&self, sha: &[u8]) -> io::Result<bool> {
        Ok(sha == [b'c'; 40])
    }
}

impl ArtifactStore for Memory {
    fn open_dumps(&self, _: EventSink<'_>) -> io::Result<StreamDumps> {
        self.stages.borrow_mut().push("dumps");
        Ok(StreamDumps {
            original: Box::new(self.original.clone()),
            filtered: Box::new(self.filtered.clone()),
        })
    }

    fn read_marks(&self) -> io::Result<TargetMarks> {
        self.record("marks")?;
        if self.fault == Fault::MissingMark {
            return Ok(TargetMarks::default());
        }
        Ok(TargetMarks::sha1(vec![(2, [b'f'; 40]), (3, [b'f'; 40])]).unwrap())
    }

    fn prepare_publication(&self, _: &RewritePlan, _: &RewriteResult) -> io::Result<()> {
        self.record("stage_maps")
    }

    fn publish_marks(&self) -> io::Result<()> {
        self.record("publish_marks")
    }

    fn write_maps(&self, commits: &CommitMap, refs: &RefMap) -> io::Result<()> {
        self.record("maps")?;
        self.maps.replace(Some((commits.clone(), refs.clone())));
        Ok(())
    }
}

impl RefStore for Memory {
    fn resolve_revision(&self, name: &[u8]) -> io::Result<Vec<u8>> {
        self.record("resolve")?;
        assert_eq!(name, b"HEAD");
        Ok(vec![b'e'; 40])
    }
    fn snapshot(&self) -> io::Result<RefSnapshot> {
        self.record("snapshot")?;
        Ok([("refs/heads/main".to_string(), "a".repeat(40))].into())
    }
    fn apply(&self, updates: &RefUpdates) -> io::Result<()> {
        self.record("refs")?;
        self.updates.replace(Some(RefUpdates {
            set: updates.set.clone(),
            delete: updates.delete.clone(),
        }));
        Ok(())
    }
    fn symbolic_head(&self) -> io::Result<Option<String>> {
        self.record("head")?;
        Ok(Some("refs/heads/main".to_owned()))
    }
    fn set_head(&self, name: &str) -> io::Result<()> {
        self.record("set_head")?;
        self.head.replace(Some(name.into()));
        Ok(())
    }
    fn publish(
        &self,
        _: &RefSnapshot,
        _: &std::collections::HashSet<Vec<u8>>,
        _: &dyn StripIds,
        _: &std::collections::HashSet<Vec<u8>>,
    ) -> io::Result<()> {
        self.record("publish_refs")
    }
    fn verify_published(&self, _: &RefSnapshot) -> io::Result<()> {
        if let Fault::ChangedAfter(stage) = self.fault {
            if self.stages.borrow().last() == Some(&stage) {
                return Err(io::Error::other("concurrent ref update"));
            }
        }
        Ok(())
    }
}

impl ReportSink for Memory {
    fn stage_reports(&self, _: &OutputPolicy, result: &RewriteResult) -> io::Result<()> {
        self.reported_warnings.replace(result.warnings.clone());
        self.record("stage_reports")
    }

    fn write_reports(
        &self,
        _: &OutputPolicy,
        dry_run: bool,
        result: &RewriteResult,
        _: EventSink<'_>,
    ) -> io::Result<()> {
        if dry_run {
            self.reported_warnings.replace(result.warnings.clone());
            assert_eq!(result.statistics.refs_rewritten, 0);
            assert!(result.commit_map.is_empty() && result.ref_map.is_empty());
            self.record("preview")
        } else {
            assert_eq!(*self.reported_warnings.borrow(), result.warnings);
            assert_eq!(result.statistics.refs_rewritten, result.ref_map.len());
            self.record("report")
        }
    }
}

impl Cleanup for Memory {
    fn check_locks(&self, _: bool, _: bool) -> io::Result<()> {
        self.record("check_locks")
    }

    fn reset_worktree(&self, _: bool) -> io::Result<()> {
        self.record("reset")
    }
    fn remove_origin(&self, events: EventSink<'_>) -> io::Result<()> {
        events(RewriteEvent::RemovingOrigin);
        self.record("origin")
    }
    fn cleanup(&self, aggressive: bool) -> io::Result<()> {
        self.record(if aggressive { "aggressive" } else { "gc" })
    }
}

fn plan() -> RewritePlan {
    let mut plan = RewritePlan::for_test();
    plan.path_policy.paths.push(b"src/".to_vec());
    plan.path_policy
        .path_renames
        .push((b"src/".to_vec(), b"app/".to_vec()));
    plan
}

#[test]
fn a_counter_only_history_never_materializes_the_previous_map() {
    let memory = Memory {
        input: b"commit refs/heads/main\nmark :2\noriginal-oid aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\ndata 15\nchore 00001234\n\n\ndone\n",
        ..Default::default()
    };
    let previous = crate::ports::PreviousMap::Deferred(Box::new(io::BufReader::new(FailingMap)));
    execute(&plan(), memory.ports(), previous).unwrap();
    assert!(memory.live_queries.borrow().is_empty());
}

struct FailingMap;
impl std::io::Read for FailingMap {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("previous map read failed"))
    }
}

#[test]
fn previous_map_failure_at_first_reference_aborts_the_import() {
    let memory = Memory {
        input: LIVE_HISTORY,
        ..Default::default()
    };
    let previous = crate::ports::PreviousMap::Deferred(Box::new(io::BufReader::new(FailingMap)));
    let error = execute(&plan(), memory.ports(), previous).unwrap_err();
    assert!(error.to_string().contains("previous map read failed"));
    assert_eq!(*memory.stages.borrow(), ["open", "abort"]);
}

#[test]
fn unreferenced_commits_do_not_query_the_live_importer() {
    let memory = Memory {
        input: HISTORY,
        ..Default::default()
    };
    let previous = crate::message::ShortHashMapper::from_reader(
        &b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n"[..],
    )
    .unwrap();
    execute(&plan(), memory.ports(), previous).unwrap();
    assert!(memory.live_queries.borrow().is_empty());
}

const LIVE_HISTORY: &[u8] = b"commit refs/heads/main\nmark :2\noriginal-oid aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\ndata 0\n\n\
commit refs/heads/main\nmark :3\noriginal-oid bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\ndata 6\nissue\nfrom :2\nM 100644 :1 src/a\n\n\
tag v1\nfrom :3\ndata 24\naaaaaaa bbbbbbb BBBBBBB\ndone\n";

#[test]
fn live_hashes_are_queried_once_on_use_after_message_replacement() {
    let memory = Memory {
        input: LIVE_HISTORY,
        ..Default::default()
    };
    let mut plan = plan();
    plan.message_policy = crate::message::MessagePolicy::from_bytes(b"issue==>AAAAAAA\n").unwrap();
    let previous = crate::message::ShortHashMapper::from_reader(
        &b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa cccccccccccccccccccccccccccccccccccccccc\n"[..],
    )
    .unwrap();
    execute(&plan, memory.ports(), previous).unwrap();
    assert_eq!(memory.live_queries.borrow().as_slice(), &[2, 3]);
    let stream = memory.imported.0.borrow();
    let text = std::str::from_utf8(&stream).unwrap();
    assert!(text.contains("data 8\nfffffff\nfrom :2"), "{text}");
    assert!(
        text.ends_with("data 24\nfffffff fffffff fffffff\ndone\n"),
        "{text}"
    );
}

#[test]
fn missing_live_hash_cannot_reuse_a_stale_prior_mapping() {
    let memory = Memory {
        input: LIVE_HISTORY,
        fault: Fault::MissingLiveMark,
        ..Default::default()
    };
    let previous = crate::message::ShortHashMapper::from_reader(
        &b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa cccccccccccccccccccccccccccccccccccccccc\n"[..],
    )
    .unwrap();
    let err = execute(&plan(), memory.ports(), previous).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    assert_eq!(memory.live_queries.borrow().as_slice(), &[2]);
    assert_eq!(*memory.stages.borrow(), ["open", "abort"]);
}

#[test]
fn rewrites_binary_history_and_flushes_tags_before_done() {
    let memory = Memory {
        input: HISTORY,
        ..Default::default()
    };
    let mut plan = plan();
    plan.output_policy.dump_streams = true;
    let result = execute(&plan, memory.ports(), None).unwrap();
    assert!(memory.live_queries.borrow().is_empty());
    assert_eq!(result.statistics.commits_processed, 1);
    assert_eq!(result.statistics.blobs_processed, 1);
    assert_eq!(memory.original.0.borrow().as_slice(), HISTORY);
    let expected = b"blob\nmark :1\ndata 3\na\0bcommit refs/heads/main\nmark :2\noriginal-oid aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n\
committer Tester <tester@example.org> 1600000000 +0000\ndata 4\nmsg\n\
M 100644 :1 app/a\n\nreset refs/tags/v1\nfrom :2\ndone\n";
    assert_eq!(memory.imported.0.borrow().as_slice(), expected);
    assert_eq!(memory.filtered.0.borrow().as_slice(), expected);
    assert_eq!(
        result.commit_map.iter().collect::<Vec<_>>(),
        [([b'a'; 40].as_slice(), Some([b'f'; 40].as_slice()))]
    );
    assert_eq!(
        *memory.stages.borrow(),
        [
            "dumps",
            "open",
            "finish",
            "marks",
            "snapshot",
            "head",
            "check_locks",
            "stage_maps",
            "stage_reports",
            "publish_refs",
            "reset",
            "publish_marks",
            "maps",
            "report",
            "origin"
        ]
    );
}

#[test]
fn preview_counts_original_changes_once_even_for_two_matching_paths() {
    let memory = Memory {
        input: b"blob\nmark :1\ndata 1\nx\n\
commit refs/heads/main\nmark :2\ndata 0\n\
M 100644 :1 src/plain\nC src/plain \"src/with spaces\"\n\
R \"src/with spaces\" src/new\nD src/new\nM 100644 :1 docs/drop\n\
deleteall\nM 100644 :1 src/restored\n\ndone\n",
        ..Default::default()
    };
    let mut plan = plan();
    plan.safety_policy.dry_run = true;
    plan.output_policy.preview_json = true;
    plan.output_policy.dump_streams = true;
    let preview = execute(&plan, memory.ports(), None)
        .unwrap()
        .preview
        .unwrap();
    assert_eq!(
        (preview.total, preview.matched, preview.selected),
        (6, 5, 5)
    );
    let filtered = memory.filtered.0.borrow();
    let text = std::str::from_utf8(&filtered).unwrap();
    assert!(text.contains("C app/plain \"app/with spaces\"\nR \"app/with spaces\" app/new\n"));
    assert!(!text.contains("docs/drop"));
    assert!(text.contains("deleteall\nM 100644 :1 app/restored\n"));
}

#[test]
fn preview_counts_before_rename_without_import_or_dumps() {
    let memory = Memory {
        input: HISTORY,
        ..Default::default()
    };
    let mut plan = plan();
    plan.safety_policy.dry_run = true;
    plan.output_policy.preview_json = true;
    let preview = execute(&plan, memory.ports(), None)
        .unwrap()
        .preview
        .unwrap();
    assert_eq!((preview.total, preview.selected), (2, 1));
    assert!(preview.refs.contains("refs/tags/v1"));
    assert!(memory.imported.0.borrow().is_empty());
    assert_eq!(*memory.stages.borrow(), ["open", "finish", "preview"]);
}

#[test]
fn raw_object_ids_use_injected_size_and_exclusion_lookups() {
    let memory = Memory {
        input: b"commit refs/heads/main\nmark :1\ndata 0\n\
M 100644 bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb big\n\
M 100644 cccccccccccccccccccccccccccccccccccccccc private\n\ndone\n",
        ..Default::default()
    };
    let mut plan = plan();
    plan.blob_policy.max_size = Some(100);
    plan.path_policy.paths.clear();
    let summary = execute(&plan, memory.ports(), None).unwrap().summary;
    assert_eq!((summary.stripped_by_size, summary.stripped_by_sha), (1, 1));
    assert!(memory
        .imported
        .0
        .borrow()
        .ends_with(b"D big\nD private\n\ndone\n"));
}

#[test]
fn gitlinks_never_use_the_blob_size_or_exclusion_lookup() {
    let memory = Memory {
        input: b"commit refs/heads/main\nmark :1\ndata 0\n\
M 160000 bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb external\n\
M 160000 cccccccccccccccccccccccccccccccccccccccc other\n\ndone\n",
        ..Default::default()
    };
    let mut plan = plan();
    plan.path_policy.paths.clear();
    plan.blob_policy.max_size = Some(100);
    let summary = execute(&plan, memory.ports(), None).unwrap().summary;
    assert_eq!((summary.stripped_by_size, summary.stripped_by_sha), (0, 0));
    assert_eq!(memory.imported.0.borrow().as_slice(), memory.input);
}

#[test]
fn batch_failure_never_sends_the_importers_done_command() {
    let memory = Memory {
        input: HISTORY,
        fault: Fault::FailedSizeBatch,
        ..Default::default()
    };
    let mut plan = plan();
    plan.blob_policy.max_size = Some(100);
    plan.output_policy.dump_streams = true;
    let error = execute(&plan, memory.ports(), None).unwrap_err();
    assert_eq!(error.to_string(), "size batch failed");
    assert_eq!(memory.stages.take(), ["dumps", "open", "abort"]);
    assert!(!memory.imported.0.borrow().ends_with(b"done\n"));
    assert!(!memory.filtered.0.borrow().ends_with(b"done\n"));
}

#[test]
fn a_malformed_raw_id_cannot_bypass_the_size_policy() {
    let memory = Memory {
        input: b"commit refs/heads/main\nmark :2\ndata 0\nM 100644 abcdef1234 src/large\n\ndone\n",
        ..Default::default()
    };
    let mut plan = plan();
    plan.blob_policy.max_size = Some(100);
    let error = execute(&plan, memory.ports(), None).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(memory.stages.take(), ["open", "abort"]);
}

#[test]
fn truncated_export_aborts_without_finishing_or_publishing() {
    let memory = Memory {
        input: b"blob\nmark :1\ndata 10\nshort",
        ..Default::default()
    };
    let err = execute(&plan(), memory.ports(), None).unwrap_err();
    assert!(matches!(err, ApplicationError::Stream(_)));
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    assert_eq!(*memory.stages.borrow(), ["open", "abort"]);
}

#[test]
fn broken_tag_write_or_failed_finish_prevents_publication() {
    for fault in [Fault::BrokenPipe, Fault::Finish] {
        let memory = Memory {
            fault,
            input: b"reset refs/tags/v1\nfrom :1\n",
            ..Default::default()
        };
        let err = execute(&plan(), memory.ports(), None).unwrap_err();
        if fault == Fault::BrokenPipe {
            assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        } else {
            assert_eq!(err.to_string(), "import rejected");
        }
        assert_eq!(*memory.stages.borrow(), ["open", "finish"]);
        assert!(memory.maps.borrow().is_none());
    }
}

const RENAMED_HISTORY: &[u8] = b"commit refs/heads/main\nmark :2\noriginal-oid aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\ndata 0\n\n\
reset refs/heads/main\nfrom :2\ndone\n";

fn rename_plan() -> RewritePlan {
    let mut plan = plan();
    plan.ref_policy.branch_rename = Some((b"main".to_vec(), b"next".to_vec()));
    plan.safety_policy.cleanup = CleanupPolicy::Standard;
    plan.output_policy.write_report = true;
    plan
}

#[test]
fn publication_stops_at_the_first_failed_stage() {
    let sequence = [
        "open",
        "finish",
        "marks",
        "snapshot",
        "refs",
        "head",
        "set_head",
        "check_locks",
        "stage_maps",
        "stage_reports",
        "publish_refs",
        "reset",
        "publish_marks",
        "maps",
        "report",
        "origin",
        "gc",
    ];
    for (idx, stage) in sequence.iter().enumerate().skip(2) {
        let memory = Memory {
            input: RENAMED_HISTORY,
            fault: Fault::Publication(stage),
            ..Default::default()
        };
        let err = execute(&rename_plan(), memory.ports(), None).unwrap_err();
        let expected = match *stage {
            "marks" => Stage::ReadMarks,
            "check_locks" | "stage_maps" | "stage_reports" => Stage::PreparePublication,
            "publish_refs" => Stage::UpdateRefs,
            "publish_marks" => Stage::PublishMarks,
            "snapshot" | "refs" => Stage::UpdateRefs,
            "head" | "set_head" => Stage::UpdateHead,
            "maps" => Stage::WriteMaps,
            "reset" => Stage::Reset,
            "report" => Stage::Report,
            "origin" => Stage::RemoveOrigin,
            "gc" => Stage::Cleanup,
            _ => unreachable!(),
        };
        assert!(matches!(&err, ApplicationError::Adapter(adapter) if adapter.stage == expected));
        assert!(
            err.to_string()
                .contains(&format!("injected {stage} failure")),
            "{err}"
        );
        assert_eq!(
            *memory.stages.borrow(),
            &sequence[..=idx],
            "failed at {stage}"
        );
    }
}

#[test]
fn missing_mark_fails_before_touching_refs_but_preview_never_reads_marks() {
    let memory = Memory {
        input: RENAMED_HISTORY,
        fault: Fault::MissingMark,
        ..Default::default()
    };
    let mut plan = rename_plan();
    let err = execute(&plan, memory.ports(), None).unwrap_err();
    assert!(matches!(
        err,
        ApplicationError::Domain(DomainError::MissingCommitMark)
    ));
    assert_eq!(
        err.to_string(),
        "target-marks validation failed: missing commit mark"
    );
    assert_eq!(memory.stages.take(), ["open", "finish", "marks"]);
    plan.safety_policy.dry_run = true;
    let result = execute(&plan, memory.ports(), None).unwrap();
    assert_eq!(memory.stages.take(), ["open", "finish", "preview"]);
    assert!(result.commit_map.is_empty() && result.ref_map.is_empty());
    assert_eq!(result.statistics.refs_rewritten, 0);
}

#[test]
fn partial_and_sensitive_preserve_origin_even_with_explicit_cleanup() {
    for sensitive in [false, true] {
        let memory = Memory {
            input: HISTORY,
            ..Default::default()
        };
        let mut plan = plan();
        plan.scope.sensitive = sensitive;
        plan.scope.partial = !sensitive;
        plan.safety_policy.reset = false;
        plan.safety_policy.cleanup = CleanupPolicy::Aggressive;
        execute(&plan, memory.ports(), None).unwrap();
        assert_eq!(
            *memory.stages.borrow(),
            [
                "open",
                "finish",
                "marks",
                "snapshot",
                "head",
                "check_locks",
                "stage_maps",
                "stage_reports",
                "publish_refs",
                "publish_marks",
                "maps",
                "report",
                "aggressive"
            ]
        );
    }
}

#[test]
fn sparse_and_reordered_marks_do_not_fill_gaps_in_merge_parents() {
    let memory = Memory {
        input: b"commit refs/heads/base\nmark :1\ndata 0\n\n\
commit refs/heads/other\nmark :4294967295\ndata 0\n\n\
commit refs/heads/middle\nmark :3\ndata 0\nfrom :1\n\n\
commit refs/heads/main\nmark :4\ndata 0\nfrom :3\nmerge :2\nmerge :4294967295\nmerge :3\n\ndone\n",
        ..Default::default()
    };
    let mut plan = plan();
    plan.safety_policy.dry_run = true;
    plan.output_policy.dump_streams = true;
    plan.commit_policy.keep_empty = true;
    execute(&plan, memory.ports(), None).unwrap();
    let stream = memory.filtered.0.borrow();
    assert!(
        stream.ends_with(b"from :3\nmerge :4294967295\n\ndone\n"),
        "{stream:?}"
    );
}

#[test]
fn existing_history_ports_can_reject_metadata_before_publication() {
    let memory = Memory {
        input: b"commit refs/heads/main\nmark :1\noriginal-oid aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\ndata 0\n\n\
commit refs/heads/main\nmark :4294967295\noriginal-oid bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\ndata 0\nfrom :1\n\ndone\n",
        fault: Fault::RejectMetadata,
        ..Default::default()
    };
    let err = execute(&plan(), memory.ports(), None).unwrap_err();
    assert_eq!(err.stage(), Some(Stage::FinishSession));
    assert!(err.to_string().contains("metadata rejected"));
    assert_eq!(*memory.stages.borrow(), ["open", "finish"]);
}

#[test]
fn pruned_commit_is_returned_without_an_import_mark_in_stream_order() {
    let memory = Memory {
        input: b"commit refs/heads/main\nmark :2\noriginal-oid bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\ndata 0\n\n\
commit refs/heads/main\nmark :3\noriginal-oid aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\ndata 0\nfrom :2\n\ndone\n",
        ..Default::default()
    };
    let result = execute(&plan(), memory.ports(), None).unwrap();
    assert_eq!(
        result.commit_map.iter().collect::<Vec<_>>(),
        [
            ([b'b'; 40].as_slice(), Some([b'f'; 40].as_slice())),
            ([b'a'; 40].as_slice(), None)
        ]
    );
    assert_eq!(memory.maps.take().unwrap().0, result.commit_map);
}

#[test]
fn empty_reset_target_never_reaches_revision_resolution_or_mutation() {
    let memory = Memory::default();
    let changes = crate::plan::RefChanges {
        branch_reset_targets: vec![(b"refs/heads/main".to_vec(), vec![])],
        ..Default::default()
    };
    let err = crate::finalize::publish(&plan(), &memory.ports(), changes, RewriteResult::default())
        .unwrap_err();
    assert!(matches!(
        err,
        ApplicationError::Domain(DomainError::EmptyResetTarget)
    ));
    assert_eq!(
        err.to_string(),
        "ref update failed: empty ref update target"
    );
    assert_eq!(memory.stages.take(), ["marks"]);
}

#[test]
fn unresolved_reset_or_missing_replacement_cannot_delete_a_branch() {
    for (input, message) in [
        (
            b"reset refs/heads/main\nfrom :99\ndone\n".as_slice(),
            "missing target mark",
        ),
        (b"reset refs/heads/main\ndone\n", "missing replacement ref"),
    ] {
        let memory = Memory {
            input,
            ..Default::default()
        };
        let err = execute(&rename_plan(), memory.ports(), None).unwrap_err();
        assert!(err.to_string().contains(message), "{err}");
        assert!(!memory.stages.borrow().contains(&"refs"));
        assert!(memory.maps.borrow().is_none());
    }
}

#[test]
fn reset_targets_use_marks_and_hex_locally_and_look_up_only_named_revisions() {
    let memory = Memory {
        input: b"reset refs/heads/a\nfrom :2\nreset refs/heads/b\nfrom ABCDEFABCDEFABCDEFABCDEFABCDEFABCDEFABCD\nreset refs/heads/c\nfrom HEAD\ndone\n",
        ..Default::default()
    };
    execute(&plan(), memory.ports(), None).unwrap();
    let updates = memory.updates.take().unwrap();
    assert_eq!(updates.set[b"refs/heads/a".as_slice()], vec![b'f'; 40]);
    assert_eq!(
        updates.set[b"refs/heads/b".as_slice()],
        b"abcdefabcdefabcdefabcdefabcdefabcdefabcd"
    );
    assert_eq!(updates.set[b"refs/heads/c".as_slice()], vec![b'e'; 40]);
    assert_eq!(
        memory
            .stages
            .borrow()
            .iter()
            .filter(|s| **s == "resolve")
            .count(),
        1
    );
}

#[test]
fn inline_payloads_follow_the_selected_destination_and_stay_in_frame() {
    let memory = Memory {
        input: b"commit refs/heads/main\nmark :2\ndata 0\n\
M 100644 inline ignored/a\ndata 5\nABCDE\
M 100644 inline ignored/b\ndata 2\nxx\
M 100644 inline \"src/big file\"\ndata 5\n12345\
M 100644 inline src/file two\ndata 3\nab\n\
D src/file three\n\ndone\n",
        ..Default::default()
    };
    let mut plan = plan();
    plan.blob_policy.max_size = Some(3);
    let result = execute(&plan, memory.ports(), None).unwrap();
    assert_eq!(
        memory.imported.0.borrow().as_slice(),
        b"commit refs/heads/main\nmark :2\ndata 0\n\
D \"app/big file\"\nM 100644 inline \"app/file two\"\ndata 3\nab\n\
D \"app/file three\"\n\ndone\n"
    );
    assert_eq!(result.summary.stripped_by_size, 1);
    plan.output_policy.preview_json = true;
    plan.safety_policy.dry_run = true;
    let counts = execute(&plan, memory.ports(), None)
        .unwrap()
        .preview
        .unwrap();
    assert_eq!((counts.total, counts.selected), (5, 3));
}

#[test]
fn oversize_fallback_keeps_inline_payloads_in_frame_without_emitting_a_delete() {
    let memory = Memory {
        input: b"commit refs/heads/main\nmark :2\ndata 0\n\
M 100644 inline src/oversize\ndata 5\n12345\
M 100644 inline src/next\ndata 3\nab\n\ndone\n",
        ..Default::default()
    };
    let mut plan = plan();
    plan.blob_policy.max_size = Some(3);
    plan.blob_policy.keep_last_small_blob = true;
    let result = execute(&plan, memory.ports(), None).unwrap();
    assert_eq!(
        memory.imported.0.borrow().as_slice(),
        b"commit refs/heads/main\nmark :2\ndata 0\n\
M 100644 inline app/next\ndata 3\nab\n\ndone\n"
    );
    assert_eq!(result.summary.stripped_by_size, 1);
    assert_eq!(result.summary.oversize_updates_skipped, 1);
}

#[test]
fn standalone_streams_and_repository_runs_reject_unsafe_oversize_fallback_before_effects() {
    for sensitive in [false, true] {
        let memory = Memory::default();
        let mut plan = plan();
        plan.blob_policy.max_size = sensitive.then_some(8);
        plan.blob_policy.keep_last_small_blob = true;
        plan.scope.sensitive = sensitive;
        assert!(execute(&plan, memory.ports(), None).is_err());
        assert!(crate::application::run(&plan, &memory, &|_| {}, |_, _| unreachable!()).is_err());
        assert!(crate::plan::ValidatedRewritePlan::new(plan).is_err());
        assert!(memory.stages.borrow().is_empty());
    }
}

#[test]
fn missing_inline_payload_aborts_even_if_path_is_excluded() {
    let memory = Memory {
        input: b"commit refs/heads/main\nmark :2\ndata 0\nM 100644 inline ignored/file\ndone\n",
        ..Default::default()
    };
    let err = execute(&plan(), memory.ports(), None).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(memory.stages.take(), ["open", "abort"]);
}

#[test]
fn prepared_policies_rewrite_blob_inline_commit_and_tag_in_one_pass() {
    let memory = Memory {
        input: b"blob\nmark :1\ndata 3\nX\0\n\
commit refs/heads/main\nmark :2\n\
author J <j@example.org> 42 +0100\ncommitter J <j@example.org> 42 +0100\ndata 8\ninitial\n\
M 100644 :1 src/keep\nM 100644 inline src/inline\ndata 4\nkkX\n\
M 100644 inline src/large\ndata 6\nXXXXX\n\n\
reset refs/tags/v1\nfrom :2\n\ntag v1\nfrom :2\ndata 8\ninitial\n\
reset refs/heads/main\nfrom :2\ndone\n",
        ..Default::default()
    };
    let mut plan = plan();
    plan.date_policy = crate::identity::DatePolicy::Shift(10);
    plan.identity_policy.author =
        Some(crate::identity::AuthorRewriter::from_reader(&b"J==>Jamie\n"[..]).unwrap());
    plan.message_policy = crate::message::MessagePolicy::from_bytes(
        b"initial==>issue7\nregex:issue([0-9])==>review-$1\n",
    )
    .unwrap();
    plan.blob_policy = crate::blob::BlobPolicy::from_bytes(
        Some(4),
        b"X==>abc\nregex:a(b)c==>Z$1\nglob:kk?==>k$\n",
    )
    .unwrap();
    plan.ref_policy.branch_rename = Some((b"main".to_vec(), b"next".to_vec()));
    plan.ref_policy.tag_rename = Some((b"v".to_vec(), b"release/".to_vec()));
    let result = execute(&plan, memory.ports(), None).unwrap();
    assert_eq!(result.summary.modified, 2);
    assert_eq!(result.summary.size_samples, [b"src/large".to_vec()]);
    assert_eq!(
        memory.imported.0.borrow().as_slice(),
        b"blob\nmark :1\ndata 4\nZb\0\ncommit refs/heads/next\nmark :2\n\
author Jamie <j@example.org> 52 +0100\ncommitter J <j@example.org> 52 +0100\ndata 9\nreview-7\n\
M 100644 :1 app/keep\nM 100644 inline app/inline\ndata 4\nk$b\nD app/large\n\n\
tag release/1\nfrom :2\ndata 9\nreview-7\nreset refs/heads/next\ndone\n"
    );
    assert_eq!(result.statistics.refs_rewritten, 2);
    assert_eq!(result.ref_map.len(), 2);
    assert_eq!(
        memory.maps.take().unwrap(),
        (result.commit_map, result.ref_map)
    );
    let updates = memory.updates.take().unwrap();
    assert_eq!(updates.set[b"refs/heads/next".as_slice()], vec![b'f'; 40]);
    assert_eq!(updates.delete, [b"refs/heads/main".to_vec()]);
    assert_eq!(memory.head.take().as_deref(), Some("refs/heads/next"));
}

fn run_with_repository(
    memory: &Memory,
    mut plan: RewritePlan,
) -> Result<RewriteResult, ApplicationError> {
    use crate::rewrite_error::AtStage;

    plan.scope.refs = vec!["refs/heads/main".into()];
    let events = |event| {
        memory.stages.borrow_mut().push(match event {
            RewriteEvent::BackupSaved(path) => {
                assert_eq!(path, "before.bundle");
                "backup_notice"
            }
            RewriteEvent::PartialSensitive => "partial_notice",
            RewriteEvent::DroppedBlobTags(_)
            | RewriteEvent::Signature { .. }
            | RewriteEvent::PathBlobTags
            | RewriteEvent::DumpStreams(_)
            | RewriteEvent::InvalidBlobSize(_)
            | RewriteEvent::BlobSizeFallback(_)
            | RewriteEvent::PathCompatibility { .. } => panic!("unexpected adapter warning"),
            RewriteEvent::FetchingOrigin => "fetch_notice",
            RewriteEvent::MissingOrigin => "missing_notice",
            RewriteEvent::RemovingOrigin => "remove_notice",
            RewriteEvent::Completed => "completed",
        });
    };
    crate::application::run_with_context(&plan, memory, &events, |context, events| {
        memory.record("prepare").at(Stage::Prepare)?;
        let ports = RewritePorts {
            events,
            ..memory.ports()
        };
        context.execute(ports, None)
    })
}

#[test]
fn preview_validates_refs_but_skips_backup_origin_changes_and_marker() {
    let memory = Memory {
        input: RENAMED_HISTORY,
        ..Default::default()
    };
    let mut preview = rename_plan();
    preview.safety_policy.backup = true;
    preview.safety_policy.dry_run = true;
    preview.scope.sensitive = true;
    let result = run_with_repository(&memory, preview).unwrap();
    assert_eq!(result.statistics.commits_processed, 1);
    assert_eq!(
        memory.stages.take(),
        ["validate", "prepare", "open", "finish", "preview"]
    );
}

#[test]
fn sensitive_fetch_requires_full_scope_origin_and_fetch_enabled() {
    for (partial, no_fetch, missing_origin, expected) in [
        (
            false,
            false,
            false,
            &["has_origin", "fetch_notice", "fetch", "migrate"][..],
        ),
        (true, false, false, &[][..]),
        (
            false,
            false,
            true,
            &["has_origin", "missing_notice", "migrate"][..],
        ),
        (false, true, false, &["migrate"][..]),
        (true, true, false, &[][..]),
    ] {
        let memory = Memory {
            input: RENAMED_HISTORY,
            missing_origin,
            ..Default::default()
        };
        let mut plan = rename_plan();
        plan.scope.sensitive = true;
        plan.scope.no_fetch = no_fetch;
        plan.scope.partial = partial;
        plan.output_policy.quiet = true;
        plan.safety_policy.backup = true;
        let result = run_with_repository(&memory, plan).unwrap();
        assert_eq!(memory.reported_warnings.take(), result.warnings);
        let mut calls = memory.stages.take();
        if partial {
            assert_eq!(calls.remove(1), "partial_notice");
        }
        assert_eq!(&calls[..3], ["validate", "backup", "backup_notice"]);
        let prepare = calls.iter().position(|s| *s == "prepare").unwrap();
        assert_eq!(&calls[3..prepare], expected);
        assert!(!calls.contains(&"origin"));
        assert!(calls.ends_with(&["report", "gc", "marker"]));
        if partial {
            assert!(result.warnings.contains(&RewriteWarning::PartialSensitive));
        }
        if missing_origin {
            assert!(result.warnings.contains(&RewriteWarning::MissingOrigin));
        }
    }
}

#[test]
fn concurrent_ref_changes_stop_publication_before_the_next_side_effect() {
    for stage in ["reset", "report", "origin", "gc"] {
        let memory = Memory {
            input: RENAMED_HISTORY,
            fault: Fault::ChangedAfter(stage),
            ..Default::default()
        };
        let error = run_with_repository(&memory, rename_plan()).unwrap_err();
        assert!(
            error.to_string().contains("concurrent ref update"),
            "{error}"
        );
        let ApplicationError::Partial(source) = error else {
            panic!("an interrupted publication must be marked partial");
        };
        assert!(matches!(
            *source,
            ApplicationError::Adapter(ref e) if e.stage == Stage::VerifyPublication
        ));
        let calls = memory.stages.take();
        assert_eq!(calls.last(), Some(&stage));
        assert!(!calls.contains(&"marker"));
        assert!(!calls.contains(&"completed"));
    }
}

#[test]
fn success_is_announced_only_after_cleanup_and_marker() {
    let memory = Memory {
        input: RENAMED_HISTORY,
        ..Default::default()
    };
    run_with_repository(&memory, rename_plan()).unwrap();
    let calls = memory.stages.take();
    assert!(calls.starts_with(&["validate", "migrate", "prepare", "open"]));
    assert!(calls.ends_with(&[
        "report",
        "remove_notice",
        "origin",
        "gc",
        "marker",
        "completed"
    ]));
}

#[test]
fn failures_stop_at_the_first_error_and_only_writes_warn_about_partial_results() {
    let expected = [
        "validate",
        "backup",
        "backup_notice",
        "has_origin",
        "fetch_notice",
        "fetch",
        "migrate",
        "prepare",
        "open",
        "finish",
        "marks",
        "snapshot",
        "refs",
        "head",
        "set_head",
        "check_locks",
        "stage_maps",
        "stage_reports",
        "publish_refs",
        "reset",
        "publish_marks",
        "maps",
        "report",
        "gc",
        "marker",
    ];
    for (failure, stage) in [
        ("validate", Stage::ValidateRefs),
        ("backup", Stage::Backup),
        ("has_origin", Stage::Fetch),
        ("fetch", Stage::Fetch),
        ("migrate", Stage::Migrate),
        ("prepare", Stage::Prepare),
        ("check_locks", Stage::PreparePublication),
        ("stage_maps", Stage::PreparePublication),
        ("stage_reports", Stage::PreparePublication),
        ("publish_refs", Stage::UpdateRefs),
        ("report", Stage::Report),
        ("gc", Stage::Cleanup),
        ("marker", Stage::MarkSuccess),
    ] {
        let memory = Memory {
            input: RENAMED_HISTORY,
            fault: Fault::Publication(failure),
            ..Default::default()
        };
        let mut plan = rename_plan();
        plan.scope.sensitive = true;
        plan.safety_policy.backup = true;
        let err = run_with_repository(&memory, plan).unwrap_err();
        let stop = expected.iter().position(|s| *s == failure).unwrap();
        assert_eq!(memory.stages.take(), &expected[..=stop]);
        let partial = !matches!(stage, Stage::ValidateRefs | Stage::Backup);
        assert_eq!(
            err.to_string().matches("partially rewritten").count(),
            usize::from(partial)
        );
        let cause = match &err {
            ApplicationError::Partial(inner) if partial => inner.as_ref(),
            other => other,
        };
        assert!(
            matches!(cause, ApplicationError::Adapter(adapter) if adapter.stage == stage),
            "{err}"
        );
        if stage == Stage::MarkSuccess {
            assert!(err.to_string().starts_with("writing already_ran failed: "));
        }
    }

    let memory = Memory {
        fault: Fault::Finish,
        input: RENAMED_HISTORY,
        ..Default::default()
    };
    let mut plan = rename_plan();
    plan.safety_policy.dry_run = true;
    let err = run_with_repository(&memory, plan).unwrap_err();
    assert_eq!(err.to_string(), "import rejected");
    assert_eq!(
        memory.stages.take(),
        ["validate", "prepare", "open", "finish"]
    );
}

#[test]
fn a_private_import_can_defer_many_tips_without_losing_marks_or_the_witness() {
    let memory=Memory {
        input:b"commit refs/heads/main\nmark :2\noriginal-oid aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\ndata 0\n\ncommit refs/heads/topic\nmark :3\noriginal-oid bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\ndata 0\nfrom :2\nM 100644 :1 src/a\n\ndone\n",
        defer_tips:true,
        ..Default::default()
    };
    execute(&plan(), memory.ports(), None).unwrap();
    let bytes = memory.imported.0.borrow();
    assert!(
        bytes.ends_with(b"reset refs/heads/topic\n\ndone\n"),
        "{:?}",
        String::from_utf8_lossy(&bytes)
    );
    let updates = memory.updates.take().unwrap();
    assert_eq!(updates.set.len(), 1);
    assert_eq!(updates.set[b"refs/heads/topic".as_slice()], vec![b'f'; 40]);
}

#[test]
fn missing_deferred_tip_marks_are_fatal_even_for_pruned_commits() {
    let memory=Memory {
        input:b"commit refs/heads/main\nmark :2\noriginal-oid aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\ndata 0\n\ncommit refs/heads/topic\nmark :4\noriginal-oid bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\ndata 0\nfrom :2\nM 100644 :1 excluded\n\ndone\n",
        defer_tips:true,
        ..Default::default()
    };
    assert!(matches!(
        execute(&plan(), memory.ports(), None),
        Err(ApplicationError::Domain(DomainError::MissingResetMark))
    ));
    assert!(memory.maps.borrow().is_none());
}

#[test]
fn an_annotated_tip_only_needs_one_staged_ref_write() {
    let input=b"commit refs/heads/main\nmark :2\noriginal-oid aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\ndata 0\n\ncommit refs/tags/v2\nmark :3\noriginal-oid bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\ndata 0\nfrom :2\nM 100644 :1 src/a\n\ntag v2\nmark :4\nfrom :3\ndata 4\ntag\n\ndone\n";
    let memory = Memory {
        input,
        defer_tips: true,
        ..Default::default()
    };
    execute(&plan(), memory.ports(), None).unwrap();
    let bytes = memory.imported.0.borrow();
    assert!(
        String::from_utf8_lossy(&bytes).contains("reset refs/tags/v2\n\ntag v2\nmark :4\nfrom :3")
    );
    assert!(memory.updates.borrow().is_none());
}
