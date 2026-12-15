# 3-Core and Fused QKV NPU Offload Design

## Goal

Improve RK3588 LLM decode throughput by attacking the two measured NPU bottlenecks:

- the current INT8 path uses only one of the three RKNPU2 cores;
- the decoder submits `wq`, `wk`, and `wv` separately for every layer.

Current board telemetry shows `npu bench-matvec` takes about 9-10 ms per pre-staged INT8 submit, while larger row counts add only modest time. 3-core row-slice dispatch should improve one full matvec's effective latency. Fused QKV should reduce the number of attention projection submits.

## Non-Goals

- Do not change model numerics beyond existing INT8 offload behavior.
- Do not change IRQ completion or polling behavior.
- Do not require INT4/mode-11 blob coverage.
- Do not remove the existing separate `wq`/`wk`/`wv` fallback.

## Current Path

`LoadedModel::forward_token` runs seven matvecs per layer:

- `wq`
- `wk`
- `wv`
- `wo`
- `w1`
- `w3`
- `w2`

`matvec_q4` tries NPU INT4, then NPU INT8, then CPU parallel SDOT. The INT8 path already supports a layer-slice view: it shifts the source offset by `row_start * row_bytes`, stages a per-slice DMA weight cache, and dispatches a single `rows x cols` matvec.

The RK3588 memory map already defines all three RKNPU2 core bases and per-core MMU banks:

- core 0: `0xFDAB_0000`
- core 1: `0xFDAC_0000`
- core 2: `0xFDAD_0000`

The current job path still serializes all work through one mailbox and one selected base.

## Proposed Path: Stage 1, 3-Core INT8 Row-Slice Dispatch

Add a 3-core dispatch path for `rknpu_run_llm_int8_matvec` when a request can be split into three 32-aligned row slices.

For a request with `rows x cols`, split rows approximately evenly across three cores:

```text
core 0 -> rows 0 .. a
core 1 -> rows a .. b
core 2 -> rows b .. rows
```

Each slice must:

- have a bundled mode-2 INT8 regcmd blob, either exact or chunkable through the existing blob lookup rules;
- start on a 32-row boundary;
- use the same input PA;
- use a weight PA offset of `slice_start * row_bytes`;
- use an output PA offset of `slice_start * 4`.

The first implementation should be conservative:

- use all three cores only when all three slices are valid;
- otherwise use the current single-core path unchanged;
- keep the existing CPU fallback behavior unchanged;
- keep the benchmark command shape unchanged so `npu bench-matvec 2048 2048 64` remains comparable.

### 3-Core Submit Mechanics

Introduce a multi-core submit helper that accepts up to three independent `(base, regcmd, regcmd_pa, input_pa)` jobs and waits for all of them.

Required changes:

- replace the single global `MAILBOX_BUSY` in `src/drivers/rknpu/job.rs` with per-core mailbox state, or add a separate multi-core lock that claims all three cores for the duration of a grouped dispatch;
- bypass MMU banks for every core used, not only core 0;
- program each core's PC unit with that slice's patched regcmd PA;
- poll each used core's completion status until all report DPU done or any times out;
- on timeout, release every claimed mailbox and return `Err(())` so the caller re-arms reset and falls back.

The implementation does not need true async execution in the scheduler. It only needs to strobe all selected cores before entering the wait loop, then poll all selected cores in one blocking function. That is enough to overlap NPU execution across the three hardware cores.

## Proposed Path: Stage 2, Fused QKV Offload

Add a fused QKV helper used from `forward_token` before the existing three separate calls.

The helper attempts one stacked INT8 NPU matvec:

```text
input: xb[dim]
weights: [wq(layer); wk(layer); wv(layer)]
output: [q; k; v]
```

If it succeeds, `forward_token` skips the three separate projection calls. If it fails, `forward_token` runs the existing `wq`, `wk`, and `wv` calls unchanged.

The fused helper must only run when all conditions hold:

- NPU offload is enabled.
- Backend is hardware accelerated.
- `q_dim`, `kv_dim`, and `cols` are 32-aligned.
- The fused row count `q_dim + kv_dim + kv_dim` is at least `MIN_NPU_MATVEC_ROWS`.
- The fused row count has a bundled mode-2 INT8 blob.
- A fused weight cache entry exists or can be staged.

## Fused QKV Weight Staging

Because `wq`, `wk`, and `wv` are separate tensors, the fused path needs its own cache entry keyed by:

- `wq.offset + layer * q_dim * wq.row_bytes`
- `wk.offset + layer * kv_dim * wk.row_bytes`
- `wv.offset + layer * kv_dim * wv.row_bytes`
- `q_dim`
- `kv_dim`
- `cols`

On first use, the cache packs rows into one contiguous DMA buffer in this order:

```text
0 .. q_dim                 -> wq rows
q_dim .. q_dim+kv_dim      -> wk rows
q_dim+kv_dim .. fused_rows -> wv rows
```

Each packed row keeps its own `w_scale`, matching the existing INT8 dequant path.

## Fused QKV Output Split

The NPU writes one int32 output vector of `fused_rows`.

After dispatch:

- rows `0..q_dim` dequantize into `q`
- rows `q_dim..q_dim+kv_dim` dequantize into `k`
- rows `q_dim+kv_dim..fused_rows` dequantize into `v`

The existing Qwen bias-add block remains after projection and still applies to the split `q`, `k`, and `v` buffers.

## Error Handling

Both optimizations must be fallback-safe.

The 3-core INT8 dispatcher returns `Err(())` on any grouped dispatch failure. The caller then uses the existing single-core path or CPU fallback, depending on where the failure occurs.

The fused QKV helper returns `false` on any miss or failure:

- unsupported geometry
- missing INT8 blob
- DMA allocation failure
- source read/pack failure
- NPU dispatch failure

`forward_token` then executes the existing three projection matvecs. This keeps correctness and boot compatibility independent of fused-path support.

## Testing

Add host-side unit coverage for the fused cache/output logic without requiring RK3588 hardware:

- Split representative row counts into three 32-aligned slices and verify the generated weight/output offsets.
- Reject row counts that cannot be split into valid bundled geometries.
- Pack three small synthetic Q4 tensors into one fused INT8 buffer and verify row order.
- Dequantize a synthetic fused int32 output and verify it splits into `q`, `k`, and `v` correctly.
- Verify the helper rejects non-aligned or out-of-range geometry and would fall back.

Hardware verification after Stage 1:

```sh
npu bench-matvec 2048 2048 64
npu bench-matvec 4096 2048 32
npu bench-matvec 5632 2048 32
```

Success for Stage 1 is lower effective `us/submit` for full matvec requests with equal output correctness.

Hardware verification after Stage 2:

```sh
npu status
npu offload on
llm infer 128 hello
npu status
```

Success for Stage 2 is a lower `npu_matvec` delta per token and improved `tok_per_sec`, with no output regression relative to the current INT8 offload path.

## Expected Impact

Stage 1 should reduce the effective latency of a full INT8 matvec by using all three RKNPU2 cores. The realistic gain depends on how much of the current 9-10 ms path is hardware execution versus MMIO/poll/setup overhead.

Stage 2 changes the attention projection path from three submits per layer to one submit per layer. For a TinyLlama-style decoder, that reduces the layer submit count from about seven to five when the fused path is active, a roughly 28% reduction in fixed submit overhead for eligible layers.

The two stages are complementary: 3-core dispatch makes each eligible matvec faster; fused QKV reduces how many eligible matvecs are submitted.
