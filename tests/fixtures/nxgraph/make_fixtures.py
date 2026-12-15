#!/usr/bin/env python3
"""
make_fixtures.py — build the tiny NXGraph test fixtures.

Builds four minimal ONNX models (mlp_tiny, vit_tiny, cnn_tiny, ext_tiny) with seeded
deterministic weights and compiles each with tools/onnx_to_nxgraph.py, so
every fixture directory contains:

    <name>.onnx  <name>.nxgraph  <name>.geometries.json
    input.f32le  expected.f32le  meta.json

These back the host-side compiler self-checks and the kernel-side
parser/executor tests (a Rust NXGraph parser is validated byte-for-byte
against the .nxgraph files produced here).  Regenerate with:

    .venv/bin/python3 tests/fixtures/nxgraph/make_fixtures.py
"""

import subprocess
import sys
from pathlib import Path

import numpy as np
import onnx
from onnx import TensorProto, helper

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
COMPILER = ROOT / "tools" / "onnx_to_nxgraph.py"

OPSET = [helper.make_opsetid("", 20)]  # Gelu needs opset >= 20


def _init(name, arr):
    return helper.make_tensor(name, TensorProto.FLOAT, list(arr.shape),
                              arr.astype(np.float32).reshape(-1).tolist())


def _save(nodes, inits, inputs, outputs, path, name):
    graph = helper.make_graph(nodes, name, inputs, outputs, inits)
    model = helper.make_model(graph, opset_imports=OPSET)
    model.ir_version = 10  # keep parseable by older onnx runtimes too
    onnx.checker.check_model(model)
    onnx.save(model, str(path))


def build_mlp_tiny(dir_: Path) -> None:
    """[16] -> Gemm 16->32 -> Relu -> Gemm 32->8 -> [8]."""
    rng = np.random.default_rng(1001)
    w1 = rng.normal(0.0, 0.30, (16, 32)).astype(np.float32)
    b1 = rng.normal(0.0, 0.10, 32).astype(np.float32)
    w2 = rng.normal(0.0, 0.30, (32, 8)).astype(np.float32)
    b2 = rng.normal(0.0, 0.10, 8).astype(np.float32)
    nodes = [
        helper.make_node("Gemm", ["x", "W1", "b1"], ["h"], name="gemm1"),
        helper.make_node("Relu", ["h"], ["hr"], name="relu"),
        helper.make_node("Gemm", ["hr", "W2", "b2"], ["y"], name="gemm2"),
    ]
    _save(nodes,
          [_init("W1", w1), _init("b1", b1),
           _init("W2", w2), _init("b2", b2)],
          [helper.make_tensor_value_info("x", TensorProto.FLOAT, [16])],
          [helper.make_tensor_value_info("y", TensorProto.FLOAT, [8])],
          dir_ / "mlp_tiny.onnx", "mlp_tiny")


def build_vit_tiny(dir_: Path) -> None:
    """[64] -> LayerNorm -> Gemm 64->64 -> GELU -> Gemm 64->64 -> LayerNorm
    -> Add residual -> [64]  (minimal transformer-ish MLP block exercising
    the LN / GELU / Add lowering paths).

    NOTE (2026-11-15): despite the name this is ONE MLP block on a single
    vector — no tokens, no attention.  The true ViT is `vit_real_tiny`."""
    rng = np.random.default_rng(2002)
    g1 = rng.normal(1.0, 0.05, 64).astype(np.float32)
    be1 = rng.normal(0.0, 0.05, 64).astype(np.float32)
    w1 = rng.normal(0.0, 0.15, (64, 64)).astype(np.float32)
    b1 = rng.normal(0.0, 0.05, 64).astype(np.float32)
    w2 = rng.normal(0.0, 0.15, (64, 64)).astype(np.float32)
    b2 = rng.normal(0.0, 0.05, 64).astype(np.float32)
    g2 = rng.normal(1.0, 0.05, 64).astype(np.float32)
    be2 = rng.normal(0.0, 0.05, 64).astype(np.float32)
    nodes = [
        helper.make_node("LayerNormalization", ["x", "G1", "Be1"], ["ln1"],
                         name="ln1", epsilon=1e-5),
        helper.make_node("Gemm", ["ln1", "W1", "b1"], ["h"], name="gemm1"),
        helper.make_node("Gelu", ["h"], ["hg"], name="gelu",
                         approximate="tanh"),
        helper.make_node("Gemm", ["hg", "W2", "b2"], ["h2"], name="gemm2"),
        helper.make_node("LayerNormalization", ["h2", "G2", "Be2"], ["ln2"],
                         name="ln2", epsilon=1e-5),
        helper.make_node("Add", ["x", "ln2"], ["y"], name="residual"),
    ]
    _save(nodes,
          [_init("G1", g1), _init("Be1", be1),
           _init("W1", w1), _init("b1", b1),
           _init("W2", w2), _init("b2", b2),
           _init("G2", g2), _init("Be2", be2)],
          [helper.make_tensor_value_info("x", TensorProto.FLOAT, [64])],
          [helper.make_tensor_value_info("y", TensorProto.FLOAT, [64])],
          dir_ / "vit_tiny.onnx", "vit_tiny")


def build_cnn_tiny(dir_: Path) -> None:
    """[1,3,8,8] -> Conv 3->8 3x3 s1 p1 -> Relu -> MaxPool 2x2
    -> Conv 8->16 3x3 s1 p1 -> Relu -> GlobalAveragePool -> Flatten
    -> Gemm 16->4 -> [1,4]."""
    rng = np.random.default_rng(3003)
    w1 = rng.normal(0.0, 0.30, (8, 3, 3, 3)).astype(np.float32)
    b1 = rng.normal(0.0, 0.10, 8).astype(np.float32)
    w2 = rng.normal(0.0, 0.20, (16, 8, 3, 3)).astype(np.float32)
    b2 = rng.normal(0.0, 0.10, 16).astype(np.float32)
    w3 = rng.normal(0.0, 0.30, (16, 4)).astype(np.float32)
    b3 = rng.normal(0.0, 0.10, 4).astype(np.float32)
    nodes = [
        helper.make_node("Conv", ["x", "W1", "b1"], ["c1"], name="conv1",
                         strides=[1, 1], pads=[1, 1, 1, 1]),
        helper.make_node("Relu", ["c1"], ["r1"], name="relu1"),
        helper.make_node("MaxPool", ["r1"], ["p1"], name="pool1",
                         kernel_shape=[2, 2], strides=[2, 2]),
        helper.make_node("Conv", ["p1", "W2", "b2"], ["c2"], name="conv2",
                         strides=[1, 1], pads=[1, 1, 1, 1]),
        helper.make_node("Relu", ["c2"], ["r2"], name="relu2"),
        helper.make_node("GlobalAveragePool", ["r2"], ["gap"], name="gap"),
        helper.make_node("Flatten", ["gap"], ["flat"], name="flatten",
                         axis=1),
        helper.make_node("Gemm", ["flat", "W3", "b3"], ["y"], name="gemm"),
    ]
    _save(nodes,
          [_init("W1", w1), _init("b1", b1),
           _init("W2", w2), _init("b2", b2),
           _init("W3", w3), _init("b3", b3)],
          [helper.make_tensor_value_info("x", TensorProto.FLOAT,
                                         [1, 3, 8, 8])],
          [helper.make_tensor_value_info("y", TensorProto.FLOAT, [1, 4])],
          dir_ / "cnn_tiny.onnx", "cnn_tiny")


def build_ext_tiny(dir_: Path) -> None:
    """Exercises the 2026-10-16 extension ops (15..=22):
    [1,3,8,8] -> Conv 3->8 p1 -> Clip(0,6) -> depthwise Conv 3x3 p1
    -> Sigmoid -> Pad(H+1) -> Slice(H 1..9) -> Tanh; Clip output sliced
    the same way -> Sub; Div(sub, tanh) -> GlobalAveragePool -> Flatten
    -> Gemm 8->32 -> [1,32].  Reference: onnxruntime agrees with the
    golden to ~2e-7 (checked when the fixture was added)."""
    rng = np.random.default_rng(5005)

    def iinit(name, vals):
        return helper.make_tensor(name, TensorProto.INT64, [len(vals)],
                                  vals)
    nodes = [
        helper.make_node("Conv", ["x", "w1", "b1"], ["c1"], name="conv1",
                         pads=[1, 1, 1, 1]),
        helper.make_node("Clip", ["c1", "lo", "hi"], ["r6"], name="clip"),
        helper.make_node("Conv", ["r6", "wd", "bd"], ["dw"], name="dw",
                         group=8, pads=[1, 1, 1, 1]),
        helper.make_node("Sigmoid", ["dw"], ["sg"], name="sig"),
        helper.make_node("Pad", ["sg", "pads"], ["pd"], name="pad"),
        helper.make_node("Slice", ["pd", "st", "en", "ax"], ["sl"],
                         name="slice"),
        helper.make_node("Tanh", ["sl"], ["th"], name="tanh"),
        helper.make_node("Slice", ["r6", "st0", "en0", "ax"], ["r6s"],
                         name="slice2"),
        helper.make_node("Sub", ["th", "r6s"], ["sb"], name="sub"),
        helper.make_node("Div", ["sb", "th"], ["dv"], name="div"),
        helper.make_node("GlobalAveragePool", ["dv"], ["gp"], name="gap"),
        helper.make_node("Flatten", ["gp"], ["fl"], name="flatten", axis=1),
        helper.make_node("Gemm", ["fl", "wg", "bg"], ["y"], name="gemm",
                         transB=1),
    ]
    inits = [
        _init("w1", rng.normal(0.0, 0.30, (8, 3, 3, 3))),
        _init("b1", rng.normal(0.0, 0.10, 8)),
        _init("lo", np.array(0.0)), _init("hi", np.array(6.0)),
        _init("wd", rng.normal(0.0, 0.30, (8, 1, 3, 3))),
        _init("bd", rng.normal(0.0, 0.10, 8)),
        iinit("pads", [0, 0, 1, 0, 0, 0, 0, 0]),
        iinit("st", [1]), iinit("en", [9]), iinit("ax", [2]),
        iinit("st0", [0]), iinit("en0", [8]),
        _init("wg", rng.normal(0.0, 0.30, (32, 8))),
        _init("bg", rng.normal(0.0, 0.10, 32)),
    ]
    _save(nodes, inits,
          [helper.make_tensor_value_info("x", TensorProto.FLOAT,
                                         [1, 3, 8, 8])],
          [helper.make_tensor_value_info("y", TensorProto.FLOAT, [1, 32])],
          dir_ / "ext_tiny.onnx", "ext_tiny")


def _iinit(name, vals):
    a = np.asarray(vals, dtype=np.int64)
    return helper.make_tensor(name, TensorProto.INT64, list(a.shape),
                              a.reshape(-1).tolist())


def build_vit_real_tiny(dir_: Path) -> None:
    """A TRUE tiny Vision Transformer in the shape timm exports one
    (2026-11-15): [1,3,28,28] -> patch-embed Conv 3->64 k14 s14 (4 patches)
    -> class token + position embedding (5 tokens x 64) -> 2 pre-norm blocks
    with 2-head attention (fused qkv Linear, rank-5 reshape/permute, unbind)
    -> final LayerNorm -> class token [1,64].

    Block 1 uses the GELU(erf) MLP (ViT-B/L, UNI, Phikon); block 2 uses the
    SwiGLU MLP and LayerScale on both residual branches (DINOv2-giant
    family: Prov-GigaPath, H-optimus-0, Virchow, UNI2-h), so both timm
    families are exercised.  Weights are N(0, 1/sqrt(fan_in)); seeds are
    NOT tuned to pass a gate."""
    rng = np.random.default_rng(5005)
    d, heads, tokens = 64, 2, 5
    hd = d // heads
    inits, nodes = [], []

    def lin(name, fan_in, fan_out):
        inits.append(_init(f"{name}_W", rng.normal(
            0.0, fan_in ** -0.5, (fan_in, fan_out)).astype(np.float32)))
        inits.append(_init(f"{name}_b", rng.normal(
            0.0, 0.02, fan_out).astype(np.float32)))

    def linear(name, x, out):
        nodes.append(helper.make_node("MatMul", [x, f"{name}_W"],
                                      [f"{name}_mm"], name=f"{name}_mm"))
        nodes.append(helper.make_node("Add", [f"{name}_mm", f"{name}_b"],
                                      [out], name=f"{name}_add"))

    def layernorm(name, x, out):
        inits.append(_init(f"{name}_g", rng.normal(1.0, 0.05, d)))
        inits.append(_init(f"{name}_be", rng.normal(0.0, 0.05, d)))
        nodes.append(helper.make_node(
            "LayerNormalization", [x, f"{name}_g", f"{name}_be"], [out],
            name=name, epsilon=1e-6))

    inits += [
        _init("pe_W", rng.normal(0.0, (3 * 14 * 14) ** -0.5,
                                 (d, 3, 14, 14)).astype(np.float32)),
        _init("pe_b", rng.normal(0.0, 0.02, d).astype(np.float32)),
        _init("cls", rng.normal(0.0, 0.5, (1, 1, d)).astype(np.float32)),
        _init("pos", rng.normal(0.0, 0.5, (1, tokens, d)).astype(np.float32)),
        _init("scale", np.asarray(hd ** -0.5, np.float32)),
        _iinit("s_tok", [1, d, 4]),
        _iinit("s5", [1, tokens, 3, heads, hd]),
        _iinit("s3", [1, tokens, d]),
        _iinit("i0", 0), _iinit("i1", 1), _iinit("i2", 2),
    ]
    nodes += [
        helper.make_node("Conv", ["x", "pe_W", "pe_b"], ["pe"], name="patch",
                         strides=[14, 14], pads=[0, 0, 0, 0]),
        helper.make_node("Reshape", ["pe", "s_tok"], ["pe_f"], name="pe_f"),
        helper.make_node("Transpose", ["pe_f"], ["pe_t"], name="pe_t",
                         perm=[0, 2, 1]),
        helper.make_node("Concat", ["cls", "pe_t"], ["cat"], name="cat",
                         axis=1),
        helper.make_node("Add", ["cat", "pos"], ["h0"], name="pos_add"),
    ]

    def attention(b, x, out):
        lin(f"b{b}_qkv", d, 3 * d)
        lin(f"b{b}_proj", d, d)
        linear(f"b{b}_qkv", x, f"b{b}_qkv_o")
        nodes.extend([
            helper.make_node("Reshape", [f"b{b}_qkv_o", "s5"], [f"b{b}_q5"],
                             name=f"b{b}_r5"),
            helper.make_node("Transpose", [f"b{b}_q5"], [f"b{b}_qp"],
                             name=f"b{b}_perm", perm=[2, 0, 3, 1, 4]),
            helper.make_node("Gather", [f"b{b}_qp", "i0"], [f"b{b}_q"],
                             name=f"b{b}_gq", axis=0),
            helper.make_node("Gather", [f"b{b}_qp", "i1"], [f"b{b}_k"],
                             name=f"b{b}_gk", axis=0),
            helper.make_node("Gather", [f"b{b}_qp", "i2"], [f"b{b}_v"],
                             name=f"b{b}_gv", axis=0),
            helper.make_node("Mul", [f"b{b}_q", "scale"], [f"b{b}_qs"],
                             name=f"b{b}_qscale"),
            helper.make_node("Transpose", [f"b{b}_k"], [f"b{b}_kt"],
                             name=f"b{b}_kt", perm=[0, 1, 3, 2]),
            helper.make_node("MatMul", [f"b{b}_qs", f"b{b}_kt"],
                             [f"b{b}_att"], name=f"b{b}_qk"),
            helper.make_node("Softmax", [f"b{b}_att"], [f"b{b}_p"],
                             name=f"b{b}_sm", axis=-1),
            helper.make_node("MatMul", [f"b{b}_p", f"b{b}_v"], [f"b{b}_ctx"],
                             name=f"b{b}_av"),
            helper.make_node("Transpose", [f"b{b}_ctx"], [f"b{b}_ct"],
                             name=f"b{b}_ct", perm=[0, 2, 1, 3]),
            helper.make_node("Reshape", [f"b{b}_ct", "s3"], [f"b{b}_fl"],
                             name=f"b{b}_r3"),
        ])
        linear(f"b{b}_proj", f"b{b}_fl", out)

    def layerscale(name, x, out):
        inits.append(_init(name, rng.uniform(0.2, 1.0, d)))
        nodes.append(helper.make_node("Mul", [x, name], [out], name=name))

    # Block 1: GELU(erf) MLP, no LayerScale.
    layernorm("b1_ln1", "h0", "b1_n1")
    attention(1, "b1_n1", "b1_a")
    nodes.append(helper.make_node("Add", ["h0", "b1_a"], ["b1_h"],
                                  name="b1_res1"))
    layernorm("b1_ln2", "b1_h", "b1_n2")
    lin("b1_fc1", d, 4 * d)
    lin("b1_fc2", 4 * d, d)
    linear("b1_fc1", "b1_n2", "b1_f1")
    nodes.append(helper.make_node("Gelu", ["b1_f1"], ["b1_g"],
                                  name="b1_gelu"))
    linear("b1_fc2", "b1_g", "b1_f2")
    nodes.append(helper.make_node("Add", ["b1_h", "b1_f2"], ["h1"],
                                  name="b1_res2"))

    # Block 2: SwiGLU MLP + LayerScale on both branches.
    layernorm("b2_ln1", "h1", "b2_n1")
    attention(2, "b2_n1", "b2_a")
    layerscale("b2_ls1", "b2_a", "b2_as")
    nodes.append(helper.make_node("Add", ["h1", "b2_as"], ["b2_h"],
                                  name="b2_res1"))
    layernorm("b2_ln2", "b2_h", "b2_n2")
    lin("b2_fc1", d, 4 * d)
    lin("b2_fc2", 2 * d, d)
    linear("b2_fc1", "b2_n2", "b2_f1")
    nodes.extend([
        helper.make_node("Split", ["b2_f1"], ["b2_sa", "b2_sb"],
                         name="b2_split", axis=-1, num_outputs=2),
        helper.make_node("Sigmoid", ["b2_sa"], ["b2_sig"], name="b2_sig"),
        helper.make_node("Mul", ["b2_sig", "b2_sa"], ["b2_silu"],
                         name="b2_silu"),
        helper.make_node("Mul", ["b2_silu", "b2_sb"], ["b2_gate"],
                         name="b2_gate"),
    ])
    linear("b2_fc2", "b2_gate", "b2_f2")
    layerscale("b2_ls2", "b2_f2", "b2_fs")
    nodes.append(helper.make_node("Add", ["b2_h", "b2_fs"], ["h2"],
                                  name="b2_res2"))

    layernorm("ln_f", "h2", "hn")
    nodes.append(helper.make_node("Gather", ["hn", "i0"], ["y"], name="cls_out",
                                  axis=1))
    _save(nodes, inits,
          [helper.make_tensor_value_info("x", TensorProto.FLOAT,
                                         [1, 3, 28, 28])],
          [helper.make_tensor_value_info("y", TensorProto.FLOAT, [1, d])],
          dir_ / "vit_real_tiny.onnx", "vit_real_tiny")


def build_cnn_real_tiny(dir_: Path) -> None:
    """ResNet-style CNN (2026-11-15): [1,3,16,16] -> Conv 3->16 k3 p1 + BN +
    ReLU -> MaxPool 2x2 -> residual block (Conv 16->32 k3 s2 p1 + BN + ReLU,
    Conv 32->32 k3 p1 + BN; shortcut Conv 16->32 k1 s2 + BN; Add; ReLU)
    -> GlobalAveragePool -> Flatten -> Gemm 32->8 -> [1,8].
    BatchNorm is left in the ONNX on purpose: the compiler must fold it."""
    rng = np.random.default_rng(6006)
    inits, nodes = [], []

    def conv_bn(name, x, out, c_in, c_out, k, stride, pad):
        inits.append(_init(f"{name}_W", rng.normal(
            0.0, (c_in * k * k) ** -0.5,
            (c_out, c_in, k, k)).astype(np.float32)))
        inits.append(_init(f"{name}_s", rng.uniform(0.8, 1.2, c_out)))
        inits.append(_init(f"{name}_b", rng.normal(0.0, 0.1, c_out)))
        inits.append(_init(f"{name}_m", rng.normal(0.0, 0.1, c_out)))
        inits.append(_init(f"{name}_v", rng.uniform(0.5, 1.5, c_out)))
        nodes.append(helper.make_node(
            "Conv", [x, f"{name}_W"], [f"{name}_c"], name=f"{name}_conv",
            strides=[stride, stride], pads=[pad] * 4))
        nodes.append(helper.make_node(
            "BatchNormalization",
            [f"{name}_c", f"{name}_s", f"{name}_b", f"{name}_m",
             f"{name}_v"], [out], name=f"{name}_bn", epsilon=1e-5))

    conv_bn("stem", "x", "stem_o", 3, 16, 3, 1, 1)
    nodes.append(helper.make_node("Relu", ["stem_o"], ["stem_r"],
                                  name="stem_relu"))
    nodes.append(helper.make_node("MaxPool", ["stem_r"], ["pool"],
                                  name="pool", kernel_shape=[2, 2],
                                  strides=[2, 2]))
    conv_bn("r1", "pool", "r1_o", 16, 32, 3, 2, 1)
    nodes.append(helper.make_node("Relu", ["r1_o"], ["r1_r"], name="r1_relu"))
    conv_bn("r2", "r1_r", "r2_o", 32, 32, 3, 1, 1)
    conv_bn("sc", "pool", "sc_o", 16, 32, 1, 2, 0)
    nodes.append(helper.make_node("Add", ["r2_o", "sc_o"], ["res"],
                                  name="res_add"))
    nodes.append(helper.make_node("Relu", ["res"], ["res_r"],
                                  name="res_relu"))
    nodes.append(helper.make_node("GlobalAveragePool", ["res_r"], ["gap"],
                                  name="gap"))
    nodes.append(helper.make_node("Flatten", ["gap"], ["flat"],
                                  name="flatten", axis=1))
    inits.append(_init("fc_W", rng.normal(0.0, 32 ** -0.5,
                                          (32, 8)).astype(np.float32)))
    inits.append(_init("fc_b", rng.normal(0.0, 0.05, 8).astype(np.float32)))
    nodes.append(helper.make_node("Gemm", ["flat", "fc_W", "fc_b"], ["y"],
                                  name="fc"))
    _save(nodes, inits,
          [helper.make_tensor_value_info("x", TensorProto.FLOAT,
                                         [1, 3, 16, 16])],
          [helper.make_tensor_value_info("y", TensorProto.FLOAT, [1, 8])],
          dir_ / "cnn_real_tiny.onnx", "cnn_real_tiny")


def build_seg_tiny(dir_: Path) -> None:
    """Dense-output decoder in the shape of GigaTIME-Flash's (2026-11-15):
    [1,3,16,16] -> Conv 3->8 k3 p1 + ReLU -> MaxPool 2x2 -> [1,8,8,8]; two
    upsampling paths — ConvTranspose 8->8 2x2/2 and bilinear 2x Resize with
    align_corners (nn.Upsample) — added; Conv 8->4 1x1; Sigmoid ->
    [1,4,16,16].  Seed chosen once, not tuned."""
    rng = np.random.default_rng(7007)
    w1 = rng.normal(0.0, 27 ** -0.5, (8, 3, 3, 3)).astype(np.float32)
    b1 = rng.normal(0.0, 0.1, 8).astype(np.float32)
    wt = rng.normal(0.0, 8 ** -0.5, (8, 8, 2, 2)).astype(np.float32)
    bt = rng.normal(0.0, 0.1, 8).astype(np.float32)
    w2 = rng.normal(0.0, 8 ** -0.5, (4, 8, 1, 1)).astype(np.float32)
    b2 = rng.normal(0.0, 0.1, 4).astype(np.float32)
    nodes = [
        helper.make_node("Conv", ["x", "W1", "b1"], ["c1"], name="conv1",
                         strides=[1, 1], pads=[1, 1, 1, 1]),
        helper.make_node("Relu", ["c1"], ["r1"], name="relu1"),
        helper.make_node("MaxPool", ["r1"], ["p1"], name="pool1",
                         kernel_shape=[2, 2], strides=[2, 2]),
        helper.make_node("ConvTranspose", ["p1", "Wt", "bt"], ["up_t"],
                         name="up_t", kernel_shape=[2, 2], strides=[2, 2]),
        helper.make_node("Resize", ["p1", "roi", "sc"], ["up_b"],
                         name="up_b", mode="linear",
                         coordinate_transformation_mode="align_corners"),
        helper.make_node("Add", ["up_t", "up_b"], ["s"], name="sum"),
        helper.make_node("Conv", ["s", "W2", "b2"], ["c2"], name="head"),
        helper.make_node("Sigmoid", ["c2"], ["y"], name="sigmoid"),
    ]
    _save(nodes,
          [_init("W1", w1), _init("b1", b1), _init("Wt", wt), _init("bt", bt),
           _init("W2", w2), _init("b2", b2),
           _init("roi", np.zeros(0, np.float32)),
           _init("sc", np.asarray([1, 1, 2, 2], np.float32))],
          [helper.make_tensor_value_info("x", TensorProto.FLOAT,
                                         [1, 3, 16, 16])],
          [helper.make_tensor_value_info("y", TensorProto.FLOAT,
                                         [1, 4, 16, 16])],
          dir_ / "seg_tiny.onnx", "seg_tiny")


BUILDERS = {
    "mlp_tiny": build_mlp_tiny,
    "vit_tiny": build_vit_tiny,
    "cnn_tiny": build_cnn_tiny,
    "ext_tiny": build_ext_tiny,
    "vit_real_tiny": build_vit_real_tiny,
    "cnn_real_tiny": build_cnn_real_tiny,
    "seg_tiny": build_seg_tiny,
}

# Fixtures whose expected.f32le is the onnxruntime FLOAT output rather than
# the compiler's own NumPy reference — an independent golden (2026-11-15).
ORT_GOLDEN = {"vit_real_tiny", "cnn_real_tiny", "seg_tiny"}


def main() -> int:
    # Optional fixture names: regenerate only those (the committed goldens
    # of the others must not churn when one fixture is added).
    names = sys.argv[1:] or list(BUILDERS)
    for name in names:
        builder = BUILDERS[name]
        fdir = HERE / name
        fdir.mkdir(parents=True, exist_ok=True)
        builder(fdir)
        print(f"built {fdir / (name + '.onnx')}")
        cmd = [sys.executable, str(COMPILER),
               str(fdir / f"{name}.onnx"),
               str(fdir / f"{name}.nxgraph"),
               "--name", name,
               "--random-input", "7",
               "--golden", str(fdir)]
        print(f"+ {' '.join(cmd)}")
        subprocess.run(cmd, check=True, cwd=str(ROOT))
        if name in ORT_GOLDEN:
            import json

            import onnxruntime as ort
            meta = json.loads((fdir / "meta.json").read_text())
            x = np.fromfile(fdir / "input.f32le", dtype="<f4").reshape(
                meta["input_dims"])
            y = ort.InferenceSession(
                str(fdir / f"{name}.onnx"),
                providers=["CPUExecutionProvider"]).run(None, {"x": x})[0]
            np.ascontiguousarray(y, dtype="<f4").tofile(
                fdir / "expected.f32le")
            print(f"  expected.f32le <- onnxruntime float ({y.shape})")
    print("all fixtures OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
