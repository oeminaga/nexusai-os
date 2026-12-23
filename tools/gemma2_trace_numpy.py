#!/usr/bin/env python3
"""Numpy reference for Gemma 2 layer-0 forward pass, reading weights
directly from the GGUF (no HF auth / no torch download).

Computes the same `[ref]` substep dumps as `gemma2_trace_reference.py`
but using only the GGUF tensors at `.state/models/gemma-2-2b-it-Q4_0.gguf`
and numpy.  Identifies which token id sits at pos=0 by reverse-matching
the kernel's `embed[0..8]` trace line.

Usage:
    python3 tools/gemma2_trace_numpy.py            # uses default trace token
    python3 tools/gemma2_trace_numpy.py --token 2  # force a specific token

Diff the printed `[ref] L0 ...` lines against the kernel `[trace] L0 ...`
captured from `make run-hvf LLM_TRACE=1`.  The first substep where the
two diverge beyond ~5e-3 relative pins the kernel bug.
"""
from __future__ import annotations
import argparse
import sys
import pathlib

import numpy as np

try:
    import gguf
except ImportError:
    print("FAIL: pip install gguf", file=sys.stderr)
    sys.exit(1)

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from pack_llm_v2 import permute_rope_rows


GGUF_PATH = pathlib.Path(__file__).resolve().parents[1] / ".state/models/gemma-2-2b-it-Q4_0.gguf"


def fmt(arr, n=8):
    flat = np.asarray(arr).flatten()[:n]
    return " ".join(f"{float(v):+.6f}" for v in flat)


def lab(name, arr, n=8):
    print(f"[ref] {name}: {fmt(arr, n)}")


def deq(t):
    """Dequantize a GGUF tensor to FP32 with the HF [out, in] layout."""
    arr = gguf.dequantize(t.data, t.tensor_type).astype(np.float32)
    target = tuple(int(s) for s in reversed(list(t.shape)))
    return arr.reshape(target)


def find_token_by_embed(reader, target_first8):
    """Identify which token id matches the first 8 embedding values."""
    embed_t = next(t for t in reader.tensors if t.name == "token_embd.weight")
    embed = deq(embed_t)
    target = np.asarray(target_first8, dtype=np.float32)
    diffs = np.linalg.norm(embed[:, :8] - target[None, :], axis=1)
    best = int(np.argmin(diffs))
    print(f"   match: token id {best}, residual={diffs[best]:.6e}", file=sys.stderr)
    return best, embed


def rmsnorm_gemma(x, w, eps=1e-6):
    """Gemma 2 variant: x = x * inv_rms * (1 + w). matches kernel."""
    ss = float(np.mean(x.astype(np.float64) ** 2))
    inv = 1.0 / np.sqrt(ss + eps)
    return (x.astype(np.float64) * inv * (1.0 + w.astype(np.float64))).astype(np.float32)


def gelu_tanh(x):
    c = np.sqrt(2.0 / np.pi)
    return 0.5 * x * (1.0 + np.tanh(c * (x + 0.044715 * x ** 3)))


def apply_softcap(x, cap):
    return cap * np.tanh(x / cap)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--token", type=int, default=None, help="Force a specific token id at pos=0")
    args = ap.parse_args()

    reader = gguf.GGUFReader(str(GGUF_PATH))
    field = lambda n: reader.fields.get(n)
    def _val(n, default=None):
        f = field(n)
        if f is None:
            return default
        return f.parts[f.data[0]].tolist()[0]

    dim = int(_val("gemma2.embedding_length"))
    layers = int(_val("gemma2.block_count"))
    heads = int(_val("gemma2.attention.head_count"))
    kv_heads = int(_val("gemma2.attention.head_count_kv"))
    head_dim = int(_val("gemma2.attention.key_length"))
    attn_softcap = float(_val("gemma2.attn_logit_softcapping"))
    final_softcap = float(_val("gemma2.final_logit_softcapping"))
    print(
        f"dim={dim} layers={layers} heads={heads} kv={kv_heads} head_dim={head_dim} "
        f"attn_softcap={attn_softcap} final_softcap={final_softcap}",
        file=sys.stderr,
    )

    # Step 1: embedding lookup ------------------------------------------------
    # Match the kernel's pos=0 trace by finding which token has the embedding
    # values shown in `[trace] embed[0..8]`.
    kernel_embed_first8 = [
        -0.000000, -0.005501, +0.022003, -0.013752,
        +0.013752, -0.008251, -0.000000, +0.005501,
    ]
    if args.token is None:
        token, embed = find_token_by_embed(reader, kernel_embed_first8)
    else:
        embed_t = next(t for t in reader.tensors if t.name == "token_embd.weight")
        embed = deq(embed_t)
        token = args.token
    x = embed[token].copy()
    lab("embed[0..8]", x)
    # Step 2: x *= sqrt(dim) --------------------------------------------------
    x = x * np.sqrt(float(dim))
    lab("embed_x_sqrt_dim[0..8]", x)

    # Step 3: layer 0 input_layernorm ----------------------------------------
    lab("L0 pre-att_rms x[0..8]", x)
    att_rms_w = deq(next(t for t in reader.tensors if t.name == "blk.0.attn_norm.weight"))
    lab("L0 att_rms_weight[0..8]", att_rms_w)
    xb = rmsnorm_gemma(x, att_rms_w)
    lab("L0 post-att_rms xb[0..8]", xb)

    # Step 4: Q/K/V projections ----------------------------------------------
    # Apply the SAME `permute_rope_rows` the packer does so the matvec
    # output ends up in the kernel's interleaved-RoPE layout; otherwise
    # `q[1]` would be NEOX position 1 in the reference but interleaved
    # position 1 (= NEOX position head_dim/2) in the kernel.
    wq = deq(next(t for t in reader.tensors if t.name == "blk.0.attn_q.weight"))
    wk = deq(next(t for t in reader.tensors if t.name == "blk.0.attn_k.weight"))
    wv = deq(next(t for t in reader.tensors if t.name == "blk.0.attn_v.weight"))
    wq = permute_rope_rows(wq, heads, head_dim)
    wk = permute_rope_rows(wk, kv_heads, head_dim)
    q = wq @ xb        # shape (q_dim,) in interleaved layout
    k = wk @ xb        # shape (kv_dim,) in interleaved layout
    v = wv @ xb        # shape (kv_dim,) — no RoPE on V so no permute
    lab("L0 wq*xb q[0..8]", q)

    # Step 5: RoPE (neox style) at pos=0 = identity --------------------------
    # We emit the post-rope values without actually applying any rotation
    # since pos=0 means cos(0)=1, sin(0)=0.
    q_rope = q.copy()
    k_rope = k.copy()
    lab("L0 post-rope q[0..8]", q_rope)
    lab("L0 post-rope k[0..8]", k_rope)

    # Step 6: attention at pos=0 — only one cached position, output = V[0] ----
    # With one position, scores are a scalar (let's compute for completeness),
    # softcap → softmax over [score] → [1.0], output = v.
    attn_out = v.copy()  # since softmax(...) = [1.0] on single element
    # But Gemma 2 has 8 q heads, 4 kv heads, head_dim=256.  The attention
    # output dim is q_dim = heads * head_dim = 2048.  For each q head we
    # use the matching kv head's v slice.  At pos=0 with only one cached
    # token, every head's attn_output equals that kv head's v values.
    # Expand v from kv layout (kv_heads, head_dim) → q layout (heads, head_dim).
    v_per_kv = v.reshape(kv_heads, head_dim)
    kv_mul = heads // kv_heads
    attn_per_head = np.repeat(v_per_kv, kv_mul, axis=0)  # (heads, head_dim)
    attn_flat = attn_per_head.reshape(heads * head_dim)
    lab("L0 attention-output xb[0..8]", attn_flat)

    # Step 7: wo projection ---------------------------------------------------
    wo = deq(next(t for t in reader.tensors if t.name == "blk.0.attn_output.weight"))
    xb2 = wo @ attn_flat
    lab("L0 wo*attout xb2[0..8]", xb2)

    # Step 8: post_attention_layernorm (Gemma 2 specific) --------------------
    post_attn_w = deq(next(t for t in reader.tensors if t.name == "blk.0.post_attention_norm.weight"))
    xb2_pn = rmsnorm_gemma(xb2, post_attn_w)
    lab("L0 post-attn_rms xb2[0..8]", xb2_pn)

    x_after_attn = x + xb2_pn
    lab("L0 post-attn-residual x[0..8]", x_after_attn)

    # Step 9: pre_feedforward_layernorm (called `ffn_norm` in GGUF for Gemma)
    ffn_w = deq(next(t for t in reader.tensors if t.name == "blk.0.ffn_norm.weight"))
    xb_ffn = rmsnorm_gemma(x_after_attn, ffn_w)
    lab("L0 post-ffn_rms xb[0..8]", xb_ffn)

    # Step 10: MLP — gate, up, gelu_tanh(gate)*up, down ---------------------
    w1 = deq(next(t for t in reader.tensors if t.name == "blk.0.ffn_gate.weight"))
    w3 = deq(next(t for t in reader.tensors if t.name == "blk.0.ffn_up.weight"))
    w2 = deq(next(t for t in reader.tensors if t.name == "blk.0.ffn_down.weight"))
    gate = w1 @ xb_ffn
    up = w3 @ xb_ffn
    act = gelu_tanh(gate) * up
    lab("L0 post-activation hb[0..8]", act)
    xb2_mlp = w2 @ act
    lab("L0 w2*hb xb2[0..8]", xb2_mlp)

    # Step 11: post_feedforward_layernorm ------------------------------------
    post_ffn_w = deq(next(t for t in reader.tensors if t.name == "blk.0.post_ffw_norm.weight"))
    xb2_mlp_pn = rmsnorm_gemma(xb2_mlp, post_ffn_w)
    lab("L0 post-ffn_rms xb2[0..8]", xb2_mlp_pn)

    x_eol = x_after_attn + xb2_mlp_pn
    lab("L0 end-of-layer x[0..8]", x_eol)


if __name__ == "__main__":
    sys.exit(main())
