#!/usr/bin/env python3
"""Generate a tiny synthetic OLMoE (MoE) .nxllm v4 pack for QEMU integration
testing — deterministic weights from a fixed seed, NOT a usable language
model.  The point is the wire format and the kernel's MoE forward path
(router + top-k expert FFN), not text quality.

Usage:
    python3 tools/gen_tiny_moe_pack.py --out .state/tiny-olmoe.nxllm

Geometry is deliberately small but keeps every structural property the
kernel gates on: dim and per-expert hidden are 32-multiples (Q4 row-32
alignment), expert_used < expert_count, vocab > piece_count edge cases
avoided, and the GPT-NeoX tokenizer kind exercises the HF-BPE path with a
single-byte-piece vocab plus three specials (<unk>/<bos>/<eos>).
"""

from __future__ import annotations

import argparse
import pathlib
import sys

import numpy as np

_TOOLS_DIR = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(_TOOLS_DIR))
import pack_llm_v2  # noqa: E402

SEED = 42
LAYERS, DIM, HEADS, KV_HEADS = 2, 64, 2, 2
EXPERTS, EXPERT_USED, EXPERT_HIDDEN = 8, 2, 96
VOCAB, SEQ_LEN = 128, 64


def build(seq_len: int = SEQ_LEN, family: str = "olmoe-tiny-test-q4") -> bytes:
    rng = np.random.default_rng(SEED)

    def rnd(*shape):
        return rng.standard_normal(shape, dtype=np.float32) * 0.02

    def norm_w(*shape):
        # RMSNorm weights centered near 1.0 so the norm actually normalizes
        # rather than attenuating the (small) random activations to zero.
        return np.abs(rnd(*shape)) + 0.5

    config = {
        "hidden_size": DIM,
        "intermediate_size": EXPERT_HIDDEN,  # per-expert FFN width (MoE)
        "num_hidden_layers": LAYERS,
        "num_attention_heads": HEADS,
        "num_key_value_heads": KV_HEADS,
        "vocab_size": VOCAB,
        "max_position_embeddings": seq_len,
        "rope_theta": 10000.0,
        "bos_token_id": 1,
        "eos_token_id": 2,
        "unk_token_id": 0,
        "num_experts": EXPERTS,
        "num_experts_per_tok": EXPERT_USED,
        "norm_topk_prob": False,
        "architectures": ["OlmoeForCausalLM"],
    }

    tensors = {
        "model.embed_tokens.weight": rnd(VOCAB, DIM),
        "lm_head.weight": rnd(VOCAB, DIM),
        "model.norm.weight": norm_w(DIM),
    }
    for i in range(LAYERS):
        p = f"model.layers.{i}."
        tensors[p + "input_layernorm.weight"] = norm_w(DIM)
        tensors[p + "post_attention_layernorm.weight"] = norm_w(DIM)
        tensors[p + "self_attn.q_proj.weight"] = rnd(DIM, DIM)
        tensors[p + "self_attn.k_proj.weight"] = rnd(DIM, DIM)
        tensors[p + "self_attn.v_proj.weight"] = rnd(DIM, DIM)
        tensors[p + "self_attn.o_proj.weight"] = rnd(DIM, DIM)
        tensors[p + "self_attn.q_norm.weight"] = norm_w(DIM)
        tensors[p + "self_attn.k_norm.weight"] = norm_w(DIM)
        # Router: HF OlmoeSparseMoeBlock.gate — [num_experts, dim].
        tensors[p + "mlp.gate.weight"] = rnd(EXPERTS, DIM)
        for e in range(EXPERTS):
            tensors[p + f"mlp.experts.{e}.gate_proj.weight"] = rnd(EXPERT_HIDDEN, DIM)
            tensors[p + f"mlp.experts.{e}.down_proj.weight"] = rnd(DIM, EXPERT_HIDDEN)
            tensors[p + f"mlp.experts.{e}.up_proj.weight"] = rnd(EXPERT_HIDDEN, DIM)

    # Single-byte HF-BPE vocab plus the three specials the kernel's
    # encoder pre-pass longest-matches.  No merges: byte-level only.
    pieces = [(0.0, bytes([i]), 0) for i in range(VOCAB)]
    pieces[0] = (0.0, b"<unk>", 1)
    pieces[1] = (0.0, b"<bos>", 1)
    pieces[2] = (0.0, b"<eos>", 1)

    return pack_llm_v2.build_pack(
        config=config,
        tensors=tensors,
        pieces=pieces,
        max_piece_len=8,
        arch="olmoe",
        tie_embeds_override="auto",
        family=family,
        bpe_merges=[],
    )


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--out", type=pathlib.Path, required=True, help="Output .nxllm path")
    ap.add_argument(
        "--seq-len",
        type=int,
        default=SEQ_LEN,
        help=f"context length in tokens (default {SEQ_LEN}; test-edit-ai needs room for a real prompt)",
    )
    ap.add_argument(
        "--family",
        default="olmoe-tiny-test-q4",
        help="family name in the pack header (test-edit-ai tells two packs apart by it)",
    )
    args = ap.parse_args()
    pack = build(args.seq_len, args.family)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_bytes(pack)
    print(f"wrote {args.out} ({len(pack)} bytes, seed={SEED})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
