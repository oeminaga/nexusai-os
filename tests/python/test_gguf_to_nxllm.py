"""Tests for `tools/gguf_to_nxllm.py` — GGUF → canonical NexusAI .nxllm v2
converter.

Covers:
- End-to-end conversion of a synthetic (in-memory built) GGUF file
- v2 header magic + version on the output pack
- audit sidecar JSON with the source GGUF SHA-256
- `--arch` override (gguf says llama, user passes qwen2 — still emits)

These tests are host-only (they import the `gguf` PyPI library which is not
shipped to the kernel build); see `tests/python/run_python_tests.sh`'s
HOST_ONLY_TESTS array.
"""

from __future__ import annotations

import hashlib
import json
import pathlib
import struct
import subprocess
import sys

import pytest

REPO = pathlib.Path(__file__).resolve().parents[2]


def _build_synthetic_gguf(path: pathlib.Path) -> None:
    """Build a minimal but architecturally valid llama-arch GGUF file.

    Layout:
    - 2 layers, hidden_size=64, ffn=128, 4 heads (head_dim=16), 4 kv_heads,
      vocab=32 — matches the synthetic fixture in test_pack_llm_v2.py so the
      downstream packer accepts it without special-casing.
    - All tensors stored as F32 to avoid quantization round-trip issues in the
      smoke test (the converter dequantizes any input quant; F32 just keeps
      the assertion surface simpler).
    """
    gguf = pytest.importorskip("gguf")
    import numpy as np

    rng = np.random.default_rng(42)
    DIM = 64
    FFN = 128
    LAYERS = 2
    HEADS = 4
    KV_HEADS = 4
    VOCAB = 32

    w = gguf.GGUFWriter(str(path), arch="llama")
    w.add_uint32("llama.embedding_length", DIM)
    w.add_uint32("llama.feed_forward_length", FFN)
    w.add_uint32("llama.block_count", LAYERS)
    w.add_uint32("llama.attention.head_count", HEADS)
    w.add_uint32("llama.attention.head_count_kv", KV_HEADS)
    w.add_uint32("llama.context_length", 16)
    w.add_float32("llama.rope.freq_base", 10000.0)

    # Tokenizer block. We emit 32 tokens (matches VOCAB above).
    tokens = ["<unk>", "<s>", "</s>"] + [f"tok{i:02d}" for i in range(29)]
    w.add_tokenizer_model("llama")
    w.add_token_list(tokens)
    w.add_token_scores([0.0] * VOCAB)
    w.add_token_types([2, 3, 3] + [1] * 29)
    w.add_bos_token_id(1)
    w.add_eos_token_id(2)
    w.add_unk_token_id(0)

    def _rand(shape):
        return rng.standard_normal(shape).astype(np.float32)

    # Top-level
    w.add_tensor("token_embd.weight", _rand((VOCAB, DIM)),
                 raw_dtype=gguf.GGMLQuantizationType.F32)
    w.add_tensor("output_norm.weight", np.ones(DIM, dtype=np.float32),
                 raw_dtype=gguf.GGMLQuantizationType.F32)
    w.add_tensor("output.weight", _rand((VOCAB, DIM)),
                 raw_dtype=gguf.GGMLQuantizationType.F32)

    # Per-block
    for i in range(LAYERS):
        w.add_tensor(f"blk.{i}.attn_norm.weight", np.ones(DIM, dtype=np.float32),
                     raw_dtype=gguf.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.ffn_norm.weight", np.ones(DIM, dtype=np.float32),
                     raw_dtype=gguf.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.attn_q.weight", _rand((DIM, DIM)),
                     raw_dtype=gguf.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.attn_k.weight", _rand((DIM, DIM)),
                     raw_dtype=gguf.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.attn_v.weight", _rand((DIM, DIM)),
                     raw_dtype=gguf.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.attn_output.weight", _rand((DIM, DIM)),
                     raw_dtype=gguf.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.ffn_gate.weight", _rand((FFN, DIM)),
                     raw_dtype=gguf.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.ffn_up.weight", _rand((FFN, DIM)),
                     raw_dtype=gguf.GGMLQuantizationType.F32)
        w.add_tensor(f"blk.{i}.ffn_down.weight", _rand((DIM, FFN)),
                     raw_dtype=gguf.GGMLQuantizationType.F32)

    w.write_header_to_file()
    w.write_kv_data_to_file()
    w.write_tensors_to_file()
    w.close()


def _run_converter(*extra_args, **kwargs):
    """Invoke gguf_to_nxllm.py as a subprocess and return CompletedProcess."""
    cmd = [sys.executable, str(REPO / "tools" / "gguf_to_nxllm.py"), *extra_args]
    return subprocess.run(cmd, capture_output=True, text=True, cwd=REPO, **kwargs)


# Known failure, tracked (2026-10-01, CI final review I6): the packers write
# pack v3 since 2026-08-23 (MODEL CARD name section) but this test still
# expects v2. strict=True: when the test is fixed it XPASSes and fails, so
# this marker must be removed then. Owner: AI tooling (BOARD/PYGUI handoff).
@pytest.mark.xfail(strict=True, reason="converter writes pack v3; test expects v2 (owner: AI tooling)")
def test_gguf_to_nxllm_smoke(tmp_path):
    """Round-trip: synthetic GGUF in → .nxllm v2 out + audit sidecar."""
    pytest.importorskip("gguf")
    src = tmp_path / "in.gguf"
    _build_synthetic_gguf(src)

    out = tmp_path / "edge.nxllm"
    result = _run_converter(
        str(src), "--arch", "llama", "--out", str(out),
        # Force untied so the fixture's random `output.weight` is accepted
        # (default tie_embeds=0 for llama already, but be explicit).
        "--tie-embeds", "0",
    )
    assert result.returncode == 0, (
        f"converter failed:\nstdout={result.stdout!r}\nstderr={result.stderr!r}"
    )
    assert out.exists()
    data = out.read_bytes()
    # NXLLMPK1 magic + version=2 in the header.
    assert data[:8] == b"NXLLMPK1"
    version = struct.unpack("<I", data[8:12])[0]
    assert version == 2, f"expected pack v2, got v{version}"

    # Audit sidecar exists and matches the GGUF SHA-256.
    audit_path = out.with_suffix(out.suffix + ".audit.json")
    assert audit_path.exists()
    audit = json.loads(audit_path.read_text())
    expected_sha = hashlib.sha256(src.read_bytes()).hexdigest()
    assert audit["source_gguf_sha256"] == expected_sha
    assert audit["arch"] == "llama"
    assert audit["pack_bytes"] == len(data)
    assert audit["tool_version"].startswith("gguf_to_nxllm.py/")


def test_gguf_to_nxllm_rejects_unsupported_arch(tmp_path):
    """A GGUF declaring `general.architecture=mamba` (or any non-TOP-5 arch)
    is rejected with a clear error rather than silently emitting nonsense."""
    pytest.importorskip("gguf")
    import gguf as gguf_lib
    import numpy as np

    src = tmp_path / "mamba.gguf"
    w = gguf_lib.GGUFWriter(str(src), arch="mamba")
    w.add_uint32("mamba.embedding_length", 8)
    w.add_tokenizer_model("llama")
    w.add_token_list(["a", "b"])
    w.add_token_scores([0.0, 0.0])
    w.add_token_types([1, 1])
    w.add_tensor("token_embd.weight", np.zeros((2, 8), dtype=np.float32),
                 raw_dtype=gguf_lib.GGMLQuantizationType.F32)
    w.write_header_to_file()
    w.write_kv_data_to_file()
    w.write_tensors_to_file()
    w.close()

    out = tmp_path / "out.nxllm"
    # No --arch override; the converter must reject before it gets to the
    # tensor-mapping step.
    result = _run_converter(str(src), "--out", str(out))
    assert result.returncode != 0
    assert "mamba" in result.stderr or "TOP-5" in result.stderr or "allowlist" in result.stderr
    assert not out.exists()
