#!/usr/bin/env python3
"""Export the raw KV-snapshot region from a warmed board SD card (2026-10-29).

Boot the board once from an image built with `make image-orangepi-5b-llm`, let
`agent synth` auto-warm run (or run `agent synth warm`) until it prints
PERSISTED, power off, put the card in this host, then:

    sudo tools/kv_region_export.py --device /dev/rdisk6 --out .state/kv-region.bin

The next `make image-orangepi-5b-llm` splices that file into the image
(KV_REGION_SEED, default .state/kv-region.bin), so the prefill is paid once per
model/prompt/backend, not once per flash.  Read-only on the device.
"""
import argparse
import struct
import sys

SECTOR = 512
REGION_SECTORS = 786_432  # keep in sync with kv_raw_region::REGION_SECTORS
FS_SD_BASE_LBA = 8_388_608  # keep in sync with fs::FS_SD_BASE_LBA
MAGIC = b"NXKVRAW1"
RESERVE = (b"NXKVRSV1" + struct.pack("<IQ", 1, REGION_SECTORS)).ljust(SECTOR, b"\0")
# (file, offset sectors, sectors) - mirrors kv_raw_region::SLOTS.
MIB = 1024 * 1024 // SECTOR
IO_BACKUP_SECTORS = 16_384  # keep in sync with interaction_backup::REGION_SECTORS
SLOTS = [
    ("synth-gui", 1, 100 * MIB),
    ("synth-plain", 1 + 100 * MIB, 40 * MIB),
    ("gate", 1 + 140 * MIB, 64 * MIB),
    ("gate-planner", 1 + 204 * MIB, 48 * MIB),
    ("plan", 1 + 252 * MIB, 64 * MIB),
    ("gate-gui", 1 + 316 * MIB, 60 * MIB - 1),
]


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--device", required=True, help="raw device or image file")
    ap.add_argument("--out", default=".state/kv-region.bin")
    args = ap.parse_args()
    base = FS_SD_BASE_LBA - REGION_SECTORS
    with open(args.device, "rb") as dev:
        dev.seek(base * SECTOR)
        data = bytearray()
        remaining = REGION_SECTORS * SECTOR
        while remaining:
            chunk = dev.read(min(remaining, 1 << 20))
            if not chunk:
                break
            data += chunk
            remaining -= len(chunk)
    if len(data) != REGION_SECTORS * SECTOR:
        print(f"kv_region_export: short read ({len(data)} bytes) - wrong device?", file=sys.stderr)
        return 1
    if bytes(data[:SECTOR]) != RESERVE:
        print("kv_region_export: region is not reserved on this device (flash an image built with reserve_kv_region.py)", file=sys.stderr)
        return 1
    populated = 0
    for name, off, _sectors in SLOTS:
        hdr = bytes(data[off * SECTOR : off * SECTOR + SECTOR])
        if hdr[:8] == MAGIC:
            (length,) = struct.unpack_from("<Q", hdr, 12)
            print(f"  slot {name:13s} populated, {length / (1024 * 1024):.1f} MiB")
            populated += 1
        else:
            print(f"  slot {name:13s} empty")
    if not populated:
        print("kv_region_export: no slot is populated - run `agent synth warm` on the board first", file=sys.stderr)
        return 1
    # The last 8 MiB are the interaction log's backup ring
    # (interaction_backup.rs).  They hold THIS board's log rows and must
    # never travel into a seed that other images are built from.
    data[-IO_BACKUP_SECTORS * SECTOR:] = bytes(IO_BACKUP_SECTORS * SECTOR)
    with open(args.out, "wb") as out:
        out.write(data)
    print(f"kv_region_export: wrote {args.out} ({populated} slot(s)); the kernel re-validates every snapshot, a stale one just re-warms")
    return 0


if __name__ == "__main__":
    sys.exit(main())
