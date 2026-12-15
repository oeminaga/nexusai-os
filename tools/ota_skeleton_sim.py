#!/usr/bin/env python3
"""Simulate the RK3588 first-stage skeleton's boot-control-block (BCB)
decision logic (OTA-8a).

QEMU never runs the real RK3588 first-stage skeleton -- the kernel ELF
boots directly against a raw disk image. This tool is a pure-Python port
of boot/rk3588-skeleton/src/bootctl.rs's BCB decode/encode/choose logic so
a host-side test harness (OTA-8b) can simulate, between successive QEMU
boot invocations against the SAME raw disk image file, what the skeleton
WOULD have done to the on-disk BCB -- staging/probation/confirm/rollback
-- without real hardware.

This is a PORT, not a reinterpretation: every function here mirrors a
specific function in bootctl.rs bit-for-bit (same CRC32, same wire layout,
same v1-migration acceptance, same seq wrap-around tie-break, same
tries-remaining arithmetic). Read bootctl.rs's module doc comment before
touching this file -- it is the single source of truth this tool tracks.

Wire layout (512-byte sector, little-endian) -- see bootctl.rs for the
authoritative description:

  v1 (format_version=1, read-only migration format, never written here):
    0   4   magic "NXBC"
    4   1   format_version = 1
    5   1   active_slot        (0=A, 1=B)
    6   1   pending_slot       (SLOT_NONE=0xFF = none)
    7   1   tries_remaining
    8   4   slot_version[0]
    12  4   slot_version[1]
    16  4   boot_counter
    20  4   crc32 (IEEE/zlib polynomial) over bytes 0..20

  v2 (format_version=2, the only format this tool ever WRITES):
    0   4   magic "NXBC"
    4   1   format_version = 2
    5   1   active_slot
    6   1   pending_slot
    7   1   tries_remaining
    8   4   slot_version[0]
    12  4   slot_version[1]
    16  4   boot_counter
    20  4   seq        -- monotonic write counter, wrapping u32
    24  1   flags      -- reserved, unused
    28  4   crc32 over bytes 0..28

Two mirrored copies are stored on disk:
  copy 0  BCB_LBA         LBA 16383
  copy 1  BCB_MIRROR_LBA  LBA 16382

CLI summary-line format (STABLE -- OTA-8b's test harness greps this; keep
the field names and ordering exactly as below if you ever touch this):

  chose slot=<A|B> probationary=<true|false> rolled_back=<true|false> \
      tries_left=<N> boot_counter=<N> seq=<N>

Every `choose` and every per-attempt line of `hang` prints exactly this
format -- UNLESS both BCB copies are invalid (fresh/un-provisioned disk,
or a deliberately-corrupted fixture), in which case NO `choose()` runs at
all and NOTHING is written to disk, mirroring
`boot/rk3588-skeleton/src/main.rs`'s real boot path exactly: its
`if let Ok((bcb, stale)) = bootctl::read_pair(...)` block is simply
skipped on `Err`, leaving the pre-initialized locals (slot A,
boot_counter=0) untouched and never calling `choose()` or
`write_block()`. (`src/kernel/ota_doorbell.rs`'s `read_pair_or_initial`
is a DIFFERENT, unrelated function -- the kernel's OTA *delivery* path,
which that file's own comment explicitly distinguishes from the
boot-time *reconcile* path, which it says "deliberately does NOT fall
back to `BootControlBlock::initial()`". This tool mirrors the boot-time
skeleton, not the delivery path, so it must NOT use an initial()
fallback that then gets written back.) In that both-invalid case, the
line printed instead is:

  no_bcb slot=A header_lba=<LBA> boot_counter=0 reason=both_copies_invalid

`hang`'s final line is one of:

  hang: terminal outcome rolled_back=true after <N> attempt(s)
  hang: terminal outcome rolled_back=false still probationary tries_left=<N>
  hang: terminal outcome no_bcb (both copies invalid; no choose() ran)
"""

import argparse
import json
import pathlib
import struct
import sys
import zlib

SECTOR = 512
BCB_LBA = 16383
BCB_MIRROR_LBA = 16382
SLOT_A_HDR_LBA = 16384
SLOT_B_HDR_LBA = 81920

BCB_MAGIC = 0x4342_584E  # "NXBC" little-endian
BCB_FORMAT_VERSION_V1 = 1
BCB_FORMAT_VERSION = 2
SLOT_A = 0
SLOT_B = 1
SLOT_NONE = 0xFF
TRIES_DEFAULT = 3

CRC_OFFSET_V1 = 20
CRC_COVERED_V1 = 20
CRC_OFFSET_V2 = 28
CRC_COVERED_V2 = 28


class BcbError(Exception):
    """Mirrors bootctl.rs's BcbError enum (as a single exception type with
    a `.kind` tag, since Python has no zero-cost enum match here)."""

    def __init__(self, kind: str):
        super().__init__(kind)
        self.kind = kind


# --------------------------------------------------------------------------
# Pure logic -- no file I/O below this line. CLI subcommands and selftest
# both call only these functions, same discipline as bootctl.rs itself.
# --------------------------------------------------------------------------


def slot_name(slot: int) -> str:
    if slot == SLOT_A:
        return "A"
    if slot == SLOT_B:
        return "B"
    if slot == SLOT_NONE:
        return "none"
    return f"?{slot}"


def header_lba(slot: int) -> int:
    return SLOT_B_HDR_LBA if slot == SLOT_B else SLOT_A_HDR_LBA


def crc32(data: bytes) -> int:
    """Same IEEE/zlib-polynomial CRC32 as bootctl.rs's hand-rolled table
    implementation -- zlib.crc32 is bit-for-bit identical, per the other
    two existing Python tools (check_ota_bcb.py, rk3588_make_sdimage.py)."""
    return zlib.crc32(data) & 0xFFFFFFFF


def seq_is_newer(a: int, b: int) -> bool:
    """Wrapping u32 comparison mirroring bootctl.rs's `seq_is_newer`: true
    when `a` is strictly newer than `b` on the 32-bit ring (so seq wrapping
    from u32::MAX back to 0 still orders correctly)."""
    diff = (a - b) & 0xFFFFFFFF
    if diff >= 0x8000_0000:
        diff -= 0x1_0000_0000
    return diff > 0


def validate_slot_fields(active_slot: int, pending_slot: int) -> None:
    if active_slot > SLOT_B:
        raise BcbError("BadSlotFields")
    if pending_slot != SLOT_NONE and pending_slot > SLOT_B:
        raise BcbError("BadSlotFields")
    if pending_slot != SLOT_NONE and pending_slot == active_slot:
        raise BcbError("BadSlotFields")


class BootControlBlock:
    """Mirrors bootctl.rs's `BootControlBlock` struct + its inherent impls.
    Pure value type: every method returns a NEW block (or a decision
    object), none mutate `self`, matching the Rust side's `Copy` semantics.
    """

    __slots__ = (
        "active_slot",
        "pending_slot",
        "tries_remaining",
        "slot_version",
        "boot_counter",
        "seq",
        "flags",
    )

    def __init__(
        self,
        active_slot: int,
        pending_slot: int,
        tries_remaining: int,
        slot_version,
        boot_counter: int,
        seq: int,
        flags: int,
    ):
        self.active_slot = active_slot
        self.pending_slot = pending_slot
        self.tries_remaining = tries_remaining
        self.slot_version = list(slot_version)
        self.boot_counter = boot_counter
        self.seq = seq
        self.flags = flags

    def copy(self) -> "BootControlBlock":
        return BootControlBlock(
            self.active_slot,
            self.pending_slot,
            self.tries_remaining,
            self.slot_version,
            self.boot_counter,
            self.seq,
            self.flags,
        )

    @staticmethod
    def initial() -> "BootControlBlock":
        """The factory block written by the packer for a fresh A/B image:
        slot A active at version 1, nothing pending. Mirrors
        `BootControlBlock::initial()`."""
        return BootControlBlock(SLOT_A, SLOT_NONE, 0, [1, 0], 0, 0, 0)

    def encode(self) -> bytes:
        """Always encodes format v2 -- mirrors bootctl.rs's `encode()`,
        which never emits v1."""
        out = bytearray(SECTOR)
        struct.pack_into("<I", out, 0, BCB_MAGIC)
        out[4] = BCB_FORMAT_VERSION
        out[5] = self.active_slot
        out[6] = self.pending_slot
        out[7] = self.tries_remaining
        struct.pack_into("<I", out, 8, self.slot_version[0])
        struct.pack_into("<I", out, 12, self.slot_version[1])
        struct.pack_into("<I", out, 16, self.boot_counter)
        struct.pack_into("<I", out, 20, self.seq & 0xFFFFFFFF)
        out[24] = self.flags
        crc = crc32(bytes(out[:CRC_COVERED_V2]))
        struct.pack_into("<I", out, CRC_OFFSET_V2, crc)
        return bytes(out)

    @staticmethod
    def decode(sector: bytes) -> "BootControlBlock":
        """Mirrors bootctl.rs's `decode()`: accepts both v1 (migration,
        decodes with seq=0/flags=0) and v2 sectors. Raises BcbError on any
        other failure, never returns a sentinel."""
        if len(sector) != SECTOR:
            raise BcbError("ShortRead")
        magic = struct.unpack_from("<I", sector, 0)[0]
        if magic != BCB_MAGIC:
            raise BcbError("BadMagic")
        fmt_version = sector[4]
        if fmt_version == BCB_FORMAT_VERSION_V1:
            crc_actual = crc32(sector[:CRC_COVERED_V1])
            (crc_stored,) = struct.unpack_from("<I", sector, CRC_OFFSET_V1)
            if crc_actual != crc_stored:
                raise BcbError("BadCrc")
            active_slot = sector[5]
            pending_slot = sector[6]
            validate_slot_fields(active_slot, pending_slot)
            tries_remaining = sector[7]
            slot_version = list(struct.unpack_from("<II", sector, 8))
            (boot_counter,) = struct.unpack_from("<I", sector, 16)
            return BootControlBlock(
                active_slot, pending_slot, tries_remaining, slot_version,
                boot_counter, 0, 0,
            )
        if fmt_version == BCB_FORMAT_VERSION:
            crc_actual = crc32(sector[:CRC_COVERED_V2])
            (crc_stored,) = struct.unpack_from("<I", sector, CRC_OFFSET_V2)
            if crc_actual != crc_stored:
                raise BcbError("BadCrc")
            active_slot = sector[5]
            pending_slot = sector[6]
            validate_slot_fields(active_slot, pending_slot)
            tries_remaining = sector[7]
            slot_version = list(struct.unpack_from("<II", sector, 8))
            (boot_counter,) = struct.unpack_from("<I", sector, 16)
            (seq,) = struct.unpack_from("<I", sector, 20)
            flags = sector[24]
            return BootControlBlock(
                active_slot, pending_slot, tries_remaining, slot_version,
                boot_counter, seq, flags,
            )
        raise BcbError("BadVersion")

    def stage(self, slot: int, version: int) -> "BootControlBlock":
        """Mirrors `stage()`: kernel staged a candidate, arm probation."""
        nxt = self.copy()
        nxt.pending_slot = slot
        nxt.tries_remaining = TRIES_DEFAULT
        nxt.slot_version[slot] = version
        return nxt

    def try_stage(self, slot: int, version: int) -> "BootControlBlock":
        """Mirrors `try_stage()`: refuses to stage onto the active slot."""
        if slot == self.active_slot:
            raise BcbError("BadSlotFields")
        return self.stage(slot, version)

    def abandon(self) -> "BootControlBlock":
        """Mirrors `abandon()`: force the next choose() to roll back."""
        nxt = self.copy()
        nxt.tries_remaining = 0
        return nxt

    def confirm(self) -> "BootControlBlock":
        """Mirrors `confirm()`: pending slot booted healthy, make it
        active."""
        nxt = self.copy()
        if nxt.pending_slot != SLOT_NONE:
            nxt.active_slot = nxt.pending_slot
        nxt.pending_slot = SLOT_NONE
        nxt.tries_remaining = 0
        return nxt

    def choose(self) -> "BootDecision":
        """Mirrors `choose()`: skeleton per-boot decision, including the
        tries write-back. `self` is never mutated; `writeback` carries the
        new state the caller must persist."""
        nxt = self.copy()
        nxt.boot_counter = (self.boot_counter + 1) & 0xFFFFFFFF
        if self.pending_slot != SLOT_NONE:
            if self.tries_remaining > 0:
                nxt.tries_remaining = self.tries_remaining - 1
                return BootDecision(
                    slot=self.pending_slot,
                    header_lba=header_lba(self.pending_slot),
                    probationary=True,
                    rolled_back=False,
                    writeback=nxt,
                )
            # Probation expired without confirm: roll back.
            nxt.pending_slot = SLOT_NONE
            nxt.tries_remaining = 0
            return BootDecision(
                slot=self.active_slot,
                header_lba=header_lba(self.active_slot),
                probationary=False,
                rolled_back=True,
                writeback=nxt,
            )
        return BootDecision(
            slot=self.active_slot,
            header_lba=header_lba(self.active_slot),
            probationary=False,
            rolled_back=False,
            writeback=nxt,
        )


class BootDecision:
    """Mirrors bootctl.rs's `BootDecision` struct."""

    __slots__ = ("slot", "header_lba", "probationary", "rolled_back", "writeback")

    def __init__(self, slot, header_lba, probationary, rolled_back, writeback):
        self.slot = slot
        self.header_lba = header_lba
        self.probationary = probationary
        self.rolled_back = rolled_back
        self.writeback = writeback


# Copy identifiers, mirroring bootctl.rs's `BcbCopy` enum.
COPY0 = "Copy0"
COPY1 = "Copy1"


def copy_lba(copy: str) -> int:
    return BCB_LBA if copy == COPY0 else BCB_MIRROR_LBA


def copy_other(copy: str) -> str:
    return COPY1 if copy == COPY0 else COPY0


def decode_or_none(sector: bytes):
    """Decode a sector, returning (block, None) on success or
    (None, BcbError) on failure -- avoids exceptions-as-control-flow in
    read_pair(), mirroring the Rust `Result` the function is ported from."""
    try:
        return BootControlBlock.decode(sector), None
    except BcbError as exc:
        return None, exc


def read_pair(copy0_sector: bytes, copy1_sector: bytes):
    """Mirrors `read_pair()`: given both copies' raw sectors, pick the
    newest valid block and report which copy is now stale (the next
    write's target). Raises BcbError("BothCopiesInvalid") if neither
    decodes."""
    a, err_a = decode_or_none(copy0_sector)
    b, err_b = decode_or_none(copy1_sector)
    if a is not None and b is not None:
        if a.seq == b.seq:
            # Exact tie: copy 0 wins deterministically, copy 1 is stale.
            return a, COPY1
        if seq_is_newer(a.seq, b.seq):
            return a, COPY1
        return b, COPY0
    if a is not None:
        return a, COPY1
    if b is not None:
        return b, COPY0
    raise BcbError("BothCopiesInvalid")


def write_target(block: BootControlBlock, stale: str):
    """Mirrors `write_target()`: encode `block` for writing to the stale
    copy, bumping seq (wrapping) so it is unambiguously newer. Returns
    (sector_bytes, lba)."""
    nxt = block.copy()
    nxt.seq = (block.seq + 1) & 0xFFFFFFFF
    return nxt.encode(), copy_lba(stale)


# --------------------------------------------------------------------------
# File I/O -- thin wrappers over the pure logic above.
# --------------------------------------------------------------------------


def read_sector(path: pathlib.Path, lba: int) -> bytes:
    try:
        with open(path, "rb") as handle:
            handle.seek(lba * SECTOR)
            sector = handle.read(SECTOR)
    except OSError as exc:
        raise SystemExit(
            f"ota_skeleton_sim: cannot read image {path!r}: {exc}"
        ) from exc
    if len(sector) < SECTOR:
        sector = sector + b"\x00" * (SECTOR - len(sector))
    return sector


def write_sector(path: pathlib.Path, lba: int, sector: bytes) -> None:
    try:
        with open(path, "r+b") as handle:
            handle.seek(lba * SECTOR)
            handle.write(sector)
            handle.flush()
    except OSError as exc:
        raise SystemExit(
            f"ota_skeleton_sim: cannot write to image {path!r}: {exc}"
        ) from exc


def summary_line(decision: BootDecision) -> str:
    """STABLE format -- see module docstring. OTA-8b greps this verbatim.
    Only used for the normal case (at least one BCB copy valid) -- see
    `no_bcb_line()` for the both-invalid case."""
    wb = decision.writeback
    return (
        f"chose slot={slot_name(decision.slot)} "
        f"probationary={'true' if decision.probationary else 'false'} "
        f"rolled_back={'true' if decision.rolled_back else 'false'} "
        f"tries_left={wb.tries_remaining} "
        f"boot_counter={wb.boot_counter} "
        f"seq={wb.seq}"
    )


def no_bcb_line() -> str:
    """STABLE format for the both-copies-invalid case -- see module
    docstring. Mirrors `main.rs`'s pre-initialized locals exactly: slot A,
    header LBA of slot A, boot_counter=0 (nothing was ever written)."""
    return (
        f"no_bcb slot=A header_lba={header_lba(SLOT_A)} boot_counter=0 "
        "reason=both_copies_invalid"
    )


def do_choose_once(path: pathlib.Path) -> tuple:
    """Perform (at most) one choose() cycle against the on-disk image,
    mirroring `main.rs`'s `if let Ok((bcb, stale)) = read_pair(...)` block
    exactly:

    - At least one copy valid: `read_pair` picks the newest, `choose()`
      runs, the result is written back to the stale copy (seq+1). Returns
      ("chose", decision, summary_line(decision)).
    - Both copies invalid: NO `choose()` call, NO write -- the real
      skeleton just falls through to its pre-initialized locals (slot A,
      boot_counter=0) and boots that header. Returns
      ("no_bcb", None, no_bcb_line()).
    """
    copy0_sector = read_sector(path, BCB_LBA)
    copy1_sector = read_sector(path, BCB_MIRROR_LBA)
    try:
        block, stale = read_pair(copy0_sector, copy1_sector)
    except BcbError:
        return "no_bcb", None, no_bcb_line()
    decision = block.choose()
    sector, lba = write_target(decision.writeback, stale)
    write_sector(path, lba, sector)
    return "chose", decision, summary_line(decision)


def cmd_choose(args) -> int:
    path = pathlib.Path(args.image)
    _kind, _decision, line = do_choose_once(path)
    print(line)
    return 0


def cmd_hang(args) -> int:
    path = pathlib.Path(args.image)
    attempts = args.attempts
    if attempts < 1:
        print("ota_skeleton_sim: hang: <attempts> must be >= 1", file=sys.stderr)
        return 2
    rolled_back_seen = False
    no_bcb_seen = False
    final_tries_left = None
    for _ in range(attempts):
        kind, decision, line = do_choose_once(path)
        print(line)
        if kind == "no_bcb":
            no_bcb_seen = True
            continue
        if decision.rolled_back:
            rolled_back_seen = True
        final_tries_left = decision.writeback.tries_remaining
    if no_bcb_seen:
        # Both copies were invalid on at least the most recent attempt
        # (and, since nothing is ever written in that branch, on EVERY
        # attempt once it first occurs) -- no choose() ran, so there is
        # no tries/rollback state to report.
        print("hang: terminal outcome no_bcb (both copies invalid; no choose() ran)")
    elif rolled_back_seen:
        print(f"hang: terminal outcome rolled_back=true after {attempts} attempt(s)")
    else:
        print(
            "hang: terminal outcome rolled_back=false still probationary "
            f"tries_left={final_tries_left}"
        )
    return 0


def cmd_show(args) -> int:
    path = pathlib.Path(args.image)
    copy0_sector = read_sector(path, BCB_LBA)
    copy1_sector = read_sector(path, BCB_MIRROR_LBA)

    def describe(label: str, sector: bytes) -> None:
        block, err = decode_or_none(sector)
        if block is None:
            print(f"{label}: INVALID ({err.kind})")
            return
        print(
            f"{label}: valid active={slot_name(block.active_slot)} "
            f"pending={slot_name(block.pending_slot)} "
            f"tries={block.tries_remaining} "
            f"versions=({block.slot_version[0]},{block.slot_version[1]}) "
            f"boot_counter={block.boot_counter} seq={block.seq} "
            f"flags={block.flags}"
        )

    describe("copy0", copy0_sector)
    describe("copy1", copy1_sector)

    try:
        chosen, stale = read_pair(copy0_sector, copy1_sector)
        reason = (
            "seq tie -> copy0 wins"
            if (
                decode_or_none(copy0_sector)[0] is not None
                and decode_or_none(copy1_sector)[0] is not None
                and decode_or_none(copy0_sector)[0].seq == decode_or_none(copy1_sector)[0].seq
            )
            else "newest seq wins"
        )
        print(
            f"next choice would read: chosen={'copy0' if stale == COPY1 else 'copy1'} "
            f"stale_write_target={'copy0' if stale == COPY0 else 'copy1'} ({reason})"
        )
        decision = chosen.choose()
        print(f"next choose() would: {summary_line(decision)}")
    except BcbError:
        print(
            "next choice: both copies invalid -- the real skeleton falls "
            "through to its pre-initialized locals, no choose() call, no "
            f"write; would boot: {no_bcb_line()}"
        )
    return 0


# --------------------------------------------------------------------------
# selftest -- validates this module's pure functions against the shared
# vector file, operating entirely on in-memory byte buffers.
# --------------------------------------------------------------------------


def _vectors_path() -> pathlib.Path:
    return (
        pathlib.Path(__file__).resolve().parents[1]
        / "tests"
        / "fixtures"
        / "ota"
        / "bcb_vectors.json"
    )


def _run_selftest() -> int:
    vectors_path = _vectors_path()
    with open(vectors_path, "r", encoding="utf-8") as handle:
        vectors = json.load(handle)

    total = 0
    failed = []

    # --- v1_migration ---
    total += 1
    v = vectors["v1_migration"]
    sector = bytes.fromhex(v["sector_hex"])
    try:
        block = BootControlBlock.decode(sector)
        checks = [
            ("active_slot", block.active_slot, v["expect_active"]),
            ("pending_slot", block.pending_slot, v["expect_pending"]),
            ("tries_remaining", block.tries_remaining, v["expect_tries"]),
            ("slot_version[0]", block.slot_version[0], v["expect_version_a"]),
            ("slot_version[1]", block.slot_version[1], v["expect_version_b"]),
            ("boot_counter", block.boot_counter, v["expect_boot_counter"]),
            ("seq", block.seq, 0),
            ("flags", block.flags, 0),
        ]
        mismatches = [f"{name}: got {got!r} != expected {want!r}"
                      for name, got, want in checks if got != want]
        if mismatches:
            failed.append("v1_migration: " + "; ".join(mismatches))
    except BcbError as exc:
        failed.append(f"v1_migration: decode raised {exc.kind}")

    # --- pair_newest_valid ---
    total += 1
    v = vectors["pair_newest_valid"]
    base = BootControlBlock.initial()
    copy0 = base.copy()
    copy0.seq = v["copy0_seq"]
    copy1 = base.copy()
    copy1.seq = v["copy1_seq"]
    try:
        chosen, stale = read_pair(copy0.encode(), copy1.encode())
        want_seq = v["expect_chosen_seq"]
        want_stale = v["expect_stale_copy"]
        stale_num = 0 if stale == COPY0 else 1
        mismatches = []
        if chosen.seq != want_seq:
            mismatches.append(f"chosen seq {chosen.seq} != expected {want_seq}")
        if stale_num != want_stale:
            mismatches.append(f"stale copy {stale_num} != expected {want_stale}")
        if mismatches:
            failed.append("pair_newest_valid: " + "; ".join(mismatches))
    except BcbError as exc:
        failed.append(f"pair_newest_valid: read_pair raised {exc.kind}")

    # --- try_stage_refused ---
    total += 1
    v = vectors["try_stage_refused"]
    block = BootControlBlock.initial()
    block.active_slot = v["active_slot"]
    try:
        block.try_stage(v["slot"], v["version"])
        failed.append(
            "try_stage_refused: try_stage() did not raise BcbError when "
            "slot == active_slot"
        )
    except BcbError as exc:
        if exc.kind != "BadSlotFields":
            failed.append(
                f"try_stage_refused: raised {exc.kind}, expected BadSlotFields"
            )

    # --- additional self-checks beyond the shared vector file: CRC and
    #     tries-decrement/rollback arithmetic, since drift there would not
    #     be caught by the three vector sections alone. ---

    # CRC round-trip: encode() then decode() must be the identity.
    total += 1
    block = BootControlBlock.initial()
    block.active_slot = SLOT_B
    block.pending_slot = SLOT_A
    block.tries_remaining = 2
    block.slot_version = [5, 7]
    block.boot_counter = 42
    block.seq = 9
    block.flags = 0
    sector = block.encode()
    try:
        decoded = BootControlBlock.decode(sector)
        if (
            decoded.active_slot != block.active_slot
            or decoded.pending_slot != block.pending_slot
            or decoded.tries_remaining != block.tries_remaining
            or decoded.slot_version != block.slot_version
            or decoded.boot_counter != block.boot_counter
            or decoded.seq != block.seq
            or decoded.flags != block.flags
        ):
            failed.append("crc_roundtrip: decode(encode(x)) != x")
        # A single flipped bit must break the CRC.
        corrupted = bytearray(sector)
        corrupted[10] ^= 0x01
        try:
            BootControlBlock.decode(bytes(corrupted))
            failed.append("crc_roundtrip: corrupted sector decoded without error")
        except BcbError as exc:
            if exc.kind != "BadCrc":
                failed.append(
                    f"crc_roundtrip: corrupted sector raised {exc.kind}, "
                    "expected BadCrc"
                )
    except BcbError as exc:
        failed.append(f"crc_roundtrip: decode raised {exc.kind}")

    # tries-decrement / rollback arithmetic: stage, then exhaust tries via
    # choose() TRIES_DEFAULT times -- the TRIES_DEFAULTth call must roll
    # back, each prior call must just decrement.
    total += 1
    block = BootControlBlock.initial()
    block = block.stage(SLOT_B, 2)
    try:
        expected_tries = TRIES_DEFAULT
        ok = True
        msgs = []
        # TRIES_DEFAULT probationary calls decrement tries to 0; the
        # (TRIES_DEFAULT + 1)th call is the one that observes
        # tries_remaining == 0 at entry and rolls back (mirrors choose():
        # rollback happens when self.tries_remaining is already 0, not
        # when it reaches 0).
        total_calls = TRIES_DEFAULT + 1
        for i in range(total_calls):
            decision = block.choose()
            if i < total_calls - 1:
                if not decision.probationary or decision.rolled_back:
                    ok = False
                    msgs.append(f"attempt {i}: expected probationary, got {decision}")
                expected_tries -= 1
                if decision.writeback.tries_remaining != expected_tries:
                    ok = False
                    msgs.append(
                        f"attempt {i}: tries_remaining "
                        f"{decision.writeback.tries_remaining} != expected {expected_tries}"
                    )
            else:
                if not decision.rolled_back or decision.probationary:
                    ok = False
                    msgs.append(f"attempt {i}: expected rollback, got non-rollback")
                if decision.slot != SLOT_A or decision.writeback.pending_slot != SLOT_NONE:
                    ok = False
                    msgs.append(f"attempt {i}: rollback did not restore slot A / clear pending")
            block = decision.writeback
        if not ok:
            failed.append("tries_exhaustion: " + "; ".join(msgs))
    except BcbError as exc:
        failed.append(f"tries_exhaustion: raised {exc.kind}")

    # try_stage refusing active-slot staging, confirm() clearing pending,
    # abandon() forcing immediate rollback on the next choose().
    total += 1
    try:
        block = BootControlBlock.initial()
        staged = block.try_stage(SLOT_B, 9)
        if staged.pending_slot != SLOT_B or staged.tries_remaining != TRIES_DEFAULT:
            failed.append("stage_confirm_abandon: try_stage() did not arm probation")
        confirmed = staged.confirm()
        if confirmed.active_slot != SLOT_B or confirmed.pending_slot != SLOT_NONE:
            failed.append("stage_confirm_abandon: confirm() did not promote pending")
        abandoned = staged.abandon()
        if abandoned.tries_remaining != 0:
            failed.append("stage_confirm_abandon: abandon() did not zero tries")
        decision = abandoned.choose()
        if not decision.rolled_back or decision.slot != SLOT_A:
            failed.append("stage_confirm_abandon: abandon() did not force rollback on choose()")
    except BcbError as exc:
        failed.append(f"stage_confirm_abandon: raised {exc.kind}")

    passed = total - len(failed)
    if failed:
        print(f"selftest: {passed}/{total} passed", file=sys.stderr)
        for msg in failed:
            print(f"selftest: FAIL: {msg}", file=sys.stderr)
        return 1
    print(f"selftest: {passed}/{total} passed")
    return 0


def cmd_selftest(_args) -> int:
    return _run_selftest()


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="ota_skeleton_sim.py",
        description=(
            "Simulate the RK3588 first-stage skeleton's BCB decision logic "
            "(OTA-8a) against a raw disk image, or self-test this module's "
            "port of boot/rk3588-skeleton/src/bootctl.rs against the "
            "shared vector file tests/fixtures/ota/bcb_vectors.json."
        ),
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p_choose = sub.add_parser(
        "choose",
        help="run one skeleton choose() cycle against an on-disk image",
        description=(
            "Reads both mirrored BCB copies from <image>, runs the same "
            "decision logic as bootctl.rs's choose(), writes the result "
            "back to the stale copy (seq+1), and prints one summary line: "
            "'chose slot=<A|B> probationary=<true|false> "
            "rolled_back=<true|false> tries_left=<N> boot_counter=<N> "
            "seq=<N>'. This exact format is depended on by OTA-8b's test "
            "harness -- treat it as a stable interface."
        ),
    )
    p_choose.add_argument("image", help="raw disk image file path")
    p_choose.set_defaults(func=cmd_choose)

    p_hang = sub.add_parser(
        "hang",
        help="simulate N consecutive probationary boots with no confirm",
        description=(
            "Calls choose() <attempts> times in a row against <image> "
            "WITHOUT any intervening confirm -- simulating a candidate "
            "slot that never gets a chance to confirm (e.g. a kernel that "
            "never comes up healthy). Prints one summary line per attempt "
            "(same format as 'choose') so a test can observe tries_left "
            "decrementing, followed by one terminal-outcome line: either "
            "'hang: terminal outcome rolled_back=true after <N> "
            "attempt(s)' or 'hang: terminal outcome rolled_back=false "
            "still probationary tries_left=<N>' if <attempts> was less "
            "than the starting tries count."
        ),
    )
    p_hang.add_argument("image", help="raw disk image file path")
    p_hang.add_argument("attempts", type=int, help="number of consecutive choose() calls")
    p_hang.set_defaults(func=cmd_hang)

    p_show = sub.add_parser(
        "show",
        help="read-only: decode and print both BCB copies (no mutation)",
        description=(
            "Decodes and prints both on-disk BCB copies' full field "
            "values (validity, active/pending slot, tries, versions, "
            "boot_counter, seq, flags), plus which one would be chosen "
            "next and why (stale/fresh reasoning), and what the next "
            "choose() call would decide. Does not write to <image>."
        ),
    )
    p_show.add_argument("image", help="raw disk image file path")
    p_show.set_defaults(func=cmd_show)

    p_selftest = sub.add_parser(
        "selftest",
        help="validate this module's logic against tests/fixtures/ota/bcb_vectors.json",
        description=(
            "Runs this module's own decode/choose/read_pair/try_stage "
            "logic against the v1_migration, pair_newest_valid, and "
            "try_stage_refused sections of the shared vector file, plus "
            "additional CRC and tries-arithmetic self-checks. Operates "
            "entirely on in-memory byte buffers -- no file I/O, no "
            "<image> argument. Prints 'selftest: N/N passed' and exits 0 "
            "on success; otherwise prints which vector failed and exits 1."
        ),
    )
    p_selftest.set_defaults(func=cmd_selftest)

    return parser


def main(argv=None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
