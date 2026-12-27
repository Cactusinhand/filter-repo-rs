# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.3.1] - 2026-12-27

This patch reduces peak memory on large histories, fixes file samples in rewrite reports and avoids stalls on complex path globs. It pairs `filter-repo-rs` 1.3.1 with `filter-repo-core` 0.2.1.

### Changed

- Share source commit ID storage across message lookups, metadata validation and the final commit map to reduce peak memory on long histories. Custom core adapters can borrow the same records through `HistorySource::validate_commit_records`.
- Track consecutive Git marks without one hash table entry per object. Missing marks remain distinct from emitted ones.
- Reuse a path selector's result for preview counts and filtering. Ordinary file changes borrow the input bytes, and chained renames reuse the path buffer.
- Reduce memory during ID-only history transfers and Git garbage collection by using a 32 MiB delta base cache when no explicit delta base or packed Git read limits are configured.
- Require the Linux release executable to pass the million-commit and upstream Git history checks before publishing a GitHub Release.

### Fixed

- Report original filenames without fast-export quoting or record terminators. Text reports escape control characters. Size and ID exclusions now produce consistent counts and samples with or without exported blob contents.
- Avoid exponential retries and stack exhaustion in `--path-glob` while preserving byte matching and the optional slash after `**`.

### Verification and installation

- The [history verifier](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.3.1/scripts/README_PERF.md#compare-two-builds) accepts `--baseline` to compare two builds in alternating order and check their output fingerprints.
- Install with `cargo install filter-repo-rs --version '=1.3.1' --locked` or verify the downloaded archive against `SHA256SUMS`. Use the matching snapshot script.

[English guide](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.3.1/README.md) · [中文指南](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.3.1/README.zh-CN.md) · [Compare changes](https://github.com/Cactusinhand/filter-repo-rs/compare/v1.3.0...v1.3.1)

## [1.3.0] - 2026-12-26

Rust callers can validate a rewrite, inspect its scope and execute it once without parsing terminal output. The CLI keeps its interactive workflow.

### Added

- Rust callers can execute a single validated plan with `run_plan` and inspect commit and ref maps, statistics, preview counts, warnings and the actual backup path.
- Rewrite warnings expose stable codes in Rust and JSON, including signature handling, stream dumps, blob sizing fallback and path compatibility.
- `detect::generate_report` returns structured findings without creating a detection draft. Treat the returned values as sensitive.
- `FilterRepoError::application_stage()` identifies the failed operation when available, including after a partial rewrite.
- Use `--keep-last-small-blob` with `--max-blob-size` to skip oversized updates and keep the rewritten first parent's version. Default deletion and explicit ID exclusions are unchanged. Sensitive rewrites and previews reject the fallback.
- Reports include `summary.oversize_updates_skipped` when applicable. Rust callers can opt in per plan with `opts.validated_rewrite_plan_with_oversize_policy(OversizePolicy::KeepLastSmallBlob)`.

### Changed

- Library calls no longer print progress, previews or Git warnings, or request confirmation. Explicit reports and detection drafts are still written. CLI output and interactive confirmation remain available in the binary.
- Plan validation reads replacement and identity rules and blob ID lists once. Execution checks the live repository and object format before backup or ref changes.
- The CLI and library use `filter-repo-core` 0.2.0. Direct core consumers should review the new warning and event variants and the new `Preview.matched` and `StreamSummary.oversize_updates_skipped` fields.
- In-place reports can count distinct source blobs without exporting their contents. Analysis uses private temporary files and compact object IDs to reduce peak memory.
- Reduce temporary disk use for analysis and detection by storing full binary object IDs and creating the textual request list only for the active Git batch.
- Short preflight queries can finish without a fixed 50 ms polling delay. Repository checks and timeouts remain in place.
- Large blobs with a single equal-width literal replacement stream without a full temporary copy. Cascades, generated overlap redactions and variable-length replacements keep their existing processing order.

### Fixed

- The CLI and library now normalize path selectors and rename prefixes consistently, preserve non-UTF-8 path bytes and reject invalid or identical normalized rename pairs.
- Sensitive scope warnings reach the JSON report before it is written. Recovery instructions retain the original failure stage.
- The POSIX snapshot example isolates configuration for both commands and restores the latest tracked `data/` tree even when no other files remain.
- Local cross-build scripts fail if any requested artifact is missing or fails to copy. The Bash verifier checks native binaries with `--help` and rejects empty output directories and missing executable permissions.
- Report recognized disk-full failures during Git writes, including isolated repository creation and fast-import. Keep raw Git diagnostics private and advise checking refs and recovery state before retrying.
- Preserve a failed fast-import exit status when a live commit ID lookup encounters a closed pipe.
- Preserve existing preview and analysis reports when preparing new output fails, including when the destination volume runs out of space.
- Collapse empty merges whose filtered side branches now point into the first parent's history. Preserve independent history, explicit keep modes and merge changes.
- Update unambiguous numeric commit citations in commit and annotated tag messages, including commit links and quoted IDs.
- Reject truncated analysis inventories and unexpected trailing Git batch responses before publishing a report.
- Preserve the incomplete `git cat-file` response diagnostic when an early exit also breaks the input pipe.
- Recheck object directories during import and recover once if Git maintenance removes an empty loose-object directory. Missing staged objects and redirected directories still stop publication.

### Upgrade notes

- Install with `cargo install filter-repo-rs --version '=1.3.0' --locked` or verify the downloaded archive against `SHA256SUMS`. Use the matching snapshot script.
- Local builds using `scripts/build-cross.sh` require `rsync` on Linux or macOS.
- `Options` keeps its 1.2.0 fields, including support for exhaustive struct literals. `opts::parse_args()` returns the same type and rejects the new fallback flag. Use `opts::parse_args_with_policy()` to receive both the options and the policy.
- `run(&Options)` retains its signature and builds a fresh plan for each rewrite. Use `run_plan` to consume a previously validated plan and inspect warnings. Library writes that require confirmation return an error.
- Use an independent clone and verify your backup. An ordinary full in-place rewrite can remove `origin`. The CLI enables standard cleanup by default for that scope. Library callers choose cleanup explicitly.

[English guide](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.3.0/README.md) · [中文指南](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.3.0/README.zh-CN.md) · [Compare changes](https://github.com/Cactusinhand/filter-repo-rs/compare/v1.2.0...v1.3.0)

## [1.2.0] - 2026-12-18

This release protects inherited files, merge parents and tag targets during history rewrites. It also checks the published repository before reporting success and stops incomplete secret scans.

### Added

- Range previews include `inherited_path_changes` when the selected tree inherits files that move or disappear without an exported change. Existing status and count definitions are unchanged.
- Set `FRRS_DETECT_MAX_OBJECT_SIZE` to adjust the default 128 MiB limit per scanned object. A scan that exceeds the limit stops without writing a new draft.
- Record original and proposed refs and HEAD in `filter-repo/recovery.json` during publication. A pending record blocks further rewrites, including with `--force`.

### Changed

- The CLI and Rust library now use `filter-repo-core` 0.1.0 for rewrite policies, analysis and detection. The `filter_repo_rs::run(&Options)` entry point is unchanged.

### Fixed

- Pass canonical Windows paths to Git in a form it accepts for backup verification and isolated fetches. Respect the separate case-folding and Unicode normalization settings for refs.
- Preflight stops when required Git checks fail or their responses are malformed. It preserves whitespace-only filenames and skips worktree file checks in bare repositories.
- Relative source and target paths now resolve consistently for backups and importer marks. Rewrites use a private marks file and validate it before replacing the previous one.
- Size filtering verifies uncached objects with Git and aborts on unresolved sizes, even in quiet mode. Gitlinks are excluded from blob lookups.
- The CLI and library reject `--no-data` with `--replace-text`, including during preview.
- Filtering out a blob update removes the selected destination after renaming. Excluded paths cannot delete another path's destination.
- Detection, size filters, ID lists, commit maps and message references handle SHA-256 as well as SHA-1. Mixed source and target formats are rejected.
- External rules and export settings are checked before backups, sensitive fetches or ref migration.
- Setting `Options.refs` to specific revisions now implies partial mode, preserving `origin` and its tracking refs just as the CLI does.
- Preserve independent root commits, original empty commits under automatic pruning, and nested tag targets. Warn when Git strips signatures.
- Reject overlapping paths and refs, incomplete histories and checkout collisions. Verify selected refs, importer results, blob exclusions and output paths before publishing staged rewrites.
- Fetch full sensitive rewrites in isolation. Partial rewrites stay local. Full rewrites into a separate target preserve the source and skip automatic cleanup. Honor explicit `--cleanup=none`.
- Apply size, ID and text rules to direct blob tags. Count removed tags in reports and reject unsupported tree targets.
- Verify self-contained backup bundles and prevent overwrites. Protect detection drafts, scan binary data and commit and tag messages, and fail on incomplete scans.
- Check Unicode filename aliases before checkout to protect ignored files and backup bundles. Apply path rules to inherited files at range boundaries and verify original sizes even when replacing text.
- Reject filters that would silently change the expected scope of secret detection. Redact overlapping matches together in generated drafts, accept CRLF rules and handle rule file byte order marks in sensitive mode.
- Restore parent edges, annotation targets, messages and refs by import mark even when independent commits have identical intermediate bytes. Retain raw external parents and custom refs. Update references to earlier commits on first and repeated rewrites while preserving ambiguous short IDs and ordinary decimal counters.
- Preserve untouched Unix filenames byte for byte. Include inherited changes in Windows compatibility reports and protect skipped paths pinned by tags. Sensitive range rewrites check retained inherited files for replacement matches.
- Check complete assignment values, reject missing and empty captures and keep detection priorities independent of chunk boundaries. Honor edits to public replacement pairs, including generated drafts.
- Verify refs and HEAD after checkout and around cleanup, then recheck required exclusions in the published history. Restore the previous confirmation marker after a verified aborted ref transaction.
- Preserve supported single-line `change-id` headers. Stop before updating refs if selected Git Notes, unsupported metadata or unsafe submodule moves would lose information. Reject sensitive path removal when a selected tag still exposes the original content.
- Attempt to restore refs and HEAD after a failed checkout only when they still match the rewrite. Archive obsolete reports and ref maps under `previous-*/` and check for hard-linked outputs before updating refs.

### Performance

- Snapshot previous commit maps of 1 MiB or more in temporary storage and build the index only when a message contains a possible commit reference.
- Bound the search for the next matching literal rule on dense inputs. Avoid expensive DFA construction for rules with long repeated prefixes.
- Reuse blob IDs for eligible in-place rewrites. Stream large blob data and literal replacements. Batch ref and size checks, resolve short hashes on demand and share compact mark storage.
- Add a reproducible benchmark that checks the full commit graph, each tree and all refs, with an optional million-commit run.
- Skip unnecessary passes over large blobs while preserving ordered literal replacements. Scan large objects in chunks when the built-in patterns can split safely. Reduce Git memory use with temporary pack settings that respect explicit user configuration.

### Upgrade notes

- Install with `cargo install filter-repo-rs --version '=1.2.0' --locked` or check the downloaded archive against `SHA256SUMS`. Git is required on PATH.
- Run detection separately from filtering. Review any existing scripts that combine `--detect-secrets` with selectors or `--sensitive`. An incomplete scan exits with an error and leaves no new draft.
- Use an independent clone and retain a verified backup. If a rewrite leaves `filter-repo/recovery.json`, inspect the recorded state before retrying. The record contains metadata only.

[English guide](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.2.0/README.md) · [中文指南](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.2.0/README.zh-CN.md) · [Compare changes](https://github.com/Cactusinhand/filter-repo-rs/compare/v1.1.0...v1.2.0)

## [1.1.0] - 2026-12-13

Preview path filters in scripts before rewriting Git history. Run this in an independent clone to see how many changes on local `main` touch `data/` and how many pass the inverted filter.

```sh
filter-repo-rs --preview-json --refs refs/heads/main --path data/ --invert-paths
```

### Added

- `--preview-json` implies a dry run and emits one versioned JSON object on stdout. Both `matched` and `no_match` exit 0. Failures return `error` with a stage and a nonzero exit code. Counts measure file changes before and after inversion.
- A [POSIX shell example](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.1.0/filter-repo-rs/examples/keep-latest-data.sh) keeps only the latest tracked data snapshot on local main and verifies the root tree without pushing.

### Fixed

- Filter previews preserve the previous rewrite's maps and marker. Requested preview reports go under `.git/filter-repo/preview/`.
- Explicit `--ref` and `--refs` values replace the implicit `--all`. Repeat the flag for each revision. A missing or invalid revision fails before rewriting.
- Required Git failures stop subsequent steps and report possible partial changes. A pruned tip can retain its branch or lightweight tag through the surviving parent.
- Noninteractive jobs fail promptly when confirmation is required. Incompatible Python markers receive a diagnostic without overwriting them.

### Upgrade notes

- Raw exports now require `--dump-streams` and live in a separate `debug/` directory. Protect existing dumps, backups and detection drafts. They may still contain removed data.
- `--path` retains byte-prefix matching. Use `--path-regex '^docs/secret\.md$'` for an exact file. `--analyze-json` continues to report repository health.
- Rust callers constructing `Options` explicitly should add `preview_json` and `dump_streams` or use `..Default::default()`. The internal commit-line parser is now private.
- Download the archive for your platform and verify it against `SHA256SUMS`. Archive members are now named `filter-repo-rs` or `filter-repo-rs.exe`. Git must be available on PATH.

[English guide](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.1.0/README.md) · [中文指南](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.1.0/README.zh-CN.md) · [Compare changes](https://github.com/Cactusinhand/filter-repo-rs/compare/v1.0.5...v1.1.0)

## [1.0.5] - 2026-06-28

### 🚀 Features

- *(analyze)* Unify reachable measurement model and adaptive output

### 🐛 Bug Fixes

- *(process)* Avoid panic on retry exhaustion and stabilize large-output timeout tests
- *(opts)* Treat analyze-only flags as read-only analyze mode

### 🚜 Refactor

- *(stream)* Extract dual_write for blob payload writes

### ⚡ Performance

- *(stream)* Borrow unchanged commit identity lines
- *(message)* Skip replacement pass on clean payloads
- *(filechange)* Fast-path plain passthrough lines
- *(detect)* Prefilter default secret patterns
- *(stream)* Avoid cloning blob parser state per header line
- *(stream)* Reuse resolved target git dir for fast-import
- *(analyze)* Fold commit/tree history metrics into one cat-file pass
- *(finalize)* Derive post-update ref set instead of a second for-each-ref

### 🎨 Styling

- *(test)* Use while-let in analyze oversized parser

### 🧪 Testing

- *(alloc)* Add deterministic allocation-count probe
- *(filechange)* Cover windows passthrough gating

## [1.0.3] - 2026-04-18

### 🚀 Features

- Parallelize blob scanning in detect.rs
- Add FilterRepoError::Exit variant for explicit process termination
- Add would_change() and apply_with_change() methods to avoid clone-before-compare
- Add benchmark infrastructure with criterion
- *(error)* Add Detect variant with cause chain

### 🐛 Bug Fixes

- Replace timeout command with pure-Rust implementation
- *(backup)* Simplify redundant chrono format nesting
- *(backup)* Use numeric timestamp in bundle filename

### 🚜 Refactor

- Remove redundant code in analysis.rs
- Deduplicate expand_bytes_template and remove dead code
- Replace time crate with chrono, deduplicate mark parsing, use FilterRepoError
- Simplify MailmapRewriter to use String instead of Regex, add test for cascading rules
- Use apply_with_change() to eliminate unnecessary clones
- *(opts)* Replace process::exit() with proper error returns using FilterRepoError
- *(stream)* Extract StreamProcessor and context structs to reduce coupling
- *(stream)* Split main loop into focused helpers
- *(sanity)* Modularize checks and preflight stages
- *(detect)* Remove wasteful per-blob dedup in parallel scan
- *(stream)* Extract FilterTracker and ReportSamples sub-structs
- *(analysis)* Modularize color output and add NO_COLOR support
- *(stream,finalize)* Introduce ParseState/ResetDispatch and FinalizeContext

### 📚 Documentation

- Remove prototype docs and inline CLI guidance

### ⚡ Performance

- *(message)* Eliminate double-scan in apply_with_change
- *(gitutil)* Use adaptive polling interval for process timeout

### 🧪 Testing

- *(identity_rewrite)* Group commit_with_identity arguments into structs
- *(secrets)* Centralize fake secret fixtures

### ⚙️ Miscellaneous Tasks

- Remove unused crossbeam dependency
- Update Cargo.lock after removing crossbeam
- Clean unused regex helpers and format opts parsing
- *(message)* Clean dead code and gate test-only items with cfg(test)
- *(stream)* Remove incorrect #[allow(dead_code)] on process_blob_content
- *(sanity)* Consolidate #[cfg(test)] imports into a single block
- Modernize io::Error and panic-message hygiene
- Satisfy clippy::field_reassign_with_default and friends
- *(release)* Bump version to 1.0.3

## [1.0.2] - 2026-03-14

### 🐛 Bug Fixes

- Write report files if requested

### 💼 Other

- Bump version to 1.0.2

### ⚙️ Miscellaneous Tasks

- Format help info output
## [1.0.1] - 2026-02-21

### Fixed

- Updated README with `cargo install filter-repo-rs` installation instructions

## [1.0.0] - 2026-02-21

> **Stable Release**: The first stable release of filter-repo-rs, a fast and safe Git history rewriting tool written in Rust.

### Highlights

- **Production Ready**: After beta testing, the core functionality is now stable and ready for production use
- **Fast & Safe**: Rust implementation provides memory safety and performance
- **Feature Complete**: All core git-filter-repo features implemented
- **Cross Platform**: Supports Linux, macOS, and Windows

### Changes from 1.0.0-beta.1

- Documentation improvements with README packaging
- Version bump to stable 1.0.0

### Known Limitations

- Merge simplification still being optimized for complex topologies
- No incremental processing (`--state-branch`) yet
- `--path-compat-policy` currently applies only when running on Windows hosts

## [1.0.0-beta] - 2026-02-21

> **Beta Release**: This release marks the transition from prototype to beta. The core functionality is now feature-complete and ready for broader testing.

### Highlights

- **Secret Detection**: New `--detect-secrets` mode to scan and detect potential secrets in Git history
- **Identity Rewriting**: Full support for author/committer/email rewriting via `--mailmap` and individual rewrite files
- **Performance**: Streaming blob processing, Aho-Corasick multi-rule replacement, and parallel processing support
- **Windows Compatibility**: Configurable path compatibility policy and proper Windows path handling
- **Safety**: Comprehensive sanity checks, backup support, and dry-run capabilities

### Known Limitations

- Merge simplification still being optimized for complex topologies
- No incremental processing (`--state-branch`) yet
- `--path-compat-policy` currently applies only when running on Windows hosts

### 🚀 Features

- *(analysis)* Add stream-based git command runner
- Add --write-report-json for machine-readable output
- Add run_git_with_timeout helper for git commands
- *(analysis)* Add terminal color support with TTY detection
- *(analysis)* Group blobs by file path in analyze output
- *(analysis)* Show truncated OIDs directly in tables
- *(analysis)* Add elapsed time and rate to progress indicators
- Add author identity rewrite options
- Add --version/-V flag and bump version to 0.2.0
- *(report)* Improve JSON structure with nested sections
- Highlight git commands in error message with color
- Add timestamp modification options (--date-shift and --date-set)
- Enhance all error messages with colored highlights
- *(detect)* Add --detect-secrets mode to scan potential secrets in history
- *(detect)* Enhance secret detection with custom and LLM patterns
- *(cli)* Standardize --help output format
- *(path-compat)* Add configurable Windows path compatibility policy
- *(cli)* Add runtime stage-3 toggles for legacy flag removal

### 🐛 Bug Fixes

- Fix clippy issue
- Fix clippy issue
- Replace .expect() with proper error handling in stream.rs
- Add proper error handling for git processes in migrate.rs
- Add MAX_BLOB_SIZE constant to prevent memory exhaustion
- Replace process::exit with proper error propagation in finalize.rs
- *(core)* Guard all data blocks and relax origin cleanup failure
- Add warnings when --sensitive skips git remote/origin check
- Add warning log for blob size parsing failure in query_size_via_batch
- *(perf)* Correct dry-run test to run in-place
- *(message)* Keep replace-text byte-safe in Aho-Corasick paths
- *(stream)* Report modified blobs only when payload changes
- Make replace-text single-pass and deterministic
- *(report)* Fix counting logic and add more statistics
- *(gitutil)* Accept linked worktree git-dir structure
- *(analysis)* Stream cat-file object inventory
- *(analysis)* Avoid broken-pipe panics in progress output
- *(opts)* Return invalid-options errors for missing flag values
- *(filechange)* Parse CRLF-terminated filechange lines
- *(analyze)* Keep --analyze-json stdout machine-readable
- *(analyze)* Remove placeholder blob ids from metrics
- *(analyze)* Stream oversized commit message scanning

### 💼 Other

- Cargo fmt
- Update README
- Add rayon and crossbeam for parallel blob processing

- Add rayon and crossbeam dependencies for parallel processing
- Add process_blob_batch_parallel for parallel content replacement
- Add process_blob_content for single blob processing
- Infrastructure ready for batch blob processing optimization
- Remove unused imports and fix warnings
- Remove unused dead code
- Fix cargo clippy errors
- Update .gitignore
- Fix cargo clippy errors
- Fix cargo fmr errors
- Add mailmap docs to README
- Add Co-authored-by tip
- Fix cargo clippy issue
- Fix clippy errors

### 🚜 Refactor

- Make parse_args return Result for proper error handling
- *(analysis)* Remove dead code after streaming refactor
- *(analysis)* Clean up dead code and warnings
- *(report)* Extract add_sample helper function

### 📚 Documentation

- Add performance note to MessageReplacer::apply
- *(testing)* Add testing policy and PR checklist
- *(StripShaLookup)* Document memory optimization opportunities

### ⚡ Performance

- *(analysis)* Use streaming for blob path mapping
- *(analysis)* Use streaming for gather_max_parents
- *(analysis)* Single-pass streaming for commit history
- *(stream)* Lower STRIP_SHA_ON_DISK_THRESHOLD to 50k
- *(message)* Use Aho-Corasick for O(n) multi-rule replacement
- Add streaming blob processing for large files
- Add regex DFA size limits for better memory control
- Reduce memory clones in blob content replacement
- Lower SHA on-disk threshold to reduce memory spike

### 🎨 Styling

- *(test)* Format bdd cli scenario assertions

### 🧪 Testing

- *(common)* Retry transient git spawn failures
- *(bdd)* Add main CLI behavior scenarios
- *(coverage)* Add targeted tests for core runtime paths
- *(perf)* Add performance benchmarking scripts
- *(perf)* Add comprehensive performance testing framework
- *(config)* Update analyze output assertions
- *(identity)* Cover mailmap rewrite behavior and precedence
- *(path-compat)* Run policy coverage on all platforms
- *(rename)* Cover mixed annotated and lightweight tag rename
- *(paths)* Add path filter/rename interaction matrix cases
- *(stream)* Cover escaped quoted-path roundtrip and status notes
- *(analyze)* Lock reachable-only blob metrics semantics
- *(stream)* Make escaped path requote assertions windows-aware

### ⚙️ Miscellaneous Tasks

- Add rustfmt/clippy and fix CI YAML layout
- *(testing)* Split gates and isolate integration suites
## [0.1.2] - 2025-10-03

### 💼 Other

- Update
## [0.1.1] - 2025-10-03

### 💼 Other

- Update
## [0.1.0] - 2025-10-03

### 🚀 Features

- *(messages)* Add regex support for --replace-message
- *(build)* 跨平台构建与发布产物

### 🐛 Bug Fixes

- Fix
- Fix tests on Windows
- Correct freshly packed check logic
- Decode fast-export paths before sanitizing

### 💼 Other

- Init
- Make regex replacements always available
- Merge pull request #1 from Cactusinhand/codex/add-regex-crate-and-update-documentation

Make regex replacements always available
- Stream: stream strip id lookup
- Merge pull request #2 from Cactusinhand/codex/replace-hashset-load-with-iterator

Stream strip-blobs lookup lazily
- More tests
- Update filter-repo-rs/tests/integration.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update filter-repo-rs/tests/integration.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update filter-repo-rs/tests/integration.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update
- Merge pull request #3 from Cactusinhand/test/test

add more tests
- Drop python blob rewrite and update arch doc
- Update
- Normalize CRLF trimming indentation
- Add CI workflow to run cargo tests
- Merge pull request #5 from Cactusinhand/codex/add-github-ci-action-for-cargo-test

Add CI workflow to run cargo tests
- Add macOS and Windows to CI matrix
- Merge pull request #7 from Cactusinhand/codex/add-github-ci-action-for-windows-and-macos

Add macOS and Windows to CI matrix
- Track blob sizes by hex and binary SHA
- Merge pull request #6 from Cactusinhand/codex/fix-test-failure-on-ubuntu

Add binary SHA tracking for blob size lookup
- Merge branch 'main' into codex/refactor-get_blob_sizes-for-streaming-iterator
- Configure blob tracker test repo
- Merge pull request #4 from Cactusinhand/codex/refactor-get_blob_sizes-for-streaming-iterator

filter-repo: document blob tracker without python changes
- Reorganize option documentation by feature
- Update filter-repo-rs/src/opts.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update filter-repo-rs/src/opts.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update
- Update
- Update
- Merge pull request #9 from Cactusinhand/codex/rearrange-options-by-functionality-and-update-readme-c5svvq

Reorganize option documentation by feature
- Add bundle backup support
- Back up before ref migration
- Apply suggestion from @gemini-code-assist[bot]

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update
- Document bundle restore and rename backups
- Merge pull request #10 from Cactusinhand/codex/add-backup-functionality-to-filter-repo-rs

filter-repo-rs: add bundle backup support
- Add repository analysis mode
- Handle large repositories in analysis mode
- Add integration coverage for analysis limits and warnings
- Refine analysis report presentation
- Improve analyze report formatting with comfy-table
- Update crate version
- Merge pull request #11 from Cactusinhand/codex/plan-tool-to-analyze-git-repository-sizes

Add repository analysis mode
- Fix rename quoting test literals
- Merge pull request #12 from Cactusinhand/codex/extract-common-parser-for-fast-export-commands

filter-repo-rs: fix rename quoting test literals
- Batch finalize ref updates
- Merge pull request #13 from Cactusinhand/codex/track-new-mark/oid-on-reset

filter-repo-rs: batch finalize ref updates
- Record null targets for pruned commits
- Merge pull request #14 from Cactusinhand/codex/collect-old-none-mapping-in-process_commit_line

Record null targets for pruned commits
- Update
- Add integration coverage for path maps and windows policy
- Update filter-repo-rs/tests/integration.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update filter-repo-rs/tests/integration.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Merge pull request #16 from Cactusinhand/codex/add-tests-and-documentation-updates

Expand integration coverage for path/ref maps and docs
- Update help print message
- Add user case in Readme
- Improve parent handling for pruned commits
- Merge pull request #17 from Cactusinhand/codex/track-preserved-parent-tags-in-commits

Handle parent dedup for pruned commits
- Add short hash rewriting for commit and tag messages
- Update short hash mapper on new commits
- Refine short hash rewriting to avoid extra allocations
- Merge pull request #18 from Cactusinhand/codex/add-short-hash-detection-and-replacement-logic

Add short hash rewriting for commit and tag messages
- Add regex-based path filtering support
- Update filter-repo-rs/src/filechange.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Merge pull request #19 from Cactusinhand/codex/add-path_regexes-support-and-tests

Add regex-based path filtering support
- Tear up large file integration.rs into module
- Update filter-repo-rs/tests/errors.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update filter-repo-rs/tests/platform.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Improve unicode path heavy load memory test
- Merge pull request #20 from Cactusinhand/refact/test-refact

refact: Breaks down large files integration.rs into modularity
- Update readme
- Update docs
- Update docs
- Gate analysis threshold flags behind debug
- Update filter-repo-rs/src/opts.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Merge pull request #21 from Cactusinhand/codex/adjust-analysis-micro-tuning-flags

Gate analysis tuning flags behind debug mode
- Gate fast-export passthrough flags behind debug
- Update filter-repo-rs/tests/cli.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Parameterize fast export gating tests
- Merge pull request #22 from Cactusinhand/codex/adjust-implementation-for-fast-export-passthrough

Gate fast-export passthrough flags behind debug mode
- Gate debug-only flags and help
- Guard --cleanup aggressive behind debug mode
- Merge pull request #23 from Cactusinhand/codex/implement-debug-options-and-help-updates

Gate debug-only options behind debug mode
- Add boolean cleanup flag and deprecate modes
- Update filter-repo-rs/src/finalize.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update filter-repo-rs/src/opts.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Add legacy aggressive cleanup CLI test
- Warn on git gc failure
- Merge pull request #24 from Cactusinhand/codex/update-cleanup-mode-handling-in-opts.rs

Make --cleanup a boolean flag and deprecate legacy modes
- Add TOML config loading
- Guard config threshold overrides behind debug mode
- Refactor analyze threshold application
- Merge pull request #25 from Cactusinhand/codex/add-configuration-loading-and-tests

filter-repo-rs: add TOML config loading
- Warn on legacy analysis and cleanup flags
- Clarify legacy warning helper
- Merge pull request #26 from Cactusinhand/codex/deprecate-old-flags-and-update-documentation

Warn on legacy analysis threshold CLI usage
- Merge pull request #27 from Cactusinhand/codex/add-example-config-and-update-documentation

docs: share example config and refresh cli guidance
- Add integration coverage for cleanup, config overrides, and safe defaults
- Update filter-repo-rs/tests/cleanup.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update filter-repo-rs/tests/common/mod.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Improve git spy repo command detection
- Improve git spy parsing and cleanup expectations
- Merge pull request #28 from Cactusinhand/codex/add-integration-tests-and-documentation-updates

Add integration coverage for cleanup, config overrides, and safe defaults
- Fix windows-specific warnings in test helpers
- Merge pull request #29 from Cactusinhand/codex/fix-unreachable-expression-and-unused-variable

Fix windows-specific warnings in test helpers
- Update help print message
- Clarify untracked file check and skip for bare repos
- Update filter-repo-rs/src/sanity.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update
- Merge pull request #30 from Cactusinhand/codex/handle-uncommitted-changes-in-stash

Gate untracked sanity check to non-bare repositories
- Cargo fmt
- Avoid deleting refs when rename only changes case
- Update
- Merge pull request #31 from Cactusinhand/codex/fix-tag-rename-to-preserve-tags

Prevent deleting case-only renamed refs
- Show full object hashes in analyze report
- Refine analyze tables to avoid cloning
- Merge pull request #32 from Cactusinhand/codex/fix-short-hash-value-for-big-blob

Show full object hashes in analyze report
- Allow underscores in max-blob-size argument
- Update filter-repo-rs/src/opts.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Merge pull request #33 from Cactusinhand/codex/fix-terminal-support-for-large-numbers

Allow underscores in max-blob-size argument
- Make sanity check more robust
- Update filter-repo-rs/src/sanity.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Handle git config errors with stderr context
- Refactor remaining sanity checks into helpers
- Refine preflight error propagation
- Skip unpushed check for repositories without tracking branches
- Ensure git config helpers read highest precedence value
- Make git config tests handle platform defaults
- Refine git helpers usage across pipeline
- Merge pull request #34 from Cactusinhand/feat/sanity

Make sanity check more robust
- Update filter-repo-rs/tests/already_ran_integration.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update filter-repo-rs/tests/errors.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update
- Merge pull request #35 from Cactusinhand/refact/sanity-check

refactor sanity check
- Introduce unified error handling
- Preserve io::Error sources in SanityCheckError
- Merge pull request #36 from Cactusinhand/codex/introduce-filterrepoerror-for-error-handling

Introduce unified error handling
- Update
- Merge pull request #37 from Cactusinhand/update-test

update
- Probe git capabilities and gate features
- Reuse stored capabilities
- Merge pull request #38 from Cactusinhand/codex/add-git-capability-probe-and-tests

filter-repo: probe git capabilities and gate features
- Add size suffix parsing for --max-blob-size
- Refine max blob size multiplier constants
- Refactor max blob size CLI tests
- Merge pull request #39 from Cactusinhand/codex/add-format-validation-for-max-blob-size

Add size suffix parsing for --max-blob-size
- Merge pull request #40 from Cactusinhand/codex/verify-correctness-of-statements

docs: align convergence status with implemented safety checks
- Adjust analysis output
- Update filter-repo-rs/src/analysis.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Handle fast-export stdout absence and avoid rev-list hang
- Dedupe blob path assignment loop
- Refactor find_blob_context chaining
- Merge pull request #41 from Cactusinhand/feat/analyze

adjust analysis output
- Fix rename sanitize helper
- Merge pull request #42 from Cactusinhand/perf/optimize

perf:update
- Update
- Update filter-repo-rs/src/stream.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update filter-repo-rs/src/filechange.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update
- Update
- Merge pull request #43 from Cactusinhand/perf/optimiz-2

update
- Update some tests
- Update filter-repo-rs/tests/paths_refs_integration.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Update filter-repo-rs/tests/paths_refs_integration.rs

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Merge pull request #44 from Cactusinhand/update-test

update some tests
- Update merge strategy
- Update README.zh-CN.md

Co-authored-by: gemini-code-assist[bot] <176961590+gemini-code-assist[bot]@users.noreply.github.com>
- Merge pull request #45 from Cactusinhand/merge-strategy

update merge strategy
- Update
- Handle windows path case
- Add --force to CLI path normalization tests
- Merge pull request #46 from Cactusinhand/feat/window-path-enhance

handle windows path case
- Support in --replace-text files for blob content replacements
- Implemented pruning/parent strategy switches
- Add more tests

Fix octopus merge helper and empty merge test

Fix special character replacement expectations
- Tweat testcase to more robust
- Merge pull request #47 from Cactusinhand/fix-test-failure

Fix test failure
- Update test
- Adjust --cleanup implement
- Add LICENSE
- Address some cargo clippy issue
- Concern some cargo-clippy issue

### 🚜 Refactor

- Deduplicate regex rule parsing
- Reuse analyze threshold overrides
- Refactor sanity check
- Deduplicate CLI path normalization

### 📚 Documentation

- Share example config and refresh cli guidance
- Sync cli convergence and safety status
- Docs update
- Update

### ⚡ Performance

- Update

### 🧪 Testing

- Assert git setup succeeds
- Restore missing coverage and validate options
- Import filtered stream when checking merge parents

### ⚙️ Miscellaneous Tasks

- Adjust analyze logic
<!-- Releases -->

[1.0.0-beta]: https://github.com/Cactusinhand/filter-repo-rs/releases/tag/v1.0.0-beta
[0.1.0]: https://github.com/Cactusinhand/filter-repo-rs/releases/tag/v0.1.0
