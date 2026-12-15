#!/usr/bin/env python3
"""Host tests for tools/rng_capture.py (ENT, gap review 2026-09-29
security-crypto-trust-05 board evidence)."""
from __future__ import annotations

import json
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
sys.path.insert(0, str(REPO_ROOT / "tools"))
import rng_capture  # type: ignore  # noqa: E402


def _log(data: bytes, declared: int | None = None, source: str = "rk3588-trng") -> str:
    lines = ["boot noise", "rng: source=rk3588-trng health=ok"]
    for i in range(0, len(data), 32):
        lines.append("rng raw: " + data[i:i + 32].hex() + "\r")
    if declared is not None:
        lines.append(f"rng raw: done bytes={declared} source={source}")
    return "\n".join(lines) + "\n"


class ExtractTests(unittest.TestCase):
    def test_extracts_bytes_and_metadata(self):
        data = bytes(range(64))
        got, meta = rng_capture.extract(_log(data, 64))
        self.assertEqual(got, data)
        self.assertEqual(meta, {"declared_bytes": 64, "source": "rk3588-trng"})

    def test_done_line_is_not_parsed_as_hex(self):
        got, _ = rng_capture.extract("rng raw: done bytes=0 source=arm-rndr\n")
        self.assertEqual(got, b"")


class EstimatorTests(unittest.TestCase):
    def test_constant_data_has_zero_min_entropy(self):
        self.assertAlmostEqual(rng_capture.mcv_min_entropy(b"\x00" * 4096), 0.0)

    def test_random_data_is_near_eight_bits(self):
        h = rng_capture.mcv_min_entropy(os.urandom(1 << 16))
        self.assertGreater(h, 7.0)
        self.assertLessEqual(h, 8.0)


class CliTests(unittest.TestCase):
    def test_incomplete_capture_exits_nonzero(self):
        with tempfile.TemporaryDirectory() as d:
            log = pathlib.Path(d) / "s.log"
            log.write_text(_log(os.urandom(64), declared=128))
            res = subprocess.run(
                [sys.executable, str(REPO_ROOT / "tools/rng_capture.py"), str(log)],
                capture_output=True, text=True,
            )
            self.assertEqual(res.returncode, 1)

    def test_complete_capture_writes_bin_and_json(self):
        with tempfile.TemporaryDirectory() as d:
            data = os.urandom(4096)
            log = pathlib.Path(d) / "s.log"
            log.write_text(_log(data, declared=4096))
            out_bin = pathlib.Path(d) / "r.bin"
            out_json = pathlib.Path(d) / "r.json"
            res = subprocess.run(
                [sys.executable, str(REPO_ROOT / "tools/rng_capture.py"), str(log),
                 "--out", str(out_bin), "--json", str(out_json)],
                capture_output=True, text=True,
            )
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertEqual(out_bin.read_bytes(), data)
            summary = json.loads(out_json.read_text())
            self.assertTrue(summary["complete"])
            self.assertEqual(summary["bytes"], 4096)
            self.assertEqual(summary["source"], "rk3588-trng")


if __name__ == "__main__":
    unittest.main(verbosity=2)
