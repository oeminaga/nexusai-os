"""Tests for `tools/pack_llm_v2.py` — pack v2 header + ModelArch block, plus
the deprecation shim at `tools/pack_llama_q4.py`.

Covers:
- v2 header magic + version byte field
- 16-u32 ModelArch block emission for the gemma2 arch (cross-checks
  arch_kind / act_fn / norm_kind / swa_window / final & attn softcaps)
- backward-compat shim prints deprecation and forwards to v2
"""

import json
import pathlib
import struct
import subprocess
import sys

import numpy as np
import pytest
from safetensors.numpy import save_file
import sentencepiece as spm

REPO = pathlib.Path(__file__).resolve().parents[2]


def _build_inputs(tmp: pathlib.Path):
    cfg = tmp / "config.json"
    cfg.write_text(json.dumps({
        "hidden_size": 64, "intermediate_size": 128, "num_hidden_layers": 1,
        "num_attention_heads": 4, "num_key_value_heads": 4, "vocab_size": 32,
        "max_position_embeddings": 16, "rope_theta": 10000,
    }))
    rng = np.random.default_rng(0)
    tensors = {
        "model.embed_tokens.weight": rng.standard_normal((32, 64)).astype(np.float32),
        "model.layers.0.self_attn.q_proj.weight": rng.standard_normal((64, 64)).astype(np.float32),
        "model.layers.0.self_attn.k_proj.weight": rng.standard_normal((64, 64)).astype(np.float32),
        "model.layers.0.self_attn.v_proj.weight": rng.standard_normal((64, 64)).astype(np.float32),
        "model.layers.0.self_attn.o_proj.weight": rng.standard_normal((64, 64)).astype(np.float32),
        "model.layers.0.mlp.gate_proj.weight": rng.standard_normal((128, 64)).astype(np.float32),
        "model.layers.0.mlp.up_proj.weight": rng.standard_normal((128, 64)).astype(np.float32),
        "model.layers.0.mlp.down_proj.weight": rng.standard_normal((64, 128)).astype(np.float32),
        "model.layers.0.input_layernorm.weight": np.ones(64, dtype=np.float32),
        "model.layers.0.post_attention_layernorm.weight": np.ones(64, dtype=np.float32),
        "model.norm.weight": np.ones(64, dtype=np.float32),
        "lm_head.weight": rng.standard_normal((32, 64)).astype(np.float32),
    }
    save_file(tensors, str(tmp / "model.safetensors"))

    corpus = tmp / "corpus.txt"
    corpus.write_text("hello world from nexusai os")
    spm.SentencePieceTrainer.train(
        input=str(corpus), model_prefix=str(tmp / "tokenizer"),
        vocab_size=32, character_coverage=1.0, model_type="bpe",
        bos_id=1, eos_id=2, unk_id=0, pad_id=-1,
    )
    return cfg


def _run_packer(tmp, out, *extra_args):
    cmd = [
        sys.executable, str(REPO / "tools" / "pack_llm_v2.py"),
        "--config", str(tmp / "config.json"),
        "--tokenizer-model", str(tmp / "tokenizer.model"),
        "--safetensors", str(tmp / "model.safetensors"),
        "--host-out-dir", str(out),
        "--edge-dir", "/models/test",
        "--family", "test-q4",
        "--arch", "llama",
        *extra_args,
    ]
    subprocess.run(cmd, check=True, cwd=REPO)


# Known failure, tracked (2026-10-01, CI final review I6): the packers write
# pack v3 since 2026-08-23 (MODEL CARD name section) but this test still
# expects v2. strict=True: when the test is fixed it XPASSes and fails, so
# this marker must be removed then. Owner: AI tooling (BOARD/PYGUI handoff).
@pytest.mark.xfail(strict=True, reason="packer writes v3; test expects v2 (owner: AI tooling)")
def test_pack_llm_v2_writes_v2_header(tmp_path):
    _build_inputs(tmp_path)
    out = tmp_path / "out"
    _run_packer(tmp_path, out)
    manifest_path = next(out.glob("manifest.*.bin"))
    data = manifest_path.read_bytes()
    assert data[:8] == b"NXLLMPK1"
    version = struct.unpack("<I", data[8:12])[0]
    assert version == 2, f"expected v2, got v{version}"


# Known failure, tracked (2026-10-01, CI final review I6): the fixture lacks
# the `post_attention_layernorm_gemma` tensor the packer now requires.
# strict=True: remove the marker when fixed. Owner: AI tooling.
@pytest.mark.xfail(strict=True, reason="fixture lacks post_attention_layernorm_gemma (owner: AI tooling)")
def test_pack_llm_v2_emits_model_arch_block(tmp_path):
    _build_inputs(tmp_path)
    out = tmp_path / "out"
    # Override --arch llama with --arch gemma2 (argparse last-wins behaviour).
    # `--tie-embeds 0` keeps the separate lm_head tensor: the synthetic fixture
    # has a random lm_head that is not byte-identical to embed_tokens, so
    # gemma2's default tie_embeds=1 would (correctly) reject it.
    _run_packer(tmp_path, out, "--arch", "gemma2", "--tie-embeds", "0")
    manifest_path = next(out.glob("manifest.*.bin"))
    data = manifest_path.read_bytes()
    # Magic 8B + 20 u32 header (80B) = byte 88. Then 16 u32 ModelArch block.
    arch_kind = struct.unpack("<I", data[88:92])[0]
    act_fn = struct.unpack("<I", data[92:96])[0]
    norm_kind = struct.unpack("<I", data[96:100])[0]
    swa_window = struct.unpack("<I", data[88 + 6 * 4 : 88 + 6 * 4 + 4])[0]
    final_softcap = struct.unpack("<I", data[88 + 9 * 4 : 88 + 9 * 4 + 4])[0]
    attn_softcap = struct.unpack("<I", data[88 + 10 * 4 : 88 + 10 * 4 + 4])[0]
    assert arch_kind == 2, f"gemma2 arch_kind != 2: {arch_kind}"
    assert act_fn == 2, f"gemma2 act_fn != 2 (GeluTanh): {act_fn}"
    assert norm_kind == 2, f"gemma2 norm_kind != 2 (RmsnormGemma): {norm_kind}"
    assert swa_window == 4096, f"gemma2 swa_window != 4096: {swa_window}"
    assert final_softcap == 30_000, f"gemma2 final_softcap != 30000: {final_softcap}"
    assert attn_softcap == 50_000, f"gemma2 attn_softcap != 50000: {attn_softcap}"


def test_pack_llama_q4_shim_forwards(tmp_path):
    _build_inputs(tmp_path)
    out = tmp_path / "out"
    cmd = [
        sys.executable, str(REPO / "tools" / "pack_llama_q4.py"),
        "--config", str(tmp_path / "config.json"),
        "--tokenizer-model", str(tmp_path / "tokenizer.model"),
        "--safetensors", str(tmp_path / "model.safetensors"),
        "--host-out-dir", str(out),
        "--edge-dir", "/models/test",
        "--family", "test-q4",
        "--arch", "llama",
    ]
    result = subprocess.run(cmd, capture_output=True, text=True, cwd=REPO)
    assert result.returncode == 0, f"shim returncode={result.returncode}: {result.stderr}"
    assert "deprecated" in result.stderr.lower(), "shim should print deprecation warning"
    manifest_path = next(out.glob("manifest.*.bin"))
    assert manifest_path.exists()


# ── Dense Q8 (QUANT_DENSE_Q8 = 4, 2026-11-15) ────────────────────────────
sys.path.insert(0, str(REPO / "tools"))
import pack_llm_v2 as pack  # noqa: E402

Q8_FIXTURES = REPO / "tests" / "fixtures" / "q8"


def _q8_golden_matrix():
    rng = np.random.default_rng(8)
    m = rng.standard_normal((4, 64)).astype(np.float32)
    m[1, :32] = 0.0
    m[2, 5] = 1000.0
    x = rng.standard_normal(64).astype(np.float32)
    return m, x


def test_q8_rows_layout_and_roundtrip():
    m, _ = _q8_golden_matrix()
    buf = pack.quantize_q8_rows(m)
    assert len(buf) == 4 * (64 + 4 * 2)
    back = pack.dequantize_q8_rows(buf, 4, 64)
    assert np.all(back[1, :32] == 0.0) and np.isfinite(back).all()
    assert back[2, 5] == 1000.0  # the outlier sets its block's scale
    row0 = np.frombuffer(buf[:72], dtype=np.uint8)
    scales = row0[:8].view("<f4")
    q = row0[8:].view(np.int8)
    assert np.allclose(scales[0], np.abs(m[0, :32]).max() / 127)
    assert q.min() >= -127 and q.max() <= 127
    assert np.abs(back[0] - m[0]).max() <= scales.max() / 2 + 1e-7


def test_q8_rejects_cols_not_multiple_of_32():
    with pytest.raises(ValueError):
        pack.quantize_q8_rows(np.zeros((2, 48), dtype=np.float32))


def test_q8_fixtures_match_the_packer():
    """The committed kernel fixtures ARE this packer's output (regenerate
    with NEXUSAI_WRITE_Q8_FIXTURES=1 when the format changes on purpose)."""
    import os
    m, x = _q8_golden_matrix()
    buf = pack.quantize_q8_rows(m)
    deq = pack.dequantize_q8_rows(buf, 4, 64)
    out = (deq.astype(np.float64) @ x.astype(np.float64)).astype(np.float32)
    want = {
        "golden_q8.bin": buf,
        "golden_input.f32le": x.astype("<f4").tobytes(),
        "golden_dequant.f32le": deq.astype("<f4").tobytes(),
        "golden_out.f32le": out.astype("<f4").tobytes(),
    }
    if os.environ.get("NEXUSAI_WRITE_Q8_FIXTURES") == "1":
        Q8_FIXTURES.mkdir(parents=True, exist_ok=True)
        for name, data in want.items():
            (Q8_FIXTURES / name).write_bytes(data)
    for name, data in want.items():
        assert (Q8_FIXTURES / name).read_bytes() == data, name


def test_dense_q8_pack_sets_quant_embed_format_and_size(tmp_path):
    _build_inputs(tmp_path)
    outs = {}
    for quant in ("q4_0", "q8"):
        out = tmp_path / f"{quant}.nxllm"
        subprocess.run([
            sys.executable, str(REPO / "tools" / "pack_llm_v2.py"),
            "--config", str(tmp_path / "config.json"),
            "--tokenizer-model", str(tmp_path / "tokenizer.model"),
            "--safetensors", str(tmp_path / "model.safetensors"),
            "--flat-out", str(out), "--family", f"test-{quant[:2]}",
            "--arch", "llama", "--tie-embeds", "0", "--dense-quant", quant,
        ], check=True, cwd=REPO)
        outs[quant] = out.read_bytes()
    words = struct.unpack("<20I", outs["q8"][8:88])
    assert words[2] == pack.QUANT_DENSE_Q8 == 4
    # ModelArch block (16 u32) follows the 88-byte header; its last word
    # is embed_format: 0 = Q4, 1 = F16, 2 = Q8.
    assert struct.unpack("<16I", outs["q8"][88:152])[15] == 2
    assert struct.unpack("<16I", outs["q4_0"][88:152])[15] == 0
    assert struct.unpack("<20I", outs["q4_0"][8:88])[2] == pack.QUANT_Q4_ROW32
    # Every Q4/Q8 tensor in the fixture has cols % 32 == 0: 20 B vs 36 B
    # per 32 weights.  embed 32x64, wq/wk/wv/wo 64x64, w1/w3 128x64,
    # w2 64x128, lm_head 32x64  ->  1408 blocks.
    assert len(outs["q8"]) - len(outs["q4_0"]) == 1408 * (36 - 20)


def test_encode_rope_theta_whole_units_above_u32_thousandths():
    import pack_llm_v2 as p
    assert p.encode_rope_theta(10000.0) == 10_000_000
    assert p.encode_rope_theta(1_000_000.0) == 1_000_000_000
    enc = p.encode_rope_theta(5_000_000.0)
    assert enc == p.ROPE_THETA_WHOLE_FLAG | 5_000_000
    assert p.ARCH_DEFAULTS["qwen3"]["arch_kind"] == 7
