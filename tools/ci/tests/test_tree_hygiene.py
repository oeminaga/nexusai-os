"""Tests for tools/ci/check_tree_hygiene.py (CI gap plan Task 19)."""
import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import check_tree_hygiene as hy  # noqa: E402


class HygieneTests(unittest.TestCase):
    def test_flags_each_stray_class(self):
        paths = [
            "patch_buttons.py", "fix2.py", "fix.patch", "fix.sed", "pad_check.rs", ".csb.txt",
            "src/Screenshot 2026-03-21 at 3.51.52 PM.png", "src/kernel/medimg.py",
            "docs/x.md.orig", "a/.DS_Store", "test_simple.expect",
            "build.rs", "src/boot.S", "src/main.rs", "tools/fix_helper_docs.md", "docs/fixtures.md",
        ]
        flagged = {p for p, _ in hy.violations(paths)}
        self.assertEqual(flagged, set(paths[:11]))

    def test_allowlist_and_stale_entries(self):
        paths = ["build.rs", "test_simple.expect"]
        self.assertEqual(hy.check(paths, {"test_simple.expect"}), [])
        errs = hy.check(paths, {"test_simple.expect", "gone.py"})
        self.assertEqual(len(errs), 1)
        self.assertIn("stale", errs[0])

    def test_repository_is_clean(self):
        self.assertEqual(hy.main([]), 0)


if __name__ == "__main__":
    unittest.main()
