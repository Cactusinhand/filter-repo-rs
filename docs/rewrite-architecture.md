# Filter rewrite boundary

The public entry point is still `filter_repo_rs::run(&Options)`. Filter has a
single execution path. Analyze and Detect remain separate. The plan and ports
are internal to the crate.

## Who owns what

- The façade converts validated arguments into a `RewritePlan` and handles
  preflight, backup, ref migration and the success marker. `rewrite.rs` resolves
  repository paths, completes the plan with compiled rules, loads the previous
  commit map and wires the adapters. `preview.rs` presents dry-run results.
- `application::execute` opens optional dumps and a rewrite session, runs the
  engine, checks completion, then calls `finalize::publish`. `ports.rs` defines the
  interfaces that production and in-memory adapters implement.
- `stream::process` parses the export and applies the immutable plan.
  Its output is a `RewriteResult` plus pending `RefChanges`. A commit mark is
  not a final object ID. The importer publishes those IDs on exit.
- `GitRewriteSession` owns the child processes. A single borrow exposes a reader
  and an optional duplex import channel. A live `get-mark` query must use the
  importer that received the commit, and must not appear in a stream dump.
  Source object sizes are a separate lookup, implemented with `git cat-file`.
- `finalize::publish` sequences the post-import work through ports. The internal
  result contains the resolved commit and ref maps, statistics and samples.
  Only the façade writes `already_ran`, after every required step succeeds.

## Policy inputs and ordering

Compile each replacement file from one byte snapshot. Keep the previous
commit map separate: it changes as live marks resolve. The public file-based
constructors remain available through `compat.rs`; policy modules work with
bytes or readers and do not open files.

- Commit and annotated tag messages use the same `MessagePolicy`: literal
  replacements, regex replacements, then short-hash remapping.
- `BlobPolicy` checks the original size and excluded ID before replacements.
  Inline data uses the same rules without an object ID. The stream resolves
  references via the size and exclusion ports and records report samples.
- `IdentityPolicy` applies mailmap exclusively when configured. Otherwise
  email rewriting precedes author or committer rewriting. Dates apply last.
- `Commit` resolves parent aliases and drops duplicate marks before
  `CommitPolicy` decides whether an empty or degenerate merge survives.
  `RefPolicy` uses byte prefixes for commit, reset and annotated-tag names.

## Post-import order

1. `ArtifactStore` reads importer marks. Resolve every retained commit before
   editing refs. An absent mark is an error; a pruned commit has an explicit
   empty destination, serialized as forty zeroes by `artifacts/maps.rs`.
2. Resolve branch reset targets, then read the target ref snapshot once.
   `refs.rs` validates replacements; `GitRefs` applies the batch. Only a
   successful batch is reflected in the snapshot used to select HEAD.
3. Update HEAD if needed. Write the ref map when there are renames and always
   write the commit map in stream order. No debug dump is read to derive a map.
4. `GitCleanup` resets the worktree when requested and non-bare. `Reports`
   renders the text, JSON and path compatibility reports from the result.
5. Remove origin on full, non-sensitive rewrites if present. Run reflog
   expiration and GC only for the selected cleanup policy.

## Failure and preview semantics

Validate rule files, debug permissions and export capabilities before opening
any dump file. Only `--dump-streams` enables raw dumps. A preview has no
importer. It returns empty maps and zero rewritten refs and only runs the
report stage in the preview directory. It never reads or replaces the real
rewrite's marks or maps.

Emit pending lightweight tag resets before `done` (or at EOF). Flush the
original dump, finish the session, then flush the filtered dump. A broken
import pipe is reported by the session so the importer exit status takes
precedence over a stopped exporter. A parser or I/O error drops the unfinished
session, which stops and reaps the children. Failure stops later stages;
it does not roll back changes Git has already made.

## Verification

```sh
cargo test -p filter-repo-rs --lib rewrite_tests
cargo test -p filter-repo-rs --lib -- blob::tests message::tests identity::tests commit::tests refs::tests
cargo test -p filter-repo-rs --lib git_session
cargo test -p filter-repo-rs --lib -- artifacts::maps git_refs::tests git_cleanup::tests reports::tests
cargo test -p filter-repo-rs --test architecture --test rewrite_golden --test preview --test finalize_failures -- --test-threads=1
```

The in-memory tests exercise the same application and stream processor as
production. The golden test uses a fixed history captured on v1.1.0. See the
[testing policy](../TESTING.md) for the complete CI sequence.
