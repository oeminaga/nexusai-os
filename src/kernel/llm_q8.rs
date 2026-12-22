//! Q8 — 8-bit dense weight format (2026-11-15, `QUANT_DENSE_Q8`).
//!
//! Pure leaf: layout math, reference decode and the int8-input dot kernels.
//! (NPU staging of Q8 rows lives with the other staging packers in
//! `llm_stage_pack::pack_q8_row_native_bytes_smooth`.)  Host-testable via `#[path]`
//! mount.  The quantizer and its rationale live in `tools/pack_llm_v2.py`
//! (`quantize_q8_rows`); this module is the kernel-side decode contract,
//! bit-exact with the packer's `dequantize_q8_rows`.
//!
//! Numerics are llama.cpp `Q8_0`: per 32-weight block one scale
//! (`max|w| / 127`) and 32 int8 codes, `w = scale * code`.  The ROW layout
//! differs from GGUF's interleaved 34-byte blocks — scales first, then the
//! whole row's codes contiguously:
//!
//!   row = [f32 LE scale x cols/32][int8 x cols]      (36 B per 32 weights)
//!
//! so the SDOT kernel streams one unbroken int8 run per row and the NPU
//! staging path (which needs ONE scale per row) rescales block by block.
//!
//! Decode path (CPU): the activation vector is int8-quantized once per
//! matvec with per-32-block scales (`llm_q2s::quantize_input_blocks`, the
//! same contract the Q2S/Q3S fused kernels use), then every row is exact
//! int32 SDOTs per block combined as
//!
//!   dot = `SUM_b`  (`sum_i` `w_code`[b,i] * `x_code`[b,i]) * (`w_scale`[b] * `a_scale`[b])
//!
//! in a fixed 4-lane order shared by the scalar and NEON kernels, so they
//! are bit-identical.

extern crate alloc;

/// Weights per block (one scale each).
pub const Q8_BLOCK: usize = 32;

/// Row byte count for a `cols`-wide tensor, or `None` when the width is not
/// a whole number of blocks (the packer rejects those; so do we).
pub fn row_bytes(cols: usize) -> Option<usize> {
    if cols == 0 || !cols.is_multiple_of(Q8_BLOCK) {
        return None;
    }
    cols.checked_add((cols / Q8_BLOCK).checked_mul(4)?)
}

/// Split a row into (scale bytes, code bytes) after checking its length.
#[inline]
fn split_row(row: &[u8], cols: usize) -> Option<(&[u8], &[u8])> {
    let rb = row_bytes(cols)?;
    if row.len() != rb {
        return None;
    }
    Some(row.split_at(4 * (cols / Q8_BLOCK)))
}

#[inline]
fn block_scale(scales: &[u8], b: usize) -> f32 {
    f32::from_le_bytes([
        scales[4 * b],
        scales[4 * b + 1],
        scales[4 * b + 2],
        scales[4 * b + 3],
    ])
}

/// Dequantize one row to f32 (`out.len() == cols`).  Bit-exact with the
/// packer's reference decoder.  Returns false (and leaves `out` untouched)
/// on any length mismatch.
pub fn dequant_row(row: &[u8], cols: usize, out: &mut [f32]) -> bool {
    let Some((scales, codes)) = split_row(row, cols) else {
        return false;
    };
    if out.len() != cols {
        return false;
    }
    for b in 0..cols / Q8_BLOCK {
        let s = block_scale(scales, b);
        for i in 0..Q8_BLOCK {
            let j = b * Q8_BLOCK + i;
            out[j] = f32::from(codes[j] as i8) * s;
        }
    }
    true
}

/// f32 reference dot of one row with a full-precision activation vector.
pub fn dot_row_scalar(row: &[u8], cols: usize, x: &[f32]) -> Option<f32> {
    let (scales, codes) = split_row(row, cols)?;
    if x.len() != cols {
        return None;
    }
    let mut acc = 0.0f32;
    for b in 0..cols / Q8_BLOCK {
        let mut blk = 0.0f32;
        for i in 0..Q8_BLOCK {
            let j = b * Q8_BLOCK + i;
            blk += f32::from(codes[j] as i8) * x[j];
        }
        acc += blk * block_scale(scales, b);
    }
    Some(acc)
}

/// Combine one group of up to four block sums into the 4-lane accumulator:
/// `lanes[k] += (sum[k] as f32) * (w[k] * a[k])`.  Absent tail blocks carry
/// zero sums and scales.  This is the single arithmetic contract both
/// kernels follow.
#[inline]
fn combine_group(lanes: &mut [f32; 4], sums: &[i32; 4], w: &[f32; 4], a: &[f32; 4]) {
    for k in 0..4 {
        lanes[k] += (sums[k] as f32) * (w[k] * a[k]);
    }
}

/// Final lane reduction: `(l0 + l1) + (l2 + l3)` — NEON `vaddvq_f32` order.
#[inline]
fn reduce_lanes(lanes: &[f32; 4]) -> f32 {
    (lanes[0] + lanes[1]) + (lanes[2] + lanes[3])
}

/// Scalar int8-input row dot.  `q` is the int8-quantized activation
/// (len `cols`), `a_scales` its per-32-block scales (len `cols / 32`).
/// The reference the SDOT kernel must reproduce bit-for-bit.
pub fn dot_row_int8_scalar(row: &[u8], cols: usize, q: &[i8], a_scales: &[f32]) -> Option<f32> {
    let (scales, codes) = split_row(row, cols)?;
    let blocks = cols / Q8_BLOCK;
    if q.len() != cols || a_scales.len() != blocks {
        return None;
    }
    let mut lanes = [0.0f32; 4];
    let mut b = 0usize;
    while b < blocks {
        let n = (blocks - b).min(4);
        let mut sums = [0i32; 4];
        let mut w = [0.0f32; 4];
        let mut a = [0.0f32; 4];
        for k in 0..n {
            let base = (b + k) * Q8_BLOCK;
            let mut s = 0i32;
            for i in 0..Q8_BLOCK {
                s += i32::from(codes[base + i] as i8) * i32::from(q[base + i]);
            }
            sums[k] = s;
            w[k] = block_scale(scales, b + k);
            a[k] = a_scales[b + k];
        }
        combine_group(&mut lanes, &sums, &w, &a);
        b += n;
    }
    Some(reduce_lanes(&lanes))
}

/// `sdot` as an inline-asm wrapper: the `vdotq_s32` intrinsic is unstable
/// (rust#117224); same idiom as `int8_gemm::sdot` / `llm_q2s::sdot`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
#[inline]
unsafe fn sdot(
    acc: core::arch::aarch64::int32x4_t,
    a: core::arch::aarch64::int8x16_t,
    b: core::arch::aarch64::int8x16_t,
) -> core::arch::aarch64::int32x4_t {
    let mut out = acc;
    // Safety: pure register arithmetic; caller guarantees dotprod.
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

/// SDOT int8-input row dot.  Bit-identical to [`dot_row_int8_scalar`].
/// Caller gate: `cpufeatures::has_dotprod()`.
///
/// # Safety
/// The CPU must implement the `dotprod` extension.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
pub unsafe fn dot_row_int8_sdot(
    row: &[u8],
    cols: usize,
    q: &[i8],
    a_scales: &[f32],
) -> Option<f32> {
    use core::arch::aarch64::{
        vaddq_f32, vaddvq_s32, vcvtq_f32_s32, vdupq_n_f32, vdupq_n_s32, vld1q_f32, vld1q_s32,
        vld1q_s8, vmulq_f32, vst1q_f32,
    };
    let (scales, codes) = split_row(row, cols)?;
    let blocks = cols / Q8_BLOCK;
    if q.len() != cols || a_scales.len() != blocks {
        return None;
    }
    let wp = codes.as_ptr().cast::<i8>();
    let qp = q.as_ptr();
    // Safety (whole block): every load below stays inside `codes` / `q`
    // (both `cols` long), `scales` (4 * blocks bytes) and `a_scales`
    // (`blocks` long), all length-checked above; NEON loads carry no
    // alignment requirement.
    unsafe {
        let mut lanes = vdupq_n_f32(0.0);
        let full = blocks / 4;
        for g in 0..full {
            let mut sums = [0i32; 4];
            for (k, sum) in sums.iter_mut().enumerate() {
                let base = (g * 4 + k) * Q8_BLOCK;
                let mut acc = vdupq_n_s32(0);
                acc = sdot(acc, vld1q_s8(wp.add(base)), vld1q_s8(qp.add(base)));
                acc = sdot(
                    acc,
                    vld1q_s8(wp.add(base + 16)),
                    vld1q_s8(qp.add(base + 16)),
                );
                *sum = vaddvq_s32(acc);
            }
            let w = vld1q_f32(scales.as_ptr().add(16 * g).cast::<f32>());
            let a = vld1q_f32(a_scales.as_ptr().add(4 * g));
            let p = vmulq_f32(vcvtq_f32_s32(vld1q_s32(sums.as_ptr())), vmulq_f32(w, a));
            lanes = vaddq_f32(lanes, p);
        }
        let mut lane_arr = [0.0f32; 4];
        vst1q_f32(lane_arr.as_mut_ptr(), lanes);
        let done = full * 4;
        if done < blocks {
            let n = blocks - done;
            let mut sums = [0i32; 4];
            let mut w = [0.0f32; 4];
            let mut a = [0.0f32; 4];
            for k in 0..n {
                let base = (done + k) * Q8_BLOCK;
                let mut acc = vdupq_n_s32(0);
                acc = sdot(acc, vld1q_s8(wp.add(base)), vld1q_s8(qp.add(base)));
                acc = sdot(
                    acc,
                    vld1q_s8(wp.add(base + 16)),
                    vld1q_s8(qp.add(base + 16)),
                );
                sums[k] = vaddvq_s32(acc);
                w[k] = block_scale(scales, done + k);
                a[k] = a_scales[done + k];
            }
            combine_group(&mut lane_arr, &sums, &w, &a);
        }
        Some(reduce_lanes(&lane_arr))
    }
}

/// Int8-input matvec over rows `[row_start, row_start + row_count)` of
/// `data` (a whole tensor or any row-aligned slice of it).  `use_sdot`
/// selects the NEON kernel (caller gate: `cpufeatures::has_dotprod()`).
/// Returns false, with `out` untouched, on any geometry mismatch.
#[allow(clippy::too_many_arguments)]
pub fn matvec_rows_int8(
    data: &[u8],
    cols: usize,
    row_start: usize,
    row_count: usize,
    q: &[i8],
    a_scales: &[f32],
    use_sdot: bool,
    out: &mut [f32],
) -> bool {
    let Some(rb) = row_bytes(cols) else {
        return false;
    };
    if q.len() != cols || a_scales.len() != cols / Q8_BLOCK || out.len() < row_count {
        return false;
    }
    let Some(end) = row_start
        .checked_add(row_count)
        .and_then(|e| e.checked_mul(rb))
    else {
        return false;
    };
    if end > data.len() {
        return false;
    }
    let _ = use_sdot;
    for (r, slot) in out.iter_mut().enumerate().take(row_count) {
        let row = &data[(row_start + r) * rb..(row_start + r) * rb + rb];
        #[cfg(target_arch = "aarch64")]
        if use_sdot {
            // Safety: caller gated dotprod; lengths were checked above, so
            // the kernel cannot return None here.
            if let Some(v) = unsafe { dot_row_int8_sdot(row, cols, q, a_scales) } {
                *slot = v;
            }
            continue;
        }
        if let Some(v) = dot_row_int8_scalar(row, cols, q, a_scales) {
            *slot = v;
        }
    }
    true
}

// ── M-token GEMM (CPU batched prefill) ─────────────────────────────────────
// One call computes `row_count` weight rows against `m` pre-quantized
// activation vectors: each weight block is loaded ONCE and dotted with all
// `m` tokens, so weight traffic drops M-fold versus `m` matvecs.  Per token
// the arithmetic is the row kernels' — same block sums, same 4-lane
// combine and reduction — so token `t`'s result does not depend on `m` or
// on the other tokens, and equals `matvec_rows_int8` bit-for-bit.

/// Token cap per GEMM call (stack accumulators; the engine tiles <= this).
pub const GEMM_INT8_MAX_M: usize = 64;

/// Geometry of one GEMM call.
#[derive(Copy, Clone)]
pub struct GemmShape {
    /// Byte offset of weight row 0 of the tensor inside `pack`.
    pub tensor_offset: usize,
    pub cols: usize,
    /// First tensor row and number of rows this call computes.
    pub row_start: usize,
    pub row_count: usize,
    /// Tokens in the tile (1..=`GEMM_INT8_MAX_M`).
    pub m: usize,
    /// Output for (token t, call row r) lands at
    /// `out[t * out_stride + out_col0 + r]`.
    pub out_stride: usize,
    pub out_col0: usize,
}

/// Validate a GEMM call; returns (row bytes, blocks, byte offset of the
/// first row) or `None` — checked before anything is written.
fn gemm_geometry(
    pack: &[u8],
    shape: &GemmShape,
    q: &[i8],
    a_scales: &[f32],
    out: &[f32],
) -> Option<(usize, usize, usize)> {
    let rb = row_bytes(shape.cols)?;
    let blocks = shape.cols / Q8_BLOCK;
    if shape.m == 0 || shape.m > GEMM_INT8_MAX_M || shape.row_count == 0 {
        return None;
    }
    let first = shape
        .row_start
        .checked_mul(rb)?
        .checked_add(shape.tensor_offset)?;
    let end = shape.row_count.checked_mul(rb)?.checked_add(first)?;
    let out_end = (shape.m - 1)
        .checked_mul(shape.out_stride)?
        .checked_add(shape.out_col0)?
        .checked_add(shape.row_count)?;
    if end > pack.len()
        || q.len() < shape.m.checked_mul(shape.cols)?
        || a_scales.len() < shape.m.checked_mul(blocks)?
        || out_end > out.len()
        || shape.out_col0.checked_add(shape.row_count)? > shape.out_stride
    {
        return None;
    }
    Some((rb, blocks, first))
}

/// Scalar M-token GEMM — the reference the SDOT kernel reproduces bitwise.
/// `q` is `m * cols` (token t at `q[t * cols..]`), `a_scales` is
/// `m * cols / 32`.  Returns false, writing nothing, on a geometry error.
pub fn gemm_rows_int8_scalar(
    pack: &[u8],
    shape: &GemmShape,
    q: &[i8],
    a_scales: &[f32],
    out: &mut [f32],
) -> bool {
    let Some((rb, blocks, first)) = gemm_geometry(pack, shape, q, a_scales, out) else {
        return false;
    };
    let (cols, m) = (shape.cols, shape.m);
    for r in 0..shape.row_count {
        let row = &pack[first + r * rb..first + r * rb + rb];
        let (scales, codes) = row.split_at(4 * blocks);
        let mut lanes = [[0.0f32; 4]; GEMM_INT8_MAX_M];
        let mut b = 0usize;
        while b < blocks {
            let n = (blocks - b).min(4);
            let mut w = [0.0f32; 4];
            for (k, slot) in w.iter_mut().enumerate().take(n) {
                *slot = block_scale(scales, b + k);
            }
            for (t, lane) in lanes.iter_mut().enumerate().take(m) {
                let qt = &q[t * cols..t * cols + cols];
                let mut sums = [0i32; 4];
                let mut a = [0.0f32; 4];
                for k in 0..n {
                    let base = (b + k) * Q8_BLOCK;
                    let mut sum = 0i32;
                    for i in 0..Q8_BLOCK {
                        sum += i32::from(codes[base + i] as i8) * i32::from(qt[base + i]);
                    }
                    sums[k] = sum;
                    a[k] = a_scales[t * blocks + b + k];
                }
                combine_group(lane, &sums, &w, &a);
            }
            b += n;
        }
        for (t, lane) in lanes.iter().enumerate().take(m) {
            out[t * shape.out_stride + shape.out_col0 + r] = reduce_lanes(lane);
        }
    }
    true
}

/// SDOT M-token GEMM.  Bit-identical to [`gemm_rows_int8_scalar`].
///
/// # Safety
/// The CPU must implement the `dotprod` extension.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
pub unsafe fn gemm_rows_int8_sdot(
    pack: &[u8],
    shape: &GemmShape,
    q: &[i8],
    a_scales: &[f32],
    out: &mut [f32],
) -> bool {
    use core::arch::aarch64::{vaddvq_s32, vdupq_n_s32, vld1q_s8};
    let Some((rb, blocks, first)) = gemm_geometry(pack, shape, q, a_scales, out) else {
        return false;
    };
    let (cols, m) = (shape.cols, shape.m);
    for r in 0..shape.row_count {
        let row = &pack[first + r * rb..first + r * rb + rb];
        let (scales, codes) = row.split_at(4 * blocks);
        let wp = codes.as_ptr().cast::<i8>();
        let mut lanes = [[0.0f32; 4]; GEMM_INT8_MAX_M];
        let mut b = 0usize;
        while b < blocks {
            let n = (blocks - b).min(4);
            let mut w = [0.0f32; 4];
            for (k, slot) in w.iter_mut().enumerate().take(n) {
                *slot = block_scale(scales, b + k);
            }
            // Safety: block `b + k < blocks`, so both 16-byte halves of the
            // weight block lie inside `codes` (`cols` bytes) and of token
            // t's activation inside `q[t * cols..][..cols]`; `gemm_geometry`
            // checked `q.len() >= m * cols`.  NEON loads need no alignment.
            unsafe {
                let mut w0 = [vld1q_s8(wp); 4];
                let mut w1 = w0;
                for k in 0..n {
                    let base = (b + k) * Q8_BLOCK;
                    w0[k] = vld1q_s8(wp.add(base));
                    w1[k] = vld1q_s8(wp.add(base + 16));
                }
                for (t, lane) in lanes.iter_mut().enumerate().take(m) {
                    let qp = q.as_ptr().add(t * cols);
                    let mut sums = [0i32; 4];
                    let mut a = [0.0f32; 4];
                    for k in 0..n {
                        let base = (b + k) * Q8_BLOCK;
                        let mut acc = vdupq_n_s32(0);
                        acc = sdot(acc, w0[k], vld1q_s8(qp.add(base)));
                        acc = sdot(acc, w1[k], vld1q_s8(qp.add(base + 16)));
                        sums[k] = vaddvq_s32(acc);
                        a[k] = a_scales[t * blocks + b + k];
                    }
                    combine_group(lane, &sums, &w, &a);
                }
            }
            b += n;
        }
        for (t, lane) in lanes.iter().enumerate().take(m) {
            out[t * shape.out_stride + shape.out_col0 + r] = reduce_lanes(lane);
        }
    }
    true
}

/// Console selftest (`llm q8-selftest`): a synthetic 4x160 tensor (five
/// blocks — a full lane group plus a tail), int8-input dot against an f32
/// dot of the SAME quantized activation, so the tolerance is f32
/// accumulation noise, not quantization error.  Returns (max relative
/// difference, passed).  The SDOT-vs-scalar bit check lives with the caller
/// (it needs the CPU feature probe, which a leaf may not import).
pub fn q8_selftest() -> (f32, bool) {
    const COLS: usize = 160;
    const ROWS: usize = 4;
    let Some(rb) = row_bytes(COLS) else {
        return (f32::NAN, false);
    };
    let blocks = COLS / Q8_BLOCK;
    let mut data = alloc::vec![0u8; ROWS * rb];
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut lcg = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for r in 0..ROWS {
        for b in 0..blocks {
            let s = 0.0005f32 * (1 + ((r + 3 * b) % 7)) as f32;
            data[r * rb + 4 * b..r * rb + 4 * b + 4].copy_from_slice(&s.to_le_bytes());
        }
        for c in 0..COLS {
            data[r * rb + 4 * blocks + c] = ((lcg() % 255) as i32 - 127) as i8 as u8;
        }
    }
    // Activation quantized per block.  Local copy of
    // `llm_q2s::quantize_input_blocks_scalar` — do NOT import (leaf rule).
    let mut q = alloc::vec![0i8; COLS];
    let mut a_scales = alloc::vec![0.0f32; blocks];
    let mut xq = alloc::vec![0.0f32; COLS];
    for b in 0..blocks {
        let mut chunk = [0.0f32; Q8_BLOCK];
        for v in chunk.iter_mut() {
            *v = (lcg() >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0;
        }
        let max_abs = chunk.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
        let a = if max_abs > 0.0 { max_abs / 127.0 } else { 1.0 };
        a_scales[b] = a;
        for (j, &v) in chunk.iter().enumerate() {
            let t = v / a;
            let r = if t >= 0.0 {
                (t + 0.5) as i32
            } else {
                (t - 0.5) as i32
            };
            let code = r.clamp(-127, 127) as i8;
            q[b * Q8_BLOCK + j] = code;
            xq[b * Q8_BLOCK + j] = f32::from(code) * a;
        }
    }
    let mut max_rel = 0.0f32;
    for r in 0..ROWS {
        let row = &data[r * rb..(r + 1) * rb];
        let (Some(reference), Some(got)) = (
            dot_row_scalar(row, COLS, &xq),
            dot_row_int8_scalar(row, COLS, &q, &a_scales),
        ) else {
            return (f32::NAN, false);
        };
        let rel = (got - reference).abs() / (reference.abs() + 1.0);
        if rel > max_rel {
            max_rel = rel;
        }
    }
    (max_rel, max_rel <= 1e-4)
}
