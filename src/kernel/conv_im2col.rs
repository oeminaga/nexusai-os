//! `Conv2D` lowering helpers for the `NXGraph` runtime: im2col, a naive direct
//! f32 reference convolution (test oracle), and 2D pooling.
//!
//! PURE module — `alloc`/`core` only.  No statics, no unsafe, no panics from
//! public API (bad argument combinations yield an empty `Vec`, never a
//! trap).  Kept host-mountable like `cgraph.rs`.
//!
//! Layout contract (shared byte-for-byte with the host compiler
//! `tools/onnx_to_nxgraph.py::_conv_patches`): activations are a single
//! image (M = 1) in `[C, H, W]` row-major; the im2col column matrix is
//! row-major `[out_h*out_w, C*k_h*k_w]` with each patch flattened in C-order
//! (channel, then kernel-y, then kernel-x).  The compiler flattens the
//! `[C_out, C_in, k_h, k_w]` conv weight to `[C_out, C_in*k_h*k_w]` in the
//! same order, so an im2col row dotted with a weight row is the convolution.

use alloc::vec::Vec;

/// Output spatial dims `(out_h, out_w)` for a conv/pool window, or `None`
/// when the window does not fit (the caller turns that into a shape error
/// instead of underflowing the `+1` below).
pub fn out_dims_2d(
    h: u32,
    w: u32,
    k_h: u32,
    k_w: u32,
    stride_h: u32,
    stride_w: u32,
    pad_h: u32,
    pad_w: u32,
) -> Option<(u32, u32)> {
    if k_h == 0 || k_w == 0 || stride_h == 0 || stride_w == 0 {
        return None;
    }
    let eh = h.checked_add(pad_h.checked_mul(2)?)?;
    let ew = w.checked_add(pad_w.checked_mul(2)?)?;
    if eh < k_h || ew < k_w {
        return None;
    }
    Some(((eh - k_h) / stride_h + 1, (ew - k_w) / stride_w + 1))
}

/// Lower one image to the im2col column matrix, row-major
/// `[out_h*out_w, c_in*k_h*k_w]`, zero-filled where the window overlaps
/// padding.  `input` is `[c_in, h, w]` row-major.
///
/// Returns an empty `Vec` when `input` is not exactly `c_in*h*w` elements or
/// the window geometry is invalid — `nxgraph` validates shapes before
/// calling, so the empty result only documents the defensive contract.
#[allow(clippy::too_many_arguments)]
pub fn im2col(
    input: &[f32],
    c_in: u32,
    h: u32,
    w: u32,
    k_h: u32,
    k_w: u32,
    stride_h: u32,
    stride_w: u32,
    pad_h: u32,
    pad_w: u32,
) -> Vec<f32> {
    let Some((out_h, out_w)) = out_dims_2d(h, w, k_h, k_w, stride_h, stride_w, pad_h, pad_w) else {
        return Vec::new();
    };
    let (c_in, h, w, k_h, k_w) = (
        c_in as usize,
        h as usize,
        w as usize,
        k_h as usize,
        k_w as usize,
    );
    if input.len() != c_in * h * w {
        return Vec::new();
    }
    let (out_h, out_w) = (out_h as usize, out_w as usize);
    let (sh, sw, ph, pw) = (
        stride_h as usize,
        stride_w as usize,
        pad_h as usize,
        pad_w as usize,
    );
    let patch = c_in * k_h * k_w;
    let mut cols = alloc::vec![0.0f32; out_h * out_w * patch];
    for oh in 0..out_h {
        for ow in 0..out_w {
            let row = &mut cols[(oh * out_w + ow) * patch..(oh * out_w + ow + 1) * patch];
            let mut idx = 0usize;
            for c in 0..c_in {
                let plane = &input[c * h * w..(c + 1) * h * w];
                for ky in 0..k_h {
                    // Source y = oh*stride + ky - pad; the padded border is
                    // already zero in `cols`, so only write in-bounds taps.
                    let Some(iy) = (oh * sh + ky).checked_sub(ph) else {
                        idx += k_w;
                        continue;
                    };
                    if iy >= h {
                        idx += k_w;
                        continue;
                    }
                    for kx in 0..k_w {
                        if let Some(ix) = (ow * sw + kx).checked_sub(pw) {
                            if ix < w {
                                row[idx] = plane[iy * w + ix];
                            }
                        }
                        idx += 1;
                    }
                }
            }
        }
    }
    cols
}

/// Naive direct f32 convolution — the host-test oracle for the im2col +
/// matvec lowering.  `input` is `[c_in, h, w]`, `weight` is
/// `[c_out, c_in*k_h*k_w]` flattened in the compiler's C-order patch layout,
/// `bias` (when present) has `c_out` entries.  Returns `[c_out*out_h*out_w]`
/// row-major, or an empty `Vec` on any shape mismatch.
#[allow(clippy::too_many_arguments)]
pub fn conv2d_f32_ref(
    input: &[f32],
    c_in: u32,
    h: u32,
    w: u32,
    c_out: u32,
    weight: &[f32],
    bias: Option<&[f32]>,
    k_h: u32,
    k_w: u32,
    stride_h: u32,
    stride_w: u32,
    pad_h: u32,
    pad_w: u32,
) -> Vec<f32> {
    let Some((out_h, out_w)) = out_dims_2d(h, w, k_h, k_w, stride_h, stride_w, pad_h, pad_w) else {
        return Vec::new();
    };
    let patch = (c_in * k_h * k_w) as usize;
    if input.len() != (c_in * h * w) as usize
        || weight.len() != c_out as usize * patch
        || bias.is_some_and(|b| b.len() != c_out as usize)
    {
        return Vec::new();
    }
    let cols = im2col(
        input, c_in, h, w, k_h, k_w, stride_h, stride_w, pad_h, pad_w,
    );
    let nsp = (out_h * out_w) as usize;
    let mut out = alloc::vec![0.0f32; c_out as usize * nsp];
    for co in 0..c_out as usize {
        let wrow = &weight[co * patch..(co + 1) * patch];
        for s in 0..nsp {
            let prow = &cols[s * patch..(s + 1) * patch];
            let mut acc = bias.map_or(0.0, |b| b[co]);
            for k in 0..patch {
                acc += wrow[k] * prow[k];
            }
            out[co * nsp + s] = acc;
        }
    }
    out
}

/// k×k pooling over one image `[c, h, w]` (no padding — the `NXGraph` op
/// record carries no pad attrs and the compiler rejects padded pooling).
/// `is_max` selects max-pooling, otherwise average.  Returns
/// `[c*out_h*out_w]`, empty on bad geometry.
#[allow(clippy::too_many_arguments)]
pub fn pool2d(
    input: &[f32],
    c: u32,
    h: u32,
    w: u32,
    k_h: u32,
    k_w: u32,
    stride_h: u32,
    stride_w: u32,
    is_max: bool,
) -> Vec<f32> {
    let Some((out_h, out_w)) = out_dims_2d(h, w, k_h, k_w, stride_h, stride_w, 0, 0) else {
        return Vec::new();
    };
    let (c, h, w, k_h, k_w) = (
        c as usize,
        h as usize,
        w as usize,
        k_h as usize,
        k_w as usize,
    );
    if input.len() != c * h * w {
        return Vec::new();
    }
    let (out_h, out_w) = (out_h as usize, out_w as usize);
    let (sh, sw) = (stride_h as usize, stride_w as usize);
    let mut out = alloc::vec![0.0f32; c * out_h * out_w];
    for ch in 0..c {
        let plane = &input[ch * h * w..(ch + 1) * h * w];
        for oh in 0..out_h {
            for ow in 0..out_w {
                let mut acc = if is_max { f32::NEG_INFINITY } else { 0.0 };
                for ky in 0..k_h {
                    for kx in 0..k_w {
                        let v = plane[(oh * sh + ky) * w + (ow * sw + kx)];
                        if is_max {
                            if v > acc {
                                acc = v;
                            }
                        } else {
                            acc += v;
                        }
                    }
                }
                out[(ch * out_h + oh) * out_w + ow] = if is_max {
                    acc
                } else {
                    acc / (k_h * k_w) as f32
                };
            }
        }
    }
    out
}

/// Global average pool over one image `[c, h, w]` → `[c]`.  Empty on bad
/// input (h or w zero, or length mismatch).
pub fn global_avg_pool(input: &[f32], c: u32, h: u32, w: u32) -> Vec<f32> {
    let (c, h, w) = (c as usize, h as usize, w as usize);
    if h == 0 || w == 0 || input.len() != c * h * w {
        return Vec::new();
    }
    let mut out = alloc::vec![0.0f32; c];
    let inv = 1.0 / (h * w) as f32;
    for ch in 0..c {
        let plane = &input[ch * h * w..(ch + 1) * h * w];
        let mut acc = 0.0f32;
        for &v in plane {
            acc += v;
        }
        out[ch] = acc * inv;
    }
    out
}
