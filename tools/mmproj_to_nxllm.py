#!/usr/bin/env python3
"""Convert a MedGemma / Gemma 3 multimodal projector GGUF
(`mmproj-medgemma-4b-it-Q4_0.gguf` and similar) into the kernel's
`.mmproj.nxllm` sidecar format.

The kernel's [`llm_vision::parse_vision_pack`](../src/kernel/llm_vision.rs)
reads a flat little-endian file:

   8 bytes  magic = "NXLLMVIS"
  64 bytes  fixed header (image_size, patch_size, hidden, layers, heads,
            head_dim, intermediate, projector_out_dim, image_tokens, then
            6 reserved u32 slots)
   N bytes  f16 (u16 LE) tensor blob in the fixed order documented in
            `llm_vision.rs::VISION_HEADER_BYTES`.

Tensor names — we look up by HF canonical name; if your mmproj GGUF
ships them under llava / llama.cpp aliases, override with `--name-map`
JSON, e.g.:

    {"vision_model.embeddings.patch_embedding.weight":
     "v.patch_embd.weight",
     ...}

For MedGemma 4B specifically, the official mmproj GGUF from
`unsloth/medgemma-4b-it-GGUF` uses the `v.*` and `mm.*` short-name
convention that matches llama.cpp's `llava` converter — the default
mapping below covers it.

Usage:
    python3 tools/mmproj_to_nxllm.py \\
        --gguf .state/models/mmproj-medgemma-4b-it-Q4_0.gguf \\
        --out  .state/medgemma.mmproj.nxllm
"""
from __future__ import annotations
import argparse, json, pathlib, struct, sys
import numpy as np

try:
    import gguf
except ImportError:
    print("pip install gguf", file=sys.stderr); sys.exit(2)

# ── Default tensor name map ────────────────────────────────────────
# The keys are the HF canonical names from `SiglipVisionModel` +
# `Gemma3MultiModalProjector`.  Values are the GGUF tensor names
# produced by llama.cpp's `convert_image_encoder_to_gguf.py` (the
# `llava` converter), which is what `unsloth/medgemma-4b-it-GGUF`
# uses for the mmproj file.
DEFAULT_NAME_MAP = {
    # SigLIP encoder ── shared root
    "vision_model.embeddings.patch_embedding.weight": "v.patch_embd.weight",
    "vision_model.embeddings.patch_embedding.bias":   "v.patch_embd.bias",
    "vision_model.embeddings.position_embedding.weight": "v.position_embd.weight",
    "vision_model.post_layernorm.weight":             "v.post_ln.weight",
    "vision_model.post_layernorm.bias":               "v.post_ln.bias",
    # Per-layer (formatted via {n} below).
    "vision_model.encoder.layers.{n}.layer_norm1.weight":  "v.blk.{n}.ln1.weight",
    "vision_model.encoder.layers.{n}.layer_norm1.bias":    "v.blk.{n}.ln1.bias",
    "vision_model.encoder.layers.{n}.self_attn.q_proj.weight": "v.blk.{n}.attn_q.weight",
    "vision_model.encoder.layers.{n}.self_attn.q_proj.bias":   "v.blk.{n}.attn_q.bias",
    "vision_model.encoder.layers.{n}.self_attn.k_proj.weight": "v.blk.{n}.attn_k.weight",
    "vision_model.encoder.layers.{n}.self_attn.k_proj.bias":   "v.blk.{n}.attn_k.bias",
    "vision_model.encoder.layers.{n}.self_attn.v_proj.weight": "v.blk.{n}.attn_v.weight",
    "vision_model.encoder.layers.{n}.self_attn.v_proj.bias":   "v.blk.{n}.attn_v.bias",
    "vision_model.encoder.layers.{n}.self_attn.out_proj.weight": "v.blk.{n}.attn_out.weight",
    "vision_model.encoder.layers.{n}.self_attn.out_proj.bias":   "v.blk.{n}.attn_out.bias",
    "vision_model.encoder.layers.{n}.layer_norm2.weight":  "v.blk.{n}.ln2.weight",
    "vision_model.encoder.layers.{n}.layer_norm2.bias":    "v.blk.{n}.ln2.bias",
    "vision_model.encoder.layers.{n}.mlp.fc1.weight":      "v.blk.{n}.ffn_up.weight",
    "vision_model.encoder.layers.{n}.mlp.fc1.bias":        "v.blk.{n}.ffn_up.bias",
    "vision_model.encoder.layers.{n}.mlp.fc2.weight":      "v.blk.{n}.ffn_down.weight",
    "vision_model.encoder.layers.{n}.mlp.fc2.bias":        "v.blk.{n}.ffn_down.bias",
    # Multimodal projector (Gemma 3).
    "multi_modal_projector.mm_soft_emb_norm.weight": "mm.soft_emb_norm.weight",
    "multi_modal_projector.mm_input_projection_weight": "mm.input_projection.weight",
}

# Defaults for MedGemma 4B / Gemma 3 4B.  Override via --image-size etc.
DEFAULTS = dict(
    image_size=896,
    patch_size=14,
    hidden=1152,
    layers=27,
    heads=16,
    intermediate=4304,
    projector_out_dim=2560,   # Gemma 3 4B text decoder hidden_size
    image_tokens=256,
)


def find_tensor(name: str, tensors: dict, name_map: dict, layer: int = -1):
    """Resolve an HF canonical name to a GGUF tensor.

    Both `name` (already formatted with the layer index by the caller) and
    each entry in `name_map` may contain `{n}` placeholders.  We format
    the map keys/values with the layer index BEFORE the lookup so
    DEFAULT_NAME_MAP can be written once with template strings — without
    this step the unformatted key in the map never matches the formatted
    `name` from the call site, and every per-layer fetch falls through to
    the raise below.
    """
    if layer >= 0:
        formatted_map = {
            k.format(n=layer): v.format(n=layer) for k, v in name_map.items()
        }
    else:
        formatted_map = name_map
    g = formatted_map.get(name, name)  # fall back to the same name if no mapping
    if g in tensors:
        return tensors[g]
    # Try a few common llama.cpp aliases as a safety net.
    aliases = [g.replace("ffn_up", "fc1"), g.replace("ffn_down", "fc2")]
    for a in aliases:
        if a in tensors:
            return tensors[a]
    raise KeyError(
        f"missing tensor in mmproj GGUF: HF name {name!r} → expected GGUF name {g!r}; "
        f"if your mmproj uses a different scheme pass --name-map remap.json"
    )


def dequant(t):
    """Dequantize any GGUF tensor type to f32 numpy."""
    arr = gguf.dequantize(t.data, t.tensor_type).astype(np.float32)
    target = tuple(int(s) for s in reversed(list(t.shape)))
    return arr.reshape(target)


def to_f16_bytes(arr: np.ndarray) -> bytes:
    """Quantise f32 → f16 little-endian u16 bytes (matches the kernel's
    f16 storage format)."""
    return arr.astype(np.float16, copy=False).view(np.uint16).tobytes()


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--gguf", required=True, type=pathlib.Path)
    ap.add_argument("--out",  required=True, type=pathlib.Path)
    ap.add_argument("--image-size", type=int, default=DEFAULTS["image_size"])
    ap.add_argument("--patch-size", type=int, default=DEFAULTS["patch_size"])
    ap.add_argument("--hidden",      type=int, default=DEFAULTS["hidden"])
    ap.add_argument("--layers",      type=int, default=DEFAULTS["layers"])
    ap.add_argument("--heads",       type=int, default=DEFAULTS["heads"])
    ap.add_argument("--intermediate", type=int, default=DEFAULTS["intermediate"])
    ap.add_argument("--projector-out-dim", type=int, default=DEFAULTS["projector_out_dim"],
                    help="Text decoder hidden_size — 2560 for MedGemma 4B / Gemma 3 4B")
    ap.add_argument("--image-tokens", type=int, default=DEFAULTS["image_tokens"])
    ap.add_argument("--name-map", type=pathlib.Path, default=None,
                    help="Optional JSON file overriding the default HF→GGUF name map")
    args = ap.parse_args()

    if not args.gguf.is_file():
        print(f"mmproj GGUF not found: {args.gguf}", file=sys.stderr); return 1

    head_dim = args.hidden // args.heads
    if args.hidden % args.heads != 0:
        print(f"hidden ({args.hidden}) must be divisible by heads ({args.heads})", file=sys.stderr); return 1
    grid = args.image_size // args.patch_size
    num_patches = grid * grid
    if grid * args.patch_size != args.image_size:
        print(f"image_size ({args.image_size}) must be divisible by patch_size ({args.patch_size})", file=sys.stderr); return 1

    name_map = dict(DEFAULT_NAME_MAP)
    if args.name_map is not None:
        name_map.update(json.loads(args.name_map.read_text()))

    print(f"loading mmproj GGUF: {args.gguf}", file=sys.stderr)
    r = gguf.GGUFReader(str(args.gguf))
    tensors = {t.name: t for t in r.tensors}
    print(f"  {len(tensors)} tensors", file=sys.stderr)

    def fetch(hf_name: str, layer: int = -1) -> np.ndarray:
        n = hf_name.format(n=layer) if layer >= 0 else hf_name
        t = find_tensor(n, tensors, name_map, layer=layer)
        return dequant(t)

    # ── Pack header (72 bytes total) ─────────────────────────────────────
    header = b"NXLLMVIS" + struct.pack(
        "<16I",
        1,                          # version
        args.image_size,
        args.patch_size,
        args.hidden,
        args.layers,
        args.heads,
        head_dim,
        args.intermediate,
        args.projector_out_dim,
        args.image_tokens,
        0, 0, 0, 0, 0, 0,           # reserved
    )

    # ── Tensor blob ──────────────────────────────────────────────────────
    blob = bytearray()

    def push(name: str, arr: np.ndarray, expected_shape: tuple[int, ...]):
        if tuple(arr.shape) != expected_shape:
            raise SystemExit(
                f"tensor {name!r}: shape {arr.shape} ≠ expected {expected_shape}; "
                "if your mmproj uses a different geometry pass --hidden / --layers / ... overrides"
            )
        blob.extend(to_f16_bytes(arr))

    print(f"  packing patch_embed ({args.hidden} × {3 * args.patch_size * args.patch_size})", file=sys.stderr)
    pe_w = fetch("vision_model.embeddings.patch_embedding.weight")
    # HF stores patch_embedding as nn.Conv2d weight (out, in, kH, kW); flatten
    # the in*kH*kW axis to match the kernel's row-major linear layout.
    if pe_w.ndim == 4:
        pe_w = pe_w.reshape(args.hidden, -1)
    push("patch_embed_weight", pe_w, (args.hidden, 3 * args.patch_size * args.patch_size))
    push("patch_embed_bias",
         fetch("vision_model.embeddings.patch_embedding.bias"),
         (args.hidden,))
    pos = fetch("vision_model.embeddings.position_embedding.weight")
    push("pos_embed", pos, (num_patches, args.hidden))

    for n in range(args.layers):
        print(f"  packing layer {n}/{args.layers}", file=sys.stderr, end="\r")
        push(f"L{n}.ln1.w",  fetch("vision_model.encoder.layers.{n}.layer_norm1.weight", n), (args.hidden,))
        push(f"L{n}.ln1.b",  fetch("vision_model.encoder.layers.{n}.layer_norm1.bias",   n), (args.hidden,))
        push(f"L{n}.wq",     fetch("vision_model.encoder.layers.{n}.self_attn.q_proj.weight", n), (args.hidden, args.hidden))
        push(f"L{n}.bq",     fetch("vision_model.encoder.layers.{n}.self_attn.q_proj.bias",   n), (args.hidden,))
        push(f"L{n}.wk",     fetch("vision_model.encoder.layers.{n}.self_attn.k_proj.weight", n), (args.hidden, args.hidden))
        push(f"L{n}.bk",     fetch("vision_model.encoder.layers.{n}.self_attn.k_proj.bias",   n), (args.hidden,))
        push(f"L{n}.wv",     fetch("vision_model.encoder.layers.{n}.self_attn.v_proj.weight", n), (args.hidden, args.hidden))
        push(f"L{n}.bv",     fetch("vision_model.encoder.layers.{n}.self_attn.v_proj.bias",   n), (args.hidden,))
        push(f"L{n}.wo",     fetch("vision_model.encoder.layers.{n}.self_attn.out_proj.weight", n), (args.hidden, args.hidden))
        push(f"L{n}.bo",     fetch("vision_model.encoder.layers.{n}.self_attn.out_proj.bias",   n), (args.hidden,))
        push(f"L{n}.ln2.w",  fetch("vision_model.encoder.layers.{n}.layer_norm2.weight", n), (args.hidden,))
        push(f"L{n}.ln2.b",  fetch("vision_model.encoder.layers.{n}.layer_norm2.bias",   n), (args.hidden,))
        push(f"L{n}.fc1",    fetch("vision_model.encoder.layers.{n}.mlp.fc1.weight",     n), (args.intermediate, args.hidden))
        push(f"L{n}.fc1.b",  fetch("vision_model.encoder.layers.{n}.mlp.fc1.bias",       n), (args.intermediate,))
        push(f"L{n}.fc2",    fetch("vision_model.encoder.layers.{n}.mlp.fc2.weight",     n), (args.hidden, args.intermediate))
        push(f"L{n}.fc2.b",  fetch("vision_model.encoder.layers.{n}.mlp.fc2.bias",       n), (args.hidden,))
    print(file=sys.stderr)

    push("final_norm_w", fetch("vision_model.post_layernorm.weight"), (args.hidden,))
    push("final_norm_b", fetch("vision_model.post_layernorm.bias"),   (args.hidden,))

    print("  packing projector", file=sys.stderr)
    push("projector_norm_w",
         fetch("multi_modal_projector.mm_soft_emb_norm.weight"),
         (args.hidden,))
    proj = fetch("multi_modal_projector.mm_input_projection_weight")
    # HF stores it as (hidden, projector_out_dim); kernel wants (projector_out_dim, hidden).
    if proj.shape == (args.hidden, args.projector_out_dim):
        proj = proj.T.copy()
    push("projector_weight", proj, (args.projector_out_dim, args.hidden))

    out_bytes = header + bytes(blob)
    args.out.write_bytes(out_bytes)
    print(f"wrote {args.out} ({len(out_bytes):,} bytes total, "
          f"{len(blob):,} bytes f16 tensor blob)", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
