#!/usr/bin/env python3
"""Generate the 5 deterministic toy fixtures for the TOP-5 model families.

One fixture per family lives at:
    tests/fixtures/llm/<family>/model.nxllm

Every fixture is a 1-layer, dim=8, hidden=16, vocab=32, seq=16 model packed
through `tools/pack_llm_v2.py` so the on-disk ModelArch byte layout matches
exactly what the kernel decoder reads at boot. The script is **idempotent**:
running it twice produces byte-identical `model.nxllm` files because the RNG
is seeded per family (seed = family index).

Families:
    1. tinyllama  — arch=llama,  tokenizer=SpLlama1
    2. llama32    — arch=llama,  tokenizer=SpLlama1  (distinct seed)
    3. gemma2     — arch=gemma2, tokenizer=SpGemma   (softcap + SWA + tied)
    4. phi35      — arch=phi3,   tokenizer=SpLlama2  (tied)
    5. qwen25     — arch=qwen2,  tokenizer=HfBpeQwen2 (tied)

Tokenizer detail: the v2 packer's HF-BPE branch writes a stub
`vocab_count=0, merges_count=0` section regardless of the actual SP tokenizer
trained here. We therefore reuse the same trained SentencePiece tokenizer for
all five families to keep this script simple; the ModelArch.tokenizer_kind
byte is what the round-trip tests assert against, not the section payload.

For the Llama / Gemma SP variants we still need a real `tokenizer.model` so
`load_tokenizer()` succeeds and the piece-count matches `vocab_size=32`.

Usage:
    python3 tests/fixtures/llm/build_fixtures.py

The script writes fixtures in-place under `tests/fixtures/llm/<family>/` and
prints a one-line summary per family.
"""

from __future__ import annotations

import json
import pathlib
import shutil
import subprocess
import sys
import tempfile

import numpy as np
from safetensors.numpy import save_file

REPO = pathlib.Path(__file__).resolve().parents[3]
FIXTURE_DIR = pathlib.Path(__file__).resolve().parent

# Per-family configuration. The seed is the 1-based family index so each
# fixture has distinct (but reproducible) weights, including tinyllama vs
# llama32 even though they share the same architecture defaults.
FAMILIES = [
    {"name": "tinyllama", "arch": "llama",  "tie_embeds": "0", "seed": 1},
    {"name": "llama32",   "arch": "llama",  "tie_embeds": "0", "seed": 2},
    {"name": "gemma2",    "arch": "gemma2", "tie_embeds": "1", "seed": 3},
    {"name": "phi35",     "arch": "phi3",   "tie_embeds": "1", "seed": 4},
    {"name": "qwen25",    "arch": "qwen2",  "tie_embeds": "1", "seed": 5},
]

# Toy dimensions. head_dim = dim/heads = 4 must be even (RoPE pair permute).
DIM = 8
HIDDEN = 16
LAYERS = 1
HEADS = 2
KV_HEADS = 2
VOCAB = 32
SEQ = 16


def _write_synthetic_checkpoint(tmp: pathlib.Path, seed: int, tied: bool) -> None:
    """Write config.json + model.safetensors + tokenizer.model into `tmp`."""
    rng = np.random.default_rng(seed)

    cfg = {
        "hidden_size": DIM,
        "intermediate_size": HIDDEN,
        "num_hidden_layers": LAYERS,
        "num_attention_heads": HEADS,
        "num_key_value_heads": KV_HEADS,
        "vocab_size": VOCAB,
        "max_position_embeddings": SEQ,
        "rope_theta": 10000,
    }
    (tmp / "config.json").write_text(json.dumps(cfg))

    embed = rng.standard_normal((VOCAB, DIM)).astype(np.float32)
    tensors = {
        "model.embed_tokens.weight": embed,
        "model.layers.0.self_attn.q_proj.weight": rng.standard_normal((DIM, DIM)).astype(np.float32),
        "model.layers.0.self_attn.k_proj.weight": rng.standard_normal((DIM, DIM)).astype(np.float32),
        "model.layers.0.self_attn.v_proj.weight": rng.standard_normal((DIM, DIM)).astype(np.float32),
        "model.layers.0.self_attn.o_proj.weight": rng.standard_normal((DIM, DIM)).astype(np.float32),
        "model.layers.0.mlp.gate_proj.weight": rng.standard_normal((HIDDEN, DIM)).astype(np.float32),
        "model.layers.0.mlp.up_proj.weight":   rng.standard_normal((HIDDEN, DIM)).astype(np.float32),
        "model.layers.0.mlp.down_proj.weight": rng.standard_normal((DIM, HIDDEN)).astype(np.float32),
        "model.layers.0.input_layernorm.weight": np.ones(DIM, dtype=np.float32),
        "model.layers.0.post_attention_layernorm.weight": np.ones(DIM, dtype=np.float32),
        "model.norm.weight": np.ones(DIM, dtype=np.float32),
    }
    # When tied, lm_head must be byte-identical to embed; when untied, a
    # distinct random matrix.
    if tied:
        tensors["lm_head.weight"] = embed.copy()
    else:
        tensors["lm_head.weight"] = rng.standard_normal((VOCAB, DIM)).astype(np.float32)
    save_file(tensors, str(tmp / "model.safetensors"))

    # Train a tiny SentencePiece tokenizer with vocab_size=32 so the piece-count
    # assertion in `build_pack` passes for SP-family architectures. The trained
    # model is reused for HF-BPE families too — the packer just emits the
    # vocab_count=0 stub section for those.
    import sentencepiece as spm

    corpus = tmp / "corpus.txt"
    # A bit of text variety so SP can carve 32 pieces without complaint.
    corpus.write_text("hello world from nexusai os " * 16 + "abcdefghij " * 16)
    spm.SentencePieceTrainer.train(
        input=str(corpus),
        model_prefix=str(tmp / "tokenizer"),
        vocab_size=VOCAB,
        character_coverage=1.0,
        model_type="bpe",
        bos_id=1,
        eos_id=2,
        unk_id=0,
        pad_id=-1,
    )


def _pack_family(family: dict) -> None:
    name = family["name"]
    out_dir = FIXTURE_DIR / name
    out_dir.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory() as raw_tmp:
        tmp = pathlib.Path(raw_tmp)
        _write_synthetic_checkpoint(tmp, family["seed"], tied=(family["tie_embeds"] == "1"))

        pack_out = tmp / "pack"
        pack_out.mkdir()
        cmd = [
            sys.executable, str(REPO / "tools" / "pack_llm_v2.py"),
            "--config", str(tmp / "config.json"),
            "--tokenizer-model", str(tmp / "tokenizer.model"),
            "--safetensors", str(tmp / "model.safetensors"),
            "--host-out-dir", str(pack_out),
            "--edge-dir", f"/models/{name}",
            "--family", f"{name}-toy",
            "--arch", family["arch"],
            "--tie-embeds", family["tie_embeds"],
        ]
        subprocess.run(cmd, check=True, cwd=REPO, capture_output=True)

        # The packer writes manifest.000.bin (shard 0). For our toy size the
        # whole pack fits in a single shard, so manifest.000.bin == the
        # complete .nxllm bytes.
        shards = sorted(pack_out.glob("manifest.*.bin"))
        if not shards:
            raise SystemExit(f"{name}: no manifest shard produced")
        if len(shards) != 1:
            # Concatenate in order so the resulting file is still a complete
            # contiguous pack (toy size keeps this to 1 in practice).
            data = b"".join(p.read_bytes() for p in shards)
        else:
            data = shards[0].read_bytes()

        dest = out_dir / "model.nxllm"
        dest.write_bytes(data)
        print(f"  {name:<10} arch={family['arch']:<7} bytes={len(data):>6} -> {dest.relative_to(REPO)}")


def _build_llama32_gguf_fixture() -> None:
    """Optional: emit a synthetic Llama-arch GGUF at tests/fixtures/llm/llama32/model.gguf.

    Used by `tests/python/test_family_fixtures.py::test_gguf_to_nxllm_llama32_round_trip`
    to exercise the GGUF → .nxllm converter against a committed input. The
    `gguf` PyPI dependency is optional; we silently skip this fixture if it
    is not installed so the .nxllm fixtures (the primary deliverable) are
    still produced.

    The shape (DIM=16, FFN=32, LAYERS=2, HEADS=2, VOCAB=32) is intentionally
    a bit larger than the .nxllm toy fixture: the GGUF arch translator in
    `tools/gguf_to_nxllm.py` re-runs `pack_llm_v2.build_pack`, which requires
    each weight matrix to satisfy the row-32 quant block size. dim=8 leaves a
    single block per row (after padding), which works but provokes a lot of
    padding inside the quantizer. DIM=16 keeps the fixture cheap (~64 KB)
    while exercising the quantizer's non-padded path.
    """
    try:
        import gguf as gguf_lib
    except ImportError:
        print("  llama32.gguf  skipped (install 'gguf' to enable GGUF round-trip test)")
        return

    out = FIXTURE_DIR / "llama32" / "model.gguf"
    out.parent.mkdir(parents=True, exist_ok=True)

    rng = np.random.default_rng(2)  # same seed as the llama32 .nxllm fixture
    DIM_G = 16
    FFN_G = 32
    LAYERS_G = 2
    HEADS_G = 2
    KV_HEADS_G = 2
    VOCAB_G = 32

    w = gguf_lib.GGUFWriter(str(out), arch="llama")
    w.add_uint32("llama.embedding_length", DIM_G)
    w.add_uint32("llama.feed_forward_length", FFN_G)
    w.add_uint32("llama.block_count", LAYERS_G)
    w.add_uint32("llama.attention.head_count", HEADS_G)
    w.add_uint32("llama.attention.head_count_kv", KV_HEADS_G)
    w.add_uint32("llama.context_length", 16)
    w.add_float32("llama.rope.freq_base", 10000.0)

    tokens = ["<unk>", "<s>", "</s>"] + [f"tok{i:02d}" for i in range(VOCAB_G - 3)]
    w.add_tokenizer_model("llama")
    w.add_token_list(tokens)
    w.add_token_scores([0.0] * VOCAB_G)
    w.add_token_types([2, 3, 3] + [1] * (VOCAB_G - 3))
    w.add_bos_token_id(1)
    w.add_eos_token_id(2)
    w.add_unk_token_id(0)

    def _rand(shape):
        return rng.standard_normal(shape).astype(np.float32)

    w.add_tensor("token_embd.weight", _rand((VOCAB_G, DIM_G)),
                 raw_dtype=gguf_lib.GGMLQuantizationType.F32)
    w.add_tensor("output_norm.weight", np.ones(DIM_G, dtype=np.float32),
                 raw_dtype=gguf_lib.GGMLQuantizationType.F32)
    w.add_tensor("output.weight", _rand((VOCAB_G, DIM_G)),
                 raw_dtype=gguf_lib.GGMLQuantizationType.F32)
    for i in range(LAYERS_G):
        w.add_tensor(f"blk.{i}.attn_norm.weight", np.ones(DIM_G, dtype=np.float32),
                     raw_dtype=gguf_lib.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.ffn_norm.weight", np.ones(DIM_G, dtype=np.float32),
                     raw_dtype=gguf_lib.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.attn_q.weight", _rand((DIM_G, DIM_G)),
                     raw_dtype=gguf_lib.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.attn_k.weight", _rand((DIM_G, DIM_G)),
                     raw_dtype=gguf_lib.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.attn_v.weight", _rand((DIM_G, DIM_G)),
                     raw_dtype=gguf_lib.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.attn_output.weight", _rand((DIM_G, DIM_G)),
                     raw_dtype=gguf_lib.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.ffn_gate.weight", _rand((FFN_G, DIM_G)),
                     raw_dtype=gguf_lib.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.ffn_up.weight", _rand((FFN_G, DIM_G)),
                     raw_dtype=gguf_lib.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.ffn_down.weight", _rand((DIM_G, FFN_G)),
                     raw_dtype=gguf_lib.GGMLQuantizationType.F32)
    w.write_header_to_file()
    w.write_kv_data_to_file()
    w.write_tensors_to_file()
    w.close()
    print(f"  llama32.gguf  bytes={out.stat().st_size:>6} -> {out.relative_to(REPO)}")


def main() -> None:
    print("Building 5 toy fixtures for tests/fixtures/llm/")
    print("---------------------------------------------------")
    for family in FAMILIES:
        _pack_family(family)
    _build_llama32_gguf_fixture()
    print("---------------------------------------------------")
    print("Done. The packer is deterministic for fixed seeds, so re-running this")
    print("script produces byte-identical fixtures (idempotent).")


if __name__ == "__main__":
    main()
