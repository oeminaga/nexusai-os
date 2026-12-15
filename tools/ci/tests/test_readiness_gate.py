"""Tests for scripts/production-readiness-checks.sh evidence handling (CI gap plan Task 18)."""
import json
import os
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
SCRIPT = os.path.join(ROOT, "scripts", "production-readiness-checks.sh")


def run_gate(evidence, board, sbom_dir, commit="c"):
    # Evidence is only accepted for the commit it names; tests pin that commit
    # explicitly (commit=None exercises the default: HEAD of this checkout).
    extra = [f"--evidence-commit={commit}"] if commit else []
    out = subprocess.run(
        ["bash", SCRIPT, "--allow-blockers", f"--evidence={evidence}", f"--board-evidence={board}",
         f"--sbom-dir={sbom_dir}", *extra],
        cwd=ROOT, capture_output=True, text=True, timeout=300,
    )
    return out.stdout


def write(path, doc):
    with open(path, "w") as fh:
        json.dump(doc, fh)


class ReadinessGateTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        d = self.tmp.name
        self.board = os.path.join(d, "board.json")
        write(self.board, {"schema": "nexusai-board-evidence/1", "entries": []})
        self.sbom = os.path.join(d, "sbom")
        os.makedirs(self.sbom)
        self.evidence = os.path.join(d, "ci-results.json")

    def tearDown(self):
        self.tmp.cleanup()

    def test_marker_alone_is_only_a_warning(self):
        out = run_gate(os.path.join(self.tmp.name, "missing.json"), self.board, self.sbom)
        self.assertIn("WARN: SSH brute-force lockout (3 failures / 300 s): source marker only", out)
        self.assertNotIn("PASS: SSH brute-force lockout", out)

    def test_executed_evidence_passes_and_suites_are_required(self):
        write(self.evidence, {
            "schema": "nexusai-ci-evidence/1", "commit": "c", "generated_utc": "t",
            "suites": [{"name": "qemu:test-cli", "status": "pass", "counts": {}, "log": "x"}],
            "tests": [{"name": "kernel_unit_tests::sshd_throttle_tests::third_failure_blocks_for_lockout_secs",
                       "status": "ok"}],
        })
        out = run_gate(self.evidence, self.board, self.sbom)
        self.assertIn("PASS: SSH brute-force lockout (3 failures / 300 s) (executed:", out)
        self.assertIn("PASS: executed: qemu:test-cli", out)
        self.assertIn("BLOCKER: no passing CI evidence for qemu:test-sshd", out)

    def test_ssh_constant_time_compare_tracks_the_keys_verifier(self):
        # 2026-10-01: KEYS (ba298e9) moved the password compare into
        # ssh_auth_format.rs, leaving the gate's sshd.rs marker a hard FAIL.
        out = run_gate(os.path.join(self.tmp.name, "missing.json"), self.board, self.sbom)
        self.assertNotIn("FAIL: SSH constant-time", out)
        write(self.evidence, {
            "schema": "nexusai-ci-evidence/1", "commit": "c", "generated_utc": "t", "suites": [],
            "tests": [{"name": "ssh_auth_format_tests::verifier_accepts_only_the_exact_password",
                       "status": "ok"}],
        })
        out = run_gate(self.evidence, self.board, self.sbom)
        # CI final review I5 (2026-10-01): an exactness test is not a timing
        # test, so the constant-time property stays marker-only.
        self.assertIn("WARN: SSH password verifier compares in constant time: source marker only", out)
        self.assertNotIn("PASS: SSH password verifier compares in constant time", out)

    def test_evidence_for_another_commit_is_rejected(self):
        # CI final review I4 (2026-10-01): evidence downloaded for commit Y
        # let commit X pass.
        write(self.evidence, {
            "schema": "nexusai-ci-evidence/1", "commit": "0000000000000000000000000000000000000000",
            "generated_utc": "t",
            "suites": [{"name": "qemu:test-cli", "status": "pass", "counts": {}, "log": "x"}],
            "tests": [{"name": "sshd_throttle_tests::third_failure_blocks_for_lockout_secs", "status": "ok"}],
        })
        out = run_gate(self.evidence, self.board, self.sbom, commit=None)
        self.assertIn("BLOCKER: CI evidence is for commit 0000000000000000000000000000000000000000", out)
        self.assertNotIn("PASS: executed: qemu:test-cli", out)
        self.assertNotIn("PASS: SSH brute-force lockout", out)

    def test_sbom_generator_script_is_not_evidence(self):
        out = run_gate(self.evidence, self.board, self.sbom)
        self.assertIn("BLOCKER: no generated SBOM under", out)
        os.makedirs(os.path.join(self.sbom, "v0.7.0"))
        write(os.path.join(self.sbom, "v0.7.0", "sbom.spdx.json"), {"spdxVersion": "SPDX-2.3"})
        out = run_gate(self.evidence, self.board, self.sbom)
        self.assertIn("PASS: generated SPDX SBOM present", out)

    def test_platform_safety_needs_board_evidence(self):
        out = run_gate(self.evidence, self.board, self.sbom)
        self.assertIn("BLOCKER: platform safety: no passing board evidence for watchdog_reset_recovers (owner FAULT)", out)
        write(self.board, {"schema": "nexusai-board-evidence/1", "entries": [
            {"check": "watchdog_reset_recovers", "result": "pass", "commit": "abc",
             "image": "make image-orangepi-5b-llm", "log": "docs/evidence/board/x.log"}]})
        out = run_gate(self.evidence, self.board, self.sbom)
        self.assertIn("PASS: board evidence: watchdog_reset_recovers", out)


if __name__ == "__main__":
    unittest.main()
