//! Symmetric per-tensor int8 activation quantiser — pure scalar leaf
//! (2026-11-15, `NXGraph` real-ViT support).
//!
//! PURE (`core` only, no unsafe) so the host test crate can mount the REAL
//! code beside `nxgraph.rs`.  It exists because the board's quantiser,
//! `drivers::npu::int8_quant::quantize_symmetric_int8`, lives in a driver
//! module the host cannot mount, and `nxgraph::Int8CpuBackend` — the host
//! twin of the board's W8A8 arithmetic — must produce the same int8 codes or
//! every quantization-quality figure measured on the host is about a
//! different numeric family than the one the device runs.
//!
//! ── Contract (identical to the NPU-side scalar reference `quant_one`) ────
//! `scale = max|x| / 127` (all-zero input → `scale = 1.0`, so a blank tile
//! row quantises to zeros and never divides by zero); `inv = 1 / scale`;
//! `q = clamp((x·inv ± 0.5) as i32, ±127)` — round half AWAY from zero,
//! truncation toward zero after the ±0.5 (FCVTZS on the NEON path).
//!
//! The NPU-side function is deliberately NOT rewired to call this leaf: it
//! is an incident-hardened NEON hot path shared with the LLM decode.  The
//! two are pinned together on-target instead — `nxgraph_npu::
//! run_selftest_vit` compares codes and scale on the baked selftest input
//! (`make test-nxgraph`).

/// Quantise `xs` into `q_out` and return `scale` such that
/// `xs[i] ≈ q_out[i] as f32 * scale`.  Writes `min(xs.len(), q_out.len())`
/// codes.
pub fn quantize_symmetric_int8(xs: &[f32], q_out: &mut [i8]) -> f32 {
    let mut max_abs = 0.0f32;
    for &x in xs {
        let a = if x < 0.0 { -x } else { x };
        if a > max_abs {
            max_abs = a;
        }
    }
    let scale = if max_abs > 0.0 { max_abs / 127.0 } else { 1.0 };
    let inv = 1.0 / scale;
    for (q, &x) in q_out.iter_mut().zip(xs) {
        let v = x * inv;
        let rounded = if v >= 0.0 {
            (v + 0.5) as i32
        } else {
            (v - 0.5) as i32
        };
        *q = rounded.clamp(-127, 127) as i8;
    }
    scale
}
