#!/usr/bin/env python3
"""Fixtures for src/kernel/det_decode.rs (2026-12-09).

No downloaded weights: a tiny RANDOM-WEIGHT anchor-free detector (fixed seed)
is built with onnx.helper: Conv(8x8 stride 8) -> Relu -> Conv1x1 -> Sigmoid ->
Mul(model-pixel scale on the 4 box channels) -> Reshape [1, 4+C, anchors],
the YOLOv8 head layout (box cx,cy,w,h in model pixels, then C class probs,
no objectness).  onnxruntime runs it on two small images; the raw output and
the expected boxes come from an INDEPENDENT numpy decode + class-wise NMS
(float64, not a port of the Rust).  Run: python3 make_fixtures.py
"""
import os
import numpy as np
import onnx
from onnx import helper, TensorProto, numpy_helper
import onnxruntime as ort

HERE = os.path.dirname(os.path.abspath(__file__))
IN = 64            # model input side
CLASSES = 3
ANCH = (IN // 8) ** 2
SCORE_MIN = 0.5
IOU = 0.45
TOPK = 300
# (name, tile origin x, y, side) -- the tile the 64x64 model image stands for
CASES = [("img0", 0, 0, 64), ("img1", 200, 100, 128)]


def build():
    r = np.random.RandomState(1234)
    w1 = (r.randn(16, 3, 8, 8) * 0.03).astype(np.float32)
    b1 = (r.randn(16) * 0.3).astype(np.float32)
    w2 = (r.randn(4 + CLASSES, 16, 1, 1) * 1.2).astype(np.float32)
    b2 = np.array([0, 0, 0.0, 0.0, -0.6, -0.6, -0.6], np.float32)
    scale = np.array([IN, IN, IN * 0.5, IN * 0.5, 1, 1, 1], np.float32).reshape(1, 7, 1, 1)
    init = [numpy_helper.from_array(a, n) for a, n in
            [(w1, "w1"), (b1, "b1"), (w2, "w2"), (b2, "b2"), (scale, "scale"),
             (np.array([1, 4 + CLASSES, ANCH], np.int64), "shape")]]
    nodes = [
        helper.make_node("Conv", ["x", "w1", "b1"], ["c1"], kernel_shape=[8, 8], strides=[8, 8]),
        helper.make_node("Relu", ["c1"], ["r1"]),
        helper.make_node("Conv", ["r1", "w2", "b2"], ["c2"], kernel_shape=[1, 1]),
        helper.make_node("Sigmoid", ["c2"], ["s2"]),
        helper.make_node("Mul", ["s2", "scale"], ["m2"]),
        helper.make_node("Reshape", ["m2", "shape"], ["y"]),
    ]
    g = helper.make_graph(
        nodes, "tiny_det",
        [helper.make_tensor_value_info("x", TensorProto.FLOAT, [1, 3, IN, IN])],
        [helper.make_tensor_value_info("y", TensorProto.FLOAT, [1, 4 + CLASSES, ANCH])],
        initializer=init)
    m = helper.make_model(g, opset_imports=[helper.make_opsetid("", 13)])
    m.ir_version = 8
    onnx.checker.check_model(m)
    return m


def build_up():
    """Second graph with a YOLO-style upsample neck (2026-12-09, NXGraph
    OP_RESIZE_NEAREST): Conv(8x8 s8) -> Relu -> Conv1x1 -> Resize nearest x2
    (asymmetric/floor, the PyTorch export form) -> Concat with a Conv(4x4 s4)
    branch at the same 16x16 grid -> Conv(2x2 s2) back to 8x8 -> the same
    head as tiny_det.  Own RandomState so tiny_det stays byte-identical."""
    r = np.random.RandomState(4321)
    f = lambda *sh, sd=0.03: (r.randn(*sh) * sd).astype(np.float32)
    w1, b1 = f(16, 3, 8, 8), f(16, sd=0.3)
    wd, bd = f(8, 16, 1, 1, sd=0.3), f(8, sd=0.1)
    wa, ba = f(8, 3, 4, 4, sd=0.06), f(8, sd=0.1)
    wm, bm = f(16, 16, 2, 2, sd=0.15), f(16, sd=0.1)
    w2 = (r.randn(4 + CLASSES, 16, 1, 1) * 1.2).astype(np.float32)
    b2 = np.array([0, 0, 0.0, 0.0, -0.6, -0.6, -0.6], np.float32)
    scale = np.array([IN, IN, IN * 0.5, IN * 0.5, 1, 1, 1], np.float32).reshape(1, 7, 1, 1)
    init = [numpy_helper.from_array(a, n) for a, n in
            [(w1, "w1"), (b1, "b1"), (wd, "wd"), (bd, "bd"), (wa, "wa"), (ba, "ba"),
             (wm, "wm"), (bm, "bm"), (w2, "w2"), (b2, "b2"), (scale, "scale"),
             (np.array([1, 4 + CLASSES, ANCH], np.int64), "shape"),
             (np.zeros(0, np.float32), "roi"),
             (np.array([1, 1, 2, 2], np.float32), "scales")]]
    nodes = [
        helper.make_node("Conv", ["x", "w1", "b1"], ["c1"], kernel_shape=[8, 8], strides=[8, 8]),
        helper.make_node("Relu", ["c1"], ["r1"]),
        helper.make_node("Conv", ["r1", "wd", "bd"], ["d"], kernel_shape=[1, 1]),
        helper.make_node("Resize", ["d", "roi", "scales"], ["u"], name="up", mode="nearest",
                         coordinate_transformation_mode="asymmetric", nearest_mode="floor"),
        helper.make_node("Conv", ["x", "wa", "ba"], ["a"], kernel_shape=[4, 4], strides=[4, 4]),
        helper.make_node("Relu", ["a"], ["ra"]),
        helper.make_node("Concat", ["u", "ra"], ["cat"], axis=1),
        helper.make_node("Conv", ["cat", "wm", "bm"], ["m"], kernel_shape=[2, 2], strides=[2, 2]),
        helper.make_node("Relu", ["m"], ["rm"]),
        helper.make_node("Conv", ["rm", "w2", "b2"], ["c2"], kernel_shape=[1, 1]),
        helper.make_node("Sigmoid", ["c2"], ["s2"]),
        helper.make_node("Mul", ["s2", "scale"], ["m2"]),
        helper.make_node("Reshape", ["m2", "shape"], ["y"]),
    ]
    g = helper.make_graph(
        nodes, "tiny_det_up",
        [helper.make_tensor_value_info("x", TensorProto.FLOAT, [1, 3, IN, IN])],
        [helper.make_tensor_value_info("y", TensorProto.FLOAT, [1, 4 + CLASSES, ANCH])],
        initializer=init)
    m = helper.make_model(g, opset_imports=[helper.make_opsetid("", 13)])
    m.ir_version = 8
    onnx.checker.check_model(m)
    return m


def iou(a, b):
    ax0, ay0, ax1, ay1 = a; bx0, by0, bx1, by1 = b
    iw = max(0.0, min(ax1, bx1) - max(ax0, bx0)); ih = max(0.0, min(ay1, by1) - max(ay0, by0))
    inter = iw * ih
    u = (ax1 - ax0) * (ay1 - ay0) + (bx1 - bx0) * (by1 - by0) - inter
    return inter / u if u > 0 else 0.0


def reference(out, ox, oy, side):
    """Independent decode: letterbox scale = min(1, IN/side) (no upscaling), integer pad."""
    p = out[0]                                  # [7, A]
    s1000 = min(1000, IN * 1000 // side)       # integer scale + pad, as the kernel
    s = s1000 / 1000.0
    pad = float((IN - side * s1000 // 1000) // 2)
    cand = []
    for a in range(ANCH):
        cls = int(np.argmax(p[4:, a])); sc = float(p[4 + cls, a])
        if sc >= SCORE_MIN:
            cand.append((sc, a, cls))
    cand.sort(key=lambda t: -t[0]); cand = cand[:TOPK]
    boxes = []
    for sc, a, cls in cand:
        cx, cy, w, h = [float(p[i, a]) for i in range(4)]
        x0 = max(0.0, min(side, (cx - w / 2 - pad) / s)); x1 = max(0.0, min(side, (cx + w / 2 - pad) / s))
        y0 = max(0.0, min(side, (cy - h / 2 - pad) / s)); y1 = max(0.0, min(side, (cy + h / 2 - pad) / s))
        r = lambda v: float(np.floor(v + 0.5))   # NMS runs on the reported pixel boxes
        boxes.append([r(x0 + ox), r(y0 + oy), r(x1 + ox), r(y1 + oy), cls, sc])
    keep = []
    for b in boxes:                             # already score-descending
        if all(k[4] != b[4] or iou(k[:4], b[:4]) <= IOU for k in keep):
            keep.append(b)
    return keep[:100]


def main():
    m = build()
    raw = m.SerializeToString()
    print("onnx bytes", len(raw))
    if len(raw) < 200_000:
        open(os.path.join(HERE, "tiny_det.onnx"), "wb").write(raw)
    up = build_up().SerializeToString()
    if len(up) < 200_000:
        open(os.path.join(HERE, "tiny_det_up.onnx"), "wb").write(up)
    sess = ort.InferenceSession(raw)
    for i, (name, ox, oy, side) in enumerate(CASES):
        r = np.random.RandomState(100 + i)
        img = r.rand(1, 3, IN, IN).astype(np.float32)
        img[:, :, 10 + 8 * i:34, 12:40] += 1.0     # a bright blob
        out = sess.run(None, {"x": img})[0].astype(np.float32)
        img.tofile(os.path.join(HERE, f"{name}_input.bin"))
        out.astype("<f4").tofile(os.path.join(HERE, f"{name}_out.bin"))
        keep = reference(out, ox, oy, side)
        with open(os.path.join(HERE, f"{name}_boxes.txt"), "w") as f:
            for x0, y0, x1, y1, cls, sc in keep:
                f.write(f"{int(np.floor(x0+.5))} {int(np.floor(y0+.5))} "
                        f"{int(np.floor(x1+.5))-int(np.floor(x0+.5))} "
                        f"{int(np.floor(y1+.5))-int(np.floor(y0+.5))} {cls} {int(np.floor(sc*1000+.5))}\n")
        print(name, "kept", len(keep))


if __name__ == "__main__":
    main()
