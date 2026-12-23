Test Suite Overview
===================

This crate’s tests were split from a single large integration file into focused, smaller suites. Each file under `tests/` targets a feature area and uses shared helpers from `tests/common`.

Layout
- `common/` — shared helpers (mktemp, init_repo, run_git, run_tool, etc.)
- `analyze.rs` — analyze mode and JSON report
- `already_ran_integration.rs` — noninteractive safety, redacted preflight diagnostics and marker compatibility
- `architecture.rs` — production token checks for [plan preparation, preflight, Git transport, recovery and reports](../../docs/rewrite-architecture.md)
- `backup.rs` — bundle scope, source and target separation, and failures before migration (see Windows note)
- `blobs.rs` — core max-blob-size checks
- `blobs_more.rs` — object size limits, partial inventory, fallback, malformed responses and child exit status
- `detect_secrets.rs` — draft output, complete assignment values, empty or missing captures, concurrent pipe handling and interrupted scans
- `errors.rs` — invalid inputs and graceful error handling
- `finalize_failures.rs` — Git and artifact failures, restoration of prior confirmation markers, post-checkout ref drift and skipped cleanup
- `history_integrity.rs` — independent roots, empty commits, incomplete streams, concurrent edits and ref transaction failures
- `large_payload.rs` — streamed replacements, discarded payload framing and packed-object reuse
- `keep_latest_data.rs` — POSIX snapshot restoration, data-only histories, configuration isolation, tree identity and remote-tracking refs
- `library_compat.rs` — public paths, helper signatures, capability resolution, file constructors and invalid rules
- `run_plan.rs` — immutable policy inspection, bound paths, live stream contents, silent library calls and CLI parity for history, backups, maps and previews
- `maps.rs` — commit-map and ref-map content
- `memory.rs` — memory-related stress and repeated operations
- `messages.rs` — commit/tag message rewriting and short-hash remapping
- `metadata_integrity.rs` — omitted headers, ordered parent edges, identical intermediate objects, custom refs, ambiguous short IDs and repeated rewrites
- `merge.rs` — merge/parent deduplication when branches are pruned
- `multi_feature.rs` — combined flags (paths/renames/size/invert) interactions
- `nested_tags.rs` — annotated tag chains, aliases, original names and direct object targets
- `no_data_gate.rs` — CLI and library validation and automatic export optimization
- `object_format.rs` — SHA-1 and SHA-256 detection, filters, stored ID indexes, maps, messages and format mismatches
- `object_reachability.rs` — direct blob tags, unselected history and post-filter reachability
- `path_safety.rs` — path ownership across branches, checkout and backup collisions
- `range_paths.rs` — inherited paths and replacement checks, raw Unix names, Windows policy counts and pinned blob tags
- `ref_safety.rs` — destination conflicts, staged fetches and preserving unrelated refs
- `signature_policy.rs` — redacted signature warnings in the library result, CLI and JSON report
- `paths.rs` — path selection, globs, regex, quoting behavior
- `performance.rs` — larger data set timings and scaling smoke checks
- `platform.rs` — cross‑platform path, Unicode, line endings, permissions
- `preview.rs` — inverted and inherited changes, ref scope, artifact isolation, CLI and library report warnings and failure stages
- `rename.rs` — branch and tag renames (HEAD tracking)
- `replace.rs` — replace-text content filters
- `reports.rs` — human report counters and samples
- `repository_paths.rs` — relative paths, repeated rewrites, isolated marks and linked files
- `rule_preparation.rs` — invalid inputs cannot create backups, fetch or migrate refs
- `sanity_quick.rs` — early exits, failed Git probes, whitespace filenames and bare clones
- `rewrite_golden.rs` — fixed Git history, exact commit/ref maps, HEAD, tree and report statistics
- `sensitive.rs` — sensitive/partial modes vs remotes
- `stream.rs` — custom fast-export stream overrides
- `unit.rs` — small focused unit-style checks
  - Combined flows:
    - `tag_rename_and_message_rewrite_combined`
    - `branch_rename_with_tag_message_rewrite`
    - `head_moves_on_branch_rename`

Running
- Run both packages with `cargo test --workspace --locked`
- Run a subset: `cargo test -p filter-repo-rs --test blobs_more`
- Run the rewrite application with in-memory ports, without Git: `cargo test -p filter-repo-core --lib rewrite_tests`
- Run the analysis and detection use cases without Git: `cargo test -p filter-repo-core --lib -- analyze::tests scanner::tests`

Git version
- Some tests rely on newer fast-import/export flags (e.g., `--date-format=raw-permissive`). If you see errors like “unknown --date-format argument raw-permissive”, please upgrade Git to a recent version.

Windows notes
- The backup tests may fail under some MSYS/Cygwin Git-for-Windows setups with path mixing like `/cygdrive/.../D:\...` when creating bundles. This is environment-specific path translation rather than a logic error.
  - Workarounds:
    - Use a recent native Git for Windows without MSYS path translation for tests.
    - Or run on WSL/Linux/macOS for these backup tests.
    - Or adjust `backup.rs` locally to use relative paths on Windows.
  - Avoid reserved device names in file paths (even with extensions): `CON`, `PRN`, `AUX`, `NUL`, `COM1..COM9`, `LPT1..LPT9`. Prefer safe alternatives (e.g., `aux_file.txt`).

Conventions
- Prefer small, focused tests with clear setup and assertions.
- Use `run_git(...)` for shelling out and `init_repo()` for isolated repos under `target/it/`.
- When asserting on fast-export output, normalize quoting via `dequote_c_style_bytes` if needed.
- Short‑hash remapping relies on `commit-map` written at finalize; tests that assert remapping typically run the pipeline twice (see `messages.rs::second_run_rewrites_short_hashes_in_messages`).

Adding new tests
- Pick or create a `*.rs` file that matches the feature area.
- Reuse helpers from `tests/common` and follow the existing patterns to keep tests readable and deterministic.
