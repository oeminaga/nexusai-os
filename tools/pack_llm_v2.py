#!/usr/bin/env python3
"""Pack a small LLM checkpoint into NexusAI's sharded Q4 runtime format (pack v2).

This tool emits the NXLLMPK1 pack v2 wire format consumed by `parse_pack_header`
in `src/kernel/llm_pack_header.rs`. The pack v2 header is the legacy 88-byte
v1 header followed by a 16x u32 `ModelArch` block (see
`src/kernel/llm_model_arch.rs`), giving per-architecture dispatch information
(activation, normalisation, RoPE scaling, sliding-window attention pattern,
tokenizer kind, tied-embed flag, softcaps, head_dim).

The packer supports four architectures (--arch): llama, gemma2, phi3, qwen2,
auto-detected from `config.json`'s `architectures` field when omitted.

Tokenizer section:
- SentencePiece families (SpLlama1/SpLlama2/SpGemma): emit the existing piece
  table (length, score, raw bytes per piece) — unchanged from pack v1.
- HuggingFace BPE families (HfBpeLlama3/HfBpeQwen2): emit a stub
  `vocab_count=0, merges_count=0` placeholder. The full BPE schema lands in a
  follow-up task together with the kernel-side reader (`encode_hf_bpe`
  currently operates on empty `bpe_vocab` / `bpe_merges` populated by
  `parse_pack`, which is also a stub today). This keeps the wire format
  reserved.

Dependencies:
  pip install numpy safetensors sentencepiece
"""

from __future__ import annotations

import argparse
import json
import math
import pathlib
import struct
import sys
import zlib
from typing import Iterable, Optional

import numpy as np

try:
    from safetensors import safe_open  # noqa: F401  # availability check only
except ImportError as exc:  # pragma: no cover - host environment dependent
    raise SystemExit("missing dependency: pip install safetensors") from exc

# sentencepiece is only required by `load_tokenizer()` (CLI path). Callers that
# already have a (score, bytes) piece list — e.g. `gguf_to_nxllm.py` reading the
# pieces straight from a GGUF metadata block — should not need sentencepiece
# installed to invoke `build_pack(...)`. We therefore import it lazily inside
# `load_tokenizer()` rather than at module-import time.


# Manual safetensors reader: handles BF16 (which numpy 2.x cannot represent)
# by zero-extending the 16-bit value into the high half of a float32 word.
# This is exact: bf16 is the truncation of f32 to its top 16 bits, so the
# inverse — putting the bf16 bits back into the top half with zeros below —
# reconstructs the original f32 value exactly.
_SAFETENSORS_DTYPES = {
    "F32":  ("<f4", 4),
    "F16":  ("<f2", 2),
    "BF16": (None,  2),  # custom path
    "I8":   ("<i1", 1),
    "U8":   ("<u1", 1),
    "I32":  ("<i4", 4),
    "I64":  ("<i8", 8),
}


def load_safetensors(path: str, raw_u8: bool = False) -> dict[str, np.ndarray]:
    """Read every tensor as f32.  `raw_u8` leaves U8 tensors as bytes: in a
    ternary checkpoint they are packed 2-bit codes, not numbers."""
    with open(path, "rb") as handle:
        header_len = struct.unpack("<Q", handle.read(8))[0]
        header_json = handle.read(header_len).decode("utf-8")
        body_offset = 8 + header_len
        meta = json.loads(header_json)

        out: dict[str, np.ndarray] = {}
        for key, entry in meta.items():
            if key == "__metadata__":
                continue
            dtype_str = entry["dtype"]
            shape = tuple(entry["shape"])
            data_offsets = entry["data_offsets"]
            byte_len = data_offsets[1] - data_offsets[0]
            handle.seek(body_offset + data_offsets[0])
            raw = handle.read(byte_len)

            if dtype_str not in _SAFETENSORS_DTYPES:
                raise SystemExit(f"unsupported tensor dtype: {dtype_str} for key {key}")
            np_dtype, _elem_bytes = _SAFETENSORS_DTYPES[dtype_str]

            if dtype_str == "BF16":
                u16 = np.frombuffer(raw, dtype="<u2")
                f32_bits = u16.astype(np.uint32) << 16
                arr = f32_bits.view(np.float32).reshape(shape)
            elif raw_u8 and dtype_str == "U8":
                arr = np.frombuffer(raw, dtype=np.uint8).reshape(shape)
            else:
                arr = np.frombuffer(raw, dtype=np_dtype).reshape(shape).astype(np.float32, copy=False)

            out[key] = arr
    return out


PACK_MAGIC = b"NXLLMPK1"
# v3 (2026-08-23): appends a MODEL CARD name section immediately after the
# ModelArch block — u32 name_len + UTF-8 name bytes (<= 64, zero-padded to a
# 4-byte boundary).  The kernel reads the family label from here instead of
# a hardcoded dims->name table, and verifies it against model_card_hash
# (which has always been crc32(name)).
# v4 (2026-11-06): a 16-byte MoE block ([expert_count u32][expert_used u32]
# [flags u32][reserved u32]) follows the model-card name section.  flags bit
# 0 = norm_topk_prob.  Emitted for every MoE pack (expert_count > 0); dense
# packs stay v3.  Kernel: `src/kernel/llm_pack_header.rs::MoeHeader`.
PACK_VERSION = 3
PACK_VERSION_V4 = 4
MODEL_CARD_NAME_MAX = 64
ARCH_LLAMA = 1  # legacy `arch_id` u32 — always 1; v2 uses ModelArch.arch_kind instead.
QUANT_Q4_ROW32 = 1
# Dense Q8 (2026-11-15): every dense body tensor (wq/wk/wv/wo/w1/w2/w3,
# untied classifier) and, unless F16 was asked for, the embedding, are
# 8-bit with one f32 scale per 32-weight block.  Row layout:
#   [f32 LE scale x cols/32][int8 x cols]   (36 bytes per 32 weights)
# Kernel: `TensorFormat::Q8_0`, `src/kernel/llm_q8.rs`.  Dense packs only.
QUANT_DENSE_Q8 = 4
Q8_BLOCK_SIZE = 32
# Dense ternary (2026-12-23): body tensors are -1/0/+1 rows, 2 bits a weight,
# with ONE f32 scale per row; embedding as in a Q8 pack.  Only for models
# trained ternary (BitNet b1.58).  Row layout:
#   [f32 LE scale][codes x cols/4 bytes],  w = scale * (code - 1)
# 64 weights share 16 code bytes: weight i is in byte i % 16 at bits
# 2 * (i // 16).  Kernel: `TensorFormat::T2`, `src/kernel/llm_ternary.rs`.
QUANT_DENSE_T2 = 5
T2_GROUP = 64
Q4_BLOCK_SIZE = 32
# Per-block on-disk size: 4-byte f32 scale prefix + 16 packed-nibble bytes.
Q4_BLOCK_BYTES_OUT = 4 + Q4_BLOCK_SIZE // 2
DEFAULT_FAMILY = "tinystories-llama-15m-q4"
DEFAULT_SHARD_SIZE = 32 * 1024
MAX_PARAMS_DEFAULT = 2_000_000_000  # accommodates TinyLlama-1.1B-Chat (~1.1B params)


# Per-architecture defaults for the v2 ModelArch block. Mirrors the values
# `parse_pack_header` and `ModelArch::default_v1` expect — see
# `src/kernel/llm_model_arch.rs` for the canonical definitions of each enum.
#
# Fields not present here (rope_theta_x1000, head_dim, model_card_hash,
# vocab_size, tie_embeds) are derived per-checkpoint from config.json /
# tensor shapes / the family name.
ARCH_DEFAULTS: dict[str, dict[str, int]] = {
    "llama": {
        "arch_kind": 1,          # ArchKind::Llama
        "act_fn": 1,             # ActFn::Silu
        "norm_kind": 1,          # NormKind::Rmsnorm
        "rope_scaling_kind": 0,  # RopeScalingKind::None
        "rope_scaling_factor_x1000": 0,
        "swa_window": 0,
        "swa_pattern": 0,
        "final_logit_softcap_x1000": 0,
        "attn_logit_softcap_x1000": 0,
        "tokenizer_kind": 1,     # TokenizerKind::SpLlama1
        "default_tie_embeds": 0, # Llama / TinyLlama keep a separate lm_head
    },
    "gemma2": {
        "arch_kind": 2,          # ArchKind::Gemma2
        "act_fn": 2,             # ActFn::GeluTanh
        "norm_kind": 2,          # NormKind::RmsnormGemma
        "rope_scaling_kind": 0,
        "rope_scaling_factor_x1000": 0,
        "swa_window": 4096,
        "swa_pattern": 0xAAAAAAAA,  # interleaved local/global per Gemma 2 paper
        "final_logit_softcap_x1000": 30_000,
        "attn_logit_softcap_x1000": 50_000,
        "tokenizer_kind": 3,     # TokenizerKind::SpGemma
        "default_tie_embeds": 1,
    },
    "phi3": {
        "arch_kind": 3,          # ArchKind::Phi3
        "act_fn": 1,             # ActFn::Silu
        "norm_kind": 1,          # NormKind::Rmsnorm
        "rope_scaling_kind": 2,  # RopeScalingKind::LongRope
        "rope_scaling_factor_x1000": 0,
        "swa_window": 0,
        "swa_pattern": 0,
        "final_logit_softcap_x1000": 0,
        "attn_logit_softcap_x1000": 0,
        "tokenizer_kind": 2,     # TokenizerKind::SpLlama2
        "default_tie_embeds": 1, # Phi-3.5 ties embeddings
    },
    "qwen2": {
        "arch_kind": 4,          # ArchKind::Qwen2
        "act_fn": 1,             # ActFn::Silu
        "norm_kind": 1,          # NormKind::Rmsnorm
        "rope_scaling_kind": 0,
        "rope_scaling_factor_x1000": 0,
        "swa_window": 0,
        "swa_pattern": 0,
        "final_logit_softcap_x1000": 0,
        "attn_logit_softcap_x1000": 0,
        "tokenizer_kind": 5,     # TokenizerKind::HfBpeQwen2
        "default_tie_embeds": 1, # Qwen 2.5 1.5B ties embeddings
    },
    # Qwen 3 dense (Qwen3-4B-Instruct-2507 and siblings, 2026-12-19).  The
    # Qwen 2 block with: NO q/k/v biases; a per-head QK RmsNorm (head_dim
    # weights per layer, plain multiplier) packed in the Gemma 3 `qk_norm`
    # section; head_dim * heads != hidden_size on the 4B (32 x 128 = 4096 vs
    # 2560); rope_theta 5,000,000 (see `encode_rope_theta`).  Same byte-level
    # BPE as Qwen 2, tied embeddings on the 4B.
    "qwen3": {
        "arch_kind": 7,          # ArchKind::Qwen3
        "act_fn": 1,             # ActFn::Silu
        "norm_kind": 1,          # NormKind::Rmsnorm
        "rope_scaling_kind": 0,
        "rope_scaling_factor_x1000": 0,
        "swa_window": 0,
        "swa_pattern": 0,
        "final_logit_softcap_x1000": 0,
        "attn_logit_softcap_x1000": 0,
        "tokenizer_kind": 5,     # TokenizerKind::HfBpeQwen2
        "default_tie_embeds": 1,
    },
    # Gemma 3 / MedGemma 4B (text-only).  Differences from Gemma 2:
    # * SWA pattern period 6 (5 local + 1 global), not 2.  Bits = 1
    #   for sliding-window layers; 0xDF6DB6DB encodes the canonical
    #   pattern (...10110110110110110, every 6th bit cleared = global).
    # * Sliding window = 1024 tokens (vs 4096 in Gemma 2).
    # * Dual RoPE theta: `rope_theta_x1000` holds the LOCAL theta (10k);
    #   the kernel substitutes 1M (= 1_000_000_000 / 1000) for global
    #   layers identified by swa_pattern bit == 0.
    # * QK-RmsNorm: extra per-layer norms applied to Q and K projections
    #   before RoPE.  Packed as a new section after final_rms (see
    #   `build_pack` for layout).  This is the key Gemma 3 stabiliser
    #   that lets it dispense with attn_logit_softcap.
    # * No attn_logit_softcap (set to 0); final_logit_softcap also 0 on
    #   the 4B/1B variants (some larger Gemma 3 sizes use 30; override
    #   in the GGUF metadata read).
    # * Tokenizer is the new Gemma 3 SP (256k vocab) — reuse SpGemma
    #   kind; piece bytes differ but the encoder logic is the same.
    "gemma3": {
        "arch_kind": 5,          # ArchKind::Gemma3
        "act_fn": 2,             # ActFn::GeluTanh
        "norm_kind": 2,          # NormKind::RmsnormGemma
        "rope_scaling_kind": 0,
        "rope_scaling_factor_x1000": 0,
        "swa_window": 1024,
        "swa_pattern": 0xDF6DB6DB,  # 5 local + 1 global, period 6
        "final_logit_softcap_x1000": 0,
        "attn_logit_softcap_x1000": 0,
        "tokenizer_kind": 3,     # TokenizerKind::SpGemma
        "default_tie_embeds": 1,
    },
    # OLMoE (allenai/OLMoE-1B-7B-0924): Mixtral-style block-sparse MoE.
    # Every FFN is a softmax router (dim → num_experts) plus per-expert
    # SwiGLU, top `num_experts_per_tok` per token.  Full-dim QK-RmsNorm on
    # the whole Q/K projection (NOT Gemma 3's per-head norm).  GPT-NeoX
    # byte-level BPE tokenizer.  Untied embeddings.  Requires pack v4.
    "olmoe": {
        "arch_kind": 6,          # ArchKind::Olmoe
        "act_fn": 1,             # ActFn::Silu
        "norm_kind": 1,          # NormKind::Rmsnorm
        "rope_scaling_kind": 0,
        "rope_scaling_factor_x1000": 0,
        "swa_window": 0,
        "swa_pattern": 0,
        "final_logit_softcap_x1000": 0,
        "attn_logit_softcap_x1000": 0,
        "tokenizer_kind": 6,     # TokenizerKind::HfBpeGptNeox
        "default_tie_embeds": 0,
    },
}

# BitNet b1.58 2B4T (2026-12-23): the Llama block with ternary body weights,
# squared-ReLU FFN gate, and two extra norms (`attn_sub_norm` before o_proj,
# `ffn_sub_norm` before down_proj) packed after final_rms.  Llama 3 BPE.
ARCH_DEFAULTS["bitnet"] = {
    **ARCH_DEFAULTS["llama"],
    "arch_kind": 8,          # ArchKind::BitNet
    "act_fn": 3,             # ActFn::Relu2
    "tokenizer_kind": 4,     # TokenizerKind::HfBpeLlama3
    "default_tie_embeds": 1,
}

# Map HuggingFace `architectures[]` strings → our short `--arch` value.
HF_ARCH_TO_SHORT: dict[str, str] = {
    "LlamaForCausalLM": "llama",
    "Gemma2ForCausalLM": "gemma2",
    "Gemma3ForCausalLM": "gemma3",
    "Gemma3ForConditionalGeneration": "gemma3",  # MedGemma 4B text component
    "Phi3ForCausalLM": "phi3",
    "Qwen2ForCausalLM": "qwen2",
    "Qwen3ForCausalLM": "qwen3",
    "OlmoeForCausalLM": "olmoe",
    "BitNetForCausalLM": "bitnet",
}

# SentencePiece tokenizer kinds (SpLlama1=1, SpLlama2=2, SpGemma=3) take the
# legacy piece-table path; HfBpe* (4=Llama3, 5=Qwen2, 6=GptNeox) append the
# merges block after the piece table.
SP_TOKENIZER_KINDS = {1, 2, 3}


# `rope_theta_x1000` is a u32 of thousandths, so it tops out near 4.29
# million.  Qwen 3 uses 5,000,000.  Above the range the value is written in
# WHOLE units with the top bit set (`ROPE_THETA_WHOLE_FLAG` in
# `src/kernel/llm_model_arch.rs`); everything that fitted before keeps its
# old encoding, so existing packs stay byte-identical.
ROPE_THETA_WHOLE_FLAG = 0x8000_0000


def encode_rope_theta(rope_theta: float) -> int:
    x1000 = int(round(rope_theta * 1000))
    if x1000 < ROPE_THETA_WHOLE_FLAG:
        return x1000
    whole = int(round(rope_theta))
    if whole != rope_theta or whole >= ROPE_THETA_WHOLE_FLAG:
        raise SystemExit(f"rope_theta {rope_theta} cannot be encoded")
    return ROPE_THETA_WHOLE_FLAG | whole


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", required=True, type=pathlib.Path, help="Hugging Face config.json path")
    tokenizer = parser.add_mutually_exclusive_group(required=True)
    tokenizer.add_argument("--tokenizer-model", type=pathlib.Path, help="SentencePiece tokenizer.model path")
    tokenizer.add_argument("--tokenizer-json", type=pathlib.Path, help="Hugging Face byte-level-BPE tokenizer.json path")
    parser.add_argument("--safetensors", required=True, type=pathlib.Path, help="Single safetensors checkpoint file")
    parser.add_argument("--host-out-dir", type=pathlib.Path, help="Host directory to write manifest and shards (mutually exclusive with --flat-out)")
    parser.add_argument("--edge-dir", help="Absolute OS path where manifest and shards will live, e.g. /models/tinystories15m (sharded mode only)")
    parser.add_argument("--manifest-name", default="manifest.nxllm", help="Manifest file name inside the output directory (sharded mode only)")
    parser.add_argument("--family", default=DEFAULT_FAMILY, help="Family string written into the manifest / flat-pack header")
    parser.add_argument("--shard-size", type=int, default=DEFAULT_SHARD_SIZE, help="Max bytes per shard file (sharded mode only)")
    parser.add_argument("--max-params", type=int, default=MAX_PARAMS_DEFAULT, help="Reject checkpoints larger than this many parameters")
    parser.add_argument("--flat-out", type=pathlib.Path, help="Write a single contiguous NXLLMPK1 pack to this file (no sharding, no manifest). Use for raw-disk-blob deployment that bypasses the on-OS filesystem.")
    parser.add_argument(
        "--arch",
        choices=sorted(ARCH_DEFAULTS.keys()),
        default=None,
        help="Model architecture family. If omitted, auto-detected from config.json's `architectures` field.",
    )
    parser.add_argument(
        "--tie-embeds",
        choices=("auto", "0", "1"),
        default="auto",
        help="Override tied-embedding behaviour. 'auto' (default) uses the arch's default; '1' forces tied (verifies lm_head==embed_tokens, omits classifier); '0' forces untied (keeps a separate lm_head tensor).",
    )
    parser.add_argument(
        "--dense-quant",
        choices=("q4_0", "q8", "t2"),
        default=None,
        help="Dense body-tensor quantization (default: t2 for bitnet, else q4_0). 't2' keeps a natively ternary checkpoint ternary (QUANT_DENSE_T2). 'q8' writes the 8-bit dense format (QUANT_DENSE_Q8); dense models only.",
    )
    args = parser.parse_args()
    if args.flat_out is None and (args.host_out_dir is None or args.edge_dir is None):
        parser.error("either --flat-out PATH, or both --host-out-dir and --edge-dir, must be provided")
    return args


def detect_arch(config: dict, explicit: Optional[str]) -> str:
    """Resolve the architecture short-name from --arch or config.json."""
    if explicit is not None:
        return explicit
    architectures = config.get("architectures")
    if isinstance(architectures, list) and architectures:
        hf_name = architectures[0]
        short = HF_ARCH_TO_SHORT.get(hf_name)
        if short is not None:
            return short
        raise SystemExit(
            f"config.json `architectures[0]` = {hf_name!r} is not auto-detectable; pass --arch explicitly"
        )
    raise SystemExit(
        "no --arch supplied and config.json has no `architectures` field; pass --arch explicitly"
    )


def read_json(path: pathlib.Path) -> dict:
    with path.open("r", encoding="utf-8") as handle:
        return json.load(handle)


def require_tensor(tensors: dict[str, np.ndarray], name: str) -> np.ndarray:
    try:
        return np.asarray(tensors[name], dtype=np.float32)
    except KeyError as exc:
        raise SystemExit(f"missing tensor: {name}") from exc


def stack_layer_tensors(tensors: dict[str, np.ndarray], template: str, count: int) -> np.ndarray:
    rows = [require_tensor(tensors, template.format(index=index)) for index in range(count)]
    return np.concatenate(rows, axis=0)


def _permute_rope_rows(matrix: np.ndarray, n_heads: int, model_dim: int) -> np.ndarray:
    """Deprecated stub kept so that an import or tooling reference does not
    fail. Use ``permute_rope_rows`` instead.
    """
    return matrix


def permute_rope_rows(matrix: np.ndarray, n_heads_per_layer: int, head_dim: int) -> np.ndarray:
    rows, cols = matrix.shape
    block = n_heads_per_layer * head_dim
    if rows % block != 0:
        raise SystemExit(
            f"permute_rope_rows: rows={rows} not divisible by n_heads*head_dim={block}"
        )
    layers = rows // block
    half = head_dim // 2
    reshaped = matrix.reshape(layers, n_heads_per_layer, head_dim, cols)
    permuted = np.empty_like(reshaped)
    # interleaved[2i]   = neox[i]
    # interleaved[2i+1] = neox[i + half]
    permuted[:, :, 0::2, :] = reshaped[:, :, :half, :]
    permuted[:, :, 1::2, :] = reshaped[:, :, half:, :]
    return permuted.reshape(rows, cols)


def encode_f32_array(values: np.ndarray) -> bytes:
    return np.asarray(values, dtype="<f4").tobytes(order="C")


def quantize_q8_rows(matrix: np.ndarray, name: Optional[str] = None) -> bytes:
    """Quantize a 2D weight matrix to the dense Q8 row format.

    llama.cpp Q8_0 numerics: per 32-weight block `scale = max|w| / 127`,
    `q = clamp(rint(w / scale), -127, 127)` (rint = round-half-even); an
    all-zero block stores scale 0.0 and zeros.  Row layout is scales first,
    then the row's int8 values contiguously, so the kernel's SDOT kernel
    streams one int8 run per row and NPU staging is a per-row rescale.
    """
    matrix = np.asarray(matrix, dtype=np.float32)
    if matrix.ndim != 2:
        raise ValueError(f"expected 2D weight matrix, got shape {matrix.shape}")
    rows, cols = matrix.shape
    if cols == 0 or cols % Q8_BLOCK_SIZE != 0:
        raise ValueError(
            f"Q8 needs cols to be a non-zero multiple of {Q8_BLOCK_SIZE}, got {cols}"
            + (f" ({name})" if name else "")
        )
    blocks = cols // Q8_BLOCK_SIZE
    row_bytes = cols + 4 * blocks
    out = np.empty((rows, row_bytes), dtype=np.uint8)
    # ~256 MiB of f32 scratch per chunk.
    chunk_rows = max(1, (64 * 1024 * 1024) // max(cols, 1))
    for r0 in range(0, rows, chunk_rows):
        blk = matrix[r0 : r0 + chunk_rows].reshape(-1, blocks, Q8_BLOCK_SIZE)
        scale = (np.abs(blk).max(axis=2) / np.float32(127.0)).astype(np.float32)
        inv = np.divide(
            np.float32(1.0), scale, out=np.zeros_like(scale), where=scale != 0
        )
        q = np.clip(np.rint(blk * inv[:, :, None]), -127, 127).astype(np.int8)
        n = blk.shape[0]
        out[r0 : r0 + n, : 4 * blocks] = scale.astype("<f4").view(np.uint8).reshape(n, 4 * blocks)
        out[r0 : r0 + n, 4 * blocks :] = q.reshape(n, cols).view(np.uint8)
    return out.tobytes(order="C")


def unpack_bitnet_codes(packed: np.ndarray) -> np.ndarray:
    """Hugging Face packed BitLinear weight (U8 [out/4, in]) -> codes
    (weight + 1, in {0, 1, 2}) of shape [out, in].

    Reference: `transformers/integrations/bitnet.py::unpack_weights` - two
    bits per weight, output row `i * out/4 + r` at bits `2 * i` of byte row r.
    """
    packed = np.asarray(packed)
    if packed.dtype != np.uint8 or packed.ndim != 2:
        raise SystemExit(
            f"expected a packed U8 [out/4, in] ternary weight, got {packed.dtype} {packed.shape}"
        )
    return np.concatenate([(packed >> (2 * i)) & 3 for i in range(4)], axis=0)


def quantize_t2_rows(codes: np.ndarray, scale: float, name: Optional[str] = None) -> bytes:
    """Pack ternary codes (weight + 1) into T2 rows that share one scale.

    Lossless: the model is already ternary, nothing is rounded here.
    """
    label = f" ({name})" if name else ""
    codes = np.asarray(codes, dtype=np.uint8)
    if codes.ndim != 2:
        raise ValueError(f"expected 2D code matrix, got shape {codes.shape}{label}")
    rows, cols = codes.shape
    if cols == 0 or cols % T2_GROUP != 0:
        raise ValueError(f"T2 needs cols to be a non-zero multiple of {T2_GROUP}, got {cols}{label}")
    if codes.max(initial=0) > 2:
        raise ValueError(f"not a ternary weight: code 3 present{label}")
    if not np.isfinite(scale) or scale <= 0:
        raise ValueError(f"bad ternary weight scale {scale}{label}")
    planes = codes.reshape(rows, cols // T2_GROUP, 4, 16)
    packed = planes[:, :, 0] | planes[:, :, 1] << 2 | planes[:, :, 2] << 4 | planes[:, :, 3] << 6
    out = np.empty((rows, 4 + cols // 4), dtype=np.uint8)
    out[:, :4] = np.frombuffer(np.float32(scale).astype("<f4").tobytes(), dtype=np.uint8)
    out[:, 4:] = packed.reshape(rows, cols // 4)
    return out.tobytes(order="C")


def dequantize_t2_rows(buf: bytes, rows: int, cols: int) -> np.ndarray:
    """Reference decoder for `quantize_t2_rows` (tests + kernel fixtures)."""
    raw = np.frombuffer(buf, dtype=np.uint8).reshape(rows, 4 + cols // 4)
    scale = raw[:, :4].copy().view("<f4")
    body = raw[:, 4:].reshape(rows, cols // T2_GROUP, 1, 16)
    shifts = np.array([0, 2, 4, 6], dtype=np.uint8).reshape(1, 1, 4, 1)
    codes = ((body >> shifts) & 3).reshape(rows, cols)
    return (codes.astype(np.float32) - 1.0) * scale


def dequantize_q8_rows(buf: bytes, rows: int, cols: int) -> np.ndarray:
    """Reference decoder for `quantize_q8_rows` (tests + kernel fixtures)."""
    blocks = cols // Q8_BLOCK_SIZE
    row_bytes = cols + 4 * blocks
    raw = np.frombuffer(buf, dtype=np.uint8, count=rows * row_bytes).reshape(rows, row_bytes)
    scale = np.ascontiguousarray(raw[:, : 4 * blocks]).view("<f4").reshape(rows, blocks)
    q = np.ascontiguousarray(raw[:, 4 * blocks :]).view(np.int8).reshape(rows, blocks, Q8_BLOCK_SIZE)
    return (q.astype(np.float32) * scale[:, :, None]).reshape(rows, cols)


def quantize_q4_rows(matrix: np.ndarray, name: Optional[str] = None) -> bytes:
    """Quantize a 2D weight matrix to Q4 row-32 wire format using the
    GGUF Q4_0 algorithm.

    Block layout (20 bytes / 32 weights):
        [f32 scale (4 LE bytes)] [16 packed bytes, lo nibble first]

    Algorithm: llama.cpp `make_qx_quants(nmax=8, rmse_type=1)`.  Per
    block:
      1. Pick reference scale d0 = max_signed / -8 (signed: preserves
         the sign of the block's largest-|x| element).
      2. Quantize L_i = clip(round(x_i / d0), -8, 7).
      3. Try 18 perturbations of iscale (−9..9, skip 0) and re-quantize;
         keep whichever maximises sumlx² / suml2 (weights w = x²).
      4. Final d* = sumlx / suml2 (least-squares optimum for chosen L).

    Earlier revisions used `d = max_abs / 7` then `d = max_signed / -8`
    (the reference algorithm).  The reference algo is bit-identical to
    `ggml_quantize_q4_0_ref` but DIFFERS from the modern `quantize_row_q4_0`
    that llama.cpp ships — RMSE-optimal blocks may select a wider scale
    that clips at q=±7.  Observed 10.3% RMS drift on Llama-3.2-3B's
    `blk.0.attn_q.weight` (29% of blocks clip at ±7).  Porting the
    optimization restores bit-identity to source Q4_0 packs.

    Fully vectorized: every row × every block in one set of NumPy array
    ops within a row chunk.  ~10–30× faster than the earlier per-row
    implementation.

    Row-chunked: the inner kernel holds ~7 f32 scratch buffers the size
    of the chunk, so a 4 B / 34 layers × 10240 × 2560 MLP tensor would
    peak around 25 GB if processed monolithically.  We cap working set
    at ~512 MB and write each chunk's nibbles directly into the final
    uint8 output buffer.
    """
    matrix = np.asarray(matrix, dtype=np.float32)
    if matrix.ndim != 2:
        raise SystemExit(f"expected 2D weight matrix, got shape {matrix.shape}")

    rows, cols = matrix.shape
    blocks_per_row = int(math.ceil(cols / Q4_BLOCK_SIZE))
    padded_cols = blocks_per_row * Q4_BLOCK_SIZE
    if padded_cols != cols:
        matrix = np.pad(matrix, ((0, 0), (0, padded_cols - cols)), mode="constant")

    NMAX = 8

    # Final uint8 output (small: 20B per 32 weights ≈ 6.25× compression
    # vs source f32).  Filled per chunk; never holds a second copy.
    out = np.empty(
        (rows, blocks_per_row, Q4_BLOCK_BYTES_OUT),
        dtype=np.uint8,
    )

    # Choose chunk_rows so the inner kernel's ~7 f32 scratch buffers
    # (each chunk_rows × cols floats) stay under ~512 MB.  Always
    # process at least 1 row even for absurdly wide tensors.
    BYTES_PER_F32_ELEM = 4
    LIVE_F32_BUFFERS = 7  # blocks, x2, scaled, L_try, best_L_f + 2 scale-shaped
    MAX_CHUNK_BYTES = 512 * 1024 * 1024
    row_bytes = padded_cols * BYTES_PER_F32_ELEM * LIVE_F32_BUFFERS
    chunk_rows = max(1, MAX_CHUNK_BYTES // row_bytes)
    chunk_rows = min(chunk_rows, rows)

    for r0 in range(0, rows, chunk_rows):
        r1 = min(rows, r0 + chunk_rows)
        # Slice copy → contiguous chunk_rows × cols f32 buffer.  All
        # downstream scratch is the same shape so memory is bounded.
        blocks = matrix[r0:r1].reshape(r1 - r0, blocks_per_row, Q4_BLOCK_SIZE).astype(
            np.float32, copy=True
        )

        # Ported from llama.cpp `make_qx_quants(n=32, nmax=8, rmse_type=1)`:
        # 1) Reference scale d0 = max_signed / -8 (where max_signed is the
        #    signed element with greatest |x| in the block).
        # 2) Quantize: L = clip(round(x / d0), -8, 7).
        # 3) Re-fit scale by least squares: d* = sum(w*x*L) / sum(w*L^2),
        #    with weights w = x^2 (rmse_type=1, what Q4_0 uses).
        # 4) Try ~18 perturbations is = -9..9 (skip 0) of the initial scale
        #    (iscale = -(8 + 0.1*is)/max_signed) and pick whichever variant
        #    maximises the score sumlx^2 / suml2 (== minimum L2 error).
        abs_blocks = np.abs(blocks)
        amax_idx = np.argmax(abs_blocks, axis=-1)
        max_signed = np.take_along_axis(
            blocks, amax_idx[..., None], axis=-1,
        ).squeeze(-1).astype(np.float32, copy=False)

        nonzero = np.abs(max_signed) > np.float32(1e-30)
        safe_max = np.where(nonzero, max_signed, np.float32(1.0)).astype(np.float32)
        x2 = blocks * blocks

        L_try = np.empty_like(blocks)
        scaled = np.empty_like(blocks)
        sumlx_try = np.empty(max_signed.shape, dtype=np.float32)
        suml2_try = np.empty(max_signed.shape, dtype=np.float32)

        def _quantize_into(iscale_b2, out_L, out_sumlx, out_suml2):
            """L=clip(rint(x*iscale),[-8,7]) and the two block reductions.
            Writes into pre-allocated buffers; no per-iter allocation."""
            np.multiply(blocks, iscale_b2[..., None], out=scaled)
            np.rint(scaled, out=scaled)
            np.clip(scaled, -NMAX, NMAX - 1, out=out_L)
            np.multiply(x2, blocks, out=scaled)
            np.multiply(scaled, out_L, out=scaled)
            np.sum(scaled, axis=-1, out=out_sumlx)
            np.multiply(x2, out_L, out=scaled)
            np.multiply(scaled, out_L, out=scaled)
            np.sum(scaled, axis=-1, out=out_suml2)

        iscale0 = np.where(
            nonzero, (-np.float32(NMAX) / safe_max), np.float32(0.0),
        ).astype(np.float32, copy=False)
        best_L_f = np.empty_like(blocks)
        best_sumlx = np.empty(max_signed.shape, dtype=np.float32)
        best_suml2 = np.empty(max_signed.shape, dtype=np.float32)
        _quantize_into(iscale0, best_L_f, best_sumlx, best_suml2)

        iscale_try = np.empty_like(safe_max)
        for is_int in range(-9, 10):
            if is_int == 0:
                continue
            coeff = -(np.float32(NMAX) + np.float32(0.1) * np.float32(is_int))
            np.divide(coeff, safe_max, out=iscale_try)
            np.copyto(iscale_try, np.float32(0.0), where=~nonzero)
            _quantize_into(iscale_try, L_try, sumlx_try, suml2_try)
            improved = (suml2_try > np.float32(0.0)) & (
                sumlx_try * sumlx_try * best_suml2
                > best_sumlx * best_sumlx * suml2_try
            )
            if np.any(improved):
                mask = improved[..., None]
                np.copyto(best_L_f, L_try, where=mask)
                np.copyto(best_sumlx, sumlx_try, where=improved)
                np.copyto(best_suml2, suml2_try, where=improved)

        scales = np.where(
            best_suml2 > np.float32(0.0),
            best_sumlx / np.maximum(best_suml2, np.float32(1e-30)),
            np.float32(0.0),
        ).astype(np.float32, copy=False)

        quant_u = (best_L_f.astype(np.int8) + 8).astype(np.uint8)
        los = quant_u[..., 0::2]
        his = quant_u[..., 1::2]
        packed_nibbles = ((his << 4) | (los & 0x0F)).astype(np.uint8)

        scale_bytes = np.ascontiguousarray(scales).view(np.uint8).reshape(
            r1 - r0, blocks_per_row, 4
        )

        out[r0:r1, :, :4] = scale_bytes
        out[r0:r1, :, 4:] = packed_nibbles

        # Free the chunk's scratch before the next iteration so the
        # peak doesn't double during the implicit handoff.
        del blocks, abs_blocks, max_signed, nonzero, safe_max, x2
        del L_try, scaled, sumlx_try, suml2_try
        del iscale0, best_L_f, best_sumlx, best_suml2, iscale_try
        del scales, quant_u, los, his, packed_nibbles, scale_bytes

    # Progress hint: print a single line per call so the user sees
    # which tensor just finished without the per-row tqdm overhead.
    if name is not None and rows >= 256:
        try:
            from tqdm import tqdm as _tqdm
            _tqdm.write(f"  q4 {name}: {rows}×{cols} done")
        except ImportError:
            print(f"  q4 {name}: {rows}×{cols} done", flush=True)

    return out.tobytes()


def load_tokenizer(tokenizer_path: pathlib.Path) -> tuple[list[tuple[float, bytes, int]], int]:
    try:
        import sentencepiece as spm
    except ImportError as exc:  # pragma: no cover - host environment dependent
        raise SystemExit("missing dependency: pip install sentencepiece") from exc
    tokenizer = spm.SentencePieceProcessor()
    if not tokenizer.load(str(tokenizer_path)):
        raise SystemExit(f"failed to load tokenizer model: {tokenizer_path}")

    pieces: list[tuple[float, bytes, int]] = []
    max_piece_len = 0
    for index in range(tokenizer.vocab_size()):
        piece = tokenizer.id_to_piece(index).encode("utf-8")
        score = float(tokenizer.get_score(index))
        # SentencePiece exposes `is_control` / `is_user_defined` per-piece.
        is_special = (
            tokenizer.is_control(index)
            or tokenizer.is_unknown(index)
            or tokenizer.is_unused(index)
        )
        pieces.append((score, piece, 1 if is_special else 0))
        max_piece_len = max(max_piece_len, len(piece))
    return pieces, max_piece_len


# Tokenizer per-piece flag bits.  Kept in the previously-reserved u16
# field right after the piece length; safe because every shipped pack
# wrote that field as 0 and the kernel ignored it.
PIECE_FLAG_SPECIAL = 0x0001

def load_tokenizer_json(
    path: pathlib.Path, vocab_size: int
) -> tuple[list[tuple[float, bytes, int]], int, list[tuple[int, int, int, int]]]:
    """Read a Hugging Face byte-level-BPE `tokenizer.json` (2026-12-23).

    Returns `(pieces, max_piece_len, merges)` in the form the GGUF route
    produces: piece bytes are the GPT-2 byte-alphabet strings as stored,
    added tokens carry PIECE_FLAG_SPECIAL, ids without a token are empty
    special pieces.
    """
    data = read_json(path)
    model = data["model"]
    if model.get("type") != "BPE":
        raise SystemExit(f"{path}: tokenizer model is {model.get('type')!r}, need BPE")
    pieces: list[tuple[float, bytes, int]] = [(0.0, b"", PIECE_FLAG_SPECIAL)] * vocab_size

    def put(token: str, token_id: int, flags: int) -> None:
        if not 0 <= token_id < vocab_size:
            raise SystemExit(f"{path}: token id {token_id} outside vocab_size {vocab_size}")
        pieces[token_id] = (0.0, token.encode("utf-8"), flags)

    vocab: dict[str, int] = model["vocab"]
    for token, token_id in vocab.items():
        put(token, token_id, 0)
    for added in data.get("added_tokens", ()):
        put(added["content"], added["id"], PIECE_FLAG_SPECIAL)

    merges = []
    for rank, entry in enumerate(model["merges"]):
        # "left right" in older files, [left, right] in newer ones.
        left, right = entry.split(" ", 1) if isinstance(entry, str) else entry
        try:
            merges.append((vocab[left], vocab[right], vocab[left + right], rank))
        except KeyError as missing:
            raise SystemExit(f"{path}: merge {rank} names unknown piece {missing}") from None
    return pieces, max(len(p) for _, p, _ in pieces), merges


def encode_tokenizer_section(
    pieces: Iterable[tuple[float, bytes, int]],
    tokenizer_kind: int,
    bpe_merges: Iterable[tuple[int, int, int, int]] = (),
) -> bytes:
    """Emit the tokenizer section bytes for the given `tokenizer_kind`.

    Per-piece layout: `(piece_len: u16, piece_flags: u16, score: f32,
    raw bytes)`.  `piece_flags & PIECE_FLAG_SPECIAL` (bit 0) marks a
    control / added / user-defined token — the kernel encoder longest-
    matches these as single IDs before running byte-level BPE on the
    rest of the chunk.  Chat-template markers like `<|im_start|>` MUST
    carry this flag or they get byte-split into garbage tokens and the
    instruction-tuned model degenerates.

    For HuggingFace BPE families (HfBpeLlama3/HfBpeQwen2 = kinds 4/5),
    the per-piece table is followed by a merges block:
        `u32 merges_count`
        `(u32 left_id, u32 right_id, u32 merged_id, u32 rank) * merges_count`
    """
    out = bytearray()
    for entry in pieces:
        # Back-compat: accept 2-tuple (score, piece) where flags default to 0.
        if len(entry) == 2:
            score, piece = entry
            flags = 0
        else:
            score, piece, flags = entry
        out.extend(struct.pack("<HHf", len(piece), int(flags) & 0xFFFF, score))
        out.extend(piece)
    if tokenizer_kind in SP_TOKENIZER_KINDS:
        return bytes(out)
    # HF-BPE: append merges block.
    merges = list(bpe_merges)
    out.extend(struct.pack("<I", len(merges)))
    for l_id, r_id, m_id, rank in merges:
        out.extend(struct.pack("<IIII", l_id, r_id, m_id, rank))
    return bytes(out)


def build_pack(
    config: dict,
    tensors: dict[str, np.ndarray],
    pieces: list[tuple[float, bytes, int]],
    max_piece_len: int,
    arch: str,
    tie_embeds_override: str,
    family: str,
    bpe_merges: Iterable[tuple[int, int, int, int]] = (),
    tokenizer_kind_override: Optional[int] = None,
    embed_precision: str = "q4_0",
    dense_quant: str = "q4_0",
    consume_tensors: bool = False,
) -> bytes:
    """Build the whole pack in memory.

    `consume_tensors` (2026-12-19): the caller gives up `tensors` - each
    weight matrix is removed from the dict once it is stacked.  With the FFN
    stacks now made one at a time, this is what keeps a 4 B dense conversion
    inside a 24 GB host: Qwen3-4B peaked at 39.8 GB without it, the swap
    filled the disk, and the finished pack could not be written.  The bytes
    written are the same either way.
    """
    if arch not in ARCH_DEFAULTS:
        raise SystemExit(f"unknown architecture: {arch}")
    if dense_quant not in ("q4_0", "q8", "t2"):
        raise ValueError(f"unknown dense_quant: {dense_quant}")
    dense_q8 = dense_quant == "q8"
    # Ternary body: weights arrive as packed codes + `weight_scale` and are
    # re-laid-out, never quantized.  Forcing any other format on them (or
    # ternary on a normal checkpoint) would destroy the model.
    dense_t2 = dense_quant == "t2"
    if (arch == "bitnet") != dense_t2:
        raise SystemExit(f"arch {arch!r} cannot be packed as {dense_quant!r}: bitnet <=> t2")
    # Row quantizer for every dense body tensor (and the embedding unless
    # F16 was requested): a Q8 pack keeps NOTHING at 4 bits on the logit
    # path — with tied embeddings the classifier IS the embedding.
    quantize_dense_rows = quantize_q8_rows if dense_q8 or dense_t2 else quantize_q4_rows
    arch_cfg = ARCH_DEFAULTS[arch]

    dim = int(config["hidden_size"])
    hidden_dim = int(config["intermediate_size"])
    layers = int(config["num_hidden_layers"])
    heads = int(config["num_attention_heads"])
    kv_heads = int(config.get("num_key_value_heads", heads))
    vocab_size = int(config["vocab_size"])
    seq_len = int(config.get("max_position_embeddings", 256))
    bos_token = int(config.get("bos_token_id", 1))
    eos_token = int(config.get("eos_token_id", 2))
    unk_token = int(config.get("unk_token_id", 0))

    # SP tokenizer kinds must match piece-table count; HF-BPE kinds skip this
    # check because the stub tokenizer section has no pieces yet.
    # `tokenizer_kind_override` (when set) takes precedence over the
    # arch default.  Callers should auto-detect from GGUF metadata —
    # `gguf_to_nxllm._resolve_tokenizer_kind` maps
    # `tokenizer.ggml.model` × arch → TokenizerKind, fixing the
    # "Llama 3.2 staged as SpLlama1" bug where the arch default
    # `tokenizer_kind=1` shipped for every Llama-family model.
    tokenizer_kind = (
        int(tokenizer_kind_override)
        if tokenizer_kind_override is not None
        else int(arch_cfg["tokenizer_kind"])
    )
    if tokenizer_kind in SP_TOKENIZER_KINDS and len(pieces) != vocab_size:
        raise SystemExit(
            f"tokenizer/config mismatch: tokenizer has {len(pieces)} pieces but config.vocab_size is {vocab_size}"
        )

    embed_tokens = require_tensor(tensors, "model.embed_tokens.weight")
    att_rms = stack_layer_tensors(tensors, "model.layers.{index}.input_layernorm.weight", layers)
    ffn_rms = stack_layer_tensors(tensors, "model.layers.{index}.post_attention_layernorm.weight", layers)

    # ── MoE (pack v4, OLMoE) ─────────────────────────────────────────────
    # config.num_experts > 0 turns the FFN into a softmax router plus
    # per-expert SwiGLU.  Expert tensors arrive either as per-expert HF
    # safetensors names (`model.layers.{i}.mlp.experts.{e}.gate_proj.weight`,
    # the `pack_llm_v2.py` CLI path) or as GGUF-pre-stacked 3D arrays
    # (`model.layers.{i}.mlp.experts.gate_proj.weight`, [E, out, in], the
    # `gguf_to_nxllm.py` path — GGUF's ffn_*_exps dims reversed to
    # [expert, out, in] by `_dequantize_tensor`).  Both stack layer-major /
    # expert-minor into the kernel's wire layout:
    #   router [layers*E, dim], gate/up [layers*E*hidden, dim],
    #   down [layers*E*dim, hidden].
    num_experts = int(config.get("num_experts") or 0)
    is_moe = num_experts > 0
    if is_moe and (dense_q8 or dense_t2):
        raise ValueError(f"dense_quant={dense_quant!r} is for dense models; MoE packs use --moe-expert-quant")
    if is_moe and arch != "olmoe":
        raise SystemExit(f"MoE pack requested for unsupported arch {arch!r} (supported: olmoe)")
    num_experts_per_tok = int(config.get("num_experts_per_tok") or 0)
    if is_moe and not (0 < num_experts_per_tok <= num_experts):
        raise SystemExit(
            f"num_experts_per_tok={num_experts_per_tok} out of range for num_experts={num_experts}"
        )
    norm_topk_prob = bool(config.get("norm_topk_prob") or False)

    def _stack_experts(proj: str) -> np.ndarray:
        """Stack one expert projection across layers and experts.

        Returns [layers*E*rows_per_expert, cols] with expert `e` of layer
        `l` at row block `(l*E + e) * rows_per_expert` — the layout the
        kernel's MoE forward indexes by `(layer * experts + e)`.
        """
        per_layer = []
        for i in range(layers):
            stacked_name = f"model.layers.{i}.mlp.experts.{proj}.weight"
            if stacked_name in tensors:
                arr = np.asarray(tensors[stacked_name], dtype=np.float32)
                if arr.ndim != 3 or arr.shape[0] != num_experts:
                    raise SystemExit(
                        f"{stacked_name}: expected stacked [num_experts, out, in], got {arr.shape}"
                    )
                per_layer.append(arr.reshape(-1, arr.shape[-1]))
            else:
                rows = [
                    require_tensor(tensors, f"model.layers.{i}.mlp.experts.{e}.{proj}.weight")
                    for e in range(num_experts)
                ]
                per_layer.append(np.concatenate(rows, axis=0))
        return np.concatenate(per_layer, axis=0)

    moe_router = moe_gate = moe_down = moe_up = None
    if is_moe:
        moe_router = stack_layer_tensors(tensors, "model.layers.{index}.mlp.gate.weight", layers)
        if moe_router.shape[0] != layers * num_experts:
            raise SystemExit(
                f"moe router rows {moe_router.shape[0]} != layers*num_experts "
                f"({layers}*{num_experts})"
            )
        moe_gate = _stack_experts("gate_proj")
        moe_down = _stack_experts("down_proj")
        moe_up = _stack_experts("up_proj")

    def _stack_weights(template: str) -> np.ndarray:
        stacked = stack_layer_tensors(tensors, template, layers)
        if consume_tensors:
            for index in range(layers):
                tensors.pop(template.format(index=index), None)
        return stacked

    def _t2_section(proj: str, rope_heads: int = 0) -> bytes:
        """One ternary body tensor, all layers.  `rope_heads` > 0 permutes
        the output rows like the q/k rows below."""
        out = []
        for index in range(layers):
            key = f"model.layers.{index}.{proj}"
            if f"{key}.weight" not in tensors:
                raise SystemExit(f"missing tensor: {key}.weight")
            codes = unpack_bitnet_codes(tensors[f"{key}.weight"])
            scale = require_tensor(tensors, f"{key}.weight_scale")
            if scale.size != 1:
                raise SystemExit(f"{key}.weight_scale: expected one value, got {scale.shape}")
            if rope_heads:
                codes = permute_rope_rows(codes, rope_heads, head_dim)
            out.append(quantize_t2_rows(codes, float(scale.reshape(-1)[0]), name=key))
        return b"".join(out)

    wq = wk = wv = wo = None
    if not dense_t2:
        wq = _stack_weights("model.layers.{index}.self_attn.q_proj.weight")
        wk = _stack_weights("model.layers.{index}.self_attn.k_proj.weight")
    # Hugging Face Llama stores q_proj/k_proj rows in "neox" form: rotation pairs
    # are at positions (i, i + head_dim/2). The kernel's apply_rope assumes the
    # interleaved llama2.c convention (pairs at (2i, 2i+1)). Permute the output
    # rows here so the cached kernel layout matches without engine changes.
    #
    # Gemma 2 sets `head_dim` independently of `hidden_size / num_heads`
    # (e.g. dim=2304, heads=8, head_dim=256 — *not* 2304/8=288).  Use the
    # explicit config value when present and fall back to the equal-split
    # formula only for legacy archs that don't ship a head_dim field.
    head_dim = int(config.get("head_dim") or 0) or (dim // heads)
    if not dense_t2:
        wq = permute_rope_rows(wq, heads, head_dim)
        wk = permute_rope_rows(wk, kv_heads, head_dim)
        wv = _stack_weights("model.layers.{index}.self_attn.v_proj.weight")
        wo = _stack_weights("model.layers.{index}.self_attn.o_proj.weight")
    # MoE packs carry no dense FFN — router + per-expert stacks replace it.
    # The three dense FFN stacks are the largest arrays of the conversion
    # (3.6 GB each as f32 on Qwen3-4B), so they are stacked one at a time
    # where they are quantized, further down.  Only their presence is
    # checked here, so a missing tensor still fails before any work.
    FFN_TEMPLATES = (
        ("model.layers.{index}.mlp.gate_proj.weight", "w1/gate_proj (all layers)"),
        ("model.layers.{index}.mlp.down_proj.weight", "w2/down_proj (all layers)"),
        ("model.layers.{index}.mlp.up_proj.weight", "w3/up_proj (all layers)"),
    )
    if not is_moe:
        for template, _label in FFN_TEMPLATES:
            for index in range(layers):
                if template.format(index=index) not in tensors:
                    raise SystemExit(f"missing tensor: {template.format(index=index)}")
    final_rms = require_tensor(tensors, "model.norm.weight")

    # Resolve final tie_embeds decision. 'auto' falls back to the arch default;
    # '1' or '0' overrides. When tied, we verify lm_head.weight is byte-identical
    # to embed_tokens.weight (if a separate lm_head.weight exists at all) and
    # omit the classifier tensor from the pack — the decoder will alias via
    # `LoadedModel.weights.classifier = None`.
    lm_head_raw = tensors.get("lm_head.weight")
    lm_head: Optional[np.ndarray] = None
    shared_classifier = False

    if tie_embeds_override == "auto":
        tie_embeds = int(arch_cfg["default_tie_embeds"])
        # Auto-degrade tied → untied when the GGUF has a separate
        # lm_head whose bytes don't match embed_tokens.  Quantization
        # round-trip (HF FP16 → GGUF Q4 → re-dequantized) routinely
        # breaks bit-identity even for originally-tied checkpoints;
        # forcing tied here would lose the classifier entirely.  An
        # explicit `--tie-embeds 1` still fails fast (the user asked
        # for tied; we tell them it's not actually tied).
        if tie_embeds == 1 and lm_head_raw is not None:
            lm_head_arr_check = np.asarray(lm_head_raw, dtype=np.float32)
            if (
                lm_head_arr_check.shape != embed_tokens.shape
                or not np.array_equal(lm_head_arr_check, embed_tokens)
            ):
                tie_embeds = 0
    else:
        tie_embeds = int(tie_embeds_override)

    if tie_embeds == 1:
        # Tied: verify any present lm_head matches embed_tokens byte-for-byte,
        # then drop it from the pack.
        if lm_head_raw is not None:
            lm_head_arr = np.asarray(lm_head_raw, dtype=np.float32)
            if lm_head_arr.shape != embed_tokens.shape or not np.array_equal(lm_head_arr, embed_tokens):
                raise SystemExit(
                    "tie_embeds=1 requested, but lm_head.weight is not byte-identical to "
                    "model.embed_tokens.weight — this model is not actually tied"
                )
        shared_classifier = True
    else:
        # Untied: emit a separate classifier if the checkpoint provides one;
        # otherwise fall back to the legacy v1 behaviour (no lm_head ⇒ shared).
        if lm_head_raw is None:
            shared_classifier = True
        else:
            lm_head_arr = np.asarray(lm_head_raw, dtype=np.float32)
            if lm_head_arr.shape == embed_tokens.shape and np.array_equal(lm_head_arr, embed_tokens):
                # Byte-identical despite tie_embeds=0 — same effect as tied.
                shared_classifier = True
            else:
                lm_head = lm_head_arr

    # Standard 20-u32 v1 header. Pack v2 keeps this block bit-for-bit identical
    # and appends a 16-u32 ModelArch block immediately afterwards (see below).
    # MoE packs bump the version to v4 (MoE block after the model-card name).
    pack_version = PACK_VERSION_V4 if is_moe else PACK_VERSION
    header = struct.pack(
        "<8s20I",
        PACK_MAGIC,
        pack_version,
        ARCH_LLAMA,
        QUANT_DENSE_T2 if dense_t2 else (QUANT_DENSE_Q8 if dense_q8 else QUANT_Q4_ROW32),
        dim,
        hidden_dim,
        layers,
        heads,
        kv_heads,
        vocab_size,
        seq_len,
        bos_token,
        eos_token,
        unk_token,
        1 if shared_classifier else 0,
        len(pieces),
        max_piece_len,
        0,
        0,
        0,
        0,
    )

    # v2 ModelArch block — 16 u32s, field order load-bearing (matches
    # `parse_pack_header` in `src/kernel/llm_pack_header.rs`).
    rope_theta = float(config.get("rope_theta", 10_000.0))
    rope_theta_x1000 = encode_rope_theta(rope_theta)
    head_dim_field = int(config.get("head_dim", dim // heads))
    # `zlib.crc32` matches Rust's `crc32` (IEEE 802.3 polynomial) which the
    # kernel uses for model_card_hash bookkeeping.
    model_card_hash = zlib.crc32(family.encode("utf-8")) & 0xFFFFFFFF
    model_arch = struct.pack(
        "<16I",
        int(arch_cfg["arch_kind"]),
        int(arch_cfg["act_fn"]),
        int(arch_cfg["norm_kind"]),
        rope_theta_x1000,
        int(arch_cfg["rope_scaling_kind"]),
        int(arch_cfg["rope_scaling_factor_x1000"]),
        int(arch_cfg["swa_window"]),
        int(arch_cfg["swa_pattern"]),
        int(tie_embeds),
        int(arch_cfg["final_logit_softcap_x1000"]),
        int(arch_cfg["attn_logit_softcap_x1000"]),
        head_dim_field,
        model_card_hash,
        tokenizer_kind,
        vocab_size,
        # `reserved` repurposed as `embed_format`: 0 = Q4_0 (default),
        # 1 = F16.  Kernel `parse_pack` reads this to pick the right
        # tensor view for `token_embd.weight` (and the tied lm_head).
        # F16 is needed for Gemma 2 / Llama 3.2 whose source ships
        # `token_embd.weight` as Q6_K — re-quant to Q4_0 produces ~17%
        # rel_rms drift that compounds through 26 norm-heavy layers.
        # 2 = Q8 (dense Q8 packs, 2026-11-15).
        1 if embed_precision == "f16" else (2 if dense_q8 or dense_t2 else 0),
    )

    # v3 model-card name section: the family string the header hash already
    # commits to.  Truncated to MODEL_CARD_NAME_MAX bytes (hash covers the
    # FULL string, so truncation would fail kernel verification — reject
    # instead of truncating silently).
    name_bytes = family.encode("utf-8")
    if len(name_bytes) > MODEL_CARD_NAME_MAX:
        raise SystemExit(
            f"family name too long for the model card ({len(name_bytes)} > "
            f"{MODEL_CARD_NAME_MAX}): {family!r}"
        )
    pad = (-(4 + len(name_bytes))) % 4
    model_card = struct.pack("<I", len(name_bytes)) + name_bytes + b"\x00" * pad

    sections = [
        header,
        model_arch,
        model_card,
    ]
    if is_moe:
        # v4 MoE block: [expert_count][expert_used][flags][reserved].
        # flags bit 0 = norm_topk_prob (renormalize selected routing weights
        # to sum 1 — Qwen-MoE style; OLMoE/Mixtral keep raw softmax weights).
        sections.append(
            struct.pack(
                "<4I",
                num_experts,
                num_experts_per_tok,
                1 if norm_topk_prob else 0,
                0,
            )
        )
    sections.extend([
        encode_tokenizer_section(pieces, tokenizer_kind, bpe_merges),
        encode_f32_array(att_rms.reshape(-1)),
        encode_f32_array(ffn_rms.reshape(-1)),
        encode_f32_array(final_rms.reshape(-1)),
    ])

    # Gemma 2 family (arch_kind=2): two additional per-layer norms not
    # present in Llama-style models.
    #   post_attention_layernorm  — applied to the attention OUTPUT
    #                               before the residual add.
    #   post_feedforward_layernorm — applied to the MLP OUTPUT before
    #                                the residual add.
    # Reference: `transformers/models/gemma2/modeling_gemma2.py:
    # Gemma2DecoderLayer.forward()`.  Llama / Qwen / Phi-3 don't have
    # these tensors so the section is omitted for those archs (kernel
    # `parse_pack` reads it only when `arch_kind == Gemma2`).  Each is
    # `layers * dim` FP32 values — under 100 KB combined for Gemma 2 2B.
    if arch in ("gemma2", "gemma3"):
        post_attn_rms = stack_layer_tensors(
            tensors,
            "model.layers.{index}.post_attention_layernorm_gemma.weight",
            layers,
        )
        post_ffn_rms = stack_layer_tensors(
            tensors,
            "model.layers.{index}.post_feedforward_layernorm_gemma.weight",
            layers,
        )
        sections.append(encode_f32_array(post_attn_rms.reshape(-1)))
        sections.append(encode_f32_array(post_ffn_rms.reshape(-1)))

    # Gemma 3 only: per-layer QK RmsNorm weights.  Shape per layer:
    # q_norm = head_dim floats, k_norm = head_dim floats (broadcast
    # across heads — same weight vector applied to every Q/K head).
    # Stacked across layers: q_norm[layers * head_dim], k_norm[layers * head_dim].
    # Applied in kernel AFTER Q/K matvec but BEFORE RoPE.
    # 2026-11-09: the norm weights are permuted with the SAME within-head
    # mapping as the q/k weight rows (the kernel norms the permuted vector;
    # RMSNorm's rms is permutation-invariant but the weight multiply is
    # not — see the OLMoE note in build_pack_moe_streaming).
    # Qwen 3 writes the same section (plain-multiplier weights; the kernel
    # picks the norm form from the pack's norm_kind).
    if arch in ("gemma3", "qwen3"):
        head_dim_local = int(config.get("head_dim") or 0) or (dim // heads)
        q_norm = stack_layer_tensors(
            tensors, "model.layers.{index}.self_attn.q_norm.weight", layers,
        )
        k_norm = stack_layer_tensors(
            tensors, "model.layers.{index}.self_attn.k_norm.weight", layers,
        )
        assert q_norm.size == layers * head_dim_local, (
            f"q_norm size mismatch: got {q_norm.size}, expected {layers * head_dim_local}"
        )
        q_norm = permute_rope_rows(q_norm.reshape(-1, 1), 1, head_dim_local).reshape(-1)
        k_norm = permute_rope_rows(k_norm.reshape(-1, 1), 1, head_dim_local).reshape(-1)
        sections.append(encode_f32_array(q_norm.reshape(-1)))
        sections.append(encode_f32_array(k_norm.reshape(-1)))

    # Qwen 2 family (arch_kind=4) has per-element biases on q/k/v
    # projections.  Stack the bias vectors across layers and emit them
    # as f32 arrays *immediately after final_rms and BEFORE the Q4
    # weight blocks*.  The kernel reads them at parse_pack time when
    # `arch.arch_kind == Qwen2`; for other archs this section is
    # absent and the kernel skips the read entirely.
    if arch == "qwen2":
        # Per-layer shapes: bq = heads*head_dim, bk = bv = kv_heads*head_dim.
        head_dim = int(config.get("head_dim") or 0) or (dim // heads)
        q_dim = heads * head_dim
        kv_dim = kv_heads * head_dim
        bq = stack_layer_tensors(
            tensors, "model.layers.{index}.self_attn.q_proj.bias", layers,
        )
        bk = stack_layer_tensors(
            tensors, "model.layers.{index}.self_attn.k_proj.bias", layers,
        )
        bv = stack_layer_tensors(
            tensors, "model.layers.{index}.self_attn.v_proj.bias", layers,
        )
        assert bq.shape == (layers * q_dim,) or bq.size == layers * q_dim, (
            f"bq shape {bq.shape} expected ({layers}*{q_dim},)"
        )
        assert bk.shape == (layers * kv_dim,) or bk.size == layers * kv_dim, (
            f"bk shape {bk.shape} expected ({layers}*{kv_dim},)"
        )
        # `permute_rope_rows` rearranges wq/wk output rows from HF's "neox"
        # layout (pairs at positions (i, i+head_dim/2)) into our kernel's
        # interleaved layout (pairs at (2i, 2i+1)).  The per-output-element
        # biases must follow the SAME permutation or `q[i] += bias_q[i]`
        # adds bias from the wrong dimension and corrupts Q before RoPE —
        # observed as Qwen 2.5 generating greedy-collapsed garbage like
        # `na na na na` despite a bit-correct weight load.  `bv` is left
        # alone because V doesn't go through RoPE (and `wv` isn't permuted).
        bq = permute_rope_rows(bq.reshape(-1, 1), heads, head_dim).reshape(-1)
        bk = permute_rope_rows(bk.reshape(-1, 1), kv_heads, head_dim).reshape(-1)
        sections.append(encode_f32_array(bq.reshape(-1)))
        sections.append(encode_f32_array(bk.reshape(-1)))
        sections.append(encode_f32_array(bv.reshape(-1)))

    # BitNet (arch_kind=8): the norm on the attention output before o_proj
    # (layers*q_dim) and the one on the gated FFN product before down_proj
    # (layers*hidden_dim).  Neither vector is rope-permuted: v rows are not.
    if arch == "bitnet":
        for template, width in (
            ("model.layers.{index}.self_attn.attn_sub_norm.weight", heads * head_dim),
            ("model.layers.{index}.mlp.ffn_sub_norm.weight", hidden_dim),
        ):
            sub_norm = stack_layer_tensors(tensors, template, layers)
            if sub_norm.size != layers * width:
                raise SystemExit(f"{template}: {sub_norm.size} values, expected {layers}*{width}")
            sections.append(encode_f32_array(sub_norm.reshape(-1)))

    # OLMoE (arch_kind=6): per-layer QK RmsNorm weights over the FULL
    # projection vector (dim floats per layer, NOT Gemma 3's per-head
    # head_dim vectors) — llama.cpp `build_olmoe` norms Qcur/Kcur before
    # the head reshape.  Same wire position as Gemma 3's section.
    if arch == "olmoe":
        q_norm = stack_layer_tensors(
            tensors, "model.layers.{index}.self_attn.q_norm.weight", layers,
        )
        k_norm = stack_layer_tensors(
            tensors, "model.layers.{index}.self_attn.k_norm.weight", layers,
        )
        # Kernel reads layers*q_dim / layers*kv_dim (full projection width —
        # llama.cpp norms Qcur/Kcur BEFORE the head reshape).  Equal to
        # layers*dim on OLMoE-1B-7B (MHA, heads == kv_heads).
        # 2026-11-09: permute the norm weights with the same mapping as the
        # q/k weight rows (see build_pack_moe_streaming).
        q_dim_local = heads * head_dim
        kv_dim_local = kv_heads * head_dim
        assert q_norm.size == layers * q_dim_local, (
            f"olmoe q_norm size mismatch: got {q_norm.size}, expected {layers}*{q_dim_local}"
        )
        assert k_norm.size == layers * kv_dim_local, (
            f"olmoe k_norm size mismatch: got {k_norm.size}, expected {layers}*{kv_dim_local}"
        )
        q_norm = permute_rope_rows(q_norm.reshape(-1, 1), heads, head_dim).reshape(-1)
        k_norm = permute_rope_rows(k_norm.reshape(-1, 1), kv_heads, head_dim).reshape(-1)
        sections.append(encode_f32_array(q_norm.reshape(-1)))
        sections.append(encode_f32_array(k_norm.reshape(-1)))

    # Phi-3.5 LongRope factors (rope_scaling_kind == 2).  Two
    # `head_dim/2`-length f32 arrays (one for short context, one for long)
    # plus 4 bytes original max position + 4 bytes attention-temperature
    # factor — under 1 KB total.  Reference: HF
    # `transformers/models/phi3/modeling_phi3.py:PhiLongRoPE`.
    # `short_factor` is applied when `pos <= orig_max_pos`; `long_factor`
    # is applied otherwise.  Both arrays divide into `inv_freq[pair]`.
    # `attn_factor` is multiplied into (cos, sin) — equivalent to scaling
    # attention logits by the same factor.
    if int(arch_cfg["rope_scaling_kind"]) == 2:
        head_dim = int(config.get("head_dim") or 0) or (dim // heads)
        pairs = head_dim // 2
        short_factor = np.asarray(
            require_tensor(tensors, "model.rope_factors_short"), dtype=np.float32,
        ).reshape(-1)
        long_factor = np.asarray(
            require_tensor(tensors, "model.rope_factors_long"), dtype=np.float32,
        ).reshape(-1)
        if short_factor.size != pairs or long_factor.size != pairs:
            raise SystemExit(
                f"LongRope factor length mismatch: short={short_factor.size}, "
                f"long={long_factor.size}, expected {pairs} (head_dim/2)"
            )
        orig_max_pos = int(config.get("rope_scaling_original_max", 4096))
        attn_factor = float(config.get("rope_scaling_attn_factor", 1.0))
        sections.append(struct.pack("<If", orig_max_pos, attn_factor))
        sections.append(encode_f32_array(short_factor))
        sections.append(encode_f32_array(long_factor))

    sections.extend([
        # Embedding emission: Q4_0 (default) or F16 (when caller asked
        # for `--embed-precision=f16`, typically Gemma-family).
        (
            np.asarray(embed_tokens, dtype=np.float32)
                .astype(np.float16, copy=False)
                .tobytes(order="C")
            if embed_precision == "f16"
            else quantize_dense_rows(embed_tokens, name="embed_tokens")
        ),
    ])
    if dense_t2:
        sections.extend([
            _t2_section("self_attn.q_proj", heads),
            _t2_section("self_attn.k_proj", kv_heads),
            _t2_section("self_attn.v_proj"),
            _t2_section("self_attn.o_proj"),
            _t2_section("mlp.gate_proj"),
            _t2_section("mlp.down_proj"),
            _t2_section("mlp.up_proj"),
        ])
    else:
        sections.extend([
            quantize_dense_rows(wq,           name="wq (all layers)"),
            quantize_dense_rows(wk,           name="wk (all layers)"),
            quantize_dense_rows(wv,           name="wv (all layers)"),
            quantize_dense_rows(wo,           name="wo (all layers)"),
        ])
    if dense_t2:
        pass  # FFN written above, in the same w1/w2/w3 order.
    elif is_moe:
        # MoE wire order (must match the kernel's `parse_pack` MoE branch):
        # router, gate, down, up — all Q4 row-32, layer-major/expert-minor.
        sections.extend([
            quantize_q4_rows(moe_router, name="moe router (all layers)"),
            quantize_q4_rows(moe_gate,   name="moe gate (all layers/experts)"),
            quantize_q4_rows(moe_down,   name="moe down (all layers/experts)"),
            quantize_q4_rows(moe_up,     name="moe up (all layers/experts)"),
        ])
    else:
        for template, label in FFN_TEMPLATES:
            stacked = _stack_weights(template)
            sections.append(quantize_dense_rows(stacked, name=label))
            del stacked
    if not shared_classifier and lm_head is not None:
        sections.append(quantize_dense_rows(lm_head, name="lm_head"))

    # Stamp the body CRC (see PACK_CRC32_FIELD_OFF) so resident loads
    # self-verify against the first-big-SD-read corruption class.
    # The CRC field is still zero here (the header is packed with 0), so the
    # CRC of the joined bytes IS the body CRC - no zeroed copy of a
    # multi-GiB pack is needed.
    pack = bytearray(b"".join(sections))
    sections.clear()
    assert pack[PACK_CRC32_FIELD_OFF : PACK_CRC32_FIELD_OFF + 4] == b"\x00" * 4
    pack[PACK_CRC32_FIELD_OFF : PACK_CRC32_FIELD_OFF + 4] = struct.pack(
        "<I", zlib.crc32(pack) & 0xFFFFFFFF
    )
    return bytes(pack)



# ---------------------------------------------------------------------------
# Q2S — 2-bit superblock weight format for MoE expert stacks (2026-11-07)
# ---------------------------------------------------------------------------
#
# Why: OLMoE-1B-7B's Q4 pack is 4.03 GiB — bigger than the 8 GB board's
# 4.00 GiB high-DRAM window, so it streams.  Expert routing is flat
# (tools/moe_route_analysis.py: keep-32 covers only 61% of routes), so
# pruning is dead; quantizing the experts to ~2.25 bits/param shrinks the
# pack to ~2.1 GiB — resident WITH the dense primary and planner loaded.
# Quality gate (2026-11-07, llama.cpp, 87 KB prose): Q4_0 PPL 16.67 vs
# whole-model Q2_K 20.43; experts-only 2-bit keeps attention/embeddings at
# Q4 and lands visibly better than that whole-model floor.
#
# Wire layout, per row of `cols` values (cols must be a multiple of 256 —
# every OLMoE expert projection dim is): `cols/256` superblocks of 78 B:
#
#   [0..64)   2-bit codes, sub-block-contiguous: sub-block s (0..8) holds
#             its 32 values at bytes [s*8, s*8+8), 4 values per byte,
#             LSB-first (value j at byte j//4, bits (j%4)*2)
#   [64..68)  4-bit sub-scales sc[0..8], one nibble each (sub-block s at
#             byte s//2, low nibble when s is even)
#   [68..72)  4-bit sub-block MIN OFFSETS mn[0..8], same nibble packing
#   [72..74)  f16 d     (code scale)
#   [74..76)  f16 dmin  (min-offset scale)
#   [76..78)  f16 m     (superblock min)
#
# Dequant (kernel reference, f32 after exact f16→f32 of the scalars):
#   w = d * sc[s] * code + m + dmin * mn[s]
#
# The per-sub-block min offsets are load-bearing (2026-11-07): a first
# cut with only a superblock min quantized a sub-block sitting far above
# `m` against the FULL superblock range — 0.47 rel_rms on N(0,1) rows,
# unusable.  Per-sub-block bases (Q2_K's scheme, coarser) restore the
# expected ~2-bit error profile.
#
# The quantizer f16-rounds d, dmin and m BEFORE deriving mn/sc/codes so the
# kernel's decode of the wire bytes reproduces the quantizer's arithmetic
# exactly.
QUANT_MOE_Q2S = 2  # pack-wide quant field: dense sections Q4_0, expert stacks Q2S
Q2S_SUPERBLOCK = 256
Q2S_SUBBLOCKS = 8
Q2S_SUPERBLOCK_BYTES = 78

# Q3S — 3-bit superblock format (2026-11-11), the quality/speed sweet spot
# between Q2S (2.25 bpw, 8 GB board resident) and Q4 (4.33 GiB, streams):
# 3.44 bpw puts the OLMoE pack at ~3.1 GiB — RESIDENT in the 4 GiB model
# window, with 8 code levels vs Q2S's 4 (roughly half the quant error).
#
# Wire layout, per row of `cols` values: `cols/256` superblocks of 110 B:
#
#   [0..64)     2-bit LOW plane — EXACTLY the Q2S code layout (sub-block s
#               at bytes s*8, 4 values/byte LSB-first)
#   [64..96)    1-bit HIGH plane, k-group-contiguous: sub-block s at bytes
#               [64+s*4, +4); byte k (k=0..3) holds the high bits of values
#               j = 4b+k, bit b (b=0..7) — so the kernel ORs
#               (hi << 2) into the Q2S k-group unpack directly.
#   [96..100)   4-bit sub-scales sc[0..8] (nibble packing as Q2S)
#   [100..104)  4-bit min offsets mn[0..8] (same)
#   [104..106)  f16 d     (code scale)
#   [106..108)  f16 dmin  (min-offset scale)
#   [108..110)  f16 m     (superblock min)
#
# Dequant:  code = lo2 | hi<<2;  w = d * sc[s] * code + m + dmin * mn[s]
# (scalars f16-rounded BEFORE deriving mn/sc/codes, as in Q2S, so the
# kernel's decode reproduces the quantizer's arithmetic exactly).
QUANT_MOE_Q3S = 3  # pack-wide quant field: dense sections Q4_0, expert stacks Q3S
Q3S_SUPERBLOCK = 256
Q3S_SUBBLOCKS = 8
Q3S_SUPERBLOCK_BYTES = 110

# Body-CRC field (2026-11-08, DWMMC first-big-read corruption class):
# reserved[0] of the <8s20I header (bytes 72..76) carries the CRC32 of the
# WHOLE pack computed with those 4 bytes zeroed.  The engine verifies the
# resident-load read against it and retries once on mismatch — the board's
# first multi-GB SD read of a boot/load can corrupt bytes silently (the
# planner-babble hunt, docs/debug/qwen05b-l0-reference-trace.md), and before
# this field the only evidence was garbage decode.
PACK_CRC32_FIELD_OFF = 72


def pack_body_crc32(pack: bytes) -> int:
    """CRC32 over the whole pack with the CRC field zeroed (engine contract)."""
    body = bytearray(pack)
    body[PACK_CRC32_FIELD_OFF : PACK_CRC32_FIELD_OFF + 4] = b"\x00" * 4
    return zlib.crc32(bytes(body)) & 0xFFFFFFFF


def quantize_q2s_rows(matrix: np.ndarray, name: Optional[str] = None) -> bytes:
    """Quantize a 2D f32 matrix to the Q2S wire format (see the block above).

    Vectorized over the whole matrix: OLMoE expert layers are
    [E*rows, cols] ≈ [65536, 2048] ≈ 512 MB f32 — fits the streaming
    builder's one-layer-at-a-time budget.
    """
    matrix = np.asarray(matrix, dtype=np.float32)
    if matrix.ndim != 2:
        raise SystemExit(f"q2s: expected 2D matrix, got {matrix.shape}")
    rows, cols = matrix.shape
    if cols % Q2S_SUPERBLOCK != 0:
        raise SystemExit(
            f"q2s: cols {cols} not a multiple of {Q2S_SUPERBLOCK}"
            + (f" ({name})" if name else "")
        )
    nsb = cols // Q2S_SUPERBLOCK
    x = matrix.reshape(rows, nsb, Q2S_SUBBLOCKS, 32)

    m16 = x.min(axis=(2, 3), keepdims=True).astype(np.float16).astype(np.float32)  # [r,sb,1,1]
    sb_min = x.min(axis=3, keepdims=True)   # per sub-block min  [r,sb,8,1]
    sb_max = x.max(axis=3, keepdims=True)   # per sub-block max  [r,sb,8,1]

    # Min offsets: quantum dmin = max spread of sub-block mins above m / 15.
    dmin = ((sb_min.max(axis=2, keepdims=True) - m16) / np.float32(15.0))
    dmin16 = dmin.astype(np.float16).astype(np.float32)
    safe_dmin = np.where(dmin16 == 0, np.float32(1.0), dmin16)
    mn = np.clip(np.rint((sb_min - m16) / safe_dmin), 0, 15).astype(np.uint8)  # [r,sb,8,1]
    base = m16 + dmin16 * mn.astype(np.float32)  # sub-block base (decode side)

    # Code scales: per sub-block, L2-OPTIMAL delta for the 4-level grid —
    # range-covering (range/3) wastes levels on a Gaussian tail and measured
    # 0.39 rel_rms on N(0,1) rows (2026-11-07); the least-squares refit
    # (same make_qx_quants idea as the Q4 path) lands ~0.1.  Two assign→refit
    # rounds converge the code assignment.
    ds = np.maximum(sb_max - base, 0) / np.float32(3.0)  # initial range delta
    for _ in range(2):
        safe_ds = np.where(ds == 0, np.float32(1.0), ds)
        code_f = np.clip(np.rint((x - base) / safe_ds), 0, 3)
        num = ((x - base) * code_f).sum(axis=3, keepdims=True)
        den = (code_f * code_f).sum(axis=3, keepdims=True)
        ds = np.where(den > 0, num / np.where(den == 0, np.float32(1.0), den), 0)
        ds = np.maximum(ds, 0)
    # Map per-sub-block deltas onto the shared-d + 4-bit-nibble grid.
    d = ds.max(axis=2, keepdims=True) / np.float32(15.0)
    d16 = d.astype(np.float16).astype(np.float32)
    safe_d = np.where(d16 == 0, np.float32(1.0), d16)
    sc = np.clip(np.rint(ds / safe_d), 0, 15).astype(np.uint8)
    qs = d16 * sc.astype(np.float32)
    safe_qs = np.where(qs == 0, np.float32(1.0), qs)
    code = np.clip(np.rint((x - base) / safe_qs), 0, 3).astype(np.uint8)
    code = np.where(qs == 0, np.uint8(0), code)

    # Pack codes: 4 values per byte, LSB-first, sub-block-contiguous.
    c = code.reshape(rows, nsb, Q2S_SUBBLOCKS, 8, 4).astype(np.uint32)
    packed = (
        c[..., 0] | (c[..., 1] << 2) | (c[..., 2] << 4) | (c[..., 3] << 6)
    ).astype(np.uint8)                                        # [r, sb, 8, 8]

    # Nibble-pack scales and min-offsets (low nibble = even sub-block).
    def nibbles(v: np.ndarray) -> np.ndarray:  # [r, sb, 8] -> [r, sb, 4]
        v32 = v.reshape(rows, nsb, Q2S_SUBBLOCKS).astype(np.uint32)
        return (v32[..., 0::2] | (v32[..., 1::2] << 4)).astype(np.uint8)

    sb = np.concatenate(
        [
            packed.reshape(rows, nsb, 64),
            nibbles(sc),
            nibbles(mn),
            np.frombuffer(d16.astype(np.float16).tobytes(), dtype=np.uint8).reshape(rows, nsb, 2),
            np.frombuffer(dmin16.astype(np.float16).tobytes(), dtype=np.uint8).reshape(rows, nsb, 2),
            np.frombuffer(m16.astype(np.float16).tobytes(), dtype=np.uint8).reshape(rows, nsb, 2),
        ],
        axis=2,
    )
    return sb.tobytes()


def dequantize_q2s_rows(buf: bytes, rows: int, cols: int) -> np.ndarray:
    """Reference decoder — the exact arithmetic the kernel implements.
    Used by the packer tests and to generate the Rust↔Python golden."""
    if cols % Q2S_SUPERBLOCK != 0:
        raise SystemExit(f"q2s decode: cols {cols} not a multiple of 256")
    nsb = cols // Q2S_SUPERBLOCK
    raw = np.frombuffer(buf, dtype=np.uint8).reshape(rows, nsb, Q2S_SUPERBLOCK_BYTES)
    codes_b = raw[..., :64].reshape(rows, nsb, Q2S_SUBBLOCKS, 8)
    code = np.stack(
        [(codes_b >> (2 * k)) & 3 for k in range(4)], axis=-1
    ).reshape(rows, nsb, Q2S_SUBBLOCKS, 32).astype(np.float32)

    def nibbles(v: np.ndarray) -> np.ndarray:  # [r, sb, 4] -> [r, sb, 8, 1]
        lo = (v & 15)[..., None]
        hi = (v >> 4)[..., None]
        return np.concatenate([lo, hi], axis=-1).reshape(rows, nsb, Q2S_SUBBLOCKS, 1).astype(np.float32)

    sc = nibbles(raw[..., 64:68])
    mn = nibbles(raw[..., 68:72])
    d = raw[..., 72:74].copy().view(np.float16).astype(np.float32).reshape(rows, nsb, 1, 1)
    dmin = raw[..., 74:76].copy().view(np.float16).astype(np.float32).reshape(rows, nsb, 1, 1)
    m = raw[..., 76:78].copy().view(np.float16).astype(np.float32).reshape(rows, nsb, 1, 1)
    return (d * sc * code + m + dmin * mn).reshape(rows, cols)


def quantize_q3s_rows(matrix: np.ndarray, name: Optional[str] = None) -> bytes:
    """Quantize a 2D f32 matrix to the Q3S wire format (see the block above).

    Mirrors quantize_q2s_rows with 8 code levels; codes split into the
    Q2S-compatible 2-bit low plane + the k-group-contiguous 1-bit high
    plane.
    """
    matrix = np.asarray(matrix, dtype=np.float32)
    if matrix.ndim != 2:
        raise SystemExit(f"q3s: expected 2D matrix, got {matrix.shape}")
    rows, cols = matrix.shape
    if cols % Q3S_SUPERBLOCK != 0:
        raise SystemExit(
            f"q3s: cols {cols} not a multiple of {Q3S_SUPERBLOCK}"
            + (f" ({name})" if name else "")
        )
    nsb = cols // Q3S_SUPERBLOCK
    x = matrix.reshape(rows, nsb, Q3S_SUBBLOCKS, 32)

    m16 = x.min(axis=(2, 3), keepdims=True).astype(np.float16).astype(np.float32)
    sb_min = x.min(axis=3, keepdims=True)
    sb_max = x.max(axis=3, keepdims=True)

    dmin = ((sb_min.max(axis=2, keepdims=True) - m16) / np.float32(15.0))
    dmin16 = dmin.astype(np.float16).astype(np.float32)
    safe_dmin = np.where(dmin16 == 0, np.float32(1.0), dmin16)
    mn = np.clip(np.rint((sb_min - m16) / safe_dmin), 0, 15).astype(np.uint8)
    base = m16 + dmin16 * mn.astype(np.float32)

    # 8-level least-squares refit (same scheme as Q2S, range/7 init).
    ds = np.maximum(sb_max - base, 0) / np.float32(7.0)
    for _ in range(2):
        safe_ds = np.where(ds == 0, np.float32(1.0), ds)
        code_f = np.clip(np.rint((x - base) / safe_ds), 0, 7)
        num = ((x - base) * code_f).sum(axis=3, keepdims=True)
        den = (code_f * code_f).sum(axis=3, keepdims=True)
        ds = np.where(den > 0, num / np.where(den == 0, np.float32(1.0), den), 0)
        ds = np.maximum(ds, 0)
    d = ds.max(axis=2, keepdims=True) / np.float32(15.0)
    d16 = d.astype(np.float16).astype(np.float32)
    safe_d = np.where(d16 == 0, np.float32(1.0), d16)
    sc = np.clip(np.rint(ds / safe_d), 0, 15).astype(np.uint8)
    qs = d16 * sc.astype(np.float32)
    safe_qs = np.where(qs == 0, np.float32(1.0), qs)
    code = np.clip(np.rint((x - base) / safe_qs), 0, 7).astype(np.uint8)
    code = np.where(qs == 0, np.uint8(0), code)

    lo2 = (code & 3).astype(np.uint32)
    hi1 = (code >> 2) & 1

    # lo2: Q2S layout (4 values/byte LSB-first, sub-block-contiguous).
    c = lo2.reshape(rows, nsb, Q3S_SUBBLOCKS, 8, 4)
    packed_lo = (
        c[..., 0] | (c[..., 1] << 2) | (c[..., 2] << 4) | (c[..., 3] << 6)
    ).astype(np.uint8)                                        # [r, sb, 8, 8]

    # hi1: k-group-contiguous — byte k of sub-block s holds the high bits of
    # values j = 4b+k, bit b (kernel ORs (hi<<2) into the lo2 k-groups).
    hk = hi1.reshape(rows, nsb, Q3S_SUBBLOCKS, 8, 4).astype(np.uint32)  # [..., b, k]
    hb = np.zeros((rows, nsb, Q3S_SUBBLOCKS, 4), dtype=np.uint32)
    for b in range(8):
        hb |= hk[:, :, :, b, :] << np.uint32(b)
    packed_hi = hb.astype(np.uint8)                            # [r, sb, 8, 4]

    def nibbles(v: np.ndarray) -> np.ndarray:
        v32 = v.reshape(rows, nsb, Q3S_SUBBLOCKS).astype(np.uint32)
        return (v32[..., 0::2] | (v32[..., 1::2] << 4)).astype(np.uint8)

    sb = np.concatenate(
        [
            packed_lo.reshape(rows, nsb, 64),
            packed_hi.reshape(rows, nsb, 32),
            nibbles(sc),
            nibbles(mn),
            np.frombuffer(d16.astype(np.float16).tobytes(), dtype=np.uint8).reshape(rows, nsb, 2),
            np.frombuffer(dmin16.astype(np.float16).tobytes(), dtype=np.uint8).reshape(rows, nsb, 2),
            np.frombuffer(m16.astype(np.float16).tobytes(), dtype=np.uint8).reshape(rows, nsb, 2),
        ],
        axis=2,
    )
    return sb.tobytes()


def dequantize_q3s_rows(buf: bytes, rows: int, cols: int) -> np.ndarray:
    """Reference decoder — the exact arithmetic the kernel implements."""
    if cols % Q3S_SUPERBLOCK != 0:
        raise SystemExit(f"q3s decode: cols {cols} not a multiple of 256")
    nsb = cols // Q3S_SUPERBLOCK
    raw = np.frombuffer(buf, dtype=np.uint8).reshape(rows, nsb, Q3S_SUPERBLOCK_BYTES)
    lo_b = raw[..., :64].reshape(rows, nsb, Q3S_SUBBLOCKS, 8)
    lo2 = np.stack(
        [(lo_b >> (2 * k)) & 3 for k in range(4)], axis=-1
    ).reshape(rows, nsb, Q3S_SUBBLOCKS, 32)

    # hi plane: byte k of sub-block s, bit b -> high bit of value j = 4b+k.
    hb = raw[..., 64:96].reshape(rows, nsb, Q3S_SUBBLOCKS, 4)  # [..., k]
    bits = np.unpackbits(hb, axis=-1, bitorder="little")  # [..., 8k+b]
    bits = bits.reshape(rows, nsb, Q3S_SUBBLOCKS, 4, 8)  # [..., k, b]
    hi1 = np.transpose(bits, (0, 1, 2, 4, 3)).reshape(rows, nsb, Q3S_SUBBLOCKS, 32)

    code = (lo2 | (hi1 << 2)).astype(np.float32)

    def nibbles(v: np.ndarray) -> np.ndarray:
        lo = (v & 15)[..., None]
        hi = (v >> 4)[..., None]
        return np.concatenate([lo, hi], axis=-1).reshape(rows, nsb, Q3S_SUBBLOCKS, 1).astype(np.float32)

    sc = nibbles(raw[..., 96:100])
    mn = nibbles(raw[..., 100:104])
    d = raw[..., 104:106].copy().view(np.float16).astype(np.float32).reshape(rows, nsb, 1, 1)
    dmin = raw[..., 106:108].copy().view(np.float16).astype(np.float32).reshape(rows, nsb, 1, 1)
    m = raw[..., 108:110].copy().view(np.float16).astype(np.float32).reshape(rows, nsb, 1, 1)
    return (d * sc * code + m + dmin * mn).reshape(rows, cols)


# ---------------------------------------------------------------------------
# Streaming MoE pack builder (2026-11-06)
# ---------------------------------------------------------------------------
#
# `build_pack` materialises every tensor AND every stacked section in RAM.
# For MoE models that is fatal on ordinary workstations: OLMoE-1B-7B is 6.9B
# params — ~14 GB as FP16 in the tensor dict plus ~8.6 GB f32 expert stacks
# (observed 2026-11-06: conversion froze the host into a forced reboot).
# `build_pack_moe_streaming` writes the SAME pack v4 byte layout (parity
# pinned by tests/python/test_moe_pack_streaming.py) while holding at most
# one layer-slice at a time: Q4 rows are independent by construction, so
# quantizing per layer and concatenating is byte-identical to quantizing the
# whole stacked matrix.
#
# `provider(name)` loads ONE tensor on demand (the GGUF path dequantizes
# from its memmap per call) and the result is dropped after use.  Expert
# tensors are requested per LAYER in pre-stacked form:
#   "model.layers.{i}.mlp.experts.gate_proj.weight"  [E, hidden, dim]
# (exactly the shape gguf_to_nxllm produces from GGUF's 3-D ffn_*_exps).
def build_pack_moe_streaming(
    config: dict,
    provider,  # Callable[[str], Optional[np.ndarray]]
    pieces: list[tuple[float, bytes, int]],
    max_piece_len: int,
    arch: str,
    family: str,
    bpe_merges: Iterable[tuple[int, int, int, int]] = (),
    tokenizer_kind_override: Optional[int] = None,
    embed_precision: str = "q4_0",
    expert_quant: str = "q4_0",  # "q4_0" | "q2s" (experts only; 2026-11-07)
    out=None,  # binary file-like; required
) -> int:
    if out is None:
        raise SystemExit("build_pack_moe_streaming requires an output stream")
    if arch != "olmoe":
        raise SystemExit(f"streaming MoE builder supports olmoe only, got {arch!r}")
    if expert_quant not in ("q4_0", "q2s", "q3s"):
        raise SystemExit(f"expert_quant must be q4_0|q2s|q3s, got {expert_quant!r}")
    arch_cfg = ARCH_DEFAULTS[arch]

    dim = int(config["hidden_size"])
    hidden_dim = int(config["intermediate_size"])  # per-expert FFN width
    layers = int(config["num_hidden_layers"])
    heads = int(config["num_attention_heads"])
    kv_heads = int(config.get("num_key_value_heads", heads))
    vocab_size = int(config["vocab_size"])
    seq_len = int(config.get("max_position_embeddings", 256))
    bos_token = int(config.get("bos_token_id", 1))
    eos_token = int(config.get("eos_token_id", 2))
    unk_token = int(config.get("unk_token_id", 0))
    num_experts = int(config.get("num_experts") or 0)
    num_experts_per_tok = int(config.get("num_experts_per_tok") or 0)
    if num_experts <= 0 or not (0 < num_experts_per_tok <= num_experts):
        raise SystemExit(
            f"MoE geometry invalid: num_experts={num_experts} "
            f"num_experts_per_tok={num_experts_per_tok}"
        )
    norm_topk_prob = bool(config.get("norm_topk_prob") or False)

    def need(name: str) -> np.ndarray:
        arr = provider(name)
        if arr is None:
            raise SystemExit(f"missing tensor: {name}")
        return np.asarray(arr, dtype=np.float32)

    tokenizer_kind = (
        int(tokenizer_kind_override)
        if tokenizer_kind_override is not None
        else int(arch_cfg["tokenizer_kind"])
    )

    # MoE v1: untied embeddings only (OLMoE ships a separate lm_head).
    lm_head_probe = provider("lm_head.weight")
    if lm_head_probe is None:
        raise SystemExit("MoE packs require a separate lm_head.weight (tied embeddings unsupported)")
    del lm_head_probe

    head_dim = int(config.get("head_dim") or 0) or (dim // heads)
    rope_theta = float(config.get("rope_theta", 10_000.0))
    rope_theta_x1000 = encode_rope_theta(rope_theta)
    head_dim_field = int(config.get("head_dim", dim // heads))
    model_card_hash = zlib.crc32(family.encode("utf-8")) & 0xFFFFFFFF

    header = struct.pack(
        "<8s20I",
        PACK_MAGIC,
        PACK_VERSION_V4,
        ARCH_LLAMA,
        {
            "q2s": QUANT_MOE_Q2S,
            "q3s": QUANT_MOE_Q3S,
        }.get(expert_quant, QUANT_Q4_ROW32),
        dim,
        hidden_dim,
        layers,
        heads,
        kv_heads,
        vocab_size,
        seq_len,
        bos_token,
        eos_token,
        unk_token,
        0,  # shared_classifier = 0 (untied; lm_head always emitted)
        len(pieces),
        max_piece_len,
        0,
        0,
        0,
        0,
    )
    model_arch = struct.pack(
        "<16I",
        int(arch_cfg["arch_kind"]),
        int(arch_cfg["act_fn"]),
        int(arch_cfg["norm_kind"]),
        rope_theta_x1000,
        int(arch_cfg["rope_scaling_kind"]),
        int(arch_cfg["rope_scaling_factor_x1000"]),
        int(arch_cfg["swa_window"]),
        int(arch_cfg["swa_pattern"]),
        0,  # tie_embeds
        int(arch_cfg["final_logit_softcap_x1000"]),
        int(arch_cfg["attn_logit_softcap_x1000"]),
        head_dim_field,
        model_card_hash,
        tokenizer_kind,
        vocab_size,
        1 if embed_precision == "f16" else 0,
    )
    name_bytes = family.encode("utf-8")
    if len(name_bytes) > MODEL_CARD_NAME_MAX:
        raise SystemExit(
            f"family name too long for the model card ({len(name_bytes)} > "
            f"{MODEL_CARD_NAME_MAX}): {family!r}"
        )
    pad = (-(4 + len(name_bytes))) % 4
    model_card = struct.pack("<I", len(name_bytes)) + name_bytes + b"\x00" * pad
    moe_block = struct.pack(
        "<4I", num_experts, num_experts_per_tok, 1 if norm_topk_prob else 0, 0
    )

    written = 0
    # Incremental pack CRC (see PACK_CRC32_FIELD_OFF): the first emit is the
    # header, whose CRC field (bytes 72..76) is fed as zeros; everything else
    # feeds through verbatim.  Patched into the header at the end via seek
    # (the gguf_to_nxllm sink is a real file).
    pack_crc = 0
    first_emit = True

    def emit(data: bytes) -> None:
        nonlocal written, pack_crc, first_emit
        out.write(data)
        written += len(data)
        if first_emit:
            zeroed = data[:PACK_CRC32_FIELD_OFF] + b"\x00" * 4 + data[PACK_CRC32_FIELD_OFF + 4 :]
            pack_crc = zlib.crc32(zeroed, pack_crc)
            first_emit = False
        else:
            pack_crc = zlib.crc32(data, pack_crc)

    emit(header)
    emit(model_arch)
    emit(model_card)
    emit(moe_block)
    emit(encode_tokenizer_section(pieces, tokenizer_kind, bpe_merges))

    # ── Norm sections (small: layers*dim f32 each) ───────────────────────
    for template in (
        "model.layers.{index}.input_layernorm.weight",
        "model.layers.{index}.post_attention_layernorm.weight",
    ):
        stacked = np.concatenate([need(template.format(index=i)) for i in range(layers)])
        emit(encode_f32_array(stacked))
        del stacked
    emit(encode_f32_array(need("model.norm.weight")))
    # OLMoE full-dim QK norms (same wire position as Gemma 3's section).
    # 2026-11-09 fix: the q/k WEIGHT rows are RoPE-permuted (neox→interleaved)
    # below, so the norm's per-dimension weights must be permuted identically —
    # RMSNorm's rms is permutation-invariant but the weight multiply is not.
    # Unpermuted norms degraded attention progressively with prompt length
    # Unpermuted norms degraded attention progressively with prompt length
    # (whitespace/empty answers past ~40 tokens; llama.cpp answered the same
    # prompt bytes correctly).
    for template, n_heads in (
        ("model.layers.{index}.self_attn.q_norm.weight", heads),
        ("model.layers.{index}.self_attn.k_norm.weight", kv_heads),
    ):
        stacked = np.concatenate([need(template.format(index=i)) for i in range(layers)])
        stacked = permute_rope_rows(stacked.reshape(-1, 1), n_heads, head_dim).reshape(-1)
        emit(encode_f32_array(stacked))
        del stacked

    # ── Weight sections, quantized per row-chunk or per layer ────────────
    EMBED_CHUNK_ROWS = 4096

    def emit_q4_chunked(matrix: np.ndarray, name: str) -> None:
        rows = matrix.shape[0]
        for r0 in range(0, rows, EMBED_CHUNK_ROWS):
            emit(quantize_q4_rows(matrix[r0 : r0 + EMBED_CHUNK_ROWS], name=name))

    embed = need("model.embed_tokens.weight")
    if embed_precision == "f16":
        emit(np.asarray(embed, dtype=np.float32).astype(np.float16).tobytes(order="C"))
    else:
        emit_q4_chunked(embed, "embed_tokens")
    del embed

    # Attention projections: per layer (permute q/k rows neox→interleaved
    # BEFORE quantization; Q4 rows are independent so per-layer quantize is
    # byte-identical to quantizing the full stack).  PROJECTION-OUTER,
    # layer-inner: the wire format stacks all layers of wq, then all of wk,
    # then wv, then wo (kernel `parse_pack` reads them in that order).
    for proj in ("q_proj", "k_proj", "v_proj", "o_proj"):
        for i in range(layers):
            name = f"model.layers.{i}.self_attn.{proj}.weight"
            w = need(name)
            if proj == "q_proj":
                w = permute_rope_rows(w, heads, head_dim)
            elif proj == "k_proj":
                w = permute_rope_rows(w, kv_heads, head_dim)
            emit(quantize_q4_rows(w, name=f"{proj} L{i}"))
            del w

    # MoE tensors — wire order router, gate, down, up; each stacked across
    # ALL layers (layer-major / expert-minor).  Expert stacks arrive
    # [E, out, in] per layer.
    for i in range(layers):
        router = need(f"model.layers.{i}.mlp.gate.weight")
        if router.shape[0] != num_experts:
            raise SystemExit(
                f"model.layers.{i}.mlp.gate.weight rows {router.shape[0]} != num_experts {num_experts}"
            )
        emit(quantize_q4_rows(router, name=f"moe router L{i}"))
        del router
    for proj in ("gate_proj", "down_proj", "up_proj"):
        for i in range(layers):
            name = f"model.layers.{i}.mlp.experts.{proj}.weight"
            stacked = need(name)
            if stacked.ndim != 3 or stacked.shape[0] != num_experts:
                raise SystemExit(
                    f"{name}: expected [num_experts, out, in], got {stacked.shape}"
                )
            flat = stacked.reshape(-1, stacked.shape[-1])
            if expert_quant == "q2s":
                emit(quantize_q2s_rows(flat, name=f"moe {proj} L{i}"))
            elif expert_quant == "q3s":
                emit(quantize_q3s_rows(flat, name=f"moe {proj} L{i}"))
            else:
                emit(quantize_q4_rows(flat, name=f"moe {proj} L{i}"))
            del stacked, flat

    emit_q4_chunked(need("lm_head.weight"), "lm_head")
    # Stamp the body CRC into the header's reserved[0] (see
    # PACK_CRC32_FIELD_OFF) so the engine can verify the resident load.
    try:
        out.seek(PACK_CRC32_FIELD_OFF)
        out.write(struct.pack("<I", pack_crc & 0xFFFFFFFF))
        out.seek(0, 2)
    except (OSError, AttributeError):
        pass  # non-seekable sink: ship without the CRC (field stays 0)
    return written



def shard_pack(pack: bytes, host_out_dir: pathlib.Path, edge_dir: str, manifest_name: str, family: str, shard_size: int) -> None:
    host_out_dir.mkdir(parents=True, exist_ok=True)
    shard_paths: list[str] = []

    shard_count = int(math.ceil(len(pack) / shard_size))
    stem = manifest_name.rsplit(".", 1)[0]
    for index in range(shard_count):
        start = index * shard_size
        end = min(len(pack), start + shard_size)
        shard_name = f"{stem}.{index:03d}.bin"
        shard_host_path = host_out_dir / shard_name
        shard_host_path.write_bytes(pack[start:end])
        shard_paths.append(f"{edge_dir.rstrip('/')}/{shard_name}")

    manifest_lines = [
        f"format=nxllm-manifest-v1",
        f"family={family}",
        f"pack_bytes={len(pack)}",
        f"shard_count={len(shard_paths)}",
    ]
    for index, shard_path in enumerate(shard_paths):
        manifest_lines.append(f"shard{index}={shard_path}")
    (host_out_dir / manifest_name).write_text("\n".join(manifest_lines) + "\n", encoding="utf-8")


def main() -> None:
    args = parse_args()
    config = read_json(args.config)
    arch = detect_arch(config, args.arch)
    dense_quant = args.dense_quant or ("t2" if arch == "bitnet" else "q4_0")
    if arch == "bitnet":
        # "bitlinear" checkpoints DIVIDE by weight_scale; this packer and the
        # kernel implement the multiplying "autobitlinear" form only.
        linear = (config.get("quantization_config") or {}).get("linear_class")
        if linear != "autobitlinear":
            raise SystemExit(f"unsupported BitNet linear_class {linear!r} (need autobitlinear)")
    tensors = load_safetensors(str(args.safetensors), raw_u8=arch == "bitnet")

    total_params = sum(int(np.prod(array.shape)) for array in tensors.values())
    if total_params > args.max_params:
        raise SystemExit(
            f"checkpoint is too large for this packer target: {total_params} params > {args.max_params}"
        )

    if args.tokenizer_json is not None:
        pieces, max_piece_len, merges = load_tokenizer_json(
            args.tokenizer_json, int(config["vocab_size"])
        )
    else:
        pieces, max_piece_len = load_tokenizer(args.tokenizer_model)
        merges = []
    pack = build_pack(
        config=config,
        tensors=tensors,
        pieces=pieces,
        max_piece_len=max_piece_len,
        arch=arch,
        tie_embeds_override=args.tie_embeds,
        family=args.family,
        dense_quant=dense_quant,
        bpe_merges=merges,
        consume_tensors=True,
    )

    if args.flat_out is not None:
        args.flat_out.parent.mkdir(parents=True, exist_ok=True)
        args.flat_out.write_bytes(pack)
        print(f"family={args.family}")
        print(f"pack_bytes={len(pack)}")
        print(f"flat_out={args.flat_out}")
        return

    shard_pack(
        pack=pack,
        host_out_dir=args.host_out_dir,
        edge_dir=args.edge_dir,
        manifest_name=args.manifest_name,
        family=args.family,
        shard_size=args.shard_size,
    )

    manifest_host_path = args.host_out_dir / args.manifest_name
    print(f"family={args.family}")
    print(f"pack_bytes={len(pack)}")
    print(f"manifest_host={manifest_host_path}")
    print(f"manifest_edge={args.edge_dir.rstrip('/')}/{args.manifest_name}")


if __name__ == "__main__":
    main()
