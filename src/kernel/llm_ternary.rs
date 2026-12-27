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
    #[cfg(target_arch = "aarch64")]
    // Safety: equal lengths checked above; NEON is baseline on aarch64.
    return Some(unsafe { quantize_input_neon(x, q) });
    #[cfg(not(target_arch = "aarch64"))]
    quantize_input_scalar(x, q)
}

/// NEON form of [`quantize_input_scalar`], same bits (2026-12-27).  The layer
/// matvecs quantize about 670,000 activations per `BitNet` 2B token on ONE
/// core while the workers wait, so this is not a detail.
///
/// # Safety
/// `x.len() == q.len()`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn quantize_input_neon(x: &[f32], q: &mut [i8]) -> (f32, i32) {
    use core::arch::aarch64::{
        vabsq_f32, vaddlvq_s8, vcombine_s16, vcombine_s8, vcvtnq_s32_f32, vdupq_n_f32, vld1q_f32,
        vmaxnmq_f32, vmaxnmvq_f32, vmulq_f32, vqmovn_s16, vqmovn_s32, vst1q_s8,
    };
    let whole = x.len() / 16 * 16;
    let xp = x.as_ptr();
    let mut peak = [vdupq_n_f32(0.0); 4];
    for i in (0..whole).step_by(16) {
        for (k, peak) in peak.iter_mut().enumerate() {
            // Safety: `i + 16 <= whole <= x.len()`.
            *peak = vmaxnmq_f32(*peak, vabsq_f32(unsafe { vld1q_f32(xp.add(i + 4 * k)) }));
        }
    }
    let mut max_abs = vmaxnmvq_f32(vmaxnmq_f32(
        vmaxnmq_f32(peak[0], peak[1]),
        vmaxnmq_f32(peak[2], peak[3]),
    ));
    for &v in &x[whole..] {
        let a = v.abs();
        if a > max_abs {
            max_abs = a;
        }
    }
    let max_abs = if max_abs > 1e-5 { max_abs } else { 1e-5 };
    let inv = 127.0 / max_abs;
    let vinv = vdupq_n_f32(inv);
    let mut sum = 0i32;
    for i in (0..whole).step_by(16) {
        // Safety: as above, and `q` is as long as `x`.  FCVTNS rounds to
        // nearest-even like the scalar form; the narrowing saturates.
        unsafe {
            let round = |k: usize| vcvtnq_s32_f32(vmulq_f32(vld1q_f32(xp.add(i + 4 * k)), vinv));
            let lo = vcombine_s16(vqmovn_s32(round(0)), vqmovn_s32(round(1)));
            let hi = vcombine_s16(vqmovn_s32(round(2)), vqmovn_s32(round(3)));
            let v = vcombine_s8(vqmovn_s16(lo), vqmovn_s16(hi));
            vst1q_s8(q.as_mut_ptr().add(i), v);
            sum += i32::from(vaddlvq_s8(v));
        }
    }
    for (d, &v) in q[whole..].iter_mut().zip(&x[whole..]) {
        let r = round_even_small(v * inv).clamp(-128, 127);
        *d = r as i8;
        sum += r;
    }
    (max_abs / 127.0, sum)
}

/// Reference form of [`quantize_input`], and the only one off aarch64.
pub fn quantize_input_scalar(x: &[f32], q: &mut [i8]) -> Option<(f32, i32)> {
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

/// Rows one kernel call works on: they share the activation loads.
const T2_ROWS: usize = 4;

/// Exact `sum code[i] * q[i]` with SDOT, for four rows at once.
///
/// Planes 1 and 2 are masked but NOT shifted down (2026-12-27): their codes
/// enter SDOT as 4x and 16x the value, and the factor is taken out of the
/// finished sum by one shift.  That is exact - every term is a multiple - and
/// it saves two of the ten vector operations per group, both on the one pipe
/// of the A76 that can shift.  Plane 3 would be 64x, which 2 * 64 takes out
/// of the signed range, so it keeps its shift.  No lane overflows even with
/// the unused code 3: 48 * 128 * (`T2_MAX_COLS` / 16) < 2^31.
///
/// One asm loop, not intrinsics: with 12 sums, 4 activation and 3 mask
/// registers live, rustc kept the sums on the stack in the `dev` profile (a
/// load and a store per SDOT).  Uses v0-v7 and v16-v31, none callee-saved.
///
/// # Safety
/// The CPU must implement `dotprod`; `q.len()` is a multiple of 64 and every
/// row has `q.len() / 4` code bytes.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
unsafe fn code_dot4_sdot(rows: [&[u8]; T2_ROWS], q: &[i8]) -> [i32; T2_ROWS] {
    debug_assert!(q.len().is_multiple_of(T2_GROUP));
    debug_assert!(rows.iter().all(|r| r.len() * 4 == q.len()));
    let mut dots = [0i32; T2_ROWS];
    if q.is_empty() {
        return dots;
    }
    // One row of one group.  v0-v3 = activations, v4-v6 = plane masks, v7 =
    // codes, v28-v31 = planes; sums: 1x (planes 0 and 3), 4x, 16x.
    macro_rules! row {
        ($ptr:literal, $one:literal, $four:literal, $sixteen:literal) => {
            concat!(
                "ldr q7, [{",
                $ptr,
                "}], #16\n",
                "and v28.16b, v7.16b, v4.16b\n",
                "and v29.16b, v7.16b, v5.16b\n",
                "and v30.16b, v7.16b, v6.16b\n",
                "ushr v31.16b, v7.16b, #6\n",
                "sdot ",
                $one,
                ".4s, v28.16b, v0.16b\n",
                "sdot ",
                $four,
                ".4s, v29.16b, v1.16b\n",
                "sdot ",
                $sixteen,
                ".4s, v30.16b, v2.16b\n",
                "sdot ",
                $one,
                ".4s, v31.16b, v3.16b",
            )
        };
    }
    // Lane sums are multiples of 4 (16), so the shifts lose nothing.
    macro_rules! finish {
        ($one:literal, $four:literal, $sixteen:literal) => {
            concat!(
                "ssra ",
                $one,
                ".4s, ",
                $four,
                ".4s, #2\n",
                "ssra ",
                $one,
                ".4s, ",
                $sixteen,
                ".4s, #4",
            )
        };
    }
    // Safety: every pass reads 64 activations and 16 code bytes per row, for
    // `q.len() / 64` passes, in bounds by the contract; the only write is the
    // 16 bytes of `dots`.  NEON loads need no alignment.
    unsafe {
        core::arch::asm!(
            "movi v4.16b, #0x03",
            "movi v5.16b, #0x0c",
            "movi v6.16b, #0x30",
            "movi v16.2d, #0",
            "movi v17.2d, #0",
            "movi v18.2d, #0",
            "movi v19.2d, #0",
            "movi v20.2d, #0",
            "movi v21.2d, #0",
            "movi v22.2d, #0",
            "movi v23.2d, #0",
            "movi v24.2d, #0",
            "movi v25.2d, #0",
            "movi v26.2d, #0",
            "movi v27.2d, #0",
            "2:",
            "ldp q0, q1, [{q}], #32",
            "ldp q2, q3, [{q}], #32",
            row!("r0", "v16", "v17", "v18"),
            row!("r1", "v19", "v20", "v21"),
            row!("r2", "v22", "v23", "v24"),
            row!("r3", "v25", "v26", "v27"),
            "subs {n}, {n}, #1",
            "b.ne 2b",
            finish!("v16", "v17", "v18"),
            finish!("v19", "v20", "v21"),
            finish!("v22", "v23", "v24"),
            finish!("v25", "v26", "v27"),
            "addp v16.4s, v16.4s, v19.4s",
            "addp v22.4s, v22.4s, v25.4s",
            "addp v16.4s, v16.4s, v22.4s",
            "str q16, [{dots}]",
            q = inout(reg) q.as_ptr() => _,
            r0 = inout(reg) rows[0].as_ptr() => _,
            r1 = inout(reg) rows[1].as_ptr() => _,
            r2 = inout(reg) rows[2].as_ptr() => _,
            r3 = inout(reg) rows[3].as_ptr() => _,
            n = inout(reg) q.len() / T2_GROUP => _,
            dots = in(reg) dots.as_mut_ptr(),
            out("v0") _, out("v1") _, out("v2") _, out("v3") _,
            out("v4") _, out("v5") _, out("v6") _, out("v7") _,
            out("v16") _, out("v17") _, out("v18") _, out("v19") _,
            out("v20") _, out("v21") _, out("v22") _, out("v23") _,
            out("v24") _, out("v25") _, out("v26") _, out("v27") _,
            out("v28") _, out("v29") _, out("v30") _, out("v31") _,
            options(nostack),
        );
    }
    dots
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
    let finish = |dot: i32, scale: f32| (dot - input.q_sum) as f32 * (scale * input.a_scale);
    #[cfg(target_arch = "aarch64")]
    if use_sdot {
        let mut blocks = rows.chunks_exact(rb * T2_ROWS);
        let mut slots = out[..row_count].chunks_exact_mut(T2_ROWS);
        for (block, slots) in (&mut blocks).zip(&mut slots) {
            let row = |r: usize| block[r * rb..(r + 1) * rb].split_at(T2_SCALE_BYTES);
            let split: [(&[u8], &[u8]); T2_ROWS] = core::array::from_fn(row);
            // Safety: caller gated dotprod; `row_bytes` made `cols` a
            // multiple of 64 and each code slice exactly `cols / 4` bytes.
            let dots = unsafe { code_dot4_sdot(split.map(|(_, codes)| codes), input.q) };
            for ((slot, dot), (s, _)) in slots.iter_mut().zip(dots).zip(split) {
                *slot = finish(dot, f32::from_le_bytes([s[0], s[1], s[2], s[3]]));
            }
        }
        for (row, slot) in blocks
            .remainder()
            .chunks_exact(rb)
            .zip(slots.into_remainder())
        {
            let (s, codes) = row.split_at(T2_SCALE_BYTES);
            // Safety: as above.  A tile has at most three such rows, so they
            // share the block kernel instead of having one of their own.
            let dots = unsafe { code_dot4_sdot([codes; T2_ROWS], input.q) };
            *slot = finish(dots[0], f32::from_le_bytes([s[0], s[1], s[2], s[3]]));
        }
        return true;
    }
    let _ = use_sdot;
    for (row, slot) in rows.chunks_exact(rb).zip(out.iter_mut()) {
        let Some((scale, codes)) = split_row(row, cols) else {
            return false;
        };
        *slot = finish(code_dot_scalar(codes, input.q), scale);
    }
    true
}

/// Console selftest (`llm ternary-selftest`): a synthetic 7x192 tensor (one
/// block of rows and three single ones), the
/// kernel this CPU would use against the scalar reference, bit for bit, and
/// both against an f32 dot of the dequantized row.  Returns (max relative
/// difference to the f32 dot in millionths, passed).
pub fn ternary_selftest(use_sdot: bool) -> (u64, bool) {
    const COLS: usize = 192;
    const ROWS: usize = T2_ROWS + 3;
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
    // The quantizer has a NEON form too: same scale, sum and values.
    let mut q_ref = alloc::vec![0i8; COLS];
    if quantize_input_scalar(&x, &mut q_ref) != Some((a_scale, q_sum)) || q != q_ref {
        return (u64::MAX, false);
    }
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
