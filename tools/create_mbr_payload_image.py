#!/usr/bin/env python3
"""Wrap a raw filesystem image in a small MBR disk image.

The Rockchip SD composer consumes an image with a first MBR partition and then
relocates that partition behind the Rockchip bootloader window.  macOS hdiutil
already provides this for FAT payloads; this helper provides the same envelope
for Docker-created ext4 payloads.
"""

from __future__ import annotations

import argparse
import pathlib
import shutil
import struct

SECTOR_SIZE = 512
MBR_SIGNATURE = b"\x55\xaa"
PARTITION_TABLE_OFFSET = 446
PARTITION_ENTRY_SIZE = 16


def create_image(
    *,
    partition_image: pathlib.Path,
    output_image: pathlib.Path,
    partition_type: int,
    partition_start_sector: int,
) -> None:
    if not partition_image.is_file():
        raise ValueError(f"partition image not found: {partition_image}")
    if partition_image.stat().st_size == 0:
        raise ValueError(f"partition image is empty: {partition_image}")
    if partition_start_sector <= 0:
        raise ValueError("partition start sector must be positive")

    partition_bytes = partition_image.stat().st_size
    partition_sectors = (partition_bytes + SECTOR_SIZE - 1) // SECTOR_SIZE
    partition_offset = partition_start_sector * SECTOR_SIZE
    output_size = partition_offset + partition_sectors * SECTOR_SIZE

    output_image.parent.mkdir(parents=True, exist_ok=True)
    with output_image.open("wb") as out:
        out.truncate(output_size)

    mbr = bytearray(SECTOR_SIZE)
    entry = bytearray(PARTITION_ENTRY_SIZE)
    entry[0] = 0x80
    entry[1:4] = b"\x00\x02\x00"
    entry[4] = partition_type & 0xFF
    entry[5:8] = b"\xff\xff\xff"
    struct.pack_into("<I", entry, 8, partition_start_sector)
    struct.pack_into("<I", entry, 12, partition_sectors)
    mbr[PARTITION_TABLE_OFFSET:PARTITION_TABLE_OFFSET + PARTITION_ENTRY_SIZE] = entry
    mbr[510:512] = MBR_SIGNATURE

    with output_image.open("r+b") as out, partition_image.open("rb") as src:
        out.seek(0)
        out.write(mbr)
        out.seek(partition_offset)
        shutil.copyfileobj(src, out, length=1024 * 1024)

    print(
        "create_mbr_payload_image: "
        f"partition={partition_image} type=0x{partition_type:02x} "
        f"start={partition_start_sector} sectors={partition_sectors} "
        f"output={output_image} bytes={output_image.stat().st_size}"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--partition-image", required=True, type=pathlib.Path)
    parser.add_argument("--output-image", required=True, type=pathlib.Path)
    parser.add_argument("--partition-type", default="0x83")
    parser.add_argument("--partition-start-sector", type=int, default=2048)
    args = parser.parse_args()

    try:
        partition_type = int(args.partition_type, 0)
        create_image(
            partition_image=args.partition_image,
            output_image=args.output_image,
            partition_type=partition_type,
            partition_start_sector=args.partition_start_sector,
        )
    except Exception as exc:
        print(f"create_mbr_payload_image: error: {exc}")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
