#!/usr/bin/env python3
"""
onnx_to_nxgraph.py — ONNX → NXGraph v1 compiler (host-side only).

NXGraph (docs/npu/nxgraph.md) is the flat deployment format for NPU-offloaded
feed-forward inference (MLP / ViT / CNN) on the RK3588.  Every matmul-class
op (MatMul/Gemm, Conv2D via in-kernel im2col) is quantized W8A8 symmetric
int8 and dispatched to the board-proven RKNPU2 mode-2 matvec primitive;
everything else (LayerNorm, Softmax, GELU, pools, reshapes, …) stays f32 on
CPU.  There is no on-device graph compiler, so this tool owns every hardware
contract:

  * Padding contract: K (cols) and N (rows) of every matmul weight are
    zero-padded up to multiples of 32 (run_int8 gate in llm_engine.rs).
    Zero-padded regions stay exactly 0 so they never perturb the activation
    scale or the int32 accumulators.
  * rows <= 8192 per regcmd blob (13-bit DPU_DATA_CUBE_CHANNEL truncation,
    board-proven 2026-07-04).  Taller shapes are warned about and omitted
    from the geometry manifest — the kernel CPU-fallbacks them at runtime.
  * M = 1 (single-sample inference) only.

Outputs (for <out>.nxgraph):
  <out>.nxgraph              NXGraph v1 binary, byte-exact per the spec
  <out_base>.geometries.json rknpu_int8_geometries.json-schema manifest of the
                             unique padded matmul shapes (feed to
                             tools/gen_int8_blobs.py --manifest /
                             `make gen-nxgraph-blobs MODEL=<out>.nxgraph`)
  with --golden DIR: input.f32le / expected.f32le / meta.json for the
                             kernel-side fidelity smoke test.

The compiler always runs a NumPy self-check: the lowered graph is executed
twice (f32 reference vs int8-emulated NPU math — per-row weight scales,
per-call activation scale a_scale = max|x|/127 on the UNPADDED x, zero-pad
to padded K, int32 accumulate) and the run fails (exit 1) when the final
relative error exceeds 2e-2.

Usage:
    onnx_to_nxgraph.py <model.onnx> <out.nxgraph> [--name MODELNAME]
        [--emit-input INPUT.npy | --random-input SEED] [--golden OUTDIR]
"""

import argparse
import json
import struct
import sys
from dataclasses import dataclass
from pathlib import Path

import numpy as np
import onnx
from onnx import numpy_helper

NO_WEIGHT = 0xFFFFFFFF

# Opcodes v1 — keep in sync with docs/npu/nxgraph.md.  A Rust parser is
# written against the spec independently; do not invent codes here.
OP_MATMUL = 1
OP_ADD = 2
OP_MUL = 3
OP_LAYERNORM = 4
OP_SOFTMAX = 5
OP_GELU = 6
OP_SILU = 7
OP_RELU = 8
OP_CONV2D = 9
OP_AVGPOOL = 10
OP_MAXPOOL = 11
OP_RESHAPE = 12
OP_TRANSPOSE = 13
OP_CONCAT = 14
# Additive v1 extensions (2026-10-16), CPU-only in the kernel.
OP_SIGMOID = 15
OP_TANH = 16
OP_CLIP = 17      # attrs[0]=min f32 bits, attrs[1]=max f32 bits
OP_SUB = 18
OP_DIV = 19
OP_SLICE = 20     # attrs: axis, start, end, step (normalized, step >= 1)
OP_PAD = 21       # zero-constant; attrs[0..4]=before, attrs[4..8]=after
# 2026-11-15 real-ViT extensions (additive, version stays 1):
OP_MATMUL_DYN = 23  # activation x activation: A[...,M,K] . B[...,K,N]
OP_CONST = 24       # materialise a kind-0 f32 weight as a tensor (no inputs)
OP_GELU_ERF = 25    # exact GELU; own opcode so older kernels reject the file
OP_RESIZE_BILINEAR = 26   # attrs[0]: 0 = half-pixel, 1 = align-corners
OP_CONV_TRANSPOSE2D = 27  # kernel == stride; attrs: kh, kw, bias_idx
OP_RESIZE_NEAREST = 28    # asymmetric/floor nearest on the last two dims; no attrs
# Widest int8 weight whose exact dot product fits the kernel's i32
# accumulator (i32::MAX // (127*127)); the kernel parser refuses wider.
MAX_INT8_COLS = 133144
OP_DWCONV2D = 22  # depthwise conv, f32 weight [C*kh*kw], attrs as Conv2D

# Accuracy gate for the self-check (spec: exit non-zero above this).
MAX_REL_ERR = 2e-2


class CompileError(Exception):
    """Fatal lowering error — always names the offending ONNX op."""


def pad32(n: int) -> int:
    return (n + 31) & ~31


def f32_bits(x: float) -> int:
    return struct.unpack("<I", struct.pack("<f", x))[0]


# --------------------------------------------------------------------------
# Intermediate representation
# --------------------------------------------------------------------------

def stored_axes(dims):
    """NXGraph tensors are rank <= 4.  A higher-rank tensor (timm's fused-qkv
    attention reshapes to [B, N, 3, heads, head_dim] with B = 1) is STORED
    with its earliest size-1 axes dropped: element order depends only on the
    order of the non-singleton axes, so dropping singletons loses nothing.
    Returns the list of true axes that are kept, in order."""
    keep = list(range(len(dims)))
    while len(keep) > 4:
        for a in keep:
            if dims[a] == 1:
                keep.remove(a)
                break
        else:
            raise CompileError(f"tensor dims {tuple(dims)}: rank "
                               f"{len(dims)} > 4 with no size-1 axis to drop")
    return keep


def stored_dims(dims):
    return tuple(int(dims[a]) for a in stored_axes(dims))


@dataclass
class TensorRec:
    dims: tuple          # rank 1..4, as stored in the tensor record
    is_input: bool = False


@dataclass
class WeightRec:
    kind: int            # 0 = f32 raw, 1 = int8 per-row symmetric
    rows: int            # N (post-padding for kind 1)
    cols: int            # K (post-padding for kind 1)
    orig_rows: int       # pre-padding N
    f32: np.ndarray      # kind1: [orig_rows, orig_cols]; kind0: flat
    q: np.ndarray = None       # kind1: [rows, cols] int8, zero-padded
    scales: np.ndarray = None  # kind1: [rows] f32 (padded rows are 0.0)


@dataclass
class OpRec:
    opcode: int
    inputs: list         # activation tensor ids (<= 4)
    output: int
    weight_idx: int
    attrs: list          # exactly 8 u32


class Compiler:
    def __init__(self, model_name: str):
        self.model_name = model_name
        self.tensors: list[TensorRec] = []
        self.tids: dict[str, int] = {}
        self.weights: list[WeightRec] = []
        self.ops: list[OpRec] = []
        self.geoms: dict[tuple[int, int], None] = {}  # ordered unique set
        self.input_id = -1
        self.output_id = -1
        self._anon = 0

    def fresh(self, hint: str) -> str:
        """Name for a compiler-introduced tensor (never collides with ONNX
        value names, which cannot start with a NUL)."""
        self._anon += 1
        return f"\0{hint}{self._anon}"

    def tensor_id(self, name: str, dims, is_input: bool = False) -> int:
        if name in self.tids:
            return self.tids[name]
        dims = tuple(int(d) for d in dims)
        if any(d <= 0 for d in dims):
            raise CompileError(f"tensor '{name}': non-static dims {dims}")
        if len(dims) < 1:
            raise CompileError(f"tensor '{name}': rank 0")
        # Callers keep the TRUE dims in `env`; the record stores rank <= 4.
        dims = stored_dims(dims)
        tid = len(self.tensors)
        self.tensors.append(TensorRec(dims, is_input))
        self.tids[name] = tid
        return tid

    def add_f32_weight(self, arr) -> int:
        a = np.ascontiguousarray(np.asarray(arr, dtype=np.float32).reshape(-1))
        self.weights.append(WeightRec(0, 1, int(a.size), 0, a))
        return len(self.weights) - 1

    def add_int8_weight(self, w2d) -> int:
        """Symmetric per-row int8 quant + the 32-multiple padding contract."""
        w = np.ascontiguousarray(np.asarray(w2d, dtype=np.float32))
        if w.ndim != 2:
            raise CompileError(f"int8 weight must be 2-D, got shape {w.shape}")
        n, k = w.shape
        np_, kp = pad32(n), pad32(k)
        if kp > MAX_INT8_COLS:
            raise CompileError(f"int8 weight with K={k} (padded {kp}) exceeds "
                               f"{MAX_INT8_COLS}: the kernel's i32 "
                               f"accumulator could overflow")
        row_max = np.max(np.abs(w), axis=1) if n else np.zeros(0, np.float32)
        # All-zero rows get scale 1.0 (data stays 0 either way) — avoids div0.
        scales = np.where(row_max > 0, row_max / 127.0, 1.0).astype(np.float32)
        q = np.rint(w / scales[:, None]).clip(-127, 127).astype(np.int8)
        qp = np.zeros((np_, kp), np.int8)
        qp[:n, :k] = q
        sp = np.zeros(np_, np.float32)
        sp[:n] = scales
        self.weights.append(WeightRec(1, np_, kp, n, w, qp, sp))
        idx = len(self.weights) - 1
        if np_ > 8192:
            # 13-bit DPU_DATA_CUBE_CHANNEL (incident 2026-07-04): no blob is
            # emitted, the kernel CPU-fallbacks this shape at runtime.
            print(f"WARNING: {self.model_name} matmul {np_}x{kp} exceeds "
                  f"rows<=8192 — omitted from geometries (CPU fallback)",
                  file=sys.stderr)
        else:
            self.geoms.setdefault((np_, kp))
        return idx

    def add_op(self, opcode, inputs, output, weight_idx, attrs) -> None:
        if len(inputs) > 4:
            raise CompileError(f"op {opcode}: {len(inputs)} inputs > 4")
        attrs = list(attrs) + [0] * (8 - len(attrs))
        self.ops.append(OpRec(opcode, list(inputs), output, weight_idx,
                              attrs[:8]))


# --------------------------------------------------------------------------
# ONNX graph preprocessing: BN folding, elision, SiLU fusion, const folding
# --------------------------------------------------------------------------

def attr_dict(node) -> dict:
    return {a.name: onnx.helper.get_attribute_value(a) for a in node.attribute}


def resolve(alias: dict, name: str) -> str:
    while name in alias:
        name = alias[name]
    return name


def _producer_consumer_maps(nodes):
    producers, consumers = {}, {}
    for n in nodes:
        for o in n.output:
            producers[o] = n
        for i in n.input:
            if i:
                consumers.setdefault(i, []).append(n)
    return producers, consumers


def fold_batch_norm(nodes, inits):
    """Fold BatchNormalization into the producing Conv/Gemm weights.

    y = gamma*(x-mean)/sqrt(var+eps) + beta is a per-output-channel affine
    map, so with s = gamma/sqrt(var+eps):  W' = W*s (per out-feature row) and
    b' = (b-mean)*s + beta.  Requires the producer to be a direct Conv/Gemm
    whose output feeds only this BN; anything else is a loud error.
    """
    producers, consumers = _producer_consumer_maps(nodes)
    out_nodes = []
    for n in nodes:
        if n.op_type != "BatchNormalization":
            out_nodes.append(n)
            continue
        at = attr_dict(n)
        if int(at.get("training_mode", 0)):
            raise CompileError("BatchNormalization in training_mode is not "
                               "supported")
        x_name = n.input[0]
        for dep in n.input[1:5]:
            if dep not in inits:
                raise CompileError(f"BatchNormalization '{n.name}': parameter "
                                   f"'{dep}' is not a constant initializer")
        prod = producers.get(x_name)
        if prod is None or prod.op_type not in ("Conv", "Gemm"):
            raise CompileError(f"BatchNormalization '{n.name}': input is not "
                               f"produced by a Conv/Gemm — cannot fold")
        if len(consumers.get(x_name, [])) != 1:
            raise CompileError(f"BatchNormalization '{n.name}': producer "
                               f"output '{x_name}' has other consumers — "
                               f"cannot fold without changing them")
        scale = inits[n.input[1]].astype(np.float32)
        b_bn = inits[n.input[2]].astype(np.float32)
        mean = inits[n.input[3]].astype(np.float32)
        var = inits[n.input[4]].astype(np.float32)
        eps = float(at.get("epsilon", 1e-5))
        s = scale / np.sqrt(var + eps)

        w_name = prod.input[1]
        W = inits[w_name].astype(np.float32)
        p_at = attr_dict(prod)
        if prod.op_type == "Conv":
            if int(p_at.get("group", 1)) != 1:
                raise CompileError(f"BatchNormalization '{n.name}': grouped "
                                   f"conv producer not supported")
            Wf = W * s.reshape(-1, *([1] * (W.ndim - 1)))
            n_out = W.shape[0]
        else:  # Gemm
            if float(p_at.get("alpha", 1.0)) != 1.0:
                raise CompileError(f"BatchNormalization '{n.name}': Gemm "
                                   f"alpha != 1 with BN fold not supported")
            trans_b = int(p_at.get("transB", 0))
            n_out = W.shape[0] if trans_b else W.shape[1]
            Wf = W * s[:, None] if trans_b else W * s[None, :]

        if len(prod.input) > 2 and prod.input[2]:
            if prod.input[2] not in inits:
                raise CompileError(f"BatchNormalization '{n.name}': producer "
                                   f"bias is not constant")
            b = inits[prod.input[2]].astype(np.float32).reshape(-1)
        else:
            b = np.zeros(n_out, np.float32)
        bf = (b - mean) * s + b_bn

        base = n.name or prod.name or "bn"
        new_w = f"{base}.folded_W"
        new_b = f"{base}.folded_b"
        inits[new_w] = Wf.astype(np.float32)
        inits[new_b] = bf.astype(np.float32)
        prod.input[1] = new_w
        while len(prod.input) < 3:
            prod.input.append("")
        prod.input[2] = new_b
        # The folded producer now yields the BN's output value.
        prod.output[0] = n.output[0]
    return out_nodes


def fuse_silu(nodes):
    """Fuse Mul(Sigmoid(x), x) -> SiLU (spec op 7).  A Sigmoid that is not
    part of this exact pattern stays and fails at lowering (fail loud)."""
    producers, consumers = _producer_consumer_maps(nodes)
    drop = set()
    out_nodes = []
    for n in nodes:
        if id(n) in drop:
            continue
        if n.op_type == "Mul" and len(n.input) == 2:
            fused = None
            for sig_out, x in ((n.input[0], n.input[1]),
                               (n.input[1], n.input[0])):
                s = producers.get(sig_out)
                if (s is not None and s.op_type == "Sigmoid"
                        and s.input[0] == x
                        and len(consumers.get(sig_out, [])) == 1):
                    fused = (s, x)
                    break
            if fused is not None:
                s, x = fused
                drop.add(id(s))
                out_nodes.append(onnx.helper.make_node(
                    "SiLU", [x], list(n.output), name=n.name))
                continue
        out_nodes.append(n)
    # The fused Sigmoid precedes its Mul in topological order, so it was
    # already appended when it got marked: filter it here.  Before
    # 2026-11-15 it stayed behind as a dead op — harmless to the result but
    # a wasted sigmoid pass and arena span per SwiGLU block on the device.
    return [n for n in out_nodes if id(n) not in drop]


def fuse_erf_gelu(nodes, inits):
    """Fuse the exact-GELU pattern exporters emit below opset 20,
    `0.5 * x * (1 + Erf(x / sqrt(2)))` in either multiplication order, into
    one Gelu node (exact form -> OP_GELU attrs[0] = 1).  Must run after
    `simplify` (Constant nodes are initializers by then).  An Erf that is
    not part of this exact pattern stays and fails at lowering (fail loud)."""
    producers, consumers = _producer_consumer_maps(nodes)

    def cval(name):
        if name in inits and np.asarray(inits[name]).size == 1:
            return float(np.asarray(inits[name]).reshape(-1)[0])
        return None

    def near(v, want):
        return v is not None and abs(v - want) <= 1e-4 * abs(want)

    def sole(name):
        c = consumers.get(name, [])
        return c[0] if len(c) == 1 else None

    def split_const(node, want):
        """For a 2-input node with one constant ~= want, return the other
        input name; else None."""
        if len(node.input) != 2:
            return None
        a, b = node.input
        if near(cval(b), want):
            return a
        if near(cval(a), want):
            return b
        return None

    drop, replace = set(), {}
    for e in nodes:
        if e.op_type != "Erf":
            continue
        d = producers.get(e.input[0])
        if d is None or sole(d.output[0]) is not e:
            continue
        if d.op_type == "Div" and near(cval(d.input[1]), 2.0 ** 0.5):
            x = d.input[0]
        elif d.op_type == "Mul":
            x = split_const(d, 0.5 ** 0.5)
            if x is None:
                continue
        else:
            continue
        a = sole(e.output[0])
        if a is None or a.op_type != "Add" or split_const(a, 1.0) is None:
            continue
        m1 = sole(a.output[0])
        if m1 is None or m1.op_type != "Mul" or len(m1.input) != 2:
            continue
        other = m1.input[1] if m1.input[0] == a.output[0] else m1.input[0]
        if other == x:
            m2 = sole(m1.output[0])
            if m2 is None or m2.op_type != "Mul" \
                    or split_const(m2, 0.5) != m1.output[0]:
                continue
            final, chain = m2, (d, e, a, m1)
        else:
            h = producers.get(other)
            if h is None or h.op_type != "Mul" or split_const(h, 0.5) != x \
                    or sole(h.output[0]) is not m1:
                continue
            final, chain = m1, (d, e, a, h)
        drop.update(id(n) for n in chain)
        replace[id(final)] = onnx.helper.make_node(
            "Gelu", [x], list(final.output), name=final.name)
    return [replace.get(id(n), n) for n in nodes if id(n) not in drop]


def fold_eval(node, inits):
    """Evaluate a node whose inputs are all constants (trivial folding)."""
    op = node.op_type
    at = attr_dict(node)
    ins = [inits[i] for i in node.input if i]
    if op == "Reshape":
        shape = [int(d) for d in ins[1].astype(np.int64).reshape(-1)]
        if not int(at.get("allowzero", 0)):
            shape = [ins[0].shape[i] if d == 0 else d
                     for i, d in enumerate(shape)]
        return np.reshape(ins[0], shape)
    if op == "Flatten":
        axis = int(at.get("axis", 1))
        sh = ins[0].shape
        return np.reshape(ins[0], (int(np.prod(sh[:axis])),
                                   int(np.prod(sh[axis:]))))
    if op == "Transpose":
        perm = tuple(int(p) for p in at["perm"]) if "perm" in at else None
        return np.transpose(ins[0], perm)
    if op == "Concat":
        return np.concatenate(ins, axis=int(at["axis"]))
    if op == "Unsqueeze":
        axes = at.get("axes")
        axes = ins[1] if axes is None else np.asarray(list(axes))
        out = ins[0]
        for ax in sorted(int(a) for a in np.asarray(axes).reshape(-1)):
            out = np.expand_dims(out, ax)
        return out
    if op == "Squeeze":
        axes = at.get("axes")
        axes = ins[1] if axes is None else np.asarray(list(axes))
        return np.squeeze(ins[0],
                          axis=tuple(int(a) for a in np.asarray(axes)))
    if op == "Cast":
        if int(at["to"]) != onnx.TensorProto.FLOAT:
            raise CompileError("Cast: only cast-to-float32 is foldable")
        return ins[0].astype(np.float32)
    if op == "Add":
        return ins[0] + ins[1]
    if op == "Sub":
        return ins[0] - ins[1]
    if op == "Mul":
        return ins[0] * ins[1]
    if op == "Div":
        return ins[0] / ins[1]
    raise CompileError(f"unsupported ONNX op '{op}' (constant folding)")


FOLDABLE = {"Reshape", "Flatten", "Transpose", "Concat", "Unsqueeze",
            "Squeeze", "Cast", "Add", "Sub", "Mul", "Div"}


def simplify(nodes, inits):
    """Elide Dropout/Identity, materialize Constant nodes, and constant-fold
    initializer-only subgraphs (nodes are topologically sorted, so a single
    ordered pass cascades)."""
    alias: dict[str, str] = {}
    out_nodes = []
    for n in nodes:
        n.input[:] = [resolve(alias, i) for i in n.input]
        op = n.op_type
        if op in ("Identity", "Dropout"):
            alias[n.output[0]] = resolve(alias, n.input[0])
            continue
        if op == "Constant":
            if "value" not in attr_dict(n):
                raise CompileError(f"Constant '{n.name}': only tensor 'value' "
                                   f"attribute is supported")
            inits[n.output[0]] = numpy_helper.to_array(attr_dict(n)["value"])
            continue
        if op in FOLDABLE and n.input and all(i in inits for i in n.input if i):
            inits[n.output[0]] = fold_eval(n, inits)
            continue
        out_nodes.append(n)
    return out_nodes, alias


# --------------------------------------------------------------------------
# Lowering ONNX -> NXGraph ops
# --------------------------------------------------------------------------

def _vec_len(dims, what):
    """M=1 contract: leading dims must all be 1; the vector length is the
    last dim."""
    if any(d != 1 for d in dims[:-1]):
        raise CompileError(f"{what}: activation dims {dims} violate the "
                           f"M=1 single-sample contract")
    return dims[-1]


def _get_weight(inits, name, what):
    if name not in inits:
        raise CompileError(f"{what}: input '{name}' is not a constant "
                           f"initializer (dynamic weights unsupported)")
    return np.asarray(inits[name], dtype=np.float32)


def lower_gemm(comp, node, ins, env, inits, alias):
    at = attr_dict(node)
    if int(at.get("transA", 0)):
        raise CompileError(f"Gemm '{node.name}': transA=1 unsupported (M=1 "
                           f"vector path only)")
    if ins[0] not in env:
        raise CompileError(f"Gemm '{node.name}': A is a constant — nothing "
                           f"to dispatch")
    x_id, x_dims = env[ins[0]]
    K = x_dims[-1]  # batched since 2026-11-15: leading dims are token rows
    B = _get_weight(inits, ins[1], f"Gemm '{node.name}'")
    if B.ndim != 2:
        raise CompileError(f"Gemm '{node.name}': B must be 2-D, got {B.shape}")
    trans_b = int(at.get("transB", 0))
    # NXGraph weight layout: rows = N out-features, cols = K in-features.
    W = B if trans_b else B.T
    if W.shape[1] != K:
        raise CompileError(f"Gemm '{node.name}': K mismatch x={K} vs "
                           f"W={W.shape}")
    alpha = float(at.get("alpha", 1.0))
    beta = float(at.get("beta", 1.0))
    W = np.ascontiguousarray(W * alpha)
    N = W.shape[0]
    bias = None
    if len(ins) > 2 and ins[2]:
        c = _get_weight(inits, ins[2], f"Gemm '{node.name}'") * beta
        c = c.reshape(-1)
        if c.size not in (1, N):
            raise CompileError(f"Gemm '{node.name}': bias size {c.size} not "
                               f"broadcastable to N={N}")
        bias = np.broadcast_to(c, (N,)).astype(np.float32)
    _emit_matmul(comp, ins[0], node.output[0], env, W, bias, x_dims,
                 f"Gemm '{node.name}'")


def lower_matmul(comp, node, ins, env, inits, alias):
    if ins[0] not in env:
        raise CompileError(f"MatMul '{node.name}': A is a constant — only "
                           f"B may be the weight")
    x_id, x_dims = env[ins[0]]
    if ins[1] in env:
        # Activation x activation (attention): f32 on CPU, no weight.
        b_id, b_dims = env[ins[1]]
        what = f"MatMul '{node.name}'"
        if len(x_dims) > 4 or len(b_dims) > 4:
            raise CompileError(f"{what}: rank > 4 operands")
        if len(x_dims) < 2 or len(b_dims) != len(x_dims) \
                or x_dims[:-2] != b_dims[:-2] or x_dims[-1] != b_dims[-2]:
            raise CompileError(f"{what}: operand dims {x_dims} x {b_dims} "
                               f"are not A[...,M,K] . B[...,K,N] with equal "
                               f"leading dims")
        out_dims = tuple(x_dims[:-1]) + (b_dims[-1],)
        out_id = comp.tensor_id(node.output[0], out_dims)
        comp.add_op(OP_MATMUL_DYN, [x_id, b_id], out_id, NO_WEIGHT, [])
        env[node.output[0]] = (out_id, out_dims)
        return
    K = x_dims[-1]  # batched since 2026-11-15: leading dims are token rows
    B = _get_weight(inits, ins[1], f"MatMul '{node.name}'")
    if B.ndim != 2:
        raise CompileError(f"MatMul '{node.name}': B must be 2-D, got "
                           f"{B.shape}")
    W = np.ascontiguousarray(B.T)
    if W.shape[1] != K:
        raise CompileError(f"MatMul '{node.name}': K mismatch x={K} vs "
                           f"W={W.shape}")
    _emit_matmul(comp, ins[0], node.output[0], env, W, None, x_dims,
                 f"MatMul '{node.name}'")


def _emit_matmul(comp, x_name, out_name, env, W, bias, x_dims, what):
    x_id, _ = env[x_name]
    N, K = W.shape
    w_idx = comp.add_int8_weight(W)
    b_idx = comp.add_f32_weight(bias) if bias is not None else NO_WEIGHT
    if len(x_dims) > 4:
        raise CompileError(f"{what}: rank > 4 activation")
    out_dims = tuple(x_dims[:-1]) + (N,)
    out_id = comp.tensor_id(out_name, out_dims)
    comp.add_op(OP_MATMUL, [x_id], out_id, w_idx, [b_idx])
    env[out_name] = (out_id, out_dims)


def lower_conv(comp, node, ins, env, inits, alias):
    at = attr_dict(node)
    what = f"Conv '{node.name}'"
    if ins[0] not in env:
        raise CompileError(f"{what}: input is a constant")
    x_id, x_dims = env[ins[0]]
    if len(x_dims) != 4 or x_dims[0] != 1:
        raise CompileError(f"{what}: input dims {x_dims} — need [1,C,H,W]")
    _, c_in, h, w = x_dims
    group = int(at.get("group", 1))
    depthwise = group != 1
    if depthwise and group != c_in:
        raise CompileError(f"{what}: grouped conv (group={group}, "
                           f"C_in={c_in}) unsupported — only group==1 or "
                           f"depthwise (group==C_in)")
    if any(d != 1 for d in at.get("dilations", [1, 1])):
        raise CompileError(f"{what}: dilated conv unsupported")
    if "auto_pad" in at and at["auto_pad"] not in (b"NOTSET", "NOTSET"):
        raise CompileError(f"{what}: auto_pad unsupported, use explicit pads")
    sh, sw = (int(v) for v in at.get("strides", [1, 1]))
    pads = [int(v) for v in at.get("pads", [0, 0, 0, 0])]
    if len(pads) != 4 or pads[0] != pads[2] or pads[1] != pads[3]:
        raise CompileError(f"{what}: asymmetric pads {pads} unsupported")
    ph, pw = pads[0], pads[1]
    W4 = _get_weight(inits, ins[1], what)
    if W4.ndim != 4:
        raise CompileError(f"{what}: weight must be 4-D [C_out,C_in,kh,kw]")
    c_out, wc_in, kh, kw = W4.shape
    if depthwise:
        if c_out != c_in or wc_in != 1:
            raise CompileError(f"{what}: depthwise needs W[C,1,kh,kw] with "
                               f"C_out==C_in (channel multiplier 1); got "
                               f"{W4.shape}")
    elif wc_in != c_in:
        raise CompileError(f"{what}: C_in mismatch x={c_in} vs W={wc_in}")
    # im2col contract: rows = C_out, cols = C_in*k_h*k_w (C-order patch).
    W2 = (None if depthwise else
          np.ascontiguousarray(W4.reshape(c_out, c_in * kh * kw)))
    bias = None
    if len(ins) > 2 and ins[2]:
        bias = _get_weight(inits, ins[2], what).reshape(-1)
        if bias.size != c_out:
            raise CompileError(f"{what}: bias size {bias.size} != C_out "
                               f"{c_out}")
    h_out = (h + 2 * ph - kh) // sh + 1
    w_out = (w + 2 * pw - kw) // sw + 1
    if h_out < 1 or w_out < 1:
        raise CompileError(f"{what}: non-positive output spatial dims")
    # Depthwise stays f32 on CPU (K = kh*kw is tiny; the NPU matmul gate wants
    # 32-multiples and a dense C_in, so it would waste >90% of the tile).
    w_idx = (comp.add_f32_weight(W4) if depthwise
             else comp.add_int8_weight(W2))
    b_idx = comp.add_f32_weight(bias) if bias is not None else NO_WEIGHT
    out_dims = (1, c_out, h_out, w_out)
    out_id = comp.tensor_id(node.output[0], out_dims)
    comp.add_op(OP_DWCONV2D if depthwise else OP_CONV2D, [x_id], out_id, w_idx,
                [sh, sw, ph, pw, b_idx, kh, kw, group])
    env[node.output[0]] = (out_id, out_dims)


def lower_layernorm(comp, node, ins, env, inits, alias):
    at = attr_dict(node)
    what = f"LayerNormalization '{node.name}'"
    x_id, x_dims = env[ins[0]]
    rank = len(x_dims)
    axis = int(at.get("axis", -1))
    if axis < 0:
        axis += rank
    if axis != rank - 1:
        raise CompileError(f"{what}: axis {axis} — v1 normalizes the last "
                           f"axis only")
    gamma = _get_weight(inits, ins[1], what).reshape(-1)
    if gamma.size != x_dims[-1]:
        raise CompileError(f"{what}: gamma len {gamma.size} != width "
                           f"{x_dims[-1]}")
    beta = None
    if len(ins) > 2 and ins[2]:
        beta = _get_weight(inits, ins[2], what).reshape(-1)
        if beta.size != gamma.size:
            raise CompileError(f"{what}: beta/gamma length mismatch")
    eps = float(at.get("epsilon", 1e-5))
    g_idx = comp.add_f32_weight(gamma)
    b_idx = comp.add_f32_weight(beta) if beta is not None else NO_WEIGHT
    out_id = comp.tensor_id(node.output[0], x_dims)
    comp.add_op(OP_LAYERNORM, [x_id], out_id, g_idx, [b_idx, f32_bits(eps)])
    env[node.output[0]] = (out_id, x_dims)


def _norm_axis(axis, rank, what):
    axis = int(axis)
    if axis < 0:
        axis += rank
    if not 0 <= axis < rank:
        raise CompileError(f"{what}: axis out of range")
    return axis


def lower_pool(comp, node, ins, env, inits, alias, is_global, opcode):
    at = attr_dict(node)
    what = f"{node.op_type} '{node.name}'"
    x_id, x_dims = env[ins[0]]
    if len(x_dims) != 4:
        raise CompileError(f"{what}: input dims {x_dims} — need [N,C,H,W]")
    n, c, h, w = x_dims
    if is_global:
        kh, kw = h, w
        sh, sw = h, w
    else:
        if any(p != 0 for p in at.get("pads", [0, 0, 0, 0])):
            raise CompileError(f"{what}: padded pooling unsupported (no pad "
                               f"attr in the NXGraph record)")
        if int(at.get("ceil_mode", 0)):
            raise CompileError(f"{what}: ceil_mode unsupported")
        if any(d != 1 for d in at.get("dilations", [1, 1])):
            raise CompileError(f"{what}: dilated pooling unsupported")
        kh, kw = (int(v) for v in at["kernel_shape"])
        sh, sw = (int(v) for v in at.get("strides", [1, 1]))
    h_out = (h - kh) // sh + 1
    w_out = (w - kw) // sw + 1
    if h_out < 1 or w_out < 1:
        raise CompileError(f"{what}: non-positive output spatial dims")
    out_dims = (n, c, h_out, w_out)
    out_id = comp.tensor_id(node.output[0], out_dims)
    comp.add_op(opcode, [x_id], out_id, NO_WEIGHT, [kh, kw, sh, sw])
    env[node.output[0]] = (out_id, out_dims)


def emit_const(comp, arr, dims):
    """Materialise a constant as a tensor (OP_CONST).  Returns its id."""
    arr = np.ascontiguousarray(np.asarray(arr, dtype=np.float32))
    dims = tuple(int(d) for d in dims)
    if arr.size != int(np.prod(dims)):
        raise CompileError(f"const of {arr.size} elements for dims {dims}")
    tid = comp.tensor_id(comp.fresh("const"), dims)
    comp.add_op(OP_CONST, [], tid, comp.add_f32_weight(arr), [])
    return tid


def emit_reshape(comp, env, x_name, out_name, out_dims):
    """Give `x` new TRUE dims.  When the stored (rank <= 4) dims do not
    change — dropping or adding a size-1 axis of a rank-5 tensor — no op is
    emitted and the name simply aliases the same tensor."""
    x_id, x_dims = env[x_name]
    out_dims = tuple(int(d) for d in out_dims)
    if int(np.prod(out_dims)) != int(np.prod(x_dims)):
        raise CompileError(f"reshape {x_dims} -> {out_dims}: element count "
                           f"changed")
    if stored_dims(out_dims) == comp.tensors[x_id].dims:
        env[out_name] = (x_id, out_dims)
        return
    out_id = comp.tensor_id(out_name, out_dims)
    comp.add_op(OP_RESHAPE, [x_id], out_id, NO_WEIGHT, [])
    env[out_name] = (out_id, out_dims)


def emit_slice(comp, env, x_name, out_name, axis, st, en):
    """Unit-step slice on a TRUE axis; handles rank > 4 inputs.  Slicing a
    dropped (size-1) axis is the identity."""
    x_id, x_dims = env[x_name]
    out_dims = list(x_dims)
    out_dims[axis] = en - st
    out_dims = tuple(out_dims)
    keep = stored_axes(x_dims)
    if axis not in keep or (st == 0 and en == x_dims[axis]):
        emit_reshape(comp, env, x_name, out_name, out_dims)
        return
    if stored_axes(out_dims) != keep and len(out_dims) > 4:
        # The slice turned a kept axis into a size-1 axis that the output
        # would drop instead of another one: slice first at the input's
        # layout, then re-store.
        mid = comp.fresh("slice")
        mid_dims = tuple(out_dims[a] for a in keep)
        mid_id = comp.tensor_id(mid, mid_dims)
        comp.add_op(OP_SLICE, [x_id], mid_id, NO_WEIGHT,
                    [keep.index(axis), st, en, 1])
        env[mid] = (mid_id, mid_dims)
        emit_reshape(comp, env, mid, out_name, out_dims)
        return
    out_id = comp.tensor_id(out_name, out_dims)
    comp.add_op(OP_SLICE, [x_id], out_id, NO_WEIGHT,
                [keep.index(axis), st, en, 1])
    env[out_name] = (out_id, out_dims)


def _as_str(v, default):
    if v is None:
        return default
    return v.decode() if isinstance(v, bytes) else v


def lower_resize(comp, node, ins, env, inits, what):
    """ONNX Resize -> OP_RESIZE_BILINEAR (2026-11-15).  Linear mode on the
    last two axes only, with half-pixel or align-corners coordinates — what
    torch's bilinear `interpolate` / `nn.Upsample` export.  Everything else
    is refused by name rather than approximated."""
    x_id, x_dims = env[ins[0]]
    at = attr_dict(node)
    mode = _as_str(at.get("mode"), "nearest")
    nearest = mode == "nearest"
    if mode not in ("linear", "nearest"):
        raise CompileError(f"{what}: mode={mode!r} unsupported (only "
                           f"'linear' = bilinear and 'nearest')")
    ctm = _as_str(at.get("coordinate_transformation_mode"), "half_pixel")
    if nearest:
        # Only the PyTorch/Ultralytics export form is implemented; any other
        # nearest variant would silently pick different source pixels.
        nm = _as_str(at.get("nearest_mode"), "round_prefer_floor")
        if ctm != "asymmetric" or nm != "floor":
            raise CompileError(
                f"{what}: nearest resize needs coordinate_transformation_mode"
                f"='asymmetric' and nearest_mode='floor' (got {ctm!r}, "
                f"{nm!r})")
    elif ctm not in ("half_pixel", "pytorch_half_pixel", "align_corners"):
        raise CompileError(f"{what}: coordinate_transformation_mode="
                           f"{ctm!r} unsupported")
    if int(at.get("antialias", 0)):
        raise CompileError(f"{what}: antialias=1 unsupported")
    if int(at.get("exclude_outside", 0)):
        raise CompileError(f"{what}: exclude_outside=1 unsupported")
    if "axes" in at:
        raise CompileError(f"{what}: 'axes' attribute unsupported")
    if _as_str(at.get("keep_aspect_ratio_policy"), "stretch") != "stretch":
        raise CompileError(f"{what}: keep_aspect_ratio_policy unsupported")
    rank = len(x_dims)
    if rank < 2:
        raise CompileError(f"{what}: rank {rank} input")

    def const(i):
        if len(ins) > i and ins[i]:
            if ins[i] not in inits:
                raise CompileError(f"{what}: input {i} is not a constant")
            a = np.asarray(inits[ins[i]]).reshape(-1)
            return a if a.size else None
        return None

    sizes, scales = const(3), const(2)
    if sizes is not None:
        out = [int(v) for v in sizes]
    elif scales is not None:
        out = []
        for d, sc in zip(x_dims, scales):
            o = d * float(sc)
            if abs(o - round(o)) > 1e-6:
                raise CompileError(f"{what}: scale {float(sc)} on a dim of "
                                   f"{d} is not integral — the kernel maps "
                                   f"coordinates by output/input size")
            out.append(int(round(o)))
    else:
        raise CompileError(f"{what}: neither scales nor sizes given")
    if len(out) != rank:
        raise CompileError(f"{what}: {len(out)} target dims for rank {rank}")
    if tuple(out[:-2]) != tuple(x_dims[:-2]):
        raise CompileError(f"{what}: resizing a batch/channel axis "
                           f"({x_dims} -> {tuple(out)}) unsupported")
    if ctm == "pytorch_half_pixel" and min(out[-2:]) == 1:
        raise CompileError(f"{what}: pytorch_half_pixel to size 1 "
                           f"unsupported")
    out_id = comp.tensor_id(node.output[0], tuple(out))
    if nearest:
        for a, b in zip(x_dims[-2:], out[-2:]):
            if b % a:
                raise CompileError(f"{what}: nearest resize {a} -> {b} is "
                                   f"not an integer multiple")
        comp.add_op(OP_RESIZE_NEAREST, [x_id], out_id, NO_WEIGHT, [0])
        env[node.output[0]] = (out_id, tuple(out))
        return
    comp.add_op(OP_RESIZE_BILINEAR, [x_id], out_id, NO_WEIGHT,
                [1 if ctm == "align_corners" else 0])
    env[node.output[0]] = (out_id, tuple(out))


def lower_conv_transpose(comp, node, ins, env, inits, what):
    """ONNX ConvTranspose -> OP_CONV_TRANSPOSE2D (2026-11-15).  Only the
    non-overlapping form (kernel == stride, no padding, no output padding,
    no dilation, group 1) — the 2x2/2 skip-path upsampler of GigaTIME-Flash
    and U-Net style decoders.  Each input pixel is a token row of a matmul
    with weight [Cout*kh*kw, Cin] (row order co, a, b)."""
    if ins[0] not in env:
        raise CompileError(f"{what}: input is a constant")
    x_id, x_dims = env[ins[0]]
    if len(x_dims) != 4 or x_dims[0] != 1:
        raise CompileError(f"{what}: input dims {x_dims} — need [1, C, H, W]")
    w = _get_weight(inits, ins[1], what)
    if w.ndim != 4:
        raise CompileError(f"{what}: weight must be 4-D, got {w.shape}")
    at = attr_dict(node)
    group = int(at.get("group", 1))
    if group != 1:
        raise CompileError(f"{what}: group={group} unsupported")
    cin, cout, kh, kw = (int(v) for v in w.shape)
    if cin != x_dims[1]:
        raise CompileError(f"{what}: weight Cin {cin} vs input {x_dims[1]}")
    ks = [int(v) for v in at.get("kernel_shape", [kh, kw])]
    st = [int(v) for v in at.get("strides", [1, 1])]
    if ks != [kh, kw]:
        raise CompileError(f"{what}: kernel_shape {ks} vs weight {w.shape}")
    if any(int(v) != 1 for v in at.get("dilations", [1, 1])):
        raise CompileError(f"{what}: dilations unsupported")
    if any(int(v) != 0 for v in at.get("pads", [0, 0, 0, 0])):
        raise CompileError(f"{what}: pads unsupported")
    if any(int(v) != 0 for v in at.get("output_padding", [0, 0])):
        raise CompileError(f"{what}: output_padding unsupported")
    if "output_shape" in at:
        raise CompileError(f"{what}: output_shape unsupported")
    if _as_str(at.get("auto_pad"), "NOTSET") != "NOTSET":
        raise CompileError(f"{what}: auto_pad unsupported")
    if st != [kh, kw]:
        raise CompileError(f"{what}: stride {st} != kernel {[kh, kw]} "
                           f"(overlapping transposed conv unsupported)")
    wm = np.ascontiguousarray(w.transpose(1, 2, 3, 0).reshape(cout * kh * kw,
                                                              cin))
    w_idx = comp.add_int8_weight(wm)
    b_idx = NO_WEIGHT
    if len(ins) > 2 and ins[2]:
        b = _get_weight(inits, ins[2], what).reshape(-1)
        if b.size != cout:
            raise CompileError(f"{what}: bias size {b.size} != Cout {cout}")
        b_idx = comp.add_f32_weight(b)
    out_dims = (1, cout, x_dims[2] * kh, x_dims[3] * kw)
    out_id = comp.tensor_id(node.output[0], out_dims)
    comp.add_op(OP_CONV_TRANSPOSE2D, [x_id], out_id, w_idx, [kh, kw, b_idx])
    env[node.output[0]] = (out_id, out_dims)


# Ops that understand rank > 4 activations (the fused-qkv attention chain).
RANK5_OK = {"Reshape", "Flatten", "Transpose", "Gather", "Split", "Squeeze",
            "Unsqueeze"}


def lower(comp, nodes, inits, alias, input_name, input_dims, output_name):
    env: dict[str, tuple[int, tuple]] = {}
    gid = comp.tensor_id(input_name, input_dims, is_input=True)
    env[input_name] = (gid, tuple(input_dims))
    comp.input_id = gid
    # ONNX-level use counts, for the Linear bias fusion below.
    uses: dict[str, int] = {resolve(alias, output_name): 1}
    for n in nodes:
        for i in n.input:
            if i:
                i = resolve(alias, i)
                uses[i] = uses.get(i, 0) + 1
    # MatMul's own ONNX output NAME -> op index.  Keyed by name, not tensor
    # id: an alias (no-op Gather/Squeeze/Split) shares the id but has its own
    # name and use count, and fusing a bias through it would also bias every
    # other consumer of the MatMul (final review 2026-11-15, I3).
    mm_ops: dict[str, int] = {}

    def lower_node(node):
        op = node.op_type
        ins = [resolve(alias, i) for i in node.input]
        what = f"{op} '{node.name}'"
        if op not in RANK5_OK:
            for i in ins:
                if i in env and len(env[i][1]) > 4:
                    raise CompileError(f"{what}: rank-{len(env[i][1])} "
                                       f"activation {env[i][1]} unsupported "
                                       f"here")

        if op == "Gemm":
            lower_gemm(comp, node, ins, env, inits, alias)
        elif op == "MatMul":
            lower_matmul(comp, node, ins, env, inits, alias)
            if comp.ops[-1].opcode == OP_MATMUL:
                mm_ops[node.output[0]] = len(comp.ops) - 1
        elif op == "Conv":
            lower_conv(comp, node, ins, env, inits, alias)
        elif op == "LayerNormalization":
            lower_layernorm(comp, node, ins, env, inits, alias)
        elif op in ("Add", "Mul", "Sub", "Div"):
            consts = [i for i in ins[:2] if i not in env]
            if len(consts) == 2:
                raise CompileError(f"{what}: both inputs constant")
            if consts:
                c = np.asarray(_get_weight(inits, consts[0], what))
                act = ins[1] if ins[0] == consts[0] else ins[0]
                act_id, act_dims = env[act]
                # torch exports Linear as MatMul + Add(bias): fold the bias
                # back into the matmul instead of spending a const tensor
                # and an elementwise pass on it.
                oi = mm_ops.get(act)
                if (op == "Add" and oi is not None
                        and comp.ops[oi].attrs[0] == NO_WEIGHT
                        and uses.get(act, 0) == 1
                        and c.size in (1, act_dims[-1])
                        and (c.ndim == 0 or c.shape[-1] == c.size)):
                    bias = np.broadcast_to(c.reshape(-1),
                                           (act_dims[-1],)).astype(np.float32)
                    comp.ops[oi].attrs[0] = comp.add_f32_weight(bias)
                    env[node.output[0]] = (act_id, act_dims)
                    del mm_ops[act]
                    return
                try:
                    out_dims = tuple(np.broadcast_shapes(act_dims, c.shape))
                except ValueError as e:
                    raise CompileError(f"{what}: unbroadcastable dims "
                                       f"{act_dims} vs {c.shape}") from e
                # Kernel broadcast rules: scalar, last-dim vector, or full.
                if c.size == 1:
                    c_dims = (1,)
                elif c.size == out_dims[-1] and c.shape[-1] == c.size:
                    c_dims = (c.size,)
                else:
                    c = np.broadcast_to(c, out_dims)
                    c_dims = out_dims
                c_id = emit_const(comp, c, c_dims)
                a_id, b_id = ((c_id, act_id) if ins[0] == consts[0]
                              else (act_id, c_id))
            else:
                a_id, a_dims = env[ins[0]]
                b_id, b_dims = env[ins[1]]
                try:
                    out_dims = tuple(np.broadcast_shapes(a_dims, b_dims))
                except ValueError as e:
                    raise CompileError(f"{what}: unbroadcastable dims "
                                       f"{a_dims} vs {b_dims}") from e
            out_id = comp.tensor_id(node.output[0], out_dims)
            comp.add_op({"Add": OP_ADD, "Mul": OP_MUL, "Sub": OP_SUB,
                         "Div": OP_DIV}[op], [a_id, b_id],
                        out_id, NO_WEIGHT, [])
            env[node.output[0]] = (out_id, out_dims)
        elif op == "Softmax":
            x_id, x_dims = env[ins[0]]
            axis = _norm_axis(attr_dict(node).get("axis", -1), len(x_dims),
                              what)
            if axis != len(x_dims) - 1:
                raise CompileError(f"{what}: v1 supports last-axis softmax "
                                   f"only")
            out_id = comp.tensor_id(node.output[0], x_dims)
            comp.add_op(OP_SOFTMAX, [x_id], out_id, NO_WEIGHT, [axis])
            env[node.output[0]] = (out_id, x_dims)
        elif op in ("Gelu", "SiLU", "Relu"):
            x_id, x_dims = env[ins[0]]
            out_id = comp.tensor_id(node.output[0], x_dims)
            opcode = {"Gelu": OP_GELU, "SiLU": OP_SILU, "Relu": OP_RELU}[op]
            if op == "Gelu":
                # ONNX default ("none") is the exact erf form; only an
                # explicit "tanh" is the approximation.  NOTE: before
                # 2026-11-15 every Gelu was lowered to the tanh form.
                approx = attr_dict(node).get("approximate", b"none")
                approx = approx.decode() if isinstance(approx, bytes) \
                    else approx
                if approx not in ("none", "tanh"):
                    raise CompileError(f"{what}: approximate={approx!r}")
                if approx == "none":
                    opcode = OP_GELU_ERF
            comp.add_op(opcode, [x_id], out_id, NO_WEIGHT, [])
            env[node.output[0]] = (out_id, x_dims)
        elif op in ("Sigmoid", "Tanh"):
            # A Sigmoid inside Mul(Sigmoid(x), x) was already fused to SiLU.
            x_id, x_dims = env[ins[0]]
            out_id = comp.tensor_id(node.output[0], x_dims)
            comp.add_op(OP_SIGMOID if op == "Sigmoid" else OP_TANH, [x_id],
                        out_id, NO_WEIGHT, [])
            env[node.output[0]] = (out_id, x_dims)
        elif op == "Clip":
            x_id, x_dims = env[ins[0]]
            at = attr_dict(node)

            def _bound(pos, attr, default):
                if len(ins) > pos and ins[pos]:
                    if ins[pos] not in inits:
                        raise CompileError(f"{what}: dynamic Clip bound")
                    return float(np.asarray(inits[ins[pos]]).reshape(-1)[0])
                return float(at.get(attr, default))
            lo = _bound(1, "min", -np.inf)
            hi = _bound(2, "max", np.inf)
            if np.isnan(lo) or np.isnan(hi) or lo > hi:
                raise CompileError(f"{what}: invalid bounds [{lo}, {hi}]")
            out_id = comp.tensor_id(node.output[0], x_dims)
            comp.add_op(OP_CLIP, [x_id], out_id, NO_WEIGHT,
                        [f32_bits(lo), f32_bits(hi)])
            env[node.output[0]] = (out_id, x_dims)
        elif op == "Slice":
            x_id, x_dims = env[ins[0]]
            for k in range(1, len(ins)):
                if ins[k] and ins[k] not in inits:
                    raise CompileError(f"{what}: dynamic Slice input")
            get = lambda k, d: ([int(v) for v in np.asarray(
                inits[ins[k]]).reshape(-1)] if len(ins) > k and ins[k]
                else d)
            starts, ends = get(1, None), get(2, None)
            if starts is None or ends is None or len(starts) != 1 \
                    or len(ends) != 1:
                raise CompileError(f"{what}: only single-axis Slice "
                                   f"supported")
            axis = _norm_axis(get(3, [0])[0], len(x_dims), what)
            step = get(4, [1])[0]
            if step < 1:
                raise CompileError(f"{what}: step {step} < 1 unsupported")
            dim = x_dims[axis]
            st, en = starts[0], ends[0]
            st = max(0, min(dim, st + dim if st < 0 else st))
            en = max(0, min(dim, en + dim if en < 0 else en))
            if st >= en:
                raise CompileError(f"{what}: empty slice")
            out_dims = list(x_dims)
            out_dims[axis] = (en - st + step - 1) // step
            out_id = comp.tensor_id(node.output[0], tuple(out_dims))
            comp.add_op(OP_SLICE, [x_id], out_id, NO_WEIGHT,
                        [axis, st, en, step])
            env[node.output[0]] = (out_id, tuple(out_dims))
        elif op == "Pad":
            x_id, x_dims = env[ins[0]]
            at = attr_dict(node)
            mode = at.get("mode", b"constant")
            if mode not in (b"constant", "constant"):
                raise CompileError(f"{what}: mode {mode!r} unsupported")
            if len(ins) > 1 and ins[1] in inits:
                pads = [int(v) for v in np.asarray(inits[ins[1]]).reshape(-1)]
            elif "pads" in at:
                pads = [int(v) for v in at["pads"]]
            else:
                raise CompileError(f"{what}: pads must be constant")
            if len(ins) > 2 and ins[2]:
                cv = float(np.asarray(inits.get(ins[2], np.nan)).reshape(-1)[0])
                if cv != 0.0:
                    raise CompileError(f"{what}: constant_value {cv} != 0")
            if len(ins) > 3 and ins[3]:
                raise CompileError(f"{what}: Pad axes input unsupported")
            r = len(x_dims)
            if len(pads) != 2 * r or any(p < 0 for p in pads):
                raise CompileError(f"{what}: bad pads {pads} (negative pads "
                                   f"unsupported)")
            out_dims = tuple(x_dims[i] + pads[i] + pads[r + i]
                             for i in range(r))
            attrs = pads[:r] + [0] * (4 - r) + pads[r:] + [0] * (4 - r)
            out_id = comp.tensor_id(node.output[0], out_dims)
            comp.add_op(OP_PAD, [x_id], out_id, NO_WEIGHT, attrs)
            env[node.output[0]] = (out_id, out_dims)
        elif op == "GlobalAveragePool":
            lower_pool(comp, node, ins, env, inits, alias, True, OP_AVGPOOL)
        elif op == "AveragePool":
            lower_pool(comp, node, ins, env, inits, alias, False, OP_AVGPOOL)
        elif op == "MaxPool":
            lower_pool(comp, node, ins, env, inits, alias, False, OP_MAXPOOL)
        elif op in ("Reshape", "Flatten"):
            x_id, x_dims = env[ins[0]]
            if op == "Reshape":
                if len(ins) < 2 or ins[1] not in inits:
                    raise CompileError(f"{what}: shape input is not a "
                                       f"constant")
                at = attr_dict(node)
                shape = [int(d) for d in
                         np.asarray(inits[ins[1]]).astype(np.int64).reshape(-1)]
                if not int(at.get("allowzero", 0)):
                    shape = [x_dims[i] if d == 0 else d
                             for i, d in enumerate(shape)]
                neg = shape.count(-1)
                if neg > 1:
                    raise CompileError(f"{what}: more than one -1 in shape")
                if neg == 1:
                    known = int(np.prod([d for d in shape if d != -1]))
                    total = int(np.prod(x_dims))
                    if known == 0 or total % known:
                        raise CompileError(f"{what}: shape {shape} "
                                           f"incompatible with {x_dims}")
                    shape[shape.index(-1)] = total // known
                out_dims = tuple(shape)
            else:  # Flatten -> Reshape
                axis = int(attr_dict(node).get("axis", 1))
                if axis < 0:
                    axis += len(x_dims)
                out_dims = (int(np.prod(x_dims[:axis])),
                            int(np.prod(x_dims[axis:])))
            if int(np.prod(out_dims)) != int(np.prod(x_dims)):
                raise CompileError(f"{what}: element count changed {x_dims} "
                                   f"-> {out_dims}")
            out_id = comp.tensor_id(node.output[0], out_dims)
            comp.add_op(OP_RESHAPE, [x_id], out_id, NO_WEIGHT, [])
            env[node.output[0]] = (out_id, out_dims)
        elif op == "Transpose":
            x_id, x_dims = env[ins[0]]
            rank = len(x_dims)
            at = attr_dict(node)
            perm = ([int(p) for p in at["perm"]] if "perm" in at
                    else list(range(rank))[::-1])
            if sorted(perm) != list(range(rank)):
                raise CompileError(f"{what}: invalid perm {perm}")
            out_dims = tuple(x_dims[p] for p in perm)
            if rank > 4:
                # Translate to the stored (rank-4) layouts.  Non-singleton
                # axes must map exactly; size-1 axes are interchangeable.
                in_keep = stored_axes(x_dims)
                out_keep = stored_axes(out_dims)
                sperm = [None] * len(out_keep)
                used = set()
                for j, oj in enumerate(out_keep):
                    if out_dims[oj] > 1:
                        sperm[j] = in_keep.index(perm[oj])
                        used.add(sperm[j])
                spare = [i for i, a in enumerate(in_keep)
                         if x_dims[a] == 1 and i not in used]
                for j in range(len(sperm)):
                    if sperm[j] is None:
                        sperm[j] = spare.pop(0)
                perm = sperm
            out_id = comp.tensor_id(node.output[0], out_dims)
            comp.add_op(OP_TRANSPOSE, [x_id], out_id, NO_WEIGHT, list(perm))
            env[node.output[0]] = (out_id, out_dims)
        elif op == "Concat":
            at = attr_dict(node)
            ids_dims = []
            for i in ins:
                if not i:
                    continue
                if i in env:
                    ids_dims.append(env[i])
                else:  # constant operand (class token) -> OP_CONST tensor
                    c = np.asarray(_get_weight(inits, i, what))
                    ids_dims.append((emit_const(comp, c, c.shape),
                                     tuple(c.shape)))
            if len(ids_dims) > 4:
                raise CompileError(f"{what}: {len(ids_dims)} inputs > 4")
            rank = len(ids_dims[0][1])
            axis = _norm_axis(at["axis"], rank, what)
            out_dims = list(ids_dims[0][1])
            out_dims[axis] = sum(d[1][axis] for d in ids_dims)
            for _, d in ids_dims[1:]:
                if len(d) != rank or any(d[i] != ids_dims[0][1][i]
                                         for i in range(rank) if i != axis):
                    raise CompileError(f"{what}: non-axis dims mismatch")
            out_id = comp.tensor_id(node.output[0], tuple(out_dims))
            comp.add_op(OP_CONCAT, [i for i, _ in ids_dims], out_id,
                        NO_WEIGHT, [axis])
            env[node.output[0]] = (out_id, tuple(out_dims))
        elif op == "Split":
            x_id, x_dims = env[ins[0]]
            at = attr_dict(node)
            axis = _norm_axis(at.get("axis", 0), len(x_dims), what)
            n_out = len(node.output)
            if len(ins) > 1 and ins[1]:
                sizes = [int(v) for v in np.asarray(
                    _get_weight(inits, ins[1], what)).reshape(-1)]
            elif "split" in at:
                sizes = [int(v) for v in at["split"]]
            else:
                if x_dims[axis] % n_out:
                    raise CompileError(f"{what}: uneven split of "
                                       f"{x_dims[axis]} into {n_out}")
                sizes = [x_dims[axis] // n_out] * n_out
            if len(sizes) != n_out or sum(sizes) != x_dims[axis] \
                    or min(sizes) < 1:
                raise CompileError(f"{what}: split sizes {sizes} do not "
                                   f"cover axis of {x_dims[axis]}")
            st = 0
            for out_name, size in zip(node.output, sizes):
                emit_slice(comp, env, ins[0], out_name, axis, st, st + size)
                st += size
        elif op == "Gather":
            x_id, x_dims = env[ins[0]]
            axis = _norm_axis(attr_dict(node).get("axis", 0), len(x_dims),
                              what)
            if len(ins) < 2 or ins[1] not in inits:
                raise CompileError(f"{what}: dynamic indices")
            idx = np.asarray(inits[ins[1]])
            if idx.size != 1:
                raise CompileError(f"{what}: only a single constant index "
                                   f"is supported, got shape {idx.shape}")
            i = int(idx.reshape(-1)[0])
            i = i + x_dims[axis] if i < 0 else i
            if not 0 <= i < x_dims[axis]:
                raise CompileError(f"{what}: index out of range")
            if idx.ndim == 0:
                # Scalar index drops the axis: slice, then re-shape.
                mid = comp.fresh("gather")
                emit_slice(comp, env, ins[0], mid, axis, i, i + 1)
                emit_reshape(comp, env, mid, node.output[0],
                             x_dims[:axis] + x_dims[axis + 1:])
            else:
                emit_slice(comp, env, ins[0], node.output[0], axis, i, i + 1)
        elif op in ("Squeeze", "Unsqueeze"):
            x_id, x_dims = env[ins[0]]
            at = attr_dict(node)
            if "axes" in at:
                axes = [int(a) for a in at["axes"]]
            elif len(ins) > 1 and ins[1]:
                axes = [int(a) for a in np.asarray(
                    _get_weight(inits, ins[1], what)).reshape(-1)]
            else:
                axes = None
            if op == "Squeeze":
                if axes is None:
                    out_dims = [d for d in x_dims if d != 1] or [1]
                else:
                    axes = {_norm_axis(a, len(x_dims), what) for a in axes}
                    if any(x_dims[a] != 1 for a in axes):
                        raise CompileError(f"{what}: squeezing a non-1 axis")
                    out_dims = [d for a, d in enumerate(x_dims)
                                if a not in axes]
            else:
                if axes is None:
                    raise CompileError(f"{what}: missing axes")
                rank = len(x_dims) + len(axes)
                axes = sorted(_norm_axis(a, rank, what) for a in axes)
                out_dims = list(x_dims)
                for a in axes:
                    out_dims.insert(a, 1)
            emit_reshape(comp, env, ins[0], node.output[0], tuple(out_dims))
        elif op == "ReduceMean":
            # Mean over the token axis (rank-2 axis from the end), e.g. the
            # mean patch token: lowered as a 1/T row vector times x.
            x_id, x_dims = env[ins[0]]
            at = attr_dict(node)
            if "axes" in at:
                axes = [int(a) for a in at["axes"]]
            elif len(ins) > 1 and ins[1]:
                axes = [int(a) for a in np.asarray(
                    _get_weight(inits, ins[1], what)).reshape(-1)]
            else:
                axes = []
            rank = len(x_dims)
            if rank < 2 or len(axes) != 1 \
                    or _norm_axis(axes[0], rank, what) != rank - 2:
                raise CompileError(f"{what}: only a mean over the "
                                   f"second-to-last axis is supported "
                                   f"(axes={axes}, dims={x_dims})")
            t = x_dims[-2]
            a_dims = tuple(x_dims[:-2]) + (1, t)
            a_id = emit_const(comp, np.full(a_dims, 1.0 / t, np.float32),
                              a_dims)
            kept = tuple(x_dims[:-2]) + (1, x_dims[-1])
            mid = comp.fresh("mean")
            mid_id = comp.tensor_id(mid, kept)
            comp.add_op(OP_MATMUL_DYN, [a_id, x_id], mid_id, NO_WEIGHT, [])
            env[mid] = (mid_id, kept)
            if int(at.get("keepdims", 1)):
                env[node.output[0]] = (mid_id, kept)
            else:
                emit_reshape(comp, env, mid, node.output[0],
                             tuple(x_dims[:-2]) + (x_dims[-1],))
        elif op == "Resize":
            lower_resize(comp, node, ins, env, inits, what)
        elif op == "ConvTranspose":
            lower_conv_transpose(comp, node, ins, env, inits, what)
        elif op == "BatchNormalization":
            raise CompileError(f"{what}: could not be folded into a "
                               f"Conv/Gemm producer")
        else:
            raise CompileError(f"unsupported ONNX op '{op}' "
                               f"(node '{node.name}')")

    for node in nodes:
        try:
            lower_node(node)
        except CompileError as e:
            # Errors raised by shared helpers (tensor ranks, const shapes)
            # do not know which node they serve: always name it.
            what = f"{node.op_type} '{node.name}'"
            if what in str(e):
                raise
            raise CompileError(f"{what}: {e}") from e

    out_name = resolve(alias, output_name)
    if out_name not in env:
        raise CompileError(f"graph output '{output_name}' is not an "
                           f"activation tensor")
    comp.output_id = env[out_name][0]


# --------------------------------------------------------------------------
# Binary writer (byte-exact per docs/npu/nxgraph.md)
# --------------------------------------------------------------------------

def write_nxgraph(path: Path, comp: Compiler) -> None:
    blob = bytearray()
    wrecs = []
    for w in comp.weights:
        while len(blob) % 4:  # 4-aligned per entry
            blob.append(0)
        data_off = len(blob)
        if w.kind == 1:
            blob += np.ascontiguousarray(w.q).tobytes()
            data_len = w.rows * w.cols
            while len(blob) % 4:
                blob.append(0)
            scales_off = len(blob)
            scales_bytes = w.scales.astype("<f4").tobytes()
            blob += scales_bytes
            scales_len = len(scales_bytes)
        else:
            data = w.f32.astype("<f4").tobytes()
            blob += data
            data_len = len(data)
            scales_off = 0
            scales_len = 0
        wrecs.append((w.kind, w.rows, w.cols, w.orig_rows,
                      data_off, data_len, scales_off, scales_len))

    header = struct.pack("<4s7I", b"NXG1", 1, len(comp.tensors),
                         len(comp.weights), len(comp.ops),
                         comp.input_id, comp.output_id, 0) + b"\0" * 32
    assert len(header) == 64

    trecs = bytearray()
    for t in comp.tensors:
        dims = list(t.dims) + [1] * (4 - len(t.dims))
        flags = 1 if t.is_input else 0
        trecs += struct.pack("<I4I", len(t.dims), *dims)
        trecs += struct.pack("<I2I", flags, 0, 0)
    assert len(trecs) == 32 * len(comp.tensors)

    wbytes = b"".join(struct.pack("<4I4Q", *r) for r in wrecs)
    assert len(wbytes) == 48 * len(comp.weights)

    orecs = bytearray()
    for o in comp.ops:
        inputs = list(o.inputs) + [0] * (4 - len(o.inputs))
        orecs += struct.pack("<8I", o.opcode, len(o.inputs), *inputs,
                             o.output, o.weight_idx)
        orecs += struct.pack("<8I", *o.attrs)
    assert len(orecs) == 64 * len(comp.ops)

    with open(path, "wb") as f:
        f.write(header + bytes(trecs) + wbytes + bytes(orecs) + bytes(blob))


def write_geometries(path: Path, comp: Compiler) -> None:
    geoms = [{"model": comp.model_name, "rows": r, "cols": c,
              "row_bytes": c, "mode": 2}
             for (r, c) in sorted(comp.geoms)]
    doc = [f"NXGraph-derived INT8 (mode 2) matvec geometries for "
           f"'{comp.model_name}'.",
           "Generated by tools/onnx_to_nxgraph.py — do not edit by hand.",
           "Rows/cols are the PADDED matmul shapes (32-multiple contract);",
           "shapes with rows > 8192 were warned about and omitted (CPU "
           "fallback)."]
    with open(path, "w") as f:
        json.dump({"_doc": doc, "geometries": geoms}, f, indent=1)
        f.write("\n")


# --------------------------------------------------------------------------
# NumPy self-check executor (f32 reference + int8-emulated NPU math)
# --------------------------------------------------------------------------

def _gelu_tanh(x):
    return 0.5 * x * (1.0 + np.tanh(0.7978845608028654
                                    * (x + 0.044715 * x ** 3)))


def _gelu_erf(x):
    try:
        from scipy.special import erf
        e = erf(x.astype(np.float64) * 0.7071067811865476)
    except ImportError:  # scipy is optional on the host
        import math
        e = np.frompyfunc(math.erf, 1, 1)(
            x.astype(np.float64) * 0.7071067811865476).astype(np.float64)
    return (0.5 * x * (1.0 + e)).astype(np.float32)


def quantize_symmetric_int8(x):
    """f32 mirror of the kernel quantiser (src/kernel/int8_sym_quant.rs,
    = npu::int8_quant): scale = max|x|/127 (all-zero -> 1.0), inv = 1/scale,
    q = trunc(x*inv +/- 0.5) clamped to +/-127 — halves round AWAY from zero.
    Was np.rint (half-to-even) before 2026-11-15, which disagreed with the
    kernel on exact halves.  Returns (int8 codes, scale as np.float32)."""
    x = np.asarray(x, dtype=np.float32).reshape(-1)
    max_abs = np.float32(np.max(np.abs(x))) if x.size else np.float32(0.0)
    scale = max_abs / np.float32(127.0) if max_abs > 0 else np.float32(1.0)
    v = x * (np.float32(1.0) / scale)
    q = np.trunc(v + np.where(v >= 0, np.float32(0.5), np.float32(-0.5)))
    return q.clip(-127, 127).astype(np.int8), np.float32(scale)


def _matmul_rows(comp, op, x):
    """(K, M) of a MatMul activation, as the kernel derives them: K is the
    last stored dim, M the product of the leading ones."""
    k = comp.tensors[op.inputs[0]].dims[-1]
    return k, x.size // k


def _matmul_f32(comp, op, x):
    w = comp.weights[op.weight_idx]
    k, m = _matmul_rows(comp, op, x)
    if m > 1:
        y = x.reshape(m, k) @ w.f32.T
    else:
        y = w.f32 @ x.reshape(-1)
    if op.attrs[0] != NO_WEIGHT:
        y = y + comp.weights[op.attrs[0]].f32
    return y


def _w8a8_rows(w, xr):
    """W8A8 of token rows `xr` [m, k] against kind-1 weight `w`, without
    bias — the arithmetic of `nxgraph::gemm_int8_rowmajor`."""
    m, k = xr.shape
    n = w.orig_rows
    xr = xr.astype(np.float32)
    max_abs = np.max(np.abs(xr), axis=1)
    scales = np.where(max_abs > 0, max_abs / np.float32(127.0),
                      np.float32(1.0)).astype(np.float32)
    v = xr * (np.float32(1.0) / scales)[:, None]
    q = np.trunc(v + np.where(v >= 0, np.float32(0.5), np.float32(-0.5)))
    q = q.clip(-127, 127)
    acc = q.astype(np.float64) @ w.q[:n, :k].astype(np.float64).T
    return ((acc.astype(np.float32) * scales[:, None])
            * w.scales[:n][None, :]).astype(np.float32)


def _resize_bilinear(x, oh, ow, align):
    """f32 mirror of OP_RESIZE_BILINEAR in src/kernel/nxgraph.rs."""
    h, w = x.shape[-2:]

    def taps(n_out, n_in):
        o = np.arange(n_out, dtype=np.float32)
        if align:
            s = (np.zeros(n_out, np.float32) if n_out == 1 else
                 o * np.float32(n_in - 1) / np.float32(n_out - 1))
        else:
            s = np.maximum((o + np.float32(0.5)) * np.float32(n_in)
                           / np.float32(n_out) - np.float32(0.5), 0)
        i0 = np.minimum(np.floor(s).astype(np.int64), n_in - 1)
        i1 = np.minimum(i0 + 1, n_in - 1)
        return i0, i1, (s - i0).astype(np.float32)

    y0, y1, fy = taps(oh, h)
    x0, x1, fx = taps(ow, w)
    top = x[..., y0, :][..., x0] * (1 - fx) + x[..., y0, :][..., x1] * fx
    bot = x[..., y1, :][..., x0] * (1 - fx) + x[..., y1, :][..., x1] * fx
    return (top * (1 - fy)[:, None] + bot * fy[:, None]).astype(np.float32)


def _resize_nearest(x, oh, ow):
    """f32 mirror of OP_RESIZE_NEAREST in src/kernel/nxgraph.rs."""
    h, w = x.shape[-2:]
    sy = np.arange(oh) * h // oh
    sx = np.arange(ow) * w // ow
    return np.ascontiguousarray(x[..., sy, :][..., sx])


def _conv_transpose(comp, op, x, int8):
    w = comp.weights[op.weight_idx]
    kh, kw, b_idx = op.attrs[0], op.attrs[1], op.attrs[2]
    _, cin, h, wd = x.shape
    n = w.orig_rows
    cout = n // (kh * kw)
    xr = x.reshape(cin, h * wd).T  # pixels as token rows
    y = _w8a8_rows(w, xr) if int8 else (xr @ w.f32.T).astype(np.float32)
    y = y.reshape(h, wd, cout, kh, kw).transpose(2, 0, 3, 1, 4).reshape(
        1, cout, h * kh, wd * kw)
    if b_idx != NO_WEIGHT:
        y = y + comp.weights[b_idx].f32.reshape(1, cout, 1, 1)
    return y.astype(np.float32)


def _gemm_int8(comp, op, x, k, m):
    """Batched W8A8, mirroring `nxgraph::gemm_int8_rowmajor`: each token
    row is quantised on its own scale, accumulated exactly, and dequantised
    in f32 as (acc * a_scale) * w_scale.  float64 BLAS carries the integer
    dot products exactly (|acc| <= 127*127*K << 2^53)."""
    w = comp.weights[op.weight_idx]
    n = w.orig_rows
    xr = x.reshape(m, k).astype(np.float32)
    max_abs = np.max(np.abs(xr), axis=1)
    scales = np.where(max_abs > 0, max_abs / np.float32(127.0),
                      np.float32(1.0)).astype(np.float32)
    v = xr * (np.float32(1.0) / scales)[:, None]
    q = np.trunc(v + np.where(v >= 0, np.float32(0.5), np.float32(-0.5)))
    q = q.clip(-127, 127)
    acc = q.astype(np.float64) @ w.q[:n, :k].astype(np.float64).T
    y = (acc.astype(np.float32) * scales[:, None]) * w.scales[:n][None, :]
    if op.attrs[0] != NO_WEIGHT:
        y = y + comp.weights[op.attrs[0]].f32
    return y.astype(np.float32)


def _matmul_int8(comp, op, x):
    """Mirror the kernel int8 path: a_scale from the UNPADDED x, zero-pad to
    padded K, int32 accumulate, dequant acc*a_scale*scales[r]."""
    w = comp.weights[op.weight_idx]
    k, m = _matmul_rows(comp, op, x)
    if m > 1:
        return _gemm_int8(comp, op, x, k, m)
    x = x.reshape(-1)
    xq, a_scale = quantize_symmetric_int8(x)
    a_scale = float(a_scale)
    xqp = np.zeros(w.cols, np.int8)
    xqp[:x.size] = xq
    acc = w.q.astype(np.int32) @ xqp.astype(np.int32)
    n = w.orig_rows
    y = acc[:n].astype(np.float64) * (a_scale
                                      * w.scales[:n].astype(np.float64))
    y = y.astype(np.float32)
    if op.attrs[0] != NO_WEIGHT:
        y = y + comp.weights[op.attrs[0]].f32
    return y


def _conv_patches(x, kh, kw, sh, sw, ph, pw):
    xp = np.pad(x, ((0, 0), (0, 0), (ph, ph), (pw, pw)))
    win = np.lib.stride_tricks.sliding_window_view(xp, (kh, kw), axis=(2, 3))
    win = win[:, :, ::sh, ::sw, :, :]
    h_out, w_out = win.shape[2], win.shape[3]
    c_in = x.shape[1]
    patches = np.ascontiguousarray(
        win.transpose(0, 2, 3, 1, 4, 5)).reshape(h_out * w_out,
                                                  c_in * kh * kw)
    return patches, h_out, w_out


def _conv_f32(comp, op, x):
    w = comp.weights[op.weight_idx]
    kh, kw = op.attrs[5], op.attrs[6]
    c_out = w.f32.shape[0]
    patches, h_out, w_out = _conv_patches(x, kh, kw, *op.attrs[0:4])
    y = patches @ w.f32.T
    if op.attrs[4] != NO_WEIGHT:
        y = y + comp.weights[op.attrs[4]].f32
    return y.T.reshape(1, c_out, h_out, w_out)


def _conv_int8(comp, op, x):
    """Per-pixel im2col row quant — same math as _matmul_int8 per patch."""
    w = comp.weights[op.weight_idx]
    kh, kw = op.attrs[5], op.attrs[6]
    patches, h_out, w_out = _conv_patches(x, kh, kw, *op.attrs[0:4])
    p_max = np.max(np.abs(patches), axis=1)
    a_scales = np.where(p_max > 0, p_max / 127.0, 1.0)
    # Half away from zero, like the kernel quantiser (was np.rint).
    pv = patches / a_scales[:, None]
    pq = np.trunc(pv + np.where(pv >= 0, 0.5, -0.5)).clip(
        -127, 127).astype(np.int8)
    pqp = np.zeros((patches.shape[0], w.cols), np.int8)
    pqp[:, :patches.shape[1]] = pq
    acc = pqp.astype(np.int32) @ w.q.astype(np.int32).T
    n = w.orig_rows
    y = acc[:, :n].astype(np.float64) \
        * (a_scales[:, None] * w.scales[:n].astype(np.float64)[None, :])
    y = y.astype(np.float32)
    if op.attrs[4] != NO_WEIGHT:
        y = y + comp.weights[op.attrs[4]].f32
    return y.T.reshape(1, n, h_out, w_out)


def execute(comp: Compiler, x: np.ndarray, int8: bool, collect=None):
    # Arrays live in the STORED (rank <= 4) shape, like the kernel's tensors.
    env = {comp.input_id: np.asarray(x, dtype=np.float32).reshape(
        comp.tensors[comp.input_id].dims)}
    for idx, op in enumerate(comp.ops):
        ins = [env[i] for i in op.inputs]
        if op.opcode == OP_MATMUL:
            y = (_matmul_int8 if int8 else _matmul_f32)(comp, op, ins[0])
            if collect is not None:
                w = comp.weights[op.weight_idx]
                collect.append((idx, f"MatMul {w.orig_rows}x{w.f32.shape[1]}"
                                     f" (padded {w.rows}x{w.cols})", y))
        elif op.opcode == OP_CONV2D:
            y = (_conv_int8 if int8 else _conv_f32)(comp, op, ins[0])
            if collect is not None:
                w = comp.weights[op.weight_idx]
                collect.append((idx, f"Conv2D {w.orig_rows}x{w.f32.shape[1]}"
                                     f" (padded {w.rows}x{w.cols})", y))
        elif op.opcode == OP_RESIZE_BILINEAR:
            dims = comp.tensors[op.output].dims
            y = _resize_bilinear(ins[0], dims[-2], dims[-1], op.attrs[0] == 1)
        elif op.opcode == OP_RESIZE_NEAREST:
            dims = comp.tensors[op.output].dims
            y = _resize_nearest(ins[0], dims[-2], dims[-1])
        elif op.opcode == OP_CONV_TRANSPOSE2D:
            y = _conv_transpose(comp, op, ins[0], int8)
            if collect is not None:
                w = comp.weights[op.weight_idx]
                collect.append((idx, f"ConvT {w.orig_rows}x{w.f32.shape[1]}"
                                     f" (padded {w.rows}x{w.cols})", y))
        elif op.opcode == OP_MATMUL_DYN:
            y = np.matmul(ins[0], ins[1])
        elif op.opcode == OP_CONST:
            y = comp.weights[op.weight_idx].f32
        elif op.opcode == OP_ADD:
            y = ins[0] + ins[1]
        elif op.opcode == OP_MUL:
            y = ins[0] * ins[1]
        elif op.opcode == OP_SUB:
            y = ins[0] - ins[1]
        elif op.opcode == OP_DIV:
            y = ins[0] / ins[1]
        elif op.opcode == OP_SIGMOID:
            y = 1.0 / (1.0 + np.exp(-ins[0]))
        elif op.opcode == OP_TANH:
            y = np.tanh(ins[0])
        elif op.opcode == OP_CLIP:
            f = lambda b: struct.unpack("<f", struct.pack("<I", b))[0]
            y = np.clip(ins[0], f(op.attrs[0]), f(op.attrs[1]))
        elif op.opcode == OP_SLICE:
            axis, st, en, step = op.attrs[0:4]
            sl = [slice(None)] * ins[0].ndim
            sl[axis] = slice(st, en, step)
            y = ins[0][tuple(sl)]
        elif op.opcode == OP_PAD:
            r = ins[0].ndim
            y = np.pad(ins[0], [(op.attrs[i], op.attrs[4 + i])
                                for i in range(r)])
        elif op.opcode == OP_DWCONV2D:
            w = comp.weights[op.weight_idx].f32
            kh, kw = op.attrs[5], op.attrs[6]
            c = ins[0].shape[1]
            patches, h_out, w_out = _conv_patches(ins[0], kh, kw,
                                                  *op.attrs[0:4])
            # patches rows are [C, kh, kw] C-order; contract per channel.
            pr = patches.reshape(h_out * w_out, c, kh * kw)
            yv = np.einsum("pck,ck->pc", pr, w.reshape(c, kh * kw))
            if op.attrs[4] != NO_WEIGHT:
                yv = yv + comp.weights[op.attrs[4]].f32
            y = yv.T.reshape(1, c, h_out, w_out)
        elif op.opcode == OP_LAYERNORM:
            gamma = comp.weights[op.weight_idx].f32
            beta = (comp.weights[op.attrs[0]].f32
                    if op.attrs[0] != NO_WEIGHT else 0.0)
            eps = struct.unpack("<f", struct.pack("<I", op.attrs[1]))[0]
            v = ins[0]
            mu = np.mean(v, axis=-1, keepdims=True)
            var = np.mean((v - mu) ** 2, axis=-1, keepdims=True)
            y = (v - mu) / np.sqrt(var + eps) * gamma + beta
        elif op.opcode == OP_SOFTMAX:
            v = ins[0] - np.max(ins[0], axis=op.attrs[0], keepdims=True)
            e = np.exp(v)
            y = e / np.sum(e, axis=op.attrs[0], keepdims=True)
        elif op.opcode == OP_GELU:
            y = _gelu_tanh(ins[0])
        elif op.opcode == OP_GELU_ERF:
            y = _gelu_erf(ins[0])
        elif op.opcode == OP_SILU:
            y = ins[0] / (1.0 + np.exp(-ins[0]))
        elif op.opcode == OP_RELU:
            y = np.maximum(ins[0], 0.0)
        elif op.opcode in (OP_AVGPOOL, OP_MAXPOOL):
            kh, kw, sh, sw = op.attrs[0:4]
            v = ins[0]
            lead = v.shape[:-2]
            h, w = v.shape[-2:]
            h_out, w_out = (h - kh) // sh + 1, (w - kw) // sw + 1
            out = np.empty(lead + (h_out, w_out), np.float32)
            vf = v.reshape(-1, h, w)
            of = out.reshape(-1, h_out, w_out)
            for i in range(h_out):
                for j in range(w_out):
                    patch = vf[:, i * sh:i * sh + kh, j * sw:j * sw + kw]
                    of[:, i, j] = (patch.mean(axis=(1, 2)) if op.opcode
                                   == OP_AVGPOOL else patch.max(axis=(1, 2)))
            y = out
        elif op.opcode == OP_RESHAPE:
            y = ins[0].reshape(comp.tensors[op.output].dims)
        elif op.opcode == OP_TRANSPOSE:
            rank = ins[0].ndim
            y = np.transpose(ins[0], tuple(op.attrs[:rank]))
        elif op.opcode == OP_CONCAT:
            y = np.concatenate(ins, axis=op.attrs[0])
        else:  # pragma: no cover - writer only emits known opcodes
            raise CompileError(f"executor: unknown opcode {op.opcode}")
        env[op.output] = np.asarray(y, dtype=np.float32).reshape(
            comp.tensors[op.output].dims)
    return env[comp.output_id]


def peak_arena_f32(comp: Compiler) -> int:
    """Activation arena the kernel will allocate, in f32 elements — a
    line-for-line mirror of `plan_arena` in src/kernel/nxgraph.rs (liveness
    reuse, first-fit over an offset-sorted free list with coalescing).  The
    kernel refuses a model whose peak exceeds MAX_ARENA_F32 (8M)."""
    n = len(comp.tensors)
    lens = [int(np.prod(t.dims)) for t in comp.tensors]
    never = 1 << 62
    first_write, first_read, last_use = [never] * n, [never] * n, [0] * n
    for i, op in enumerate(comp.ops):
        for t in op.inputs:
            if first_read[t] == never:
                first_read[t] = i
            last_use[t] = i
        if first_write[op.output] == never:
            first_write[op.output] = i
        last_use[op.output] = i

    def pinned(t):
        return (t == comp.input_id or first_write[t] == never
                or first_read[t] < first_write[t])

    free: list[list[int]] = []  # [offset, len], sorted by offset
    end = 0
    offset = [0] * n
    placed = [False] * n

    def place(length):
        nonlocal end
        for i, (off, l) in enumerate(free):
            if l >= length:
                if l == length:
                    free.pop(i)
                else:
                    free[i] = [off + length, l - length]
                return off
        if free and free[-1][0] + free[-1][1] == end:
            off = free.pop()[0]
        else:
            off = end
        end = off + length
        return off

    def release(t, i):
        if pinned(t) or t == comp.output_id or last_use[t] != i \
                or not placed[t]:
            return
        placed[t] = False
        off, length = offset[t], lens[t]
        at = 0
        while at < len(free) and free[at][0] < off:
            at += 1
        free.insert(at, [off, length])
        if at + 1 < len(free) and free[at][0] + free[at][1] == free[at + 1][0]:
            free[at][1] += free[at + 1][1]
            free.pop(at + 1)
        if at > 0 and free[at - 1][0] + free[at - 1][1] == free[at][0]:
            free[at - 1][1] += free[at][1]
            free.pop(at)

    for t in range(n):
        if pinned(t):
            offset[t] = place(lens[t])
            placed[t] = True
    for i, op in enumerate(comp.ops):
        o = op.output
        if not placed[o]:
            offset[o] = place(lens[o])
            placed[o] = True
        for t in op.inputs:
            release(t, i)
        release(o, i)
    return end


def self_check(comp: Compiler, x: np.ndarray) -> bool:
    ref_ops: list = []
    out_f32 = execute(comp, x, int8=False, collect=ref_ops)
    int8_ops: list = []
    out_int8 = execute(comp, x, int8=True, collect=int8_ops)

    print(f"self-check ({comp.model_name}): f32 reference vs int8-emulated "
          f"NPU math")
    for (idx, desc, y32), (_, _, y8) in zip(ref_ops, int8_ops):
        d = y32.astype(np.float64) - y8.astype(np.float64)
        rmse = float(np.sqrt(np.mean(d ** 2))) if d.size else 0.0
        maxabs = float(np.max(np.abs(d))) if d.size else 0.0
        print(f"  op{idx:<3d} {desc:38s} rmse={rmse:.6e}  maxabs={maxabs:.6e}")
    d = out_f32.astype(np.float64) - out_int8.astype(np.float64)
    max_abs = float(np.max(np.abs(d))) if d.size else 0.0
    denom = float(np.max(np.abs(out_f32))) if out_f32.size else 0.0
    rel = max_abs / denom if denom > 0 else 0.0
    print(f"  final output: max_abs_err={max_abs:.6e}  rel_err={rel:.6e}  "
          f"(gate {MAX_REL_ERR:g})")
    ok = rel <= MAX_REL_ERR
    print(f"  SELF-CHECK {'PASS' if ok else 'FAIL'}")
    return ok, out_f32


# --------------------------------------------------------------------------
# Driver
# --------------------------------------------------------------------------

def compile_model(model_path: Path, out_path: Path, name: str):
    model = onnx.load(str(model_path))
    g = model.graph
    inits = {i.name: numpy_helper.to_array(i) for i in g.initializer}

    # Graph input: the single non-initializer input (M=1 contract).
    graph_inputs = [i for i in g.input if i.name not in inits]
    if len(graph_inputs) != 1:
        raise CompileError(f"expected exactly 1 non-initializer graph input, "
                           f"got {len(graph_inputs)}: "
                           f"{[i.name for i in graph_inputs]}")
    inp = graph_inputs[0]
    input_dims = []
    for d in inp.type.tensor_type.shape.dim:
        if not d.HasField("dim_value") or d.dim_value <= 0:
            raise CompileError(f"graph input '{inp.name}' has non-static "
                               f"dims")
        input_dims.append(int(d.dim_value))
    if len(g.output) != 1:
        raise CompileError(f"expected exactly 1 graph output, got "
                           f"{len(g.output)}")

    nodes = list(g.node)
    nodes = fold_batch_norm(nodes, inits)
    nodes = fuse_silu(nodes)
    nodes, alias = simplify(nodes, inits)
    nodes = fuse_erf_gelu(nodes, inits)

    comp = Compiler(name)
    lower(comp, nodes, inits, alias, inp.name, tuple(input_dims),
          g.output[0].name)
    return comp, tuple(input_dims)


def main() -> int:
    ap = argparse.ArgumentParser(
        description="Compile an ONNX feed-forward model to NXGraph v1 "
                    "(docs/npu/nxgraph.md) with W8A8 int8 matmul weights, "
                    "the 32-multiple padding contract, a geometry manifest, "
                    "and a NumPy f32-vs-int8 self-check.")
    ap.add_argument("model", help="input .onnx model")
    ap.add_argument("out", help="output .nxgraph path")
    ap.add_argument("--name", default=None,
                    help="model name for the geometry manifest "
                         "(default: onnx filename stem)")
    src = ap.add_mutually_exclusive_group()
    src.add_argument("--emit-input", metavar="INPUT.npy", default=None,
                     help="use this .npy as the graph input")
    src.add_argument("--random-input", metavar="SEED", type=int, default=None,
                     help="deterministic uniform[-0.5,0.5) input from "
                          "numpy default_rng(SEED)")
    ap.add_argument("--golden", metavar="DIR", default=None,
                    help="also write input.f32le / expected.f32le / meta.json")
    args = ap.parse_args()

    model_path = Path(args.model)
    out_path = Path(args.out)
    name = args.name or model_path.stem

    try:
        comp, input_dims = compile_model(model_path, out_path, name)
    except CompileError as e:
        print(f"error: {e}", file=sys.stderr)
        # A model left by an earlier good compile must not outlive a failed
        # one: the caller would stage the old file believing it is current.
        for stale in (out_path, out_path.with_suffix(".geometries.json")):
            stale.unlink(missing_ok=True)
        return 1

    if args.emit_input:
        x = np.load(args.emit_input).astype(np.float32)
        if x.size != int(np.prod(input_dims)):
            raise SystemExit(f"error: --emit-input {args.emit_input} has "
                             f"{x.size} elements, graph input needs "
                             f"{int(np.prod(input_dims))} {input_dims}")
        x = x.reshape(input_dims)
    else:
        seed = args.random_input if args.random_input is not None else 0
        if args.random_input is None:
            print("note: no input source given; using --random-input 0",
                  file=sys.stderr)
        x = np.random.default_rng(seed).uniform(-0.5, 0.5,
                                                input_dims).astype(np.float32)

    write_nxgraph(out_path, comp)
    geom_path = out_path.with_suffix(".geometries.json")
    write_geometries(geom_path, comp)
    out_dims = comp.tensors[comp.output_id].dims
    print(f"onnx_to_nxgraph: {name}")
    print(f"  graph: {len(comp.tensors)} tensors, {len(comp.weights)} "
          f"weights, {len(comp.ops)} ops")
    print(f"  input dims {list(input_dims)}  output dims {list(out_dims)}")
    print(f"  peak_arena_f32={peak_arena_f32(comp)}")
    print(f"  wrote {out_path} ({out_path.stat().st_size} bytes)")
    print(f"  wrote {geom_path} ({len(comp.geoms)} unique padded matmul "
          f"shape(s))")

    ok, out_f32 = self_check(comp, x)

    if args.golden:
        gdir = Path(args.golden)
        gdir.mkdir(parents=True, exist_ok=True)
        np.ascontiguousarray(x, dtype="<f4").tofile(gdir / "input.f32le")
        np.ascontiguousarray(out_f32, dtype="<f4").tofile(
            gdir / "expected.f32le")
        with open(gdir / "meta.json", "w") as f:
            json.dump({"model": name,
                       "input_dims": list(input_dims),
                       "output_dims": list(out_dims)}, f, indent=1)
            f.write("\n")
        print(f"  wrote golden files to {gdir}")

    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
