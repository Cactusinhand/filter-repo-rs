# filter-repo-core

This package contains the rewrite engine, repository analysis and detection
logic used by [filter-repo-rs](https://github.com/Cactusinhand/filter-repo-rs).
The workspace CLI and library provide Git access, preflight, rule loading
and presentation. Applications can use `filter_repo_rs::run(&Options)`
or pass a validated plan to `filter_repo_rs::run_plan` for a structured result.

The engine operates on byte streams and injected ports. Its interfaces
evolve with the adapters that use them. Version 0.2.0 is paired with
`filter-repo-rs` 1.3.0 and includes structured warnings, preview match
counts and typed failure stages. Run the core tests independently with
`cargo test --locked -p filter-repo-core` from the workspace root.
