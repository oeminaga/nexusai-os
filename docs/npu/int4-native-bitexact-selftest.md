# RKNPU2 native INT4 (mode-10) bit-exact selftest

Status: 2026-07-19. The numerical-correctness gate for the native
INT4×INT4→INT16 (mode 10) multi-task dispatcher. The dispatch *mechanism* was
already board-proven (see [[int4-npu-status]] / the multitask capture docs);
this is the harness that checks the *arithmetic*, and the board results that
narrowed the remaining work to a single bug.

CLI verb: **`npu int4-native-bitexact`**
Code: `src/drivers/npu.rs` — `npu_int4_native_bitexact_selftest`,
`npu_int4_native_bitexact_sweep`; `src/kernel/cli.rs` —
`write_npu_int4_native_bitexact`.

---

## 1. Why a special harness is needed

A normal matvec selftest packs known weights + known activations and diffs the
output against a CPU reference. For native mode 10 that is blocked on an
unknown: the exact **activation K-layout** (how the packed int4 activation bytes
map to reduction-dimension positions) is not reverse-engineered.

**The constant-activation trick sidesteps it.** Set every activation to the same
value `c`. Then

```
out[n] = c · Σ_k W[n][k]
```

is **independent of the order/position of k** — so a wrong activation K-layout
cannot affect the result. The row sum is analytically known and isolates exactly
the pieces we *can* control: weight packing, sign handling, the per-layer CVT
scale, N (output-row) mapping, and gross compute.

### What it can and cannot detect

| Detects | Does NOT detect |
|---|---|
| Wrong nibble sign/encoding | k-position mapping (row sum is permutation-invariant) |
| Wrong per-layer CVT scale | — that's the activation-layout problem, deliberately isolated out |
| Wrong N (output-row) mapping/permutation | |
| Gross compute failure / no accumulation | |

## 2. The test vectors

**SPARSE weights** — one nonzero column per K-chunk task (see §4: full-K
constant weights overflow the DPU output clamp):

- `W[n][k]` is nonzero only at the **first column of each task's K-chunk**
  (`k_local == 0`); everything else is 0.
- task0's nonzero = constant `+3`; every later task's = `(n%7) − 3` (spans
  negatives → sign handling exercised).
- Activations: constant `c = 1` (trivially in the valid int4 range `[−8, 7]`).
- Reference: `out[n] = c · Σ_task contribution_task(n)`. For the bundled 2-task
  `1536×8960` blob that is `c · (3 + ((n%7)−3)) = c · (n%7)` ∈ `[0, 6]` — tiny,
  well clear of any output clamp, and a dropped task shows as a missing term
  (only task0 ⇒ `out = 3`; only task1 ⇒ `out = (n%7)−3`).

Weights are packed per task into that task's own contiguous native
`(N/64, Kchunk/32, 64, 32)` block via `store_int4_selftest_nibble` +
`Int4SelftestLayout::NativeN64K32`, matching how the dispatcher offsets each
task by its accumulated `weight_bytes`. All four nibble packings
(`twos`/`offset` × `low`/`high`) are swept because the mode-10 sign convention
was not board-confirmed.

**Buffer sizing gotcha:** `int4_request_lengths_ok` validates
`weights_len ≥ rows·row_bytes` using the filename's `row_bytes` (5600 for
`1536×8960`), even though the hardware only DMAs `rows·cols/2` (= the summed
per-task `weight_bytes`, 6,881,280). So the weight buffer is allocated
`rows·row_bytes` and the per-task native blocks are packed into the leading
`rows·cols/2` region; the tail is unused padding.

## 3. Reading the output

Each packing prints: `PASS`/`VALUES-OK-ROWS-PERMUTED`/`FAIL`/`DISPATCH-ERR`,
`pos=` (positional mismatch count), `mset=` (1 if the sorted output multiset
equals the sorted reference), and `bad_row`/`got`/`exp` for the first mismatch.

- `pos=0` → **bit-exact PASS**; that packing is the production nibble encoding.
- `pos>0 mset=1` → compute correct, output rows **permuted** (an N-mapping to
  reverse-engineer next).
- `pos>0 mset=0` → arithmetic/sign/scale wrong for that packing.
- `DISPATCH-ERR ticks≈8` → returned before submit (a validation failure, not a
  hardware result). A real dispatch is ~10⁶ ticks.

## 4. Board results 2026-07-19

Run on DigiCyst, bundled `1536×8960×5600_m10` blob (K split 8192 + 768):

```
twos-low:    FAIL pos=1317 mset=0 bad_row=0 got=-2304  exp=-26880 ticks=2032023
twos-high:   FAIL pos=1317 mset=0 bad_row=0 got=-2304  exp=-26880 ticks=338287
offset-low:  FAIL pos=1315 mset=0 bad_row=1 got=-32256 exp=-17920 ticks=338200
offset-high: FAIL pos=1315 mset=0 bad_row=1 got=-32256 exp=-17920 ticks=338144
```

Two findings, both decisive:

1. **The nibble packing is `twos-low`, and weights decode bit-exactly.**
   Row 0 expects `8960·(−3) = −26880` but got `−2304`, which is *exactly*
   `768·(−3)`. `768` is task1's K-chunk width. And `pos=1317` is exactly
   `1536 − 219`, where the 219 matching rows are those with `w(n) = 0`
   (`n%7 == 3`), for which both partial and full sums are 0. So the weights are
   read with the correct sign and value — the offset packings are just wrong
   encodings (garbage/saturated `−32256`).

2. **The remaining bug: K-chunk partials overwrite instead of accumulate.**
   Output carries **only task1's 768-column partial**; task0's 8192-column
   contribution is lost. The captured program splits K across tasks and the
   partials must sum. Root cause: `ensure_npu_reset_once()` was pulsing a real
   NPU reset *between* tasks inside the dispatch loop, wiping the DPU/CBUF
   accumulator. Fix applied: reset **once before** the loop so task0's partial
   survives into task1's accumulate-and-write.

### After the reset-once fix — output CLAMP exposed

Re-run with reset-once:

```
twos-low:    got=-8192  exp=-26880
offset-low:  got=-32768 exp=-26880
```

`−8192 = −2¹³` and `−32768 = i16 min` are **saturation values**, not sums — the
full-K constant weights produce row sums (`±26880`) that exceed the DPU output
clamp, and different packings decode to different internal magnitudes so they
saturate at different points. This is why the test vectors were changed to
**sparse** weights (§2): row sums of `0..6` stay well clear of the clamp, so the
got-value directly reveals whether both tasks accumulated. The clamp
width/scale for large outputs is a separate characterisation (it matters for
real LLM logits) tracked in [[int4-npu-status]].

### Sparse-weight run — per-task submission proven NOT to accumulate

With the sparse vectors (§2) and reset-once:

```
twos-low:   got=3   exp=0   (n=0: exp=n%7=0; got=3 = task0's +3 contribution)
offset-low: got=35  exp=0   (wrong packing)
```

`got=3` = **task0's contribution only**; task1's `(n%7)−3` term is missing
(`pos=1317` = the 219 `n%7==3` rows that coincidentally equal 3... i.e. match).
Combined with the earlier reset-per-task run (which yielded **task1 only**),
this is conclusive:

> **Per-task framed submission never accumulates.** Whichever way the reset is
> placed, exactly ONE task's contribution reaches the output — never the sum.
> Each framed task carries its own PC-framing trailer, which re-inits the PC
> pipeline and defeats the cross-task DPU accumulation the K-split requires.

The nibble packing (`twos-low`) and per-task weight decode remain confirmed
correct from §4; the *only* remaining problem is that the tasks must run
**chained** (accumulator shared) rather than as independent framed submissions.

## 5. Next: hardware task-chaining

The confirmed remaining work (from §4) is to run the K-split tasks **chained**
so the DPU accumulator is shared, instead of as independent framed submissions.

**Probe implemented: `npu int4-native-chained-probe`.** It submits the whole
captured (already-concatenated) `blob.regcmd` + a **single** trailer as ONE PC
program with `task_number = tasks.len()`, using the sparse bit-exact vectors so
the output reveals the accumulation state, and sweeps candidate `PC_DATA_AMOUNT`
encodings. Per candidate it prints `done/timeout`, `amount`, `pos=` (mismatch
count vs `out[n]=n%7`), and `row0=` (`0`/`n%7` ⇒ both tasks accumulated; `3` ⇒
task0 only; `-3` ⇒ task1 only). **A candidate with `pos=0` is the working
chained dispatch** — wire that amount encoding into
`rknpu_run_llm_int4_native_matvec` (submit the whole blob + one trailer,
`task_number=N`, once) replacing the per-task framed loop.

Approach the probe encodes:

1. Build ONE PC program = `task0_config ++ task1_config` with a **single**
   PC-framing trailer appended at the end (not one per task), so the pipeline
   inits once and only the final task's DPU epilogue writes the accumulated
   total.
2. Submit once with `task_number = tasks.len()` (2). The primitive
   `job::debug_submit_with_amount(base, regcmd, pa, task_number, amount, budget)`
   already takes `task_number` and does a single strobe — use it (or a
   production sibling) to prototype.
3. The open unknown is the `PC_DATA_AMOUNT` encoding for a multi-task
   concatenated program (`pc_data_amount()`'s `−8` formula was only validated
   for single-task blobs). Sweep candidate amounts as `int4-native-amount-sweep`
   does, watching for `twos-low` output `= n%7` (the sparse reference).

### Board result 2026-07-19 — root cause: only 8 output rows written (truncated capture)

The software partial-sum probe (`npu int4-native-swsum-probe`) with per-row
dumps showed BOTH tasks compute bit-exact per-row partials
(`row0=[3,-3] row1=[3,-2]`, `lasttask[0..8]=[-3,-2,-1,0,1,2,3,-3]` = exactly
`(n%7)-3`) — packing, sign, K-reshape, and per-task CPU accumulation all work —
**but only the first 8 output rows are ever written; rows 8..1535 stay 0.**
`sum[0..16]=[0,1,2,3,4,5,6,0,0,0,0,0,0,0,0,0]` vs ref `n%7`. This also retro-
explains every earlier `pos≈1317`: those counts were dominated by the zeroed
tail, not wrong math.

Offline decode of `1536x8960x5600_m10.rknnblob` (2 populated tasks):

- The N-dimension IS configured for 1536 rows — task1 sets `CORE_DATAOUT_SIZE`
  `reg 0x3018 = 0x5ff` (=N−1=1535) and `0x3010 = 1537`. So the 8-row cap is
  **not** a wrong N field, and the capture is NOT truncated: this geometry
  genuinely has 2 tasks (the K-split 8192+768; the `.tasklens` `tasks=6` is just
  the `MAX_TASKS` array, slots 2..5 legitimately empty — see [[int4-npu-status]]
  2026-07-15 v10 note).
- So 1536 rows are *configured* yet only 8 land contiguously at `output[0..8]`.
  The leading suspect is an **output data-cube TILING/STRIDE**: the DPU writes
  the N dimension in a tiled layout (`DPU_DATA_FORMAT` `reg 0x4010 = 0x38000006`;
  data-cube dims in the `0x3000` block `0x3010=1537 / 0x3018=1535`), so logical
  rows 8.. land at strided physical offsets rather than `output[8..]`, and our
  contiguous-i16 readback sees them as 0. `mset=0` (values lost, not cleanly
  permuted) fits a strided write that partly lands outside the sampled/allocated
  region.

Board result: `lasttask_nonzero=7 nz_idx=[0,1,2,4,5,6,7,-1]` — only rows 0–7
compute (row 3 legitimately 0), nothing anywhere else. Not strided, not
relocated: the DPU produces exactly one 8-element output atom.

### ROOT CAUSE — captured regcmd is truncated at DPU_DST_BASE

Decoding `1536x8960x5600_m10` task1 (63 ops) against the vendor generator
[`tools/rknpu_int8_gen/vendor/npu_matmul.c`](../../tools/rknpu_int8_gen/vendor/npu_matmul.c)
`gen_matmul_task` (108 ops): **our capture ends at `DPU_DST_BASE_ADD` (0x4020,
generator ops[57]). ops[58]–[104] — the entire DPU output write-DMA config — are
MISSING.** The load-bearing one is **`DPU_WDMA_SIZE_0` (0x4058) = channel_wdma =
dataout_channel = N−1 = 1535**: it tells the write-DMA to emit all 1536 output
channels. Absent → the DPU writes one atom (8 rows).

### The fix: reconstruct the DPU output tail (mirrors the PC-trailer fix)

Append ops[58]–[104] after the captured `DST_BASE`, before the PC trailer. Each
NPUOP is `(op<<48)|(val<<16)|reg` with `op = 0x1001` for DPU regs. For the
matvec M=1, N=1536 (core: `dataout_width−1=0, dataout_height=M−1=0,
dataout_channel=N−1=1535`; `dst_surf_stride=1`, `channel_wdma=1535`):

| reg | value | note |
|---|---|---|
| 0x4024 DST_SURF_STRIDE | `(1)<<4 = 0x10` | |
| 0x4030/34/38 CUBE_W/H/NOTCH | 0 | |
| 0x403C CUBE_CHANNEL | `(1535<<16)\|1535 = 0x05FF05FF` | |
| 0x4040 BS_CFG | `0x53` | all-bypass |
| 0x4050 BS_OW_CFG | `0x36E` | size_e=3,3,3 + od_bypass |
| **0x4058 WDMA_SIZE_0** | **1535** | **THE fix** |
| 0x405C WDMA_SIZE_1 | 0 | |
| 0x4060 BN_CFG | `0x53` | bypass |
| 0x4070 EW_CFG | `0x383` | bypass |
| 0x4078 EW_CVT_SCALE | 1 | |
| 0x4084 OUT_CVT_SCALE | 1 | |
| 0x4090..0x40AC EW_OP_0..7 | 0 | |
| 0x40C0 SURFACE_ADD | `surf_add<<4` | surf_add = stride×(2 for int16? / 4 fp) — VERIFY |
| 0x4044/48/4C/54, 0x4064/68/6C, 0x4074/7C/80/88, 0x40C4 | 0 | |

Keep the ALREADY-captured `DPU_FEATURE_MODE_CFG` (0x400C=0x1E4) and
`DPU_DATA_FORMAT` (0x4010=0x38000006) int4 values — the generator's are for the
FP path; only the geometry/DMA regs (channel/wdma/surf) are precision-agnostic.
Everything else (packing, sign, compute, K-reshape, CPU accumulate) is proven.

### Board result 2026-07-19 — SPLICING THE TAIL FAULTS THE PIPELINE (protocol wall)

Both the full ~33-register tail AND a minimal 6-register (output-geometry-only)
tail gave `TASK-DISPATCH-ERR` (no completion, `nonzero=0`) — *worse* than the
8-row cap. So it is NOT the register values: **inserting ANY ops after the
captured `DPU_DST_BASE` desyncs the PC framing.** The captured regcmd + fixed
`RKNPU2_PC_FRAMING_TRAILER` is a self-consistent unit whose `PC_REGISTER_AMOUNTS`
(reg 0x14, "register amount per task") and per-op S_POINTER register-group counts
are calibrated for the *exact* captured length; adding ops breaks that parse and
the PC unit never validly completes. The `swsum` probe therefore runs the
captured template + trailer AS-IS (the working 8-row diagnostic);
`build_int4_dpu_output_tail` is kept for reference but not spliced.

### The capture is COMPLETE — the output config is a sticky/context register

Checked `tools/rknpu_capture_regcmd_mod/rknpu_capture_regcmd.c`: it copies
`regcfg_amount * 4` bytes (the driver's OWN task register-count) with a 256 KB
buffer — task1's 504 bytes (`regcfg_amount=126`) is the driver's real amount,
NOT a capture truncation. So the vendor's task1 genuinely IS 63 ops ending at
`DPU_DST_BASE`, and it writes all 1536 rows on real hardware. ⇒ The DPU
output-DMA geometry (`WDMA_SIZE_0`, `DATA_CUBE_CHANNEL`, `DST_SURF_STRIDE`, …)
is set **outside** this task — by the driver or a prior op in the vendor's
full-model run — and persists as **sticky HW state**. Our standalone selftest
never sets it, so it sits at reset → one 8-row output atom.

### ARCHITECTURAL CONCLUSION 2026-07-19 — replay-and-patch is a dead end; GENERATE instead

Three approaches to make the captured task write >8 rows were tried on the
board; **all three fault the pipeline (`TASK-DISPATCH-ERR`)** the moment the DPU
output count is raised above the one-atom default:

1. Splice the full ~33-register DPU output tail into the regcmd → fault.
2. Splice a minimal 6-register (geometry-only) tail → fault.
3. MMIO pre-write `WDMA_SIZE_0`/`DATA_CUBE_CHANNEL`/… directly (regcmd
   untouched) after reset, before strobe → fault.

The captured 63-op task is **structurally a single 8-row output atom**. The
vendor writes all N rows via output-channel **iteration** (CBUF/CACC bank setup
+ surface iteration) not present in this task and not bolt-on-able — neither by
editing the regcmd nor by poking the sticky registers, because the supporting
accumulator/iteration state isn't configured.

**The path forward is to GENERATE a complete int4 regcmd, not replay-plus-patch
the partial capture.** `tools/rknpu_int8_gen/vendor/npu_matmul.c`
`gen_matmul_task` already emits a complete, self-consistent, correctly-framed
108-op matmul regcmd (all CBUF banking, CACC, DPU output iteration, PC framing).
Port it to Rust and set the precision/layout fields to the decoded int4 values
(proc_precision=6, `CNA_CONV_CON1=0x360`, DCOMP off, native N/64‑K/32‑64‑32
weight layout, per-layer CVT scale — all established earlier in
[[int4-npu-status]]). That yields a regcmd writing all N rows with correct
framing — sidestepping both the truncated-capture capability limit AND the
PC-framing-amounts protocol. Substantial but well-scoped; the natural next phase.

Everything on the compute side (packing `twos-low`, sign, K-reshape, per-task
CPU accumulate) is proven bit-exact on the 8 rows the captured task writes; the
generate-path produces the full-N regcmd those proven pieces plug into.
`build_int4_dpu_output_tail` (npu.rs) is retained as a decoded reference for the
DPU output-config values a generator will emit.

### GENERATE path IMPLEMENTED 2026-07-19 — host-verified against the capture

The INT4 generator is **`src/drivers/rknpu/int4_gen.rs`**
(`gen_int4_native_matmul_config(rows, cols, input_pa, weight_pa, output_pa,
out_size_e) -> [u64; 104]`), written from the register values decoded from the
captures. It emits the full 104 config ops (`ops[0..=103]`) with the decoded
int4 values; the caller appends the fixed 8-entry `RKNPU2_PC_FRAMING_TRAILER`
(`ops[104..=111]`, byte-identical across every working INT8 blob) to get a
complete 112-op self-framed program that dispatches through the SAME
`submit_and_wait` path as the board-proven INT8 mode-2 blobs.

Decoded int4 field values baked into the generator, each **cross-checked
byte-for-byte against the real capture** (`1536×8960×5600_m10`, both K-chunks;
see `int4_gen_tests` in `tests/kernel_unit_tests.rs`):

| field | reg | int4 value | vs int8 generator |
|---|---|---|---|
| CONV_CON1 | 0x100C | `0x360` (proc=6,in=6,conv=0) | int8: 0x0 |
| CBUF_CON1 (feature entries) | 0x1044 | `K/128` (64 for K=8192) | int8: `K/64` |
| weight_bytes | 0x1030 | `rows*cols/2` | int8: `rows*cols` |
| CORE_MISC_CFG | 0x3010 | `0x601` (proc=6, qd_en=1) | int8: 0x0 |
| DPU_DATA_FORMAT | 0x4010 | `0x38000006` (out=INT16(1),in=6,proc=6) | int8: int32 out |
| SURFACE_ADD | 0x40C0 | `dst_surf_stride*2` (int16=2B) | int8: `*8` |
| WDMA_SIZE_0 | 0x4058 | `N-1` (all N rows) | (same math; capture lacked it) |

DCOMP off, CVT scale unity — same as decoded. The one field the truncated
capture could not pin down is the INT16 `DPU_BS_OW_CFG` size_e (int8-out=7,
fp16=1); the board verb sweeps it over `{1,3,7}`.

**Board verb: `npu int4-native-generated-bitexact`**
(`npu_int4_native_generated_bitexact` in npu.rs). For each K-chunk task of the
bundled mode-10 blob it GENERATES a complete regcmd (its own K-chunk, addresses,
full DPU output tail), submits it, and CPU-accumulates the per-task partials
using the sparse bit-exact vectors. Per size_e it reports
`PASS/FAIL/DISPATCH-ERR`, `pos=` (mismatches vs `c·(n%7)`), and `nz=` (nonzero
footprint of the last task's full N-row buffer). **Success = `pos=0` AND
`nz≈rows*6/7`** (all N rows written — the goal replay-and-patch could not reach,
since the generated tail supplies the output-channel iteration the capture
lacked). Board run pending.

After it passes: wire the generated-regcmd path into
`rknpu_run_llm_int4_native_matvec` (replace captured-blob replay, keep per-task
CPU accumulation); generate for the fused decode shapes (6144×2048, 2112×2048,
2112×5632) with no capture needed; characterise the large-value output clamp.

### Board result 2026-07-19 — single-buffer chaining REFUTED

All 6 amount candidates **time out** (no DPU-done). Output values are stale
partial writes: `blob_only(-8)` `row0=0 pos=1316` is just the pre-zeroed buffer
untouched (1316 = the rows where `n%7≠0`); the `row0=-3 pos=1318` cases are
half-written. So submitting the concatenated blob + one trailer with
`task_number=2` is **not** the hardware's execution model — it never completes.

Both submission models are now refuted:

- **Per-task framed** (each completes) → only ONE task's partial survives (§4).
- **Single-buffer chained** (`task_number=N`) → does not complete at all.

### Remaining paths (all need board iteration)

1. **Software partial-sum via task1-as-template.** *(IMPLEMENTED:
   `npu int4-native-swsum-probe`.)* Each task's partial computes correctly in
   isolation. task1's regcmd carries a DPU epilogue + output; task0 does not. So
   run one framed submission PER task, all using the DPU-capable task's regcmd
   as a template: for task `t`, copy the template, patch `WEIGHT_BYTES` (0x1030)
   and `FC_DATA_SIZE1` (0x1088) to `t`'s K-chunk (register value offsets found
   at runtime by scanning the NPUOP stream), point weight/input addr at `t`'s
   data, output at a fresh buffer, submit, read `t`'s partial; then sum the
   partials on the CPU. With the sparse vectors the sum should be `n%7` →
   `pos=0` = int4 mode-10 numerically usable via software accumulation.
   Guaranteed correct if the per-task compute is right (it is). Most tractable;
   perf cost is negligible (same total NPU work, just N dispatches).
2. **Re-capture the exact vendor submission sequence.** The cross-task
   accumulate-enable may be a driver-level `REG_WRITE` *between* task submissions
   (DPU accumulate-vs-overwrite mode), NOT present in the per-task regcmd the
   v9/v10 kprobe grabbed. Extend the capture to log inter-task register writes.
3. **DPU accumulate-mode register.** Decode `DPU_FEATURE_MODE_CFG` (=0x1e4 in the
   capture) / `CORE_MISC_CFG` for an accumulate bit; if task1 can be told to ADD
   to the output rather than overwrite, per-task submission to a shared output
   buffer (no reset between) would accumulate.

After accumulation works: characterise the large-value output clamp/scale (real
logits exceed the ±8192 range seen in §4), capture the fused decode-shape blobs
(`6144×2048`, `2112×2048`, `2112×5632`), and wire
`rknpu_run_llm_int4_native_matvec` into the live LLM path.
