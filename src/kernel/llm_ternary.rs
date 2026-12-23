//! T2 — ternary weight rows (-1, 0, +1; "1.58-bit") for dense models trained
//! that way, first `BitNet` b1.58 2B4T (2026-12-23, `QUANT_DENSE_T2`).
//!
//! Pure leaf: layout math, reference decode, the activation quantizer and the
//! int8-input dot kernels.  Host-testable via `#[path]` mount.  The writer is
//! `quantize_t2_rows` in `tools/pack_llm_v2.py`; this module is the decode
//! contract.
//!
//!   row = [f32 LE scale][2-bit codes x cols]      (4 + cols/4 bytes)
//!   w   = scale * (code - 1),  code in {0, 1, 2}
//!
//! Codes come in groups of 64 weights = 16 bytes, stored as four PLANES:
//! weight `i` of a group sits in byte `i % 16`, bits `2 * (i / 16)`.  One
//! 16-byte load therefore yields 4 x 16 weights in activation order with a
//! shift and a mask each - no table lookup and no zip.
//!
//! Activation: ONE int8 scale per vector (`max|x| / 127`, nearest-even), not
//! the per-32-block scales of the Q4/Q8/Q2S kernels.  These models are
//! trained with exactly that quantizer in the loop, so it is the reference
//! arithmetic and not an approximation - and a whole row is then one exact
//! integer sum:
//!
//!   dot = (`sum_i` code[i] * q[i]  -  `sum_i` q[i]) * (`w_scale` * `a_scale`)
//!
//! The only rounding is the last conversion and multiply, so the scalar and
//! NEON kernels are bit-identical whatever order they sum in.

// Every cast here is bounded: codes are 0..=3, activations are clamped to
// int8, and a row sum converts to f32 with one rounding, which is the format's
// arithmetic.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

extern crate alloc;

/// Weights per code group (16 bytes).  Row widths must be a multiple.
pub const T2_GROUP: usize = 64;
const T2_GROUP_BYTES: usize = 16;
const T2_SCALE_BYTES: usize = 4;
/// Widest row the i32 sums hold: every term is at most 2 * 128.
const T2_MAX_COLS: usize = 1 << 22;

/// Row byte count for a `cols`-wide tensor, or `None` when the width is not a
/// whole number of groups (the packer rejects those; so do we).
pub fn row_bytes(cols: usize) -> Option<usize> {
    if cols == 0 || cols > T2_MAX_COLS || !cols.is_multiple_of(T2_GROUP) {
        return None;
    }
    Some(T2_SCALE_BYTES + cols / 4)
}

/// Split a row into (scale, code bytes) after checking its length.
#[inline]
fn split_row(row: &[u8], cols: usize) -> Option<(f32, &[u8])> {
    if row.len() != row_bytes(cols)? {
        return None;
    }
    let (s, codes) = row.split_at(T2_SCALE_BYTES);
    Some((f32::from_le_bytes([s[0], s[1], s[2], s[3]]), codes))
}

/// Code (0..=3) of weight `i`.  3 is never written by the packer; a damaged
/// pack is caught by the body CRC, and here it only decodes to a wrong value.
#[inline]
fn code_at(codes: &[u8], i: usize) -> i32 {
    let (group, lane) = (i / T2_GROUP, i % T2_GROUP);
    i32::from((codes[group * T2_GROUP_BYTES + lane % 16] >> (2 * (lane / 16))) & 3)
}

/// Dequantize one row to f32.  False (`out` untouched) on a length mismatch.
pub fn dequant_row(row: &[u8], cols: usize, out: &mut [f32]) -> bool {
    let Some((scale, codes)) = split_row(row, cols) else {
        return false;
    };
    if out.len() != cols {
        return false;
    }
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = (code_at(codes, i) - 1) as f32 * scale;
    }
    true
}

/// Nearest-even rounding for |t| <= 128 (`f32::round_ties_even` needs std).
#[inline]
fn round_even_small(t: f32) -> i32 {
    // 1.5 * 2^23: adding it leaves the integer in the mantissa, rounded by
    // the FPU's default nearest-even mode.
    const MAGIC: f32 = 12_582_912.0;
    (core::hint::black_box(t + MAGIC) - MAGIC) as i32
}

/// Quantize one activation vector to int8 with a single scale.  Returns
/// `(a_scale, sum of q)`, or `None` on a length mismatch.
pub fn quantize_input(x: &[f32], q: &mut [i8]) -> Option<(f32, i32)> {
    if x.len() != q.len() || x.is_empty() || x.len() > T2_MAX_COLS {
        return None;
    }
    let mut max_abs = 0.0f32;
    for &v in x {
        let a = v.abs();
        if a > max_abs {
            max_abs = a;
        }
    }
    // The reference clamps the maximum at 1e-5 so silence stays silence.
    let max_abs = if max_abs > 1e-5 { max_abs } else { 1e-5 };
    let inv = 127.0 / max_abs;
    let mut sum = 0i32;
    for (d, &v) in q.iter_mut().zip(x) {
        let r = round_even_small(v * inv).clamp(-128, 127);
        *d = r as i8;
        sum += r;
    }
    Some((max_abs / 127.0, sum))
}

/// Exact `sum code[i] * q[i]`, scalar reference.
fn code_dot_scalar(codes: &[u8], q: &[i8]) -> i32 {
    q.iter()
        .enumerate()
        .map(|(i, &v)| code_at(codes, i) * i32::from(v))
        .sum()
}

/// `sdot` as an inline-asm wrapper: the `vdotq_s32` intrinsic is unstable
/// (rust#117224); same idiom as `llm_q8::sdot`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
#[inline]
unsafe fn sdot(
    acc: core::arch::aarch64::int32x4_t,
    a: core::arch::aarch64::uint8x16_t,
    b: core::arch::aarch64::int8x16_t,
) -> core::arch::aarch64::int32x4_t {
    let mut out = acc;
    // Safety: pure register arithmetic; caller guarantees dotprod.  `a` holds
    // codes 0..=3, so reading it as signed changes nothing.
    unsafe {
        core::arch::asm!(
            "sdot {acc:v}.4s, {a:v}.16b, {b:v}.16b",
            acc = inout(vreg) out,
            a = in(vreg) a,
            b = in(vreg) b,
            options(pure, nomem, nostack),
        );
    }
    out
}

/// Exact `sum code[i] * q[i]` with SDOT.
///
/// # Safety
/// The CPU must implement `dotprod`; `codes.len() == q.len() / 4` and
/// `q.len()` is a multiple of 64.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
unsafe fn code_dot_sdot(codes: &[u8], q: &[i8]) -> i32 {
    use core::arch::aarch64::{
        vaddq_s32, vaddvq_s32, vandq_u8, vdupq_n_s32, vdupq_n_u8, vld1q_s8, vld1q_u8, vshrq_n_u8,
    };
    debug_assert!(q.len().is_multiple_of(T2_GROUP) && codes.len() * 4 == q.len());
    let mask = vdupq_n_u8(3);
    // Four chains: SDOT has a longer latency than its issue interval.
    let mut acc = [vdupq_n_s32(0); 4];
    let (cp, qp) = (codes.as_ptr(), q.as_ptr());
    for g in 0..q.len() / T2_GROUP {
        // Safety: group `g` covers 16 code bytes and 64 activations, both in
        // bounds by the contract above; NEON loads need no alignment.
        unsafe {
            let c = vld1q_u8(cp.add(g * T2_GROUP_BYTES));
            let a = qp.add(g * T2_GROUP);
            acc[0] = sdot(acc[0], vandq_u8(c, mask), vld1q_s8(a));
            acc[1] = sdot(
                acc[1],
                vandq_u8(vshrq_n_u8::<2>(c), mask),
                vld1q_s8(a.add(16)),
            );
            acc[2] = sdot(
                acc[2],
                vandq_u8(vshrq_n_u8::<4>(c), mask),
                vld1q_s8(a.add(32)),
            );
            acc[3] = sdot(acc[3], vshrq_n_u8::<6>(c), vld1q_s8(a.add(48)));
        }
    }
    vaddvq_s32(vaddq_s32(
        vaddq_s32(acc[0], acc[1]),
        vaddq_s32(acc[2], acc[3]),
    ))
}

/// Quantized activation as the matvec takes it (from [`quantize_input`]).
#[derive(Copy, Clone)]
pub struct Input<'a> {
    pub q: &'a [i8],
    pub a_scale: f32,
    pub q_sum: i32,
}

/// Matvec over rows `[row_start, row_start + row_count)` of `data` (a whole
/// tensor or any row-aligned slice of it).  `use_sdot` selects the NEON
/// kernel (caller gate: `cpufeatures::has_dotprod()`).  Returns false, with
/// `out` untouched, on any geometry mismatch.
pub fn matvec_rows(
    data: &[u8],
    cols: usize,
    row_start: usize,
    row_count: usize,
    input: Input<'_>,
    use_sdot: bool,
    out: &mut [f32],
) -> bool {
    let Some(rb) = row_bytes(cols) else {
        return false;
    };
    if input.q.len() != cols || out.len() < row_count {
        return false;
    }
    let (Some(first), Some(len)) = (row_start.checked_mul(rb), row_count.checked_mul(rb)) else {
        return false;
    };
    let Some(rows) = first.checked_add(len).and_then(|end| data.get(first..end)) else {
        return false;
    };
    let _ = use_sdot;
    for (row, slot) in rows.chunks_exact(rb).zip(out.iter_mut()) {
        let Some((scale, codes)) = split_row(row, cols) else {
            return false;
        };
        #[cfg(target_arch = "aarch64")]
        let dot = if use_sdot {
            // Safety: caller gated dotprod; `row_bytes` made `cols` a
            // multiple of 64 and `codes` exactly `cols / 4` bytes.
            unsafe { code_dot_sdot(codes, input.q) }
        } else {
            code_dot_scalar(codes, input.q)
        };
        #[cfg(not(target_arch = "aarch64"))]
        let dot = code_dot_scalar(codes, input.q);
        *slot = (dot - input.q_sum) as f32 * (scale * input.a_scale);
    }
    true
}

/// Console selftest (`llm ternary-selftest`): a synthetic 4x192 tensor, the
/// kernel this CPU would use against the scalar reference, bit for bit, and
/// both against an f32 dot of the dequantized row.  Returns (max relative
/// difference to the f32 dot in millionths, passed).
pub fn ternary_selftest(use_sdot: bool) -> (u64, bool) {
    const COLS: usize = 192;
    const ROWS: usize = 4;
    let Some(rb) = row_bytes(COLS) else {
        return (u64::MAX, false);
    };
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut rng = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut data = alloc::vec![0u8; ROWS * rb];
    for (r, row) in data.chunks_exact_mut(rb).enumerate() {
        row[..4].copy_from_slice(&(0.75f32 + r as f32).to_le_bytes());
        for i in 0..COLS {
            let code = (rng() % 3) as u8;
            row[4 + i / T2_GROUP * 16 + i % 16] |= code << (2 * (i % T2_GROUP / 16));
        }
    }
    let x: alloc::vec::Vec<f32> = (0..COLS)
        .map(|_| (rng() >> 40) as f32 / (1u64 << 23) as f32 - 1.0)
        .collect();
    let mut q = alloc::vec![0i8; COLS];
    let Some((a_scale, q_sum)) = quantize_input(&x, &mut q) else {
        return (u64::MAX, false);
    };
    let input = Input {
        q: &q,
        a_scale,
        q_sum,
    };
    let (mut fast, mut reference) = ([0.0f32; ROWS], [0.0f32; ROWS]);
    if !matvec_rows(&data, COLS, 0, ROWS, input, use_sdot, &mut fast)
        || !matvec_rows(&data, COLS, 0, ROWS, input, false, &mut reference)
    {
        return (u64::MAX, false);
    }
    let mut w = alloc::vec![0.0f32; COLS];
    let mut max_rel = 0.0f32;
    let mut same = true;
    for r in 0..ROWS {
        if !dequant_row(&data[r * rb..(r + 1) * rb], COLS, &mut w) {
            return (u64::MAX, false);
        }
        let want: f32 = w
            .iter()
            .zip(&q)
            .map(|(w, &v)| w * f32::from(v) * a_scale)
            .sum();
        max_rel = max_rel.max((fast[r] - want).abs() / (want.abs() + 1.0));
        same &= fast[r].to_bits() == reference[r].to_bits();
    }
    ((max_rel * 1_000_000.0) as u64, same && max_rel <= 1e-4)
}
