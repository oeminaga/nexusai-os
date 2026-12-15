# Thermal Protection, PMIC Readback and Board Soak/HIL — Outline Plan

> **Status:** Outline. Expand into a bite-sized plan with superpowers:writing-plans once the entry criteria below are met.

**Goal:** The Orange Pi 5B protects itself thermally, idles instead of spinning, and verifies its PMIC rail writes. Every claim about its stability on silicon is backed by a repeatable soak or hardware-in-the-loop (HIL) run whose transcript is kept as versioned compliance evidence.

**Architecture:** A host-mountable RK3588 TSADC driver (`src/drivers/tsadc_rk3588.rs`) feeds a pure thermal policy (`src/kernel/thermal_policy.rs`), and a thin governor (`src/kernel/thermal.rs`) owns the only OPP ceiling that every clock-raising path must pass through. The hardware TSHUT comparator, routed to the CRU global reset that FAULT's first stage arms, is the backstop when software cannot run. The primary core parks on WFI with the UART RX line as a wake source. The RK806 SPI MISO leg is root-caused with a diagnostic matrix before any PMIC status or fault handling is built on it. On the test side, one Python package (`tools/board_hil/`) drives a serial console, a power relay and an SD mux, runs data-defined suites (nightly, 24 h, 72 h, thermal), and archives redacted transcripts into `docs/evidence/board/` under the CI plan's manifest schema.

**Spec:** docs/OS_GAP_REVIEW_2026-09-29.md + docs/superpowers/plans/2026-09-29-gap-remediation-roadmap.md

**Entry criteria** (by workstream key):
- **FAULT** (C-FAULT): `fault::last_boot_cause()` with `BootCause::ThermalReset`, and the first stage running `wdt_regs::RESET_ROUTING` (including `CRU_GLB_RST_CON = 0xFFDF`, "tsadc triggers first global reset") on both 5B boot chains. Without it the TSHUT backstop resets nothing on the no-BL31 chain, and the synthesis is explicit that the watchdog must exist before soak evidence means anything.
- **SVC** (C-SVC): `service_pump(PumpOrigin::{PythonVmHook, InferenceCallback, GuiEventLoop})` must call `thermal::poll`. Until then, a long Python script or GUI session has only the hardware backstop.
- **CI** (C-EVIDENCE board manifest `docs/evidence/board/manifest.json`, C-QEMUHARNESS, C-FEATUREMATRIX, workflow policy lint): SOAK-1, SOAK-7, SOAK-13 and SOAK-14 build on these.
- **TRUTH** (C-UCFCHECK): SOAK-0 and SOAK-15 edit `docs/compliance/UCF_CONTROLS.yaml` and `risks.yaml`.
- Soft entry criteria. The work can start without these, but a soak cannot pass until they land: **AUDIT** (no silent `persist_dropped`), **EFS2** (fail-closed mount, `fs fsck`), **NET** (off-link routing for the soak's network legs), **TIME** (wall-clock stamps in probes), **MED** (a `medical-device` 5B image to soak).
- Can start before Tier 1 completes: SOAK-1, SOAK-2 and SOAK-10. SOAK-1 is the evidence store that FAULT, TIME, EFS2, AUDIT and OTA already point their board batches at. SOAK-2 is the HIL library. SOAK-10 is the PMIC diagnostics, which can ride FAULT's Flash A.

---

## Findings covered

| Finding | Sev | Status in current tree (verified 2026-09-29) | Planned task |
|---|---|---|---|
| platform-boot-time-power-10 | high | **confirmed.** `src/kernel/cpu_boost.rs:18-20` ("no down-scaling policy (no thermal management in this kernel yet)"). `src/main.rs:4172-4179` keeps `core::hint::spin_loop()` on `board-orangepi-5b` instead of `wait_for_interrupt()`. `src/kernel/psci.rs:1-4` defines only PSCI_VERSION/CPU_ON/SYSTEM_OFF/SYSTEM_RESET. `grep -rni 'tsadc\|tshut\|0xFEC0_0000' src boot` is empty. | SOAK-3…7 (thermal), SOAK-9 (idle). CPU_SUSPEND/SYSTEM_SUSPEND is out of scope (decision 9). |
| platform-boot-time-power-11 | medium | **confirmed, and worse than cited.** `src/drivers/rk806.rs:377-397` `set_vdd_cpu_lit_uv_best_effort` reports "shifted", not "verified". The "chip_ver" probe at `rk806.rs:234-238` reads register **0x17**, while mainline `rk808.h` puts `RK806_CHIP_NAME=0x5A` / `RK806_CHIP_VER=0x5B`. `set_vdd_cpu_lit_uv{,_best_effort}` (`rk806.rs:357-397`) re-apply only the pin mux, not the pull-up/drive config that `enable_vdd_gpu_rail` writes (`rk806.rs:153-189`). `cpu_boost.rs:61-64` and `cli.rs:25794-25797` clock the A55 on the unverified write. No INT/UVLO/PWRON/DEV_OFF support exists. | SOAK-10 (root cause), SOAK-11 (status/faults/power-off, gated on SOAK-10) |
| drivers-hardware-v02 | medium | **confirmed.** No TSADC module in `src/drivers/mod.rs`. `llm_workers.rs` fans work across the cores with no thermal input. No doc mentions thermal (`grep -i thermal docs/PRODUCTION_READINESS.md SECURITY.md docs/compliance/risks.yaml RISK_FILE_14971.md` is empty). | SOAK-4…7, SOAK-15 (envelope doc) |
| reliability-resilience-v02 | high | **confirmed, and broader.** Besides `llm_engine.rs:9903` (`boost_for_npu_once`: A76 1800 MHz @ 850 mV, A55 1416 MHz @ 762.5 mV), three more paths raise clocks with no thermal input. `llm_engine.rs:9300` and `npu.rs:4385` call `cru_rk3588::npu_boost_max()` (NPU 1000 MHz @ 850 mV, `cru_rk3588.rs:887`). The GUI calls `cli::cpu_boost_max_for_gui` (`wm.rs:7764` → `cli.rs:25727`), which runs `cpu clk max`: **A55 1800 MHz @ 950 mV on the unverifiable RK806 rail**. `risks.yaml` has no thermal risk. | SOAK-0, SOAK-5, SOAK-6 |
| reliability-resilience-12 | high | **confirmed.** `tests/uart_long_run_regression.py:59-66` `COMMANDS` = help/status/ls. No Makefile target, workflow or `scripts/production-readiness-checks.sh` line runs it or any soak (the only hit is the fuzz comment at `Makefile:4419`). No heap/OOM/drop assertion exists. | SOAK-12, SOAK-13, SOAK-15 |
| board-support-13 | high | **confirmed.** Every job in `.github/workflows/*.yml` is `runs-on: ubuntu-latest` (e.g. `ci.yml:12`), and nothing in `.github/` mentions self-hosted. The only silicon test, `tools/board_llm_firstboot_test.py`, is manual and macOS-only (IOSSIOSPEED). It asks a human to unplug the board (`reboot()`, lines 165-193). | SOAK-2, SOAK-14 |
| board-support-v04 | medium | **confirmed.** `.gitignore:69` ignores `.state/`, and `.state/uart/` holds 98 transcripts. `docs/evidence/` does not exist. UCF BOOT-001 `evidence_artifact` (`UCF_CONTROLS.yaml:782-784`) has nowhere to land. Other plans already point their board evidence at a SOAK store (FAULT "archive under `.state/board-evidence/…` for SOAK", AUDIT and EFS2 "SOAK's archive convention"). | SOAK-1 |
| testing-ci-release-17 | high | **confirmed** for the soak/HIL half (`tests/uart_long_run_regression.py:4` is QEMU TCG only; no board job). The "board bundles never compiled" half is **CI's** (C-FEATUREMATRIX, testing-ci-release-03 / board-support-v02) and is not re-planned here. | SOAK-13, SOAK-14, SOAK-15 |
| APPX:drivers-hardware-v03 (line 4961) | medium | **confirmed.** Duplicate of drivers-hardware-v02. The only "throttle" hits in src are display present pacing (`src/drivers/vga.rs:797, 824, 881`). No `thermal status` surface exists. | SOAK-4…7 |
| APPX:platform-boot-time-power-v03 (line 5024) | medium | **confirmed, and wider than cited.** The static copy covers the settings row (`src/kernel/wm.rs:5296` "Thermal policy / Balanced"), the detail sheet (`wm.rs:4574-4581` "No thermal warning is active."), "Thermal Ceiling / unchanged" (`wm.rs:4629-4633`), "Power and thermals aligned" (`wm.rs:5169`), and copy at `wm.rs:3994, 4533, 4544`. The frozen MicroPython replica repeats it (`micropython_port/gui_illustration.py:100, 141, 189, 252-261`, packed by `gen_headers.py:50`). | SOAK-8 |
| *(handoff, not assigned)* board-support-15 thermal half; FAULT open decision 6 (`shutdown` on the no-BL31 chain); FAULT check A8 (PMIC rail state after a warm reset); the TSADC shut iomux line FAULT left out of `RESET_ROUTING` | — | These come from the FAULT plan's "Handoffs → SOAK" list. | SOAK-4 (iomux decision), SOAK-11 (DEV_OFF, RST_FUN), SOAK-1 (archiving) |

---

## Design

### D1. Hardware TSHUT in CRU mode is the backstop; the software governor is the primary control

The alternatives, and why they were rejected:
1. **Software-only polling.** The kernel is cooperative. A 10-15 s LLM decode (reliability-resilience-09), a long Python script or an SD model load blocks the main loop, so polling stops exactly when heat peaks.
2. **TSADC alarm IRQ (INTID 429 = GIC_SPI 397) doing the throttle in IRQ context.** Rejected. Re-clocking a PLL from IRQ context races `cpu clk` / `cpu_boost` running on the same core. The RK3588 IRQ model is timer + NPU only (`src/kernel/interrupts.rs:81-86`), so an IRQ that only sets a flag adds nothing over a 4 Hz poll plus the per-token gate.

**Chosen design.** Program the TSADC exactly as mainline `rockchip_thermal.c` does for `rk3588_tsadc_data`. That covers `rk_tsadcv8_initialize` (AUTO_PERIOD/AUTO_PERIOD_HT = 5000, debounce 4, TSHUT polarity low via the AUTO_CON mask), `rk_tsadcv3_tshut_temp` (COMP_SHUT(ch) plus AUTO_SRC_CON), `rk_tsadcv4_tshut_mode` in **CRU mode** (HSHUT_CRU_INT_EN) and `rk_tsadcv4_control`. Arm TSHUT on all 7 channels at 115 °C.

Two reasons for CRU mode:
- Mainline `rk3588-base.dtsi` sets `rockchip,hw-tshut-mode = <0>` (CRU).
- CRU mode needs no board wiring assumption about the `tsadc_shut` pin.

That settles FAULT's handoff item. SOAK deliberately does **not** program the `PMU0IOC+0x0 = 0x00f00020` tsadc_shut_m0 iomux line. The line is only needed for GPIO mode. TF-A still writes it on the BL31 chain, which is harmless.

The TSHUT reset only happens if `CRU_GLB_RST_CON` routes "tsadc → first global reset". TF-A's `system_reset_init()` sets that with `0xFFDF`, and FAULT's first stage replays it on the no-BL31 chain. SOAK only *reads it back* in `thermal status`. After a TSHUT reset, FAULT classifies the boot as `BootCause::ThermalReset` (CRU_GLB_RST_ST bits 2/3, board-verify per FAULT).

Arming is conditional: TSHUT is armed only after three consecutive sane readings on all channels (every channel's code inside the table's valid range and 0-100 °C at boot). A mis-programmed polarity or table would otherwise reset the board in a loop. Without sane readings the governor enters `SensorFault` and stays unarmed, and the UART says so.

### D2. One OPP ceiling, owned by the governor; callers request, the governor applies `min(request, ceiling)`

**Rejected: patch each boost site with its own temperature check.** Four independent paths raise clocks today:
- `cpu_boost::boost_for_npu_once`
- `cli::handle_cpu_clk_command` (and `cpu_boost_max_for_gui`)
- `cru_rk3588::npu_boost_max` (from `llm_engine.rs:9300` and `npu.rs:4385`)
- `cli.rs:41692` (`npu clk`)

Per-site checks would also leave nobody responsible for *reverting* a latched boost.

**Chosen design.** `thermal::request_mhz(Domain, mhz) -> u32` records the caller's request per domain (`CpuLittle`, `CpuBig`, `Npu`) and applies `min(request, ceiling(state))`. On every state transition the governor re-applies the effective rate.

Frequency always goes down **before** any voltage change. Voltage is never lowered on the A55 while the RK806 readback is dead (SOAK-10/11). The A76 rails (RK8602/RK8603, readback-verified, `cru_rk3588.rs:2236`) may step down after the frequency drop.

Clock writes are applied only at **safe points**:
- the main-loop `task_thermal`, when `llm_workers` has no job in flight (a new `llm_workers::job_in_flight()` reads `ACTIVE_JOB`);
- the per-token gate inside `Model::generate` (`llm_engine.rs:8539`), where NPU jobs are complete and workers are parked.

A transition noticed while a job is in flight sets `pending_apply` and is applied at the next safe point.

The rate tables move out of `cru_rk3588.rs` into a pure `src/drivers/rk3588_opp.rs` so the host tests can prove every ceiling maps to a rate the PLL code supports. The tables are `lpll_params` (`cru_rk3588.rs:2080`) and `cpub_params` (`:2161`), the A55 voltage match (`cli.rs:25781`) and the NPU OPP rows (`cru_rk3588.rs:1886-1889`).

### D3. Thermal states, trips and ceilings (defaults; owner decision 1)

All trips are board-verify and enclosure-dependent. The mainline zones have an 85 °C passive trip (hysteresis 2 °C) on bigcore0/1, littlecore and gpu, and a 115 °C critical trip on every zone. The DT sets hw-tshut to 120 °C.

| State | Enter (any channel max) | Leave | A55 ceiling | A76 ceiling | NPU ceiling | Inference |
|---|---|---|---|---|---|---|
| Normal | < warm | — | request | request | request | allowed |
| Warm | ≥ 85 °C, 2 samples | < 80 °C, 5 s dwell | 1416 | 1416 | 800 | allowed |
| Hot | ≥ 95 °C, 2 samples | < 90 °C, 5 s dwell | 1008 | 816 | 700 | allowed, audited |
| Critical | ≥ 105 °C, 2 samples | < 100 °C, 5 s dwell | 816 | 816 | 700 | **refused / aborted at next token** (`EngineErrorCode::ThermalLimit`) |
| SensorFault | invalid code on all channels, or no fresh sample for 2 s | 3 sane samples | 1008 | 816 | 700 | allowed; alarm latched; TSHUT not armed if never sane |
| Cooldown | boot after `BootCause::ThermalReset` | < 75 °C for 60 s | 1008 | 816 | 700 | allowed |
| Unmonitored | no backend (QEMU, non-RK3588) | — | request | request | request | allowed |
| *hardware* | TSHUT 115 °C | — | CRU global reset | | | |

**Rejected: resetting on software Critical.** A reset does not cool the SoC, and it throws away clinical state. Resetting is left to the hardware comparator, 10 °C higher.

**Rejected: suspending the listeners in Critical.** The listeners are not the heat source. Shedding load means refusing inference and GUI boost, plus capping clocks.

### D4. Idle = WFI with the UART RX line as a wake-only interrupt, plus a quiet-window hysteresis

The 5B spins because "UART RX is still polled, not a reliable wake IRQ source" (`main.rs:4173-4176`).

**Rejected: a full IRQ-driven UART.** That is KERNEL's core-kernel-10, Tier 3, with deferred work. SOAK needs idle sooner.

**Rejected: plain WFI on the 200 Hz tick alone.** A 5 ms sleep overruns the 64-byte RX FIFO: at 1.5 Mbaud the FIFO fills in about 0.43 ms, and pasted scripts or YMODEM traffic would drop bytes.

**Chosen design:** a *wake-only* source.
- **Idle path.** Mask IRQs (`msr daifset, #2`). If `uart::rx_ready()` is still false, set DW-UART `IER.ERBFI` (bit 0, offset `UART_IER_16550 = 0x04`, `src/drivers/uart.rs:21`), then `wfi`, then unmask. WFI wakes on a pending physical IRQ regardless of PSTATE.I, so the check-then-sleep is race-free.
- **IRQ handler.** A new branch in `irq_current_el_spx_handler` (`interrupts.rs:124`) handles INTID 365 (GIC_SPI 333, `uart2: serial@feb50000`, mainline `rk3588-base.dtsi`, board-verify). It clears `IER.ERBFI`, so the level-triggered line drops without draining, counts the wake and EOIs. `cli::poll` drains the FIFO as today.
- **Arming.** `gic::enable_irq(365, 0x30)` is added to `init_irq_routing` under `soc-rk3588`. The GICv3 SPI path in `src/drivers/gic.rs:236-258` already supports affinity-routed SPIs.
- **Quiet window.** WFI is allowed only after ≥ 2 ms with no work done: no UART bytes, no net frames processed, no xHCI events, no due scheduler task. Bursts on the still-polled GMAC RX ring and xHCI therefore keep the loop spinning (networking-16's ring is 64 entries).
- **Escape hatch.** `idle spin|wfi|status` at runtime, with wake counters by source (`timer`, `uart`, `other`).

KERNEL later replaces the wake-only handler with IRQ-driven RX. The idle policy stays.

### D5. PMIC: root-cause MISO first, then build status and faults on it; keep a no-MISO fallback

Today's evidence:
- MISO reads 0 (not 0xFF) while the controller demonstrably shifts (`rk806.rs:304-311`).
- Writes reach the chip, proven 2026-07-03 by the PLDO5 SDR104 switch.
- The chip-ID probe reads the wrong register (0x17).

The hypotheses a single diagnostic flash can separate:
- (a) Pad config: only the GPU and SD paths set the pull-up and drive.
- (b) Framing: we do one 4-byte full-duplex transfer. Mainline `rk8xx-spi.c` uses `spi_write_then_read` (3 bytes TX, then RX-only, with CS held).
- (c) RX sample timing: `CR0_RSD` bits [15:14] (`spi-rockchip.c` `CR0_RSD_OFFSET 14`, max 3).
- (d) SPI mode.
- (e) Board-level: MISO is not wired or is held low. This is visible as the GPIO0_B3 pad level with CS idle.

**Rejected: adding RK806 interrupt/UVLO/power-key handling now.** Every status register (`INT_STS0/1 = 0x77/0x79`, `ON_SOURCE/OFF_SOURCE = 0x74/0x75`, `SYS_CFG3 = 0x72`) needs a working read. Built blind, they would be fiction.

If MISO cannot be fixed (hypothesis e), the fallback is:
- keep A55 ≤ 816 MHz on clinical images (decision 3);
- monitor the RK806 `INT` pin (GPIO0_A7, level-low, per `rk3588s-orangepi-5.dtsi` `interrupts = <7 IRQ_TYPE_LEVEL_LOW>`) as "PMIC has something to say";
- make no blind SYS_CFG3 writes.

### D6. HIL: one Linux runner host, SD mux + power relay, data-defined suites, evidence in git

**Rejected: the owner's Mac as the runner.** It is the development machine, its disk is 94 % full, `make flash-orangepi-5b-llm` depends on `diskutil`, and a self-hosted runner on a public repo (`github.com/oeminaga/nexusai-os`) must not share a host with developer credentials.

**Rejected: flashing over maskrom (`rkdeveloptool`).** It writes SPI-NOR or eMMC. The kernel only boots and persists on the microSD (`blk_dwmmc`).

**Rejected: U-Boot `loady` only (`tools/uart_ymodem_boot.py`).** It suits kernel-only iteration on the `-uboot` chain, but it leaves the SD image (skeleton, BL31, model blob, EFS2 region) unmanaged and takes about 60 s per 8 MiB at 1.5 Mbaud.

**Chosen design:**
- **Host.** A dedicated small Linux host with a USB-UART adapter. Linux termios has `B1500000`. On macOS the same code path uses the IOSSIOSPEED idiom from `tools/board_llm_firstboot_test.py:69-83`.
- **SD mux and power.** An SDWire-class SD mux (`sd-mux-ctrl`) switches the card between host and DUT. An HTTP-switchable power relay with metering (e.g. Shelly Gen2 `Switch.Set` / `Switch.GetStatus` `apower`) does cold boots and records watts.
- **Workflow.** Runs only on `workflow_dispatch` and a nightly `schedule` on `main` of this repository, never on `pull_request`. Runner labels `[self-hosted, linux, nexusai-5b]`, `concurrency: board-5b`. Reference: https://docs.github.com/en/actions/hosting-your-own-runners/managing-self-hosted-runners/about-self-hosted-runners (self-hosted runner security).

**Evidence.** Transcripts are redacted, xz-compressed and hashed, then committed under `docs/evidence/board/<YYYY-MM-DD>-<suite>-<image_sha256[:12]>/`. Each run appends entries to CI's `docs/evidence/board/manifest.json` (`nexusai-board-evidence/1`). Large soak transcripts follow decision 6.

**Rejected: raw `.state/` logs or GitHub artifacts.** Artifact retention is days, not the ISO 13485 horizon.

### D7. Soak = probe-driven, with pass criteria computed offline from a CSV

**Rejected: grepping ad-hoc `free` / `htop` output.** Heap `oom_count` is visible today only through the dead `tool_registry` (`tool_registry.rs:332`), and nothing prints `audit::persist_dropped_count()` in a stable form.

**Chosen design.** A single versioned probe line (`soak probe`, C-SOAKPROBE). The same golden fixture is tested on both the Rust formatter and the Python parser. `tools/board_hil/soak_verdict.py` computes the verdict. The same verdict code runs for the QEMU soak and the board soak.

---

## Contracts

### Produced

**C-THERMAL** (new, owner SOAK). The pure part is host-mountable. The glue part is `soc-rk3588`-aware and compiles to a no-sensor stub elsewhere.

```rust
// src/kernel/thermal_policy.rs — pure, no crate:: imports (mounted in tests/kernel_unit_tests.rs `mod kernel`)
pub const CHANNELS: usize = 7; // TSADC chn: 0 package, 1 bigcore0, 2 bigcore1, 3 littlecore, 4 center, 5 gpu, 6 npu
pub enum ThermalState { Unmonitored, Normal, Warm, Hot, Critical, SensorFault, Cooldown }
pub enum Domain { CpuLittle, CpuBig, Npu }
pub struct Trips { pub warm_mc: i32, pub hot_mc: i32, pub critical_mc: i32, pub hysteresis_mc: i32,
                   pub cooldown_resume_mc: i32, pub cooldown_hold_ms: u32, pub dwell_ms: u32, pub confirm_samples: u8 }
pub const DEFAULT_TRIPS: Trips;
pub struct Transition { pub from: ThermalState, pub to: ThermalState, pub max_mc: Option<i32>, pub hottest: Option<u8> }
pub struct Policy { /* state, confirm counters, dwell timer, last sample */ }
impl Policy {
    pub fn new(trips: Trips, after_thermal_reset: bool, monitored: bool) -> Self;
    pub fn update(&mut self, now_ms: u64, sample: &[Option<i32>; CHANNELS]) -> Option<Transition>;
    pub fn state(&self) -> ThermalState;
    pub fn ceiling_mhz(&self, d: Domain) -> u32;       // u32::MAX = no cap
    pub fn admit_inference(&self) -> bool;
    pub fn max_mc(&self) -> Option<i32>;
}
pub struct UiCopy { pub value: &'static str, pub lines: [&'static str; 4] }
pub fn ui_copy(state: ThermalState) -> UiCopy;        // the ONLY source of GUI thermal text

// src/kernel/thermal.rs — glue
pub fn init(uart: &mut crate::drivers::uart::Uart);   // after fault::boot_init; reads fault::last_boot_cause()
pub fn poll(now_ticks: u64);                           // rate-limited to 250 ms; safe to call from service_pump
pub fn request_mhz(d: thermal_policy::Domain, mhz: u32) -> u32; // returns the applied rate
pub enum HeavyWork { LlmInference, NpuDispatch, GuiBoost }
pub enum Admission { Allow, Throttled, Refuse(&'static str) }
pub fn admit(w: HeavyWork) -> Admission;
pub struct ThermalSummary { pub state: ThermalState, pub max_mc: Option<i32>, pub per_channel: [Option<i32>; 7],
                            pub tshut_armed: bool, pub throttle_events: u32, pub glb_rst_con: Option<u32> }
pub fn summary() -> ThermalSummary;
```

**C-SOAKPROBE** (new, owner SOAK): `soak probe` prints exactly one line. Unknown or unavailable fields print `na`. New fields are appended only, and `v` is bumped on any rename.

```
soak: v=1 up_ms=<u64> heap_in_use=<u64> heap_largest=<u64|na> heap_oom=<u64> frame_oom=<u64> audit_dropped=<u32> thermal=<state> temp_max_mc=<i32|na> throttle_ev=<u32> a55_mhz=<u32> a76_mhz=<u32|na> npu_mhz=<u32|na> idle_pct=<u8> uart_ovr=<u32> boot_cause=<str|na> streak=<u8|na> sup_faulted=<u32|na> net_rx_drop=<u64|na> wall=<u64|na>
```

The pure formatter is `src/kernel/soak_probe.rs::format_v1(&ProbeFields, &mut [u8]) -> usize`. The golden line lives in `tests/fixtures/soak/probe_v1.txt`, and the parser is `tools/board_hil/probe.py::parse_v1(line) -> dict`.

**C-BOARDHIL** (new, owner SOAK; consumed by FAULT, TIME, EFS2, AUDIT, OTA and MED board batches). Python package `tools/board_hil/`:

```python
class BoardConsole:        # console.py — serial; macOS IOSSIOSPEED or Linux termios; prompt-at-end semantics
    def __init__(self, port: str, baud: int = 1_500_000, log_path: str | None = None)
    def expect(self, pattern: str, timeout: float) -> re.Match
    def run(self, cmd: str, timeout: float = 60.0) -> str     # echo and prompt stripped
    def transcript(self) -> str
    def close(self) -> None
class PowerSwitch(Protocol):   # power.py — backends: manual | shelly | command
    def on(self) -> None; def off(self) -> None; def cycle(self, off_s: float = 10.0) -> None; def watts(self) -> float | None
class SdMux(Protocol):         # sdmux.py — backends: manual | sdwire
    def to_host(self) -> str; def to_dut(self) -> None
def flash_image(img: Path, mux: SdMux, verify: bool = True) -> str   # flash.py — returns image sha256
def new_run_dir(root: Path, suite: str, image_sha256: str, day: str) -> Path              # evidence.py
def archive_transcript(src: Path, run_dir: Path) -> dict   # redact → DLP/secret scan (refuse on hit) → xz → sha256
def append_manifest(manifest: Path, entries: list[dict]) -> None
```

A suite file (`tools/board_hil/suites/*.json`):

```json
{"schema":"nexusai-board-suite/1","name":"nightly","image":"make image-orangepi-5b-llm",
 "checks":[{"id":"T1","evidence_check":"thermal_sensors_sane","cmd":"thermal status",
            "expect":"sensor_ok=1 .*state=(normal|warm)","timeout_s":10,"requires_cmd":"thermal"}]}
```

A check whose `requires_cmd` answers "unknown command" is recorded as `skipped`, not `fail`, so one suite spans images from before and after each workstream lands.

Manifest entries use CI's `nexusai-board-evidence/1` keys (`check, result, commit, image, log`) plus the optional keys `board_serial, image_sha256, transcript_sha256, duration_s, suite, run_dir`. **CI's readiness gate must ignore unknown keys.** SOAK records these check names:
- `thermal_sensors_sane`
- `thermal_trip_throttles` (the name CI's Task 18 keys on)
- `thermal_critical_refuses_inference`
- `thermal_tshut_resets`
- `idle_wfi_console_ok`
- `pmic_readback_ok`
- `hil_nightly_pass`
- `soak_24h_pass`
- `soak_72h_pass`

### Consumed

- **C-FAULT** (FAULT): `fault::last_boot_cause() -> BootCause` (only `ThermalReset` matters here); `supervisor::heartbeat(ServiceId, now_ticks)` for a new `ServiceId::Thermal` that `task_thermal` issues, so a stalled governor is itself supervised. **Adaptation:** FAULT's `ServiceId` enum gains `Thermal`, added by SOAK-5. The `RESET_ROUTING` table and `decode_glb_rst_st` are used read-only.
- **C-SVC** (SVC): `service_pump(origin)` calls `crate::kernel::thermal::poll(now)` for every origin. `thermal::poll` is idempotent and rate-limited, so double calls from the main loop and the pump are harmless.
- **C-EVIDENCE / C-QEMUHARNESS / C-FEATUREMATRIX** (CI): the board manifest file and schema; `QemuConsole` and `tools/qemu_harness/scenarios/<name>.py` for `thermal.py` and `soak.py`; a `tools/ci/feature_matrix.json` entry for the new `thermal-injection` feature.
- **C-UCFCHECK** (TRUTH): the new controls PWR-001 and HIL-001, the risk and the hazard row must pass `ucf_export.py --check`.
- **C-TIME** (TIME): `wallclock::now_unix_secs()` fills the probe's `wall=` field and stamps thermal audit events. `None` prints `na`.
- **C-NET** (NET): the soak's network leg pings `ipv4_config().gateway` (off-link after NET lands).
- Not consumed: C-BLK, C-KEYROLES, C-SIGNEDCONF, C-ENTROPY, C-AUDITSHIM (`thermal.rs` glue is not mounted; the audit emission is covered by the QEMU scenario).

---

## Tasks

### SOAK-0 — Make the gap visible in the compliance record now (S)
- **Files:** `docs/compliance/risks.yaml`, `docs/compliance/RISK_FILE_14971.md`, `docs/compliance/UCF_CONTROLS.yaml`, then regenerate with `python3 tools/compliance/ucf_export.py --emit`.
- **Approach:**
  - Add the risk "Uncontrolled SoC temperature under sustained inference in a fanless enclosure" (asset: device availability and housing temperature; patient_safety: true; controls_planned: [PWR-001]). Its id is the next free `R-` id at merge time; EGRESS already claims R-035…R-037.
  - Add a thermal hazard row after TRUTH's H-09…H-15 (next free `H-` id, provisional severity 3, evaluation owner COMPLY).
  - Add UCF **PWR-001** "Thermal and power-rail protection" (TSADC monitoring, OPP ceiling, hardware TSHUT, verified PMIC writes). Mappings to confirm with COMPLY: iso_14971 7.1, iec_62304 5.2.2, soc2 A1.2, iso_27001 A.7.11, nist_csf PR.IR-02.
  - Add UCF **HIL-001** "Target-hardware soak and hardware-in-the-loop verification". Mappings: iec_62304 5.6/5.7, iso_13485 7.3.6, soc2 CC8.1, fda_premarket performance testing.
  - Both controls start as `status: gap` with notes citing this plan. They are flipped only in SOAK-15.
  - Also add to `docs/PRODUCTION_READINESS.md` blocker 6 a line naming thermal protection, not only soak.
- **Test:** `python3 tools/compliance/ucf_export.py --check` passes (C-UCFCHECK rules: status/text agreement, evidence paths must exist, so no evidence paths are cited yet).
- **Verify:** doc, ci. **Depends on:** TRUTH.

### SOAK-1 — Versioned board-evidence store and archiver (M) — board-support-v04
- **Files:** create `tools/board_hil/__init__.py`, `tools/board_hil/evidence.py`, `tools/board_hil/record_manual_run.py`, `tools/board_hil/redact.py`, `tools/board_hil/tests/test_evidence.py`, `docs/evidence/board/README.md`; modify `.gitattributes` (only if decision 6 picks git LFS), `docs/ORANGEPI_5B_BOARD.md` (an "Archiving a board session" section).
- **Approach:**
  - `record_manual_run.py --suite fault-A --transcript <log> --image-cmd "make image-orangepi-5b-llm FAULT_FEATURE=fault-injection" --image <img> --result A1=pass --result A2=fail:"glb_rst_con=0x0"` archives a *manually driven* batch today. It computes the image sha256, the commit (`git rev-parse HEAD` plus a dirty flag, **refusing** a dirty tree unless `--allow-dirty` records it), redacts, compresses, and writes `run.json` plus a `checklist.md` rendered from the results. It then appends one manifest entry per check.
  - `redact.py` masks secret-bearing lines (the same verbs `cli.rs` keeps out of history, e.g. `wifi configure`, `llm remote key`, plus PEM blocks and 32+ hex runs after `key`/`seed`). It then runs a PHI screen (MRN-, DOB- and name-shaped HL7 PID fields). On a hit it **refuses** and prints line numbers, because HIL runs must use synthetic data only.
  - The size policy follows decision 6.
  - The README states the retention policy, the directory layout, who may mark a check pass (only the tool, never by hand), and how an auditor verifies `transcript_sha256`.
  - The historical `.state/uart` transcripts are handled per decision 10.
- **Test:** `python3 -m unittest tools/board_hil/tests/test_evidence.py`:
  - `test_manifest_append_keeps_schema`
  - `test_dirty_tree_refused`
  - `test_secret_line_redacted`
  - `test_phi_hit_refuses_archive`
  - `test_run_dir_name_is_date_suite_sha12`

  Ask CI to add `tools/board_hil/tests` to its Python job (testing-ci-release-18).
- **Verify:** host, ci, doc. **Depends on:** CI Task 4 (manifest file and schema).

### SOAK-2 — HIL library: console, power, SD mux, flash; port the first-boot test (M) — board-support-13
- **Files:** create `tools/board_hil/console.py`, `power.py`, `sdmux.py`, `flash.py`, `config.py` (`~/.config/nexusai-hil.toml`: port, baud, power backend, mux serial, board_serial), `tools/board_hil/tests/fake_board.py`, `tests/test_console.py`, `tests/test_flash.py`; modify `tools/board_llm_firstboot_test.py` (re-base onto `BoardConsole`/`PowerSwitch`; the `manual` backend keeps today's "POWER-CYCLE THE BOARD NOW" prompt).
- **Approach:**
  - `BoardConsole` lifts `Board` from `board_llm_firstboot_test.py:90-162`, including the prompt-must-be-last rule that protects `llm infer` spinners. It adds Linux baud setup and a transcript tee.
  - `flash_image` writes with `dd`/`os.write` in 4 MiB chunks to the mux's block device and reads back to verify the sha256. It refuses any device that is not the configured mux's (it matches the by-id path), so a runner can never write the host disk.
  - `PowerSwitch.cycle()` records `watts()` before and after. The "shelly" backend uses the HTTP RPC `Switch.Set` / `Switch.GetStatus` (https://shelly-api-docs.shelly.cloud/gen2/ComponentsAndServices/Switch). The "command" backend runs a configured shell command (`usbrelay`, `uhubctl`).
  - `SdWireMux` shells out to `sd-mux-ctrl` (Tizen SDWire tooling, https://wiki.tizen.org/SDWire).
- **Test:** `fake_board.py` is a pty that emulates `root@DigiCyst ~ % ` and scripted replies:
  - `test_run_waits_for_prompt_at_end` (spinner redraw does not end a command)
  - `test_unknown_command_detected`
  - `test_flash_refuses_non_mux_device`
  - `test_manual_power_prompts`
- **Verify:** host. **Depends on:** SOAK-1 (evidence writing).

### SOAK-3 — Pure RK3588 OPP tables (S)
- **Files:** create `src/drivers/rk3588_opp.rs`; modify `src/drivers/mod.rs`, `src/drivers/cru_rk3588.rs` (`lpll_params` at :2080 and `cpub_params` at :2161 become calls into `rk3588_opp`), `src/kernel/cli.rs` (the `uv` match at :25781 and the NPU match at :41692), `src/kernel/cpu_boost.rs` (`BOOST_*` consts), `tests/kernel_unit_tests.rs` (top-level `#[path = "../src/drivers/rk3588_opp.rs"] mod rk3588_opp_under_test;`, next to `rk806_under_test` at :26).
- **Approach:**
  - Move the rate→(m,p,s) tables and the rate→µV OPP tables into one crate-free module, keeping their source comments (U-Boot `clk_pll.c`, BSP `cluster0_opp_table` / `npu_opp_table`).
  - Add `a55_rates()`, `a76_rates()`, `npu_rates()`, `floor_rate(domain_rates, mhz)` and `a55_uv_for(mhz)`.
  - No behaviour change: `cpu clk` and `cpu_boost` produce identical register writes.
- **Test:**
  - `opp_lpll_vco_within_2250_4500_mhz`
  - `opp_cpub_vco_within_2250_4500_mhz`
  - `opp_a55_uv_matches_bsp_table` (1008→675 mV, 1416→762.5, 1608→850, 1800→950)
  - `opp_floor_rate_never_rounds_up`
- **Verify:** host. **Depends on:** —

### SOAK-4 — RK3588 TSADC driver (M) — drivers-hardware-v02, APPX drivers-hardware-v03, platform-boot-time-power-10
- **Files:** create `src/drivers/tsadc_rk3588.rs` (pure top half, MMIO bottom half behind `#[cfg(all(target_os = "none", feature = "soc-rk3588"))]`, the rk806.rs pattern); modify `src/drivers/mod.rs`, `src/kernel/memory.rs` (`RK3588_TSADC_BASE = 0xFEC0_0000`), `tests/kernel_unit_tests.rs` (`mod tsadc_rk3588_under_test`).
- **Register facts** (all board-verify). Sources: mainline `drivers/thermal/rockchip_thermal.c` (https://github.com/torvalds/linux/blob/master/drivers/thermal/rockchip_thermal.c), `arch/arm64/boot/dts/rockchip/rk3588-base.dtsi`, `drivers/clk/rockchip/clk-rk3588.c`, `rst-rk3588.c`.
  - **Base and IRQ:** base 0xFEC0_0000, size 0x400; GIC_SPI 397, unused (D1).
  - **Registers:** `USER_CON 0x00`, `AUTO_CON 0x04`, `AUTO_SRC_CON 0x0C`, `HT_INT_EN 0x14`, `HSHUT_GPIO_INT_EN 0x18`, `HSHUT_CRU_INT_EN 0x1C`, `INT_PD 0x24`, `HSHUT_PD 0x28`, `DATA(ch) 0x2C+4ch`, `COMP_INT(ch) 0x6C+4ch`, `COMP_SHUT(ch) 0x10C+4ch`, `HIGHT_INT_DEBOUNCE 0x14C`, `HIGHT_TSHUT_DEBOUNCE 0x150`, `AUTO_PERIOD 0x154`, `AUTO_PERIOD_HT 0x158`.
  - **Bits:** `AUTO_EN BIT0 | mask BIT16`; polarity mask `BIT24` (value BIT8 for high-active; RK3588 is low-active); `AUTO_SRC_EN(ch) BIT(ch) | BIT(16+ch)`; `DATA_MASK 0x1FF`.
  - **Code table** `rk3588_code_table` (ADC_INCREMENT): {215→-40 °C, 285→25 °C, 350→85 °C, 395→125 °C}. 7 channels.
  - **Clocks:** `PCLK_TSADC = CLKGATE_CON(12)` bit 0, `CLK_TSADC = CLKGATE_CON(12)` bit 1, mux `CLKSEL_CON(41)[8]` (gpll/xin24m), div `CLKSEL_CON(41)[7:0]`. Target 2 MHz = xin24m / 12.
  - **Resets:** `SRST_P_TSADC` / `SRST_TSADC` = `SOFTRST_CON(12)` bits 0/1.
  - **CRU offsets:** CLKSEL 0x300+4n, CLKGATE 0x800+4n, SOFTRST 0xA00+4n, as used in `rk806.rs:139-146`.
- **Approach:**
  - **Pure half:** `code_to_mc(code) -> Option<i32>`, which interpolates linearly as `rk_tsadcv2_code_to_temp` does and returns `None` outside [215, 395]. `mc_to_code(mc) -> Option<u32>`. `init_program(trips) -> heapless-free [(u32 offset, u32 value); N]`: the exact write sequence as data, mirroring `rk_tsadcv8_initialize` → per-channel `tshut_mode(CRU)` + `tshut_temp(115 °C)` → `control(true)`. `clock_program() -> [(usize, u32); 4]` gives the hiword-masked CRU writes.
  - **MMIO half:** `snapshot_inherited()` reads AUTO_CON/AUTO_SRC_CON/COMP_SHUT/HSHUT_CRU_INT_EN *before any write*. That answers "did firmware arm TSHUT?" (drivers-hardware-v02). Then comes clock ungate, **with gate readback before any TSADC access** (the unclocked-block bus-stall class documented at `cru_rk3588.rs:1891-1900`), the reset pulse and `init_program` minus the TSHUT lines. `read_all() -> [Option<i32>; 7]`. `arm_tshut()` writes COMP_SHUT, AUTO_SRC_CON and HSHUT_CRU_INT_EN, and is called by the governor only after three sane samples (D1).
  - The file header records the dated rationale and the "hw-tshut-mode 0 = CRU" decision that closes FAULT's iomux handoff.
- **Test:**
  - `tsadc_code_to_mc_table_points` (215→-40000, 285→25000, 350→85000, 395→125000)
  - `tsadc_code_to_mc_interpolates` (e.g. 317 → 54538 ± 1)
  - `tsadc_out_of_table_codes_invalid` (0, 214, 396, 0x1FF → None)
  - `tsadc_mc_to_code_roundtrip_within_one_code`
  - `tsadc_init_program_matches_mainline_sequence` (asserts AUTO_PERIOD=5000, debounce=4, AUTO_CON=BIT24 before the enable, COMP_SHUT(ch)=code(115000), AUTO_SRC_CON=(1<<ch)|(1<<(16+ch)), CRU mode writes HSHUT_CRU_INT_EN=(1<<ch)|(1<<(16+ch)) and HSHUT_GPIO_INT_EN=1<<(16+ch), last write AUTO_CON=BIT0|BIT16)
  - `tsadc_clock_program_selects_xin24m_div12`
- **Board:** T1, T6. **Verify:** host, board. **Depends on:** — (T6 needs FAULT's `RESET_ROUTING` on the no-BL31 chain).

### SOAK-5 — Thermal policy and governor (M) — platform-boot-time-power-10, reliability-resilience-v02
- **Files:** create `src/kernel/thermal_policy.rs` (pure) and `src/kernel/thermal.rs` (glue); modify `src/kernel/mod.rs`, `src/main.rs` (call `kernel::thermal::init(&mut uart)` right after FAULT's `fault::boot_init`; register `task_thermal` next to `task_supervisor` at :3614 via `scheduler.add_periodic(task_thermal, now_ticks, freq / 8, freq / 4)`, **not** gated on `interpreter_busy()`/GUI as `task_supervisor` is at :369; heartbeat `ServiceId::Thermal`), `src/kernel/supervisor.rs` (the `ServiceId::Thermal` variant, per FAULT's rewrite), `src/kernel/llm_workers.rs` (`pub fn job_in_flight() -> bool`), `tests/kernel_unit_tests.rs` (`#[path = "../src/kernel/thermal_policy.rs"] pub mod thermal_policy;` inside `mod kernel`).
- **Approach:**
  - `Policy::update` implements D3: confirmation samples, per-level hysteresis, minimum dwell, SensorFault on stale or invalid data, and a Cooldown latch when `init` sees `BootCause::ThermalReset`.
  - `thermal.rs` holds the policy in a `spin::Mutex`-free single-core static, the same cooperative discipline as other core-0 state. It samples via `tsadc_rk3588::read_all()` and keeps `request[Domain]`. On each transition it logs `thermal: <from> -> <to> max=<mC> ch=<n>` on UART, emits `logging::log_security(…, "thermal", …)` and an `AuditAction::ThermalEvent`, with the discriminant decided at merge (see Risks). It then sets `pending_apply`.
  - `apply_if_safe()` runs when `!llm_workers::job_in_flight()`: frequency first through `cru_rk3588::{cpul_set_lpll_mhz, cpub_set_mhz, npu_set_clk_mhz}` with `rk3588_opp::floor_rate`, then the optional A76 rail step-down via `cpub_rail_set_uv`.
  - On non-RK3588 builds the backend is `Unmonitored`. The `thermal-injection` feature (SOAK-7) supplies an injected backend.
- **Test** (host):
  - `thermal_policy_escalates_after_confirm_samples`
  - `thermal_policy_single_spike_ignored`
  - `thermal_policy_hysteresis_no_flap_at_boundary`
  - `thermal_policy_min_dwell_respected`
  - `thermal_policy_sensor_fault_fails_safe_to_hot_ceilings`
  - `thermal_policy_stale_sample_is_sensor_fault`
  - `thermal_policy_critical_refuses_inference`
  - `thermal_policy_cooldown_after_thermal_reset`
  - `thermal_policy_ceiling_never_exceeds_request`
  - `thermal_policy_unmonitored_is_passthrough`
  - `thermal_policy_ceilings_are_supported_rates` (with `rk3588_opp_under_test`)

  QEMU coverage comes in SOAK-7.
- **Verify:** host, qemu. **Depends on:** SOAK-3, SOAK-4, FAULT (C-FAULT), SVC (C-SVC).

### SOAK-6 — Route every clock raise through the governor; inference gate (M) — reliability-resilience-v02
- **Files:** `src/kernel/cpu_boost.rs`, `src/kernel/cli.rs` (`handle_cpu_clk_command` :25741, `cpu_boost_max_for_gui` :25727, `npu clk` handler around :41692, `status` aggregate :44758), `src/drivers/cru_rk3588.rs` (`npu_boost_max` :887 and `npu_boost_gpll_max` :818 go through `thermal::request_mhz(Domain::Npu, …)`), `src/drivers/npu.rs` (`ensure_npu_clock_once` :4380), `src/kernel/llm_engine.rs` (entry gate beside `boost_for_npu_once` at :9903 inside `infer_with_progress_control_inner` :9845; per-token gate in `Model::generate` :8539; new `EngineErrorCode::ThermalLimit = 15` with label `"thermal-limit"` in the enum at :166), `src/kernel/wm.rs` (:7764, via the cli helper).
- **Approach:**
  - `boost_for_npu_once` stops being a latch. It calls `thermal::request_mhz` for CpuLittle/CpuBig and keeps its voltage-before-frequency order. The header comment at :18-20 is rewritten to point at the governor, dated.
  - `cpu clk` prints `capped=<mhz> reason=thermal:<state>` when the ceiling bites. `cpu_boost_max_for_gui` requests through `thermal::admit(HeavyWork::GuiBoost)` and the A55 policy of decision 3.
  - The entry gate returns `Err(EngineErrorCode::ThermalLimit)` with an audited `DataRead`/Failure entry, like the existing `FeatureDisabled` path at :9890-9900. The per-token gate calls `thermal::poll(now)` then `apply_if_safe()`, and aborts with the same code in Critical. Every caller (CLI, Python FFI, GUI, agent) gets it because it lives in the engine, not in the CLI progress closure (`cli.rs:3216`).
  - `status` gains `write_thermal_status`.
- **Test:** host tests stay in the policy module. QEMU: `make test-thermal-qemu` (SOAK-7) asserts refusal and recovery through the stub-NPU inference path. Board: T3, T4.
- **Verify:** host, qemu, board. **Depends on:** SOAK-5.

### SOAK-7 — `thermal` CLI, injection feature, QEMU scenario (S)
- **Files:** `src/kernel/cli.rs` (a `thermal` family: `status` / `watch <s>` / `trip <warm|hot|critical> <mC>` / `inject <ch|all> <mC>` / `tshut-test <mC>`, the last three only with `thermal-injection`; add `thermal` + `status` → Advisory in `console_delegation_required_tier` near :16222, everything else falls through to Full), `Cargo.toml` (`thermal-injection = []` with a comment naming it bench/QEMU-only; `build.rs` emits `compile_error!` when it is combined with `medical-device` or with `NEXUSAI_RELEASE_IMAGE=1`), `tools/qemu_harness/scenarios/thermal.py`, `Makefile` (`test-thermal-qemu`, mirroring test-cli's provisioned-seed prerequisites at :3713), `tools/ci/feature_matrix.json` (entry), `docs/python_api/` (none), `HANDBOOK.md` (thermal console section).
- **Approach:** `thermal status` prints one parseable line per channel plus a summary: `thermal: state=<s> backend=<tsadc|injected|none> max_mc=<n> tshut_armed=<0|1> glb_rst_con=0x<v>|na throttle_ev=<n>`. The QEMU scenario:
  1. Boot and read `state=unmonitored`.
  2. `thermal inject all 90000`, then `state=warm` within 1 s.
  3. `thermal inject all 106000`, then `state=critical`.
  4. `llm infer 4 hi` answers `thermal-limit`.
  5. The audit tail shows the event.
  6. `thermal inject all 60000`, then back to `normal` after the dwell.
- **Test:** `make test-thermal-qemu` (per-PR QEMU CI job via CI's harness).
- **Verify:** qemu, ci. **Depends on:** SOAK-5, SOAK-6, CI (C-QEMUHARNESS, C-FEATUREMATRIX).

### SOAK-8 — GUI shows real thermal state or says it is not monitored (S) — APPX platform-boot-time-power-v03
- **Files:** `src/kernel/wm.rs` (:3994, :4533, :4544, :4574-4581, :4629-4633, :5169, :5296 read `thermal::summary()` + `thermal_policy::ui_copy`), `src/kernel/python.rs` (`extern "C" fn nexusai_gui_thermal_summary(state_out: *mut u8, max_mc_out: *mut i32) -> i32`, next to `nexusai_gui_get_theme_color` :7092), `micropython_port/nexusai_mp.c` (`_gui.thermal_summary()` → `(state:str, max_mc:int|None)`), `micropython_port/gui.py` (thin wrapper), `micropython_port/gui_illustration.py` (:100, 141, 189, 252-261), `docs/python_api/gui.md`.
- **Approach:**
  - All thermal strings come from `ui_copy(state)`. "No thermal warning is active." appears only for `Normal` backed by a live sensor. QEMU shows "Not monitored".
  - The row value is `"<State> <n>°C"`, and the colour follows the theme's success/warning/error tokens.
  - The "Thermal Ceiling" row shows the current ceiling ("full speed" / "capped 1416 MHz").
  - Other fabricated dashboard values (e.g. "14 jobs", "82% warm" at `wm.rs:3988-4000`) are handed to **PYGUI**.
- **Test:**
  - `thermal_ui_copy_never_claims_no_warning_without_sensor`
  - `thermal_ui_copy_every_state_has_text`
  - A `tests/gui_python/` case asserting `gui.thermal_summary()` returns `('unmonitored', None)` on QEMU (`make test-gui-python`).
- **Verify:** host, qemu. **Depends on:** SOAK-5.

### SOAK-9 — Primary-core idle: WFI with UART RX wake source (M) — platform-boot-time-power-10
- **Files:** create `src/kernel/idle_policy.rs` (pure); modify `src/main.rs` (idle block :4144-4180: replace the `cfg!(feature = "board-orangepi-5b")` spin with `idle_policy::decide(...)` → `arch::aarch64::wfi_with_irqs_masked_check(...)`), `src/arch/aarch64.rs` (`fn idle_wfi(still_idle: impl Fn() -> bool)` doing `daifset #2; if still_idle() { wfi }; daifclr #2`), `src/drivers/uart.rs` (`pub fn arm_rx_wake()` / `disarm_rx_wake()` on `IER` bit 0 under `soc-rk3588`; an LSR overrun counter `uart_overruns()` sampled in `read_byte_nonblocking`), `src/kernel/interrupts.rs` (`UART2_INTID = 365` branch in `irq_current_el_spx_handler` :124 that calls `uart::disarm_rx_wake()`; `init_irq_routing` :81 enables it under `soc-rk3588`), `src/kernel/cli.rs` (`idle spin|wfi|status`), `tests/kernel_unit_tests.rs`.
- **Approach:**
  - `idle_policy::decide(IdleInputs { rx_pending, tick_pending, work_done_this_iter, now_ticks, last_work_ticks, quiet_ticks, wake_armed, mode }) -> IdleAction::{Spin, Wfi}`. WFI requires `mode == Wfi`, an armed wake source, no pending RX/tick, and a quiet window of ≥ 2 ms since the last work.
  - `work_done_this_iter` is OR-ed from cli/net/usb poll return values. Where a poll returns `()`, SOAK adds a `-> bool` "did work" result: `drivers::usb_xhci::poll`, `net::poll`.
  - On QEMU the existing WFI path is kept with the same policy. PL011 RX wake is out of scope.
  - FAULT's watchdog petting runs from the timer IRQ, which still fires at 200 Hz, so WFI does not starve it.
  - Metrics: wakes by source and `idle_pct`, fed from `metrics::record_cpu_idle`.
- **Test:**
  - `idle_policy_never_wfi_with_rx_pending`
  - `idle_policy_requires_quiet_window`
  - `idle_policy_spin_when_wake_unarmed`
  - `idle_policy_mode_spin_overrides`

  QEMU: the existing `make test-cli` must stay green; the policy also runs on QEMU. Board: I1-I4.
- **Verify:** host, qemu, board. **Depends on:** FAULT (timer-IRQ petting); coordination with KERNEL (core-kernel-10 later subsumes the wake-only handler).

### SOAK-10 — RK806 MISO root cause: consolidated bring-up + `pmic diag` matrix (M) — platform-boot-time-power-11
- **Files:** `src/drivers/rk806.rs`, `src/drivers/spi_rk3588.rs`, `src/kernel/cli.rs` (a `pmic` family: `pmic status`, `pmic diag`), `tests/kernel_unit_tests.rs`.
- **Approach:**
  1. **Consolidate bring-up.** Factor the four copies of the CRU-ungate + pinmux block (`rk806.rs:139-146, 166-189, 279-289, 363-370, 394-401`) into one `fn spi2_bringup()` that always applies mux **and** pull-up/drive, so `set_vdd_cpu_lit_uv*` no longer depends on the GPU/SD path having run first.
  2. **Fix the ID probe.** Add pure `RK806_CHIP_NAME = 0x5A`, `RK806_CHIP_VER = 0x5B`, `RK806_ID = 0x8060`, `RK8XX_ID_MSK = 0xFFF0` (mainline `include/linux/mfd/rk808.h`, `drivers/mfd/rk8xx-core.c`, board-verify) and `fn chip_id_ok(name, ver) -> bool`, replacing the 0x0017 "chip_ver" read.
  3. **Configurable SPI.** `spi_rk3588::SpiConfig { mode: u8, rsd: u8 /*0..=3, CR0[15:14]*/, sclk_hz: u32 }` and `SpiMaster::write_then_read(cs, cfg, tx, rx)` implementing mainline's `spi_write_then_read` shape: a TR phase for the command bytes, then XFM_RO (`CR0[19:18] = 0b10`) with `CTRLR1 = n-1` and CS held (`spi-rockchip.c` `CR0_XFM_RO 0x2`, `CR0_RSD_OFFSET 14`, `CR0_SCPH_OFFSET 6`, `CR0_SCPOL_OFFSET 7`).
  4. **`pmic diag`.** For each variant {full-duplex 4B, write-then-read} × {rsd 0..3} × {mode 0, mode 3} × {1 MHz, 100 kHz}, read CHIP_NAME, CHIP_VER and BUCK2_ON_VSEL and print raw bytes plus `peak_txflr` / `busy_cleared`. It also samples the GPIO0_B3 pad (MISO) with CS idle via GPIO0 `EXT_PORT` (GPIO0 base `0xFD8A_0000` + `0x70`, mainline `gpio-rockchip.c` v2 `ext_port`, board-verify) with the pull-up applied.
  5. **Record the winning variant.** Whichever variant yields `chip_id_ok` becomes the default in `read_reg`, and `pmic status` reports `readback=verified variant=<v>` or `readback=dead`.
- **Test:**
  - `rk806_chip_id_regs_match_rk808_h`
  - `rk806_chip_id_ok_masks_low_nibble`
  - `spi_cfg_ctrlr0_bits` (a pure `ctrlr0_value(cfg, xfm) -> u32`, asserting RSD/XFM/SCPH/SCPOL placement)
  - `spi_write_then_read_frame_split`
- **Board:** P1, on FAULT's Flash A. **Verify:** host, board. **Depends on:** —

### SOAK-11 — RK806 status, faults, verified boost and power-off (M; gated on SOAK-10 finding a working read) — platform-boot-time-power-11
- **Files:** `src/drivers/rk806.rs`, `src/kernel/cpu_boost.rs`, `src/kernel/cli.rs`, `src/kernel/thermal.rs`, `src/kernel/fault.rs` (FAULT's `shutdown` path: `RK806 DEV_OFF` on the no-BL31 chain), `tests/kernel_unit_tests.rs`.
- **Approach:**
  - **Boot-time status.** Read `ON_SOURCE 0x74` / `OFF_SOURCE 0x75` → `pmic: on_source=… off_source=…`, plus a probe field and an audit line. This is brown-out/UVLO forensics for the soak.
  - **Interrupt poll.** Poll `INT_STS0 0x77` / `INT_STS1 0x79` at 1 Hz from `task_thermal`: bits `PWRON_FALL/RISE/PWRON/PWRON_LP/HOTDIE/VDC_RISE/VDC_FALL/VB_LO` in STS0, WDT BIT7 in STS1 (`rk808.h`). Clear by write-back (`ack_base = INT_STS0`, `rk8xx-core.c`). `HOTDIE` forces the governor to `Hot`. `VB_LO`/`VDC_FALL` are audited as supply faults. `PWRON_LP` follows decision 11.
  - **Verified boost.** On the 5B `cpu_boost` switches to the strict `set_vdd_cpu_lit_uv` (readback-verified), and the A55 is clocked above 816 MHz only if the readback matched. The A55 voltage steps down after a frequency drop (completes D2).
  - **RST_FUN.** `SYS_CFG3 0x72` bits [7:6] are set by read-modify-write per decision 8, so that FAULT's watchdog and TSHUT global resets (which drive the PMIC RESETB via `PMU1SGRF_SOC_CON(0)`) restart the PMU rails. This is FAULT check A8, "wedged rail survives soft reboot".
  - **Power-off.** `DEV_OFF` (`SYS_CFG3` BIT0, the mainline `rk808_power_off` RK806 case) by RMW becomes `shutdown` on the no-BL31 chain (FAULT decision 6).
  - **No-MISO fallback.** If SOAK-10 fails: sample the `INT` pin GPIO0_A7 level only (reported as `pmic: int_pending=1` with no decode), keep A55 ≤ 816 on clinical images, and plan no DEV_OFF/RST_FUN writes.
- **Test:**
  - `rk806_int_sts_decode`
  - `rk806_on_off_source_decode` (a pure decoder: raw bit list, since mainline has no names for the bits — documented as raw)
  - `rk806_sys_cfg3_rmw_sets_only_requested_bits`
- **Board:** P2, P3 plus the FAULT A8/B5 re-run. **Verify:** host, board. **Depends on:** SOAK-10, FAULT.

### SOAK-12 — `soak probe` command, soak definitions and verdict tool (M) — reliability-resilience-12
- **Files:** create `src/kernel/soak_probe.rs` (pure formatter), `tests/fixtures/soak/probe_v1.txt`, `tools/board_hil/probe.py`, `tools/board_hil/soak_verdict.py`, `tools/board_hil/tests/test_soak_verdict.py`, `docs/development/SOAK_AND_HIL.md`; modify `src/kernel/cli.rs` (`soak probe` glue collecting `allocator` `HeapStats` (`allocator.rs:28`), `frame_allocator` stats (`frame_allocator.rs:26`), `audit::persist_dropped_count()` (`audit.rs:592`), `thermal::summary()`, `uart_overruns()`, `metrics`, FAULT `last_boot_cause()`/streak, supervisor faulted count, net drop counter where it exists, else `na`; classified Advisory), `tests/kernel_unit_tests.rs`.
- **Approach:**
  - `SOAK_AND_HIL.md` defines the suites and pass criteria. The defaults below are decision 12.
  - **nightly (≈45 min, board):** flash, cold boot via relay, then the smoke checks: `thermal status`, `pmic status`, `fault status`, `llm verify` (CRC tripwire), `ai nxgraph selftest`, `fs fsck` when present, `net status`, gateway ping, `time status`. A `reboot` leg follows (after FAULT), then 20 min of mini-soak.
  - **soak24:** the workload mix repeats every 5 min:
    - an `llm infer 64` burst;
    - one pass of the four medical listeners, driven from the host by importing `tools/medical_test_env/clients.py` `suite_fhir/suite_mllp/suite_dicom/suite_ieee11073` against the board IP;
    - an SSH connect/command/disconnect;
    - a 1 MiB EFS2 write/read/delete cycle;
    - a 10 s GUI Python app;
    - `soak probe` every 60 s, quiescent probes after each cycle.
  - **soak72:** soak24 for 72 h plus two relay power cycles at 24 h and 48 h. After each: `fs fsck` clean, audit chain continuous, `llm verify` unchanged, `fault status` = `cold-power-on`.
  - **thermal:** T-series (Board verification needs).
  - **Pass criteria** (`soak_verdict.py`):
    - zero unexpected resets (`up_ms` monotonic and `boot_cause` unchanged, except scheduled power cycles);
    - `heap_oom`, `frame_oom`, `audit_dropped`, `uart_ovr` deltas = 0;
    - quiescent `heap_in_use` slope after a 2 h warm-up ≤ 64 KiB/h, and max-min ≤ 4 MiB;
    - `heap_largest` at the end ≥ 90 % of the warm-up value;
    - listener pass rate ≥ 99.9 %, each exchange ≤ 5 s;
    - no `PANIC`, `TRAP_EC`, `SAFE-HOLD` or `nexusai-allocator: OOM` in the transcript;
    - `thermal` never `critical` or `sensor_fault` under the declared ambient; `temp_max_mc` recorded against the envelope;
    - every console probe answered within 5 s.
- **Test:**
  - `soak_probe_format_v1_matches_golden` (Rust)
  - `test_parse_golden_v1`, `test_na_fields`
  - `test_verdict_detects_leak_slope`, `test_verdict_detects_reset`, `test_verdict_scheduled_power_cycle_allowed`, `test_verdict_oom_delta_fails`, `test_verdict_warmup_excluded` (Python, synthetic CSVs)
- **Verify:** host, doc. **Depends on:** SOAK-5 (thermal fields), FAULT; fields degrade to `na` without AUDIT/NET/TIME.

### SOAK-13 — QEMU soak on the CI harness; retire the ping loop (M) — reliability-resilience-12, testing-ci-release-17
- **Files:** create `tools/qemu_harness/scenarios/soak.py`; modify `Makefile` (`test-soak-qemu SOAK_SECS ?= 1800`, with the same provisioned-seed/virtio-gpu prerequisites as `test-edit-cli`/`test-cli`), `tests/uart_long_run_regression.py` (delete after parity, decision 13), `docs/development/SOAK_AND_HIL.md`.
- **Approach:**
  - The scenario boots via `QemuConsole` with hostfwd, then repeats a cycle: CLI (help/status), an EFS2 write/read/rm, a `python` one-liner, the stub-NPU `llm infer 8`, `ping 10.0.2.2`, an SSH round trip, and the medical client suites when the kernel was built with `medical-device`.
  - It runs `soak probe` every 30 s into a CSV and hands the CSV to `soak_verdict.py --profile qemu`. The QEMU profile scales the warm-up and slope thresholds and skips thermal.
  - It keeps the old script's useful semantics: silence fault after 60 s, response timeout 8 s.
  - CI runs `SOAK_SECS=1800` nightly, not per-PR, and records the result through `record_results.py make --suite qemu:soak`.
- **Test:** the scenario itself, plus `test_verdict_*` from SOAK-12.
- **Verify:** qemu, ci. **Depends on:** SOAK-12, CI (C-QEMUHARNESS, C-EVIDENCE).

### SOAK-14 — Self-hosted 5B HIL runner and board suites (L) — board-support-13, testing-ci-release-17
- **Files:** create `.github/workflows/board-hil.yml`, `tools/board_hil/run_board_suite.py`, `tools/board_hil/suites/{smoke,nightly,thermal,soak24,soak72}.json`, `docs/development/HIL_RUNNER.md`; modify `Makefile` (`board-hil SUITE=nightly`, which calls `run_board_suite.py`, plus a Linux-capable `flash-orangepi-5b-hil` that uses `tools/board_hil/flash.py` instead of `diskutil`), `docs/ORANGEPI_5B_BOARD.md`.
- **Approach:**
  - **Runner host (`HIL_RUNNER.md`):** the bill of materials (decision 4), the udev rules giving stable `/dev/nexusai-5b-uart` and SD-mux names, `nexusai-hil.toml`, runner registration with labels, a host with no other secrets, and the model pack and `fs_key_seed.bin` staged on the runner (never in the repo).
  - **Workflow:** triggers `workflow_dispatch` (input `suite`) and `schedule` nightly. It runs `if: github.repository == 'oeminaga/nexusai-os' && github.ref == 'refs/heads/main'` with `permissions: contents: write` limited to an evidence branch. Actions are SHA-pinned (CI's policy lint), and `concurrency: {group: board-5b, cancel-in-progress: false}`.
  - **Workflow steps:**
    1. Build the image on the runner (`make image-orangepi-5b-llm` with the runner's staged pack).
    2. `flash_image`.
    3. `power.cycle`.
    4. `run_board_suite.py`.
    5. `archive_transcript` + `append_manifest`.
    6. Push the evidence commit to the `hil-evidence` branch and open or refresh a PR (decision 6). Upload the compressed transcript as a workflow artifact for convenience.
  - **Suite runner:** executes checks in order and records `pass`/`fail`/`skipped` (unknown command). On a silent console it power-cycles, records `fail: board-unresponsive`, and continues with the remaining suites only if the board returns.
- **Test:** host: `test_suite_schema_validates`, `test_unknown_cmd_is_skipped`, `test_runner_power_cycles_on_silence` (with `fake_board.py`); CI's `check_workflow_policy.py` over `board-hil.yml`. Board: the first nightly run is the acceptance test.
- **Verify:** host, ci, board. **Depends on:** SOAK-1, SOAK-2, SOAK-12, CI (workflow policy, Task 5).

### SOAK-15 — Execute and archive: thermal characterisation, 24 h and 72 h soaks; flip controls (L)
- **Files:** `docs/evidence/board/**` (generated), `docs/architecture/thermal.md` (new: sensor map, trips, ceilings, TSHUT, enclosure and ambient assumptions, measured idle/load temperatures and watts, spin-vs-WFI delta), `HANDBOOK.md`, `docs/PRODUCTION_READINESS.md` (blocker 6 evidence links), `docs/compliance/UCF_CONTROLS.yaml` (PWR-001 and HIL-001 → `partial` or `implemented` with references to the run dirs), `docs/compliance/risks.yaml` (thermal risk residual), then `ucf_export.py --emit`; hand the hazard evaluation to COMPLY.
- **Approach:**
  - Run `thermal`, then `nightly` for 7 consecutive nights, then `soak24`, then `soak72`, on the release configuration (decision 7).
  - A failing soak is a finding, filed in `docs/compliance/ANOMALY_LOG.md` (COMPLY) with the run dir. It is never a threshold change.
  - PWR-001 becomes `implemented` only when T1, T3, T4 and T6 (or a documented T6 waiver, decision 1) plus I1-I3 are archived. HIL-001 becomes `implemented` only after 7 nightly passes and one `soak72` pass.
  - Tell CI to add `soak_72h_pass` and `thermal_tshut_resets` to the readiness gate next to `thermal_trip_throttles`.
- **Test:** `ucf_export.py --check` (evidence paths exist); `soak_verdict.py` outputs are committed with the runs.
- **Verify:** board, doc, ci. **Depends on:** SOAK-0…14, FAULT, SVC, AUDIT, EFS2, NET, TIME, MED (listener image).

---

## Board verification needs

Every check below is scripted in `tools/board_hil/suites/thermal.json` or `smoke.json`, so the same steps run by hand now (via `record_manual_run.py`) and on the runner later. Host tests and QEMU (`make test-thermal-qemu`, `make test-soak-qemu`) must pass on the same commit first.

**Flash S1 (bench; share it with FAULT's Flash A to save a flash).** Build: `make image-orangepi-5b-llm FAULT_FEATURE=fault-injection THERMAL_FEATURE=thermal-injection`. SOAK adds the `THERMAL_FEATURE` passthrough to the image recipe, as FAULT does for `FAULT_FEATURE`. Flash: `make flash-orangepi-5b-llm`. Cold boot (10 s unplug).

| # | Console action | Expected | What a failure means |
|---|---|---|---|
| P1 | `pmic diag` (run first, before any `cpu clk`) | Prints a matrix. At least one variant shows `name=0x80 ver=0x6?` (RK806_ID 0x8060 after masking 0xFFF0), with `gpio0_b3_idle=1`. | All zeros with `gpio0_b3_idle=0`: MISO is held low at board level (hypothesis e) → fallback path, decision 3. All 0xFF: RX FIFO never filled → controller config. A variant works only with rsd>0 or write-then-read → make it the default (SOAK-10 step 5). |
| T1 | Boot log, then `thermal status` | `tsadc: inherited auto_con=0x… src=0x… shut0=0x…`, then `tsadc: sane=3/3 armed tshut=115000 mode=cru`. `thermal status`: 7 channels between 25 and 70 °C at idle, `state=normal`, `tshut_armed=1`, `glb_rst_con=0x…FFDF` (FAULT A2). | All channels `na` or code 0: TSADC clock or reset, or AUTO not enabled. All channels identical: channel addressing. Idle > 90 °C: table or polarity wrong. **Do not arm TSHUT by hand** in any of these cases. `inherited auto_con` with AUTO_EN set: firmware already armed TSHUT → record its COMP_SHUT codes. |
| I1 | Idle 5 min with `idle spin`, then 5 min with `idle wfi`; `htop` and `thermal status` each time | With `wfi`: core-0 `idle_pct ≥ 90`, `wakes uart>0` after typing, and littlecore/package temperature measurably lower than with `spin` (record both). | `idle_pct` stays low: the quiet window never opens, so dump the `work_done` sources. Board hangs on the first keystroke: UART INTID or IER wrong → `idle spin` recovers; record `unknown_irq_last`. |
| I2 | Paste a 4 KiB line (`record_manual_run.py --paste 4096`) and `echo` it back; `uart stats` | Echo intact, `overruns=0`. | Overruns: the wake latency is too long → check that the UART wake actually fires (`wakes uart`). |
| I3 | From the host: `ping -i 0.01 -c 1000 <board>`; SSH interactive session | 0 % loss, SSH echo feels instant. | Loss only under `wfi`: GMAC RX ring overflow during sleep → lengthen the quiet window or add a GMAC wake source (KERNEL). |
| T2 | `thermal watch 1` in one SSH session; `llm infer 256 "write a long story"` ×5 at the console | littlecore (single-core image) or bigcore rises within seconds of decode, and the package tracks it. Record the peak. | No change under load: wrong channel map or a stale sample → SensorFault should be showing. |
| T3 | `thermal trip warm <current_max+3000>`, then run the T2 load | `thermal: normal -> warm`, `cpu clk status` measured MHz ≤ 1416 (A55), and after the load `warm -> normal` following the dwell. Evidence check `thermal_trip_throttles`. | Clock not reduced: the governor did not apply at a safe point. Check `pending_apply` in `thermal status`. |
| T4 | `thermal trip critical <current_max+2000>`, then `llm infer 8 hi` | `llm: thermal-limit` (refused), an audit line, the GUI row red. Reset the trips (`thermal trip default`). Evidence `thermal_critical_refuses_inference`. | Inference runs: the entry gate is not reached from this path. |
| T6 | **Destructive, bench only, last in the session.** `thermal tshut-test <current_max+2000>`, then the T2 load | Within seconds of crossing, the board resets with no software message. The next boot prints FAULT's `last reset: thermal-reset`, and `thermal status` shows `state=cooldown`. Evidence `thermal_tshut_resets`. | No reset: TSHUT → CRU global-reset routing is not armed on this chain, so there is **no hardware backstop**. That blocks PWR-001 and needs FAULT's `RESET_ROUTING` checked. Board does not come back: the SD card is stuck at 1.8 V after the global reset (FAULT decision 5). |
| T7 | `gui`, open Settings | Thermal row shows `Normal 4x°C`, and the sheet text matches `ui_copy`. | Static copy: SOAK-8 was not wired on the native path. |

**Flash S2 (only if P1 found a working read variant).** Same image with the SOAK-11 code.

| # | Action | Expected | What a failure means |
|---|---|---|---|
| P2 | Cold boot, then `pmic status`; `reboot`, then `pmic status`; FAULT `fault inject hang-irqoff`, then `pmic status` | `on_source`/`off_source` values differ by reset kind, and the raw bits are recorded (mainline does not name them). `readback=verified`. | Identical values: the registers are not latched → record them and drop them from forensics. |
| P3 | `cpu clk 1416` | `vdd_cpu_lit readback=ok 762500uV`, then measured ~1416 MHz. | Readback mismatch: the write did not take → the A55 stays at 816. |
| P4 | FAULT A8 re-run after setting RST_FUN per decision 8: `fault inject hang-irqoff`, wait for the reset, then `llm infer 8 hi` | A sane answer without an unplug. | Garbage: rails did not restart → RST_FUN mode or RESETB routing. |
| P5 | `shutdown` on the no-BL31 image | Board powers off (LEDs off). Power-relay watts drop to ≈ 0. | Stays on: DEV_OFF not accepted. |

**Soak runs (release configuration, decision 7; runner or manual).** These are `nightly` ×7, `soak24` and `soak72` as defined in SOAK-12, each archived with SOAK-1. The first soak before SVC/AUDIT land is expected to **fail** the listener-availability and `audit_dropped` criteria. That run is the baseline evidence of the defect, not a reason to relax criteria.

---

## Open decisions for the owner

1. **Trip points, TSHUT temperature and whether to run T6.** *Recommendation:* warm 85 / hot 95 / critical 105 °C, 5 °C hysteresis, hardware TSHUT 115 °C (mainline critical trip; below the DT's 120 °C hw-tshut). Run T6 once per board revision on a bench unit. The owner must also give the enclosure and maximum ambient; IEC 60601-1 touch-temperature limits apply to the housing, not the die. Without that spec the trips are provisional.
2. **Critical behaviour.** *Recommendation:* refuse new inference and abort in-flight decode at the next token (`thermal-limit`), cap all clocks, and audit. Never reset from software; the reset is the hardware TSHUT's job.
3. **A55 boosts while the RK806 readback is dead.** Today the GUI auto-runs `cpu clk max` (1800 MHz @ 950 mV) and `cpu_boost` goes to 1416 on a write it cannot verify. *Recommendation:* until P1/P3 prove readback, cap the A55 request at 1416 for inference and remove the automatic `max` from `cpu_boost_max_for_gui`, since 1416 is already "one bin below max" per `cpu_boost.rs:24-28`. On clinical images cap at 816 if SOAK-10 ends in the no-MISO fallback.
4. **HIL hardware.** *Recommendation:* a **second, dedicated** Orange Pi 5B, so HIL never blocks development board time. Add an SDWire-class SD mux, a metering Wi-Fi/HTTP power relay on the 5B's USB-C PSU, a CP2102N-class USB-UART and a small Linux host. That is roughly the cost of one extra board plus about $100.
5. **Runner host.** *Recommendation:* a dedicated Linux host on an isolated VLAN, not the development Mac. It runs only dispatch/schedule workflows from `main` of this repo and holds no credentials beyond a fine-grained token for the evidence branch.
6. **Evidence storage and retention.** *Recommendation:*
   - Commit `run.json`, `checklist.md`, the probe CSV and a transcript up to 5 MiB after xz. Store larger soak transcripts with git LFS in this repo, with their sha256 in the manifest.
   - Land evidence through a PR from the `hil-evidence` branch, so the signed-commit and review rules still apply.
   - Retain for at least the device lifetime plus 2 years (ISO 13485 4.2.5). Confirm with COMPLY.
7. **Soak target configuration.** *Recommendation:* soak `image-orangepi-5b-llm` (single_core, no danger flags) plus `medical-device` once MED adds it to a 5B image. Do **not** soak the SMP image while `LLM_BOARD_FEATURE_SMP` (`Makefile:5043`) contains the danger flag `smp-secondary-tasks`. If SMP is the intended release config, that flag's SP2 prerequisites come first.
8. **RK806 reset mode (`SYS_CFG3[7:6]`).** *Recommendation:* mode 0, "restart PMU" (binding `rockchip,reset-mode`). A watchdog or thermal global reset then power-cycles the rails, which cures the wedged-rail state that today needs a 10 s unplug. Verify with P4 and FAULT A5 (SD card back at 3.3 V after the reset).
9. **Suspend states.** *Recommendation:* out of scope. The device is an always-on appliance, and WFI idle plus clock ceilings are enough. Do not add CPU_SUSPEND/SYSTEM_SUSPEND or NPU power-domain power-down; the latter is the unpowered-core AXI-stall class, per the NPU warmup-freeze memory.
10. **Historical `.state/uart` transcripts (98 files).** *Recommendation:* archive only those cited by dated code comments as board evidence, after the redaction/PHI screen. Label them "historical, pre-HIL, informational". Do not bulk-import them.
11. **Power key (if MISO works).** *Recommendation:* ignore short presses in clinical mode. A long press (`PWRON_LP`) starts an audited orderly shutdown.
12. **Soak thresholds.** *Recommendation:* the SOAK-12 defaults (heap slope ≤ 64 KiB/h after 2 h, zero OOM/drops/overruns/unexpected resets, listener pass ≥ 99.9 %). Tighten after the first passing 72 h run; never loosen to pass.
13. **`tests/uart_long_run_regression.py`.** *Recommendation:* delete it once `soak.py` reaches parity, so there are not two QEMU soak paths.

---

## Risks

- **Register facts come from mainline Linux, not the RK3588 TRM.** This covers the TSADC map, the code table, the CRU gates, the UART2 SPI number and the GPIO0 EXT_PORT offset. A wrong TSHUT polarity or code could reset the board in a loop. *Mitigation:* the sane-sample precondition before arming (D1), the `inherited` snapshot, T1 before T3-T6, and every constant marked board-verify with its source.
- **Live re-clocking.** Reprogramming LPLL or B0/B1PLL while the system runs, even at safe points, could expose PLL lock or mux glitches not seen in the one-shot boost. *Mitigation:* frequency is lowered before voltage, lock is checked, clusters stay in slow mode on a lock failure (the existing `cpul_set_lpll_mhz` / `cpub_set_mhz` behaviour), and T3 runs repeated transitions. The `idle spin` and `thermal trip default` escape hatches are there.
- **WFI regressions.** Missed keystrokes, USB HID lag or GMAC RX overflow during sleep. *Mitigation:* the quiet-window hysteresis, the runtime `idle spin` fallback, and the soak metrics `uart_ovr` and `net_rx_drop`.
- **MISO may be board-level dead.** If so, PMIC status, verified boost and RST_FUN are unreachable. *Mitigation:* the explicit fallback (D5) and decision 3 caps.
- **Soaks will fail until Tier 1 and AUDIT land.** The causes are listener starvation (SVC), silent audit drops (AUDIT), reformat-on-error (EFS2) and no watchdog (FAULT). The temptation is to relax the criteria. *Mitigation:* criteria live in a reviewed doc, and failures go to the anomaly log.
- **Self-hosted runner on a public repository.** *Mitigation:* no `pull_request` triggers, repo/ref guards, a dedicated isolated host, SHA-pinned actions and a minimal token (decision 5).
- **Evidence can leak PHI or secrets, or bloat the repo** (the disk is already at 94 %). *Mitigation:* synthetic data only on HIL boards, redaction plus a PHI screen that refuses to archive, gitleaks in pre-commit, and xz plus LFS (decision 6).
- **`thermal-injection` could ship in a clinical image.** *Mitigation:* a `build.rs` `compile_error!` with `medical-device` or `NEXUSAI_RELEASE_IMAGE=1`, a feature-matrix entry, and a note in AGENTS.md's danger-flag list.
- **`AuditAction` discriminant collisions.** FAULT (`SystemReset = 29`), TIME (`TimeSet = 29`) and AUDIT (`AuditTrail = 29, SystemLifecycle = 30, StorageLifecycle = 31`) already contend for the same values. `ThermalEvent` must take the next free value at merge; the roadmap should allocate them centrally.
- **Only one board.** HIL occupying it blocks the owner's pending board verifications (decision 4). QEMU cannot exercise TSADC, PLLs or the PMIC at all; it covers only policy, gates, UI and the soak harness.
- **Enclosure unknown.** Trips tuned on an open bench board can be wrong in a sealed housing. PWR-001 stays `partial` until characterisation in the declared enclosure (SOAK-15).
