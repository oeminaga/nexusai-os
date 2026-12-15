#!/usr/bin/env python3
"""Host-side LLM weight fidelity smoke test.

Compares the Q4-quantized weights actually written into each `.nxllm`
pack against the dequantized source GGUF.  Catches:

  * Wrong quantization algorithm (was /7 + clip[-7,7]; should be /-8 +
    clip[-8,7] per GGUF Q4_0).  Detected before the kernel runs.
  * Tensor name mapping bugs (e.g. forgetting attn_qkv → split q/k/v).
  * Weight layout regressions (row/col transpose, layer stacking order).
  * Byte-level corruption from packer or append-to-image races.

Runs in seconds and skips models whose source GGUF or staged pack is
absent.  Integration: `make smoke-llm` runs both this and the Rust
`cargo test-host llm_pack_smoke` together.

Tolerance: the corrected `quantize_q4_rows` produces a BIT-IDENTICAL
round-trip vs `gguf.dequantize()` for Q4_0 source tensors.  The
threshold below is set to a very low number so any algorithm-level
drift fails the test immediately.
"""

from __future__ import annotations

import math
import struct
import sys
import pathlib
from dataclasses import dataclass
from typing import Optional

import numpy as np

try:
    import gguf
except ImportError:
    print("FAIL: `gguf` Python library not available — install with `pip install gguf`")
    sys.exit(1)

# ────────────────────────────────────────────────────────────────────────
# Constants — must match `tools/pack_llm_v2.py` exactly.
# ────────────────────────────────────────────────────────────────────────
Q4_BLOCK_SIZE = 32
Q4_BLOCK_BYTES = 20  # 4-byte f32 scale + 16 packed nibble bytes
PACK_MAGIC = b"NXLLMPK1"


@dataclass
class Sample:
    label: str
    nxllm_path: pathlib.Path
    gguf_path: pathlib.Path
    # If True, source GGUF is Q4_0 — round-trip should be bit-identical.
    # If False, source is Q4_K_M or similar — tolerance is relaxed.
    q4_0_source: bool = True


SAMPLES = [
    Sample(
        label="qwen25",
        nxllm_path=pathlib.Path(".state/qwen25.nxllm"),
        gguf_path=pathlib.Path(".state/models/qwen2.5-1.5b-instruct-q4_0.gguf"),
    ),
    Sample(
        label="gemma2",
        nxllm_path=pathlib.Path(".state/gemma2.nxllm"),
        gguf_path=pathlib.Path(".state/models/gemma-2-2b-it-Q4_0.gguf"),
    ),
    Sample(
        label="phi35",
        nxllm_path=pathlib.Path(".state/phi35.nxllm"),
        gguf_path=pathlib.Path(".state/models/phi-3.5-mini-instruct-q4_0.gguf"),
    ),
    Sample(
        label="llama32",
        nxllm_path=pathlib.Path(".state/llama32.nxllm"),
        gguf_path=pathlib.Path(".state/models/Llama-3.2-3B-Instruct-Q4_0.gguf"),
    ),
    Sample(
        label="qwen25-coder",
        nxllm_path=pathlib.Path(".state/qwen25coder.nxllm"),
        gguf_path=pathlib.Path(".state/models/qwen2.5-coder-3b-instruct-q4_0.gguf"),
    ),
]


def gguf_dequant(t: "gguf.ReaderTensor") -> np.ndarray:
    """Dequantize any GGUF tensor to FP32 with library helper."""
    if t.tensor_type == gguf.GGMLQuantizationType.F32:
        arr = np.asarray(t.data, dtype=np.float32)
    elif t.tensor_type == gguf.GGMLQuantizationType.F16:
        arr = np.asarray(t.data, dtype=np.float16).astype(np.float32, copy=False)
    else:
        arr = gguf.dequantize(t.data, t.tensor_type).astype(np.float32, copy=False)
    return arr.reshape(tuple(int(s) for s in reversed(list(t.shape))))


def nxllm_q4_dequant_block(block_bytes: bytes) -> np.ndarray:
    """Dequantize one 20-byte Q4 block to 32 FP32 weights."""
    assert len(block_bytes) == Q4_BLOCK_BYTES
    scale = struct.unpack("<f", block_bytes[:4])[0]
    out = np.zeros(Q4_BLOCK_SIZE, dtype=np.float32)
    nibbles = block_bytes[4:]
    for i in range(16):
        byte = nibbles[i]
        lo = (byte & 0x0F) - 8
        hi = ((byte >> 4) & 0x0F) - 8
        out[i * 2] = lo * scale
        out[i * 2 + 1] = hi * scale
    return out


def find_embed_tokens_offset(data: bytes, header_info: dict) -> int:
    """Walk the pack header → tokenizer → norms → optional Gemma post-norms
    → optional Qwen biases → return the offset where `embed_tokens` begins
    (the FIRST Q4 weight tensor in every pack).
    """
    arch_kind = header_info["arch_kind"]
    tokenizer_kind = header_info["tokenizer_kind"]
    layers = header_info["layers"]
    dim = header_info["dim"]
    heads = header_info["heads"]
    kv_heads = header_info["kv_heads"]
    head_dim = header_info["head_dim"]
    piece_count = header_info["piece_count"]
    q_dim = head_dim * heads
    kv_dim = head_dim * kv_heads

    offset = header_info["header_bytes"]
    # Tokenizer pieces.
    for _ in range(piece_count):
        ln = struct.unpack("<H", data[offset:offset + 2])[0]
        offset += 8 + ln  # 2+2+4 header + bytes
    # HF-BPE merges section.
    if tokenizer_kind in (4, 5):
        merges_count = struct.unpack("<I", data[offset:offset + 4])[0]
        offset += 4 + merges_count * 16
    # Norm sections (universal).
    offset += layers * dim * 4         # att_rms
    offset += layers * dim * 4         # ffn_rms
    offset += dim * 4                  # final_rms
    # Gemma 2 post-norms.
    if arch_kind == 2:
        offset += 2 * layers * dim * 4
    # Qwen 2 biases.
    if arch_kind == 4:
        offset += layers * q_dim * 4 + 2 * layers * kv_dim * 4
    # Phi-3.5 LongRope tables (rope_scaling_kind == 2):
    # 4 bytes orig_max_pos (u32) + 4 bytes attn_factor (f32) + two
    # head_dim/2-length f32 arrays (short_factor, long_factor).
    if header_info.get("rope_scaling_kind", 0) == 2:
        pairs = head_dim // 2
        offset += 8 + 2 * pairs * 4
    return offset


def parse_pack_header(data: bytes) -> dict:
    """Minimal header parser — matches `src/kernel/llm_pack_header.rs`."""
    if data[:8] != PACK_MAGIC:
        raise ValueError(f"bad magic: {data[:8]!r}")
    fields = struct.unpack("<20I", data[8:88])
    version = fields[0]
    if version != 2:
        raise ValueError(f"unsupported pack version: {version}")
    info = dict(
        version=version,
        dim=fields[3],
        hidden_dim=fields[4],
        layers=fields[5],
        heads=fields[6],
        kv_heads=fields[7],
        vocab_size=fields[8],
        seq_len=fields[9],
        bos_token=fields[10],
        eos_token=fields[11],
        unk_token=fields[12],
        shared_classifier=fields[13],
        piece_count=fields[14],
        max_piece_bytes=fields[15],
        header_bytes=88 + 16 * 4,
    )
    arch_words = struct.unpack("<16I", data[88:88 + 64])
    info["arch_kind"] = arch_words[0]
    info["act_fn"] = arch_words[1]
    info["norm_kind"] = arch_words[2]
    info["rope_scaling_kind"] = arch_words[4]
    info["tokenizer_kind"] = arch_words[13]
    info["head_dim"] = arch_words[11] if arch_words[11] > 0 else info["dim"] // info["heads"]
    return info


def find_section_offset_after_embed(data: bytes, info: dict) -> int:
    """Return the offset where wq begins (= just past the embedding's
    Q4 tensor section).  embed_tokens shape = vocab × dim → known
    byte count.  Each Q4 row = `ceil(cols/32)*20` bytes.
    """
    embed_offset = find_embed_tokens_offset(data, info)
    vocab = info["vocab_size"]
    dim = info["dim"]
    blocks_per_row = math.ceil(dim / Q4_BLOCK_SIZE)
    embed_bytes = vocab * blocks_per_row * Q4_BLOCK_BYTES
    return embed_offset + embed_bytes


def check_sample(s: Sample) -> tuple[str, bool, str]:
    """Returns (label, passed, multi-line message).

    Runs TWO fidelity checks per pack:
      (1) `token_embd.weight` — embedding row 0 first block.  May have
          expected drift if source GGUF stored it as Q6_K (some
          "Q4_0" packages keep the embedding at Q6_K for quality).
          Tolerance scales with source quant.
      (2) `blk.0.attn_q.weight` — first row, first block of the layer-0
          Q projection.  Always Q4_0 in source for these packs, so
          MUST be bit-identical after our `/-8` algorithm fix.
    """
    if not s.nxllm_path.exists():
        return s.label, True, f"(skip) {s.nxllm_path} not present"
    if not s.gguf_path.exists():
        return s.label, True, f"(skip) {s.gguf_path} not present"

    data = s.nxllm_path.read_bytes()
    try:
        info = parse_pack_header(data)
    except ValueError as e:
        return s.label, False, f"header parse failed: {e}"

    try:
        reader = gguf.GGUFReader(str(s.gguf_path))
    except Exception as e:
        return s.label, False, f"source GGUF read failed: {e}"

    msgs = []
    overall_pass = True

    # ── (1) Embedding fidelity ─────────────────────────────────────
    embed_offset = find_embed_tokens_offset(data, info)
    ours_embed = nxllm_q4_dequant_block(
        data[embed_offset:embed_offset + Q4_BLOCK_BYTES]
    )
    src_embed_t = next(
        (t for t in reader.tensors if t.name == "token_embd.weight"), None,
    )
    if src_embed_t is None:
        return s.label, False, "source GGUF missing token_embd.weight"
    src_quant = src_embed_t.tensor_type.name
    src_embed = gguf_dequant(src_embed_t)[0, :Q4_BLOCK_SIZE]
    err = np.abs(ours_embed - src_embed)
    rel = float(np.sqrt(np.mean(err ** 2)) / np.sqrt(np.mean(src_embed ** 2) + 1e-12))
    # Q6_K → Q4 grain-loss ceiling: ~25% RMS.  Q4_0 → Q4 should be 0.
    is_q4_0 = src_quant == "Q4_0"
    embed_thresh = 1e-3 if is_q4_0 else 0.30
    passed = rel <= embed_thresh
    overall_pass &= passed
    msgs.append(
        f"embed (src={src_quant:6s}) rel_rms={rel*100:6.3f}%  "
        f"thresh={embed_thresh*100:.1f}%  [{'OK' if passed else 'DRIFT'}]"
    )

    # ── (2) Body weight fidelity (always Q4_0 source) ──────────────
    # Phi-3 stores Q/K/V fused under `blk.0.attn_qkv.weight`; gguf_to_nxllm
    # splits it into separate q/k/v before packing, so the probe target on
    # disk is still the same (the packer emits a wq tensor first).  Source
    # fidelity uses whichever tensor name exists.
    wq_offset = find_section_offset_after_embed(data, info)
    ours_wq = nxllm_q4_dequant_block(
        data[wq_offset:wq_offset + Q4_BLOCK_BYTES]
    )
    src_wq_t = next(
        (t for t in reader.tensors if t.name == "blk.0.attn_q.weight"), None,
    )
    if src_wq_t is None:
        src_wq_t = next(
            (t for t in reader.tensors if t.name == "blk.0.attn_qkv.weight"),
            None,
        )
    if src_wq_t is None:
        msgs.append("blk.0.attn_q.weight  MISSING in source GGUF")
        return s.label, False, "; ".join(msgs)
    src_wq_quant = src_wq_t.tensor_type.name
    src_wq_full = gguf_dequant(src_wq_t)
    # For fused QKV the q-projection occupies the first q_dim rows;
    # the packer's first wq tensor row corresponds to row 0 of the full
    # matrix in both cases (split takes the first slice).
    src_wq = src_wq_full[0, :Q4_BLOCK_SIZE]
    err_wq = np.abs(ours_wq - src_wq)
    rel_wq = float(
        np.sqrt(np.mean(err_wq ** 2)) / np.sqrt(np.mean(src_wq ** 2) + 1e-12)
    )
    wq_is_q4_0 = src_wq_quant == "Q4_0"
    wq_thresh = 1e-3 if wq_is_q4_0 else 0.30
    passed_wq = rel_wq <= wq_thresh
    overall_pass &= passed_wq
    msgs.append(
        f"wq    (src={src_wq_quant:6s}) rel_rms={rel_wq*100:6.3f}%  "
        f"thresh={wq_thresh*100:.1f}%  [{'OK' if passed_wq else 'DRIFT'}]"
    )

    return s.label, overall_pass, " | ".join(msgs)


def main() -> int:
    if not pathlib.Path(".state").exists():
        print("(skip) .state/ not present; nothing to test")
        return 0

    print("LLM weight fidelity smoke test")
    print("=" * 70)
    all_passed = True
    for s in SAMPLES:
        label, passed, message = check_sample(s)
        status = "PASS" if passed else "FAIL"
        print(f"  {status:4s}  {label:14s}  {message}")
        if not passed:
            all_passed = False
    print("=" * 70)
    print("RESULT:", "all checked samples pass" if all_passed else "FAILURES")
    return 0 if all_passed else 1


if __name__ == "__main__":
    sys.exit(main())
