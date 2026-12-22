//! `Q4_0` → native TILED-int8 weight staging conversion core (boot-time NPU
//! weight cache fills).
//!
//! Kept as a leaf module (no kernel imports) so host tests `#[path]`-mount
//! the REAL implementation — the NEON path included (the CI host-test
//! target is aarch64, so `core::arch::aarch64` compiles and runs there).
//! `llm_engine::int8_pack` delegates its per-row conversion here; the
//! parallel staging driver (`llm_engine::stage_int8_parts`) calls the same
//! entry points from worker tiles.
//!
//! ── Bit-exactness contract (2026-10-08) ────────────────────────────────
//! The staged int8 weights feed the NPU; a silent rounding change corrupts
//! every decode.  The aarch64 NEON paths below are REQUIRED to reproduce
//! the scalar reference bit-for-bit:
//!   * row max: scalar accumulates with `if a > max_abs` (NaN never
//!     propagates — a NaN compare is false, and `max_abs` starts at 0.0 so
//!     it can never BECOME NaN); NEON uses `vmaxnmq_f32`/`vmaxnmvq_f32`
//!     (FMAXNM maxNumber: a NaN operand yields the numeric operand, which
//!     matches the scalar compare exactly on this domain — the accumulator
//!     is always numeric, so FMAXNM never latches NaN.  NOT `vmaxq_f32`:
//!     plain FMAX PROPAGATES NaN and silently diverged on corrupt-scale
//!     inputs — caught by the host boundary tests 2026-10-08).  max of a
//!     finite set is order-independent, so the lane-wise + horizontal
//!     reduction equals the sequential scan bit-for-bit.
//!   * dequant: scalar `((nibble as i8 - 8) as f32) * scale`; NEON widens
//!     s8→s16→s32→f32 (exact for ±8-range values) and multiplies by the
//!     same f32 block scale — same product, same rounding.
//!   * smooth fold: scalar `lo * sfac(col)`; NEON multiplies by the same
//!     `smooth[c]` lane.  With `smooth == None` the scalar multiplies by
//!     1.0 — an exact identity — so the NEON path may skip the multiply.
//!   * quantize: scalar `round_clamp_i8` = copysign(±0.5) add +
//!     truncate-toward-zero (`as i32`, saturating) + clamp ±127.  NEON:
//!     copysign via sign-bit OR, `vaddq`, `vcvtq_s32_f32` (FCVTZS,
//!     saturating — NaN→0 exactly like the scalar cast), `vminq/vmaxq_s32`
//!     clamp, then `vqmovn*` narrows that can never saturate because the
//!     clamp already ran (same discipline as
//!     `drivers/npu.rs::int8_quant::quantize_symmetric_int8`).
//!   * scatter: for a fixed row and a 32-column Q4 block, the TILED index
//!     `(row/32)*32*cols + (c/32)*1024 + (c%32) + (row%32)*32` walks 32
//!     CONSECUTIVE bytes, so the NEON path stores two 16-byte vectors —
//!     same addresses, same values as the scalar per-element scatter.
//!
//! `tile_index` below mirrors `drivers::rknpu::int8_layout::tile_index`
//! (the layout single-source-of-truth) — this leaf cannot import it
//! without breaking the host `#[path]` mount; host test
//! `stage_pack_tests::tile_index_matches_int8_layout` pins the equality.

#![allow(dead_code)]

/// `Q4_0` block geometry (kept in sync with `llm_engine`'s constants).
extern crate alloc;

pub const Q4_BLOCK_SIZE: usize = 32;
pub const Q4_BLOCK_PACKED_BYTES: usize = 16;
pub const Q4_BLOCK_BYTES: usize = Q4_BLOCK_PACKED_BYTES + 4;

/// Native TILED scatter index — mirrors
/// `drivers::rknpu::int8_layout::tile_index` (see module header).
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: LLM inference hot path (staging kernels).
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn tile_index(row: usize, col: usize, cols: usize) -> usize {
    (row / 32) * 32 * cols + (col / 32) * 1024 + (col % 32) + (row % 32) * 32
}

/// Scalar quantize spec: round-half-away-from-zero via `(v±0.5) as i32`
/// (saturating cast), clamp ±127.  NaN → 0 through the saturating cast
/// (`v >= 0.0` is false for NaN, so the `(v - 0.5) as i32` arm runs).
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: LLM inference hot path (staging kernels).
#[allow(clippy::inline_always)]
#[inline(always)]
fn round_clamp_i8(v: f32) -> i8 {
    let r = if v >= 0.0 {
        (v + 0.5) as i32
    } else {
        (v - 0.5) as i32
    };
    r.clamp(-127, 127) as i8
}

/// Scalar reference for the full per-row conversion — the exact semantics
/// every accelerated path must reproduce.  Two passes: (1) row max|w·s|
/// for the scale plus per-column UNSMOOTHED |w| maxima when `col_max` is
/// armed, (2) quantize + tiled scatter.  Handles arbitrary `row_bytes`
/// overhang via the per-element `col >= cols` breaks (a pack row whose
/// declared `row_bytes` covers more nibbles than `cols`).
pub fn pack_q4_row_native_bytes_smooth_scalar(
    row_bytes: &[u8],
    cols: usize,
    row: usize,
    dst_native: &mut [i8],
    smooth: Option<&[f32]>,
    mut col_max: Option<&mut [f32]>,
) -> f32 {
    // Two passes: (1) compute max|w·s| for the row scale (and per-column
    // UNSMOOTHED |w| maxima when calibrating), (2) quantize + scatter.
    // Dequant inline (same nibble math as dot_q4_row).
    let blocks = row_bytes.len() / Q4_BLOCK_BYTES;
    let sfac = |c: usize| smooth.map_or(1.0f32, |s| s[c]);
    let mut max_abs = 0.0f32;
    let mut col = 0usize;
    for b in 0..blocks {
        let bs = b * Q4_BLOCK_BYTES;
        let scale = f32::from_le_bytes([
            row_bytes[bs],
            row_bytes[bs + 1],
            row_bytes[bs + 2],
            row_bytes[bs + 3],
        ]);
        for &byte in &row_bytes[bs + 4..bs + Q4_BLOCK_BYTES] {
            if col >= cols {
                break;
            }
            let lo = f32::from((byte & 0x0F) as i8 - 8) * scale;
            if let Some(cm) = col_max.as_deref_mut() {
                let a = lo.abs();
                if a > cm[col] {
                    cm[col] = a;
                }
            }
            let a = (lo * sfac(col)).abs();
            if a > max_abs {
                max_abs = a;
            }
            col += 1;
            if col >= cols {
                break;
            }
            let hi = f32::from(((byte >> 4) & 0x0F) as i8 - 8) * scale;
            if let Some(cm) = col_max.as_deref_mut() {
                let a = hi.abs();
                if a > cm[col] {
                    cm[col] = a;
                }
            }
            let a = (hi * sfac(col)).abs();
            if a > max_abs {
                max_abs = a;
            }
            col += 1;
        }
    }
    let w_scale = if max_abs > 0.0 { max_abs / 127.0 } else { 1.0 };
    let inv = 1.0 / w_scale;
    col = 0;
    for b in 0..blocks {
        let bs = b * Q4_BLOCK_BYTES;
        let scale = f32::from_le_bytes([
            row_bytes[bs],
            row_bytes[bs + 1],
            row_bytes[bs + 2],
            row_bytes[bs + 3],
        ]);
        for &byte in &row_bytes[bs + 4..bs + Q4_BLOCK_BYTES] {
            if col >= cols {
                break;
            }
            let lo = f32::from((byte & 0x0F) as i8 - 8) * scale * sfac(col) * inv;
            dst_native[tile_index(row, col, cols)] = round_clamp_i8(lo);
            col += 1;
            if col >= cols {
                break;
            }
            let hi = f32::from(((byte >> 4) & 0x0F) as i8 - 8) * scale * sfac(col) * inv;
            dst_native[tile_index(row, col, cols)] = round_clamp_i8(hi);
            col += 1;
        }
    }
    w_scale
}

/// Format-agnostic row packer: dequantized f32 row → native TILED int8
/// scatter + per-row scale (2026-11-09, `MoE` Q2S expert staging).  Same
/// two-pass semantics as `pack_q4_row_native_bytes_smooth_scalar`
/// (absmax/127 symmetric scale, `round_clamp_i8` quantize, `tile_index`
/// scatter) so the staged bytes are interchangeable with the Q4 path's —
/// the NPU dispatcher can't tell which source format produced them.
/// Used for expert slices whose pack format isn't Q4 (Q2S); the caller
/// dequantizes a row first (e.g. `llm_q2s::dequant_row`).
pub fn pack_f32_row_native_scalar(
    row_f32: &[f32],
    cols: usize,
    row: usize,
    dst_native: &mut [i8],
) -> f32 {
    let mut max_abs = 0.0f32;
    for &w in &row_f32[..cols] {
        let a = w.abs();
        if a > max_abs {
            max_abs = a;
        }
    }
    let w_scale = if max_abs > 0.0 { max_abs / 127.0 } else { 1.0 };
    let inv = 1.0 / w_scale;
    for (col, &w) in row_f32[..cols].iter().enumerate() {
        dst_native[tile_index(row, col, cols)] = round_clamp_i8(w * inv);
    }
    w_scale
}

// ── Outlier-row correction (2026-11-15, `llm quant outlier`) ─────────────
//
// The NPU's W8A8 matmul takes ONE scale per weight row.  A row with a few
// very large weights spends its 8 bits on them and resolves everything else
// to a handful of levels: Qwen2.5-1.5B `wq` layer 0 has a row whose largest
// weight is 91x its median, and its output is off by 0.42 on the board
// (a numpy W8A8 model reproduces every board figure).
//
// Fix, for the ~1% of rows where it matters: set the row scale from the
// (K+1)-th largest |w| instead of the largest, so the bulk of the row keeps
// its resolution, clip the top K weights to +-127, and hand back each
// clipped weight's exact remainder `w - q*scale`.  The dispatcher adds
// `remainder * x[col]` to the row's dequantized output on the CPU with the
// UNQUANTIZED activation — K multiply-adds per corrected row.
//
// Whole-model simulation (Qwen 1.5B, all 196 matrices, ratio 20, K = 8):
// worst matrix L2 error 5.0% -> 1.9%, worst single output 1.26 -> 0.26,
// ~44k multiply-adds per token.  Clipping WITHOUT the remainder is worse
// than doing nothing, so the two are never separated.

/// A row is corrected when `max|w| / mean|w|` is at least this.
pub const OUTLIER_RATIO: u64 = 20;
/// Weights clipped (and carried as exact remainders) per corrected row.
pub const OUTLIER_TOP_K: usize = 8;
/// Upper bound on `top_k` (`pack_f32_row_native_clipped` clamps to it).
pub const OUTLIER_TOP_K_MAX: usize = 16;

/// Exact remainder of one clipped weight: add `value * x[col]` to output
/// row `row` (row index in the STAGED buffer's row space).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct RowResidual {
    pub row: u32,
    pub col: u32,
    pub value: f32,
}

/// `(sum |q|, max |q|)` over staged row `row` of a `cols`-wide tiled buffer.
/// Rows the buffer does not hold report `(0, 0)`.
pub fn staged_row_abs_stats(dst_native: &[i8], row: usize, cols: usize) -> (u32, u8) {
    if cols == 0 || cols & (Q4_BLOCK_SIZE - 1) != 0 {
        return (0, 0);
    }
    if tile_index(row, cols - 1, cols) >= dst_native.len() {
        return (0, 0);
    }
    let (mut sum, mut max) = (0u32, 0u8);
    for b in 0..cols / Q4_BLOCK_SIZE {
        let base = tile_index(row, b * Q4_BLOCK_SIZE, cols);
        for &q in &dst_native[base..base + Q4_BLOCK_SIZE] {
            let a = q.unsigned_abs();
            sum += u32::from(a);
            if a > max {
                max = a;
            }
        }
    }
    (sum, max)
}

/// Whether a row staged with the plain max-based scale is an outlier row:
/// its largest code is 127 (so the scale WAS set by the maximum) and the
/// mean code is at most `127 / OUTLIER_RATIO` — i.e. `max|w| / mean|w| >=
/// OUTLIER_RATIO`, read straight off the staged bytes.
pub fn staged_row_is_outlier(sum_abs: u32, max_abs: u8, cols: usize) -> bool {
    max_abs == 127 && u64::from(sum_abs) * OUTLIER_RATIO <= 127 * cols as u64
}

/// Stage a dequantized f32 row with the scale set by its `(top_k + 1)`-th
/// largest |w|.  The `top_k` larger weights saturate at +-127 and their
/// exact remainders are appended to `residuals` (tagged with `row`).
/// Returns the row scale.  `top_k == 0` is [`pack_f32_row_native_scalar`].
/// A row with at most `top_k` non-zero weights stages as zeros with scale
/// 1.0 and is carried entirely by its remainders.
pub fn pack_f32_row_native_clipped(
    row_f32: &[f32],
    cols: usize,
    row: usize,
    dst_native: &mut [i8],
    top_k: usize,
    residuals: &mut alloc::vec::Vec<RowResidual>,
) -> f32 {
    if top_k == 0 {
        return pack_f32_row_native_scalar(row_f32, cols, row, dst_native);
    }
    let k = top_k.min(OUTLIER_TOP_K_MAX);
    // The k+1 largest magnitudes, descending.
    let mut top = [0.0f32; OUTLIER_TOP_K_MAX + 1];
    for &w in &row_f32[..cols] {
        let a = w.abs();
        if a > top[k] {
            let mut i = k;
            while i > 0 && top[i - 1] < a {
                top[i] = top[i - 1];
                i -= 1;
            }
            top[i] = a;
        }
    }
    let clip = top[k];
    let w_scale = if clip > 0.0 { clip / 127.0 } else { 1.0 };
    let inv = 1.0 / w_scale;
    for (col, &w) in row_f32[..cols].iter().enumerate() {
        let q = if clip > 0.0 {
            round_clamp_i8(w * inv)
        } else {
            0
        };
        dst_native[tile_index(row, col, cols)] = q;
        if w.abs() > clip {
            residuals.push(RowResidual {
                row: row as u32,
                col: col as u32,
                value: w - f32::from(q) * w_scale,
            });
        }
    }
    w_scale
}

/// Add the clipped weights' remainders to dequantized outputs: `out[i]` is
/// staged row `row_lo + i`, `x` the UNQUANTIZED activation.  Residuals for
/// other rows, or naming a column past `x`, are skipped.
pub fn apply_row_residuals(residuals: &[RowResidual], row_lo: usize, x: &[f32], out: &mut [f32]) {
    for r in residuals {
        let (row, col) = (r.row as usize, r.col as usize);
        if row >= row_lo && row - row_lo < out.len() && col < x.len() {
            out[row - row_lo] += r.value * x[col];
        }
    }
}

/// Outlier-row remainders for an `m`-token prefill tile: token `t` reads
/// `input_tile[t * cols..][..cols]` and owns `out[t * out_stride..][..rows]`
/// (staged row order — the batched tiers only serve unpadded layouts).
/// The same per-token call the M=1 dispatches make, in the same order, so a
/// token prefilled in a tile equals the token decoded alone bit for bit.
pub fn apply_tile_residuals(
    resid: &[RowResidual],
    m: usize,
    cols: usize,
    input_tile: &[f32],
    rows: usize,
    out_stride: usize,
    out: &mut [f32],
) {
    // All-or-nothing: check the whole tile fits before touching any token,
    // so a short buffer can never leave the tile half corrected.
    if resid.is_empty()
        || rows > out_stride
        || m == 0
        || input_tile.len() < m * cols
        || out.len() < (m - 1) * out_stride + rows
    {
        return;
    }
    for t in 0..m {
        let (Some(x), Some(o)) = (
            input_tile.get(t * cols..(t + 1) * cols),
            out.get_mut(t * out_stride..t * out_stride + rows),
        ) else {
            return;
        };
        apply_row_residuals(resid, 0, x, o);
    }
}

// ── Dense Q8 rows (2026-11-15, `QUANT_DENSE_Q8`) ─────────────────────────
//
// A Q8 row is `[f32 LE scale x cols/32][int8 code x cols]` (`llm_q8`).  The
// NPU's W8A8 matmul wants ONE scale per row, so staging rescales the block-
// scaled codes to a row scale with exactly the semantics of the Q4 packer
// above (and of `pack_f32_row_native_scalar` on the dequantized row, to
// which this is bit-identical): `w_scale = max|w*s| / 127`, quantize with
// `round_clamp_i8`, scatter with `tile_index`.  The tiled layout keeps each
// 32-column block of a row contiguous, so every block is one 32-byte run.

/// Source row encodings the staging packers decode.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum StageRowFormat {
    /// Q4 row-32: 20 bytes per 32 weights.
    Q4,
    /// Dense Q8: 36 bytes per 32 weights.
    Q8,
}

/// The encoding a `row_bytes`-long row of `cols` weights can ONLY be, from
/// its size alone (20 vs 36 bytes per 32-weight block — never ambiguous),
/// or `None` when it is neither.  Staging selects its packer from this and
/// refuses a tensor view whose format label disagrees, so a mislabelled
/// view can never be decoded with the other packer (final review
/// 2026-11-15: the fused NPU sub-slices were labelled Q4 regardless of the
/// pack).
pub fn stage_row_format(row_bytes: usize, cols: usize) -> Option<StageRowFormat> {
    if cols == 0 || cols & (Q4_BLOCK_SIZE - 1) != 0 {
        return None;
    }
    let blocks = cols / Q4_BLOCK_SIZE;
    if row_bytes == blocks * Q4_BLOCK_BYTES {
        Some(StageRowFormat::Q4)
    } else if Some(row_bytes) == q8_row_len(cols) {
        Some(StageRowFormat::Q8)
    } else {
        None
    }
}

/// Bytes of a Q8 row `cols` wide, when `cols` is a whole number of blocks.
#[inline]
fn q8_row_len(cols: usize) -> Option<usize> {
    if cols == 0 || cols & (Q4_BLOCK_SIZE - 1) != 0 {
        return None;
    }
    Some(cols + 4 * (cols / Q4_BLOCK_SIZE))
}

#[inline]
fn q8_block_scale(row_bytes: &[u8], b: usize) -> f32 {
    f32::from_le_bytes([
        row_bytes[4 * b],
        row_bytes[4 * b + 1],
        row_bytes[4 * b + 2],
        row_bytes[4 * b + 3],
    ])
}

/// Stage one dense-Q8 row into the native tiled int8 buffer; returns the
/// row scale.  Same contract as [`pack_q4_row_native_bytes_smooth`]
/// (`smooth` folds a per-column factor into the weights, `col_max`
/// accumulates the UNSMOOTHED per-column |w| maxima).
///
/// A row whose length is not a Q8 row for `cols`, or a destination too
/// short for `row`, is REFUSED: nothing is written and 1.0 is returned, so
/// the (zero-filled) staged row contributes zeros instead of misread bytes.
pub fn pack_q8_row_native_bytes_smooth(
    row_bytes: &[u8],
    cols: usize,
    row: usize,
    dst_native: &mut [i8],
    smooth: Option<&[f32]>,
    mut col_max: Option<&mut [f32]>,
) -> f32 {
    let Some(len) = q8_row_len(cols) else {
        return 1.0;
    };
    let blocks = cols / Q4_BLOCK_SIZE;
    if row_bytes.len() != len
        || tile_index(row, cols - 1, cols) >= dst_native.len()
        || smooth.is_some_and(|s| s.len() < cols)
        || col_max.as_deref().is_some_and(|c| c.len() < cols)
    {
        return 1.0;
    }
    let codes = &row_bytes[4 * blocks..];
    // Pass 1: row scale (and unsmoothed column maxima when calibrating).
    let mut max_abs = 0.0f32;
    for b in 0..blocks {
        let scale = q8_block_scale(row_bytes, b);
        for i in 0..Q4_BLOCK_SIZE {
            let col = b * Q4_BLOCK_SIZE + i;
            let w = f32::from(codes[col] as i8) * scale;
            if let Some(cm) = col_max.as_deref_mut() {
                let a = w.abs();
                if a > cm[col] {
                    cm[col] = a;
                }
            }
            let v = match smooth {
                Some(s) => w * s[col],
                None => w,
            };
            let a = v.abs();
            if a > max_abs {
                max_abs = a;
            }
        }
    }
    let w_scale = if max_abs > 0.0 { max_abs / 127.0 } else { 1.0 };
    let inv = 1.0 / w_scale;
    // Pass 2: quantize; block `b` of this row is one contiguous 32-byte run.
    for b in 0..blocks {
        let scale = q8_block_scale(row_bytes, b);
        let base = tile_index(row, b * Q4_BLOCK_SIZE, cols);
        let run = &mut dst_native[base..base + Q4_BLOCK_SIZE];
        for (i, slot) in run.iter_mut().enumerate() {
            let col = b * Q4_BLOCK_SIZE + i;
            let w = f32::from(codes[col] as i8) * scale;
            let v = match smooth {
                Some(s) => w * s[col],
                None => w,
            };
            *slot = round_clamp_i8(v * inv);
        }
    }
    w_scale
}

/// Per-column UNSMOOTHED |w| accumulation for a dense-Q8 row (the
/// `SmoothQuant` calibration pass; Q8 sibling of [`colmax_row`]).  A row of
/// the wrong length is ignored.
pub fn colmax_row_q8(row_bytes: &[u8], cols: usize, acc: &mut [f32]) {
    let Some(len) = q8_row_len(cols) else {
        return;
    };
    if row_bytes.len() != len || acc.len() < cols {
        return;
    }
    let blocks = cols / Q4_BLOCK_SIZE;
    let codes = &row_bytes[4 * blocks..];
    for b in 0..blocks {
        let scale = q8_block_scale(row_bytes, b);
        for i in 0..Q4_BLOCK_SIZE {
            let col = b * Q4_BLOCK_SIZE + i;
            let a = (f32::from(codes[col] as i8) * scale).abs();
            if a > acc[col] {
                acc[col] = a;
            }
        }
    }
}

/// Scalar reference for the per-column |w| (UNSMOOTHED) accumulation pass
/// used by `SmoothQuant` calibration staging: `acc[c] = max(acc[c], |w[c]|)`
/// over the row.  Split out of the pack pass so the parallel staging
/// driver can compute column maxima in an independent chunk-parallel sweep
/// (per-chunk partial maxima merged with the exact same `>` compare — max
/// is associative and comparisons are exact, so chunked ≡ whole-slice
/// bit-for-bit).
pub fn colmax_row_scalar(row_bytes: &[u8], cols: usize, acc: &mut [f32]) {
    let blocks = row_bytes.len() / Q4_BLOCK_BYTES;
    let mut col = 0usize;
    for b in 0..blocks {
        let bs = b * Q4_BLOCK_BYTES;
        let scale = f32::from_le_bytes([
            row_bytes[bs],
            row_bytes[bs + 1],
            row_bytes[bs + 2],
            row_bytes[bs + 3],
        ]);
        for &byte in &row_bytes[bs + 4..bs + Q4_BLOCK_BYTES] {
            if col >= cols {
                break;
            }
            let lo = f32::from((byte & 0x0F) as i8 - 8) * scale;
            let a = lo.abs();
            if a > acc[col] {
                acc[col] = a;
            }
            col += 1;
            if col >= cols {
                break;
            }
            let hi = f32::from(((byte >> 4) & 0x0F) as i8 - 8) * scale;
            let a = hi.abs();
            if a > acc[col] {
                acc[col] = a;
            }
            col += 1;
        }
    }
}

// ── aarch64 NEON paths ───────────────────────────────────────────────────
//
// Geometry gate for the fast paths: `cols % 32 == 0` (the caller contract
// for native staging) AND `row_bytes.len() == (cols / 32) * Q4_BLOCK_BYTES`
// (no overhang — the scalar `col >= cols` breaks never fire).  Anything
// else falls back to the scalar reference above.

/// True when the NEON fast path covers this geometry exactly.
#[inline]
fn neon_geometry_ok(row_bytes: &[u8], cols: usize, row: usize, dst_len: usize) -> bool {
    if cols == 0 || cols & (Q4_BLOCK_SIZE - 1) != 0 {
        return false;
    }
    if row_bytes.len() != (cols / Q4_BLOCK_SIZE) * Q4_BLOCK_BYTES {
        return false;
    }
    // Highest address the block stores touch: last 32-col block of `row`.
    let last = (row / 32) * 32 * cols + (cols / 32 - 1) * 1024 + (row % 32) * 32 + 32;
    last <= dst_len
}

/// Decode one `Q4_0` block to eight f32x4 vectors in COLUMN order
/// (out[j] covers cols b*32 + j*4 .. +4), each lane = (nibble-8)*scale.
/// Nibble unpack idiom matches `drivers/npu.rs::decode_q4_block_f32x4x8`:
/// mask/sub-bias on packed bytes, zip lo/hi into element order, then
/// s8→s16→s32→f32 widening (exact for the ±8 range) and one multiply by
/// the broadcast block scale.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn decode_block_cols(bp: *const u8) -> [core::arch::aarch64::float32x4_t; 8] {
    use core::arch::aarch64::{
        float32x4_t, int8x8_t, vandq_u8, vcvtq_f32_s32, vdupq_n_f32, vdupq_n_u8, vget_high_s16,
        vget_high_s8, vget_low_s16, vget_low_s8, vld1q_u8, vmovl_s16, vmovl_s8, vmulq_f32,
        vreinterpretq_s8_u8, vshrq_n_u8, vsubq_u8, vzipq_s8,
    };
    // Safety: bp names a full Q4 block per the caller's loop bound (bs = block*Q4_BLOCK_BYTES within row_bytes); register-only NEON decode.
    unsafe {
        // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: LLM inference hot path (staging kernels).
        #[allow(clippy::inline_always)]
        #[inline(always)]
        unsafe fn widen(src: int8x8_t, scale_v: float32x4_t) -> (float32x4_t, float32x4_t) {
            // Safety: register-only NEON widen; fp16 lanes come from the decode above.
            unsafe {
                let s16 = vmovl_s8(src);
                let lof = vcvtq_f32_s32(vmovl_s16(vget_low_s16(s16)));
                let hif = vcvtq_f32_s32(vmovl_s16(vget_high_s16(s16)));
                (vmulq_f32(lof, scale_v), vmulq_f32(hif, scale_v))
            }
        }

        let scale = f32::from_le_bytes([*bp, *bp.add(1), *bp.add(2), *bp.add(3)]);
        let scale_v = vdupq_n_f32(scale);
        let packed = vld1q_u8(bp.add(4));
        let mask_lo = vdupq_n_u8(0x0F);
        let bias = vdupq_n_u8(8);
        let lo_s8 = vreinterpretq_s8_u8(vsubq_u8(vandq_u8(packed, mask_lo), bias));
        let hi_s8 = vreinterpretq_s8_u8(vsubq_u8(vshrq_n_u8(packed, 4), bias));
        let zipped = vzipq_s8(lo_s8, hi_s8);

        let (w00, w01) = widen(vget_low_s8(zipped.0), scale_v);
        let (w10, w11) = widen(vget_high_s8(zipped.0), scale_v);
        let (w20, w21) = widen(vget_low_s8(zipped.1), scale_v);
        let (w30, w31) = widen(vget_high_s8(zipped.1), scale_v);
        [w00, w01, w10, w11, w20, w21, w30, w31]
    }
}

/// Apply the optional smooth fold: `v * smooth[c]` per lane, or the
/// identity (exact) when `smooth` is null.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn apply_smooth(
    v: [core::arch::aarch64::float32x4_t; 8],
    smooth: *const f32,
    col_base: usize,
) -> [core::arch::aarch64::float32x4_t; 8] {
    use core::arch::aarch64::{vdupq_n_f32, vld1q_f32, vmulq_f32};
    if smooth.is_null() {
        return v;
    }
    // Safety: smooth non-null checked above; col_base + j*4 + 4 stays within the caller's smooth row (j < 8, caller's geometry).
    unsafe {
        let mut out = [vdupq_n_f32(0.0); 8];
        for (j, o) in out.iter_mut().enumerate() {
            *o = vmulq_f32(v[j], vld1q_f32(smooth.add(col_base + j * 4)));
        }
        out
    }
}

/// NEON per-row conversion.  Caller must guarantee
/// `neon_geometry_ok(row_bytes, cols, row, dst.len())`; `col_max`/`smooth`
/// (when Some) must have `cols` elements.
///
/// # Safety
/// Raw-pointer block stores into `dst` at the tiled offsets validated by
/// the geometry gate; NEON is baseline on aarch64.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn pack_row_neon(
    row_bytes: &[u8],
    cols: usize,
    row: usize,
    dst: &mut [i8],
    smooth: Option<&[f32]>,
    mut col_max: Option<&mut [f32]>,
) -> f32 {
    use core::arch::aarch64::{
        float32x4_t, int32x4_t, uint32x4_t, vabsq_f32, vaddq_f32, vandq_u32, vcvtq_s32_f32,
        vdupq_n_f32, vdupq_n_s32, vdupq_n_u32, vld1q_f32, vmaxnmq_f32, vmaxnmvq_f32, vmaxq_s32,
        vminq_s32, vmulq_f32, vorrq_u32, vqmovn_high_s16, vqmovn_high_s32, vqmovn_s16, vqmovn_s32,
        vreinterpretq_f32_u32, vreinterpretq_u32_f32, vst1q_f32, vst1q_s8,
    };
    // Safety: the quantize body reads/writes the caller's row slices within the block geometry (see the fn docs).
    unsafe {
        // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: LLM inference hot path (staging kernels).
        #[allow(clippy::inline_always)]
        #[inline(always)]
        unsafe fn quant4(
            v: float32x4_t,
            inv_v: float32x4_t,
            half: float32x4_t,
            sign: uint32x4_t,
            hi: int32x4_t,
            lo: int32x4_t,
        ) -> int32x4_t {
            // Safety: register-only NEON quant step; the loads are within the caller's slices (see fn docs).
            unsafe {
                let v = vmulq_f32(v, inv_v);
                // copysign(0.5, v): sign bit of v, magnitude of 0.5 — with
                // FCVTZS this is the scalar `(v±0.5) as i32`.
                let sh = vreinterpretq_f32_u32(vorrq_u32(
                    vandq_u32(vreinterpretq_u32_f32(v), sign),
                    vreinterpretq_u32_f32(half),
                ));
                let iv = vcvtq_s32_f32(vaddq_f32(v, sh));
                vmaxq_s32(vminq_s32(iv, hi), lo)
            }
        }

        let blocks = cols / Q4_BLOCK_SIZE;
        let rp = row_bytes.as_ptr();
        let smooth_p = smooth.map_or(core::ptr::null(), <[f32]>::as_ptr);
        let cm_p = col_max
            .as_mut()
            .map_or(core::ptr::null_mut(), |cm| cm.as_mut_ptr());

        // Pass 1: row max|w·s| (+ per-column unsmoothed |w| maxima).
        let mut acc = vdupq_n_f32(0.0);
        for b in 0..blocks {
            let d = decode_block_cols(rp.add(b * Q4_BLOCK_BYTES));
            if !cm_p.is_null() {
                for (j, dv) in d.iter().enumerate() {
                    let cp = cm_p.add(b * 32 + j * 4);
                    vst1q_f32(cp, vmaxnmq_f32(vld1q_f32(cp), vabsq_f32(*dv)));
                }
            }
            let v = apply_smooth(d, smooth_p, b * 32);
            for dv in v {
                acc = vmaxnmq_f32(acc, vabsq_f32(dv));
            }
        }
        let max_abs = vmaxnmvq_f32(acc);
        let w_scale = if max_abs > 0.0 { max_abs / 127.0 } else { 1.0 };
        let inv = 1.0 / w_scale;

        // Pass 2: quantize + scatter.  Per block the 32 quantized values
        // land on 32 CONSECUTIVE tiled bytes (see module header), so the
        // scatter is two 16-byte stores.
        let inv_v = vdupq_n_f32(inv);
        let half = vdupq_n_f32(0.5);
        let sign = vdupq_n_u32(0x8000_0000);
        let hi = vdupq_n_s32(127);
        let lo = vdupq_n_s32(-127);
        let row_tile_base = (row / 32) * 32 * cols + (row % 32) * 32;
        let dp = dst.as_mut_ptr();

        for b in 0..blocks {
            let d = decode_block_cols(rp.add(b * Q4_BLOCK_BYTES));
            let v = apply_smooth(d, smooth_p, b * 32);
            let q0 = quant4(v[0], inv_v, half, sign, hi, lo);
            let q1 = quant4(v[1], inv_v, half, sign, hi, lo);
            let q2 = quant4(v[2], inv_v, half, sign, hi, lo);
            let q3 = quant4(v[3], inv_v, half, sign, hi, lo);
            let q4 = quant4(v[4], inv_v, half, sign, hi, lo);
            let q5 = quant4(v[5], inv_v, half, sign, hi, lo);
            let q6 = quant4(v[6], inv_v, half, sign, hi, lo);
            let q7 = quant4(v[7], inv_v, half, sign, hi, lo);
            let s16a = vqmovn_high_s32(vqmovn_s32(q0), q1);
            let s16b = vqmovn_high_s32(vqmovn_s32(q2), q3);
            let s16c = vqmovn_high_s32(vqmovn_s32(q4), q5);
            let s16d = vqmovn_high_s32(vqmovn_s32(q6), q7);
            let s8_lo = vqmovn_high_s16(vqmovn_s16(s16a), s16b);
            let s8_hi = vqmovn_high_s16(vqmovn_s16(s16c), s16d);
            let base = row_tile_base + b * 1024;
            vst1q_s8(dp.add(base), s8_lo);
            vst1q_s8(dp.add(base + 16), s8_hi);
        }
        w_scale
    }
}

/// NEON per-column |w| accumulation for one row (unsmoothed — the
/// `SmoothQuant` calibration contract).
///
/// # Safety
/// `acc` must have `cols` elements; same geometry contract as
/// [`pack_row_neon`].
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn colmax_row_neon(row_bytes: &[u8], cols: usize, acc: &mut [f32]) {
    use core::arch::aarch64::{vabsq_f32, vld1q_f32, vmaxnmq_f32, vst1q_f32};
    // Safety: register-only NEON colmax over the block geometry; decode_block_cols' contract per block.
    unsafe {
        let blocks = cols / Q4_BLOCK_SIZE;
        let rp = row_bytes.as_ptr();
        let ap = acc.as_mut_ptr();
        for b in 0..blocks {
            let d = decode_block_cols(rp.add(b * Q4_BLOCK_BYTES));
            for (j, dv) in d.iter().enumerate() {
                let cp = ap.add(b * 32 + j * 4);
                vst1q_f32(cp, vmaxnmq_f32(vld1q_f32(cp), vabsq_f32(*dv)));
            }
        }
    }
}

/// Dispatching per-row conversion: NEON on aarch64 when the geometry gate
/// passes, scalar reference otherwise.  Bit-exact across both (module
/// header).  This is the single entry point for every staging call chain.
pub fn pack_q4_row_native_bytes_smooth(
    row_bytes: &[u8],
    cols: usize,
    row: usize,
    dst_native: &mut [i8],
    smooth: Option<&[f32]>,
    col_max: Option<&mut [f32]>,
) -> f32 {
    #[cfg(target_arch = "aarch64")]
    if neon_geometry_ok(row_bytes, cols, row, dst_native.len()) {
        // SAFETY: geometry validated by `neon_geometry_ok`; `smooth`/
        // `col_max` carry `cols` elements per the staging contract.
        return unsafe { pack_row_neon(row_bytes, cols, row, dst_native, smooth, col_max) };
    }
    pack_q4_row_native_bytes_smooth_scalar(row_bytes, cols, row, dst_native, smooth, col_max)
}

/// Dispatching per-column |w| accumulation: NEON on aarch64 when the row
/// is exactly `cols` nibbles wide, scalar reference otherwise.
pub fn colmax_row(row_bytes: &[u8], cols: usize, acc: &mut [f32]) {
    #[cfg(target_arch = "aarch64")]
    if cols != 0
        && cols & (Q4_BLOCK_SIZE - 1) == 0
        && row_bytes.len() == (cols / 32) * Q4_BLOCK_BYTES
    {
        // SAFETY: geometry checked above; `acc` carries `cols` elements
        // per the staging contract.
        unsafe {
            colmax_row_neon(row_bytes, cols, acc);
        }
        return;
    }
    colmax_row_scalar(row_bytes, cols, acc);
}
