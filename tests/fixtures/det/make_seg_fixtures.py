#!/usr/bin/env python3
"""Segmentation fixtures for src/kernel/det_seg.rs (2026-12-09, M1 Task 8).

No downloaded weights: a tiny RANDOM-WEIGHT segmentation graph (fixed seed)
built with onnx.helper: Conv(2x2 stride 2, 3->8) -> Relu -> Conv1x1 (8->C)
= class logits [1, C, 90, 160] (the MaskSet resolution) from a 1x3x180x320
input.  The input is a DETERMINISTIC formula (no RNG, reproduced bit for bit
by the Rust host test): two coloured rectangles on a background plus a small
integer pattern.  onnxruntime runs it; the expected class map is an
INDEPENDENT numpy argmax of that output (not a port of the Rust).

Writes: seg_tiny.onnx, seg_out.bin (f32 LE logits), seg_classes.bin (u8 map).
Convert for the QEMU asset:
  python3 tools/onnx_to_nxgraph.py tests/fixtures/det/seg_tiny.onnx assets/nxgraph/seg_tiny.nxg
Run: python3 make_seg_fixtures.py
"""
import os
import numpy as np
import onnx
from onnx import helper, TensorProto, numpy_helper
import onnxruntime as ort

HERE = os.path.dirname(os.path.abspath(__file__))
IN_H, IN_W = 180, 320
C = 4
SEED = 12


def seg_input():
    """Mirror of det_tests.rs `seg_input` (keep identical)."""
    base = np.zeros((3, IN_H, IN_W), np.float32)
    base[:] = np.array([0.3, 0.3, 0.6], np.float32).reshape(3, 1, 1)
    base[:, 30:110, 40:140] = np.array([0.9, 0.1, 0.1], np.float32).reshape(3, 1, 1)
    base[:, 60:160, 180:300] = np.array([0.1, 0.8, 0.2], np.float32).reshape(3, 1, 1)
    c = np.arange(3).reshape(3, 1, 1)
    y = np.arange(IN_H).reshape(1, IN_H, 1)
    x = np.arange(IN_W).reshape(1, 1, IN_W)
    k = ((x * 7 + y * 13 + c * 5) % 17).astype(np.float32)
    return (base + k / np.float32(170.0)).astype(np.float32).reshape(1, 3, IN_H, IN_W)


def build():
    r = np.random.RandomState(SEED)
    w1 = (r.randn(8, 3, 2, 2) * 0.8).astype(np.float32)
    b1 = (r.randn(8) * 0.1).astype(np.float32)
    w2 = (r.randn(C, 8, 1, 1) * 1.0).astype(np.float32)
    b2 = (r.randn(C) * 0.1).astype(np.float32)
    init = [numpy_helper.from_array(a, n) for a, n in
            [(w1, "w1"), (b1, "b1"), (w2, "w2"), (b2, "b2")]]
    nodes = [
        helper.make_node("Conv", ["x", "w1", "b1"], ["c1"], kernel_shape=[2, 2], strides=[2, 2]),
        helper.make_node("Relu", ["c1"], ["r1"]),
        helper.make_node("Conv", ["r1", "w2", "b2"], ["y"], kernel_shape=[1, 1]),
    ]
    g = helper.make_graph(
        nodes, "seg_tiny",
        [helper.make_tensor_value_info("x", TensorProto.FLOAT, [1, 3, IN_H, IN_W])],
        [helper.make_tensor_value_info("y", TensorProto.FLOAT, [1, C, IN_H // 2, IN_W // 2])],
        initializer=init)
    m = helper.make_model(g, opset_imports=[helper.make_opsetid("", 13)])
    m.ir_version = 8
    onnx.checker.check_model(m)
    return m


def main():
    raw = build().SerializeToString()
    open(os.path.join(HERE, "seg_tiny.onnx"), "wb").write(raw)
    out = ort.InferenceSession(raw).run(None, {"x": seg_input()})[0].astype(np.float32)
    assert out.shape == (1, C, 90, 160), out.shape
    out.astype("<f4").tofile(os.path.join(HERE, "seg_out.bin"))
    cls = np.argmax(out[0].astype(np.float64), axis=0).astype(np.uint8)
    cls.tofile(os.path.join(HERE, "seg_classes.bin"))
    srt = np.sort(out[0], axis=0)
    margin = srt[-1] - srt[-2]
    print("classes", np.bincount(cls.ravel(), minlength=C).tolist(),
          "near ties (<0.02)", int((margin < 0.02).sum()))


if __name__ == "__main__":
    main()
