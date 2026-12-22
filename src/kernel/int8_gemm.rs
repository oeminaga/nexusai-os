//! Batched int8 × int8 GEMM over the RKNPU2 native-tiled weight layout —
//! the CPU "twin" of the NPU W8A8 decode matvec (2026-11-01).
//!
//! Pure leaf (`core` only) so the host test crate can `#[path]`-mount the
//! REAL kernels (`int8_gemm_tests` in `tests/kernel_unit_tests.rs`).
//!
//! ── Why this exists ────────────────────────────────────────────────────
//! Board 2026-10-31 (Orange Pi 5B, `agent plan bench`, 0.5B planner): the
//! Q4×Q8 CPU batched prefill (`q4_gemm.rs`) is per-token bit-exact to the
//! CPU M=1 path (HVF A/B 2026-11-01), yet cost 2 of 6 planner passes on the
//! board — because board DECODE runs on the NPU W8A8 path, so the prompt's
//! K/V came from one numeric family and every later query from another.
//! This kernel removes the split instead of the speed: it reads the SAME
//! staged native-tiled int8 weights (`Int8WeightEntry::dma`), the SAME
//! per-token per-tensor activation quantisation
//! (`npu::int8_quant::quantize_symmetric_int8`, done by the caller) and
//! the SAME per-row weight scales, accumulates in exact i32 like the DPU
//! (`LlmInt8MatVecRequest::output_int32`), and dequantises in the
//! dispatcher's op order (`dequant_int32_slice`: `(acc as f32 * a) * w`).
//! Per token the result is therefore the NPU M=1 result, token-independent
//! of M — one family for prefill and decode, at batched weight traffic.
//!
//! ── Layout ─────────────────────────────────────────────────────────────
//! `tile_index` below mirrors `drivers::rknpu::int8_layout::tile_index`
//! (the single source of truth; `tile_index_matches_int8_layout_oracle`
//! pins the equality — same precedent as `llm_stage_pack`).  Inside a
//! `(rows/32, cols/32, 32, 32)` tile, row `r`'s 32 columns are CONTIGUOUS
//! (`(col % 32) + (row % 32) * 32`), so each K-tile of a row is two 16-byte
//! SDOT loads — no gather.
//!
//! ── Blocking (whole-layer tiles, 2026-11-01) ───────────────────────────
//! M is unbounded: a tile may be the whole remaining prompt, so one layer
//! reads every weight byte from DRAM ONCE instead of once per 8 tokens.
//! Loop order is row-BLOCK (32..128 rows = one to four native row groups,
//! sized to ~256 KiB so it stays L2-resident) × token-CHUNK (`CHUNK_M` =
//! 16, the stack accumulator width) × row × K-tile: the block's weights are
//! re-read from L2 for every chunk and each chunk's activations
//! (16 × cols bytes) are L1/L2-resident across the block's rows.
//! Activation traffic is `(rows / block) × m × cols` per layer, weight
//! traffic `rows × cols` — both far below the M=8 tile's `rows × cols ×
//! (m / 8)` weight stream.
//!
//! ── Numerics contract ──────────────────────────────────────────────────
//! Exact: i32 dot (max |127·127·8960| < 2^31), then `(acc as f32 *
//! a_scale[t]) * w_scale[r]`.  Per-token, so independent of M, block and
//! chunk boundaries.  NEON == scalar bit-exact (pinned).

// Index-parallel token loops over q/a/acc read clearer than zipped iterators.
#![allow(clippy::needless_range_loop)]

pub const K_TILE: usize = 32;
pub const N_TILE: usize = 32;
/// Token chunk width: the stack accumulator array (any M is processed in
/// chunks of this many tokens).
pub const CHUNK_M: usize = 16;
/// Kept for callers that size small fixed tiles (the selftest).
pub const MAX_M: usize = CHUNK_M;
/// Row-block target footprint (bytes): rows per block = this / cols,
/// clamped to [32, 128] and rounded down to a row-group multiple.
const BLOCK_BYTES: usize = 256 * 1024;

/// Rows per L2-resident weight block for a `cols`-wide tensor.
#[inline]
pub const fn rows_per_block(cols: usize) -> usize {
    let r = BLOCK_BYTES / cols;
    let r = if r < N_TILE {
        N_TILE
    } else if r > 4 * N_TILE {
        4 * N_TILE
    } else {
        r
    };
    r / N_TILE * N_TILE
}

/// Scatter index of logical weight `(row, col)` in the native buffer —
/// see the module header for the pinning test.
#[inline]
pub const fn tile_index(row: usize, col: usize, cols: usize) -> usize {
    (row / N_TILE) * N_TILE * cols
        + (col / K_TILE) * (K_TILE * N_TILE)
        + (col % K_TILE)
        + (row % N_TILE) * K_TILE
}

/// Native buffer length for `(rows, cols)`: rows padded up to 32.
#[inline]
pub const fn native_weight_len(rows: usize, cols: usize) -> usize {
    rows.div_ceil(N_TILE) * N_TILE * cols
}

/// Geometry shared by both kernels.
#[derive(Copy, Clone)]
pub struct GemmShape {
    /// Rows the native buffer was staged for (its `native_weight_len`
    /// argument); `w_scale` covers at least this many.
    pub rows_total: usize,
    pub cols: usize,
    /// First row and row count THIS call computes (a worker tile).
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
    w_len: usize,
    q_len: usize,
    a_len: usize,
    ws_len: usize,
    out_len: usize,
) -> bool {
    if s.cols == 0
        || !s.cols.is_multiple_of(K_TILE)
        || s.m == 0
        || q_len < s.m * s.cols
        || a_len < s.m
        || ws_len < s.rows_total
        || w_len < native_weight_len(s.rows_total, s.cols)
    {
        return false;
    }
    let Some(end_row) = s.row_start.checked_add(s.row_count) else {
        return false;
    };
    if end_row > s.rows_total {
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
pub fn gemm_native_scalar(
    w: &[i8],
    s: &GemmShape,
    q: &[i8],
    a_scale: &[f32],
    w_scale: &[f32],
    out: &mut [f32],
) -> bool {
    if !shape_ok(s, w.len(), q.len(), a_scale.len(), w_scale.len(), out.len()) {
        return false;
    }
    let k_tiles = s.cols / K_TILE;
    let block = rows_per_block(s.cols);
    let mut rb = 0usize;
    while rb < s.row_count {
        let rb_end = (rb + block).min(s.row_count);
        let mut c0 = 0usize;
        while c0 < s.m {
            let mc = (s.m - c0).min(CHUNK_M);
            for ri in rb..rb_end {
                let r = s.row_start + ri;
                let mut acc = [0i32; CHUNK_M];
                for kt in 0..k_tiles {
                    let wb = &w[tile_index(r, kt * K_TILE, s.cols)..][..K_TILE];
                    for t in 0..mc {
                        let qb = &q[(c0 + t) * s.cols + kt * K_TILE..][..K_TILE];
                        let mut dot = 0i32;
                        for k in 0..K_TILE {
                            dot += i32::from(wb[k]) * i32::from(qb[k]);
                        }
                        acc[t] += dot;
                    }
                }
                for t in 0..mc {
                    out[(c0 + t) * s.out_stride + s.out_col0 + ri] =
                        (acc[t] as f32 * a_scale[c0 + t]) * w_scale[r];
                }
            }
            c0 += mc;
        }
        rb = rb_end;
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
    // caller's gate (`gemm_native_sdot` is `target_feature(enable = "dotprod")`).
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

/// NEON SDOT kernel: each row's K-tile (32 contiguous int8) is loaded once
/// and dotted against all `m` tokens.
///
/// # Safety
/// The CPU must implement `FEAT_DotProd` (`cpufeatures::has_dotprod()`).
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
pub unsafe fn gemm_native_sdot(
    w: &[i8],
    s: &GemmShape,
    q: &[i8],
    a_scale: &[f32],
    w_scale: &[f32],
    out: &mut [f32],
) -> bool {
    use core::arch::aarch64::{vaddvq_s32, vdupq_n_s32, vld1q_s8};
    if !shape_ok(s, w.len(), q.len(), a_scale.len(), w_scale.len(), out.len()) {
        return false;
    }
    let k_tiles = s.cols / K_TILE;
    let block = rows_per_block(s.cols);
    let mut rb = 0usize;
    while rb < s.row_count {
        let rb_end = (rb + block).min(s.row_count);
        let mut c0 = 0usize;
        while c0 < s.m {
            let mc = (s.m - c0).min(CHUNK_M);
            let mut ri = rb;
            while ri < rb_end {
                let r = s.row_start + ri;
                // 4x4 register-blocked fast path (2026-12-01): four rows of
                // one native row group against four tokens, 16 int32x4
                // accumulators held across ALL K-tiles and reduced once.
                // The old per-(row, K-tile, token) shape spent 2 loads + a
                // vaddvq + a stack round-trip per 2 SDOTs (board: 104-token
                // prefill 31.9 tok/s ~= 20% of the A76 SDOT peak).  Exact
                // i32 sums are order-independent, so results are bit-equal.
                if ri + MK_R <= rb_end && r % N_TILE + MK_R <= N_TILE && mc >= MK_T {
                    let mut t0 = 0usize;
                    while t0 + MK_T <= mc {
                        // Safety: rows r..r+3 lie in one 32-row group (checked
                        // above) and below rows_total (shape_ok); tokens
                        // c0+t0..+3 < m; same bounds as the scalar-row path.
                        let sums = unsafe { mk4x4(w, q, s.cols, k_tiles, r, c0 + t0) };
                        for (i, row_sums) in sums.iter().enumerate() {
                            for (j, &acc) in row_sums.iter().enumerate() {
                                let t = c0 + t0 + j;
                                out[t * s.out_stride + s.out_col0 + ri + i] =
                                    (acc as f32 * a_scale[t]) * w_scale[r + i];
                            }
                        }
                        t0 += MK_T;
                    }
                    // Token tail (< 4) for these four rows: per-row path.
                    for i in 0..MK_R {
                        if t0 < mc {
                            // Safety: as below for row r+i, tokens t0..mc.
                            unsafe {
                                row_tokens(w, s, q, a_scale, w_scale, out, ri + i, c0, t0, mc)
                            };
                        }
                    }
                    ri += MK_R;
                    continue;
                }
                // Safety: ri < rb_end <= row_count, tokens 0..mc < m.
                unsafe { row_tokens(w, s, q, a_scale, w_scale, out, ri, c0, 0, mc) };
                ri += 1;
            }
            c0 += mc;
        }
        rb = rb_end;
    }
    true
}

/// Rows / tokens of the register-blocked microkernel.
#[cfg(target_arch = "aarch64")]
const MK_R: usize = 4;
#[cfg(target_arch = "aarch64")]
const MK_T: usize = 4;

/// Exact i32 dots of rows `r..r+4` (one native row group) against tokens
/// `t0..t0+4`, over all `k_tiles`.  Returns `[row][token]`.
///
/// # Safety
/// `FEAT_DotProd`; `r % 32 + 4 <= 32`; the native buffer holds row `r+3`;
/// `q` holds tokens `t0..t0+4` of `cols` bytes each.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
unsafe fn mk4x4(
    w: &[i8],
    q: &[i8],
    cols: usize,
    k_tiles: usize,
    r: usize,
    t0: usize,
) -> [[i32; MK_T]; MK_R] {
    use core::arch::aarch64::{int32x4_t, vaddvq_s32, vdupq_n_s32, vld1q_s8};
    let z = vdupq_n_s32(0);
    let mut acc: [[int32x4_t; MK_T]; MK_R] = [[z; MK_T]; MK_R];
    let qb = q.as_ptr().add(t0 * cols);
    for kt in 0..k_tiles {
        // Rows of one group are 32 bytes apart inside a (32x32) tile.
        let wp = w.as_ptr().add(tile_index(r, kt * K_TILE, cols));
        let qk = qb.add(kt * K_TILE);
        for half in 0..2 {
            let o = half * 16;
            let w0 = vld1q_s8(wp.add(o));
            let w1 = vld1q_s8(wp.add(K_TILE + o));
            let w2 = vld1q_s8(wp.add(2 * K_TILE + o));
            let w3 = vld1q_s8(wp.add(3 * K_TILE + o));
            let a0 = vld1q_s8(qk.add(o));
            let a1 = vld1q_s8(qk.add(cols + o));
            let a2 = vld1q_s8(qk.add(2 * cols + o));
            let a3 = vld1q_s8(qk.add(3 * cols + o));
            let ws = [w0, w1, w2, w3];
            let as_ = [a0, a1, a2, a3];
            for i in 0..MK_R {
                for j in 0..MK_T {
                    acc[i][j] = sdot(acc[i][j], ws[i], as_[j]);
                }
            }
        }
    }
    let mut out = [[0i32; MK_T]; MK_R];
    for i in 0..MK_R {
        for j in 0..MK_T {
            out[i][j] = vaddvq_s32(acc[i][j]);
        }
    }
    out
}

/// The original one-row kernel for row `ri` (tile-relative), tokens
/// `c0+t_from..c0+t_to`.
///
/// # Safety
/// `FEAT_DotProd`; `shape_ok` held; `ri < row_count`; `c0 + t_to <= m`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
#[allow(clippy::too_many_arguments)]
unsafe fn row_tokens(
    w: &[i8],
    s: &GemmShape,
    q: &[i8],
    a_scale: &[f32],
    w_scale: &[f32],
    out: &mut [f32],
    ri: usize,
    c0: usize,
    t_from: usize,
    t_to: usize,
) {
    use core::arch::aarch64::{vaddvq_s32, vdupq_n_s32, vld1q_s8};
    let k_tiles = s.cols / K_TILE;
    let r = s.row_start + ri;
    let mut acc = [0i32; CHUNK_M];
    for kt in 0..k_tiles {
        // Safety: shape_ok bounded the native buffer by
        // native_weight_len(rows_total, cols) and r < rows_total,
        // so the 32-byte K-tile at tile_index is readable; q rows
        // are bounded by `q.len() >= m*cols` with c0+t < m and
        // kt*32+32 <= cols.  Register-only NEON.
        unsafe {
            let wp = w.as_ptr().add(tile_index(r, kt * K_TILE, s.cols));
            let w_lo = vld1q_s8(wp);
            let w_hi = vld1q_s8(wp.add(16));
            for t in t_from..t_to {
                let qp = q.as_ptr().add((c0 + t) * s.cols + kt * K_TILE);
                let mut v = vdupq_n_s32(0);
                v = sdot(v, w_lo, vld1q_s8(qp));
                v = sdot(v, w_hi, vld1q_s8(qp.add(16)));
                acc[t] += vaddvq_s32(v);
            }
        }
    }
    for t in t_from..t_to {
        out[(c0 + t) * s.out_stride + s.out_col0 + ri] =
            (acc[t] as f32 * a_scale[c0 + t]) * w_scale[r];
    }
}
