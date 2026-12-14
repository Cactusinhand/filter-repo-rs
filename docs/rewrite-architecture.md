# Filter rewrite boundary

The public entry point is still `filter_repo_rs::run(&Options)`. Filter has a
single execution path. Analyze and Detect remain separate. The plan and ports
are internal to the crate.

## Who owns what

- The façade validates filter arguments, constructs a `RewritePlan` once and
  handles preflight, backup, ref migration, the success marker and CLI output.
  `rewrite.rs` resolves repository paths, loads external rules and the prior
  commit map, and wires the adapters. Rule files and Git capabilities do not
  need to be available to the engine.
- `application::execute` opens optional dumps and a rewrite session, runs the
  engine, checks completion, then calls the finalizer. `ports.rs` defines the
  interfaces that production and in-memory adapters implement.
- `stream::process` parses the export and applies the plan and prepared rules.
  Its output is a `RewriteResult` plus pending `RefChanges`. A commit mark is
  not a final object ID. The importer publishes those IDs on exit.
- `GitRewriteSession` owns the child processes. A single borrow exposes a reader
  and an optional duplex import channel. A live `get-mark` query must use the
  importer that received the commit, and must not appear in a stream dump.
  Source object sizes are a separate lookup, implemented with `git cat-file`.
- `RepositoryFinalizer` validates the marks, updates refs and HEAD, writes maps,
  optionally resets the worktree, writes reports, removes origin when applicable,
  then runs cleanup. The façade writes `already_ran` only after success.

## Failure and preview semantics

Validate rule files, debug permissions and export capabilities before opening
any dump file. Only `--dump-streams` enables raw dumps. A preview has no
importer; its finalizer only handles preview reports and must not use or
replace a real rewrite's marks or maps.

Emit pending lightweight tag resets before `done` (or at EOF). Flush the
original dump, finish the session, then flush the filtered dump. A broken
import pipe is reported by the session so the importer exit status takes
precedence over a stopped exporter. A parser or I/O error drops the unfinished
session, which stops and reaps the children. Failure stops later stages;
it does not roll back changes Git has already made.

## Verification

```sh
cargo test -p filter-repo-rs --lib rewrite_tests
cargo test -p filter-repo-rs --lib git_session
cargo test -p filter-repo-rs --test architecture --test rewrite_golden --test preview --test finalize_failures -- --test-threads=1
```

The in-memory tests exercise the same application and stream processor as
production. The golden test uses a fixed history captured on v1.1.0. See the
[testing policy](../TESTING.md) for the complete CI sequence.
