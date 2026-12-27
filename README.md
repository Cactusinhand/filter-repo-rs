# filter-repo-rs

[English](README.md) | [中文](README.zh-CN.md)

> 🦀 Fast, safe Git history rewriting in Rust — remove secrets, slim repos, restructure paths.

## What Problems Does It Solve?

| 😱 Your Problem                          | ✅ One Command                                          |
| ---------------------------------------- | ------------------------------------------------------- |
| Leaked API keys/tokens in history        | `filter-repo-rs --replace-text ../secrets.txt --sensitive` |
| Need to detect potential secrets in history | `filter-repo-rs --detect-secrets --dry-run`          |
| Repo too large, clone takes forever      | `filter-repo-rs --max-blob-size 10M`                    |
| Need to extract subdirectory as new repo | `filter-repo-rs --subdirectory-filter frontend`         |
| Bulk rename tags/branches                | `filter-repo-rs --tag-rename v1.:legacy/v1.`            |
| Remove one exact path from history       | `filter-repo-rs --path-regex '^docs/secret\.md$' --invert-paths` |
| Normalize author/committer identities    | `filter-repo-rs --mailmap .mailmap`                     |
| Analyze repo health                      | `filter-repo-rs --analyze`                              |

Migrating from Python git-filter-repo? Read the [tested compatibility matrix](docs/compatibility.md)
before reusing path filters, mailmaps or scripts that read rewrite maps.

## Preview a rewrite in a script

**Available since 1.1.0.** Check which file changes match before deciding whether to rewrite. In 1.0.5, a dry run could overwrite rewrite maps and reports could leave raw history on disk. Use the new version in a disposable full clone.

```sh
# Run in an independent clone, with the new binary on PATH.
filter-repo-rs --preview-json --refs refs/heads/main --path data/ --invert-paths
```

`--preview-json` implies `--dry-run`. It prints one JSON object (schema version 1) to stdout, with diagnostics on stderr. Check the exit code first.

| Exit | `status` | Meaning |
| --- | --- | --- |
| 0 | `matched` | At least one original file change matched the selectors. |
| 0 | `no_match` | No original file change matched. |
| 1 or 2 | `error` | Execution failed (1) or arguments were rejected (2). Check `stage` and stderr. |

- `scope.refs` lists export arguments. `scope.effective_refs` includes refs observed in the local export and selected direct blob tags before renaming. Preview skips fetching and remote-tracking ref migration. Repeat `--refs REF` or `--ref REF` once per revision. Explicit refs replace the default `--all` and imply partial mode. If your script requires refs, reject an empty list **before** building the command. Omitting every ref flag selects all refs.
- `counts.total` counts file changes in the export, including deletions and repeated changes across commits. A copy or rename record counts once if either path matches. `counts.matched` is measured before inversion, `counts.selected` after inversion, both before renaming and blob filtering. With no path selectors all changes count as matches. These counts do not predict changed commit IDs. `--analyze-json` still reports repository health.
- Since 1.2.0, range previews can include the optional top-level `inherited_path_changes` field. It counts inherited entries moved or removed without an exported change for that path. A missing field means zero. Even `no_match` can change the selected tree. Preview skips import and final verification.
- `--path docs/secret.md` uses a byte prefix and also matches `docs/secret.md.bak`. Use the anchored regex above for a single file. Use a trailing slash for a directory.

After a successful exit, check `schema_version` and the requested and effective refs. Use `counts.matched > 0` to tell whether the target appeared in exported changes. With `--invert-paths`, if none of 7 changes match, all 7 are selected and the status is `no_match`. If all 7 match, zero are selected and the status is `matched`. Review inherited changes separately before deciding to rewrite.

### Keep only the latest data snapshot on main

Build the 1.3.1 executable from this checkout, then run the [POSIX shell example](filter-repo-rs/examples/keep-latest-data.sh) with Git 2.23+ and a trusted repository containing a tracked `data/` tree.

```sh
cargo build --release --locked
sh filter-repo-rs/examples/keep-latest-data.sh "$PWD/target/release/filter-repo-rs" /path/to/source
```

The script creates a full disposable clone, previews and rewrites local `main`, then restores the entire tracked directory in one commit. It verifies the root tree ID and a single remaining `data/` change. Stdout contains the preview. Check the script's final exit status and inspect the clone printed on stderr. Other refs, including `origin/main`, retain the old history. Nothing is pushed.

The 1.3.1 example passes `--config /dev/null` to both calls. It ignores `FILTER_REPO_RS_CONFIG` and any tracked `.filter-repo-rs.toml` while preserving the file in the final tree. Normal CLI configuration lookup is unchanged. The example keeps empty commits so that even a history containing only `data/` can be restored.

## Quick Examples

### Remove Leaked Secrets

```sh
# Prepare replacement rules outside the disposable clone (../secrets.txt).
#    API_KEY_12345==>REDACTED
#    regex:password\s*=\s*"[^"]+==>[REMOVED]

# Review the local preview first. The real run fetches origin in sensitive mode.
filter-repo-rs --dry-run --replace-text ../secrets.txt --sensitive --write-report
```

After reviewing the results, run the rewrite in the disposable clone. The backup bundle retains the original history.

```sh
filter-repo-rs --backup --replace-text ../secrets.txt --sensitive --write-report
```

### Detect Potential Secrets Automatically

Detection scans file contents, commit messages and annotated tag messages across **all reachable local history**. It never fetches remote refs. Starting with 1.2.0, detection rejects ref, path and blob filters, a separate target, backup options and `--sensitive`.

Choose **one** scan. Even with `--dry-run`, a successful scan creates a private `detected-secrets.txt` file in the source repository. The tool refuses to overwrite a draft or write to a tracked path.

Library callers that need structured findings can use
`filter_repo_rs::detect::generate_report(&Options)`. It scans without creating
the draft or printing progress. In 1.3.1, `filter_repo_rs::run(&Options)`
still writes the draft in detection mode and leaves terminal output to the CLI.

```sh
# Use the built-in patterns
filter-repo-rs --detect-secrets --dry-run
```

Or add custom patterns to the same scan.

```sh
filter-repo-rs --detect-secrets \
  --detect-pattern 'ZZZ-CUSTOM-SECRET-[0-9]{4}' \
  --detect-pattern 'my_internal_token_[A-Za-z0-9_-]{16,}' \
  --dry-run
```

For a custom regex, the scanner takes capture group 1 if defined, otherwise the entire match. A missing or empty capture, an empty match or a value longer than 4,096 bytes stops the scan without a new draft. Built-in assignment rules check the complete value. If several rules find the same value in one object, the first rule in detection order wins across read boundaries.

**If the scan stops at the size limit**, no new draft is written. The default is 128 MiB per blob, commit or annotated tag. Commit and tag headers count toward that limit. In 1.2.0 or later, set `FRRS_DETECT_MAX_OBJECT_SIZE` to a positive byte count or use a `K`, `M` or `G` suffix. Custom patterns or data without safe split points may require buffering the entire object. If memory permits, retry with the same patterns and a larger limit.

```sh
# Retry the built-in scan with a 256 MiB limit for this command only
FRRS_DETECT_MAX_OBJECT_SIZE=256M filter-repo-rs --detect-secrets --dry-run
```

The draft may contain live secrets. Review it privately, keep the generated header so overlapping matches are removed together, and move it outside the clone. After reviewing both file and message rules, run the rewrite separately.

```sh
filter-repo-rs --replace-text ../detected-secrets.txt \
  --replace-message ../detected-secrets.txt --sensitive --write-report
```

### Slim Down Bloated Repo

```sh
# Analyze first
filter-repo-rs --analyze

# Remove files larger than 10MB
filter-repo-rs --max-blob-size 10M --write-report
```

Note: `--analyze` history-derived blob/path metrics are computed from reachable objects only; dangling/unreachable objects are skipped.

### Restructure Paths

```sh
# Extract subdirectory as new root
filter-repo-rs --subdirectory-filter src/frontend

# Move root into subdirectory
filter-repo-rs --to-subdirectory-filter packages/core

# Bulk rename paths
filter-repo-rs --path-rename old/:new/
```

### Rewrite Author/Committer Identities

```sh
# Option A: Use .mailmap style rules
# Format: New Name <new@email> <old@email>
filter-repo-rs --mailmap .mailmap --write-report

# Option B: Use explicit rewrite files
# author.txt / committer.txt: oldName==>newName
# email.txt: oldEmail==>newEmail
filter-repo-rs --author-rewrite author.txt \
  --committer-rewrite committer.txt \
  --email-rewrite email.txt \
  --write-report
```

Note: `--mailmap` takes precedence. If `--mailmap` is provided, `--author-rewrite`,
`--committer-rewrite`, and `--email-rewrite` are ignored for identity lines.

## Safety First

| Flag             | Purpose                                    |
| ---------------- | ------------------------------------------ |
| `--backup`       | Create timestamped bundle before rewriting |
| `--dry-run`      | Preview local filtering without changing refs, the working tree or rewrite maps |
| `--preview-json` | Preview selector matches and scope on stdout |
| `--dump-streams` | Explicitly save potentially sensitive original and filtered streams |
| `--write-report` / `--write-report-json` | Save summary statistics and sample paths |
| `--sensitive`    | On full rewrites, fetch from origin into an isolated repository unless disabled           |
| `--path-compat-policy` | Windows path compatibility mode (`sanitize`, `skip`, `error`) |
| `--detect-secrets` | Detect potential secrets in reachable history |

### Reliability changes in 1.2.0

When upgrading from 1.1.0, check the scope of each command and review these safeguards before running your existing scripts.

- The CLI and `filter_repo_rs::run(&Options)` reject `--no-data` with `--replace-text`, including during preview. Leave out `--no-data` when replacing file contents.
- A failed safety check or unreadable rule file stops the run before backup, fetch or ref migration. A relative `--backup-path` is resolved from the source repository.
- In Rust, setting `Options.refs` to specific revisions implies partial mode. The default `["--all"]` selects a full rewrite. Set `partial = true` to reproduce an explicit CLI `--refs --all`. Partial rewrites stay local even with `--sensitive`. Only a full sensitive rewrite fetches into an isolated repository, unless `--no-fetch` is set. A conflict with a local tag or a divergent branch stops the rewrite.
- A rename preserves separate roots, ordered merge parents and existing empty commits under automatic pruning. Before updating refs, the tool checks whether checkout would overwrite untracked files, ignored files or a new backup bundle. On case-insensitive volumes it also checks equivalent Unicode names. These collisions, ambiguous path or ref destinations and incomplete imports stop the rewrite even with `--force`. A forced reset can still discard tracked edits.
- After path filtering, an empty merge can collapse to its first parent when pruning leaves every other side already reachable from that parent. Independent sides and retained merge changes survive. Use `--no-ff` or `--prune-degenerate never` to keep degenerate merges.
- Keep the clone idle during a rewrite. If background Git maintenance removes an empty loose-object directory during import, the tool can recreate it once. Avoid concurrent writers and manual pruning.
- Size and ID filters also remove selected tags that point directly or indirectly to a removed blob. Review the warning and `summary.blob_tags_removed` in JSON when present. A text replacement redirects blob tags to the new content. A path selector alone cannot identify a path for a directly tagged blob. Selected tree tags are rejected.
- [Secret detection](#detect-potential-secrets-automatically) stops on incomplete history, an unrepresentable rule or a size limit violation. Draft limits are 100,000 distinct values, 4,096 bytes per value and 32 MiB of matches.
- Use a separate file for ordered custom replacements. File and message rules accept LF and CRLF. Sensitive mode recognizes a leading UTF-8 BOM and rejects UTF-16 and UTF-32 BOMs.
- Range rewrites apply path rules to inherited files at the boundary. Excluded parents keep their history. A size check includes inherited originals even with text replacements. The tool preserves valid Unix names, including tabs and newlines, unless a rule changes them. On Windows the path report includes inherited entries skipped or sanitized. In sensitive mode, a selected tag that still exposes removed content stops the rewrite. Review that tag and use an ID or content rule where appropriate.
- Rewrites can strip commit and tag signatures and embedded merge tags. Check stderr, preserve the original signed history separately and arrange any required re-signing after verification.

### Large repositories

For a single nonempty literal rule whose replacement has the same **byte length**, blobs over 8 MiB stream directly without a full intermediate copy. Allow temporary space for length changes, multiple rules, generated overlapping redactions and any requested dumps. Git child processes can still use substantial memory for packing.

**Budget for preview files.** A normal `--dry-run` saves no export streams. On an 86,801-commit snapshot of git/git, a directory rename with `--dry-run --dump-streams` used about 10.9 GiB of extra space at peak. Adding `--no-data` reduced that to about 160 MiB. Actual use depends on history and packing. ID-only streams still expose paths and commit messages. Content replacement requires blob data.

**Check binary files and shared content.** Rust applies literal `--replace-text` rules to bytes even if a file contains NUL. A match can damage a binary format. Python git-filter-repo 2.47.0 skips files with NUL in the first 8 KiB by default, which can leave matching content behind. Removing a directory leaves any blobs also used elsewhere reachable. Check the resulting history and handle backups, other clones and remote copies separately.

In-place path and metadata rewrites reuse existing blob IDs when the contents are unnecessary. Reports and stream dumps retain their original export behavior. The tool streams large blobs and skips literal rules that cannot match the current content. It preserves rule order, including matches introduced by earlier replacements. Regex and glob replacements buffer the entire object and have a separate 500 MiB limit. Raising `FRRS_DETECT_MAX_OBJECT_SIZE` only affects detection.

When repeating a rewrite, allow temporary disk space for a private copy of the previous `commit-map` if it is at least 1 MiB. The tool reads the file before making changes and builds the in-memory index only if a message contains a possible commit reference.

To reduce peak memory, filter-repo-rs passes temporary defaults to Git. Export, import and garbage collection use `core.packedGitWindowSize=32m` and `core.packedGitLimit=192m` when neither setting is configured. If both settings and `core.deltaBaseCacheLimit` are unset, ID-only export/import and GC also use `core.deltaBaseCacheLimit=32m`. Streams that include blob contents keep Git’s delta base cache setting. The GC defaults include at most four packing threads and `pack.windowMemory=32m` per thread. Explicit Git settings take precedence. These defaults do not change your Git configuration or cap total process memory.

See [the architecture and failure boundaries](docs/rewrite-architecture.md) and [the history verifier](scripts/README_PERF.md) for the checks used on large repositories.
To [compare two builds](scripts/README_PERF.md#compare-two-builds), pass the earlier binary to the verifier with `--baseline`. It checks both histories before reporting changes in time and peak memory.

## Rust library in 1.3.1

Version 1.3.1 uses `filter-repo-core` 0.2.1. The `run_plan` API was introduced in 1.3.0. This example previews the local repository without changing history. Only the example prints the counts and warnings.

```rust
use filter_repo_rs::{run_plan, FilterRepoResult, Options};

fn main() -> FilterRepoResult<()> {
    let options = Options {
        paths: vec![b"src/".to_vec()],
        dry_run: true,
        preview_json: true,
        ..Options::default()
    };
    let plan = options.validated_rewrite_plan()?;
    let result = run_plan(plan)?;
    if let Some(counts) = result.preview {
        println!("matched={}, selected={}", counts.matched, counts.selected);
    }
    for warning in result.warnings {
        eprintln!("{}", warning.code());
    }
    Ok(())
}
```

- `validated_rewrite_plan()` binds source and target paths and reads replacement, identity, mailmap and blob ID rules without starting Git or writing repository artifacts. Later edits to the options or rule files do not affect this plan. Large ID lists can use a private temporary index.
- Use `plan.source()`, `plan.target()` and `plan.as_plan()` to inspect the absolute locations and normalized policies. `into_inner()` consumes the plan and discards its execution inputs. The returned policies cannot be passed to `run_plan`.
- `run_plan(plan)` consumes that plan once. It checks the live repository, resolves refs and verifies object formats at execution. It reads any previous commit map and the contents of an optional debug stream at that time. A preview does not lock history. Build a new plan for a real rewrite in an independent clone and verify the rules and backup again.
- `RewriteResult` includes statistics, a summary, typed warnings and the actual backup path when a bundle was created. `commit_map.iter()` returns the original ID and an optional replacement. A pruned commit has no replacement. `ref_map` records name changes. Both maps are empty in previews.
- `run(&Options)` builds a fresh plan for every rewrite and keeps its `FilterRepoResult<()>` return type. Both library entry points run without printing or prompting. An old marker that requires confirmation stops a library rewrite. Requested reports and stream dumps still write files. Use `analysis::generate_report` or `detect::generate_report` for read-only inspection.
- Inspect `FilterRepoError::application_stage()` when available. After a failure, check the working tree, refs and any recovery record before retrying. The library keeps cleanup disabled by default.

## Installation

The CLI requires Git on PATH. Download the archive for Linux x64 GNU, macOS Apple Silicon or Windows x64 MSVC and `SHA256SUMS` from the [v1.3.1 release](https://github.com/Cactusinhand/filter-repo-rs/releases/tag/v1.3.1). [Verify the checksum](docs/CROSS-COMPILE-GUIDE.md#verify-downloads) before extracting.

Install [filter-repo-rs 1.3.1 from crates.io](https://crates.io/crates/filter-repo-rs/1.3.1) with stable Rust. For a local checkout, [build from source](#build-from-source).

```sh
cargo install filter-repo-rs --version '=1.3.1' --locked
git --version
filter-repo-rs --version
```

### Build from source

Run these commands at the workspace root. To test your build in a disposable clone, use the absolute path to the resulting binary in place of `filter-repo-rs` in the examples.

```sh
cargo build -p filter-repo-rs --release --locked
./target/release/filter-repo-rs --version
```

<details>
<summary>Cross-platform builds</summary>

```sh
# The Bash build script requires rsync
./scripts/build-cross.sh                    # All platforms
./scripts/build-cross.sh x86_64-apple-darwin # Specific target

# Or manually with cross
cargo install cross --git https://github.com/cross-rs/cross
cross build --target x86_64-unknown-linux-gnu --release --locked -p filter-repo-rs
```

| Platform            | Target                      |
| ------------------- | --------------------------- |
| Linux x64           | `x86_64-unknown-linux-gnu`  |
| Linux ARM64         | `aarch64-unknown-linux-gnu` |
| macOS Intel         | `x86_64-apple-darwin`       |
| macOS Apple Silicon | `aarch64-apple-darwin`      |
| Windows x64         | `x86_64-pc-windows-msvc`    |

</details>

## All Use Cases

<details>
<summary>1. Remove secrets from file contents</summary>

```sh
# ../secrets.txt - supports literal and regex
# SECRET_TOKEN==>REDACTED
# regex:(API|TOKEN|SECRET)[A-Za-z0-9_-]+==>REDACTED

filter-repo-rs --replace-text ../secrets.txt --sensitive --write-report
```

</details>

<details>
<summary>2. Clean sensitive commit messages</summary>

```sh
# ../messages.txt
# password==>[removed]

filter-repo-rs --replace-message ../messages.txt --write-report
```

Tip: To remove `Co-authored-by` trailers, add rule `regex:(?m)^\s*Co-authored-by:.*$==>` in `messages.txt`.

</details>

<details>
<summary>3. Rewrite author/committer identity history</summary>

```sh
# .mailmap
Jane Doe <jane@company.com> <jane@users.noreply.github.com>

filter-repo-rs --mailmap .mailmap --write-report
```

```sh
# author-rules.txt / committer-rules.txt
old name==>new name

# email-rules.txt
old@email.com==>new@email.com

filter-repo-rs --author-rewrite author-rules.txt \
  --committer-rewrite committer-rules.txt \
  --email-rewrite email-rules.txt \
  --write-report
```

</details>

<details>
<summary>4. Remove large files / slim repo</summary>

```sh
# By size threshold
filter-repo-rs --max-blob-size 5M --write-report

# Skip oversized updates while keeping the previous small version
filter-repo-rs --max-blob-size 5M --keep-last-small-blob --write-report-json

# By specific blob IDs
filter-repo-rs --strip-blobs-with-ids big-oids.txt --write-report
```

Specify one full blob ID per line. Use 40 hexadecimal digits for SHA-1 or 64 for SHA-256, matching the source repository. The target must use the same object format. A failed size lookup stops the run if Git cannot supply the required size.

Path selection applies before a filtered update can remove a file. For example, with `--path-rename src/:app/`, an oversized update to `src/data` removes the earlier `app/data` in that commit. An excluded path has no effect on the destination.

By default, an update larger than the limit deletes the destination. An exact match to the limit is allowed. To follow Python git-filter-repo's size behavior, add `--keep-last-small-blob`. The update is skipped and the rewritten first parent's version stays in place. A new or previously deleted path stays absent. Explicit deletes and `--strip-blobs-with-ids` still remove paths. Selected tags pointing directly to oversized blobs are still removed.

This option requires `--max-blob-size` and is rejected with `--sensitive`, including previews. Earlier contents can remain visible. The report includes `summary.oversize_updates_skipped` when any file updates were skipped. Multiple updates can reference the same blob.

In Rust, `run(&opts)` and `opts.validated_rewrite_plan()` retain the default deletion policy. The following preview opts in for one plan. Existing 1.2.0 `Options` literals still compile.

```rust
use filter_repo_rs::{run_plan, FilterRepoResult, Options, OversizePolicy};

fn main() -> FilterRepoResult<()> {
    let opts = Options {
        max_blob_size: Some(5 * 1024 * 1024),
        dry_run: true,
        ..Options::default()
    };
    let plan = opts.validated_rewrite_plan_with_oversize_policy(
        OversizePolicy::KeepLastSmallBlob,
    )?;
    let result = run_plan(plan)?;
    println!("{}", result.summary.oversize_updates_skipped);
    Ok(())
}
```

If your program parses CLI flags, use `opts::parse_args_with_policy()` and pass the returned policy to the plan method above. The original `opts::parse_args()` returns only `Options` and rejects `--keep-last-small-blob`.

</details>

<details>
<summary>5. Rename tags/branches in bulk</summary>

```sh
filter-repo-rs --tag-rename v1.:legacy/v1.
filter-repo-rs --branch-rename feature/:exp/
```

</details>

<details>
<summary>6. Restructure directory layout</summary>

```sh
# Extract subdirectory as new root
filter-repo-rs --subdirectory-filter frontend

# Move root to subdirectory
filter-repo-rs --to-subdirectory-filter app/

# Rename path prefixes
filter-repo-rs --path-rename old/:new/
```

</details>

<details>
<summary>7. Remove specific files from history</summary>

```sh
# Single file
filter-repo-rs --path-regex '^secrets/production\.env$' --invert-paths

# By glob pattern
filter-repo-rs --path-glob "*.log" --invert-paths

# At any depth, including the repository root
filter-repo-rs --path-glob "**/*.log" --invert-paths

# By regex
filter-repo-rs --path-regex "^temp/.*\.tmp$" --invert-paths
```

In `--path-glob`, `*` and `?` stay within one directory component and `?` matches one byte. `**` can cross directories. The slash in `**/` is optional, so `**/main.rs` also matches `src/not-main.rs`. To select only files named `main.rs`, use `--path-regex '(^|/)main\.rs$'`.

</details>

<details>
<summary>8. CI health checks</summary>

```sh
filter-repo-rs --analyze --analyze-json
```

Analysis counts reachable objects once and retains their reported paths. Analysis and detection store full binary IDs in private temporary files and generate a text list only for the active Git query. On large repositories, still allow temporary disk space for IDs, paths and batch metadata. Analysis reads payloads only for commits and trees.

Configure thresholds in `.filter-repo-rs.toml`:

```toml
[analyze.thresholds]
warn_blob_bytes = 10_000_000
warn_commit_msg_bytes = 4096
```

</details>

## Backup & Recovery

`--backup` verifies the selected local source refs and pack before publishing a private, non-overwriting bundle. A range saves the positive named branches or tags with their full ancestry. Use a path outside both repositories. A bundle excludes uncommitted data, repository configuration and any new remote tips fetched later. Test recovery in a new directory.

```sh
# --backup runs as part of a real rewrite. For a standalone backup use Git.
git bundle create ../backup.bundle --all

# Restore
git clone --mirror ../backup.bundle restored-repo.git
git -C restored-repo.git fsck --full
```

## Artifacts

Use an independent, complete clone per job. A normal full in-place rewrite removes `origin` and the CLI expires reflogs and runs GC by default. Explicit `--cleanup=none` skips both cleanup steps. Partial and separate-target rewrites skip automatic cleanup and preserve `origin`. Direct library calls created with `Options::default()` keep cleanup disabled until `cleanup` is set explicitly. Unselected refs, other clones, remote repositories, backups and retained reflogs can still expose old history. The CLI never pushes automatically.

Real rewrites retain safety checks. When an old marker requires confirmation, redirected or closed stdin fails promptly. Python git-filter-repo's marker format requires a fresh clone or investigation.

The tool rechecks refs and HEAD after checkout, before cleanup and before reporting success. It also checks the published history for required object exclusions. If another process changes refs, the tool stops and leaves the recovery record for inspection. An aborted ref transaction restores the previous `already_ran` timestamp only after verifying the original state.

**Stop on any failure.** If checkout fails, the tool attempts to restore refs and HEAD only while they still match the proposed rewrite. With safety checks enabled it can recreate missing tracked files from the original index. Later failures, such as a failed GC, can leave partial results. If `recovery.json` exists, confirm that no rewrite is running, inspect `git status`, `git show-ref --head` and the record, and retry in an independent clone. Even `--force` cannot overwrite a pending record.

If a write runs out of space, check the volumes for the repository, temporary files and backup. Free space and verify the refs and HEAD before retrying. A failure during GC can occur after the new refs have been published. Keep the backup and recovery record until you have verified the result.

Real runs use `.git/filter-repo/`. Filter previews write optional reports under `.git/filter-repo/preview/` and leave existing rewrite files untouched. Preview and analysis reports are written to private files before replacing the previous reports. A write failure can leave an older report in place. Check the exit status before using any report.

- `commit-map` — old → new commit mapping. A pruned commit maps to an all-zero ID of the same width.
- `ref-map` — old → new reference mapping
- `already_ran` — marker written after a successful rewrite
- `recovery.json` — private record of the original and proposed refs and HEAD. The tool creates it before updating refs, records the failed stage when possible and removes it on success. It contains no object bodies and cannot replace a backup.
- `previous-*/` — private archive of optional reports and `ref-map` from earlier runs when the current rewrite no longer produces them
- `report.txt` or `report.json` — optional summary with sample paths
- Samples show the original paths before renaming. A file that exceeds the size limit
  and matches an excluded object ID appears in both categories. The text report
  escapes control characters so each sample stays on one line.
- `report.json` uses top-level `schema_version: 1`. `statistics.refs_rewritten`
  counts reference-name mappings in `ref-map`.
- `statistics.blobs_processed` counts exported blobs before path filtering.
  In-place reports can count distinct original IDs without exporting file contents.
  Explicit `--no-data` and ID-only size or strip filters still report zero payloads.
- In 1.3.1, the optional `warnings` array in a filter's `report.json` uses stable codes.
  `partial_sensitive` applies to scoped sensitive previews and rewrites.
  `missing_origin` appears only when a real sensitive rewrite would fetch but has no origin.
  `path_blob_tags` flags data still reachable through tags after path filtering.
  `dropped_blob_tags` includes a `count` of tags removed by blob filters.
  `commit_signatures`, `tag_signatures` and `embedded_merge_tags` identify affected metadata.
  `commit_signature_check_unavailable` means the installed Git cannot report signed commits.
  `dump_streams`, `blob_size_fallback` and `path_compatibility` flag raw dumps, on-demand blob sizing after a failed inventory, and sanitized or skipped paths.
  These codes also come from `RewriteWarning::code()`.
  Warning entries exclude matched content, paths and command diagnostics.
- `windows-path-report.txt` — Windows path compatibility details (written automatically when paths are sanitized/skipped)

**Keep these files private.** Only `--dump-streams` enables `debug/fast-export.original` and `debug/fast-export.filtered` under the corresponding directory. Both can contain secrets, including removed content. Backups, older exports and detection drafts may also contain original data. Git garbage collection does not remove them. Review individual files before sharing.

## Limitations

- Selected Git Notes, NUL-containing messages and unsupported object headers stop the rewrite before ref updates. Excluding Notes with `--ref` leaves them associated with the original IDs. Migrate those associations separately. With Git tag marks enabled, the tool preserves one `change-id` line after the committer on each surviving commit. The value must contain 1–245 printable ASCII bytes without spaces. Debug exports precede this correction.
- Real rewrites update references to previously exported commits in commit and annotated tag messages from the first run. The tool also consults the preceding commit map. Use full IDs for reliability. Short IDs need at least seven hex digits and an unambiguous match. Plain decimal counters stay unchanged unless the text identifies a commit or pairs the number with its full ID. Forward references and IDs outside the available mappings can remain unchanged.
  Numeric references can include quoted commit IDs, `Introduced in <id>`, `Follow-up to <id>`, commit URLs and dated Git reference titles. In a two-dot or three-dot range, a hexadecimal peer containing A–F helps identify a numeric endpoint. Use an explicit `commit <id>` for date-like numbers.
  An undated title in parentheses can identify a numeric citation when it matches the original subject, ignoring whitespace and a trailing period.
- Keep gitlinks and `.gitmodules` at their original paths or exclude both. An unsafe submodule move stops the rewrite. Review any text edits to `.gitmodules` and run `git submodule status` after rewriting.
- With `--replace-text`, the tool checks unchanged inherited files that move. With `--sensitive`, it checks every retained inherited file, even under its original name. If a rule matches, include the parent history and retry. A partial rewrite cannot remove content from excluded ancestors.
- Merge simplification still being optimized for complex topologies
- No incremental processing (`--state-branch`) yet
- `--path-compat-policy` currently applies only when running on Windows hosts

## Acknowledgments

Inspired by [git-filter-repo](https://github.com/newren/git-filter-repo) by [Elijah Newren](https://github.com/newren) — the official Git-recommended history rewriting tool.

- **Choose git-filter-repo** for maximum feature completeness
- **Choose filter-repo-rs** for performance and memory safety

## License

[MIT](LICENSE)

## Links

- [GitHub](https://github.com/Cactusinhand/filter-repo-rs)
- [Issues](https://github.com/Cactusinhand/filter-repo-rs/issues)
- [Discussions](https://github.com/Cactusinhand/filter-repo-rs/discussions)
- [Testing Policy](TESTING.md)

## Star history

![Star history Card](https://githubcard.com/Cactusinhand/filter-repo-rs.svg?d=RPfVinUWOvU7)

---

<p align="center">
  <sub>Built with ❤️ and 🦀 by Cactusinhand</sub>
</p>
