"""Tests for tools/ci/check_include_targets.py (CI gap plan Task 2)."""
import os
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import check_include_targets as cit  # noqa: E402


def _write(root, rel, text):
    path = os.path.join(root, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(text)


class IncludeTargetTests(unittest.TestCase):
    def test_flags_untracked_include(self):
        with tempfile.TemporaryDirectory() as root:
            _write(root, "src/kernel/v.rs", 'static D: &[u8] = include_bytes!("../../assets/x.bin");\n')
            found = cit.find_untracked_includes(root, {"src/kernel/v.rs"})
            self.assertEqual(found, [("src/kernel/v.rs", "assets/x.bin")])

    def test_tracked_include_and_comment_lines_pass(self):
        with tempfile.TemporaryDirectory() as root:
            _write(
                root,
                "src/a.rs",
                '// include_bytes!("../gone.bin") in a comment\nconst X: &str = include_str!("b.txt");\n',
            )
            self.assertEqual(cit.find_untracked_includes(root, {"src/a.rs", "src/b.txt"}), [])

    def test_out_dir_concat_is_not_a_literal_path(self):
        with tempfile.TemporaryDirectory() as root:
            _write(root, "src/m.rs", 'const V: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/v.bin"));\n')
            self.assertEqual(cit.find_untracked_includes(root, {"src/m.rs"}), [])

    def test_repository_has_no_untracked_includes(self):
        self.assertEqual(cit.main([]), 0)


if __name__ == "__main__":
    unittest.main()
