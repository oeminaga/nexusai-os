#!/usr/bin/env python3
"""derive_int8_blob.py — derive an INT8 (mode 2) single-task regcmd blob for a
new ROW count from a bundled blob with the same column count.

Why: the vendored generator (tools/rknpu_int8_gen, GPL-3, not in every
checkout) is the normal source of assets/rknpu_matvec/*.rknnblob.  Its
output depends on the row count in exactly five register values, so a
blob for another row count is a pure function of a bundled one:

    entry  8  reg 0x1030   rows * cols          (weight bytes)
    entry 10  reg 0x1038   low 16 bits = rows
    entry 51  reg 0x3018   rows - 1
    entry 62  reg 0x403c   (rows-1) << 16 | (rows-1)
    entry 69  reg 0x4058   rows - 1

`--check` proves that rule against the bundled blobs: every same-cols pair
must derive into each other byte for byte.  Run it before trusting output.

Usage:
    tools/derive_int8_blob.py --check assets/rknpu_matvec
    tools/derive_int8_blob.py assets/rknpu_matvec <src_rows> <cols> <new_rows>...

Limits (same as the generator and the kernel dispatcher): rows % 32 == 0,
rows <= 8192.  Added 2026-11-18 for the down-projection CPU+NPU row split
(288/320/384 x 8960: three equal chunks of an 864/960/1152-row NPU share).
"""
import struct
import sys
from pathlib import Path

FIELDS = ((8, 0x1030), (10, 0x1038), (51, 0x3018), (62, 0x403C), (69, 0x4058))


def _get(b, idx):
    return struct.unpack_from("<Q", b, idx * 8)[0]


def _val(b, idx):
    return (_get(b, idx) >> 16) & 0xFFFFFFFF


def _set(b, idx, reg, val):
    e = _get(b, idx)
    if e & 0xFFFF != reg:
        raise ValueError(f"entry {idx}: reg {e & 0xFFFF:#x}, expected {reg:#x}")
    struct.pack_into("<Q", b, idx * 8, (e & ~(0xFFFFFFFF << 16)) | (val << 16))


def derive(src: bytes, cols: int, rows: int) -> bytes:
    if rows % 32 or not 0 < rows <= 8192:
        raise ValueError(f"rows {rows}: need a multiple of 32 in 32..8192")
    b = bytearray(src)
    old = _val(b, 51) + 1
    if _val(b, 8) != old * cols or _val(b, 10) & 0xFFFF != old:
        raise ValueError("source blob does not have the expected single-task layout")
    _set(b, 8, 0x1030, rows * cols)
    _set(b, 10, 0x1038, (_val(b, 10) & 0xFFFF0000) | rows)
    _set(b, 51, 0x3018, rows - 1)
    _set(b, 62, 0x403C, ((rows - 1) << 16) | (rows - 1))
    _set(b, 69, 0x4058, rows - 1)
    return bytes(b)


def name(rows, cols):
    return f"{rows}x{cols}x{cols}_m2"


def check(d: Path) -> int:
    by_cols = {}
    for f in sorted(d.glob("*_m2.rknnblob")):
        parts = f.stem.split("_")
        if len(parts) != 2:  # skip batched (_bN_) blobs
            continue
        r, c, rb = (int(x) for x in parts[0].split("x"))
        if c == rb and r <= 8192 and r % 32 == 0:
            by_cols.setdefault(c, []).append((r, f.read_bytes()))
    pairs = bad = 0
    for c, blobs in by_cols.items():
        for ra, a in blobs:
            for rb_, b in blobs:
                if ra == rb_:
                    continue
                pairs += 1
                try:
                    ok = derive(a, c, rb_) == b
                except ValueError:
                    ok = False
                if not ok:
                    bad += 1
                    print(f"MISMATCH cols={c}: {ra} -> {rb_}")
    print(f"derive check: {pairs - bad}/{pairs} same-cols pairs byte-identical")
    return 1 if bad or not pairs else 0


def main(argv):
    if len(argv) == 3 and argv[1] == "--check":
        return check(Path(argv[2]))
    if len(argv) < 5:
        print(__doc__)
        return 2
    d, src_rows, cols = Path(argv[1]), int(argv[2]), int(argv[3])
    src = d / (name(src_rows, cols) + ".rknnblob")
    for rows in (int(x) for x in argv[4:]):
        out = d / (name(rows, cols) + ".rknnblob")
        out.write_bytes(derive(src.read_bytes(), cols, rows))
        out.with_suffix(".offsets").write_text(src.with_suffix(".offsets").read_text())
        print(out)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
