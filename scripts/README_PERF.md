# History integrity and performance

Build the release binary and run the checks from the workspace root with Python 3.10+
and a recent Git on Linux or macOS. The Python scripts use only the standard library.

```sh
cargo build --release --locked -p filter-repo-rs
python3 -B scripts/test_history_benchmark.py
python3 -B scripts/history_benchmark.py target/release/filter-repo-rs --case smoke
python3 -B scripts/history_benchmark.py target/release/filter-repo-rs --case dag10
```

## Reproducible histories

| Case | Commits | Merges | Branches | Tags |
| --- | ---: | ---: | ---: | ---: |
| `smoke` (default) | 4 | 1 | 1 | 4 |
| `dag10` | 10,000 | 1,000 | 101 | 300 |
| `dag100` | 100,000 | 10,000 | 1,001 | 3,000 |
| `dag300` | 300,000 | 30,000 | 2,001 | 6,000 |
| `dag1m` | 1,000,000 | 100,000 | 2,001 | 6,000 |

The small case exercises three independent roots, two joined only under an
annotated tag, plus a lightweight commit tag and both types of direct blob tag.
The larger fixtures use the same deterministic history as the dc53136 audit.
Each commit adds a distinct 512-byte blob under one of 128 paths. Every tenth
commit merges two diverging paths. Half the tags are annotated. Reserve several
GiB of temporary storage for the largest case.

```sh
python3 -B scripts/history_benchmark.py target/release/filter-repo-rs --case dag1m --repeat 3
```

For a real history, supply a trusted, complete, local bare clone with a symbolic
HEAD, branches and tags only. The seed must have no alternates or promisor packs.
Keep it idle during the run. Use `--rename old/:new/` for a pair of distinct
top-level directories. The default with `--seed` is `Documentation/:docs-audit/`.

```sh
seed_dir="$(mktemp -d)"
git clone --bare https://github.com/git/git.git "$seed_dir/git.git"
python3 -B scripts/history_benchmark.py target/release/filter-repo-rs --seed "$seed_dir/git.git"
```

The supplied seed remains in place. The script only invokes the tool in a fresh
bare clone under its own temporary directory, with no object hardlinks or
alternates. It disables automatic background maintenance and inherited Git
settings. The CLI runs with default preflight, pruning and cleanup. A pure
directory rename must preserve the original commit graph, including existing
empty commits. The script never checks out a seed's files or calls a network remote.

## Compare two builds

Pass a trusted reference executable with `--baseline` for changes expected to
preserve history exactly. Use the same host and an idle disk for both builds.

```sh
python3 -B scripts/history_benchmark.py target/release/filter-repo-rs \
  --baseline /path/to/previous/filter-repo-rs --case dag100 --repeat 4
```

Each round runs both binaries on separate copies of the same seed. The first
round starts with the baseline and the order reverses each round. An even repeat
count balances the order. Each copy must pass full verification. All outputs
must also agree on symbolic HEAD, ref names and object IDs (including annotated
tags), and the exact bytes of the commit and ref maps. A mismatch exits nonzero.

The top-level timings describe the candidate. `baseline` contains the reference
measurements. `comparison` reports the shared output fingerprint and percentage
changes in median time and median peak RSS. Negative values mean less time or
memory. An unavailable measurement produces `null` for that comparison.
Absolute time and memory limits apply to the candidate only. Without
`--baseline` the original single-build report format is unchanged.

## Reading a result

The script emits one JSON object on stdout. Save it outside the repository if
needed. Require both a zero exit status and `passed: true`. Every run checks the
entire commit map, each ordered parent list, all root trees, HEAD, tag and branch
names, embedded annotation names, types and mapped targets, then runs `git fsck --full --no-dangling`.
A direct blob tag must still point to the same blob. The verifier reconstructs
each expected root tree from the source, including subtree IDs, directory sort
order, byte-exact filenames and Git's historical `100664` to `100644` normalization
at the top level. It rejects collisions and a source directory absent from all
commits. This check covers directory renames and graph integrity. Commit messages,
signature validity, tag messages and secret removal need their own checks.

`median_seconds` covers the CLI from startup through exit. Fixture generation,
cloning and validation are outside the timer. `peak_main_mib` and `peak_tree_mib`
are sampled process RSS for the CLI and its descendants, respectively, at about
12 ms intervals. Shared pages can be counted more than once and short peaks
can be missed. Unavailable samples appear as null. Compare identical inputs,
flags, platforms, and Git versions. Optionally set `--max-seconds` for the
median or `--max-rss-mib` for the highest sampled process-tree peak on a
controlled runner. Configured limits fail the command on overrun or unavailable
memory data.

## CI and release checks

[History CI](../.github/workflows/history-integrity.yml) runs the verifier tests,
smoke case and 10k case on pull requests and pushes to main. The large job is
skipped on those events. Manually running that workflow on main also checks a
million-commit fixture and the current upstream git/git bare clone, three times
each. Check the recorded HEAD and ref counts because upstream changes.

On a version tag, [Release Binaries](../.github/workflows/cross-compile.yml)
passes the built Linux x64 archive to the same
[large history checks](../.github/workflows/large-history.yml). Both jobs must
succeed before GitHub Release publication. The checks use read-only repository
permissions and upload aggregate JSON. Compare `binary_sha256` with the SHA-256
of the extracted executable. Publishing to crates.io is a separate
step. Wait for the tag checks to pass before uploading either crate.

## Legacy local experiments

The older scripts below are exploratory helpers. Use the verified runner above
for regression checks. The legacy scripts assume disposable directories, use
fixed paths, and may remove old fixtures or operate on the current repository.
Run them only in a separate scratch workspace.

## Scripts

| Script | Description |
|--------|-------------|
| `perf_test.py` | Legacy small-fixture timing and CSV output |
| `memory_profile.sh` | Memory profiling script |
| `create-perf-test-repo.sh` | Create test repositories |
| `benchmark.sh` | Basic benchmark script |

## Test Scenarios

| Scenario | Commits | Description |
|----------|---------|-------------|
| tiny | 100 | Quick smoke test |
| small | 1,000 | Development testing |
| medium | 5,000 | CI/QA testing |
| large | 10,000 | Performance testing |
| huge | 50,000 | Stress testing |

## Test Types

| Test | Description |
|------|-------------|
| analyze | Repository analysis only |
| dryrun | Full filter with --dry-run |
| partial | Partial rewrite with path filter |

## Usage Examples

### Running Tests

```bash
# Run all scenarios with analyze test
python3 scripts/perf_test.py --scenario all --test analyze

# Run specific scenario with multiple tests
python3 scripts/perf_test.py --scenario medium --test analyze --test dryrun

# Clean up test repos after
python3 scripts/perf_test.py --scenario small --clean
```

## Results

Legacy CSV results are written under
- `scripts/perf_results/perf_results_*.csv`

CSV format includes:
- timestamp
- scenario
- repo_commits
- repo_size_mb
- test_name
- duration_sec
- peak_memory_mb
- exit_code
- success

## Comparing Results

```bash
# Compare two runs
python3 scripts/perf_test.py --compare
```

## Troubleshooting

### Out of memory

If tests fail due to memory:
1. Use smaller scenarios (tiny/small)
2. Increase system swap
3. Profile memory with Instruments (macOS)

### Test repo creation fails

Ensure you have:
- Git installed
- Sufficient disk space (~1GB per 10k commits)
- Write permissions to /tmp

## Adding New Tests

To add new test scenarios, edit `perf_test.py`:

```python
# Add new scenario size
SIZES = {
    ...
    "custom": 50000,
}

# Add new test type
if "mype" in tests:
    tester.run_test(repo_path, "mytest", ["--myargs"], scenario)
```
