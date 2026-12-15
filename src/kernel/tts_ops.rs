//! CPU ops for VITS TTS inference — leaf module, zero kernel dependencies,
//! host-testable. f32 activations, channel-major `[ch][time]` layout,
//! PyTorch/ONNX weight layouts and padding semantics.
//!
//! Scalar-first: correctness over speed. NEON variants are deferred until
//! synthesis latency (Task 7) proves the scalar path is the bottleneck.

#![allow(dead_code)]

/// VITS `LayerNorm` normalizes over the CHANNEL axis at each timestep.
pub fn layer_norm(x: &mut [f32], time: usize, channels: usize, gamma: &[f32], beta: &[f32]) {
    for t in 0..time {
        let mut mean = 0f32;
        for c in 0..channels {
            mean += x[c * time + t];
        }
        mean /= channels as f32;
        let mut var = 0f32;
        for c in 0..channels {
            let d = x[c * time + t] - mean;
            var += d * d;
        }
        let inv = 1.0 / libm::sqrtf((var / channels as f32) + 1e-5);
        for c in 0..channels {
            let v = (x[c * time + t] - mean) * inv;
            x[c * time + t] = v * gamma[c] + beta[c];
        }
    }
}

/// `out_time = time + 2*pad - dilation*(kernel-1)`. Weight layout:
/// `[out_ch][in_ch/groups][kernel]` (PyTorch/ONNX Conv1d).
pub fn conv1d(
    input: &[f32],
    in_ch: usize,
    time: usize,
    weight: &[f32],
    bias: Option<&[f32]>,
    out_ch: usize,
    kernel: usize,
    dilation: usize,
    pad: usize,
    groups: usize,
    out: &mut [f32],
) -> usize {
    let out_time = time + 2 * pad - dilation * (kernel - 1);
    let icg = in_ch / groups;
    let ocg = out_ch / groups;
    for oc in 0..out_ch {
        let g = oc / ocg;
        for ot in 0..out_time {
            let mut acc = bias.map_or(0f32, |b| b[oc]);
            for ic in 0..icg {
                let w_base = (oc * icg + ic) * kernel;
                let x_base = (g * icg + ic) * time;
                for k in 0..kernel {
                    let it = ot + k * dilation;
                    if it >= pad && it - pad < time {
                        acc += weight[w_base + k] * input[x_base + (it - pad)];
                    }
                }
            }
            out[oc * out_time + ot] = acc;
        }
    }
    out_time
}

/// `out_time = (time-1)*stride + kernel - 2*pad`. Weight layout:
/// `[in_ch][out_ch][kernel]` (PyTorch/ONNX `ConvTranspose1d`).
pub fn conv_transpose1d(
    input: &[f32],
    in_ch: usize,
    time: usize,
    weight: &[f32],
    bias: Option<&[f32]>,
    out_ch: usize,
    kernel: usize,
    stride: usize,
    pad: usize,
    out: &mut [f32],
) -> usize {
    let out_time = (time - 1) * stride + kernel - 2 * pad;
    for oc in 0..out_ch {
        let b = bias.map_or(0f32, |b| b[oc]);
        for v in &mut out[oc * out_time..(oc + 1) * out_time] {
            *v = b;
        }
    }
    for ic in 0..in_ch {
        for oc in 0..out_ch {
            let w_base = (ic * out_ch + oc) * kernel;
            for t in 0..time {
                let x = input[ic * time + t];
                for k in 0..kernel {
                    let ot = t * stride + k;
                    if ot >= pad && ot - pad < out_time {
                        out[oc * out_time + (ot - pad)] += weight[w_base + k] * x;
                    }
                }
            }
        }
    }
    out_time
}

/// Row-major `a[m][k] @ b[k][n] = out[m][n]`.
pub fn matmul(a: &[f32], m: usize, k: usize, b: &[f32], n: usize, out: &mut [f32]) {
    for i in 0..m {
        for j in 0..n {
            let mut acc = 0f32;
            for p in 0..k {
                acc += a[i * k + p] * b[p * n + j];
            }
            out[i * n + j] = acc;
        }
    }
}

pub fn leaky_relu(x: &mut [f32], slope: f32) {
    for v in x.iter_mut() {
        if *v < 0.0 {
            *v *= slope;
        }
    }
}

pub fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + libm_expf(-x))
}

pub fn tanh_approx(x: f32) -> f32 {
    let e2 = libm_expf(2.0 * x);
    (e2 - 1.0) / (e2 + 1.0)
}

// Mirrors llm_numerics::silu / rmsnorm_in_place's non-aarch64 scalar path,
// which calls `libm::expf` directly — leaf modules cannot import kernel
// modules, but `libm` is an external no_std crate (already a project
// dependency), so this is not a private-function copy, just the same
// call, kept scalar-only per the Task 3 brief (NEON deferred to Task 7).
#[inline]
fn libm_expf(x: f32) -> f32 {
    libm::expf(x)
}
