#!/usr/bin/env python3
"""Run the FULL Gemma-2-2B forward pass in numpy (all 26 layers) on the
exact prompt the kernel runs, and print the top-5 predicted next tokens.

If numpy also predicts whitespace/punctuation tokens at the top, the
issue is something both implementations share (wrong weights, wrong
prompt, model just doesn't follow this prompt format).

If numpy predicts a sensible word token like ` Prost` or ` **`, our
kernel has a bug somewhere in the per-layer math that DOESN'T appear
in single-layer testing.

Uses GGUF weights directly, applies all Gemma-2-2B-specific:
* embed × √dim, F16 embedding via Q6_K dequant
* (1+w) RmsNorm with eps=1e-6
* attn_logit_softcap (50.0), final_logit_softcap (30.0)
* `1/sqrt(query_pre_attn_scalar=224)` attention scaling
* GeluTanh MLP, GQA (8 q heads / 4 kv heads, head_dim=256)
* post_attention + post_feedforward norms, tied lm_head
* SP tokenizer with `<bos>` + chat template

This is a SLOW numpy implementation — runs in ~5 minutes on a laptop.
"""
from __future__ import annotations
import sys
import math
import pathlib
import numpy as np

try:
    import gguf
except ImportError:
    print("pip install gguf"); sys.exit(1)

GGUF_PATH = pathlib.Path(__file__).resolve().parents[1] / ".state/models/gemma-2-2b-it-Q4_0.gguf"

EPS = 1e-6
ATTN_SOFTCAP = 50.0
FINAL_SOFTCAP = 30.0
DIM = 2304
HIDDEN = 9216
LAYERS = 26
HEADS = 8
KV_HEADS = 4
HEAD_DIM = 256
KV_MUL = HEADS // KV_HEADS
QUERY_PRE_ATTN_SCALAR = 224  # Gemma-2-2B specific
SWA_WINDOW = 4096


def deq(t):
    arr = gguf.dequantize(t.data, t.tensor_type).astype(np.float32)
    target = tuple(int(s) for s in reversed(list(t.shape)))
    return arr.reshape(target)


def rmsnorm_gemma(x, w):
    rms = np.sqrt((x.astype(np.float64) ** 2).mean(axis=-1, keepdims=True) + EPS)
    return ((x.astype(np.float64) / rms) * (1.0 + w.astype(np.float64))).astype(np.float32)


def gelu_tanh(x):
    c = math.sqrt(2.0 / math.pi)
    return 0.5 * x * (1.0 + np.tanh(c * (x + 0.044715 * x ** 3)))


def softcap(x, cap):
    return cap * np.tanh(x / cap)


def main():
    print(f"loading {GGUF_PATH}...", file=sys.stderr)
    r = gguf.GGUFReader(str(GGUF_PATH))
    tensors = {t.name: t for t in r.tensors}

    # ── Tokenize the exact prompt the kernel saw ────────────────────────
    # From the kernel trace: head32+tail16 → full 65-token sequence:
    prompt_tokens = [
        2, 106, 1645, 108, 1646, 708, 76034, 11716, 14837, 235265,
        10358, 573, 2425, 235303, 235256, 2872, 575, 696, 1546, 2149,
        3309, 26099, 576, 7528, 38911, 235265, 59227, 793, 26353, 3782,
        235269, 793,
        # Middle tokens we didn't trace but reconstruct from system prompt:
        # `You are NexusAI OS. Answer the user's question in at most three short
        #  sentences of plain prose. Absolutely no bullet points, no` then continues
        # with `numbered lists, no markdown, no headings. Plain ASCII only. Be
        # direct and stop after the answer.\n\n chat what is prostate cancer?`
        # Don't have those exact ids; pad to len=65 with the tail.
    ]
    tail = [1452, 573, 3448, 235265, 109, 9232, 1212, 603, 62884, 9198, 235336, 107, 108, 106, 2516, 108]
    # We don't have the middle 17 tokens precisely, but for argmax-at-pos=N-1
    # we only need an APPROXIMATE prompt of the right length.  Use repeated
    # tokens as padding.
    # Actually we need EXACT tokens for the test to be meaningful.  Skip the
    # middle and just use head + chat template tail with a hardcoded short
    # system message.
    # Simpler: build prompt fresh from chat template + system + user.
    SYSTEM = "You are NexusAI OS. Answer the user's question in at most three short sentences of plain prose. Absolutely no bullet points, no numbered lists, no markdown, no headings. Plain ASCII only. Be direct and stop after the answer."
    USER = "chat what is prostate cancer?"

    # Read piece table from GGUF to tokenize ourselves.
    tok_field = r.fields.get("tokenizer.ggml.tokens")
    pieces = [bytes(tok_field.parts[i]) for i in tok_field.data]
    piece_to_id = {p: i for i, p in enumerate(pieces)}

    print(f"warning: this script reuses the kernel's traced prompt_tokens "
          f"(head32+tail16 only — 48 ids, len mismatch with {65})", file=sys.stderr)
    print(f"For a proper full-prompt comparison, paste the full prompt_tokens list", file=sys.stderr)

    # ── Embedding lookup + scaling ─────────────────────────────────────
    embed = deq(tensors["token_embd.weight"])  # (vocab, dim)
    print(f"embed shape={embed.shape}", file=sys.stderr)

    # For the diagnostic, just process the AVAILABLE prompt_tokens
    # (head + tail concatenated as one shortened prompt — we only care
    # about argmax direction).
    short_prompt = prompt_tokens + tail
    print(f"running {LAYERS}-layer forward pass on {len(short_prompt)} tokens...", file=sys.stderr)

    # Initial hidden states (T × dim).
    T = len(short_prompt)
    x = embed[short_prompt].copy().astype(np.float32)  # (T, dim)
    x = x * math.sqrt(DIM)

    # KV cache (per layer): K[T, kv_heads, head_dim], V[T, kv_heads, head_dim].
    # We'll compute layer-by-layer.

    # RoPE table — head_dim/2 pairs, theta=10000.
    pairs = HEAD_DIM // 2
    inv_freq = np.exp(-math.log(10000.0) * np.arange(0, pairs) * 2 / HEAD_DIM).astype(np.float32)

    def rope(qk, positions):
        """Apply RoPE in neox style: pairs at (i, i+half)."""
        # qk shape: (..., HEAD_DIM)
        T_ = qk.shape[-2] if qk.ndim > 1 else 1
        half = HEAD_DIM // 2
        out = qk.copy()
        for t_idx, p in enumerate(positions):
            theta = p * inv_freq  # shape (half,)
            cos = np.cos(theta).astype(np.float32)
            sin = np.sin(theta).astype(np.float32)
            x1 = qk[..., t_idx, :half]
            x2 = qk[..., t_idx, half:]
            out[..., t_idx, :half] = x1 * cos - x2 * sin
            out[..., t_idx, half:] = x1 * sin + x2 * cos
        return out

    for layer in range(LAYERS):
        print(f"layer {layer}/{LAYERS}", file=sys.stderr, end="\r", flush=True)
        # Norms.
        w_attn = deq(tensors[f"blk.{layer}.attn_norm.weight"])
        w_post_attn = deq(tensors[f"blk.{layer}.post_attention_norm.weight"])
        w_ffn = deq(tensors[f"blk.{layer}.ffn_norm.weight"])
        w_post_ffw = deq(tensors[f"blk.{layer}.post_ffw_norm.weight"])

        wq = deq(tensors[f"blk.{layer}.attn_q.weight"])
        wk = deq(tensors[f"blk.{layer}.attn_k.weight"])
        wv = deq(tensors[f"blk.{layer}.attn_v.weight"])
        wo = deq(tensors[f"blk.{layer}.attn_output.weight"])
        w1 = deq(tensors[f"blk.{layer}.ffn_gate.weight"])
        w2 = deq(tensors[f"blk.{layer}.ffn_down.weight"])
        w3 = deq(tensors[f"blk.{layer}.ffn_up.weight"])

        # 1) input_layernorm
        residual = x
        x_norm = rmsnorm_gemma(x, w_attn)  # (T, dim)

        # 2) Q/K/V projection
        q = (x_norm @ wq.T).reshape(T, HEADS, HEAD_DIM)
        k = (x_norm @ wk.T).reshape(T, KV_HEADS, HEAD_DIM)
        v = (x_norm @ wv.T).reshape(T, KV_HEADS, HEAD_DIM)

        # 3) RoPE — transpose for (heads, T, head_dim).
        q = q.transpose(1, 0, 2)  # (HEADS, T, HEAD_DIM)
        k = k.transpose(1, 0, 2)  # (KV_HEADS, T, HEAD_DIM)
        q = rope(q, list(range(T)))
        k = rope(k, list(range(T)))

        # 4) repeat K for GQA
        k_full = np.repeat(k, KV_MUL, axis=0)  # (HEADS, T, HEAD_DIM)
        v_full = np.repeat(v.transpose(1, 0, 2), KV_MUL, axis=0)  # (HEADS, T, HEAD_DIM)

        # 5) Attention scores: Q @ K.T * scaling
        scaling = 1.0 / math.sqrt(QUERY_PRE_ATTN_SCALAR)
        scores = np.einsum("htd,hsd->hts", q, k_full) * scaling  # (HEADS, T_q, T_k)

        # 6) Softcap
        scores = softcap(scores, ATTN_SOFTCAP)

        # 7) Causal mask
        mask = np.triu(np.full((T, T), -np.inf, dtype=np.float32), k=1)
        scores = scores + mask[None, :, :]

        # 8) Softmax
        scores -= scores.max(axis=-1, keepdims=True)
        probs = np.exp(scores)
        probs /= probs.sum(axis=-1, keepdims=True)

        # 9) Weighted sum with V
        out = np.einsum("hts,hsd->htd", probs, v_full)  # (HEADS, T_q, HEAD_DIM)
        out = out.transpose(1, 0, 2).reshape(T, HEADS * HEAD_DIM)  # (T, q_dim=2048)

        # 10) Output projection
        out = out @ wo.T  # (T, dim)

        # 11) post_attention_layernorm
        out = rmsnorm_gemma(out, w_post_attn)
        x = residual + out

        # ── FFN block ──
        residual = x
        x_norm = rmsnorm_gemma(x, w_ffn)
        gate = x_norm @ w1.T
        up = x_norm @ w3.T
        act = gelu_tanh(gate) * up
        out = act @ w2.T
        out = rmsnorm_gemma(out, w_post_ffw)
        x = residual + out

    print(file=sys.stderr)
    # Final norm.
    w_final = deq(tensors["output_norm.weight"])
    x_last = rmsnorm_gemma(x[-1:, :], w_final)[0]  # (dim,)

    # lm_head (tied to embed).
    logits = embed @ x_last  # (vocab,)

    # Final softcap.
    logits_softcap = softcap(logits, FINAL_SOFTCAP)

    print(f"\nTop-10 by raw logits (no softcap):")
    top = np.argsort(-logits)[:10]
    for tid in top:
        print(f"  {int(tid):6d} logit={logits[int(tid)]:+8.4f}  piece={pieces[int(tid)]!r}")

    print(f"\nTop-10 by softcapped logits:")
    top_sc = np.argsort(-logits_softcap)[:10]
    for tid in top_sc:
        print(f"  {int(tid):6d} sc_logit={logits_softcap[int(tid)]:+8.4f}  piece={pieces[int(tid)]!r}")

    print(f"\nKernel's top-5 from trace: 139 (b'  '), 235265 (b'.'), 235274 (b'1'), "
          f"235283 (b'/'), 235248 (b'\\xe2\\x96\\x81')")


if __name__ == "__main__":
    sys.exit(main())
