"""Tests for tools/gen_int8_blob.py — the GPL-free RKNPU INT8 blob generator.

The tool's built-in parity gate (regenerate six known shapes, byte-compare
against the bundled blobs) IS the test oracle; this wraps it so CI exercises
it, and pins the OLMoE expert down-proj blob (2048x1024) that the generator
was written for.

Host-only pytest file (see HOST_ONLY_TESTS in run_python_tests.sh).
"""

from __future__ import annotations

import pathlib
import subprocess
import sys

import pytest

REPO = pathlib.Path(__file__).resolve().parents[2]
TOOL = REPO / "tools" / "gen_int8_blob.py"
ASSETS = REPO / "assets" / "rknpu_matvec"

# The RKNPU blobs are not distributed with the public repository
# (THIRD_PARTY.md); these tests run only where they were supplied.
pytestmark = pytest.mark.skipif(
    not (ASSETS / "2048x2048x2048_m2.rknnblob").exists(),
    reason="assets/rknpu_matvec blobs not supplied",
)

# Same set as the tool's PARITY_SHAPES — the byte-exact oracle blobs.
ORACLE_SHAPES = [(2048, 2048), (2048, 1536), (1024, 2048), (1024, 512), (512, 256), (256, 2048)]


def _stage_oracles(tmp_path: pathlib.Path) -> pathlib.Path:
    out = tmp_path / "blobs"
    out.mkdir()
    for rows, cols in ORACLE_SHAPES:
        (out / f"{rows}x{cols}x{cols}_m2.rknnblob").write_bytes(
            (ASSETS / f"{rows}x{cols}x{cols}_m2.rknnblob").read_bytes()
        )
    return out


def _run(rows: int, cols: int, out: pathlib.Path) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, str(TOOL), "--rows", str(rows), "--cols", str(cols), "--out", str(out)],
        capture_output=True,
        text=True,
    )


def test_olmoe_down_proj_blob_generated_and_committed(tmp_path):
    # Generate into a scratch dir with the oracle blobs staged alongside.
    out = _stage_oracles(tmp_path)
    r = _run(2048, 1024, out)
    assert r.returncode == 0, f"generator failed:\n{r.stderr}\n{r.stdout}"
    assert "parity ok" in r.stdout
    blob = (out / "2048x1024x1024_m2.rknnblob").read_bytes()
    # The generated blob must match the one committed to the assets dir.
    committed = (ASSETS / "2048x1024x1024_m2.rknnblob").read_bytes()
    assert blob == committed, "committed 2048x1024 blob drifted from the generator"
    assert (out / "2048x1024x1024_m2.offsets").read_text().strip() == "170 242 458"


def test_generator_rejects_misaligned_geometry(tmp_path):
    out = _stage_oracles(tmp_path)
    r = _run(1000, 1000, out)
    assert r.returncode != 0
    assert "multiple of 16" in (r.stderr + r.stdout)


def test_regenerated_reference_is_byte_identical(tmp_path):
    # Regenerate the 2048x2048 reference — the strongest single-shape check.
    out = _stage_oracles(tmp_path)
    r = _run(2048, 2048, out)
    assert r.returncode == 0, r.stderr
    got = (out / "2048x2048x2048_m2.rknnblob").read_bytes()
    want = (ASSETS / "2048x2048x2048_m2.rknnblob").read_bytes()
    assert got == want
