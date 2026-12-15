#!/usr/bin/env python3
"""
gen_int8_blobs.py — Generate INT8 (mode 2) RKNPU regcmd blobs.

Usage:
    python3 tools/gen_int8_blobs.py [--manifest EXTRA.json]... \
        <geometries.json> <gen_binary> <out_dir>

Geometries are read from the positional <geometries.json> plus every
--manifest file (repeatable; e.g. an NXGraph compiler sidecar
<model>.geometries.json — see `make gen-nxgraph-blobs`).  All sources are
merged and deduped on output filename.

For each geometry in the merged set:
  - Skips (with WARNING) any entry where rows > 65535, cols % 32 != 0,
    or rows % 16 != 0.
  - Dedupes on output filename <rows>x<cols>x<row_bytes>_m2.rknnblob
    (<rows>x<cols>x<row_bytes>_b<M>_m2.rknnblob when the entry carries a
    "batch" field > 1 — the batched prefill-GEMM tier of
    docs/npu/BATCHED_PREFILL_GEMM.md, e.g. tools/rknpu_int8_batched_geometries.json).
  - Skips if the output file already exists.
  - Otherwise invokes: <gen_binary> [--batch M] <rows> <cols> <out_dir>/<filename>

Batched entries additionally require: batch % 4 == 0, batch <= 2047, and
batch * cols <= 360448 (vendor CBUF feature-tile ceiling — the generator
enforces the same bounds and would fail anyway).

Exits non-zero if any generator invocation fails.
"""

import argparse
import json
import os
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

# The mode-2 INT8 generator (tools/rknpu_int8_gen) bakes the input / weight /
# output absolute DMA addresses at these fixed byte offsets (NPUOP ops
# 21/30/57, value field at op*8+2). build.rs now patches from a per-blob
# `.offsets` sidecar rather than a hardcoded constant, so emit one next to
# every INT8 blob to keep the INT8 path data-driven alongside captured INT4.
INT8_ADDR_OFFSETS = (170, 242, 458)


def write_offsets_sidecar(blob_path: Path) -> None:
    """Write `<name>.offsets` ("in wt out") next to a generated INT8 blob if
    absent. Idempotent — never clobbers an existing sidecar."""
    sidecar = blob_path.with_suffix(".offsets")
    if sidecar.exists():
        return
    sidecar.write_text("{} {} {}\n".format(*INT8_ADDR_OFFSETS))


def main():
    parser = argparse.ArgumentParser(
        description="Generate INT8 (mode 2) RKNPU regcmd blobs for the "
                    "geometries in <geometries.json> plus any --manifest "
                    "files (merged, deduped on output filename).")
    parser.add_argument("geometries", help="base geometries JSON manifest")
    parser.add_argument("gen_binary", help="rknpu_int8_gen binary")
    parser.add_argument("out_dir", help="blob output directory")
    parser.add_argument("--manifest", action="append", default=[],
                        metavar="EXTRA.json",
                        help="additional geometry manifest(s) to merge "
                             "(repeatable); deduped against the base set")
    args = parser.parse_args()

    geom_paths = [Path(args.geometries)] + [Path(m) for m in args.manifest]
    gen_bin = Path(args.gen_binary)
    out_dir = Path(args.out_dir)

    for geom_path in geom_paths:
        if not geom_path.is_file():
            print(f"ERROR: geometry file not found: {geom_path}",
                  file=sys.stderr)
            sys.exit(1)

    if not gen_bin.is_file():
        print(f"ERROR: generator binary not found: {gen_bin}", file=sys.stderr)
        sys.exit(1)

    if not os.access(gen_bin, os.X_OK):
        print(f"ERROR: generator binary not executable: {gen_bin}", file=sys.stderr)
        sys.exit(1)

    out_dir.mkdir(parents=True, exist_ok=True)

    geometries = []
    for geom_path in geom_paths:
        with open(geom_path) as f:
            manifest = json.load(f)
        geometries.extend(manifest.get("geometries", []))

    # Per-model accounting: {model: {"kept": int, "skipped": int}}
    per_model = defaultdict(lambda: {"kept": 0, "skipped": 0})
    # Track already-seen output filenames to dedupe across models
    seen_filenames: set[str] = set()

    total_kept = 0
    total_skipped = 0
    failed = 0

    for g in geometries:
        model = g.get("model", "<unknown>")
        rows = g.get("rows", 0)
        cols = g.get("cols", 0)
        row_bytes = g.get("row_bytes", cols)
        mode = g.get("mode", 2)
        batch = g.get("batch", 1)

        if batch > 1:
            filename = f"{rows}x{cols}x{row_bytes}_b{batch}_m{mode}.rknnblob"
        else:
            filename = f"{rows}x{cols}x{row_bytes}_m{mode}.rknnblob"

        # Constraint checks
        if batch > 1:
            # Batched prefill-GEMM tier (docs/npu/BATCHED_PREFILL_GEMM.md):
            # the vendor generator bakes M into the data-cube strides; these
            # are its hard limits (surf_stride / 11-bit datain_height / CBUF
            # feature banks).
            if batch % 4 != 0:
                print(f"WARNING: skipping {model} {rows}x{cols} b{batch} — "
                      f"batch not a multiple of 4")
                per_model[model]["skipped"] += 1
                total_skipped += 1
                continue
            if batch > 2047:
                print(f"WARNING: skipping {model} {rows}x{cols} b{batch} — "
                      f"batch > 2047 (11-bit datain_height field)")
                per_model[model]["skipped"] += 1
                total_skipped += 1
                continue
            if batch * cols > 360448:
                print(f"WARNING: skipping {model} {rows}x{cols} b{batch} — "
                      f"batch*cols={batch * cols} > 360448 (CBUF feature tile)")
                per_model[model]["skipped"] += 1
                total_skipped += 1
                continue
        if rows > 65535:
            print(f"WARNING: skipping {model} {rows}x{cols} — rows={rows} > 65535 "
                  f"(uint16 limit; classifier shape stays on CPU)")
            per_model[model]["skipped"] += 1
            total_skipped += 1
            continue

        if rows > 8192:
            # 13-bit DPU_DATA_CUBE_CHANNEL: a single-task regcmd computes only
            # ((rows-1) & 0x1FFF)+1 outputs (board-proven, npu int8-sweep
            # 2026-07-04).  Tall shapes are served by kernel-side chunked
            # dispatch over <=8192-row chunk blobs — list the CHUNK shape here
            # instead (see the _doc block in the geometries JSON).
            print(f"WARNING: skipping {model} {rows}x{cols} — rows={rows} > 8192 "
                  f"(13-bit DPU channel field truncates; use a chunk shape)")
            per_model[model]["skipped"] += 1
            total_skipped += 1
            continue

        if cols % 32 != 0:
            print(f"WARNING: skipping {model} {rows}x{cols} — cols={cols} not "
                  f"divisible by 32")
            per_model[model]["skipped"] += 1
            total_skipped += 1
            continue

        if rows % 16 != 0:
            print(f"WARNING: skipping {model} {rows}x{cols} — rows={rows} not "
                  f"divisible by 16")
            per_model[model]["skipped"] += 1
            total_skipped += 1
            continue

        # Dedupe on output filename
        if filename in seen_filenames:
            print(f"  dedup:  {filename}  (already queued by another model)")
            per_model[model]["kept"] += 1
            total_kept += 1
            continue

        seen_filenames.add(filename)
        out_path = out_dir / filename

        if out_path.exists():
            print(f"  exists: {out_path}")
            write_offsets_sidecar(out_path)
            per_model[model]["kept"] += 1
            total_kept += 1
            continue

        # Invoke generator
        cmd = [str(gen_bin)]
        if batch > 1:
            cmd += ["--batch", str(batch)]
        cmd += [str(rows), str(cols), str(out_path)]
        print(f"  gen:    {filename}  ({model})")
        result = subprocess.run(cmd)  # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args -- host developer tool; binary path comes from the developer's own environment
        if result.returncode != 0:
            print(f"ERROR: generator failed (rc={result.returncode}) for: "
                  f"{' '.join(cmd)}", file=sys.stderr)
            failed += 1
            per_model[model]["skipped"] += 1
            total_skipped += 1
            continue

        write_offsets_sidecar(out_path)
        per_model[model]["kept"] += 1
        total_kept += 1

    # Per-model summary
    print()
    print("gen_int8_blobs summary:")
    for model in sorted(per_model):
        k = per_model[model]["kept"]
        s = per_model[model]["skipped"]
        print(f"  {model:20s}  kept={k}  skipped={s}")
    print(f"  {'TOTAL':20s}  kept={total_kept}  skipped={total_skipped}")
    print(f"  unique output files: {len(seen_filenames)}")

    if failed:
        print(f"\nERROR: {failed} generator invocation(s) failed.", file=sys.stderr)
        sys.exit(1)

    print("\nDone.")


if __name__ == "__main__":
    main()
