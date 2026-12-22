//! Q2S — 2-bit superblock weight format for `MoE` expert stacks (2026-11-07).
//!
//! Pure leaf: layout math + scalar reference decode + scalar matvec,
//! host-testable via `#[path]` mount.  Wire layout, quantizer and rationale
//! live in `tools/pack_llm_v2.py` (the Q2S block comment); this module is the
//! kernel-side decode contract, bit-exact with the packer:
//!
//!   superblock = 256 values / 78 bytes:
//!     [0..64)   2-bit codes, sub-block-contiguous (s: bytes s*8..s*8+8,
//!               4 values per byte, LSB-first)
//!     [64..68)  4-bit sub-scales sc[0..8] (sub-block s: byte s/2, low nibble
//!               when s is even)
//!     [68..72)  4-bit sub-block min offsets mn[0..8] (same nibble packing)
//!     [72..74)  f16 d     (code scale)
//!     [74..76)  f16 dmin  (min-offset scale)
//!     [76..78)  f16 m     (superblock min)
//!
//!   w = d * sc[s] * code + m + dmin * mn[s]        (all f32)
//!
//! Per-sub-block min offsets are load-bearing: a superblock-wide min
//! quantizes top-side sub-blocks against the whole superblock range
//! (0.47 `rel_rms` on N(0,1) — unusable).  With min offsets and the
//! packer's least-squares delta refit the format sits at the 2-bit
//! scalar-quantization floor (~0.36 `rel_rms`; Max-Lloyd ≈ 0.34).

extern crate alloc;

/// Values per superblock.
pub const Q2S_SUPERBLOCK: usize = 256;
/// Sub-blocks per superblock (32 values each).
pub const Q2S_SUBBLOCKS: usize = 8;
/// Wire bytes per superblock.
pub const Q2S_SUPERBLOCK_BYTES: usize = 78;

/// Row byte count for a `cols`-wide tensor, or `None` when the width is not
/// a whole number of superblocks (the packer rejects those; so do we).
pub fn row_bytes(cols: usize) -> Option<usize> {
    if cols == 0 || !cols.is_multiple_of(Q2S_SUPERBLOCK) {
        return None;
    }
    Some(cols / Q2S_SUPERBLOCK * Q2S_SUPERBLOCK_BYTES)
}

/// FP16 → FP32 (IEEE 754 binary16 → binary32).  Copied from
/// `llm_gguf_pack::f16_to_f32` (do NOT import — leaf rule: this module must
/// stay mountable without the engine).
fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from((bits >> 15) & 0x1);
    let exp = u32::from((bits >> 10) & 0x1F);
    let mant = u32::from(bits & 0x3FF);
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

#[inline]
fn nibble(byte: u8, index: usize) -> u32 {
    // Even sub-block index → low nibble.
    u32::from((byte >> ((index & 1) * 4)) & 0xF)
}

/// Scalar reference decode of one Q2S row into `out` (len `cols`).
/// `row` must be exactly `row_bytes(cols)` long.  Returns false on any
/// shape violation rather than decoding garbage.
pub fn dequant_row(row: &[u8], cols: usize, out: &mut [f32]) -> bool {
    let Some(rb) = row_bytes(cols) else {
        return false;
    };
    if row.len() != rb || out.len() != cols {
        return false;
    }
    for sb in 0..cols / Q2S_SUPERBLOCK {
        let base =
            &row[sb * Q2S_SUPERBLOCK_BYTES..sb * Q2S_SUPERBLOCK_BYTES + Q2S_SUPERBLOCK_BYTES];
        let d = f16_to_f32(u16::from_le_bytes([base[72], base[73]]));
        let dmin = f16_to_f32(u16::from_le_bytes([base[74], base[75]]));
        let m = f16_to_f32(u16::from_le_bytes([base[76], base[77]]));
        for s in 0..Q2S_SUBBLOCKS {
            let sc = nibble(base[64 + s / 2], s) as f32;
            let mn = nibble(base[68 + s / 2], s) as f32;
            let offset = m + dmin * mn;
            let scale = d * sc;
            let codes = &base[s * 8..s * 8 + 8];
            for j in 0..32 {
                let code = f32::from((codes[j / 4] >> ((j % 4) * 2)) & 3);
                out[sb * Q2S_SUPERBLOCK + s * 32 + j] = scale * code + offset;
            }
        }
    }
    true
}

/// Scalar reference matvec: `out[r] = dot(row_r, x)` for `row_count` rows
/// starting at `row_start` inside a tensor whose rows live at
/// `data[row * row_bytes(cols) ..]`.  Same decode arithmetic as
/// `dequant_row` (the NEON kernel must match this, not the reverse).
pub fn matvec_rows(
    data: &[u8],
    cols: usize,
    row_start: usize,
    row_count: usize,
    x: &[f32],
    out: &mut [f32],
) -> bool {
    let Some(rb) = row_bytes(cols) else {
        return false;
    };
    if x.len() != cols || out.len() < row_count {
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
    for r in 0..row_count {
        let row = &data[(row_start + r) * rb..(row_start + r) * rb + rb];
        let mut acc = 0.0f32;
        for sb in 0..cols / Q2S_SUPERBLOCK {
            let base =
                &row[sb * Q2S_SUPERBLOCK_BYTES..sb * Q2S_SUPERBLOCK_BYTES + Q2S_SUPERBLOCK_BYTES];
            let d = f16_to_f32(u16::from_le_bytes([base[72], base[73]]));
            let dmin = f16_to_f32(u16::from_le_bytes([base[74], base[75]]));
            let m = f16_to_f32(u16::from_le_bytes([base[76], base[77]]));
            let xs = &x[sb * Q2S_SUPERBLOCK..sb * Q2S_SUPERBLOCK + Q2S_SUPERBLOCK];
            // Per-element decode+FMA — bit-consistent with `dequant_row`
            // (the factored d·Σsc·dot form rounds differently; the NEON
            // kernel must match THIS order).
            for s in 0..Q2S_SUBBLOCKS {
                let scale = d * nibble(base[64 + s / 2], s) as f32;
                let offset = m + dmin * nibble(base[68 + s / 2], s) as f32;
                let codes = &base[s * 8..s * 8 + 8];
                let sub = &xs[s * 32..s * 32 + 32];
                for j in 0..32 {
                    let code = f32::from((codes[j / 4] >> ((j % 4) * 2)) & 3);
                    acc += (scale * code + offset) * sub[j];
                }
            }
        }
        out[r] = acc;
    }
    true
}

// ── NEON fast path (Phase 2, 2026-11-08) ────────────────────────────────────
//
// One Q2S sub-block is 8 bytes = 32 two-bit codes, value j at byte j/4, bits
// (j%4)*2.  Decoding four k-groups (k = j%4) as u8x8 and pairing them with a
// `vld4q_f32` DEINTERLEAVE of x (x_k[b] = x[4b+k] — exactly the code order)
// turns the whole decode into shift/mask + widening converts, then two FMAs.
//
// NUMERICS: NOT bit-exact with the scalar reference — `vfmaq_f32` fuses
// scale*code+offset (one rounding vs two) and the four k-group accumulator
// chains reorder the sum.  Same relationship as `dot_q4_row_neon` vs its
// scalar path: run-to-run deterministic, tolerance-pinned in host tests.

/// NEON dot of one Q2S row with `x` (both len `cols`).  Returns None on
/// shape violations.  Caller must be on aarch64 with FP/SIMD enabled
/// (baseline in the kernel; host aarch64 tests exercise it natively).
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
pub unsafe fn dot_row_neon(row: &[u8], cols: usize, x: &[f32]) -> Option<f32> {
    use core::arch::aarch64::{
        vaddq_f32, vaddvq_f32, vand_u8, vcvtq_f32_u32, vdup_n_u8, vdupq_n_f32, vfmaq_f32,
        vget_high_u16, vget_low_u16, vld1_u8, vld4q_f32, vmovl_u16, vmovl_u8, vshr_n_u8,
    };
    let rb = row_bytes(cols)?;
    if row.len() != rb || x.len() != cols {
        return None;
    }
    let mut acc0 = vdupq_n_f32(0.0);
    let mut acc1 = vdupq_n_f32(0.0);
    let mut acc2 = vdupq_n_f32(0.0);
    let mut acc3 = vdupq_n_f32(0.0);
    let mask3 = vdup_n_u8(3);
    for sb in 0..cols / Q2S_SUPERBLOCK {
        let base =
            &row[sb * Q2S_SUPERBLOCK_BYTES..sb * Q2S_SUPERBLOCK_BYTES + Q2S_SUPERBLOCK_BYTES];
        let d = f16_to_f32(u16::from_le_bytes([base[72], base[73]]));
        let dmin = f16_to_f32(u16::from_le_bytes([base[74], base[75]]));
        let m = f16_to_f32(u16::from_le_bytes([base[76], base[77]]));
        let xs = x[sb * Q2S_SUPERBLOCK..].as_ptr();
        for s in 0..Q2S_SUBBLOCKS {
            let scale = d * nibble(base[64 + s / 2], s) as f32;
            let offset = m + dmin * nibble(base[68 + s / 2], s) as f32;
            let vscale = vdupq_n_f32(scale);
            let voff = vdupq_n_f32(offset);
            // Safety: sub-block codes live at base[s*8..s*8+8] (in-bounds by
            // the row-length check); x has 32 values per sub-block.
            let codes = vld1_u8(base[s * 8..s * 8 + 8].as_ptr());
            // k-group extraction: g_k[b] = code of value 4b+k.
            let g0 = vand_u8(codes, mask3);
            let g1 = vand_u8(vshr_n_u8::<2>(codes), mask3);
            let g2 = vand_u8(vshr_n_u8::<4>(codes), mask3);
            // g3 = codes >> 6: keep as u8 (values 0..3 already).
            let g3 = vshr_n_u8::<6>(codes);
            let groups = [g0, g1, g2, g3];
            // x deinterleaved by 4: two vld4 loads cover 32 f32.
            let xt0 = vld4q_f32(xs.add(s * 32));
            let xt1 = vld4q_f32(xs.add(s * 32 + 16));
            let xq = [xt0, xt1];
            for (k, g) in groups.iter().enumerate() {
                // Widen u8x8 → u32x4×2 → f32x4×2 (codes are 0..3).
                let w16 = vmovl_u8(*g);
                let lo32 = vcvtq_f32_u32(vmovl_u16(vget_low_u16(w16)));
                let hi32 = vcvtq_f32_u32(vmovl_u16(vget_high_u16(w16)));
                for (half, cf) in [(0usize, lo32), (1usize, hi32)] {
                    // w = scale*code + offset (fused), acc += w * x (fused).
                    let wv = vfmaq_f32(voff, vscale, cf);
                    let xv = if k % 4 == 0 {
                        xq[half].0
                    } else if k % 4 == 1 {
                        xq[half].1
                    } else if k % 4 == 2 {
                        xq[half].2
                    } else {
                        xq[half].3
                    };
                    // One accumulator per k-group keeps the chain depth at 1.
                    match k {
                        0 => acc0 = vfmaq_f32(acc0, wv, xv),
                        1 => acc1 = vfmaq_f32(acc1, wv, xv),
                        2 => acc2 = vfmaq_f32(acc2, wv, xv),
                        _ => acc3 = vfmaq_f32(acc3, wv, xv),
                    }
                }
            }
        }
    }
    Some(vaddvq_f32(vaddq_f32(
        vaddq_f32(acc0, acc1),
        vaddq_f32(acc2, acc3),
    )))
}

/// Dispatch: NEON on aarch64, scalar reference elsewhere.  Same geometry
/// contract as `matvec_rows`.
pub fn matvec_rows_auto(
    data: &[u8],
    cols: usize,
    row_start: usize,
    row_count: usize,
    x: &[f32],
    out: &mut [f32],
) -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        let Some(rb) = row_bytes(cols) else {
            return false;
        };
        if x.len() != cols || out.len() < row_count {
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
        for r in 0..row_count {
            let row = &data[(row_start + r) * rb..(row_start + r) * rb + rb];
            // Safety: row length == rb checked above; aarch64 baseline NEON.
            match unsafe { dot_row_neon(row, cols, x) } {
                Some(v) => out[r] = v,
                None => return false,
            }
        }
        return true;
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        matvec_rows(data, cols, row_start, row_count, x, out)
    }
}

// ── Fused int8-input path (2026-11-10) ─────────────────────────────────────
// Board measurement drove this: the f32 NEON kernel above spends most of its
// time in the u8→f32 widening converts (323 ms/tok MoE decode on the 5B,
// ~700 MB/s — compute-bound, nowhere near DRAM).  With the input quantized
// to int8 ONCE per matvec (per-32-value sub-block scales via
// `quantize_input_blocks` — a per-tensor scale lets one outlier channel
// crush the rest; llama.cpp's Q2_K makes the same choice), the row dot
// expands over the Q2S wire form w = d·sc·code + m + dmin·mn as
//
//   dot = Σ_sb Σ_s a_s·[ d·sc[s]·cdot_s + (dmin·mn[s] + m)·qsum_s ]
//
// where cdot_s = Σ q·code and qsum_s = Σ q over the sub-block are EXACT
// int32 (SDOT), so only ~6 f32 ops per sub-block remain.  No f32 row buffer
// anywhere.  The scalar and SDOT variants use the same combine order, so
// they are bit-identical; both differ from `matvec_rows` (f32) by the input
// quantization — tolerance-pinned in host tests.

/// Deinterleave the int8 input into k-group planes: plane k holds
/// `q[4b+k]` — the code order inside a Q2S sub-block byte.  Plane-major
/// layout (`planes[k * cols/4 + i] = q[i*4+k]`) so the SDOT kernel loads
/// each plane slice directly.
pub fn deinterleave4(q: &[i8], planes: &mut [i8]) -> bool {
    if q.len() != planes.len() || q.is_empty() || !q.len().is_multiple_of(4) {
        return false;
    }
    let plane = q.len() / 4;
    for (i, chunk) in q.chunks_exact(4).enumerate() {
        for (k, &v) in chunk.iter().enumerate() {
            planes[k * plane + i] = v;
        }
    }
    true
}

/// Scalar reference for the fused int8 row dot.  `q` is the int8-quantized
/// input (len `cols`), `a_scales` the PER-SUB-BLOCK scales (len `cols/32`)
/// from [`quantize_input_blocks`] — per-32 granularity because a per-tensor
/// scale lets one outlier channel crush the rest to zero (llama.cpp's `Q2_K`
/// makes the same choice); the combine folds the superblock min term into
/// the sub-block term so the per-sub-block work is unchanged.
pub fn dot_row_int8_scalar(row: &[u8], cols: usize, q: &[i8], a_scales: &[f32]) -> Option<f32> {
    let rb = row_bytes(cols)?;
    if row.len() != rb || q.len() != cols || a_scales.len() != cols / 32 {
        return None;
    }
    let mut acc = 0.0f32;
    for sb in 0..cols / Q2S_SUPERBLOCK {
        let base =
            &row[sb * Q2S_SUPERBLOCK_BYTES..sb * Q2S_SUPERBLOCK_BYTES + Q2S_SUPERBLOCK_BYTES];
        let d = f16_to_f32(u16::from_le_bytes([base[72], base[73]]));
        let dmin = f16_to_f32(u16::from_le_bytes([base[74], base[75]]));
        let m = f16_to_f32(u16::from_le_bytes([base[76], base[77]]));
        let mut sb_acc = 0.0f32;
        for s in 0..Q2S_SUBBLOCKS {
            let mut cdot = 0i32;
            let mut qsum = 0i32;
            let codes = &base[s * 8..s * 8 + 8];
            let qs = &q[sb * Q2S_SUPERBLOCK + s * 32..sb * Q2S_SUPERBLOCK + s * 32 + 32];
            for (j, &qv) in qs.iter().enumerate() {
                let code = i32::from((codes[j / 4] >> ((j % 4) * 2)) & 3);
                cdot += i32::from(qv) * code;
                qsum += i32::from(qv);
            }
            let sc = nibble(base[64 + s / 2], s) as f32;
            let mn = nibble(base[68 + s / 2], s) as f32;
            let a = a_scales[sb * Q2S_SUBBLOCKS + s];
            // a·(d·sc·cdot + (dmin·mn + m)·qsum) — the superblock min term
            // m·Σx distributes over the sub-blocks' quantized sums.
            sb_acc += a * (d * sc * cdot as f32 + (dmin * mn + m) * qsum as f32);
        }
        acc += sb_acc;
    }
    Some(acc)
}

/// Quantize the matvec input to int8 with per-32-value sub-block scales
/// (absmax/127, half-away-from-zero), writing `q` (len = x) and `a_scales`
/// (len = x/32).  Kernel-side contract for the fused path.
pub fn quantize_input_blocks(x: &[f32], q: &mut [i8], a_scales: &mut [f32]) -> bool {
    if q.len() != x.len() || a_scales.len() * 32 != x.len() || x.is_empty() {
        return false;
    }
    #[cfg(target_arch = "aarch64")]
    // Safety: baseline NEON; the block loop reads/writes exactly 32 values
    // per iteration within the length-checked buffers.
    unsafe {
        return quantize_input_blocks_neon(x, q, a_scales);
    }
    #[cfg(not(target_arch = "aarch64"))]
    quantize_input_blocks_scalar(x, q, a_scales)
}

/// Scalar reference for [`quantize_input_blocks`] — also the contract the
/// NEON version must reproduce bit-for-bit.
#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
pub fn quantize_input_blocks_scalar(x: &[f32], q: &mut [i8], a_scales: &mut [f32]) -> bool {
    for (b, chunk) in x.chunks_exact(32).enumerate() {
        let max_abs = chunk.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
        let a = if max_abs > 0.0 { max_abs / 127.0 } else { 1.0 };
        a_scales[b] = a;
        let inv = 1.0 / a;
        for (j, &v) in chunk.iter().enumerate() {
            // Round half away from zero without core-missing f32::round —
            // same convention as npu::int8_quant (the other int8 paths).
            let t = v * inv;
            let rounded = if t >= 0.0 {
                (t + 0.5) as i32
            } else {
                (t - 0.5) as i32
            };
            q[b * 32 + j] = rounded.clamp(-127, 127) as i8;
        }
    }
    true
}

/// NEON quantize: one 32-value sub-block per iteration (absmax via
/// vmaxq/vabsq, quantize via the same copysign(0.5)+FCVTZS+clamp chain as
/// `npu::int8_quant`'s NEON path — bit-exact with the scalar reference).
/// The scalar per-block original paid a branch-per-value rounding tax on
/// `MoE` decode (2026-11-11).
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn quantize_input_blocks_neon(x: &[f32], q: &mut [i8], a_scales: &mut [f32]) -> bool {
    use core::arch::aarch64::{
        vabsq_f32, vaddq_f32, vandq_u32, vcvtq_s32_f32, vdupq_n_f32, vdupq_n_s32, vdupq_n_u32,
        vld1q_f32, vmaxq_f32, vmaxq_s32, vmaxvq_f32, vminq_s32, vmulq_f32, vorrq_u32,
        vqmovn_high_s16, vqmovn_high_s32, vqmovn_s16, vqmovn_s32, vreinterpretq_f32_u32,
        vreinterpretq_u32_f32, vst1q_s8,
    };
    let blocks = x.len() / 32;
    for b in 0..blocks {
        let p = unsafe { x.as_ptr().add(b * 32) };
        // absmax over the 32 values.
        let mut m0 = vdupq_n_f32(0.0);
        let mut m1 = vdupq_n_f32(0.0);
        for i in 0..4 {
            // Safety: 2 × 4-lane loads per iter cover [b*32, b*32+32).
            unsafe {
                m0 = vmaxq_f32(m0, vabsq_f32(vld1q_f32(p.add(i * 8))));
                m1 = vmaxq_f32(m1, vabsq_f32(vld1q_f32(p.add(i * 8 + 4))));
            }
        }
        let max_abs = vmaxvq_f32(vmaxq_f32(m0, m1));
        let a = if max_abs > 0.0 { max_abs / 127.0 } else { 1.0 };
        a_scales[b] = a;
        let inv = vdupq_n_f32(1.0 / a);
        let half = vdupq_n_f32(0.5);
        let sign = vdupq_n_u32(0x8000_0000);
        let hi = vdupq_n_s32(127);
        let lo = vdupq_n_s32(-127);
        let mut packed = [0i8; 32];
        for i in 0..2 {
            // 16-wide half: vmul → copysign(0.5)+add → FCVTZS → clamp →
            // narrowing chain to s8x16.
            let mut v0 = unsafe { vmulq_f32(vld1q_f32(p.add(i * 16)), inv) };
            let mut v1 = unsafe { vmulq_f32(vld1q_f32(p.add(i * 16 + 4)), inv) };
            let mut v2 = unsafe { vmulq_f32(vld1q_f32(p.add(i * 16 + 8)), inv) };
            let mut v3 = unsafe { vmulq_f32(vld1q_f32(p.add(i * 16 + 12)), inv) };
            for v in [&mut v0, &mut v1, &mut v2, &mut v3] {
                // copysign(0.5) via sign-bit OR — register-only safe NEON.
                let sh = vreinterpretq_f32_u32(vorrq_u32(
                    vandq_u32(vreinterpretq_u32_f32(*v), sign),
                    vreinterpretq_u32_f32(half),
                ));
                *v = vaddq_f32(*v, sh);
            }
            let i0 = vmaxq_s32(vminq_s32(vcvtq_s32_f32(v0), hi), lo);
            let i1 = vmaxq_s32(vminq_s32(vcvtq_s32_f32(v1), hi), lo);
            let i2 = vmaxq_s32(vminq_s32(vcvtq_s32_f32(v2), hi), lo);
            let i3 = vmaxq_s32(vminq_s32(vcvtq_s32_f32(v3), hi), lo);
            // s32x4 × 2 → s16x8 (low+high), then s16x8 × 2 → s8x16.
            let s16a = vqmovn_high_s32(vqmovn_s32(i0), i1);
            let s16b = vqmovn_high_s32(vqmovn_s32(i2), i3);
            let s8 = vqmovn_high_s16(vqmovn_s16(s16a), s16b);
            // Safety: writes 16 bytes into packed[i*16..+16].
            unsafe { vst1q_s8(packed.as_mut_ptr().add(i * 16), s8) };
        }
        q[b * 32..b * 32 + 32].copy_from_slice(&packed);
    }
    true
}

/// SDOT via inline asm — `vdotq_s32` is still unstable stdarch
/// (rust#117224); same idiom as `int8_gemm::sdot`.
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
    // caller's gate (`dot_row_int8_sdot` is `target_feature(enable =
    // "dotprod")`).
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

/// SDOT fused row dot.  `planes` is the [`deinterleave4`] output for the
/// input (len `cols`).  Bit-identical per-sub-block terms with
/// [`dot_row_int8_scalar`]; the 8-term superblock sum is pairwise (SIMD) vs
/// sequential (scalar) — tolerance-level, not bit-identical (board
/// 2026-11-11: the per-sub-block scalar combine cost ~40 ms/tok on the A76
/// through load+dependency pressure; the vector combine collects the exact
/// int32 results and folds scales per SUPERBLOCK).
/// Caller gate: `cpufeatures::has_dotprod()` (the engine owns the runtime
/// check — this leaf stays mountable without it).
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
pub unsafe fn dot_row_int8_sdot(
    row: &[u8],
    cols: usize,
    planes: &[i8],
    a_scales: &[f32],
) -> Option<f32> {
    use core::arch::aarch64::{
        vaddq_f32, vaddvq_f32, vaddvq_s32, vand_u8, vcombine_s8, vcvtq_f32_s32, vdup_n_u8,
        vdupq_n_f32, vdupq_n_s32, vdupq_n_s8, vld1_s8, vld1_u8, vld1q_f32, vld1q_s32, vmulq_f32,
        vreinterpret_s8_u8, vshr_n_u8,
    };
    let rb = row_bytes(cols)?;
    if row.len() != rb || planes.len() != cols || a_scales.len() != cols / 32 {
        return None;
    }
    let plane = cols / 4;
    let mask3 = vdup_n_u8(3);
    let ones = vdupq_n_s8(1);
    let mut acc = 0.0f32;
    for sb in 0..cols / Q2S_SUPERBLOCK {
        let base =
            &row[sb * Q2S_SUPERBLOCK_BYTES..sb * Q2S_SUPERBLOCK_BYTES + Q2S_SUPERBLOCK_BYTES];
        let d = f16_to_f32(u16::from_le_bytes([base[72], base[73]]));
        let dmin = f16_to_f32(u16::from_le_bytes([base[74], base[75]]));
        let m = f16_to_f32(u16::from_le_bytes([base[76], base[77]]));
        let mut cdot_arr = [0i32; 8];
        let mut qsum_arr = [0i32; 8];
        for s in 0..Q2S_SUBBLOCKS {
            // Safety: sub-block codes are base[s*8..s*8+8] (in-bounds by the
            // row-length check); plane reads address 4-value GROUPS
            // (sub-block s of superblock sb covers groups sb*64+s*8..+8,
            // in-bounds by the planes-length check).
            let codes = unsafe { vld1_u8(base[s * 8..s * 8 + 8].as_ptr()) };
            let g0 = vand_u8(codes, mask3);
            let g1 = vand_u8(vshr_n_u8::<2>(codes), mask3);
            let g2 = vand_u8(vshr_n_u8::<4>(codes), mask3);
            let g3 = vshr_n_u8::<6>(codes);
            let g01 = vcombine_s8(vreinterpret_s8_u8(g0), vreinterpret_s8_u8(g1));
            let g23 = vcombine_s8(vreinterpret_s8_u8(g2), vreinterpret_s8_u8(g3));
            let gb = sb * (Q2S_SUPERBLOCK / 4) + s * 8;
            // Safety: in-bounds per the planes-length check above.
            let (q01, q23) = unsafe {
                (
                    vcombine_s8(
                        vld1_s8(planes.as_ptr().add(gb)),
                        vld1_s8(planes.as_ptr().add(plane + gb)),
                    ),
                    vcombine_s8(
                        vld1_s8(planes.as_ptr().add(2 * plane + gb)),
                        vld1_s8(planes.as_ptr().add(3 * plane + gb)),
                    ),
                )
            };
            let cdot = {
                let mut v = vdupq_n_s32(0);
                v = sdot(v, g01, q01);
                v = sdot(v, g23, q23);
                vaddvq_s32(v)
            };
            let qsum = {
                let mut v = vdupq_n_s32(0);
                v = sdot(v, ones, q01);
                v = sdot(v, ones, q23);
                vaddvq_s32(v)
            };
            cdot_arr[s] = cdot;
            qsum_arr[s] = qsum;
        }
        // Per-superblock vector combine: unpack the 8 sc + 8 mn nibbles once,
        // load the 8 input scales once, fold with (d, dmin, m) in f32x4×2.
        let mut sc_f = [0.0f32; 8];
        let mut mn_f = [0.0f32; 8];
        for s in 0..Q2S_SUBBLOCKS {
            sc_f[s] = nibble(base[64 + s / 2], s) as f32;
            mn_f[s] = nibble(base[68 + s / 2], s) as f32;
        }
        // Safety: the four arrays are fully written above / by the caller
        // contract (a_scales len == cols/32).
        let sb_acc = unsafe {
            let cdot0 = vcvtq_f32_s32(vld1q_s32(cdot_arr.as_ptr()));
            let cdot1 = vcvtq_f32_s32(vld1q_s32(cdot_arr[4..].as_ptr()));
            let qsum0 = vcvtq_f32_s32(vld1q_s32(qsum_arr.as_ptr()));
            let qsum1 = vcvtq_f32_s32(vld1q_s32(qsum_arr[4..].as_ptr()));
            let sc0 = vld1q_f32(sc_f.as_ptr());
            let sc1 = vld1q_f32(sc_f[4..].as_ptr());
            let mn0 = vld1q_f32(mn_f.as_ptr());
            let mn1 = vld1q_f32(mn_f[4..].as_ptr());
            let a0 = vld1q_f32(a_scales.as_ptr().add(sb * Q2S_SUBBLOCKS));
            let a1 = vld1q_f32(a_scales.as_ptr().add(sb * Q2S_SUBBLOCKS + 4));
            let dv = vdupq_n_f32(d);
            let dminv = vdupq_n_f32(dmin);
            let mv = vdupq_n_f32(m);
            // Per-lane term a·(d·sc·cdot + (dmin·mn + m)·qsum) — each lane
            // bit-identical to the scalar reference's sub-block term.
            let t0 = vmulq_f32(vmulq_f32(dv, sc0), cdot0);
            let u0 = vmulq_f32(vaddq_f32(vmulq_f32(dminv, mn0), mv), qsum0);
            let r0 = vmulq_f32(a0, vaddq_f32(t0, u0));
            let t1 = vmulq_f32(vmulq_f32(dv, sc1), cdot1);
            let u1 = vmulq_f32(vaddq_f32(vmulq_f32(dminv, mn1), mv), qsum1);
            let r1 = vmulq_f32(a1, vaddq_f32(t1, u1));
            vaddvq_f32(vaddq_f32(r0, r1))
        };
        acc += sb_acc;
    }
    Some(acc)
}

// ── Fast SDOT row kernel (2026-11-18) ───────────────────────────────────────
// Board 2026-11-18 (Orange Pi 5B, OLMoE Q2S, 12.2 tok/s): 82% of a token is
// expert FFN, and the pack bytes arrive at ~3.8 GB/s against a 22 GB/s
// memory ceiling -- the row kernel above is compute-bound at roughly 150
// cycles per superblock per A76.  Most of that is not the dot product:
//   * `qsum` (the sum of the input bytes of a sub-block) does not depend
//     on the row at all, yet two of the four SDOTs and one of the two
//     horizontal adds per sub-block recompute it for EVERY row;
//   * each sub-block's code dot leaves the vector unit through a
//     horizontal add and a store, to be loaded back for the combine;
//   * the 16 scale nibbles are unpacked and converted one by one;
//   * the four input planes are stitched together per sub-block.
// This kernel computes the SAME numbers: `qsum` once per call, the input
// laid out sub-block-contiguous once per call, the eight code dots reduced
// to two vectors with pairwise integer adds, the nibbles unpacked as a
// vector.  Every integer is identical and the float combine is the same
// expression in the same order, so each row equals `dot_row_int8_sdot`
// bit for bit (`fast_sdot_matches_reference` in the host tests).

/// Four binary16 values to binary32 in one instruction (FCVTL, base
/// `AdvSIMD` -- no `FEAT_FP16` needed).  The conversion is exact, so for every
/// non-NaN input the bits equal [`f16_to_f32`]; a signalling NaN comes out
/// quieted here and unchanged there (the packer writes finite values only).
/// [`f16_hw_matches_sw`] checks all 65,536 inputs.
#[cfg(target_arch = "aarch64")]
#[inline]
fn fcvtl(h: core::arch::aarch64::uint16x4_t) -> core::arch::aarch64::float32x4_t {
    let out: core::arch::aarch64::float32x4_t;
    // Safety: register-only FCVTL (pure, nomem, nostack), base AdvSIMD.
    unsafe {
        core::arch::asm!(
            "fcvtl {0:v}.4s, {1:v}.4h",
            lateout(vreg) out,
            in(vreg) h,
            options(pure, nomem, nostack)
        );
    }
    out
}

/// True when the hardware half-to-single conversion the fast kernel uses
/// gives the software [`f16_to_f32`] bits for every non-NaN input (and a
/// NaN for every NaN).  Host test + `q2s_selftest`.
pub fn f16_hw_matches_sw() -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        use core::arch::aarch64::{vdup_n_u16, vgetq_lane_f32};
        for bits in 0..=u16::MAX {
            let sw = f16_to_f32(bits);
            // Safety: register-only NEON.
            let hw = unsafe { vgetq_lane_f32::<0>(fcvtl(vdup_n_u16(bits))) };
            if sw.is_nan() {
                if !hw.is_nan() {
                    return false;
                }
            } else if sw.to_bits() != hw.to_bits() {
                return false;
            }
        }
    }
    true
}

/// Widest input the fast kernel prepares on the stack (`OLMoE`: 2048, 1024).
pub const Q2S_FAST_MAX_COLS: usize = 4096;

/// Per-call input preparation for [`dot_row_int8_sdot_fast`]: `grouped`
/// holds, per sub-block, its 32 input bytes as `[plane0 x8, plane1 x8,
/// plane2 x8, plane3 x8]` (two 16-byte loads, no stitching); `qsum` is the
/// per-sub-block byte sum as f32 (an exact conversion of the same integer
/// the reference kernel converts).
pub struct FastInput {
    grouped: [i8; Q2S_FAST_MAX_COLS],
    qsum: [f32; Q2S_FAST_MAX_COLS / 32],
}

impl FastInput {
    /// `planes` is the [`deinterleave4`] output, len `cols`.
    pub fn new(planes: &[i8], cols: usize) -> Option<Self> {
        if cols == 0
            || cols > Q2S_FAST_MAX_COLS
            || !cols.is_multiple_of(Q2S_SUPERBLOCK)
            || planes.len() != cols
        {
            return None;
        }
        let mut fi = FastInput {
            grouped: [0; Q2S_FAST_MAX_COLS],
            qsum: [0.0; Q2S_FAST_MAX_COLS / 32],
        };
        let plane = cols / 4;
        for sub in 0..cols / 32 {
            let dst = &mut fi.grouped[sub * 32..sub * 32 + 32];
            for k in 0..4 {
                dst[k * 8..k * 8 + 8]
                    .copy_from_slice(&planes[k * plane + sub * 8..k * plane + sub * 8 + 8]);
            }
            let sum: i32 = dst.iter().map(|&v| i32::from(v)).sum();
            fi.qsum[sub] = sum as f32;
        }
        Some(fi)
    }
}

/// Fast SDOT fused row dot: bit-identical to [`dot_row_int8_sdot`] (see the
/// block comment above).  Caller gate: `cpufeatures::has_dotprod()`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
pub unsafe fn dot_row_int8_sdot_fast(
    row: &[u8],
    cols: usize,
    input: &FastInput,
    a_scales: &[f32],
) -> Option<f32> {
    use core::arch::aarch64::{
        vaddq_f32, vaddvq_f32, vand_u8, vandq_u8, vcombine_u8, vcvtq_f32_s32, vcvtq_f32_u32,
        vdup_n_u8, vdupq_laneq_f32, vdupq_n_s32, vdupq_n_u8, vget_high_u16, vget_low_u16, vld1_u8,
        vld1q_f32, vld1q_s8, vmovl_u16, vmovl_u8, vmulq_f32, vpaddq_s32, vreinterpret_u16_u8,
        vreinterpretq_s8_u8, vshr_n_u8, vshrq_n_u8, vzip1_u8, vzip2_u8,
    };
    let rb = row_bytes(cols)?;
    if row.len() != rb || cols > Q2S_FAST_MAX_COLS || a_scales.len() != cols / 32 {
        return None;
    }
    // Safety (whole body): `row` is exactly `rb` bytes, so every superblock
    // window `base[0..78)` is in bounds; `input` arrays are sized for
    // `Q2S_FAST_MAX_COLS >= cols`; `a_scales` has `cols / 32` entries.
    unsafe {
        let mask3 = vdupq_n_u8(3);
        let mask15 = vdup_n_u8(0x0F);
        let zero = vdupq_n_s32(0);
        let grouped = input.grouped.as_ptr();
        let mut acc = 0.0f32;
        for sb in 0..cols / Q2S_SUPERBLOCK {
            let base = row.as_ptr().add(sb * Q2S_SUPERBLOCK_BYTES);
            // Bytes 70..78 as four u16: lane 0 is the last two `mn` bytes
            // (ignored), lanes 1..3 are d, dmin, m.  Starting at 70 keeps
            // the 8-byte load inside the superblock.
            let scal = fcvtl(vreinterpret_u16_u8(vld1_u8(base.add(70))));
            let mut v = [zero; Q2S_SUBBLOCKS];
            for (s, slot) in v.iter_mut().enumerate() {
                // Codes of the sub-block: 8 bytes, four 2-bit values each.
                // c16 = [c, c >> 2]; masking gives code planes 0 and 1,
                // shifting by 4 first gives planes 2 and 3.
                let c = vld1_u8(base.add(s * 8));
                let c16 = vcombine_u8(c, vshr_n_u8::<2>(c));
                let g01 = vreinterpretq_s8_u8(vandq_u8(c16, mask3));
                let g23 = vreinterpretq_s8_u8(vandq_u8(vshrq_n_u8::<4>(c16), mask3));
                let q = grouped.add((sb * Q2S_SUBBLOCKS + s) * 32);
                *slot = sdot(sdot(zero, g01, vld1q_s8(q)), g23, vld1q_s8(q.add(16)));
            }
            // Lane i of cd0 = the four-lane sum of v[i]; cd1 the same for
            // v[4..8].  Integer adds: the exact value `vaddvq_s32` returns.
            let cd0 = vpaddq_s32(vpaddq_s32(v[0], v[1]), vpaddq_s32(v[2], v[3]));
            let cd1 = vpaddq_s32(vpaddq_s32(v[4], v[5]), vpaddq_s32(v[6], v[7]));
            // Scale nibbles: bytes 64..68 hold sc[0..8], 68..72 hold
            // mn[0..8], low nibble = even index.
            let nb = vld1_u8(base.add(64));
            let lo = vand_u8(nb, mask15);
            let hi = vshr_n_u8::<4>(nb);
            let sc16 = vmovl_u8(vzip1_u8(lo, hi));
            let mn16 = vmovl_u8(vzip2_u8(lo, hi));
            let sc0 = vcvtq_f32_u32(vmovl_u16(vget_low_u16(sc16)));
            let sc1 = vcvtq_f32_u32(vmovl_u16(vget_high_u16(sc16)));
            let mn0 = vcvtq_f32_u32(vmovl_u16(vget_low_u16(mn16)));
            let mn1 = vcvtq_f32_u32(vmovl_u16(vget_high_u16(mn16)));
            let cdot0 = vcvtq_f32_s32(cd0);
            let cdot1 = vcvtq_f32_s32(cd1);
            let qsum0 = vld1q_f32(input.qsum.as_ptr().add(sb * Q2S_SUBBLOCKS));
            let qsum1 = vld1q_f32(input.qsum.as_ptr().add(sb * Q2S_SUBBLOCKS + 4));
            let a0 = vld1q_f32(a_scales.as_ptr().add(sb * Q2S_SUBBLOCKS));
            let a1 = vld1q_f32(a_scales.as_ptr().add(sb * Q2S_SUBBLOCKS + 4));
            let dv = vdupq_laneq_f32::<1>(scal);
            let dminv = vdupq_laneq_f32::<2>(scal);
            let mv = vdupq_laneq_f32::<3>(scal);
            // The reference kernel's combine, expression for expression.
            let t0 = vmulq_f32(vmulq_f32(dv, sc0), cdot0);
            let u0 = vmulq_f32(vaddq_f32(vmulq_f32(dminv, mn0), mv), qsum0);
            let r0 = vmulq_f32(a0, vaddq_f32(t0, u0));
            let t1 = vmulq_f32(vmulq_f32(dv, sc1), cdot1);
            let u1 = vmulq_f32(vaddq_f32(vmulq_f32(dminv, mn1), mv), qsum1);
            let r1 = vmulq_f32(a1, vaddq_f32(t1, u1));
            acc += vaddvq_f32(vaddq_f32(r0, r1));
        }
        Some(acc)
    }
}

/// `llm moe-kernel fast|ref` (2026-11-18, RAM-only): which SDOT row kernel
/// [`matvec_rows_int8`] uses.  Both give the same bits; `ref` is the A/B
/// baseline and the escape hatch.
static FAST_KERNEL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

pub fn fast_kernel_enabled() -> bool {
    FAST_KERNEL.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn set_fast_kernel_enabled(on: bool) {
    FAST_KERNEL.store(on, core::sync::atomic::Ordering::Relaxed);
}

/// Batched fused matvec: rows `row_start..row_start+row_count` of the Q2S
/// slice `data` against the int8 input (`q` normal order, `planes` the
/// [`deinterleave4`] form).  `use_sdot` comes from the engine's
/// `cpufeatures::has_dotprod()`; without it the scalar int8 reference runs
/// (still correct, just slower — the engine falls back to the f32 NEON path
/// instead of ever calling this with `use_sdot=false` on aarch64).
#[allow(clippy::too_many_arguments)]
pub fn matvec_rows_int8(
    data: &[u8],
    cols: usize,
    row_start: usize,
    row_count: usize,
    q: &[i8],
    planes: &[i8],
    a_scales: &[f32],
    use_sdot: bool,
    out: &mut [f32],
) -> bool {
    let Some(rb) = row_bytes(cols) else {
        return false;
    };
    if q.len() != cols
        || planes.len() != cols
        || a_scales.len() != cols / 32
        || out.len() < row_count
    {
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
    // Fast kernel (2026-11-18): same bits, input prepared once per call.
    #[cfg(target_arch = "aarch64")]
    if use_sdot && FAST_KERNEL.load(core::sync::atomic::Ordering::Relaxed) {
        if let Some(fast) = FastInput::new(planes, cols) {
            for r in 0..row_count {
                let row = &data[(row_start + r) * rb..(row_start + r) * rb + rb];
                // Safety: row length == rb; caller gated dotprod.
                let Some(v) = (unsafe { dot_row_int8_sdot_fast(row, cols, &fast, a_scales) })
                else {
                    return false;
                };
                out[r] = v;
            }
            return true;
        }
    }
    for r in 0..row_count {
        let row = &data[(row_start + r) * rb..(row_start + r) * rb + rb];
        #[cfg(target_arch = "aarch64")]
        if use_sdot {
            // Safety: row length == rb; caller gated dotprod.
            let Some(v) = (unsafe { dot_row_int8_sdot(row, cols, planes, a_scales) }) else {
                return false;
            };
            out[r] = v;
            continue;
        }
        let Some(v) = dot_row_int8_scalar(row, cols, q, a_scales) else {
            return false;
        };
        out[r] = v;
    }
    true
}

// ── M-row fused GEMM (MoE batched prefill, 2026-11-12) ─────────────────────
// The router sends M tile tokens to a shared expert slice; running M ×
// matvec_rows_int8 would re-UNPACK every weight sub-block per token.  Here
// the codes unpack once per (row, sub-block) and each token adds one SDOT
// pair — the bandwidth read happens once per tile and the compute per
// (expert, token) pair is the irreducible part.  Scalar reference = plain
// per-token dot_row_int8_scalar (bit-exact against it, modulo the pairwise
// superblock sum the SDOT path already has).

/// Token cap per GEMM call (stack accumulators; the engine tiles ≤ this).
pub const GEMM_INT8_MAX_M: usize = 64;

/// Scalar reference for [`gemm_rows_int8`]: per-token M=1 dots.
#[allow(clippy::too_many_arguments)]
pub fn gemm_rows_int8_scalar(
    data: &[u8],
    cols: usize,
    row_start: usize,
    row_count: usize,
    m: usize,
    q: &[i8],
    a_scales: &[f32],
    out: &mut [f32],
    out_stride: usize,
    out_col0: usize,
) -> bool {
    let Some(rb) = row_bytes(cols) else {
        return false;
    };
    // Out element (t, r) lands at `out[t*out_stride + out_col0 + r]` —
    // stride/offset let a row CHUNK of a larger GEMM write into the global
    // output (pooled row fan-out, 2026-11-12).
    if m == 0
        || m > GEMM_INT8_MAX_M
        || q.len() != m * cols
        || a_scales.len() != m * (cols / 32)
        || (m - 1)
            .checked_mul(out_stride)
            .and_then(|v| v.checked_add(out_col0 + row_count))
            .is_none_or(|need| need > out.len())
    {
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
    for r in 0..row_count {
        let row = &data[(row_start + r) * rb..(row_start + r) * rb + rb];
        for t in 0..m {
            let Some(v) = dot_row_int8_scalar(
                row,
                cols,
                &q[t * cols..(t + 1) * cols],
                &a_scales[t * (cols / 32)..(t + 1) * (cols / 32)],
            ) else {
                return false;
            };
            out[t * out_stride + out_col0 + r] = v;
        }
    }
    true
}

/// SDOT M-row kernel.  `planes` holds each token's [`deinterleave4`] output
/// concatenated (m × cols).  Out layout: `out[t * out_stride + out_col0 + r]`
/// (stride/offset let pooled row chunks write into the global output).
/// Caller gate: `cpufeatures::has_dotprod()` and m ≤ [`GEMM_INT8_MAX_M`].
#[cfg(target_arch = "aarch64")]
#[allow(clippy::too_many_arguments)]
#[target_feature(enable = "dotprod")]
pub unsafe fn gemm_rows_int8_sdot(
    data: &[u8],
    cols: usize,
    row_start: usize,
    row_count: usize,
    m: usize,
    planes: &[i8],
    a_scales: &[f32],
    out: &mut [f32],
    out_stride: usize,
    out_col0: usize,
) -> bool {
    use core::arch::aarch64::{
        vaddq_f32, vaddvq_f32, vaddvq_s32, vand_u8, vcombine_s8, vcvtq_f32_s32, vdup_n_u8,
        vdupq_n_f32, vdupq_n_s32, vdupq_n_s8, vld1_s8, vld1_u8, vld1q_f32, vld1q_s32, vmulq_f32,
        vreinterpret_s8_u8, vshr_n_u8,
    };
    let Some(rb) = row_bytes(cols) else {
        return false;
    };
    if m == 0
        || m > GEMM_INT8_MAX_M
        || planes.len() != m * cols
        || a_scales.len() != m * (cols / 32)
        || (m - 1)
            .checked_mul(out_stride)
            .and_then(|v| v.checked_add(out_col0 + row_count))
            .is_none_or(|need| need > out.len())
    {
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
    let plane = cols / 4;
    let mask3 = vdup_n_u8(3);
    let ones = vdupq_n_s8(1);
    let mut acc = [0.0f32; GEMM_INT8_MAX_M];
    // Per-(token, sub-block) exact int32 results, token-major so each
    // token's 8 values are contiguous for the vector combine.
    let mut cdot_ts = [0i32; GEMM_INT8_MAX_M * 8];
    let mut qsum_ts = [0i32; GEMM_INT8_MAX_M * 8];
    for r in 0..row_count {
        acc[..m].fill(0.0);
        let row = &data[(row_start + r) * rb..(row_start + r) * rb + rb];
        for sb in 0..cols / Q2S_SUPERBLOCK {
            let base =
                &row[sb * Q2S_SUPERBLOCK_BYTES..sb * Q2S_SUPERBLOCK_BYTES + Q2S_SUPERBLOCK_BYTES];
            let d = f16_to_f32(u16::from_le_bytes([base[72], base[73]]));
            let dmin = f16_to_f32(u16::from_le_bytes([base[74], base[75]]));
            let mm = f16_to_f32(u16::from_le_bytes([base[76], base[77]]));
            let mut sc_f = [0.0f32; 8];
            let mut mn_f = [0.0f32; 8];
            for si in 0..Q2S_SUBBLOCKS {
                sc_f[si] = nibble(base[64 + si / 2], si) as f32;
                mn_f[si] = nibble(base[68 + si / 2], si) as f32;
            }
            for s in 0..Q2S_SUBBLOCKS {
                // Unpack the sub-block codes ONCE for all m tokens.
                // Safety: sub-block codes are base[s*8..s*8+8] (in-bounds by
                // the row-length check); plane reads address 4-value groups.
                let codes = unsafe { vld1_u8(base[s * 8..s * 8 + 8].as_ptr()) };
                let g0 = vand_u8(codes, mask3);
                let g1 = vand_u8(vshr_n_u8::<2>(codes), mask3);
                let g2 = vand_u8(vshr_n_u8::<4>(codes), mask3);
                let g3 = vshr_n_u8::<6>(codes);
                let g01 = vcombine_s8(vreinterpret_s8_u8(g0), vreinterpret_s8_u8(g1));
                let g23 = vcombine_s8(vreinterpret_s8_u8(g2), vreinterpret_s8_u8(g3));
                let gb = sb * (Q2S_SUPERBLOCK / 4) + s * 8;
                for t in 0..m {
                    // Safety: token t's planes live at planes[t*cols..], in
                    // bounds by the planes-length check.
                    let (q01, q23) = unsafe {
                        (
                            vcombine_s8(
                                vld1_s8(planes.as_ptr().add(t * cols + gb)),
                                vld1_s8(planes.as_ptr().add(t * cols + plane + gb)),
                            ),
                            vcombine_s8(
                                vld1_s8(planes.as_ptr().add(t * cols + 2 * plane + gb)),
                                vld1_s8(planes.as_ptr().add(t * cols + 3 * plane + gb)),
                            ),
                        )
                    };
                    let cdot = {
                        let mut v = vdupq_n_s32(0);
                        v = sdot(v, g01, q01);
                        v = sdot(v, g23, q23);
                        vaddvq_s32(v)
                    };
                    let qsum = {
                        let mut v = vdupq_n_s32(0);
                        v = sdot(v, ones, q01);
                        v = sdot(v, ones, q23);
                        vaddvq_s32(v)
                    };
                    cdot_ts[t * 8 + s] = cdot;
                    qsum_ts[t * 8 + s] = qsum;
                }
            }
            // Per-token vector combine over the 8 sub-blocks (per-lane terms
            // bit-identical to the scalar reference; the 8-term sum is
            // pairwise — same tolerance as the M=1 kernel).
            for t in 0..m {
                // Safety: all slices fully written above / caller-contract
                // lengths; a_scales token t, superblock sb at
                // t*(cols/32) + sb*8.
                let sb_term = unsafe {
                    let cdot0 = vcvtq_f32_s32(vld1q_s32(cdot_ts[t * 8..].as_ptr()));
                    let cdot1 = vcvtq_f32_s32(vld1q_s32(cdot_ts[t * 8 + 4..].as_ptr()));
                    let qsum0 = vcvtq_f32_s32(vld1q_s32(qsum_ts[t * 8..].as_ptr()));
                    let qsum1 = vcvtq_f32_s32(vld1q_s32(qsum_ts[t * 8 + 4..].as_ptr()));
                    let sc0 = vld1q_f32(sc_f.as_ptr());
                    let sc1 = vld1q_f32(sc_f[4..].as_ptr());
                    let mn0 = vld1q_f32(mn_f.as_ptr());
                    let mn1 = vld1q_f32(mn_f[4..].as_ptr());
                    let a0 = vld1q_f32(a_scales[t * (cols / 32) + sb * 8..].as_ptr());
                    let a1 = vld1q_f32(a_scales[t * (cols / 32) + sb * 8 + 4..].as_ptr());
                    let dv = vdupq_n_f32(d);
                    let dminv = vdupq_n_f32(dmin);
                    let mv = vdupq_n_f32(mm);
                    let t0 = vmulq_f32(vmulq_f32(dv, sc0), cdot0);
                    let u0 = vmulq_f32(vaddq_f32(vmulq_f32(dminv, mn0), mv), qsum0);
                    let r0 = vmulq_f32(a0, vaddq_f32(t0, u0));
                    let t1 = vmulq_f32(vmulq_f32(dv, sc1), cdot1);
                    let u1 = vmulq_f32(vaddq_f32(vmulq_f32(dminv, mn1), mv), qsum1);
                    let r1 = vmulq_f32(a1, vaddq_f32(t1, u1));
                    vaddvq_f32(vaddq_f32(r0, r1))
                };
                acc[t] += sb_term;
            }
        }
        for t in 0..m {
            out[t * out_stride + out_col0 + r] = acc[t];
        }
    }
    true
}

/// On-device Q2S compute selftest (`llm q2s-selftest`, 2026-11-08): runs a
/// synthetic Q2S matvec through the SCALAR reference and the NEON path on
/// the local core and compares.  The buffer is generated in-code (LCG), so
/// no pack or disk is involved — a mismatch localises the A76 NEON kernel;
/// a pass exonerates it and points the hunt at attention/KV/classifier.
/// Returns (`max_abs_diff`, passed).
pub fn q2s_selftest() -> (f32, bool) {
    // Deterministic pseudo-random weights/input (xorshift), quantized with
    // the same scalar math the packer's shape implies: we build the Q2S
    // buffer by hand — superblock = [codes 64][sc 4][mn 4][d][dmin][m].
    const COLS: usize = 512; // 2 superblocks
    const ROWS: usize = 4;
    let rb = match row_bytes(COLS) {
        Some(v) => v,
        None => return (f32::NAN, false),
    };
    let mut data = alloc::vec![0u8; ROWS * rb];
    let mut state = 0x2b7e_1516_28ae_d2a6u64;
    let mut lcg = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    // Codes: full 0..3 coverage; scales/mins: varied nibbles; d/dmin/m: a
    // spread of representable f16 values incl. negatives.
    for b in data.iter_mut().take(ROWS * rb) {
        *b = lcg() as u8;
    }
    // Overwrite the scalar fields with sane f16 values (random bytes could
    // be NaN/Inf — legal to decode, but the comparison should stay finite).
    let f16_vals: [u16; 6] = [0x3C00, 0x3800, 0xC000, 0x3555, 0xBC00, 0x2A66];
    for r in 0..ROWS {
        for sb in 0..COLS / Q2S_SUPERBLOCK {
            let base = r * rb + sb * Q2S_SUPERBLOCK_BYTES;
            data[base + 72..base + 74].copy_from_slice(&f16_vals[(r + sb) % 6].to_le_bytes());
            data[base + 74..base + 76].copy_from_slice(&f16_vals[(r + sb + 2) % 6].to_le_bytes());
            data[base + 76..base + 78].copy_from_slice(&f16_vals[(r + sb + 4) % 6].to_le_bytes());
        }
    }
    let mut x = alloc::vec![0.0f32; COLS];
    for v in x.iter_mut() {
        // f32 in [-1, 1) from the same LCG.
        *v = (lcg() >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0;
    }
    let mut scalar_out = alloc::vec![0.0f32; ROWS];
    if !matvec_rows(&data, COLS, 0, ROWS, &x, &mut scalar_out) {
        return (f32::NAN, false);
    }
    let mut max_diff = 0.0f32;
    #[cfg(target_arch = "aarch64")]
    for r in 0..ROWS {
        let row = &data[r * rb..(r + 1) * rb];
        // Safety: the row slice is exactly rb long (constructed above).
        let Some(neon_v) = (unsafe { dot_row_neon(row, COLS, &x) }) else {
            return (f32::NAN, false);
        };
        let diff = (neon_v - scalar_out[r]).abs();
        if diff > max_diff {
            max_diff = diff;
        }
    }
    // FMA-fusion tolerance (same pin as the host golden test).
    let passed = max_diff <= 1e-3;
    (max_diff, passed)
}
