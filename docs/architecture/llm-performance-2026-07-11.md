# LLM decode performance on the Orange Pi 5B — the 2026-07-11 campaign

One day of board-driven debugging took TinyLlama decode from **938 ms/token
(1.06 tok/s) to 108 ms/token (9.24 tok/s)** at short context.  Three stacked
root causes were found; every one had been masked by the others, and every
"failed" optimization in the git history (head-contiguous KV layout,
4-accumulator dot, f32 KV cache, prefetch, DDR tuning) is explained by them.
This document records the causes, the fixes, the current performance model,
and the diagnostic tooling added along the way — read it before starting any
new LLM perf work.

## The three root causes

### 1. `+strict-align` byte-assembled every NEON load  (commit 68fa458)

`aarch64-unknown-none` bakes `+strict-align` into its target spec and
`-C target-cpu=cortex-a72` does not clear it.  LLVM therefore could not emit
any load/store it couldn't *prove* aligned — and a `vld1q_f32` on a `*const
f32` (align 4, needs 16) compiled to **16× `ldrb` + a dozen `orr`s + a stack
round-trip + `ldr q`**: ~35 instructions per 16-byte vector load, verified by
disassembling the flashed ELF.

This is why the attention dot cost ~2.5–3.2 µs instead of ~50 ns, and why it
was invariant to *everything*: instruction mix (f16 and f32 dots both
byte-loaded), memory locality (`npu cpu-bench` showed `l1 == seq == 964 ns`),
data volume (f32 doubled the bytes read, zero time change), and it scaled
linearly with cluster clock (pure instruction count).  The `attn-bench`
"floor == seq == strided == 2555 ns" result — previously read as *pure
compute* and pinned on the `fcvtl` conversion — was actually this.

**Fix:** `-C target-feature=-strict-align` in `.cargo/config.toml`.  Safe
because `SCTLR_EL1.A=0` and the MMU comes up at the top of `kmain`, so
unaligned access to Normal memory is architecturally fine.  The
`rk3588-skeleton` bootloader is a separate crate and keeps strict-align (it
runs MMU-off throughout).  Post-fix disassembly: clean `ldr q` + `fmla`,
zero `ldrb` in the dot.

### 2. CPU clusters ran at boot clocks  (commit d1aecc4)

Nothing raised the cluster clocks unless the operator remembered `cpu clk`.
`kernel/cpu_boost.rs` now latches the proven bring-up sequence on the first
inference: vdd_cpu_lit via RK806 BUCK2 (best-effort — MISO is dead on this
board, so the write can't be verified) → A76 clusters to the pre-PMIC-safe
816 MHz → A55 LPLL to 1416 MHz @ 762.5 mV (one OPP bin below max, for margin).
One console line reports what was applied:

```
cpu boost (npu active): a55=1416 b0pll=816 b1pll=816 MHz vdd_mv=762
```

No down-scaling exists (no thermal management yet); `cpu clk` overrides
either way.

### 3. The BL31 chain died on a pre-MMU exclusive  (commit 16ebb26)

Under BL31 the kernel enters EL1 **non-secure** for the first time; the first
`uart.write_line` takes `UART_TX_LOCK.compare_exchange` (LDXR/STXR) before
the MMU was on, and exclusives to pre-MMU Device memory data-abort
(EC=0x25 / DFSC=0x35).  `bootstrap_identity_map()` now runs immediately
after `install_vectors()` — before the first CAS anywhere.  Side effect of
the EL1 regime actually governing execution: the unattributed `gap` phase
collapsed 306 → 5 ms/token.

Related build fix (commit 9e1b806): the kernel every board image flashed was
a **dev-profile** build (overflow checks, debug assertions, no LTO).
`KERNEL_PROFILE ?= debug` now selects the cargo profile; the LLM board
images (`image-orangepi-5b-llm{,-bl31}`) build `KERNEL_PROFILE=release`.

## The current performance model

Decode cost per token fits a straight line in context position:

```
cost(pos) ≈ 99 ms  +  0.5 ms × pos          (board, 2026-07-11 kernel)
```

* The **99 ms floor** is the NPU matvec work — identical every token
  (`npu status` shape table: 6144×2048 ≈ 861 µs/call, 32000×2048 classifier
  ≈ 6.3 ms once per token).
* The **0.5 ms/pos slope** is CPU attention (`ascore`/`aaxpy`), which rescans
  every prior KV position each token.  Pre-campaign the slope was
  ~5.7 ms/pos.

Consequence operators must understand: **`tok_per_sec` printed after
`llm infer` is the average over the run, so longer runs always read
"slower"** — 7.76 tok/s at 100 tokens, 6.49 at 200, 4.74 at 400 is the same
healthy machine, not decay.  The check for real degradation is
reproducibility: identical run → identical ms/tok (the board reproduces to
one decimal).  Compare throughput numbers only at matched token counts and
matched context.

## Diagnostic tooling added (use these before theorizing)

| Tool | What it tells you |
|---|---|
| `npu cpu-bench` | `core_mhz` from a register-only FMA loop (NOTE: A55 runs 1×128-bit FMA/cycle, so the printed MHz reads ~½ on the little cluster — 708 means 1416); `l1_dot_ns` / `seq_dot_ns` for a 64-elem f32 dot.  Healthy: l1 < 50 ns.  `l1 == seq` at high values ⇒ the cost is not memory. |
| `npu status` → `kv=hc/b4` | Build marker.  **Bump it on every KV format change** — a stale flash is invisible without it, and one bit exactly this way (a "regression" was the old kernel still flashed).  b2 = f16 era, b4 = f32 (f73513b+). |
| `npu status` phases | `ascore`/`aaxpy` = attention (scales with ctx); `gap` = unattributed (background agents land here — measure with nexusai HID/UART agents quiet). |
| `TRAP_EC=0xNN ELR=… FAR=…` (boot.S) | One-shot marker per EC, now with faulting PC and address, FIFO-paced.  A boot that dies before the full diag dump still names its exact site. |
| `ABCDVUFGTI` on the console | Not corruption: dwmmc SD-init breadcrumbs (A=controller … I=init-done, `blk_dwmmc.rs`), emitted once per boot when the first inference lazily loads the model pack from SD. |

Also: `llm infer` is a **raw completion** verb — no chat template.  A bare
prompt like `hello` continues into arbitrary training-data text (deterministic
under greedy argmax).  Use completion-shaped prompts to sanity-check it
(`llm infer 20 The capital of France is`), or the console chat path for
templated conversation.

## Remaining levers (payoff order, as of 2026-07-11)

1. **int4 NPU blobs** — `int4_probe_miss` is in the tens of thousands: the
   engine probes for int4 weight blobs and finds 1 of 31.  Staging the int4
   set roughly halves NPU weight traffic, attacking the 99 ms floor that
   dominates at every context length.
2. **A76 worker clocks past 816 MHz** — attention runs on the A76
   llm-workers.  Their rails on the 5B are RK8602/RK8603 I2C regulators
   (not the RK806); a small I2C regulator helper unlocks 2.2+ GHz ≈ ~2.7×
   flatter slope.
3. **Flash the release-profile image** if the running build predates 9e1b806
   (check the `nexusai: build <hash>` boot banner).
4. `target-cpu=cortex-a72` predates the board: the RK3588's A55/A76 are
   v8.2 with fp16/dotprod — `cortex-a55` would enable `sdot` codegen for the
   CPU int8 paths (currently `par_sdot=0`).  Low priority while matvecs live
   on the NPU.

## Known open issue: console-chat layer

Observed 2026-07-11, engine-side proven healthy (raw infer works): the chat
path intermittently reports "OS agent output was low confidence", leaked a
`<|user|` template fragment into one answer, and silently dropped a request.
This is in the plan/confidence/detokenizer layer above the engine — separate
hunt.
