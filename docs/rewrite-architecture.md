# Filter, Analyze and Detect boundaries

The library supports `run(&Options)` and one-shot `run_plan(ValidatedRewritePlan)`.
Both use the same rewrite engine as the CLI. Analyze and Detect have separate
read-only report APIs. The workspace has two packages with a one-way
dependency from `filter-repo-rs` to `filter-repo-core`.

| Package | Responsibilities |
| --- | --- |
| [filter-repo-core](../filter-repo-core/src/lib.rs) | Rewrite plans and policies, stream processing, publication order, analysis, detection, errors and port contracts |
| [filter-repo-rs](../filter-repo-rs/src/lib.rs) | CLI and library compatibility, options, preflight, Git processes, file access, previews and reports |

The core exposes the types needed by the adapters. Stream parsing, intermediate
ref changes, mark resolution and publication internals are private.

## Executable library contract

1. `Options::validated_rewrite_plan()` accepts filter mode only. It checks
   options, normalizes selectors, applies the supplied Git capabilities and
   compiles user rules. It never invokes Git or creates repository artifacts.
   It uses `OversizePolicy::Delete`, as does `run(&Options)`. The explicit
   `validated_rewrite_plan_with_oversize_policy` method binds the chosen
   policy before loading rules. `KeepLastSmallBlob` needs a size limit and
   is invalid for sensitive rewrites, including previews.
2. The [public plan](../filter-repo-rs/src/plan.rs) pairs an immutable core
   plan with private execution inputs. [Plan preparation](../filter-repo-rs/src/plan/prepare.rs)
   borrows rule paths only while compiling the policies and building the
   blob ID index. It retains the supplied Git capabilities, preflight policy
   and absolute source, target and debug stream locations. Relative backup
   destinations resolve from the bound source. The original spelling of
   `.` determines sensitive-mode eligibility before resolving paths.
3. `run_plan` consumes that value and accepts no second set of options.
   Read-only policy access is available through `as_plan()`. Extracting
   policies with `into_inner()` discards the bindings. A raw core plan cannot
   be supplied to the Git execution API.
4. At execution the adapter checks the environment, repository, selected
   revisions, object formats, HEAD and worktree according to the safety policy.
   Git history, a debug history override and the repository's prior commit map
   remain live inputs. Validation does not acquire a repository lock.
5. On success the façade moves the core maps, statistics, summary, warnings
   and optional preview into `RewriteResult` and attaches the verified bundle
   path as a native `PathBuf`. No second map index or history buffer is built.
   In the API, a pruned commit has no replacement. The on-disk map encodes
   that value as an all-zero ID of the correct width.

Library calls run silently, including when `debug_mode` is set. A previous-run
marker requiring confirmation stops a write. The CLI may prompt on a terminal.
Only the binary selects terminal presentation through `run_cli`. A library
call can still write requested files and perform a real rewrite, including
remote and cleanup operations. The compatibility function `run(&Options)`
constructs a fresh plan per rewrite and discards the result.

## Who owns what

- `analysis::generate_report` and `detect::generate_report` are library-safe
  read-only use cases. The `run` functions additionally write requested reports
  or a private secret-redaction draft.
- `report.json` has top-level `schema_version: 1`. Its `statistics.refs_rewritten`
  field counts entries in `ref-map`, meaning reference-name mappings. A HEAD
  retarget caused only by path or commit changes is not a reference rename.
- `RewriteWarning::code()` supplies the stable codes used by both the API and
  `report.json`. Warnings include scope, blob tags, signature handling, raw
  dumps, fallback sizing and path compatibility. They exclude matched content,
  paths and Git command diagnostics. Summary samples can include file names.
- `FilterRepoError::application_stage()` retains the operation when a rewrite
  fails, including when publication adds recovery instructions. A transparent
  raw OS error keeps its numeric code and returns no stage. The selector
  preview JSON continues to use the broader `arguments`, `preflight` and
  `preview` stages.
- The CLI resolver selects standard cleanup for a full in-place rewrite when no
  cleanup flag is supplied. Direct library construction with
  `Options::default()` keeps cleanup disabled until the caller sets
  `cleanup` explicitly, avoiding an implicit reflog expiration or GC.
- `rewrite.rs` constructs the stream transport settings from the bound plan
  and assembles the repository, preflight checks and stream adapters.
  `application::run_with_context` sequences repository operations through
  `RewriteRepository`. It emits notices immediately and passes the plan and
  scope warnings to the stream callback after preparation succeeds.
- `RewriteContext::execute` opens optional dumps and a rewrite session, runs the
  engine, checks completion and merges the warnings before `finalize::publish`
  stages any reports. The core also retains `application::run` for custom
  callbacks and `application::execute` for standalone streams.
- `ports.rs` defines the repository and stream interfaces and the
  `RewriteEvent` callback. `rewrite_output.rs` formats backup, remote,
  dump, blob lookup, tag removal, path compatibility and success messages.
  `signatures.rs` drains the exporter's diagnostics into a bounded per-run
  collection. The engine merges these warnings before publication and sends
  presentation events to the configured sink. `preview.rs` renders the same
  selector counts returned by the library.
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

### Publication responsibilities

| Boundary | Responsibilities |
| --- | --- |
| [Core publication](../filter-repo-core/src/finalize.rs) | Resolve marks, plan ref updates, order checks and writes, and attach error stages. |
| [Git refs](../filter-repo-rs/src/git_refs.rs) and [import](../filter-repo-rs/src/import.rs) | Read refs, aliases and HEAD, validate the proposed snapshot, and submit guarded ref batches. Metadata repair uses the same batch builder in the private import. |
| [Publication guard](../filter-repo-rs/src/publication.rs) | Let the importer request a worktree recheck, claim publication, restore a marker on a proven rollback and pass the verified snapshot to the repository. The importer treats the saved marker as opaque. |
| [Recovery journal](../filter-repo-rs/src/artifacts/publication.rs) | Claim the recovery file exclusively, save and restore the old marker, record the failed stage and retire the claim. Git observations come from the caller. |
| [Artifacts](../filter-repo-rs/src/artifacts.rs) | Manage private files, maps, marks, dumps and archival. [Import mark decoding](../filter-repo-rs/src/import_marks.rs) is shared with metadata repair. |
| [Report files](../filter-repo-rs/src/report_files.rs) and [rendering](../filter-repo-rs/src/reports.rs) | Select and stage requested outputs, supply the timestamp and send notices after publication. Renderers receive data and a writer. |
| [Git cleanup](../filter-repo-rs/src/git_cleanup.rs) | Check index and config locks, reset or recover the checkout, remove origin and clean up Git objects according to policy. |

## Arguments and configuration

`Options` preserves the public field set of 1.2.0 so exhaustive initializers
and patterns keep compiling. The binary uses `opts::parse_args_with_policy`
to carry the size policy alongside `Options` until plan validation. The
original `opts::parse_args` still returns `Options` or a public
`FilterRepoError`. It rejects `--keep-last-small-blob` before configuration
or Git access because its return type cannot carry that choice.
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
Selector and rename inputs use the same byte-level path normalization. A
leading separator, drive prefix, NUL, dot segment or identical normalized
rename pair fails before any repository writes. Regex syntax and raw tree paths bypass
selector normalization.
Specific revisions in `Options.refs` imply partial mode. The default
`["--all"]` remains a full rewrite unless `partial` is set. The parser records
an explicit `--refs --all` by setting `partial`.

## Repository preflight

Filter passes the resolved safety policy and repository inputs to `sanity::check`.
The standalone `sanity::preflight(&Options)` entry point constructs the same
`PreflightPlan` without requiring a complete rewrite request.
`sanity/inputs.rs` binds the original locations and safety flags.
`sanity/preflight.rs` only needs a repository port and a callback for check
events. `sanity/repository.rs` implements the port. Its default callbacks
discard observations and decline requests for confirmation. The terminal
entry point connects the old-run prompt in `preflight_output.rs` and the
diagnostic renderer in `sanity/debug.rs`. Observations carry counts, flags,
the repository path and command status without remote URLs, ref names or
command output. The public `SanityCheckContext` remains available to callers.
The adapter moves its ref map into a `RepositorySnapshot` for the pure rules
in `sanity/checks.rs`, leaving out the path and remote URL.

- `--force` skips freshness checks. It still runs the rewrite-specific
  checks for repository isolation, ambiguous outputs and safe publication.
- Preview validates the previous-run marker without prompting, checks
  sensitive options and verifies the target. It stops before worktree checks.
- Non-bare rewrites check the worktree before scanning refs or reflogs and
  recheck it after the scan and again before publishing a reset. Bare repositories still validate refs, packing,
  remotes, stash and worktree count.
- A failed query cannot establish a clean state. Untracked filenames are
  NUL-delimited. A quiet missing stash or missing config key is expected.
  Command failures and malformed required records stop preflight.
- The preflight executor checks for child exit at short intervals, starting
  at 1 ms. It backs off to at most 50 ms and limits each sleep to the
  remaining timeout. The executor still drains both pipes, reaps timed-out
  children and runs all repository checks at their original points.

## Rewrite order and failure boundary

1. Validate the Git environment, preflight, object formats, blob ID width and
   export settings. Capture target refs, symbolic aliases and HEAD before
   backup or network access. Reject shallow or grafted history, promisor
   packs and separate worktrees sharing the same repository on writes.
2. Resolve positive named revisions. Check rename destinations against all
   refs, including unselected ones. A requested backup saves the complete
   local ancestry of those names. Validate the bundle header, original ref
   IDs and compressed pack before publishing without overwriting any file.
3. Full sensitive rewrites may fetch origin into an isolated bare repository.
   Local and fetched tips must agree or admit a fast-forward. Full rewrites
   stage tracking refs as local branches without changing the source.
   Partial runs never fetch or migrate. Preview skips backup and source staging.
4. `inventory.rs` checks the effective source refs and peels tag targets in
   batches. Selected Notes refs stop the run because their paths encode
   original IDs. An explicit scope excluding them preserves the original
   associations. `import.rs` creates a second private bare repository under the
   target artifact directory. Both staging repositories read existing objects
   via one-way alternates. Fast-import can only update its private refs.
   Preview opens no importer.
5. Run the stream once, finish both processes and publish through the ports.
   Write `already_ran` only after all requested steps succeed. A failure after
   the ref transaction can leave the worktree or reports out of sync. Stop
   automation and inspect the clone before retrying.

## Policy inputs and ordering

The [rule loader](../filter-repo-rs/src/rules.rs) compiles message, blob and
identity rules at plan construction. The first non-comment blob ID fixes
the width of the list. Reject malformed or mixed IDs without echoing the
rule. More than 10,000 distinct IDs use a private temporary index until
the plan is consumed or dropped. Verify the width against the source
repository before creating a backup or fetching refs.

The [map adapter](../filter-repo-rs/src/artifacts/maps.rs) snapshots the
previous commit map at execution and keeps it separate from live marks. For maps of
1 MiB or more the adapter reads the entire file into a private temporary
snapshot before writes. The stream builds the prior index only if a
candidate survives replacement and decimal-counter filtering. This trades
temporary disk space for lower memory on reference-free runs. The stream
indexes the original commit pairs lazily by their first 16 bits and compares
the full requested prefix within each bucket. Its cached resolutions apply
only to the current import. The original file-based constructors live in
`filter-repo-rs`. Core policies accept bytes or readers.

- Commit and annotated tag messages use the same `MessagePolicy`. Literal
  replacements precede regex replacements and short-hash remapping. A full
  ID wins over an abbreviated match. Ambiguous prefixes are left alone.
  Start tracking even without a previous map. Follow a previous mapping into
  the current import when its destination has already been exported. Check
  abbreviations of at least seven digits against the source using one lazy
  `git cat-file --batch-check` process and an 8,192-entry cache. This catches
  collisions with objects exported later. Only a historical mapping may
  resolve an abbreviation missing from the source. Bare decimal counters
  require an explicit commit cue or the matching full ID. Numeric cues
  include Git commit URLs, quoted commit references, revision ranges with
  a non-decimal hex peer and dated titles such as `--pretty=reference` output.
  An undated parenthetical title can identify a reference if its words
  match the source subject. Store only first lines up to 512 bytes for IDs
  beginning with seven digits. The title check ignores whitespace and a
  trailing period. Phrases such as `introduced by` exclude date-shaped numbers.
  Forward references
  may remain unchanged. Query the live importer only for a matching mark,
  before framing the message or tag.
  Preserve the byte ranges and target marks of live references, including
  cached lookups, so a later metadata correction can repair exactly those
  ranges. LF and CRLF delimit rules. Sensitive runs accept a leading UTF-8
  BOM and reject UTF-16 and UTF-32 byte order marks.
- `ObjectFormat` recognizes SHA-1 and SHA-256. ID lists use the source's
  full width. Large sorted ID tables spill to a private file. A two-byte
  prefix index bounds the search without approximating matches.
- `BlobPolicy` checks the original size and excluded ID before replacements.
  The stream selects and rewrites the destination once. A suppressed update
  emits a deletion by default. With `keep_last_small_blob`, a size-only
  exclusion leaves the first-parent entry unchanged. A range must still
  project and check that entry. An explicit ID exclusion always deletes it.
  Both repository and stream entry points reject this fallback in sensitive
  mode or without a size limit. An excluded inline change consumes its
  payload without emitting it. Gitlinks skip blob lookup.
  In-place path and metadata changes can reuse object IDs. Separate targets
  and fetched sources transfer payloads. Raw dumps retain replayable contents.
  In-place reports count distinct binary blob IDs before path filtering,
  including annotated targets and excluding gitlinks. Explicit ID-only
  exports and ID-based size and strip filters retain their zero payload count.
  The adapter primes fast-import's alternate
  lookup before data transfer to avoid repacking unchanged objects.
- Above 8 MiB, a single nonempty literal with an equal byte-length replacement
  streams directly to the importer and optional filtered dump. The original
  data length stays valid. Size and ID exclusions run first. The payload
  reader still checks for truncation and mirrors only the consumed bytes.
  A 64 KiB buffer retains at most the unmatched suffix needed to complete a
  match across reads. Patterns longer than half the buffer use the streaming
  matcher directly, preserving the same output length without a spool.
  Generated overlap redactions, cascades and variable-length literal
  replacements use private spools with a per-pass limit of the larger of 500 MiB or
  four times the input length. When an Aho-Corasick index is available, each
  pass observes its output to find the next matching rule in file order,
  including newly formed matches spanning writes. After 1,024 dense hits,
  resume ordinary ordered passes at the next remaining rule. Patterns of
  1 KiB or more use a contiguous NFA to avoid long DFA build times.
  The mutable public compatibility API checks its current rule keys before
  using a cached index and respects replacement changes. A generated detection
  draft uses `redact-overlaps-v1` to merge overlapping regions in a single
  pass. Arbitrary ordered rules keep their cascading behavior. Regex and
  glob replacements, inline data and messages retain the 500 MiB buffer
  limit. Dropped blobs are fully consumed.
- Path selection runs once for both filtering and preview counts. The stream
  borrows unquoted source paths and can reuse unchanged records after selection.
  Quoted paths, CRLF records, explicit renames and Windows paths still go through
  encoding. Samples use decoded source names before renaming. A copy or rename
  counts once even if both paths match.
- `path_guard.rs` in core checks ownership on the actual first-parent tree.
  A reversible log and a bounded set of recent tips avoid copying all paths
  per commit. The Git adapter supplies paths, modes and IDs of external
  range parents. Project their unchanged paths exactly once at each boundary
  and honor explicit changes in that commit. Preserve unmodified Unix path
  bytes and quote them only when emitting a Git command. Include Windows
  compatibility events for untouched inherited entries. For replacement rules,
  deduplicate inherited blob IDs and check moved files, or all retained files
  in sensitive mode, via a checked batch reader. A match stops before
  publication and requires including the parent history. A gitlink move
  or a selector splitting it from `.gitmodules` is rejected before ref
  publication. User edits to the configuration text still require review.
- `tagged_blobs.rs` reconciles direct blob targets omitted by Git. Selected
  light and annotated tags on discarded blobs are retired in the same batch.
  A replacement uses the new blob mark. Hidden nested annotations never
  introduce extra refs. Unsupported tree targets abort the operation. If
  a path filter encounters content pinned by a selected tag, ordinary runs
  warn and sensitive runs require proof that the original is no longer
  reachable. An ID rule can explicitly retire all selected tags on that blob.
- The size adapter uses a sorted binary index of up to 30 MiB. Misses
  use one persistent `git cat-file` process with a separate 8,192-entry
  cache. If prefetch fails, its
  partial cache is discarded. The size batch must finish successfully before
  the stream forwards `done`. A failed required lookup aborts publication.
- `IdentityPolicy` applies mailmap exclusively when configured. Otherwise
  email rewriting precedes author or committer rewriting. Dates apply last.
- `Commit` resolves parent aliases and drops duplicate marks before
  `CommitPolicy` decides whether an empty or degenerate merge survives.
  The stream represents consecutive emitted marks starting at 1 with one
  counter. Marks beyond a gap use a sparse set, so skipped objects stay
  absent and a single large mark does not size the index.
  Automatic pruning preserves originally empty commits. A tag reset without
  a parent clears importer state before the next independent root.
  Path selection and skipped oversized updates can leave a side pointing
  to an ancestor of the first parent. A run-length index of the original
  graph checks that this redundancy arose during pruning. Collapse an empty
  merge only if every side is covered. Keep the merge on incomplete graph
  evidence, including external range parents. Pure renames skip this index.
  `RefPolicy` uses byte prefixes for commit, reset and annotated-tag names.

## Post-import order

The stream stores original commit IDs together in `CommitRecords`. Each row
records an end offset and an optional import mark. This preserves export order
and the bytes of every ID, including pruned commits. The same storage backs
live message lookups, metadata validation and the returned `CommitMap`.
The Git adapter borrows these records through
`HistorySource::validate_commit_records`. Existing adapters that implement
only `validate_commits` receive a temporary copy in the original slice format.
Override the borrowed method to avoid this copy on long histories.

Before publication, read all original commit headers and messages with one
buffered `git cat-file` process. Check exact lengths and IDs in export order,
including pruned commits. Check the headers and payloads of selected
annotations as well. NUL bytes and unsupported headers stop publication.
Signature and `mergetag` removal emits a warning. Surviving single-line
`change-id` headers are restored in the private import using marked tags.
Accept one value after the committer with 1–245 non-space ASCII graphic bytes.
Record ordered parent marks after pruning, raw external edges, aliases,
message byte ranges, nested annotation targets and private tips. During
repair, validate each link against the staged bytes and translate by mark.
Independent commits can share a temporary Git object. A raw external parent
keeps its ID even if a mark points to that exact object. Inconsistent links
stop publication. Git checks the corrected SHA-1 or SHA-256 pack with
`index-pack --strict`.
Raw debug streams precede these corrections. Once validation and any repair
finish, the engine releases the parent and message links before loading the
final target marks.

1. Read only the new private marks file. Validate widths, uniqueness and
   required marks. The compact commit map shares this index. Pruned commits
   map to the zero ID of the correct width.
2. Compare imported refs and explicit mark-based updates to the selected
   inventory before merging untouched target refs. For 128 or more refs,
   private imports resolve eligible branch and lightweight tag tips from
   the final mark for each name. Keep an actual imported tip and all
   annotations. Explicit resets take precedence. Disable this optimization
   for replayable dumps and external streams. Call `Cleanup::check_locks`,
   `ArtifactStore::prepare_publication` and `ReportSink::stage_reports` in
   order. A failure in any of them stops at `Stage::PreparePublication`
   before the live ref transaction. The file adapters validate destinations
   and stage the maps and requested reports privately. Previews skip all
   three hooks and render requested reports under the preview directory.
3. Check reachable objects for sensitive rewrites and blob exclusions.
   Include the requested ID list even if the stream contains no matching
   modification. With a range, size limit and replacements, check excluded
   parent history separately so new replacement bytes may grow. Recheck
   proposed checkout paths against ignored and untracked files, including
   new backups. Case-insensitive comparisons use full Unicode folding and
   account for normalization. Recheck target refs and HEAD.
4. Make the required objects available in the target. Recheck the object
   directory before linking each staged file. If concurrent Git maintenance
   removes an empty two-hex-digit directory, verify the source and object
   store, recreate that one directory and retry once. Missing source
   objects, linked directories or unresolved failures stop publication.
   Publish packs before their indexes. Submit all direct
   ref edits, including tracking-ref retirement, in one `update-ref --stdin`
   transaction with expected old IDs. First claim `recovery.json` exclusively
   with the original and proposed refs and HEAD, then move any prior success
   marker to private staging. Update symbolic HEAD separately when necessary.
   If that command fails, attempt to restore the original refs and aliases.
   Restore the staged marker with its original timestamp only after verifying
   the aborted transaction left the original state intact. Never overwrite a
   concurrent marker. Read back refs and HEAD after checkout.
5. Reset the worktree when requested. Publish marks, maps and reports only
   after a successful checkout. Move obsolete regular optional reports and
   ref maps into private `previous-*` directories. Remove origin only
   for full, non-sensitive, in-place rewrites. The CLI enables automatic
   reflog expiration and GC only for full in-place runs. Explicit
   `--cleanup=none` disables both. Neither the whole operation nor the set
   of individual artifact renames is a single atomic filesystem transaction.
6. Check refs and HEAD before removing origin and around irreversible
   cleanup steps. Recheck required object exclusions in the published
   repository, verify the final refs and HEAD and check the snapshot again
   inside `AlreadyRanChecker::mark_if_unchanged` after preparing the new
   timestamp. Drift stops the rewrite and preserves the
   recovery record. Publish the success timestamp and remove the recovery
   record. A pending record takes precedence over a timestamp.

Fast-export and fast-import use a 32 MiB pack window and a 192 MiB mapping
budget when the caller has configured neither setting. GC additionally
defaults to at most four threads and a 32 MiB delta search window per thread.
These defaults only affect the Git child processes. Configured values take
precedence. Total process memory still depends on the repository and Git.

## Failure and preview semantics

Ref and mark validation returns `DomainError`. The application distinguishes
those errors from stream failures and `AdapterError` values with a typed
operation stage. The public façade converts `ApplicationError` back to
`FilterRepoError::Io`, retaining the I/O kind and existing diagnostic.
Repository preparation uses `Stage::Prepare`, stream processing uses
`Stage::Stream`, and mark and ref failures identify their corresponding
publication steps. Transparent raw OS errors retain their numeric code.
Preflight failures remain `FilterRepoError::Sanity`. Their structured fields
and error sources live in `preflight_error.rs`. Human-readable guidance and
color choices live in `preflight_output.rs`.

Validate rule files, debug permissions and export capabilities before opening
any dump file. Only `--dump-streams` enables raw dumps. A preview has no
importer. It returns empty maps and zero rewritten refs and only runs the
report stage in the preview directory. It leaves the real rewrite's maps,
marks and success marker untouched. Version 1 counts
exported path changes only. The optional top-level `inherited_path_changes`
counts additional inherited entries moved or removed at range boundaries
and is omitted at zero. A `no_match` result does not guarantee an unchanged tree.
Check the exit code, schema and scope first. `status` reflects `counts.matched`
before inversion. A data-only history can match every change and have
`counts.selected = 0` after inversion.

Real Git exports must end with `done`. Emit pending lightweight commit tag
resets first. A test stream without the done feature can end at EOF. Flush the
original dump, finish the session, then flush the filtered dump. A broken
import pipe is reported by the session so the importer exit status takes
precedence over a stopped exporter. A parser or I/O error drops the unfinished
session, which stops and reaps the children. Failure stops later stages.

The Git adapter drains write diagnostics concurrently in bounded records.
It recognizes specific Git disk-full messages only on failure and returns
`StorageFull` with the operation and status. Other failures keep their usual
status. Raw stderr never enters this diagnostic or the preview JSON.
After the child exits, a descendant holding the pipe open can delay
diagnosis by at most one second. Retry guidance belongs to the CLI.
When a live mark lookup fails, allow up to 100 ms for Git to produce an
exit status. If it is still running, retain the original protocol error and
let the session guard stop the child.

Preview and analysis reports use private files in the destination directory.
Finish writing and syncing every requested report before publishing the first.
Each rename is atomic. An error during publication can leave different
generations of complete reports, so consumers must check the exit status.

If checkout fails and the proposed snapshot still matches, reverse the ref
transaction with expected IDs and restore the original symbolic HEAD. For
a guarded, non-forced checkout, verify the original index before asking
`checkout-index` to recreate missing files without overwriting existing
ones. Never repeat a forced reset during recovery. A concurrent change,
crash or later failure can leave partial state. Check the exit status and
inspect the private `recovery.json` record, `git show-ref --head` and
`git status` before attempting recovery. The record can outlive the original
objects after pruning, so retain a separate verified backup.

## Analyze and Detect

`analysis.rs` and `detect.rs` keep the existing entry points and assemble the
readers, plans and presenters. Neither use case goes through the rewrite
session. `inspection.rs` defines their shared read-only contracts.

- `analyze::run` takes an `AnalyzePlan`, a `RepositoryReader` and a progress
  callback. It computes reachable metrics, collects commit and tree statistics
  in one pass, and returns an `AnalysisReport`. Physical storage and checkout
  counts stay separate from reachable totals. Tied objects use their ID as
  a tie-breaker, and equally ranked paths use lexical order.
- `RepositoryReader::visit_history` defaults to the in-memory inventory.
  The Git adapter deduplicates full binary IDs and keeps ordered requests in
  anonymous files. It releases the ID index before the metadata pass, selects
  commits and trees, and reuses one payload buffer. Top lists keep only
  ranked entries. Per-path version counts still scale with distinct paths.
- Analysis and detection use the same private catalog. Each record begins
  with a byte width and a full 20- or 32-byte object ID. Only the remaining
  metadata uses line delimiters. The adapter checks the record count and
  generates Git's textual ID list just before each query, so the metadata
  and payload input lists never coexist. It rereads the catalog in order to
  verify every reply. Analysis tolerates explicit missing records. Detection
  rejects them and leaves any existing draft untouched.
- `analysis::generate_report` reads the repository without rendering progress
  or publishing files. `analysis::run` can write reports in the target repository's
  metadata directory. The CLI also presents progress, tables or JSON.
- `scanner::scan` takes an `ObjectReader` and compiled `DetectPlan`. It scans
  blob bytes and commit and tag messages in batches of up to 256 payloads
  or 8 MiB, processing a larger payload on its own. Anonymous files hold
  object IDs and paths between the three streaming Git queries. Incomplete
  input, an object over the configured budget, invalid captures and match
  limit overruns stop detection without publishing a draft. The budget
  defaults to 128 MiB per reachable blob, commit or tag, including headers.
  `FRRS_DETECT_MAX_OBJECT_SIZE` accepts positive bytes or a K, M or G suffix.
  For large objects, built-in patterns can use 1 MiB reads split only at
  safe boundaries. A custom regex or an unsplittable payload can still
  require a whole-object buffer. Scan scope always covers all reachable
  local history. Reject conflicting selectors before writing. Check complete
  assignment values against the 4,096-byte limit. A custom expression with a
  capture group must return a nonempty first group on every match. Otherwise
  use the nonempty full match. The internal `DetectionReport` preserves the
  first object per value and the earliest applicable rule within that object,
  even across chunks. Sort results by value.
  Detection through the CLI or `detect::run` writes a draft in the source
  repository, including in dry-run mode. It refuses existing files,
  links and tracked output paths, even if the tracked file was deleted locally.
- `git_reader.rs` accepts full SHA-1 and SHA-256 IDs for both use cases.
  Each batch row must match the requested ID. An explicit `missing` record
  consumes one response for analysis and aborts detection. Truncated,
  mismatched or malformed rows fail before
  the presenter can publish partial results. On premature EOF, wait for
  Git and join the writer. An unsuccessful Git exit takes precedence.
  With a successful exit, report the short response before a secondary
  broken input pipe. A complete response still requires a successful write.
  `git_inspect.rs` supplies ref names, disk usage and checkout entries.

## Compatibility and packaging

The façade re-exports paths, analysis types and the original commit and
file change helpers. Local wrappers preserve the inherent file constructors
for author, mailmap, literal, regex and short-hash rules. The façade owns
the public `pairs` and `rules` fields so existing callers can construct,
edit or move those fields. The core owns rule parsing and matching.
`filter-repo-core/tests/architecture.rs` checks every Rust module in the
engine for dependencies on adapters, processes, files and terminal output.
`filter-repo-rs/tests/architecture.rs` walks the adapter sources and checks
production tokens for forbidden dependencies. It also checks the specific
plan, preflight, Git, recovery and reporting boundaries described above.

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
cargo test --locked -p filter-repo-rs --test library_compat --test run_plan --test object_format -- --test-threads=1
cargo test --workspace --locked --doc
cargo test -p filter-repo-rs --lib -- backup::tests migrate::tests pipes::tests git_objects::tests
cargo test -p filter-repo-rs --test backup --test sensitive --test paths_refs_integration -- --test-threads=1
cargo test -p filter-repo-core --lib rewrite_tests
cargo test -p filter-repo-rs --lib git_session
cargo test -p filter-repo-rs --lib -- artifacts:: import_marks::tests git_refs::tests git_cleanup::tests import::tests rewrite::tests
cargo test -p filter-repo-rs --lib -- report_files::tests reports::tests
cargo test -p filter-repo-rs --lib -- inspection_tests git_reader::tests git_inspect::tests
cargo test -p filter-repo-rs --test analyze --test detect_secrets -- --test-threads=1
cargo test -p filter-repo-rs --test history_integrity --test nested_tags --test ref_safety --test path_safety --test object_reachability --test large_payload --test signature_policy -- --test-threads=1
cargo test -p filter-repo-rs --test architecture --test rewrite_golden --test preview --test finalize_failures -- --test-threads=1
cargo test -p filter-repo-rs --test metadata_integrity --test range_paths --test rule_preparation -- --test-threads=1
```

The in-memory tests exercise the same application and stream processor as
production. The golden test uses a fixed history captured on v1.1.0. See the
[testing policy](../TESTING.md) for the complete CI sequence.
