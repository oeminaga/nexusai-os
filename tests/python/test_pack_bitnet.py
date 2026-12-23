"""Ternary (BitNet b1.58) packing in `tools/pack_llm_v2.py`: the T2 row
format, the Hugging Face weight unpacking, the tokenizer.json reader and a
whole tiny pack through the command line."""

import json
import os
import pathlib
import struct
import subprocess
import sys

import numpy as np
import pytest
from safetensors.numpy import save_file

REPO = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tools"))
import pack_llm_v2 as pack  # noqa: E402

FIXTURES = REPO / "tests" / "fixtures" / "ternary"


def _hf_pack(weights: np.ndarray) -> np.ndarray:
    """-1/0/+1 [out, in] -> the U8 [out/4, in] Hugging Face stores, written
    from its definition (row i * out/4 + r is bits 2i of byte row r)."""
    out, cols = weights.shape
    packed = np.zeros((out // 4, cols), dtype=np.uint8)
    for row in range(out):
        packed[row % (out // 4)] |= (weights[row] + 1).astype(np.uint8) << (2 * (row // (out // 4)))
    return packed


def _golden():
    rng = np.random.default_rng(1581)
    weights = rng.integers(-1, 2, size=(3, 192)).astype(np.int8)
    weights[1] = 0
    x = rng.standard_normal(192).astype(np.float32)
    x[7] = 6.5  # one dominant activation, as real layers have
    return weights, np.array([1.25, 0.5, 3.0], dtype=np.float32), x


def test_fixtures_match_the_packer():
    """The committed kernel fixtures ARE this packer's output (regenerate
    with NEXUSAI_WRITE_TERNARY_FIXTURES=1 when the format changes on purpose)."""
    weights, scales, x = _golden()
    buf = b"".join(
        pack.quantize_t2_rows(weights[r : r + 1] + 1, float(scales[r])) for r in range(3)
    )
    deq = pack.dequantize_t2_rows(buf, 3, 192)
    assert np.array_equal(deq, weights * scales[:, None])
    # transformers ActQuant: one scale per vector, round half to even.
    a_scale = np.float32(127) / np.abs(x).max()
    q = np.clip(np.rint(x * a_scale), -128, 127)
    out = (deq.astype(np.float64) @ (q.astype(np.float64) / np.float64(a_scale))).astype(np.float32)
    want = {
        "golden_rows.t2": buf,
        "golden_input.f32le": x.astype("<f4").tobytes(),
        "golden_input_q.i8": q.astype(np.int8).tobytes(),
        "golden_dequant.f32le": deq.astype("<f4").tobytes(),
        "golden_out.f32le": out.astype("<f4").tobytes(),
    }
    if os.environ.get("NEXUSAI_WRITE_TERNARY_FIXTURES") == "1":
        FIXTURES.mkdir(parents=True, exist_ok=True)
        for name, data in want.items():
            (FIXTURES / name).write_bytes(data)
    for name, data in want.items():
        assert (FIXTURES / name).read_bytes() == data, name


def test_row_layout_and_refusals():
    codes = np.ones((1, 64), dtype=np.uint8)
    codes[0, 17] = 2  # plane 1, byte 1
    row = pack.quantize_t2_rows(codes, 2.0)
    assert len(row) == 20 and struct.unpack("<f", row[:4])[0] == 2.0
    assert row[4] == 0b01010101 and row[5] == 0b01011001
    with pytest.raises(ValueError, match="multiple of 64"):
        pack.quantize_t2_rows(np.ones((1, 96), dtype=np.uint8), 1.0)
    with pytest.raises(ValueError, match="not a ternary weight"):
        pack.quantize_t2_rows(np.full((1, 64), 3, dtype=np.uint8), 1.0)
    for scale in (0.0, -1.0, float("nan"), float("inf")):
        with pytest.raises(ValueError, match="scale"):
            pack.quantize_t2_rows(codes, scale)


def test_unpack_matches_the_hugging_face_layout():
    weights = np.random.default_rng(3).integers(-1, 2, size=(16, 64))
    assert np.array_equal(pack.unpack_bitnet_codes(_hf_pack(weights)), weights + 1)
    with pytest.raises(SystemExit, match="packed U8"):
        pack.unpack_bitnet_codes(np.zeros((4, 64), dtype=np.float32))


def _tokenizer(path: pathlib.Path, **changes) -> None:
    model = {"type": "BPE", "vocab": {"a": 0, "b": 1, "ab": 2, "Ġ": 3}, "merges": ["a b"]}
    model.update(changes)
    path.write_text(json.dumps({"model": model, "added_tokens": [{"id": 5, "content": "<|eot_id|>"}]}))


def test_tokenizer_json(tmp_path):
    path = tmp_path / "tokenizer.json"
    for merges in (["a b"], [["a", "b"]]):
        _tokenizer(path, merges=merges)
        pieces, longest, got = pack.load_tokenizer_json(path, 8)
        assert got == [(0, 1, 2, 0)]
        assert [p[1] for p in pieces[:6]] == [b"a", b"b", b"ab", "Ġ".encode(), b"", b"<|eot_id|>"]
        assert [p[2] for p in pieces] == [0, 0, 0, 0, 1, 1, 1, 1]
        assert longest == len(b"<|eot_id|>")
    for changes, message in (
        ({"merges": ["a z"]}, "unknown piece"),
        ({"type": "Unigram"}, "need BPE"),
        ({"vocab": {"a": 9}}, "outside vocab_size"),
    ):
        _tokenizer(path, **changes)
        with pytest.raises(SystemExit, match=message):
            pack.load_tokenizer_json(path, 8)


DIM, HIDDEN, LAYERS, HEADS, KV, VOCAB = 64, 128, 2, 4, 2, 8


def _checkpoint(tmp: pathlib.Path, linear_class: str = "autobitlinear"):
    (tmp / "config.json").write_text(json.dumps({
        "architectures": ["BitNetForCausalLM"], "hidden_size": DIM, "intermediate_size": HIDDEN,
        "num_hidden_layers": LAYERS, "num_attention_heads": HEADS, "num_key_value_heads": KV,
        "vocab_size": VOCAB, "max_position_embeddings": 32, "rope_theta": 500000.0,
        "quantization_config": {"linear_class": linear_class},
    }))
    _tokenizer(tmp / "tokenizer.json")
    rng = np.random.default_rng(0)
    head = DIM // HEADS
    shapes = {
        "self_attn.q_proj": (DIM, DIM), "self_attn.k_proj": (KV * head, DIM),
        "self_attn.v_proj": (KV * head, DIM), "self_attn.o_proj": (DIM, DIM),
        "mlp.gate_proj": (HIDDEN, DIM), "mlp.down_proj": (DIM, HIDDEN), "mlp.up_proj": (HIDDEN, DIM),
    }
    tensors, weights = {}, {}
    def f32(name, *shape):
        tensors[name] = rng.standard_normal(shape).astype(np.float32)
    f32("model.embed_tokens.weight", VOCAB, DIM)
    f32("model.norm.weight", DIM)
    for i in range(LAYERS):
        base = f"model.layers.{i}."
        for norm, width in (("input_layernorm", DIM), ("post_attention_layernorm", DIM),
                            ("self_attn.attn_sub_norm", DIM), ("mlp.ffn_sub_norm", HIDDEN)):
            f32(f"{base}{norm}.weight", width)
        for n, (proj, shape) in enumerate(shapes.items()):
            w = rng.integers(-1, 2, size=shape)
            scale = np.float32(0.25 * (1 + n + 10 * i))
            tensors[f"{base}{proj}.weight"] = _hf_pack(w)
            tensors[f"{base}{proj}.weight_scale"] = np.array([scale], dtype=np.float32)
            weights[i, proj] = w * scale
    save_file(tensors, str(tmp / "model.safetensors"))
    return tensors, weights


def _run(tmp: pathlib.Path, *extra: str):
    return subprocess.run([
        sys.executable, str(REPO / "tools" / "pack_llm_v2.py"),
        "--config", str(tmp / "config.json"), "--tokenizer-json", str(tmp / "tokenizer.json"),
        "--safetensors", str(tmp / "model.safetensors"), "--flat-out", str(tmp / "out.nxllm"),
        "--family", "tiny-bitnet", *extra,
    ], cwd=REPO, capture_output=True, text=True)


def test_whole_pack_round_trips(tmp_path):
    tensors, weights = _checkpoint(tmp_path)
    done = _run(tmp_path)
    assert done.returncode == 0, done.stderr
    raw = (tmp_path / "out.nxllm").read_bytes()
    assert struct.unpack("<20I", raw[8:88])[2] == pack.QUANT_DENSE_T2 == 5
    arch = struct.unpack("<16I", raw[88:152])
    assert arch[:2] == (8, 3) and arch[15] == 2  # BitNet, Relu2, Q8 embedding

    # Read the weight sections back from the END of the file, in the order
    # the kernel's `parse_pack` takes them.
    order = [("self_attn.q_proj", DIM), ("self_attn.k_proj", DIM), ("self_attn.v_proj", DIM),
             ("self_attn.o_proj", DIM), ("mlp.gate_proj", DIM), ("mlp.down_proj", HIDDEN),
             ("mlp.up_proj", DIM)]
    sizes = [sum(weights[i, p].shape[0] for i in range(LAYERS)) * (4 + c // 4) for p, c in order]
    offset = len(raw) - sum(sizes)
    body = offset
    head = DIM // HEADS
    for (proj, cols), size in zip(order, sizes):
        want = []
        for i in range(LAYERS):
            w = weights[i, proj]
            heads = {"self_attn.q_proj": HEADS, "self_attn.k_proj": KV}.get(proj)
            want.append(pack.permute_rope_rows(w, heads, head) if heads else w)
        want = np.concatenate(want)
        got = pack.dequantize_t2_rows(raw[offset : offset + size], len(want), cols)
        assert np.array_equal(got, want.astype(np.float32)), proj
        offset += size

    # Before them: Q8 embedding, before that the two sub-norm sections.
    embed = VOCAB * (DIM + 4 * DIM // 32)
    ffn = 4 * LAYERS * HIDDEN
    end = body - embed
    for name, width, start in (("mlp.ffn_sub_norm", HIDDEN, end - ffn),
                               ("self_attn.attn_sub_norm", DIM, end - ffn - 4 * LAYERS * DIM)):
        got = np.frombuffer(raw, "<f4", LAYERS * width, start)
        want = np.concatenate([tensors[f"model.layers.{i}.{name}.weight"] for i in range(LAYERS)])
        assert np.array_equal(got, want), name


def test_wrong_combinations_are_refused(tmp_path):
    _checkpoint(tmp_path)
    for args in (("--dense-quant", "q4_0"), ("--arch", "llama", "--dense-quant", "t2")):
        done = _run(tmp_path, *args)
        assert done.returncode != 0 and "bitnet <=> t2" in done.stderr, done.stderr
    # The dividing "bitlinear" checkpoints would decode to garbage.
    _checkpoint(tmp_path, linear_class="bitlinear")
    done = _run(tmp_path)
    assert done.returncode != 0 and "linear_class" in done.stderr
