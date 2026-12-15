//! SigLIP-So400m vision tower for `MedGemma` 4B / Gemma 3 multimodal.
//!
//! Phase C of the on-device medical-LLM stack.  Loads a `.mmproj.nxllm`
//! sidecar pack containing the `SigLIP` vision encoder + the Gemma 3
//! multimodal projector, runs an image through the `ViT`, and returns 256
//! soft-prompt embeddings in the text decoder's hidden space ready to
//! splice into the prompt at `<image>` placeholder positions.
//!
//! Architectural layout (matches `google/medgemma-4b-it`):
//!
//! * SigLIP-So400m vision encoder
//!     - 896 × 896 RGB input → 14 × 14 patches → 64 × 64 = 4096 tokens
//!     - 1152-dim hidden, 27 layers, 16 heads, GELU-tanh MLP
//!     - PRE-norm transformer (`LayerNorm` with bias, ε = 1e-6)
//!     - Q/K/V/O linear projections all carry bias
//!     - No causal mask (bidirectional attention)
//! * Gemma 3 multimodal projector
//!     - 4 × 4 average pool: 4096 → 256 image tokens
//!     - Gemma-style `RMSNorm` (pre-folded `(1 + w)` from GGUF, matches
//!       the fix that unblocked Gemma 2 in `llm_numerics`)
//!     - Single linear: 1152 → `text_decoder_hidden` (2560 for 4B)
//!     - No bias on the projector linear
//!
//! All matvecs use the f16-weight / f32-activation NEON helpers from
//! `llm_engine` (`dot_f32_f16_neon`, `axpy_f16_to_f32_neon`) so this
//! module inherits the SDOT / F16-KV optimisations the text path
//! already enjoys, without duplicating the kernel-level SIMD code.
//!
//! Status: structural code complete and self-consistent on the kernel
//! side (compiles bare-metal, host tests pass, forward shape-checks).
//! End-to-end validation against an actual `mmproj-medgemma-4b-it-*.gguf`
//! is Phase C-2 — Makefile target `stage-medgemma-mmproj` lands the
//! sidecar pack once the host converter `tools/mmproj_to_nxllm.py`
//! lands.  The tensor names below match the standard llama.cpp /
//! llava convention; if the actual mmproj GGUF uses a different name
//! scheme, only the host converter needs updating — the kernel-side
//! `parse_vision_pack` reads from offsets and does not depend on GGUF
//! tensor naming.

#![allow(dead_code)]

use crate::kernel::llm_engine::{
    axpy_f16_to_f32_neon, dot_f32_f16_neon, dot_f32_neon, f16_to_f32, softmax_in_place,
};
use crate::kernel::llm_numerics::gelu_tanh;
use alloc::boxed::Box;
use alloc::vec::Vec;

// ────────────────────────────────────────────────────────────────────────
// Architecture constants — matches `google/gemma-3-4b-it` vision config
// ────────────────────────────────────────────────────────────────────────

/// Image resolution the encoder expects after preprocessing.
pub const VIT_IMAGE_SIZE: usize = 896;
/// Patch side length.  Patches are 14×14 RGB → 588 input values per patch.
pub const VIT_PATCH_SIZE: usize = 14;
/// Number of patches along one side.  64 = 896 / 14.
pub const VIT_GRID: usize = VIT_IMAGE_SIZE / VIT_PATCH_SIZE;
/// Total patches.  4096 = 64 × 64.
pub const VIT_NUM_PATCHES: usize = VIT_GRID * VIT_GRID;
/// Hidden state width inside the `ViT`.
pub const VIT_HIDDEN: usize = 1152;
/// Number of transformer layers in the encoder.
pub const VIT_LAYERS: usize = 27;
/// Multi-head attention head count.
pub const VIT_HEADS: usize = 16;
/// Per-head dimension.  72 = 1152 / 16.
pub const VIT_HEAD_DIM: usize = VIT_HIDDEN / VIT_HEADS;
/// MLP intermediate width.
pub const VIT_INTERMEDIATE: usize = 4304;
/// `LayerNorm` epsilon (matches HF transformers `SiglipVisionConfig`).
pub const VIT_EPS: f32 = 1e-6;

/// Average-pool stride that reduces 64 × 64 patch tokens to 16 × 16 = 256
/// image tokens — what Gemma 3 splices into the text prompt.
pub const PROJECTOR_POOL: usize = 4;
/// 256 = (`VIT_GRID` / `PROJECTOR_POOL)²`.
pub const VIT_IMAGE_TOKENS: usize = (VIT_GRID / PROJECTOR_POOL) * (VIT_GRID / PROJECTOR_POOL);

/// Text-decoder hidden width the projector targets — 2560 for Gemma 3 4B
/// (the `MedGemma` base).  Stored in the sidecar pack header so a future
/// `MedGemma` 27B (text hidden ≠ 2560) does not silently mis-align.
pub const PROJECTOR_DEFAULT_OUT_DIM: usize = 2560;

// ────────────────────────────────────────────────────────────────────────
// Sidecar pack format
// ────────────────────────────────────────────────────────────────────────

/// Magic prefix on the `SigLIP` sidecar pack (`NXLLMVIS` little-endian).
pub const VISION_PACK_MAGIC: &[u8; 8] = b"NXLLMVIS";

/// Pack-header byte layout (all little-endian, total 64 bytes after the
/// 8-byte magic so the data section starts at offset 72):
///
/// | offset | size | field                       |
/// |--------|------|-----------------------------|
/// | 0      | 8    | magic = `NXLLMVIS`          |
/// | 8      | 4    | version (currently 1)       |
/// | 12     | 4    | `image_size` (default 896)    |
/// | 16     | 4    | `patch_size` (default 14)     |
/// | 20     | 4    | hidden (default 1152)       |
/// | 24     | 4    | layers (default 27)         |
/// | 28     | 4    | heads (default 16)          |
/// | 32     | 4    | `head_dim` (default 72)       |
/// | 36     | 4    | intermediate (default 4304) |
/// | 40     | 4    | `projector_out_dim` (e.g. 2560 for Gemma-3-4B)
/// | 44     | 4    | `image_tokens` (default 256)  |
/// | 48     | 4    | reserved (0)                |
/// | 52     | 4    | reserved (0)                |
/// | 56     | 4    | reserved (0)                |
/// | 60     | 4    | reserved (0)                |
/// | 64     | 4    | reserved (0)                |
/// | 68     | 4    | reserved (0)                |
///
/// After the header the tensor blob follows in this fixed order, every
/// tensor stored as packed f16 little-endian (u16 bits per element):
///
/// 1. `patch_embed_weight`     `(hidden, 3 * patch_size * patch_size)`
/// 2. `patch_embed_bias`       `(hidden,)`
/// 3. `pos_embed`              `(num_patches, hidden)`
/// 4. for each of `layers`:
///    a. `attn_norm_w`       `(hidden,)`
///    b. `attn_norm_b`       `(hidden,)`
///    c. `wq`                `(hidden, hidden)`
///    d. `bq`                `(hidden,)`
///    e. `wk`                `(hidden, hidden)`
///    f. `bk`                `(hidden,)`
///    g. `wv`                `(hidden, hidden)`
///    h. `bv`                `(hidden,)`
///    i. `wo`                `(hidden, hidden)`
///    j. `bo`                `(hidden,)`
///    k. `mlp_norm_w`        `(hidden,)`
///    l. `mlp_norm_b`        `(hidden,)`
///    m. `fc1`               `(intermediate, hidden)`
///    n. `fc1_bias`          `(intermediate,)`
///    o. `fc2`               `(hidden, intermediate)`
///    p. `fc2_bias`          `(hidden,)`
/// 5. `final_norm_w`           `(hidden,)`
/// 6. `final_norm_b`           `(hidden,)`
/// 7. `projector_norm_w`       `(hidden,)`  — Gemma `RMSNorm` `(1+w)` pre-folded
/// 8. `projector_weight`       `(projector_out_dim, hidden)`  — no bias
///
/// The host converter `tools/mmproj_to_nxllm.py` reads the mmproj GGUF,
/// dequantises each tensor to f32, then re-quantises to f16 and writes
/// in this order.  Numerics are bit-identical to running the GGUF
/// directly in llama.cpp (modulo the f16 rounding on the cast).
pub const VISION_HEADER_BYTES: usize = 72;
pub const VISION_PACK_VERSION: u32 = 1;

/// Errors surfaced when parsing or running the vision tower.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum VisionError {
    InvalidMagic,
    UnsupportedVersion,
    HeaderTruncated,
    DataTruncated,
    GeometryMismatch,
    ImagePreprocess,
    AllocFailed,
}

/// Per-layer `SigLIP` weights, all f16 bits indexed into the pack blob.
#[derive(Copy, Clone)]
struct VisionLayerOffsets {
    attn_norm_w: usize,
    attn_norm_b: usize,
    wq: usize,
    bq: usize,
    wk: usize,
    bk: usize,
    wv: usize,
    bv: usize,
    wo: usize,
    bo: usize,
    mlp_norm_w: usize,
    mlp_norm_b: usize,
    fc1: usize,
    fc1_bias: usize,
    fc2: usize,
    fc2_bias: usize,
}

/// Materialised view of a parsed vision pack.  Holds the immutable u16
/// blob plus per-tensor byte offsets so the forward pass can re-borrow
/// slices without copying.
pub struct VisionWeights {
    /// Concrete pack bytes — kept owned so the offsets remain valid for
    /// the lifetime of the model.  Released when this struct is dropped.
    pack: Box<[u8]>,
    /// Configuration fields read out of the pack header (lets a future
    /// `MedGemma` 27B variant override the defaults without code changes).
    image_size: usize,
    patch_size: usize,
    hidden: usize,
    layers: usize,
    heads: usize,
    head_dim: usize,
    intermediate: usize,
    projector_out_dim: usize,
    image_tokens: usize,
    grid: usize,
    num_patches: usize,
    // Tensor byte offsets into `pack`.
    patch_embed_weight: usize,
    patch_embed_bias: usize,
    pos_embed: usize,
    layers_offsets: Vec<VisionLayerOffsets>,
    final_norm_w: usize,
    final_norm_b: usize,
    projector_norm_w: usize,
    projector_weight: usize,
}

impl VisionWeights {
    pub fn projector_out_dim(&self) -> usize {
        self.projector_out_dim
    }
    pub fn image_tokens(&self) -> usize {
        self.image_tokens
    }
    pub fn image_size(&self) -> usize {
        self.image_size
    }
}

#[inline]
fn read_u32_le(data: &[u8], offset: usize) -> Result<u32, VisionError> {
    if offset + 4 > data.len() {
        return Err(VisionError::HeaderTruncated);
    }
    Ok(u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ]))
}

#[inline]
fn f16_blob_bytes(elems: usize) -> usize {
    elems.saturating_mul(2)
}

/// Parse a sidecar `.mmproj.nxllm` pack into a `VisionWeights` view.
/// Validates magic, version, geometry, and total byte length so a
/// truncated pack cannot index past the end of the buffer at forward
/// time.  Takes ownership of the bytes for zero-copy slice access.
pub fn parse_vision_pack(pack: Box<[u8]>) -> Result<VisionWeights, VisionError> {
    let data = &pack[..];
    if data.len() < VISION_HEADER_BYTES {
        return Err(VisionError::HeaderTruncated);
    }
    if &data[..8] != VISION_PACK_MAGIC {
        return Err(VisionError::InvalidMagic);
    }
    let version = read_u32_le(data, 8)?;
    if version != VISION_PACK_VERSION {
        return Err(VisionError::UnsupportedVersion);
    }
    let image_size = read_u32_le(data, 12)? as usize;
    let patch_size = read_u32_le(data, 16)? as usize;
    let hidden = read_u32_le(data, 20)? as usize;
    let layers = read_u32_le(data, 24)? as usize;
    let heads = read_u32_le(data, 28)? as usize;
    let head_dim = read_u32_le(data, 32)? as usize;
    let intermediate = read_u32_le(data, 36)? as usize;
    let projector_out_dim = read_u32_le(data, 40)? as usize;
    let image_tokens = read_u32_le(data, 44)? as usize;

    if patch_size == 0 || image_size == 0 || hidden == 0 || layers == 0 {
        return Err(VisionError::GeometryMismatch);
    }
    if !image_size.is_multiple_of(patch_size) {
        return Err(VisionError::GeometryMismatch);
    }
    let grid = image_size / patch_size;
    // Overflow-check: header-supplied image_size/patch_size could otherwise
    // wrap `grid*grid` to a small value that under-sizes the later `bump`
    // length checks (this loader is not yet wired up — harden before Phase C-2).
    let num_patches = grid
        .checked_mul(grid)
        .ok_or(VisionError::GeometryMismatch)?;
    if heads == 0 || !hidden.is_multiple_of(heads) || hidden / heads != head_dim {
        return Err(VisionError::GeometryMismatch);
    }
    // The projector pools (grid × grid) → (pool × pool) tokens where
    // pool² = image_tokens.  Reject anything that doesn't square out
    // cleanly so the avg-pool stride is well-defined.
    let pool_side = libm::sqrtf(image_tokens as f32) as usize;
    if pool_side * pool_side != image_tokens {
        return Err(VisionError::GeometryMismatch);
    }
    if !grid.is_multiple_of(pool_side) {
        return Err(VisionError::GeometryMismatch);
    }

    // ── Walk the blob, recording each tensor's start offset ─────────
    let patch_bytes_per_token = 3 * patch_size * patch_size;
    let mut off = VISION_HEADER_BYTES;
    let mut bump = |elems: usize, ctx: &mut usize| -> Result<usize, VisionError> {
        let start = *ctx;
        let bytes = f16_blob_bytes(elems);
        let end = start.checked_add(bytes).ok_or(VisionError::DataTruncated)?;
        if end > data.len() {
            return Err(VisionError::DataTruncated);
        }
        *ctx = end;
        Ok(start)
    };

    let patch_embed_weight = bump(hidden * patch_bytes_per_token, &mut off)?;
    let patch_embed_bias = bump(hidden, &mut off)?;
    let pos_embed = bump(num_patches * hidden, &mut off)?;

    let mut layers_offsets: Vec<VisionLayerOffsets> = Vec::new();
    layers_offsets
        .try_reserve_exact(layers)
        .map_err(|_| VisionError::AllocFailed)?;
    for _ in 0..layers {
        let attn_norm_w = bump(hidden, &mut off)?;
        let attn_norm_b = bump(hidden, &mut off)?;
        let wq = bump(hidden * hidden, &mut off)?;
        let bq = bump(hidden, &mut off)?;
        let wk = bump(hidden * hidden, &mut off)?;
        let bk = bump(hidden, &mut off)?;
        let wv = bump(hidden * hidden, &mut off)?;
        let bv = bump(hidden, &mut off)?;
        let wo = bump(hidden * hidden, &mut off)?;
        let bo = bump(hidden, &mut off)?;
        let mlp_norm_w = bump(hidden, &mut off)?;
        let mlp_norm_b = bump(hidden, &mut off)?;
        let fc1 = bump(intermediate * hidden, &mut off)?;
        let fc1_bias = bump(intermediate, &mut off)?;
        let fc2 = bump(hidden * intermediate, &mut off)?;
        let fc2_bias = bump(hidden, &mut off)?;
        layers_offsets.push(VisionLayerOffsets {
            attn_norm_w,
            attn_norm_b,
            wq,
            bq,
            wk,
            bk,
            wv,
            bv,
            wo,
            bo,
            mlp_norm_w,
            mlp_norm_b,
            fc1,
            fc1_bias,
            fc2,
            fc2_bias,
        });
    }
    let final_norm_w = bump(hidden, &mut off)?;
    let final_norm_b = bump(hidden, &mut off)?;
    let projector_norm_w = bump(hidden, &mut off)?;
    let projector_weight = bump(projector_out_dim * hidden, &mut off)?;

    Ok(VisionWeights {
        pack,
        image_size,
        patch_size,
        hidden,
        layers,
        heads,
        head_dim,
        intermediate,
        projector_out_dim,
        image_tokens,
        grid,
        num_patches,
        patch_embed_weight,
        patch_embed_bias,
        pos_embed,
        layers_offsets,
        final_norm_w,
        final_norm_b,
        projector_norm_w,
        projector_weight,
    })
}

// ────────────────────────────────────────────────────────────────────────
// Numerics helpers — SigLIP-specific norms not shared with the LLM path
// ────────────────────────────────────────────────────────────────────────

/// `SigLIP` uses standard `PyTorch` `LayerNorm` with weight + bias (not
/// Gemma's `RMSNorm`).  We implement it scalar — the `SigLIP` per-token
/// shape is `hidden = 1152` which is tiny next to the per-token matvec
/// cost, so vectorising `LayerNorm` yields little.
#[inline]
fn layer_norm(x: &mut [f32], w: &[u16], b: &[u16], eps: f32) {
    let n = x.len();
    if n == 0 {
        return;
    }
    let mean: f32 = x.iter().copied().sum::<f32>() / n as f32;
    let var: f32 = x
        .iter()
        .map(|&v| {
            let d = v - mean;
            d * d
        })
        .sum::<f32>()
        / n as f32;
    let inv_std = 1.0 / libm::sqrtf(var + eps);
    for i in 0..n {
        let w_i = f16_to_f32(w[i]);
        let b_i = f16_to_f32(b[i]);
        x[i] = (x[i] - mean) * inv_std * w_i + b_i;
    }
}

/// Gemma 3 multimodal projector `RMSNorm` — same `(1 + w)` pre-folded
/// convention as the text decoder's `NormKind::RmsnormGemma`, so the
/// fix in `llm_numerics::rmsnorm_in_place` applies here too: the GGUF
/// converter folds the `+ 1` into the stored weight and the kernel
/// must NOT apply it again.
#[inline]
fn rmsnorm_gemma_f16(x: &mut [f32], w: &[u16]) {
    let n = x.len();
    if n == 0 {
        return;
    }
    let mut ss = 0.0_f32;
    for &v in x.iter() {
        ss += v * v;
    }
    let inv = 1.0 / libm::sqrtf(ss / n as f32 + 1e-6);
    for i in 0..n {
        x[i] = x[i] * inv * f16_to_f32(w[i]);
    }
}

// ────────────────────────────────────────────────────────────────────────
// Forward pass
// ────────────────────────────────────────────────────────────────────────

/// Reborrow the pack slice as `[u16]` over the f16 tensor blob.
#[inline]
fn slice_u16(pack: &[u8], byte_offset: usize, elems: usize) -> &[u16] {
    // SAFETY: parse_vision_pack already verified byte_offset + elems*2 ≤ pack.len().
    // The f16 data was written as little-endian u16 by the host converter.
    let bytes = &pack[byte_offset..byte_offset + elems * 2];
    unsafe { core::slice::from_raw_parts(bytes.as_ptr().cast::<u16>(), elems) }
}

/// Compute `out[r] = sum_c f16_to_f32(w[r, c]) * x[c] + f16_to_f32(b[r])`
/// for r in 0..rows, c in 0..cols.  Used for every linear projection
/// inside the `ViT` (Q/K/V/O, fc1, fc2, projector).  Reuses the SDOT-era
/// f32×f16 NEON dot from `llm_engine` so the inner loop is hot.
fn linear_with_bias_f16(
    w: &[u16],
    b: Option<&[u16]>,
    rows: usize,
    cols: usize,
    x: &[f32],
    out: &mut [f32],
) {
    debug_assert_eq!(w.len(), rows * cols);
    for r in 0..rows {
        let row = &w[r * cols..(r + 1) * cols];
        let mut v = dot_f32_f16_neon(x, row);
        if let Some(bb) = b {
            v += f16_to_f32(bb[r]);
        }
        out[r] = v;
    }
}

/// Per-token forward state for the `ViT`.  Allocated once and reused
/// across layers to keep heap pressure low.
struct VitState {
    /// Activation buffer for one forward pass `(num_patches, hidden)`.
    x: Vec<f32>,
    /// Scratch buffer for `(num_patches, hidden)` — used for layer
    /// inputs and residual save.
    x_norm: Vec<f32>,
    /// Q projection `(num_patches, hidden)`.
    q: Vec<f32>,
    k: Vec<f32>,
    v: Vec<f32>,
    /// Attention scores `(num_patches,)` per query, computed row-at-a-time.
    att: Vec<f32>,
    /// Attention output before `o_proj` `(num_patches, hidden)`.
    attn_out: Vec<f32>,
    /// MLP hidden buffer `(intermediate,)` per row.
    mlp_h: Vec<f32>,
}

impl VitState {
    fn new(num_patches: usize, hidden: usize, intermediate: usize) -> Result<Self, VisionError> {
        let mk = |n: usize| -> Result<Vec<f32>, VisionError> {
            let mut v: Vec<f32> = Vec::new();
            v.try_reserve_exact(n)
                .map_err(|_| VisionError::AllocFailed)?;
            v.resize(n, 0.0);
            Ok(v)
        };
        Ok(VitState {
            x: mk(num_patches * hidden)?,
            x_norm: mk(num_patches * hidden)?,
            q: mk(num_patches * hidden)?,
            k: mk(num_patches * hidden)?,
            v: mk(num_patches * hidden)?,
            att: mk(num_patches)?,
            attn_out: mk(num_patches * hidden)?,
            mlp_h: mk(intermediate)?,
        })
    }
}

/// Patch-embed: convolution with 14×14 stride 14 kernel implemented as
/// a per-patch f32 dot product against the patch-embed weight matrix.
///
/// `image_f32` is the SIGLIP-preprocessed image in row-major HWC f32
/// (shape `(image_size, image_size, 3)`, length `image_size² * 3`).
/// The output `x` is `(num_patches, hidden)` row-major.
fn patch_embed(
    image_f32: &[f32],
    weights: &VisionWeights,
    x: &mut [f32],
) -> Result<(), VisionError> {
    let img = weights.image_size;
    let p = weights.patch_size;
    let grid = weights.grid;
    let hidden = weights.hidden;
    let patch_dim = 3 * p * p; // 588 for SigLIP
    if image_f32.len() != img * img * 3 {
        return Err(VisionError::GeometryMismatch);
    }
    let w_slice = slice_u16(
        &weights.pack,
        weights.patch_embed_weight,
        hidden * patch_dim,
    );
    let b_slice = slice_u16(&weights.pack, weights.patch_embed_bias, hidden);

    // Reusable per-patch buffer (HWC × 14×14 RGB pixels → flat f32).
    let mut patch_buf: Vec<f32> = Vec::new();
    patch_buf
        .try_reserve_exact(patch_dim)
        .map_err(|_| VisionError::AllocFailed)?;
    patch_buf.resize(patch_dim, 0.0);

    for py in 0..grid {
        for px in 0..grid {
            // Gather a 14×14×3 patch into `patch_buf` row-major HWC.
            let mut idx = 0;
            for r in 0..p {
                for c in 0..p {
                    let src_y = py * p + r;
                    let src_x = px * p + c;
                    let base = (src_y * img + src_x) * 3;
                    patch_buf[idx] = image_f32[base];
                    patch_buf[idx + 1] = image_f32[base + 1];
                    patch_buf[idx + 2] = image_f32[base + 2];
                    idx += 3;
                }
            }
            // Token index in row-major (py, px) order — matches HF's
            // `nn.Conv2d(..., stride=patch_size)` output flatten order.
            let token = py * grid + px;
            let out_row = &mut x[token * hidden..(token + 1) * hidden];
            linear_with_bias_f16(
                w_slice,
                Some(b_slice),
                hidden,
                patch_dim,
                &patch_buf,
                out_row,
            );
        }
    }
    Ok(())
}

/// Add the learned position embedding in place: `x[t, :] += pos_embed[t, :]`.
fn add_pos_embed(x: &mut [f32], weights: &VisionWeights) {
    let hidden = weights.hidden;
    let pos = slice_u16(
        &weights.pack,
        weights.pos_embed,
        weights.num_patches * hidden,
    );
    for t in 0..weights.num_patches {
        let row = &mut x[t * hidden..(t + 1) * hidden];
        let pos_row = &pos[t * hidden..(t + 1) * hidden];
        for i in 0..hidden {
            row[i] += f16_to_f32(pos_row[i]);
        }
    }
}

/// One `ViT` layer (pre-norm attention + pre-norm MLP, both with residual).
fn vit_layer(weights: &VisionWeights, layer_idx: usize, state: &mut VitState) {
    let hidden = weights.hidden;
    let heads = weights.heads;
    let head_dim = weights.head_dim;
    let num = weights.num_patches;
    let layer = weights.layers_offsets[layer_idx];

    let w_attn_norm_w = slice_u16(&weights.pack, layer.attn_norm_w, hidden);
    let w_attn_norm_b = slice_u16(&weights.pack, layer.attn_norm_b, hidden);
    let wq = slice_u16(&weights.pack, layer.wq, hidden * hidden);
    let bq = slice_u16(&weights.pack, layer.bq, hidden);
    let wk = slice_u16(&weights.pack, layer.wk, hidden * hidden);
    let bk = slice_u16(&weights.pack, layer.bk, hidden);
    let wv = slice_u16(&weights.pack, layer.wv, hidden * hidden);
    let bv = slice_u16(&weights.pack, layer.bv, hidden);
    let wo = slice_u16(&weights.pack, layer.wo, hidden * hidden);
    let bo = slice_u16(&weights.pack, layer.bo, hidden);
    let w_mlp_norm_w = slice_u16(&weights.pack, layer.mlp_norm_w, hidden);
    let w_mlp_norm_b = slice_u16(&weights.pack, layer.mlp_norm_b, hidden);
    let fc1 = slice_u16(&weights.pack, layer.fc1, weights.intermediate * hidden);
    let fc1_b = slice_u16(&weights.pack, layer.fc1_bias, weights.intermediate);
    let fc2 = slice_u16(&weights.pack, layer.fc2, hidden * weights.intermediate);
    let fc2_b = slice_u16(&weights.pack, layer.fc2_bias, hidden);

    // ── 1. Pre-attention LayerNorm into x_norm ─────────────────────────
    state.x_norm.copy_from_slice(&state.x);
    for t in 0..num {
        let row = &mut state.x_norm[t * hidden..(t + 1) * hidden];
        layer_norm(row, w_attn_norm_w, w_attn_norm_b, VIT_EPS);
    }

    // ── 2. Q/K/V projections (per token) ───────────────────────────────
    for t in 0..num {
        let inp = &state.x_norm[t * hidden..(t + 1) * hidden];
        let q_row = &mut state.q[t * hidden..(t + 1) * hidden];
        linear_with_bias_f16(wq, Some(bq), hidden, hidden, inp, q_row);
    }
    for t in 0..num {
        let inp = &state.x_norm[t * hidden..(t + 1) * hidden];
        let k_row = &mut state.k[t * hidden..(t + 1) * hidden];
        linear_with_bias_f16(wk, Some(bk), hidden, hidden, inp, k_row);
    }
    for t in 0..num {
        let inp = &state.x_norm[t * hidden..(t + 1) * hidden];
        let v_row = &mut state.v[t * hidden..(t + 1) * hidden];
        linear_with_bias_f16(wv, Some(bv), hidden, hidden, inp, v_row);
    }

    // ── 3. Attention (bidirectional — NO causal mask) ─────────────────
    // For each query token t and each head h, compute the dot product
    // against every key, scale by 1/√head_dim, softmax, then weighted
    // sum of values into attn_out[t, head_slice].
    let inv_scale = 1.0 / libm::sqrtf(head_dim as f32);
    for s in &mut state.attn_out {
        *s = 0.0;
    }
    for h in 0..heads {
        let head_off = h * head_dim;
        for qt in 0..num {
            let q_head = &state.q[qt * hidden + head_off..qt * hidden + head_off + head_dim];
            // Compute attention row (length num).
            for kt in 0..num {
                let k_head = &state.k[kt * hidden + head_off..kt * hidden + head_off + head_dim];
                state.att[kt] = dot_f32_neon(q_head, k_head) * inv_scale;
            }
            softmax_in_place(&mut state.att[..num]);
            // Weighted sum into attn_out[qt, head_off..head_off+head_dim].
            let out_head =
                &mut state.attn_out[qt * hidden + head_off..qt * hidden + head_off + head_dim];
            for kt in 0..num {
                let weight = state.att[kt];
                if weight == 0.0 {
                    continue;
                }
                let v_head = &state.v[kt * hidden + head_off..kt * hidden + head_off + head_dim];
                for d in 0..head_dim {
                    out_head[d] += weight * v_head[d];
                }
            }
        }
    }

    // ── 4. Output projection + residual: x += wo @ attn_out + bo ───────
    for t in 0..num {
        let inp = &state.attn_out[t * hidden..(t + 1) * hidden];
        let dst = &mut state.x_norm[t * hidden..(t + 1) * hidden];
        linear_with_bias_f16(wo, Some(bo), hidden, hidden, inp, dst);
    }
    for i in 0..state.x.len() {
        state.x[i] += state.x_norm[i];
    }

    // ── 5. Pre-MLP LayerNorm ───────────────────────────────────────────
    state.x_norm.copy_from_slice(&state.x);
    for t in 0..num {
        let row = &mut state.x_norm[t * hidden..(t + 1) * hidden];
        layer_norm(row, w_mlp_norm_w, w_mlp_norm_b, VIT_EPS);
    }

    // ── 6. MLP per token: x += fc2(gelu(fc1(norm(x)))) + bias ─────────
    for t in 0..num {
        let inp = &state.x_norm[t * hidden..(t + 1) * hidden];
        // fc1: (intermediate, hidden) @ (hidden,) + bias
        linear_with_bias_f16(
            fc1,
            Some(fc1_b),
            weights.intermediate,
            hidden,
            inp,
            &mut state.mlp_h,
        );
        // GELU-tanh (matches Gemma 3 / SigLIP).
        for v in &mut state.mlp_h {
            *v = gelu_tanh(*v);
        }
        // fc2: (hidden, intermediate) @ (intermediate,) + bias.
        let dst = &mut state.x_norm[t * hidden..(t + 1) * hidden];
        linear_with_bias_f16(
            fc2,
            Some(fc2_b),
            hidden,
            weights.intermediate,
            &state.mlp_h,
            dst,
        );
    }
    for i in 0..state.x.len() {
        state.x[i] += state.x_norm[i];
    }
}

/// Final encoder `LayerNorm` applied per token.
fn final_layer_norm(weights: &VisionWeights, state: &mut VitState) {
    let hidden = weights.hidden;
    let w = slice_u16(&weights.pack, weights.final_norm_w, hidden);
    let b = slice_u16(&weights.pack, weights.final_norm_b, hidden);
    for t in 0..weights.num_patches {
        let row = &mut state.x[t * hidden..(t + 1) * hidden];
        layer_norm(row, w, b, VIT_EPS);
    }
}

/// Gemma 3 multimodal projector.
///
/// Steps:
///   1. Reshape `(num_patches, hidden) → (grid, grid, hidden)`.
///   2. 4×4 average pool spatially → `(pool_side, pool_side, hidden)`
///      where `pool_side = grid / PROJECTOR_POOL`.
///   3. Flatten to `(image_tokens, hidden)`.
///   4. Gemma `RMSNorm` `(1 + w)`-pre-folded on the hidden axis.
///   5. Linear `(projector_out_dim, hidden)` (no bias) →
///      `(image_tokens, projector_out_dim)`.
fn projector(weights: &VisionWeights, encoder_out: &[f32], out: &mut [f32]) {
    let grid = weights.grid;
    let pool_side = grid / PROJECTOR_POOL;
    let hidden = weights.hidden;
    let pout = weights.projector_out_dim;
    let stride = PROJECTOR_POOL;
    let inv_n = 1.0 / (stride * stride) as f32;

    // Reusable per-token pooled buffer (hidden) → norm → project.
    let mut pooled: Vec<f32> = alloc::vec![0.0; hidden];
    let norm_w = slice_u16(&weights.pack, weights.projector_norm_w, hidden);
    let proj_w = slice_u16(&weights.pack, weights.projector_weight, pout * hidden);

    for ty in 0..pool_side {
        for tx in 0..pool_side {
            // 4×4 average over the source grid window.
            pooled.fill(0.0);
            for sy in 0..stride {
                let src_y = ty * stride + sy;
                for sx in 0..stride {
                    let src_x = tx * stride + sx;
                    let src_token = src_y * grid + src_x;
                    let src = &encoder_out[src_token * hidden..(src_token + 1) * hidden];
                    for i in 0..hidden {
                        pooled[i] += src[i];
                    }
                }
            }
            for v in &mut pooled {
                *v *= inv_n;
            }
            // RMSNorm with Gemma-style pre-folded `(1 + w)` weight.
            rmsnorm_gemma_f16(&mut pooled, norm_w);
            // Linear projection → (pout,).
            let token = ty * pool_side + tx;
            let dst = &mut out[token * pout..(token + 1) * pout];
            linear_with_bias_f16(proj_w, None, pout, hidden, &pooled, dst);
        }
    }
}

/// Run a `SigLIP` forward pass on an already-preprocessed image and
/// return `image_tokens × projector_out_dim` f32 embeddings ready for
/// the text decoder.
///
/// `image_f32` must be the SigLIP-normalised image in HWC f32 layout
/// at the encoder's native resolution (`image_size × image_size × 3`).
/// Callers typically obtain it via
/// `vision_preprocess::image_preprocess_rgb_to_f32(..., SIGLIP_MEAN, SIGLIP_STD)`.
pub fn encode_image(weights: &VisionWeights, image_f32: &[f32]) -> Result<Vec<f32>, VisionError> {
    let mut state = VitState::new(weights.num_patches, weights.hidden, weights.intermediate)?;
    patch_embed(image_f32, weights, &mut state.x)?;
    add_pos_embed(&mut state.x, weights);
    for layer in 0..weights.layers {
        vit_layer(weights, layer, &mut state);
    }
    final_layer_norm(weights, &mut state);

    let mut out: Vec<f32> = Vec::new();
    out.try_reserve_exact(weights.image_tokens * weights.projector_out_dim)
        .map_err(|_| VisionError::AllocFailed)?;
    out.resize(weights.image_tokens * weights.projector_out_dim, 0.0);
    projector(weights, &state.x, &mut out);
    Ok(out)
}

// ────────────────────────────────────────────────────────────────────────
// Suppress "unused import" warnings on bare-metal builds where the
// optimisation helpers above only flow through ViT attention.
// ────────────────────────────────────────────────────────────────────────
#[allow(dead_code)]
fn _silence_unused() {
    // axpy_f16_to_f32_neon is kept here as an explicit re-export hook —
    // a future flash-attention rewrite of `vit_layer` will call it
    // directly on the V cache rather than reading through f32 buffers,
    // so we keep the import to avoid unused-import churn in the
    // intermediate state.
    let mut buf = [0.0_f32; 4];
    let zeros = [0_u16; 4];
    axpy_f16_to_f32_neon(&mut buf, &zeros, 0.0);
}
