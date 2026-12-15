"""Tests for tools/ci/check_dead_inline_tests.py (CI gap plan Task 14)."""
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import check_dead_inline_tests as dead  # noqa: E402


def _w(root, rel, text):
    path = os.path.join(root, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as fh:
        fh.write(text)


def _tree(root):
    _w(root, "tests/t.rs", '#[path = "../src/k/mod.rs"]\nmod k;\n#[path = "support/s.rs"]\nmod s;\n')
    _w(root, "tests/support/s.rs", '#[path = "../../src/leaf.rs"]\nmod real;\n')
    _w(root, "src/k/mod.rs", "pub mod child;\nmod tests_inline { }\n")
    _w(root, "src/k/child.rs", "#[test]\nfn a() {}\n")
    _w(root, "src/leaf.rs", "#[test]\nfn b() {}\n")
    _w(root, "src/dead.rs", "#[cfg(test)]\nmod tests {\n    #[test]\n    fn c() {}\n}\n")


class DeadInlineTests(unittest.TestCase):
    def test_reachability_follows_path_and_mod_children(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            r = dead.reachable(root)
            self.assertIn("src/k/child.rs", r)
            self.assertIn("src/leaf.rs", r)
            self.assertNotIn("src/dead.rs", r)

    def test_unlisted_dead_file_fails_and_allowlisted_passes(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            errs = dead.check(root, {})
            self.assertEqual(len(errs), 1)
            self.assertIn("src/dead.rs", errs[0])
            self.assertEqual(dead.check(root, {"src/dead.rs": "OWNER reason"}), [])

    def test_stale_allowlist_entry_fails(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            errs = dead.check(root, {"src/dead.rs": "X y", "src/leaf.rs": "X now mounted"})
            self.assertEqual(len(errs), 1)
            self.assertIn("stale", errs[0])

    def test_repository_passes(self):
        self.assertEqual(dead.main([]), 0)


if __name__ == "__main__":
    unittest.main()
