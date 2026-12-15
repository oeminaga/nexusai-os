# Task: Bring the RK3588 NPU core "alive" from bare-metal (secure/firewall access)

## Mission (one sentence)
On a bare-metal (no-Linux, no-ATF) AArch64 Rust kernel running on an **Orange Pi 5B
(RK3588S)**, make the RKNPU2 neural-processing unit's core respond as a *live* device
so its VERSION register reads a valid small integer (~6) instead of the poison value
`0x46495245` — the working hypothesis is that the NPU is **firewall/secure-gated** from
our exception level and our skeleton boot (which has no ATF/BL31) never grants access.
Once the core is live, wire the INT8 matvec so `npu int8-selftest` passes.

## Context you need
- Repo: a bare-metal OS. Kernel in Rust, target `aarch64-unknown-none`. Boots via the
  project's own first-stage skeleton (`boot/rk3588-skeleton`), **not U-Boot, not ATF/BL31**.
  Build the flashable image with: `make image-orangepi-5b`. Host unit tests:
  `cargo test-host`. Bare-metal type-check: `cargo check`.
- The NPU driver lives in `src/drivers/npu.rs`, `src/drivers/rknpu/{job,irq,regs,mem,mod}.rs`.
  NPU clock/power/reset/rail bring-up is in `src/drivers/cru_rk3588.rs`. NPU debug CLI verbs
  are in `src/kernel/cli.rs` (search `write_npu_probe`, `npu_regdump`, `npu_submit_probe`).
- NPU core-0 MMIO base = `0xFDAB0000` (RK3588S_NPU_MMIO_BASE in `src/kernel/memory.rs`),
  identity-mapped Device-nGnRnE in the peripheral window `[0xF0000000, 0x100000000)`
  (`src/kernel/vm.rs` `bootstrap_identity_map`). NPU register offsets: VERSION=0x0,
  VERSION_NUM=0x4, PC_OP_EN=0x8, PC_DATA_ADDR=0x10, PC_DATA_AMOUNT=0x14, INT_MASK=0x20,
  INT_CLEAR=0x24, INT_STATUS=0x28, INT_RAW_STATUS=0x2c, PC_TASK_CONTROL=0x30,
  PC_DMA_BASE_ADDR=0x34, PC_TASK_STATUS=0x3c. NPU core-0 sub-blocks: PC=0xFDAB0000,
  CNA=0xFDAB1000, CORE/DPU=0xFDAB3000. NPU IOMMU banks: 0xFDAB9000 / 0xFDABA000.

## What is ALREADY verified WORKING on real silicon (do NOT redo)
1. **Power domains** PD_NPUTOP + PD_NPU1 + PD_NPU parent — up (`pmu_repair` bits set;
   verified against mainline `drivers/pmdomain/rockchip/pm-domains.c`).
2. **Clock tree** ungated: CLKGATE_CON27/28/29/30 (ACLK/HCLK NPU0/1/2, HCLK/PCLK roots,
   CLK_NPU_DSU0, CM0 root). `CLK_NPU_DSU0` (the compute clock — normally an SCMI clock ATF
   programs) is sourced **directly** from `CLKSEL_CON73` mux=gpll, div=/6 (~198 MHz), because
   there is no ATF/SCMI. `npu probe` confirms clkgate27/28/30=0, clkgate29=0x4 (reserved bit),
   clksel73=0x7c14.
3. **Soft-resets** released: SRST_A/H_RKNN0/1/2 + DSU0/NPUTOP_BIU/GRF/CM0 (SOFTRST_CON27/28/29/30).
   `npu probe` shows softrst29/30=0x0. A reset *pulse* (assert→deassert) before submit is also done.
4. **vdd_npu rail** (a discrete **RK8602** buck at **I2C2 0x42**, NOT the RK806 PMIC) enabled at
   ~0.8 V (`npu rail` shows BUCK_EN=1, vout_mV=800). I2C2 pins muxed (GPIO0_B7/C0 func 9 via the
   dual PMU2_IOC/BUS_IOC route).
5. **NPU IOMMU** is in cold bypass (paging disabled, DTE=0, status IDLE) — `npu regdump` shows
   mmu0/1_dte=0, mmu0/1_sts=0x18.
6. NPU register **writes take**: writing PC_DATA_ADDR (0x10) and reading it back returns the
   written value (`npu regdump` WRITES_TAKE=1).
7. The **submit register sequence** is CONFIRMED byte-for-byte against the rockchip-linux kernel
   `drivers/rknpu/rknpu_job.c` `rknpu_job_subcore_commit_pc` (per-core 0xe→0x1004/0x3004;
   PC_DATA_ADDR; PC_DATA_AMOUNT=(regcfg_amount+4+2-1)/2-1; INT_MASK=0x300; INT_CLEAR=0x300;
   PC_TASK_CONTROL=0x7001 pingpong; PC_DMA_BASE_ADDR=0; PC_OP_EN 1 then 0). This is CORRECT —
   do not change it. Completion = `INT_STATUS & 0x300 != 0` (fuzz_status semantics).

## The BLOCKER (what to fix)
Despite all of the above, the NPU **core is not live**:
- `VERSION(0xFDAB0000+0x0)` reads **`0x46495245`** ("FIRE" in ASCII), `VERSION_NUM(+0x4)`=0.
  A *live* RK3588 NPU core returns a **small integer** here (mainline `drivers/accel/rocket/
  rocket_core.c` reads `version = VERSION + (VERSION_NUM & 0xffff)` and prints it as decimal
  `%d` — "version 6"-class). `0x46495245` is categorically **not** a version → the read is not
  landing on a live, correctly-powered/enabled NPU core.
- After a submit strobe, `PC_TASK_STATUS(0x3c) & 0xfff` (the task counter) stays **0** (no task
  completes), `INT_STATUS=0`, `INT_RAW_STATUS=0xc0000000` (a resting/default), and the output
  DMA buffer is never written. The compute never runs.

A deep multi-source investigation concluded the submit path and register offsets are all correct;
the failure is **beneath** them — a **wrong secure/firewall (or clock-to-core) state**. `WRITES_TAKE=1`
with a poison VERSION read is consistent with a **firewall that latches register writes at the
fabric while the NPU core logic stays gated** in a domain our EL1 isn't authorized for.

## Your task (in priority order)
### Phase A — Diagnose the security/liveness state (do this FIRST, no blind fixes)
1. Determine the CPU **security state and exception level** the kernel runs at (read `CurrentEL`;
   if reachable, `SCR_EL3.NS`). With no ATF, the skeleton may leave us in a state where the NPU
   is assigned to the *other* security world. Add a `npu secstate` debug line if helpful.
2. Read the RK3588 **firewall + SGRF** registers that gate the NPU master/slave and report them
   (add to `npu regdump`). Identify from the **RK3588 TRM** (chapters: *Firewall (FW_DDR / FW_SYSMEM /
   FW_SYSM)*, *Secure GRF (SGRF)*, *System registers / Domain access control*) the exact registers
   and the NPU's master ID / slave region, and whether they currently deny non-secure access.
3. Verify the **clock actually reaches the core** (not just that the gate/mux registers are set):
   check whether a PVTPLL / additional NPU clock is required, and whether gpll is locked. If the
   VERSION stays poison even with a known-good clock and NS access granted, reconsider the base.

### Phase B — Grant the NPU access / bring the core live
4. Based on Phase A, write the minimal **firewall/SGRF configuration** that grants our exception
   level access to the NPU register block AND its DMA master (so DMA works later). Put SoC-level
   secure config in `src/drivers/cru_rk3588.rs` (or a new `src/drivers/firewall_rk3588.rs`) and
   call it during NPU bring-up (`enable_npu`) — BUT note NPU MMIO at boot crashes (bus not settled),
   so any *NPU-register* access must stay post-boot; firewall/SGRF registers are elsewhere and may be
   safe at boot — verify.
5. **Definition of done for this phase:** `npu regdump` shows `version=` a small integer (e.g.
   `0x6` / `0x60000`-class), NOT `0x46495245`.

### Phase C — Make the matvec compute (after the core is live)
6. NPU DMA buffers must be **NON-CACHEABLE**: the reference kernel allocates them with
   `RKNPU_MEM_NON_CACHEABLE`. Our current path uses cacheable stack/heap + manual `dc cvac/ivac`
   (`cache_clean_range`/`cache_invalidate_range` in `src/drivers/npu.rs`). Provide true uncached
   (Normal-NonCacheable or Device) memory for the regcmd/input/weight/output buffers used by
   `rknpu_run_llm_int8_matvec` and `npu_submit_probe`.
7. **Addressing regime:** the stock kernel runs the NPU *through its IOMMU* with IOVAs. We run in
   cold bypass feeding physical addresses. Confirm bypass truly passes physical DMA through; if not,
   enable the NPU IOMMU (banks 0xFDAB9000/0xFDABA000; rockchip-iommu register model: DTE_ADDR=+0x0,
   STATUS=+0x4, COMMAND=+0x8; ENABLE_PAGING=0/DISABLE_PAGING=1/ENABLE_STALL=2/FORCE_RESET=6) and map
   the buffers as IOVAs.
8. **Definition of done:** on hardware, `npu int8-selftest` prints `PASS mismatches=0`
   (a real 64×64 INT8 matvec computed on the NPU, bit-exact vs the CPU reference), and
   `npu submit-probe` shows `out0` == `expected`, `completed=1`, task counter advancing.

## How to build / test / verify on hardware
- Build image: `make image-orangepi-5b` → `.state/rk3588-boot/nexusai-5b.img`. Flash to SD,
  boot Orange Pi 5B, connect serial console.
- Verify with these already-present CLI verbs (all post-boot):
  - `npu probe` — power/clock/reset/rail diagnostics + live version read.
  - `npu regdump` — VERSION, INT status, PC_DATA_ADDR write/readback (WRITES_TAKE), IOMMU banks.
  - `npu submit-probe` — full inline submit; reports version-after-enable, task counter before/after,
    INT_STATUS/INT_RAW, completed, out0 vs expected.
  - `npu int8-selftest` — the acceptance test (PASS/FAIL mismatches).
  - `npu rail` / `npu rail-on` — vdd_npu (RK8602) read / enable.
- IMPORTANT: NPU register MMIO is only safe **post-boot** (the bus isn't settled during early boot;
  a read there raises a fatal Synchronous External Abort). Keep all NPU-register access in post-boot
  CLI paths. Firewall/SGRF/CRU registers are separate — verify boot-time safety before using them there.

## Primary sources to consult (in priority order)
1. **RK3588 TRM** — Firewall (FW_DDR/FW_SYSMEM), Secure GRF (SGRF), Domain Access Control, and
   RKNN (NPU) chapters. This is the authority for the firewall registers + NPU master ID.
2. **rockchip trusted-firmware-a** (`plat/rockchip/rk3588` in ARM-software/arm-trusted-firmware or
   rockchip's fork) — shows exactly what secure config ATF applies at boot that we're missing
   (firewall/SGRF init, NPU domain assignment, SCMI clock setup).
3. **rockchip-linux/kernel** `drivers/rknpu/*` (branch `develop-6.6`) — rknpu_job.c (commit_pc,
   irq, soft_reset), rknpu_drv.c (rk3588 config), rknpu_iommu.c, rknpu_gem.c (non-cacheable alloc).
4. **mtx512/rk3588-npu** — the open-source INT8 regcmd generator (`src/npu_matmul.c`, `include/
   npu_hw.h`) whose blobs we use; and its `src/npu_interface.c` (shows it delegates 100% to the
   kernel DRM driver, confirming what a bare-metal port must add).
5. **phhusson/rknpu-reverse-engineering** and mainline **drivers/accel/rocket** — independent
   confirmation of the register map + version-read semantics.

## Constraints
- Do not change the (verified-correct) submit register sequence in `rknpu/job.rs`.
- Keep host tests green (`cargo test-host`) and `cargo check` clean.
- Ground every register write in a cited primary source (TRM section or driver line) — no guessing.
- Report the pre-fix firewall/SGRF register readings before writing anything (evidence first).
