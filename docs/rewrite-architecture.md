# Filter, Analyze and Detect boundaries

The public entry point is still `filter_repo_rs::run(&Options)`. Filter has a
single execution path. Analyze and Detect use read-only inputs. The plans and ports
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

## Arguments and configuration

`opts::parse_args` still returns `Options` or a public `FilterRepoError`.
`opts/cli.rs` reads process settings and passes arguments to `opts/parser.rs`.
The decoder returns a run, help or version action and sends legacy warnings to
a callback in argument order. Help and version finish before any configuration
file is opened or Git capabilities are probed.

For a run, the last explicit `--config` wins over `FILTER_REPO_RS_CONFIG`.
With neither set, the CLI tries `.filter-repo-rs.toml` under the source
directory. Only this default file may be absent. `opts/config.rs` parses the
text, validates debug-only settings and merges defaults, TOML and explicit
CLI values in that order. Analysis-only arguments select Analyze mode.
An analysis section in a configuration file leaves the selected mode intact.
Git capabilities are resolved after configuration and preview validation.

## Repository preflight

`sanity::preflight` converts the compatibility flags into a `PreflightPlan`.
`sanity/preflight.rs` only needs a repository port and a callback for check
events. `sanity/repository.rs` implements the port and `sanity/debug.rs`
renders events. The public `SanityCheckContext` remains available to callers.
The adapter moves its ref map into a `RepositorySnapshot` for the pure rules
in `sanity/checks.rs`, leaving out the path and remote URL.

- Forced or disabled checks perform no reads and emit no events.
- Preview validates the previous-run marker without prompting, checks
  sensitive options and verifies the target. It stops before worktree checks.
- A rewrite also checks the worktree before scanning refs or reflogs.
  Later checks reuse the snapshot and re-read the worktree to catch changes
  during the scan. The first failure stops all subsequent checks.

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

Ref and mark validation returns `DomainError`. The application distinguishes
those errors from stream failures and `AdapterError` values with a typed
operation stage. The public façade converts `ApplicationError` back to
`FilterRepoError::Io`, retaining the I/O kind and existing diagnostic.
Preflight failures remain `FilterRepoError::Sanity`. Their structured fields
and error sources live in `preflight_error.rs`. Human-readable guidance and
color choices live in `preflight_output.rs`.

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

## Analyze and Detect

`analysis.rs` and `detect.rs` keep the existing entry points and assemble the
readers, plans and presenters. Neither use case goes through the rewrite
session. `inspection.rs` defines their shared read-only contracts.

- `analyze::run` takes an `AnalyzePlan`, a `RepositoryReader` and a progress
  callback. It computes reachable metrics, collects commit and tree statistics
  in one pass, and returns an `AnalysisReport`. Physical storage and checkout
  counts stay separate from reachable totals. Tied objects use their ID as
  a tie-breaker, and equally ranked paths use lexical order.
- `analysis::generate_report` neither renders progress nor writes files.
  `analysis::run` uses `analysis_output.rs` for stderr progress, stdout tables or
  JSON, and optional reports in the target repository's metadata directory.
- `scanner::scan` takes an `ObjectReader` and compiled `DetectPlan`. It scans
  eligible text blobs in batches of up to 256 payloads or 8 MiB. The inventory
  and unique matches still scale with the repository. The internal
  `DetectionReport` preserves the first location per value, sorted by value.
  Only `detect::run` invokes `detection_output.rs` to write the draft in the
  source repository, including in dry-run mode.
- `git_reader.rs` handles reachable object enumeration and batched metadata
  and content reads. Explicitly missing objects consume one response. A
  truncated batch fails before the presenter can publish partial results.
  `git_inspect.rs` supplies ref names, disk usage and checkout entries.

## Verification

```sh
cargo test -p filter-repo-rs --lib -- opts:: sanity::preflight_tests preflight_output::tests
cargo test -p filter-repo-rs --test cli --test config --test config_integration --test already_ran_integration --test sanity_quick -- --test-threads=1
cargo test -p filter-repo-rs --lib rewrite_tests
cargo test -p filter-repo-rs --lib -- blob::tests message::tests identity::tests commit::tests refs::tests
cargo test -p filter-repo-rs --lib git_session
cargo test -p filter-repo-rs --lib -- artifacts::maps git_refs::tests git_cleanup::tests reports::tests
cargo test -p filter-repo-rs --lib -- analyze::tests scanner::tests inspection_tests git_reader::tests git_inspect::tests
cargo test -p filter-repo-rs --test analyze --test detect_secrets -- --test-threads=1
cargo test -p filter-repo-rs --test architecture --test rewrite_golden --test preview --test finalize_failures -- --test-threads=1
```

The in-memory tests exercise the same application and stream processor as
production. The golden test uses a fixed history captured on v1.1.0. See the
[testing policy](../TESTING.md) for the complete CI sequence.
