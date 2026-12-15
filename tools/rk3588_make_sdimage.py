#!/usr/bin/env python3
"""Assemble the Orange Pi 5B SD image: first-stage skeleton + BL31 + kernel for DWMMC load.

Layout on the card:
  byte 0              : RKNS skeleton image (BootROM-loadable; runs the first stage)
  byte 4 MiB          : 512-byte BL31 size header  [BL31_MAGIC u32 LE][bl31_bytes u32 LE]  (LBA 8192)
                        [only written when bl31.elf is provided as the 4th argument]
  byte 4 MiB+512      : bl31.elf bytes                                                       (LBA 8193)
  byte 8 MiB          : 512-byte kernel size header  [MAGIC u32 LE][kernel_bytes u32 LE]    (LBA 16384)
  byte 8 MiB+512      : kernel.bin                                                           (LBA 16385)

With --signed (RFC 0002 Phase 2) the kernel/bl31 arguments are blobs from
tools/sign_boot_image.py that already carry their own header, placed verbatim:
a v2 header is 1 sector (512 B, image at +1 sector) and — PQC-4b (2026-10-11) —
a v3 hybrid Ed25519 + ML-DSA-65 header is 8 sectors (4096 B, image at +8).  The
header length is read from byte 8 (header_version) exactly as the skeleton's
verify.rs `header_len_for_version` does; any other version is refused.

The first stage (bl31-boot feature) reads the BL31 header at LBA 8192, loads the ELF
into a high scratch (0x0400_0000), parses + copies PT_LOAD segments, then chainloads
BL31 which later ERETs into the kernel at 0x480000.

Without the bl31.elf argument (3-arg form) the BL31 region is left as zeros and the
skeleton ERETs directly EL3->EL2 into the kernel.
"""
import struct
import sys
import zlib

BL31_BYTE_OFF = 4 * 1024 * 1024   # 4 MiB -> LBA 8192 (BL31 header), 8193 (BL31 data)
KERNEL_BYTE_OFF = 8 * 1024 * 1024  # 8 MiB -> LBA 16384 (kernel header), 16385 (kernel)
BCB_BYTE_OFF = KERNEL_BYTE_OFF - 512  # LBA 16383 — boot-control block copy 0 (--ab)
# OTA-3 (2026-10-10): mirrored BCB copy 1, one sector earlier (LBA 16382).
# Both sectors sit in the zero padding between the BL31 region (ends well
# below 4 MiB) and the kernel header at 8 MiB, so adding this one extra
# sector cannot collide with anything _MAX_SKEL/_MAX_BL31 already guard.
# Must stay numerically equal to boot/rk3588-skeleton/src/bootctl.rs's
# BCB_MIRROR_LBA and to src/kernel/block_dev.rs's OTA_WINDOW_START_LBA.
BCB_MIRROR_BYTE_OFF = BCB_BYTE_OFF - 512  # LBA 16382
BL31_MAGIC = 0x3133_4C42  # 'BL31' little-endian — must match skeleton BL31_MAGIC check
MAGIC = 0x4C4B584E         # 'NXKL' little-endian — must match sdmmc kernel-header check

# OTA-7 (2026-10-10): the A/B slot stride (SLOT_B_HDR_LBA - SLOT_A_HDR_LBA =
# 81920 - 16384 = 65536 sectors = 32 MiB) a staged kernel must fit inside,
# mirrored from boot/rk3588-skeleton/src/bootctl.rs's
# `SLOT_CAPACITY_BYTES`.  A kernel between 32 MiB and the skeleton's old
# 64 MiB sanity cap would load fine on a single-slot image but silently
# corrupt the NEIGHBOURING slot's header the first time OTA stages a
# candidate into the other slot — this guard catches that at image-build
# time instead of at the worst possible moment on a device.
#
# Final whole-branch review (2026-10-10, I3): no longer a hand-synced
# literal — tests/python/test_rk3588_sdimage.py derives the value from
# bootctl.rs's own SLOT_A_HDR_LBA / SLOT_B_HDR_LBA / SLOT_CAPACITY_BYTES
# definitions and fails if this drifts.  rk3588_kernel_payload.py imports
# both constants from here instead of carrying a second copy.
SLOT_CAPACITY_BYTES = 32 * 1024 * 1024
# The largest slot image (512-byte size header + kernel) the build tools
# emit: one sector under the slot capacity, i.e. exactly the OTA delivery
# cap `ota_doorbell_plan::MAX_OTA_IMAGE_BYTES` (stride - 512, pinned there
# by the Rust host test `plan_max_image_fits_slot`).  Until I3 the tools
# allowed header+kernel up to the full SLOT_CAPACITY_BYTES, leaving a
# 512-byte band of kernels that built and booted but could never be
# delivered over OTA (`ImageRejection::TooLarge`).  The skeleton's own
# loader cap (`MAX_KERNEL` in boot/rk3588-skeleton/src/main.rs,
# SLOT_CAPACITY_BYTES - 512 for the kernel body) is intentionally the
# looser physical bound — everything these tools emit satisfies both.
MAX_SLOT_IMAGE_BYTES = SLOT_CAPACITY_BYTES - 512
# PQC-4b: signed-header length by header_version byte — keep in sync with
# boot/rk3588-skeleton/src/verify.rs `header_len_for_version`.
HDR_BYTES_BY_VERSION = {2: 512, 3: 4096}


def split_signed(blob: bytes, what: str) -> tuple[bytes, bytes]:
    """Split a sign_boot_image.py blob into (header, image) by its version byte."""
    if len(blob) < 512:
        raise SystemExit(f"ERROR: signed {what} blob must be header + image")
    hlen = HDR_BYTES_BY_VERSION.get(blob[8])
    if hlen is None:
        raise SystemExit(
            f"ERROR: signed {what} blob has unsupported header_version {blob[8]} (expected 2 or 3)"
        )
    if len(blob) <= hlen:
        raise SystemExit(f"ERROR: signed {what} blob must be header({hlen}) + image")
    return blob[:hlen], blob[hlen:]


def build_bcb(seq: int = 0) -> bytes:
    """Initial A/B boot-control block (RFC 0002 Phase 3), format v2 (OTA-3,
    2026-10-10): slot A active at version 1, nothing pending.  Byte layout
    mirrors boot/rk3588-skeleton/src/bootctl.rs's `encode()` — keep in
    sync.  `seq` lets the two mirrored copies be written with their
    correct relative sequence numbers (copy 0 gets `seq`, copy 1 gets
    `seq` as well for the *initial* image — both copies start out equally
    "current"; `read_pair`'s copy-0-wins tie-break then treats copy 0 as
    primary from the very first boot, same as the historical single-copy
    behaviour)."""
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

# Maximum allowed sizes (guard rails matching skeleton constants)
_MAX_SKEL  = BL31_BYTE_OFF           # skeleton must not reach BL31 region (< 4 MiB)
_MAX_BL31  = BL31_BYTE_OFF - 4096    # BL31 data starts 512 B (v2) or 4096 B (v3) after its header; leave room so it can't reach the kernel header at 8 MiB


def main() -> int:
    # --signed (RFC 0002 Phase 2): kernel/bl31 arguments are blobs that
    # already carry their own 512-byte v2 signed header (from
    # tools/sign_boot_image.py); we place them verbatim instead of
    # synthesising legacy 8-byte headers.
    # --ab (RFC 0002 Phase 3): also write the initial A/B boot-control
    # block at LBA 16383 so the skeleton picks slots from boot.
    signed = "--signed" in sys.argv
    ab = "--ab" in sys.argv
    argv = [a for a in sys.argv if a not in ("--signed", "--ab")]
    if len(argv) not in (4, 5):
        print(
            "usage: rk3588_make_sdimage.py [--signed] [--ab] <skeleton.img> <kernel.bin> <out.img> [bl31.elf]",
            file=sys.stderr,
        )
        return 2

    skel_path, kernel_path, out_path = argv[1:4]
    bl31_path = argv[4] if len(argv) == 5 else None

    with open(skel_path, "rb") as f:
        skel = f.read()
    with open(kernel_path, "rb") as f:
        kern = f.read()
    kern_hlen = 512
    if signed:
        kern_header, kern = split_signed(kern, "kernel")
        kern_hlen = len(kern_header)

    if len(kern) + kern_hlen > MAX_SLOT_IMAGE_BYTES:
        print(
            f"ERROR: kernel {len(kern)} B (+{kern_hlen} B header) exceeds the "
            f"{MAX_SLOT_IMAGE_BYTES:#x} B OTA slot capacity "
            f"({SLOT_CAPACITY_BYTES // (1024*1024)} MiB slot less one sector) "
            "— it would corrupt the neighbouring A/B slot's header the "
            "first time OTA stages into it, and could never itself be "
            "delivered over OTA",
            file=sys.stderr,
        )
        return 1

    if len(skel) > _MAX_SKEL:
        print(
            f"ERROR: skeleton image {len(skel)} B > BL31 offset {_MAX_SKEL:#x}",
            file=sys.stderr,
        )
        return 1

    bl31: bytes | None = None
    bl31_hdr = None
    bl31_hlen = 512
    if bl31_path is not None:
        with open(bl31_path, "rb") as f:
            bl31 = f.read()
        if signed:
            bl31_hdr, bl31 = split_signed(bl31, "bl31")
            bl31_hlen = len(bl31_hdr)
        if len(bl31) > _MAX_BL31:
            print(
                f"ERROR: bl31 image {len(bl31)} B > max {_MAX_BL31:#x} (BL31 region < 4 MiB)",
                file=sys.stderr,
            )
            return 1

    if not signed:
        kern_header = struct.pack("<II", MAGIC, len(kern)) + b"\x00" * (512 - 8)
    total = KERNEL_BYTE_OFF + kern_hlen + len(kern)
    # Pad the whole image up to a 1 MiB boundary: a `dd bs=1m` raw write to a macOS
    # rdisk device rejects a non-512-multiple final block with "Invalid argument".
    aligned = (total + 0xF_FFFF) & ~0xF_FFFF

    with open(out_path, "wb") as f:
        # Skeleton at offset 0
        f.write(skel)

        if bl31 is not None:
            # Zero-pad from end of skeleton to BL31 header
            f.write(b"\x00" * (BL31_BYTE_OFF - len(skel)))
            # BL31 size header at LBA 8192 (4 MiB)
            if bl31_hdr is None:
                bl31_hdr = struct.pack("<II", BL31_MAGIC, len(bl31)) + b"\x00" * (512 - 8)
            f.write(bl31_hdr)                            # LBA 8192 (1 or 8 sectors)
            f.write(bl31)                                # LBA 8193+ (v2) / 8200+ (v3)
            # Zero-pad from end of BL31 data to kernel header
            bl31_end = BL31_BYTE_OFF + bl31_hlen + len(bl31)
            f.write(b"\x00" * (KERNEL_BYTE_OFF - bl31_end))
        else:
            # No BL31: pad straight from skeleton to kernel header
            f.write(b"\x00" * (KERNEL_BYTE_OFF - len(skel)))

        f.write(kern_header)                             # LBA 16384 (1 or 8 sectors)
        f.write(kern)                                    # LBA 16385 (v2) / 16392 (v3)
        f.write(b"\x00" * (aligned - total))

    if ab:
        # Boot-control block, v2 (OTA-3), written to BOTH mirrored copies:
        # copy 0 in the last padding sector before the kernel header (LBA
        # 16383), copy 1 one sector earlier (LBA 16382) — both always
        # inside the zero-padded region above.
        bcb = build_bcb()
        with open(out_path, "r+b") as f:
            f.seek(BCB_MIRROR_BYTE_OFF)
            f.write(bcb)
            f.seek(BCB_BYTE_OFF)
            f.write(bcb)
        print(
            "sdimage: A/B boot-control block written @LBA 16383+16382 "
            "(slot A active, v2, mirrored)"
        )

    if bl31 is not None:
        print(
            f"sdimage: {out_path} = {total} bytes "
            f"(skeleton {len(skel)} B, "
            f"BL31 {len(bl31)} B @LBA 8192/8193, "
            f"kernel {len(kern)} B @LBA 16384/{16384 + kern_hlen // 512})"
        )
    else:
        print(
            f"sdimage: {out_path} = {total} bytes "
            f"(skeleton {len(skel)} B, no BL31, "
            f"kernel {len(kern)} B @LBA 16384/{16384 + kern_hlen // 512})"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
