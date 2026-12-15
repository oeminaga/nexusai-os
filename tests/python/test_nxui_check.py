"""Tests for `tools/nxui_check.py`, the host-side mirror of the NXUI parser
and validator in src/kernel/ui_markup.rs (2026-11-03).

The mirror exists so the agentic seed builder can reject a bad GUI template
on the host, before an image is built.  It is only useful if it agrees with
the device, so the parity gate is the shared corpus in
tests/fixtures/nxui/: every `valid/` file must pass, and every `invalid/`
file must fail with exactly the `(line, code)` its `// expect:` header names.
The Rust suite (tests/nxui_tests.rs, `fixture_corpus_matches_expectations`)
runs the same corpus against the kernel parser.

Host-only (HOST_ONLY_TESTS in tests/python/run_python_tests.sh).
"""
from __future__ import annotations

import os
import subprocess
import sys
import unittest

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
sys.path.insert(0, os.path.join(REPO, "tools"))

import nxui_check  # noqa: E402

CORPUS = os.path.join(REPO, "tests", "fixtures", "nxui")
TOOL = os.path.join(REPO, "tools", "nxui_check.py")


def _files(sub: str) -> list[str]:
    d = os.path.join(CORPUS, sub)
    return sorted(os.path.join(d, f) for f in os.listdir(d) if f.endswith(".nxui"))


def _read(path: str) -> str:
    with open(path, encoding="utf-8", newline="") as f:
        return f.read()


class NxuiCheckTests(unittest.TestCase):
    def test_corpus_parity(self) -> None:
        valid, invalid = _files("valid"), _files("invalid")
        self.assertTrue(valid and invalid)
        for path in valid:
            self.assertIsNone(nxui_check.check(_read(path)), path)
        for path in invalid:
            src = _read(path)
            header = src.split("\n", 1)[0]
            self.assertTrue(header.startswith("// expect: "), path)
            line, code = header[len("// expect: "):].split(" ", 1)
            got = nxui_check.check(src)
            self.assertIsNotNone(got, path)
            self.assertEqual((got[0], got[1]), (int(line), code), f"{path}: {got}")

    def test_generated_limit_cases(self) -> None:
        big = "window\n" + "  // pad\n" * 2048
        self.assertEqual(nxui_check.check(big)[:2], (0, "too-large"))
        self.assertEqual(nxui_check.check('window "' + "a" * 510 + '"')[:2], (1, "line-too-long"))
        self.assertEqual(nxui_check.check('window "a\x07b"')[1], "control-byte")
        many = "window\n" + "  spacer\n" * 128
        self.assertEqual(nxui_check.check(many)[:2], (129, "too-many-nodes"))
        self.assertIsNone(nxui_check.check("window\n" + "  spacer\n" * 127))

    def test_slug_matches_kernel_rules(self) -> None:
        self.assertEqual(nxui_check.slug("Blood  Pressure!"), "blood_pressure")
        self.assertEqual(nxui_check.slug("2nd dose"), "n2nd_dose")
        self.assertEqual(nxui_check.slug("Größe"), "gr_e")
        self.assertEqual(nxui_check.slug("!!!"), "")

    def test_non_ascii_caps_count_bytes(self) -> None:
        self.assertIsNone(nxui_check.check('window\n  label "' + "é" * 32 + '"\n'))
        self.assertEqual(nxui_check.check('window\n  label "' + "é" * 33 + '"\n')[1], "text-too-long")

    def test_cli_exit_codes(self) -> None:
        ok = subprocess.run([sys.executable, TOOL, *_files("valid")], capture_output=True, text=True)
        self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
        one = _files("invalid")[0]
        bad = subprocess.run([sys.executable, TOOL, one], capture_output=True, text=True)
        self.assertEqual(bad.returncode, 2)
        self.assertIn(": line ", bad.stdout)


if __name__ == "__main__":
    unittest.main()
