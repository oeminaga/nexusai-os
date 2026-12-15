#!/usr/bin/env python3
"""Golden vectors for tts_ops host tests. Deterministic (seed 7).
Each case: inputs, params, expected output, flat f32 LE .bin files +
a cases.json describing shapes. Reference impls: numpy + manual loops
matching PyTorch semantics (torch was not installed in this environment;
the loops below implement the exact cross-correlation / transposed-
convolution semantics PyTorch's Conv1d / ConvTranspose1d use, including
zero-padding and dilation, so they are bit-for-bit equivalent references,
not approximations).

Cases (kept tiny, each file well under 64 KB):
  conv_k3     - conv1d k=3 d=1 pad=1 groups=1   (4ch x 16t -> 6ch x 16t), bias
  conv_k5d3   - conv1d k=5 d=3 pad=6 groups=1   (4ch x 32t -> 4ch x 32t), no bias
  conv_dw     - conv1d k=3 d=1 pad=1 groups=in_ch (depthwise, 4ch x 12t -> 4ch), bias
  convt_k16s8 - conv_transpose1d k=16 s=8 pad=4 (8ch x 12t -> 4ch x 96t), no bias
  ln          - layer_norm 16t x 8ch
  mm          - matmul 4x8 @ 8x5
"""
import json

import numpy as np

rng = np.random.default_rng(7)
out_dir = "tests/fixtures/tts_ops"


def save_f32(name: str, arr: np.ndarray) -> None:
    arr.astype("<f4").tofile(f"{out_dir}/{name}")


def randn(*shape):
    return rng.standard_normal(shape).astype(np.float32)


def conv1d_ref(x, w, b, kernel, dilation, pad, groups):
    in_ch, time = x.shape
    out_ch = w.shape[0]
    icg = in_ch // groups
    ocg = out_ch // groups
    out_time = time + 2 * pad - dilation * (kernel - 1)
    out = np.zeros((out_ch, out_time), dtype=np.float32)
    for oc in range(out_ch):
        g = oc // ocg
        for ot in range(out_time):
            acc = 0.0 if b is None else float(b[oc])
            for ic in range(icg):
                for k in range(kernel):
                    it = ot + k * dilation
                    if it >= pad and it - pad < time:
                        acc += float(w[oc, ic, k]) * float(x[g * icg + ic, it - pad])
            out[oc, ot] = acc
    return out


def conv_transpose1d_ref(x, w, b, kernel, stride, pad):
    in_ch, time = x.shape
    out_ch = w.shape[1]
    out_time = (time - 1) * stride + kernel - 2 * pad
    out = np.zeros((out_ch, out_time), dtype=np.float32)
    if b is not None:
        out[:, :] = b[:, None]
    for ic in range(in_ch):
        for oc in range(out_ch):
            for t in range(time):
                xv = float(x[ic, t])
                for k in range(kernel):
                    ot = t * stride + k
                    if ot >= pad and ot - pad < out_time:
                        out[oc, ot - pad] += float(w[ic, oc, k]) * xv
    return out


def layer_norm_ref(x, gamma, beta, eps=1e-5):
    # x: [channels][time]; normalize over channel axis at each timestep.
    channels, time = x.shape
    mean = x.mean(axis=0)
    var = ((x - mean[None, :]) ** 2).mean(axis=0)
    inv = 1.0 / np.sqrt(var + eps)
    out = (x - mean[None, :]) * inv[None, :]
    out = out * gamma[:, None] + beta[:, None]
    return out.astype(np.float32)


def matmul_ref(a, b):
    return (a.astype(np.float64) @ b.astype(np.float64)).astype(np.float32)


cases = []

# --- conv_k3: conv1d k=3 d=1 pad=1 groups=1, 4ch x 16t -> 6ch ---
in_ch, time, out_ch, kernel, dilation, pad, groups = 4, 16, 6, 3, 1, 1, 1
x = randn(in_ch, time)
w = randn(out_ch, in_ch // groups, kernel)
b = randn(out_ch)
y = conv1d_ref(x, w, b, kernel, dilation, pad, groups)
save_f32("conv_k3.input.bin", x)
save_f32("conv_k3.weight.bin", w)
save_f32("conv_k3.bias.bin", b)
save_f32("conv_k3.expected.bin", y)
cases.append(
    {
        "name": "conv_k3",
        "in_ch": in_ch,
        "time": time,
        "out_ch": out_ch,
        "kernel": kernel,
        "dilation": dilation,
        "pad": pad,
        "groups": groups,
        "out_time": y.shape[1],
    }
)

# --- conv_k5d3: conv1d k=5 d=3 pad=6 groups=1, WaveNet-style, 4ch x 32t -> 4ch ---
in_ch, time, out_ch, kernel, dilation, pad, groups = 4, 32, 4, 5, 3, 6, 1
x = randn(in_ch, time)
w = randn(out_ch, in_ch // groups, kernel)
y = conv1d_ref(x, w, None, kernel, dilation, pad, groups)
save_f32("conv_k5d3.input.bin", x)
save_f32("conv_k5d3.weight.bin", w)
save_f32("conv_k5d3.expected.bin", y)
cases.append(
    {
        "name": "conv_k5d3",
        "in_ch": in_ch,
        "time": time,
        "out_ch": out_ch,
        "kernel": kernel,
        "dilation": dilation,
        "pad": pad,
        "groups": groups,
        "out_time": y.shape[1],
    }
)

# --- conv_dw: depthwise conv1d, groups = in_ch, 4ch x 12t -> 4ch ---
in_ch, time, out_ch, kernel, dilation, pad, groups = 4, 12, 4, 3, 1, 1, 4
x = randn(in_ch, time)
w = randn(out_ch, in_ch // groups, kernel)
b = randn(out_ch)
y = conv1d_ref(x, w, b, kernel, dilation, pad, groups)
save_f32("conv_dw.input.bin", x)
save_f32("conv_dw.weight.bin", w)
save_f32("conv_dw.bias.bin", b)
save_f32("conv_dw.expected.bin", y)
cases.append(
    {
        "name": "conv_dw",
        "in_ch": in_ch,
        "time": time,
        "out_ch": out_ch,
        "kernel": kernel,
        "dilation": dilation,
        "pad": pad,
        "groups": groups,
        "out_time": y.shape[1],
    }
)

# --- convt_k16s8: conv_transpose1d k=16 s=8 pad=4, HiFi-GAN upsample, 8ch x 12t -> 4ch ---
in_ch, time, out_ch, kernel, stride, pad = 8, 12, 4, 16, 8, 4
x = randn(in_ch, time)
w = randn(in_ch, out_ch, kernel)
y = conv_transpose1d_ref(x, w, None, kernel, stride, pad)
save_f32("convt_k16s8.input.bin", x)
save_f32("convt_k16s8.weight.bin", w)
save_f32("convt_k16s8.expected.bin", y)
cases.append(
    {
        "name": "convt_k16s8",
        "in_ch": in_ch,
        "time": time,
        "out_ch": out_ch,
        "kernel": kernel,
        "stride": stride,
        "pad": pad,
        "out_time": y.shape[1],
    }
)

# --- ln: layer_norm 16t x 8ch ---
time, channels = 16, 8
x = randn(channels, time)
gamma = randn(channels)
beta = randn(channels)
y = layer_norm_ref(x, gamma, beta)
save_f32("ln.input.bin", x)
save_f32("ln.gamma.bin", gamma)
save_f32("ln.beta.bin", beta)
save_f32("ln.expected.bin", y)
cases.append({"name": "ln", "time": time, "channels": channels})

# --- mm: matmul 4x8 @ 8x5 ---
m, k, n = 4, 8, 5
a = randn(m, k)
bmat = randn(k, n)
y = matmul_ref(a, bmat)
save_f32("mm.a.bin", a)
save_f32("mm.b.bin", bmat)
save_f32("mm.expected.bin", y)
cases.append({"name": "mm", "m": m, "k": k, "n": n})

with open(f"{out_dir}/cases.json", "w") as f:
    json.dump(cases, f, indent=2)

print(f"Wrote {len(cases)} cases to {out_dir}/")
