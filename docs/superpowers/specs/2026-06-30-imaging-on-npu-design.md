# Imaging Inference on the RK3588 NPU — Design / Plan

**Date:** 2026-06-30
**Board:** Orange Pi 5B (RK3588S), `board-orangepi-5b` feature set
**Status:** DESIGN — no code yet. Supersedes nothing; complements the INT8 w8a8
LLM hot-path (`rknpu_int8_w8a8_hotpath_merged_2026_06_17`).

---

## 1. Problem

Imaging / vision inference does **not** use the NPU today. It runs on CPU NEON.

Two distinct entry points exist, neither reaches the NPU usefully:

1. **ONNX runtime** (`src/kernel/onnx.rs`). `run_model_bytes` classifies
   `Conv/QLinearConv/MatMul/Gemm/...` as NPU-supported and calls
   `npu.submit(InferenceRequest{ model_id, input, precision })`. But
   `MmioNpuCore::submit` (`src/drivers/npu.rs:2294`) only writes the
   **model-id string pointer** into a HW register and kicks the device. RKNPU2
   cannot interpret an ONNX graph — it executes a pre-compiled **regcmd**
   instruction stream. There is no in-kernel ONNX→regcmd compiler and no
   bundled conv regcmd blobs, so on real silicon the first poll returns
   `STATUS_FAULT` → `cpu_fallback_execute`.

2. **Vision tower** (`src/kernel/llm_vision.rs`, SigLIP-So400m ViT / MedGemma).
   Header is explicit: *"All matvecs use the f16-weight / f32-activation NEON
   helpers."* It never touches `npu::` at all.

### Root cause
The only open-source RKNPU2 regcmd generator we vendor — `mtx512`
(`tools/rknpu_int8_gen/`) — is **matmul-only. No convolution.** Q4/INT4 is
additionally blocked on the unpublished precision constant. So the only
software-unblockable NPU primitive we have is **INT8 (mode 2) matmul**
(`RKNN_INT8_MM_INT8_TO_INT32`), already proven for the LLM.

### What we already have working (to reuse)
- `matvec_q4 → MatvecOffload::run_int8` dispatcher (`src/kernel/llm_engine.rs:2760`).
- INT8 weight tiling (`int8_pack::pack_q4_row_native`, TILED rows/32×cols/32×32×32),
  verified vs mtx512.
- `npu::rknpu2_matvec_int8_blob_count()` + `lookup_rknpu2_matvec_regcmd(.., mode=2)`.
- Host pipeline: `tools/rknpu_int8_geometries.json` → `make gen-rknpu-int8-blobs`
  → `assets/rknpu_matvec/<R>x<C>x<B>_m2.rknnblob` → `build.rs` bakes them in.
- Runtime gates in `run_int8`: full-matrix only, `rows%32==0 && cols%32==0`,
  `rows ≤ 65535` (host stores rows/cols as uint16).

**Caveat carried into every phase below:** the INT8 hot-path itself is
HARDWARE-UNVERIFIED (host-tested only). Imaging-on-NPU cannot ship until the
on-silicon DoD lands.

---

## 2. Strategy: two tracks

### Track A — Vision Transformers via the existing INT8 matmul path (PRIMARY)
A ViT is ~entirely matmuls: patch-embed (a strided conv expressible as one
matmul), and per-block QKV / attn-proj / MLP fc1 / fc2. Every one maps to the
INT8 mode-2 primitive we already run for the LLM. **No new compiler, no conv
support needed.** This is the bulk of the value for SigLIP/MedGemma vision and
for modern ViT medical-imaging backbones.

### Track B — General CNNs (conv backbones) (SECONDARY / R&D)
ResNet/U-Net/EfficientNet-style endoscopic models need real convolution. Two
sub-options, neither cheap:
- **B1 — im2col → matmul.** Lower each conv to im2col + INT8 matmul, reuse
  Track A's dispatch. Pure open-source, FDA-clean, but im2col memory blowup is
  large at 896² inputs and we'd generate many conv-derived geometries.
- **B2 — closed `rknn-toolkit2` / `librknnrt.so`.** Compile model → `.rknn`,
  integrate that runtime. Fast to working, but closed-source dependency + FDA
  tool-validation surface (memory `npu_compiler_strategy_2026_06_02` already
  flagged this as a concern). Defer unless B1 proves infeasible.

Decision: **build Track A end-to-end first; spike Track B1 only after A is
silicon-validated.**

---

## 3. Track A — detailed plan

### A0. Geometry enumeration (host, no kernel changes)
Read the vision pack header (`llm_vision.rs` constants: SigLIP hidden=1152,
patch 14×14, 896² input → 4096 tokens; MedGemma projector dims) and enumerate
every matmul shape:
- patch-embed: `(1152) × (3·14·14=588)` — note 588 % 32 ≠ 0, needs padding to 608.
- attn qkv/proj: `1152 × 1152`
- MLP fc1: `4304 × 1152`, fc2: `1152 × 4304` (verify exact SigLIP intermediate).
- projector matmuls to the Gemma text dim (2560 for medgemma-4b).

Add each to `tools/rknpu_int8_geometries.json` with `model: "siglip-vit"` /
`"medgemma-proj"`. **Gate check each shape:** `cols%32==0`, `rows%16==0`,
`rows ≤ 65535`. Pad non-aligned dims (e.g. 588→608) — the padding contract must
match what the kernel packer zero-fills.

### A1. Host blob generation
`make gen-rknpu-int8-blobs` (already wired) picks up the new geometries.
`make rknpu-coverage` confirms `siglip-vit N/N`. No new tooling.

### A2. Kernel: route llm_vision matvecs through run_int8
`llm_vision.rs` currently calls `dot_f32_f16_neon` per row directly. Refactor the
per-matrix matvec helper (around `llm_vision.rs:449`) to call the **same
dispatcher** the text decoder uses — i.e. funnel through `matvec_q4`'s offload
arm (or a thin `vision_matvec` that constructs a `QuantTensor` + `MatvecOffload`
and tries `run_int8` first, NEON fallback on miss).

Blocker to resolve: vision weights are stored **f16**, but `run_int8` expects to
quantize from a Q4 `pack`. Options:
- (a) Add an INT8 weight path that quantizes f16→int8 once and caches in
  `Int8WeightEntry` (mirror of the Q4 packer but f16 source). Cleanest.
- (b) Pre-quantize vision weights to int8 in the host converter
  (`tools/mmproj_to_nxllm.py`) and store an int8 sidecar.
Prefer (a) — keeps the on-disk format stable, matches the LLM's runtime-quant model.

### A3. Activation quant + accuracy gate
Reuse `int8_pack::pack_input_int8` (per-call activation scale). Add a host
fidelity smoke (mirror `make smoke-llm`): run the SigLIP tower in NumPy
(f32 ground truth) vs the int8-emulated path; assert per-layer RMSE under
threshold (LLM used ~<0.01%). This catches quant drift before any hardware.

### A4. CLI + counters
The existing `npu_matvec_offloads`/`fallbacks` counters
(`cli.rs:30274`) already cover it since vision routes through the same
dispatcher. Confirm a vision inference bumps `offloads`.

### A5. Hardware validation (the real DoD — needs Orange Pi 5B)
- Boot `make image-orangepi-5b`, run a vision inference, confirm
  `offloads` climbs and output matches the CPU path within tolerance.
- Until then: HARDWARE-UNVERIFIED banner, same as the LLM INT8 path.

---

## 4. Track B — sketch (do not build yet)

- **B1 im2col:** new `src/kernel/conv_im2col.rs`; lower `Conv` in `onnx.rs`'s
  graph walk into im2col buffer + INT8 matmul; generate conv geometries.
  Risk: im2col memory at 896² × C_in; tile by output-row blocks.
- **B2 closed runtime:** out of scope for open-source posture; only if a
  specific cleared device model demands a conv backbone that B1 can't serve in
  latency budget. Requires FDA tool-validation plan for librknnrt.so.

Gate B work behind a written go/no-go after A5 silicon numbers exist.

---

## 5. Phasing & DoD

| Phase | Deliverable | DoD |
|-------|-------------|-----|
| A0–A1 | Vision geometries + blobs | `make rknpu-coverage` shows siglip-vit full; `make gen-rknpu-int8-blobs` clean |
| A2–A3 | Kernel routing + f16→int8 path + host fidelity smoke | `cargo check` clean; host RMSE under threshold; `cargo test-host` green |
| A4    | Counter/CLI confirmation | inference bumps `offloads` in emulation |
| A5    | **On-silicon validation** | Orange Pi 5B: offloads climb, output matches CPU within tolerance |
| B1*   | im2col conv spike | only after A5 go/no-go |

\* Track B is conditional.

---

## 6. Open questions for next session
- Exact SigLIP-So400m intermediate dim + MedGemma projector shapes (read pack header).
- Padding contract for non-32-aligned cols (588→608): who zero-fills, kernel or host.
- Whether to add a generic `vision_matvec` or overload the existing `matvec_q4`
  offload arm (avoid coupling vision to the Q4 pack format).
