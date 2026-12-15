#!/usr/bin/env python3
"""W4A4 accuracy simulator — quantify the production int4 path's error and
candidate fixes, offline, with real GGUF weights.

Models the EXACT production chain (src/kernel/llm_engine.rs,
`MatvecOffload::run_int4` + `int4_pack`, 2026-08-20):

  * weights: Q4_0 dequant -> per-ROW symmetric re-quant to int4 ±7
    (`pack_q4_row_native_n64k32_int4_bytes`)
  * activations: per-TENSOR symmetric absmax/7 int4, linear-k
    (`pack_input_int4_linear`)
  * NPU: exact int4×int4→int32 dot (board-proven bit-exact)
  * dequant: out[r] = acc[r] · a_scale · w_scale[r]

Variants:
  base      — the above (what ships today)
  clip      — activation scale from a robust max (percentile) instead of absmax
  kchunk    — per-K-chunk activation scales (CPU-accumulated partials), the
              "per-group activation quant" the hardware can't do in one pass
  both      — clip + kchunk
  wideal    — weights kept exact (Q4 integers × block scales); upper bound
              showing how much of the error is weight-side vs activation-side

Usage: .venv/bin/python3 tools/w4a4_accuracy_sim.py [path-to-q4_0.gguf]
"""

from __future__ import annotations

import sys
import pathlib

import numpy as np

try:
    import gguf
except ImportError:
    print("FAIL: install gguf into .venv (pip install gguf)")
    sys.exit(1)

Q4_BLOCK = 32


def load_first_squareish_tensor(reader) -> tuple[str, np.ndarray]:
    """First 2-D Q4_0 tensor with both dims >= 512 (a real matvec shape)."""
    for t in reader.tensors:
        if t.tensor_type != gguf.GGMLQuantizationType.Q4_0:
            continue
        shape = tuple(int(s) for s in reversed(list(t.shape)))  # (rows, cols)
        if len(shape) == 2 and shape[0] >= 512 and shape[1] >= 512:
            arr = gguf.dequantize(t.data, t.tensor_type).astype(np.float32)
            return t.name, arr.reshape(shape)
    raise SystemExit("no suitable Q4_0 2-D tensor found")


def synth_activations(cols: int, rng: np.random.Generator) -> np.ndarray:
    """LLM-realistic activations: per-channel scales with a few outlier
    channels 20-50x above the rest (the documented pattern that breaks
    absmax-per-tensor int4 quant)."""
    chan_scale = np.abs(rng.normal(0.0, 1.0, cols)) + 0.1
    n_outliers = max(1, cols // 100)
    outliers = rng.choice(cols, n_outliers, replace=False)
    chan_scale[outliers] *= rng.uniform(20.0, 50.0, n_outliers)
    x = rng.normal(0.0, 1.0, cols) * chan_scale
    return x.astype(np.float32)


def quant_per_row_int4(w: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    """Production weight path: per-row symmetric ±7 re-quant of the
    dequantized Q4 row. Returns (q4_int, w_scale per row)."""
    max_abs = np.abs(w).max(axis=1)
    w_scale = np.where(max_abs > 0, max_abs / 7.0, 1.0).astype(np.float32)
    q = np.round(w / w_scale[:, None]).clip(-7, 7).astype(np.int32)
    return q, w_scale


def quant_act_int4(x: np.ndarray, scale: float) -> np.ndarray:
    return np.round(x / scale).clip(-7, 7).astype(np.int32)


def run_variant(w: np.ndarray, x: np.ndarray, variant: str, chunk: int = 512) -> np.ndarray:
    rows, cols = w.shape
    if variant == "wideal":
        # Weights exact; activations int4 per-tensor. Isolates act error.
        a_scale = np.abs(x).max() / 7.0 or 1.0
        qx = quant_act_int4(x, a_scale)
        return (w @ qx.astype(np.float32)) * a_scale
    qw, w_scale = quant_per_row_int4(w)
    if variant in ("base", "clip"):
        if variant == "base":
            s = np.abs(x).max() / 7.0
        else:
            s = np.percentile(np.abs(x), 99.9) / 7.0
        a_scale = float(s) if s > 0 else 1.0
        qx = quant_act_int4(x, a_scale)
        return (qw @ qx).astype(np.float32) * a_scale * w_scale
    # kchunk / both: per-chunk activation scale, CPU-accumulated partials.
    out = np.zeros(rows, dtype=np.float64)
    for k0 in range(0, cols, chunk):
        xs = x[k0 : k0 + chunk]
        if variant == "both":
            s = np.percentile(np.abs(xs), 99.9) / 7.0
        else:
            s = np.abs(xs).max() / 7.0
        a_scale = float(s) if s > 0 else 1.0
        qx = quant_act_int4(xs, a_scale)
        out += (qw[:, k0 : k0 + chunk] @ qx).astype(np.float64) * a_scale
    return (out * w_scale).astype(np.float32)


def metrics(ref: np.ndarray, got: np.ndarray) -> tuple[float, float, float]:
    """(relative L2 error, cosine similarity, top-k agreement of the 8
    largest-magnitude outputs — a coarse proxy for logit ranking)."""
    rel = float(np.linalg.norm(got - ref) / (np.linalg.norm(ref) + 1e-12))
    cos = float(np.dot(ref, got) / (np.linalg.norm(ref) * np.linalg.norm(got) + 1e-12))
    k = max(1, len(ref) // 256)
    top_ref = set(np.argsort(-np.abs(ref))[:k])
    top_got = set(np.argsort(-np.abs(got))[:k])
    agree = len(top_ref & top_got) / k
    return rel, cos, agree


def main() -> int:
    gguf_path = (
        pathlib.Path(sys.argv[1])
        if len(sys.argv) > 1
        else pathlib.Path(".state/models/qwen2.5-1.5b-instruct-q4_0.gguf")
    )
    reader = gguf.GGUFReader(str(gguf_path))
    name, w = load_first_squareish_tensor(reader)
    rows, cols = w.shape
    print(f"tensor: {name}  shape=({rows}, {cols})  from {gguf_path.name}")

    rng = np.random.default_rng(20260820)
    variants = ["wideal", "base", "clip", "kchunk", "both"]
    agg = {v: np.zeros(3) for v in variants}
    trials = 8
    for _ in range(trials):
        x = synth_activations(cols, rng)
        ref = w @ x
        for v in variants:
            got = run_variant(w, x, v)
            agg[v] += metrics(ref, got)
    print(f"\n{'variant':8s} {'rel_L2_err':>10s} {'cosine':>8s} {'top-k agree':>11s}")
    for v in variants:
        rel, cos, agree = agg[v] / trials
        print(f"{v:8s} {rel:10.4f} {cos:8.4f} {agree:11.3f}")
    print(
        "\nReading: 'wideal'−'base' = weight-side loss (per-row requant); "
        "'base'−'kchunk' = what per-chunk activation scales buy back."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
