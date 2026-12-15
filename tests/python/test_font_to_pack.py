"""Tests for `tools/font_to_pack.py` — the host converter that turns a
TTF/OTF into an `NXFP0001` font pack for `src/kernel/font_pack.rs`.

Covers:
- `--check` accepts the committed fixture pack and prints its summary
- a flipped payload byte is refused with the kernel's code (FP05), a bad
  magic with FP02 — the Python reader mirrors `PackError::code()`
- a fresh conversion of Inter (when the pinned TTF is in `.state/fonts-src`,
  i.e. after `make fetch-fonts`) is deterministic and reproduces the
  committed fixture byte for byte

Host-only pytest file. See `tests/python/run_python_tests.sh`'s
HOST_ONLY_TESTS array.
"""

from __future__ import annotations

import pathlib
import subprocess
import sys

import pytest

REPO = pathlib.Path(__file__).resolve().parents[2]
TOOL = REPO / "tools" / "font_to_pack.py"
FIXTURE = REPO / "tests" / "fixtures" / "fontpack" / "fixture-regular.nxf"
INTER = REPO / ".state" / "fonts-src" / "inter" / "extras" / "ttf" / "Inter-Regular.ttf"


def _run(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, str(TOOL), *args], capture_output=True, text=True)


def test_check_accepts_fixture():
    r = _run("--check", str(FIXTURE))
    assert r.returncode == 0, r.stderr
    assert "family=fixture" in r.stdout
    assert "strikes=16,32" in r.stdout


def test_check_refuses_flipped_byte(tmp_path):
    data = bytearray(FIXTURE.read_bytes())
    data[-1] ^= 0x10
    bad = tmp_path / "bad.nxf"
    bad.write_bytes(data)
    r = _run("--check", str(bad))
    assert r.returncode != 0
    assert "FP05" in r.stdout + r.stderr


def test_check_refuses_bad_magic(tmp_path):
    data = bytearray(FIXTURE.read_bytes())
    data[0] ^= 1
    bad = tmp_path / "bad.nxf"
    bad.write_bytes(data)
    r = _run("--check", str(bad))
    assert r.returncode != 0
    assert "FP02" in r.stdout + r.stderr


def test_dump_matches_committed(tmp_path):
    out = tmp_path / "dump.txt"
    r = _run("--check", str(FIXTURE), "--dump", str(out))
    assert r.returncode == 0, r.stderr
    assert out.read_text() == FIXTURE.with_suffix(".dump.txt").read_text()


def test_conversion_reproduces_fixture(tmp_path):
    pytest.importorskip("PIL")
    if not INTER.exists():
        pytest.skip("pinned Inter TTF not fetched (make fetch-fonts)")
    out = tmp_path / "fixture-regular.nxf"
    r = _run(str(INTER), "--family", "fixture", "--weight", "regular", "--box", "16,32",
             "--only", "0x20-0x7E", "-o", str(out))
    assert r.returncode == 0, r.stderr
    assert out.stat().st_size < 64 * 1024
    assert out.read_bytes() == FIXTURE.read_bytes()
