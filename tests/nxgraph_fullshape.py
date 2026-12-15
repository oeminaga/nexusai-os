#!/usr/bin/env python3
"""Full-shape NXGraph tier: real model SHAPES with seeded random weights.

The committed fixtures (tests/fixtures/nxgraph/) are deliberately tiny.  This
opt-in tier checks the things only real shapes exercise:

  * a 12-block, 197-token ViT-B/16 at 224x224 and a ResNet-18 at 224x224
    compile, and the compiler's f32-vs-int8 self-check runs on them;
  * the kernel's activation arena, with liveness reuse, fits its 8M-f32 cap
    (`MAX_ARENA_F32` in src/kernel/nxgraph.rs) — `peak_arena_f32` mirrors
    the kernel planner;
  * the op / tensor / weight counts stay inside the kernel's parse limits.

Nothing is committed and no real weights are needed: models are generated
into a temporary directory (or `--keep DIR`, which also leaves the .nxgraph,
an input tensor and the float reference there for the env-driven kernel host
test `nx_real_model_from_env`).

Random weights say nothing about quantization QUALITY on a trained model —
for that use tools/nxgraph_quant_report.py on a real export.  The self-check
result is printed but only compile success and the limits are gated.

Run: make test-nxgraph-fullshape   (not part of CI: ~350 MB of weights)
"""

from __future__ import annotations

import argparse
import pathlib
import sys
import tempfile
import time

import numpy as np
import onnx
from onnx import TensorProto, helper, numpy_helper

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO_ROOT / "tools"))

import onnx_to_nxgraph as nx  # noqa: E402

# Keep in sync with src/kernel/nxgraph.rs.
MAX_ARENA_F32 = 1 << 23
MAX_TENSORS = 4096
MAX_WEIGHTS = 4096
MAX_OPS = 8192


class Builder:
    def __init__(self, seed: int):
        self.rng = np.random.default_rng(seed)
        self.nodes, self.inits = [], []

    def const(self, name, arr, dtype=np.float32):
        # NOT np.ascontiguousarray: it promotes a 0-d scalar to shape (1,),
        # and a Gather with a 1-d index keeps the axis it should drop.
        self.inits.append(numpy_helper.from_array(
            np.asarray(arr, dtype=dtype), name))
        return name

    def normal(self, name, shape, std):
        return self.const(name, self.rng.standard_normal(
            shape, dtype=np.float32) * np.float32(std))

    def node(self, op, ins, outs, **attrs):
        self.nodes.append(helper.make_node(op, ins, outs, name=outs[0],
                                           **attrs))
        return outs[0]

    def linear(self, name, x, fan_in, fan_out):
        self.normal(f"{name}_W", (fan_in, fan_out), fan_in ** -0.5)
        self.normal(f"{name}_b", (fan_out,), 0.02)
        self.node("MatMul", [x, f"{name}_W"], [f"{name}_mm"])
        return self.node("Add", [f"{name}_mm", f"{name}_b"], [f"{name}_o"])

    def layernorm(self, name, x, d):
        self.const(f"{name}_g", 1.0 + 0.05 * self.rng.standard_normal(d))
        self.const(f"{name}_b", 0.05 * self.rng.standard_normal(d))
        return self.node("LayerNormalization",
                         [x, f"{name}_g", f"{name}_b"], [f"{name}_o"],
                         epsilon=1e-6)

    def save(self, path, name, in_dims, out_name, out_dims):
        graph = helper.make_graph(
            self.nodes, name,
            [helper.make_tensor_value_info("x", TensorProto.FLOAT, in_dims)],
            [helper.make_tensor_value_info(out_name, TensorProto.FLOAT,
                                           out_dims)],
            self.inits)
        model = helper.make_model(
            graph, opset_imports=[helper.make_opsetid("", 20)])
        model.ir_version = 10
        onnx.save(model, str(path))


def build_vit(path, img=224, patch=16, d=768, depth=12, heads=12, seed=7007):
    """timm-shaped ViT: patch-embed conv, class token, position embedding,
    pre-norm blocks with fused-qkv attention and a GELU(erf) MLP, final
    LayerNorm, class-token output."""
    b = Builder(seed)
    side = img // patch
    tokens = side * side + 1
    hd = d // heads
    b.normal("pe_W", (d, 3, patch, patch), (3 * patch * patch) ** -0.5)
    b.normal("pe_b", (d,), 0.02)
    b.normal("cls", (1, 1, d), 0.5)
    b.normal("pos", (1, tokens, d), 0.5)
    b.const("scale", np.float32(hd ** -0.5))
    b.const("s_tok", [1, d, side * side], np.int64)
    b.const("s5", [1, tokens, 3, heads, hd], np.int64)
    b.const("s3", [1, tokens, d], np.int64)
    for i in range(3):
        b.const(f"i{i}", np.int64(i), np.int64)
    h = b.node("Conv", ["x", "pe_W", "pe_b"], ["pe"],
               strides=[patch, patch], pads=[0, 0, 0, 0])
    h = b.node("Reshape", [h, "s_tok"], ["pe_f"])
    h = b.node("Transpose", [h], ["pe_t"], perm=[0, 2, 1])
    h = b.node("Concat", ["cls", h], ["cat"], axis=1)
    h = b.node("Add", [h, "pos"], ["h0"])
    for i in range(depth):
        p = f"b{i}"
        n1 = b.layernorm(f"{p}_ln1", h, d)
        qkv = b.linear(f"{p}_qkv", n1, d, 3 * d)
        q5 = b.node("Reshape", [qkv, "s5"], [f"{p}_q5"])
        qp = b.node("Transpose", [q5], [f"{p}_qp"], perm=[2, 0, 3, 1, 4])
        q = b.node("Gather", [qp, "i0"], [f"{p}_q"], axis=0)
        k = b.node("Gather", [qp, "i1"], [f"{p}_k"], axis=0)
        v = b.node("Gather", [qp, "i2"], [f"{p}_v"], axis=0)
        qs = b.node("Mul", [q, "scale"], [f"{p}_qs"])
        kt = b.node("Transpose", [k], [f"{p}_kt"], perm=[0, 1, 3, 2])
        att = b.node("MatMul", [qs, kt], [f"{p}_att"])
        pr = b.node("Softmax", [att], [f"{p}_p"], axis=-1)
        ctx = b.node("MatMul", [pr, v], [f"{p}_ctx"])
        ct = b.node("Transpose", [ctx], [f"{p}_ct"], perm=[0, 2, 1, 3])
        fl = b.node("Reshape", [ct, "s3"], [f"{p}_fl"])
        a = b.linear(f"{p}_proj", fl, d, d)
        h = b.node("Add", [h, a], [f"{p}_h1"])
        n2 = b.layernorm(f"{p}_ln2", h, d)
        f1 = b.linear(f"{p}_fc1", n2, d, 4 * d)
        g = b.node("Gelu", [f1], [f"{p}_g"])
        f2 = b.linear(f"{p}_fc2", g, 4 * d, d)
        h = b.node("Add", [h, f2], [f"{p}_h2"])
    hn = b.layernorm("ln_f", h, d)
    b.node("Gather", [hn, "i0"], ["y"], axis=1)
    b.save(path, "vit_b16_shape", [1, 3, img, img], "y", [1, d])
    return [1, 3, img, img]


def build_resnet18(path, img=224, seed=8008):
    """torchvision ResNet-18 topology with BatchNorm left for the compiler
    to fold; avgpool + 1000-way fc head."""
    b = Builder(seed)

    def conv_bn(name, x, c_in, c_out, k, stride, pad):
        b.normal(f"{name}_W", (c_out, c_in, k, k), (c_in * k * k) ** -0.5)
        b.const(f"{name}_s", b.rng.uniform(0.8, 1.2, c_out))
        b.const(f"{name}_b", 0.1 * b.rng.standard_normal(c_out))
        b.const(f"{name}_m", 0.1 * b.rng.standard_normal(c_out))
        b.const(f"{name}_v", b.rng.uniform(0.5, 1.5, c_out))
        c = b.node("Conv", [x, f"{name}_W"], [f"{name}_c"],
                   strides=[stride, stride], pads=[pad] * 4)
        return b.node("BatchNormalization",
                      [c, f"{name}_s", f"{name}_b", f"{name}_m",
                       f"{name}_v"], [f"{name}_o"], epsilon=1e-5)

    h = conv_bn("stem", "x", 3, 64, 7, 2, 3)
    h = b.node("Relu", [h], ["stem_r"])
    # torchvision uses a padded 3x3/2 max pool; NXGraph v1 has no padded
    # pooling (compiler error), so the shape twin uses 2x2/2 — same output
    # resolution (56x56), same downstream tensor sizes.
    h = b.node("MaxPool", [h], ["pool"], kernel_shape=[2, 2], strides=[2, 2])
    c_in = 64
    for stage, c_out in enumerate((64, 128, 256, 512)):
        for blk in range(2):
            p = f"l{stage}b{blk}"
            stride = 2 if (stage > 0 and blk == 0) else 1
            y = conv_bn(f"{p}_1", h, c_in, c_out, 3, stride, 1)
            y = b.node("Relu", [y], [f"{p}_r1"])
            y = conv_bn(f"{p}_2", y, c_out, c_out, 3, 1, 1)
            sc = h
            if stride != 1 or c_in != c_out:
                sc = conv_bn(f"{p}_sc", h, c_in, c_out, 1, stride, 0)
            y = b.node("Add", [y, sc], [f"{p}_add"])
            h = b.node("Relu", [y], [f"{p}_r2"])
            c_in = c_out
    h = b.node("GlobalAveragePool", [h], ["gap"])
    h = b.node("Flatten", [h], ["flat"], axis=1)
    b.normal("fc_W", (512, 1000), 512 ** -0.5)
    b.normal("fc_b", (1000,), 0.02)
    b.node("Gemm", [h, "fc_W", "fc_b"], ["y"])
    b.save(path, "resnet18_shape", [1, 3, img, img], "y", [1, 1000])
    return [1, 3, img, img]


def check(name, builder, workdir: pathlib.Path) -> bool:
    t0 = time.time()
    onnx_path = workdir / f"{name}.onnx"
    in_dims = builder(onnx_path)
    out_path = workdir / f"{name}.nxgraph"
    comp, dims = nx.compile_model(onnx_path, out_path, name)
    nx.write_nxgraph(out_path, comp)
    peak = nx.peak_arena_f32(comp)
    flat = sum(int(np.prod(t.dims)) for t in comp.tensors)
    x = np.random.default_rng(1).uniform(-1, 1, in_dims).astype(np.float32)
    selfcheck_ok, out_f32 = nx.self_check(comp, x)
    np.ascontiguousarray(x, dtype="<f4").tofile(workdir / f"{name}.input.f32le")
    np.ascontiguousarray(out_f32, dtype="<f4").tofile(
        workdir / f"{name}.float.f32le")
    problems = []
    if peak > MAX_ARENA_F32:
        problems.append(f"peak arena {peak} > cap {MAX_ARENA_F32}")
    if len(comp.tensors) > MAX_TENSORS:
        problems.append(f"{len(comp.tensors)} tensors > {MAX_TENSORS}")
    if len(comp.weights) > MAX_WEIGHTS:
        problems.append(f"{len(comp.weights)} weights > {MAX_WEIGHTS}")
    if len(comp.ops) > MAX_OPS:
        problems.append(f"{len(comp.ops)} ops > {MAX_OPS}")
    print(f"{'FAIL' if problems else 'PASS'}  {name}: "
          f"{len(comp.ops)} ops, {len(comp.tensors)} tensors, "
          f"{len(comp.weights)} weights, "
          f"peak_arena_f32={peak} ({100 * peak / MAX_ARENA_F32:.1f}% of cap; "
          f"{flat} without reuse), "
          f"self-check {'pass' if selfcheck_ok else 'MISS (random weights)'}, "
          f"{out_path.stat().st_size / 2**20:.1f} MiB, "
          f"{time.time() - t0:.0f}s")
    for p in problems:
        print(f"      {p}")
    return not problems


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--keep", metavar="DIR", default=None,
                    help="write models, inputs and float references here "
                         "instead of a temporary directory")
    ap.add_argument("--only", choices=["vit_b16_shape", "resnet18_shape"],
                    default=None)
    args = ap.parse_args()
    cases = {"vit_b16_shape": build_vit, "resnet18_shape": build_resnet18}
    if args.only:
        cases = {args.only: cases[args.only]}
    with tempfile.TemporaryDirectory() as tmp:
        workdir = pathlib.Path(args.keep) if args.keep else pathlib.Path(tmp)
        workdir.mkdir(parents=True, exist_ok=True)
        ok = all([check(n, b, workdir) for n, b in cases.items()])
    print("RESULT: " + ("all shapes fit" if ok else "FAILED"))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
