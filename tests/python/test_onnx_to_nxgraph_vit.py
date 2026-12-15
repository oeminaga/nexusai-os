"""Host tests for the real-ViT lowering in tools/onnx_to_nxgraph.py (2026-11-15).

Each test builds a small ONNX graph with onnx.helper (no torch), compiles it
and checks the emitted NXGraph ops plus the compiler's own f32-vs-int8
self-check.  Float outputs are additionally compared with onnxruntime, so the
lowering is checked against an independent implementation, not just against
the compiler's emulation of itself.

Run: .venv/bin/python3 -m pytest tests/python/test_onnx_to_nxgraph_vit.py -q
Spec: docs/superpowers/specs/2026-11-15-nxgraph-real-vit-pathology-design.md
"""

from __future__ import annotations

import pathlib
import subprocess
import sys

import numpy as np
import onnx
import onnxruntime as ort
import pytest
from onnx import TensorProto, helper

REPO = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tools"))

import onnx_to_nxgraph as nx  # noqa: E402


def _init(name, arr, dtype=np.float32):
    a = np.asarray(arr, dtype=dtype)
    return helper.make_tensor(
        name,
        TensorProto.FLOAT if dtype == np.float32 else TensorProto.INT64,
        a.shape, a.reshape(-1).tolist())


def _save(tmp_path, name, nodes, inits, in_dims, out_dims, opset=20):
    graph = helper.make_graph(
        nodes, name,
        [helper.make_tensor_value_info("x", TensorProto.FLOAT, in_dims)],
        [helper.make_tensor_value_info("y", TensorProto.FLOAT, out_dims)],
        inits)
    model = helper.make_model(
        graph, opset_imports=[helper.make_opsetid("", opset)])
    model.ir_version = 10
    onnx.checker.check_model(model)
    path = tmp_path / f"{name}.onnx"
    onnx.save(model, str(path))
    return path


def _compile_and_check(tmp_path, path, in_dims, seed=1):
    """Compile, run the self-check, and compare the float executor with
    onnxruntime.  Returns the Compiler."""
    comp, dims = nx.compile_model(path, tmp_path / "out.nxgraph", path.stem)
    assert tuple(dims) == tuple(in_dims)
    x = np.random.default_rng(seed).uniform(-1, 1, in_dims).astype(np.float32)
    ok, out_f32 = nx.self_check(comp, x)
    want = ort.InferenceSession(
        str(path), providers=["CPUExecutionProvider"]).run(None, {"x": x})[0]
    np.testing.assert_allclose(
        out_f32.reshape(-1), want.reshape(-1), rtol=1e-4, atol=1e-5)
    assert ok, "self-check (f32 vs int8 emulation) failed"
    return comp


def _opcodes(comp):
    return [op.opcode for op in comp.ops]


def test_batched_matmul_compiles_and_selfchecks(tmp_path):
    rng = np.random.default_rng(10)
    w = rng.normal(0, 0.2, (32, 16)).astype(np.float32)  # ONNX MatMul: [K, N]
    path = _save(tmp_path, "bmm",
                 [helper.make_node("MatMul", ["x", "W"], ["y"], name="mm")],
                 [_init("W", w)], [5, 32], [5, 16])
    comp = _compile_and_check(tmp_path, path, [5, 32])
    assert _opcodes(comp) == [nx.OP_MATMUL]
    assert comp.tensors[comp.ops[0].output].dims == (5, 16)


def test_linear_bias_is_fused_into_the_matmul(tmp_path):
    rng = np.random.default_rng(11)
    w = rng.normal(0, 0.2, (32, 16)).astype(np.float32)
    b = rng.normal(0, 0.1, 16).astype(np.float32)
    path = _save(tmp_path, "lin",
                 [helper.make_node("MatMul", ["x", "W"], ["h"], name="mm"),
                  helper.make_node("Add", ["B", "h"], ["y"], name="bias")],
                 [_init("W", w), _init("B", b)], [1, 5, 32], [1, 5, 16])
    comp = _compile_and_check(tmp_path, path, [1, 5, 32])
    assert _opcodes(comp) == [nx.OP_MATMUL], "torch Linear = MatMul + Add"
    assert comp.ops[0].attrs[0] != nx.NO_WEIGHT


def _attention_nodes(d, heads, tokens, rng):
    """Pre-norm-free single attention layer over x[1,tokens,d] in the shape
    timm exports it: fused qkv Linear -> rank-5 reshape/permute -> unbind."""
    hd = d // heads
    inits = [
        _init("Wqkv", rng.normal(0, 0.2, (d, 3 * d))),
        _init("Bqkv", rng.normal(0, 0.05, 3 * d)),
        _init("Wo", rng.normal(0, 0.2, (d, d))),
        _init("Bo", rng.normal(0, 0.05, d)),
        _init("scale", np.float32(hd ** -0.5).reshape(())),
        _init("s5", [1, tokens, 3, heads, hd], np.int64),
        _init("s3", [1, tokens, d], np.int64),
        _init("i0", np.int64(0).reshape(()), np.int64),
        _init("i1", np.int64(1).reshape(()), np.int64),
        _init("i2", np.int64(2).reshape(()), np.int64),
    ]
    nodes = [
        helper.make_node("MatMul", ["x", "Wqkv"], ["qkv0"], name="qkv"),
        helper.make_node("Add", ["qkv0", "Bqkv"], ["qkv1"], name="qkv_b"),
        helper.make_node("Reshape", ["qkv1", "s5"], ["qkv5"], name="r5"),
        helper.make_node("Transpose", ["qkv5"], ["qkvp"], name="perm",
                         perm=[2, 0, 3, 1, 4]),
        helper.make_node("Gather", ["qkvp", "i0"], ["q"], name="gq", axis=0),
        helper.make_node("Gather", ["qkvp", "i1"], ["k"], name="gk", axis=0),
        helper.make_node("Gather", ["qkvp", "i2"], ["v"], name="gv", axis=0),
        helper.make_node("Mul", ["q", "scale"], ["qs"], name="qscale"),
        helper.make_node("Transpose", ["k"], ["kt"], name="kt",
                         perm=[0, 1, 3, 2]),
        helper.make_node("MatMul", ["qs", "kt"], ["att"], name="qk"),
        helper.make_node("Softmax", ["att"], ["p"], name="sm", axis=-1),
        helper.make_node("MatMul", ["p", "v"], ["ctx"], name="av"),
        helper.make_node("Transpose", ["ctx"], ["ctxt"], name="ct",
                         perm=[0, 2, 1, 3]),
        helper.make_node("Reshape", ["ctxt", "s3"], ["flat"], name="r3"),
        helper.make_node("MatMul", ["flat", "Wo"], ["o0"], name="proj"),
        helper.make_node("Add", ["o0", "Bo"], ["y"], name="proj_b"),
    ]
    return nodes, inits


def test_attention_block_compiles(tmp_path):
    rng = np.random.default_rng(12)
    nodes, inits = _attention_nodes(32, 2, 5, rng)
    path = _save(tmp_path, "attn", nodes, inits, [1, 5, 32], [1, 5, 32])
    comp = _compile_and_check(tmp_path, path, [1, 5, 32])
    ops = _opcodes(comp)
    assert ops.count(nx.OP_MATMUL_DYN) == 2
    assert ops.count(nx.OP_MATMUL) == 2
    assert all(len(t.dims) <= 4 for t in comp.tensors), "rank must stay <= 4"


def test_const_operands(tmp_path):
    rng = np.random.default_rng(13)
    cls = rng.normal(0, 1, (1, 1, 32)).astype(np.float32)
    pos = rng.normal(0, 1, (1, 5, 32)).astype(np.float32)
    gamma = rng.normal(1, 0.1, 32).astype(np.float32)
    path = _save(tmp_path, "const",
                 [helper.make_node("Concat", ["CLS", "x"], ["t"], name="cat",
                                   axis=1),
                  helper.make_node("Add", ["t", "POS"], ["u"], name="pos"),
                  helper.make_node("Mul", ["u", "G"], ["v"], name="ls"),
                  helper.make_node("Sub", ["ONE", "v"], ["y"], name="rsub")],
                 [_init("CLS", cls), _init("POS", pos), _init("G", gamma),
                  _init("ONE", np.float32(1.0).reshape(()))],
                 [1, 4, 32], [1, 5, 32])
    comp = _compile_and_check(tmp_path, path, [1, 4, 32])
    assert _opcodes(comp).count(nx.OP_CONST) == 4
    # LayerScale gamma stays a last-dim vector, not a full [1,5,32] copy.
    const_lens = sorted(
        comp.weights[op.weight_idx].f32.size
        for op in comp.ops if op.opcode == nx.OP_CONST)
    assert const_lens == [1, 32, 32, 160]


def test_gelu_forms(tmp_path):
    # ONNX Gelu with no attribute is the exact (erf) form.
    path = _save(tmp_path, "gelu_node",
                 [helper.make_node("Gelu", ["x"], ["y"], name="g")],
                 [], [1, 5, 8], [1, 5, 8])
    comp = _compile_and_check(tmp_path, path, [1, 5, 8])
    assert [o.opcode for o in comp.ops] == [nx.OP_GELU_ERF]
    # approximate="tanh" keeps the original form (attrs all zero).
    path = _save(tmp_path, "gelu_tanh",
                 [helper.make_node("Gelu", ["x"], ["y"], name="g",
                                   approximate="tanh")],
                 [], [1, 5, 8], [1, 5, 8])
    comp = _compile_and_check(tmp_path, path, [1, 5, 8])
    assert [(o.opcode, o.attrs[0]) for o in comp.ops] == [(nx.OP_GELU, 0)]
    # The Div/Erf/Add/Mul/Mul pattern older exporters emit, both Mul orders.
    consts = [_init("SQ", np.float32(np.sqrt(2.0)).reshape(())),
              _init("ONE", np.float32(1.0).reshape(())),
              _init("HALF", np.float32(0.5).reshape(()))]
    a = [helper.make_node("Div", ["x", "SQ"], ["d"], name="d"),
         helper.make_node("Erf", ["d"], ["e"], name="e"),
         helper.make_node("Add", ["e", "ONE"], ["a"], name="a"),
         helper.make_node("Mul", ["x", "a"], ["m"], name="m"),
         helper.make_node("Mul", ["m", "HALF"], ["y"], name="h")]
    b = [helper.make_node("Div", ["x", "SQ"], ["d"], name="d"),
         helper.make_node("Erf", ["d"], ["e"], name="e"),
         helper.make_node("Add", ["e", "ONE"], ["a"], name="a"),
         helper.make_node("Mul", ["x", "HALF"], ["m"], name="m"),
         helper.make_node("Mul", ["m", "a"], ["y"], name="h")]
    for name, nodes in (("erf_a", a), ("erf_b", b)):
        path = _save(tmp_path, name, nodes, consts, [1, 5, 8], [1, 5, 8],
                     opset=17)
        comp = _compile_and_check(tmp_path, path, [1, 5, 8])
        assert [o.opcode for o in comp.ops] == [nx.OP_GELU_ERF]


def test_split_and_gather(tmp_path):
    # SwiGLU: split the hidden in two on the last axis, SiLU(a) * b.
    path = _save(tmp_path, "split",
                 [helper.make_node("Split", ["x"], ["a", "b"], name="sp",
                                   axis=-1, num_outputs=2),
                  helper.make_node("Sigmoid", ["a"], ["s"], name="sig"),
                  helper.make_node("Mul", ["s", "a"], ["sa"], name="silu"),
                  helper.make_node("Mul", ["sa", "b"], ["y"], name="gate")],
                 [], [1, 5, 16], [1, 5, 8])
    comp = _compile_and_check(tmp_path, path, [1, 5, 16])
    assert _opcodes(comp) == [nx.OP_SLICE, nx.OP_SLICE, nx.OP_SILU, nx.OP_MUL]
    # Class-token readout: Gather(index 0) on the token axis drops the axis.
    path = _save(tmp_path, "gather",
                 [helper.make_node("Gather", ["x", "I"], ["y"], name="cls",
                                   axis=1)],
                 [_init("I", np.int64(0).reshape(()), np.int64)],
                 [1, 5, 16], [1, 16])
    comp = _compile_and_check(tmp_path, path, [1, 5, 16])
    assert _opcodes(comp) == [nx.OP_SLICE, nx.OP_RESHAPE]
    assert comp.tensors[comp.output_id].dims == (1, 16)


def test_reduce_mean_over_tokens(tmp_path):
    # Virchow-style mean patch token: ReduceMean over the token axis.
    path = _save(tmp_path, "rmean",
                 [helper.make_node("ReduceMean", ["x", "AX"], ["y"],
                                   name="mean", keepdims=0)],
                 [_init("AX", [1], np.int64)], [1, 5, 16], [1, 16])
    comp = _compile_and_check(tmp_path, path, [1, 5, 16])
    assert nx.OP_MATMUL_DYN in _opcodes(comp)


def test_unsupported_op_names_op_and_writes_nothing(tmp_path):
    path = _save(tmp_path, "einsum",
                 [helper.make_node("Einsum", ["x"], ["y"], name="es",
                                   equation="ij->ji")],
                 [], [4, 4], [4, 4])
    out = tmp_path / "einsum.nxgraph"
    with pytest.raises(nx.CompileError, match="Einsum"):
        nx.compile_model(path, out, "einsum")
    proc = subprocess.run(
        [sys.executable, str(REPO / "tools" / "onnx_to_nxgraph.py"),
         str(path), str(out)], capture_output=True, text=True)
    assert proc.returncode == 1
    assert "Einsum" in proc.stderr
    assert not out.exists()
    assert not out.with_suffix(".geometries.json").exists()


def test_emulation_rounds_half_away():
    # Kernel contract (int8_sym_quant.rs): halves round AWAY from zero.
    # max 127 -> scale exactly 1.0, so this pins the rounding mode itself.
    q, scale = nx.quantize_symmetric_int8(
        np.array([127.0, 2.5, -2.5, 0.5, -0.5, 0.0], np.float32))
    assert scale == 1.0
    assert q.tolist() == [127, 3, -3, 1, -1, 0]
    q, scale = nx.quantize_symmetric_int8(np.zeros(4, np.float32))
    assert scale == 1.0 and q.tolist() == [0, 0, 0, 0]


def test_peak_arena_matches_reuse_rule(tmp_path, capsys):
    # x -> Relu -> Sigmoid -> Tanh -> Add(., x): t1 is dead once t2 exists,
    # so t3 lands on t1's span and y on t2's: peak = 3 spans of 40, not 5
    # (the kernel twin, nx_arena_reuse_output_never_aliases_inputs, pins 18
    # f32 for the same chain at 6 elements per tensor).
    path = _save(tmp_path, "chain",
                 [helper.make_node("Relu", ["x"], ["t1"], name="r"),
                  helper.make_node("Sigmoid", ["t1"], ["t2"], name="s"),
                  helper.make_node("Tanh", ["t2"], ["t3"], name="t"),
                  helper.make_node("Add", ["t3", "x"], ["y"], name="a")],
                 [], [1, 5, 8], [1, 5, 8])
    comp, _ = nx.compile_model(path, tmp_path / "c.nxgraph", "chain")
    assert sum(int(np.prod(t.dims)) for t in comp.tensors) == 200
    assert nx.peak_arena_f32(comp) == 120


def test_bias_fusion_never_crosses_an_alias(tmp_path):
    # Final-review I3: a no-op Gather aliases a second NAME onto the MatMul's
    # tensor.  The bias on that alias must not be folded into the MatMul,
    # because the un-biased MatMul output is still consumed by the Mul.
    rng = np.random.default_rng(21)
    w = rng.normal(0, 0.3, (16, 8)).astype(np.float32)
    b = rng.normal(0, 1.0, 8).astype(np.float32)
    path = _save(tmp_path, "alias",
                 [helper.make_node("MatMul", ["x", "W"], ["mm"], name="mm"),
                  helper.make_node("Gather", ["mm", "I"], ["g"], name="g",
                                   axis=0),
                  helper.make_node("Add", ["g", "B"], ["z"], name="z"),
                  helper.make_node("Mul", ["z", "mm"], ["y"], name="y")],
                 [_init("W", w), _init("B", b),
                  _init("I", [0], np.int64)], [1, 5, 16], [1, 5, 8])
    _compile_and_check(tmp_path, path, [1, 5, 16])
    # ... and never into a MatMul that is itself the graph output's alias.
    path = _save(tmp_path, "out_alias",
                 [helper.make_node("MatMul", ["x", "W"], ["mm"], name="mm"),
                  helper.make_node("Gather", ["mm", "I"], ["g"], name="g",
                                   axis=0),
                  helper.make_node("Add", ["g", "B"], ["z"], name="z"),
                  helper.make_node("Sub", ["z", "mm"], ["y"], name="y")],
                 [_init("W", w), _init("B", b),
                  _init("I", [0], np.int64)], [1, 5, 16], [1, 5, 8])
    _compile_and_check(tmp_path, path, [1, 5, 16])


def test_swin_style_rank6_reshape_names_the_node(tmp_path):
    # Final-review I4: window partitioning reshapes to rank 6.  The error
    # must name the ONNX op and node, like every other unsupported construct.
    path = _save(tmp_path, "swin",
                 [helper.make_node("Reshape", ["x", "S"], ["y"],
                                   name="window_partition")],
                 [_init("S", [1, 2, 4, 2, 4, 6], np.int64)],
                 [1, 8, 8, 6], [1, 2, 4, 2, 4, 6])
    with pytest.raises(nx.CompileError,
                       match=r"Reshape 'window_partition'.*rank 6"):
        nx.compile_model(path, tmp_path / "swin.nxgraph", "swin")


def test_failed_compile_removes_a_stale_output(tmp_path):
    # Final-review I4: a .nxgraph left by an earlier good compile must not
    # survive a failed one — the caller would deploy the old model.
    out = tmp_path / "m.nxgraph"
    geom = out.with_suffix(".geometries.json")
    out.write_bytes(b"stale")
    geom.write_text("stale")
    bad = _save(tmp_path, "bad",
                [helper.make_node("Einsum", ["x"], ["y"], name="es",
                                  equation="ij->ji")], [], [4, 4], [4, 4])
    proc = subprocess.run(
        [sys.executable, str(REPO / "tools" / "onnx_to_nxgraph.py"),
         str(bad), str(out)], capture_output=True, text=True)
    assert proc.returncode == 1
    assert not out.exists() and not geom.exists()


def test_int8_weight_wider_than_i32_safe_is_a_compile_error(tmp_path):
    # Final-review I1: the kernel refuses K > 133144 (i32 accumulator).
    comp = nx.Compiler("wide")
    with pytest.raises(nx.CompileError, match="133144"):
        comp.add_int8_weight(np.ones((1, 133_150), np.float32))


# ── dense-output decoders (GigaTIME-Flash, 2026-11-15) ─────────────────────

def _resize_inits(scales=None, sizes=None):
    inits = [_init("ROI", np.zeros(0, np.float32))]
    if scales is not None:
        inits.append(_init("SC", np.asarray(scales, np.float32)))
    if sizes is not None:
        inits.append(_init("SZ", sizes, np.int64))
    return inits


@pytest.mark.parametrize("mode,scales,sizes,out", [
    ("align_corners", [1, 1, 2, 2], None, [1, 3, 8, 10]),   # nn.Upsample(2x)
    ("half_pixel", None, [1, 3, 7, 3], [1, 3, 7, 3]),
    ("pytorch_half_pixel", [1, 1, 2, 2], None, [1, 3, 8, 10]),
])
def test_resize_bilinear_lowering(tmp_path, mode, scales, sizes, out):
    ins = ["x", "ROI", "SC" if scales is not None else "",
           "SZ" if sizes is not None else ""]
    path = _save(tmp_path, f"rs_{mode}",
                 [helper.make_node("Resize", ins, ["y"], name="up",
                                   mode="linear",
                                   coordinate_transformation_mode=mode)],
                 _resize_inits(scales, sizes), [1, 3, 4, 5], out)
    comp = _compile_and_check(tmp_path, path, [1, 3, 4, 5])
    assert [(o.opcode, o.attrs[0]) for o in comp.ops] == [
        (nx.OP_RESIZE_BILINEAR, 1 if mode == "align_corners" else 0)]


@pytest.mark.parametrize("attrs,scales,msg", [
    (dict(mode="cubic"), [1, 1, 2, 2], "linear"),
    (dict(mode="linear", coordinate_transformation_mode="asymmetric"),
     [1, 1, 2, 2], "asymmetric"),
    (dict(mode="linear", antialias=1), [1, 1, 2, 2], "antialias"),
    (dict(mode="linear"), [1, 2, 2, 2], "channel"),
    (dict(mode="linear"), [1, 1, 1.3, 2], "integral"),  # 4 * 1.3 = 5.2
])
def test_resize_unsupported_forms_name_the_node(tmp_path, attrs, scales, msg):
    out = [1, 3 * int(scales[1]), int(4 * scales[2]), int(5 * scales[3])]
    path = _save(tmp_path, "rs_bad",
                 [helper.make_node("Resize", ["x", "ROI", "SC"], ["y"],
                                   name="up", **attrs)],
                 _resize_inits(scales), [1, 3, 4, 5], out)
    with pytest.raises(nx.CompileError, match=rf"Resize 'up'.*{msg}"):
        nx.compile_model(path, tmp_path / "o.nxgraph", "rs_bad")


def test_conv_transpose_lowering(tmp_path):
    rng = np.random.default_rng(31)
    w = rng.normal(0, 0.3, (6, 4, 2, 2)).astype(np.float32)  # [Cin, Cout, kh, kw]
    b = rng.normal(0, 0.1, 4).astype(np.float32)
    path = _save(tmp_path, "ct",
                 [helper.make_node("ConvTranspose", ["x", "W", "B"], ["y"],
                                   name="ct", kernel_shape=[2, 2],
                                   strides=[2, 2])],
                 [_init("W", w), _init("B", b)], [1, 6, 3, 5], [1, 4, 6, 10])
    comp = _compile_and_check(tmp_path, path, [1, 6, 3, 5])
    assert [o.opcode for o in comp.ops] == [nx.OP_CONV_TRANSPOSE2D]
    wrec = comp.weights[comp.ops[0].weight_idx]
    assert (wrec.orig_rows, wrec.f32.shape[1]) == (16, 6)


@pytest.mark.parametrize("attrs,msg", [
    (dict(kernel_shape=[3, 3], strides=[2, 2]), "stride"),
    (dict(kernel_shape=[2, 2], strides=[2, 2], pads=[1, 1, 1, 1]), "pad"),
    (dict(kernel_shape=[2, 2], strides=[2, 2], output_padding=[1, 1]),
     "output_padding"),
    (dict(kernel_shape=[2, 2], strides=[2, 2], dilations=[2, 2]), "dilat"),
])
def test_conv_transpose_unsupported_forms(tmp_path, attrs, msg):
    w = np.ones((6, 4) + tuple(attrs["kernel_shape"]), np.float32)
    path = _save(tmp_path, "ct_bad",
                 [helper.make_node("ConvTranspose", ["x", "W"], ["y"],
                                   name="ct", **attrs)],
                 [_init("W", w)], [1, 6, 3, 5], [1, 4, 7, 11])
    with pytest.raises(nx.CompileError, match=rf"ConvTranspose 'ct'.*{msg}"):
        nx.compile_model(path, tmp_path / "o.nxgraph", "ct_bad")
