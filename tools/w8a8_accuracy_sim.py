#!/usr/bin/env python3
"""W8A8 accuracy simulator — quantify the production NPU int8 path's error
and candidate fixes, offline, with real GGUF weights.

Models the EXACT production chain (src/kernel/llm_engine.rs `run_int8` +
`pack_q4_row_native_from_source`, src/drivers/npu.rs
`int8_quant::quantize_symmetric_int8`):

  * weights: Q4_0 dequant -> per-ROW symmetric re-quant to int8 ±127
  * activations: per-TENSOR symmetric absmax/127, round-half-away-from-zero
  * NPU: exact int8×int8→int32 dot (board-proven path)
  * dequant: out[r] = acc[r] · a_scale · w_scale[r]

Variants:
  wideal     — weights exact, activations int8 per-tensor (isolates the
               ACTIVATION-side loss — the suspected dominant term)
  aideal     — activations exact, weights int8 per-row (isolates weights)
  base       — the shipping scheme
  clip       — activation scale from the 99.9th percentile, not absmax
  kchunk     — per-K-chunk activation scales, CPU-accumulated partials
               (the NPU task chunking already splits K per task)
  smooth.25 / smooth.50 / smooth.75
             — SmoothQuant-style static smoothing: per-channel factor
               s_j = cal_max|X_j|^α / max|W_j|^(1-α) folded into the
               weights offline; activations divided by s_j BEFORE the
               per-tensor quant. Calibration maxima come from a separate
               calibration draw (never the eval activations).
  smooth+kc  — smooth.50 combined with kchunk.

Per-tensor-kind breakdown (attn q/k/v/o, ffn gate/up/down, lm_head) so the
"keep the classifier off int8?" question is answered by data.

Usage:
  .venv/bin/python3 tools/w8a8_accuracy_sim.py [path-to-q4_0.gguf]
"""

from __future__ import annotations

import pathlib
import sys

import numpy as np

try:
    import gguf
except ImportError:
    print("FAIL: install gguf into .venv (pip install gguf)")
    sys.exit(1)

KCHUNK = 512  # matches the NPU per-task K chunking order of magnitude
TRIALS = 6
CAL_DRAWS = 16  # calibration draws for smoothing factors

# Substring -> kind label, first match wins.
KIND_PATTERNS = [
    ("attn_q", "attn_q"),
    ("attn_k", "attn_k"),
    ("attn_v", "attn_v"),
    ("attn_output", "attn_o"),
    ("ffn_gate", "ffn_gate"),
    ("ffn_up", "ffn_up"),
    ("ffn_down", "ffn_down"),
]


def pick_tensors(reader) -> list[tuple[str, str, np.ndarray]]:
    """One representative Q4_0 2-D tensor per kind (first mid-stack hit;
    lm_head by exact name)."""
    picked: dict[str, tuple[str, np.ndarray]] = {}
    for t in reader.tensors:
        if t.tensor_type != gguf.GGMLQuantizationType.Q4_0:
            continue
        shape = tuple(int(s) for s in reversed(list(t.shape)))
        if len(shape) != 2:
            continue
        if t.name == "output.weight" and "lm_head" not in picked:
            arr = gguf.dequantize(t.data, t.tensor_type).astype(np.float32)
            shape2 = tuple(int(s) for s in reversed(list(t.shape)))
            picked["lm_head"] = (t.name, arr.reshape(shape2))
            continue
        for pat, kind in KIND_PATTERNS:
            if pat in t.name and kind not in picked:
                # Prefer a mid-stack layer over layer 0 (blk.8 etc.) when
                # available; accept the first otherwise.
                arr = gguf.dequantize(t.data, t.tensor_type).astype(np.float32)
                picked[kind] = (t.name, arr.reshape(shape))
                break
    return [(kind, name, w) for kind, (name, w) in picked.items()]


def synth_activations(cols: int, rng: np.random.Generator) -> np.ndarray:
    """LLM-realistic activations: per-channel scales with a few outlier
    channels 20-50x above the rest (the documented pattern that breaks
    absmax-per-tensor quant). Channel structure is FIXED per generator
    stream so calibration and eval share the same channel statistics —
    matching how real activation outliers are stable per channel."""
    x = rng.normal(0.0, 1.0, cols) * synth_activations.chan_scale
    return x.astype(np.float32)


def make_channel_profile(cols: int, rng: np.random.Generator) -> None:
    chan_scale = np.abs(rng.normal(0.0, 1.0, cols)) + 0.1
    n_outliers = max(1, cols // 100)
    outliers = rng.choice(cols, n_outliers, replace=False)
    chan_scale[outliers] *= rng.uniform(20.0, 50.0, n_outliers)
    synth_activations.chan_scale = chan_scale


def quant_per_row_int8(w: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    max_abs = np.abs(w).max(axis=1)
    w_scale = np.where(max_abs > 0, max_abs / 127.0, 1.0).astype(np.float32)
    q = np.round(w / w_scale[:, None]).clip(-127, 127).astype(np.int32)
    return q, w_scale


def quant_act_int8(x: np.ndarray, scale: float) -> np.ndarray:
    return np.round(x / scale).clip(-127, 127).astype(np.int32)


def smoothing_factors(w: np.ndarray, cal_max: np.ndarray, alpha: float) -> np.ndarray:
    """s_j = cal_max_j^alpha / wmax_j^(1-alpha); clamped away from 0."""
    wmax = np.abs(w).max(axis=0) + 1e-8
    s = np.power(cal_max + 1e-8, alpha) / np.power(wmax, 1.0 - alpha)
    return np.clip(s, 1e-4, 1e4).astype(np.float32)


def run_variant(
    w: np.ndarray, x: np.ndarray, variant: str, cal_max: np.ndarray
) -> np.ndarray:
    rows, cols = w.shape
    if variant == "wideal":
        s = np.abs(x).max() / 127.0 or 1.0
        qx = quant_act_int8(x, s)
        return (w @ qx.astype(np.float32)) * s
    if variant == "aideal":
        qw, w_scale = quant_per_row_int8(w)
        return (qw.astype(np.float32) @ x) * w_scale

    if variant.startswith("smooth"):
        alpha = {"smooth.25": 0.25, "smooth.50": 0.5, "smooth.75": 0.75,
                 "smooth+kc": 0.5}[variant]
        s = smoothing_factors(w, cal_max, alpha)
        w_eff = w * s[None, :]     # folded into weights at stage time
        x_eff = x / s              # one per-channel multiply pre-quant
        if variant == "smooth+kc":
            return run_kchunk(w_eff, x_eff)
        qw, w_scale = quant_per_row_int8(w_eff)
        a = np.abs(x_eff).max() / 127.0 or 1.0
        qx = quant_act_int8(x_eff, a)
        return (qw @ qx).astype(np.float32) * a * w_scale

    qw, w_scale = quant_per_row_int8(w)
    if variant in ("base", "clip"):
        if variant == "base":
            s = np.abs(x).max() / 127.0
        else:
            s = np.percentile(np.abs(x), 99.9) / 127.0
        a = float(s) if s > 0 else 1.0
        qx = quant_act_int8(x, a)
        return (qw @ qx).astype(np.float32) * a * w_scale
    if variant == "kchunk":
        return run_kchunk(w, x)
    raise ValueError(variant)


def run_kchunk(w: np.ndarray, x: np.ndarray) -> np.ndarray:
    rows, cols = w.shape
    qw, w_scale = quant_per_row_int8(w)
    out = np.zeros(rows, dtype=np.float64)
    for k0 in range(0, cols, KCHUNK):
        xs = x[k0 : k0 + KCHUNK]
        s = np.abs(xs).max() / 127.0
        a = float(s) if s > 0 else 1.0
        qx = quant_act_int8(xs, a)
        out += (qw[:, k0 : k0 + KCHUNK] @ qx).astype(np.float64) * a
    return (out * w_scale).astype(np.float32)


def metrics(ref: np.ndarray, got: np.ndarray) -> np.ndarray:
    rel = float(np.linalg.norm(got - ref) / (np.linalg.norm(ref) + 1e-12))
    cos = float(np.dot(ref, got) / (np.linalg.norm(ref) * np.linalg.norm(got) + 1e-12))
    k = max(1, len(ref) // 256)
    top_ref = set(np.argsort(-np.abs(ref))[:k])
    top_got = set(np.argsort(-np.abs(got))[:k])
    agree = len(top_ref & top_got) / k
    return np.array([rel, cos, agree])


VARIANTS = [
    "wideal", "aideal", "base", "clip", "kchunk",
    "smooth.25", "smooth.50", "smooth.75", "smooth+kc",
]


def main() -> int:
    gguf_path = (
        pathlib.Path(sys.argv[1])
        if len(sys.argv) > 1
        else pathlib.Path(".state/models/qwen2.5-1.5b-instruct-q4_0.gguf")
    )
    reader = gguf.GGUFReader(str(gguf_path))
    tensors = pick_tensors(reader)
    if not tensors:
        raise SystemExit("no Q4_0 2-D tensors matched the kind patterns")
    print(f"model: {gguf_path.name}  tensors: {len(tensors)}  trials: {TRIALS}")

    for kind, name, w in tensors:
        rows, cols = w.shape
        rng = np.random.default_rng(20260822)
        make_channel_profile(cols, rng)
        # Calibration maxima from separate draws (never the eval x).
        cal = np.zeros(cols)
        for _ in range(CAL_DRAWS):
            cal = np.maximum(cal, np.abs(synth_activations(cols, rng)))
        agg = {v: np.zeros(3) for v in VARIANTS}
        for _ in range(TRIALS):
            x = synth_activations(cols, rng)
            ref = w @ x
            for v in VARIANTS:
                agg[v] += metrics(ref, run_variant(w, x, v, cal))
        print(f"\n[{kind}] {name}  ({rows}x{cols})")
        print(f"  {'variant':10s} {'rel_L2_err':>10s} {'cosine':>9s} {'topk':>6s}")
        for v in VARIANTS:
            rel, cos, agree = agg[v] / TRIALS
            print(f"  {v:10s} {rel:10.5f} {cos:9.5f} {agree:6.3f}")
    print(
        "\nReading: wideal = activation-side loss alone (the ceiling any "
        "activation fix can reach); aideal = weight-side loss alone; "
        "base-vs-smooth.* = what stage-time smoothing buys with NO "
        "hardware change; kchunk = per-chunk act scales (CPU partials)."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
