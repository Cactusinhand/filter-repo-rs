# filter-repo-core

This package contains the rewrite engine, repository analysis and detection
logic used by [filter-repo-rs](https://github.com/Cactusinhand/filter-repo-rs).
The workspace CLI and library provide Git access, preflight, rule loading
and presentation. Applications using the supported library entry point
should continue to call `filter_repo_rs::run(&Options)`.

The engine operates on byte streams and injected ports. Its interfaces
are versioned together with the adapters that use them. To run the core
tests independently, use `cargo test --locked -p filter-repo-core` from
the workspace root.
