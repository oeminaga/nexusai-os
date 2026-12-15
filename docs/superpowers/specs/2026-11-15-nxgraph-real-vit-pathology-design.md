# NXGraph real ViT support and pathology foundation-model groundwork — design

Date: 2026-11-15. Status: draft for approval. Project 1 of 5 (see Roadmap).

## Intent and why

The operator wants pathology foundation models — Prov-GigaPath first, others
from a list — to run quantized on the Orange Pi 5B under NexusAI OS, and
asked for real CNN and Vision Transformer tests as the first step.

Recon on 2026-11-15 found that NXGraph cannot run any real ViT today:

- `OP_MATMUL` is single-vector only. The compiler enforces an "M=1" contract
  (`_vec_len` in `tools/onnx_to_nxgraph.py`); the executor treats the whole
  input tensor as one vector (`run_matvec` in `src/kernel/nxgraph.rs`).
- There is no activation × activation matmul, so attention (Q·Kᵀ, attn·V)
  cannot be expressed.
- Elementwise ops reject constant operands, so a class token and a position
  embedding cannot be expressed.
- GELU is tanh-approximate only; timm ViTs use the exact (erf) form.
- The `vit_tiny` fixture is LayerNorm → Gemm → GELU → Gemm → LayerNorm → Add
  on one 64-value vector. It has no tokens and no attention.
- The arena gives every tensor its own span for the life of the run (no
  reuse) and is capped at 8M f32. ResNet-18 at 224² already needs 6.7M.

So "tests for ViT" and "support GigaPath" start at the same place: make
NXGraph execute a true multi-token ViT, and test it against an independent
reference at tiny and at real scale.

## Roadmap (agreed order; each later project gets its own design)

1. **This document.** True ViT support in NXGraph, real CNN/ViT tests, host
   export path, host quantization report.
2. GigaPath on the board: a 1.1 GB model loaded without the double copy into
   the high-RAM model heap, CPU GEMM fanned across the `llm_workers` pool,
   measured seconds per tile.
3. Token merging (ToMe) as an optional runtime switch.
4. Distillation of GigaPath into a ViT-B/L student (off-device training).
5. EHR. Scope not yet defined by the operator; parked.

## Goals

- A timm-style ViT exported to ONNX compiles to NXGraph and runs in the
  kernel executor with int8 weights and int8 activations on every
  weight matmul, and float everywhere else.
- Tests that would have caught the gaps above: a true tiny ViT and a
  ResNet-style tiny CNN as committed fixtures, plus real-shape tiers.
- The same kernel executor code runs a real exported model on the Mac host
  and is compared with the float model, so quantization quality for
  GigaPath and others is measured before any board work.
- A data file listing the supported pathology models.

## Non-goals

- Board speed, pool fan-out, loading a 1.1 GB file on the device (project 2).
- NPU batched GEMM. It is a board-proven dead end on generated blobs
  (`docs/npu/BATCHED_PREFILL_GEMM.md`, 2026-10-07). Multi-token matmuls run
  on the CPU int8 kernel; the NPU keeps serving M=1 only.
- Token merging, distillation, slide-level encoders, whole-slide image
  reading, tile preprocessing on the device, a Python API change, EHR.

## Anti-goals

- Changing the numeric result of any existing fixture, of `ai nxgraph
  selftest`, or of any LLM path.
- Committing model weights or gated artefacts. Several models are
  non-commercial or gated; nothing is bundled, and the export tool uses the
  operator's own Hugging Face access.
- A replica of kernel logic in a test, or a model list in Rust literals.

## Constraints

- `nxgraph.rs` stays pure: `alloc`/`core`/`libm`, no unsafe, no statics,
  host-mountable through `tests/kernel_unit_tests.rs`.
- Format version stays 1. New capability arrives as additive opcodes and
  attrs, the precedent set by opcodes 15–22 on 2026-10-16: an older kernel
  must reject a new model (`BadOp`/`BadShape`), never mis-run it.
- Tensor rank stays ≤ 4. Attention with batch 1 fits as `[1, heads, T, d]`.
- Every existing parse-time validation rule keeps its strictness; each new
  op gets full shape validation in `validate_op`.
- `.venv` has no torch. Committed fixtures are built with `onnx.helper` and
  numpy only, like the current ones. Anything needing torch/timm is an
  optional host tool outside CI.
- Lean test loop (operator preference): one focused test per task, full
  suite once at the end.

## Approaches

**A. Extend NXGraph (chosen).** Add the missing ops to the existing format,
compiler and executor. Keeps one runtime, one fixture scheme, one NPU
staging path, and the pure host-testable executor.

**B. Reuse the LLM engine's transformer stack for ViTs.** It already has
batched int8 GEMM, attention and the worker pool. Rejected: it is built
around causal decoding, KV cache, RoPE and pack formats; a bidirectional
encoder with patch embedding would be a second personality inside the most
incident-prone module in the tree.

**C. A dedicated ViT pack format and engine.** Fastest possible runtime.
Rejected: a third model runtime to validate in a medical codebase, and it
would not cover CNN backbones (CTransPath is Swin, others are ResNets).

The operator chose "same model, faster" first, token merging second,
distillation as needed. A is the only option that serves all three.

## Design

### Format additions (version stays 1)

1. **Batched `OP_MATMUL`.** The input may have leading dims that are not 1.
   The last dim is K; every leading index is one row of an M×K activation
   matrix; output dims are the input dims with K replaced by N. Bias is
   added per row. M=1 models are byte-identical to today.
2. **`OP_MATMUL_DYN` = 23.** Two activation inputs, `A[..., M, K]` and
   `B[..., K, N]` with equal leading dims, output `[..., M, N]`. f32, CPU.
3. **`OP_CONST` = 24.** No inputs; copies a kind-0 f32 weight into its
   output tensor, whose element count must equal the weight's. This is how
   the class token and position embedding enter the graph; the existing
   Add/Concat then apply unchanged. The compiler emits it whenever an
   elementwise or Concat operand is a constant it cannot fold.
4. **Exact GELU.** `OP_GELU` `attrs[0] == 1` selects `0.5·x·(1+erf(x/√2))`
   via `libm::erff`; 0 keeps the tanh form. The compiler recognises both the
   ONNX `Gelu` node (by its `approximate` attribute) and the
   Div/Erf/Add/Mul/Mul pattern older exporters emit.

LayerScale is a Mul by a constant vector, SwiGLU is Slice + SiLU + Mul, the
patch embedding is the existing Conv2D, class-token readout is the existing
Slice; these need compiler coverage but no new opcode. Anything else a
real export contains is a compiler error naming the ONNX op, as today.

### Executor

- **Arena reuse.** At parse time, compute each tensor's last use from the op
  list and assign offsets greedily so dead spans are reused. The graph
  input and output are never reused. The `MAX_ARENA_F32` check applies to
  the resulting peak instead of the sum. No format change; the compiler
  mirrors the same calculation only to report the peak. Ops that read
  beyond their own output index already write through scratch; reuse must
  not hand an op an output span overlapping any of its live inputs.
- **Batched matmul.** `NxBackend` gains a batched hook (M rows at once)
  whose default calls the existing per-vector hook M times.
- **Three backends, two numeric families.** A result must never mix
  families inside one run.
  - `CpuBackend` (unchanged, the float-activation reference): declines
    everything; M=1 and every row of an M>1 matmul use the existing
    float activation × dequantised int8 weight path. Every existing golden
    is unchanged.
  - `Int8CpuBackend` (new, pure, in or beside `nxgraph.rs`): the host twin
    of the board. It serves EVERY weight matmul — M=1, batched, and Conv2D
    positions — with symmetric per-row-of-activation int8 quantisation,
    exact i32 accumulation and `(acc * a_scale) * w_scale` dequantisation,
    in safe scalar code over the row-major weights. Its quantiser must be
    bit-identical to `npu::int8_quant::quantize_symmetric_int8` (round half
    away from zero); extract that function into a pure leaf both sides
    mount, or pin a local copy to it with a test. This backend is what
    every quantization-quality figure is measured with.
  - `NxNpuBackend` (board/QEMU): M=1 offers go to the NPU as today. For
    M>1 it overrides the batched hook and runs the CPU int8 kernel in
    `src/kernel/int8_gemm.rs` over its already-staged native-tiled copy
    (scalar, or SDOT behind the runtime FEAT_DotProd check — the unsafe
    call lives here, not in `nxgraph.rs`). It never dispatches M>1 row by
    row to the NPU. Same family as the NPU, so a run is consistent.
  Within one backend, a batched result equals the per-row result exactly;
  that is the equality the tests assert.

### Tests

Committed, in the default suites:

- `vit_real_tiny`: 3×28×28 input, patch 14 → 4 patches + class token = 5
  tokens, width 64, 2 heads, 2 blocks. Block 1 uses the GELU(erf) MLP;
  block 2 uses SwiGLU and LayerScale, so both timm families are covered.
  Final LayerNorm, class-token output.
- `cnn_real_tiny`: ResNet-style — conv + BatchNorm (folded) + ReLU, a
  residual block with a strided 1×1 projection shortcut, max pool, global
  average pool, linear head.
- Golden outputs for both come from onnxruntime in float, not from the
  compiler's own emulation, so the reference is independent.
- Kernel host tests (real `nxgraph.rs`): under `CpuBackend` both fixtures
  meet the existing gate (`max|a-b| <= 1e-3 + 2e-2*max|b|`); under
  `Int8CpuBackend` the gate is cosine similarity ≥ 0.999 against the float
  golden. Fixture weights and seeds are not tuned to pass: a miss is a
  finding to diagnose and report, because it predicts the real models.
  Also: batched equals per-row within each backend; arena reuse gives the
  same output as no reuse and a strictly smaller peak; malformed variants
  of each new op are rejected.
- `tests/nxgraph_fidelity_smoke.py` gains the two fixtures and the existing
  `ext_tiny`, which it currently omits.
- The compiler's NumPy emulation rounds half-to-even where the kernel
  rounds half away from zero; align the emulation to the kernel.
- `vit_tiny` is kept (its goldens still guard LN/GELU/Add) and documented
  as an MLP block, with a pointer to `vit_real_tiny`.

Opt-in, not in CI:

- `make test-nxgraph-fullshape`: generates seeded random-weight ViT-B/16 and
  ResNet-18 at 224² at test time (nothing committed), compiles them, runs
  the self-check and asserts the peak arena fits the cap.
- An `#[ignore]` kernel host test that takes a model, input and reference
  path from environment variables and reports relative error and cosine
  similarity. This is how a real exported model is run through the real
  kernel executor on the Mac.
- QEMU: `make test-nxgraph` additionally runs `vit_real_tiny` through
  `ai nxgraph selftest` (model, input and float golden baked into
  `assets/nxgraph/` like `mlp_tiny`). It passes on cosine ≥ 0.999 against
  the golden and `npu_matvecs > 0` (the patch-embedding positions are M=1).

### Host tools

- `tools/pathology_models.json`: one entry per model — name, Hugging Face
  id, backbone, input size, normalisation, embedding rule, licence note,
  gated flag, and `status`: `candidate` (listed, untested) or `verified`
  (exported, compiled and measured, with the date and cosine figure).
  Initial candidates: Prov-GigaPath, H-optimus-0, H0-mini, UNI, UNI2-h,
  Virchow, Virchow2, Hibou-B, Hibou-L, Phikon, Phikon-v2, CONCH (vision
  tower), Lunit DINO ViT-S, CTransPath. Every field is checked against the
  model card when the entry is written; nothing is entered from memory.
  Only plain ViTs are in scope for compiler work here. CTransPath (Swin:
  windowed attention, rank-6 reshapes, patch merging) stays a candidate.
- `tools/pathology_export.py <model>`: loads the model with timm in a
  separate optional environment, exports ONNX at fixed 1×3×224×224, and
  writes a sample input tensor with the float reference embedding. The
  embedding rule is applied inside the exported graph (for Virchow, the
  class token concatenated with the mean patch token), so the device
  output is the final embedding.
- `tools/nxgraph_quant_report.py`: for an exported model and a folder of
  tiles supplied by the operator, compiles to NXGraph and reports cosine
  similarity of int8 against float embeddings per tile (mean and minimum).
  The int8 embeddings come from the real kernel executor with
  `Int8CpuBackend`, driven by a small host runner in the test crate that
  takes a directory of input tensors; that figure is the hand-off to
  project 2. A per-layer breakdown from the compiler's emulation is
  printed as a diagnostic only and labelled as such. With no tiles it runs
  on seeded noise and says plainly that the number is a smoke check, not a
  quality claim.

### Proof for this project

1. Default host suites and the QEMU gate green with the new fixtures.
2. Full-shape tier green.
3. One real ViT-B (Hibou-B if its card confirms the licence and a plain
   timm export, otherwise any open timm ViT-B) exported, compiled and run
   through the kernel executor on the host, with the cosine figure recorded.
4. Prov-GigaPath attempted through the same three steps on the host. Its
   int8-vs-float figure, or the exact op/limit that stops it, is the
   hand-off to project 2.

Steps 3 and 4 need torch and timm in a separate environment, and step 4
needs the operator's Hugging Face access to the gated GigaPath weights. If
that access is not available, the project closes with the export tool
written and step 4 handed to the operator as a command to run.

## Left to the builder

- Record layouts for the new ops' attrs, and the exact reuse algorithm.
- What happens in `NxNpuBackend` when a weight could not be staged (shape
  gate or allocation miss) and an M>1 matmul arrives: it must still produce
  the int8 family, never fall to the float reference mid-run.
- How the compiler pattern-matches exporter idioms (attention reshape /
  transpose chains, fused `scaled_dot_product_attention`, Erf GELU).
- Whether `MAX_TENSORS`/`MAX_OPS`/`MAX_WEIGHTS` need raising for a 40-block
  model; raise with a dated comment if so.
- Documentation updates: `docs/npu/nxgraph.md` (opcodes, batching, arena),
  `AGENTS.md` test list.

## Calls made by the author (not decided by the operator)

- Additive opcodes under version 1 rather than a version 2.
- `OP_CONST` rather than constant operands on every elementwise op.
- Multi-token matmuls are CPU int8, NPU stays M=1.
- onnxruntime float as the golden reference for the new fixtures.
- Hibou-B as the first real model; GigaPath attempted on the host in this
  project rather than waiting for project 2.
- Real-shape and real-model tiers are opt-in, outside CI.
- A separate `Int8CpuBackend` as the host twin of the board, rather than
  changing the default CPU path.
- Quality figures come from the kernel executor; the compiler emulation is
  diagnostic only.
- The model list holds candidates with a status field; Swin models are not
  compiled in this project.
- New fixtures gate on cosine ≥ 0.999 under int8 activations, with no seed
  tuning.
