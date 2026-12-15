#!/usr/bin/env python3
"""Add a Rockchip "resource" GPT partition to an already-composed RK3588 disk image.

The RK3588 vendor U-Boot reads its display DTB + logo from a GPT partition named
"resource" (see mk_rockchip_resource.py).  Our composed disk.img has only the
bootloader (raw sectors) + the payload partition, so this tool injects the
resource image into the free gap between u-boot.itb and the payload partition and
adds a second GPT entry named "resource" pointing at it.

It edits the primary AND backup GPT (entries array + header CRCs) in place, and
re-parses the result to confirm both CRCs are valid and the new partition is
discoverable by name.  Operate on a COPY of disk.img to preserve the original.
"""
from __future__ import annotations

import argparse
import pathlib
import struct
import sys
import uuid
import zlib

SECTOR = 512
GPT_HEADER_SIZE = 92
ENTRY_SIZE = 128
LINUX_FS_TYPE_GUID = uuid.UUID("0fc63daf-8483-4772-8e79-3d69d8477de4")


def _read_header(buf: bytes):
    assert buf[0:8] == b"EFI PART", "not a GPT header"
    return {
        "header_crc": struct.unpack_from("<I", buf, 16)[0],
        "current_lba": struct.unpack_from("<Q", buf, 24)[0],
        "backup_lba": struct.unpack_from("<Q", buf, 32)[0],
        "first_usable": struct.unpack_from("<Q", buf, 40)[0],
        "last_usable": struct.unpack_from("<Q", buf, 48)[0],
        "entries_lba": struct.unpack_from("<Q", buf, 72)[0],
        "num_entries": struct.unpack_from("<I", buf, 80)[0],
        "entry_size": struct.unpack_from("<I", buf, 84)[0],
        "entries_crc": struct.unpack_from("<I", buf, 88)[0],
    }


def _fix_header_crc(buf: bytearray, entries_crc: int) -> bytes:
    struct.pack_into("<I", buf, 88, entries_crc)
    struct.pack_into("<I", buf, 16, 0)  # zero before computing
    crc = zlib.crc32(bytes(buf[:GPT_HEADER_SIZE])) & 0xFFFFFFFF
    struct.pack_into("<I", buf, 16, crc)
    return bytes(buf)


def _make_entry(first_lba: int, last_lba: int, name: str) -> bytes:
    e = bytearray(ENTRY_SIZE)
    e[0:16] = LINUX_FS_TYPE_GUID.bytes_le
    e[16:32] = uuid.uuid4().bytes_le
    struct.pack_into("<Q", e, 32, first_lba)
    struct.pack_into("<Q", e, 40, last_lba)
    struct.pack_into("<Q", e, 48, 0)
    nm = name.encode("utf-16le")[:72]
    e[56:56 + len(nm)] = nm
    return bytes(e)


def inject(disk: pathlib.Path, resource: pathlib.Path, sector: int, name: str) -> int:
    res = resource.read_bytes()
    res_sectors = (len(res) + SECTOR - 1) // SECTOR
    total = disk.stat().st_size // SECTOR

    with disk.open("r+b") as f:
        f.seek(SECTOR)
        ph = bytearray(f.read(SECTOR))
        H = _read_header(ph)
        assert H["entry_size"] == ENTRY_SIZE
        # read primary entries
        f.seek(H["entries_lba"] * SECTOR)
        entries = bytearray(f.read(H["num_entries"] * ENTRY_SIZE))

        # find first free slot + the existing payload range (avoid overlap)
        free_idx, used = None, []
        for i in range(H["num_entries"]):
            off = i * ENTRY_SIZE
            tguid = entries[off:off + 16]
            flba = struct.unpack_from("<Q", entries, off + 32)[0]
            llba = struct.unpack_from("<Q", entries, off + 40)[0]
            if tguid == b"\x00" * 16:
                if free_idx is None:
                    free_idx = i
            else:
                used.append((flba, llba))
        assert free_idx is not None, "no free GPT slot"

        last = sector + res_sectors - 1
        for flba, llba in used:
            if not (last < flba or sector > llba):
                raise SystemExit(f"resource [{sector}..{last}] overlaps existing partition [{flba}..{llba}]")
        if sector < H["first_usable"] or last > H["last_usable"]:
            raise SystemExit(f"resource [{sector}..{last}] outside usable [{H['first_usable']}..{H['last_usable']}]")

        entries[free_idx * ENTRY_SIZE:(free_idx + 1) * ENTRY_SIZE] = _make_entry(sector, last, name)
        entries_crc = zlib.crc32(bytes(entries)) & 0xFFFFFFFF

        # write resource payload
        f.seek(sector * SECTOR)
        f.write(res)

        # rewrite primary entries + header
        f.seek(H["entries_lba"] * SECTOR)
        f.write(entries)
        f.seek(SECTOR)
        f.write(_fix_header_crc(ph, entries_crc))

        # backup header + entries
        f.seek(H["backup_lba"] * SECTOR)
        bh = bytearray(f.read(SECTOR))
        BH = _read_header(bh)
        f.seek(BH["entries_lba"] * SECTOR)
        f.write(entries)
        f.seek(H["backup_lba"] * SECTOR)
        f.write(_fix_header_crc(bh, entries_crc))

    return _verify(disk, name, sector, len(res))


def _verify(disk: pathlib.Path, name: str, sector: int, res_len: int) -> int:
    with disk.open("rb") as f:
        f.seek(SECTOR); ph = bytearray(f.read(SECTOR)); H = _read_header(ph)
        # header crc
        chk = bytearray(ph[:GPT_HEADER_SIZE]); struct.pack_into("<I", chk, 16, 0)
        assert (zlib.crc32(bytes(chk)) & 0xFFFFFFFF) == H["header_crc"], "primary header CRC bad"
        f.seek(H["entries_lba"] * SECTOR); ents = f.read(H["num_entries"] * ENTRY_SIZE)
        assert (zlib.crc32(ents) & 0xFFFFFFFF) == H["entries_crc"], "primary entries CRC bad"
        # backup
        f.seek(H["backup_lba"] * SECTOR); bh = bytearray(f.read(SECTOR)); BH = _read_header(bh)
        chk = bytearray(bh[:GPT_HEADER_SIZE]); struct.pack_into("<I", chk, 16, 0)
        assert (zlib.crc32(bytes(chk)) & 0xFFFFFFFF) == BH["header_crc"], "backup header CRC bad"
        # find named partition
        found = None
        for i in range(H["num_entries"]):
            off = i * ENTRY_SIZE
            nm = ents[off + 56:off + 128].decode("utf-16le").split("\x00", 1)[0]
            if nm:
                flba = struct.unpack_from("<Q", ents, off + 32)[0]
                llba = struct.unpack_from("<Q", ents, off + 40)[0]
                print(f"  part[{i}] name={nm!r:12} lba {flba}..{llba}")
                if nm == name:
                    found = (flba, llba)
        assert found == (sector, sector + (res_len + SECTOR - 1)//SECTOR - 1), f"resource partition mismatch: {found}"
        # confirm RSCE magic at the resource sector
        f.seek(sector * SECTOR); assert f.read(4) == b"RSCE", "RSCE magic not at resource sector"
    print(f"OK: primary+backup GPT valid; '{name}' @sector {sector}, RSCE magic present")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--disk", required=True, type=pathlib.Path)
    ap.add_argument("--resource", required=True, type=pathlib.Path)
    ap.add_argument("--sector", type=int, default=20480, help="LBA to place resource.img (default 20480 = 10 MiB)")
    ap.add_argument("--name", default="resource")
    a = ap.parse_args()
    return inject(a.disk, a.resource, a.sector, a.name)


if __name__ == "__main__":
    sys.exit(main())
