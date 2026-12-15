# RKNPU2 INT8 Open-Source Matvec Generation (Orange Pi 5 / RK3588)

**Date:** 2026-05-31
**Status:** Design — pending review
**Owner:** Okyaz Eminaga
**Related memory:** `rknpu_opensource_regcmd_landscape_2026_05_31.md`,
`rknpu_driver_port_2026_05_16.md`, `rknpu_blob_staging_2026_05_17.md`

## 1. Summary & goal

Give NexusAI its first **fully open-source, end-to-end, hardware-validatable**
NPU matvec path on the Orange Pi 5 (RK3588 / RK3588S RKNPU2), with **no
dependency on the closed `librknnrt.so` runtime** and **no per-blob hardware
capture**.

The kernel-side RKNPU2 driver (`src/drivers/rknpu/`, `submit_and_wait`, IRQ
completion, blob lookup, `build.rs` baking) is already complete and
protocol-correct. The only missing piece is **regcmd generation** — the
instruction-stream bytes the NPU's PC unit consumes. Today
`assets/rknpu_matvec/` is empty, so every matvec falls back to CPU SDOT.

This design fills that gap for **INT8 matmul** (`RKNN_INT8_MM_INT8_TO_INT32`,
mode `2`) by porting the open-source, GPL-3.0 reference generator
[`mtx512/rk3588-npu`](https://github.com/mtx512/rk3588-npu) into a **host build
tool**, plus the Rockchip-documented INT8 tensor layout. INT8 is chosen over
INT4 because it is **fully specified in open sources** — there are **zero
unknown register constants** (unlike INT4, whose precision-field value is
unpublished). mtx512 ships a complete `gen_matmul_int8()` and a CPU-reference
validation test.

## 2. Background / current state

- **Blob format** (`src/drivers/npu.rs:2513`):
  `RknpuRegcmdBlob { rows, cols, row_bytes, mode, regcmd }`. `mode` follows the
  `rknn_matmul_type` enum (`2` = INT8_MM_INT8_TO_INT32, `10` = INT4_MM_INT4_TO_INT16).
- **Asset convention** (`build.rs:301`):
  `assets/rknpu_matvec/<rows>x<cols>x<row_bytes>_m<mode>.rknnblob`; `build.rs`
  parses `RxCxB_m<mode>` and emits the `RKNPU2_MATVEC_BLOBS` slice.
- **Dispatch** (`src/drivers/npu.rs:2579`): `lookup_rknpu2_matvec_regcmd` matches
  `rows/cols/row_bytes` and **hardcodes `Q4_MODE = 10`**, while the dispatcher
  `rknpu_run_llm_q4_matvec` (`:2613`) passes **fp16** input/output. This is an
  existing scaffolding contradiction (see §7) this work corrects.
- **Submit math** (`src/drivers/rknpu/job.rs:78`): `regcfg_amount = regcmd.len()/4`
  (32-bit words) → `pc_data_amount = (regcfg_amount + 4 + 4 - 1)/4 - 1`.
- **mtx512 reference** (verified by source inspection):
  - Generator lives entirely in `src/npu_matmul.c` + `include/npu_hw.h`.
  - `NPUOP(op,value,reg) = (op<<48) | (value<<16) | reg` — each op is a **64-bit
    word**. `gen_matmul_int8()` writes **108 ops** across CNA / CORE / DPU units.
  - Precision enum (`npu_hw.h`): `int8=0, fp16=2, int32=4, fp32=5`. Field is
    **3 bits** (`& 0x7`).
  - INT8 native tensor layout (from Rockchip's own `rknn_matmul_api.h`):
    A=`(K/16, M, 16)`, B=`(N/32, K/32, 32, 32)`, C=`(N/4, M, 4)` int32; K→32B,
    N→32B alignment.
  - Validation: `tests/matmul_int8.c` compares NPU output to a CPU int32
    triple-loop reference **on real RK3588** (no off-hardware oracle).

## 3. Non-goals (explicitly deferred)

- **INT4 / Q4 (mode 10/8).** Deferred to a follow-on; reuses this work's host
  tool + validation harness, plus a one-time discovery of the unpublished INT4
  precision constant (see landscape memory). Not in this spec.
- IOMMU port, multi-core dispatch, DVFS, SRAM/NBUF — all remain deferred per
  `docs/architecture/rknpu-llm-offload.md`.
- Replacing the existing `tools/rknpu_compile_matvec.py` capture path; it stays
  as the (closed-runtime) fallback. This adds an *open* generator alongside it.

## 4. Approach

Port mtx512's INT8 regcmd generator as a **standalone host build tool**, not
into the kernel. The kernel bundles only the emitted regcmd **bytes** (already
how `build.rs` works), so the **GPL-3.0 generator never links into the kernel**
— keeping the kernel's license clean. The host tool replaces the closed
`rknn-toolkit2` invocation in the blob pipeline with open code.

Primary implementation = **vendor mtx512's C generation code** (the
`npu_matmul.c` regcmd-build path + `npu_hw.h`, *excluding* the DRM/ioctl
submission in `npu_interface.c`, which NexusAI already replaces with its own
bare-metal `submit_and_wait`). Compiling the upstream C guarantees output
bit-identical to the validated reference. (Alternative considered: a Python
reimplementation in the existing `tools/` style — rejected as primary because
hand-porting 108 register-packing ops is error-prone; may be added later as a
secondary path gated by a golden-vector test against the C output.)

## 5. Architecture & components

### 5.1 Phase A — Host regcmd generator (no hardware)
New host tool `tools/rknpu_int8_gen/` (vendored GPL-3.0 mtx512 sources +
NexusAI driver):
- Inputs: a matvec geometry `(rows=N, cols=K, row_bytes)` and the INT8 layout.
- Output: `assets/rknpu_matvec/<N>x<K>x<row_bytes>_m2.rknnblob` — the raw regcmd
  byte stream.
- Reuses mtx512's `gen_matmul_task` + `gen_matmul_int8` + `weight_int8` +
  `feature_data` to build the 108-op stream; serialises the ops to bytes in the
  **exact word order/endianness** the PC unit fetches.
- **Self-validation (host-only):** (a) the int8 pack/descramble round-trip
  (`weight_int8` scatter → descramble) reproduces the input; (b) the emitted
  regcmd is byte-identical to upstream mtx512's output for its bundled
  `4×36×16`-class test geometry (golden vector).
- A `Makefile` target (`gen-rknpu-int8-blobs`) iterates the INT8 geometry set
  (§5.3) and writes all blobs.

### 5.2 Phase B — Kernel INT8 matvec path
- New `LlmInt8MatVecRequest` (or extend `LlmQ4MatVecRequest`) carrying int8
  activations + int8 weights + int32→fp16 output dequant scales.
- New dispatcher `rknpu_run_llm_int8_matvec` looking up **`mode = 2`**; reuses
  `submit_and_wait` unchanged.
- **w8a8 quantization:** quantize fp16 activations to int8 (per-tensor or
  per-token scale) and dequantize Q4_0 weights up to int8 (or consume
  pre-quantized int8 weights from Phase D); after the NPU int32 result, apply
  `act_scale * weight_scale` → fp16.
- **Fix the mode/precision contradiction** at `npu.rs:2587`/`:2613`: separate the
  int8 path (mode 2, int8 I/O) from the future Q4 path (mode 10/8, fp16 I/O); the
  current code conflates them.
- Host unit tests for the quant/dequant math (no hardware).

### 5.3 build.rs / geometry integration
- Add an **INT8 geometry set**: same model matmul shapes as
  `tools/rknpu_geometries.json`, but `row_bytes` recomputed for int8 weights
  (int8 row = `cols` bytes, aligned per the N/K rules) and `mode = 2`. Add as a
  parallel `"mode": 2` block (or a sibling file) so the existing mode-10 entries
  are untouched.
- `build.rs` already bakes any `*_m<mode>.rknnblob`; no build.rs change needed
  beyond confirming mode-2 files are picked up and reported in the coverage
  warning.

### 5.4 Phase C — Hardware validation (one-time, needs board)
On a real Orange Pi 5: run a known int8 matmul through `submit_and_wait`,
compare to mtx512's CPU golden vector. This is **validation, not discovery** —
INT8 is fully known, so a correct port should pass first time. Confirms the
regcmd byte/`PC_DATA_AMOUNT` convention (§7 risk #1) end-to-end.

### 5.5 Phase D — LLM wiring (needs board to measure)
Stage int8-quantized weights for NPU-equipped boards; route the matvec through
int8 NPU when a matching mode-2 blob is present, else CPU SDOT. Measure tok/s +
output quality vs. the CPU path. `llm status` reports mode-2 blob count.

## 6. Key interfaces & data formats

- **regcmd byte stream:** sequence of 64-bit NPUOP words (`op<<48|value<<16|reg`),
  little-endian, terminated by the `OP_ENABLE` op. Length must satisfy the
  `PC_DATA_AMOUNT` convention (§7 #1).
- **Blob filename:** `<rows>x<cols>x<row_bytes>_m2.rknnblob`.
- **INT8 tensor layouts:** A=`(K/16,M,16)`, B=`(N/32,K/32,32,32)`, C=`(N/4,M,4)`
  int32 — exactly as Rockchip's `rknn_matmul_api.h` documents.

## 7. Integration risks (must-resolve)

1. **regcmd word-size mismatch (highest risk).** `job.rs:78` computes
   `regcfg_amount = regcmd.len()/4` (32-bit), but mtx512 counts **64-bit** ops
   (its tests use `regcfg_amount = 112-8 = 104` ops). A 104-op stream is 832
   bytes → `len()/4 = 208`, not 104 — a **factor-of-2 discrepancy** that would
   make the PC unit fetch the wrong config-word count. Phase A/B must reconcile
   this: confirm against the GPL `rknpu_job.c` whether `regcfg_amount` is in
   32-bit or 64-bit units, and fix either the generator's emitted length or
   `job.rs`'s `PC_DATA_AMOUNT` math. Validated end-to-end in Phase C.
2. **Mode/precision scaffolding contradiction** (`npu.rs:2587` mode 10 vs fp16
   I/O) — corrected in Phase B.
3. **Licensing:** mtx512 is GPL-3.0; keep it strictly host-side (build tool),
   kernel bundles only output bytes. Confirm GPL-3 compatibility for a vendored
   `tools/` subtree; document provenance + license in `tools/rknpu_int8_gen/`.
4. **Geometry `row_bytes` derivation for int8** must match what the regcmd
   encodes (strides are baked into the stream) — derive both from one source.

## 8. Testing strategy

- **Host (buildable now, gates merge):**
  - int8 pack/descramble round-trip identity test.
  - Golden-vector test: emitted regcmd == upstream mtx512 output for a fixed
    geometry.
  - Quant/dequant math unit tests (w8a8, int32→fp16).
  - `cargo test-host` stays green; add the new tests to the existing suite.
- **Hardware (Phase C, needs board):** NPU output == CPU int32 reference for
  mtx512's golden geometry, then for one real model matmul shape.

## 9. Phasing — buildable now vs. hardware-gated

| Phase | Needs board? | Deliverable |
|---|---|---|
| A — host generator | No | Open int8 regcmd blobs + self-validation |
| B — kernel int8 path | No | int8 dispatch, w8a8 quant, mode fix, host tests |
| C — hw validation | **Yes** | Golden-vector pass on real RK3588 |
| D — LLM wiring | **Yes (measure)** | int8 NPU matvec in the LLM hot path |

Phases **A + B are fully buildable and testable today with no hardware**;
they produce the open generator, the kernel path, and host-validated
correctness of the math. C + D require an Orange Pi 5 and are validation/
measurement, not new unknowns.

## 10. Open questions

- Activation quantization granularity for w8a8 (per-tensor vs per-token) —
  pick during Phase B based on observed LLM accuracy.
- Whether to dequant Q4_0→int8 at load or stage native int8 weights (Phase D
  memory trade-off: int8 ≈ 2× Q4_0 footprint).
- Confirm the `regcfg_amount` unit (32- vs 64-bit) against GPL `rknpu_job.c`
  before finalising the generator's byte serialisation (risk #1).
