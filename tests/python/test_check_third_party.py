"""Tests for `tools/ci/check_third_party.py` — every tracked asset / vendored
tree must have its terms recorded in THIRD_PARTY.md (GPL-2.0-only launch,
spec 2026-10-31-github-pages-open-source-design.md WP1).

Host-only (HOST_ONLY_TESTS in tests/python/run_python_tests.sh).
"""
from __future__ import annotations

import importlib.util
import pathlib
import tempfile
import unittest

REPO = pathlib.Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location(
    "check_third_party", REPO / "tools" / "ci" / "check_third_party.py"
)
mod = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(mod)


class MissingEntriesTests(unittest.TestCase):
    def _repo(self, doc: str) -> pathlib.Path:
        td = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(lambda: __import__("shutil").rmtree(td, ignore_errors=True))
        (td / "assets").mkdir()
        (td / "assets" / "foo.bin").write_bytes(b"x")
        (td / "THIRD_PARTY.md").write_text(doc, encoding="utf-8")
        return td

    def test_flags_unlisted_asset(self) -> None:
        self.assertEqual(mod.missing_entries(self._repo("nothing here")), ["assets/foo.bin"])

    def test_passes_when_listed(self) -> None:
        self.assertEqual(mod.missing_entries(self._repo("| `assets/foo.bin` | x |")), [])

    def test_prose_mention_does_not_cover(self) -> None:
        self.assertEqual(mod.missing_entries(self._repo("see assets/foo.bin in prose")), ["assets/foo.bin"])

    def test_prefix_row_does_not_cover(self) -> None:
        td = self._repo("| `assets/foo.bin.bak` | x |")
        self.assertEqual(mod.missing_entries(td), ["assets/foo.bin"])

    def test_listed_tree_is_required(self) -> None:
        td = self._repo("| `assets/foo.bin` | x |")
        (td / "tools" / "foreign").mkdir(parents=True)
        (td / "tools" / "foreign" / "main.c").write_text("x")
        old = mod.TREES
        mod.TREES = ("tools/foreign",)
        try:
            self.assertEqual(mod.missing_entries(td), ["tools/foreign"])
        finally:
            mod.TREES = old

    def test_real_repo_is_covered(self) -> None:
        self.assertEqual(mod.missing_entries(REPO, mod.tracked_entries(REPO)), [])


if __name__ == "__main__":
    unittest.main()
