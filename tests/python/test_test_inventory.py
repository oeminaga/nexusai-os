#!/usr/bin/env python3
"""Host tests for tools/compliance/test_inventory.py (TRUTH, 2026-09-29;
testing-ci-release-05). IEC 62304 §5.6.7 / §5.7.5 test records."""
from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT / "tools" / "compliance"))
import test_inventory  # noqa: E402

PLAN = """# Plan
#### UT-001: Alpha
**Evidence:** `cargo test x::tests::test_alpha`
#### UT-002: Pixel
**Evidence:** `cargo test medimg::tests::test_pixel_access`
#### UT-003: Crc
**Evidence:** `cargo test crypto::tests::test_crc32_consistency`
#### UT-004: Missing
**Evidence:** `cargo test x::tests::test_missing`
#### ST-001: Manual
**Evidence:** MicroPython REPL validation
## 3.1
<!-- BEGIN GENERATED: test-status -->
<!-- END GENERATED: test-status -->
"""
FILES = {
    "tests/kernel_unit_tests.rs": '#[path = "../src/kernel/medimg.rs"]\nmod medimg;\n#[test]\nfn test_alpha() {}\n',
    "src/kernel/medimg.rs": "#[cfg(test)] mod tests { #[test] fn test_pixel_access() {} }\n",
    "src/kernel/crypto.rs": "#[test]\nfn test_crc32_consistency() {}\n",
    ".github/workflows/ci.yml": "run: cargo test --test kernel_unit_tests\n",
    "docs/compliance/COMPLIANCE_TEST_PLAN.md": PLAN,
}


class Repo:
    def __init__(self, files):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        for rel, text in files.items():
            self.write(rel, text)

    def write(self, rel, text):
        p = self.root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self._tmp.cleanup()


class Inventory(unittest.TestCase):
    def test_case_statuses(self):
        with Repo(FILES) as r:
            test_inventory.emit(r.root)
            text = (r.root / "docs/compliance/COMPLIANCE_TEST_PLAN.md").read_text()
            self.assertIn("| UT-001 | Alpha | `test_alpha` | `tests/kernel_unit_tests.rs::test_alpha` | EXISTS, RUN IN CI — not yet linked as evidence |", text)
            self.assertIn("| UT-002 | Pixel | `test_pixel_access` | `src/kernel/medimg.rs::test_pixel_access` | EXISTS, COMPILED BY A HOST TEST CRATE — not yet linked as evidence |", text)
            self.assertIn("| UT-003 | Crc | `test_crc32_consistency` | `src/kernel/crypto.rs::test_crc32_consistency` | EXISTS, NEVER COMPILED (module not mounted by any host test crate) |", text)
            self.assertIn("| UT-004 | Missing | `test_missing` | — | NOT IMPLEMENTED — named test does not exist |", text)
            self.assertIn("| ST-001 | Manual | — | — | MANUAL — no automated test named |", text)
            self.assertIn("**Execution status: NOT EXECUTED.**", text)
            self.assertEqual(test_inventory.check(r.root), [])

    def test_all_crates_flag_counts_as_run_in_ci(self):
        # TRUTH final review I1 (2026-10-01): CI runs `cargo test ... --tests`
        # (every [[test]] crate), which the --test-only regex never saw.
        with Repo({".github/workflows/ci.yml": "run: cargo test --locked --target \"$HOST_TARGET\" --tests\n"}) as r:
            self.assertTrue(test_inventory.runs_in_ci("real_modules", test_inventory.ci_test_crates(r.root)))
        with Repo({".github/workflows/ci.yml": "run: cargo test --test kernel_unit_tests\n"}) as r:
            ci = test_inventory.ci_test_crates(r.root)
            self.assertTrue(test_inventory.runs_in_ci("kernel_unit_tests", ci))
            self.assertFalse(test_inventory.runs_in_ci("real_modules", ci))

    def test_pass_claims_forbidden(self):
        with Repo(FILES) as r:
            r.write("docs/compliance/COMPLIANCE_TEST_PLAN.md", PLAN + "| **TOTAL** | | **125** | **125/125 ✅** |\ncargo test --lib\n")
            test_inventory.emit(r.root)
            errs = test_inventory.check(r.root)
            self.assertEqual(len([e for e in errs if "claims an execution" in e]), 2, errs)

    def test_stale_block_detected(self):
        with Repo(FILES) as r:
            test_inventory.emit(r.root)
            r.write("tests/extra.rs", "#[test]\nfn test_missing() {}\n")
            self.assertIn("docs/compliance/COMPLIANCE_TEST_PLAN.md: generated test-status block is stale — run: python3 tools/compliance/test_inventory.py --emit",
                          test_inventory.check(r.root))

    def test_markers_missing(self):
        with Repo(dict(FILES, **{"docs/compliance/COMPLIANCE_TEST_PLAN.md": "#### UT-001: A\n"})) as r:
            self.assertEqual(test_inventory.check(r.root),
                             ["docs/compliance/COMPLIANCE_TEST_PLAN.md: missing '<!-- BEGIN GENERATED: test-status -->' markers"])


if __name__ == "__main__":
    unittest.main()
