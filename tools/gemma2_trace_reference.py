#!/usr/bin/env python3
"""Reference layer-0 trace for Gemma 2 — diffs against kernel `llm-trace`.

The kernel build with `--features llm-trace` prints lines like:
    [trace] L0 post-att_rms xb[0..8]: +0.123 -0.456 ...
for each substep of layer 0 on the first decoded token.  This script runs
the same prompt through the official HuggingFace Gemma 2 implementation
(in FP32) and prints lines with matching labels.  Pin the kernel
divergence to the first substep where the two diverge by more than the
Q4 quantization noise floor (~5e-3 rel).

Usage:
    pip install transformers accelerate sentencepiece
    huggingface-cli login   # Gemma 2 is gated; needs HF auth
    python3 tools/gemma2_trace_reference.py

Adjust MODEL_ID / PROMPT to match what you exercise in QEMU.
"""
from __future__ import annotations
import math
import sys

import torch
import torch.nn.functional as F

try:
    from transformers import AutoTokenizer, AutoModelForCausalLM
except ImportError:
    print("FAIL: pip install transformers accelerate sentencepiece", file=sys.stderr)
    sys.exit(1)


MODEL_ID = "google/gemma-2-2b-it"
# Match exactly the chat template that NexusAI's `chat` command emits for
# arch_kind=2.  See src/kernel/cli.rs `match arch_kind { 2 => ... }`.
SYSTEM = "You write small Python scripts. Output ONLY valid Python code. No markdown, no fences, no comments, no explanation. The script must be runnable as-is by the python interpreter."
USER_PROMPT = "what is the capital of france?"
PROMPT = (
    "<start_of_turn>user\n"
    f"{SYSTEM}\n\n"
    f"{USER_PROMPT}"
    "<end_of_turn>\n<start_of_turn>model\n"
)


def fmt(t: torch.Tensor, n: int = 8) -> str:
    flat = t.detach().float().flatten().cpu().tolist()[:n]
    return " ".join(f"{v:+.6f}" for v in flat)


def label(name: str, t: torch.Tensor, n: int = 8) -> None:
    print(f"[ref] {name}: {fmt(t, n)}")


def main() -> int:
    print(f"loading {MODEL_ID} in FP32 (~10 GB, may take a minute)...", file=sys.stderr)
    tok = AutoTokenizer.from_pretrained(MODEL_ID)
    model = AutoModelForCausalLM.from_pretrained(
        MODEL_ID, torch_dtype=torch.float32, attn_implementation="eager",
    ).eval()
    cfg = model.config
    print(
        f"  dim={cfg.hidden_size} hidden={cfg.intermediate_size} layers={cfg.num_hidden_layers} "
        f"heads={cfg.num_attention_heads} kv={cfg.num_key_value_heads} head_dim={cfg.head_dim} "
        f"softcaps={cfg.attn_logit_softcapping},{cfg.final_logit_softcapping}",
        file=sys.stderr,
    )

    ids = tok(PROMPT, return_tensors="pt", add_special_tokens=False).input_ids
    print(f"prompt tokens: {ids.shape[1]}", file=sys.stderr)

    embed = model.model.embed_tokens(ids)
    # Position 0 corresponds to the kernel's pos=0 trace dump.
    pos0 = 0
    label("embed[0..8]", embed[0, pos0])
    embed = embed * (cfg.hidden_size ** 0.5)
    label("embed_x_sqrt_dim[0..8]", embed[0, pos0])

    layer = model.model.layers[0]
    x = embed
    # — Pre-attention RMSNorm —
    label("L0 pre-att_rms x[0..8]", x[0, pos0])
    label("L0 att_rms_weight[0..8]", layer.input_layernorm.weight)
    xb = layer.input_layernorm(x)
    label("L0 post-att_rms xb[0..8]", xb[0, pos0])

    # — Q/K/V projections + RoPE (eager attention reference) —
    attn = layer.self_attn
    q = attn.q_proj(xb)
    k = attn.k_proj(xb)
    v = attn.v_proj(xb)
    label("L0 wq*xb q[0..8]", q[0, pos0])

    bsz, qlen, _ = q.shape
    q4 = q.view(bsz, qlen, cfg.num_attention_heads, cfg.head_dim).transpose(1, 2)
    k4 = k.view(bsz, qlen, cfg.num_key_value_heads, cfg.head_dim).transpose(1, 2)
    v4 = v.view(bsz, qlen, cfg.num_key_value_heads, cfg.head_dim).transpose(1, 2)
    position_ids = torch.arange(qlen).unsqueeze(0)
    rope = attn.rotary_emb(v4, position_ids)
    cos, sin = rope if isinstance(rope, tuple) else (rope.cos(), rope.sin())

    def rotate_half(t):
        h = t.shape[-1] // 2
        return torch.cat((-t[..., h:], t[..., :h]), dim=-1)

    cos_u = cos.unsqueeze(1)
    sin_u = sin.unsqueeze(1)
    q4r = (q4 * cos_u) + (rotate_half(q4) * sin_u)
    k4r = (k4 * cos_u) + (rotate_half(k4) * sin_u)
    label("L0 post-rope q[0..8]", q4r[0, 0, pos0])  # head 0, pos0
    label("L0 post-rope k[0..8]", k4r[0, 0, pos0])

    # — Scaled dot-product attention with softcap and causal mask —
    scaling = cfg.query_pre_attn_scalar ** -0.5
    # Expand K/V across kv_mul to match Q heads.
    kv_mul = cfg.num_attention_heads // cfg.num_key_value_heads
    k_exp = k4r.repeat_interleave(kv_mul, dim=1)
    v_exp = v4.repeat_interleave(kv_mul, dim=1)
    scores = torch.matmul(q4r, k_exp.transpose(-1, -2)) * scaling
    if cfg.attn_logit_softcapping is not None:
        scores = scores / cfg.attn_logit_softcapping
        scores = torch.tanh(scores)
        scores = scores * cfg.attn_logit_softcapping
    mask = torch.triu(torch.ones(qlen, qlen), diagonal=1).bool()
    scores = scores.masked_fill(mask, float("-inf"))
    probs = F.softmax(scores, dim=-1, dtype=torch.float32).to(q4r.dtype)
    attn_out = torch.matmul(probs, v_exp).transpose(1, 2).reshape(bsz, qlen, cfg.num_attention_heads * cfg.head_dim)
    label("L0 attention-output xb[0..8]", attn_out[0, pos0])
    wo_out = attn.o_proj(attn_out)
    label("L0 wo*attout xb2[0..8]", wo_out[0, pos0])

    # — Post-attention norm (Gemma 2 specific) —
    pa = layer.post_attention_layernorm(wo_out)
    label("L0 post-attn_rms xb2[0..8]", pa[0, pos0])
    x = x + pa
    label("L0 post-attn-residual x[0..8]", x[0, pos0])

    # — Pre-FFN RmsNorm (Gemma 2 calls it pre_feedforward_layernorm) —
    xb = layer.pre_feedforward_layernorm(x)
    label("L0 post-ffn_rms xb[0..8]", xb[0, pos0])

    # — MLP (gate, up, GeluTanh, down) —
    mlp = layer.mlp
    gate = mlp.gate_proj(xb)
    up = mlp.up_proj(xb)
    act = F.gelu(gate, approximate="tanh") * up
    label("L0 post-activation hb[0..8]", act[0, pos0])
    w2 = mlp.down_proj(act)
    label("L0 w2*hb xb2[0..8]", w2[0, pos0])

    # — Post-FFN norm + final residual —
    pf = layer.post_feedforward_layernorm(w2)
    label("L0 post-ffn_rms xb2[0..8]", pf[0, pos0])
    x = x + pf
    label("L0 end-of-layer x[0..8]", x[0, pos0])

    # Run remaining layers + final norm + lm_head to produce logits the
    # kernel's `raw-logits[0..16]` line can be diffed against.
    h = embed
    for blk in model.model.layers:
        h = blk(h, position_ids=position_ids)[0]
    h = model.model.norm(h)
    label("pre-classifier xb[0..8]", h[0, pos0])
    logits = model.lm_head(h)
    label("raw-logits[0..16]", logits[0, pos0], n=16)
    if cfg.final_logit_softcapping is not None:
        l = logits / cfg.final_logit_softcapping
        l = torch.tanh(l)
        l = l * cfg.final_logit_softcapping
        label("softcapped-logits[0..16]", l[0, pos0], n=16)
    return 0


if __name__ == "__main__":
    sys.exit(main())
