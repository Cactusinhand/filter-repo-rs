"""Tests for the history verifier, independent of the CLI under test."""

import hashlib
import unittest

import history_benchmark as bench


class HistoryTests(unittest.TestCase):
    def setUp(self):
        directory = bench.workspace()
        self.root = directory.__enter__()
        self.addCleanup(directory.__exit__, None, None, None)
        self.src = self.root / "original"
        self.dst = self.root / "rewritten"
        bench.smoke(self.src, "src")
        bench.smoke(self.dst, "dst")
        self.index = self.dst / "filter-repo" / "commit-map"
        self.index.parent.mkdir()

    def map_by_subject(self):
        def ids(repo):
            lines = bench.git(repo, "log", "--all", "--format=%s %H").splitlines()
            return dict(line.rsplit(b" ", 1) for line in lines)

        old, new = ids(self.src), ids(self.dst)
        self.index.write_bytes(
            b"".join(a + b" " + new[key] + b"\n" for key, a in old.items())
        )

    def check_rewrite(self):
        return bench.verify(self.src, self.dst, ("src", "dst"))

    def test_distinguish_direct_edits_from_parent_and_tag_target_changes(self):
        commit = b"tree t\nparent a\nparent b\nauthor A\n\nchore 12345678\n"
        for before, after, field in [
            (b"parent a\nparent b", b"parent b\nparent a", "parent"),
            (b"12345678", b"abcdef12", "message"),
            (b"tree t", b"tree u", "tree"),
            (b"author A", b"author B", "other_headers"),
        ]:
            self.assertEqual(
                bench.changed_fields(commit, commit.replace(before, after)), {field}
            )
        tag = b"object a\ntype commit\ntag release\n\nrelease\n"
        self.assertEqual(
            bench.changed_fields(tag, b"object b\ntype commit\ntag alias\n\nrelease"),
            {"object", "tag", "message"},
        )
        with self.assertRaises(bench.InvalidHistory):
            bench.changed_fields(commit, b"tree t\n")

    def test_all_roots_parent_order_refs_and_blob_tag(self):
        self.map_by_subject()
        result = self.check_rewrite()
        self.assertEqual(result["commits"], 4)
        self.assertEqual(result["roots"], 3)
        self.assertEqual(result["merges"], 1)
        self.assertEqual(result["output_roots"], 3)
        self.assertEqual(result["blob_tags"], 2)
        self.assertEqual(result["tree_errors"], 0)
        self.assertEqual(result["parent_errors"], 0)
        self.assertEqual(result["ref_errors"], 0)

    def test_partial_clone_markers_are_rejected_before_measurement(self):
        bench.validate_seed(self.src)
        promisor = self.src / "objects" / "pack" / "pack-sample.promisor"
        promisor.touch()
        with self.assertRaises(bench.InvalidHistory):
            bench.validate_seed(self.src)

    def test_merges_preserve_the_order_of_their_parents(self):
        # Keep the tree and all commit/parent identities except the merge order.
        current = bench.git(self.dst, "rev-parse", "release^{}")
        left, right = bench.git(self.dst, "show", "-s", "--format=%P", current).split()
        tree = bench.git(self.dst, "show", "-s", "--format=%T", current)
        reordered = bench.git(
            self.dst, "commit-tree", tree, "-p", right, "-p", left, data=b"merge\n"
        )
        bench.git(self.dst, "tag", "-fa", "release", "-m", "release", reordered)
        self.map_by_subject()
        result = self.check_rewrite()
        self.assertEqual(result["tree_errors"], 0)
        self.assertEqual(result["parent_errors"], 1)
        self.assertEqual(result["ref_errors"], 0)

    def test_preserve_the_name_embedded_in_an_aliased_annotation(self):
        self.map_by_subject()
        target = bench.git(self.dst, "rev-parse", "release^{}")
        bench.git(self.dst, "tag", "-m", "release", "different", target)
        bench.git(self.dst, "update-ref", "refs/tags/release", "different")
        bench.git(self.dst, "tag", "-d", "different")
        result = self.check_rewrite()
        self.assertEqual(result["ref_errors"], 1)

    def test_duplicate_or_missing_map_records_fail(self):
        self.map_by_subject()
        rows = self.index.read_bytes().splitlines(keepends=True)
        for lines in (rows + rows[:1], rows[1:]):
            self.index.write_bytes(b"".join(lines))
            with self.assertRaises(bench.InvalidHistory):
                self.check_rewrite()

    def test_blob_target_and_missing_tag_must_be_checked(self):
        self.map_by_subject()
        bench.git(self.dst, "tag", "-d", "light")
        bench.git(self.dst, "tag", "-fa", "payload", "-m", "changed", "HEAD")
        self.assertEqual(self.check_rewrite()["ref_errors"], 2)

    def test_a_clean_git_fsck_does_not_prove_snapshot_integrity(self):
        self.map_by_subject()
        # Simulate an importer that didn't apply the directory rename.
        result = bench.verify(self.src, self.dst, ("src", "wrong"))
        self.assertEqual(result["tree_errors"], 4)
        self.assertEqual(result["parent_errors"], 0)

    def test_wrong_parent_is_reported_even_when_the_tree_is_correct(self):
        altered = self.root / "altered"
        bench.smoke(altered, "dst", link_roots=True)
        self.dst = altered
        self.index = self.dst / "filter-repo" / "commit-map"
        self.index.parent.mkdir()
        self.map_by_subject()
        result = self.check_rewrite()
        self.assertEqual(result["tree_errors"], 0)
        self.assertEqual(result["parent_errors"], 1)

    def test_rename_reorders_trees_and_normalizes_only_historical_modes(self):
        def entry(name, mode):
            return mode + b" " + name + b"\0" + b"x" * 20

        old = entry(b"src", b"40000") + entry(b"srcz", b"100664")
        want = entry(b"srcz", b"100644") + entry(b"z", b"40000")
        obj = b"tree " + str(len(want)).encode() + b"\0" + want
        result, renamed = bench.expected_tree(old, (b"src", b"z"), 20)
        self.assertTrue(renamed)
        self.assertEqual(hashlib.sha1(obj).digest(), result)

    def test_conflicting_destination_is_not_a_valid_baseline(self):
        with self.assertRaises(bench.InvalidHistory):
            bench.expected_tree(
                b"40000 src\0" + b"x" * 20 + b"100644 dst\0" + b"y" * 20,
                (b"src", b"dst"),
                20,
            )


if __name__ == "__main__":
    unittest.main()
