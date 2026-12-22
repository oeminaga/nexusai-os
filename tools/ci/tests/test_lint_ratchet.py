"""Tests for tools/ci/lint_ratchet.py (CI gap plan Task 20)."""
import contextlib
import io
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
            # Captured, not printed (2026-12-22): GitHub turns every "::error::"
            # line of a job into an annotation, so these made-up warnings were
            # shown as new clippy debt on every run.
            def run(*extra):
                out = io.StringIO()
                with contextlib.redirect_stdout(out):
                    code = lr.main(["--clippy-json", clippy, "--baseline", base, *extra])
                return code, out.getvalue()

            code, out = run()
            self.assertEqual(code, 1)
            self.assertIn("::error::new clippy warnings — clippy::needless_return: 1 -> 2", out)
            self.assertEqual(run("--update")[0], 1)
            self.assertEqual(run("--update", "--allow-increase")[0], 0)
            code, out = run()
            self.assertEqual(code, 0)
            self.assertNotIn("::error::", out)


if __name__ == "__main__":
    unittest.main()
