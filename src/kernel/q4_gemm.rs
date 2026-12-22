//! Batched `Q4_0` × int8 GEMM for CPU prefill (2026-10-31).
//!
//! Pure leaf (`core` only) so the host test crates can `#[path]`-mount the
//! REAL kernels and pin them against each other.
//!
//! ── Why this exists ────────────────────────────────────────────────────
//! Prefill is M=1 GEMV per prompt token: every weight byte is streamed
//! from DRAM, feeds one dot product and is discarded, so a 1.5B prefill
//! costs ~335 ms/token on the board (`docs/npu/BATCHED_PREFILL_GEMM.md`).
//! The NPU route to M>1 is a dead end until a vendor capture exists, so
//! this module is the standard CPU answer (llama.cpp-style `Q4_0` × `Q8_0`
//! tiled GEMM): quantize the M activation vectors ONCE, then for each weight
//! row decode every 32-weight block ONCE and SDOT it against all M tokens.
//! Weight traffic drops M× and the decode/unpack cost is amortised; row
//! tiles are fanned across the `llm_workers` pool by the engine.
//!
//! ── Numerics contract ──────────────────────────────────────────────────
//! Per token the arithmetic is IDENTICAL to the engine's single-vector
//! `matvec_q4_sdot_direct`: per-32-block max-abs scale (`max/127`), activations
//! rounded to nearest-even i8, exact i32 block dot, then
//! `acc += int_total * weight_scale * input_scale` per block in block order.
//! Token `t`'s output therefore does not depend on M or on the other tokens
//! in the tile — `tests/kernel_unit_tests.rs` pins batched == M=1 bit-exact
//! and NEON == scalar bit-exact.
//!
//! Pack layout (matches `llm_engine::Q4_BLOCK_BYTES`): `[f32 scale LE]
//! [16 packed bytes]` per 32 columns; byte `i` holds column `2i` in the low
//! nibble and `2i+1` in the high nibble, each stored as `value + 8`.

// Index-parallel token loops over q/scales/acc read clearer than zipped iterators.
#![allow(clippy::needless_range_loop)]

pub const BLOCK: usize = 32;
pub const BLOCK_BYTES: usize = 20;
/// Largest tile width the stack accumulators support.  64 (2026-11-12, `MoE`
/// routed prefill tiles): the `MoE` tile is capped by
/// `min(llm_q2s::GEMM_INT8_MAX_M, MAX_M)` — at 16 the expert weight unpack
/// was shared by only ~2 routed tokens per expert and the pooled-dispatch
/// overhead ate the win (QEMU A/B: 1.06×); at 64 a full tile shares each
/// visited expert's unpack across ~8 tokens and pays the dispatch 4× less
/// often.  Dense tiles keep their explicit `CPU_PREFILL_TILE` width.
pub const MAX_M: usize = 64;

/// Round-to-nearest-even of a finite f32 known to satisfy |v| <= 127.5
/// (what `vcvtnq_s32_f32` does), without `std` float helpers.
#[inline]
fn round_ties_even_small(v: f32) -> i32 {
    let t = v as i32; // truncates toward zero
    let frac = v - t as f32;
    if frac > 0.5 {
        t + 1
    } else if frac < -0.5 {
        t - 1
    } else if frac == 0.5 {
        t + (t & 1)
    } else if frac == -0.5 {
        t - (t & 1)
    } else {
        t
    }
}

/// Quantize `m` activation rows (`input[t*cols..]`, `cols % 32 == 0`) to
/// per-block i8 + f32 scale.  `q` is `m*cols`, `scales` is `m*(cols/32)`.
/// Returns false on a geometry error (nothing written).
pub fn quantize_rows(
    input: &[f32],
    m: usize,
    cols: usize,
    q: &mut [i8],
    scales: &mut [f32],
) -> bool {
    let blocks = cols / BLOCK;
    if cols == 0
        || !cols.is_multiple_of(BLOCK)
        || m == 0
        || input.len() < m * cols
        || q.len() < m * cols
        || scales.len() < m * blocks
    {
        return false;
    }
    for t in 0..m {
        for b in 0..blocks {
            let base = t * cols + b * BLOCK;
            let src = &input[base..base + BLOCK];
            let mut max_abs = 0.0f32;
            for &x in src {
                let a = if x < 0.0 { -x } else { x };
                if a > max_abs {
                    max_abs = a;
                }
            }
            let (scale, inv) = if max_abs > 0.0 {
                (max_abs / 127.0, 127.0 / max_abs)
            } else {
                (0.0, 0.0)
            };
            scales[t * blocks + b] = scale;
            for (d, &x) in q[base..base + BLOCK].iter_mut().zip(src) {
                let r = round_ties_even_small(x * inv).clamp(-128, 127);
                *d = r as i8;
            }
        }
    }
    true
}

/// Geometry shared by both kernels.
#[derive(Copy, Clone)]
pub struct GemmShape {
    /// Byte offset of weight row 0 of the tensor inside `pack`.
    pub tensor_offset: usize,
    pub row_bytes: usize,
    pub cols: usize,
    /// First global weight row and number of rows this call computes.
    pub row_start: usize,
    pub row_count: usize,
    /// Tokens in the tile (1..=`MAX_M`).
    pub m: usize,
    /// Output element for (token t, tile row r) lands at
    /// `out[t * out_stride + out_col0 + r]`.
    pub out_stride: usize,
    pub out_col0: usize,
}

fn shape_ok(
    s: &GemmShape,
    pack_len: usize,
    q_len: usize,
    scales_len: usize,
    out_len: usize,
) -> bool {
    if s.cols == 0
        || !s.cols.is_multiple_of(BLOCK)
        || s.m == 0
        || s.m > MAX_M
        || s.row_bytes != (s.cols / BLOCK) * BLOCK_BYTES
        || q_len < s.m * s.cols
        || scales_len < s.m * (s.cols / BLOCK)
    {
        return false;
    }
    let Some(end_row) = s.row_start.checked_add(s.row_count) else {
        return false;
    };
    let Some(pack_end) = end_row
        .checked_mul(s.row_bytes)
        .and_then(|v| v.checked_add(s.tensor_offset))
    else {
        return false;
    };
    if pack_end > pack_len {
        return false;
    }
    if s.row_count == 0 {
        return true;
    }
    (s.m - 1)
        .checked_mul(s.out_stride)
        .and_then(|v| v.checked_add(s.out_col0 + s.row_count))
        .is_some_and(|need| need <= out_len)
}

/// Portable reference kernel; the oracle the NEON path is pinned against.
pub fn gemm_rows_scalar(
    pack: &[u8],
    s: &GemmShape,
    q: &[i8],
    scales: &[f32],
    out: &mut [f32],
) -> bool {
    if !shape_ok(s, pack.len(), q.len(), scales.len(), out.len()) {
        return false;
    }
    let blocks = s.cols / BLOCK;
    for r in 0..s.row_count {
        let off = s.tensor_offset + (s.row_start + r) * s.row_bytes;
        let row = &pack[off..off + s.row_bytes];
        let mut acc = [0.0f32; MAX_M];
        for b in 0..blocks {
            let blk = &row[b * BLOCK_BYTES..(b + 1) * BLOCK_BYTES];
            let ws = f32::from_le_bytes([blk[0], blk[1], blk[2], blk[3]]);
            let mut w = [0i32; BLOCK];
            for i in 0..16 {
                w[2 * i] = i32::from(blk[4 + i] & 0x0F) - 8;
                w[2 * i + 1] = i32::from(blk[4 + i] >> 4) - 8;
            }
            for t in 0..s.m {
                let qi = &q[t * s.cols + b * BLOCK..t * s.cols + (b + 1) * BLOCK];
                let mut dot = 0i32;
                for k in 0..BLOCK {
                    dot += w[k] * i32::from(qi[k]);
                }
                acc[t] += dot as f32 * ws * scales[t * blocks + b];
            }
        }
        for t in 0..s.m {
            out[t * s.out_stride + s.out_col0 + r] = acc[t];
        }
    }
    true
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
#[allow(clippy::inline_always)]
unsafe fn sdot(
    acc: core::arch::aarch64::int32x4_t,
    a: core::arch::aarch64::int8x16_t,
    b: core::arch::aarch64::int8x16_t,
) -> core::arch::aarch64::int32x4_t {
    let mut result = acc;
    // Safety: register-only SDOT (pure, nomem, nostack); FEAT_DotProd is the
    // caller's gate (`gemm_rows_sdot` is `target_feature(enable = "dotprod")`).
    unsafe {
        core::arch::asm!(
            "sdot {0:v}.4s, {1:v}.16b, {2:v}.16b",
            inout(vreg) result,
            in(vreg) a,
            in(vreg) b,
            options(pure, nomem, nostack)
        );
    }
    result
}

/// NEON SDOT kernel: each Q4 block is decoded once and dotted against all
/// `m` tokens.
///
/// # Safety
/// The CPU must implement `FEAT_DotProd` (`cpufeatures::has_dotprod()`).
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
pub unsafe fn gemm_rows_sdot(
    pack: &[u8],
    s: &GemmShape,
    q: &[i8],
    scales: &[f32],
    out: &mut [f32],
) -> bool {
    use core::arch::aarch64::{
        vaddvq_s32, vandq_u8, vdupq_n_s32, vdupq_n_u8, vld1q_s8, vld1q_u8, vreinterpretq_s8_u8,
        vshrq_n_u8, vsubq_u8, vzipq_s8,
    };
    if !shape_ok(s, pack.len(), q.len(), scales.len(), out.len()) {
        return false;
    }
    let blocks = s.cols / BLOCK;
    let mask_lo = vdupq_n_u8(0x0F);
    let bias = vdupq_n_u8(8);
    for r in 0..s.row_count {
        let off = s.tensor_offset + (s.row_start + r) * s.row_bytes;
        let row = &pack[off..off + s.row_bytes];
        let mut acc = [0.0f32; MAX_M];
        for b in 0..blocks {
            // Safety: shape_ok bounded the row inside `pack`
            // (row_bytes == blocks * BLOCK_BYTES), so block b's scale and its
            // 16 packed bytes at +4 are readable; q rows are bounded by
            // `q.len() >= m*cols` with b*32+32 <= cols.  Register-only
            // NEON/SDOT; FEAT_DotProd is this fn's contract.
            unsafe {
                let bp = row.as_ptr().add(b * BLOCK_BYTES);
                let ws = core::ptr::read_unaligned(bp.cast::<f32>());
                let packed = vld1q_u8(bp.add(4));
                let lo = vreinterpretq_s8_u8(vsubq_u8(vandq_u8(packed, mask_lo), bias));
                let hi = vreinterpretq_s8_u8(vsubq_u8(vshrq_n_u8(packed, 4), bias));
                let z = vzipq_s8(lo, hi);
                let (w_lo, w_hi) = (z.0, z.1);
                for t in 0..s.m {
                    let qp = q.as_ptr().add(t * s.cols + b * BLOCK);
                    let mut a = vdupq_n_s32(0);
                    a = sdot(a, w_lo, vld1q_s8(qp));
                    a = sdot(a, w_hi, vld1q_s8(qp.add(16)));
                    let int_total = vaddvq_s32(a) as f32;
                    acc[t] += int_total * ws * *scales.get_unchecked(t * blocks + b);
                }
            }
        }
        for t in 0..s.m {
            out[t * s.out_stride + s.out_col0 + r] = acc[t];
        }
    }
    true
}
