"""`make help` lists the documented targets (CI gap plan Task 21)."""
import os
import subprocess
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


class MakeHelpTests(unittest.TestCase):
    def test_help_lists_core_targets(self):
        out = subprocess.run(["make", "-s", "help"], cwd=ROOT, capture_output=True, text=True, timeout=120).stdout
        for target in ("build", "run", "test-cli", "test-sshd", "test-qemu-ci", "test-medical-e2e",
                       "fetch-micropython", "ci-linux-local", "verify-production-readiness"):
            self.assertRegex(out, rf"(?m)^  {target}\s+\S", target)

    def test_default_goal_is_explicit(self):
        with open(os.path.join(ROOT, "Makefile"), encoding="utf-8") as fh:
            self.assertIn(".DEFAULT_GOAL := build", fh.read())


if __name__ == "__main__":
    unittest.main()
