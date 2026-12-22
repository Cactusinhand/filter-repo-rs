#!/bin/sh
# Usage: sh filter-repo-rs/examples/keep-latest-data.sh "$PWD/target/release/filter-repo-rs" SOURCE
# Requires Git >= 2.23 and a trusted source with a tracked data/ tree on main.
# Only local main is rewritten. Other refs still retain the original history.
# Stdout carries the preview. Check the script's exit status for final success.
set -eu

fail() {
    printf '%s\n' "$1" >&2
    exit 1
}

[ "$#" -eq 2 ] || fail "Usage: $0 /absolute/path/to/filter-repo-rs SOURCE"
tool=$1
case "$tool" in
    /*) ;;
    *) fail "The binary path must be absolute." ;;
esac
unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE GIT_OBJECT_DIRECTORY
unset GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_NAMESPACE FRRS_DEBUG FILTER_REPO_RS_CONFIG
export GIT_TERMINAL_PROMPT=0
git --version >&2
version=$("$tool" --version)
[ "$version" = "filter-repo-rs 1.3.0" ] || fail "This example requires filter-repo-rs 1.3.0."

clone=$(mktemp -d "${TMPDIR:-/tmp}/filter-repo-rs.XXXXXXXX")
printf 'Disposable clone: %s\n' "$clone" >&2
git clone --quiet --no-local --origin origin --branch main -- "$2" "$clone" >&2
CDPATH='' cd "$clone"
[ "$(git rev-parse --is-shallow-repository)" = false ] || fail "Full history required."
ref=refs/heads/main
[ "$(git symbolic-ref HEAD)" = "$ref" ] || fail "Expected the main branch."
original=$(git rev-parse "$ref")
tree=$(git rev-parse "$original^{tree}")
[ "$(git cat-file -t "$original:data")" = tree ] || fail "Expected a tracked data/ directory."

# Use the same empty TOML input for both calls, even if the clone tracks a config.
# Keep empty commits so a data-only history still has a branch to restore onto.
set -- --config /dev/null --refs "$ref" --path data/ --invert-paths --prune-empty never
"$tool" --preview-json "$@"
"$tool" "$@" >&2
[ "$(git symbolic-ref HEAD)" = "$ref" ] || fail "Unexpected branch after rewrite."
[ "$(git rev-parse refs/remotes/origin/main)" = "$original" ] || fail "origin/main changed."

data_changes() {
    git rev-list --count --full-history "$ref" -- data/
}
[ "$(data_changes)" = 0 ] || fail "Historical data/ changes remain."

# Restore the entire tracked directory, including dotfiles, symlinks and file modes.
# The original commit remains reachable through origin/main in this partial rewrite.
git restore --source="$original" --staged --worktree -- data/ >&2
git -c user.name='Snapshot example' -c user.email=snapshot@example.invalid \
    commit --quiet --no-gpg-sign -m 'Restore the latest data/ snapshot' >&2
[ "$(git rev-parse "$ref^{tree}")" = "$tree" ] || fail "Root tree changed."
[ "$(data_changes)" = 1 ] || fail "Expected exactly one data/ change."
printf 'Verified main tree %s and one data/ change. No push performed.\n' "$tree" >&2
