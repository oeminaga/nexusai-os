# NPU Decode Phase Instrumentation Design

## Goal

RK3588 LLM decode currently runs at ~3 tok/s (331 ms/token). Board telemetry
proves the NPU is **not** the bottleneck: `npu status` reports
`npu_bound_pct=30` (`npu_us ≈ 101 ms/token`), leaving **~230 ms/token (70%)
outside NPU dispatch and currently unattributed**.

Before optimizing, add read-only phase timers to `forward_token` so we can see
exactly where the 230 ms goes, then choose the right optimization with data
instead of guessing. This spec covers instrumentation only — no change to the
forward path's behavior or numerics.

## Background / Evidence

From a live board run (TinyLlama-1.1B-chat-q4, 22 layers, dim=2048, hidden=5632,
32 heads / 4 kv-heads):

- `LLM decode ms_per_tok=331.6 tok_per_sec=3.0`
- `decode: us_per_token=331628 npu_us=4159100/41≈101441 npu_bound_pct=30`
- `matvec npu=14096 par_sdot=0 sdot=0 scalar=0` — every matvec runs on the NPU,
  zero CPU fallback.
- `qkv_fused attempts=2794 hits=2794` — fused QKV already active at 100%.
- `int4_probe_miss=11302` — confirmed cheap: `run_int4` early-outs at the blob
  pre-filter (`llm_engine.rs` ~4108) before any staging. **Not a cost.**
- INT8/fused weights are DMA-cached after warmup (`llm_engine.rs` ~3995) — **no
  repeated weight memcpy.**
- Attention is already NEON + `parallel_for_each` across heads with an f16 KV
  cache (`llm_engine.rs` ~2902) — already well-tuned.

Rough arithmetic says the known CPU ops (attention, norms, RoPE, dequant) should
total tens of ms, not 230. A large share of the 70% is therefore suspected to be
**inter-dispatch overhead not counted inside `npu_us`** (reset settle, cache
maintenance, 3-core strobe/poll) and/or **CPU↔NPU serialization stalls**. The
instrumentation must be able to distinguish "CPU compute" from "unattributed
gap".

## Non-Goals

- No reordering, fusion, pipelining, or algorithm change to `forward_token`.
- No numeric changes; output must stay bit-identical.
- No new NPU dispatch paths.
- Not committing to a follow-up optimization here — that decision is made after
  reading the breakdown.

## Timing Primitive

Reuse `crate::arch::aarch64::counter_value()` (CNTVCT) and the CNTFRQ→µs
conversion already used by `npu::npu_dispatch_us_total()` (`npu.rs:3851`). Each
read is a single `mrs`; roughly 15 reads/layer × 22 layers ≈ 330 reads/token is
negligible against a 331 ms token.

On non-aarch64 builds, `counter_value()` / the phase helpers compile to a
zero-cost stub so host builds are unaffected.

## Phases

Accumulate per-bucket tick counters across a whole decode run, mirroring the
existing `NPU_DISPATCH_TICKS` static-atomic pattern. NPU dispatch time is
already captured by `npu_us`, so buckets cover the non-NPU work only:

| Bucket         | Wraps                                                        |
|----------------|-------------------------------------------------------------|
| `attn_compute` | the `parallel_for_each` attention (QK · softmax · V); excludes the QKV matvec |
| `norm`         | both per-layer RMSNorms + the final norm                    |
| `rope`         | RoPE rotation of q/k                                         |
| `quant`        | int8 activation packing before each matvec                  |
| `dequant`      | int32→f32 of each matvec output + residual adds             |
| `sample`       | final logits handling / argmax                              |
| `misc/gap`     | **derived**: `wall − npu_us − Σ(above buckets)`             |

`misc/gap` is the decisive signal:

- **Large `misc/gap`** → the 230 ms is overhead / serialization → pursue
  CPU↔NPU overlap (pipelining) or per-dispatch overhead reduction.
- **Large `attn_compute` / `dequant`** → it's CPU compute → targeted SIMD /
  wider parallelism, or offload that op to the NPU.

## Data Structures

- One static array of `AtomicU64` tick counters (one per non-derived bucket) in
  `src/kernel/llm_engine.rs`, next to the existing matvec-path counters.
- A small enum or index constants naming the buckets.
- A `#[inline]` helper pair: `phase_start() -> u64` (reads the counter) and
  `phase_add(bucket, start)` (adds `counter_value() - start` to the bucket).
  On non-aarch64 both are no-ops.

## Instrumentation Points in `forward_token`

Wrap each region with `let t = phase_start(); … ; phase_add(BUCKET, t);`:

- token-embedding dequant → `dequant` (once/token, minor, but attributed rather
  than left in the gap so the gap stays a clean "unattributed overhead" signal)
- pre-attn RMSNorm and post-attn RMSNorm and final norm → `norm`
- int8 activation pack sites → `quant`
- RoPE loop → `rope`
- `parallel_for_each` attention call → `attn_compute`
- each matvec output int32→f32 dequant + residual add → `dequant`
- final logits / argmax → `sample`

The QKV / wo / MLP matvecs themselves are **not** wrapped — their time is
already in `npu_us`. Only the CPU work bracketing them is timed.

## Reset Semantics

Reset all buckets at the start of each `generate`, using the same snapshot point
that already captures `npu_us_before` (`llm_engine.rs:7038`). The reported
breakdown then reflects the **last run**, not lifetime totals — matching how
`decode: us_per_token` is already presented.

## Surfacing

Extend the `npu status` decode block with one line per bucket:

```
  phases: attn=<us>/<pct>% norm=<us>/<pct>% rope=<us>/<pct>% quant=<us>/<pct>% \
          dequant=<us>/<pct>% sample=<us>/<pct>% gap=<us>/<pct>%
```

Values are per-token (bucket_us_total / tokens) and percent of `us_per_token`.
The seven buckets plus `npu_bound_pct` should sum to ~100%.

## Error Handling / Safety

Timers are pure reads with no control-flow effect. A wrapped region that returns
early (e.g. `?` on a decode error) simply skips its `phase_add` — acceptable,
since a failed token is not part of a throughput measurement. No locks, no
allocation, no effect on numerics or dispatch.

## Testing

Host:

- Build compiles on the non-aarch64 host with the zero-cost stub.
- Optional unit check: percent formatting handles a zero-token / zero-wall case
  without divide-by-zero.

Board:

```
npu offload on
llm infer 128 hello
npu status
```

Success: the new `phases:` line appears, buckets are non-zero, and
`Σ(buckets) + npu ≈ wall` (within a small rounding/uninstrumented remainder).
The breakdown then drives the optimization decision (pipeline vs targeted CPU
work vs NPU squeeze), which is out of scope for this spec.

## Expected Impact

No throughput change from this spec. Its output is the per-bucket breakdown that
tells us whether the 230 ms/token is CPU compute or unattributed overhead, so the
next change targets the larger half instead of the already-small 30% NPU share.
