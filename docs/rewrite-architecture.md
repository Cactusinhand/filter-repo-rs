# Filter, Analyze and Detect boundaries

The public entry point is still `filter_repo_rs::run(&Options)`. Filter has a
single execution path. Analyze and Detect use read-only inputs. The workspace
has two packages with a one-way dependency from `filter-repo-rs` to
`filter-repo-core`.

| Package | Responsibilities |
| --- | --- |
| [filter-repo-core](../filter-repo-core/src/lib.rs) | Rewrite plans and policies, stream processing, publication order, analysis, detection, errors and port contracts |
| [filter-repo-rs](../filter-repo-rs/src/lib.rs) | CLI and library compatibility, options, preflight, Git processes, file access, previews and reports |

The core exposes the types needed by the adapters. Stream parsing, intermediate
ref changes, mark resolution and publication internals are private. The
façade continues to accept `Options` and exposes no plan execution API.

## Who owns what

- The public façade dispatches the command. For Filter it builds a validated
  `RewritePlan` and borrows the paths and Git capabilities as `RewriteInputs`.
  Only the compatibility layer reads `Options` during this conversion.
- `rewrite.rs` assembles the real repository, preflight checks, rule files,
  and stream adapters. `application::run` sequences repository operations
  through `RewriteRepository`. It invokes the stream callback once, after
  the applicable checks and source operations succeed.
- `application::execute` opens optional dumps and a rewrite session, runs the
  engine, checks completion, then calls `finalize::publish`. The session
  takes a preview flag. The Git adapter already holds the selected refs,
  export policy and transport settings.
- `ports.rs` defines the repository and stream interfaces and the
  `RewriteEvent` callback. `rewrite_output.rs` formats backup, remote,
  dump, blob lookup, path compatibility and success messages. The public
  entry point retains its original stdout and stderr behavior.
  `preview.rs` presents dry-run results.
- `stream::process` parses the export and applies the immutable plan.
  Its output is a `RewriteResult` plus pending `RefChanges`. A commit mark is
  not a final object ID. The importer publishes those IDs on exit.
- `GitRewriteSession` owns the child processes. A single borrow exposes a reader
  and an optional duplex import channel. A live `get-mark` query must use the
  importer that received the commit, and must not appear in a stream dump.
  Source object sizes are a separate lookup, implemented with `git cat-file`.
- `finalize::publish` sequences the post-import work through ports. The internal
  result contains the resolved commit and ref maps, statistics and samples.
  The application requests the target success marker only after publication.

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
Both the CLI and the library reject blob replacement without blob data.
Specific revisions in `Options.refs` imply partial mode. The default
`["--all"]` remains a full rewrite unless `partial` is set. The parser records
an explicit `--refs --all` by setting `partial`.

## Repository preflight

Filter passes the resolved safety policy and repository inputs to `sanity::check`.
The standalone `sanity::preflight(&Options)` entry point constructs the same
`PreflightPlan` without requiring a complete rewrite request.
`sanity/preflight.rs` only needs a repository port and a callback for check
events. `sanity/repository.rs` implements the port and `sanity/debug.rs`
renders events. The public `SanityCheckContext` remains available to callers.
The adapter moves its ref map into a `RepositorySnapshot` for the pure rules
in `sanity/checks.rs`, leaving out the path and remote URL.

- Forced or disabled checks perform no reads and emit no events.
- Preview validates the previous-run marker without prompting, checks
  sensitive options and verifies the target. It stops before worktree checks.
- Non-bare rewrites check the worktree before scanning refs or reflogs and
  recheck it after the scan. Bare repositories still validate refs, packing,
  remotes, stash and worktree count.
- A failed query cannot establish a clean state. Untracked filenames are
  NUL-delimited. A quiet missing stash or missing config key is expected.
  Command failures and malformed required records stop preflight.

## Rewrite order and failure boundary

1. Run target preflight, resolve artifact paths and check that source and
   target object formats agree. Read external rules and the previous map,
   then check the export settings. Pass the immutable plan to
   `application::run` for revision validation. Preview skips steps 2 and 3.
2. If requested, create the backup from those same source revisions. Emit the
   bundle path immediately, even in quiet mode. A failure here or during
   validation leaves the rewrite unstarted.
3. For sensitive rewrites, fetch from the source origin unless `--no-fetch`
   was selected. A missing origin emits a warning. Partial mode skips migration
   of origin tracking refs but can still fetch. Full mode migrates those refs
   before the export. From this step onward a failure can leave partial changes.
4. Allocate a private importer marks directory in the target for real runs.
   Git runs under `-C`, so it receives absolute bundle and marks paths.
   Execute the stream and publish. Preview can write its own reports and
   dumps and never allocates importer marks or writes the success marker.
5. After successful publication, write `already_ran` in the target. Only then
   announce completion, unless quiet. A marker failure carries the same
   partial-rewrite warning as a failed import.

## Policy inputs and ordering

The [rule loader](../filter-repo-rs/src/rules.rs) reads each replacement file
once. The previous commit map changes as live marks resolve and stays separate
from the immutable policies. The original file-based constructors live in
`filter-repo-rs`. Core policies accept bytes or readers.

- Commit and annotated tag messages use the same `MessagePolicy`. Literal
  replacements precede regex replacements and short-hash remapping. A full
  ID wins over an abbreviated match. Ambiguous prefixes are left alone.
- `ObjectFormat` recognizes SHA-1 and SHA-256. ID lists use the source's
  full width, including the binary search index for large lists.
- `BlobPolicy` checks the original size and excluded ID before replacements.
  The stream selects and rewrites the destination once. A suppressed update
  emits a deletion at that destination. An excluded inline change consumes
  its payload without emitting it. Gitlinks skip blob lookup.
- The size adapter caches up to 65,536 explicit blob observations. Cache
  misses use one persistent `git cat-file` process. If prefetch fails, its
  partial cache is discarded. The size batch must finish successfully before
  the stream forwards `done`. A failed required lookup aborts publication.
- `IdentityPolicy` applies mailmap exclusively when configured. Otherwise
  email rewriting precedes author or committer rewriting. Dates apply last.
- `Commit` resolves parent aliases and drops duplicate marks before
  `CommitPolicy` decides whether an empty or degenerate merge survives.
  `RefPolicy` uses byte prefixes for commit, reset and annotated-tag names.

## Post-import order

1. `ArtifactStore` reads only the current import's private marks. Reject
   duplicate numbers, incomplete records and incorrect object widths.
   Resolve all required commit and reset marks before replacing `target-marks`
   by a same-filesystem rename. Pruned commits use a zero ID of the original
   width in `commit-map`.
2. Read the target ref snapshot once. `refs.rs` validates replacements and
   `GitRefs` applies the batch. Only a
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
- `git_reader.rs` accepts full SHA-1 and SHA-256 IDs for both use cases.
  Each batch row must match the requested ID. An explicit `missing` record
  consumes one response. Truncated, mismatched or malformed rows fail before
  the presenter can publish partial results.
  `git_inspect.rs` supplies ref names, disk usage and checkout entries.

## Compatibility and packaging

The façade re-exports paths, analysis types and the original commit and
file change helpers. Local wrappers preserve the inherent file constructors
for author, mailmap, literal, regex and short-hash rules. The façade owns
the public `pairs` and `rules` fields so existing callers can construct,
edit or move those fields. The core owns rule parsing and matching.
`filter-repo-core/tests/architecture.rs` checks every Rust module in the
engine for dependencies on adapters, processes, files and terminal output.

The CLI depends on `filter-repo-core` by path in the workspace and exact
version in its registry package. The two packages have independent versions.
Run `cargo package --workspace --locked` from a clean checkout to build and
verify both archives together. During development, add `--allow-dirty` to
include local changes. Use `cargo install --path filter-repo-rs --locked`
to install from a checkout.

For a registry release, select an unused CLI version and update the pinned
core version if the engine changed. Publish the matching core package first
and confirm it resolves from the registry before publishing `filter-repo-rs`.
The binary and the `cargo install filter-repo-rs --locked` command keep their
original names.

## Verification

```sh
cargo test -p filter-repo-rs --lib -- opts:: sanity::preflight_tests preflight_output::tests
cargo test -p filter-repo-rs --test cli --test config --test config_integration --test already_ran_integration --test sanity_quick -- --test-threads=1
cargo test --locked -p filter-repo-core
cargo test --locked -p filter-repo-rs --test library_compat
cargo test -p filter-repo-rs --lib -- backup::tests migrate::tests pipes::tests git_objects::tests
cargo test -p filter-repo-rs --test backup --test sensitive --test paths_refs_integration -- --test-threads=1
cargo test -p filter-repo-core --lib rewrite_tests
cargo test -p filter-repo-rs --lib git_session
cargo test -p filter-repo-rs --lib -- artifacts::maps git_refs::tests git_cleanup::tests reports::tests
cargo test -p filter-repo-rs --lib -- inspection_tests git_reader::tests git_inspect::tests
cargo test -p filter-repo-rs --test analyze --test detect_secrets -- --test-threads=1
cargo test -p filter-repo-rs --test architecture --test rewrite_golden --test preview --test finalize_failures -- --test-threads=1
```

The in-memory tests exercise the same application and stream processor as
production. The golden test uses a fixed history captured on v1.1.0. See the
[testing policy](../TESTING.md) for the complete CI sequence.
