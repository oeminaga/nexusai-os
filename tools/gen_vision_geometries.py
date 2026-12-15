#!/usr/bin/env python3
"""
gen_vision_geometries.py — Emit INT8 (mode 2) matvec geometries for the
REAL MLP/ViT/CNN shapes the NXGraph runtime targets (shape manifests only;
no weights needed).

Writes tools/nxgraph_vision_geometries.json in the same schema as
tools/rknpu_int8_geometries.json, merged into blob generation via
`tools/gen_int8_blobs.py --manifest` (see `make gen-vision-blobs`).

Shapes covered (one entry per UNIQUE padded shape; repeated blocks share):

  * siglip-so400m-vit — SigLIP-So400m ViT vision tower (27 identical
    blocks).  Shapes cross-checked against
    docs/superpowers/specs/2026-06-30-imaging-on-npu-design.md §3 A0 and
    the llm_vision.rs constants (hidden=1152, intermediate=4304).
    Patch-embed runs as conv-as-matmul: K = 3·14·14 = 588 → zero-pad to
    608; N = 4304 → zero-pad to 4320 (32-multiple contract).

  * resnet-18 — ResNet-18 @ 224², im2col-derived (rows = C_out,
    cols = C_in·k_h·k_w), M = 1.  Downsamples are 1×1 convs
    (K = C_in·1·1).  Classifier 1000×512 → pad N to 1024.

  * mlp-mixer-s16 — MLP-Mixer-S/16 @ 224² (corrected config:
    hidden=512, patch=16 → 196 tokens, channels-MLP dim 384).
    Token-mix operates on the 196-token axis → 196×196, padded 224×224;
    patch-embed conv-as-matmul K = 3·16·16 = 768.

Every entry is validated against the NPU dispatch contract before the
manifest is written (cols % 32 == 0, rows % 32 == 0, rows <= 8192 — the
latter from the 13-bit DPU_DATA_CUBE_CHANNEL truncation, board-proven
2026-07-04; rows <= 65535 uint16 generator limit; row_bytes == cols;
mode 2).  Any violation aborts loudly with exit 1.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

OUT_PATH = Path(__file__).resolve().parent / "nxgraph_vision_geometries.json"


def pad32(n: int) -> int:
    return (n + 31) & ~31


def entry(model: str, rows: int, cols: int, doc: str | None = None) -> dict:
    e = {"model": model, "rows": rows, "cols": cols,
         "row_bytes": cols, "mode": 2}
    if doc:
        e["_doc"] = doc
    return e


def build_geometries() -> list[dict]:
    geoms: list[dict] = []

    # ── SigLIP-So400m ViT (27 blocks share these shapes) ───────────
    # Source: docs/superpowers/specs/2026-06-30-imaging-on-npu-design.md
    # §3 A0; llm_vision.rs constants (hidden=1152, intermediate=4304).
    M = "siglip-so400m-vit"
    geoms += [
        entry(M, 3456, 1152, "fused QKV projection (3 x 1152), all 27 blocks"),
        entry(M, 1152, 1152, "attention out-projection"),
        entry(M, pad32(4304), 1152,
              "MLP fc1 (intermediate 4304 zero-padded to 4320)"),
        entry(M, 1152, pad32(4304), "MLP fc2 (K 4304 zero-padded to 4320)"),
        entry(M, 1152, pad32(3 * 14 * 14),
              "patch-embed conv 14x14 as matmul (K 588 zero-padded to 608)"),
    ]

    # ── ResNet-18 @ 224² (im2col, M=1) ──────────────────────────────
    # Source: standard torchvision ResNet-18; rows = C_out,
    # cols = C_in*k_h*k_w.  layer1..4 have 2 blocks each; unique shapes only.
    M = "resnet-18"
    geoms += [
        entry(M, 64, pad32(3 * 7 * 7),
              "stem conv 7x7/2 (K 147 zero-padded to 160)"),
        entry(M, 64, 64 * 9, "layer1 conv3x3 64->64 (both convs, 2 blocks)"),
        entry(M, 128, 64 * 9, "layer2 conv1 64->128"),
        entry(M, 128, 128 * 9, "layer2 conv2 128->128"),
        entry(M, 128, 64, "layer2 downsample 1x1 64->128"),
        entry(M, 256, 128 * 9, "layer3 conv1 128->256"),
        entry(M, 256, 256 * 9, "layer3 conv2 256->256"),
        entry(M, 256, 128, "layer3 downsample 1x1 128->256"),
        entry(M, 512, 256 * 9, "layer4 conv1 256->512"),
        entry(M, 512, 512 * 9, "layer4 conv2 512->512"),
        entry(M, 512, 256, "layer4 downsample 1x1 256->512"),
        entry(M, pad32(1000), 512,
              "fc classifier (N 1000 zero-padded to 1024)"),
    ]

    # ── MLP-Mixer-S/16 @ 224² (corrected: hidden=512, ch-MLP 384) ───
    # Source: Mixer-S/16 config — patch 16 → 196 tokens, hidden 512,
    # channels-MLP dim 384.  Token-mix acts on the token axis: 196×196,
    # padded 224×224.
    M = "mlp-mixer-s16"
    geoms += [
        entry(M, pad32(196), pad32(196),
              "token-mix on 196-token axis (zero-padded to 224)"),
        entry(M, 384, 512, "channel-mix fc1 (hidden 512 -> MLP 384)"),
        entry(M, 512, 384, "channel-mix fc2 (MLP 384 -> hidden 512)"),
        entry(M, 512, 3 * 16 * 16,
              "patch-embed conv 16x16/16 as matmul (K 768)"),
    ]
    return geoms


def validate(geoms: list[dict]) -> list[str]:
    """NPU dispatch contract — return a list of violations (empty = ok)."""
    problems = []
    seen = set()
    for g in geoms:
        tag = f"{g['model']} {g['rows']}x{g['cols']}"
        if g["mode"] != 2:
            problems.append(f"{tag}: mode {g['mode']} != 2")
        if g["row_bytes"] != g["cols"]:
            problems.append(f"{tag}: row_bytes {g['row_bytes']} != cols")
        if g["cols"] % 32 != 0:
            problems.append(f"{tag}: cols {g['cols']} not divisible by 32")
        if g["rows"] % 32 != 0:
            problems.append(f"{tag}: rows {g['rows']} not divisible by 32")
        if g["rows"] > 8192:
            problems.append(f"{tag}: rows {g['rows']} > 8192 (13-bit DPU "
                            f"channel field truncates)")
        if g["rows"] > 65535:
            problems.append(f"{tag}: rows {g['rows']} > 65535 (uint16 "
                            f"generator limit)")
        key = (g["rows"], g["cols"])
        if key in seen:
            problems.append(f"{tag}: duplicate shape already emitted")
        seen.add(key)
    return problems


def main() -> int:
    geoms = build_geometries()
    problems = validate(geoms)
    if problems:
        for p in problems:
            print(f"ERROR: {p}", file=sys.stderr)
        print(f"refusing to write {OUT_PATH} — {len(problems)} contract "
              f"violation(s)", file=sys.stderr)
        return 1

    doc = [
        "INT8 (mode 2) matvec geometries for the REAL MLP/ViT/CNN shapes the",
        "NXGraph runtime targets (docs/npu/nxgraph.md).  Shape manifests only",
        "— no model weights are needed to stage dispatch blobs.",
        "",
        "Generated by tools/gen_vision_geometries.py — do not edit by hand;",
        "re-run the script (or `make gen-vision-blobs`) after changing shapes.",
        "",
        "Shape sources:",
        "  siglip-so400m-vit: docs/superpowers/specs/2026-06-30-imaging-on-npu-",
        "    design.md §3 A0 + llm_vision.rs constants (hidden 1152,",
        "    intermediate 4304, 27 shared blocks; patch 14 → K 588 pad 608).",
        "  resnet-18: torchvision ResNet-18 @ 224², im2col rows=C_out",
        "    cols=C_in·k_h·k_w; downsamples are 1×1 (K=C_in); fc 1000 pad 1024.",
        "  mlp-mixer-s16: Mixer-S/16 corrected config (hidden 512, 196 tokens,",
        "    channels-MLP 384; token-mix 196 pad 224; patch 16 → K 768).",
        "",
        "All entries satisfy cols%32==0, rows%32==0, rows<=8192 (validated by",
        "the generator before writing).  Blobs: `make gen-vision-blobs`.",
    ]
    with open(OUT_PATH, "w") as f:
        json.dump({"_doc": doc, "geometries": geoms}, f, indent=1)
        f.write("\n")

    per_model: dict[str, int] = {}
    for g in geoms:
        per_model[g["model"]] = per_model.get(g["model"], 0) + 1
    print(f"wrote {OUT_PATH} ({len(geoms)} unique shapes)")
    for model, n in per_model.items():
        print(f"  {model:20s}  {n} shapes")
    return 0


if __name__ == "__main__":
    sys.exit(main())
