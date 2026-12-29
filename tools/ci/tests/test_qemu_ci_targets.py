"""Every QEMU regression target runs in CI and is portable (CI final review I1, 2026-10-01).

The sibling gap plans (NET, TIME, ENT, KEYS, FAULT, SVC) each added a QEMU
target, but the CI `qemu` job only ran the five scenarios this plan ported,
so a regression in routing, time, entropy, SSH identity, signed config,
fault response or the service pump merged green.
"""
import os
import re
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

QEMU_CI_TARGETS = [
    "test-cli", "test-fw", "test-sshd", "test-ota-delivery", "test-medical-e2e",
    "test-medical-remote",
    "test-net-routing", "test-time", "test-rng", "test-ssh-identity", "test-ssh-rekey",
    "test-signed-config", "test-fault-response", "test-fault-seed-gate", "test-svc-cli",
    "test-svc-liveness", "test-python-shim-truth",
]


def _read(rel):
    with open(os.path.join(ROOT, rel), encoding="utf-8") as fh:
        return fh.read()


def _recipe(makefile, target):
    m = re.search(r"(?m)^" + re.escape(target) + r":.*\n((?:\t.*\n|#.*\n|[ \t]*\n)*)", makefile)
    return m.group(1) if m else None


class QemuCiTargetTests(unittest.TestCase):
    def test_every_qemu_target_runs_in_a_ci_job(self):
        ci = _read(".github/workflows/ci.yml")
        loops = " ".join(re.findall(r"for t in ([^;]+); do", ci))
        missing = [t for t in QEMU_CI_TARGETS if t not in loops.split()]
        self.assertEqual(missing, [], "QEMU targets not run by any ci.yml job loop")

    def test_readiness_gate_requires_every_qemu_target(self):
        gate = _read("scripts/production-readiness-checks.sh")
        missing = [t for t in QEMU_CI_TARGETS if f"qemu:{t}" not in gate]
        self.assertEqual(missing, [], "readiness gate does not require these suites")

    def test_recipes_use_no_bsd_only_tools(self):
        makefile = _read("Makefile")
        bad = []
        for t in QEMU_CI_TARGETS:
            body = _recipe(makefile, t)
            self.assertIsNotNone(body, t)
            body = "\n".join(l for l in body.split("\n") if not re.match(r"^\t@?#", l))
            for tool in ("xxd", "bs=1m"):
                if tool in body:
                    bad.append(f"{t}: {tool}")
        self.assertEqual(bad, [], "GNU coreutils / Ubuntu runners reject these")


if __name__ == "__main__":
    unittest.main()
