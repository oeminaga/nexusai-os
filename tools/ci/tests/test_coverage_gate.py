"""Tests for tools/ci/coverage_gate.py (CI gap plan Task 13)."""
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import coverage_gate as cg  # noqa: E402

THRESH = {
    "min_instrumented_src_line_pct": 70,
    "per_file": {
        "src/kernel/crypto.rs": {"min_line_pct": 80, "enforce": True, "owner": "CI"},
        "src/kernel/audit.rs": {"min_line_pct": 80, "enforce": False, "owner": "AUDIT"},
    },
}


def _tree(root):
    files = {"src/a.rs": 10, "src/b.rs": 30, "src/kernel/crypto.rs": 10, "src/kernel/audit.rs": 10}
    for rel, n in files.items():
        path = os.path.join(root, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as fh:
            fh.write("// header comment\n\n" + "".join(f"let x{i} = {i};\n" for i in range(n)))


def _cov(root, entries):
    path = os.path.join(root, "coverage.json")
    files = [{"filename": f, "summary": {"lines": {"count": c, "covered": v}}} for f, c, v in entries]
    with open(path, "w") as fh:
        json.dump({"data": [{"files": files, "totals": {"lines": {"percent": 99.0}}}]}, fh)
    return path


class CoverageGateTests(unittest.TestCase):
    def test_excludes_non_src_files_and_normalises_absolute_paths(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            path = _cov(root, [
                (os.path.join(root, "src/a.rs"), 10, 8),
                ("/home/runner/work/OS/OS/src/kernel/crypto.rs", 10, 9),
                (os.path.join(root, "tests/real_modules.rs"), 100, 100),
                ("/home/runner/.cargo/registry/src/idx/sha2-0.10.8/src/lib.rs", 50, 50),
            ])
            known = set(cg.src_rs_files(root))
            cov = cg.load_cov(path, root, known)
            self.assertEqual(cov, {"src/a.rs": (10, 8), "src/kernel/crypto.rs": (10, 9)})

    def test_normalises_dotdot_segments_from_test_crate_mounts(self):
        # llvm-cov names files as the test crate mounted them:
        # <root>/tests/../src/kernel/crypto.rs (seen 2026-09-30 on the
        # multi-object export) — must fold to src/kernel/crypto.rs.
        root = "/repo"
        known = {"src/kernel/crypto.rs"}
        self.assertEqual(cg.normalise("/repo/tests/../src/kernel/crypto.rs", root, known), "src/kernel/crypto.rs")
        self.assertEqual(cg.normalise("tests/../src/kernel/crypto.rs", root, known), "src/kernel/crypto.rs")

    def test_reachable_ratio_uses_all_src_files(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            cov = {"src/a.rs": (10, 8), "src/kernel/crypto.rs": (10, 9)}
            ok, lines = cg.evaluate(cov, cg.src_rs_files(root), root, THRESH, {})
            self.assertTrue(ok, lines)
            text = "\n".join(lines)
            self.assertIn("2/4 src files instrumented = 33.3% of src code lines", text)
            self.assertIn("line coverage over instrumented src = 85.0%", text)
            self.assertIn("WARN: src/kernel/audit.rs 0.0% < 80%", text)

    def test_enforced_per_file_floor_fails(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            cov = {"src/a.rs": (10, 10), "src/kernel/crypto.rs": (10, 7)}
            ok, lines = cg.evaluate(cov, cg.src_rs_files(root), root, THRESH, {})
            self.assertFalse(ok)
            self.assertIn("FAIL: src/kernel/crypto.rs 70.0% < 80%", "\n".join(lines))

    def test_ratchet_fails_when_a_mount_disappears(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            cov = {"src/a.rs": (10, 10)}
            base = {"instrumented_src_files": ["src/a.rs", "src/kernel/crypto.rs"]}
            ok, lines = cg.evaluate(cov, cg.src_rs_files(root), root, THRESH, base)
            self.assertFalse(ok)
            self.assertIn("FAIL: src/kernel/crypto.rs is no longer instrumented", "\n".join(lines))

    def test_code_growth_in_unmounted_files_does_not_fail_the_ratchet(self):
        # CI final review I2 (2026-10-01): a percentage ratchet over all of src/
        # failed whenever untested code was added anywhere.
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            with open(os.path.join(root, "src/new_driver.rs"), "w") as fh:
                fh.write("".join(f"let y{i} = {i};\n" for i in range(5000)))
            cov = {"src/a.rs": (10, 10), "src/kernel/crypto.rs": (10, 9)}
            base = {"instrumented_src_files": ["src/a.rs", "src/kernel/crypto.rs"]}
            ok, lines = cg.evaluate(cov, cg.src_rs_files(root), root, THRESH, base)
            self.assertTrue(ok, lines)

    def test_deleted_source_file_is_not_a_dropped_mount(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            cov = {"src/a.rs": (10, 10), "src/kernel/crypto.rs": (10, 9)}
            base = {"instrumented_src_files": ["src/a.rs", "src/kernel/crypto.rs", "src/gone.rs"]}
            ok, lines = cg.evaluate(cov, cg.src_rs_files(root), root, THRESH, base)
            self.assertTrue(ok, lines)

    def test_inline_test_modules_are_not_counted_as_covered_src(self):
        # CI final review I3 (2026-10-01): #[cfg(test)] bodies inside src/ are
        # ~100 % covered and inflated the crypto.rs floor.
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            src = ("pub fn a() {}\n" * 10 + "#[cfg(test)]\nmod tests {\n" + "    fn t() {}\n" * 10 + "}\n")
            with open(os.path.join(root, "src/kernel/crypto.rs"), "w") as fh:
                fh.write(src)
            lcov = os.path.join(root, "cov.lcov")
            da = [f"DA:{n},{1 if n <= 7 else 0}" for n in range(1, 11)]
            da += [f"DA:{n},1" for n in range(11, 24)]
            with open(lcov, "w") as fh:
                fh.write("SF:" + os.path.join(root, "tests/../src/kernel/crypto.rs") + "\n" + "\n".join(da) + "\nend_of_record\n")
            cov = cg.load_lcov(lcov, root, set(cg.src_rs_files(root)))
            self.assertEqual(cov["src/kernel/crypto.rs"], (10, 7))
            ok, lines = cg.evaluate(cov, cg.src_rs_files(root), root, THRESH, {})
            self.assertIn("FAIL: src/kernel/crypto.rs 70.0% < 80%", "\n".join(lines))

    def test_test_item_ranges(self):
        src = ["fn a() {}", "#[cfg(test)]", "#[allow(dead_code)]", "fn helper() {", "    let s = \"}\";", "}",
               "fn b() {}", "#[cfg(test)]", "use std::vec;", "fn c() {}"]
        self.assertEqual(cg.test_item_lines(src), {2, 3, 4, 5, 6, 8, 9})

    def test_instrumented_floor(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            cov = {"src/a.rs": (10, 4), "src/kernel/crypto.rs": (10, 9)}
            ok, lines = cg.evaluate(cov, cg.src_rs_files(root), root, THRESH, {})
            self.assertFalse(ok)
            self.assertIn("FAIL: instrumented src line coverage 65.0% < 70%", "\n".join(lines))


if __name__ == "__main__":
    unittest.main()
