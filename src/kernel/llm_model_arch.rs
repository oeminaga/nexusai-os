//! Pack v2 `ModelArch` descriptor — leaf module with zero kernel dependencies.
//!
//! `ModelArch` is the 16×u32 descriptor block embedded in pack v2 headers that
//! lets the decoder dispatch across model families (Llama 3.2 / Qwen 2.5 /
//! Gemma 2 / Phi-3.5 / `TinyLlama`) without hardcoding per-family branches in
//! every hot path.
//!
//! This module is intentionally a leaf — it contains only pure data
//! declarations, one `const fn` constructor, and one pure `validate()` method.
//! It must not import from other kernel modules, so it can be `#[path]`-mounted
//! directly into host-side unit tests (see `tests/kernel_unit_tests.rs`).

#![allow(dead_code)]

/// Architecture family discriminator. Encoded as u32 in pack v2 headers so
/// it survives a 32-bit-aligned wire format without endian gymnastics.
#[repr(u32)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ArchKind {
    Llama = 1,
    Gemma2 = 2,
    Phi3 = 3,
    Qwen2 = 4,
    /// Gemma 3 (and `MedGemma` 4B's text component).  Differs from Gemma 2
    /// in: 5-local-then-1-global attention pattern (period 6, vs Gemma 2's
    /// period 2); dual `RoPE` theta — local layers θ=10k, global layers
    /// θ=1M — selected per layer; QK-RmsNorm applied after Q/K projection
    /// and before `RoPE`; smaller sliding-window (1024 vs 4096).  No
    /// `attn_logit_softcap` on most variants (kept at 0).  The
    /// `swa_window`, `swa_pattern`, and a new `qk_norm` pack section
    /// carry the per-layer configuration; `rope_theta_x1000` becomes the
    /// LOCAL theta, and the kernel substitutes 1M for global layers
    /// (encoded as the SWA-OFF positions in `swa_pattern`).
    Gemma3 = 5,
    /// `OLMoE` (allenai/OLMoE-1B-7B-0924): Mixtral-style block-sparse `MoE` —
    /// every FFN is replaced by a softmax router (`ffn_gate_inp`,
    /// dim → `expert_count`) plus `expert_count` `SwiGLU` experts, of which
    /// the top `expert_used` run per token.  Differs from Llama in:
    /// full-dim QK `RmsNorm` on the whole Q/K projection (NOT Gemma 3's
    /// per-head norm — llama.cpp applies it to the [`n_embd`] vector before
    /// the head reshape), and the `MoE` FFN.  Expert geometry travels in the
    /// pack v4 `MoE` block (`llm_pack_header::MoeHeader`), not here — the 16
    /// `ModelArch` words are all spoken for.  `hidden_dim` in the v1 header
    /// is the PER-EXPERT FFN size (1024 for OLMoE-1B-7B).
    Olmoe = 6,
    /// Qwen 3 dense (Qwen3-4B-Instruct-2507 and siblings, 2026-12-19).  The
    /// Qwen 2 block with two differences: NO q/k/v projection biases, and a
    /// per-head QK `RmsNorm` (`head_dim` weights per layer, plain multiplier)
    /// after the head reshape and before `RoPE` - the Gemma 3 pack section and
    /// application site with `NormKind::Rmsnorm`.  `head_dim * heads` is NOT
    /// `dim` on the 4B (32 x 128 = 4096 vs 2560), so `head_dim` must come from
    /// the pack.  Theta is 5,000,000, which does not fit `rope_theta_x1000`
    /// as thousandths - see `ROPE_THETA_WHOLE_FLAG`.  Tokenizer: the Qwen 2
    /// byte-level BPE (`HfBpeQwen2`), chat template `ChatML`.
    Qwen3 = 7,
    /// `BitNet` b1.58 (microsoft/bitnet-b1.58-2B-4T, 2026-12-23).  The Llama
    /// block with ternary body weights (`QUANT_DENSE_T2`, `llm_ternary`) and
    /// three differences: the FFN gate is squared `ReLU` (`ActFn::Relu2`);
    /// a `RmsNorm` on the attention output BEFORE `o_proj`
    /// (`attn_sub_norm`, dim); and one on the gated FFN product BEFORE
    /// `down_proj` (`ffn_sub_norm`, `hidden_dim`).  Tokenizer: the Llama 3
    /// byte-level BPE.  Chat template: plain `User: ` / `Assistant: ` turns
    /// ended by `<|eot_id|>`, NOT the Llama 3 header form.
    BitNet = 8,
}

/// `rope_theta_x1000` holds theta in thousandths in a `u32`, so the largest
/// theta it can carry is about 4.29 million.  Qwen 3 uses 5,000,000.  With
/// this bit set the low 31 bits are theta in WHOLE units instead.  Every
/// value written before 2026-12-19 (10k, 500k, 1M as thousandths) is below
/// 2^31, so old packs read unchanged.  Mirrored by `encode_rope_theta` in
/// `tools/pack_llm_v2.py`.
pub const ROPE_THETA_WHOLE_FLAG: u32 = 0x8000_0000;

/// MLP activation function. Llama / Qwen / Phi all use `SiLU`; Gemma 2 uses
/// the GELU-tanh approximation.
#[repr(u32)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ActFn {
    Silu = 1,
    GeluTanh = 2,
    /// `max(x, 0)^2` (`BitNet` b1.58).
    Relu2 = 3,
}

/// Normalisation flavour.  Both variants compute `x * inv_rms * weight`;
/// Gemma uses eps = 1e-6 (vs Llama's 1e-5) and is tagged separately so the
/// kernel can keep that distinction at load time.  HF Gemma 2's reference
/// applies `(1 + weight_param)` against a zero-initialised parameter, but
/// llama.cpp's GGUF converter folds the `+1` into the stored tensor — the
/// kernel therefore must NOT apply it again.
#[repr(u32)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum NormKind {
    Rmsnorm = 1,
    RmsnormGemma = 2,
}

/// `RoPE` positional-encoding scaling strategy.
#[repr(u32)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum RopeScalingKind {
    None = 0,
    Llama3 = 1,
    LongRope = 2,
}

/// Tokenizer wire format. `Sp*` are `SentencePiece` variants used by Llama 1/2
/// and Gemma; `HfBpe*` are the `HuggingFace` byte-pair tokenizers used by
/// Llama 3 and Qwen 2.
#[repr(u32)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TokenizerKind {
    SpLlama1 = 1,
    SpLlama2 = 2,
    SpGemma = 3,
    HfBpeLlama3 = 4,
    HfBpeQwen2 = 5,
    /// GPT-NeoX byte-level BPE (OLMoE-1B-7B, Pythia family).  Same GPT-2
    /// byte→unicode alphabet, pre-tokenizer chunking and rank-ordered merge
    /// machinery as `HfBpeLlama3` — the kernel encode/decode paths treat it
    /// identically; the distinct kind exists so model identity, the KV
    /// snapshot key and quant policy never conflate the two vocabs.
    HfBpeGptNeox = 6,
}

impl TokenizerKind {
    /// Decode the on-wire `tokenizer_kind` u32 (`ModelArch::tokenizer_kind`)
    /// into the typed enum. `parse_pack_header` has already rejected
    /// out-of-range values via `validate()`, so the fallback to `SpLlama1` is
    /// a defense-in-depth measure that should never fire in practice.
    pub fn from_u32(value: u32) -> Self {
        match value {
            2 => Self::SpLlama2,
            3 => Self::SpGemma,
            4 => Self::HfBpeLlama3,
            5 => Self::HfBpeQwen2,
            6 => Self::HfBpeGptNeox,
            _ => Self::SpLlama1,
        }
    }
}

/// Number of `u32` slots reserved for the `ModelArch` block in the pack v2
/// header. Keep this in lockstep with the `ModelArch` struct layout — the
/// parser reads exactly this many words.
pub const MODEL_ARCH_U32_COUNT: usize = 16;

/// 64-byte (16 × u32) architecture descriptor written into the pack v2
/// header. Field order is load-bearing — it mirrors the on-disk layout used
/// by `tools/build_nxllm_pack.py`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ModelArch {
    pub arch_kind: u32,
    pub act_fn: u32,
    pub norm_kind: u32,
    pub rope_theta_x1000: u32,
    pub rope_scaling_kind: u32,
    pub rope_scaling_factor_x1000: u32,
    pub swa_window: u32,
    pub swa_pattern: u32,
    pub tie_embeds: u32,
    pub final_logit_softcap_x1000: u32,
    pub attn_logit_softcap_x1000: u32,
    pub head_dim: u32,
    pub model_card_hash: u32,
    pub tokenizer_kind: u32,
    pub vocab_size: u32,
    pub reserved: u32,
}

// Compile-time wire-layout guard: `ModelArch` must be exactly
// `MODEL_ARCH_U32_COUNT` 32-bit words. If a future change reorders or retypes
// a field, this assertion fires at compile time rather than silently
// corrupting the pack v2 header layout.
const _: () = assert!(
    core::mem::size_of::<ModelArch>() == MODEL_ARCH_U32_COUNT * core::mem::size_of::<u32>(),
    "ModelArch wire layout mismatch — do not reorder or retype fields"
);

/// Reasons `ModelArch::validate` may refuse a descriptor. Each variant maps
/// to a distinct user-visible diagnostic and audit code in later tasks.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ModelArchValidationError {
    UnknownArch(u32),
    UnknownActFn(u32),
    UnknownNormKind(u32),
    UnknownRopeScaling(u32),
    UnknownTokenizerKind(u32),
    SwaWindowExceedsSeqLen { window: u32, seq_len: u32 },
    HeadDimZero,
    ReservedNonZero,
}

impl ModelArch {
    /// Construct a descriptor pre-populated for a Llama-family / `TinyLlama`
    /// pack v1 model. Pack v1 files (which lack a `ModelArch` block on disk)
    /// get this filled in synthetically at load time so the rest of the
    /// pipeline can treat v1 and v2 uniformly.
    pub const fn default_v1(dim: usize, heads: usize) -> Self {
        let head_dim = if heads == 0 { 0 } else { dim / heads };
        Self {
            arch_kind: ArchKind::Llama as u32,
            act_fn: ActFn::Silu as u32,
            norm_kind: NormKind::Rmsnorm as u32,
            rope_theta_x1000: 10_000_000,
            rope_scaling_kind: RopeScalingKind::None as u32,
            rope_scaling_factor_x1000: 0,
            swa_window: 0,
            swa_pattern: 0,
            tie_embeds: 0,
            final_logit_softcap_x1000: 0,
            attn_logit_softcap_x1000: 0,
            head_dim: head_dim as u32,
            model_card_hash: 0,
            tokenizer_kind: TokenizerKind::SpLlama1 as u32,
            vocab_size: 0,
            reserved: 0,
        }
    }

    /// Theta as the forward path uses it.  0 = absent = the legacy Llama
    /// default of 10,000.
    pub fn rope_theta(&self) -> f32 {
        let raw = self.rope_theta_x1000;
        if raw == 0 {
            10_000.0
        } else if raw & ROPE_THETA_WHOLE_FLAG != 0 {
            (raw & !ROPE_THETA_WHOLE_FLAG) as f32
        } else {
            (raw as f32) / 1000.0
        }
    }

    /// Norm form of the per-head QK norm (Gemma 3 and Qwen 3 packs): the
    /// model's own `RmsNorm` form, so Gemma 3 keeps `1 + w` and Qwen 3 gets
    /// the plain multiplier.
    pub fn per_head_qk_norm_kind(&self) -> NormKind {
        if self.norm_kind == NormKind::RmsnormGemma as u32 {
            NormKind::RmsnormGemma
        } else {
            NormKind::Rmsnorm
        }
    }

    /// Reject descriptors whose discriminants are out of range, whose
    /// sliding-window attention size exceeds the model's context length,
    /// whose head dimension is zero, or whose reserved word is set. Other
    /// cross-field consistency (e.g. `head_dim * heads == dim`) is enforced
    /// by `parse_pack` once it has the full `LlamaConfig`.
    pub fn validate(&self, dim: usize, seq_len: usize) -> Result<(), ModelArchValidationError> {
        // `dim` is kept in the signature because Task 3's `parse_pack` will
        // use it for the real `head_dim * heads >= dim` cross-check; for now
        // we only need the zero-guard below.
        let _ = dim;

        if !matches!(self.arch_kind, 1..=8) {
            return Err(ModelArchValidationError::UnknownArch(self.arch_kind));
        }
        if !matches!(self.act_fn, 1..=3) {
            return Err(ModelArchValidationError::UnknownActFn(self.act_fn));
        }
        if !matches!(self.norm_kind, 1..=2) {
            return Err(ModelArchValidationError::UnknownNormKind(self.norm_kind));
        }
        if !matches!(self.rope_scaling_kind, 0..=2) {
            return Err(ModelArchValidationError::UnknownRopeScaling(
                self.rope_scaling_kind,
            ));
        }
        if !matches!(self.tokenizer_kind, 1..=6) {
            return Err(ModelArchValidationError::UnknownTokenizerKind(
                self.tokenizer_kind,
            ));
        }
        if self.swa_window as usize > seq_len {
            return Err(ModelArchValidationError::SwaWindowExceedsSeqLen {
                window: self.swa_window,
                seq_len: seq_len as u32,
            });
        }
        if self.head_dim == 0 {
            return Err(ModelArchValidationError::HeadDimZero);
        }
        // `reserved` now doubles as `embed_format`: 0 = Q4_0 (default),
        // 1 = F16, 2 = Q8 (dense Q8 packs, 2026-11-15).  Values >2 are
        // reserved for future tensor formats and still rejected to
        // preserve fail-fast semantics on a forward-incompatible pack.
        if self.reserved > 2 {
            return Err(ModelArchValidationError::ReservedNonZero);
        }
        Ok(())
    }
}
