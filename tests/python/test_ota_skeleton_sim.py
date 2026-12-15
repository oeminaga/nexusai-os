"""Tests for `tools/ota_skeleton_sim.py` (OTA-8a).

Covers:
- `selftest` subcommand exits 0 (it is the test suite for the module's
  pure BCB decode/choose/read_pair/try_stage logic against the shared
  vector file tests/fixtures/ota/bcb_vectors.json).
- One small end-to-end integration check: build a tiny fake disk image
  via `rk3588_make_sdimage.build_bcb()` (the existing packer-side v2
  encoder), run `choose` against it as a subprocess, and hand-decode the
  resulting on-disk bytes to confirm they match what `choose()` should
  have written (seq advanced, stale copy picked, boot_counter bumped).

This is a HOST_ONLY test (subprocess/zlib/struct, no MicroPython parity
needed), same convention as tests/python/test_rk3588_sdimage.py.
"""

import pathlib
import struct
import subprocess
import sys
import tempfile
import zlib

REPO = pathlib.Path(__file__).resolve().parents[2]
TOOL = REPO / "tools" / "ota_skeleton_sim.py"

sys.path.insert(0, str(REPO / "tools"))
import rk3588_make_sdimage as sdimage  # type: ignore  # noqa: E402

SECTOR = 512
BCB_LBA = 16383
BCB_MIRROR_LBA = 16382


def test_selftest_passes():
    result = subprocess.run(
        [sys.executable, str(TOOL), "selftest"],
        capture_output=True,
        text=True,
    )
    assert result.returncode == 0, (
        f"selftest failed: stdout={result.stdout!r} stderr={result.stderr!r}"
    )
    assert "selftest:" in result.stdout
    assert "passed" in result.stdout


def _decode_v2(sector: bytes) -> dict:
    assert sector[0:4] == b"NXBC"
    assert sector[4] == 2
    crc_actual = zlib.crc32(sector[:28]) & 0xFFFFFFFF
    (crc_stored,) = struct.unpack_from("<I", sector, 28)
    assert crc_actual == crc_stored, "CRC mismatch in resulting sector"
    active, pending, tries = sector[5], sector[6], sector[7]
    version_a, version_b = struct.unpack_from("<II", sector, 8)
    (boot_counter,) = struct.unpack_from("<I", sector, 16)
    (seq,) = struct.unpack_from("<I", sector, 20)
    flags = sector[24]
    return {
        "active": active,
        "pending": pending,
        "tries": tries,
        "version_a": version_a,
        "version_b": version_b,
        "boot_counter": boot_counter,
        "seq": seq,
        "flags": flags,
    }


def test_choose_against_fake_disk_image():
    # Build a tiny fake disk: just enough to hold both BCB sectors
    # (copy1 at LBA 16382, copy0 at LBA 16383).
    with tempfile.NamedTemporaryFile(suffix=".img", delete=False) as handle:
        path = pathlib.Path(handle.name)
        handle.truncate((BCB_LBA + 1) * SECTOR)

    try:
        bcb = sdimage.build_bcb(seq=0)  # active=A, nothing pending, seq=0
        with open(path, "r+b") as handle:
            handle.seek(BCB_LBA * SECTOR)
            handle.write(bcb)
            handle.seek(BCB_MIRROR_LBA * SECTOR)
            handle.write(bcb)

        result = subprocess.run(
            [sys.executable, str(TOOL), "choose", str(path)],
            capture_output=True,
            text=True,
        )
        assert result.returncode == 0, result.stderr
        line = result.stdout.strip()
        # Stable summary-line format (see the tool's module docstring):
        # nothing was pending, so this is a plain active-slot boot.
        assert line == (
            "chose slot=A probationary=false rolled_back=false "
            "tries_left=0 boot_counter=1 seq=0"
        ), line

        # Both copies started with seq=0 (an exact tie) -> read_pair()
        # deterministically picks copy 0 and names copy 1 stale, so the
        # write lands on copy 1 (BCB_MIRROR_LBA) with seq bumped to 1.
        # Copy 0 must be untouched.
        with open(path, "rb") as handle:
            handle.seek(BCB_LBA * SECTOR)
            copy0 = handle.read(SECTOR)
            handle.seek(BCB_MIRROR_LBA * SECTOR)
            copy1 = handle.read(SECTOR)

        decoded0 = _decode_v2(copy0)
        decoded1 = _decode_v2(copy1)

        assert decoded0["seq"] == 0, "copy0 (fresh copy) must be untouched"
        assert decoded0["boot_counter"] == 0

        assert decoded1["seq"] == 1, "copy1 (stale copy) must receive seq+1"
        assert decoded1["boot_counter"] == 1
        assert decoded1["active"] == 0
        assert decoded1["pending"] == 0xFF
        assert decoded1["tries"] == 0
    finally:
        path.unlink(missing_ok=True)


def test_choose_both_copies_invalid_does_not_write():
    """Mirrors boot/rk3588-skeleton/src/main.rs's real boot path: when
    both BCB copies fail to decode (fresh/un-provisioned or corrupted
    disk), the skeleton falls through to its pre-initialized locals
    WITHOUT calling choose() or writing anything back. The simulator must
    do the same -- it must NOT fabricate and persist a
    BootControlBlock::initial() sector (that would be a phantom write a
    real board never performs)."""
    with tempfile.NamedTemporaryFile(suffix=".img", delete=False) as handle:
        path = pathlib.Path(handle.name)
        handle.truncate((BCB_LBA + 1) * SECTOR)  # all-zero: both copies invalid

    try:
        with open(path, "rb") as handle:
            handle.seek(BCB_MIRROR_LBA * SECTOR)
            before_copy1 = handle.read(SECTOR)
            handle.seek(BCB_LBA * SECTOR)
            before_copy0 = handle.read(SECTOR)
        assert before_copy0 == b"\x00" * SECTOR
        assert before_copy1 == b"\x00" * SECTOR

        result = subprocess.run(
            [sys.executable, str(TOOL), "choose", str(path)],
            capture_output=True,
            text=True,
        )
        assert result.returncode == 0, result.stderr
        line = result.stdout.strip()
        assert line == (
            "no_bcb slot=A header_lba=16384 boot_counter=0 "
            "reason=both_copies_invalid"
        ), line

        # Disk must be byte-for-byte untouched -- no phantom write.
        with open(path, "rb") as handle:
            handle.seek(BCB_MIRROR_LBA * SECTOR)
            after_copy1 = handle.read(SECTOR)
            handle.seek(BCB_LBA * SECTOR)
            after_copy0 = handle.read(SECTOR)
        assert after_copy0 == before_copy0
        assert after_copy1 == before_copy1

        # `hang` over several attempts must behave identically each time
        # (no state ever changes) and report the no_bcb terminal outcome.
        result = subprocess.run(
            [sys.executable, str(TOOL), "hang", str(path), "3"],
            capture_output=True,
            text=True,
        )
        assert result.returncode == 0, result.stderr
        lines = result.stdout.strip().splitlines()
        assert len(lines) == 4
        for line in lines[:3]:
            assert line == (
                "no_bcb slot=A header_lba=16384 boot_counter=0 "
                "reason=both_copies_invalid"
            ), line
        assert lines[3] == "hang: terminal outcome no_bcb (both copies invalid; no choose() ran)"
    finally:
        path.unlink(missing_ok=True)
