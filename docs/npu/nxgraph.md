# NXGraph — flat model format for NPU-offloaded inference (MLP / ViT / CNN)

**Status:** v1. Companion tool: `tools/onnx_to_nxgraph.py`. Kernel runtime:
`src/kernel/nxgraph.rs` (parser + CPU executor), `src/kernel/nxgraph_npu.rs`
(INT8 NPU staging/dispatch), `src/kernel/conv_im2col.rs` (Conv2D lowering).

**Status / implemented (2026-09):** the full v1 pipeline has landed —

- Host compiler `tools/onnx_to_nxgraph.py` (ONNX → NXGraph, built-in
  f32-vs-int8-emulated self-check, geometry sidecar emission).
- Kernel runtime `src/kernel/nxgraph.rs` + `src/kernel/conv_im2col.rs`,
  NPU backend `src/kernel/nxgraph_npu.rs`, shared tile-scatter
  `src/drivers/rknpu/int8_layout.rs`.
- Console CLI `ai nxgraph selftest|run <path>`.
- Fixtures `tests/fixtures/nxgraph/{mlp_tiny,vit_tiny,cnn_tiny}/`
  (regenerate with `make_fixtures.py` there); golden `input.f32le` /
  `expected.f32le` baked into `assets/nxgraph/`.
- Real-model shape manifests `tools/gen_vision_geometries.py` →
  `tools/nxgraph_vision_geometries.json` (SigLIP-So400m ViT, ResNet-18,
  MLP-Mixer-S/16); blobs staged via `make gen-vision-blobs`.
- Gates: `make test-nxgraph` (QEMU expect), `make test-nxgraph-fidelity`
  (host compiler self-check re-run), `make gen-nxgraph-blobs MODEL=…`.

**Real ViT support (2026-11-15):** NXGraph now executes true multi-token
Vision Transformers, not just single-vector MLP blocks —

- Additive v1 ops: batched `MatMul` (leading dims are token rows),
  `MatMulDyn` (23, activation × activation — attention), `Const` (24, class
  token / position embedding / LayerScale), `GeluErf` (25, exact GELU).
- Parse-time **arena reuse**: `MAX_ARENA_F32` bounds the peak, not the sum
  (ViT-B/16: 2.1M f32 peak vs 68.7M without reuse).
- **Three backends, two numeric families** — see *Backends* below.
- Fixtures `vit_real_tiny` (a real ViT; `vit_tiny` is one MLP block despite
  its name) and `cnn_real_tiny` (ResNet-style), goldens from onnxruntime.
- Gates: `make test-nxgraph` also runs the baked true ViT
  (`NXGRAPH VIT SELFTEST PASS`); `make test-nxgraph-fullshape` (opt-in)
  checks ViT-B/16 and ResNet-18 shapes against the kernel limits.
- Dense-output decoders (later 2026-11-15): `ResizeBilinear` (26) and
  `ConvTranspose2D` (27); GigaTIME-Flash (H&E → 23 virtual-mIF maps) runs
  end to end on the host, model class in `tools/pathology_archs.py`.
- Pathology foundation models: `tools/pathology_models.json` (candidates),
  `tools/pathology_export.py` (timm/transformers → ONNX, optional
  `make pathology-env`), `tools/nxgraph_quant_report.py` (kernel-executor
  int8 vs float cosine on the host).
- Design: `docs/superpowers/specs/2026-11-15-nxgraph-real-vit-pathology-design.md`.

The spec body below remains the format reference.

NXGraph is the deployment format for running standard feed-forward models —
MLPs, Vision Transformers, and CNNs — on the RK3588 RKNPU2. A host-side
compiler lowers ONNX to a flat, fixed-record, `no_std`-parseable binary; the
kernel executes it as a hybrid graph: every matmul-class op (MatMul/Gemm, and
Conv2D via im2col) is dispatched to the NPU through the board-proven INT8
mode-2 matmul primitive; everything else (LayerNorm, Softmax, GELU, …) runs
on CPU. There is no on-device graph compiler — see
`docs/superpowers/specs/2026-06-30-imaging-on-npu-design.md` for the strategy.

Design constraints inherited from the NPU stack (all board-proven; do not
relax without silicon validation):

- Matmul dispatch requires `rows % 32 == 0 && cols % 32 == 0`
  (`run_int8` gate in `llm_engine.rs`). The **host compiler owns the padding
  contract**: K (cols) is zero-padded up to the next multiple of 32, N (rows)
  is zero-padded likewise; the kernel zero-pads the quantized activation
  vector to the padded K and discards padded output rows.
- `rows <= 8192` per regcmd blob (13-bit `DPU_DATA_CUBE_CHANNEL` truncation,
  incident 2026-07-04). v1: the compiler *warns* and emits no geometry for
  taller shapes — those matmuls run on CPU at runtime (blob-lookup miss →
  SDOT fallback). Chunked dispatch generalization is a follow-up.
- The NPU serves M = 1 matvecs only. Batched GEMM blobs (`_b<M>`) are a
  board-proven dead end on generated blobs (`BATCHED_PREFILL_GEMM.md`,
  2026-10-07). Since 2026-11-15 a token-batched MatMul (M > 1) is therefore
  never dispatched to the NPU: it runs on the CPU int8 twin
  (`src/kernel/int8_gemm.rs`) over the same staged tiled weights — same
  quantiser, same exact i32 accumulation, same dequant order, so the result
  per token is the NPU M=1 result.
- NPU blobs are baked into the kernel image at build time
  (`assets/rknpu_matvec/` → `build.rs`). Changing a model means:
  re-emit geometries → `make gen-nxgraph-blobs` → rebuild the kernel.
  Runtime blob loading is out of scope for v1.

## Binary layout (all integers little-endian)

```
Header          64 B
Tensor records  32 B × tensor_count
Weight records  48 B × weight_count
Op records      64 B × op_count
Weight data     byte blob (concatenated, 4-aligned per entry)
```

### Header (64 B)

| off | type | field |
|-----|------|-------|
| 0   | u8[4]  | magic `"NXG1"` |
| 4   | u32 | version = 1 |
| 8   | u32 | tensor_count |
| 12  | u32 | weight_count |
| 16  | u32 | op_count |
| 20  | u32 | input_tensor (tensor id of the graph input) |
| 24  | u32 | output_tensor (tensor id of the graph output) |
| 28  | u32 | flags (reserved, 0) |
| 32  | u8[32] | reserved, zero |

### Tensor record (32 B)

Activations are f32 at runtime. Rank ≤ 4; dims follow `[N, C, H, W]`
convention; trailing unused dims are 1. A vector of length n is rank 1,
dims `[n, 1, 1, 1]`.

| off | type | field |
|-----|------|-------|
| 0   | u32 | rank (1..=4) |
| 4   | u32[4] | dims |
| 20  | u32 | flags: bit0 = is graph input |
| 24  | u32[2] | reserved, zero |

### Weight record (48 B)

| off | type | field |
|-----|------|-------|
| 0   | u32 | kind: 0 = f32 raw, 1 = int8 per-row symmetric, 2 = f16 raw |
| 4   | u32 | rows (N, post-padding for kind 1) |
| 8   | u32 | cols (K, post-padding for kind 1) |
| 12  | u32 | orig_rows (pre-padding N; 0 = same as rows) |
| 16  | u64 | data offset in weight-data section |
| 24  | u64 | data length in bytes |
| 32  | u64 | scales offset (kind 1: `rows` × f32; else 0) |
| 40  | u64 | scales length in bytes (else 0) |

Kind 1 (`int8 per-row symmetric`): data is `rows × cols` int8, row-major,
zero-padded to the 32-multiple contract; scales are `rows` f32 where
`w_f32[r][k] ≈ data[r][k] × scales[r]`. This mirrors the kernel's
`int8_pack` requant math so the NPU int32 accumulators dequantize as
`acc[r] × a_scale × scales[r]`.

### Op record (64 B)

| off | type | field |
|-----|------|-------|
| 0   | u32 | opcode (table below) |
| 4   | u32 | n_inputs (activation inputs; ≤ 4) |
| 8   | u32[4] | input tensor ids |
| 24  | u32 | output tensor id |
| 28  | u32 | weight_idx (primary weight; 0xFFFFFFFF = none) |
| 32  | u32[8] | attrs (op-specific; unused = 0) |

`NO_WEIGHT = 0xFFFFFFFF`.

Attrs conventions:

- `MatMul` (1): attrs[0] = bias weight_idx (f32, len = orig_rows; NO_WEIGHT
  = none). Computes `y[r] = Σ_k W[r][k]·x[k] (+ bias[r])` for r < orig_rows.
- `Conv2D` (9): attrs[0..4] = stride_h, stride_w, pad_h, pad_w;
  attrs[4] = bias weight_idx. Weight kind 1 with rows = C_out (padded),
  cols = C_in·k_h·k_w (padded); kernel dims recoverable as
  cols_padded_source / C_in from the compiler-emitted sidecar attrs:
  attrs[5] = k_h, attrs[6] = k_w, attrs[7] = groups (v1: must be 1;
  depthwise is rejected by the compiler). Lowered in-kernel by im2col.
- `LayerNorm` (4): attrs[0] = beta weight_idx (gamma is weight_idx, both
  f32 len = normalized width); attrs[1] = epsilon as f32 bits.
- `Softmax` (5): attrs[0] = axis (v1: last axis only).
- `AvgPool2D`/`MaxPool2D` (10/11): attrs[0..4] = k_h, k_w, stride_h,
  stride_w. Global pooling = kernel == input spatial dims.
- `Concat` (14): attrs[0] = axis.
- `Reshape` (12): output shape comes from the output tensor record.
- `Transpose` (13): attrs[0..4] = perm (rank entries).

### Opcodes v1

| code | name | execution |
|------|------|-----------|
| 1  | MatMul (covers Gemm/Linear) | NPU INT8, CPU fallback |
| 2  | Add (elementwise, broadcast scalar/vec) | CPU |
| 3  | Mul (elementwise) | CPU |
| 4  | LayerNorm | CPU |
| 5  | Softmax | CPU |
| 6  | GELU (tanh approx, mirrors `llm_numerics`) | CPU |
| 7  | SiLU | CPU |
| 8  | ReLU | CPU |
| 9  | Conv2D (im2col → MatMul) | NPU INT8, CPU fallback |
| 10 | AvgPool2D | CPU |
| 11 | MaxPool2D | CPU |
| 12 | Reshape | CPU (metadata) |
| 13 | Transpose | CPU |
| 14 | Concat | CPU |
| 15 | Sigmoid | CPU |
| 16 | Tanh | CPU |
| 17 | Clip (attrs[0]=min, attrs[1]=max as f32 bits; ReLU6 = 0..6) | CPU |
| 18 | Sub (same broadcast rules as Add) | CPU |
| 19 | Div (same broadcast rules as Add) | CPU |
| 20 | Slice (attrs: axis, start, end, step — normalized, step ≥ 1, one axis) | CPU |
| 21 | Pad (zero constant; attrs[0..4] = before, attrs[4..8] = after per axis) | CPU |
| 22 | DepthwiseConv2D (attrs as Conv2D, groups == C; kind-0 f32 weight of C·k_h·k_w elements) | CPU |
| 23 | MatMulDyn (two activation inputs `A[...,M,K]`, `B[...,K,N]`, equal rank ≥ 2 and equal leading dims → `[...,M,N]`; no weight) | CPU f32 |
| 24 | Const (no inputs; `weight_idx` = kind-0 f32 weight with exactly the output tensor's element count) | CPU |
| 25 | GeluErf — exact `0.5·x·(1 + erf(x/√2))`, what timm / DINOv2 ViTs are trained with | CPU |
| 26 | ResizeBilinear — last two dims to the output record's H×W; `attrs[0]` 0 = half-pixel, 1 = align-corners; no weight | CPU f32 |
| 27 | ConvTranspose2D — kernel == stride, no padding: `[1,Cin,H,W] → [1,Cout,H·kh,W·kw]`; kind-1 weight with `orig_rows = Cout·kh·kw` (rows co, a, b), K = Cin; `attrs` = kh, kw, bias_idx | int8 (pixels as token rows, batched path) |
| 28 | ResizeNearest — last two dims to the output record's H×W; source index `o·n_in/n_out` (integer floor) = ONNX `Resize` `mode=nearest`, `coordinate_transformation_mode=asymmetric`, `nearest_mode=floor` (the PyTorch / Ultralytics export form); `attrs` must be 0; no weight | CPU f32 |

Opcodes 26–27 were added later the same day for dense-output decoders
(GigaTIME-Flash's virtual-mIF head, U-Net style upsamplers); fixture
`seg_tiny`. The compiler lowers ONNX `Resize` (linear; `half_pixel`,
`pytorch_half_pixel` or `align_corners`; integral scales or explicit sizes;
batch/channel axes unchanged) and the non-overlapping `ConvTranspose`, and
refuses every other form by node name.

Opcode 28 (2026-12-09) adds nearest-neighbour resize for detector upsampling
necks. The compiler lowers ONNX `Resize` `mode=nearest` only with
`coordinate_transformation_mode=asymmetric` and `nearest_mode=floor` and an
integer-multiple output size; any other nearest variant is a compile error
rather than a silent mis-mapping. Fixture `tests/fixtures/det/tiny_det_up.onnx`.

Opcodes 23–25 and one contract extension were added 2026-11-15 for real
Vision Transformers, again as additive v1 extensions (version stays 1; an
older kernel rejects such a file with `BadOp`/`BadShape`). Exact GELU is its
own opcode rather than an attr on GELU (6) for exactly that reason: older
kernels ignore GELU's attrs and would silently run the tanh form.

- **Batched MatMul (1).** The activation may have leading dims that are not
  all 1. K is the last dim; every leading index is one token row of an
  M × K matrix; the output has the same dims with K → N, and the bias is
  added per row. M = 1 is the original single-vector contract, unchanged.
- **Compiler behaviour change.** An ONNX `Gelu` node with the default
  `approximate="none"` now lowers to GeluErf (25); before 2026-11-15 every
  `Gelu` was lowered to the tanh form (6). Recompiling such a model yields a
  file older kernels reject. `approximate="tanh"` is unchanged.
- **Int8 weight width.** A kind-1 weight's padded K is capped at 133,144
  (`MAX_INT8_COLS` = `i32::MAX / 127²`) so the exact int8 dot product cannot
  overflow its i32 accumulator; wider is `BadWeight` (and a compiler error).

Compiler lowering for a timm-style export: `MatMul` + `Add(bias)` is folded
back into one MatMul with a bias; `MatMul` of two activations → MatMulDyn;
a constant operand of Add/Sub/Mul/Div/Concat → Const (stored as a scalar, a
last-dim vector, or full-shape); ONNX `Gelu` and the Div/Erf/Add/Mul/Mul
pattern → GeluErf; `Split` → Slices; `Gather` with one
constant index → Slice (+ Reshape for a scalar index); `Squeeze`/`Unsqueeze`
→ Reshape; `ReduceMean` over the token axis → MatMulDyn with a 1/T row
vector. Tensor rank stays ≤ 4: the rank-5 fused-qkv reshape
(`[B, N, 3, heads, head_dim]`, B = 1) is stored with its size-1 axes
dropped, which changes no element order.

Opcodes 15–22 were added 2026-10-16 as additive v1 extensions (version stays
1). A kernel older than this change rejects them with `BadOp`, so a model
using them fails to load rather than mis-running. They are CPU-only: the NPU
still only sees MatMul/Conv2D. Depthwise stays f32 on CPU on purpose — its
K is `k_h·k_w` (typically 9), so the 32-multiple NPU gate would waste most of
each tile. Compiler limits: Slice is single-axis with constant bounds, Pad is
constant mode with value 0 and non-negative pads, Clip bounds must be
constants, dilated/grouped (non-depthwise) conv is still rejected. Fixture:
`tests/fixtures/nxgraph/ext_tiny` (golden also agrees with onnxruntime).

Anything outside this set is a **compiler error** (fail loud with the ONNX
op name — never silently drop or mis-lower an op).

## Activation arena

All activations live in one f32 arena, capped at `MAX_ARENA_F32` (8M f32 =
32 MiB). Since 2026-11-15 spans are assigned at parse time with liveness
reuse (`plan_arena` in `nxgraph.rs`): a tensor holds memory only from the op
that writes it to the last op that reads it, the graph input and output are
never reused, and an op's output is placed before that op's dead inputs are
released, so it never overlaps them. First-fit over an offset-sorted free
list, deterministic. `NxModel::parse_no_reuse` keeps one span per tensor as
the reference; host tests assert both layouts give bit-identical outputs on
the four original fixtures. `tools/onnx_to_nxgraph.py::peak_arena_f32` mirrors the planner
and the compiler prints `peak_arena_f32=<n>`; a model over the cap is refused
with `NxError::Budget` (`ai nxgraph run` says so).

## Backends (two numeric families)

| backend | where | weight matmuls |
|---------|-------|----------------|
| `CpuBackend` | host tests (reference) | int8 weights × **float** activations. Unchanged since v1; all pre-2026-11-15 goldens are against it. Flatters the device: only the weights are quantized. |
| `Int8CpuBackend` | host (quality measurement) | int8 weights × **int8** activations, exact i32 accumulation, `(acc·a_scale)·w_scale` — the board's arithmetic in safe scalar code. Serves M=1, batched and every Conv2D position. |
| `NxNpuBackend` | board / QEMU | M=1 → NPU (or its tiled emulation on QEMU). M>1 → `int8_gemm.rs` (SDOT when FEAT_DotProd) over the staged tiled weights. Same family as `Int8CpuBackend`. |

**Keeping a run in one family.** `NxBackend`'s contract sends a declined
offer to the float reference path, and `NxNpuBackend` still declines an M=1
matvec on a blob miss or DMA pressure — on RK3588 silicon the baked
`vit_real_tiny`'s 64×608 patch-embedding geometry has no blob today. Because
token-batched matmuls are always int8, such a decline would mix float rows
into an int8 run. `nxgraph::Int8Family` wraps a backend and serves every
declined offer on the int8 reference path (`gemm_int8_rowmajor`) instead;
`ai nxgraph run` and the ViT selftest use it and report the count
(`int8_fallbacks=`). The original `mlp_tiny` selftest is unchanged (it
compares the float reference against the NPU path on purpose). Board
behaviour of all of this is unverified — QEMU only so far.

Quantization-quality figures must be measured with `Int8CpuBackend`
(`tools/nxgraph_quant_report.py` does). Its activation quantiser is the pure
leaf `src/kernel/int8_sym_quant.rs`; the NPU-side quantiser
(`npu::int8_quant`) is compared with it by `ai nxgraph selftest`
(`quant_parity=ok`) on one baked input, its 64-value windows and a zero
vector — run under QEMU so far, not yet on a board.

## Quantization

W8A8 symmetric int8, matching the LLM hot path: weights are quantized
per-row at compile time (`scales[r] = max|w[r]| / 127`); activations are
quantized per call in-kernel (`int8_pack::pack_input_int8`). Zero-padding
of K does not perturb the activation scale (zeros never win max-abs).
Accuracy is gated host-side by the compiler's NumPy self-check (f32 vs
int8-emulated per-matmul RMSE report) and `tests/nxgraph_fidelity_smoke.py`.
The emulation's activation quantiser rounds halves away from zero like the
kernel (it used `np.rint`, half-to-even, before 2026-11-15). The emulation is
a diagnostic; the authoritative int8 result is the kernel executor's.

## Geometry manifest

The compiler also emits `<model>.geometries.json` in the schema of
`tools/rknpu_int8_geometries.json` (`{"model", "rows", "cols", "row_bytes"
= cols, "mode": 2}`), one entry per unique padded matmul shape (direct +
im2col-derived). `make gen-nxgraph-blobs MODEL=…` feeds it to
`tools/gen_int8_blobs.py --manifest` and then runs the `rknpu-coverage`
check. Shapes violating the constraints (rows > 8192, rows % 16 ≠ 0 after
padding — note padding to 32 covers % 16) are skipped with a warning, and
the affected ops fall back to CPU at runtime.
