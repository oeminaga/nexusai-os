"""Tests for tools/ci/record_results.py (C-EVIDENCE, CI gap plan Task 4)."""
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import record_results as rr  # noqa: E402

LOG = """\
     Running tests/real_modules.rs (target/aarch64-unknown-linux-gnu/debug/deps/real_modules-1a2b3c4d5e6f7a8b)
running 3 tests
test crypto_real_tests::sha256_abc_known_answer ... ok
test tls_pin_real_tests::client_pin_manifest_paths_are_fail_closed_and_audited ... FAILED
test slow::thing ... ignored
     Running tests/kernel_unit_tests.rs (target/aarch64-unknown-linux-gnu/debug/deps/kernel_unit_tests-0f0f0f0f0f0f0f0f)
test build_support_tests::build_id_marks_dirty_and_unknown ... ok
"""


class RecordResultsTests(unittest.TestCase):
    def test_parse_libtest_prefixes_crate(self):
        tests = rr.parse_libtest(LOG)
        self.assertEqual(
            [(t["name"], t["status"]) for t in tests],
            [
                ("real_modules::crypto_real_tests::sha256_abc_known_answer", "ok"),
                ("real_modules::tls_pin_real_tests::client_pin_manifest_paths_are_fail_closed_and_audited", "failed"),
                ("real_modules::slow::thing", "ignored"),
                ("kernel_unit_tests::build_support_tests::build_id_marks_dirty_and_unknown", "ok"),
            ],
        )

    def test_libtest_part_fails_on_any_failed_test_even_with_exit_zero(self):
        part = rr.libtest_part("host:cargo-test", LOG, 0, "host-tests.log")
        self.assertEqual(part["suites"][0]["status"], "fail")
        self.assertEqual(part["suites"][0]["counts"], {"passed": 2, "failed": 1, "ignored": 1})

    def test_libtest_part_with_no_tests_is_a_failure(self):
        part = rr.libtest_part("host:cargo-test", "no output\n", 0, "x.log")
        self.assertEqual(part["suites"][0]["status"], "fail")

    def test_merge_rejects_duplicate_suites_and_queries(self):
        a = rr.make_part("qemu:test-cli", "pass", [], "serial.log")
        b = rr.libtest_part("host:cargo-test", LOG.replace("FAILED", "ok"), 0, "h.log")
        ev = rr.merge([a, b], "abc123")
        self.assertEqual(ev["schema"], rr.SCHEMA)
        self.assertEqual(ev["commit"], "abc123")
        self.assertTrue(rr.query_suite(ev, "qemu:test-cli"))
        self.assertTrue(rr.query_suite(ev, "host:cargo-test"))
        self.assertFalse(rr.query_suite(ev, "qemu:test-sshd"))
        self.assertTrue(rr.query_test(ev, "tls_pin_real_tests::client_pin_manifest"))
        with self.assertRaises(ValueError):
            rr.merge([a, a], "abc123")

    def test_query_test_is_false_if_any_same_named_test_failed(self):
        ev = rr.merge([rr.libtest_part("host:cargo-test", LOG, 1, "h.log")], "c")
        self.assertFalse(rr.query_test(ev, "client_pin_manifest_paths_are_fail_closed_and_audited"))

    def test_cli_round_trip(self):
        with tempfile.TemporaryDirectory() as d:
            log = os.path.join(d, "h.log")
            with open(log, "w") as fh:
                fh.write(LOG.replace("FAILED", "ok"))
            part = os.path.join(d, "p.json")
            self.assertEqual(rr.main(["libtest", "--suite", "host:cargo-test", "--log", log, "--exit-code", "0", "--out", part]), 0)
            out = os.path.join(d, "ci-results.json")
            self.assertEqual(rr.main(["merge", part, "--commit", "deadbeef", "--out", out]), 0)
            self.assertEqual(rr.main(["query", "--evidence", out, "--suite", "host:cargo-test"]), 0)
            self.assertEqual(rr.main(["query", "--evidence", out, "--suite", "qemu:test-cli"]), 1)
            self.assertEqual(rr.main(["query", "--evidence", os.path.join(d, "missing.json"), "--suite", "x"]), 2)
            # Evidence names the commit it was produced for (CI final review I4).
            doc = json.load(open(out))
            self.assertEqual(rr.main(["query", "--evidence", out, "--suite", "host:cargo-test", "--commit", doc["commit"]]), 0)
            self.assertEqual(rr.main(["query", "--evidence", out, "--suite", "host:cargo-test", "--commit", "other"]), 3)
            with open(out) as fh:
                self.assertEqual(json.load(fh)["commit"], "deadbeef")


if __name__ == "__main__":
    unittest.main()
