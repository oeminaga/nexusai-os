//! Attention SIMD leaves and the GQA group-fused KV-streaming kernels.
//!
//! Kept as a leaf module (no kernel imports) so host tests can
//! `#[path]`-mount it and drive the fused kernels against a per-head
//! reference for EXACT f32 bit-identity — the project gates model output on
//! the golden CRC (`llm verify`), so any attention rework must prove the
//! numerics did not move.
//!
//! Board context (Orange Pi 5B, 2026-10-02, Qwen2.5-1.5B: 28 layers,
//! dim=1536, 12 Q heads, 2 KV heads → `kv_mul=6`, `head_size=128`, f32
//! head-contiguous KV): at ctx=1587 decode cost 402 ms/token of which
//! attention was ~124 ms (ascore ~49 ms, aaxpy ~71 ms) — ~92 ns per 128-wide
//! f32 NEON dot, exactly the Cortex-A55 load-port floor.  The per-head
//! kernel re-streamed each KV head's rows `kv_mul=6`× per layer (once per
//! grouped Q head): ~546 MB/token of DRAM traffic instead of the unique
//! ~91 MB.  Rows exceed L2, so every re-read is real DRAM traffic.  The
//! fused kernels below iterate `kv_head` outer / position middle / group
//! Q-heads inner so each K row (and each V row) is loaded ONCE per group.
//!
//! Board context (Orange Pi 5B, 2026-10-03, same geometry, ctx=1587,
//! parallel pool engaged, a55:1416/a76:1800 MHz): with the KV streaming
//! fixed, attention wall was still 105 ms/token — aaxpy 77 ms, ascore
//! 42 ms (phases overlap in the pool).  The remaining cost was not DRAM
//! but the per-position out-row/q-row memory round-trips: the fused axpy
//! LOADED, FMA'd and STORED each head's 128-float out row at every
//! position (1587×12×28 ≈ 533k out-of-register `axpy_f32_neon` calls per
//! token, each a 512 B load + 512 B store of the SAME accumulator, with a
//! store→load forwarding dependency chaining one position to the next),
//! and the fused scores re-loaded the 512 B premultiplied q row inside
//! every per-position dot (~533k redundant 512 B L1 reads per token).
//! The kernels below are therefore restructured AGAIN: positions are
//! processed in `ATTN_REG_POS_TILE` tiles; within a tile each group head is
//! visited with its working set register-resident — the axpy holds the
//! out row in NEON accumulators (64-float chunks = 16 q-regs) across the
//! position loop and stores ONCE per chunk, and the score kernel hoists
//! the head's q into registers ONCE per tile before the position loop.
//! The tile bounds the re-streamed K/V slice to 32 KB (L1-resident on
//! both A55 and A76), so per-head revisits inside a tile hit cache.
//!
//! Bit-identity argument: fusing across heads, tiling positions and
//! keeping accumulators in registers changes only the LOAD/STORE pattern,
//! never the arithmetic.  Each head keeps its own accumulator set and
//! sees exactly the `dot_f32_neon` vfmaq sequence (4 chains over 16-lane
//! blocks in ascending block order, same pairwise `vaddq`/`vaddvq`
//! reduction, same scalar tail) and the `axpy_f32_neon` per-element FMA
//! sequence in ascending position order (per element d the update chain
//! is independent — no cross-element reduction — so chunking the row into
//! register-sized pieces cannot reorder any element's FMAs, and an f32
//! store→reload at a tile boundary is bit-exact).  The weight == 0.0
//! per-position skip is preserved verbatim (masked SWA positions
//! contribute nothing, including the NaN×0.0 corner).  IEEE FMA is
//! deterministic, so per-head results are bit-identical to the unfused
//! per-head kernel.

#![allow(dead_code)]

/// Maximum Q heads fused per chunk inside the group kernels.  Sized so the
/// per-head NEON accumulator sets (4 × `float32x4_t` per head) plus the
/// streamed K/V row registers fit the 32-entry NEON register file with
/// margin: 8 heads × 4 chains = 32 accumulators is the hard ceiling, and
/// the compiler spills a couple under register pressure without correctness
/// impact.  Groups larger than this (no current arch exceeds `kv_mul=8`) are
/// processed in chunks — still `kv_mul/8`× fewer KV re-reads than per-head.
pub const ATTN_FUSED_MAX_GROUP: usize = 8;

/// Position-tile size for the register-resident kernels below
/// (2026-10-03).  Both kernels iterate tiles outer / group heads middle /
/// tile positions inner, so a head's accumulator set (axpy) or q row
/// (scores) stays in NEON registers across the position loop while the
/// K/V slice re-streamed per head is bounded to
/// `ATTN_REG_POS_TILE` × `head_size` × 4 B = 32 KB at `head_size=128` —
/// L1D-resident on both Cortex-A55 (32 KB) and A76 (64 KB), so the
/// per-head revisits inside a tile never reach DRAM.  Tiling does not
/// reorder any per-(head, element) or per-(head, position) arithmetic
/// (see module header), so it is bit-identity-neutral.
const ATTN_REG_POS_TILE: usize = 64;

/// Q-register blocks hoisted per head in the score kernel: 8 blocks ×
/// 16 lanes = 128 floats = the full 32-entry NEON register file, i.e. the
/// whole q row of every shipping geometry (`head_size` 64/128) is
/// register-resident.  LLVM spills the few registers that do not fit
/// alongside the 4 accumulator chains and the streamed K block; the spill
/// slots are written once per (tile, head) and re-read from L1 — still
/// ~4× less per-position load traffic than re-loading the whole q row.
/// Larger `head_size` streams the blocks past 128 from memory per position,
/// continuing the same chains (bit-identical to `dot_f32_neon`).
const ATTN_QREG_BLOCKS: usize = 8;

/// Minimum positions per parallel score tile (2026-10-03).  The score
/// phase is position-tiled across the worker pool so the GQA dispatch
/// fills all participants (2 KV groups × 2 tiles = 4 tasks for
/// Qwen2.5-1.5B instead of 2).  Tiles smaller than this would amortise
/// the ~2-5 µs dispatch overhead poorly and undercut the
/// `ATTN_REG_POS_TILE=64` register-resident K-row reuse inside each tile;
/// 128 keeps every tile at least two register tiles deep.
pub const ATTN_SCORE_PARALLEL_MIN_TILE: usize = 128;

/// How many position tiles to split one KV-head group's score range
/// `[lower, pos]` into for the parallel dispatch, given the pool's
/// participant count (workers + primary), the layer's KV-head count and
/// the position count `npos = pos + 1 - lower`.  Pure policy function —
/// shared by `llm_engine`'s dispatch and the host bit-identity tests so
/// the partition under test IS the shipped partition.
///
/// Result is ≥ 1 (1 = untiled) and ≤ npos / `ATTN_SCORE_PARALLEL_MIN_TILE`
/// clamped, so every tile that exists is non-empty and ≥ the minimum.
pub fn attn_score_tile_count(participants: usize, kv_heads: usize, npos: usize) -> usize {
    let by_pool = (participants.max(1) / kv_heads.max(1)).max(1);
    let by_work = npos / ATTN_SCORE_PARALLEL_MIN_TILE;
    by_pool.min(by_work).max(1)
}

/// Absolute-within-range bounds `[lo, hi)` of score tile `tile` when
/// `npos` positions are split into `n_tiles` contiguous chunks (first
/// `npos % n_tiles` tiles get one extra position).  Add the group's
/// `lower` for cache-absolute positions.
///
/// Bit-identity: `att[h][t] = dot(q_h, k_t)` depends only on (h, t) — a
/// tile computes each of its dots entirely, in the register-resident
/// chain order of `attn_group_scores_fused` — so ANY contiguous partition
/// of the position range yields bit-identical att rows; tiles also touch
/// disjoint `att[h][lo..hi)` slices and disjoint K rows (each K row is
/// read by exactly ONE tile → position-tiling adds zero K re-reads).
pub fn attn_score_tile_range(npos: usize, n_tiles: usize, tile: usize) -> (usize, usize) {
    let n_tiles = n_tiles.max(1);
    let base = npos / n_tiles;
    let rem = npos % n_tiles;
    let lo = tile * base + tile.min(rem);
    let hi = lo + base + usize::from(tile < rem);
    (lo, hi)
}

/// SIMD dot product: sum(a[i] * b[i]).  Used for attention scores.
/// On aarch64 uses 4 parallel NEON FMA accumulators; scalar elsewhere.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: LLM inference hot path (attention kernels).
#[allow(clippy::inline_always)]
#[inline(always)]
pub(crate) fn dot_f32_neon(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    #[cfg(target_arch = "aarch64")]
    // Safety: NEON baseline on aarch64; loads stay within a/b (n = min above); register-only FMA.
    unsafe {
        use core::arch::aarch64::{vaddq_f32, vaddvq_f32, vdupq_n_f32, vfmaq_f32, vld1q_f32};
        let simd_n = n / 16 * 16;
        let ap = a.as_ptr();
        let bp = b.as_ptr();
        let mut acc0 = vdupq_n_f32(0.0);
        let mut acc1 = vdupq_n_f32(0.0);
        let mut acc2 = vdupq_n_f32(0.0);
        let mut acc3 = vdupq_n_f32(0.0);
        let mut i = 0usize;
        while i < simd_n {
            acc0 = vfmaq_f32(acc0, vld1q_f32(ap.add(i)), vld1q_f32(bp.add(i)));
            acc1 = vfmaq_f32(acc1, vld1q_f32(ap.add(i + 4)), vld1q_f32(bp.add(i + 4)));
            acc2 = vfmaq_f32(acc2, vld1q_f32(ap.add(i + 8)), vld1q_f32(bp.add(i + 8)));
            acc3 = vfmaq_f32(acc3, vld1q_f32(ap.add(i + 12)), vld1q_f32(bp.add(i + 12)));
            i += 16;
        }
        let mut s = vaddvq_f32(vaddq_f32(vaddq_f32(acc0, acc1), vaddq_f32(acc2, acc3)));
        for i in simd_n..n {
            s += *ap.add(i) * *bp.add(i);
        }
        s
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut s = 0.0f32;
        for i in 0..n {
            s += a[i] * b[i];
        }
        s
    }
}

/// SIMD AXPY: out[i] += alpha * x[i].  Used for attention weighted-value accumulation.
/// On aarch64 uses 4 parallel NEON FMA accumulators; scalar elsewhere.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: LLM inference hot path (attention kernels).
#[allow(clippy::inline_always)]
#[inline(always)]
pub(crate) fn axpy_f32_neon(out: &mut [f32], x: &[f32], alpha: f32) {
    let n = out.len().min(x.len());
    #[cfg(target_arch = "aarch64")]
    // Safety: NEON baseline on aarch64; loads/stores stay within out/x (n = min above).
    unsafe {
        use core::arch::aarch64::{vdupq_n_f32, vfmaq_f32, vld1q_f32, vst1q_f32};
        let simd_n = n / 16 * 16;
        let xp = x.as_ptr();
        let op = out.as_mut_ptr();
        let va = vdupq_n_f32(alpha);
        let mut i = 0usize;
        while i < simd_n {
            vst1q_f32(
                op.add(i),
                vfmaq_f32(vld1q_f32(op.add(i)), va, vld1q_f32(xp.add(i))),
            );
            vst1q_f32(
                op.add(i + 4),
                vfmaq_f32(vld1q_f32(op.add(i + 4)), va, vld1q_f32(xp.add(i + 4))),
            );
            vst1q_f32(
                op.add(i + 8),
                vfmaq_f32(vld1q_f32(op.add(i + 8)), va, vld1q_f32(xp.add(i + 8))),
            );
            vst1q_f32(
                op.add(i + 12),
                vfmaq_f32(vld1q_f32(op.add(i + 12)), va, vld1q_f32(xp.add(i + 12))),
            );
            i += 16;
        }
        for i in simd_n..n {
            *op.add(i) += alpha * *xp.add(i);
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    for i in 0..n {
        out[i] += alpha * x[i];
    }
}

/// GQA-fused attention scores for one KV-head group chunk, with the
/// premultiplied q register-hoisted (2026-10-03).
///
/// `qs[h]` is the att_scale-premultiplied q row of group head `h`
/// (`head_size` elements); `att[h]` is that head's score row, written at
/// positions `lower..=pos`.  `key_rows` is the K rows for this KV head
/// starting at position `lower`, i.e. `&key_cache[kv_base + lower*head_size..]`.
///
/// Positions are tiled (`ATTN_REG_POS_TILE`); within a tile each head's q
/// row (up to 128 floats) is loaded ONCE into NEON registers before the
/// position loop instead of being re-loaded inside every dot — the
/// 2026-10-03 board profile showed the per-position q re-read costing
/// ~42 ms/token of ascore at ctx=1587.  The tile's K slice (≤32 KB) is
/// re-streamed per head from L1.
///
/// Per (head, position) the accumulation is bit-identical to
/// `dot_f32_neon(qs[h], key_row)`: the same 4 accumulator chains over
/// 16-lane blocks in ascending block order (blocks past the 128-float
/// register window stream from memory into the SAME chains), the same
/// operand order `vfmaq(acc, q, k)`, the same pairwise reduction, the
/// same scalar tail.  att[h][t] depends only on (`q_h`, `k_t`) — no
/// cross-position state — so tiling/head-reordering cannot move a bit.
/// `qs.len()` must be ≤ `ATTN_FUSED_MAX_GROUP` (caller chunks).
// needless_range_loop: the constant-trip index loops are deliberate —
// compile-time-constant indices are what keeps the q/acc NEON arrays in
// registers instead of a stack array (see ATTN_QREG_BLOCKS).
#[allow(clippy::needless_range_loop)]
pub fn attn_group_scores_fused(
    qs: &[&[f32]],
    key_rows: &[f32],
    head_size: usize,
    lower: usize,
    pos: usize,
    att: &mut [&mut [f32]],
) {
    debug_assert_eq!(qs.len(), att.len());
    debug_assert!(qs.len() <= ATTN_FUSED_MAX_GROUP);
    debug_assert!(key_rows.len() >= (pos + 1 - lower) * head_size);
    #[cfg(target_arch = "aarch64")]
    // Safety: debug-asserted geometry above (qs/att group <= ATTN_FUSED_MAX_GROUP, key_rows sized); NEON baseline on aarch64.
    unsafe {
        use core::arch::aarch64::{vaddq_f32, vaddvq_f32, vdupq_n_f32, vfmaq_f32, vld1q_f32};
        let simd_n = head_size / 16 * 16;
        let npos = pos + 1 - lower;
        // 16-lane blocks held in registers per head (≤ ATTN_QREG_BLOCKS).
        let res_blocks = (simd_n / 16).min(ATTN_QREG_BLOCKS);
        let mut tile0 = 0usize;
        while tile0 < npos {
            let tile1 = (tile0 + ATTN_REG_POS_TILE).min(npos);
            for (h, q) in qs.iter().enumerate() {
                let qp = q.as_ptr();
                // Hoist this head's premultiplied q once per tile.  The
                // constant-trip guarded loops keep every index compile-time
                // constant so LLVM allocates q-registers, not a stack array.
                let mut qreg = [vdupq_n_f32(0.0); ATTN_QREG_BLOCKS * 4];
                for r in 0..ATTN_QREG_BLOCKS * 4 {
                    if r >= res_blocks * 4 {
                        break;
                    }
                    qreg[r] = vld1q_f32(qp.add(4 * r));
                }
                for ti in tile0..tile1 {
                    let kp = key_rows.as_ptr().add(ti * head_size);
                    // acc{c} plays the role of dot_f32_neon's acc{c}.
                    let mut acc0 = vdupq_n_f32(0.0);
                    let mut acc1 = vdupq_n_f32(0.0);
                    let mut acc2 = vdupq_n_f32(0.0);
                    let mut acc3 = vdupq_n_f32(0.0);
                    for b in 0..ATTN_QREG_BLOCKS {
                        if b >= res_blocks {
                            break;
                        }
                        let i = b * 16;
                        acc0 = vfmaq_f32(acc0, qreg[4 * b], vld1q_f32(kp.add(i)));
                        acc1 = vfmaq_f32(acc1, qreg[4 * b + 1], vld1q_f32(kp.add(i + 4)));
                        acc2 = vfmaq_f32(acc2, qreg[4 * b + 2], vld1q_f32(kp.add(i + 8)));
                        acc3 = vfmaq_f32(acc3, qreg[4 * b + 3], vld1q_f32(kp.add(i + 12)));
                    }
                    // head_size > 128: stream the remaining blocks from
                    // memory per position, continuing the same 4 chains in
                    // ascending block order — the exact sequence
                    // dot_f32_neon would run.
                    let mut i = res_blocks * 16;
                    while i < simd_n {
                        acc0 = vfmaq_f32(acc0, vld1q_f32(qp.add(i)), vld1q_f32(kp.add(i)));
                        acc1 = vfmaq_f32(acc1, vld1q_f32(qp.add(i + 4)), vld1q_f32(kp.add(i + 4)));
                        acc2 = vfmaq_f32(acc2, vld1q_f32(qp.add(i + 8)), vld1q_f32(kp.add(i + 8)));
                        acc3 =
                            vfmaq_f32(acc3, vld1q_f32(qp.add(i + 12)), vld1q_f32(kp.add(i + 12)));
                        i += 16;
                    }
                    let mut s = vaddvq_f32(vaddq_f32(vaddq_f32(acc0, acc1), vaddq_f32(acc2, acc3)));
                    // Scalar tail identical to dot_f32_neon's (plain
                    // mul+add, ascending j, AFTER the vector reduction).
                    for j in simd_n..head_size {
                        s += *qp.add(j) * *kp.add(j);
                    }
                    att[h][lower + ti] = s;
                }
            }
            tile0 = tile1;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        for t in lower..=pos {
            let key = &key_rows[(t - lower) * head_size..(t - lower + 1) * head_size];
            for (h, q) in qs.iter().enumerate() {
                // Scalar fallback mirrors dot_f32_neon's non-aarch64 path.
                let mut s = 0.0f32;
                for i in 0..head_size {
                    s += q[i] * key[i];
                }
                att[h][t] = s;
            }
        }
    }
}

/// GQA-fused attention weighted-value accumulation for one KV-head group
/// chunk, with the out row register-resident (2026-10-03).
///
/// `weights[h]` is the post-softmax score row of group head `h`;
/// `outs[h]` is that head's output row (`head_size` elements, pre-zeroed).
/// `value_rows` is the V rows for this KV head starting at position
/// `lower`.  Positions with weight == 0.0 are skipped per head (same
/// early-out as the per-head kernel — masked SWA positions are exactly 0).
///
/// Positions are tiled (`ATTN_REG_POS_TILE`); within a tile each head's out
/// row is processed in 64-float chunks held in 16 NEON accumulator
/// registers across the position loop — loaded once per (tile, head,
/// chunk), FMA'd per position, stored ONCE at the end.  This removes the
/// 2026-10-03 board-profiled 77 ms/token aaxpy cost: the previous kernel
/// load+FMA+stored every head's 128-float out row at EVERY position
/// (~533k 512 B round-trips of the same accumulator per token at
/// ctx=1587, with a store→load forwarding chain serialising positions).
/// A partial tail chunk (`head_size` % 64 ≠ 0 — never hit by the shipping
/// 64/128 geometries) keeps the in-memory per-position update for its
/// ≤63 lanes.
///
/// Per (head, element) the update sequence is bit-identical to
/// ascending-t `axpy_f32_neon(out_h, v_row, w)` calls: positions ascend
/// (tiles ascend and positions ascend within a tile), each element update
/// is the same `vfmaq(acc, w, v)` with the same operand order, an
/// element's chain is independent of every other element (no reduction),
/// so chunking cannot reorder it, and an f32 store→reload at a tile
/// boundary is bit-exact.  The scalar tail keeps the plain mul+add of
/// `axpy_f32_neon`.  `outs.len()` must be ≤ `ATTN_FUSED_MAX_GROUP`
/// (caller chunks).
// needless_range_loop: see attn_group_scores_fused — constant indices are
// the register-allocation idiom for the NEON accumulator arrays.
#[allow(clippy::needless_range_loop)]
pub fn attn_group_axpy_fused(
    value_rows: &[f32],
    head_size: usize,
    lower: usize,
    pos: usize,
    weights: &[&[f32]],
    outs: &mut [&mut [f32]],
) {
    debug_assert_eq!(outs.len(), weights.len());
    debug_assert!(outs.len() <= ATTN_FUSED_MAX_GROUP);
    debug_assert!(value_rows.len() >= (pos + 1 - lower) * head_size);
    #[cfg(target_arch = "aarch64")]
    // Safety: debug-asserted geometry above (outs/weights group, value_rows sized); NEON baseline on aarch64.
    unsafe {
        use core::arch::aarch64::{vdupq_n_f32, vfmaq_f32, vld1q_f32, vst1q_f32};
        let simd_n = head_size / 16 * 16;
        let npos = pos + 1 - lower;
        let mut tile0 = 0usize;
        while tile0 < npos {
            let tile1 = (tile0 + ATTN_REG_POS_TILE).min(npos);
            for (h, out) in outs.iter_mut().enumerate() {
                let wrow = weights[h];
                let op = out.as_mut_ptr();
                // Full 64-float chunks: 16 q-reg accumulators each, so the
                // FMA loop below runs spill-free (16 acc + 4 streamed V
                // block regs + 1 broadcast weight ≤ 32).
                let mut c0 = 0usize;
                while c0 + 64 <= head_size {
                    let mut acc = [vdupq_n_f32(0.0); 16];
                    for r in 0..16 {
                        acc[r] = vld1q_f32(op.add(c0 + 4 * r));
                    }
                    for ti in tile0..tile1 {
                        let w = wrow[lower + ti];
                        if w == 0.0 {
                            continue;
                        }
                        let vw = vdupq_n_f32(w);
                        let vp = value_rows.as_ptr().add(ti * head_size + c0);
                        for b in 0..4usize {
                            let i = b * 16;
                            acc[4 * b] = vfmaq_f32(acc[4 * b], vw, vld1q_f32(vp.add(i)));
                            acc[4 * b + 1] =
                                vfmaq_f32(acc[4 * b + 1], vw, vld1q_f32(vp.add(i + 4)));
                            acc[4 * b + 2] =
                                vfmaq_f32(acc[4 * b + 2], vw, vld1q_f32(vp.add(i + 8)));
                            acc[4 * b + 3] =
                                vfmaq_f32(acc[4 * b + 3], vw, vld1q_f32(vp.add(i + 12)));
                        }
                    }
                    for r in 0..16 {
                        vst1q_f32(op.add(c0 + 4 * r), acc[r]);
                    }
                    c0 += 64;
                }
                // Partial tail chunk (head_size % 64 != 0): in-memory
                // per-position update, identical to the pre-2026-10-03
                // kernel — same vfmaq operand order, same scalar tail.
                if c0 < head_size {
                    for ti in tile0..tile1 {
                        let w = wrow[lower + ti];
                        if w == 0.0 {
                            continue;
                        }
                        let vw = vdupq_n_f32(w);
                        let vp = value_rows.as_ptr().add(ti * head_size);
                        let mut i = c0;
                        while i < simd_n {
                            vst1q_f32(
                                op.add(i),
                                vfmaq_f32(vld1q_f32(op.add(i)), vw, vld1q_f32(vp.add(i))),
                            );
                            vst1q_f32(
                                op.add(i + 4),
                                vfmaq_f32(vld1q_f32(op.add(i + 4)), vw, vld1q_f32(vp.add(i + 4))),
                            );
                            vst1q_f32(
                                op.add(i + 8),
                                vfmaq_f32(vld1q_f32(op.add(i + 8)), vw, vld1q_f32(vp.add(i + 8))),
                            );
                            vst1q_f32(
                                op.add(i + 12),
                                vfmaq_f32(vld1q_f32(op.add(i + 12)), vw, vld1q_f32(vp.add(i + 12))),
                            );
                            i += 16;
                        }
                        for j in simd_n.max(c0)..head_size {
                            *op.add(j) += w * *vp.add(j);
                        }
                    }
                }
            }
            tile0 = tile1;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        for t in lower..=pos {
            let value = &value_rows[(t - lower) * head_size..(t - lower + 1) * head_size];
            for (h, out) in outs.iter_mut().enumerate() {
                let w = weights[h][t];
                if w == 0.0 {
                    continue;
                }
                for i in 0..head_size {
                    out[i] += w * value[i];
                }
            }
        }
    }
}
