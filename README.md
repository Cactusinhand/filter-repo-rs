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
- `--path docs/secret.md` uses a byte prefix and also matches `docs/secret.md.bak`. Use the anchored regex above for a single file. Use a trailing slash for a directory.

For example, if 6 of 7 file changes are under `data/`, the command above reports `matched` with `counts.matched = 6` and `counts.selected = 1`. If the directory is absent, inversion selects all 7 changes. Check `status` before starting a rewrite.

### Keep only the latest data snapshot on main

Build the pinned 1.1.0 executable from this checkout, then run the [POSIX shell example](filter-repo-rs/examples/keep-latest-data.sh) with Git 2.23+ and a trusted repository containing a tracked `data/` tree.

```sh
cargo build --release --locked
sh filter-repo-rs/examples/keep-latest-data.sh "$PWD/target/release/filter-repo-rs" /path/to/source
```

The script creates a full disposable clone, previews and rewrites local `main`, then restores the entire tracked directory in one commit. It verifies the root tree ID and a single remaining `data/` change. Stdout contains the preview. Check the script's final exit status and inspect the clone printed on stderr. Other refs, including `origin/main`, retain the old history. Nothing is pushed.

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

```sh
# Scan reachable history for potential secrets
filter-repo-rs --detect-secrets --dry-run

# Alternatively, include custom patterns on that first run
filter-repo-rs --detect-secrets \
  --detect-pattern 'ZZZ-CUSTOM-SECRET-[0-9]{4}' \
  --detect-pattern 'my_internal_token_[A-Za-z0-9_-]{16,}' \
  --dry-run

# Detection writes detected-secrets.txt even with --dry-run. It may contain secrets.
# Review it privately and move it outside the clone before rewriting.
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

### Reliability changes in the current checkout

These changes are unreleased. Build from this checkout to use them.

- The CLI and `filter_repo_rs::run(&Options)` reject `--no-data` with `--replace-text`, including during preview. Leave out `--no-data` when replacing file contents.
- A failed safety check or unreadable rule file stops the run before backup, fetch or ref migration. A relative `--backup-path` is resolved from the source repository.
- In Rust, setting `Options.refs` to specific revisions implies partial mode. The default `["--all"]` selects a full rewrite. Set `partial = true` to reproduce an explicit CLI `--refs --all`. Partial rewrites stay local even with `--sensitive`. Only a full sensitive rewrite fetches into an isolated repository, unless `--no-fetch` is set. A conflict with a local tag or a divergent branch stops the rewrite.
- A rename preserves separate roots, ordered merge parents and existing empty commits under automatic pruning. Ambiguous path and ref destinations, untracked or ignored checkout collisions and incomplete imports stop publication, including with `--force`. Forced resets can still discard tracked edits.
- Size and ID filters also remove selected tags that point directly or indirectly to a removed blob. Review the warning and `summary.blob_tags_removed` in JSON when present. A text replacement redirects blob tags to the new content. A path selector alone cannot identify a path for a directly tagged blob. Selected tree tags are rejected.
- In-place path and metadata rewrites reuse existing blob IDs automatically when payloads are unnecessary. Reports and stream dumps retain their original export behavior. Large blobs can be copied, discarded or rewritten using ordered literal rules without buffering the entire file. Regex and glob replacements require a buffered object of at most 500 MiB.
- Detection scans reachable blob bytes and commit and annotated-tag messages. It creates a private draft once, including in dry-run mode. A pre-existing draft, a tracked output path, incomplete history, an unrepresentable rule or a scanned object over 128 MiB stops the scan. Draft limits are 100,000 distinct values, 4,096 bytes per value and 32 MiB of matches. Keep the draft private and review both rule types before use.
- Rewrites can strip commit and tag signatures. Check stderr, preserve the original signed history separately and arrange any required re-signing after verification.

See [the architecture and failure boundaries](docs/rewrite-architecture.md) and [the history verifier](scripts/README_PERF.md) for the checks used on large repositories.

## Installation

The CLI requires Git on PATH. Download the archive for Linux x64 GNU, macOS Apple Silicon or Windows x64 MSVC and `SHA256SUMS` from the [v1.1.0 release](https://github.com/Cactusinhand/filter-repo-rs/releases/tag/v1.1.0). [Verify the checksum](docs/CROSS-COMPILE-GUIDE.md#verify-downloads) before extracting.

Alternatively, install from crates.io with stable Rust.

```sh
cargo install filter-repo-rs --version '=1.1.0' --locked
git --version
filter-repo-rs --version
```

To build from a checkout, run the following at the workspace root.

```sh
cargo build -p filter-repo-rs --release --locked
./target/release/filter-repo-rs --version
```

<details>
<summary>Cross-platform builds</summary>

```sh
# Using build script (recommended)
./scripts/build-cross.sh                    # All platforms
./scripts/build-cross.sh x86_64-apple-darwin # Specific target

# Or manually with cross
cargo install cross --git https://github.com/cross-rs/cross
cross build --target x86_64-unknown-linux-gnu --release -p filter-repo-rs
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

# By specific blob IDs
filter-repo-rs --strip-blobs-with-ids big-oids.txt --write-report
```

The current checkout accepts one full blob ID per line. Use 40 hexadecimal digits for SHA-1 or 64 for SHA-256, matching the source repository. The target must use the same object format. A failed size lookup stops the run if Git cannot supply the required size.

Path selection applies before a filtered update can remove a file. For example, with `--path-rename src/:app/`, an oversized update to `src/data` removes the earlier `app/data` in that commit. An excluded path has no effect on the destination.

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

# By regex
filter-repo-rs --path-regex "^temp/.*\.tmp$" --invert-paths
```

</details>

<details>
<summary>8. CI health checks</summary>

```sh
filter-repo-rs --analyze --analyze-json
```

Reachability note: object/path-heavy metrics in analyze output only consider objects reachable from refs.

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

Use an independent, complete clone per job. A normal full in-place rewrite removes `origin` and the CLI expires reflogs and runs GC by default. Explicit `--cleanup=none` skips both cleanup steps. Partial and separate-target rewrites skip automatic cleanup and preserve `origin`. Unselected refs, other clones, remote repositories, backups and retained reflogs can still expose old history. The CLI never pushes automatically.

Real rewrites retain safety checks. When an old marker requires confirmation, redirected or closed stdin fails promptly. Python git-filter-repo's marker format requires a fresh clone or investigation. A failed required step returns nonzero and can leave refs or the worktree partially updated. Stop the job and inspect the clone before continuing. There is no automatic rollback.

Real runs use `.git/filter-repo/`. Filter previews write optional reports under `.git/filter-repo/preview/` and leave existing rewrite files untouched.

- `commit-map` — old → new commit mapping. A pruned commit maps to an all-zero ID of the same width in the current checkout.
- `ref-map` — old → new reference mapping
- `already_ran` — marker written after a successful rewrite
- `report.txt` or `report.json` — optional summary with sample paths
- `windows-path-report.txt` — Windows path compatibility details (written automatically when paths are sanitized/skipped)

**Keep these files private.** Only `--dump-streams` enables `debug/fast-export.original` and `debug/fast-export.filtered` under the corresponding directory. Both can contain secrets, including removed content. Backups, older exports and detection drafts may also contain original data. Git garbage collection does not remove them. Review individual files before sharing.

## Limitations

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
