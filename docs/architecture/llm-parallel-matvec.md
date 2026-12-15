# LLM parallel matvec — multi-core inference

## What this is

Across the LLM forward pass, the dominant cost is `matvec_q4` — a row-by-row Q4 dequant + dot product over the weight tensor. Until recently the kernel only parallelised attention heads ([`llm_engine.rs:attn_head_kernel`](../../src/kernel/llm_engine.rs)); every wq/wk/wv/wo/w1/w2/w3 projection still ran on the primary core. On a model the size of Phi-3.5 mini (3.8 B params, ~2.2 GB Q4 weights) the per-token cost of those serial matvecs dominated wall-clock.

This document describes the work that wires the existing `parallel_q4_matvec` worker pool ([`llm_workers.rs`](../../src/kernel/llm_workers.rs)) into `matvec_q4` directly, the HVF SMP boot fix that lets secondary cores actually come up on Apple Silicon, and the activation matrix per target.

## Code surface

| Component | File | Purpose |
|---|---|---|
| `parallel_matvec_q4_sdot` | [`src/kernel/llm_engine.rs`](../../src/kernel/llm_engine.rs) | Wraps `matvec_q4_sdot_direct` in a `parallel_for` dispatch — each worker takes a disjoint slice of output rows. Per-core SDOT scratch buffers keyed off `get_core_id()` keep the input-quantize step race-free. |
| `MatvecSdotCtx` | same | `Sync` context shared across tiles; carries raw pointers because `parallel_for` requires `Sync`. Output slices are pairwise disjoint by tile bounds. |
| `matvec_q4` | same | Now tries `parallel_matvec_q4_sdot` first; falls back to sequential SDOT when `worker_count() == 0` or the geometry isn't SDOT-eligible. Zero overhead on hosts with no workers — single atomic-load probe then immediate `Err(())` return. |
| `bootstrap_secondary` | [`src/kernel/vm.rs`](../../src/kernel/vm.rs) | Page-table-ready wait swapped from `AtomicBool::load(Acquire)` to a plain volatile LDRB. HVF rejects LDXR/STXR pre-MMU (DFSC=0x35); the volatile read is the architecturally-safe equivalent. |
| `kmain_secondary` | [`src/main.rs`](../../src/main.rs) | Pre-MMU UART writes removed (they used `UART_TX_LOCK` atomic CAS → same DFSC=0x35 failure). Stackless single-byte MMIO breadcrumb to PL011 confirms each secondary made it to Rust. |

## Activation matrix

| Target | Vcpu count | Secondaries online | LLM workers active | Parallel matvec |
|---|---|---|---|---|
| `make run-hvf` (Apple Silicon, single-core HVF) | 1 | none | 0 | **No** (falls through to sequential SDOT; same behaviour as before) |
| `make run-hvf-smp` (Apple Silicon, SMP HVF) | up to 7 | 1–7 | requires cores 4–7 | partial — needs SMP ≥ 8 for any matvec worker; below that only video/service/agent workers come up |
| `make run-tcg-max` (default `RUN_TCG_MAX_SMP=4`) | 4 | cores 1, 2, 3 | 0 (cores 1–3 take video/service/agent roles first) | **No** — bump `RUN_TCG_MAX_SMP=8` to get matvec workers |
| `make run-tcg-max RUN_TCG_MAX_SMP=8` | 8 | cores 1–7 | 4 (cores 4–7) | **Yes** — but TCG single-core compute is slower than HVF; net speedup depends on the matvec-to-other-work ratio |
| Orange Pi 5 / RK3588 (real hardware) | 8 | cores 1–7 | **4** (cores 4–7) | **Yes** — full 4-way parallelism on every matvec call ≥ `MATVEC_SDOT_MIN_PARALLEL_ROWS` |
| Raspberry Pi 4/5, Orange Pi AI Station, other ≥ 8-core ARM | 8 | cores 1–7 | 4 | **Yes** — same as Orange Pi 5 |

`worker_count()` is exposed via [`llm_workers.rs`](../../src/kernel/llm_workers.rs) if you want to gate other code on whether workers came up.

## Tile sizing

Two compile-time constants in [`llm_engine.rs`](../../src/kernel/llm_engine.rs) control dispatch:

- `MATVEC_SDOT_MIN_PARALLEL_ROWS = 64` — below this row count the parallel-dispatch overhead (entry lock, `sev` wake, `in_flight` handshake) exceeds the speedup. Small per-head projections stay sequential.
- `MATVEC_SDOT_TILE_ROWS = 64` — target tile size per worker. Balances load between workers without paying excess dispatch.

Both can be tuned for a specific model/host pair; the defaults work for TinyLlama through Phi-3.5 mini on RK3588.

## Building for Orange Pi 5

For the Orange Pi 5B, the only board in the lab, build and flash with
`make flash BOARD=orangepi-5b` (`docs/ORANGEPI_5B_BOARD.md`). The 5 Ultra
targets below build a U-Boot payload bundle for a board that has not booted
this OS.

```sh
# 1. Build the kernel with full RK3588 board feature set
make build-orangepi-5-ultra

# 2. Wrap into a flashable image
make image-orangepi-5-ultra

# 3. Flash to SD/eMMC (device connected)
make flash-orangepi-5-ultra
```

`single_core` is a QEMU/HVF-only feature; with `soc-rk3588` it is a compile error (2026-11-29), so every RK3588 image has `boot_cores = 7` ([`main.rs`](../../src/main.rs)) and PSCI-wakes all 7 secondaries. With 8 physical cores, the assignment ([`main.rs`](../../src/main.rs)) gives:

- core 0 → primary (CLI, autonomous health-agent)
- core 1 → demo video stream worker (parked unless a stream runs)
- cores 2, 3 → reserve LLM workers (A55), out of the pool by default
- cores 4, 5, 6, 7 → LLM matvec workers (A76)

That's four matvec workers. Inference activates `parallel_matvec_q4_sdot` automatically — no shell setting required.

`npu pool little on|off` lets the two reserve A55 cores claim tiles as well (runtime only, default off). Same kernels and output; only which cores run a tile changes. It is off by default because the A55 primary measured slower when it claimed tiles, so compare `llm infer` tok/s both ways on the board before relying on it. `npu pool` shows `little=off|ON|none`. Under the `smp-secondary-tasks` danger feature cores 2–3 go to the service and agent schedulers instead and there are no reserve workers.

## Verification

- `cargo check` (`aarch64-unknown-none`, default target) — clean
- `cargo check --target aarch64-apple-darwin --tests` — clean
- `cargo test-host` — 502/502 passing. Relevant tests live in `tests/kernel_unit_tests.rs` under `mod llm_decode_guard_tests` (runaway-marker guard) and the existing `llm_pack_smoke` module (pack format invariants).

Runtime confirmation on Orange Pi 5: after first chat query, decode rate (`llm status` line `tok_per_sec=`) should be ~3.5× the single-core baseline for a matvec-bound model. Memory bandwidth will bottleneck before the 4th worker fully saturates, so the headline number is between 3× and 4× depending on the model.

## Pre-MMU invariant (for future contributors)

`vm::bootstrap_secondary()` must be called **before** any atomic memory op on a secondary core. The audit floor for the pre-MMU window:

- Safe: MSR / MRS / ISB / DSB / TLBI, plain LDR/STR/LDRB/STRB, MMIO writes (UART at `0x09000000` on QEMU virt).
- **Not safe**: `core::sync::atomic::*` (compiles to LDXR/STXR or LDADD-class instructions), `Mutex`-protected statics, anything that takes a global lock.

Under TCG and real ARM hardware these atomics work pre-MMU anyway. The restriction is HVF-specific: Apple Hypervisor.framework treats the guest's pre-MMU memory attributes as Device-nGnRnE and refuses to virtualise the exclusive-monitor instructions that atomics depend on. Honouring the invariant keeps HVF SMP working without sacrificing real-hardware compatibility.

## Related fixes shipped in the same session

- **`agent::*` AI-memory filter** ([`cli.rs`](../../src/kernel/cli.rs) `prepend_ai_memory_facts`) — autonomous-agent recall state no longer leaks into the chat soft-prompt. Stopped the `Agent::last_summary:` echo at the head of every reply.
- **Runaway-continuation guard** ([`llm_engine.rs`](../../src/kernel/llm_engine.rs) `find_runaway_marker`) — decode loop truncates at hallucinated next-turn markers (`\n<|user|>`, `\n### Instruction:`, `\nUser:`, ` User:`, ` Assistant:`, etc.). State-gated `POST_SUMMARY_RUNAWAY_MARKERS` (`\n<task>`, `\n<thinking>`, …) only fire once the model has opened a `<summary>` block, so legitimate mid-protocol tag sequences pass through untouched.
- **`net_virtio.rs` legacy-MMIO queue sizing** — RX queue init now respects `REG_QUEUE_NUM_MAX` before pre-filling the avail ring. Fixes `qemu-system-aarch64: Virtqueue size exceeded` under TCG.
- **MicroPython port typedefs** ([`micropython_port/mpconfigport.h`](../../micropython_port/mpconfigport.h)) — port now defines `mp_int_t` / `mp_uint_t` from `intptr_t` / `uintptr_t` (MicroPython itself never has) and disables `MICROPY_ENABLE_EXTERNAL_IMPORT` (no host filesystem at the MicroPython layer). Required for the bare-metal build to compile against vanilla MicroPython v1.22.x.
