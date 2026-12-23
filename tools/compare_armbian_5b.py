#!/usr/bin/env python3
from __future__ import annotations

import hashlib
import lzma
import struct
import sys
import uuid
from pathlib import Path

SECTOR = 512


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: compare_armbian_5b.py <armbian_5b_img.xz>")
        return 2

    ref_xz = Path(sys.argv[1])
    nx = Path(__file__).resolve().parents[1] / ".state/board-images/orangepi-5b/disk.img"
    idb = Path(__file__).resolve().parents[1] / ".state/rockchip-bootloader/orangepi5b-edge/idbloader.img"
    itb = Path(__file__).resolve().parents[1] / ".state/rockchip-bootloader/orangepi5b-edge/u-boot.itb"

    if not ref_xz.is_file():
        print(f"missing reference image: {ref_xz}")
        return 1

    need = (32768 + 64) * SECTOR
    buf = bytearray()
    with lzma.open(ref_xz, "rb") as handle:
        while len(buf) < need:
            chunk = handle.read(min(1024 * 1024, need - len(buf)))
            if not chunk:
                break
            buf.extend(chunk)

    if len(buf) < need:
        print(f"short stream: read {len(buf)} bytes, expected at least {need}")
        return 1

    mbr = bytes(buf[:512])
    gpt = bytes(buf[512:1024])
    ptype = mbr[446 + 4]
    start = struct.unpack_from("<I", mbr, 446 + 8)[0]
    count = struct.unpack_from("<I", mbr, 446 + 12)[0]
    cur = struct.unpack_from("<Q", gpt, 24)[0]
    bkp = struct.unpack_from("<Q", gpt, 32)[0]
    first_use = struct.unpack_from("<Q", gpt, 40)[0]
    last_use = struct.unpack_from("<Q", gpt, 48)[0]
    part_arr_lba = struct.unpack_from("<Q", gpt, 72)[0]
    entries = struct.unpack_from("<I", gpt, 80)[0]
    entry_sz = struct.unpack_from("<I", gpt, 84)[0]

    entry = bytes(buf[part_arr_lba * SECTOR : part_arr_lba * SECTOR + entry_sz])
    ptype_guid = uuid.UUID(bytes_le=entry[:16])
    pfirst = struct.unpack_from("<Q", entry, 32)[0]
    plast = struct.unpack_from("<Q", entry, 40)[0]
    pname = entry[56:128].decode("utf-16le", errors="ignore").rstrip("\x00")

    ref_idb = bytes(buf[64 * SECTOR : 64 * SECTOR + idb.stat().st_size])
    ref_itb = bytes(buf[16384 * SECTOR : 16384 * SECTOR + itb.stat().st_size])
    ref_idb_match = hashlib.sha256(ref_idb).hexdigest() == hashlib.sha256(idb.read_bytes()).hexdigest()
    ref_itb_match = hashlib.sha256(ref_itb).hexdigest() == hashlib.sha256(itb.read_bytes()).hexdigest()

    with nx.open("rb") as handle:
        nm = handle.read(512)
        ng = handle.read(512)
        nptype = nm[446 + 4]
        nstart = struct.unpack_from("<I", nm, 446 + 8)[0]
        ncount = struct.unpack_from("<I", nm, 446 + 12)[0]
        ncur = struct.unpack_from("<Q", ng, 24)[0]
        nbkp = struct.unpack_from("<Q", ng, 32)[0]
        nfirst = struct.unpack_from("<Q", ng, 40)[0]
        nlast = struct.unpack_from("<Q", ng, 48)[0]
        narr = struct.unpack_from("<Q", ng, 72)[0]
        nentries = struct.unpack_from("<I", ng, 80)[0]
        nes = struct.unpack_from("<I", ng, 84)[0]
        handle.seek(narr * SECTOR)
        ne = handle.read(nes)

    np_guid = uuid.UUID(bytes_le=ne[:16])
    np_first = struct.unpack_from("<Q", ne, 32)[0]
    np_last = struct.unpack_from("<Q", ne, 40)[0]
    np_name = ne[56:128].decode("utf-16le", errors="ignore").rstrip("\x00")

    print("REF", mbr[510:512].hex(), hex(ptype), start, count, cur, bkp, first_use, last_use, part_arr_lba, entries, entry_sz, ptype_guid, pfirst, plast, pname)
    print("REF loader matches", ref_idb_match, ref_itb_match)
    print("NX ", nm[510:512].hex(), hex(nptype), nstart, ncount, ncur, nbkp, nfirst, nlast, narr, nentries, nes, np_guid, np_first, np_last, np_name)

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
