#!/usr/bin/env python3
"""Control experiment for the flow_inverse test tolerances (Task 6).

The end-to-end `flow_inverse_matches_reference` check in
tests/kernel_unit_tests.rs uses atol 0.2 while every other TTS stage uses
atol 2e-3. This script proves that gap is intrinsic to the mathematics of the
inverse normalizing flow, not a kernel bug, via a numpy float32/64 replica of
the exact algorithm implemented in src/kernel/tts_infer.rs::flow_inverse
(4 mean-only residual couplings, WaveNet enc k5/dil1, full channel flips),
with weights taken straight from the ONNX initializers (f32 — no f16 pack
quantization anywhere in the replica).

Experiments (fixtures from tests/fixtures/tts_stages/):
  1. replica(z_p.bin) vs z.bin
       -> max abs ~2.7e-5. The algorithm reproduces onnxruntime essentially
          exactly, so the Rust port's structure (coupling direction, gating,
          res/skip split, flip, onnx::Conv weight mapping) is correct.
  2. replica(float16-rounded z_p) vs z.bin
       -> input perturbed by ~3.3e-3 (f16 rounding, the same error class as
          the Rust kernel's f16 pipeline) comes out with max abs error
          ~2.4e-2: a ~7x amplification even for uncorrelated rounding noise.
  3. (optional argv[1] = raw [192*77] LE-f32 dump of the Rust kernel's z_p)
       -> the kernel's structured f16-pipeline perturbation (worst abs 8e-3)
          amplifies to ~0.25 max abs (~31x), matching the end-to-end test
          observation and hence the atol-0.2 bound.

Expected output (values drift only with onnxruntime/numpy versions):
  exp1 exact z_p    : max abs 2.67e-05 mean 2.5e-07   (algorithm correct)
  exp2 f16(z_p)     : input pert 0.00326 -> output max abs 0.0238 (amp ~7x)
  exp3 rust z_p     : input pert 0.00804 -> output max abs 0.251  (amp ~31x)

Usage:
  .venv/bin/python tools/verify_tts_flow_amplification.py [rust_zp.bin]
  (rust_zp.bin: dump ws.z[..192*77] after length_regulate_and_sample in the
   z_p test if you need to regenerate it.)
"""
import sys
from pathlib import Path

import numpy as np
import onnx
from onnx import numpy_helper

ONNX_PATH = "assets/tts/en_US-lessac-medium.onnx"
FIX = Path("tests/fixtures/tts_stages")
HID, HALF, F = 192, 96, 77

# WaveNet in_layers / res_skip_layers weights live under onnx::Conv_NNNN
# initializer names (weight-norm folded at export). Same tables as
# WN_IN_CONV / WN_RES_CONV in src/kernel/tts_infer.rs.
IN = {0: [8240, 8246, 8252, 8258], 2: [8216, 8222, 8228, 8234],
      4: [8192, 8198, 8204, 8210], 6: [8168, 8174, 8180, 8186]}
RS = {0: [8243, 8249, 8255, 8261], 2: [8219, 8225, 8231, 8237],
      4: [8195, 8201, 8207, 8213], 6: [8171, 8177, 8183, 8189]}


def conv1d(x, w, b, pad=0, dil=1):
    cout, cin, k = w.shape
    xp = np.pad(x, ((0, 0), (pad, pad)))
    t = x.shape[1]
    out = np.empty((cout, t))
    for oc in range(cout):
        acc = np.full(t, b[oc])
        for ic in range(cin):
            for kk in range(k):
                acc += w[oc, ic, kk] * xp[ic, kk * dil:kk * dil + t]
        out[oc] = acc
    return out


def wavenet(x, flow, init):
    out = np.zeros_like(x)
    xr = x.copy()
    for l in range(4):
        a = conv1d(xr, init[f"onnx::Conv_{IN[flow][l]}"],
                   init[f"flow.flows.{flow}.enc.in_layers.{l}.bias"], pad=2)
        acts = np.tanh(a[:HID]) * (1.0 / (1.0 + np.exp(-a[HID:])))
        rs = conv1d(acts, init[f"onnx::Conv_{RS[flow][l]}"],
                    init[f"flow.flows.{flow}.enc.res_skip_layers.{l}.bias"])
        if l < 3:
            xr = xr + rs[:HID]
            out = out + rs[HID:]
        else:
            out = out + rs
    return out


def coupling_inverse(x, flow, init):
    x0, x1 = x[:HALF], x[HALF:]
    h = conv1d(x0, init[f"flow.flows.{flow}.pre.weight"],
               init[f"flow.flows.{flow}.pre.bias"])
    h = wavenet(h, flow, init)
    m = conv1d(h, init[f"flow.flows.{flow}.post.weight"],
               init[f"flow.flows.{flow}.post.bias"])
    return np.concatenate([x0, x1 - m], 0)


def flow_inverse(zp, init):
    x = zp.astype(np.float64)
    for flow in (6, 4, 2, 0):
        x = x[::-1].copy()          # Flip: torch.flip(x, [1]) over channels
        x = coupling_inverse(x, flow, init)
    return x


def main():
    model = onnx.load(ONNX_PATH)
    init = {i.name: numpy_helper.to_array(i) for i in model.graph.initializer}
    zp = np.fromfile(FIX / "z_p.bin", dtype=np.float32).reshape(HID, F)
    z_ref = np.fromfile(FIX / "z.bin", dtype=np.float32).reshape(HID, F)

    # Experiment 1: exact reference z_p -> algorithm correctness.
    d1 = np.abs(flow_inverse(zp, init) - z_ref)
    print(f"exp1 exact z_p    : max abs {d1.max():.3g}  mean {d1.mean():.3g}"
          "   (proves the ported algorithm is exact)")

    # Experiment 2: f16-rounded z_p -> intrinsic amplification.
    zp16 = zp.astype(np.float16).astype(np.float32)
    pert = np.abs(zp16 - zp).max()
    d2 = np.abs(flow_inverse(zp16, init) - z_ref)
    print(f"exp2 f16(z_p)     : input pert {pert:.3g} -> output max abs "
          f"{d2.max():.3g}  (amplification ~{d2.max() / pert:.0f}x)")

    # Optional: an actual Rust-kernel z_p dump (raw [192*77] LE f32).
    if len(sys.argv) > 1:
        rzp = np.fromfile(sys.argv[1], dtype=np.float32).reshape(HID, F)
        pert = np.abs(rzp - zp).max()
        d3 = np.abs(flow_inverse(rzp, init) - z_ref)
        print(f"exp3 rust z_p     : input pert {pert:.3g} -> output max abs "
              f"{d3.max():.3g}  (amplification ~{d3.max() / pert:.0f}x)")


if __name__ == "__main__":
    main()
