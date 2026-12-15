"""Tests for tools/ci/lint_ratchet.py (CI gap plan Task 20)."""
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import lint_ratchet as lr  # noqa: E402


def msg(level, code):
    return json.dumps({"reason": "compiler-message",
                       "message": {"level": level, "code": {"code": code} if code else None}})


LINES = [
    msg("warning", "clippy::needless_return"), msg("warning", "clippy::needless_return"),
    msg("warning", "unsafe_op_in_unsafe_fn"), msg("error", "clippy::correctness_thing"),
    msg("warning", None), json.dumps({"reason": "compiler-artifact"}), "not json",
]


class LintRatchetTests(unittest.TestCase):
    def test_counts_warnings_by_code(self):
        self.assertEqual(lr.count_lints(LINES), {"clippy::needless_return": 2, "unsafe_op_in_unsafe_fn": 1, "<uncoded>": 1})

    def test_increase_and_new_lint_are_reported(self):
        cur = {"a": 3, "b": 1, "c": 1}
        self.assertEqual(sorted(lr.increases(cur, {"a": 2, "b": 1})), ["a: 2 -> 3", "c: 0 -> 1"])
        self.assertEqual(lr.increases({"a": 1}, {"a": 2}), [])

    def test_update_refuses_to_raise_without_flag(self):
        with tempfile.TemporaryDirectory() as d:
            clippy = os.path.join(d, "c.json")
            with open(clippy, "w") as fh:
                fh.write("\n".join(LINES))
            base = os.path.join(d, "b.json")
            with open(base, "w") as fh:
                json.dump({"counts": {"clippy::needless_return": 1}}, fh)
            self.assertEqual(lr.main(["--clippy-json", clippy, "--baseline", base]), 1)
            self.assertEqual(lr.main(["--clippy-json", clippy, "--baseline", base, "--update"]), 1)
            self.assertEqual(lr.main(["--clippy-json", clippy, "--baseline", base, "--update", "--allow-increase"]), 0)
            self.assertEqual(lr.main(["--clippy-json", clippy, "--baseline", base]), 0)


if __name__ == "__main__":
    unittest.main()
