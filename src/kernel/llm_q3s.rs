//! Q3S — 3-bit superblock weight format for `MoE` expert stacks (2026-11-11).
//!
//! Pure leaf: layout math + scalar reference decode + fused int8 matvec,
//! host-testable via `#[path]` mount.  Wire layout, quantizer and rationale
//! live in `tools/pack_llm_v2.py` (the Q3S block comment); this module is the
//! kernel-side decode contract, bit-exact with the packer.
//!
//! Q3S is Q2S's structure with one more code bit: the same 256-value
//! superblock, the same nibble sub-scales/min-offsets and f16 d/dmin/m, but
//! the code splits into a 2-bit LOW plane (byte-identical to Q2S's layout)
//! plus a 1-bit HIGH plane stored k-group-contiguous so the NEON kernel ORs
//! (hi << 2) straight into the low k-groups:
//!
//!   superblock = 256 values / 110 bytes:
//!     [0..64)     2-bit lo plane, sub-block-contiguous (Q2S layout)
//!     [64..96)    1-bit hi plane: sub-block s at [64+s*4, +4), byte k holds
//!                 the high bits of values j = 4b+k, bit b (b = 0..7)
//!     [96..100)   4-bit sub-scales sc[0..8] (nibble packing as Q2S)
//!     [100..104)  4-bit sub-block min offsets mn[0..8] (same)
//!     [104..106)  f16 d     (code scale)
//!     [106..108)  f16 dmin  (min-offset scale)
//!     [108..110)  f16 m     (superblock min)
//!
//!   code = lo2 | hi<<2;   w = d * sc[s] * code + m + dmin * mn[s]
//!
//! Quality (packer measured, N(0,1) rows with an outlier): `rel_rms` 0.19 vs
//! 0.41 for Q2S — and the `OLMoE` pack lands ~3.1 GiB, RESIDENT in the 4 GiB
//! model-heap window where the 4.33 GiB Q4 pack could not live.

extern crate alloc;

/// Values per superblock.
pub const Q3S_SUPERBLOCK: usize = 256;
/// Sub-blocks per superblock (32 values each).
pub const Q3S_SUBBLOCKS: usize = 8;
/// Wire bytes per superblock.
pub const Q3S_SUPERBLOCK_BYTES: usize = 110;

/// Row byte count for a `cols`-wide tensor, or `None` when the width is not
/// a whole number of superblocks (the packer rejects those; so do we).
pub fn row_bytes(cols: usize) -> Option<usize> {
    if cols == 0 || !cols.is_multiple_of(Q3S_SUPERBLOCK) {
        return None;
    }
    Some(cols / Q3S_SUPERBLOCK * Q3S_SUPERBLOCK_BYTES)
}

/// FP16 → FP32 (IEEE 754 binary16 → binary32).  Copied from `llm_q2s` (do
/// NOT import — leaf rule: this module must stay mountable alone).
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
    } else if exp == 31 {
        (sign << 31) | 0x7F80_0000 | (mant << 13)
    } else {
        (sign << 31) | (((exp as i32 + 112) as u32) << 23) | (mant << 13)
    };
    f32::from_bits(f32_bits)
}

/// Nibble `index` of `byte` (low nibble for even indices) — the sc/mn
/// packing contract, same as Q2S.
fn nibble(byte: u8, index: usize) -> u32 {
    if index.is_multiple_of(2) {
        u32::from(byte & 0x0F)
    } else {
        u32::from(byte >> 4)
    }
}

/// The 3-bit code of value `j` (0..32) in sub-block `s` of superblock `base`.
fn code_at(base: &[u8], s: usize, j: usize) -> u32 {
    let lo = u32::from((base[s * 8 + j / 4] >> ((j % 4) * 2)) & 3);
    let hi = u32::from((base[64 + s * 4 + (j % 4)] >> (j / 4)) & 1);
    lo | (hi << 2)
}

/// Scalar reference decode of one row into `out` (len `cols`).  Returns
/// false on shape violations.  This is the decode CONTRACT; the NEON path
/// must match it bit-for-bit (same op order per value).
pub fn dequant_row(row: &[u8], cols: usize, out: &mut [f32]) -> bool {
    let Some(rb) = row_bytes(cols) else {
        return false;
    };
    if row.len() != rb || out.len() != cols {
        return false;
    }
    for sb in 0..cols / Q3S_SUPERBLOCK {
        let base =
            &row[sb * Q3S_SUPERBLOCK_BYTES..sb * Q3S_SUPERBLOCK_BYTES + Q3S_SUPERBLOCK_BYTES];
        let d = f16_to_f32(u16::from_le_bytes([base[104], base[105]]));
        let dmin = f16_to_f32(u16::from_le_bytes([base[106], base[107]]));
        let m = f16_to_f32(u16::from_le_bytes([base[108], base[109]]));
        for s in 0..Q3S_SUBBLOCKS {
            let scale = d * nibble(base[96 + s / 2], s) as f32;
            let offset = m + dmin * nibble(base[100 + s / 2], s) as f32;
            for j in 0..32 {
                out[sb * Q3S_SUPERBLOCK + s * 32 + j] = scale * code_at(base, s, j) as f32 + offset;
            }
        }
    }
    true
}

/// Scalar reference matvec: `out[r] = dot(row_r, x)` for `row_count` rows
/// starting at `row_start` inside a tensor whose rows live at
/// `data[row * row_bytes(cols) ..]`.  Same per-element decode+FMA order as
/// `dequant_row` (the factored forms round differently).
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
        for sb in 0..cols / Q3S_SUPERBLOCK {
            let base =
                &row[sb * Q3S_SUPERBLOCK_BYTES..sb * Q3S_SUPERBLOCK_BYTES + Q3S_SUPERBLOCK_BYTES];
            let d = f16_to_f32(u16::from_le_bytes([base[104], base[105]]));
            let dmin = f16_to_f32(u16::from_le_bytes([base[106], base[107]]));
            let m = f16_to_f32(u16::from_le_bytes([base[108], base[109]]));
            let xs = &x[sb * Q3S_SUPERBLOCK..sb * Q3S_SUPERBLOCK + Q3S_SUPERBLOCK];
            for s in 0..Q3S_SUBBLOCKS {
                let scale = d * nibble(base[96 + s / 2], s) as f32;
                let offset = m + dmin * nibble(base[100 + s / 2], s) as f32;
                let sub = &xs[s * 32..s * 32 + 32];
                for j in 0..32 {
                    acc += (scale * code_at(base, s, j) as f32 + offset) * sub[j];
                }
            }
        }
        out[r] = acc;
    }
    true
}

// ── Fused int8-input path (2026-11-11) ─────────────────────────────────────
// Same design as the Q2S fused path (see llm_q2s.rs's block comment): the
// input is int8-quantized once per matvec (per-sub-block scales), and the
// row dot expands into exact-int32 SDOTs over the FULL 3-bit codes:
//
//   dot = Σ_sb Σ_s a_s·[ d·sc[s]·cdot_s + (dmin·mn[s] + m)·qsum_s ]
//
// The hi plane's k-group-contiguous layout lets the NEON kernel rebuild the
// full codes as `lo2 | hi<<2` with one vtst+vand+vorr per k-group, then run
// the identical SDOT pair as Q2S.  Scalar and SDOT variants share the
// combine order and are bit-identical.

/// Scalar reference for the fused int8 row dot (same contract as
/// `llm_q2s::dot_row_int8_scalar`).
pub fn dot_row_int8_scalar(row: &[u8], cols: usize, q: &[i8], a_scales: &[f32]) -> Option<f32> {
    let rb = row_bytes(cols)?;
    if row.len() != rb || q.len() != cols || a_scales.len() != cols / 32 {
        return None;
    }
    let mut acc = 0.0f32;
    for sb in 0..cols / Q3S_SUPERBLOCK {
        let base =
            &row[sb * Q3S_SUPERBLOCK_BYTES..sb * Q3S_SUPERBLOCK_BYTES + Q3S_SUPERBLOCK_BYTES];
        let d = f16_to_f32(u16::from_le_bytes([base[104], base[105]]));
        let dmin = f16_to_f32(u16::from_le_bytes([base[106], base[107]]));
        let m = f16_to_f32(u16::from_le_bytes([base[108], base[109]]));
        let mut sb_acc = 0.0f32;
        for s in 0..Q3S_SUBBLOCKS {
            let mut cdot = 0i32;
            let mut qsum = 0i32;
            let qs = &q[sb * Q3S_SUPERBLOCK + s * 32..sb * Q3S_SUPERBLOCK + s * 32 + 32];
            for (j, &qv) in qs.iter().enumerate() {
                cdot += i32::from(qv) * code_at(base, s, j) as i32;
                qsum += i32::from(qv);
            }
            let sc = nibble(base[96 + s / 2], s) as f32;
            let mn = nibble(base[100 + s / 2], s) as f32;
            let a = a_scales[sb * Q3S_SUBBLOCKS + s];
            sb_acc += a * (d * sc * cdot as f32 + (dmin * mn + m) * qsum as f32);
        }
        acc += sb_acc;
    }
    Some(acc)
}

/// SDOT via inline asm — `vdotq_s32` is still unstable stdarch
/// (rust#117224); same idiom as `int8_gemm::sdot` / `llm_q2s::sdot`.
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

/// SDOT fused row dot.  `planes` is the `llm_q2s::deinterleave4` output for
/// the input (len `cols`) — the same k-group plane layout (the Q3S code
/// k-groups match Q2S's).  Bit-identical to [`dot_row_int8_scalar`].
/// Caller gate: `cpufeatures::has_dotprod()`.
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
        vorr_u8, vreinterpret_s8_u8, vshr_n_u8, vtst_u8,
    };
    let rb = row_bytes(cols)?;
    if row.len() != rb || planes.len() != cols || a_scales.len() != cols / 32 {
        return None;
    }
    let plane = cols / 4;
    let mask3 = vdup_n_u8(3);
    let ones = vdupq_n_s8(1);
    let fours = vdup_n_u8(4);
    // Lane b of the hi-plane byte holds the high bit of value 4b+k.
    let bitmask = vld1_u8([1u8, 2, 4, 8, 16, 32, 64, 128].as_ptr());
    let mut acc = 0.0f32;
    for sb in 0..cols / Q3S_SUPERBLOCK {
        let base =
            &row[sb * Q3S_SUPERBLOCK_BYTES..sb * Q3S_SUPERBLOCK_BYTES + Q3S_SUPERBLOCK_BYTES];
        let d = f16_to_f32(u16::from_le_bytes([base[104], base[105]]));
        let dmin = f16_to_f32(u16::from_le_bytes([base[106], base[107]]));
        let m = f16_to_f32(u16::from_le_bytes([base[108], base[109]]));
        let mut cdot_arr = [0i32; 8];
        let mut qsum_arr = [0i32; 8];
        for s in 0..Q3S_SUBBLOCKS {
            // Safety: sub-block lo codes at base[s*8..+8], hi bytes at
            // base[64+s*4..+4] — both in-bounds by the row-length check.
            let codes = unsafe { vld1_u8(base[s * 8..s * 8 + 8].as_ptr()) };
            // The hi dword is a 4-byte scalar read (no vector over-read
            // into the next sub-block's hi plane).
            let hw = u32::from_le_bytes(base[64 + s * 4..64 + s * 4 + 4].try_into().unwrap());
            let mut code = [
                vand_u8(codes, mask3),
                vand_u8(vshr_n_u8::<2>(codes), mask3),
                vand_u8(vshr_n_u8::<4>(codes), mask3),
                vshr_n_u8::<6>(codes),
            ];
            for (k, c) in code.iter_mut().enumerate() {
                // hi bit of group k = byte k of the sub-block's hi dword.
                let hb = vdup_n_u8((hw >> (k * 8)) as u8);
                // vtst → 0xFF where the bit is set; & 4 → the hi<<2 addend.
                let h4 = vand_u8(vtst_u8(hb, bitmask), fours);
                *c = vorr_u8(*c, h4);
            }
            let g01 = vcombine_s8(vreinterpret_s8_u8(code[0]), vreinterpret_s8_u8(code[1]));
            let g23 = vcombine_s8(vreinterpret_s8_u8(code[2]), vreinterpret_s8_u8(code[3]));
            let gb = sb * (Q3S_SUPERBLOCK / 4) + s * 8;
            // Safety: plane reads address 4-value groups (sub-block s of
            // superblock sb covers groups sb*64+s*8..+8), in-bounds by the
            // planes-length check.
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
        // Per-superblock vector combine (same structure as the Q2S kernel —
        // per-lane terms bit-identical to the scalar reference, the 8-term
        // sum pairwise).
        let mut sc_f = [0.0f32; 8];
        let mut mn_f = [0.0f32; 8];
        for s in 0..Q3S_SUBBLOCKS {
            sc_f[s] = nibble(base[96 + s / 2], s) as f32;
            mn_f[s] = nibble(base[100 + s / 2], s) as f32;
        }
        let sb_acc = {
            let cdot0 = vcvtq_f32_s32(vld1q_s32(cdot_arr.as_ptr()));
            let cdot1 = vcvtq_f32_s32(vld1q_s32(cdot_arr[4..].as_ptr()));
            let qsum0 = vcvtq_f32_s32(vld1q_s32(qsum_arr.as_ptr()));
            let qsum1 = vcvtq_f32_s32(vld1q_s32(qsum_arr[4..].as_ptr()));
            let sc0 = vld1q_f32(sc_f.as_ptr());
            let sc1 = vld1q_f32(sc_f[4..].as_ptr());
            let mn0 = vld1q_f32(mn_f.as_ptr());
            let mn1 = vld1q_f32(mn_f[4..].as_ptr());
            let a0 = vld1q_f32(a_scales.as_ptr().add(sb * Q3S_SUBBLOCKS));
            let a1 = vld1q_f32(a_scales.as_ptr().add(sb * Q3S_SUBBLOCKS + 4));
            let dv = vdupq_n_f32(d);
            let dminv = vdupq_n_f32(dmin);
            let mv = vdupq_n_f32(m);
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
// The Q3S twin of `llm_q2s::dot_row_int8_sdot_fast` (see that block comment
// for the measurement and the list of removed work): the per-sub-block
// input sum once per call, the input laid out sub-block-contiguous once per
// call, the eight code dots reduced with pairwise integer adds, the scale
// nibbles and the three f16 scales unpacked as vectors.  The hi plane is
// merged 16 lanes at a time (one table lookup per k-group pair) instead of
// four 8-lane steps.  Every integer is identical and the float combine is
// the same expression in the same order, so each row equals
// `dot_row_int8_sdot` bit for bit (`fast_sdot_matches_reference` host test).
// Helpers are duplicated from `llm_q2s` on purpose (leaf rule).

/// Widest input the fast kernel prepares on the stack (`OLMoE`: 2048, 1024).
pub const Q3S_FAST_MAX_COLS: usize = 4096;

/// Per-call input preparation, same layout as `llm_q2s::FastInput`.
pub struct FastInput {
    grouped: [i8; Q3S_FAST_MAX_COLS],
    qsum: [f32; Q3S_FAST_MAX_COLS / 32],
}

impl FastInput {
    /// `planes` is the `llm_q2s::deinterleave4` output, len `cols`.
    pub fn new(planes: &[i8], cols: usize) -> Option<Self> {
        if cols == 0
            || cols > Q3S_FAST_MAX_COLS
            || !cols.is_multiple_of(Q3S_SUPERBLOCK)
            || planes.len() != cols
        {
            return None;
        }
        let mut fi = FastInput {
            grouped: [0; Q3S_FAST_MAX_COLS],
            qsum: [0.0; Q3S_FAST_MAX_COLS / 32],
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

/// Four binary16 values to binary32 (FCVTL, base `AdvSIMD`).  Exact, so the
/// bits equal [`f16_to_f32`] for every non-NaN input; see
/// `llm_q2s::f16_hw_matches_sw`.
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

/// `llm moe-kernel fast|ref` (RAM-only): which SDOT row kernel
/// [`matvec_rows_int8`] uses.  Same bits either way.
static FAST_KERNEL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

pub fn fast_kernel_enabled() -> bool {
    FAST_KERNEL.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn set_fast_kernel_enabled(on: bool) {
    FAST_KERNEL.store(on, core::sync::atomic::Ordering::Relaxed);
}

/// Fast SDOT fused row dot: bit-identical to [`dot_row_int8_sdot`].
/// Caller gate: `cpufeatures::has_dotprod()`.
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
        vld1q_dup_u32, vld1q_f32, vld1q_s8, vld1q_u8, vmovl_u16, vmovl_u8, vmulq_f32, vorrq_u8,
        vpaddq_s32, vqtbl1q_u8, vreinterpret_u16_u8, vreinterpretq_s8_u8, vreinterpretq_u8_u32,
        vshr_n_u8, vshrq_n_u8, vtstq_u8, vzip1_u8, vzip2_u8,
    };
    const BITS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
    const IDX01: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1];
    const IDX23: [u8; 16] = [2, 2, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3, 3, 3];
    let rb = row_bytes(cols)?;
    if row.len() != rb || cols > Q3S_FAST_MAX_COLS || a_scales.len() != cols / 32 {
        return None;
    }
    // Safety (whole body): `row` is exactly `rb` bytes, so every superblock
    // window `base[0..110)` is in bounds (the hi plane is read 4 bytes at a
    // time, the scales as 8 bytes at 96 and at 102); `input` arrays are
    // sized for `Q3S_FAST_MAX_COLS >= cols`; `a_scales` has `cols / 32`
    // entries.
    unsafe {
        let mask3 = vdupq_n_u8(3);
        let fours = vdupq_n_u8(4);
        let mask15 = vdup_n_u8(0x0F);
        let bits = vld1q_u8(BITS.as_ptr());
        let idx01 = vld1q_u8(IDX01.as_ptr());
        let idx23 = vld1q_u8(IDX23.as_ptr());
        let zero = vdupq_n_s32(0);
        let grouped = input.grouped.as_ptr();
        let mut acc = 0.0f32;
        for sb in 0..cols / Q3S_SUPERBLOCK {
            let base = row.as_ptr().add(sb * Q3S_SUPERBLOCK_BYTES);
            // Bytes 102..110 as four u16: lane 0 = the last two `mn` bytes
            // (ignored), lanes 1..3 = d, dmin, m.
            let scal = fcvtl(vreinterpret_u16_u8(vld1_u8(base.add(102))));
            let mut v = [zero; Q3S_SUBBLOCKS];
            for (s, slot) in v.iter_mut().enumerate() {
                // Lo plane: c16 = [c, c >> 2]; masking gives k-groups 0, 1,
                // shifting by 4 first gives k-groups 2, 3.
                let c = vld1_u8(base.add(s * 8));
                let c16 = vcombine_u8(c, vshr_n_u8::<2>(c));
                let lo01 = vandq_u8(c16, mask3);
                let lo23 = vandq_u8(vshrq_n_u8::<4>(c16), mask3);
                // Hi plane: byte k of the sub-block's 4 bytes holds the high
                // bit of value 4b+k in bit b.  Spread byte k over lanes
                // b = 0..7 of its k-group, test bit b, keep 4 where set.
                let hw = vreinterpretq_u8_u32(vld1q_dup_u32(base.add(64 + s * 4).cast::<u32>()));
                let h01 = vandq_u8(vtstq_u8(vqtbl1q_u8(hw, idx01), bits), fours);
                let h23 = vandq_u8(vtstq_u8(vqtbl1q_u8(hw, idx23), bits), fours);
                let g01 = vreinterpretq_s8_u8(vorrq_u8(lo01, h01));
                let g23 = vreinterpretq_s8_u8(vorrq_u8(lo23, h23));
                let q = grouped.add((sb * Q3S_SUBBLOCKS + s) * 32);
                *slot = sdot(sdot(zero, g01, vld1q_s8(q)), g23, vld1q_s8(q.add(16)));
            }
            let cd0 = vpaddq_s32(vpaddq_s32(v[0], v[1]), vpaddq_s32(v[2], v[3]));
            let cd1 = vpaddq_s32(vpaddq_s32(v[4], v[5]), vpaddq_s32(v[6], v[7]));
            // Scale nibbles: bytes 96..100 hold sc[0..8], 100..104 hold
            // mn[0..8], low nibble = even index.
            let nb = vld1_u8(base.add(96));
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
            let qsum0 = vld1q_f32(input.qsum.as_ptr().add(sb * Q3S_SUBBLOCKS));
            let qsum1 = vld1q_f32(input.qsum.as_ptr().add(sb * Q3S_SUBBLOCKS + 4));
            let a0 = vld1q_f32(a_scales.as_ptr().add(sb * Q3S_SUBBLOCKS));
            let a1 = vld1q_f32(a_scales.as_ptr().add(sb * Q3S_SUBBLOCKS + 4));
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

/// Batched fused matvec — same contract as `llm_q2s::matvec_rows_int8`.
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
// Mirrors `llm_q2s::gemm_rows_int8_*` with the Q3S hi-plane merge in the
// unpack (one extra vtst+vand+vorr per k-group) — the codes unpack once per
// (row, sub-block) and each token adds one SDOT pair.

/// Token cap per GEMM call (stack accumulators; the engine tiles ≤ this).
pub const GEMM_INT8_MAX_M: usize = 64;

/// Scalar reference for [`gemm_rows_int8_sdot`]: per-token M=1 dots.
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

/// SDOT M-row kernel for Q3S.  `planes` = each token's `llm_q2s`-
/// `deinterleave4` output concatenated (m × cols).  Out:
/// `out[t*out_stride + out_col0 + r]` (stride/offset = pooled row chunks).
/// Caller gate: `cpufeatures::has_dotprod()`, m ≤ [`GEMM_INT8_MAX_M`].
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
        vorr_u8, vreinterpret_s8_u8, vshr_n_u8, vtst_u8,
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
    let fours = vdup_n_u8(4);
    let bitmask = vld1_u8([1u8, 2, 4, 8, 16, 32, 64, 128].as_ptr());
    let mut acc = [0.0f32; GEMM_INT8_MAX_M];
    let mut cdot_ts = [0i32; GEMM_INT8_MAX_M * 8];
    let mut qsum_ts = [0i32; GEMM_INT8_MAX_M * 8];
    for r in 0..row_count {
        acc[..m].fill(0.0);
        let row = &data[(row_start + r) * rb..(row_start + r) * rb + rb];
        for sb in 0..cols / Q3S_SUPERBLOCK {
            let base =
                &row[sb * Q3S_SUPERBLOCK_BYTES..sb * Q3S_SUPERBLOCK_BYTES + Q3S_SUPERBLOCK_BYTES];
            let d = f16_to_f32(u16::from_le_bytes([base[104], base[105]]));
            let dmin = f16_to_f32(u16::from_le_bytes([base[106], base[107]]));
            let mm = f16_to_f32(u16::from_le_bytes([base[108], base[109]]));
            let mut sc_f = [0.0f32; 8];
            let mut mn_f = [0.0f32; 8];
            for si in 0..Q3S_SUBBLOCKS {
                sc_f[si] = nibble(base[96 + si / 2], si) as f32;
                mn_f[si] = nibble(base[100 + si / 2], si) as f32;
            }
            for s in 0..Q3S_SUBBLOCKS {
                // Unpack the sub-block's full 3-bit codes ONCE (lo2 + hi).
                // Safety: sub-block codes are base[s*8..s*8+8] (in-bounds by
                // the row-length check); the hi dword is a 4-byte scalar
                // read (no vector over-read into the next sub-block).
                let codes = unsafe { vld1_u8(base[s * 8..s * 8 + 8].as_ptr()) };
                let hw = u32::from_le_bytes(base[64 + s * 4..64 + s * 4 + 4].try_into().unwrap());
                let mut code = [
                    vand_u8(codes, mask3),
                    vand_u8(vshr_n_u8::<2>(codes), mask3),
                    vand_u8(vshr_n_u8::<4>(codes), mask3),
                    vshr_n_u8::<6>(codes),
                ];
                for (k, c) in code.iter_mut().enumerate() {
                    let hb = vdup_n_u8((hw >> (k * 8)) as u8);
                    *c = vorr_u8(*c, vand_u8(vtst_u8(hb, bitmask), fours));
                }
                let g01 = vcombine_s8(vreinterpret_s8_u8(code[0]), vreinterpret_s8_u8(code[1]));
                let g23 = vcombine_s8(vreinterpret_s8_u8(code[2]), vreinterpret_s8_u8(code[3]));
                let gb = sb * (Q3S_SUPERBLOCK / 4) + s * 8;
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
            for t in 0..m {
                // Safety: arrays fully written above; a_scales token t,
                // superblock sb at t*(cols/32) + sb*8.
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

/// On-device Q3S compute selftest: synthetic buffer (LCG) through the
/// scalar reference and the fused int8 scalar path — same construction as
/// `llm_q2s::q2s_selftest` but self-contained here (the engine's q2s
/// selftest predates Q3S).  Returns (`max_abs_diff` vs the f32 scalar matvec,
/// passed).  The int8-input path differs from the f32 reference by the
/// input quantization — compared against a per-sub-block-quantized f32
/// reference (quantize → dequantize → f32 dot), so the tolerance is the
/// f32 accumulation noise, not the quant error.
pub fn q3s_selftest() -> (f32, bool) {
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
    for b in data.iter_mut() {
        *b = lcg() as u8;
    }
    // Sane f16 scalars (random bytes could be NaN/Inf).
    let f16_vals: [u16; 6] = [0x3C00, 0x3800, 0xC000, 0x3555, 0xBC00, 0x2A66];
    for r in 0..ROWS {
        for sb in 0..COLS / Q3S_SUPERBLOCK {
            let base = r * rb + sb * Q3S_SUPERBLOCK_BYTES;
            data[base + 104..base + 106].copy_from_slice(&f16_vals[(r + sb) % 6].to_le_bytes());
            data[base + 106..base + 108].copy_from_slice(&f16_vals[(r + sb + 2) % 6].to_le_bytes());
            data[base + 108..base + 110].copy_from_slice(&f16_vals[(r + sb + 4) % 6].to_le_bytes());
        }
    }
    let mut x = alloc::vec![0.0f32; COLS];
    for v in x.iter_mut() {
        *v = (lcg() >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0;
    }
    // Quantize the input per sub-block (the kernel contract).  Local copy of
    // `llm_q2s::quantize_input_blocks` — do NOT import (leaf rule, same as
    // the f16 decode above).
    let mut q = alloc::vec![0i8; COLS];
    let mut a_scales = alloc::vec![0.0f32; COLS / 32];
    for (b, chunk) in x.chunks_exact(32).enumerate() {
        let max_abs = chunk.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
        let a = if max_abs > 0.0 { max_abs / 127.0 } else { 1.0 };
        a_scales[b] = a;
        let inv = 1.0 / a;
        for (j, &v) in chunk.iter().enumerate() {
            let t = v * inv;
            let rounded = if t >= 0.0 {
                (t + 0.5) as i32
            } else {
                (t - 0.5) as i32
            };
            q[b * 32 + j] = rounded.clamp(-127, 127) as i8;
        }
    }
    // Dequantize the input back to f32 and run the f32 reference matvec on
    // THAT: the int8 kernel should then match within f32 noise.
    let mut xq = alloc::vec![0.0f32; COLS];
    for (i, &qv) in q.iter().enumerate() {
        xq[i] = a_scales[i / 32] * f32::from(qv);
    }
    let mut max_diff = 0.0f32;
    for r in 0..ROWS {
        let row = &data[r * rb..(r + 1) * rb];
        let mut ref_out = [0.0f32; 1];
        if !matvec_rows(row, COLS, 0, 1, &xq, &mut ref_out) {
            return (f32::NAN, false);
        }
        let Some(v) = dot_row_int8_scalar(row, COLS, &q, &a_scales) else {
            return (f32::NAN, false);
        };
        let diff = (v - ref_out[0]).abs();
        if diff > max_diff {
            max_diff = diff;
        }
    }
    // f32 reassociation noise only (the integer dots are exact); the Q2S
    // selftest's 1e-3 pin carries over.
    (max_diff, max_diff <= 1e-3)
}
