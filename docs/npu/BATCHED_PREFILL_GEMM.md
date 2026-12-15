# Batched-prefill GEMM (M>1) for the RK3588 NPU INT8 path

Status: **RUNTIME-SYNTHESISED CANDIDATE (2026-12-04), BOARD-UNVERIFIED.**
The old generated blobs remain a board-proven dead end, but a vendor capture
is no longer the only route.  `src/drivers/rknpu/int8_ork.rs` now derives
programs from the ISC-licensed oRKLLM/ork-driver INT8 implementation.  The
new dispatcher synthesises arbitrary M≤64, splits N over three NPU cores,
and uses full-K 1024-element chunks with exact i32 CPU accumulation for
Qwen's K=8960 down projection.  Attention is pooled for both NPU and CPU
prefill tiles, and short M tails no longer fall back to M=1.  The M=1 GEMV
decode path is unchanged.  `npu prefill-batch` remains default-OFF until
`npu int8-batched-selftest 8 full` and
`npu int8-batched-selftest 8 kchunk` pass on silicon and a real-prefill A/B
produces identical output.  The target is 300 prefill tok/s; it is not a
verified performance claim.

## Board run 1 of the synthesised path (2026-12-05, DigiCyst)

All three `npu int8-batched-selftest 8` forms timed out (`dispatch_err=1`,
6.0 s = grouped 3 s + sequential 3 s); no layout was tested.  Cause: the
submit length programmed `PC_DATA_AMOUNT` = 53, four entries short of the
op-enable entry (the template holds 108 register entries and no padding;
upstream submits `regcfg_amount=108`).  Fixed by `int8_ork::SUBMIT_BYTES`
(host test `submit_length_makes_the_pc_unit_fetch_the_op_enable_entry`).
`llm prefill-cpu selftest` failed on every value from (layer 0, pos 0,
elem 0), identically on two runs.  Unrelated to the timeouts: with the
hybrid CPU+NPU splits live (default since 2026-11-18) K and V come from the
CPU Q4 path, not the NPU W8A8 family the twin mirrors.  The selftest now
pins the splits off for its comparison.  Decode with hybrid on and twin
prefill are therefore two numeric families; gate step 3's token A/B must be
run with `npu pool hybrid off` to be a like-for-like check.

Also fixed off-board the same day, by reading the dispatcher against
upstream (all host-tested, none board-run):

- K=1536 was cut into 1024 + 512 and repacked on EVERY dispatch (28 MB for
  gate/up).  It is now one full-K task on the M=1 staging in place, the
  upstream full-K rule (`K % 512 == 0 && K <= 4096`, `int8_ork::full_k`).
- With that cut, N chunks past the first of a K-chunked shape read chunk 0's
  weights (the whole staged buffer was passed instead of the chunk's slice).
- The 8960-wide down projection is repacked ONCE per staged matrix
  (`npu::int8_kchunk_prepack`, 13.8 MB each, 385 MB of low heap for
  Qwen2.5-1.5B) instead of 13.8 MB of copy per dispatch.  If the heap cannot
  hold it the per-dispatch repack stays in charge: correct, far slower.
- New gate `npu int8-batched-selftest 8 fullk` (1536x1536): the only test of
  the scheduled full-K constants the real projections use.

## Board run 2 (2026-12-05, DigiCyst): jobs complete, output overlapped

With the padding fix every job completed (64x64 in 179 us, 1536x1536 M=8 in
5.3 ms, 1536x8960 in 21.4 ms) but only token 0 was right: 64x64 `full`
mm=448 of 512, `fullk` mm=10930 of 12288, `kchunk` mm=11228.  Cause: the
three per-core jobs were pointed at one interleaved [M][N] buffer with
DST_N_DIMS' high half set to the full row count as a "stride".  It is not a
stride (upstream `ork_regs.h`; every upstream caller passes stride == N), so
each core wrote a dense [M][split] block and the blocks overlapped.  A host
replay of that overlap gives exactly 448 mismatches on the `full` fixture.
Fixed: each core gets its own dense block and the CPU interleaves.

## Board run 3 (2026-12-05, DigiCyst, commit 0248b28a): first measurement

All gates pass bit-exact: `8`, `8 full` (winner rm/rm), `8 fullk`, `8 kchunk`,
`64 fullk`.  1536x1536 costs 5319 us at M=8 and 6393 us at M=64 (the
selftest's unstaged weight copy is in both), i.e. about 19 us per extra
token for this shape - roughly 94 tok/s NPU-bound for Qwen2.5-1.5B by that
slope.  Real prompt, `npu prefill-batch on`, hybrid on: `prefill tokens=98
reused=4 ms=1111 tok_per_sec=88.1` (CPU twin baseline about 32), decode
18.8 tok/s unchanged.  300 tok/s is NOT reached on the 1.5B and the slope
says this path cannot reach it there; a 0.5B-class model has about a quarter
of the matrix work.  Still open before default-on: the 20-token on/off A/B
with `npu pool hybrid off`, a 1024-token prompt, and low-heap headroom with
the planner and coder staged after the 385 MB prepack.

### Next lever: tokens per submit (unmeasured)

The "about 94 tok/s" ceiling above was wrong: upstream reports 178 tok/s on
Qwen3-1.7B (97% of the vendor runtime's 184), mainly from raising tokens per
submit to the schedule cap `mg_max * 64` (every submit re-streams the whole
weight; 1.6x on three cores at K=2048 there).  Caps: 320 at K<=1024, 192 at
K=1536, 128 at K=2048, 64 at K=4096.  In the tree, host-tested only:

- `npu prefill-batch m <n>` (RAM-only, default 64): tile size; the model's
  cap still applies (192 for Qwen2.5-1.5B).
- The 8960 tail chunk (768 columns) is zero-padded to a scheduled K=1024
  task, so the down projection no longer pins the cap at the unscheduled 64.
- Selftests accept m up to the shape cap.

Board sweep: `npu int8-batched-selftest 192 fullk`, `... 192 kchunk` (both
must PASS), then `npu prefill-batch m 128` / `m 192` and a fresh prompt
longer than the tile.

## 300 tok/s board gate

1. Run `npu int8-batched-selftest 8` and require the unique `rm/rm` layout
   winner, then run `npu int8-batched-selftest 8 full` and require zero
   mismatches.  This proves the basic M>1 cube and the duplicate CBUF patch.
2. Run `npu int8-batched-selftest 8 fullk` (1536x1536, zero mismatches), then
   `npu int8-batched-selftest 8 kchunk`.  This compares the complete
   1536×8960 result (three N slices, nine K chunks) against exact scalar i32
   and proves both weight repacking and partial accumulation.
3. Enable `npu prefill-batch on`, run `llm prefill-cpu selftest`, then compare
   at least the first 20 greedy tokens against `npu prefill-batch off` on the
   same fresh prompt.  Keep the path off on any mismatch.
4. Measure fresh 100- and 1024-token prompts with `reused=0`, separating
   one-time weight staging from steady-state prefill.  Record full TTFT and
   the corrected prefill rate: the existing console `computed` count includes
   the final prompt token whose forward pass is charged to decode.  The
   300 tok/s target means 3.33 ms per computed prompt token and 0.333 s for a
   100-token prefill; it is not established by host or QEMU tests.

## Historical generated-blob record

The `tools/rknpu_int8_gen` M>1 blobs were refuted on 2026-10-07.  Their
wiring remains below as the record of that failed approach; none of it is
consulted by the new runtime-synthesised dispatcher.

## CPU batched prefill (2026-10-31) — the shipped alternative

While the NPU M>1 tier waits on a vendor capture, prefill can be batched on
the CPU: `llm prefill-cpu on|off` (default ON again since 2026-11-02 by operator decision, ahead of the board evidence; it was ON for part of 2026-10-31, then OFF after the Orange Pi 5B 0.5B planner bench fell 6→4 planner-only passes on the first image carrying it — `llm prefill-cpu off` is the kill switch if the bench regresses) runs prompt prefill in 8-token
tiles through `src/kernel/q4_gemm.rs` — activations quantised once per tile
(per-32-block i8, same scheme as `matvec_q4_sdot_direct`), every Q4_0 weight
block decoded once and SDOT-ed against all 8 tokens, row tiles fanned across
the `llm_workers` pool.  Weight traffic per prompt token drops 8×.  It reuses
the `forward_tile_batched` tile loop (`cpu_mode`); tail tokens (< 8) and any
gate miss (non-resident pack, non-Q4_0, no FEAT_DotProd) fall back to the M=1
loop.  Host-pinned: batched == per-token bit-exact, NEON == scalar bit-exact
(`q4_gemm_tests` in `tests/kernel_unit_tests.rs`).  NOT yet board-measured; the
numeric path differs from NPU W8A8 prefill, so baked KV seeds
(`HOST_SEED_BACKEND_TAG` pinning) must be regenerated if it is enabled for them.
Attention and the SwiGLU/down-input prep are parallel too (2026-10-31): a
tile's K/V rows are all written first, then (token, head/group) attention
units fan across the pool on per-token `att`/`q_scaled` scratch
(`TileAttnCtx`, same kernels as the serial loop ⇒ bit-identical; `npu
attn-serial on` forces serial), and SwiGLU + gate gather + down-proj
quantisation run per row on the pool (`TileActQuantCtx`).  Still serial by
design: per-token bias/QK-norm/RoPE/KV write and the norm/residual passes
(a few µs per tile, below one pool dispatch), and the < 8-token tail.

## What the board runs proved

Run 1 (2026-10-06, DigiCyst): panic at `llm_engine.rs:9708` (Gemma-2-only
`post_attn_rms` sliced outside its non-empty guard — empty boxes on Qwen
packs; fixed via `llm_numerics::optional_layer_norm_weights`, host-test
pinned); one-hot sweep FAIL mm_rm=473/mm_il=474 of 512, first_got=7 —
multi-marker mixing ⇒ input cube is NOT [M][K].

Run 2 (2026-10-07): the 9-combo sweep {rm,km,kp}×{rm,il,np} failed EVERY
combination (one-hot mm 461–474/512; full fixture mm ≈510/512), and the
raw dumps (`npu int8-batched-selftest 8 dump` / `8 full dump`, committed
as `tests/fixtures/batched_dump_{onehot,full}.txt`) closed the question:

- **Decoded write map**: the hardware writes ONLY 16-byte atoms (4 int32)
  at 64-byte pitch — slots 16g..16g+3 for g=0..31, 128 of 512 logical
  accumulators — everything else is never written (or overwritten by
  ≥4:1 aliasing).  A correct M×N output cube is IMPOSSIBLE under the
  blob's baked DPU strides regardless of input packing.  The written
  atom contents are real MAC results (one-hot group g holds the
  sliding window s[2g..2g+3] of a period-11 marker-sum sequence with
  channel residues ≡ {0,1,4,8} mod 11 — markers mixed 4-per-row), so
  the COMPUTE runs; the addressing is wrong.
- **m=1 vs b8 blob register diff** (decoded offline): 10 of 112 slots
  change — feature_grains, datain_height, dataout_atomics, CNA
  surf_stride (0x0FFFFFFD→4), dma_height, core/dpu out height,
  dst_surf_stride (1→m), DPU cube/wdma height, SURFACE_ADD (8→m·8).
  NO weight-descriptor field changes (weights = M=1 TILED, confirmed).
- **The vendor generator's m>1 strides were never validated anywhere**:
  the in-tree vendor M=1 captures bake the SAME degenerate
  `surf_stride=0x0FFFFFFD` the formula emits at m=1 — i.e. the generator
  reproduces vendor M=1 conventions bit-exactly, and its m>1 extension
  (`line_stride=4`, `surf_stride=4*((m/4)-1)`) is untested guesswork.
- **Offline fit dead-end** (regression-pinned in
  `rknpu_int8_batched_fit_tests`): no bijective {rm,km,kp,ip}² truth
  reproduces the sweep grid; 700-combo stride families and split-plane
  searches fail; no {input×output×weight-read} member reproduces even
  the written atoms (best 309/512, zero-slot coincidence).

## The way forward: capture, don't generate

The vendor runtime's matmul API DOES support M>1 on real hardware (the
RKNN matmul path is used by real models) — the correct regcmd encoding
for batched INT8 must come from a **capture of a vendor batched matmul**,
exactly the route that resolved the mode-10 INT4 path.  See
`docs/npu/int4-type10-capture-runbook.md` (updated 2026-10-07 to require
an M>1 matmul capture).  Once a capture exists: decode its CNA/DPU stride
registers, add the input/output packing as an `Int8BatchedLayout` variant
(one line per index helper in `src/drivers/npu.rs`), and the landed
sweep (`npu int8-batched-selftest`) is the acceptance gate before
`npu prefill-batch` may arm.  The M·K ≤ 360448 CBUF ceiling and the
per-model M table below still apply to whatever the capture teaches.
`Int8BatchedLayout` variant (one line per index helper) → sweep PASS →
`npu prefill-batch on` → A/B (first 20 decoded tokens, on vs off).

## Why

Decode and prefill are today single-token **GEMV (M=1)** — every weight byte
feeds exactly one MAC then is discarded, so token time ≈ *weight bytes streamed
÷ NPU DMA rate* (~3.2 GB/s effective, ~6–15% of DDR). Prefill runs token-by-token
at ~335 ms/token (`llm_engine.rs` `generate()` prefill loop).

Batching prefill as an **M-wide GEMM** streams each N×K weight **once** and reuses
it across M tokens → the DPU MAC array becomes the limit instead of weight
streaming. Estimated **~30–80× time-to-first-token**. Weight DMA is unchanged;
only the activation (M×K) and output (M×N) grow.

## What is already done (verified on host)

`tools/rknpu_int8_gen` gained `--batch M`:

- `wrapper.c`: `params.m = batch` (was hardcoded `1`) — the vendor generator
  (`vendor/npu_matmul.c` `gen_matmul_int8`) already maps `m` into the CNA/DPU
  data-cube dims and all M-dependent strides (`datain_height = m`,
  `surf_stride = 4*((m/4)-1)`, `dst_surf_stride = m`). No vendor edit.
- `main.c`: `--batch M` CLI flag + constraint checks.
- `wrapper.h`: signatures + doc.

Verified:

- `--batch 1` output is **byte-identical** to the committed `64x64x64_m2` blob
  (zero regression to the live GEMV path).
- `--batch 8 64 64` emits a valid 112-slot blob whose sentinel offsets are
  **170 / 242 / 458 — identical to M=1**, proving the `.offsets` 3-address patch
  model is unchanged for batched blobs (batch stride is baked, not patched).

### M constraints (from vendor source)

| Constraint | Value | Source |
|---|---|---|
| M multiple of 4 (or 1) | required | `npu_matmul.c` `surf_stride = 4*((m/4)-1)` |
| M ≤ 2047 | 11-bit `datain_height` field | `npu_matmul.c` (`& 0x7FF`) |
| **M·K ≤ 360448** | feature tile ≤ 11 of 12 32 KB CBUF banks | `npu_matmul.c` fd_banks check |

The binding limit is **M·K ≤ 360448**. Per-model max M-tile (down_proj K caps it):

| Model | down_proj K | max M | practical tile |
|---|---|---|---|
| tinyllama | 5632 | 64 | **M=64** |
| qwen2.5   | 8960 | 40 | M=40 |
| gemma-2   | 9216 | 36 | M=36 |
| medgemma  | 10240 | 32 | M=32 |

A 256-token tinyllama prompt runs as 4 passes of M=64 → still ~64× weight reuse.

## Remaining wiring (LANDED 2026-10-06; M>1 blobs board-refuted 2026-10-07)

### 1. Blob asset naming + `build.rs` grammar

Extend the filename convention to `<N>x<K>x<row_bytes>_b<M>_m<mode>.rknnblob`
(M=1 blobs keep the existing `_m<mode>` name, no `_b`). In
`build.rs::generate_rknpu2_matvec_blobs` (the `split_once("_m")` parse), strip an
optional trailing `_b<M>` from `geom` before the `x`-split; default `batch=1`.
Add `batch` to the emitted `RknpuRegcmdBlob` literal.

> Note: a `_b<M>` file dropped in `assets/` on the *current* parser is skipped
> with a `cargo:warning` (fails closed — `parts[2]` = `"64_b8"` fails the u32
> parse), so it will not break the build, but is inert until this grammar lands.

### 2. `RknpuRegcmdBlob` / `Int8BlobShape` gain `batch: u32`

- `src/drivers/npu.rs` `struct RknpuRegcmdBlob` (+ mirrors in
  `tests/kernel_unit_tests.rs`, 4 copies — host-testable, run `cargo test`).
- `src/drivers/rknpu/int8_plan.rs` `struct Int8BlobShape`.
- Lookup (`lookup_rknpu2_matvec_regcmd`, `int8_chunk_blob`,
  `rknpu2_has_int8_matvec_blob`) gains an `m` match term; existing callers pass
  `m = 1`, so the GEMV path is untouched.

### 3. `tools/gen_int8_blobs.py`

Emit a batched tier: for the model's shapes, call
`rknpu_int8_gen --batch <M> <N> <K> <name>_b<M>_m2.rknnblob` with the per-model M
from the table. Skip shapes where M·K > 360448.

### 4. Kernel dispatch fork (`src/drivers/npu.rs`)

`rknpu_run_llm_int8_matvec_batched` — an M-aware fork of
`rknpu_run_llm_int8_matvec`. Deltas from the M=1 body:

- input DMA sized `m*cols` (not `cols`);
- output sized `m*rows*4` (not the M=1 `rows*8` flat-i32 alloc);
- regcmd lookup keyed by `(m, rows, cols)`;
- dequant loop over `m*rows` with a per-`m` `a_scale`.

The 3-address sentinel patch, submit, and poll are UNCHANGED (offsets verified
identical). 3-core / chunk tiling composes on top: each core does an M×(N/3) tile.

### 5. Golden self-test (the layout gate) — sweep + raw dump, verdict 2026-10-07

`npu int8-batched-selftest <m> [full] [dump]` (safe-mode visible) packs the
one-hot (or distinct-row full) fixture under EACH input hypothesis,
dispatches once per input hypothesis, and scores the readback under EVERY
output hypothesis, printing one `in=<..> out=<..> mm=<n>` line per
combination plus a PASS line with `winner_layout=` when exactly one combo
scores zero (the layout toggle auto-latches only on a unique winner).
`dump` prints the RAW m·64 int32 readback for offline fitting
(`tools/npu_batched_layout_fit.py`); the run-2 dumps are committed as
`tests/fixtures/batched_dump_{onehot,full}.txt`.

**2026-10-07 verdict: every sweep hypothesis FAILED on silicon** (grid in
the status section), and the vendor-source derivation below was REFUTED —
kept as the record of the primary hypothesis:

- CNA input cube: `datain_width = 1`, `datain_height = m`,
  `datain_channel = K`; vendor `feature_data()` packs int8 cubes as
  32-channel atom planes ⇒ hypothesised **input [K/32][M][32]**.
- DPU output cube with `dst_surf_stride = m`, `surf_add = m·8` ⇒
  hypothesised **output [N/32][M][32]** int32 planes.
- Both degenerate to the flat identity at m=1 — why GEMV never saw them.
- REFUTED: the dumps show 16-B write atoms at 64-B pitch (a stride
  pattern matching NEITHER plane map), with written values fitting no
  {input × output × weight-read} family member offline.  The vendor
  generator's m>1 stride formulas are degenerate at m=1
  (`surf_stride = 0x0FFFFFFD`, matching the real vendor M=1 captures
  bit-for-bit) and were never exercised at m>1 anywhere.

Hypothesis-set hygiene (host-verified): apparent m/4-blocked variants are
arithmetic aliases of the plane maps (`(mi/4)·128 + (mi%4)·32 ≡ mi·32`),
and genuinely interleaved m/4 maps alias (KPlane, NPlane) under the
one-hot probe's row-relabel symmetry — so the sweep set is exactly
{rm, km, kp} × {rm, il, np}, and the full fixture uses DISTINCT per-row
values (identical rows alias under row permutations).  All 9 truths
discriminate uniquely at m=4/m=8 in host simulation
(`rknpu_int8_batched_sweep_tests`) — the sweep is sound; the BLOB is what
failed.  Combos with a channel-major input (`in=km`) have no engine
`Int8BatchedLayout` variant yet — if one ever wins (capture-derived
blob), add the variant (one line per index helper); the selftest reports
`winner=unmapped-combo (NOT latched)` rather than latching a guess.

## Bring-up order

1. `make gen-rknpu-int8-blobs` variant with `--batch 8 64 64` →
   `assets/rknpu_matvec/64x64x64_b8_m2.rknnblob` (already generated to the session
   scratchpad for reference; offsets `170 242 458`).
2. Land build.rs grammar + `batch` field + lookup (run `cargo test` on the host
   mirrors to confirm the planner logic).
3. Land the dispatch fork + selftest + a `npu int8-batched-selftest` CLI verb.
4. Flash → `npu int8-batched-selftest 8` — the 3×3 sweep prints one
   `in=<..> out=<..> mm=<n>` line per combination; the unique mm=0 combo
   locks input+output byte order and auto-latches `npu prefill-batch
   layout`.  Then require bit-exact with `npu int8-batched-selftest 8 full`
   (the same gate the M=1 int8 bring-up used).  (**2026-10-07 verdict:
   ALL 9 combos failed on the generated blob** — the raw dumps prove the
   blob's baked output strides cannot produce a full correct cube; this
   step is now the acceptance gate for a future CAPTURE-derived blob,
   see "The way forward" above.)
5. ~~Generate M=64 model blobs; batch the prefill loop in `generate()`
   (`llm_engine.rs`) over the 5 projection matvecs (attention/KV stay per-token
   on CPU).~~ **Wired 2026-10-06** behind the default-off `npu prefill-batch`
   toggle: `generate()` resolves a per-model M once
   (`int8_plan::plan_batched_prefill_m` over the four projection shapes —
   fused-QKV, wo, fused gate/up, down), runs full M-wide tiles through
   `LoadedModel::forward_tile_batched`, and falls back per tail token to the
   M=1 GEMV loop (byte-identical when the toggle is off or a shape is
   unservable).  Acceptance on silicon: step-4 layout verdict, then A/B —
   `prefill-batch on` vs `off` must produce the same first 20 decoded tokens
   for a fixed prompt before the toggle may default on.

## Not addressed here (separate levers)

- **Recompute avoidance (prompt→response cache + KV prefix memoization)** —
  landed 2026-10-20 (`llm cache` / `llm kvmemo`; `src/kernel/prompt_cache.rs`,
  `src/kernel/kv_prefix_store.rs`; documented in
  `docs/architecture/llm-runtime.md` › Avoid-recompute caches). With M>1
  batched prefill refuted, not re-running prefill is the deployed prefill
  lever; if a capture-derived M>1 blob ever lands, the two compose (the
  caches shrink the prefill the GEMM would have to run).
- **INT4 (W4A8)** decode bandwidth halving — gated on the on-board W4A8 regcmd
  capture (`tools/rknpu_capture_w4a8.sh`); orthogonal to this.
- **Speculative decode** — reuses these same M>1 blobs to get decode (not just
  prefill) onto the batched path.
- **Padding trim** (~22% weight-DMA waste, mainly fused-QKV k/v). **Done for
  the decode GEMV path 2026-08-21**: `llm_fuse_plan::choose_fused_qkv_plan` +
  `int8_plan::plan_qkv_exact_3core_slices` pack k/v unpadded when the blob
  table serves each projection exactly (TinyLlama 6144 → 2560 fused rows,
  one projection per core); `int8_plan::plan_padded_multicore_rows`
  additionally re-balances the 4-chunks-on-3-cores stragglers (TinyLlama
  classifier 32000 → 33792 = 6×5632, two full 3-core waves).

## CPU int8 "NPU twin" tiles (2026-11-01)

The 2026-10-31 planner-bench regression was NOT a tile bug: under HVF
(no NPU, both paths CPU) `llm prefill-cpu off` and `on` produce identical
greedy output over a 90-token raw prompt + 48 tokens. On the board the
loss came from mixing numeric families inside one context — prompt K/V
from the CPU Q4×Q8 tile, every decode query from the NPU W8A8 path.

`src/kernel/int8_gemm.rs` (pure leaf, host-tested) is the fix: a batched
GEMM that reads the SAME staged native-tiled int8 weights decode uses
(`Int8WeightEntry::dma`, identity-mapped and CPU-cacheable), quantises
activations with the SAME per-tensor `pack_input_int8`, accumulates in
exact i32 like the DPU, and dequantises in `dequant_int32_slice`'s op
order — per token it is the NPU M=1 result. Inside a native tile a row's
32 columns are contiguous, so each K-tile is two SDOT loads (no gather).
`forward_tile_batched` picks it (`TileMode::CpuInt8Twin`) whenever decode
is NPU W8A8 (hardware backend, not force-CPU, no SmoothQuant, no W4A4);
otherwise the Q4 tile serves the CPU-decode family. `llm prefill-cpu
status` prints the mode and why.

Gate before the default flips back ON:

```
llm prefill-cpu selftest     # NPU M=1 vs twin tiles, bitwise K/V over every layer/position: PASS
llm prefill-cpu on
agent plan bench             # must hold the planner-only >=8/10 bar
```

### Whole-layer tiles (2026-11-01, same day)

The twin's tile is no longer 8 tokens: `cpu_twin_tile_max` sizes it from
a 64 MiB workspace budget (≈840 tokens on the 0.5B, ≈460 on the 1.5B)
and the generate loop takes `min(remaining, that)` — a 1,100-token
planner prompt is one or two tiles, and the remainder is a narrower tile,
never an M=1 tail. One layer therefore streams every weight byte from
DRAM once (vs once per 8 tokens). `int8_gemm` blocks row-block (L2-sized,
32–128 rows) × token-chunk (16) so both operands stay cache-resident;
attention inside the tile runs in 8-token sub-batches over the same
parallel units (the per-token score scratch would otherwise be ~190 MB).
The workspace is freed after every prefill. Numerics are unchanged
(per-token exact); `llm prefill-cpu selftest` now runs one 32-token tile.

Board 2026-11-01 20:41: `llm prefill-cpu selftest` on the 32-token whole-layer
tile → PASS (458,752 elements, 0 mismatches); decode after a twin prefill
11.7 tok/s (`attn=pool`, NPU-bound 60%). Default flipped back ON. The live
prefill counter now advances per layer inside a tile (it parked at the tile
start — "prefill 719/1122" — once tiles became whole-layer).

## Board run 4 (2026-12-05): tile 192 is correct, and tile size is not the limit

Selftests `8`, `8 kchunk`, `192 fullk` (npu_us=8352) and `192 kchunk`
(npu_us=47897) PASS on the 5B.  Prefill timings, Qwen2.5-1.5B, hybrid on:

| prompt tokens | tile | ms | tok/s |
|---|---|---|---|
| 8 | 64 | 135 | 59.2 |
| 12 | 64 | 168 | 71.0 |
| 19 | 64 | 239 | 79.3 |
| 98 | 64 (two tiles) | 1111 | 88.1 |
| 111 | 192 (one tile) | 1189 | 93.3 |

That is about 10 ms per token plus ~50 ms fixed, nearly independent of the
tile size, so the "tokens per submit" lever above is worth about 5% here.

Unmeasured follow-up, same day (host tests + 5B type-check only):

- The per-row quantise, dequant and output readback around every batched
  submit ran serially on the dispatching core, an A55 on this board.  They now
  fan over the worker pool (`tile_rows_pooled`, `batched_readback_row`); same
  bytes as the serial loops.
- `llm infer` prints `npu_ms` (time inside the NPU driver call), `wait_ms`
  (submit to DPU done only) and `submits` on the prefill line.  `ms - npu_ms`
  is CPU-side tile work, `npu_ms - wait_ms` is the driver's copies and cache
  sync.  Pick the next lever from these three numbers, not from an estimate.

## Board run 5 (2026-12-05): the limit was CPU work on the A55, not the NPU

Same board and model (DigiCyst, Qwen2.5-1.5B Q4 primary, hybrid on), prompt of
92 tokens, tile 192.  Each row is a separate flash of the working tree; none of
it is committed yet.

| change | prefill ms | tok/s |
|---|---|---|
| tile 192 only (run 4) | 1004 | 92.6 |
| per-row quantise / dequant / readback / activation on the worker pool | 414 | 221.8 |
| + norms and the per-token bias/RoPE/KV step on the pool | 381 | 240.9 |
| `npu prefill-batch rowpool off` (control, same image as the 414 row) | 1027 | 89.5 |

The first breakdown (`npu_ms=277 wait_ms=156` of `ms=1004`) showed 72% of the
prefill outside the NPU driver call.  The dispatching core on the RK3588 is an
A55 that is kept out of pool tiles (2026-11-17), and every per-token loop
around a batched submit ran on it: with 64..192 tokens a tile that is megabytes
per layer.  The largest single piece was the FFN activation (`silu(gate)*up`
plus the gather into the down input), pooled only for `TileMode::CpuQ4`.

`llm prefill-cpu selftest` PASS (458752 K/V values, 0 mismatches) with the
pooled per-token step; `npu int8-batched-selftest 192 fullk|kchunk` PASS.

Breakdown of the 381 ms run, as printed by `llm infer`:

```
prefill phases_ms norm1=0 qkv=18 tok=2 attn=22 wo=26 norm2=0 gateup=172 down=131 quant=12 npu=272 dequant=20
prefill driver_ms in=16 regcmd=57 wait=156 inval=13 readback=28
```

What the A/B switches showed (all bit-identical, RAM-only):

- `npu prefill-batch attn 8|32` (tokens per attention pool job): no difference.
- `npu pool spin on`: no difference.
- `npu prefill-batch inval pool` (invalidate in the readback rows): 378 vs
  381 ms, the time moves from `inval` to `readback`.  Default stays `serial`.
- The first prompt after boot pays ~230 ms once for the down-projection K-chunk
  prepack (628 ms vs 381 ms).

Open, in this order:

1. DONE, board 2026-12-05 (run 6 below): the output pre-zero skip.
2. `wait=156`: hardware time over 420 submits.  The down projection is 9 of
   the 15 submits per layer (K chunks of 1024).  The schedule allows K=2048
   for tiles up to 128 tokens and K=4096 up to 64, which would make it 5 or 3.
   Not built: the prepack layout is fixed at `K_CHUNK`.
3. Short prompts: ~100 ms floor (6 tokens = 103 ms), the 420 submits are
   issued whatever the tile width.

Method note: three estimates made by reading the code were wrong before the
timers existed (tile size as the main lever, attention job count, pool wake
latency).  Read `phases_ms` / `driver_ms` first.

## Board run 6 (2026-12-05): output pre-zero skip, 280 tok/s

Image 9ba4634e, tile 192, hybrid on.  Selftests `8`, `192 fullk`,
`192 kchunk` PASS with the pre-zero skipped (the default).

| prompt | ms | tok/s | driver_ms |
|---|---|---|---|
| 93 tokens, first after boot (prepack) | 569 | 163.1 | regcmd=16 wait=157 |
| 92 tokens | 328 | 280.3 | in=16 regcmd=15 wait=156 inval=13 readback=25 |
| 33 new tokens (64 reused), `outzero on` | 198 | 166.6 | in=5 regcmd=30 wait=90 inval=4 readback=25 |

- `regcmd` 57 -> 15 ms; total 381 -> 328 ms.  Output text identical to run 5.
- The 33-token run still costs 198 ms: two points (33 and 92 tokens) give
  roughly 110 ms fixed + 2.4 ms per token.  By that line a full 192-token tile
  would be ~330 tok/s.  NOT measured: the console line is capped at 512 bytes
  (`CLI_MAX_LINE`), about 110 tokens.
- Selftest `npu_us` is a first-run-in-boot cost, not a pooled-readback cost:
  12864 / 119279 us on the first run, 2403 / 13741 us on the repeat in the
  same boot.  This closes the open question from run 5.
- Decode unchanged: 52.6 ms/token, 19.0 tok/s.

## Default on, self-checked at model load (2026-12-05)

After the primary model's NPU weight warmup the kernel runs
`npu::npu_int8_prefill_self_arm(dim, hidden)`:

1. the 64x64 one-hot layout sweep (`npu int8-batched-selftest 8`),
2. `dim x dim` at the tile size (the `fullk` check),
3. `dim x hidden` at the tile size (the `kchunk` check),

each compared as exact i32 with the scalar reference.  All three pass: the
batched tier is on for that `(dim, hidden)` geometry and the console prints
`npu: batched prefill verified (1536x8960, bit-exact) and on, tile=192`.  Any
mismatch: `BATCHED PREFILL SELF-CHECK FAIL`, latched off for the boot, prefill
runs per token as before.  Default tile is now 192.

- Primary model only.  The 0.5B planner (dim 896, kv_dim 128) has no board run
  on the batched tile path and keeps per-token prefill.  MoE packs, the
  CPU-only coder slot, SmoothQuant and W4A4 were already excluded.
- `npu prefill-batch off` stops it for the boot (no re-arm on a model reload);
  `npu prefill-batch on` keeps its old meaning (every servable shape, needs the
  sweep to have passed).  `npu prefill-batch status` names a failed self-check.
- Build opt-out: `NEXUSAI_NPU_PREFILL_BATCH=0`.

Board-pending (nothing below has run on silicon):

1. The self-arm at boot: the `verified ... and on` line, and how long the
   check holds the boot (the first selftest run in a boot is the slow one).
2. A prompt longer than one tile (> 192 tokens) and one near 1000 tokens.
   Needs a prompt source other than the 512-byte console line.
3. Low-heap headroom after the ~396 MB down-projection prepack with planner
   and coder resident (`llm status` / `npu status` after the first prompt).
4. Token A/B against per-token prefill with `npu pool hybrid off`.

## Pipelined K chunks (2026-12-05, BOARD-UNMEASURED)

Two ideas for the last 21 ms to 300 tok/s at 92 tokens were dropped after
checking them against run 6:

- Wider K chunks (9 -> 5 down-projection submits).  The time follows weight
  bytes, not submit count: `192 kchunk` / `192 fullk` = 13741 / 2403 us = 5.7,
  the byte ratio is 5.8, and a whole 64x64 dispatch costs 62 us.  At most
  ~7 ms for a second prepack layout.
- Serial readback for small tiles: only helps below ~40 tokens.

What the dispatcher did do is take turns: pack input, wait for the NPU,
invalidate, read back, nine times per down projection, with the NPU idle
during the CPU steps and four A76 idle during the wait.  Now the input and
output scratch are leased as two halves and, while the NPU runs chunk k, the
pool reads chunk k-1 back and packs chunk k+1 (`with_primary_side`).  Chunk
order per accumulator is unchanged, so the result is the same i32.

- `npu prefill-batch pipeline on|off` (RAM-only, default on).
- Checked twice: by the load-time `kchunk` self-check, and again from `kmain`
  once the worker cores are online (`npu: batched prefill pipeline verified
  with the pool live`); a mismatch there switches only the pipeline off.
- Expected from run 6's numbers: the down projection holds about 40% of
  `inval + readback` (38 ms) and two thirds of `in` (16 ms), so roughly 20 ms
  at 92 tokens.  An estimate; read `down=` in `phases_ms` with the switch on
  and off.  With it on, `driver_ms` books the overlapped work under `wait`.
- Not done: the same overlap across the four N chunks of gate/up (engine
  level, not covered by the driver selftest).

`llm infer [max] @x<N> <text>` repeats the text N times (2..16) so a prompt
longer than the 512-byte console line can be timed.

## Board run 7 (2026-12-05): default-on image 65cc2511

Boot self-check passed after the fresh-buffer flush (batched prefill on with no
commands typed).  Tile 192, hybrid on.

| prompt | pipeline | ms | tok/s | notes |
|---|---|---|---|---|
| 92 tokens | on | 319 | 287.5 | down=105, in=11 inval=7 readback=19 |
| 92 tokens | off | 341 | 269.2 | down=132, in=23 inval=13 readback=29 |
| 178 tokens (`@x2`) | on | 607 | 292.8 | attn=75 dequant=47 |
| 694 tokens (`@x8`) | on | 3177 | 218.3 | attn=1050 of 3177, submits=1680 |
| 10 tokens | on | 105 | - | one-tile floor, wait=59 |

- The pipeline is worth 22 ms at 92 tokens (as estimated).  300 tok/s is not
  reached: best 292.8.
- My "long prompts pass 300" extrapolation was WRONG.  Attention is CPU work
  that grows with the square of the prompt: 22 ms at 92 tokens, 75 at 178,
  1050 at 694 (a third of the whole prefill).  Past ~200 tokens attention is
  the limit, not the NPU.
- Same boot: `agent plan bench` (primary author, ~1100-token plan prompts)
  gives 5 pass + 4 clause-assisted + 1 tools-denied with batched prefill ON
  and with `npu prefill-batch off`, and all ten plans are byte-identical
  between the two runs.  Batched prefill does not change plan output.  (The
  last recorded score was 7 + 3 + 0; that difference predates this work.)

## Decode is not helped by any of this

`npu status` after a 100-token decode on the same image: 52.5 ms/token,
`npu_bound_pct=85`, `mv` 49.2 ms, everything outside the matvecs about 5 ms.
The hybrid FFN call moves 15.7 MB int8 on the NPU plus the Q4 half on the
workers in 781 us, about 30 GB/s combined, which is the shared DRAM ceiling
measured with `membench mix` on 2026-11-17.  Decode streams every weight once
per token (M=1), so it is bound by bytes per second, not by CPU steps.

Levers that remain for decode, none built:

- A faster memory path.  The NPU's memory rate follows `aclk_center_root`
  (board-verified 2026-11-17: 351 -> 594 MHz took decode from 7.84 to 11.98
  tok/s).  594 MHz is as far as the current PLL settings reach: this boot
  chain leaves GPLL at 594 MHz and CPLL at 750 MHz, half of what Linux
  programs (1188 / 1500).  Going further means reprogramming those PLLs.

  A PLL (phase-locked loop) is the circuit that multiplies the board's 24 MHz
  crystal up to the high frequencies the chip runs on.  The RK3588 has several
  (GPLL, CPLL, NPLL, ...); each feeds many consumers through dividers.  GPLL
  and CPLL here also clock the SD card, the console UART and the display, so
  every divider that hangs off them has to be rescaled in the same step or
  those devices run at twice their rate.  A wrong value can hang the board
  until it is power-cycled, which is why this is not attempted casually: it
  would be a RAM-only switch, off at boot, tested one consumer at a time.
- Fewer weight bytes per token (a 4-bit NPU weight path; see the int4 notes,
  not available today).
- A76 above 1800 MHz for the CPU half of the splits (needs a thermal driver).

## Long prompts: token-blocked attention (2026-12-05, board-unmeasured)

Board run 7 (5B, Qwen2.5-1.5B, pipeline on): 92 tokens 287.5 tok/s,
178 tokens 292.8, 694 tokens 218.3.  The NPU phases stay linear
(gate/up + down about 2.5 ms per token at every length); attention does
not: 22 ms, 75 ms, 1050 ms of 3177 ms.  Each (token, KV group) pool job
streamed the group's whole K prefix and then its whole V prefix alone.

`tile_attn_block_unit` (`llm_engine.rs`) gives a pool job 4 consecutive
tokens and walks the positions in 64-row blocks, so a block of K or V rows
serves all 4 tokens while it is in L1.  Same kernels, same per-token
arithmetic order; host test `tok_block_matches_per_token` is bit-exact.

A/B on one boot: `npu prefill-batch attn-block 0` (old jobs) against the
default `4` (range 0..8), same `llm infer 20 @x8 ...` prompt, compare
`attn=` in `prefill phases_ms`.  The output text must not change.
