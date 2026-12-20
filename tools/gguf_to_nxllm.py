#!/usr/bin/env python3
"""Convert a GGUF file to a canonical NexusAI .nxllm v2 pack.

Re-dequantizes any source quant (F32, F16, BF16, Q4_0, Q4_1, Q5_0, Q5_1, Q8_0,
Q4_K, Q5_K, Q6_K, Q8_K, ...) back to FP32, then re-quantizes to the hardened
NexusAI Q4 row-32 format via `pack_llm_v2.build_pack(...)`. The kernel only
sees the hardened .nxllm format — GGUF is never read by the kernel.

The conversion path is:

    GGUF file
        ├── metadata (KV pairs)        → HuggingFace-style config dict
        ├── tokenizer.ggml.{tokens, scores, token_type, ...}
        │                              → (score, bytes) piece list
        └── tensors (n×Q4_0 / n×F16…)  → gguf.dequantize() → FP32 tensors
                                       → renamed GGUF → HuggingFace
                                       → pack_llm_v2.build_pack(...)
                                       → .nxllm v2 pack (canonical Q4 row-32)

Audit:
    A `<out>.audit.json` sidecar is written next to the output pack. It records
    the SHA-256 of the source GGUF so a later loader (or auditor) can prove the
    canonical pack derives from a specific upstream artefact.

Supported architectures (--arch): llama, gemma2, phi3, qwen2 — mirrors
`pack_llm_v2.py`'s ARCH_DEFAULTS. Tokenizer kinds are taken from the GGUF
`tokenizer.ggml.model` field but ultimately governed by the arch's default in
`ARCH_DEFAULTS` (the kernel-side `TokenizerKind` enum is the source of truth).

Usage:
    python3 tools/gguf_to_nxllm.py in.gguf --arch llama --out edge.nxllm

Dependencies:
    pip install gguf numpy
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import pathlib
import sys
from typing import Optional

import numpy as np

try:
    import gguf
except ImportError as exc:  # pragma: no cover - host environment dependent
    raise SystemExit("missing dependency: pip install gguf") from exc


# Import `pack_llm_v2` by file path so this tool works regardless of whether
# tools/ is on PYTHONPATH or invoked from a different CWD.
_TOOLS_DIR = pathlib.Path(__file__).resolve().parent
_PACK_PATH = _TOOLS_DIR / "pack_llm_v2.py"
_spec = importlib.util.spec_from_file_location("pack_llm_v2", str(_PACK_PATH))
if _spec is None or _spec.loader is None:  # pragma: no cover - defensive
    raise SystemExit(f"failed to load {_PACK_PATH}")
_pack_llm_v2 = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_pack_llm_v2)


# Architectures we will emit. Mirrors `pack_llm_v2.ARCH_DEFAULTS`. GGUF's
# `general.architecture` uses the same short names ("llama", "gemma2", "phi3",
# "qwen2") so no remapping is needed beyond rejection.
SUPPORTED_ARCHES = sorted(_pack_llm_v2.ARCH_DEFAULTS.keys())


def _field_value(field: "gguf.ReaderField"):
    """Decode a single-value (non-array) ReaderField into a Python scalar.

    GGUF stores each KV entry as (key_len:u64, key_bytes, value_type:u32,
    value_bytes...). `ReaderField.parts` is a list of memmap slices into those
    bytes; `ReaderField.data` is the list of indices into `parts` that hold
    the *value* (parts[0..3] are key metadata).
    """
    if not field.data:
        return None
    last_type = field.types[-1] if field.types else None
    idx = field.data[0]
    raw = field.parts[idx]
    if last_type == gguf.GGUFValueType.STRING:
        return bytes(raw).decode("utf-8", errors="replace")
    if last_type == gguf.GGUFValueType.BOOL:
        return bool(int(raw[0]))
    # numeric: the memmap is a 1-element ndarray of the right dtype
    return raw.tolist()[0]


def _field_array_strings(field: "gguf.ReaderField") -> list[bytes]:
    """Decode an ARRAY-of-STRING field into a list of raw byte strings."""
    out: list[bytes] = []
    for idx in field.data:
        out.append(bytes(field.parts[idx]))
    return out


def _field_array_numeric(field: "gguf.ReaderField") -> list:
    """Decode an ARRAY-of-numeric field into a Python list."""
    out: list = []
    for idx in field.data:
        out.append(field.parts[idx].tolist()[0])
    return out


def _read_metadata(reader: "gguf.GGUFReader") -> tuple[str, dict]:
    """Pull the GGUF KV block into (gguf_arch, hf_style_config_dict).

    The returned config dict mirrors HuggingFace's `config.json` so it can feed
    `pack_llm_v2.build_pack(...)` unmodified.
    """
    arch_field = reader.fields.get("general.architecture")
    if arch_field is None:
        raise SystemExit("GGUF is missing required field: general.architecture")
    arch = _field_value(arch_field)
    if arch not in SUPPORTED_ARCHES:
        raise SystemExit(
            f"GGUF architecture {arch!r} is not in the TOP-5 allowlist "
            f"({SUPPORTED_ARCHES}); pass --arch to override only if you know the "
            "tensor naming is compatible"
        )

    def _opt(key: str):
        f = reader.fields.get(key)
        return None if f is None else _field_value(f)

    def _req(key: str):
        v = _opt(key)
        if v is None:
            raise SystemExit(f"GGUF is missing required field: {key}")
        return v

    cfg: dict = {
        "hidden_size": int(_req(f"{arch}.embedding_length")),
        "intermediate_size": int(_req(f"{arch}.feed_forward_length")),
        "num_hidden_layers": int(_req(f"{arch}.block_count")),
        "num_attention_heads": int(_req(f"{arch}.attention.head_count")),
        "num_key_value_heads": int(
            _opt(f"{arch}.attention.head_count_kv")
            or _req(f"{arch}.attention.head_count")
        ),
        "vocab_size": 0,  # filled below from the tokenizer block
        "max_position_embeddings": int(
            _opt(f"{arch}.context_length") or 2048
        ),
        "rope_theta": float(_opt(f"{arch}.rope.freq_base") or 10000.0),
        "bos_token_id": int(_opt("tokenizer.ggml.bos_token_id") or 1),
        "eos_token_id": int(_opt("tokenizer.ggml.eos_token_id") or 2),
        "unk_token_id": int(_opt("tokenizer.ggml.unk_token_id") or 0),
    }
    head_dim = _opt(f"{arch}.attention.key_length")
    if head_dim is not None:
        cfg["head_dim"] = int(head_dim)
    # Phi-3.5 LongRope: HF stores `original_max_position_embeddings`
    # (the "short" context, 4096 for Phi-3.5-mini) and a precomputed
    # attention-temperature factor `sqrt(1 + log(scale)/log(orig))`.
    # The per-pair short_factor / long_factor arrays ship as two F32
    # tensors (`rope_factors_short.weight`, `rope_factors_long.weight`),
    # picked up directly in `_read_tensors` below.
    if arch == "phi3":
        orig_ctx = _opt(f"{arch}.rope.scaling.original_context_length")
        if orig_ctx is not None:
            cfg["rope_scaling_original_max"] = int(orig_ctx)
        attn_factor = _opt(f"{arch}.rope.scaling.attn_factor")
        if attn_factor is not None:
            cfg["rope_scaling_attn_factor"] = float(attn_factor)
    # OLMoE (MoE, pack v4): expert counts drive the router/expert stack
    # geometry in build_pack.  `feed_forward_length` is the PER-EXPERT FFN
    # width for olmoe (llama.cpp writes intermediate_size there).
    # norm_topk_prob is not a llama.cpp GGUF key for olmoe (its
    # `build_olmoe` hardcodes norm_w=false, matching the HF config's
    # norm_topk_prob=false); honour it if a future converter writes one.
    if arch == "olmoe":
        cfg["num_experts"] = int(_req(f"{arch}.expert_count"))
        cfg["num_experts_per_tok"] = int(_req(f"{arch}.expert_used_count"))
        ntp = _opt(f"{arch}.expert_norm_topk_prob")
        cfg["norm_topk_prob"] = bool(ntp) if ntp is not None else False
    return arch, cfg


def _read_tokenizer_model_string(reader: "gguf.GGUFReader") -> Optional[str]:
    """Read the GGUF `tokenizer.ggml.model` metadata string.

    Values observed in the wild:
      "llama"   → SentencePiece-trained vocab (Llama 1/2/TinyLlama,
                  Phi-3.5, Gemma 2)
      "gpt2"    → HuggingFace byte-level BPE vocab (Llama 3.x, Qwen 2.x)
      "bert"    → WordPiece (not currently supported)
      None      → field absent

    Combined with the user's `--arch` choice this disambiguates the
    five `TokenizerKind` variants without needing to ship per-arch
    config files.
    """
    field = reader.fields.get("tokenizer.ggml.model")
    if field is None or len(field.parts) < 5:
        return None
    try:
        return bytes(field.parts[4]).decode("utf-8")
    except (UnicodeDecodeError, IndexError):
        return None


def _resolve_tokenizer_kind(arch: str, tokenizer_model: Optional[str]) -> Optional[int]:
    """Map (arch, GGUF tokenizer.ggml.model) → kernel TokenizerKind.

    Returns None when the arch's default should be used (e.g. when the
    GGUF field is missing, or when the (arch, model) pair has no
    deterministic mapping).  When this returns a value, it overrides
    the arch's `default_tokenizer_kind` in `pack_llm_v2.ARCH_DEFAULTS`.

    The mapping below is the standard convention used by llama.cpp and
    the HuggingFace tokenizer ecosystem:
      llama + "llama" → SpLlama1     (TinyLlama, Llama 1/2)
      llama + "gpt2"  → HfBpeLlama3  (Llama 3.x — different tokenizer!)
      gemma2 + "llama" → SpGemma
      phi3   + "llama" → SpLlama2
      qwen2  + "gpt2"  → HfBpeQwen2
    """
    if tokenizer_model is None:
        return None
    key = (arch, tokenizer_model)
    return {
        ("llama", "llama"): 1,  # SpLlama1
        ("llama", "gpt2"): 4,   # HfBpeLlama3 — Llama 3.x
        ("phi3", "llama"): 2,   # SpLlama2
        ("gemma2", "llama"): 3, # SpGemma
        ("qwen2", "gpt2"): 5,   # HfBpeQwen2
        ("qwen3", "gpt2"): 5,   # HfBpeQwen2 - Qwen 3 keeps the Qwen 2 BPE
        ("olmoe", "gpt2"): 6,   # HfBpeGptNeox — OLMoE (GPT-NeoX byte-level BPE)
    }.get(key)


def _read_tokenizer(
    reader: "gguf.GGUFReader",
    vocab_size_hint: int,
) -> tuple[list[tuple[float, bytes, int]], int]:
    """Decode the `tokenizer.ggml.*` block into the (score, raw_bytes, flags)
    shape expected by `pack_llm_v2.build_pack`.

    `flags` carries per-piece bits used by the kernel encoder:
      * bit 0 = `PIECE_FLAG_SPECIAL` — control / added / user-defined token
        (e.g. `<|im_start|>`).  The kernel longest-matches these as single
        IDs before running the byte-level BPE on the rest of the chunk.
        Without this bit the chat-template specials get byte-split into
        a dozen tokens each and the instruction-tuned model degenerates.
        Maps from GGUF `tokenizer.ggml.token_type` where values
        3 (CONTROL) / 4 (USER_DEFINED) / 6 (UNUSED) → special.
    """
    tok_field = reader.fields.get("tokenizer.ggml.tokens")
    if tok_field is None:
        raise SystemExit("GGUF is missing tokenizer.ggml.tokens")
    raw_tokens: list[bytes] = _field_array_strings(tok_field)

    scores_field = reader.fields.get("tokenizer.ggml.scores")
    if scores_field is not None:
        scores = _field_array_numeric(scores_field)
    else:
        scores = [0.0] * len(raw_tokens)

    type_field = reader.fields.get("tokenizer.ggml.token_type")
    if type_field is not None:
        types_list = [int(v) for v in _field_array_numeric(type_field)]
    else:
        types_list = [1] * len(raw_tokens)  # default NORMAL

    if len(scores) != len(raw_tokens) or len(types_list) != len(raw_tokens):
        raise SystemExit(
            f"tokenizer block inconsistent: {len(raw_tokens)} tokens but "
            f"{len(scores)} scores / {len(types_list)} types"
        )

    SPECIAL_TYPES = {3, 4, 6}  # CONTROL / USER_DEFINED / UNUSED
    pieces: list[tuple[float, bytes, int]] = [
        (float(s), t, 1 if int(tp) in SPECIAL_TYPES else 0)
        for s, t, tp in zip(scores, raw_tokens, types_list)
    ]
    max_piece_len = max((len(p) for _, p, _ in pieces), default=0)
    return pieces, max_piece_len


def _read_bpe_merges(
    reader: "gguf.GGUFReader",
    raw_tokens: list[bytes],
) -> list[tuple[int, int, int, int]]:
    """Decode `tokenizer.ggml.merges` into the kernel-ready
    `(left_id, right_id, merged_id, rank)` tuples.

    GGUF stores BPE merges as an array of strings shaped `"left right"`
    (single ASCII space separator).  At each rank we look up the left
    and right pieces in the vocab, concatenate the two byte sequences,
    look that up too — the result is the merged token id.  Any merge
    whose components are not all present in the vocab is dropped (rare,
    happens for tokens that were removed post-training).

    Returns an empty list when the GGUF has no merges field (every
    SentencePiece-trained model).
    """
    merges_field = reader.fields.get("tokenizer.ggml.merges")
    if merges_field is None:
        return []
    raw_merges = _field_array_strings(merges_field)
    # Build reverse vocab: bytes -> id.  raw_tokens is positional so the
    # index IS the token id.
    vocab = {t: i for i, t in enumerate(raw_tokens)}
    out: list[tuple[int, int, int, int]] = []
    for rank, merge_bytes in enumerate(raw_merges):
        # Each merge is `<left> <right>` with a single ASCII space.
        parts = merge_bytes.split(b" ", 1)
        if len(parts) != 2:
            continue
        left, right = parts
        l_id = vocab.get(left)
        r_id = vocab.get(right)
        m_id = vocab.get(left + right)
        if l_id is None or r_id is None or m_id is None:
            continue
        out.append((l_id, r_id, m_id, rank))
    return out


# ---------------------------------------------------------------------------
# Tensor name mapping: GGUF → HuggingFace
# ---------------------------------------------------------------------------
#
# pack_llm_v2.build_pack(...) consumes HuggingFace-style names. We rename
# GGUF's flat layout (`blk.{i}.attn_q.weight`) to HF's nested form
# (`model.layers.{i}.self_attn.q_proj.weight`) before handing tensors over.

_BLOCK_SUFFIX_MAP: dict[str, str] = {
    "attn_q.weight":      "self_attn.q_proj.weight",
    "attn_k.weight":      "self_attn.k_proj.weight",
    "attn_v.weight":      "self_attn.v_proj.weight",
    "attn_output.weight": "self_attn.o_proj.weight",
    "attn_norm.weight":   "input_layernorm.weight",
    "ffn_gate.weight":    "mlp.gate_proj.weight",
    "ffn_up.weight":      "mlp.up_proj.weight",
    "ffn_down.weight":    "mlp.down_proj.weight",
    "ffn_norm.weight":    "post_attention_layernorm.weight",
    # Qwen 2 family adds per-head bias on the Q/K/V projections (Llama
    # and Gemma 2 don't).  Reference: `transformers/models/qwen2/
    # modeling_qwen2.py:Qwen2Attention.__init__` sets `bias=True` on
    # q_proj/k_proj/v_proj.  These are 1-D FP32 vectors (~200 KB total
    # across all layers of Qwen 2.5 1.5B), packed alongside the weight
    # tensors so the kernel can read them at load time.
    "attn_q.bias":        "self_attn.q_proj.bias",
    "attn_k.bias":        "self_attn.k_proj.bias",
    "attn_v.bias":        "self_attn.v_proj.bias",
    # Gemma 2 layer has 4 norms (vs Llama's 2): the standard pair
    # (input_layernorm + post_attention_layernorm) is supplemented by
    # post_attention_norm (POST-attn, applied to attention output) and
    # post_ffw_norm (POST-FFN, applied to MLP output).  These are the
    # tensors Gemma 2's reference forward applies in
    # `Gemma2DecoderLayer.forward()`.  Llama family GGUFs don't ship
    # these tensors so the mapping is no-op for non-Gemma packs.  HF
    # canonical names per `transformers/models/gemma2/modeling_gemma2.py`.
    "post_attention_norm.weight": "post_attention_layernorm_gemma.weight",
    "post_ffw_norm.weight":       "post_feedforward_layernorm_gemma.weight",
    # Gemma 3 / MedGemma: per-layer RmsNorm applied to Q and K projections
    # AFTER the matvec but BEFORE RoPE.  Stabilises attention enough that
    # Gemma 3 drops the attn_logit_softcap that Gemma 2 needed.
    "attn_q_norm.weight":         "self_attn.q_norm.weight",
    "attn_k_norm.weight":         "self_attn.k_norm.weight",
    # MoE (OLMoE, pack v4): per-layer softmax router plus the stacked
    # per-expert SwiGLU tensors.  The *_exps tensors are 3-D in GGUF
    # ([in, out, expert]); `_dequantize_tensor` reverses dims, so they land
    # as [expert, out, in] — exactly what pack_llm_v2's MoE stacker
    # consumes.  OLMoE also carries attn_q_norm/attn_k_norm (full-dim),
    # already mapped above.
    "ffn_gate_inp.weight":        "mlp.gate.weight",            # router
    "ffn_gate_exps.weight":       "mlp.experts.gate_proj.weight",
    "ffn_up_exps.weight":         "mlp.experts.up_proj.weight",
    "ffn_down_exps.weight":       "mlp.experts.down_proj.weight",
}

_TOP_LEVEL_MAP: dict[str, str] = {
    "token_embd.weight":  "model.embed_tokens.weight",
    "output_norm.weight": "model.norm.weight",
    "output.weight":      "lm_head.weight",
}


def _gguf_name_to_hf(name: str) -> Optional[str]:
    """Translate a GGUF tensor name to its HuggingFace equivalent, or return
    None if the tensor is irrelevant (e.g. rope precomputed tables that the
    kernel rebuilds at load time)."""
    if name in _TOP_LEVEL_MAP:
        return _TOP_LEVEL_MAP[name]
    if name.startswith("blk."):
        # `blk.{i}.{rest}`
        try:
            _, idx_str, *rest = name.split(".", 2)
            rest_str = rest[0] if rest else ""
        except ValueError:
            return None
        suffix = _BLOCK_SUFFIX_MAP.get(rest_str)
        if suffix is None:
            return None
        return f"model.layers.{int(idx_str)}.{suffix}"
    return None


def _dequantize_tensor(t: "gguf.ReaderTensor") -> np.ndarray:
    """Dequantize any GGUF tensor and return it as FP16.

    `gguf.dequantize` handles every quant the library supports (Q4_0, Q4_1,
    Q5_0/1, Q8_0, Q4_K, Q5_K, Q6_K, Q8_K, IQ*, F16, BF16, F32, ...).  We
    immediately downcast to FP16 so the in-memory tensor dict for a 3-4 B
    model is ~7-8 GB instead of ~15 GB (Phi-3.5 mini at FP32 OOMs on
    16 GB hosts).  The packer's `require_tensor` lazily upcasts to FP32
    at quantization time, so per-tensor peak is only the largest single
    weight matrix.  FP16 precision (~1e-3) is below the Q4 row-32
    quantization grain, so no measurable quality loss.
    """
    qtype = t.tensor_type
    data = t.data
    if qtype == gguf.GGMLQuantizationType.F32:
        arr = np.asarray(data, dtype=np.float32).astype(np.float16, copy=False)
    elif qtype == gguf.GGMLQuantizationType.F16:
        arr = np.asarray(data, dtype=np.float16)
    else:
        arr = gguf.dequantize(data, qtype).astype(np.float16, copy=False)

    # GGUF stores `shape` as [cols, rows, ...] — last axis fastest. NumPy
    # arrays are row-major, so reshape to `tuple(reversed(shape))` to get the
    # HuggingFace [rows, cols] order downstream code expects.
    target_shape = tuple(int(s) for s in reversed(list(t.shape)))
    return arr.reshape(target_shape)


def _split_fused_qkv(
    qkv: np.ndarray, num_heads: int, num_kv_heads: int, head_dim: int, tname: str
) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    """Split a Phi-3-style fused attn_qkv weight into separate q/k/v.

    GGUF stores the weight in [out_dim, in_dim] order (after our reshape).
    out_dim partitions as:
      [0 : Q_size)             → Q
      [Q_size : Q+K_size)      → K
      [Q+K_size : Q+K+V_size)  → V
    """
    q_size = num_heads * head_dim
    k_size = num_kv_heads * head_dim
    v_size = num_kv_heads * head_dim
    expected = q_size + k_size + v_size
    if qkv.shape[0] != expected:
        raise SystemExit(
            f"fused {tname} has {qkv.shape[0]} output rows but expected "
            f"Q({q_size}) + K({k_size}) + V({v_size}) = {expected} "
            f"(num_heads={num_heads}, num_kv_heads={num_kv_heads}, "
            f"head_dim={head_dim}). Verify GGUF metadata."
        )
    return qkv[:q_size, :], qkv[q_size:q_size + k_size, :], qkv[q_size + k_size:, :]


def _split_fused_gate_up(
    gate_up: np.ndarray, intermediate_size: int, tname: str
) -> tuple[np.ndarray, np.ndarray]:
    """Split a Phi-3-style fused ffn_up (== HF gate_up_proj) weight.

    HF Phi-3 stores gate and up as one [2*intermediate, hidden] matrix
    where the first half is gate and the second half is up.
    """
    expected = 2 * intermediate_size
    if gate_up.shape[0] != expected:
        raise SystemExit(
            f"fused {tname} has {gate_up.shape[0]} output rows but expected "
            f"2*intermediate ({expected}, intermediate={intermediate_size}). "
            "Verify GGUF metadata (intermediate_size / feed_forward_length)."
        )
    return gate_up[:intermediate_size, :], gate_up[intermediate_size:, :]


def _read_tensors(reader: "gguf.GGUFReader", config: dict) -> dict[str, np.ndarray]:
    """Read every GGUF tensor, dequantize to FP32, and re-key to HF names.
    Tensors with no HF mapping are silently skipped (rope tables etc.).

    Handles Phi-3's fused `attn_qkv` and fused `ffn_up` (gate+up) tensors
    by splitting them into the separate q_proj/k_proj/v_proj and
    gate_proj/up_proj layouts the downstream packer expects.
    """
    num_heads = int(config.get("num_attention_heads", 0))
    num_kv_heads = int(config.get("num_key_value_heads", num_heads))
    hidden_size = int(config.get("hidden_size", 0))
    head_dim = int(config.get("head_dim") or 0) or (
        hidden_size // num_heads if num_heads > 0 else 0
    )
    intermediate_size = int(config.get("intermediate_size", 0))

    # Progress bar over the dequant phase.  Falls back to a plain
    # iterator if tqdm is somehow unavailable in the host env.
    try:
        from tqdm import tqdm as _tqdm
        tensor_iter = _tqdm(
            reader.tensors,
            desc="dequantize",
            unit="tensor",
            dynamic_ncols=True,
        )
    except ImportError:
        tensor_iter = reader.tensors

    out: dict[str, np.ndarray] = {}
    skipped: list[str] = []
    for t in tensor_iter:
        # --- Fused attn_qkv (Phi-3 family) -----------------------------
        if t.name.startswith("blk.") and t.name.endswith(".attn_qkv.weight"):
            try:
                parts = t.name.split(".")
                idx = int(parts[1])
            except (ValueError, IndexError):
                skipped.append(t.name)
                continue
            if num_heads == 0 or head_dim == 0:
                raise SystemExit(
                    f"GGUF has fused {t.name} but num_attention_heads or "
                    "head_dim are missing from metadata; cannot split QKV."
                )
            qkv = _dequantize_tensor(t)
            q, k, v = _split_fused_qkv(qkv, num_heads, num_kv_heads, head_dim, t.name)
            out[f"model.layers.{idx}.self_attn.q_proj.weight"] = q
            out[f"model.layers.{idx}.self_attn.k_proj.weight"] = k
            out[f"model.layers.{idx}.self_attn.v_proj.weight"] = v
            continue

        # --- Fused gate+up (Phi-3 family) ------------------------------
        # Phi-3 stores `ffn_up` as `[2*intermediate, hidden]` containing
        # gate concatenated with up.  Llama / Qwen / Gemma keep ffn_gate
        # and ffn_up as separate tensors and fall through to the regular
        # mapping below.
        if (
            t.name.startswith("blk.")
            and t.name.endswith(".ffn_up.weight")
            and intermediate_size > 0
        ):
            tensor = _dequantize_tensor(t)
            if tensor.shape[0] == 2 * intermediate_size:
                try:
                    idx = int(t.name.split(".")[1])
                except (ValueError, IndexError):
                    skipped.append(t.name)
                    continue
                gate, up = _split_fused_gate_up(tensor, intermediate_size, t.name)
                out[f"model.layers.{idx}.mlp.gate_proj.weight"] = gate
                out[f"model.layers.{idx}.mlp.up_proj.weight"] = up
                continue
            # Not fused — fall through to the normal mapping.

        # --- Phi-3.5 LongRope factor tables ----------------------------
        # GGUF ships these as top-level F32 tensors named
        # `rope_factors_{short,long}.weight`, shape [head_dim/2].
        # Surface them under stable HF-style names so the packer can
        # locate them via `require_tensor`.
        if t.name == "rope_factors_short.weight":
            out["model.rope_factors_short"] = _dequantize_tensor(t)
            continue
        if t.name == "rope_factors_long.weight":
            out["model.rope_factors_long"] = _dequantize_tensor(t)
            continue

        hf_name = _gguf_name_to_hf(t.name)
        if hf_name is None:
            skipped.append(t.name)
            continue
        out[hf_name] = _dequantize_tensor(t)
    if not out:
        raise SystemExit(
            "no convertible tensors found in GGUF; the file may use an unknown "
            f"naming scheme. Sample names: {[t.name for t in reader.tensors[:5]]}"
        )
    return out


def _compute_sha256(path: pathlib.Path) -> str:
    """Stream the input file through SHA-256 (kept O(buffer) so large GGUFs
    don't balloon RAM)."""
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def convert(
    gguf_path: pathlib.Path,
    arch_override: Optional[str],
    out_path: pathlib.Path,
    family: Optional[str],
    tie_embeds: str,
    max_params: int,
    embed_precision: str = "auto",
    moe_expert_quant: str = "q4_0",
    dense_quant: str = "q4_0",
) -> tuple[int, str, str]:
    """Run the full GGUF → .nxllm v2 conversion.

    Returns: (pack_bytes, gguf_sha256, resolved_arch).
    """
    sha = _compute_sha256(gguf_path)
    reader = gguf.GGUFReader(str(gguf_path))

    detected_arch, config = _read_metadata(reader)
    arch = arch_override or detected_arch
    if arch not in _pack_llm_v2.ARCH_DEFAULTS:
        raise SystemExit(
            f"--arch {arch!r} not in {sorted(_pack_llm_v2.ARCH_DEFAULTS.keys())}"
        )
    pieces, max_piece_len = _read_tokenizer(reader, config.get("vocab_size", 0))
    config["vocab_size"] = len(pieces)
    # Qwen 3 GGUFs carry no `tokenizer.ggml.bos_token_id` (add_bos_token is
    # false), so the generic fallback above would name token 1 as BOS.  The
    # HF config's bos_token_id is `<|endoftext|>`; look it up by its bytes.
    if arch_override in (None, "qwen3") and detected_arch == "qwen3" \
            and reader.fields.get("tokenizer.ggml.bos_token_id") is None:
        for idx, (_score, piece, _flags) in enumerate(pieces):
            if piece == b"<|endoftext|>":
                config["bos_token_id"] = idx
                break
    # Raw token bytes (positional → id) for the BPE merge converter.
    raw_token_bytes = [piece for _, piece, _flags in pieces]
    bpe_merges = _read_bpe_merges(reader, raw_token_bytes)
    # Tokenizer-kind auto-detection.  Without this override the packer
    # uses the arch default — which is wrong for Llama 3.x (default
    # SpLlama1, actual HfBpeLlama3).  Reads `tokenizer.ggml.model` from
    # the GGUF and maps (arch, model_str) → TokenizerKind.  Falls back
    # to the arch default when the field is missing or unmappable.
    tokenizer_model_str = _read_tokenizer_model_string(reader)
    tokenizer_kind_override = _resolve_tokenizer_kind(arch, tokenizer_model_str)
    if tokenizer_kind_override is not None:
        arch_default_kind = int(_pack_llm_v2.ARCH_DEFAULTS[arch]["tokenizer_kind"])
        if tokenizer_kind_override != arch_default_kind:
            print(
                f"tokenizer kind override: GGUF tokenizer.ggml.model="
                f"{tokenizer_model_str!r} + arch={arch!r} → "
                f"TokenizerKind {tokenizer_kind_override} "
                f"(arch default was {arch_default_kind})",
            )

    # Model-card name: prefer the checkpoint's own `general.name` metadata
    # (v3 packs carry this hash-verified in the header — the kernel's family
    # label comes from HERE, never a hardcoded table).  Normalized to the
    # pack label charset; explicit --family still wins.
    def _normalize_name(raw: str) -> str:
        out = []
        for ch in raw.lower():
            out.append(ch if (ch.isalnum() or ch == '.') else '-')
        label = ''.join(out)
        while '--' in label:
            label = label.replace('--', '-')
        label = label.strip('-')
        suffix = {'q2s': 'q2s', 'q3s': 'q3s'}.get(moe_expert_quant, 'q4')
        if dense_quant == 'q8':
            # The family name is the KV-snapshot / prompt-cache identity
            # (model_card_hash = crc32(name)): a Q8 build of a model must
            # never share it with the Q4 build at the same disk slot.
            suffix = 'q8'
            for old in ('-q4-0', '-q4_0', '-q4', '-q8-0', '-q8_0'):
                if label.endswith(old):
                    label = label[: -len(old)]
                    break
        if label and not label.endswith(suffix):
            label += f'-{suffix}'
        return label[:64] if label else ''
    gguf_name_field = reader.fields.get("general.name")
    gguf_name = _normalize_name(_field_value(gguf_name_field)) if gguf_name_field is not None else ''
    family_str = family or gguf_name or f"gguf-{arch}-q4"
    # Auto-select F16 for arches whose source GGUF stores
    # `token_embd.weight` at Q6_K (Gemma 2 / Llama 3 family).
    # Re-quantizing those to Q4_0 produces ~17% rel_rms drift on the
    # embedding which compounds through 26 norm-heavy Gemma 2 layers.
    if embed_precision == "auto":
        embed_t = next(
            (t for t in reader.tensors if t.name == "token_embd.weight"),
            None,
        )
        src_quant = embed_t.tensor_type.name if embed_t is not None else "?"
        embed_precision = "f16" if src_quant in {"Q6_K", "Q5_K", "Q5_K_M", "Q4_K_M"} else "q4_0"
        print(f"embed precision auto-selected: {embed_precision} (source quant {src_quant})")
    if dense_quant == "q8" and embed_precision != "f16":
        print("embed precision: q8 (dense Q8 pack keeps the embedding / tied classifier at 8 bits)")

    # MoE (OLMoE) packs go through the STREAMING builder: the eager path
    # below materialises every tensor as one numpy dict — for a 6.9B-param
    # MoE that is ~14 GB FP16 plus ~13 GB of stacked f32 expert sections,
    # which froze the host into a forced reboot (2026-11-06).  The streaming
    # builder holds at most one layer-slice at a time and writes the pack
    # incrementally; byte layout is identical (parity test:
    # tests/python/test_moe_pack_streaming.py).
    if int(config.get("num_experts") or 0) > 0:
        # Lazy HF-name → tensor index; provider dequantizes ONE tensor per
        # call from the GGUF memmap and the result is dropped after use.
        index: dict[str, "gguf.ReaderTensor"] = {}
        for t in reader.tensors:
            hf = _gguf_name_to_hf(t.name)
            if hf is not None:
                index[hf] = t

        def provider(name: str) -> Optional[np.ndarray]:
            t = index.get(name)
            if t is None:
                return None
            return _dequantize_tensor(t)

        out_path.parent.mkdir(parents=True, exist_ok=True)
        with out_path.open("wb") as fh:
            pack_len = _pack_llm_v2.build_pack_moe_streaming(
                config=config,
                provider=provider,
                pieces=pieces,
                max_piece_len=max_piece_len,
                arch=arch,
                family=family_str,
                bpe_merges=bpe_merges,
                tokenizer_kind_override=tokenizer_kind_override,
                embed_precision=embed_precision,
                expert_quant=moe_expert_quant,
                out=fh,
            )
        return pack_len, sha, arch

    tensors = _read_tensors(reader, config)

    total_params = sum(int(np.prod(arr.shape)) for arr in tensors.values())
    if total_params > max_params:
        raise SystemExit(
            f"GGUF checkpoint is too large for this packer target: "
            f"{total_params} params > {max_params} (override with --max-params)"
        )

    pack_bytes = _pack_llm_v2.build_pack(
        config=config,
        tensors=tensors,
        pieces=pieces,
        max_piece_len=max_piece_len,
        arch=arch,
        tie_embeds_override=tie_embeds,
        family=family_str,
        bpe_merges=bpe_merges,
        tokenizer_kind_override=tokenizer_kind_override,
        embed_precision=embed_precision,
        dense_quant=dense_quant,
        # `tensors` is ours and not used again: let the packer drop each
        # matrix once stacked (memory, see build_pack).
        consume_tensors=True,
    )
    del tensors

    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_bytes(pack_bytes)
    return len(pack_bytes), sha, arch


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__,
                                  formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("gguf_path", type=pathlib.Path,
                    help="Input GGUF file (any quant — re-quantized to canonical Q4 row-32)")
    ap.add_argument("--arch", choices=SUPPORTED_ARCHES, default=None,
                    help="Override the architecture autodetected from general.architecture")
    ap.add_argument("--out", type=pathlib.Path, required=True,
                    help="Output .nxllm v2 pack file path")
    ap.add_argument("--family", default=None,
                    help="Family string written into the pack header "
                         "(default: gguf-{arch}-q4)")
    ap.add_argument("--tie-embeds", choices=("auto", "0", "1"), default="auto",
                    help="Override tied-embedding behaviour; see pack_llm_v2.py --tie-embeds")
    ap.add_argument("--max-params", type=int,
                    default=_pack_llm_v2.MAX_PARAMS_DEFAULT,
                    help="Reject checkpoints larger than this many parameters")
    ap.add_argument("--embed-precision", choices=("auto", "q4_0", "f16"), default="auto",
                    help="Storage format for token_embd.weight in the pack. "
                         "'auto' picks F16 when the source GGUF stored the "
                         "embedding at Q6_K (Gemma 2 family) and Q4_0 "
                         "otherwise.  F16 avoids the ~17%% rel_rms drift "
                         "that Q6_K -> Q4_0 re-quant introduces and is "
                         "required for Gemma 2 to produce coherent output.")
    ap.add_argument("--moe-expert-quant", choices=("q4_0", "q2s", "q3s"), default="q4_0",
                    help="MoE expert stack quantization (2026-11-07): 'q2s' "
                         "writes the 2-bit superblock format (pack ~2.1 GiB "
                         "for OLMoE — RAM-resident on the 8 GB 5B).  "
                         "Quantize from the F16 GGUF, never from Q4.")
    ap.add_argument("--dense-quant", choices=("q4_0", "q8"), default="q4_0",
                    help="Dense body-tensor quantization (2026-11-15): 'q8' "
                         "writes the 8-bit dense format (QUANT_DENSE_Q8) for "
                         "every body tensor and the embedding.  Dense models "
                         "only; quantize from a Q8_0 or F16 GGUF, never Q4.")
    args = ap.parse_args()

    if not args.gguf_path.exists():
        print(f"error: GGUF not found: {args.gguf_path}", file=sys.stderr)
        return 1

    pack_bytes, sha, arch = convert(
        gguf_path=args.gguf_path,
        arch_override=args.arch,
        out_path=args.out,
        family=args.family,
        embed_precision=args.embed_precision,
        tie_embeds=args.tie_embeds,
        max_params=args.max_params,
        moe_expert_quant=args.moe_expert_quant,
        dense_quant=args.dense_quant,
    )

    audit_path = args.out.with_suffix(args.out.suffix + ".audit.json")
    audit_path.write_text(json.dumps({
        "source_gguf_sha256": sha,
        "source_gguf_path": str(args.gguf_path),
        "tool_version": "gguf_to_nxllm.py/1",
        "arch": arch,
        "pack_bytes": pack_bytes,
    }, indent=2) + "\n", encoding="utf-8")

    print(f"wrote {args.out} ({pack_bytes} bytes, arch={arch})")
    print(f"wrote audit sidecar {audit_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
