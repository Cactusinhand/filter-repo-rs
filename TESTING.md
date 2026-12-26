# Testing Policy

This repository treats testing as a release gate, not a best effort.

## Definition Of Done

A change is not done until all of the following are true:

1. A failing test exists first for behavior changes (TDD red phase).
2. The implementation is minimal and makes that test pass (green phase).
3. Existing relevant tests still pass (regression check).
4. CLI-facing behavior is covered by behavior-style integration tests (BDD style).

## Required Test Types

Use the smallest combination that fully proves the change:

- Unit tests: pure logic and parsing behavior.
- Integration tests: end-to-end CLI behavior under `filter-repo-rs/tests/`.
- Regression tests: every bugfix adds at least one test that would fail before the fix.
- Stress/memory tests: critical resource paths and repeated operations.

## TDD Workflow (Mandatory For Feature/Bugfix Changes)

1. Write a failing test first.
2. Run only that test and confirm it fails for the expected reason.
3. Implement the smallest fix.
4. Re-run the focused test, then the relevant suite.
5. Before merge, run full regression.

If a change is pure refactor with no behavior change, prove equivalence with existing tests and add coverage only when a gap is found.

## BDD Style For CLI Tests

Integration tests should be scenario-oriented:

- Name tests by outcome/behavior, not implementation details.
- Prefer explicit setup + action + assertion flow.
- Cover both success and failure modes for user-facing flags and workflows.

Recommended naming style:

- `given_<context>_when_<action>_then_<outcome>`
- Or equivalent behavior sentence style already used in this repo.

## Commands

From repository root:

```bash
# Fast local signal
cargo test -p filter-repo-core --locked
cargo test -p filter-repo-rs --locked --lib

# Focused integration area
cargo test -p filter-repo-rs --test stream

# Architecture, publication order and failure recovery
cargo test --locked -p filter-repo-core --test architecture
cargo test --locked -p filter-repo-core --lib rewrite_tests
cargo test --locked -p filter-repo-rs --test architecture --test finalize_failures --test already_ran_integration -- --test-threads=1
cargo test --locked -p filter-repo-rs --lib -- artifacts:: import_marks::tests report_files::tests reports::tests import::tests rewrite::tests

# CLI and Rust library contracts on Linux, macOS and Windows
cargo test --locked -p filter-repo-rs --test preview --test library_compat --test run_plan --test object_format --test signature_policy -- --test-threads=1

# POSIX example on Linux and macOS
cargo test --locked -p filter-repo-rs --test keep_latest_data -- --test-threads=1

# Local release scripts on Linux and macOS with Bash, Python 3 and rsync
python3 -B scripts/test_release_scripts.py

# Optional comparison with upstream git-filter-repo in fresh local clones
cargo build --locked --release -p filter-repo-rs
python3 -B scripts/test_compatibility.py --rust target/release/filter-repo-rs

# Memory/stress suite (stable mode)
cargo test -p filter-repo-rs --test memory -- --test-threads=1

# Check the history verifier and optionally compare two builds of the same behavior
python3 -B scripts/test_history_benchmark.py
if [ -n "${BASELINE:-}" ]; then
  python3 -B scripts/history_benchmark.py target/release/filter-repo-rs --baseline "$BASELINE" --case dag10 --repeat 4
fi

# Verify the packaged crates together, including the core dependency
cargo package --workspace --locked

# CI-parity full regression (integration suites isolated)
set -euo pipefail
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked --lib --bins -- --test-threads=1
cargo test --workspace --locked --doc
for test_file in filter-repo-core/tests/*.rs filter-repo-rs/tests/*.rs; do
  package="${test_file%%/*}"
  suite="$(basename "$test_file" .rs)"
  cargo test --locked -p "$package" --test "$suite" -- --test-threads=1
done
git diff --check
```

For changes to plan execution, exercise the public API from an integration
test. Change or delete rules after validation, then check the actual rewritten
history. Compare independent clones for HEAD, refs, backup scope, both maps
and reports. Test stdout, stderr and changes of working directory in a child
process. Keep all rewrite fixtures in disposable repositories. The doc tests
also check that callers cannot mutate or reuse a validated plan.

The adapter architecture suite scans Rust tokens across source files, including
new nested modules. The general checks restrict access to CLI options and
terminal output. Focused checks also enforce the separation of rule preparation,
Git transport, recovery and report rendering. Keep a regression fixture for
each scanner fix. Exercise the actual order of effects with the in-memory
ports and disposable Git repositories.

The compatibility tests require Python 3.10+ and a trusted installation of
upstream `git-filter-repo` (reference version 2.47.0). Supply `--reference PATH`
to select a specific executable or `--group C1` to run only the path cases.
No existing repository is accepted as test input. The [compatibility matrix](docs/compatibility.md)
records expected differences. Review changed outcomes before updating expectations.

If offline package verification resolves an older registry copy of the same
core version, retry `cargo package --workspace --locked` with an isolated
`CARGO_HOME` and registry access. Verify the core archive against the checksum
in the packaged CLI lockfile. Give a changed core a fresh version before
publishing and update the CLI's exact dependency.

## Flaky Test Policy

Flaky tests are treated as defects:

1. Reproduce and capture failure mode.
2. Fix root cause or isolate deterministic environment behavior.
3. Do not merge by silently skipping unstable coverage.

Test helper code may include bounded retries for transient system-level process spawn errors, but must never hide assertion failures or application errors.

## Fake Secret Fixtures

GitHub push protection scans all blob objects in a packfile, not just files that
look production-facing. That means test and benchmark fixtures can block a push
if they contain a complete provider-style secret pattern as a single string
literal, even when the value is obviously fake.

### Rule

Never write a complete fake secret as one contiguous literal in:

- `filter-repo-core/tests/**` and `filter-repo-rs/tests/**`
- `filter-repo-rs/benches/**`
- `#[cfg(test)]` code under either package’s `src/**`

Instead, construct the value at runtime by splitting at the fixed prefix and
joining the parts back together in code.

### Preferred Pattern

For CLI tests and benchmarks, use `filter-repo-rs/tests/common/fake_secrets.rs` whenever
possible. If a new fixture is needed, add it there instead of hand-rolling the
same pattern in multiple test files.

### Examples

Use placeholders such as `<synthetic-token>` and `<example-webhook>` in
documentation. Construct test inputs at runtime, including in examples
that explain what to avoid.

```rust
let slack: Vec<u8> =
    [b"xoxb" as &[u8], b"-123456789012-1234567890123-AbCdEfGhIjKlMnOpQrStUvWx"].concat();
```

```rust
let domain = ["hooks", "slack", "com"].join(".");
let url = format!("https://{}/services/T12345678/B12345678/abcdefghij", domain);
```

### Where To Split

Split immediately after the fixed prefix that a detector keys on, for example:

- `AKIA`
- `ghp_`
- `xoxb`
- `sk-`
- `sk-proj-`
- `glpat-`
- `AIza`

The goal is simple: the full pattern must not appear contiguously in the source
file, but the runtime value must still exercise the real detection logic.

### If Push Protection Blocks A Commit

1. Find the file and literal reported by GitHub.
2. Replace the full literal with helper-based or split-part construction.
3. Re-run the affected tests.
4. Amend or recreate the commit, depending on the branch state and workflow.
