//! Run the production application and engine entirely in memory.
use std::cell::RefCell;
use std::io::{self, Write};
use std::rc::Rc;

use crate::application::{execute, RewritePorts};
use crate::plan::{RefChanges, RewritePlan, RewriteResult};
use crate::ports::*;
use crate::Options;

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
    Finalize,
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
    original: Buffer,
    filtered: Buffer,
    imported: Buffer,
    stages: Rc<RefCell<Vec<&'static str>>>,
    changes: RefCell<Option<RefChanges>>,
}

impl Memory {
    fn ports(&self) -> RewritePorts<'_> {
        RewritePorts {
            history: self,
            artifacts: self,
            finalizer: self,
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
    fn resolve_mark(&mut self, _: u32) -> io::Result<Option<Vec<u8>>> {
        panic!("no previous commit map: mark lookup is not needed")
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

impl HistorySource for Memory {
    fn open(&self, plan: &RewritePlan) -> io::Result<Box<dyn RewriteSession>> {
        self.stages.borrow_mut().push("open");
        Ok(Box::new(Session {
            input: self.input,
            import: (!plan.safety_policy.dry_run).then(|| Importer {
                buffer: self.imported.clone(),
                broken: self.fault == Fault::BrokenPipe,
            }),
            stages: self.stages.clone(),
            fault: self.fault,
            finished: false,
        }))
    }

    fn blob_sizes(&self, _: &RewritePlan) -> Box<dyn BlobSizes> {
        Box::new(Sizes)
    }
}

struct Sizes;
impl BlobSizes for Sizes {
    fn is_oversize(&mut self, sha: &[u8]) -> bool {
        sha == [b'b'; 40]
    }
}

impl StripIds for Memory {
    fn contains_hex(&self, sha: &[u8]) -> io::Result<bool> {
        Ok(sha == [b'c'; 40])
    }
}

impl ArtifactStore for Memory {
    fn open_dumps(&self) -> io::Result<StreamDumps> {
        self.stages.borrow_mut().push("dumps");
        Ok(StreamDumps {
            original: Box::new(self.original.clone()),
            filtered: Box::new(self.filtered.clone()),
        })
    }
}

impl Finalizer for Memory {
    fn finalize(&self, _: &RewritePlan, changes: RefChanges, _: &RewriteResult) -> io::Result<()> {
        self.stages.borrow_mut().push("finalize");
        if self.fault == Fault::Finalize {
            return Err(io::Error::other("locked ref"));
        }
        self.changes.replace(Some(changes));
        Ok(())
    }
}

fn plan() -> RewritePlan {
    Options {
        paths: vec![b"src/".to_vec()],
        path_renames: vec![(b"src/".to_vec(), b"app/".to_vec())],
        ..Default::default()
    }
    .to_rewrite_plan()
    .unwrap()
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
    assert_eq!(result.statistics.commits_processed, 1);
    assert_eq!(result.statistics.blobs_processed, 1);
    assert_eq!(memory.original.0.borrow().as_slice(), HISTORY);
    let expected = b"blob\nmark :1\ndata 3\na\0bcommit refs/heads/main\nmark :2\noriginal-oid aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n\
committer Tester <tester@example.org> 1600000000 +0000\ndata 4\nmsg\n\
M 100644 :1 app/a\n\nreset refs/tags/v1\nfrom :2\ndone\n";
    assert_eq!(memory.imported.0.borrow().as_slice(), expected);
    assert_eq!(memory.filtered.0.borrow().as_slice(), expected);
    assert_eq!(
        memory.changes.take().unwrap().commit_pairs,
        [(vec![b'a'; 40], Some(2))]
    );
    assert_eq!(
        *memory.stages.borrow(),
        ["dumps", "open", "finish", "finalize"]
    );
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
    assert_eq!(*memory.stages.borrow(), ["open", "finish", "finalize"]);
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
fn truncated_export_aborts_without_finishing_or_publishing() {
    let memory = Memory {
        input: b"blob\nmark :1\ndata 10\nshort",
        ..Default::default()
    };
    let err = execute(&plan(), memory.ports(), None).unwrap_err();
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
        assert!(memory.changes.borrow().is_none());
    }
}

#[test]
fn publication_failure_does_not_return_a_success_result() {
    let memory = Memory {
        input: HISTORY,
        fault: Fault::Finalize,
        ..Default::default()
    };
    assert_eq!(
        execute(&plan(), memory.ports(), None)
            .unwrap_err()
            .to_string(),
        "locked ref"
    );
    assert_eq!(*memory.stages.borrow(), ["open", "finish", "finalize"]);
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
M 100644 :1 app/keep\nM 100644 inline app/inline\ndata 4\nk$b\nD src/large\n\n\
tag release/1\nfrom :2\ndata 9\nreview-7\nreset refs/heads/next\ndone\n"
    );
    let changes = memory.changes.take().unwrap();
    assert_eq!(changes.ref_renames.len(), 2);
    assert_eq!(
        changes.branch_reset_targets,
        [(b"refs/heads/next".to_vec(), b":2".to_vec())]
    );
}
