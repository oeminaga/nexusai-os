//! GGUF → `.nxllm` pack v2 converter (pure, alloc-only leaf module).
//!
//! Converts a GGUF v3 blob (as parsed by `llm_gguf`) into the kernel's pack
//! v2 wire format (as parsed by `llm_pack_header` / `llm_engine::parse_pack`),
//! so a GGUF model can be staged once into the same byte image the loader
//! already understands. This is the in-kernel counterpart of the host-side
//! `tools/gguf_to_nxllm.py` + `tools/pack_llm_v2.py` pipeline, with one
//! fidelity improvement: Q4_0 blocks are transcoded *directly* into the
//! engine's Q4_ROW32 layout (fp16 scale → f32 scale, nibble re-interleave)
//! instead of dequantize→requantize, so no precision is lost in transit.
//!
//! v1 scope: Llama family only (`general.architecture == "llama"` — covers
//! TinyLlama / Llama 2 / Llama 3.x geometry). gemma2 / phi3 / qwen2 need
//! arch-conditional pack sections (extra norms, LongRope factors, QKV
//! biases) and are rejected with `GgufPackError::UnsupportedArch`.
//!
//! Weight quant handling:
//!   - Q4_0 (type 2): exact block transcode (fp16 scale → f32, nibble
//!     re-interleave) — lossless.
//!   - Q4_1 (type 3) and Q6_K (type 14): dequantize → requantize to
//!     Q4_ROW32, the same treatment the host packer gives non-Q4_0 sources
//!     (`pack_llm_v2.py::quantize_q4_rows`). These show up in real Q4_0
//!     downloads: Q6_K for `output.weight` (TinyLlama) / `token_embd.weight`
//!     (Llama 3.2), Q4_1 for `ffn_down.weight` (Llama 3.2). NOTE: the host
//!     packer optionally keeps Q6_K embeddings at F16 (`--embed-precision
//!     f16`, pack `ModelArch.reserved == 1`) to avoid requant drift; this
//!     converter always requantizes to Q4_ROW32, trading a small fidelity
//!     loss on the embedding for a uniform on-device format.
//!   - everything else: `BadTensorType`.
//!
//! Leaf module: no kernel imports beyond the other pure leaves
//! (`llm_gguf`, `llm_model_arch`, `llm_pack_header`), so host tests can
//! `#[path]`-mount it (see `tests/kernel_unit_tests.rs`).

#![cfg(feature = "llm-gguf-direct")]
#![allow(dead_code)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::kernel::llm_gguf::{
    metadata_to_model_arch, parse_metadata_with_offset, parse_tensor_table_with_offset,
    parse_tokenizer_kv, GgufError, GgufTensorEntry, ALLOWED_QUANT_TYPE, GGML_TYPE_F32,
    GGML_TYPE_Q4_1, GGML_TYPE_Q6_K,
};
use crate::kernel::llm_model_arch::TokenizerKind;
use crate::kernel::llm_pack_header::{ARCH_LLAMA, PACK_MAGIC, PACK_VERSION_V2, QUANT_Q4_ROW32};

/// GGUF Q4_0 block: fp16 scale + 16 nibble bytes covering 32 values.
const GGUF_Q4_0_BLOCK_BYTES: usize = 18;
/// GGUF Q4_1 block: fp16 scale + fp16 min + 16 nibble bytes / 32 values.
const GGUF_Q4_1_BLOCK_BYTES: usize = 20;
/// GGUF Q6_K super-block: ql[128] + qh[64] + scales[16×i8] + fp16 d,
/// covering 256 values.
const GGUF_Q6_K_SUPERBLOCK_BYTES: usize = 210;
/// Values per Q6_K super-block.
const Q6_K_SUPERBLOCK_ELEMS: usize = 256;
/// Engine Q4_ROW32 block: f32 scale + 16 interleaved-nibble bytes.
pub const Q4_ROW32_BLOCK_BYTES: usize = 20;
/// Values per quantization block (Q4_0 / Q4_1 / Q4_ROW32).
pub const Q4_BLOCK_ELEMS: usize = 32;
/// Pack piece flag bit 0 — mirrors `llm_engine::PIECE_FLAG_SPECIAL`. Set from
/// GGUF `token_type` ∈ {CONTROL(3), USER_DEFINED(4), UNUSED(6)}.
const PIECE_FLAG_SPECIAL: u16 = 0x0001;
/// GGUF token_type values that map to `PIECE_FLAG_SPECIAL`.
const SPECIAL_TOKEN_TYPES: [u32; 3] = [3, 4, 6];
/// Cap the pack seq_len the same way the host packer does for edge devices.
const MAX_PACK_SEQ_LEN: u32 = 2048;

#[derive(Debug, PartialEq)]
pub enum GgufPackError {
    /// Lower-level GGUF parse failure (allowlist, truncation, alloc, …).
    Gguf(GgufError),
    /// Architecture is not `llama` (gemma2 / phi3 / qwen2 need pack sections
    /// this converter does not emit yet).
    UnsupportedArch(String),
    /// `tokenizer.ggml.tokens` missing or empty.
    MissingTokens,
    /// `scores` / `token_type` present but not the same length as `tokens`.
    TokenizerLengthMismatch,
    /// A token piece is empty — the pack loader rejects `len == 0` pieces.
    EmptyPiece,
    /// A token piece exceeds the u16 length field.
    PieceTooLong(usize),
    /// dim/heads/kv-heads/layers/hidden/context metadata is zero or
    /// geometrically inconsistent (`dim % heads`, `heads % kv_heads`, odd
    /// head_dim — RoPE pairs need an even head_dim).
    BadGeometry,
    /// A required tensor (`token_embd.weight`, `blk.{i}.…`, `output_norm.weight`)
    /// is absent from the tensor table.
    MissingTensor(String),
    /// Tensor has the wrong ggml_type for its role (weights must be Q4_0,
    /// norms F32).
    BadTensorType {
        name: String,
        expected: u32,
        actual: u32,
    },
    /// Tensor rank/shape does not match the geometry derived from metadata.
    BadTensorShape(String),
    /// A `tokenizer.ggml.merges` entry could not be resolved to token IDs
    /// (missing separator space, or a side / merged text absent from the
    /// token table).
    UnresolvableMerge(String),
    /// Tensor data extends past the end of the blob.
    Truncated,
    Alloc,
}

impl From<GgufError> for GgufPackError {
    fn from(e: GgufError) -> Self {
        GgufPackError::Gguf(e)
    }
}

/// FP16 → FP32 conversion (IEEE 754 binary16 → binary32).
///
/// Replicated from `llm_engine::f16_to_f32` (do NOT import — this module is a
/// leaf mountable by host tests, and the engine pulls in the full runtime).
/// GGUF Q4_0 scales are fp16; the engine's Q4_ROW32 blocks store f32 scales.
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) & 0x1) as u32;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let mant = (bits & 0x3FF) as u32;
    let f32_bits: u32 = if exp == 0 {
        if mant == 0 {
            sign << 31
        } else {
            // Subnormal: normalize into FP32.
            let mut m = mant;
            let mut e: i32 = -14;
            while (m & 0x400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x3FF;
            (sign << 31) | (((e + 127) as u32) << 23) | (m << 13)
        }
    } else if exp == 0x1F {
        // Inf / NaN.
        (sign << 31) | (0xFFu32 << 23) | (mant << 13)
    } else {
        (sign << 31) | ((exp + 127 - 15) << 23) | (mant << 13)
    };
    f32::from_bits(f32_bits)
}

/// Transcode one GGUF Q4_0 block (18 bytes) into one engine Q4_ROW32 block
/// (20 bytes). Returns `None` when `src.len() != 18`.
///
/// GGUF Q4_0 covers 32 values as `v[k] = (qs[k] & 0xF) - 8` for k < 16 and
/// `v[k] = (qs[k-16] >> 4) - 8` for k ≥ 16, times the fp16 scale. The engine
/// (`dequantize_q4_row`) expects byte j's low nibble = value 2j and high
/// nibble = value 2j+1 — i.e. an interleaved re-pack of the same nibbles.
/// Values are preserved exactly; only the scale widens fp16 → f32.
pub fn q4_0_block_to_row32(src: &[u8]) -> Option<[u8; Q4_ROW32_BLOCK_BYTES]> {
    if src.len() != GGUF_Q4_0_BLOCK_BYTES {
        return None;
    }
    let mut out = [0u8; Q4_ROW32_BLOCK_BYTES];
    convert_block(src, &mut out);
    Some(out)
}

fn convert_block(src: &[u8], dst: &mut [u8]) {
    debug_assert_eq!(src.len(), GGUF_Q4_0_BLOCK_BYTES);
    debug_assert_eq!(dst.len(), Q4_ROW32_BLOCK_BYTES);
    let scale = f16_to_f32(u16::from_le_bytes([src[0], src[1]]));
    dst[0..4].copy_from_slice(&scale.to_le_bytes());
    let qs = &src[2..GGUF_Q4_0_BLOCK_BYTES];
    // Low-nibble lane (values 0..16): out byte j packs values 2j, 2j+1.
    for j in 0..8 {
        dst[4 + j] = (qs[2 * j] & 0x0F) | ((qs[2 * j + 1] & 0x0F) << 4);
    }
    // High-nibble lane (values 16..32): out byte j packs values 2j, 2j+1
    // sourced from the high nibbles of qs[2j-16], qs[2j+1-16].
    for j in 8..16 {
        dst[4 + j] = (qs[2 * j - 16] >> 4) | ((qs[2 * j + 1 - 16] >> 4) << 4);
    }
}

/// Dequantize one GGUF Q4_1 block (20 bytes) into 32 f32 values. Returns
/// `None` when `src.len() != 20`.
///
/// Layout: `[fp16 d][fp16 m][16 qs bytes]`; value k = `(qs[k] & 0xF) * d + m`
/// for k < 16 and `(qs[k-16] >> 4) * d + m` for k ≥ 16 — the same grouped
/// (non-interleaved) nibble order as Q4_0, but affine (scale + min) instead
/// of symmetric.
pub fn q4_1_dequant(src: &[u8], out: &mut [f32; Q4_BLOCK_ELEMS]) -> Option<()> {
    if src.len() != GGUF_Q4_1_BLOCK_BYTES {
        return None;
    }
    let d = f16_to_f32(u16::from_le_bytes([src[0], src[1]]));
    let m = f16_to_f32(u16::from_le_bytes([src[2], src[3]]));
    let qs = &src[4..GGUF_Q4_1_BLOCK_BYTES];
    for k in 0..16 {
        out[k] = (qs[k] & 0x0F) as f32 * d + m;
    }
    for k in 16..32 {
        out[k] = (qs[k - 16] >> 4) as f32 * d + m;
    }
    Some(())
}

/// Dequantize one GGUF Q6_K super-block (210 bytes) into 256 f32 values.
/// Returns `None` when `src.len() != 210`.
///
/// Canonical llama.cpp `dequantize_row_q6_K` layout:
/// `[ql 128B][qh 64B][scales 16×i8][fp16 d]`, processed as two 128-value
/// halves. Per half, ql holds the low 4 bits and qh the high 2 bits of each
/// 6-bit code; the four 32-value streams within a half take
/// (ql[l], ql[l+32]) × (low nibble, high nibble) with qh bit-pairs 0/2/4/6,
/// and scale index `l/16 + 2*stream`. value = `d * scale * (q6 - 32)`.
pub fn q6k_dequant(src: &[u8], out: &mut [f32; Q6_K_SUPERBLOCK_ELEMS]) -> Option<()> {
    if src.len() != GGUF_Q6_K_SUPERBLOCK_BYTES {
        return None;
    }
    let ql = &src[0..128];
    let qh = &src[128..192];
    let sc = &src[192..208];
    let d = f16_to_f32(u16::from_le_bytes([src[208], src[209]]));
    for half in 0..2 {
        let ql_h = &ql[half * 64..half * 64 + 64];
        let qh_h = &qh[half * 32..half * 32 + 32];
        let sc_h = &sc[half * 8..half * 8 + 8];
        let y = &mut out[half * 128..half * 128 + 128];
        for l in 0..32 {
            let is = l / 16;
            let q1 = ((ql_h[l] & 0x0F) | ((qh_h[l] & 0x03) << 4)) as i32 - 32;
            let q2 = ((ql_h[l + 32] & 0x0F) | (((qh_h[l] >> 2) & 0x03) << 4)) as i32 - 32;
            let q3 = ((ql_h[l] >> 4) | (((qh_h[l] >> 4) & 0x03) << 4)) as i32 - 32;
            let q4 = ((ql_h[l + 32] >> 4) | (((qh_h[l] >> 6) & 0x03) << 4)) as i32 - 32;
            y[l] = d * sc_h[is] as i8 as f32 * q1 as f32;
            y[l + 32] = d * sc_h[is + 2] as i8 as f32 * q2 as f32;
            y[l + 64] = d * sc_h[is + 4] as i8 as f32 * q3 as f32;
            y[l + 96] = d * sc_h[is + 6] as i8 as f32 * q4 as f32;
        }
    }
    Some(())
}

/// Requantize 32 f32 values into one engine Q4_ROW32 block (20 bytes).
///
/// Mirrors the simple signed-max scheme of llama.cpp `make_qx_quants` /
/// `pack_llm_v2.py::quantize_q4_rows`: `d = amax / -8` where `amax` is the
/// value with the largest |x| *keeping its sign* (so the extreme value maps
/// to q = -8 exactly), `q_i = clip(round(x_i / d), -8, 7)`, nibble = q + 8.
/// Nibbles are interleaved per the engine rule (byte j: low = value 2j,
/// high = value 2j+1). An all-zero block yields scale 0.0 and all nibbles 8
/// (q = 0), which decodes back to exact zeros.
pub fn requant_q4_row32(vals: &[f32; Q4_BLOCK_ELEMS]) -> [u8; Q4_ROW32_BLOCK_BYTES] {
    let mut amax = 0.0_f32;
    let mut max_abs = 0.0_f32;
    for &v in vals.iter() {
        let a = v.abs();
        if a > max_abs {
            max_abs = a;
            amax = v;
        }
    }
    // Explicit +0.0 for the all-zero block: `0.0 / -8.0` would give -0.0,
    // which compares equal but needlessly poisons the scale bits.
    let d = if amax == 0.0 { 0.0 } else { amax / -8.0 };
    let id = if d == 0.0 { 0.0 } else { 1.0 / d };
    let mut out = [0u8; Q4_ROW32_BLOCK_BYTES];
    out[0..4].copy_from_slice(&d.to_le_bytes());
    for (i, &v) in vals.iter().enumerate() {
        // no_std: f32::round is std-only, so round half away from zero via
        // add-±0.5 + truncation (exact for these magnitudes, |v*id| ≤ ~8).
        let scaled = v * id;
        let q = if scaled >= 0.0 {
            (scaled + 0.5) as i32
        } else {
            (scaled - 0.5) as i32
        };
        let q = q.clamp(-8, 7);
        let nibble = (q + 8) as u8;
        if i % 2 == 0 {
            out[4 + i / 2] |= nibble;
        } else {
            out[4 + i / 2] |= nibble << 4;
        }
    }
    out
}

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_f32(out: &mut Vec<u8>, v: f32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn align_up(x: usize, align: usize) -> usize {
    if align == 0 {
        return x;
    }
    x.div_ceil(align) * align
}

fn find_tensor<'a>(tensors: &'a [GgufTensorEntry], name: &str) -> Option<&'a GgufTensorEntry> {
    tensors.iter().find(|t| t.name == name)
}

/// Absolute byte range of a tensor's data: `data_start` is the tensor-data
/// region base (end of the tensor table aligned up to `general.alignment`),
/// `data_offset` is relative to it. Bounds-checked against the blob.
fn tensor_data<'a>(
    gguf: &'a [u8],
    data_start: usize,
    entry: &GgufTensorEntry,
    byte_len: usize,
) -> Result<&'a [u8], GgufPackError> {
    let start = data_start
        .checked_add(entry.data_offset as usize)
        .ok_or(GgufPackError::Truncated)?;
    let end = start
        .checked_add(byte_len)
        .ok_or(GgufPackError::Truncated)?;
    if end > gguf.len() {
        return Err(GgufPackError::Truncated);
    }
    Ok(&gguf[start..end])
}

/// Destination row for the RoPE neox→interleaved permutation (see
/// `convert_weight_q4_rows`). Identity when `rope_heads` is `None`.
fn rope_dest_row(r: usize, rows: usize, rope_heads: Option<usize>) -> usize {
    match rope_heads {
        Some(n_heads) => {
            let head_rows = rows / n_heads;
            let half = head_rows / 2;
            let h = r / head_rows;
            let i = r % head_rows;
            if i < half {
                h * head_rows + 2 * i
            } else {
                h * head_rows + 2 * (i - half) + 1
            }
        }
        None => r,
    }
}

/// Convert a full Q4_0 weight tensor (rows × cols, GGUF row-major with `cols`
/// contiguous) into Q4_ROW32 blocks appended to `out`.
///
/// `rope_heads`: when `Some(n)`, output rows are permuted per head from the
/// HF/GGUF "neox" RoPE layout (pairs at `(i, i + head_dim/2)`) into the
/// kernel's interleaved layout (pairs at `(2i, 2i+1)` — see
/// `llm_engine::apply_rope`). Same transform as
/// `pack_llm_v2.py::permute_rope_rows`, applied to wq/wk only. Rows are
/// contiguous in both layouts, so the permutation is a row-granular scatter
/// of whole converted rows.
fn convert_weight_q4_rows(
    src: &[u8],
    rows: usize,
    cols: usize,
    rope_heads: Option<usize>,
    out: &mut Vec<u8>,
) {
    let blocks_per_row = cols / Q4_BLOCK_ELEMS;
    let row_in = blocks_per_row * GGUF_Q4_0_BLOCK_BYTES;
    let row_out = blocks_per_row * Q4_ROW32_BLOCK_BYTES;
    debug_assert_eq!(src.len(), rows * row_in);
    let base = out.len();
    out.resize(base + rows * row_out, 0);
    for r in 0..rows {
        let dest_r = rope_dest_row(r, rows, rope_heads);
        let srow = &src[r * row_in..(r + 1) * row_in];
        let dstart = base + dest_r * row_out;
        for b in 0..blocks_per_row {
            convert_block(
                &srow[b * GGUF_Q4_0_BLOCK_BYTES..(b + 1) * GGUF_Q4_0_BLOCK_BYTES],
                &mut out
                    [dstart + b * Q4_ROW32_BLOCK_BYTES..dstart + (b + 1) * Q4_ROW32_BLOCK_BYTES],
            );
        }
    }
}

/// Convert a full Q4_1 or Q6_K weight tensor (rows × cols, GGUF row-major)
/// into Q4_ROW32 blocks appended to `out`, via dequantize → requantize. Same
/// row-scatter semantics for `rope_heads` as `convert_weight_q4_rows`.
fn convert_weight_requant_rows(
    src: &[u8],
    rows: usize,
    cols: usize,
    ggml_type: u32,
    rope_heads: Option<usize>,
    out: &mut Vec<u8>,
) {
    let blocks_per_row = cols / Q4_BLOCK_ELEMS;
    let row_in = match ggml_type {
        GGML_TYPE_Q4_1 => blocks_per_row * GGUF_Q4_1_BLOCK_BYTES,
        GGML_TYPE_Q6_K => (cols / Q6_K_SUPERBLOCK_ELEMS) * GGUF_Q6_K_SUPERBLOCK_BYTES,
        _ => unreachable!("dispatch guards the type"),
    };
    let row_out = blocks_per_row * Q4_ROW32_BLOCK_BYTES;
    debug_assert_eq!(src.len(), rows * row_in);
    let base = out.len();
    out.resize(base + rows * row_out, 0);
    // Per-row f32 scratch — Q4_ROW32 blocks never span rows, so dequant one
    // row, requant block-by-block, scatter to the permuted destination row.
    let mut row_vals = alloc::vec![0.0_f32; cols];
    for r in 0..rows {
        let srow = &src[r * row_in..(r + 1) * row_in];
        match ggml_type {
            GGML_TYPE_Q4_1 => {
                for (b, chunk) in srow.chunks_exact(GGUF_Q4_1_BLOCK_BYTES).enumerate() {
                    let mut block = [0.0_f32; Q4_BLOCK_ELEMS];
                    let ok = q4_1_dequant(chunk, &mut block);
                    debug_assert!(ok.is_some());
                    row_vals[b * Q4_BLOCK_ELEMS..(b + 1) * Q4_BLOCK_ELEMS].copy_from_slice(&block);
                }
            }
            GGML_TYPE_Q6_K => {
                for (b, chunk) in srow.chunks_exact(GGUF_Q6_K_SUPERBLOCK_BYTES).enumerate() {
                    let mut sblock = [0.0_f32; Q6_K_SUPERBLOCK_ELEMS];
                    let ok = q6k_dequant(chunk, &mut sblock);
                    debug_assert!(ok.is_some());
                    row_vals[b * Q6_K_SUPERBLOCK_ELEMS..(b + 1) * Q6_K_SUPERBLOCK_ELEMS]
                        .copy_from_slice(&sblock);
                }
            }
            _ => unreachable!("dispatch guards the type"),
        }
        let dest_r = rope_dest_row(r, rows, rope_heads);
        let dstart = base + dest_r * row_out;
        for b in 0..blocks_per_row {
            let mut vals = [0.0_f32; Q4_BLOCK_ELEMS];
            vals.copy_from_slice(&row_vals[b * Q4_BLOCK_ELEMS..(b + 1) * Q4_BLOCK_ELEMS]);
            let packed = requant_q4_row32(&vals);
            out[dstart + b * Q4_ROW32_BLOCK_BYTES..dstart + (b + 1) * Q4_ROW32_BLOCK_BYTES]
                .copy_from_slice(&packed);
        }
    }
}

/// Locate, validate, and convert one weight tensor of shape `[cols, rows]`
/// (GGUF stores shape innermost-first) into Q4_ROW32 blocks appended to
/// `out`. Dispatches on ggml_type: Q4_0 transcodes exactly; Q4_1 / Q6_K go
/// through dequantize → requantize; anything else is rejected.
fn emit_weight(
    gguf: &[u8],
    data_start: usize,
    tensors: &[GgufTensorEntry],
    name: &str,
    rows: usize,
    cols: usize,
    rope_heads: Option<usize>,
    out: &mut Vec<u8>,
) -> Result<(), GgufPackError> {
    let entry = find_tensor(tensors, name)
        .ok_or_else(|| GgufPackError::MissingTensor(String::from(name)))?;
    // Q4_ROW32 blocks cover 32 contiguous columns; ragged rows are
    // unrepresentable in the engine layout. Q6_K additionally needs whole
    // 256-value super-blocks per row (GGML guarantees ne[0] % 256 == 0).
    let col_alignment_ok = match entry.ggml_type {
        ALLOWED_QUANT_TYPE | GGML_TYPE_Q4_1 => cols % Q4_BLOCK_ELEMS == 0,
        GGML_TYPE_Q6_K => cols % Q6_K_SUPERBLOCK_ELEMS == 0,
        _ => true, // rejected below as BadTensorType
    };
    if entry.n_dim != 2
        || entry.shape[0] != cols as u64
        || entry.shape[1] != rows as u64
        || !col_alignment_ok
        || rope_heads.is_some_and(|n| n == 0 || rows % n != 0)
    {
        return Err(GgufPackError::BadTensorShape(String::from(name)));
    }
    match entry.ggml_type {
        ALLOWED_QUANT_TYPE => {
            let byte_len = rows * (cols / Q4_BLOCK_ELEMS) * GGUF_Q4_0_BLOCK_BYTES;
            let src = tensor_data(gguf, data_start, entry, byte_len)?;
            convert_weight_q4_rows(src, rows, cols, rope_heads, out);
        }
        GGML_TYPE_Q4_1 | GGML_TYPE_Q6_K => {
            let byte_len = if entry.ggml_type == GGML_TYPE_Q4_1 {
                rows * (cols / Q4_BLOCK_ELEMS) * GGUF_Q4_1_BLOCK_BYTES
            } else {
                rows * (cols / Q6_K_SUPERBLOCK_ELEMS) * GGUF_Q6_K_SUPERBLOCK_BYTES
            };
            let src = tensor_data(gguf, data_start, entry, byte_len)?;
            convert_weight_requant_rows(src, rows, cols, entry.ggml_type, rope_heads, out);
        }
        actual => {
            return Err(GgufPackError::BadTensorType {
                name: String::from(name),
                expected: ALLOWED_QUANT_TYPE,
                actual,
            });
        }
    }
    Ok(())
}

/// Locate, validate, and copy one F32 norm vector (`len` elements) into `out`.
/// The pack stores norms as raw LE f32, identical to the GGUF layout — a
/// straight byte copy, no conversion.
fn emit_norm(
    gguf: &[u8],
    data_start: usize,
    tensors: &[GgufTensorEntry],
    name: &str,
    len: usize,
    out: &mut Vec<u8>,
) -> Result<(), GgufPackError> {
    let entry = find_tensor(tensors, name)
        .ok_or_else(|| GgufPackError::MissingTensor(String::from(name)))?;
    if entry.ggml_type != GGML_TYPE_F32 {
        return Err(GgufPackError::BadTensorType {
            name: String::from(name),
            expected: GGML_TYPE_F32,
            actual: entry.ggml_type,
        });
    }
    if entry.n_dim != 1 || entry.shape[0] != len as u64 {
        return Err(GgufPackError::BadTensorShape(String::from(name)));
    }
    let src = tensor_data(gguf, data_start, entry, len * 4)?;
    out.extend_from_slice(src);
    Ok(())
}

/// Convert a GGUF v3 blob into a `.nxllm` pack v2 image.
///
/// Three passes over the metadata region (geometry, tensor table, tokenizer
/// arrays) — cheap relative to the weight transcode, and it keeps the
/// existing `llm_gguf` parsers unmodified in structure.
///
/// Wire layout emitted (matches `llm_engine::parse_pack` read order):
///   header (152 B) → pieces → [merges, HF-BPE only] → att_rms → ffn_rms →
///   final_rms → token_embedding → wq → wk → wv → wo → w1 → w2 → w3 →
///   [classifier, only when `output.weight` exists in the GGUF].
pub fn gguf_to_nxllm_pack(gguf: &[u8]) -> Result<Vec<u8>, GgufPackError> {
    let (md, _md_end) = parse_metadata_with_offset(gguf)?;
    if md.arch != "llama" {
        return Err(GgufPackError::UnsupportedArch(md.arch));
    }
    let (tensors, table_end) = parse_tensor_table_with_offset(gguf)?;
    let tok = parse_tokenizer_kv(gguf)?;

    if tok.tokens.is_empty() {
        return Err(GgufPackError::MissingTokens);
    }
    if (!tok.scores.is_empty() && tok.scores.len() != tok.tokens.len())
        || (!tok.token_types.is_empty() && tok.token_types.len() != tok.tokens.len())
    {
        return Err(GgufPackError::TokenizerLengthMismatch);
    }

    let dim = md.embedding_length as usize;
    let hidden_dim = md.feed_forward_length as usize;
    let layers = md.block_count as usize;
    let heads = md.head_count as usize;
    let kv_heads = md.head_count_kv as usize;
    let vocab = tok.tokens.len();
    if dim == 0
        || hidden_dim == 0
        || layers == 0
        || heads == 0
        || kv_heads == 0
        || md.context_length == 0
        || dim % heads != 0
        || heads % kv_heads != 0
    {
        return Err(GgufPackError::BadGeometry);
    }
    let head_dim = dim / heads;
    // RoPE rotates adjacent pairs — an odd head_dim cannot be permuted into
    // the kernel's interleaved layout.
    if head_dim == 0 || head_dim % 2 != 0 {
        return Err(GgufPackError::BadGeometry);
    }
    let q_dim = heads * head_dim;
    let kv_dim = kv_heads * head_dim;
    let seq_len = md.context_length.min(MAX_PACK_SEQ_LEN);

    // Tied embeddings: GGUFs without a separate `output.weight` alias the
    // embedding for the output projection. Mirrors the host packer's
    // "no lm_head ⇒ shared_classifier" fallback; `arch.tie_embeds` stays as
    // `metadata_to_model_arch` reports it (0 for Llama) exactly like
    // `pack_llm_v2.py`'s llama default.
    let shared_classifier = find_tensor(&tensors, "output.weight").is_none();

    let mut arch = metadata_to_model_arch(&md);
    // `metadata_to_model_arch` leaves vocab_size = 0 for the caller to fill
    // once the tokenizer payload is parsed (see its doc comment).
    arch.vocab_size = vocab as u32;

    let is_hf_bpe = matches!(
        TokenizerKind::from_u32(arch.tokenizer_kind),
        TokenizerKind::HfBpeLlama3 | TokenizerKind::HfBpeQwen2
    );

    let alignment = if md.alignment == 0 { 32 } else { md.alignment } as usize;
    let data_start = align_up(table_end, alignment);

    // ── Piece table pre-scan: lengths, flags, max_piece_bytes, byte total ──
    let mut pieces_bytes = 0_usize;
    let mut max_piece_bytes = 0_usize;
    for text in &tok.tokens {
        let len = text.len();
        if len == 0 {
            return Err(GgufPackError::EmptyPiece);
        }
        if len > u16::MAX as usize {
            return Err(GgufPackError::PieceTooLong(len));
        }
        pieces_bytes += 8 + len;
        max_piece_bytes = max_piece_bytes.max(len);
    }

    let merges_bytes = if is_hf_bpe {
        4 + 16 * tok.merges.len()
    } else {
        0
    };
    let norms_bytes = (2 * layers * dim + dim) * 4;
    let q4_bytes = |rows: usize, cols: usize| rows * (cols / Q4_BLOCK_ELEMS) * Q4_ROW32_BLOCK_BYTES;
    let weights_bytes = q4_bytes(vocab, dim)          // token_embedding
        + q4_bytes(layers * q_dim, dim)               // wq
        + q4_bytes(layers * kv_dim, dim)              // wk
        + q4_bytes(layers * kv_dim, dim)              // wv
        + q4_bytes(layers * dim, q_dim)               // wo
        + q4_bytes(layers * hidden_dim, dim)          // w1
        + q4_bytes(layers * dim, hidden_dim)          // w2
        + q4_bytes(layers * hidden_dim, dim)          // w3
        + if shared_classifier { 0 } else { q4_bytes(vocab, dim) };

    let total = crate::kernel::llm_pack_header::HEADER_BYTES_V2
        + pieces_bytes
        + merges_bytes
        + norms_bytes
        + weights_bytes;
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| GgufPackError::Alloc)?;

    // ── Header: 20-u32 v1 block + 16-u32 ModelArch block (152 bytes) ──
    out.extend_from_slice(PACK_MAGIC);
    push_u32(&mut out, PACK_VERSION_V2);
    push_u32(&mut out, ARCH_LLAMA);
    push_u32(&mut out, QUANT_Q4_ROW32);
    push_u32(&mut out, dim as u32);
    push_u32(&mut out, hidden_dim as u32);
    push_u32(&mut out, layers as u32);
    push_u32(&mut out, heads as u32);
    push_u32(&mut out, kv_heads as u32);
    push_u32(&mut out, vocab as u32);
    push_u32(&mut out, seq_len);
    push_u32(&mut out, md.bos);
    push_u32(&mut out, md.eos);
    push_u32(&mut out, 0); // unk — pack v2 reserves the slot; GGUF unknown_token_id is not propagated
    push_u32(&mut out, u32::from(shared_classifier));
    push_u32(&mut out, vocab as u32); // piece_count == vocab_size
    push_u32(&mut out, max_piece_bytes as u32);
    for _ in 0..4 {
        push_u32(&mut out, 0); // reserved
    }
    // ModelArch block — field order load-bearing, mirrors
    // `llm_model_arch::ModelArch` / `llm_pack_header::parse_pack_header`.
    let arch_words = [
        arch.arch_kind,
        arch.act_fn,
        arch.norm_kind,
        arch.rope_theta_x1000,
        arch.rope_scaling_kind,
        arch.rope_scaling_factor_x1000,
        arch.swa_window,
        arch.swa_pattern,
        arch.tie_embeds,
        arch.final_logit_softcap_x1000,
        arch.attn_logit_softcap_x1000,
        arch.head_dim,
        arch.model_card_hash,
        arch.tokenizer_kind,
        arch.vocab_size,
        arch.reserved,
    ];
    for w in arch_words {
        push_u32(&mut out, w);
    }

    // ── Tokenizer pieces: [len u16][flags u16][score f32][bytes] ──
    for (i, text) in tok.tokens.iter().enumerate() {
        let flags = match tok.token_types.get(i) {
            Some(t) if SPECIAL_TOKEN_TYPES.contains(t) => PIECE_FLAG_SPECIAL,
            _ => 0,
        };
        let score = tok.scores.get(i).copied().unwrap_or(0.0);
        push_u16(&mut out, text.len() as u16);
        push_u16(&mut out, flags);
        push_f32(&mut out, score);
        out.extend_from_slice(text.as_bytes());
    }

    // ── HF-BPE merges block (Llama 3 / Qwen 2 tokenizer kinds only) ──
    if is_hf_bpe {
        // Piece text → token ID. Duplicate texts (legal in sloppy vocabs)
        // resolve to the LAST id — matching the engine pack loader's
        // `PieceVocabIndex::build` dedup (which reproduces the old
        // `BTreeMap::insert` overwrite rule), so merge IDs stay consistent
        // with the encoder's byte-key index.
        let mut id_of: BTreeMap<&[u8], u32> = BTreeMap::new();
        for (i, text) in tok.tokens.iter().enumerate() {
            id_of.insert(text.as_bytes(), i as u32);
        }
        push_u32(&mut out, tok.merges.len() as u32);
        for (rank, merge) in tok.merges.iter().enumerate() {
            let space = merge
                .find(' ')
                .ok_or_else(|| GgufPackError::UnresolvableMerge(merge.clone()))?;
            let left = &merge[..space];
            let right = &merge[space + 1..];
            let left_id = *id_of
                .get(left.as_bytes())
                .ok_or_else(|| GgufPackError::UnresolvableMerge(merge.clone()))?;
            let right_id = *id_of
                .get(right.as_bytes())
                .ok_or_else(|| GgufPackError::UnresolvableMerge(merge.clone()))?;
            // The merged token's text is the two sides concatenated WITHOUT
            // the separator space.
            let merged = alloc::format!("{}{}", left, right);
            let merged_id = *id_of
                .get(merged.as_bytes())
                .ok_or_else(|| GgufPackError::UnresolvableMerge(merge.clone()))?;
            push_u32(&mut out, left_id);
            push_u32(&mut out, right_id);
            push_u32(&mut out, merged_id);
            push_u32(&mut out, rank as u32);
        }
    }

    // ── RMS-norm vectors: att_rms[layers*dim], ffn_rms[layers*dim],
    //    final_rms[dim], stacked layer-major ──
    for layer in 0..layers {
        emit_norm(
            gguf,
            data_start,
            &tensors,
            &alloc::format!("blk.{}.attn_norm.weight", layer),
            dim,
            &mut out,
        )?;
    }
    for layer in 0..layers {
        emit_norm(
            gguf,
            data_start,
            &tensors,
            &alloc::format!("blk.{}.ffn_norm.weight", layer),
            dim,
            &mut out,
        )?;
    }
    emit_norm(
        gguf,
        data_start,
        &tensors,
        "output_norm.weight",
        dim,
        &mut out,
    )?;

    // ── Quantized weights, layer-major stacking. wq/wk get the neox→
    //    interleaved RoPE row permutation; all other tensors are copied
    //    row-for-row. ──
    emit_weight(
        gguf,
        data_start,
        &tensors,
        "token_embd.weight",
        vocab,
        dim,
        None,
        &mut out,
    )?;
    for layer in 0..layers {
        emit_weight(
            gguf,
            data_start,
            &tensors,
            &alloc::format!("blk.{}.attn_q.weight", layer),
            q_dim,
            dim,
            Some(heads),
            &mut out,
        )?;
    }
    for layer in 0..layers {
        emit_weight(
            gguf,
            data_start,
            &tensors,
            &alloc::format!("blk.{}.attn_k.weight", layer),
            kv_dim,
            dim,
            Some(kv_heads),
            &mut out,
        )?;
    }
    for layer in 0..layers {
        emit_weight(
            gguf,
            data_start,
            &tensors,
            &alloc::format!("blk.{}.attn_v.weight", layer),
            kv_dim,
            dim,
            None,
            &mut out,
        )?;
    }
    for layer in 0..layers {
        emit_weight(
            gguf,
            data_start,
            &tensors,
            &alloc::format!("blk.{}.attn_output.weight", layer),
            dim,
            q_dim,
            None,
            &mut out,
        )?;
    }
    for layer in 0..layers {
        emit_weight(
            gguf,
            data_start,
            &tensors,
            &alloc::format!("blk.{}.ffn_gate.weight", layer),
            hidden_dim,
            dim,
            None,
            &mut out,
        )?;
    }
    for layer in 0..layers {
        emit_weight(
            gguf,
            data_start,
            &tensors,
            &alloc::format!("blk.{}.ffn_down.weight", layer),
            dim,
            hidden_dim,
            None,
            &mut out,
        )?;
    }
    for layer in 0..layers {
        emit_weight(
            gguf,
            data_start,
            &tensors,
            &alloc::format!("blk.{}.ffn_up.weight", layer),
            hidden_dim,
            dim,
            None,
            &mut out,
        )?;
    }
    if !shared_classifier {
        emit_weight(
            gguf,
            data_start,
            &tensors,
            "output.weight",
            vocab,
            dim,
            None,
            &mut out,
        )?;
    }

    debug_assert_eq!(
        out.len(),
        total,
        "pack size drifted from pre-computed total"
    );
    Ok(out)
}
