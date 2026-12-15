#!/usr/bin/env python3
"""Build the 8 MiB kernel-region payload for a fast kernel-only reflash.

The Orange Pi 5B LLM image (see rk3588_make_sdimage.py) lays the kernel out as:
  byte 8 MiB       : 512-byte kernel size header  [MAGIC u32 LE][kernel_bytes u32 LE]
  byte 8 MiB + 512 : kernel.bin

`make flash-orangepi-5b-llm-kernel` rebuilds only kernel.bin and rewrites just
this region (header + kernel), leaving the first-stage skeleton/BL31 (< 8 MiB)
and the model blob (at LLM_LBA) untouched. Because the kernel size changes per
build, the header MUST be rewritten alongside the kernel — this script emits
`header || kernel || zero-pad-to-1MiB` so a single `dd bs=1m seek=8` places it.

Usage: rk3588_kernel_payload.py <kernel.bin> <out.img> <blob_lba> [bcb_out.img]
  blob_lba: the model-blob start LBA (ORANGEPI5B_LLM_LBA); used only as a guard
            so a runaway kernel can't overwrite the model region.
  bcb_out.img: OTA-7 (2026-10-10) optional. When given, ALSO writes a fresh
            v2 boot-control-block pair (slot A active, nothing pending) as a
            separate small (1 KiB) payload meant for its own `dd` at
            seek=<BCB_MIRROR_BYTE_OFF>. A fast kernel-only reflash otherwise
            leaves a stale BCB in place: once a card has OTA-confirmed onto
            slot B, the skeleton keeps booting slot B's (now overwritten,
            garbage) kernel region instead of the freshly-flashed one at the
            historical 8 MiB offset. Deliberately a SEPARATE output/dd step
            (not merged into the kernel-region payload above) so the gap
            between the kernel region (ends well under 16 MiB) and the BCB
            sectors (16382/16383) — which may hold BL31 — is never touched.

Final whole-branch review (2026-10-10, I3): the kernel region written here IS
OTA slot A (header at 8 MiB, slot B's header at 40 MiB).  A kernel that does
not fit the slot is refused before anything is written, with the same cap
rk3588_make_sdimage.py and the OTA delivery path enforce — previously an
oversized kernel was padded and written straight over slot B's header and
the skeleton only noticed afterwards (`ksize > MAX_KERNEL`).
"""
import struct
import sys
import zlib

# Single Python source for the slot geometry (pinned against bootctl.rs by
# tests/python/test_rk3588_sdimage.py).  This script lives next to
# rk3588_make_sdimage.py and is always run as `python3 tools/<script>`, so
# the tools directory is on sys.path.
from rk3588_make_sdimage import MAX_SLOT_IMAGE_BYTES, SLOT_CAPACITY_BYTES

MAGIC = 0x4C4B584E  # 'NXKL' LE — must match the sdmmc kernel-header check
KERNEL_BYTE_OFF = 8 * 1024 * 1024
HEADER_LEN = 512
MIB = 1024 * 1024

# Mirrors tools/rk3588_make_sdimage.py's build_bcb()/BCB_MIRROR_BYTE_OFF —
# keep in sync by hand (same convention as this file's other mirrored
# constants against boot/rk3588-skeleton/src/bootctl.rs).
BCB_BYTE_OFF = KERNEL_BYTE_OFF - 512          # LBA 16383
BCB_MIRROR_BYTE_OFF = BCB_BYTE_OFF - 512      # LBA 16382


def build_bcb(seq: int = 0) -> bytes:
    """Fresh v2 BCB: slot A active, nothing pending, tries=0, versions=[1,0].
    Byte-for-byte identical construction to rk3588_make_sdimage.py's
    build_bcb() — do not let the two diverge."""
    bcb = bytearray(512)
    struct.pack_into("<I", bcb, 0, 0x4342_584E)  # "NXBC" LE
    bcb[4] = 2          # format version (v2)
    bcb[5] = 0          # active_slot = A
    bcb[6] = 0xFF       # pending_slot = none
    bcb[7] = 0          # tries_remaining
    struct.pack_into("<I", bcb, 8, 1)   # slot A version
    struct.pack_into("<I", bcb, 12, 0)  # slot B version
    struct.pack_into("<I", bcb, 16, 0)  # boot counter
    struct.pack_into("<I", bcb, 20, seq & 0xFFFFFFFF)  # seq
    bcb[24] = 0         # flags (reserved)
    struct.pack_into("<I", bcb, 28, zlib.crc32(bytes(bcb[:28])) & 0xFFFFFFFF)
    return bytes(bcb)


def main() -> int:
    if len(sys.argv) not in (4, 5):
        print(
            "usage: rk3588_kernel_payload.py <kernel.bin> <out.img> <blob_lba> [bcb_out.img]",
            file=sys.stderr,
        )
        return 2
    kern_path, out_path, blob_lba_s = sys.argv[1:4]
    bcb_out_path = sys.argv[4] if len(sys.argv) == 5 else None
    blob_lba = int(blob_lba_s, 0)

    with open(kern_path, "rb") as f:
        kern = f.read()
    if not kern:
        print(f"ERROR: {kern_path} is empty", file=sys.stderr)
        return 1

    if HEADER_LEN + len(kern) > MAX_SLOT_IMAGE_BYTES:
        print(
            f"ERROR: kernel {len(kern)} B (+{HEADER_LEN} B header) exceeds the "
            f"{MAX_SLOT_IMAGE_BYTES:#x} B OTA slot capacity "
            f"({SLOT_CAPACITY_BYTES // MIB} MiB slot less one sector) — writing "
            "it would overrun slot B's header at 40 MiB",
            file=sys.stderr,
        )
        return 1

    header = struct.pack("<II", MAGIC, len(kern)) + b"\x00" * (HEADER_LEN - 8)
    payload = header + kern
    # Pad to a 1 MiB boundary so `dd bs=1m` accepts the final block on macOS rdisk.
    payload += b"\x00" * ((-len(payload)) % MIB)

    end_byte = KERNEL_BYTE_OFF + len(payload)
    blob_byte = blob_lba * 512
    if end_byte > blob_byte:
        print(
            f"ERROR: kernel payload ends at byte {end_byte} which overruns the "
            f"model blob at byte {blob_byte} (LBA {blob_lba}); raise "
            f"ORANGEPI5B_LLM_LBA above {(end_byte + 511) // 512}",
            file=sys.stderr,
        )
        return 1

    with open(out_path, "wb") as f:
        f.write(payload)
    print(f"kernel payload: {len(payload)} B ({len(kern)} B kernel) -> byte "
          f"{KERNEL_BYTE_OFF} (8 MiB); model blob at byte {blob_byte} preserved")

    if bcb_out_path is not None:
        # Two mirrored copies, mirror sector first then primary — same
        # relative layout build_bcb()'s caller in rk3588_make_sdimage.py
        # writes, as one contiguous 1 KiB blob so a single `dd` at
        # seek=<BCB_MIRROR_BYTE_OFF> places both sectors in one shot.
        bcb = build_bcb()
        bcb_payload = bcb + bcb
        with open(bcb_out_path, "wb") as f:
            f.write(bcb_payload)
        print(
            f"kernel payload: BCB pair ({len(bcb_payload)} B) -> byte "
            f"{BCB_MIRROR_BYTE_OFF} (slot A active, v2, mirrored)"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
