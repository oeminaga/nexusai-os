//! `NXGraph` v1 runtime: checked parser + CPU executor for the flat binary
//! model format in `docs/npu/nxgraph.md`.
//!
//! PURE module — `alloc`/`core` + `libm` + sibling `conv_im2col` only.  No
//! statics, no unsafe, no panics from the public API.  Kept host-mountable
//! like `cgraph.rs`; scalar activation formulas mirror `llm_numerics` via
//! the same local copies `cgraph.rs` carries (that module documents why the
//! formulas are duplicated instead of imported).
//!
//! The format is produced byte-exactly by `tools/onnx_to_nxgraph.py`; this
//! parser is written against the spec independently and validates every
//! field it consumes (bounds, ranks, ids, weight-section ranges, op/weight
//! kind pairing).  Anything the compiler would reject is a parse error here
//! too — fail loud, never mis-execute.
//!
//! ## Weight decoding (why the model owns copies)
//!
//! The format's int8 weight bytes and f32 scale/bias bytes are raw LE blobs.
//! Reinterpreting `&[u8]` as `&[i8]`/`&[f32]` requires `unsafe`, which this
//! module forbids, so `parse` decodes each weight once into owned
//! `Vec<i8>`/`Vec<f32>`.  That doubles int8 weight RAM for the lifetime of
//! the model — acceptable for v1 (`NXGraph` targets tiny/small feed-forward
//! models, and the Phase-3 NPU backend stages its own DMA copies anyway).
//!
//! ## Backend hook (Phase 3 contract)
//!
//! Every matmul-class op (`MatMul`, and `Conv2D` after im2col) is offered to an
//! `NxBackend` BEFORE the CPU dequant path runs.  `Conv2D` calls the backend
//! once per output spatial position with the im2col row as `x` — v1
//! simplicity; an NPU backend that wants the whole `[nsp, K]` matrix at once
//! (fewer, larger dispatches) should say so and the executor can grow a
//! batched entry point without changing the format.

use alloc::vec::Vec;

use super::conv_im2col;
use super::int8_sym_quant;

// ── Format constants (docs/npu/nxgraph.md — keep in sync) ──────────────────
pub const MAGIC: [u8; 4] = *b"NXG1";
pub const VERSION: u32 = 1;
/// `weight_idx` sentinel for "no weight" (spec: op record field).
pub const NO_WEIGHT: u32 = 0xFFFF_FFFF;

pub const OP_MATMUL: u32 = 1;
pub const OP_ADD: u32 = 2;
pub const OP_MUL: u32 = 3;
pub const OP_LAYERNORM: u32 = 4;
pub const OP_SOFTMAX: u32 = 5;
pub const OP_GELU: u32 = 6;
pub const OP_SILU: u32 = 7;
pub const OP_RELU: u32 = 8;
pub const OP_CONV2D: u32 = 9;
pub const OP_AVGPOOL: u32 = 10;
pub const OP_MAXPOOL: u32 = 11;
pub const OP_RESHAPE: u32 = 12;
pub const OP_TRANSPOSE: u32 = 13;
pub const OP_CONCAT: u32 = 14;
// Opcodes 15..=22 are additive v1 extensions (2026-10-16): all CPU-only —
// the NPU still only sees MatMul/Conv2D.  Old parsers reject them as BadOp,
// so a model using them fails loud on an older kernel instead of mis-running.
pub const OP_SIGMOID: u32 = 15;
pub const OP_TANH: u32 = 16;
/// attrs[0] = min (f32 bits), attrs[1] = max (f32 bits); covers `ReLU6`.
pub const OP_CLIP: u32 = 17;
pub const OP_SUB: u32 = 18;
pub const OP_DIV: u32 = 19;
/// attrs: [axis, start, end, step] — compiler-normalized, step >= 1.
pub const OP_SLICE: u32 = 20;
/// Zero-constant pad. attrs[0..4] = before per axis, attrs[4..8] = after.
pub const OP_PAD: u32 = 21;
/// Depthwise `Conv2D` (groups == `C_in` == `C_out`, multiplier 1), CPU f32.
/// Same attrs as `Conv2D`; weight is kind-0 f32 with C*`k_h`*`k_w` elements.
pub const OP_DWCONV2D: u32 = 22;

/// Activation × activation matmul (2026-11-15, additive v1 extension like
/// 15..=22): `A[..., M, K] · B[..., K, N] -> [..., M, N]`, f32 on CPU, no
/// weight.  This is attention (`Q·Kᵀ`, `attn·V`); a pre-2026-11-15 kernel
/// rejects it with `BadOp`.
pub const OP_MATMUL_DYN: u32 = 23;
/// Materialise a kind-0 f32 weight as a tensor (no inputs).  How a class
/// token and a position embedding enter the graph, so Add/Concat stay
/// activation-only.
pub const OP_CONST: u32 = 24;
/// Exact GELU, `0.5·x·(1 + erf(x/√2))` (timm / `DINOv2` `ViTs`).  Its OWN
/// opcode, not an attr on `OP_GELU`: kernels before 2026-11-15 ignore
/// `OP_GELU`'s attrs and would silently run the tanh form — a mis-run the
/// format forbids — whereas an unknown opcode is rejected with `BadOp`.
pub const OP_GELU_ERF: u32 = 25;
/// Bilinear resize of the last two dims (2026-11-15, dense-output decoders
/// such as GigaTIME-Flash).  `attrs[0]` = coordinate mode: 0 = half-pixel
/// (ONNX `half_pixel` / `pytorch_half_pixel`, torch `align_corners=False`),
/// 1 = align-corners.  Leading dims unchanged; output H×W from the output
/// tensor record; no weight.  f32 on CPU.
pub const OP_RESIZE_BILINEAR: u32 = 26;
/// Non-overlapping transposed convolution (kernel == stride, no padding):
/// `x[1,Cin,H,W] -> [1,Cout,H·kh,W·kw]`.  Each input pixel is one token row
/// of a matmul against a kind-1 weight with `orig_rows = Cout·kh·kw` (row
/// order co, a, b) and K = Cin, so it rides the batched int8 path.
/// `attrs[0..2]` = kh, kw; `attrs[2]` = bias `weight_idx` (Cout) or `NO_WEIGHT`.
pub const OP_CONV_TRANSPOSE2D: u32 = 27;
/// Nearest-neighbour resize of the last two dims (2026-12-09, detector
/// upsampling: YOLO-style necks export `Resize mode=nearest`).  Source index
/// of output index `o` along an axis `n_in -> n_out` is `o * n_in / n_out`
/// (integer floor) = ONNX `coordinate_transformation_mode=asymmetric` with
/// `nearest_mode=floor`, the PyTorch/Ultralytics export default.  Leading
/// dims unchanged; output H×W from the output tensor record; no weight;
/// `attrs` unused (must be 0).  Pure copy, so exact for any dtype payload.
pub const OP_RESIZE_NEAREST: u32 = 28;
/// Widest kind-1 weight (padded K) whose exact int8 dot product fits i32:
/// `i32::MAX / (127·127)`.  A wider row could overflow the accumulator of
/// every int8 path (`gemm_int8_rowmajor`, `int8_gemm.rs`, the NPU
/// emulation) — a panic on an overflow-checked build, a wrong sign on a
/// release one (final review 2026-11-15, I1).  Real models are two orders
/// of magnitude below it (ViT-g/14 `SwiGLU`: K = 4096).
pub const MAX_INT8_COLS: u32 = 133_144;

const KIND_F32: u32 = 0;
const KIND_INT8: u32 = 1;

// ── Defensive caps (same role as cgraph's MAX_TENSORS/MAX_BUFFER_F32) ──────
/// Record-count caps: records are bounds-checked against the actual file
/// size before parsing, so these only reject absurd headers early.
pub const MAX_TENSORS: usize = 4096;
pub const MAX_WEIGHTS: usize = 4096;
pub const MAX_OPS: usize = 8192;
/// Total f32 activation arena budget (8M f32 = 32 MiB).  Larger than
/// cgraph's 4 MiB because a whole model's tensors coexist in one arena;
/// still a hard cap so hostile dims cannot exhaust RAM.  Raised 4M→8M
/// 2026-10-22: torchvision ResNet-18 @ 224² compiled by
/// `tools/onnx_to_nxgraph.py` needs 6,729,448 f32 (26.9 MiB) of arena —
/// the arena has no liveness reuse, so every conv/relu/add output
/// coexists.
pub const MAX_ARENA_F32: usize = 1 << 23;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NxError {
    /// Magic bytes are not `"NXG1"`.
    BadMagic,
    /// `version` field is not 1 (payload = the version found).
    UnsupportedVersion(u32),
    /// File ends inside the fixed record region.
    Truncated,
    /// Bad rank/zero dim/dim-product overflow, or op input/output shapes
    /// that do not compose (checked at parse against the tensor records).
    BadShape,
    /// Unknown opcode, bad arity, or bad op attrs (axis/perm/groups/strides).
    BadOp,
    /// Weight record is malformed, out of the weight-data section, of an
    /// unsupported kind, or paired with the wrong op.
    BadWeight,
    /// Tensor id (header or op record) outside `0..tensor_count`.
    BadTensorId,
    /// Tensor/arena budget exceeded.
    Budget,
    /// `run()` input slice length != graph input tensor numel.
    BadInput,
}

#[derive(Clone, Debug)]
pub struct NxTensor {
    /// Dims as stored; entries past `rank` are normalized to 1.
    pub dims: [u32; 4],
    pub rank: u8,
    pub is_input: bool,
    /// Element count (product of the first `rank` dims).
    len: usize,
    /// f32 offset of this tensor's span inside the arena.
    offset: usize,
}

#[derive(Clone, Debug)]
pub struct NxWeight {
    /// 0 = f32 raw, 1 = int8 per-row symmetric (spec weight record).
    pub kind: u32,
    /// N — post-padding for kind 1.
    pub rows: u32,
    /// K — post-padding for kind 1.
    pub cols: u32,
    /// Pre-padding N (spec's `orig_rows == 0` normalized to `rows`).
    pub orig_rows: u32,
    data_i8: Vec<i8>,   // kind 1: rows×cols, padded row-major
    scales: Vec<f32>,   // kind 1: rows entries (padded rows are 0.0)
    data_f32: Vec<f32>, // kind 0: rows×cols elements (compiler stores rows=1)
}

impl NxWeight {
    /// Kind-0 payload (biases, `LayerNorm` gamma/beta).
    pub fn f32_data(&self) -> Option<&[f32]> {
        (self.kind == KIND_F32).then_some(&self.data_f32)
    }
    /// Kind-1 payload: padded int8 matrix + per-row scales.
    pub fn int8_data(&self) -> Option<(&[i8], &[f32])> {
        (self.kind == KIND_INT8).then_some((&self.data_i8, &self.scales))
    }
}

#[derive(Clone, Copy, Debug)]
struct NxOp {
    opcode: u32,
    n_inputs: u8,
    inputs: [u32; 4],
    output: u32,
    weight_idx: u32,
    attrs: [u32; 8],
}

/// Backend offload hook — the Phase-3 NPU staging point.  Default
/// implementation declines everything (CPU fallback).
pub trait NxBackend {
    /// Try accelerated matvec on a kind-1 weight: `out[r] = sum_k
    /// w[r][k]*x[k]` for `r < orig_rows`, with int8 `w` (`rows`×`cols`
    /// padded row-major) and per-row f32 `scales`; `x` is the UNPADDED f32
    /// activation (`x.len() == k_orig`).  Return `true` if handled
    /// (accelerated), `false` → CPU fallback.
    ///
    /// `Conv2D` calls this once per output spatial position (see module doc).
    /// `out.len() == orig_rows` — padded rows must not be written.
    fn matvec_int8(
        &mut self,
        w: &[i8],
        scales: &[f32],
        rows: u32,
        cols: u32,
        orig_rows: u32,
        k_orig: u32,
        x: &[f32],
        out: &mut [f32],
    ) -> bool {
        let _ = (w, scales, rows, cols, orig_rows, k_orig, x, out);
        false
    }

    /// Batched twin of `matvec_int8` (2026-11-15, real-ViT support): `x` is
    /// `m × k_orig` row-major (one token per row), `out` is `m × orig_rows`
    /// row-major.  Return `false` to decline — the executor then recomputes
    /// ALL `m` rows on the float reference path and discards whatever was
    /// written to `out`, so one matmul never mixes numeric families.
    ///
    /// Default: offer each row to `matvec_int8`, declining the whole batch
    /// as soon as one row is declined.  A backend that must not dispatch
    /// row by row (the NPU: one submit per token) overrides this.
    // Mirrors `matvec_int8`'s flat argument list plus `m` on purpose: the
    // two hooks must stay signature-parallel for backends implementing both.
    #[allow(clippy::too_many_arguments)]
    fn gemm_int8(
        &mut self,
        w: &[i8],
        scales: &[f32],
        rows: u32,
        cols: u32,
        orig_rows: u32,
        k_orig: u32,
        m: u32,
        x: &[f32],
        out: &mut [f32],
    ) -> bool {
        let (k, n) = (k_orig as usize, orig_rows as usize);
        for t in 0..m as usize {
            let served = self.matvec_int8(
                w,
                scales,
                rows,
                cols,
                orig_rows,
                k_orig,
                &x[t * k..(t + 1) * k],
                &mut out[t * n..(t + 1) * n],
            );
            if !served {
                return false;
            }
        }
        true
    }
}

/// Always-CPU backend (default): declines every offload offer.
pub struct CpuBackend;
impl NxBackend for CpuBackend {}

/// Exact-i32 W8A8 matmul over ROW-MAJOR padded int8 weights (2026-11-15) —
/// the arithmetic the board performs, in safe scalar code.
///
/// Per token row `t`: quantise `x[t]` with `int8_sym_quant` (per-row scale
/// `a`), accumulate `acc = Σ_{k<k_orig} w[r][k]·xq[k]` in i32 (cannot
/// overflow: the parser caps K at `MAX_INT8_COLS`, |127·127·K| < 2^31),
/// then `out[t][r] = (acc as f32 * a) * scales[r]` — the dispatcher's
/// dequant op order (`dequant_int32_slice`), also what `int8_gemm.rs`
/// computes over the tiled layout.  A token's result is independent of
/// `m`, so batched == per-row exactly.
///
/// `xq` is caller-owned scratch (grown to `k_orig`).
#[allow(clippy::too_many_arguments)]
pub fn gemm_int8_rowmajor(
    w: &[i8],
    scales: &[f32],
    cols: u32,
    orig_rows: u32,
    k_orig: u32,
    m: u32,
    x: &[f32],
    xq: &mut Vec<i8>,
    out: &mut [f32],
) {
    let (cols, n, k) = (cols as usize, orig_rows as usize, k_orig as usize);
    if xq.len() < k {
        xq.resize(k, 0);
    }
    for t in 0..m as usize {
        let a_scale = int8_sym_quant::quantize_symmetric_int8(&x[t * k..(t + 1) * k], &mut xq[..k]);
        for r in 0..n {
            let row = &w[r * cols..r * cols + k];
            let mut acc = 0i32;
            for (wv, qv) in row.iter().zip(&xq[..k]) {
                acc += i32::from(*wv) * i32::from(*qv);
            }
            out[t * n + r] = (acc as f32 * a_scale) * scales[r];
        }
    }
}

/// Host twin of the board (2026-11-15): serves EVERY kind-1 matmul — single
/// vector, batched, and each `Conv2D` position — with int8 activations and
/// exact i32 accumulation.  `CpuBackend` quantises only the weights, so its
/// outputs flatter the device; quantization-quality figures must be measured
/// with this backend.  Never declines, so a run stays in one numeric family.
#[derive(Default)]
pub struct Int8CpuBackend {
    xq: Vec<i8>,
}

impl NxBackend for Int8CpuBackend {
    fn matvec_int8(
        &mut self,
        w: &[i8],
        scales: &[f32],
        _rows: u32,
        cols: u32,
        orig_rows: u32,
        k_orig: u32,
        x: &[f32],
        out: &mut [f32],
    ) -> bool {
        gemm_int8_rowmajor(w, scales, cols, orig_rows, k_orig, 1, x, &mut self.xq, out);
        true
    }

    fn gemm_int8(
        &mut self,
        w: &[i8],
        scales: &[f32],
        _rows: u32,
        cols: u32,
        orig_rows: u32,
        k_orig: u32,
        m: u32,
        x: &[f32],
        out: &mut [f32],
    ) -> bool {
        gemm_int8_rowmajor(w, scales, cols, orig_rows, k_orig, m, x, &mut self.xq, out);
        true
    }
}

/// Keeps a run in the int8 family around a backend that may decline offers
/// (final review 2026-11-15, I2).
///
/// `NxBackend`'s contract sends a declined offer to the FLOAT reference
/// path.  For the NPU backend that used to be coherent — an all-decline run
/// was simply a float run — but token-batched matmuls are now always int8,
/// so one declined M=1 matvec (no blob for that geometry, DMA pressure)
/// would mix float-activation rows into an int8 run.  This wrapper serves
/// every declined offer with `gemm_int8_rowmajor` instead: same quantiser,
/// same exact accumulation, same dequant order as the accelerated paths.
/// `int8_fallbacks()` counts them.
pub struct Int8Family<B: NxBackend> {
    inner: B,
    xq: Vec<i8>,
    int8_fallbacks: u32,
}

impl<B: NxBackend> Int8Family<B> {
    pub fn new(inner: B) -> Self {
        Self {
            inner,
            xq: Vec::new(),
            int8_fallbacks: 0,
        }
    }
    pub fn inner(&self) -> &B {
        &self.inner
    }
    /// Offers (single vectors or whole batches) the inner backend declined
    /// and this wrapper served on the int8 reference path.
    pub fn int8_fallbacks(&self) -> u32 {
        self.int8_fallbacks
    }
}

impl<B: NxBackend> NxBackend for Int8Family<B> {
    fn matvec_int8(
        &mut self,
        w: &[i8],
        scales: &[f32],
        rows: u32,
        cols: u32,
        orig_rows: u32,
        k_orig: u32,
        x: &[f32],
        out: &mut [f32],
    ) -> bool {
        if !self
            .inner
            .matvec_int8(w, scales, rows, cols, orig_rows, k_orig, x, out)
        {
            self.int8_fallbacks = self.int8_fallbacks.saturating_add(1);
            gemm_int8_rowmajor(w, scales, cols, orig_rows, k_orig, 1, x, &mut self.xq, out);
        }
        true
    }

    fn gemm_int8(
        &mut self,
        w: &[i8],
        scales: &[f32],
        rows: u32,
        cols: u32,
        orig_rows: u32,
        k_orig: u32,
        m: u32,
        x: &[f32],
        out: &mut [f32],
    ) -> bool {
        if !self
            .inner
            .gemm_int8(w, scales, rows, cols, orig_rows, k_orig, m, x, out)
        {
            self.int8_fallbacks = self.int8_fallbacks.saturating_add(1);
            gemm_int8_rowmajor(w, scales, cols, orig_rows, k_orig, m, x, &mut self.xq, out);
        }
        true
    }
}

/// Parsed, validated, ready-to-run `NXGraph` model.  Owns the decoded weights
/// and the f32 activation arena (see module doc for why).
pub struct NxModel {
    tensors: Vec<NxTensor>,
    weights: Vec<NxWeight>,
    ops: Vec<NxOp>,
    input_tensor: usize,
    output_tensor: usize,
    arena: Vec<f32>,
}

// ── LE read helpers (bounds-checked; sections are pre-validated so these ───
// ── only fail on internal logic bugs, but "no panics" means no unwraps) ────
fn rd_u32(b: &[u8], off: usize) -> Result<u32, NxError> {
    let s = b.get(off..off + 4).ok_or(NxError::Truncated)?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn rd_u64(b: &[u8], off: usize) -> Result<u64, NxError> {
    let s = b.get(off..off + 8).ok_or(NxError::Truncated)?;
    Ok(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

/// Decode one LE f32 from a 4-byte chunk (`chunks_exact(4)` item).
fn le_f32(s: &[u8]) -> f32 {
    f32::from_le_bytes([s[0], s[1], s[2], s[3]])
}

fn numel(dims: &[u32]) -> Result<usize, NxError> {
    let mut n: usize = 1;
    for &d in dims {
        n = n.checked_mul(d as usize).ok_or(NxError::Budget)?;
    }
    Ok(n)
}

impl NxModel {
    /// Parse and fully validate an `NXGraph` v1 blob.  On success the model is
    /// executable with zero further validation failures reachable from
    /// well-formed compiler output; on failure nothing is allocated that the
    /// caller must clean up.
    ///
    /// Arena spans are assigned with liveness reuse (2026-11-15): a tensor
    /// only holds memory from the op that writes it to the last op that
    /// reads it, so `MAX_ARENA_F32` bounds the PEAK, not the sum of every
    /// tensor.  A 12-block `ViT` has hundreds of token-matrix tensors but
    /// only a handful alive at once.
    pub fn parse(bytes: &[u8]) -> Result<NxModel, NxError> {
        Self::parse_inner(bytes, true)
    }

    /// `parse` with one private span per tensor (the pre-2026-11-15 layout).
    /// Reference for the reuse planner — host tests assert both layouts give
    /// bit-identical outputs.
    pub fn parse_no_reuse(bytes: &[u8]) -> Result<NxModel, NxError> {
        Self::parse_inner(bytes, false)
    }

    /// f32 elements actually allocated for the activation arena.
    pub fn arena_len(&self) -> usize {
        self.arena.len()
    }

    fn parse_inner(bytes: &[u8], reuse: bool) -> Result<NxModel, NxError> {
        if bytes.len() < 64 {
            return Err(NxError::Truncated);
        }
        if bytes[0..4] != MAGIC {
            return Err(NxError::BadMagic);
        }
        let version = rd_u32(bytes, 4)?;
        if version != VERSION {
            return Err(NxError::UnsupportedVersion(version));
        }
        let n_tensors = rd_u32(bytes, 8)? as usize;
        let n_weights = rd_u32(bytes, 12)? as usize;
        let n_ops = rd_u32(bytes, 16)? as usize;
        let input_tensor = rd_u32(bytes, 20)?;
        let output_tensor = rd_u32(bytes, 24)?;
        // flags (28) and reserved (32..64): spec says zero; tolerate rather
        // than reject — forward-compatible with later flag allocations.
        if n_tensors > MAX_TENSORS || n_weights > MAX_WEIGHTS || n_ops > MAX_OPS {
            return Err(NxError::Budget);
        }
        let rec_bytes = 64usize
            .checked_add(32usize.checked_mul(n_tensors).ok_or(NxError::Budget)?)
            .and_then(|v| v.checked_add(48usize.checked_mul(n_weights)?))
            .and_then(|v| v.checked_add(64usize.checked_mul(n_ops)?))
            .ok_or(NxError::Budget)?;
        let wdata = bytes.get(rec_bytes..).ok_or(NxError::Truncated)?;

        let mut tensors = parse_tensors(bytes, n_tensors)?;
        let weights = parse_weights(bytes, n_weights, wdata)?;
        if input_tensor as usize >= n_tensors || output_tensor as usize >= n_tensors {
            return Err(NxError::BadTensorId);
        }
        let ops = parse_ops(bytes, n_ops, &tensors, &weights)?;
        let arena_len = if reuse {
            plan_arena(
                &mut tensors,
                &ops,
                input_tensor as usize,
                output_tensor as usize,
            )?
        } else {
            tensors.iter().try_fold(0usize, |acc, t| {
                acc.checked_add(t.len).ok_or(NxError::Budget)
            })?
        };
        if arena_len > MAX_ARENA_F32 {
            return Err(NxError::Budget);
        }

        Ok(NxModel {
            tensors,
            weights,
            ops,
            input_tensor: input_tensor as usize,
            output_tensor: output_tensor as usize,
            arena: alloc::vec![0.0f32; arena_len],
        })
    }

    pub fn tensor_count(&self) -> u32 {
        self.tensors.len() as u32
    }
    pub fn weight_count(&self) -> u32 {
        self.weights.len() as u32
    }
    pub fn op_count(&self) -> u32 {
        self.ops.len() as u32
    }
    /// Element count of the graph input tensor (what `run` expects).
    pub fn input_numel(&self) -> usize {
        self.tensors[self.input_tensor].len
    }
    /// Element count of the graph output tensor (what `run` returns).
    pub fn output_numel(&self) -> usize {
        self.tensors[self.output_tensor].len
    }
    /// Stored dims and rank of the graph input tensor (2026-12-09, the
    /// detection service reads the model's input geometry from it).
    pub fn input_shape(&self) -> ([u32; 4], u8) {
        let t = &self.tensors[self.input_tensor];
        (t.dims, t.rank)
    }
    /// Stored dims and rank of the graph output tensor.
    pub fn output_shape(&self) -> ([u32; 4], u8) {
        let t = &self.tensors[self.output_tensor];
        (t.dims, t.rank)
    }
    /// Stored dims of a tensor (entries past the rank are 1), if the id exists.
    pub fn tensor_dims(&self, id: u32) -> Option<&[u32; 4]> {
        self.tensors.get(id as usize).map(|t| &t.dims)
    }
    /// Rank of a tensor, if the id exists.
    pub fn tensor_rank(&self, id: u32) -> Option<u8> {
        self.tensors.get(id as usize).map(|t| t.rank)
    }

    /// Padded `(rows, cols)` of every MatMul/Conv2D weight, in op order —
    /// diagnostics twin of the compiler's `<model>.geometries.json`.
    pub fn matmul_geometries(&self) -> Vec<(u32, u32)> {
        self.ops
            .iter()
            .filter(|o| o.opcode == OP_MATMUL || o.opcode == OP_CONV2D)
            .filter_map(|o| self.weights.get(o.weight_idx as usize))
            .map(|w| (w.rows, w.cols))
            .collect()
    }

    /// Run the graph.  `input` must be exactly `input_numel()` f32; returns
    /// the output tensor slice (`output_numel()` elements), borrowed from
    /// the internal arena — the next `run` overwrites it.
    pub fn run(&mut self, input: &[f32], backend: &mut dyn NxBackend) -> Result<&[f32], NxError> {
        let in_t = &self.tensors[self.input_tensor];
        if input.len() != in_t.len {
            return Err(NxError::BadInput);
        }
        self.arena[in_t.offset..in_t.offset + in_t.len].copy_from_slice(input);

        // Scratch for every op whose output element reads more than its own
        // input index (matvec/conv/pool/transpose/concat/reshape); sized per
        // op and reused.  Elementwise ops write the arena directly — their
        // per-index read-before-write order is alias-safe even for a
        // hand-crafted file that aliases input/output ids.
        let mut scratch: Vec<f32> = Vec::new();
        let mut col_scratch: Vec<f32> = Vec::new(); // Conv2D im2col matrix
        for oi in 0..self.ops.len() {
            let op = self.ops[oi]; // Copy — releases the &self.ops borrow.
            exec_op(
                &op,
                &self.tensors,
                &self.weights,
                &mut self.arena,
                backend,
                &mut scratch,
                &mut col_scratch,
            )?;
        }

        let out_t = &self.tensors[self.output_tensor];
        Ok(&self.arena[out_t.offset..out_t.offset + out_t.len])
    }
}

fn parse_tensors(bytes: &[u8], n: usize) -> Result<Vec<NxTensor>, NxError> {
    let mut tensors = Vec::with_capacity(n);
    let mut offset = 0usize;
    for i in 0..n {
        let base = 64 + 32 * i;
        let rank = rd_u32(bytes, base)?;
        if !(1..=4).contains(&rank) {
            return Err(NxError::BadShape);
        }
        let mut dims = [1u32; 4];
        for (d, item) in dims.iter_mut().enumerate() {
            let v = rd_u32(bytes, base + 4 + 4 * d)?;
            if d < rank as usize {
                if v == 0 {
                    return Err(NxError::BadShape);
                }
                (*item) = v;
            }
            // Past-rank entries: spec pads with 1; normalize to 1 and
            // tolerate whatever was stored.
        }
        let len = numel(&dims[..rank as usize])?;
        if len > MAX_ARENA_F32 {
            return Err(NxError::Budget);
        }
        // Sequential (no-reuse) offsets; `plan_arena` may reassign them.
        // The arena cap is checked by the caller on the final layout —
        // per-tensor `len` is already capped above, so `offset` cannot
        // overflow before MAX_TENSORS (4096 × 8M) is exhausted.
        offset = offset.checked_add(len).ok_or(NxError::Budget)?;
        let flags = rd_u32(bytes, base + 20)?;
        tensors.push(NxTensor {
            dims,
            rank: rank as u8,
            is_input: flags & 1 != 0,
            len,
            offset: offset - len,
        });
    }
    Ok(tensors)
}

/// Liveness-based arena layout (2026-11-15).  Returns the arena length.
///
/// A tensor is live from the first op that writes it to the last op that
/// reads or writes it.  Live for the WHOLE run, in their own spans: the
/// graph input, the graph output from its first write, any tensor no op
/// writes, and any tensor a hand-crafted file reads before it is written
/// (it reads the zero-initialised span, as it always did).
///
/// An op's output is placed BEFORE that op's dead inputs are released, so
/// an output span never overlaps any input of the same op — required by the
/// ops that read beyond their own output index (matmul, conv, pool,
/// transpose, concat) even though they stage through scratch, and by
/// elementwise ops whose alias-safety argument assumes identical spans, not
/// partially overlapping ones.
///
/// First-fit over an offset-sorted free list with coalescing; purely a
/// function of the op list, so the layout is deterministic.
fn plan_arena(
    tensors: &mut [NxTensor],
    ops: &[NxOp],
    input_tensor: usize,
    output_tensor: usize,
) -> Result<usize, NxError> {
    const NEVER: usize = usize::MAX;
    let n = tensors.len();
    let mut first_write = alloc::vec![NEVER; n];
    let mut first_read = alloc::vec![NEVER; n];
    let mut last_use = alloc::vec![0usize; n];
    for (i, op) in ops.iter().enumerate() {
        for &id in &op.inputs[..op.n_inputs as usize] {
            let id = id as usize;
            if first_read[id] == NEVER {
                first_read[id] = i;
            }
            last_use[id] = i;
        }
        let o = op.output as usize;
        if first_write[o] == NEVER {
            first_write[o] = i;
        }
        last_use[o] = i;
    }
    let pinned = |t: usize| -> bool {
        t == input_tensor || first_write[t] == NEVER || first_read[t] < first_write[t]
    };

    let mut free: Vec<(usize, usize)> = Vec::new(); // (offset, len), by offset
    let mut end = 0usize;
    let mut placed = alloc::vec![false; n];
    let mut place = |len: usize, free: &mut Vec<(usize, usize)>| -> Result<usize, NxError> {
        if let Some(i) = free.iter().position(|&(_, l)| l >= len) {
            let (off, l) = free[i];
            if l == len {
                free.remove(i);
            } else {
                free[i] = (off + len, l - len);
            }
            return Ok(off);
        }
        // Grow the arena; a trailing free block is extended, not wasted.
        let off = match free.last() {
            Some(&(o, l)) if o + l == end => {
                free.pop();
                o
            }
            _ => end,
        };
        end = off.checked_add(len).ok_or(NxError::Budget)?;
        Ok(off)
    };

    for t in 0..n {
        if pinned(t) {
            tensors[t].offset = place(tensors[t].len, &mut free)?;
            placed[t] = true;
        }
    }
    for (i, op) in ops.iter().enumerate() {
        let o = op.output as usize;
        if !placed[o] {
            tensors[o].offset = place(tensors[o].len, &mut free)?;
            placed[o] = true;
        }
        let mut release = |t: usize, free: &mut Vec<(usize, usize)>| {
            if pinned(t) || t == output_tensor || last_use[t] != i || !placed[t] {
                return;
            }
            placed[t] = false; // guards a tensor listed twice in one op
            let (off, len) = (tensors[t].offset, tensors[t].len);
            let at = free.partition_point(|&(o2, _)| o2 < off);
            free.insert(at, (off, len));
            if at + 1 < free.len() && free[at].0 + free[at].1 == free[at + 1].0 {
                free[at].1 += free[at + 1].1;
                free.remove(at + 1);
            }
            if at > 0 && free[at - 1].0 + free[at - 1].1 == free[at].0 {
                free[at - 1].1 += free[at].1;
                free.remove(at);
            }
        };
        for &id in &op.inputs[..op.n_inputs as usize] {
            release(id as usize, &mut free);
        }
        release(o, &mut free);
    }
    Ok(end)
}

fn parse_weights(bytes: &[u8], n: usize, wdata: &[u8]) -> Result<Vec<NxWeight>, NxError> {
    let mut weights = Vec::with_capacity(n);
    let tsec = 64 + 32 * (rd_u32(bytes, 8)? as usize); // tensor-record region
    for i in 0..n {
        let base = tsec + 48 * i;
        let kind = rd_u32(bytes, base)?;
        let rows = rd_u32(bytes, base + 4)?;
        let cols = rd_u32(bytes, base + 8)?;
        let orig_rows = rd_u32(bytes, base + 12)?;
        let data_off = rd_u64(bytes, base + 16)?;
        let data_len = rd_u64(bytes, base + 24)?;
        let scales_off = rd_u64(bytes, base + 32)?;
        let scales_len = rd_u64(bytes, base + 40)?;
        if rows == 0 || cols == 0 {
            return Err(NxError::BadWeight);
        }
        // Ranges are u64-checked against the weight-data section; offsets
        // are absolute within it and need not be contiguous — the writer
        // 4-aligns each entry, so gaps (padding bytes) are legal.
        let range_ok = |off: u64, len: u64| -> bool {
            off.checked_add(len)
                .is_some_and(|end| end <= wdata.len() as u64)
        };
        let (data_i8, scales, data_f32) = match kind {
            KIND_F32 => {
                let elems = u64::from(rows)
                    .checked_mul(u64::from(cols))
                    .ok_or(NxError::BadWeight)?;
                if data_len != elems * 4 || !range_ok(data_off, data_len) {
                    return Err(NxError::BadWeight);
                }
                let raw = wdata
                    .get(data_off as usize..(data_off + data_len) as usize)
                    .ok_or(NxError::BadWeight)?;
                let v: Vec<f32> = raw.chunks_exact(4).map(le_f32).collect();
                (Vec::new(), Vec::new(), v)
            }
            KIND_INT8 => {
                let elems = u64::from(rows)
                    .checked_mul(u64::from(cols))
                    .ok_or(NxError::BadWeight)?;
                let orig = if orig_rows == 0 { rows } else { orig_rows };
                if orig > rows || cols > MAX_INT8_COLS {
                    return Err(NxError::BadWeight);
                }
                if data_len != elems
                    || scales_len != u64::from(rows) * 4
                    || !range_ok(data_off, data_len)
                    || !range_ok(scales_off, scales_len)
                {
                    return Err(NxError::BadWeight);
                }
                let draw = wdata
                    .get(data_off as usize..(data_off + data_len) as usize)
                    .ok_or(NxError::BadWeight)?;
                let sraw = wdata
                    .get(scales_off as usize..(scales_off + scales_len) as usize)
                    .ok_or(NxError::BadWeight)?;
                // `u8 as i8` is the safe bit-reinterpret cast — no unsafe
                // slice punning anywhere in this module.
                let d: Vec<i8> = draw.iter().map(|&b| b as i8).collect();
                let s: Vec<f32> = sraw.chunks_exact(4).map(le_f32).collect();
                (d, s, Vec::new())
            }
            // Spec reserves kind 2 (f16 raw); the v1 executor has no f16
            // path and the compiler never emits it — fail loud rather than
            // silently mis-read the payload.
            _ => return Err(NxError::BadWeight),
        };
        weights.push(NxWeight {
            kind,
            rows,
            cols,
            orig_rows: if kind == KIND_INT8 && orig_rows != 0 {
                orig_rows
            } else {
                rows
            },
            data_i8,
            scales,
            data_f32,
        });
    }
    Ok(weights)
}

fn parse_ops(
    bytes: &[u8],
    n: usize,
    tensors: &[NxTensor],
    weights: &[NxWeight],
) -> Result<Vec<NxOp>, NxError> {
    let tsec = 64 + 32 * (rd_u32(bytes, 8)? as usize);
    let wsec = tsec + 48 * (rd_u32(bytes, 12)? as usize);
    let mut ops = Vec::with_capacity(n);
    for i in 0..n {
        let base = wsec + 64 * i;
        let opcode = rd_u32(bytes, base)?;
        let n_inputs = rd_u32(bytes, base + 4)?;
        if !(OP_MATMUL..=OP_RESIZE_NEAREST).contains(&opcode) {
            return Err(NxError::BadOp);
        }
        if n_inputs > 4 {
            return Err(NxError::BadOp);
        }
        let mut inputs = [0u32; 4];
        for (j, slot) in inputs.iter_mut().enumerate() {
            *slot = rd_u32(bytes, base + 8 + 4 * j)?;
        }
        let output = rd_u32(bytes, base + 24)?;
        let weight_idx = rd_u32(bytes, base + 28)?;
        let mut attrs = [0u32; 8];
        for (j, slot) in attrs.iter_mut().enumerate() {
            *slot = rd_u32(bytes, base + 32 + 4 * j)?;
        }
        let op = NxOp {
            opcode,
            n_inputs: n_inputs as u8,
            inputs,
            output,
            weight_idx,
            attrs,
        };
        validate_op(&op, tensors, weights)?;
        ops.push(op);
    }
    Ok(ops)
}

/// Cross-check one op against the tensor/weight tables.  Everything the
/// executor relies on for slice safety is established HERE, at load time —
/// `exec_op` can then index without re-validating the graph structure.
fn validate_op(op: &NxOp, tensors: &[NxTensor], weights: &[NxWeight]) -> Result<(), NxError> {
    let want_arity: u32 = match op.opcode {
        OP_ADD | OP_MUL | OP_SUB | OP_DIV | OP_MATMUL_DYN => 2,
        OP_CONST => 0,
        // CONCAT takes the wildcard's lower bound (1); its full 1..=4 range is
        // checked below.
        _ => 1,
    };
    let arity_ok = if op.opcode == OP_CONCAT {
        (1..=4).contains(&op.n_inputs)
    } else {
        u32::from(op.n_inputs) == want_arity
    };
    if !arity_ok {
        return Err(NxError::BadOp);
    }
    for &id in &op.inputs[..op.n_inputs as usize] {
        if id as usize >= tensors.len() {
            return Err(NxError::BadTensorId);
        }
    }
    if op.output as usize >= tensors.len() {
        return Err(NxError::BadTensorId);
    }
    let inp = |j: usize| -> &NxTensor { &tensors[op.inputs[j] as usize] };
    let out = &tensors[op.output as usize];
    let weight = |idx: u32| -> Result<&NxWeight, NxError> {
        weights.get(idx as usize).ok_or(NxError::BadWeight)
    };

    match op.opcode {
        OP_MATMUL => {
            let w = weight(op.weight_idx)?;
            if w.kind != KIND_INT8 {
                return Err(NxError::BadWeight);
            }
            // K before host padding = activation length; padded cols beyond
            // it are zeros by the compiler's padding contract.
            let x = inp(0);
            let (k, m) = matmul_k_m(x);
            if m == 1 {
                // Original single-vector contract, unchanged.
                if x.len > w.cols as usize || out.len != w.orig_rows as usize {
                    return Err(NxError::BadShape);
                }
            } else {
                // Batched (2026-11-15): every leading index is one token
                // row.  Output = input dims with K -> N, checked dim by dim
                // so a mis-shaped file can never scatter rows.
                let r = x.rank as usize;
                if k > w.cols as usize
                    || out.rank != x.rank
                    || out.dims[..r - 1] != x.dims[..r - 1]
                    || out.dims[r - 1] != w.orig_rows
                {
                    return Err(NxError::BadShape);
                }
            }
            check_bias(op.attrs[0], w.orig_rows as usize, weights)?;
        }
        OP_CONV2D => {
            let w = weight(op.weight_idx)?;
            if w.kind != KIND_INT8 {
                return Err(NxError::BadWeight);
            }
            let x = inp(0);
            if x.rank != 4 || x.dims[0] != 1 {
                // M=1 single-image contract (compiler enforces the same).
                return Err(NxError::BadShape);
            }
            let (sh, sw, ph, pw) = (op.attrs[0], op.attrs[1], op.attrs[2], op.attrs[3]);
            let (k_h, k_w, groups) = (op.attrs[5], op.attrs[6], op.attrs[7]);
            if groups != 1 {
                // Depthwise is a compiler error too; never lower it wrong.
                return Err(NxError::BadOp);
            }
            if k_h == 0 || k_w == 0 {
                return Err(NxError::BadOp);
            }
            let k_orig = numel(&[x.dims[1], k_h, k_w])?;
            if k_orig > w.cols as usize {
                return Err(NxError::BadShape);
            }
            let (out_h, out_w) =
                conv_im2col::out_dims_2d(x.dims[2], x.dims[3], k_h, k_w, sh, sw, ph, pw)
                    .ok_or(NxError::BadShape)?;
            let want = numel(&[w.orig_rows, out_h, out_w])?;
            if out.len != want {
                return Err(NxError::BadShape);
            }
            check_bias(op.attrs[4], w.orig_rows as usize, weights)?;
        }
        OP_LAYERNORM => {
            let g = weight(op.weight_idx)?;
            if g.kind != KIND_F32 {
                return Err(NxError::BadWeight);
            }
            let width = inp(0).dims[inp(0).rank as usize - 1] as usize;
            if g.data_f32.len() != width {
                return Err(NxError::BadWeight);
            }
            if op.attrs[0] != NO_WEIGHT {
                let b = weight(op.attrs[0])?;
                if b.kind != KIND_F32 || b.data_f32.len() != width {
                    return Err(NxError::BadWeight);
                }
            }
            if out.len != inp(0).len {
                return Err(NxError::BadShape);
            }
        }
        OP_SOFTMAX => {
            // Compiler normalizes the axis to a non-negative last-axis index.
            if op.attrs[0] != u32::from(inp(0).rank) - 1 {
                return Err(NxError::BadOp);
            }
            if out.len != inp(0).len {
                return Err(NxError::BadShape);
            }
        }
        OP_GELU | OP_GELU_ERF | OP_SILU | OP_RELU | OP_SIGMOID | OP_TANH | OP_RESHAPE => {
            if out.len != inp(0).len {
                return Err(NxError::BadShape);
            }
        }
        OP_MATMUL_DYN => {
            if op.weight_idx != NO_WEIGHT {
                return Err(NxError::BadOp);
            }
            let (a, b) = (inp(0), inp(1));
            let r = a.rank as usize;
            if r < 2
                || b.rank != a.rank
                || out.rank != a.rank
                || a.dims[..r - 2] != b.dims[..r - 2]
                || a.dims[..r - 2] != out.dims[..r - 2]
                || a.dims[r - 1] != b.dims[r - 2]
                || out.dims[r - 2] != a.dims[r - 2]
                || out.dims[r - 1] != b.dims[r - 1]
            {
                return Err(NxError::BadShape);
            }
        }
        OP_CONST => {
            let w = weight(op.weight_idx)?;
            if w.kind != KIND_F32 {
                return Err(NxError::BadWeight);
            }
            if w.data_f32.len() != out.len {
                return Err(NxError::BadShape);
            }
        }
        OP_CLIP => {
            let (lo, hi) = (f32::from_bits(op.attrs[0]), f32::from_bits(op.attrs[1]));
            // NaN bounds or lo > hi would make `clamp` panic / be meaningless.
            if lo.is_nan() || hi.is_nan() || lo > hi || out.len != inp(0).len {
                return Err(NxError::BadOp);
            }
        }
        OP_SLICE => {
            let x = inp(0);
            let r = x.rank as usize;
            let (axis, start, end, step) =
                (op.attrs[0] as usize, op.attrs[1], op.attrs[2], op.attrs[3]);
            if axis >= r || step == 0 || start >= end || end > x.dims[axis] {
                return Err(NxError::BadOp);
            }
            let want_axis = (end - start).div_ceil(step);
            if out.rank != x.rank {
                return Err(NxError::BadShape);
            }
            for d in 0..r {
                let want = if d == axis { want_axis } else { x.dims[d] };
                if out.dims[d] != want {
                    return Err(NxError::BadShape);
                }
            }
        }
        OP_PAD => {
            let x = inp(0);
            let r = x.rank as usize;
            // Slots past the tensor rank must be zero (no hidden padding).
            for d in r..4 {
                if op.attrs[d] != 0 || op.attrs[4 + d] != 0 {
                    return Err(NxError::BadOp);
                }
            }
            if out.rank != x.rank {
                return Err(NxError::BadShape);
            }
            for d in 0..r {
                let want = x.dims[d]
                    .checked_add(op.attrs[d])
                    .and_then(|v| v.checked_add(op.attrs[4 + d]))
                    .ok_or(NxError::Budget)?;
                if out.dims[d] != want {
                    return Err(NxError::BadShape);
                }
            }
        }
        OP_DWCONV2D => {
            let w = weight(op.weight_idx)?;
            if w.kind != KIND_F32 {
                return Err(NxError::BadWeight);
            }
            let x = inp(0);
            if x.rank != 4 || x.dims[0] != 1 {
                return Err(NxError::BadShape);
            }
            let c = x.dims[1];
            let (sh, sw, ph, pw) = (op.attrs[0], op.attrs[1], op.attrs[2], op.attrs[3]);
            let (k_h, k_w, groups) = (op.attrs[5], op.attrs[6], op.attrs[7]);
            if k_h == 0 || k_w == 0 || groups != c {
                return Err(NxError::BadOp);
            }
            if w.data_f32.len() != numel(&[c, k_h, k_w])? {
                return Err(NxError::BadWeight);
            }
            let (out_h, out_w) =
                conv_im2col::out_dims_2d(x.dims[2], x.dims[3], k_h, k_w, sh, sw, ph, pw)
                    .ok_or(NxError::BadShape)?;
            if out.len != numel(&[c, out_h, out_w])? {
                return Err(NxError::BadShape);
            }
            check_bias(op.attrs[4], c as usize, weights)?;
        }
        OP_AVGPOOL | OP_MAXPOOL => {
            let x = inp(0);
            if x.rank != 4 {
                return Err(NxError::BadShape);
            }
            let (k_h, k_w, sh, sw) = (op.attrs[0], op.attrs[1], op.attrs[2], op.attrs[3]);
            if k_h == 0 || k_w == 0 || sh == 0 || sw == 0 {
                return Err(NxError::BadOp);
            }
            let (out_h, out_w) =
                conv_im2col::out_dims_2d(x.dims[2], x.dims[3], k_h, k_w, sh, sw, 0, 0)
                    .ok_or(NxError::BadShape)?;
            if out.len != numel(&[x.dims[0], x.dims[1], out_h, out_w])? {
                return Err(NxError::BadShape);
            }
        }
        OP_RESIZE_BILINEAR => {
            if op.weight_idx != NO_WEIGHT || op.attrs[0] > 1 {
                return Err(NxError::BadOp);
            }
            let x = inp(0);
            let r = x.rank as usize;
            if r < 2 || out.rank != x.rank || out.dims[..r - 2] != x.dims[..r - 2] {
                return Err(NxError::BadShape);
            }
        }
        OP_RESIZE_NEAREST => {
            if op.weight_idx != NO_WEIGHT || op.attrs[0] != 0 {
                return Err(NxError::BadOp);
            }
            let x = inp(0);
            let r = x.rank as usize;
            if r < 2 || out.rank != x.rank || out.dims[..r - 2] != x.dims[..r - 2] {
                return Err(NxError::BadShape);
            }
        }
        OP_CONV_TRANSPOSE2D => {
            let w = weight(op.weight_idx)?;
            if w.kind != KIND_INT8 {
                return Err(NxError::BadWeight);
            }
            let (kh, kw) = (op.attrs[0], op.attrs[1]);
            if kh == 0 || kw == 0 {
                return Err(NxError::BadOp);
            }
            let x = inp(0);
            if x.rank != 4 || x.dims[0] != 1 || out.rank != 4 || out.dims[0] != 1 {
                return Err(NxError::BadShape);
            }
            let (cin, h, wd) = (x.dims[1], x.dims[2], x.dims[3]);
            let cout = out.dims[1];
            let rows = cout.checked_mul(kh).and_then(|v| v.checked_mul(kw));
            let oh = h.checked_mul(kh);
            let ow = wd.checked_mul(kw);
            if cin > w.cols
                || rows != Some(w.orig_rows)
                || oh != Some(out.dims[2])
                || ow != Some(out.dims[3])
            {
                return Err(NxError::BadShape);
            }
            check_bias(op.attrs[2], cout as usize, weights)?;
        }
        OP_TRANSPOSE => {
            let r = inp(0).rank as usize;
            let mut seen = [false; 4];
            for &p in &op.attrs[..r] {
                if p as usize >= r || seen[p as usize] {
                    return Err(NxError::BadOp);
                }
                seen[p as usize] = true;
            }
            for i in 0..r {
                if out.dims[i] != inp(0).dims[op.attrs[i] as usize] {
                    return Err(NxError::BadShape);
                }
            }
        }
        OP_ADD | OP_MUL | OP_SUB | OP_DIV => {
            // Broadcast resolution happens at exec (same-shape / scalar /
            // last-dim vector); the only parse-time invariant is that the
            // output is at least as large as each operand.
            if out.len < inp(0).len || out.len < inp(1).len {
                return Err(NxError::BadShape);
            }
        }
        OP_CONCAT => {
            let r = inp(0).rank as usize;
            let axis = op.attrs[0] as usize;
            if axis >= r {
                return Err(NxError::BadOp);
            }
            let mut axis_sum = 0u32;
            for j in 0..op.n_inputs as usize {
                let t = inp(j);
                if t.rank as usize != r {
                    return Err(NxError::BadShape);
                }
                for d in 0..r {
                    if d != axis && t.dims[d] != inp(0).dims[d] {
                        return Err(NxError::BadShape);
                    }
                }
                axis_sum = axis_sum.checked_add(t.dims[axis]).ok_or(NxError::Budget)?;
            }
            for d in 0..r {
                let want = if d == axis { axis_sum } else { inp(0).dims[d] };
                if out.dims[d] != want {
                    return Err(NxError::BadShape);
                }
            }
        }
        _ => return Err(NxError::BadOp),
    }
    Ok(())
}

/// Bias weights are kind-0 f32 with exactly `orig_rows` entries — the
/// compiler broadcasts shorter ONNX biases to N at compile time, so the
/// runtime never re-broadcasts.
fn check_bias(idx: u32, orig_rows: usize, weights: &[NxWeight]) -> Result<(), NxError> {
    if idx == NO_WEIGHT {
        return Ok(());
    }
    let b = weights.get(idx as usize).ok_or(NxError::BadWeight)?;
    if b.kind != KIND_F32 || b.data_f32.len() != orig_rows {
        return Err(NxError::BadWeight);
    }
    Ok(())
}

// ── Executor ────────────────────────────────────────────────────────────────

fn span<'a>(arena: &'a [f32], t: &NxTensor) -> &'a [f32] {
    &arena[t.offset..t.offset + t.len]
}

fn ensure(scratch: &mut Vec<f32>, n: usize) {
    scratch.clear();
    scratch.resize(n, 0.0);
}

/// CPU dequant matvec — the reference semantics the backend hook must
/// match: `out[r] = Σ_{k<k_orig} (w[r][k] as f32 * scales[r]) * x[k]`.
/// Padded cols beyond `k_orig` are zeros by contract and contribute
/// nothing, so the loop stops at `k_orig`.
fn cpu_matvec_int8(
    w: &[i8],
    scales: &[f32],
    cols: usize,
    orig_rows: usize,
    k_orig: usize,
    x: &[f32],
    out: &mut [f32],
) {
    for r in 0..orig_rows {
        let row = &w[r * cols..r * cols + k_orig];
        let s = scales[r];
        let mut acc = 0.0f32;
        for k in 0..k_orig {
            acc += f32::from(row[k]) * s * x[k];
        }
        out[r] = acc;
    }
}

/// Offer one kind-1 matvec to the backend, CPU-fallback on decline.
fn run_matvec(w: &NxWeight, x: &[f32], out: &mut [f32], backend: &mut dyn NxBackend) {
    let orig = w.orig_rows as usize;
    let cols = w.cols as usize;
    let served = backend.matvec_int8(
        &w.data_i8,
        &w.scales,
        w.rows,
        w.cols,
        w.orig_rows,
        x.len() as u32,
        x,
        &mut out[..orig],
    );
    if !served {
        cpu_matvec_int8(&w.data_i8, &w.scales, cols, orig, x.len(), x, out);
    }
}

/// `(K, M)` of a `MatMul` activation: K is the last dim, M the product of the
/// leading dims.  M == 1 is the original single-vector case, where the whole
/// span is one vector of `len` elements.
fn matmul_k_m(x: &NxTensor) -> (usize, usize) {
    let k = x.dims[x.rank as usize - 1] as usize;
    (k, x.len / k)
}

/// Offer one batched kind-1 matmul to the backend; on decline every row is
/// recomputed on the float reference path (see `NxBackend::gemm_int8`).
fn run_gemm(w: &NxWeight, m: usize, x: &[f32], out: &mut [f32], backend: &mut dyn NxBackend) {
    let orig = w.orig_rows as usize;
    let cols = w.cols as usize;
    let k = x.len() / m;
    let served = backend.gemm_int8(
        &w.data_i8,
        &w.scales,
        w.rows,
        w.cols,
        w.orig_rows,
        k as u32,
        m as u32,
        x,
        &mut out[..m * orig],
    );
    if !served {
        for t in 0..m {
            cpu_matvec_int8(
                &w.data_i8,
                &w.scales,
                cols,
                orig,
                k,
                &x[t * k..(t + 1) * k],
                &mut out[t * orig..(t + 1) * orig],
            );
        }
    }
}

// Scalar activation formulas — source of truth: kernel::llm_numerics via
// cgraph.rs (kept local so this module stays host-mountable).
fn gelu_scalar(x: f32) -> f32 {
    const C: f32 = 0.797_884_6_f32; // sqrt(2/π)
    let x3 = x * x * x;
    0.5 * x * (1.0 + libm::tanhf(C * (x + 0.044_715 * x3)))
}

/// Exact GELU, `0.5·x·(1 + erf(x/√2))` — what timm/DINOv2 `ViTs` are trained
/// with.  The tanh form above drifts ~1e-3 from it, which compounds over
/// dozens of blocks.
fn gelu_erf_scalar(x: f32) -> f32 {
    const INV_SQRT2: f32 = core::f32::consts::FRAC_1_SQRT_2;
    0.5 * x * (1.0 + libm::erff(x * INV_SQRT2))
}

fn silu_scalar(x: f32) -> f32 {
    x / (1.0 + libm::expf(-x))
}

#[allow(clippy::too_many_arguments)]
fn exec_op(
    op: &NxOp,
    tensors: &[NxTensor],
    weights: &[NxWeight],
    arena: &mut [f32],
    backend: &mut dyn NxBackend,
    scratch: &mut Vec<f32>,
    col_scratch: &mut Vec<f32>,
) -> Result<(), NxError> {
    let inp = |j: usize| -> &NxTensor { &tensors[op.inputs[j] as usize] };
    let out_t = &tensors[op.output as usize];
    let (oo, ol) = (out_t.offset, out_t.len);

    match op.opcode {
        OP_MATMUL => {
            let w = &weights[op.weight_idx as usize];
            ensure(scratch, ol);
            let (_, m) = matmul_k_m(inp(0));
            if m == 1 {
                run_matvec(w, span(arena, inp(0)), scratch, backend);
            } else {
                run_gemm(w, m, span(arena, inp(0)), scratch, backend);
            }
            if op.attrs[0] != NO_WEIGHT {
                let bias = &weights[op.attrs[0] as usize].data_f32;
                let n = bias.len();
                for r in 0..ol {
                    scratch[r] += bias[r % n];
                }
            }
            arena[oo..oo + ol].copy_from_slice(&scratch[..ol]);
        }
        OP_CONV2D => {
            let w = &weights[op.weight_idx as usize];
            let x_t = inp(0);
            let (c_in, h, wd) = (x_t.dims[1], x_t.dims[2], x_t.dims[3]);
            let (sh, sw, ph, pw) = (op.attrs[0], op.attrs[1], op.attrs[2], op.attrs[3]);
            let (k_h, k_w) = (op.attrs[5], op.attrs[6]);
            let cols =
                conv_im2col::im2col(span(arena, inp(0)), c_in, h, wd, k_h, k_w, sh, sw, ph, pw);
            let (out_h, out_w) = conv_im2col::out_dims_2d(h, wd, k_h, k_w, sh, sw, ph, pw)
                .ok_or(NxError::BadShape)?;
            let nsp = (out_h * out_w) as usize;
            let k_orig = (c_in * k_h * k_w) as usize;
            let orig = w.orig_rows as usize;
            ensure(col_scratch, orig * nsp);
            // One backend offer per output spatial position (v1 simplicity —
            // see module doc for the Phase-3 batching note).
            ensure(scratch, orig);
            for s in 0..nsp {
                let patch = &cols[s * k_orig..(s + 1) * k_orig];
                run_matvec(w, patch, scratch, backend);
                for r in 0..orig {
                    col_scratch[r * nsp + s] = scratch[r];
                }
            }
            if op.attrs[4] != NO_WEIGHT {
                let bias = &weights[op.attrs[4] as usize].data_f32;
                for r in 0..orig {
                    for s in 0..nsp {
                        col_scratch[r * nsp + s] += bias[r];
                    }
                }
            }
            arena[oo..oo + ol].copy_from_slice(&col_scratch[..ol]);
        }
        OP_ADD | OP_MUL | OP_SUB | OP_DIV => {
            let a_t = inp(0);
            let b_t = inp(1);
            let (ao, bo) = (a_t.offset, b_t.offset);
            let last = a_t.dims[a_t.rank as usize - 1] as usize;
            let blast = b_t.dims[b_t.rank as usize - 1] as usize;
            // Broadcast cases — exactly what the compiler can emit given its
            // np.broadcast_shapes lowering: same-shape, scalar (len 1), or a
            // bias-like vector over the last dim.
            for i in 0..ol {
                let ai = if a_t.len == 1 {
                    ao
                } else if a_t.len == ol {
                    ao + i
                } else if a_t.len == last && ol % a_t.len == 0 {
                    ao + i % a_t.len
                } else {
                    return Err(NxError::BadShape);
                };
                let bi = if b_t.len == 1 {
                    bo
                } else if b_t.len == ol {
                    bo + i
                } else if b_t.len == blast && ol % b_t.len == 0 {
                    bo + i % b_t.len
                } else {
                    return Err(NxError::BadShape);
                };
                let (av, bv) = (arena[ai], arena[bi]);
                arena[oo + i] = match op.opcode {
                    OP_ADD => av + bv,
                    OP_SUB => av - bv,
                    OP_DIV => av / bv,
                    _ => av * bv,
                };
            }
        }
        OP_LAYERNORM => {
            let x_t = inp(0);
            let width = x_t.dims[x_t.rank as usize - 1] as usize;
            let gamma = &weights[op.weight_idx as usize].data_f32;
            let beta: &[f32] = if op.attrs[0] == NO_WEIGHT {
                &[]
            } else {
                &weights[op.attrs[0] as usize].data_f32
            };
            let eps = f32::from_bits(op.attrs[1]);
            let xo = x_t.offset;
            for row in 0..ol / width {
                let base = row * width;
                let mut mu = 0.0f32;
                for j in 0..width {
                    mu += arena[xo + base + j];
                }
                mu /= width as f32;
                let mut var = 0.0f32;
                for j in 0..width {
                    let d = arena[xo + base + j] - mu;
                    var += d * d;
                }
                var /= width as f32;
                let inv = 1.0 / libm::sqrtf(var + eps);
                for j in 0..width {
                    let b = beta.get(j).copied().unwrap_or(0.0);
                    arena[oo + base + j] = (arena[xo + base + j] - mu) * inv * gamma[j] + b;
                }
            }
        }
        OP_SOFTMAX => {
            let x_t = inp(0);
            let width = x_t.dims[x_t.rank as usize - 1] as usize;
            let xo = x_t.offset;
            for row in 0..ol / width {
                let base = row * width;
                let mut max = f32::NEG_INFINITY;
                for j in 0..width {
                    let v = arena[xo + base + j];
                    if v > max {
                        max = v;
                    }
                }
                // Non-finite row (all -inf / NaN): zero-fill instead of NaN —
                // same policy as cgraph's masked-row softmax.
                if !max.is_finite() {
                    for j in 0..width {
                        arena[oo + base + j] = 0.0;
                    }
                    continue;
                }
                let mut sum = 0.0f32;
                for j in 0..width {
                    let e = libm::expf(arena[xo + base + j] - max);
                    arena[oo + base + j] = e;
                    sum += e;
                }
                let inv = if sum > 0.0 { 1.0 / sum } else { 0.0 };
                for j in 0..width {
                    arena[oo + base + j] *= inv;
                }
            }
        }
        OP_GELU | OP_GELU_ERF | OP_SILU | OP_RELU | OP_SIGMOID | OP_TANH | OP_CLIP => {
            let xo = inp(0).offset;
            let (lo, hi) = (f32::from_bits(op.attrs[0]), f32::from_bits(op.attrs[1]));
            for i in 0..ol {
                let v = arena[xo + i];
                arena[oo + i] = match op.opcode {
                    OP_GELU_ERF => gelu_erf_scalar(v),
                    OP_GELU => gelu_scalar(v),
                    OP_SILU => silu_scalar(v),
                    OP_SIGMOID => 1.0 / (1.0 + libm::expf(-v)),
                    OP_TANH => libm::tanhf(v),
                    // Bounds parse-checked (non-NaN, lo <= hi).  NaN input
                    // propagates through clamp, matching ONNX/numpy.
                    OP_CLIP => v.clamp(lo, hi),
                    _ => v.max(0.0),
                };
            }
        }
        OP_SLICE => {
            let x_t = inp(0);
            let r = x_t.rank as usize;
            let (axis, start, step) = (
                op.attrs[0] as usize,
                op.attrs[1] as usize,
                op.attrs[3] as usize,
            );
            let inner = numel(&x_t.dims[axis + 1..r])?;
            let outer = numel(&x_t.dims[..axis])?;
            let in_axis = x_t.dims[axis] as usize;
            let out_axis = out_t.dims[axis] as usize;
            ensure(scratch, ol);
            for o in 0..outer {
                for a in 0..out_axis {
                    let src = x_t.offset + (o * in_axis + start + a * step) * inner;
                    let dst = (o * out_axis + a) * inner;
                    scratch[dst..dst + inner].copy_from_slice(&arena[src..src + inner]);
                }
            }
            arena[oo..oo + ol].copy_from_slice(&scratch[..ol]);
        }
        OP_PAD => {
            let x_t = inp(0);
            let r = x_t.rank as usize;
            ensure(scratch, ol); // zero-filled = the constant pad value
            let mut coords = [0usize; 4];
            for lin in 0..x_t.len {
                // Input linear index -> coords -> offset in the padded output.
                let mut rem = lin;
                for d in (0..r).rev() {
                    let dim = x_t.dims[d] as usize;
                    coords[d] = rem % dim;
                    rem /= dim;
                }
                let mut dst = 0usize;
                for (d, item) in coords.iter().enumerate().take(r) {
                    dst = dst * out_t.dims[d] as usize + (*item) + op.attrs[d] as usize;
                }
                scratch[dst] = arena[x_t.offset + lin];
            }
            arena[oo..oo + ol].copy_from_slice(&scratch[..ol]);
        }
        OP_DWCONV2D => {
            let w = &weights[op.weight_idx as usize].data_f32;
            let x_t = inp(0);
            let (c, h, wd) = (
                x_t.dims[1] as usize,
                x_t.dims[2] as usize,
                x_t.dims[3] as usize,
            );
            let (sh, sw, ph, pw) = (
                op.attrs[0] as usize,
                op.attrs[1] as usize,
                op.attrs[2] as usize,
                op.attrs[3] as usize,
            );
            let (k_h, k_w) = (op.attrs[5] as usize, op.attrs[6] as usize);
            let (out_h, out_w) = (out_t.dims[2] as usize, out_t.dims[3] as usize);
            let bias: &[f32] = if op.attrs[4] == NO_WEIGHT {
                &[]
            } else {
                &weights[op.attrs[4] as usize].data_f32
            };
            ensure(scratch, ol);
            let xo = x_t.offset;
            for ch in 0..c {
                let b = bias.get(ch).copied().unwrap_or(0.0);
                for oy in 0..out_h {
                    for ox in 0..out_w {
                        let mut acc = b;
                        for ky in 0..k_h {
                            // Zero padding: out-of-range taps contribute 0.
                            let iy = (oy * sh + ky).wrapping_sub(ph);
                            if iy >= h {
                                continue;
                            }
                            for kx in 0..k_w {
                                let ix = (ox * sw + kx).wrapping_sub(pw);
                                if ix >= wd {
                                    continue;
                                }
                                acc += w[(ch * k_h + ky) * k_w + kx]
                                    * arena[xo + (ch * h + iy) * wd + ix];
                            }
                        }
                        scratch[(ch * out_h + oy) * out_w + ox] = acc;
                    }
                }
            }
            arena[oo..oo + ol].copy_from_slice(&scratch[..ol]);
        }
        OP_AVGPOOL | OP_MAXPOOL => {
            let x_t = inp(0);
            let (n, c, h, wd) = (x_t.dims[0], x_t.dims[1], x_t.dims[2], x_t.dims[3]);
            let (k_h, k_w, sh, sw) = (op.attrs[0], op.attrs[1], op.attrs[2], op.attrs[3]);
            let is_max = op.opcode == OP_MAXPOOL;
            let global = k_h == h && k_w == wd && !is_max;
            let (out_h, out_w) =
                conv_im2col::out_dims_2d(h, wd, k_h, k_w, sh, sw, 0, 0).ok_or(NxError::BadShape)?;
            let per_out = (c * out_h * out_w) as usize;
            ensure(scratch, ol);
            let xo = x_t.offset;
            for i in 0..n as usize {
                let img =
                    &arena[xo + i * (c * h * wd) as usize..xo + (i + 1) * (c * h * wd) as usize];
                let pooled = if global {
                    conv_im2col::global_avg_pool(img, c, h, wd)
                } else {
                    conv_im2col::pool2d(img, c, h, wd, k_h, k_w, sh, sw, is_max)
                };
                scratch[i * per_out..(i + 1) * per_out].copy_from_slice(&pooled);
            }
            arena[oo..oo + ol].copy_from_slice(&scratch[..ol]);
        }
        OP_MATMUL_DYN => {
            let (a_t, b_t) = (inp(0), inp(1));
            let r = a_t.rank as usize;
            let (m, k, n) = (
                a_t.dims[r - 2] as usize,
                a_t.dims[r - 1] as usize,
                b_t.dims[r - 1] as usize,
            );
            let batch = a_t.len / (m * k);
            let (ao, bo) = (a_t.offset, b_t.offset);
            ensure(scratch, ol);
            scratch[..ol].fill(0.0);
            // i-k-j order: each out[i][j] still accumulates over ascending
            // k (same sum order as the naive i-j-k loop), but B is walked
            // along its rows.
            for h in 0..batch {
                for i in 0..m {
                    let row = &mut scratch[(h * m + i) * n..(h * m + i + 1) * n];
                    for kk in 0..k {
                        let av = arena[ao + (h * m + i) * k + kk];
                        let b_row = &arena[bo + (h * k + kk) * n..bo + (h * k + kk + 1) * n];
                        for j in 0..n {
                            row[j] += av * b_row[j];
                        }
                    }
                }
            }
            arena[oo..oo + ol].copy_from_slice(&scratch[..ol]);
        }
        OP_CONST => {
            let c = &weights[op.weight_idx as usize].data_f32;
            arena[oo..oo + ol].copy_from_slice(&c[..ol]);
        }
        OP_RESHAPE => {
            // Metadata-only op — same element count (parse-checked), straight
            // copy through scratch so aliased ids cannot overlap-panic.
            ensure(scratch, ol);
            let xo = inp(0).offset;
            scratch[..ol].copy_from_slice(&arena[xo..xo + ol]);
            arena[oo..oo + ol].copy_from_slice(&scratch[..ol]);
        }
        OP_RESIZE_BILINEAR => {
            let x_t = inp(0);
            let r = x_t.rank as usize;
            let (h, w) = (x_t.dims[r - 2] as usize, x_t.dims[r - 1] as usize);
            let (oh, ow) = (out_t.dims[r - 2] as usize, out_t.dims[r - 1] as usize);
            let planes = x_t.len / (h * w);
            let align = op.attrs[0] == 1;
            // Source coordinate of output index `o` along an axis of `n_in`
            // -> `n_out`, clamped to the valid range (edge replication, as
            // ONNX/torch linear resize do).  Returns (i0, i1, frac).
            let tap = |o: usize, n_in: usize, n_out: usize| -> (usize, usize, f32) {
                let s = if align {
                    if n_out == 1 {
                        0.0
                    } else {
                        o as f32 * (n_in as f32 - 1.0) / (n_out as f32 - 1.0)
                    }
                } else {
                    ((o as f32 + 0.5) * n_in as f32 / n_out as f32 - 0.5).max(0.0)
                };
                let i0 = (libm::floorf(s) as usize).min(n_in - 1);
                let i1 = (i0 + 1).min(n_in - 1);
                (i0, i1, s - i0 as f32)
            };
            ensure(scratch, ol);
            let xo = x_t.offset;
            for p in 0..planes {
                let src = &arena[xo + p * h * w..xo + (p + 1) * h * w];
                let dst = &mut scratch[p * oh * ow..(p + 1) * oh * ow];
                for y in 0..oh {
                    let (y0, y1, fy) = tap(y, h, oh);
                    for xx in 0..ow {
                        let (x0, x1, fx) = tap(xx, w, ow);
                        let top = src[y0 * w + x0] * (1.0 - fx) + src[y0 * w + x1] * fx;
                        let bot = src[y1 * w + x0] * (1.0 - fx) + src[y1 * w + x1] * fx;
                        dst[y * ow + xx] = top * (1.0 - fy) + bot * fy;
                    }
                }
            }
            arena[oo..oo + ol].copy_from_slice(&scratch[..ol]);
        }
        OP_RESIZE_NEAREST => {
            let x_t = inp(0);
            let r = x_t.rank as usize;
            let (h, w) = (x_t.dims[r - 2] as usize, x_t.dims[r - 1] as usize);
            let (oh, ow) = (out_t.dims[r - 2] as usize, out_t.dims[r - 1] as usize);
            let planes = x_t.len / (h * w);
            ensure(scratch, ol);
            let xo = x_t.offset;
            for p in 0..planes {
                let src = &arena[xo + p * h * w..xo + (p + 1) * h * w];
                let dst = &mut scratch[p * oh * ow..(p + 1) * oh * ow];
                for y in 0..oh {
                    let sy = y * h / oh;
                    for xx in 0..ow {
                        dst[y * ow + xx] = src[sy * w + xx * w / ow];
                    }
                }
            }
            arena[oo..oo + ol].copy_from_slice(&scratch[..ol]);
        }
        OP_CONV_TRANSPOSE2D => {
            let w = &weights[op.weight_idx as usize];
            let x_t = inp(0);
            let (cin, h, wd) = (
                x_t.dims[1] as usize,
                x_t.dims[2] as usize,
                x_t.dims[3] as usize,
            );
            let (kh, kw) = (op.attrs[0] as usize, op.attrs[1] as usize);
            let n = w.orig_rows as usize; // Cout·kh·kw
            let cout = n / (kh * kw);
            let (oh, ow) = (h * kh, wd * kw);
            let m = h * wd;
            // Pixels as token rows: [Cin, H·W] -> [H·W, Cin].
            ensure(col_scratch, m * cin);
            let xo = x_t.offset;
            for ci in 0..cin {
                for p in 0..m {
                    col_scratch[p * cin + ci] = arena[xo + ci * m + p];
                }
            }
            ensure(scratch, m * n);
            if m == 1 {
                run_matvec(w, &col_scratch[..cin], scratch, backend);
            } else {
                run_gemm(w, m, &col_scratch[..m * cin], scratch, backend);
            }
            let bias: &[f32] = if op.attrs[2] == NO_WEIGHT {
                &[]
            } else {
                &weights[op.attrs[2] as usize].data_f32
            };
            for co in 0..cout {
                let bv = bias.get(co).copied().unwrap_or(0.0);
                for i in 0..h {
                    for j in 0..wd {
                        let row = &scratch[(i * wd + j) * n..(i * wd + j + 1) * n];
                        for a in 0..kh {
                            for b in 0..kw {
                                arena[oo + co * oh * ow + (i * kh + a) * ow + j * kw + b] =
                                    row[co * kh * kw + a * kw + b] + bv;
                            }
                        }
                    }
                }
            }
        }
        OP_TRANSPOSE => {
            let x_t = inp(0);
            let r = x_t.rank as usize;
            let mut perm = [0usize; 4];
            for (i, item) in perm.iter_mut().enumerate().take(r) {
                (*item) = op.attrs[i] as usize;
            }
            ensure(scratch, ol);
            let xo = x_t.offset;
            for (lin, item) in scratch.iter_mut().enumerate().take(ol) {
                // Decompose the output linear index into coords, then read
                // the input at the permuted coord position.
                let mut rem = lin;
                let mut coords = [0usize; 4];
                for d in (0..r).rev() {
                    let dim = out_t.dims[d] as usize;
                    coords[d] = rem % dim;
                    rem /= dim;
                }
                let mut src = 0usize;
                for d in 0..r {
                    src = src * x_t.dims[d] as usize + coords[perm_inv(&perm, r, d)];
                }
                (*item) = arena[xo + src];
            }
            arena[oo..oo + ol].copy_from_slice(&scratch[..ol]);
        }
        OP_CONCAT => {
            let r = inp(0).rank as usize;
            let axis = op.attrs[0] as usize;
            let inner = numel(&inp(0).dims[axis + 1..r])?;
            let outer = numel(&inp(0).dims[..axis])?;
            let total_axis = out_t.dims[axis] as usize;
            ensure(scratch, ol);
            let mut axis_off = 0usize;
            for j in 0..op.n_inputs as usize {
                let t = inp(j);
                let t_axis = t.dims[axis] as usize;
                for o in 0..outer {
                    let src = t.offset + o * t_axis * inner;
                    let dst = (o * total_axis + axis_off) * inner;
                    scratch[dst..dst + t_axis * inner]
                        .copy_from_slice(&arena[src..src + t_axis * inner]);
                }
                axis_off += t_axis;
            }
            arena[oo..oo + ol].copy_from_slice(&scratch[..ol]);
        }
        _ => return Err(NxError::BadOp),
    }
    Ok(())
}

/// Inverse permutation lookup: which output axis maps to input axis `d`.
fn perm_inv(perm: &[usize; 4], r: usize, d: usize) -> usize {
    for (i, item) in perm.iter().enumerate().take(r) {
        if *item == d {
            return i;
        }
    }
    0 // parse validated a true permutation; unreachable for valid models
}
