#!/usr/bin/env python3
"""Compose a Rockchip RK3588 SD image from bootloader stages and a FAT payload.

The input payload image is the repository's existing FAT/MBR boot image.  This
tool moves that FAT partition to a later LBA so the Rockchip mask ROM can load
the boot stages from their standard SD-card offsets:

    * either a combined u-boot-rockchip.bin at sector 64 (32 KiB), or
    * idbloader.img at sector 64 (32 KiB) plus u-boot.itb at sector 16384 (8 MiB)
  * FAT payload partition at sector 32768 (16 MiB) by default

The output is a raw disk image suitable for the existing flash-device path.
"""

from __future__ import annotations

import argparse
import lzma
import pathlib
import shutil
import struct
import sys
import uuid
import zlib

SECTOR_SIZE = 512
MBR_SIGNATURE = b"\x55\xaa"
PARTITION_TABLE_OFFSET = 446
PARTITION_ENTRY_SIZE = 16
DEFAULT_IDBLOADER_SECTOR = 64
DEFAULT_UBOOT_ITB_SECTOR = 16_384
DEFAULT_PARTITION_START_SECTOR = 32_768
GPT_HEADER_SIZE = 92
GPT_PARTITION_ENTRY_SIZE = 128
GPT_PARTITION_ENTRY_COUNT = 128
GPT_PARTITION_ARRAY_SECTORS = (
    GPT_PARTITION_ENTRY_COUNT * GPT_PARTITION_ENTRY_SIZE + SECTOR_SIZE - 1
) // SECTOR_SIZE
ARMBIAN_ROOTFS_PARTITION_GUID = uuid.UUID("b921b045-1df0-41c3-af44-4c6f280d3fae")


def _detect_fat_partition_type(boot_sector: bytes, sector_count: int) -> int:
    if len(boot_sector) < SECTOR_SIZE or boot_sector[510:512] != MBR_SIGNATURE:
        return 0x0C

    root_entries = struct.unpack_from("<H", boot_sector, 17)[0]
    fat16_sectors = struct.unpack_from("<H", boot_sector, 22)[0]
    fat32_sectors = struct.unpack_from("<I", boot_sector, 36)[0]

    if root_entries != 0 or fat16_sectors != 0:
        return 0x0E if sector_count >= 65_536 else 0x06
    if fat32_sectors != 0:
        return 0x0C
    return 0x0C


def _read_mbr_partition(image: pathlib.Path) -> tuple[bytearray, int, int]:
    with image.open("rb") as handle:
        mbr = bytearray(handle.read(SECTOR_SIZE))

    if len(mbr) != SECTOR_SIZE or bytes(mbr[510:512]) != MBR_SIGNATURE:
        raise ValueError(f"payload image does not have an MBR signature: {image}")

    entry = mbr[PARTITION_TABLE_OFFSET:PARTITION_TABLE_OFFSET + PARTITION_ENTRY_SIZE]
    partition_type = entry[4]
    start_lba = struct.unpack_from("<I", entry, 8)[0]
    sector_count = struct.unpack_from("<I", entry, 12)[0]
    if partition_type == 0 or start_lba == 0 or sector_count == 0:
        raise ValueError(f"payload image has no usable first MBR partition: {image}")

    return mbr, start_lba, sector_count


def _write_file_at_sector(output: pathlib.Path, source: pathlib.Path, sector: int) -> int:
    offset = sector * SECTOR_SIZE
    with output.open("r+b") as out, source.open("rb") as src:
        out.seek(offset)
        shutil.copyfileobj(src, out, length=1024 * 1024)
    return offset + source.stat().st_size


def _read_prefix_from_image(image: pathlib.Path, size_bytes: int) -> bytes:
    with image.open("rb") as handle:
        data = handle.read(size_bytes)
    if len(data) < size_bytes:
        raise ValueError(f"reference image is shorter than required prefix: {image}")
    return data


def _read_prefix_from_xz(image_xz: pathlib.Path, size_bytes: int) -> bytes:
    data = bytearray()
    with lzma.open(image_xz, "rb") as handle:
        while len(data) < size_bytes:
            chunk = handle.read(min(1024 * 1024, size_bytes - len(data)))
            if not chunk:
                break
            data.extend(chunk)
    if len(data) < size_bytes:
        raise ValueError(f"reference xz image is shorter than required prefix: {image_xz}")
    return bytes(data)


def _random_guid_bytes_le() -> bytes:
    return uuid.uuid4().bytes_le


def _build_gpt_partition_array(
    *,
    first_lba: int,
    last_lba: int,
    name: str,
    partition_type_guid: uuid.UUID,
) -> bytes:
    entries = bytearray(GPT_PARTITION_ENTRY_COUNT * GPT_PARTITION_ENTRY_SIZE)
    first = bytearray(GPT_PARTITION_ENTRY_SIZE)
    first[0:16] = partition_type_guid.bytes_le
    first[16:32] = _random_guid_bytes_le()
    struct.pack_into("<Q", first, 32, first_lba)
    struct.pack_into("<Q", first, 40, last_lba)
    struct.pack_into("<Q", first, 48, 0)
    name_utf16 = name.encode("utf-16le")[:72]
    first[56:56 + len(name_utf16)] = name_utf16
    entries[:GPT_PARTITION_ENTRY_SIZE] = first
    return bytes(entries)


def _build_gpt_header(
    *,
    current_lba: int,
    backup_lba: int,
    first_usable_lba: int,
    last_usable_lba: int,
    partition_entries_lba: int,
    partition_entries_crc32: int,
    disk_guid_le: bytes,
) -> bytes:
    header = bytearray(SECTOR_SIZE)
    header[0:8] = b"EFI PART"
    struct.pack_into("<I", header, 8, 0x0001_0000)
    struct.pack_into("<I", header, 12, GPT_HEADER_SIZE)
    struct.pack_into("<I", header, 16, 0)
    struct.pack_into("<I", header, 20, 0)
    struct.pack_into("<Q", header, 24, current_lba)
    struct.pack_into("<Q", header, 32, backup_lba)
    struct.pack_into("<Q", header, 40, first_usable_lba)
    struct.pack_into("<Q", header, 48, last_usable_lba)
    header[56:72] = disk_guid_le
    struct.pack_into("<Q", header, 72, partition_entries_lba)
    struct.pack_into("<I", header, 80, GPT_PARTITION_ENTRY_COUNT)
    struct.pack_into("<I", header, 84, GPT_PARTITION_ENTRY_SIZE)
    struct.pack_into("<I", header, 88, partition_entries_crc32)

    header_crc = zlib.crc32(header[:GPT_HEADER_SIZE]) & 0xFFFF_FFFF
    struct.pack_into("<I", header, 16, header_crc)
    return bytes(header)


def _build_protective_mbr(total_sectors: int) -> bytes:
    mbr = bytearray(SECTOR_SIZE)
    entry = bytearray(PARTITION_ENTRY_SIZE)
    entry[0] = 0x00
    entry[1:4] = b"\x00\x02\x00"
    entry[4] = 0xEE
    entry[5:8] = b"\xff\xff\xff"
    struct.pack_into("<I", entry, 8, 1)
    max_mbr_sectors = 0xFFFF_FFFF
    protective_sectors = min(total_sectors - 1, max_mbr_sectors)
    struct.pack_into("<I", entry, 12, protective_sectors)
    mbr[PARTITION_TABLE_OFFSET:PARTITION_TABLE_OFFSET + PARTITION_ENTRY_SIZE] = entry
    mbr[510:512] = MBR_SIGNATURE
    return bytes(mbr)


def compose(
    *,
    payload_image: pathlib.Path,
    output_image: pathlib.Path,
    loader_image: pathlib.Path | None,
    idbloader: pathlib.Path | None,
    uboot_itb: pathlib.Path | None,
    idbloader_sector: int,
    uboot_itb_sector: int,
    partition_start_sector: int,
    partition_table: str,
    gpt_partition_type_guid: uuid.UUID,
    gpt_partition_name: str,
    bootloader_window_image: pathlib.Path | None,
    bootloader_window_image_xz: pathlib.Path | None,
) -> None:
    use_bootloader_window = bootloader_window_image is not None or bootloader_window_image_xz is not None
    if not use_bootloader_window and loader_image is None and (idbloader is None or uboot_itb is None):
        raise ValueError(
            "pass --bootloader-window-image/--bootloader-window-image-xz, or --loader-image, or both --idbloader and --u-boot-itb"
        )
    if bootloader_window_image is not None and bootloader_window_image_xz is not None:
        raise ValueError("pass only one of --bootloader-window-image or --bootloader-window-image-xz")
    if use_bootloader_window and (loader_image is not None or idbloader is not None or uboot_itb is not None):
        raise ValueError("bootloader-window mode is exclusive; do not also pass loader/idbloader/u-boot-itb")

    required_paths = [payload_image]
    if use_bootloader_window:
        if bootloader_window_image is not None:
            required_paths.append(bootloader_window_image)
        if bootloader_window_image_xz is not None:
            required_paths.append(bootloader_window_image_xz)
    elif loader_image is not None:
        required_paths.append(loader_image)
    else:
        required_paths.extend([idbloader, uboot_itb])

    for path in required_paths:
        assert path is not None
        if not path.is_file():
            raise ValueError(f"required file not found: {path}")
        if path.stat().st_size == 0:
            raise ValueError(f"required file is empty: {path}")

    if idbloader_sector <= 0 or uboot_itb_sector <= 0 or partition_start_sector <= 0:
        raise ValueError("sector offsets must be positive")
    if use_bootloader_window:
        if not (idbloader_sector < partition_start_sector):
            raise ValueError("expected bootloader window start sector < partition start sector")
    elif loader_image is None and not (idbloader_sector < uboot_itb_sector < partition_start_sector):
        raise ValueError(
            "expected idbloader sector < u-boot.itb sector < partition start sector"
        )
    if loader_image is not None and not (idbloader_sector < partition_start_sector):
        raise ValueError("expected loader-image sector < partition start sector")

    source_mbr, source_partition_start, partition_sectors = _read_mbr_partition(payload_image)
    source_partition_offset = source_partition_start * SECTOR_SIZE
    source_partition_bytes = partition_sectors * SECTOR_SIZE
    source_required_bytes = source_partition_offset + source_partition_bytes
    if payload_image.stat().st_size < source_required_bytes:
        raise ValueError(
            f"payload image is shorter than its MBR partition: {payload_image}"
        )

    partition_offset = partition_start_sector * SECTOR_SIZE
    partition_end = partition_offset + source_partition_bytes
    partition_last_lba = partition_start_sector + partition_sectors - 1

    if partition_table not in {"gpt", "mbr"}:
        raise ValueError("partition_table must be 'gpt' or 'mbr'")
    if use_bootloader_window:
        pass
    elif loader_image is not None:
        loader_end = idbloader_sector * SECTOR_SIZE + loader_image.stat().st_size
        if loader_end > partition_offset:
            raise ValueError(
                "loader image overlaps the FAT partition; increase --partition-start-sector"
            )
    else:
        assert idbloader is not None
        assert uboot_itb is not None
        idbloader_end = idbloader_sector * SECTOR_SIZE + idbloader.stat().st_size
        uboot_itb_end = uboot_itb_sector * SECTOR_SIZE + uboot_itb.stat().st_size
        if idbloader_end > uboot_itb_sector * SECTOR_SIZE:
            raise ValueError("idbloader overlaps the u-boot.itb offset")
        if uboot_itb_end > partition_offset:
            raise ValueError(
                "u-boot.itb overlaps the FAT partition; increase --partition-start-sector"
            )

    output_image.parent.mkdir(parents=True, exist_ok=True)
    if partition_table == "gpt":
        total_sectors = partition_last_lba + 34
        partition_end = total_sectors * SECTOR_SIZE
    with output_image.open("wb") as out:
        out.truncate(partition_end)

    with payload_image.open("rb") as payload:
        payload.seek(source_partition_offset)
        source_boot_sector = payload.read(SECTOR_SIZE)

    mbr = bytearray(SECTOR_SIZE)
    if partition_table == "mbr":
        entry = bytearray(
            source_mbr[PARTITION_TABLE_OFFSET:PARTITION_TABLE_OFFSET + PARTITION_ENTRY_SIZE]
        )
        entry[0] = 0x80
        entry[4] = _detect_fat_partition_type(source_boot_sector, partition_sectors)
        struct.pack_into("<I", entry, 8, partition_start_sector)
        struct.pack_into("<I", entry, 12, partition_sectors)
        mbr[PARTITION_TABLE_OFFSET:PARTITION_TABLE_OFFSET + PARTITION_ENTRY_SIZE] = entry
        mbr[510:512] = MBR_SIGNATURE
    else:
        total_sectors = output_image.stat().st_size // SECTOR_SIZE
        if partition_start_sector <= GPT_PARTITION_ARRAY_SECTORS + 1:
            raise ValueError(
                "partition start sector overlaps GPT primary tables; increase --partition-start-sector"
            )
        if partition_last_lba > total_sectors - 34:
            raise ValueError("partition does not fit before GPT backup tables")

        primary_entries_lba = 2
        backup_entries_lba = total_sectors - GPT_PARTITION_ARRAY_SECTORS - 1
        backup_header_lba = total_sectors - 1
        first_usable_lba = GPT_PARTITION_ARRAY_SECTORS + 2
        last_usable_lba = backup_entries_lba - 1
        if partition_start_sector < first_usable_lba:
            raise ValueError("partition start is before GPT first usable LBA")
        if partition_last_lba > last_usable_lba:
            raise ValueError("partition exceeds GPT last usable LBA")

        partition_entries = _build_gpt_partition_array(
            first_lba=partition_start_sector,
            last_lba=partition_last_lba,
            name=gpt_partition_name,
            partition_type_guid=gpt_partition_type_guid,
        )
        partition_entries_crc32 = zlib.crc32(partition_entries) & 0xFFFF_FFFF
        disk_guid_le = _random_guid_bytes_le()

        primary_header = _build_gpt_header(
            current_lba=1,
            backup_lba=backup_header_lba,
            first_usable_lba=first_usable_lba,
            last_usable_lba=last_usable_lba,
            partition_entries_lba=primary_entries_lba,
            partition_entries_crc32=partition_entries_crc32,
            disk_guid_le=disk_guid_le,
        )
        backup_header = _build_gpt_header(
            current_lba=backup_header_lba,
            backup_lba=1,
            first_usable_lba=first_usable_lba,
            last_usable_lba=last_usable_lba,
            partition_entries_lba=backup_entries_lba,
            partition_entries_crc32=partition_entries_crc32,
            disk_guid_le=disk_guid_le,
        )

        mbr = bytearray(_build_protective_mbr(total_sectors))

    with output_image.open("r+b") as out, payload_image.open("rb") as payload:
        out.seek(0)
        out.write(mbr)
        if partition_table == "gpt":
            total_sectors = output_image.stat().st_size // SECTOR_SIZE
            backup_entries_lba = total_sectors - GPT_PARTITION_ARRAY_SECTORS - 1
            backup_header_lba = total_sectors - 1
            out.seek(SECTOR_SIZE)
            out.write(primary_header)
            out.seek(2 * SECTOR_SIZE)
            out.write(partition_entries)
            out.seek(backup_entries_lba * SECTOR_SIZE)
            out.write(partition_entries)
            out.seek(backup_header_lba * SECTOR_SIZE)
            out.write(backup_header)
        payload.seek(source_partition_offset)
        out.seek(partition_offset)
        remaining = source_partition_bytes
        while remaining:
            chunk = payload.read(min(1024 * 1024, remaining))
            if not chunk:
                raise ValueError("payload image ended while copying FAT partition")
            out.write(chunk)
            remaining -= len(chunk)

        # FAT BPB HiddenSectors lives at offset 0x1c for FAT12/16/32.  Keep it
        # aligned with the new partition LBA so host tools and U-Boot agree.
        out.seek(partition_offset + 0x1C)
        out.write(struct.pack("<I", partition_start_sector))

    if use_bootloader_window:
        prefix_size = partition_start_sector * SECTOR_SIZE
        if bootloader_window_image is not None:
            ref_prefix = _read_prefix_from_image(bootloader_window_image, prefix_size)
            source_desc = str(bootloader_window_image)
        else:
            assert bootloader_window_image_xz is not None
            ref_prefix = _read_prefix_from_xz(bootloader_window_image_xz, prefix_size)
            source_desc = str(bootloader_window_image_xz)

        window_start = idbloader_sector * SECTOR_SIZE
        window_end = partition_start_sector * SECTOR_SIZE
        with output_image.open("r+b") as out:
            out.seek(window_start)
            out.write(ref_prefix[window_start:window_end])

        bootloader_detail = (
            f"bootloader_window={source_desc}@sectors[{idbloader_sector}:{partition_start_sector})"
        )
    elif loader_image is not None:
        _write_file_at_sector(output_image, loader_image, idbloader_sector)
        bootloader_detail = f"loader={loader_image}@{idbloader_sector}"
    else:
        assert idbloader is not None
        assert uboot_itb is not None
        _write_file_at_sector(output_image, idbloader, idbloader_sector)
        _write_file_at_sector(output_image, uboot_itb, uboot_itb_sector)
        bootloader_detail = (
            f"idbloader={idbloader}@{idbloader_sector} "
            f"u-boot.itb={uboot_itb}@{uboot_itb_sector}"
        )

    print(
        "compose_rockchip_sd_image: "
        f"{bootloader_detail} "
        f"partition_table={partition_table} "
        f"fat_start={partition_start_sector} "
        f"output={output_image} bytes={output_image.stat().st_size}"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--payload-image", required=True, type=pathlib.Path)
    parser.add_argument("--output-image", required=True, type=pathlib.Path)
    parser.add_argument(
        "--loader-image",
        type=pathlib.Path,
        help="Combined Rockchip loader image, e.g. Armbian u-boot-rockchip.bin",
    )
    parser.add_argument("--idbloader", type=pathlib.Path)
    parser.add_argument("--u-boot-itb", type=pathlib.Path)
    parser.add_argument(
        "--bootloader-window-image",
        type=pathlib.Path,
        help="Copy sectors [idbloader-sector, partition-start-sector) from this raw reference image",
    )
    parser.add_argument(
        "--bootloader-window-image-xz",
        type=pathlib.Path,
        help="Copy sectors [idbloader-sector, partition-start-sector) from this xz-compressed reference image",
    )
    parser.add_argument("--idbloader-sector", type=int, default=DEFAULT_IDBLOADER_SECTOR)
    parser.add_argument("--u-boot-itb-sector", type=int, default=DEFAULT_UBOOT_ITB_SECTOR)
    parser.add_argument(
        "--partition-start-sector",
        type=int,
        default=DEFAULT_PARTITION_START_SECTOR,
    )
    parser.add_argument(
        "--partition-table",
        choices=("gpt", "mbr"),
        default="gpt",
        help="Partition table to emit in output image (default: gpt)",
    )
    parser.add_argument(
        "--gpt-partition-type-guid",
        default=str(ARMBIAN_ROOTFS_PARTITION_GUID),
        help=(
            "GPT partition type GUID for partition entry 1 "
            f"(default: {ARMBIAN_ROOTFS_PARTITION_GUID})"
        ),
    )
    parser.add_argument(
        "--gpt-partition-name",
        default="rootfs",
        help="GPT partition name for partition entry 1 (default: rootfs)",
    )
    args = parser.parse_args()

    try:
        compose(
            payload_image=args.payload_image,
            output_image=args.output_image,
            loader_image=args.loader_image,
            idbloader=args.idbloader,
            uboot_itb=args.u_boot_itb,
            idbloader_sector=args.idbloader_sector,
            uboot_itb_sector=args.u_boot_itb_sector,
            partition_start_sector=args.partition_start_sector,
            partition_table=args.partition_table,
            gpt_partition_type_guid=uuid.UUID(args.gpt_partition_type_guid),
            gpt_partition_name=args.gpt_partition_name,
            bootloader_window_image=args.bootloader_window_image,
            bootloader_window_image_xz=args.bootloader_window_image_xz,
        )
    except ValueError as exc:
        print(f"compose_rockchip_sd_image: error: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
