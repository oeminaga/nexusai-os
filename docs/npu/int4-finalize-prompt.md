# Finalize int4 mode-10 NPU offload: generate a complete regcmd

> Self-contained handoff prompt to resume/finish the int4 work in a fresh
> session. Paste the fenced block below as the opening message.

```
# Finalize int4 mode-10 NPU offload: generate a complete regcmd

## Goal
Get INT4 (mode-10, INT4×INT4→INT16) matvec working bit-exact on the RK3588 NPU
in DigiCyst, then wire it into the live LLM decode path. This is the last lever
from 9.5 → 15+ tok/s (decode is 98% DDR-bandwidth-bound on weight streaming;
int4 halves the weight bytes). Read the memory file `int4-npu-status` and
`docs/npu/int4-native-bitexact-selftest.md` FIRST — they have the full trail.

## What is already PROVEN on silicon (do not re-litigate)
- Nibble packing = `twos-low` (two's-complement, even k → low nibble), weight
  decode bit-exact.
- Sign handling, per-task compute, K-chunk reshape, and per-task CPU
  accumulation all bit-exact — verified via `npu int4-native-swsum-probe`
  (row0=[3,-3] row1=[3,-2], partials exact) on the rows the DPU writes.
- int4 precision/layout fields, all decoded: proc_precision=6,
  CNA_CONV_CON1=0x360, DCOMP OFF (0x1100/regnum/amounts=0), native weight layout
  (N/64, K/32, 64, 32), per-layer CVT scale (unity 0x00010000, no per-group
  scale buffer — WEIGHT_BYTES=rows*cols/2 exactly, the row_bytes=5600 filename
  is a red herring), K-split across tasks by kchunk (uneven, e.g. 8192+768).

## The blocker (root-caused, do not retry these)
Replaying the captured mode-10 blob is capped at 8 output rows — it's ONE DPU
output atom. The captured 63-op task ends at DPU_DST_BASE and is structurally a
single-atom op; the vendor writes all N rows via output-channel ITERATION
(CBUF/CACC bank setup + surface iteration) not present in the task. THREE
replay-and-patch approaches ALL fault the pipeline (TASK-DISPATCH-ERR): splicing
the DPU output tail (full or minimal) desyncs the PC register-group /
PC_REGISTER_AMOUNTS framing; MMIO pre-writing the geometry regs also faults. The
capture is NOT truncated (verified: driver's real regcfg_amount, 256KB buffer).

## The task: GENERATE, don't replay-and-patch
Port `tools/rknpu_int8_gen/vendor/npu_matmul.c` `gen_matmul_task` (a complete,
self-framed 108-op matmul regcmd generator — all CBUF banking, CACC, DPU output
iteration, PC framing) to Rust, parameterized by (rows=N, cols=K, output_pa,
input_pa, weight_pa), with the precision/layout fields set to the decoded int4
values above instead of the generator's fp16/int8 ones. Reference headers:
`tools/rknpu_int8_gen/vendor/{npu_matmul.c, npu_hw.h, npu_cna.h}`. The decoded
DPU output-config values are in `build_int4_dpu_output_tail()` in
`src/drivers/npu.rs` (kept as reference; currently unused).

Key adaptations vs the fp/int8 generator:
- CNA_CONV_CON1 (0x100C) = 0x360 (proc_precision=6, in_precision=6, conv_mode=0).
- Weight layout native N/64-K/32-64-32; WEIGHT_BYTES = rows*cols/2 (int4, no
  scale trailer); DCOMP block all 0.
- CVT scale = unity (per-layer, 0x00010000).
- Output is INT16 (mode 10), not fp32/int32 — check DPU_DATA_FORMAT
  (captured 0x38000006) and any int16 out-precision / surf_add scaling
  (surf_add = dst_surf_stride * elem_size; int16 = 2 bytes).
- The generator single-tasks (returns -1/-2 if CBUF exceeded). Our shapes exceed
  CBUF in K, so keep the proven multi-task K-split (per-task kchunk from the
  captured blob's descriptors, or recompute the CBUF bank split the generator
  does) and per-task CPU accumulation, but generate each task's regcmd complete
  (with the full DPU output tail + correct framing) so each writes all N rows.

## Verification harness (reuse/extend)
`npu int4-native-bitexact` / `npu int4-native-swsum-probe` already do:
constant-activation trick (out[n] = c·Σ_k W[n][k], K-order-independent), sparse
per-task weights, per-task partial dump, sum-vs-reference (out=n%7), nonzero
footprint + nz_idx (stride/atom detection), 4-packing sweep. Add a verb that
runs the GENERATED regcmd (not the captured blob) through the same checks.
Success = `pos=0` bit-exact AND `lasttask_nonzero ≈ rows*6/7` (all N rows
written, not just 8). Board loop: `make image-orangepi-5b-llm-bl31 &&
make flash-orangepi-5b-llm-bl31` (re-stage the gitignored
`1536x8960x5600_m10.rknnblob`+`.tasklens` into `assets/rknpu_matvec/` if the
harness still needs a bundled geometry to size against).

## After bit-exact passes
1. Wire the generated-regcmd path into `rknpu_run_llm_int4_native_matvec`
   (replace the captured-blob replay), keep per-task CPU accumulation.
2. Add int4 activation quant to the live decode path (llm_engine.rs:4550 area
   currently calls the mode-11 W4A8 path which librknnrt can't provide — route
   decode to the working mode-10 native path).
3. Generate for the TinyLlama fused shapes (6144×2048, 2112×2048, 2112×5632)
   — no capture needed once we generate.
4. Characterize the output clamp/scale for large values (real logits exceed the
   ±8192 range the 8-row tests stayed under).
5. Board-measure tok/s (target 15+); verify decode quality (W4A4 activation
   precision tradeoff).

## Constraints
- Board-iteration-heavy RE; commit each step, keep host+board `cargo check`
  green (features soc-rk3588,npu-rk3588,display-native-rk3588,gpu-mali-rk3588)
  and 1171 host tests passing.
- Diagnostic verbs only until a generated regcmd passes bit-exact on-board;
  don't touch the production dispatcher before that.
- The boot-freeze fix (a4b0e75) is already shipped/verified — separate concern.
```
