"""Tests for `tools/ci/check_license_integrity.py` — guards the project's
license (GPL-2.0-only). Host-only (HOST_ONLY_TESTS in tests/python/run_python_tests.sh).
"""
from __future__ import annotations

import hashlib
import importlib.util
import pathlib
import shutil
import tempfile
import unittest

REPO = pathlib.Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location(
    "check_license_integrity", REPO / "tools" / "ci" / "check_license_integrity.py"
)
mod = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(mod)

LICENSE_TEXT = "GPL TEXT\n"


class LicenseIntegrityTests(unittest.TestCase):
    def setUp(self) -> None:
        self.td = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(lambda: shutil.rmtree(self.td, ignore_errors=True))
        self.sha = hashlib.sha256(LICENSE_TEXT.encode()).hexdigest()
        self.write("LICENSE", LICENSE_TEXT)
        self.write("Cargo.toml", '[package]\nname = "x"\nlicense = "GPL-2.0-only"\n')

    def write(self, rel: str, text: str) -> None:
        (self.td / rel).write_text(text, encoding="utf-8")

    def check(self) -> list[str]:
        return mod.check(self.td, license_sha256=self.sha)

    def test_clean_repo_passes(self) -> None:
        self.assertEqual(self.check(), [])

    def test_changed_license_text_fails(self) -> None:
        self.write("LICENSE", "GPL TEXT edited\n")
        self.assertTrue(any("LICENSE" in e for e in self.check()))

    def test_cargo_license_change_fails(self) -> None:
        self.write("Cargo.toml", '[package]\nlicense = "Apache-2.0"\n')
        self.assertTrue(any("Cargo.toml" in e for e in self.check()))

    def test_missing_cargo_license_fails(self) -> None:
        self.write("Cargo.toml", '[package]\nname = "x"\n')
        self.assertTrue(any("Cargo.toml" in e for e in self.check()))

    def test_real_repo_passes(self) -> None:
        self.assertEqual(mod.check(REPO), [])


if __name__ == "__main__":
    unittest.main()
