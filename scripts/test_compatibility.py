"""Compare the two CLIs on disposable, independently cloned Git histories."""

import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import shutil
import subprocess
import unittest

from history_benchmark import ENV, git, workspace


def invoke(repo, executable, *args):
    return subprocess.run(
        [executable, *args], cwd=repo, env=ENV, stdin=subprocess.DEVNULL,
        capture_output=True, timeout=60,
    )


def snapshot(repo):
    return (
        git(repo, "show-ref", "--head"),
        git(repo, "symbolic-ref", "HEAD"),
        git(repo, "ls-files", "-s"),
        git(repo, "status", "--porcelain"),
        (repo / ".git/config").read_bytes(),
    )


def changes(repo, path):
    return int(git(repo, "rev-list", "--count", "--all", "--", path))


class Compatibility(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.root = stack.enter_context(workspace())
        self.seed = self.root / "seed"
        git(self.root, "init", "-q", "-b", "main", self.seed)

    def commit(self, subject, files):
        for name, data in files.items():
            path = self.seed / name
            if data is None:
                path.unlink()
            else:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)
        git(self.seed, "add", "-A")
        git(self.seed, "commit", "-qm", subject)
        return git(self.seed, "rev-parse", "HEAD")

    def pair(self):
        original = snapshot(self.seed)
        repos = []
        for name in ("rust", "python"):
            repo = self.root / name
            git(self.root, "clone", "--quiet", "--no-local", self.seed, repo)
            self.assertEqual(git(repo, "rev-parse", "HEAD"), git(self.seed, "rev-parse", "HEAD"))
            repos.append(repo)
        self.addCleanup(lambda: self.assertEqual(snapshot(self.seed), original))
        return repos

    def rewrite(self, repo, *args):
        out = invoke(repo, self.tools[repo.name], *args)
        self.assertEqual(out.returncode, 0, (repo.name, args, out.stderr[-800:]))
        git(repo, "fsck", "--full", "--no-dangling")
        return out.stdout

    def path_history(self):
        self.commit("initial", {
            "keep": b"a", "docs/name": b"one", "docs/name.bak": b"historical",
        })
        self.commit("update", {
            "keep": b"b", "docs/name": b"two", "docs/name.bak": None,
        })

    def preview(self, repo, *args):
        before = snapshot(repo)
        rust = repo.name == "rust"
        extra = ("--preview-json", "--dump-streams") if rust else ()
        stdout = self.rewrite(repo, "--dry-run", *extra, *args)
        self.assertEqual(snapshot(repo), before)
        directory = repo / ".git/filter-repo"
        for name in ("already_ran", "commit-map", "ref-map"):
            self.assertFalse((directory / name).exists())
        if rust:
            directory /= "preview/debug"
        # Only the generated fixture contains these exact, unquoted ASCII paths.
        stream = (directory / "fast-export.filtered").read_bytes()
        paths = [line.rsplit(b" ", 1)[-1] for line in stream.splitlines()
                 if line.startswith((b"M ", b"D "))]
        return paths, json.loads(stdout)["counts"] if rust else None

    def test_C1_literal_inversion_checks_history_even_when_tips_agree(self):
        self.path_history()
        rust, python = self.pair()
        flags = ("--path", "docs/name", "--invert-paths")
        paths, counts = self.preview(rust, *flags)
        self.assertEqual(counts, {"total": 6, "matched": 4, "selected": 2})
        self.assertEqual(paths, [b"keep", b"keep"])
        paths, _ = self.preview(python, *flags)
        self.assertEqual(paths.count(b"docs/name.bak"), 2)
        for repo in (rust, python):
            self.rewrite(repo, *flags)
            self.assertEqual(git(repo, "ls-tree", "--name-only", "HEAD"), b"keep")
            self.assertEqual(changes(repo, "docs/name"), 0)
        # Known difference: Rust matches a byte prefix, upstream a path boundary.
        self.assertEqual(
            (changes(rust, "docs/name.bak"), changes(python, "docs/name.bak")), (0, 2)
        )

    def test_C1_anchored_regex_preserves_the_same_prefix_history(self):
        self.path_history()
        rust, python = self.pair()
        flags = ("--path-regex", "^docs/name$", "--invert-paths")
        paths, counts = self.preview(rust, *flags)
        self.assertEqual(counts, {"total": 6, "matched": 2, "selected": 4})
        self.assertEqual(paths, self.preview(python, *flags)[0])
        for repo in (rust, python):
            self.rewrite(repo, *flags)
            self.assertEqual(changes(repo, "docs/name"), 0)
            self.assertEqual(changes(repo, "docs/name.bak"), 2)
        self.assertEqual(git(rust, "show-ref", "--head"), git(python, "show-ref", "--head"))

    def test_C1_directory_selection_and_rename(self):
        self.path_history()
        rust, python = self.pair()
        for repo in (rust, python):
            self.rewrite(repo, "--path", "docs/", "--path-rename", "docs/:manual/")
            self.assertEqual(git(repo, "ls-tree", "-r", "--name-only", "HEAD"), b"manual/name")
            self.assertEqual(git(repo, "show", "HEAD^:manual/name.bak"), b"historical")
        self.assertEqual(git(rust, "show-ref", "--head"), git(python, "show-ref", "--head"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rust", type=Path, required=True, help="built filter-repo-rs executable")
    parser.add_argument("--reference", type=Path, default=shutil.which("git-filter-repo"),
                        help="upstream git-filter-repo executable")
    parser.add_argument("--group", help="run just one group, e.g. C1")
    args = parser.parse_args()
    if not args.reference:
        parser.error("install git-filter-repo or supply --reference")
    Compatibility.tools = {"rust": args.rust.resolve(), "python": args.reference.resolve()}
    with workspace() as root:
        print(git(root, "--version").decode(), flush=True)
        for name, exe in Compatibility.tools.items():
            if not exe.is_file():
                parser.error(f"missing {name} executable")
            version = invoke(root, exe, "--version")
            if version.returncode:
                parser.error(f"cannot determine {name} version")
            print(name, version.stdout.decode().strip(), flush=True)
    loader = unittest.TestLoader()
    if args.group:
        loader.testNamePatterns = [f"*.test_{args.group}_*"]
    suite = loader.loadTestsFromTestCase(Compatibility)
    if not suite.countTestCases():
        parser.error("no matching compatibility cases")
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    raise SystemExit(main())
