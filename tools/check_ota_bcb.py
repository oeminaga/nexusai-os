#!/usr/bin/env python3
"""Verify the A/B boot-control block (BCB) sector pair of a NexusAI disk image.

RFC 0002 Phase 3 / OTA-3 (2026-10-10, mirrored v2 BCB) companion to
`make test-ota-delivery`: after the QEMU doorbell run stages a candidate,
this script reads both mirrored BCB copies (512 bytes at BCB_LBA=16383 and
at BCB_MIRROR_LBA=16382) from the scratch disk and checks the layout
defined by boot/rk3588-skeleton/src/bootctl.rs -- magic "NXBC", either
format version (v1: CRC over bytes 0..20; v2: seq/flags fields plus CRC
over bytes 0..28, same IEEE reflected zlib polynomial as the Rust `crc32`
in bootctl.rs) -- plus caller-supplied expectations for the pending slot,
tries counter, per-slot manifest versions, active slot, and sequence
advancement.

`make test-ota-delivery` boots the KERNEL against a blank virtio disk. The
kernel's `ota_doorbell::deliver()` stages the candidate through the shared
`ota_bcb_io` path: both copies of a blank disk decode as invalid, so it
starts from `BootControlBlock::initial()` and writes ONE copy -- the stale
one `bootctl::write_target()` names, which on a blank disk is the MIRROR
copy (BCB_MIRROR_LBA = 16382), seq 1, v2 -- then flushes. Copy 0
(BCB_LBA = 16383) stays all-zeros / invalid in that scenario (final
whole-branch review 2026-10-10, I6: this docstring used to claim the
single write landed at 16383). This script must treat one invalid copy as
the normal case, not a fatal error -- the same pick-newest-valid logic the
Rust `read_pair()` uses handles that for free (one Ok, one Err -> the Ok
one is chosen). The scenario is single-boot and never runs choose(),
confirm or abandon; OTA-8's multi-boot harness is the gate for those.

Exit 0 on match, non-zero with a diagnostic on any mismatch.
"""

import argparse
import struct
import sys
import zlib

SECTOR = 512
BCB_LBA = 16383
BCB_MIRROR_LBA = 16382
TRIES_DEFAULT = 3


class BcbError(Exception):
    pass


def fail(msg: str) -> "SystemExit":
    print(f"check_ota_bcb: FAIL: {msg}", file=sys.stderr)
    return SystemExit(1)


def decode_copy(sector: bytes) -> dict | None:
    """Decode one 512-byte BCB sector. Returns None (an invalid copy,
    never fatal on its own -- see module docstring) rather than raising,
    except for a short read, which is a caller bug."""
    if len(sector) != SECTOR:
        raise BcbError(f"short read: {len(sector)} bytes")
    if sector[0:4] != b"NXBC":
        return None
    fmt_version = sector[4]
    if fmt_version == 1:
        crc_actual = zlib.crc32(sector[:20]) & 0xFFFFFFFF
        (crc_stored,) = struct.unpack_from("<I", sector, 20)
        if crc_actual != crc_stored:
            return None
        active, pending, tries = sector[5], sector[6], sector[7]
        version_a, version_b = struct.unpack_from("<II", sector, 8)
        (boot_counter,) = struct.unpack_from("<I", sector, 16)
        return {
            "format_version": 1,
            "active": active,
            "pending": pending,
            "tries": tries,
            "version_a": version_a,
            "version_b": version_b,
            "boot_counter": boot_counter,
            "seq": 0,  # v1 migration path: seq is implied 0, per bootctl.rs
            "flags": 0,
        }
    if fmt_version == 2:
        crc_actual = zlib.crc32(sector[:28]) & 0xFFFFFFFF
        (crc_stored,) = struct.unpack_from("<I", sector, 28)
        if crc_actual != crc_stored:
            return None
        active, pending, tries = sector[5], sector[6], sector[7]
        version_a, version_b = struct.unpack_from("<II", sector, 8)
        (boot_counter,) = struct.unpack_from("<I", sector, 16)
        (seq,) = struct.unpack_from("<I", sector, 20)
        flags = sector[24]
        return {
            "format_version": 2,
            "active": active,
            "pending": pending,
            "tries": tries,
            "version_a": version_a,
            "version_b": version_b,
            "boot_counter": boot_counter,
            "seq": seq,
            "flags": flags,
        }
    return None  # unknown format_version: treat as an invalid copy


def seq_is_newer(a: int, b: int) -> bool:
    """Wrapping u32 comparison mirroring bootctl.rs's `seq_is_newer` --
    true when `a` is strictly newer than `b` on the 32-bit ring."""
    diff = (a - b) & 0xFFFFFFFF
    if diff == 0:
        return False
    # Reinterpret as signed 32-bit, same idiom as the Rust `as i32`.
    if diff >= 0x8000_0000:
        diff -= 0x1_0000_0000
    return diff > 0


def pick_newest_valid(copy0: dict | None, copy1: dict | None) -> dict:
    """Mirrors `bootctl::read_pair`'s choice (not its stale-copy side --
    this script only reads, never writes the BCB back)."""
    if copy0 is not None and copy1 is not None:
        if copy0["seq"] == copy1["seq"]:
            return copy0  # tie -> copy 0, same deterministic rule as Rust
        return copy0 if seq_is_newer(copy0["seq"], copy1["seq"]) else copy1
    if copy0 is not None:
        return copy0
    if copy1 is not None:
        return copy1
    raise BcbError("both BCB copies are invalid (bad magic/version/CRC)")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", help="raw disk image containing the BCB sectors")
    parser.add_argument("--expect-pending", type=int, default=None,
                        help="expected pending_slot (0=A, 1=B, 255=none)")
    parser.add_argument("--expect-tries", type=int, default=None,
                        help="expected tries_remaining")
    parser.add_argument("--expect-version-a", type=int, default=None,
                        help="expected slot_version[0] (slot A manifest version)")
    parser.add_argument("--expect-version-b", type=int, default=None,
                        help="expected slot_version[1] (slot B manifest version)")
    parser.add_argument("--expect-active", type=int, default=None,
                        help="expected active_slot (0=A, 1=B) of the chosen copy")
    parser.add_argument("--expect-seq-advanced", type=int, default=None,
                        help=(
                            "a prior seq value (e.g. from a previous invocation of this "
                            "script against an earlier image snapshot); asserts the "
                            "chosen copy's seq is strictly newer than this value under "
                            "the same wrapping comparison bootctl.rs uses. Use this to "
                            "confirm a write actually advanced the BCB rather than "
                            "silently no-op'ing."
                        ))
    args = parser.parse_args()

    with open(args.image, "rb") as handle:
        handle.seek(BCB_LBA * SECTOR)
        sector0 = handle.read(SECTOR)
        handle.seek(BCB_MIRROR_LBA * SECTOR)
        sector1 = handle.read(SECTOR)

    try:
        copy0 = decode_copy(sector0)
        copy1 = decode_copy(sector1)
        chosen = pick_newest_valid(copy0, copy1)
    except BcbError as exc:
        raise fail(str(exc))

    if args.expect_pending is not None and chosen["pending"] != args.expect_pending:
        raise fail(f"pending_slot {chosen['pending']} != expected {args.expect_pending}")
    if args.expect_tries is not None and chosen["tries"] != args.expect_tries:
        raise fail(f"tries_remaining {chosen['tries']} != expected {args.expect_tries}")
    if args.expect_version_a is not None and chosen["version_a"] != args.expect_version_a:
        raise fail(f"slot_version[0] {chosen['version_a']} != expected {args.expect_version_a}")
    if args.expect_version_b is not None and chosen["version_b"] != args.expect_version_b:
        raise fail(f"slot_version[1] {chosen['version_b']} != expected {args.expect_version_b}")
    if args.expect_active is not None and chosen["active"] != args.expect_active:
        raise fail(f"active_slot {chosen['active']} != expected {args.expect_active}")
    if args.expect_seq_advanced is not None:
        if not seq_is_newer(chosen["seq"], args.expect_seq_advanced):
            raise fail(
                f"seq {chosen['seq']} did not advance past prior seq "
                f"{args.expect_seq_advanced}"
            )

    print(
        "check_ota_bcb: OK "
        f"fmt={chosen['format_version']} active={chosen['active']} "
        f"pending={chosen['pending']} tries={chosen['tries']} "
        f"versions=({chosen['version_a']},{chosen['version_b']}) "
        f"boot_counter={chosen['boot_counter']} seq={chosen['seq']}"
    )


if __name__ == "__main__":
    main()
