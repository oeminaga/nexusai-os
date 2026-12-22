#!/usr/bin/env python3
"""Stand-in vision models of a realistic size, with RANDOM weights (2026-12-19).

For exercising the real-time detection pipeline (`detect on ...`) with a
model of about 40 million parameters when no trained model is at hand.  The
weights come from a fixed seed: the boxes and the mask these models produce
mean NOTHING.  They move with the picture, which is all a pipeline rehearsal
needs.  Never present their output as a finding.

Two graphs, both built with onnx.helper (no downloaded weights) and compiled
with tools/onnx_to_nxgraph.py to int8 NXGraph files (about 40 MB each):

  det_standin_40m.nxg   detector, input [1,3,320,320], output [1,4+C,25]
                        (the YOLOv8 head layout `detect on model=` expects)
  seg_standin_40m.nxg   segmenter, input [1,3,288,512], output [1,C,90,160]
                        (the class-map size `segmodel=` expects)

Where the parameters sit: almost all of them are in 3x3 convolutions of
1024 channels at a very small grid (5x5 for the detector, 3x4 for the
segmenter).  That keeps the arithmetic per run low (about 1 and 0.4
thousand million multiply-adds) for a parameter count of 40 million - a
trained model of this size usually costs far more per run, so a time
measured with these files is a LOWER bound for a real one.

Run:  python3 tools/gen_standin_vision_models.py [--out DIR] [--only det|seg]
Then copy the files to the device (for example `nxdev push` or sftp into
/var/nx/) and start detection at the device console.
"""
import argparse
import os
import subprocess
import sys

import numpy as np
import onnx
from onnx import TensorProto, helper, numpy_helper

HERE = os.path.dirname(os.path.abspath(__file__))
CLASSES = 3
SEG_CLASSES = 4
WIDE = 1024


def _he(r, *shape):
    """He-normal weights: the activations keep their size through the Relu
    stack, so the head sees neither zeros nor huge values."""
    fan_in = int(np.prod(shape[1:]))
    return (r.randn(*shape) * np.sqrt(2.0 / fan_in)).astype(np.float32)


class _Graph:
    def __init__(self, seed):
        self.r = np.random.RandomState(seed)
        self.init = []
        self.nodes = []
        self.params = 0
        self.n = 0

    def const(self, arr, name):
        self.init.append(numpy_helper.from_array(arr, name))
        return name

    def conv(self, x, cin, cout, k, stride=None, pad=0, relu=True, w=None, b=None):
        kh, kw = k if isinstance(k, tuple) else (k, k)
        stride = stride or (1, 1)
        self.n += 1
        i = self.n
        w = _he(self.r, cout, cin, kh, kw) if w is None else w
        b = (self.r.randn(cout) * 0.05).astype(np.float32) if b is None else b
        self.params += w.size + b.size
        out = f"c{i}"
        self.nodes.append(helper.make_node(
            "Conv", [x, self.const(w, f"w{i}"), self.const(b, f"b{i}")], [out],
            kernel_shape=[kh, kw], strides=list(stride), pads=[pad, pad, pad, pad]))
        if relu:
            self.nodes.append(helper.make_node("Relu", [out], [f"r{i}"]))
            out = f"r{i}"
        return out

    def model(self, name, in_shape, out_name, out_shape):
        g = helper.make_graph(
            self.nodes, name,
            [helper.make_tensor_value_info("x", TensorProto.FLOAT, in_shape)],
            [helper.make_tensor_value_info(out_name, TensorProto.FLOAT, out_shape)],
            initializer=self.init)
        m = helper.make_model(g, opset_imports=[helper.make_opsetid("", 13)])
        m.ir_version = 8
        onnx.checker.check_model(m)
        return m


def build_det():
    side, grid = 320, 5
    g = _Graph(4001)
    x = g.conv("x", 3, 256, 16, stride=(16, 16))            # 20x20
    x = g.conv(x, 256, 512, 2, stride=(2, 2))               # 10x10
    x = g.conv(x, 512, WIDE, 2, stride=(2, 2))              # 5x5
    for _ in range(4):
        x = g.conv(x, WIDE, WIDE, 3, pad=1)                 # 9.4 M each
    # Head: box cx, cy, w, h (sigmoid x model pixels) + class scores.
    hw = (g.r.randn(4 + CLASSES, WIDE, 1, 1) * (3.0 / np.sqrt(WIDE))).astype(np.float32)
    hb = np.array([0, 0, -0.5, -0.5] + [-1.0] * CLASSES, np.float32)
    x = g.conv(x, WIDE, 4 + CLASSES, 1, relu=False, w=hw, b=hb)
    anchors = grid * grid
    scale = np.array([side, side, side * 0.6, side * 0.6] + [1] * CLASSES,
                     np.float32).reshape(1, 4 + CLASSES, 1, 1)
    g.nodes += [
        helper.make_node("Sigmoid", [x], ["s"]),
        helper.make_node("Mul", ["s", g.const(scale, "scale")], ["m"]),
        helper.make_node("Reshape", ["m", g.const(
            np.array([1, 4 + CLASSES, anchors], np.int64), "shape")], ["y"]),
    ]
    return g.model("det_standin_40m", [1, 3, side, side], "y",
                   [1, 4 + CLASSES, anchors]), g.params


def build_seg():
    h, w = 288, 512
    g = _Graph(4002)
    stem = g.conv("x", 3, 128, 16, stride=(16, 16))         # 18x32
    x = g.conv(stem, 128, WIDE, (6, 8), stride=(6, 8))      # 3x4
    for _ in range(3):
        x = g.conv(x, WIDE, WIDE, 3, pad=1)
    x = g.conv(x, WIDE, 512, 3, pad=1)
    deep = g.conv(x, 512, SEG_CLASSES, 1, relu=False)       # logits at 3x4
    fine = g.conv(stem, 128, SEG_CLASSES, 1, relu=False)    # logits at 18x32
    roi = g.const(np.zeros(0, np.float32), "roi")
    near = dict(mode="nearest", coordinate_transformation_mode="asymmetric",
                nearest_mode="floor")
    g.nodes += [
        helper.make_node("Resize", [deep, roi, g.const(
            np.array([1, 1, 6, 8], np.float32), "up1")], ["u1"], name="up1", **near),
        helper.make_node("Add", ["u1", fine], ["sum"]),
        helper.make_node("Resize", ["sum", roi, g.const(
            np.array([1, 1, 5, 5], np.float32), "up2")], ["y"], name="up2", **near),
    ]
    return g.model("seg_standin_40m", [1, 3, h, w], "y",
                   [1, SEG_CLASSES, 90, 160]), g.params


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--out", default=os.path.join(HERE, "..", ".state", "standin"))
    ap.add_argument("--only", choices=("det", "seg"))
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)
    for key, build in (("det", build_det), ("seg", build_seg)):
        if a.only and a.only != key:
            continue
        m, params = build()
        name = m.graph.name
        onnx_path = os.path.join(a.out, name + ".onnx")
        nxg_path = os.path.join(a.out, name + ".nxg")
        onnx.save(m, onnx_path)
        print(f"{name}: {params / 1e6:.1f} M parameters (random, seed fixed)")
        # Fixed argument list, no shell; the only outside value is the output folder
        # the developer names on their own command line.
        # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args
        subprocess.run([sys.executable, os.path.join(HERE, "onnx_to_nxgraph.py"),
                        onnx_path, nxg_path, "--name", name, "--random-input", "7"],
                       check=True)
        os.remove(onnx_path)
        print(f"{name}: {nxg_path} ({os.path.getsize(nxg_path) / 2**20:.1f} MiB)")


if __name__ == "__main__":
    main()
