# filter-repo-rs

Rewrite Git history to remove files, replace sensitive text, or move a directory to the repository root. Preview the scope before running a rewrite.

## Install

Use stable Rust and have Git on PATH.

```sh
cargo install filter-repo-rs --version '=1.1.0' --locked
git --version
filter-repo-rs --version
```

## Preview the history of one branch

Run in an independent full clone. This example counts changes under `data/` in local `main` and shows how many changes would remain selected after inversion.

```sh
filter-repo-rs --preview-json --refs refs/heads/main --path data/ --invert-paths
```

Read the exit status first. On success, stdout contains one JSON object with `status` set to `matched` or `no_match`. On failure, check `stage` and stderr. `counts.matched` counts original file changes before inversion. `counts.selected` counts changes after inversion. Neither predicts how many commit IDs will change.

Repeat `--refs` for each revision. Omitting the flag selects all refs. Path matching uses byte prefixes. For an exact file use `--path-regex '^docs/secret\.md$'`.

## Rewrite safely

- Start each job in a new clone. A normal full in-place rewrite removes `origin` and performs cleanup. Partial rewrites stay local and may leave other refs pointing to old history.
- In this checkout, size and ID filters also remove selected tags that point at a discarded blob. Review the tag count and signature warnings before publishing. Verify an independent backup before using `--force`.
- Secret detection creates a private draft even in dry-run mode and refuses to overwrite an existing file. Review the draft outside the clone before using it for file and message replacements.
- Filter previews leave rewrite maps and markers untouched. Optional reports use `.git/filter-repo/preview/`.
- Leave out `--no-data` when using `--replace-text`. Store one full blob ID per line for `--strip-blobs-with-ids`, matching the repository format. Use the same object format for both repositories.
- Rust callers selecting specific `Options.refs` get a partial rewrite. The default `["--all"]` means a full rewrite unless `partial` is set.
- Only `--dump-streams` writes raw debug exports. They can contain removed data. Inspect reports, old exports, backups and detection drafts before sharing.
- Stop on any failure. Some refs may already have changed. There is no automatic rollback or push.

[Full guide](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.1.0/README.md) · [中文文档](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.1.0/README.zh-CN.md) · [Keep the latest data snapshot](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.1.0/filter-repo-rs/examples/keep-latest-data.sh) · [Release notes](https://github.com/Cactusinhand/filter-repo-rs/releases/tag/v1.1.0)

## License

MIT. Inspired by [git-filter-repo](https://github.com/newren/git-filter-repo).
