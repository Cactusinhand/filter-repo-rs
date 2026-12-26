"""Compare the two CLIs on disposable, independently cloned Git histories."""

import argparse
import json
import shutil
import subprocess
import unittest
from contextlib import ExitStack
from pathlib import Path

from history_benchmark import ENV, changed_fields, git, workspace


def invoke(repo, executable, *args):
    return subprocess.run(
        [executable, *args],
        cwd=repo,
        env=ENV,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        check=False,  # Several cases assert a specific failure and its side effects.
        timeout=60,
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
    tools = None

    @classmethod
    def setUpClass(cls):
        if cls.tools is None:
            raise unittest.SkipTest(
                "invoke test_compatibility.py with --rust to compare installed tools"
            )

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

    def pair(self, group="."):
        original = snapshot(self.seed)
        repos = []
        for name in ("rust", "python"):
            repo = self.root / group / name
            repo.parent.mkdir(exist_ok=True)
            git(self.root, "clone", "--quiet", "--no-local", self.seed, repo)
            self.assertEqual(
                git(repo, "rev-parse", "HEAD"), git(self.seed, "rev-parse", "HEAD")
            )
            repos.append(repo)
        self.addCleanup(lambda: self.assertEqual(snapshot(self.seed), original))
        return repos

    def rewrite(self, repo, *args):
        out = invoke(repo, self.tools[repo.name], *args)
        self.assertEqual(out.returncode, 0, (repo.name, args, out.stderr[-800:]))
        git(repo, "fsck", "--full", "--no-dangling")
        return out.stdout

    def assert_same_refs(self, rust, python):
        # The same tip IDs imply the same reachable trees and ordered parents.
        for command in (("show-ref", "--head"), ("symbolic-ref", "HEAD")):
            self.assertEqual(git(rust, *command), git(python, *command))

    def path_history(self):
        self.commit(
            "initial",
            {
                "keep": b"a",
                "docs/name": b"one",
                "docs/name.bak": b"historical",
            },
        )
        self.commit(
            "update",
            {
                "keep": b"b",
                "docs/name": b"two",
                "docs/name.bak": None,
            },
        )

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
        paths = [
            line.rsplit(b" ", 1)[-1]
            for line in stream.splitlines()
            if line.startswith((b"M ", b"D "))
        ]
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
        self.assert_same_refs(rust, python)

    def test_C1_directory_selection_and_rename(self):
        self.path_history()
        rust, python = self.pair()
        for repo in (rust, python):
            self.rewrite(repo, "--path", "docs/", "--path-rename", "docs/:manual/")
            self.assertEqual(
                git(repo, "ls-tree", "-r", "--name-only", "HEAD"), b"manual/name"
            )
            self.assertEqual(git(repo, "show", "HEAD^:manual/name.bak"), b"historical")
        self.assert_same_refs(rust, python)

    def test_C1_literal_rename_and_historical_sibling(self):
        self.path_history()
        rust, python = self.pair()
        for repo in (rust, python):
            self.rewrite(repo, "--path-rename", "docs/name:docs/moved")
            self.assertEqual(git(repo, "show", "HEAD:docs/moved"), b"two")
            self.assertEqual(changes(repo, "docs/name"), 0)
        self.assertEqual(changes(rust, "docs/moved.bak"), 2)
        self.assertEqual(changes(python, "docs/name.bak"), 2)

    def test_C1_glob_inversion(self):
        self.path_history()
        rust, python = self.pair()
        for repo in (rust, python):
            self.rewrite(repo, "--path-glob", "docs/*.bak", "--invert-paths")
            self.assertEqual(changes(repo, "docs/name.bak"), 0)
            self.assertEqual(changes(repo, "docs/name"), 2)
        self.assert_same_refs(rust, python)

    def test_C1_id_only_dumps_still_expose_names_and_subjects(self):
        self.commit("private subject", {"docs/private": b"private bytes"})
        rust, python = self.pair()
        before = snapshot(rust)
        args = ("--dry-run", "--path-rename", "docs/:copy/")
        self.rewrite(rust, *args)
        debug = rust / ".git/filter-repo/preview/debug"
        self.assertFalse(debug.exists())
        self.rewrite(rust, *args, "--dump-streams")
        for dump in ("fast-export.original", "fast-export.filtered"):
            self.assertIn(b"private bytes", (debug / dump).read_bytes())
        self.rewrite(rust, *args, "--dump-streams", "--no-data")
        self.rewrite(python, *args)
        for suffix, name in [
            ("original", b"docs/private"),
            ("filtered", b"copy/private"),
        ]:
            filename = "fast-export." + suffix
            for directory in (debug, python / ".git/filter-repo"):
                ids = (directory / filename).read_bytes()
                self.assertIn(name, ids)
                self.assertIn(b"private subject", ids)
                self.assertNotIn(b"private bytes", ids)
        self.assertEqual(snapshot(rust), before)

    def test_C2_prune_an_irrelevant_commit_but_keep_ordered_merge_parents(self):
        self.commit("root", {"src/base": b"base"})
        self.commit("pruned", {"other": b"omit"})
        git(self.seed, "branch", "topic")
        self.commit("left", {"src/main": b"left"})
        git(self.seed, "checkout", "-q", "topic")
        self.commit("right", {"src/topic": b"right"})
        git(self.seed, "checkout", "-q", "main")
        git(self.seed, "merge", "-q", "--no-ff", "-m", "merge", "topic")
        rust, python = self.pair()
        for repo in (rust, python):
            self.rewrite(repo, "--path", "src/", "--prune-empty", "auto")
            self.assertEqual(git(repo, "rev-list", "--count", "--all"), b"4")
            self.assertEqual(git(repo, "log", "-1", "--format=%s", "HEAD^1"), b"left")
            self.assertEqual(git(repo, "log", "-1", "--format=%s", "HEAD^2"), b"right")
            self.assertEqual(changes(repo, "other"), 0)
        self.assert_same_refs(rust, python)

    def test_C2_newly_redundant_side_collapses_to_surviving_parent(self):
        self.commit("base", {"src/f": b"old"})
        git(self.seed, "branch", "side")
        self.commit("first", {"src/f": b"latest"})
        git(self.seed, "checkout", "-q", "side")
        self.commit("ignored", {"old": b"unrelated"})
        git(self.seed, "checkout", "-q", "main")
        git(self.seed, "merge", "-q", "--no-ff", "-m", "merge", "side")
        git(self.seed, "tag", "-a", "merged", "-m", "merged")
        rust, python = self.pair()
        for repo in (rust, python):
            self.rewrite(repo, "--path", "src/")
            self.assertEqual(git(repo, "rev-list", "--count", "--all"), b"2")
            self.assertEqual(git(repo, "log", "-1", "--format=%s", "HEAD"), b"first")
            self.assertEqual(git(repo, "show", "merged:src/f"), b"latest")
        self.assert_same_refs(rust, python)

    def test_C2_retained_merge_resolution_includes_the_surviving_side(self):
        # Reduced from Redis. Both tips lose a source-only change. The merge
        # still has its own resolution and must also include the side's files.
        self.commit("root", {"doc": b"root", "src/a": b"old"})
        git(self.seed, "branch", "side")
        self.commit("pruned main", {"src/a": b"main"})
        git(self.seed, "checkout", "-q", "side")
        self.commit("side change", {"doc": b"side", "also": b"new"})
        self.commit("pruned side", {"src/b": b"side"})
        git(self.seed, "checkout", "-q", "main")
        git(self.seed, "merge", "--no-commit", "--no-ff", "side")
        self.commit("resolution", {"extra": b"merged"})
        git(self.seed, "tag", "-a", "joined", "-m", "joined")
        root = git(self.seed, "commit-tree", "HEAD^{tree}", data=b"other\n")
        git(self.seed, "update-ref", "refs/heads/history", root)
        modes = {
            "auto": (),
            "no-ff": ("--no-ff",),
            "never": ("--prune-empty", "never", "--prune-degenerate", "never"),
        }
        for mode, options in modes.items():
            with self.subTest(mode=mode):
                rust, python = self.pair(mode)
                for repo in (rust, python):
                    self.rewrite(repo, "--path", "src/", "--invert-paths", *options)
                    self.assertEqual(changes(repo, "src/"), 0)
                    self.assertEqual(
                        git(repo, "rev-parse", "HEAD^2"), git(repo, "rev-parse", "side")
                    )
                    first = b"pruned main" if mode == "never" else b"root"
                    self.assertEqual(
                        git(repo, "log", "-1", "--format=%s", "HEAD^1"), first
                    )
                    self.assertEqual(
                        git(repo, "rev-parse", "joined^{}"),
                        git(repo, "rev-parse", "HEAD"),
                    )
                    self.assertEqual(
                        git(repo, "rev-list", "--all", "--count", "--max-parents=0"),
                        b"2",
                    )
                    self.assertEqual(git(repo, "show", "HEAD:extra"), b"merged")
                    if repo == python and mode == "auto":
                        self.assertEqual(git(repo, "show", "HEAD:doc"), b"root")
                        self.assertEqual(git(repo, "ls-tree", "HEAD", "also"), b"")
                    else:
                        # The unrelated root has exactly the intended projected tree.
                        self.assertEqual(
                            git(repo, "rev-parse", "HEAD^{tree}"),
                            git(repo, "rev-parse", "history^{tree}"),
                        )
                        self.assertEqual(git(repo, "show", "HEAD:doc"), b"side")
                        self.assertEqual(git(repo, "show", "HEAD:also"), b"new")
                if mode != "auto":
                    self.assert_same_refs(rust, python)

    def test_C3_distinguish_numeric_messages_parent_propagation_and_tag_aliases(self):
        # Fixed identity, timestamp and contents give this SHA-1 prefix.
        original = self.commit("input 111", {"src/name": b"root"})
        self.assertEqual(original[:8], b"84026077")
        self.commit("chore 84026077", {"src/name": b"one"})
        self.commit("commit 84026077", {"src/name": b"two"})
        self.commit("unchanged", {"src/name": b"three"})
        message = "chore 84026077\n\ncommit 84026077"
        git(self.seed, "tag", "-a", "release", "-m", message)
        git(
            self.seed,
            "update-ref",
            "refs/tags/alias",
            git(self.seed, "rev-parse", "release"),
        )
        rust, python = self.pair()
        for repo in (rust, python):
            self.rewrite(repo, "--path-rename", "src/:dst/")
        new = git(rust, "rev-parse", "HEAD~3")[:8]
        self.assertNotEqual(new, original[:8])
        self.assertEqual(
            git(rust, "log", "-1", "--format=%s", "HEAD~2"), b"chore 84026077"
        )
        self.assertEqual(
            git(python, "log", "-1", "--format=%s", "HEAD~2"), b"chore " + new
        )
        self.assertEqual(
            git(rust, "log", "-1", "--format=%s", "HEAD~1"), b"commit " + new
        )
        for depth, fields in enumerate([{"parent"}, {"parent"}, {"message"}, set()]):
            pair = [
                git(repo, "cat-file", "commit", f"HEAD~{depth}", raw=True)
                for repo in (rust, python)
            ]
            self.assertEqual(changed_fields(*pair), fields)
        tags = [
            git(repo, "cat-file", "tag", "alias", raw=True) for repo in (rust, python)
        ]
        self.assertEqual(changed_fields(*tags), {"object", "tag", "message"})
        self.assertIn(b"\ntag release\n", tags[0])
        self.assertTrue(tags[0].endswith(b"chore 84026077\n\ncommit " + new + b"\n"))
        self.assertIn(b"\ntag alias\n", tags[1])

    def test_C3_annotated_and_lightweight_tags_and_branches(self):
        self.commit("base", {"src/f": b"old"})
        git(self.seed, "tag", "-a", "release-1", "-m", "release")
        git(self.seed, "branch", "topic")
        self.commit("tip", {"src/f": b"latest"})
        git(self.seed, "tag", "release-latest")
        rust, python = self.pair()
        for repo in (rust, python):
            self.rewrite(
                repo, "--path-rename", "src/:dst/", "--tag-rename", "release-:v"
            )
            self.assertEqual(git(repo, "symbolic-ref", "HEAD"), b"refs/heads/main")
            self.assertEqual(git(repo, "tag", "-l"), b"v1\nvlatest")
            self.assertEqual(git(repo, "cat-file", "-t", "v1"), b"tag")
            self.assertEqual(git(repo, "cat-file", "-t", "vlatest"), b"commit")
            self.assertEqual(git(repo, "show", "topic:dst/f"), b"old")
            self.assertEqual(git(repo, "show", "vlatest:dst/f"), b"latest")
            self.assertEqual(git(repo, "remote"), b"")
        self.assert_same_refs(rust, python)

    def test_C3_branch_rename_and_ref_map_meanings(self):
        oid = self.commit("tip", {"keep": b"ok"})
        git(self.seed, "branch", "topic")
        git(self.seed, "tag", "release-1")
        rust, python = self.pair()
        flags = ("--tag-rename", "release-:v")
        self.rewrite(rust, *flags, "--branch-rename", "topic:work")
        self.rewrite(
            python,
            *flags,
            "--refname-callback",
            'return b"refs/heads/work" if refname == b"refs/heads/topic" else refname',
        )
        self.assert_same_refs(rust, python)
        self.assertEqual(git(rust, "symbolic-ref", "HEAD"), b"refs/heads/main")
        self.assertEqual(git(rust, "rev-parse", "work"), oid)
        self.assertEqual(git(rust, "rev-parse", "v1"), oid)
        path = ".git/filter-repo/ref-map"
        self.assertEqual(
            (rust / path).read_bytes().splitlines(),
            [
                b"refs/heads/topic refs/heads/work",
                b"refs/tags/release-1 refs/tags/v1",
            ],
        )
        deleted = [oid, b"0" * len(oid)]
        rows = [row.split() for row in (python / path).read_bytes().splitlines()]
        self.assertIn([*deleted, b"refs/heads/topic"], rows)
        self.assertIn([*deleted, b"refs/tags/release-1"], rows)

    def test_C4_replace_messages_contents_and_identities(self):
        self.commit("old issue", {"data": b"old value\n"})
        git(self.seed, "tag", "-a", "v1", "-m", "old annotation")
        rules = self.root / "rules"
        rules.write_bytes(b"old==>new\n")
        mailmap = self.root / "mailmap"
        mailmap.write_bytes(
            b"Mapped <mapped@example.invalid> <audit@example.invalid>\n"
        )
        rust, python = self.pair()
        for repo in (rust, python):
            self.rewrite(
                repo,
                "--replace-text",
                rules,
                "--replace-message",
                rules,
                "--mailmap",
                mailmap,
            )
            self.assertEqual(git(repo, "show", "HEAD:data"), b"new value")
            self.assertEqual(
                git(repo, "log", "-1", "--format=%s %an %ce"),
                b"new issue Mapped mapped@example.invalid",
            )
            self.assertEqual(
                git(repo, "rev-parse", "v1^{}"), git(repo, "rev-parse", "HEAD")
            )
        self.assertEqual(
            git(rust, "rev-parse", "HEAD"), git(python, "rev-parse", "HEAD")
        )
        # Only the annotated tag's identity differs. Check the entire tag.
        before = b"tagger Audit <audit@example.invalid>"
        after = b"tagger Mapped <mapped@example.invalid>"
        tag = git(rust, "cat-file", "tag", "v1")
        self.assertIn(before, tag)
        self.assertTrue(tag.endswith(b"\n\nnew annotation"))
        self.assertEqual(
            tag.replace(before, after), git(python, "cat-file", "tag", "v1")
        )

    def test_C4_replacement_can_match_binary_bytes(self):
        binary = b"\x00\xffcurl_easy_\n"
        self.commit("binary", {"binary": binary, "text": b"curl_easy_"})
        self.commit("descendant", {"another": b"unchanged"})
        rules = self.root / "rules"
        rules.write_bytes(b"curl_easy_==>sample_easy_\n")
        for mode in ["default", "all-bytes"]:
            rust, python = self.pair(mode)
            self.rewrite(rust, "--replace-text", rules)
            if mode == "default":
                self.rewrite(python, "--replace-text", rules)
            else:
                self.rewrite(
                    python,
                    "--blob-callback",
                    'blob.data = blob.data.replace(b"curl_easy_", b"sample_easy_")',
                )
                self.assert_same_refs(rust, python)
            for repo in (rust, python):
                expected = (
                    binary
                    if mode == "default" and repo == python
                    else b"\x00\xffsample_easy_\n"
                )
                for rev in ["HEAD", "HEAD^"]:
                    self.assertEqual(
                        git(repo, "show", rev + ":binary", raw=True), expected
                    )
                    self.assertEqual(git(repo, "show", rev + ":text"), b"sample_easy_")

    def test_C4_deletion_is_the_default_when_a_small_file_grows_too_large(self):
        self.commit("small", {"file": b"abc", "keep": b"x"})
        self.commit("large", {"file": b"abcd", "keep": b"y"})
        large = git(self.seed, "rev-parse", "HEAD:file")
        rust, python = self.pair()
        self.rewrite(rust, "--max-blob-size", "3")
        self.rewrite(python, "--strip-blobs-bigger-than", "3")
        self.assertEqual(git(rust, "ls-tree", "HEAD", "file"), b"")
        self.assertEqual(git(python, "show", "HEAD:file"), b"abc")
        for repo in (rust, python):
            self.assertEqual(git(repo, "show", "HEAD^:file"), b"abc")
            self.assertNotIn(
                large,
                git(
                    repo, "rev-list", "--all", "--objects", "--no-object-names"
                ).splitlines(),
            )

    def test_C4_size_threshold_keeps_exact_limit(self):
        self.commit("sizes", {"small": b"abc", "large": b"abcd"})
        rust, python = self.pair()
        self.rewrite(rust, "--max-blob-size", "3")
        self.rewrite(python, "--strip-blobs-bigger-than", "3")
        for repo in (rust, python):
            self.assertEqual(git(repo, "ls-tree", "--name-only", "HEAD"), b"small")
        self.assert_same_refs(rust, python)

    def test_C4_opt_in_skips_oversized_updates_without_restoring_deleted_paths(self):
        self.commit("small", {"grows": b"abc", "gone": b"yes"})
        self.commit("delete", {"gone": None})
        self.commit("large", {"grows": b"abcd", "gone": b"again", "new": b"huge"})
        self.commit("again", {"grows": b"abcde", "other": b"ok"})
        rust, python = self.pair()
        self.rewrite(rust, "--max-blob-size", "3", "--keep-last-small-blob")
        self.rewrite(python, "--strip-blobs-bigger-than", "3")
        for repo in (rust, python):
            self.assertEqual(
                git(repo, "ls-tree", "--name-only", "HEAD"), b"grows\nother"
            )
            self.assertEqual(git(repo, "show", "HEAD:grows"), b"abc")
        self.assert_same_refs(rust, python)

    def test_C5_commit_and_ref_map_formats(self):
        old = self.commit("keep", {"src/file": b"data", "notes": b"omit"})
        pruned = self.commit("notes", {"notes": b"changed"})
        rust, python = self.pair()
        for repo in (rust, python):
            self.rewrite(repo, "--path", "src/")
            directory = repo / ".git/filter-repo"
            rows = (directory / "commit-map").read_bytes().splitlines()
            if repo == python:
                self.assertEqual(rows.pop(0).split(), [b"old", b"new"])
            self.assertEqual(len(rows), 2)
            self.assertEqual(
                dict(row.split() for row in rows),
                {
                    old: git(repo, "rev-parse", "HEAD"),
                    pruned: b"0" * len(pruned),
                },
            )
        self.assert_same_refs(rust, python)
        self.assertFalse((rust / ".git/filter-repo/ref-map").exists())
        refs = (python / ".git/filter-repo/ref-map").read_bytes().splitlines()
        self.assertEqual(refs[0].split(), [b"old", b"new", b"ref"])
        self.assertIn(
            [pruned, git(python, "rev-parse", "HEAD"), b"refs/heads/main"],
            [row.split() for row in refs[1:]],
        )

    def test_C6_sensitive_without_fetch(self):
        self.commit("input", {"remove": b"test", "keep": b"ok"})
        rust, python = self.pair()
        for repo in (rust, python):
            self.rewrite(
                repo,
                "--sensitive-data-removal",
                "--no-fetch",
                "--path",
                "remove",
                "--invert-paths",
            )
            self.assertEqual(changes(repo, "remove"), 0)
            self.assertEqual(git(repo, "remote"), b"origin")
            self.assertEqual(git(repo, "show", "HEAD:keep"), b"ok")
        self.assert_same_refs(rust, python)

    def test_C6_shared_blobs_survive_outside_the_removed_directory(self):
        self.commit(
            "initial", {"src/a": b"only", "src/b": b"shared", "docs/b": b"shared"}
        )
        private = git(self.seed, "rev-parse", "HEAD:src/a")
        shared = git(self.seed, "rev-parse", "HEAD:src/b")
        git(self.seed, "tag", "old")
        self.commit("later", {"src/a": None, "docs/file": b"new"})
        rust, python = self.pair()
        for repo in (rust, python):
            self.rewrite(
                repo,
                "--sensitive-data-removal",
                "--no-fetch",
                "--path",
                "src/",
                "--invert-paths",
            )
            self.assertEqual(changes(repo, "src/"), 0)
            reachable = git(
                repo, "rev-list", "--objects", "--no-object-names", "--all"
            ).splitlines()
            self.assertNotIn(private, reachable)
            self.assertIn(shared, reachable)
            self.assertEqual(git(repo, "rev-parse", "old:docs/b"), shared)
            self.assertEqual(git(repo, "remote"), b"origin")
        self.assert_same_refs(rust, python)

    def test_C6_repeat_and_marker_interoperability(self):
        first = self.commit("input", {"first/file": b"content"})
        rust, python = self.pair()
        for repo in (rust, python):
            self.rewrite(repo, "--path-rename", "first/:second/")
            second = git(repo, "rev-parse", "HEAD")
            self.rewrite(repo, "--path-rename", "second/:third/")
            self.assertEqual(git(repo, "show", "HEAD:third/file"), b"content")
            rows = (repo / ".git/filter-repo/commit-map").read_bytes().splitlines()
            expected = second if repo == rust else first
            entries = rows if repo == rust else rows[1:]
            self.assertEqual(
                [row.split() for row in entries],
                [[expected, git(repo, "rev-parse", "HEAD")]],
            )
        self.assert_same_refs(rust, python)
        marker = ".git/filter-repo/already_ran"
        self.assertTrue((rust / marker).read_bytes().strip().isdigit())
        prior = (python / marker).read_bytes()
        self.assertFalse(prior.strip().isdigit())
        before = snapshot(python)
        out = invoke(python, self.tools["rust"], "--dry-run", "--path", "third/")
        self.assertEqual(out.returncode, 1)
        self.assertIn(b"Invalid already_ran marker", out.stderr)
        self.assertEqual(snapshot(python), before)
        self.assertEqual((python / marker).read_bytes(), prior)

    def test_C6_selected_branch_preserves_unselected_history(self):
        old = self.commit("tip", {"drop": b"historical", "keep": b"ok"})
        git(self.seed, "branch", "untouched")
        rust, python = self.pair()
        for repo in (rust, python):
            self.rewrite(
                repo, "--path", "drop", "--invert-paths", "--refs", "refs/heads/main"
            )
            self.assertEqual(git(repo, "ls-tree", "--name-only", "main"), b"keep")
            self.assertEqual(git(repo, "rev-parse", "origin/untouched"), old)
            self.assertEqual(git(repo, "show", "origin/untouched:drop"), b"historical")
            self.assertEqual(git(repo, "remote"), b"origin")
        self.assert_same_refs(rust, python)

    def check_strip_ids(self, width):
        self.commit("input", {"keep": b"ok", "drop": b"large"})
        oid = git(self.seed, "rev-parse", "HEAD:drop")
        self.assertEqual(len(oid), width)
        rules = self.root / "ids"
        rules.write_bytes(oid + b"\n")
        rust, python = self.pair()
        for repo in (rust, python):
            if repo == python and width == 64:
                # Pin this specific upstream 2.47.0 failure. A different
                # exception, or newly supported SHA-256, warrants a review.
                before = snapshot(repo)
                self.assertEqual(git(repo, "remote"), b"origin")
                out = invoke(
                    repo, self.tools["python"], "--strip-blobs-with-ids", rules
                )
                self.assertEqual(out.returncode, 1)
                self.assertRegex(
                    out.stderr,
                    rb"ValueError: invalid literal for int\(\) with base 10: b'[0-9a-f]{64}'",
                )
                self.assertEqual(
                    git(repo, "rev-parse", "HEAD"), git(self.seed, "rev-parse", "HEAD")
                )
                self.assertEqual(snapshot(repo)[1:4], before[1:4])
                self.assertEqual(git(repo, "remote"), b"")
                self.assertFalse((repo / ".git/filter-repo/already_ran").exists())
                git(repo, "fsck", "--full", "--no-dangling")
                continue
            self.rewrite(repo, "--strip-blobs-with-ids", rules)
            self.assertEqual(git(repo, "ls-tree", "--name-only", "HEAD"), b"keep")
            self.assertEqual(len(git(repo, "rev-parse", "HEAD")), width)
        if width == 40:
            self.assert_same_refs(rust, python)

    def test_C7_sha1_object_ids(self):
        self.check_strip_ids(40)

    def test_C7_sha256_object_ids(self):
        self.seed = self.root / "sha256"
        git(self.root, "init", "-q", "--object-format=sha256", "-b", "main", self.seed)
        self.check_strip_ids(64)

    def test_C8_distinct_source_and_target(self):
        self.commit("input", {"old/file": b"content"})
        before = snapshot(self.seed)
        rust, python = self.root / "rust", self.root / "python"
        for repo in (rust, python):
            git(self.root, "init", "--bare", "-q", "-b", "main", repo)
            self.rewrite(
                repo,
                "--source",
                self.seed,
                "--target",
                repo,
                "--path-rename",
                "old/:new/",
            )
            self.assertEqual(snapshot(self.seed), before)
            self.assertFalse((self.seed / ".git/filter-repo").exists())
            self.assertTrue((repo / "filter-repo/commit-map").is_file())
            self.assertEqual(git(repo, "show", "HEAD:new/file"), b"content")
            self.assertEqual(changes(repo, "old/file"), 0)
        self.assert_same_refs(rust, python)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--rust", type=Path, required=True, help="built filter-repo-rs executable"
    )
    parser.add_argument(
        "--reference",
        type=Path,
        default=shutil.which("git-filter-repo"),
        help="upstream git-filter-repo executable",
    )
    parser.add_argument(
        "--group", choices=[f"C{i}" for i in range(1, 9)], help="run one group"
    )
    args = parser.parse_args()
    if not args.reference:
        parser.error("install git-filter-repo or supply --reference")
    Compatibility.tools = {
        "rust": args.rust.resolve(),
        "python": args.reference.resolve(),
    }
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
