//! Numerics primitives used by the LLM decoder.
//!
//! Kept as a leaf module (no kernel imports) so it can be `#[path]`-mounted
//! by host tests for direct unit testing.
//!
//! The only "kernel" import here is `crate::kernel::llm_model_arch::NormKind`
//! — itself a leaf enum with no kernel dependencies. Host tests `#[path]`-mount
//! `llm_model_arch.rs` under the same import path so this file builds in both
//! contexts unchanged.

#![allow(dead_code)]

use crate::kernel::llm_model_arch::NormKind;

/// NEON 4-lane `tanh(x)` for `x` clamped to `[-9, 9]`.  Uses the
/// identity `tanh(x) = (e^(2x) - 1) / (e^(2x) + 1)` over the already-
/// validated `exp_f32x4`.  Clamping to ±9 keeps `2x` inside the
/// exp helper's safe `[-87, 87]` domain and trims everything past
/// the saturation point — `tanh(9) ≈ 1.0` within f32 precision so
/// the clamp is numerically lossless.
///
/// Pinned by host test `tanhf_x4_matches_libm_tanhf_within_1e_5`.
/// Replaces hot scalar `libm::tanhf` calls in `apply_softcap` (256k
/// per Gemma 2 final-logit pass) and the GELU-tanh FFN path
/// (~240k per token across 26 layers).
#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub unsafe fn tanhf_x4(x: core::arch::aarch64::float32x4_t) -> core::arch::aarch64::float32x4_t {
    use core::arch::aarch64::{
        vaddq_f32, vdivq_f32, vdupq_n_f32, vmaxq_f32, vminq_f32, vmulq_f32, vsubq_f32,
    };
    // Safety: register-only NEON ops throughout; NEON is baseline on
    // aarch64 and the kernel enables FP/SIMD before entering Rust. The
    // exp_f32x4 call forwards the same register-only contract.
    unsafe {
        let xc = vminq_f32(vmaxq_f32(x, vdupq_n_f32(-9.0)), vdupq_n_f32(9.0));
        let two_x = vmulq_f32(xc, vdupq_n_f32(2.0));
        let e = exp_f32x4(two_x);
        let num = vsubq_f32(e, vdupq_n_f32(1.0));
        let den = vaddq_f32(e, vdupq_n_f32(1.0));
        vdivq_f32(num, den)
    }
}

/// Apply final/attention logit soft-capping: x = cap * tanh(x / cap).
/// Used by Gemma 2 (attn cap = 50, final cap = 30).
/// No-op when `cap == 0.0`.
///
/// `AArch64` path uses `tanhf_x4` over 4-lane NEON — the previous
/// scalar `libm::tanhf` loop dominated the final logit softcap pass
/// (~256k tanhf calls per Gemma 2 inference at vocab=256k).
#[inline]
pub fn apply_softcap(xs: &mut [f32], cap: f32) {
    if cap == 0.0 {
        return;
    }
    let inv = 1.0 / cap;
    #[cfg(target_arch = "aarch64")]
    // Safety: NEON is baseline on aarch64 (FP/SIMD enabled before Rust entry); loads/stores stay within the argument slices (n/simd_n bounds); register-only otherwise.
    unsafe {
        use core::arch::aarch64::{vdupq_n_f32, vld1q_f32, vmulq_f32, vst1q_f32};
        let n = xs.len();
        let simd_n = n / 4 * 4;
        let cap_v = vdupq_n_f32(cap);
        let inv_v = vdupq_n_f32(inv);
        let p = xs.as_mut_ptr();
        let mut i = 0usize;
        while i < simd_n {
            let x = vld1q_f32(p.add(i));
            let scaled = vmulq_f32(x, inv_v);
            let t = tanhf_x4(scaled);
            vst1q_f32(p.add(i), vmulq_f32(cap_v, t));
            i += 4;
        }
        for item in xs.iter_mut().take(n).skip(simd_n) {
            (*item) = cap * libm::tanhf((*item) * inv);
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    for x in xs.iter_mut() {
        *x = cap * libm::tanhf(*x * inv);
    }
}

/// NEON 4-lane `exp(x)` for `x` clamped to `[-87, 87]`.  Uses the same
/// range reduction + 8-term Taylor expansion as the scalar `libm_exp`
/// in `llm_engine`, so per-element error matches the scalar path within
/// ~1 ULP across the softmax operating range.
///
/// `pub` so host tests can verify the NEON path against the scalar
/// reference; the kernel calls it from `softmax_in_place`.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub unsafe fn exp_f32x4(x: core::arch::aarch64::float32x4_t) -> core::arch::aarch64::float32x4_t {
    use core::arch::aarch64::{
        vaddq_s32, vcvtnq_s32_f32, vcvtq_f32_s32, vdupq_n_f32, vdupq_n_s32, vfmaq_f32, vfmsq_f32,
        vmaxq_f32, vminq_f32, vmulq_f32, vreinterpretq_f32_s32, vshlq_n_s32,
    };
    const LN2: f32 = core::f32::consts::LN_2;
    const INV_LN2: f32 = core::f32::consts::LOG2_E;
    // Taylor coefficients 1/n! for n = 0..=8.
    const C0: f32 = 1.0;
    const C1: f32 = 1.0;
    const C2: f32 = 1.0 / 2.0;
    const C3: f32 = 1.0 / 6.0;
    const C4: f32 = 1.0 / 24.0;
    const C5: f32 = 1.0 / 120.0;
    const C6: f32 = 1.0 / 720.0;
    const C7: f32 = 1.0 / 5040.0;
    const C8: f32 = 1.0 / 40320.0;

    // Safety: register-only NEON range reduction; NEON baseline on aarch64.
    let (x, k_i, r) = unsafe {
        let x = vminq_f32(vmaxq_f32(x, vdupq_n_f32(-87.0)), vdupq_n_f32(87.0));
        let k_i = vcvtnq_s32_f32(vmulq_f32(x, vdupq_n_f32(INV_LN2)));
        let k_f = vcvtq_f32_s32(k_i);
        (x, k_i, vfmsq_f32(x, k_f, vdupq_n_f32(LN2)))
    };

    // Safety: register-only NEON splat; NEON baseline on aarch64.
    let mut y = unsafe { vdupq_n_f32(C8) };
    // Safety: register-only NEON Taylor chain.
    unsafe {
        y = vfmaq_f32(vdupq_n_f32(C7), y, r);
        y = vfmaq_f32(vdupq_n_f32(C6), y, r);
        y = vfmaq_f32(vdupq_n_f32(C5), y, r);
        y = vfmaq_f32(vdupq_n_f32(C4), y, r);
        y = vfmaq_f32(vdupq_n_f32(C3), y, r);
        y = vfmaq_f32(vdupq_n_f32(C2), y, r);
        y = vfmaq_f32(vdupq_n_f32(C1), y, r);
        y = vfmaq_f32(vdupq_n_f32(C0), y, r);
    }

    // Safety: register-only exponent reconstruction + final multiply.
    unsafe {
        let pow2_k = vreinterpretq_f32_s32(vshlq_n_s32(vaddq_s32(k_i, vdupq_n_s32(127)), 23));
        vmulq_f32(y, pow2_k)
    }
}

/// GELU activation with the tanh approximation:
///   y = 0.5 * x * (1 + tanh(sqrt(2/π) * (x + 0.044715 * x^3)))
/// Matches torch.nn.functional.gelu(x, approximate="tanh"). Used by Gemma 2 FFN.
#[inline]
pub fn gelu_tanh(x: f32) -> f32 {
    const C: f32 = 0.797_884_6_f32; // sqrt(2/π)
    let x3 = x * x * x;
    0.5 * x * (1.0 + libm::tanhf(C * (x + 0.044_715 * x3)))
}

/// 4-chain f32×f16 dot product.  `a` is f32, `b` is packed
/// little-endian fp16 (u16 bits per element).  Uses four parallel
/// FMA accumulator chains so the loop-carried dependency depth is 1
/// (Apple M-series FMA latency is ~4 cycles with 4/cycle throughput
/// — depth-1 chains run at peak, depth-2 chains stall at ~50%).
///
/// Used by `llm_engine::dot_f16_row` for the F16 `lm_head` matvec hot
/// path (Gemma 2 vocab 256k × dim 2304 = ~590M element-ops per
/// token).  Wider per-iteration than the single-chain
/// `dot_f32_f16_neon` in `llm_engine`, which services shorter F16 KV
/// cache reads where ILP matters less.
///
/// Pinned by host test `dot_f32_f16_wide_matches_scalar`.
#[inline]
pub fn dot_f32_f16_wide(a: &[f32], b: &[u16]) -> f32 {
    let n = a.len().min(b.len());
    #[cfg(target_arch = "aarch64")]
    // Safety: NEON is baseline on aarch64 (FP/SIMD enabled before Rust entry); loads/stores stay within the argument slices (n/simd_n bounds); register-only otherwise.
    unsafe {
        use core::arch::aarch64::{
            float32x4_t, vaddq_f32, vaddvq_f32, vdupq_n_f32, vfmaq_f32, vld1_u16, vld1q_f32,
        };
        let ap = a.as_ptr();
        let bp = b.as_ptr();
        let simd_n = n / 16 * 16;
        let mut acc0 = vdupq_n_f32(0.0);
        let mut acc1 = vdupq_n_f32(0.0);
        let mut acc2 = vdupq_n_f32(0.0);
        let mut acc3 = vdupq_n_f32(0.0);
        let mut i = 0usize;
        while i < simd_n {
            let b0 = vld1_u16(bp.add(i));
            let b1 = vld1_u16(bp.add(i + 4));
            let b2 = vld1_u16(bp.add(i + 8));
            let b3 = vld1_u16(bp.add(i + 12));
            // FCVTL: 4 fp16 → 4 fp32, four parallel widenings.
            let w0: float32x4_t;
            let w1: float32x4_t;
            let w2: float32x4_t;
            let w3: float32x4_t;
            core::arch::asm!(
                "fcvtl {w0:v}.4s, {b0:v}.4h",
                "fcvtl {w1:v}.4s, {b1:v}.4h",
                "fcvtl {w2:v}.4s, {b2:v}.4h",
                "fcvtl {w3:v}.4s, {b3:v}.4h",
                b0 = in(vreg) b0, w0 = out(vreg) w0,
                b1 = in(vreg) b1, w1 = out(vreg) w1,
                b2 = in(vreg) b2, w2 = out(vreg) w2,
                b3 = in(vreg) b3, w3 = out(vreg) w3,
                options(nostack, pure, nomem),
            );
            acc0 = vfmaq_f32(acc0, w0, vld1q_f32(ap.add(i)));
            acc1 = vfmaq_f32(acc1, w1, vld1q_f32(ap.add(i + 4)));
            acc2 = vfmaq_f32(acc2, w2, vld1q_f32(ap.add(i + 8)));
            acc3 = vfmaq_f32(acc3, w3, vld1q_f32(ap.add(i + 12)));
            i += 16;
        }
        let mut acc = vaddvq_f32(vaddq_f32(vaddq_f32(acc0, acc1), vaddq_f32(acc2, acc3)));
        // Scalar tail — decode each remaining fp16 element manually.
        for j in simd_n..n {
            let bits = b[j];
            let f = fp16_bits_to_f32_scalar(bits);
            acc += f * a[j];
        }
        acc
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut acc = 0.0f32;
        for i in 0..n {
            acc += fp16_bits_to_f32_scalar(b[i]) * a[i];
        }
        acc
    }
}

/// Scalar IEEE 754 binary16 → binary32 conversion.  Mirrors the
/// `f16_to_f32` helper in `llm_engine`; duplicated here so the leaf
/// module has no kernel imports (callers of `dot_f32_f16_wide` can
/// be host-tested independently).
#[inline]
fn fp16_bits_to_f32_scalar(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) & 1;
    let exp = u32::from(bits >> 10) & 0x1F;
    let mant = u32::from(bits) & 0x3FF;
    let f32_bits = if exp == 0 {
        if mant == 0 {
            // ±0
            sign << 31
        } else {
            // Subnormal: normalise.
            let mut e: i32 = -14;
            let mut m = mant;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x3FF;
            (sign << 31) | (((e + 127) as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        // ±inf or NaN.
        (sign << 31) | 0xFF << 23 | (mant << 13)
    } else {
        // Normal range.
        (sign << 31) | ((exp + 127 - 15) << 23) | (mant << 13)
    };
    f32::from_bits(f32_bits)
}

/// Index of the maximum value in `values`.  Returns 0 for an empty
/// slice (caller checks above).  Used for greedy token sampling on
/// the final-logit pass — vocab=256k for Gemma 2 / Gemma 3, so the
/// scalar version did 256k f32 compares per token.  The NEON path
/// runs 4 parallel `(max, idx)` lanes then horizontally reduces.
#[inline]
pub fn argmax_f32(values: &[f32]) -> usize {
    if values.is_empty() {
        return 0;
    }
    #[cfg(target_arch = "aarch64")]
    // Safety: NEON is baseline on aarch64 (FP/SIMD enabled before Rust entry); loads/stores stay within the argument slices (n/simd_n bounds); register-only otherwise.
    unsafe {
        use core::arch::aarch64::{
            vaddq_u32, vbslq_f32, vbslq_u32, vcgtq_f32, vdupq_n_f32, vdupq_n_u32, vld1q_f32,
            vld1q_u32, vst1q_f32, vst1q_u32,
        };
        let n = values.len();
        let simd_n = n / 4 * 4;
        let p = values.as_ptr();
        // 4-lane parallel accumulators: max values + their indices.
        let mut max_v = vdupq_n_f32(f32::NEG_INFINITY);
        let mut max_i = vdupq_n_u32(0);
        let lane_offset = vld1q_u32([0u32, 1, 2, 3].as_ptr());
        let stride = vdupq_n_u32(4);
        let mut base = vld1q_u32([0u32, 1, 2, 3].as_ptr());
        let mut i = 0usize;
        while i < simd_n {
            let v = vld1q_f32(p.add(i));
            // mask = "v > max_v" lane-wise, all-ones in beats max
            let gt = vcgtq_f32(v, max_v);
            max_v = vbslq_f32(gt, v, max_v);
            max_i = vbslq_u32(gt, base, max_i);
            base = vaddq_u32(base, stride);
            i += 4;
        }
        // Horizontal reduce.  Store the lanes, walk linearly — 4
        // compares beats a SIMD-horizontal-max followed by an index
        // lookup since the indices are tiny.
        let mut buf_v = [0.0_f32; 4];
        let mut buf_i = [0u32; 4];
        vst1q_f32(buf_v.as_mut_ptr(), max_v);
        vst1q_u32(buf_i.as_mut_ptr(), max_i);
        let mut best_v = buf_v[0];
        let mut best_i = buf_i[0] as usize;
        for k in 1..4 {
            if buf_v[k] > best_v {
                best_v = buf_v[k];
                best_i = buf_i[k] as usize;
            }
        }
        // Scalar tail for non-stride-aligned remainders.
        for (j, item) in values.iter().enumerate().take(n).skip(simd_n) {
            if (*item) > best_v {
                best_v = *item;
                best_i = j;
            }
        }
        // Defensive: also compare against the first element, since the
        // SIMD accumulator started at -inf and a malformed input of
        // all -inf would leave best_v == -inf with best_i == 0 — which
        // is fine.  No additional check needed.
        let _ = lane_offset; // (silence unused-var warning on aarch64 path)
        best_i
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut best_index = 0usize;
        let mut best_value = f32::NEG_INFINITY;
        for (index, &value) in values.iter().enumerate() {
            if value > best_value {
                best_index = index;
                best_value = value;
            }
        }
        best_index
    }
}

/// `SiLU` activation (Swish-1): `silu(x) = x * sigmoid(x) = x / (1 + exp(-x))`.
/// Plain scalar reference — the FFN hot path uses `silu_mul_in_place`
/// below, which vectorises this via `exp_f32x4`.  Kept as a separate
/// function for the non-aarch64 fallback and any scalar caller.
#[inline]
pub fn silu(x: f32) -> f32 {
    x / (1.0 + libm::expf(-x))
}

/// Fused `out[i] = silu(out[i]) * gate[i]` — the `SwiGLU` FFN gate
/// activation used by every Llama-family model (`TinyLlama`, Llama 3.2,
/// Qwen 2.5, Qwen 2.5 Coder, Phi-3.5).  The previous implementation
/// in `llm_engine::silu_mul_f32_neon` was misnamed: it was actually a
/// scalar `for` loop calling `libm_exp` per element.  Every non-Gemma
/// token paid ~150-380k scalar exp calls in this loop alone (26-32
/// layers × `hidden_dim` 5632-14336).  This NEON version uses
/// `exp_f32x4` over 4 lanes — same Taylor poly as the validated
/// softmax exp, so accuracy is identical to the scalar reference
/// within ~1 ULP.
///
/// The earlier fast-exp regression that froze the FFN was a degree-5
/// poly without range reduction.  `exp_f32x4`'s Cody-Waite range
/// reduction + 8-term Taylor matches the scalar `libm::expf` to
/// within 1e-5 (pinned by `exp_f32x4_matches_scalar_exp_within_1e_5`),
/// so re-enabling vectorisation here is safe.
#[inline]
pub fn silu_mul_in_place(out: &mut [f32], gate: &[f32]) {
    let n = out.len().min(gate.len());
    #[cfg(target_arch = "aarch64")]
    // Safety: NEON is baseline on aarch64 (FP/SIMD enabled before Rust entry); loads/stores stay within the argument slices (n/simd_n bounds); register-only otherwise.
    unsafe {
        use core::arch::aarch64::{
            vaddq_f32, vdivq_f32, vdupq_n_f32, vld1q_f32, vmulq_f32, vst1q_f32, vsubq_f32,
        };
        let op = out.as_mut_ptr();
        let gp = gate.as_ptr();
        let simd_n = n / 4 * 4;
        let one = vdupq_n_f32(1.0);
        let zero = vdupq_n_f32(0.0);
        let mut i = 0usize;
        while i < simd_n {
            let x = vld1q_f32(op.add(i));
            let g = vld1q_f32(gp.add(i));
            // silu(x) = x / (1 + exp(-x))
            let neg_x = vsubq_f32(zero, x);
            let e = exp_f32x4(neg_x);
            let denom = vaddq_f32(one, e);
            let silu = vdivq_f32(x, denom);
            vst1q_f32(op.add(i), vmulq_f32(silu, g));
            i += 4;
        }
        for j in simd_n..n {
            out[j] = silu(out[j]) * gate[j];
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    for i in 0..n {
        out[i] = silu(out[i]) * gate[i];
    }
}

/// Fused `out[i] = max(out[i], 0)^2 * gate[i]` (`BitNet` b1.58 FFN gate,
/// 2026-12-23).  Plain arithmetic, so the compiler vectorizes it; the
/// explicit comparison turns a NaN into 0 exactly as `f32::max` would.
#[inline]
pub fn relu2_mul_in_place(out: &mut [f32], gate: &[f32]) {
    for (x, &g) in out.iter_mut().zip(gate) {
        let r = if *x > 0.0 { *x } else { 0.0 };
        *x = r * r * g;
    }
}

/// Fused `out[i] = gelu_tanh(out[i]) * gate[i]` over a pair of equal-
/// length slices.  This is the `GeGLU` activation Gemma 2 uses on the
/// FFN gate path; the previous implementation was a scalar `for` loop
/// with `libm::tanhf` per iteration — over 240k tanhf calls per Gemma
/// 2 token (26 layers × `hidden_dim` 9216).  The NEON path replaces each
/// inner `libm::tanhf` with one `tanhf_x4` call across 4 lanes.
///
/// Pinned by host test `gelu_tanh_mul_in_place_matches_scalar`.
#[inline]
pub fn gelu_tanh_mul_in_place(out: &mut [f32], gate: &[f32]) {
    let n = out.len().min(gate.len());
    #[cfg(target_arch = "aarch64")]
    // Safety: NEON is baseline on aarch64 (FP/SIMD enabled before Rust entry); loads/stores stay within the argument slices (n/simd_n bounds); register-only otherwise.
    unsafe {
        use core::arch::aarch64::{
            vaddq_f32, vdupq_n_f32, vfmaq_f32, vld1q_f32, vmulq_f32, vst1q_f32,
        };
        let op = out.as_mut_ptr();
        let gp = gate.as_ptr();
        let simd_n = n / 4 * 4;
        // GELU-tanh constants.
        let c = vdupq_n_f32(0.797_884_6_f32); // sqrt(2/π)
        let coef = vdupq_n_f32(0.044_715_f32);
        let half = vdupq_n_f32(0.5);
        let one = vdupq_n_f32(1.0);
        let mut i = 0usize;
        while i < simd_n {
            let x = vld1q_f32(op.add(i));
            let g = vld1q_f32(gp.add(i));
            // x3 = x * x * x; arg = c * (x + coef * x3)
            let x2 = vmulq_f32(x, x);
            let x3 = vmulq_f32(x2, x);
            let arg = vmulq_f32(c, vfmaq_f32(x, coef, x3));
            let t = tanhf_x4(arg);
            // gelu = 0.5 * x * (1 + t);  out = gelu * gate
            let gelu = vmulq_f32(vmulq_f32(half, x), vaddq_f32(one, t));
            vst1q_f32(op.add(i), vmulq_f32(gelu, g));
            i += 4;
        }
        for j in simd_n..n {
            out[j] = gelu_tanh(out[j]) * gate[j];
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    for i in 0..n {
        out[i] = gelu_tanh(out[i]) * gate[i];
    }
}

/// Scalar in-place `RMSNorm` with norm-kind dispatch.
///
/// Both kinds compute `x = x * inv_rms * w`.  Gemma 2's reference forward
/// in HF transformers uses `(1 + weight_param)` against a parameter that
/// is initialised to zero, but llama.cpp's GGUF converter folds the `+ 1`
/// into the stored tensor at convert time — so the GGUF weight is already
/// `(1 + weight_param)`.  Applying `(1 + w)` here would double-count the
/// shift, doubling the post-norm magnitude and corrupting every Gemma 2
/// layer (symptom: model predicts digits/markup soup instead of words).
///
/// `NormKind::RmsnormGemma` is kept as a distinct variant so the eps and
/// scaling decisions stay archive-tagged (Gemma uses eps = 1e-6; Llama-
/// family the engine's existing 1e-5).  Both branches do the same math
/// on the weight; only the epsilon differs.
#[inline]
pub fn rmsnorm_in_place(x: &mut [f32], weight: &[f32], kind: NormKind) {
    let n = x.len();
    if n == 0 {
        return;
    }
    let eps = match kind {
        NormKind::Rmsnorm => 1e-5_f32,
        NormKind::RmsnormGemma => 1e-6_f32,
    };

    #[cfg(target_arch = "aarch64")]
    // Safety: NEON is baseline on aarch64 (FP/SIMD enabled before Rust entry); loads/stores stay within the argument slices (n/simd_n bounds); register-only otherwise.
    unsafe {
        use core::arch::aarch64::{
            vaddq_f32, vaddvq_f32, vdupq_n_f32, vfmaq_f32, vld1q_f32, vmulq_f32, vst1q_f32,
        };
        let xp = x.as_mut_ptr();
        let wp = weight.as_ptr();
        let simd_n = n / 16 * 16;

        // Sum of squares: 4 parallel FMA accumulator chains so the
        // loop-carried dependency depth stays at 1.  Apple M-series
        // FMA throughput is 4 / cycle with ~4-cycle latency, so
        // depth-1 chains run at peak.  Per-norm cost on Gemma 2 was
        // 2304 scalar mul-adds via the previous loop; this brings it
        // down to ~144 vector ops with 4× ILP — roughly an order of
        // magnitude.  Across 26 layers × 4 norms × per-token, that
        // is the bulk of the Gemma 2 inference scalar tax.
        let mut acc0 = vdupq_n_f32(0.0);
        let mut acc1 = vdupq_n_f32(0.0);
        let mut acc2 = vdupq_n_f32(0.0);
        let mut acc3 = vdupq_n_f32(0.0);
        let mut i = 0usize;
        while i < simd_n {
            let v0 = vld1q_f32(xp.add(i));
            let v1 = vld1q_f32(xp.add(i + 4));
            let v2 = vld1q_f32(xp.add(i + 8));
            let v3 = vld1q_f32(xp.add(i + 12));
            acc0 = vfmaq_f32(acc0, v0, v0);
            acc1 = vfmaq_f32(acc1, v1, v1);
            acc2 = vfmaq_f32(acc2, v2, v2);
            acc3 = vfmaq_f32(acc3, v3, v3);
            i += 16;
        }
        let mut ss = vaddvq_f32(vaddq_f32(vaddq_f32(acc0, acc1), vaddq_f32(acc2, acc3)));
        for item in x.iter().take(n).skip(simd_n) {
            ss += (*item) * (*item);
        }
        let inv = 1.0 / libm::sqrtf(ss / n as f32 + eps);
        let inv_v = vdupq_n_f32(inv);

        // Scale + multiply by weight, same 4-way unroll for ILP.
        let mut i = 0usize;
        while i < simd_n {
            let xv0 = vld1q_f32(xp.add(i));
            let xv1 = vld1q_f32(xp.add(i + 4));
            let xv2 = vld1q_f32(xp.add(i + 8));
            let xv3 = vld1q_f32(xp.add(i + 12));
            let wv0 = vld1q_f32(wp.add(i));
            let wv1 = vld1q_f32(wp.add(i + 4));
            let wv2 = vld1q_f32(wp.add(i + 8));
            let wv3 = vld1q_f32(wp.add(i + 12));
            vst1q_f32(xp.add(i), vmulq_f32(vmulq_f32(xv0, inv_v), wv0));
            vst1q_f32(xp.add(i + 4), vmulq_f32(vmulq_f32(xv1, inv_v), wv1));
            vst1q_f32(xp.add(i + 8), vmulq_f32(vmulq_f32(xv2, inv_v), wv2));
            vst1q_f32(xp.add(i + 12), vmulq_f32(vmulq_f32(xv3, inv_v), wv3));
            i += 16;
        }
        for j in simd_n..n {
            x[j] = x[j] * inv * weight[j];
        }
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut ss = 0.0_f32;
        for &v in x.iter() {
            ss += v * v;
        }
        let inv = 1.0 / libm::sqrtf(ss / n as f32 + eps);
        for i in 0..n {
            x[i] = x[i] * inv * weight[i];
        }
    }
}

/// Slice one layer's weights out of an OPTIONAL per-layer norm array
/// (`post_attn_rms` / `post_ffn_rms`, Gemma-2-only), returning `None` when
/// the array is unpopulated.  Board evidence 2026-10-06 (`DigiCyst`, panic
/// at `llm_engine.rs:9708)`: the batched-prefill tile loop sliced
/// `weights[layer*dim .. layer*dim+dim]` OUTSIDE the non-empty check that
/// `forward_token` wraps around the same arrays — on Qwen/Llama/Phi packs
/// these are EMPTY boxes, so the slice panicked (`range end index 1536 out
/// of range for slice of length 0`) instead of taking the no-norm path.
/// `get()` also fails closed (None) on a short/malformed array instead of
/// panicking.  `None` MUST mean "skip the norm" — exactly the non-Gemma-2
/// semantics — never a silent wrong-value path.
#[inline]
pub fn optional_layer_norm_weights(weights: &[f32], layer: usize, dim: usize) -> Option<&[f32]> {
    if weights.is_empty() {
        return None;
    }
    let start = layer.checked_mul(dim)?;
    let end = start.checked_add(dim)?;
    weights.get(start..end)
}
