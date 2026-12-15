#!/usr/bin/env python3
"""Build a Rockchip RSCE "resource image" (resource.img).

The RK3588 vendor U-Boot (CONFIG_ROCKCHIP_RESOURCE_IMAGE + CONFIG_USING_KERNEL_DTB)
reads a resource image from the GPT partition named "resource".  It pulls the
kernel device tree ("rk-kernel.dtb") out of it to populate the display nodes its
DRM driver needs, plus the boot logo BMP(s).  Without this image the display
subsystem has no /vop /hdmi /hdptxphy nodes and HDMI stays dark.

On-disk format (little-endian, natural struct alignment — matches U-Boot's
struct resource_img_hdr / resource_entry in arch/arm/mach-rockchip/resource_img.c):

  block 0:            header (16 bytes, padded to 512)
    magic[4]="RSCE", version u16, c_version u16, blks u8, c_offset u8,
    e_blks u8, (pad), e_nums u32
  block c_offset..:   index table, one entry per block (e_blks=1)
    tag[4]="ENTR", name[220], hash[32], hash_size u32, blk_offset u32, size u32
  data:               each file, block-aligned, at its entry's blk_offset

Usage:
  mk_rockchip_resource.py --out resource.img NAME=PATH [NAME=PATH ...]
  e.g. --out resource.img rk-kernel.dtb=rk-kernel.dtb logo.bmp=logo.bmp
"""
import argparse
import struct
import sys

BLOCK = 512
HDR_BLKS = 1
TBL_OFFSET = HDR_BLKS          # index table starts right after the header block
ENTRY_BLKS = 1                 # each entry occupies one block
MAX_NAME = 220
MAX_HASH = 32


def blocks_for(nbytes: int) -> int:
    return (nbytes + BLOCK - 1) // BLOCK


def build(entries):
    # entries: list of (name, data bytes)
    e_nums = len(entries)
    # data region starts after header + index table
    data_start_blk = TBL_OFFSET + e_nums * ENTRY_BLKS

    # Header (16 bytes natural alignment: pad byte before e_nums u32).
    hdr = struct.pack(
        "<4sHHBBBxI",          # x = 1 pad byte so e_nums lands on offset 12
        b"RSCE", 0, 0, HDR_BLKS, TBL_OFFSET, ENTRY_BLKS, e_nums,
    )
    hdr = hdr.ljust(BLOCK, b"\x00")

    index = b""
    blob = b""
    cur_blk = data_start_blk
    for name, data in entries:
        nb = name.encode()
        if len(nb) >= MAX_NAME:
            raise ValueError(f"name too long: {name}")
        ent = struct.pack(
            f"<4s{MAX_NAME}s{MAX_HASH}sIII",
            b"ENTR",
            nb,                 # zero-padded to MAX_NAME by struct
            b"",                # hash (unused; hash_size 0)
            0,                  # hash_size
            cur_blk,            # blk_offset (relative to image start)
            len(data),          # size in bytes
        )
        ent = ent.ljust(BLOCK * ENTRY_BLKS, b"\x00")
        index += ent
        padded = data.ljust(blocks_for(len(data)) * BLOCK, b"\x00")
        blob += padded
        cur_blk += blocks_for(len(data))

    return hdr + index + blob


def parse_and_verify(img: bytes):
    """Re-parse using the same layout to confirm round-trip correctness."""
    magic, version, c_version, blks, c_offset, e_blks, e_nums = struct.unpack(
        "<4sHHBBBxI", img[:16]
    )
    assert magic == b"RSCE", magic
    out = []
    for i in range(e_nums):
        off = c_offset * BLOCK + i * e_blks * BLOCK
        tag, name, _hash, hash_size, blk_offset, size = struct.unpack(
            f"<4s{MAX_NAME}s{MAX_HASH}sIII", img[off:off + 4 + MAX_NAME + MAX_HASH + 12]
        )
        assert tag == b"ENTR", tag
        nm = name.split(b"\x00", 1)[0].decode()
        data = img[blk_offset * BLOCK: blk_offset * BLOCK + size]
        out.append((nm, blk_offset, size, data))
    return (version, c_version, blks, c_offset, e_blks, e_nums), out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("files", nargs="+", help="NAME=PATH pairs")
    args = ap.parse_args()

    entries = []
    for f in args.files:
        name, _, path = f.partition("=")
        if not path:
            print(f"bad arg (need NAME=PATH): {f}", file=sys.stderr)
            return 2
        entries.append((name, open(path, "rb").read()))

    img = build(entries)
    open(args.out, "wb").write(img)

    hdr, parsed = parse_and_verify(img)
    print(f"wrote {args.out}: {len(img)} bytes ({len(img)//BLOCK} blocks)")
    print(f"header: version={hdr[0]} c_version={hdr[1]} blks={hdr[2]} "
          f"c_offset={hdr[3]} e_blks={hdr[4]} e_nums={hdr[5]}")
    for nm, blk_off, size, data in parsed:
        src = dict((n, d) for n, d in entries)[nm]
        ok = data == src
        print(f"  {nm:20s} blk_offset={blk_off:5d} size={size:8d}  roundtrip={'OK' if ok else 'MISMATCH'}")
        if not ok:
            return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
