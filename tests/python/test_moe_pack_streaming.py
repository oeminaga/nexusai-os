"""Byte-parity test for the streaming MoE pack builder (2026-11-06).

`pack_llm_v2.build_pack` (in-memory) and `pack_llm_v2.build_pack_moe_streaming`
(per-layer, file-streaming) MUST produce byte-identical v4 packs for the same
synthetic OLMoE-architecture model — the streaming variant exists only to cap
host RAM (the eager path froze a 6.9B-param conversion host into a forced
reboot; see the builder's docstring).  A layout drift between the two would
silently corrupt every real MoE pack, so parity is pinned here.

Host-only pytest file (see HOST_ONLY_TESTS in run_python_tests.sh).
"""

from __future__ import annotations

import io
import pathlib
import sys

import numpy as np

REPO = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tools"))

import pack_llm_v2  # noqa: E402

LAYERS, DIM, HEADS, KV_HEADS = 2, 64, 2, 2
EXPERTS, EXPERT_USED, EXPERT_HIDDEN = 8, 2, 96
VOCAB, SEQ_LEN = 128, 64


def _tiny_moe_inputs():
    rng = np.random.default_rng(42)

    def rnd(*shape):
        return rng.standard_normal(shape, dtype=np.float32) * 0.02

    def norm_w(*shape):
        return np.abs(rnd(*shape)) + 0.5

    config = {
        "hidden_size": DIM,
        "intermediate_size": EXPERT_HIDDEN,
        "num_hidden_layers": LAYERS,
        "num_attention_heads": HEADS,
        "num_key_value_heads": KV_HEADS,
        "vocab_size": VOCAB,
        "max_position_embeddings": SEQ_LEN,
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
        tensors[p + "mlp.gate.weight"] = rnd(EXPERTS, DIM)
        # Pre-stacked expert form (the GGUF path's 3-D shape).
        tensors[p + "mlp.experts.gate_proj.weight"] = rnd(EXPERTS, EXPERT_HIDDEN, DIM)
        tensors[p + "mlp.experts.down_proj.weight"] = rnd(EXPERTS, DIM, EXPERT_HIDDEN)
        tensors[p + "mlp.experts.up_proj.weight"] = rnd(EXPERTS, EXPERT_HIDDEN, DIM)

    pieces = [(0.0, bytes([i]), 0) for i in range(VOCAB)]
    pieces[0] = (0.0, b"<unk>", 1)
    pieces[1] = (0.0, b"<bos>", 1)
    pieces[2] = (0.0, b"<eos>", 1)
    return config, tensors, pieces


def test_streaming_moe_pack_matches_in_memory_byte_for_byte():
    config, tensors, pieces = _tiny_moe_inputs()

    reference = pack_llm_v2.build_pack(
        config=config,
        tensors=tensors,
        pieces=pieces,
        max_piece_len=8,
        arch="olmoe",
        tie_embeds_override="auto",
        family="olmoe-tiny-test-q4",
        bpe_merges=[],
    )

    provider_calls: list[str] = []

    def provider(name: str):
        provider_calls.append(name)
        return tensors.get(name)

    buf = io.BytesIO()
    written = pack_llm_v2.build_pack_moe_streaming(
        config=config,
        provider=provider,
        pieces=pieces,
        max_piece_len=8,
        arch="olmoe",
        family="olmoe-tiny-test-q4",
        bpe_merges=[],
        out=buf,
    )
    streamed = buf.getvalue()
    assert written == len(streamed)
    assert streamed == reference, (
        f"streaming pack diverges from in-memory pack: {len(streamed)} vs "
        f"{len(reference)} bytes"
    )
    # The streaming builder must not touch dense FFN tensors at all.
    assert not any("gate_proj.weight" in n and ".experts." not in n for n in provider_calls)


def test_streaming_moe_pack_rejects_missing_expert_tensor():
    config, tensors, pieces = _tiny_moe_inputs()
    del tensors["model.layers.1.mlp.experts.down_proj.weight"]
    buf = io.BytesIO()
    try:
        pack_llm_v2.build_pack_moe_streaming(
            config=config,
            provider=lambda name: tensors.get(name),
            pieces=pieces,
            max_piece_len=8,
            arch="olmoe",
            family="olmoe-tiny-test-q4",
            out=buf,
        )
    except SystemExit as exc:
        assert "experts.down_proj" in str(exc)
    else:
        raise AssertionError("missing expert tensor must fail the build")
