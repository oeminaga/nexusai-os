#!/usr/bin/env python3
"""Turn a Mac QEMU serial capture of `agent synth export` into a KV region seed.

`tools/gen_kv_seed_mac.sh` boots a kv-host-seed kernel under QEMU+HVF, runs
`agent synth warm` + `agent synth export`, and captures the console.  This tool
rebuilds the snapshot payload from the `KVSEED` lines, checks its SHA-256, and
writes it into a 384 MiB region image (reservation marker + slot header +
payload) that `reserve_kv_region.py --seed` splices into the board image.
Existing slots in --region are kept, so the GUI and plain arms accumulate.

    kv_seed_from_serial.py --log capture.log --slot gui --region .state/kv-region.bin

--payload FILE takes a snapshot file copied straight off a board instead (e.g.
`sftp board:/etc/agentic/kv-snapshot-synth.bin`, which `agent synth warm`
writes on images with a persistent FS key).  Such a file carries the board's
own backend tag, so it is accepted by the strict key check as well.
"""
import argparse
import hashlib
import os
import re
import struct
import sys

SECTOR = 512
REGION_SECTORS = 786_432  # keep in sync with kv_raw_region::REGION_SECTORS
MIB = 1024 * 1024 // SECTOR
# (offset sectors, sectors) - mirrors kv_raw_region::SLOTS.
SLOTS = {
    "gui": (1, 100 * MIB),
    "plain": (1 + 100 * MIB, 40 * MIB),
    "gate": (1 + 140 * MIB, 64 * MIB),
    "gate-planner": (1 + 204 * MIB, 48 * MIB),
    "plan": (1 + 252 * MIB, 64 * MIB),
    "gate-gui": (1 + 316 * MIB, 60 * MIB - 1),
}
RESERVE = (b"NXKVRSV1" + struct.pack("<IQ", 1, REGION_SECTORS)).ljust(SECTOR, b"\0")

_CRC_TABLE = []
for _i in range(256):
    _c = _i
    for _ in range(8):
        _c = (_c >> 1) ^ (0x82F63B78 if _c & 1 else 0)
    _CRC_TABLE.append(_c)


def crc32c_raw(data: bytes, crc: int = 0) -> int:
    """CRC-32C exactly as the kernel's `cpufeatures::crc32c(0, data)`: the
    hardware instruction semantics, i.e. NO initial or final inversion."""
    for b in data:
        crc = _CRC_TABLE[(crc ^ b) & 0xFF] ^ (crc >> 8)
    return crc & 0xFFFFFFFF


def slot_header(payload_len: int) -> bytes:
    h = bytearray(SECTOR)
    h[0:8] = b"NXKVRAW1"
    h[8:12] = struct.pack("<I", 1)
    h[12:20] = struct.pack("<Q", payload_len)
    h[20:24] = struct.pack("<I", crc32c_raw(bytes(h[0:20])))
    return bytes(h)


def parse_capture(text: str) -> bytes:
    begin = re.search(r"KVSEED BEGIN (\d+) ([0-9a-f]{64})", text)
    if not begin:
        raise SystemExit("kv_seed_from_serial: no 'KVSEED BEGIN' line - did `agent synth export` run?")
    length, digest = int(begin.group(1)), begin.group(2)
    body = text[begin.end() :]
    end = body.find("KVSEED END")
    if end < 0:
        raise SystemExit("kv_seed_from_serial: no 'KVSEED END' line - capture truncated")
    hexchars = "".join(re.findall(r"^KVSEED ([0-9a-f]+)\s*$", body[:end], flags=re.M))
    payload = bytes.fromhex(hexchars)
    if len(payload) != length:
        raise SystemExit(f"kv_seed_from_serial: got {len(payload)} bytes, header says {length} (serial drop?)")
    if hashlib.sha256(payload).hexdigest() != digest:
        raise SystemExit("kv_seed_from_serial: SHA-256 mismatch - corrupted capture")
    return payload


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    src = ap.add_mutually_exclusive_group(required=True)
    src.add_argument("--log", help="serial capture of `agent synth export`")
    src.add_argument("--payload", help="snapshot file copied off a board (KVS1 or KVS2)")
    ap.add_argument("--slot", choices=sorted(SLOTS), default="gui")
    ap.add_argument("--region", default=".state/kv-region.bin")
    args = ap.parse_args()
    if args.payload:
        with open(args.payload, "rb") as fh:
            payload = fh.read()
        if payload[:4] not in (b"KVS1", b"KVS2"):
            print("kv_seed_from_serial: --payload is not a KVS1/KVS2 snapshot file", file=sys.stderr)
            return 1
    else:
        with open(args.log, "r", errors="replace") as fh:
            payload = parse_capture(fh.read())
    off, sectors = SLOTS[args.slot]
    if 1 + -(-len(payload) // SECTOR) > sectors:
        print(f"kv_seed_from_serial: {len(payload)} byte snapshot does not fit slot '{args.slot}'", file=sys.stderr)
        return 1
    if not os.path.exists(args.region):
        with open(args.region, "wb") as fh:
            fh.truncate(REGION_SECTORS * SECTOR)
    with open(args.region, "r+b") as fh:
        fh.seek(0)
        fh.write(RESERVE)
        fh.seek(off * SECTOR)
        fh.write(b"\0" * SECTOR)  # blank header first, like the kernel
        fh.write(payload)
        fh.seek(off * SECTOR)
        fh.write(slot_header(len(payload)))
    print(f"kv_seed_from_serial: wrote {len(payload) / (1024 * 1024):.1f} MiB into slot '{args.slot}' of {args.region}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
