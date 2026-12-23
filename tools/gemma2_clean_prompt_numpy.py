#!/usr/bin/env python3
"""Diagnostic: run Gemma-2-2B in pure numpy on a CORRECTLY-TOKENIZED
short prompt and print the top-10 next-token predictions.

If the answer is sensible (e.g. ` Prost`, ` The`, ` A`), Gemma-2-2B is
healthy and the kernel's garbage output is a kernel-specific bug.

If the answer is still punctuation/whitespace (`.`, `,`, ` to`, etc.)
the bug is shared — either model weights, our shared architecture
constants, or our shared prompt format.

Tokenizes from scratch using the GGUF piece table + scores
(SentencePiece BPE-style longest-match, matching Gemma's tokenizer).
"""
from __future__ import annotations
import sys, math, pathlib
import numpy as np

try:
    import gguf
except ImportError:
    print("pip install gguf"); sys.exit(1)

GGUF_PATH = pathlib.Path(__file__).resolve().parents[1] / ".state/models/gemma-2-2b-it-Q4_K_M.gguf"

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
QUERY_PRE_ATTN_SCALAR = 224


def deq(t):
    arr = gguf.dequantize(t.data, t.tensor_type).astype(np.float32)
    target = tuple(int(s) for s in reversed(list(t.shape)))
    return arr.reshape(target)


def rmsnorm_gemma(x, w):
    # llama.cpp's GGUF converter for Gemma 2 pre-computes (1 + w_original)
    # and stores that in the tensor (mean ≈ 1, not ≈ 0).  So we use
    # straight Llama-style RmsNorm here, not the (1 + w) form.
    rms = np.sqrt((x.astype(np.float64) ** 2).mean(axis=-1, keepdims=True) + EPS)
    return ((x.astype(np.float64) / rms) * w.astype(np.float64)).astype(np.float32)


def gelu_tanh(x):
    c = math.sqrt(2.0 / math.pi)
    return 0.5 * x * (1.0 + np.tanh(c * (x + 0.044715 * x ** 3)))


def softcap(x, cap):
    return cap * np.tanh(x / cap)


def build_tokenizer(reader):
    """Build a SentencePiece-style tokenizer from the GGUF metadata.

    Returns (encode_fn, pieces_list) where encode_fn(text) -> [token_ids].
    Uses Viterbi-style maximum-score segmentation (matching SP unigram).
    """
    tok_field = reader.fields["tokenizer.ggml.tokens"]
    pieces = [bytes(tok_field.parts[i]) for i in tok_field.data]
    score_field = reader.fields["tokenizer.ggml.scores"]
    scores = [float(np.array(score_field.parts[i])[0]) for i in score_field.data]
    type_field = reader.fields["tokenizer.ggml.token_type"]
    types = [int(np.array(type_field.parts[i])[0]) for i in type_field.data]
    # SentencePiece type codes: 1=NORMAL, 2=UNKNOWN, 3=CONTROL,
    # 4=USER_DEFINED, 5=UNUSED, 6=BYTE.  Real SP excludes BYTE-fallback
    # tokens from the Viterbi merge search; they are only used to cover
    # bytes that no other piece can encode.
    piece_to_id = {}
    piece_to_score = {}
    for i, p in enumerate(pieces):
        if types[i] == 6:
            continue  # byte fallback — not allowed in Viterbi merge loop
        # Prefer the first occurrence if duplicates somehow exist.
        if p not in piece_to_id:
            piece_to_id[p] = i
            piece_to_score[p] = scores[i]
    # Separate map for byte-fallback lookup.
    byte_fallback_id = {}
    for i, p in enumerate(pieces):
        if types[i] == 6 and len(p) == 6 and p.startswith(b"<0x") and p.endswith(b">"):
            byte_val = int(p[3:5], 16)
            byte_fallback_id[byte_val] = i

    # SP-BPE merge algorithm (matches kernel's `encode_sp_text_chunk`):
    # 1. Split input into per-char UTF-8 byte sequences (with `▁` inserted
    #    at word starts).
    # 2. Repeatedly: find the adjacent pair whose concatenation has the
    #    HIGHEST piece score; merge them.  Stop when no merge is possible.
    # 3. Emit the resulting symbols as token IDs.
    SPACE_MARKER = "▁".encode("utf-8")  # E2 96 81
    def encode(text: str) -> list[int]:
        # SP convention: split into chars; insert `▁` at start of each
        # word (run of non-whitespace).  Real spaces in `text` are dropped
        # and replaced by `▁` at the start of the next word.
        symbols: list[bytes] = []
        at_word_start = True
        for ch in text:
            if ch == " ":
                at_word_start = True
                continue
            is_newline = ch in ("\n", "\r")
            if at_word_start and not is_newline:
                symbols.append(SPACE_MARKER)
                at_word_start = False
            encoded = ch.encode("utf-8")
            if encoded in piece_to_id:
                symbols.append(encoded)
            else:
                for byte in encoded:
                    symbols.append(bytes([byte]))
            if is_newline:
                at_word_start = True
        # Greedy merge: highest-score adjacent pair each pass.
        while True:
            best_idx = -1
            best_sc = -1e30
            best_merge = b""
            for i in range(len(symbols) - 1):
                merged = symbols[i] + symbols[i + 1]
                sc = piece_to_score.get(merged)
                if sc is None:
                    continue
                if sc > best_sc:
                    best_idx = i; best_sc = sc; best_merge = merged
            if best_idx < 0:
                break
            symbols[best_idx] = best_merge
            del symbols[best_idx + 1]
        out: list[int] = []
        for sym in symbols:
            pid = piece_to_id.get(sym)
            if pid is not None:
                out.append(pid)
            else:
                # Byte-fallback per individual byte.
                for byte in sym:
                    bf = byte_fallback_id.get(byte)
                    if bf is None:
                        raise RuntimeError(f"no byte fallback for 0x{byte:02x}")
                    out.append(bf)
        return out

    return encode, pieces


def main():
    print(f"loading {GGUF_PATH}...", file=sys.stderr)
    r = gguf.GGUFReader(str(GGUF_PATH))
    tensors = {t.name: t for t in r.tensors}
    encode, pieces = build_tokenizer(r)

    BOS = 2
    START = 106     # <start_of_turn>
    END = 107       # <end_of_turn>
    NL = 108        # \n
    USER = 1645
    MODEL = 2516

    # Short, clean prompt — no system instruction, no "chat" prefix, no
    # padding instructions.  If Gemma 2B-IT works at all, this MUST give
    # a sensible top-1 next token.
    user_text = "What is prostate cancer?"
    user_tokens = encode(user_text)
    print(f"user tokens ({len(user_tokens)}): {user_tokens}", file=sys.stderr)
    print(f"  decoded:", file=sys.stderr)
    for t in user_tokens:
        print(f"    {t:6d} {pieces[t]!r}", file=sys.stderr)

    prompt_ids = [BOS, START, USER, NL] + user_tokens + [END, NL, START, MODEL, NL]
    print(f"\nfull prompt ({len(prompt_ids)} tokens): {prompt_ids}", file=sys.stderr)

    # ── Embedding lookup + scaling ─────────────────────────────────────
    embed = deq(tensors["token_embd.weight"])  # (vocab, dim)
    print(f"embed shape={embed.shape}", file=sys.stderr)

    T = len(prompt_ids)
    x = embed[prompt_ids].copy().astype(np.float32)  # (T, dim)
    x = x * math.sqrt(DIM)

    pairs = HEAD_DIM // 2
    inv_freq = np.exp(-math.log(10000.0) * np.arange(0, pairs) * 2 / HEAD_DIM).astype(np.float32)

    def rope(qk, positions):
        T_ = qk.shape[-2]
        half = HEAD_DIM // 2
        out = qk.copy()
        for t_idx, p in enumerate(positions):
            theta = p * inv_freq
            cos = np.cos(theta).astype(np.float32)
            sin = np.sin(theta).astype(np.float32)
            x1 = qk[..., t_idx, :half]
            x2 = qk[..., t_idx, half:]
            out[..., t_idx, :half] = x1 * cos - x2 * sin
            out[..., t_idx, half:] = x1 * sin + x2 * cos
        return out

    print(f"running {LAYERS}-layer forward pass on {T} tokens...", file=sys.stderr)
    def stats(name, a):
        last = a[-1]
        print(f"  {name:30s} min={last.min():+8.4f} max={last.max():+8.4f} "
              f"mean={last.mean():+7.4f} std={last.std():7.4f} norm={np.linalg.norm(last):7.4f}",
              file=sys.stderr)
    stats("embed*sqrt(d) (pre-L0)", x)
    for layer in range(LAYERS):
        print(f"layer {layer}/{LAYERS}", file=sys.stderr, end="\r", flush=True)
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

        residual = x
        x_norm = rmsnorm_gemma(x, w_attn)
        q = (x_norm @ wq.T).reshape(T, HEADS, HEAD_DIM)
        k = (x_norm @ wk.T).reshape(T, KV_HEADS, HEAD_DIM)
        v = (x_norm @ wv.T).reshape(T, KV_HEADS, HEAD_DIM)
        q = q.transpose(1, 0, 2)
        k = k.transpose(1, 0, 2)
        q = rope(q, list(range(T)))
        k = rope(k, list(range(T)))
        k_full = np.repeat(k, KV_MUL, axis=0)
        v_full = np.repeat(v.transpose(1, 0, 2), KV_MUL, axis=0)
        scaling = 1.0 / math.sqrt(QUERY_PRE_ATTN_SCALAR)
        scores = np.einsum("htd,hsd->hts", q, k_full) * scaling
        scores = softcap(scores, ATTN_SOFTCAP)
        mask = np.triu(np.full((T, T), -np.inf, dtype=np.float32), k=1)
        scores = scores + mask[None, :, :]
        scores -= scores.max(axis=-1, keepdims=True)
        probs = np.exp(scores); probs /= probs.sum(axis=-1, keepdims=True)
        out = np.einsum("hts,hsd->htd", probs, v_full)
        out = out.transpose(1, 0, 2).reshape(T, HEADS * HEAD_DIM)
        out = out @ wo.T
        out = rmsnorm_gemma(out, w_post_attn)
        x = residual + out

        residual = x
        x_norm = rmsnorm_gemma(x, w_ffn)
        gate = x_norm @ w1.T
        up = x_norm @ w3.T
        act = gelu_tanh(gate) * up
        out = act @ w2.T
        out = rmsnorm_gemma(out, w_post_ffw)
        x = residual + out
        if layer < 3 or layer >= LAYERS - 2:
            print(file=sys.stderr)
            stats(f"after L{layer}", x)

    print(file=sys.stderr)
    stats("post-L25 (pre-final-norm)", x)
    w_final = deq(tensors["output_norm.weight"])
    x_last = rmsnorm_gemma(x[-1:, :], w_final)[0]
    stats("post-final-norm", x_last[None, :])
    logits = embed @ x_last
    logits_softcap = softcap(logits, FINAL_SOFTCAP)

    print(f"\nTop-10 by raw logits (no softcap):")
    top = np.argsort(-logits)[:10]
    for tid in top:
        print(f"  {int(tid):6d} logit={logits[int(tid)]:+8.4f}  piece={pieces[int(tid)]!r}")
    print(f"\nTop-10 by softcapped logits:")
    top_sc = np.argsort(-logits_softcap)[:10]
    for tid in top_sc:
        print(f"  {int(tid):6d} sc_logit={logits_softcap[int(tid)]:+8.4f}  piece={pieces[int(tid)]!r}")


if __name__ == "__main__":
    sys.exit(main())
