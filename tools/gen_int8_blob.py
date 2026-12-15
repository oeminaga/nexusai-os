#!/usr/bin/env python3
"""gen_int8_blob.py — GPL-free RKNPU INT8 (mode 2) matvec blob generator.

Regenerates the mode-2 GEMV regcmd blobs in `assets/rknpu_matvec/` without
the removed vendor tool (`tools/rknpu_int8_gen`, GPL — deleted in 7b04b303).

The mode-2 blob is a fixed 112-NPUOP program (op<<48 | value<<16 | reg).
Only nine register writes vary with (rows, cols); the rest are structural
constants identical across every bundled blob.  The nine formulas were
derived by differencing four independent shape pairs of bundled blobs
(2026-11-06) and each is verified by at least two observations:

  reg 0x1024 CNA_DATA_SIZE1        = cols | ((cols-1) << 16)
  reg 0x1030 CNA_WEIGHT_SIZE0      = rows * cols        (int8 weight bytes)
  reg 0x1034 CNA_WEIGHT_SIZE1      = cols
  reg 0x1038 CNA_WEIGHT_SIZE2      = 0x01010000 | rows
  reg 0x1044 CNA_CBUF_CON1         = cols / 64          (int8 CBUF entries)
  reg 0x1088 CNA_FC_DATA_SIZE1     = cols
  reg 0x3018 CORE_DATAOUT_SIZE_1   = rows - 1
  reg 0x403c DPU_DATA_CUBE_CHANNEL = (rows-1) * 0x10001
  reg 0x4058 DPU_WDMA_SIZE_0       = rows - 1

The `.offsets` sidecar (`170 242 458` — the three address patch points) is
identical across every bundled blob and is emitted unchanged.

Self-verification is mandatory: before writing the target blob, the tool
regenerates five KNOWN shapes and byte-compares each against the bundled
blob.  Any mismatch aborts — a wrong blob is worse than a missing one
(a wrong blob dispatches garbage weights on the NPU).

Usage:
  python3 tools/gen_int8_blob.py --rows 2048 --cols 1024 \
      --out assets/rknpu_matvec [--reference assets/rknpu_matvec/2048x2048x2048_m2.rknnblob]
"""
from __future__ import annotations

import argparse
import pathlib
import struct
import sys

OP_COUNT = 112
OFFSETS_SIDECAR = b"170 242 458\n"

# reg address -> formula slot.  Keyed by REGISTER, not op index, so a
# structural change in the reference blob fails loudly instead of writing
# the wrong register.
GEOMETRY_REGS = {
    0x1024: "cols_minus1_cols16",   # CNA_DATA_SIZE1
    0x1030: "rows_times_cols",      # CNA_WEIGHT_SIZE0
    0x1034: "cols",                 # CNA_WEIGHT_SIZE1
    0x1038: "rows",                 # CNA_WEIGHT_SIZE2 (0x01010000 | rows)
    0x1044: "cols_div_64",          # CNA_CBUF_CON1
    0x1088: "cols",                 # CNA_FC_DATA_SIZE1
    0x3018: "rows_minus_1",         # CORE_DATAOUT_SIZE_1
    0x403C: "rows_minus_1_pair",    # DPU_DATA_CUBE_CHANNEL
    0x4058: "rows_minus_1",         # DPU_WDMA_SIZE_0
}

# Shapes whose bundled blobs serve as the byte-parity oracle set.  Chosen to
# exercise every formula on both axes (rows: 256..2048, cols: 512..2048).
PARITY_SHAPES = [
    (2048, 2048),  # the reference itself — must reproduce byte-exactly
    (2048, 1536),
    (1024, 2048),
    (1024, 512),
    (512, 256),
    (256, 2048),
]


def load_ops(path: pathlib.Path) -> list[tuple[int, int, int]]:
    data = path.read_bytes()
    if len(data) % 8 != 0:
        raise SystemExit(f"{path}: size {len(data)} not a multiple of 8")
    out = []
    for i in range(0, len(data), 8):
        w = struct.unpack_from("<Q", data, i)[0]
        out.append((w >> 48, (w >> 16) & 0xFFFF_FFFF, w & 0xFFFF))
    return out


def emit_ops(reference: list[tuple[int, int, int]], rows: int, cols: int) -> bytes:
    out = bytearray()
    seen: set[int] = set()
    for op, value, reg in reference:
        slot = GEOMETRY_REGS.get(reg)
        if slot is not None:
            seen.add(reg)
            value = {
                "cols_minus1_cols16": cols | ((cols - 1) << 16),
                "rows_times_cols": rows * cols,
                "cols": cols,
                "rows": rows,
                "cols_div_64": cols // 64,
                "rows_minus_1": rows - 1,
                "rows_minus_1_pair": (rows - 1) * 0x10001,
            }[slot]
            if slot == "rows":  # CNA_WEIGHT_SIZE2 keeps its high constant
                value = 0x0101_0000 | rows
        out += struct.pack("<Q", (op << 48) | ((value & 0xFFFF_FFFF) << 16) | reg)
    missing = set(GEOMETRY_REGS) - seen
    if missing:
        raise SystemExit(
            f"reference blob is missing geometry registers: {sorted(hex(r) for r in missing)}"
        )
    return bytes(out)


def parity_check(reference_path: pathlib.Path, assets: pathlib.Path) -> None:
    reference = load_ops(reference_path)
    if len(reference) != OP_COUNT:
        raise SystemExit(f"reference has {len(reference)} ops, expected {OP_COUNT}")
    for rows, cols in PARITY_SHAPES:
        bundled = assets / f"{rows}x{cols}x{cols}_m2.rknnblob"
        if not bundled.exists():
            raise SystemExit(f"parity oracle missing: {bundled}")
        got = emit_ops(reference, rows, cols)
        want = bundled.read_bytes()
        if got != want:
            first = next(i for i, (a, b) in enumerate(zip(got, want)) if a != b)
            raise SystemExit(
                f"PARITY FAIL {rows}x{cols}: first byte diff at {first} "
                f"(generated != bundled) — the formulas do not reproduce a known blob"
            )
        print(f"parity ok: {rows}x{cols}")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--rows", type=int, required=True)
    ap.add_argument("--cols", type=int, required=True)
    ap.add_argument("--out", type=pathlib.Path, default=pathlib.Path("assets/rknpu_matvec"))
    ap.add_argument(
        "--reference",
        type=pathlib.Path,
        default=pathlib.Path("assets/rknpu_matvec/2048x2048x2048_m2.rknnblob"),
        help="structural template blob (any bundled mode-2 blob)",
    )
    args = ap.parse_args()

    if args.rows % 16 != 0 or args.cols % 32 != 0:
        raise SystemExit("rows must be a multiple of 16 and cols of 32 (hardware tiling)")

    parity_check(args.reference, args.out)

    blob = emit_ops(load_ops(args.reference), args.rows, args.cols)
    name = f"{args.rows}x{args.cols}x{args.cols}_m2"
    blob_path = args.out / f"{name}.rknnblob"
    blob_path.write_bytes(blob)
    (args.out / f"{name}.offsets").write_bytes(OFFSETS_SIDECAR)
    print(f"wrote {blob_path} ({len(blob)} bytes) + {name}.offsets")
    return 0


if __name__ == "__main__":
    sys.exit(main())
