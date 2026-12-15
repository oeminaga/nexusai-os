# DWMMC Throughput (2.8 MB/s → 25+ MB/s SD, prefetch worker, eMMC path) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** Lift the RK3588 microSD read path from ~2.85 MB/s to ≥ 25 MB/s (CMD18 + IDMAC + a real 49.5 MHz CIU clock), overlap storage with compute via a weight-prefetch worker, and open the eMMC HS200 path — so streamed local-LLM inference stops being storage-starved.

**Architecture:** The measured 2.85 MB/s comes from the CIU source clock: neither the first-stage skeleton nor the kernel reprograms the RK3588 **secure CRU** (`SCRU`, 0xFD7D0000) where `cclk_sd` lives — both run at whatever the BootROM left (likely 24 MHz), then divide it further (`CLKDIV=1` → /2). Fix: the first-stage (EL3, where SCRU access is architecturally legal) pins `cclk_sd` to GPLL/24 = 49.5 MHz; the kernel driver switches the card to High-Speed via the already-present CMD6 and runs `CLKDIV=0` (bypass). The already-implemented CMD18+IDMAC path then delivers ~24 MB/s raw. On top, a prefetch slot serviced by the idle branch of the `llm_workers` mailbox loop double-buffers the `DiskBlobWeightSource` window, and a resident-if-fits policy caches the whole pack when the memory budget allows (the ≥10× first-token lever). eMMC (main-CRU clocked, NS-accessible) gets a probe/bench scaffold; HS200 tuning is a hardware-gated follow-up.

**Tech Stack:** bare-metal Rust (aarch64-unknown-none), DesignWare MSHC (dw_mmc), TF-A rk3588 SCMI clock reference, spin::Mutex, atomics + SEV/WFE mailbox.

## Global Constraints

- Reference-first: every register sequence cites its source (U-Boot `drivers/mmc/dw_mmc.c`, Linux `drivers/mmc/host/dw_mmc*.c`, TF-A `plat/rockchip/rk3588/drivers/scmi/rk3588_clk.c`, `rk3588s.dtsi`). NEVER guess registers.
- U-Boot as a boot stage is FORBIDDEN (memory: feedback_never_use_uboot). U-Boot *source* is a porting reference only.
- Work directly on `main`, no branches; do NOT push. cargo fmt before commit (pre-commit hook enforces).
- Verification per task: `cargo check` (default), `cargo check --features board-orangepi-5b,single_core,mali-csf,board-local-llm,llm-runtime,agent-control`, `cargo test-host` (baseline: 1084 pass).
- Every phase HARDWARE-GATED: the user boot-tests each increment on the Orange Pi 5B; nothing hardware-dependent is claimed working until then.
- `blk_virtio` is NOT SMP-safe ("single-threaded cooperative kernel", src/drivers/blk_virtio.rs:126) — the prefetch worker service is compile-gated to `board-local-llm` (DWMMC backend, spin::Mutex-serialized).
- Baseline commit: `6613a1f` (streamed weights + DWMMC driver, measured 2.85 MB/s).

## Authoritative clock facts (fetched 2026-07-02)

From TF-A `plat/rockchip/rk3588/drivers/scmi/rk3588_clk.c` (`clk_scmi_cclk_sdmmc_set_rate` / `_get_rate`) + `rk3588_def.h` + `drivers/soc/soc.h`:

- `SCRU_BASE = 0xFD7D0000` (secure CRU — distinct from main CRU 0xFD7C0000 and PMU1CRU 0xFD7F0000).
- `cclk_sd`: `SCRU + CRU_CLKSEL_CON(3)` where `CRU_CLKSEL_CON(i) = 0x300 + i*4` → **0xFD7D030C**. Mux bits [13:12]: 0=GPLL (1188 MHz), 1=SPLL (702 MHz), 2=xin24m (24 MHz). Divider bits [11:6], 6-bit, rate = parent/(div+1). HIWORD-masked writes.
- Gates: `SCRU + CRU_CLKGATE_CON(3)` (0xFD7D080C): bit 4 = cclk_sd, bit 2 = hclk_sd (BootROM leaves both enabled — do not touch).
- 50 MHz request resolves to GPLL/24 = **49.5 MHz** (mux=0, div field=23).
- `rk3588s.dtsi` `sdmmc: mmc@fe2c0000`: `clocks = <&scmi_clk SCMI_HCLK_SD>, <&scmi_clk SCMI_CCLK_SD>, ...` — i.e. Linux programs this clock via SCMI into TF-A; with no BL31 in our skeleton boot chain, the OS must program SCRU itself, and only EL3 is guaranteed access (kernel runs NS-EL2 per skeleton main.rs:1080 `SCR_EL3 NS|RW|HCE`).
- eMMC (`sdhci: mmc@fe2e0000`, rockchip,rk3588-dwcmshc): all clocks in the **main CRU** (NS-accessible): `CCLK_EMMC` = CLKSEL_CON(77) mux [15:14] gpll/cpll/24m, div [13:8], gate CON(31) bit 6; `BCLK_EMMC` = CLKSEL_CON(78) mux [5] div [4:0], gate CON(31) bit 7; `TMCLK_EMMC` = 24 MHz gate CON(31) bit 8 (Linux `clk-rk3588.c`).

## DWMMC card-clock math (U-Boot dw_mmc.c `dwmci_setup_bus`)

`card_clock = sclk / (2 * CLKDIV)` for CLKDIV ≥ 1; **CLKDIV = 0 = bypass** (card_clock = sclk). With sclk pinned at 49.5 MHz: CLKDIV=0 → 49.5 MHz (needs CMD6 High-Speed), CLKDIV=1 → 24.75 MHz (Default-Speed-safe).

---

### Task 1: Phase A — driver instrumentation + `dwmmc` CLI verb (`info` / `bench`)

**Files:**
- Modify: `src/drivers/blk_dwmmc.rs` (stats atomics, `DwmmcInfo`, `info()`, `bench_read()`, SCRU readback)
- Modify: `src/kernel/cli.rs` (KNOWN_COMMANDS list ~line 1679, dispatch ~line 32249, new `handle_dwmmc_command`)
- Test: `tests/kernel_unit_tests.rs` (rate-math reimplementation, SCRU decode reimplementation)

**Interfaces:**
- Produces: `blk_dwmmc::DwmmcInfo { ready, sdhc, high_speed, data_clkdiv, bus_4bit, idmac_available, verid, cmd18_count, idmac_reads, pio_fallback_reads, data_errors, clock_downshifts }`, `blk_dwmmc::info() -> Option<DwmmcInfo>`, `blk_dwmmc::scru_cclk_sd_hz() -> u64` (0 = unreadable/invalid), `blk_dwmmc::decode_scru_cclk_sd(clksel: u32) -> u64` (pure), stats bumped inside `read_blocks_to` / `read_blocks_idmac_chunk`.
- CLI: `dwmmc info`, `dwmmc bench [mib] [lba]` (defaults 8 MiB @ LBA 2048 — inside the always-present kernel region, read-only).

**Steps:**
- [x] Add `AtomicU64` stats + `DwmmcInfo` + `info()` + pure `decode_scru_cclk_sd` (mux[13:12]: 0→1_188_000_000, 1→702_000_000, 2→24_000_000, 3→0; ÷(div+1)) citing TF-A `clk_scmi_cclk_sdmmc_get_rate`. `scru_cclk_sd_hz()` reads `0xFD7D030C` volatile — called ONLY from the bench/info verb (never init/boot), with a UART marker printed by the caller first so a (theoretical) NS-EL2 firewall hang is diagnosable.
- [x] Track `high_speed: bool` + `data_clkdiv: u32` on `Sdmmc`; bump counters in the read paths (CMD18 issued, IDMAC success, PIO fallback taken, data error).
- [x] `pub fn bench_read(start_lba: usize, mib: usize, buf: &mut [u8]) -> Result<u64, ()>` in blk_dwmmc: loops `read_blocks`, returns elapsed ticks via `crate::kernel::metrics::uptime_ticks()`.
- [x] cli.rs: register `b"dwmmc"`, dispatch, handler printing info fields, then bench: MB/s ×100 fixed-point = `bytes * freq * 100 / ticks / 1_000_000` with `counter_frequency_hz()`.
- [x] Host tests: reimplement rate math + SCRU decode locally (pattern: tests can't import from `[[bin]]`), assert 49.5 MHz decode for clksel=`(0<<12)|(23<<6)`, 24 MHz for mux=2 div=0, rate math sanity.
- [x] fmt, both checks, test-host, commit `feat(dwmmc): instrumentation + 'dwmmc info/bench' CLI verb (phase A)`.

### Task 2: Phase C (first-stage) — pin cclk_sd to 49.5 MHz at EL3

**Files:**
- Modify: `boot/rk3588-skeleton/src/main.rs` (before SD init, ~line 887 `sdmmc::Sdmmc::new`)

**Steps:**
- [x] Add `program_cclk_sd_49m5()`: HIWORD-masked write to `0xFD7D030C`. Mask covers mux+div bits [13:6]: `(0x3 << 12) | (0x3F << 6) = 0x3FC0`; value = mux 0 (GPLL) + div field 23: `(0 << 12) | (23 << 6)`. Final write: `(0x3FC0 << 16) | (23 << 6)`. Read back and `uart::put_hex` before/after. Cite TF-A `clk_scmi_cclk_sdmmc_set_rate(50 MHz)` → GPLL(1188)/24 = 49.5 MHz. EL3 = secure, SCRU access architecturally fine.
- [x] Call it immediately before the skeleton's `sdmmc` init. Skeleton keeps `CLKDIV_DATA=1` → 24.75 MHz card clock (≤25 MHz Default-Speed cap, no CMD6 needed in the first stage). Expected first-stage effect alone: 33 MB kernel load 11.5 s → ~3–6 s (PIO-bound).
- [x] `cd boot/rk3588-skeleton && cargo build --release --features boot-kernel` must pass. Commit `feat(boot): pin RK3588 cclk_sd to 49.5 MHz (GPLL/24) at EL3 (phase C, first-stage)`.

### Task 3: Phase C (kernel) — High-Speed CLKDIV=0 + automatic downshift ladder

**Files:**
- Modify: `src/drivers/blk_dwmmc.rs` (`init` divider choice, downshift in `read_blocks_to`)
- Test: `tests/kernel_unit_tests.rs` (ladder-next-rung pure logic)

**Steps:**
- [x] `init()`: CMD6 HS success → `setup_bus(0)` (bypass = 49.5 MHz, HS-legal per SD spec §4.3.10 after CMD6 group-1 fn-1); else `setup_bus(1)` (24.75 MHz DS). Record `data_clkdiv`.
- [x] Downshift ladder (guards stale first-stage images / unknown BootROM sclk, e.g. 150 MHz where bypass would overclock): on data error in `read_blocks_to`, step `data_clkdiv` 0→1→2→4 (stop), `setup_bus(new)`, bump `clock_downshifts`, retry the chunk once per rung. Pure helper `next_clkdiv_rung(cur: u32) -> Option<u32>` + host test.
- [x] Note in comments: drive/sample phase regs (main CRU `SCLK_SDMMC_DRV/SAMPLE`, Linux `dw_mmc-rockchip.c`) left at BootROM defaults — fine ≤50 MHz; the ladder is the fallback if a card shows CRC there.
- [x] fmt, checks, test-host, commit `feat(dwmmc): High-Speed 49.5 MHz bypass divider + auto clock-downshift ladder (phase C, kernel)`.

### Task 4: Phase D-1 — resident-if-fits window sizing

**Files:**
- Modify: `src/kernel/llm_weight_source.rs` (pure `effective_window_bytes`)
- Modify: `src/kernel/llm_engine.rs` (`DiskBlobWeightSource` dynamic `window_bytes` field; budget-fail shrink at the `memory_budget_ok` gate ~line 3920; OOM-safe `try_reserve` in `fill_window`)
- Test: `tests/kernel_unit_tests.rs`

**Steps:**
- [x] `effective_window_bytes(pack_bytes, default_window, budget_bytes) -> usize`: `pack_bytes` if `pack_bytes as u64 <= budget_bytes / 2` (half-budget rule leaves room for KV cache + workspaces + rest of kernel), else `default_window`. Host tests: 656 MB pack vs 2048 MB budget → resident; vs 1024 MB → streamed; zero/overflow edges.
- [x] `DiskBlobWeightSource::new` takes the computed window; `resident_bytes()` returns `self.window_bytes.min(pack_bytes)`. At the `memory_budget_ok` failure branch: if window > default, shrink to default (`shrink_window_to_default()`) and re-evaluate before erroring.
- [x] `fill_window`: `Vec::try_reserve_exact` before resize; on alloc failure shrink-to-default once, else `PackReadFailed` (no OOM panic on a 656 MB resize).
- [x] `llm status`: resident mode already visible via `resident_kb` (= pack size when resident). Commit `feat(llm): resident-if-fits disk-blob window (full pack cached when budget allows) (phase D-1)`.

### Task 5: Phase D-2 — prefetch slot + worker idle-loop service

**Files:**
- Create: `src/kernel/llm_prefetch.rs`
- Modify: `src/kernel/mod.rs` (`pub mod llm_prefetch;`)
- Modify: `src/kernel/llm_workers.rs` (`run_worker` idle branch calls `llm_prefetch::service_once()` before WFE)
- Modify: `src/kernel/llm_engine.rs` (`fill_window` integration: try_take / pending-wait / sync-miss + request-next; `EngineStatus` prefetch fields)
- Modify: `src/kernel/llm_weight_source.rs` (pure `next_sequential_window`)
- Modify: `src/kernel/cli.rs` (`llm status` prefetch line, next to `resident_kb` ~line 30341)
- Test: `tests/kernel_unit_tests.rs`

**Design (single-slot state machine, one producer core 0, one consumer worker):**
- `STATE: AtomicU8` IDLE=0 → REQUESTED=1 (core 0, params stored first, CAS release) → BUSY=2 (worker CAS acquire) → READY=3 / ERROR=4 (worker, release + SEV) → IDLE (core 0 take/discard).
- Params: `REQ_ABS_LBA/REQ_READ_LEN/REQ_WINDOW_START/REQ_VALID_LEN: AtomicUsize`; buffer: `static BUF: Mutex<Vec<u8>>`; `try_take` = `mem::swap` with the engine's window Vec (O(1), no copy).
- `service_once()` gated `#[cfg(all(feature = "board-local-llm", feature = "llm-runtime"))]` (blk_virtio not SMP-safe); no-op `false` stub otherwise. Reads via `crate::drivers::blk_dwmmc::read_blocks` (spin::Mutex serializes vs core 0 cold-miss reads).
- `fill_window`: on miss, if a matching request is READY → swap+adopt (hit); REQUESTED/BUSY matching → bounded WFE spin (wait), then adopt; else sync read (miss). After serving, `request()` the `next_sequential_window` (skip in resident mode / at pack end / when `llm_workers::worker_count() == 0`).
- Stats atomics: hits, misses, waits, prefetched_bytes → `EngineStatus` + `llm status` line `LLM prefetch workers=N hits=… misses=… waits=… fetched_kb=…` (the DoD log-line + counter).
- Cache safety: DMA cache maintenance is by-VA (inner-shareable broadcast) inside blk_dwmmc; Acquire/Release on STATE orders buffer contents cross-core.

**Steps:**
- [x] Pure `next_sequential_window(pack_bytes, sector_size, window_bytes, cur_start, cur_valid) -> Option<ReadWindow>` + host tests (mid-pack, tail-clamp, at-end → None).
- [x] `llm_prefetch.rs` with the state machine above; `run_worker` idle branch: `if !llm_prefetch::service_once() { wait_for_event(); }`.
- [x] `fill_window` integration + stats + status plumbing + CLI line.
- [x] Host tests: state-transition table as pure logic where extractable; window-chain math.
- [x] fmt, checks, test-host, commit `feat(llm): weight-prefetch worker — double-buffered disk-blob window on the llm_workers idle loop (phase D-2)`.

### Task 6: SMP LLM image target

**Files:**
- Modify: `Makefile` (new `image-orangepi-5b-llm-bl31` next to `image-orangepi-5b-llm` ~line 4471)

**Steps:**
- [x] Recipe = `image-orangepi-5b-llm` with: `BOARD_FEATURE` = `board-orangepi-5b,mali-csf,board-local-llm,llm-runtime,agent-control` (no `single_core`), skeleton `--features boot-kernel,bl31-boot`, depends on `build-rk3588-bl31`, packs `bl31.elf` via `rk3588_make_sdimage.py` 4th arg, same kernel-collision guard + `append_pack_to_image.py` tail. This is the image where the prefetch worker + parallel matvec actually run (PSCI cpu_on works with BL31 resident; single_core exists only because the plain skeleton has no EL3 PSCI).
- [x] Commit `feat(make): image-orangepi-5b-llm-bl31 — SMP LLM SD image (prefetch worker + parallel matvec enabled)`.

### Task 7: Phase F scaffold — `emmc` CLI verb (probe/bench)

**Files:**
- Modify: `src/kernel/cli.rs` (`b"emmc"` + handler), `src/drivers/blk_emmc.rs` (only if probe needs a non-mutating accessor)

**Steps:**
- [x] `emmc probe` → `default_device().probe()` + HOST_VERSION/caps dump; `emmc bench [mib] [lba]` → `init()` + `read_blocks` loop + MB/s (same math as dwmmc). Feature-gated `blk-emmc` (in board-orangepi-5b set); prints `emmc: disabled` otherwise. Base 0xFE2E0000 verified against rk3588s.dtsi.
- [x] This is DIAGNOSTIC ONLY (user-invoked; not on the boot path) — its output on real HW decides the Phase F follow-up (dwcmshc vendor regs, CRU CCLK_EMMC 200 MHz, 8-bit, CMD21 tuning per Linux `sdhci-of-dwcmshc.c`).
- [x] fmt, checks, test-host, commit `feat(emmc): 'emmc probe/bench' diagnostic verb (phase F scaffold)`.

---

## On-silicon results (2026-07-02 boot-test iteration, Orange Pi 5B)

Six fix rounds driven by live board data — every one a divergence from the
references that QEMU could never catch (nothing emulates this controller):

1. `7d9dd1d` — NS-EL2 access to the secure CRU takes a sync external abort
   (DFSC=0x10 @ 0xFD7D030C), reads included. Kernel-side SCRU readback
   removed; EL3 first-stage write confirmed as the only path.
2. `e0f3e10` — IDMAC last descriptor must clear DIC+CH and set LD (Linux
   `dw_mci_prepare_desc32`); DIC-on-last suppresses completion status.
3. `92953b7` — FIFO/DMA reset must precede IDMAC arming (U-Boot
   `dwmci_prepare_data` order); reset-after-arm silently killed every DMA.
4. `114167d` — FIFOTH MSIZE 0x6 → 0x2 (both references use 8-beat bursts).
5. `e7679ed` — IDINTEN = NI|RI|TI when arming (Linux
   `dw_mci_idmac_start_dma`); without it IDSTS never latched. Result:
   **idmac_reads=16/16, pio_fallbacks=0, errors=0** on the board.
6. `b39bb2a` — **BootROM leaves GPLL at 297 MHz, not TF-A's 1188 MHz.**
   DMA and PIO both saturating at 5.99 MB/s = 4-bit @ 297/24 = 12.375 MHz
   proved it (and retro-explains the 2.85 MB/s baseline: the round-1 fixed
   SCRU write programmed the register's own reset value). The first-stage
   now decodes live GPLL (clk-pll.c formula) and computes
   div = ceil(gpll/50 MHz) → 49.5 MHz card clock for GPLL=297 and 1188.

⚠️ SoC-wide implication: every kernel CRU divider that assumes GPLL=1188
runs at ¼ rate on skeleton boots (e.g. NPU_DSU0 "198 MHz" is really
49.5 MHz). Follow-up: audit `cru_rk3588.rs` GPLL consumers or program GPLL
to 1188 MHz at EL3 (TF-A soc.c port) — free ~4× for several subsystems.

Phase C verified: `high_speed=1 clkdiv=0 bus4=1`, `downshifts=0`, verid
0x270a, hcon 0x4C434C1 (32-bit IDMAC). Final bench pending the `b39bb2a`
reflash (expect ~20–24 MB/s), then `llm open selected` completes phase D
validation.

## Hardware-gated follow-ups (do NOT build until the boot-test above reports)

- **Phase E — SDR104**: board wiring CONFIRMED capable (2026-07-02, mainline v6.12 `rk3588s-orangepi-5.dts`): `&sdmmc` declares `sd-uhs-sdr104`, `max-frequency = <150000000>`, `vqmmc-supply = <&vccio_sd_s0>` = **RK806 PLDO5** (`pldo-reg5`, switchable 1.8–3.3 V, ramp 12500 µV/µs); `vmmc-supply = vcc_3v3_sd_s0` (card power, stays 3.3 V). Recipe: CMD11 voltage switch → RK806 PLDO5 to 1.8 V (extend `src/drivers/rk806.rs`, which today only does the vdd_gpu rail — port PLDO5 vsel from Linux `rk806-regulator.c`) → PMU GRF SD IO-domain to 1.8 V → SCRU cclk_sd to ~150 MHz → CMD19 tuning (sample-phase sweep via `SCLK_SDMMC_SAMPLE`, Linux `dw_mmc-rockchip.c` `dw_mci_rk3288_execute_tuning`). Fallback rung is Phase C. Expected ~70–90 MB/s. HARDWARE-GATED on Phase C boot-test results.
- **Phase F full — eMMC HS200/HS400**: dwcmshc vendor DLL regs (Linux `sdhci-of-dwcmshc.c` `dwcmshc_rk35xx_*`), CCLK_EMMC → 200 MHz via main-CRU CLKSEL_CON(77) (NS-accessible — kernel can do this itself), 8-bit bus, CMD21 tuning, ADMA2; then `stage-llm-emmc` Make target + `disk-blob-emmc:<lba>` path prefix in llm_engine.
- **`llm status` first-token latency**: measure on-HW before/after; DoD ≥10× (expected: 656 MB × (1/2.85 − 1/24 MB/s) ≈ 200 s saved streamed; resident mode turns tokens 2+ RAM-bound).

## Definition of done (from the task brief)

`dwmmc bench` ≥ 25 MB/s on the 5B; prefetch worker line + counters in `llm status`; first-token ≥10× on-HW; `emmc bench` ≥ 200 MB/s deferred to Phase F full; host tests + both checks green; no regression to `make image-orangepi-5b-llm`.
