"""Tests for `tools/rk3588_make_sdimage.py`'s A/B boot-control block (BCB)
output (OTA-3, 2026-10-10: format v2, mirrored copies).

Covers:
- `build_bcb()` emits a v2 sector (format_version=2, seq/flags fields,
  CRC32 over bytes 0..28) that decodes the same way
  boot/rk3588-skeleton/src/bootctl.rs's `decode()` does.
- `--ab` writes BOTH mirrored copies (LBA 16383 and the new LBA 16382)
  with matching, v2-decodable content.

This is a HOST_ONLY test (listed in tests/python/run_python_tests.sh's
HOST_ONLY_TESTS — the MicroPython Unix binary has no `subprocess`/`zlib`
module parity needed here) and runs under plain `pytest`, the same
convention as tests/python/test_pack_llm_v2.py.
"""

import pathlib
import re
import struct
import subprocess
import sys
import zlib

REPO = pathlib.Path(__file__).resolve().parents[2]
TOOL = REPO / "tools" / "rk3588_make_sdimage.py"

sys.path.insert(0, str(REPO / "tools"))
import rk3588_make_sdimage as sdimage  # type: ignore  # noqa: E402

SECTOR = 512
BCB_LBA = 16383
BCB_MIRROR_LBA = 16382


def _decode_v2(sector: bytes) -> dict:
    assert sector[0:4] == b"NXBC", f"bad magic {sector[0:4]!r}"
    assert sector[4] == 2, f"expected format_version 2, got {sector[4]}"
    crc_actual = zlib.crc32(sector[:28]) & 0xFFFFFFFF
    (crc_stored,) = struct.unpack_from("<I", sector, 28)
    assert crc_actual == crc_stored, f"CRC mismatch: {crc_actual:#x} != {crc_stored:#x}"
    active, pending, tries = sector[5], sector[6], sector[7]
    version_a, version_b = struct.unpack_from("<II", sector, 8)
    (boot_counter,) = struct.unpack_from("<I", sector, 16)
    (seq,) = struct.unpack_from("<I", sector, 20)
    flags = sector[24]
    return {
        "active": active, "pending": pending, "tries": tries,
        "version_a": version_a, "version_b": version_b,
        "boot_counter": boot_counter, "seq": seq, "flags": flags,
    }


def test_build_bcb_is_v2():
    sector = sdimage.build_bcb()
    decoded = _decode_v2(sector)
    assert decoded["active"] == 0  # slot A
    assert decoded["pending"] == 0xFF  # none
    assert decoded["tries"] == 0
    assert decoded["version_a"] == 1
    assert decoded["version_b"] == 0
    assert decoded["boot_counter"] == 0
    assert decoded["seq"] == 0
    assert decoded["flags"] == 0


def test_build_bcb_honors_seq_argument():
    sector = sdimage.build_bcb(seq=42)
    assert _decode_v2(sector)["seq"] == 42


def test_mirror_byte_offset_matches_skeleton_mirror_lba():
    # BCB_MIRROR_BYTE_OFF must land exactly one sector before BCB_BYTE_OFF,
    # i.e. at LBA 16382 — same value as boot/rk3588-skeleton/src/bootctl.rs
    # BCB_MIRROR_LBA and src/kernel/block_dev.rs OTA_WINDOW_START_LBA.
    assert sdimage.BCB_BYTE_OFF - sdimage.BCB_MIRROR_BYTE_OFF == SECTOR
    assert sdimage.BCB_MIRROR_BYTE_OFF // SECTOR == BCB_MIRROR_LBA
    assert sdimage.BCB_BYTE_OFF // SECTOR == BCB_LBA


def test_ab_image_writes_both_mirrored_v2_copies(tmp_path):
    skel = tmp_path / "skeleton.img"
    kern = tmp_path / "kernel.bin"
    out = tmp_path / "out.img"
    # Tiny dummy payloads — build_bcb()/the --ab path don't care about
    # their content, only that they're small enough to clear _MAX_SKEL.
    skel.write_bytes(b"\x00" * 64)
    kern.write_bytes(b"\x11" * 256)

    result = subprocess.run(
        [sys.executable, str(TOOL), "--ab", str(skel), str(kern), str(out)],
        capture_output=True, text=True, cwd=REPO,
    )
    assert result.returncode == 0, f"sdimage build failed: {result.stderr}"
    assert "mirrored" in result.stdout, "expected mirrored-BCB confirmation message"

    data = out.read_bytes()
    copy0 = data[BCB_LBA * SECTOR:(BCB_LBA + 1) * SECTOR]
    copy1 = data[BCB_MIRROR_LBA * SECTOR:(BCB_MIRROR_LBA + 1) * SECTOR]

    decoded0 = _decode_v2(copy0)
    decoded1 = _decode_v2(copy1)
    assert decoded0 == decoded1, "both initial mirrored copies must carry identical content"
    assert decoded0["active"] == 0 and decoded0["pending"] == 0xFF


# ── OTA-7 (2026-10-10): kernel-size / BL31-size guards + fast-flash BCB reset ──

import rk3588_kernel_payload as kernel_payload  # type: ignore  # noqa: E402


def test_sdimage_rejects_oversize_kernel(tmp_path):
    # A kernel between the 32 MiB OTA slot capacity and the skeleton's own
    # sanity cap must be rejected at image-build time, not silently written
    # (it would corrupt the neighbouring slot's header the first time OTA
    # stages a candidate into the OTHER slot).
    skel = tmp_path / "skeleton.img"
    kern = tmp_path / "kernel.bin"
    out = tmp_path / "out.img"
    skel.write_bytes(b"\x00" * 64)
    kern.write_bytes(b"\x22" * (sdimage.SLOT_CAPACITY_BYTES))  # +512 header > cap

    result = subprocess.run(
        [sys.executable, str(TOOL), str(skel), str(kern), str(out)],
        capture_output=True, text=True, cwd=REPO,
    )
    assert result.returncode != 0
    assert "slot capacity" in result.stderr.lower()
    assert not out.exists()


def test_sdimage_accepts_kernel_up_to_slot_capacity(tmp_path):
    skel = tmp_path / "skeleton.img"
    kern = tmp_path / "kernel.bin"
    out = tmp_path / "out.img"
    skel.write_bytes(b"\x00" * 64)
    # header (512) + kernel exactly == the OTA-deliverable slot image cap.
    kern.write_bytes(b"\x33" * (sdimage.MAX_SLOT_IMAGE_BYTES - 512))

    result = subprocess.run(
        [sys.executable, str(TOOL), str(skel), str(kern), str(out)],
        capture_output=True, text=True, cwd=REPO,
    )
    assert result.returncode == 0, f"sdimage build failed: {result.stderr}"
    assert out.exists()


def test_sdimage_rejects_the_band_that_builds_but_cannot_be_ota_delivered(tmp_path):
    # Final whole-branch review (2026-10-10, I3): a kernel whose header +
    # body is exactly SLOT_CAPACITY_BYTES used to build (and boot) but was
    # one sector over ota_doorbell_plan::MAX_OTA_IMAGE_BYTES, so it could
    # never be delivered over OTA.  The tools now emit only OTA-deliverable
    # slot images.
    skel = tmp_path / "skeleton.img"
    kern = tmp_path / "kernel.bin"
    out = tmp_path / "out.img"
    skel.write_bytes(b"\x00" * 64)
    kern.write_bytes(b"\x34" * (sdimage.SLOT_CAPACITY_BYTES - 512))

    result = subprocess.run(
        [sys.executable, str(TOOL), str(skel), str(kern), str(out)],
        capture_output=True, text=True, cwd=REPO,
    )
    assert result.returncode != 0
    assert "slot capacity" in result.stderr.lower()
    assert not out.exists()


def test_sdimage_rejects_bl31_into_bcb(tmp_path):
    # A BL31 image larger than `_MAX_BL31` is already rejected today (so it
    # can never grow into the kernel header, let alone the BCB sectors
    # further along) — this test pins that existing guard still fires for
    # a BL31 big enough that, unguarded, it would reach into the BCB
    # mirror sector at LBA 16382.
    skel = tmp_path / "skeleton.img"
    kern = tmp_path / "kernel.bin"
    bl31 = tmp_path / "bl31.elf"
    out = tmp_path / "out.img"
    skel.write_bytes(b"\x00" * 64)
    kern.write_bytes(b"\x44" * 256)
    # Comfortably larger than _MAX_BL31 (BL31_BYTE_OFF - 512 = ~4 MiB) and
    # than the gap to the BCB mirror sector (~8 MiB).
    bl31.write_bytes(b"\x55" * (sdimage.BCB_MIRROR_BYTE_OFF))

    result = subprocess.run(
        [sys.executable, str(TOOL), str(skel), str(kern), str(out), str(bl31)],
        capture_output=True, text=True, cwd=REPO,
    )
    assert result.returncode != 0
    assert "bl31" in result.stderr.lower()
    assert not out.exists()


def test_kernel_payload_resets_bcb(tmp_path):
    kern = tmp_path / "kernel.bin"
    out = tmp_path / "kernel-payload.img"
    bcb_out = tmp_path / "kernel-bcb-reset.img"
    kern.write_bytes(b"\x66" * 1024)
    blob_lba = 65535  # well past the kernel region for this tiny fake kernel

    result = subprocess.run(
        [
            sys.executable,
            str(REPO / "tools" / "rk3588_kernel_payload.py"),
            str(kern), str(out), str(blob_lba), str(bcb_out),
        ],
        capture_output=True, text=True, cwd=REPO,
    )
    assert result.returncode == 0, f"kernel_payload failed: {result.stderr}"
    assert "BCB" in result.stdout

    data = bcb_out.read_bytes()
    assert len(data) == 2 * SECTOR
    copy_mirror = data[0:SECTOR]
    copy_primary = data[SECTOR:2 * SECTOR]
    decoded_mirror = _decode_v2(copy_mirror)
    decoded_primary = _decode_v2(copy_primary)
    assert decoded_mirror == decoded_primary
    assert decoded_mirror["active"] == 0  # slot A
    assert decoded_mirror["pending"] == 0xFF  # none
    assert decoded_mirror["tries"] == 0


def test_kernel_payload_build_bcb_matches_sdimage_build_bcb():
    # The two tools' BCB construction must never diverge.
    assert kernel_payload.build_bcb() == sdimage.build_bcb()


# ── I3 (final whole-branch review, 2026-10-10): slot-capacity single source ──

BOOTCTL_RS = REPO / "boot" / "rk3588-skeleton" / "src" / "bootctl.rs"
OTA_PLAN_RS = REPO / "src" / "kernel" / "ota_doorbell_plan.rs"


def _rust_u64_literal(text: str, name: str) -> int:
    match = re.search(rf"^pub const {name}: u64 = (\d+);", text, re.MULTILINE)
    assert match, f"{name} is no longer a plain u64 literal in bootctl.rs — update this pin"
    return int(match.group(1))


def test_slot_capacity_is_derived_from_bootctl_rs():
    # Mechanical cross-check against the Rust single source of truth,
    # replacing the hand-synced-literal comment: read the slot header LBAs
    # bootctl.rs actually defines and recompute SLOT_CAPACITY_BYTES with
    # bootctl.rs's own formula.
    text = BOOTCTL_RS.read_text()
    slot_a = _rust_u64_literal(text, "SLOT_A_HDR_LBA")
    slot_b = _rust_u64_literal(text, "SLOT_B_HDR_LBA")
    assert re.search(
        r"^pub const SLOT_CAPACITY_BYTES: u64 = \(SLOT_B_HDR_LBA - SLOT_A_HDR_LBA\) \* 512;",
        text,
        re.MULTILINE,
    ), "bootctl.rs SLOT_CAPACITY_BYTES formula changed — update this pin"
    assert sdimage.SLOT_CAPACITY_BYTES == (slot_b - slot_a) * SECTOR
    # The fast-flash tool has no copy of its own any more.
    assert kernel_payload.SLOT_CAPACITY_BYTES is sdimage.SLOT_CAPACITY_BYTES
    assert kernel_payload.KERNEL_BYTE_OFF == slot_a * SECTOR, "fast-flash writes slot A"


def test_max_slot_image_matches_the_ota_delivery_cap():
    # ota_doorbell_plan::MAX_OTA_IMAGE_BYTES = stride * 512 - 512; the
    # Rust host test plan_max_image_fits_slot pins that arithmetic and
    # window_matches_bootctl pins the stride to bootctl.rs.
    assert re.search(
        r"pub const MAX_OTA_IMAGE_BYTES: usize =\s*\(OTA_SLOT_STRIDE_SECTORS as usize\) \* SECTOR_BYTES - SECTOR_BYTES;",
        OTA_PLAN_RS.read_text(),
    ), "MAX_OTA_IMAGE_BYTES formula changed — update this pin"
    assert sdimage.MAX_SLOT_IMAGE_BYTES == sdimage.SLOT_CAPACITY_BYTES - SECTOR
    assert kernel_payload.MAX_SLOT_IMAGE_BYTES is sdimage.MAX_SLOT_IMAGE_BYTES


def _run_payload(tmp_path, kernel_len: int):
    kern = tmp_path / "kernel.bin"
    out = tmp_path / "kernel-payload.img"
    kern.write_bytes(b"\x77" * kernel_len)
    # A model-blob LBA far past slot B, so only the new slot guard can fire.
    blob_lba = 4 * 1024 * 1024 * 1024 // SECTOR
    result = subprocess.run(
        [
            sys.executable,
            str(REPO / "tools" / "rk3588_kernel_payload.py"),
            str(kern), str(out), str(blob_lba),
        ],
        capture_output=True, text=True, cwd=REPO,
    )
    return result, out


def test_kernel_payload_rejects_kernel_that_would_overrun_slot_b(tmp_path):
    result, out = _run_payload(tmp_path, sdimage.MAX_SLOT_IMAGE_BYTES - 512 + 1)
    assert result.returncode != 0
    assert "slot capacity" in result.stderr.lower()
    assert not out.exists(), "nothing may be written for an oversized kernel"


def test_kernel_payload_accepts_kernel_up_to_the_slot_cap(tmp_path):
    result, out = _run_payload(tmp_path, sdimage.MAX_SLOT_IMAGE_BYTES - 512)
    assert result.returncode == 0, f"kernel_payload failed: {result.stderr}"
    # Padded to 1 MiB but still ends at or before slot B's header (40 MiB).
    assert sdimage.KERNEL_BYTE_OFF + out.stat().st_size <= 81920 * SECTOR
