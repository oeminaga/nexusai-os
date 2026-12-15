#!/usr/bin/env python3
"""Host tests for tools/compose_rockchip_sd_image.py."""

from __future__ import annotations

import pathlib
import struct
import subprocess
import sys
import tempfile
import unittest

REPO = pathlib.Path(__file__).resolve().parents[2]
TOOL = REPO / "tools" / "compose_rockchip_sd_image.py"
SECTOR_SIZE = 512
PARTITION_TABLE_OFFSET = 446


def _write_payload_image(path: pathlib.Path) -> bytes:
    partition_start = 1
    partition_sectors = 128
    partition = bytearray(partition_sectors * SECTOR_SIZE)
    partition[0:3] = b"\xeb\x58\x90"
    partition[3:11] = b"MSDOS5.0"
    partition[510:512] = b"\x55\xaa"
    partition[0x1C:0x20] = struct.pack("<I", partition_start)
    partition[64:74] = b"KERNELDATA"

    mbr = bytearray(SECTOR_SIZE)
    entry = bytearray(16)
    entry[4] = 0x0B
    struct.pack_into("<I", entry, 8, partition_start)
    struct.pack_into("<I", entry, 12, partition_sectors)
    mbr[PARTITION_TABLE_OFFSET:PARTITION_TABLE_OFFSET + 16] = entry
    mbr[510:512] = b"\x55\xaa"

    path.write_bytes(mbr + partition)
    return bytes(partition)


class RockchipSdImageTests(unittest.TestCase):
    def test_composes_combined_loader_image(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rkimg-test-") as tmp_raw:
            tmp = pathlib.Path(tmp_raw)
            payload = tmp / "payload.img"
            _write_payload_image(payload)

            loader = tmp / "u-boot-rockchip.bin"
            loader.write_bytes(b"ROCKCHIPLOADER" * 31)

            output = tmp / "disk.img"
            result = subprocess.run(
                [
                    sys.executable,
                    str(TOOL),
                    "--payload-image", str(payload),
                    "--output-image", str(output),
                    "--loader-image", str(loader),
                    "--idbloader-sector", "64",
                    "--partition-start-sector", "512",
                ],
                capture_output=True,
                text=True,
                cwd=REPO,
            )
            self.assertEqual(result.returncode, 0, result.stderr)

            data = output.read_bytes()
            entry = data[PARTITION_TABLE_OFFSET:PARTITION_TABLE_OFFSET + 16]
            self.assertEqual(struct.unpack_from("<I", entry, 8)[0], 512)
            self.assertEqual(data[64 * SECTOR_SIZE:64 * SECTOR_SIZE + 14], b"ROCKCHIPLOADER")

    def test_composes_bootloader_offsets_and_shifted_fat_partition(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rkimg-test-") as tmp_raw:
            tmp = pathlib.Path(tmp_raw)
            payload = tmp / "payload.img"
            partition = _write_payload_image(payload)

            idbloader = tmp / "idbloader.img"
            uboot = tmp / "u-boot.itb"
            idbloader.write_bytes(b"IDBLOADER" * 17)
            uboot.write_bytes(b"UBOOTITB" * 29)

            output = tmp / "disk.img"
            result = subprocess.run(
                [
                    sys.executable,
                    str(TOOL),
                    "--payload-image", str(payload),
                    "--output-image", str(output),
                    "--idbloader", str(idbloader),
                    "--u-boot-itb", str(uboot),
                    "--idbloader-sector", "64",
                    "--u-boot-itb-sector", "256",
                    "--partition-start-sector", "512",
                ],
                capture_output=True,
                text=True,
                cwd=REPO,
            )
            self.assertEqual(result.returncode, 0, result.stderr)

            data = output.read_bytes()
            entry = data[PARTITION_TABLE_OFFSET:PARTITION_TABLE_OFFSET + 16]
            self.assertEqual(entry[0], 0x80)
            self.assertEqual(entry[4], 0x0C)
            self.assertEqual(struct.unpack_from("<I", entry, 8)[0], 512)
            self.assertEqual(struct.unpack_from("<I", entry, 12)[0], 128)

            self.assertEqual(data[64 * SECTOR_SIZE:64 * SECTOR_SIZE + 9], b"IDBLOADER")
            self.assertEqual(data[256 * SECTOR_SIZE:256 * SECTOR_SIZE + 8], b"UBOOTITB")

            fat_offset = 512 * SECTOR_SIZE
            moved_partition = data[fat_offset:fat_offset + len(partition)]
            self.assertEqual(moved_partition[:0x1C], partition[:0x1C])
            self.assertEqual(moved_partition[0x20:], partition[0x20:])
            self.assertEqual(struct.unpack_from("<I", data, fat_offset + 0x1C)[0], 512)

    def test_rejects_uboot_overlap_with_fat_partition(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rkimg-test-") as tmp_raw:
            tmp = pathlib.Path(tmp_raw)
            payload = tmp / "payload.img"
            _write_payload_image(payload)

            idbloader = tmp / "idbloader.img"
            uboot = tmp / "u-boot.itb"
            idbloader.write_bytes(b"IDB")
            uboot.write_bytes(b"U" * (2 * SECTOR_SIZE))

            result = subprocess.run(
                [
                    sys.executable,
                    str(TOOL),
                    "--payload-image", str(payload),
                    "--output-image", str(tmp / "disk.img"),
                    "--idbloader", str(idbloader),
                    "--u-boot-itb", str(uboot),
                    "--idbloader-sector", "64",
                    "--u-boot-itb-sector", "100",
                    "--partition-start-sector", "101",
                ],
                capture_output=True,
                text=True,
                cwd=REPO,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("overlaps the FAT partition", result.stderr)


if __name__ == "__main__":
    unittest.main()
