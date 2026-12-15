# Session handoff: RK3588 NPU int8-selftest / int4 not computing

## Mission
On an **Orange Pi 5B (RK3588S)** running this bare-metal Rust OS, make `npu int8-selftest`
PASS (the NPU actually computes a 64×64 INT8 matvec, bit-exact vs CPU). The owner is
**certain it worked before**, so treat this as a **REGRESSION to find**, not a greenfield
bring-up. `int4` shares the same path but has **no mode-11 blob** (can't compute until one
is captured — out of scope until int8 works).

## The one symptom that matters
```
npu int8-selftest
npu clk: requested=1000 set=594 vdd_mv=850 pvtpll_measured_mhz=0
int8-selftest: FAIL npu_id=0x46495245 rows=64 mismatches=0 first_expected=0 first_got=0 mmu_paging_bypassed=0x0
```
- `npu_id=0x46495245` = ASCII **"FIRE"** — the NPU VERSION register (`0xFDAB0000`+0x0) reads
  a poison/garbage value instead of a small integer (~6, per mainline `drivers/accel/rocket`).
  It is STABLE and does NOT change with clock/voltage/power/reset. **This is the core mystery.**
- `mismatches=0` = the matvec produced **no output** (dispatch returned Err / all-zero), NOT a
  wrong answer. The compute never runs.
- Note: `npu_id` is only *displayed*; the selftest passes on the OUTPUT matching CPU, so a fix
  that makes the DMA/compute work would PASS even if `npu_id` still prints FIRE.

## EXHAUSTIVELY RULED OUT (do NOT re-try these — all verified on hardware)
1. **Clocks** — full NPU clock tree ungated (CON27/28/29/30); CLK_NPU_DSU0 sourced from GPLL.
   Confirmed `set=594` MHz (real GPLL/1 clock; PVTPLL ring is dead on this board, `pvtpll_measured_mhz=0`).
2. **Voltage** — vdd_npu rail (RK8602 @ i2c2 0x42) set to `vdd_mv=850` (confirmed applied).
3. **Power domains** — PD_NPUTOP/NPU1/NPU-parent up (pmu_repair bits set).
4. **Soft-resets** — all NPU + PVTM resets deasserted (softrst clean).
5. **IOMMU** — NPU IOMMU (0xFDAB9000/A000) in cold bypass, DTE=0, `mmu_paging_bypassed=0x0`.
6. **Submit sequence** — byte-for-byte matched to kernel `rknpu_job.c commit_pc` (per-core 0xe→
   0x1004/0x3004, PC_DATA_AMOUNT formula, PC_TASK_CONTROL=0x7001, INT_STATUS 0x300 fuzz completion).
7. **Register access** — writes to NPU registers TAKE (wrote 0x12345000 to PC_DATA_ADDR, read
   it back). The NPU register block does NOT fault (returns FIRE, not sync_external) — so it is
   NOT secure-gated at the register level.
8. **DDR/SGRF firewall (secure)** — the FIREWALL control regs (0xFE0300F0) are secure-only and
   FAULT from the (non-secure) kernel. But the board **runs the BL31/ATF image** (`NOTICE: BL31:
   v2.12.0`), and **ATF already runs `secure_region_init`** — so the firewall is ATF-configured,
   not ours to set. A skeleton-side firewall grant was added to `boot/rk3588-skeleton` but in the
   WRONG (non-BL31) handoff path — it never runs on the BL31 image and is redundant with ATF.
   Consider reverting it.

## Also known
- The global NPU backend is **Stub** (`nexusai: npu backend stub`) — `auto_select()` returns Stub
  because `runtime_probe_available`/`safe_mmio_read` rejects the ≥0x8000_0000 NPU base. So `llm`
  and `ai bench npu` use the Stub (CPU emulation) — `ai bench npu submitted=8 completed=8` is a
  STUB false-positive, NOT proof the NPU works. Only `int8-selftest` exercises real silicon
  (it builds a direct `Rk3588sNpu`).
- The submit-probe once showed the PC task-status counter ADVANCE after a strobe (0x5000→0xf000)
  yet produced no output and no completion IRQ — PC "executes" but DPU/compute yields nothing.
- GUI/display works on the current BL31 image (full HDMI/VOP2 bring-up in the boot log).

## THE LEAD TO CHASE FIRST: git bisect (owner is certain it worked)
Since every forward path is exhausted and the owner saw it working, **find the commit where
`int8-selftest` actually passed**, then diff forward to the regressor. The NPU/CPU iteration is
on `main` around 2026-07-02/03 (commits touching i2c/rk806/cru_rk3588/PVTPLL/gpll/CPU-PLL).
Candidate regressors to scrutinize: the CPU-PLL push (A55→1.8GHz, gpll-src-div 594→296), the
boot-time NPU init (`init_global_backend` @ main.rs:1634), and the PVTPLL mux switch. Look for a
commit BEFORE those where `npu int8-selftest` was reported passing (search commit messages:
`git log --all --oneline | grep -iE "int8|selftest|npu.*pass|npu.*work"`). Key early NPU commits:
`7680438` (int8 selftest proof), `f55aab1` (64x64 blob). Bisect between a known-good early NPU
commit and HEAD, rebuilding + hardware-testing `npu int8-selftest` at each step (owner runs the
board). If NO commit ever truly passed (the "working" was the `ai bench npu` stub false-positive),
say so and stop — then it's genuine unsolved R&D, not a regression.

## Code map / debug verbs
- NPU driver: `src/drivers/npu.rs` (auto_select, rknpu_run_llm_int8_matvec, npu_int8_selftest,
  npu_submit_probe, npu_regdump, live_npu_version), `src/drivers/rknpu/{job,irq,regs}.rs`.
- NPU clock/power/rail: `src/drivers/cru_rk3588.rs` (enable_npu, npu_set_clk_mhz, npu_firewall_open).
- Selftest CLI: `src/kernel/cli.rs` (write_npu_int8_selftest — now prepends `npu clk max`).
- Verbs (all post-boot): `npu probe`, `npu regdump`, `npu submit-probe`, `npu int8-selftest`,
  `npu clk [status|max|<mhz>]`, `npu rail` / `rail-on`.
- Build: `make image-orangepi-5b` (or the `-llm-bl31` variant the owner flashes). Host tests:
  `cargo test-host`. Bare-metal: `cargo check`.

## Deep-research verdict (this session, high-confidence, adversarial)
The register poke sequence + offsets are provably correct; a valid RK3588 NPU VERSION is a small
integer, so `0x46495245` proves the read is not on a live/responsive core (wrong power/clock/
secure state or poison). We then ruled out clock/voltage/power/reset/IOMMU/DDR-firewall on
hardware. Two never-fully-addressed items if the bisect finds nothing: (a) NPU DMA buffers are
cacheable stack/heap + manual flush, NOT true uncached (reference uses RKNPU_MEM_NON_CACHEABLE)
— `alloc_coherent` in `rknpu/mem.rs` is misnamed heap-alloc, there is NO uncached pool; (b) the
kernel runs NON-SECURE under ATF and the NPU may need a per-peripheral SGRF/firewall NS grant
that neither ATF's default nor our code performs (TRM-only register map).

## Owner constraints
- Work on `main`; there is concurrent git activity (branch tip moves) — re-check state before any
  git action. Owner runs the board and pastes serial output; you cannot test on hardware yourself.
- Don't re-run the exhausted experiments above. Lead with the bisect.
