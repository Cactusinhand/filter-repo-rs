# filter-repo-core

This package contains the rewrite engine, repository analysis and detection
logic used by [filter-repo-rs](https://github.com/Cactusinhand/filter-repo-rs).
The workspace CLI and library provide Git access, preflight, rule loading
and presentation. Applications can use `filter_repo_rs::run(&Options)`
or pass a validated plan to `filter_repo_rs::run_plan` for a structured result.

The engine operates on byte streams and injected ports. Its interfaces
evolve with the adapters that use them. Version 0.2.1 is paired with
`filter-repo-rs` 1.3.1 and includes structured warnings, preview match
counts and typed failure stages. Custom history adapters can implement
`HistorySource::validate_commit_records` to borrow the original commit IDs
and marks without allocating a copy for the older `validate_commits` hook.
Run the core tests independently with
`cargo test --locked -p filter-repo-core` from the workspace root.

For real rewrites, the engine calls `Cleanup::check_locks`,
`ArtifactStore::prepare_publication` and `ReportSink::stage_reports` before
`RefStore::publish`. File adapters can prepare outputs privately and publish
them after checkout. The lock and report staging hooks default to no-ops for
adapters without those requirements. Previews skip all three preparation
hooks and call `ReportSink::write_reports` with `dry_run` set.
