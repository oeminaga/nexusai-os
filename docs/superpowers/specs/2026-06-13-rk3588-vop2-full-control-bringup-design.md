# RK3588 VOP2 display bring-up via full-control boot — Design

**Date:** 2026-06-13
**Board:** Orange Pi 5B (RK3588S)
**Scope of this spec:** the overall architecture + **Sub-project 1 (boot stack + serial console)** in detail. Sub-projects 2 and 3 are outlined here and get their own specs later.

---

## Goal

Make the kernel's framebuffer appear on the HDMI monitor by taking **full control of the boot from the BootROM onward** (the only closed piece being the Rockchip DDR training blob), so the VOP2 is brought up from a pristine, fully-owned hardware state with a working serial console for observability.

---

## Problem statement & verified baseline

A prior effort tried to bring up the VOP2 from inside a kernel booted by the vendor U-Boot at EL1/EL2. It failed after ~20 reflash-and-look iterations. Stripped of all inference, the **only verified observations** were:

1. HDMI link negotiates; the monitor syncs and shows a solid color in many builds.
2. Writing `VP_DSP_BG` changes the displayed color (VP-block register writes commit; the VP rasterizes).
3. The painted framebuffer "bands" never appeared in any build.
4. The most recent builds (masked `WIN_ENABLE` + assorted PMU/IOMMU changes) showed *no signal* instead of a solid color.

Two structural problems explain the failure, independent of any specific register:

- **We did not control the hardware state.** Booting via the vendor U-Boot, the VOP2 / IOMMU / power-domains were left in whatever state U-Boot's display init + teardown produced. Research into the working stacks (mainline Linux DRM, barebox, petabyt) confirms the working bare-metal references all run from a **pristine post-DDR state and own the SoC**, which we did not.
- **We had no observability.** UART was unavailable; every experiment yielded one bit (the on-screen state) per ~5-minute reflash. Blind iteration cannot converge on a hardware bring-up.

Both problems are solved by the same move: **own the boot.**

---

## Architecture

Target boot chain, replacing the vendor U-Boot entirely:

```
BootROM (mask ROM, fixed — loads first stage from SD sector 64 / LBA 0x40)
  └─► idbloader = [ rkbin rk3588_ddr_*.bin ]   ← the ONE closed blob (LPDDR4/5 PHY training)
                + [ our SPL/loader ]            ← ours
        └─► our kernel, entered at EL3, owning the SoC from a pristine state:
              1. EL3 / secure: SGRF — open the DDR firewall for the VOP AXI master   (ref: petabyt_sgrf.c)
              2. PMU: power up PD_VOP / PD_VO0 / PD_VO1 from cold                     (ref: petabyt_pmu.c)
              3. CRU: VOP aclk/hclk/dclk/pclk + deassert resets                       (ref: clk-rk3588.c + our cru)
              4. VOP2: faithful enable on a pristine block                            (ref: petabyt_vop2.c / barebox / mainline rockchip_drm_vop2.c)
              5. drop to EL2/EL1 and continue the existing OS
```

Reference model: [danielc.dev RK3588 bare-metal bringup](https://danielc.dev/rk/rk3588/boot/) and petabyt/rk — both boot exactly this way and get a working VOP.

### Why this is the right approach

- **Pristine VOP** — no vendor-U-Boot teardown state to fight; the whole class of "something above us left the block wedged" disappears.
- **We own the SGRF** at EL3 — the secure/DDR-firewall configuration that a U-Boot-booted EL1/EL2 kernel cannot touch (petabyt does exactly this).
- **We own UART2 from the first instruction** → a real serial console. This is the observability that was missing; every bring-up step can print and read registers back, turning blind flashing into evidence-driven work.

### The one accepted blob

RK3588 LPDDR4/4X/5 PHY training has **no open-source implementation** — mainline U-Boot, barebox, and petabyt all use the proprietary `rk3588_ddr_*.bin` from rkbin; even Collabora's "almost fully open" boot chain requires it. Reimplementing it is a separate multi-month reverse-engineering effort unrelated to the VOP (DRAM already works). It is therefore accepted as the single closed component. Everything from the SPL onward is ours. (BL31/TF-A is open as of TF-A v2.12, but in this design we do EL3/secure ourselves rather than invoke ATF.)

---

## Decomposition

Multi-subsystem effort; build in order, each independently testable. Each sub-project gets its own spec + plan.

| # | Sub-project | Delivers | Acceptance |
|---|---|---|---|
| **1** | **Boot stack + serial console** | Kernel boots BootROM→rkbin-DDR→our-SPL→EL3, no vendor U-Boot; prints over UART2 | Serial console shows our boot banner + `CurrentEL` |
| **2** | **EL3 SoC bring-up** | SGRF firewall, PD_VOP/VO0/VO1 power, VOP clocks/resets from cold, with register read-back logged over serial | Serial dumps show clocks ungated, PDs on, SGRF open |
| **3** | **VOP2 display** | Faithful VOP2 enable; framebuffer composites on HDMI | **Bands on the monitor** |

Sub-project 1 is the foundation and the highest-value single step: once we own the boot and have a serial console, 2–3 become evidence-driven instead of blind.

---

## Sub-project 1 — Boot stack + serial console (detailed)

Split into a walking skeleton, then the real loader, so the riskiest assumption (that we can own the boot at all) is proven with a tiny payload before the full kernel is involved.

### 1a — Walking skeleton

Proves the boot chain + console with no SD driver.

```
idbloader = [ rkbin rk3588_ddr_*.bin ]  +  [ our tiny stub ]
```

- The BootROM loads the idbloader into SRAM; the DDR blob trains DRAM and jumps to our stub.
- The stub does the minimum: initialize UART2, print a banner, read `CurrentEL` and print it, then spin.

**Acceptance:** the serial console prints `NexusAI bare-metal stub — CurrentEL=<n>`. That single line proves we own the boot, the DDR blob hands to our code, and we have a console.

**Components:**
- `boot/rk3588/stub.S` (or `.rs` + a tiny asm entry) — entry point the DDR blob jumps to; set up a stack in SRAM/DRAM, call the UART init + print, spin.
- Early UART2 driver — RK3588 UART2 is a DesignWare 8250-compatible block; base address and divisor to be pinned in the plan (candidate base `0xFEB50000`, console default 1500000 8N1, confirmed against the Orange Pi 5B debug header).
- Packaging: combine the rkbin DDR blob + our stub into a BootROM-loadable `idbloader.img` using Rockchip's image tooling (`mkimage -T rksd` / `boot_merger` / `loaderimage`); exact invocation pinned in the plan against the installed tool version.
- A `make` target that builds the stub, fetches/locates the rkbin DDR blob, packages the idbloader, and writes it to the SD at the correct offset.

### 1b — Kernel loader

Boot the real OS over this chain.

- Extend the stub into a minimal SPL that reads the kernel image from SD into DRAM (load address `0x00480000`, matching today) and jumps to it, staying at EL3.
- **Acceptance:** the existing OS boots to its normal state over this chain, no vendor U-Boot, with serial output throughout.
- **Open decision (deferred to after 1a works):** loader depth — our own RK3588 SDMMC read path (maximum control) vs. a minimal open U-Boot SPL configured purely as a loader that jumps straight to our kernel at EL3 (no ATF, no U-Boot proper). Decided once 1a gives us a console to debug the loader with.

### Risks (all surfaced and testable at 1a)

1. The exact EL the DDR blob hands off at, and whether we remain at EL3.
2. The idbloader header/packaging format the BootROM expects (rksd vs rkss, sector offset, max size).
3. SRAM size limit for the stub before DRAM is usable.
4. UART2 base/clock/divisor for the Orange Pi 5B debug header.

### What we fetch/build for Sub-project 1

- rkbin DDR blob `rk3588_ddr_lp4_*MHz_lp5_*MHz_v*.bin` (from rockchip-linux/rkbin).
- Rockchip idbloader packaging tool.
- (Reference, already on disk) `petabyt_*.c`, barebox + mainline VOP2 sources under `.state/hdmi-ref/`.

---

## Sub-projects 2 & 3 (outline only — own specs later)

- **Sub-project 2 — EL3 SoC bring-up:** SGRF DDR-firewall open for the VOP master (`petabyt_sgrf.c`); PMU power-up of PD_VOP / PD_VO0 / PD_VO1 from cold (`petabyt_pmu.c`); CRU VOP clocks (aclk/hclk/dclk/pclk) ungated + resets deasserted (`clk-rk3588.c`). Each step logs register read-back over the serial console.
- **Sub-project 3 — VOP2 display:** faithful port of the mainline `vop2_enable` → `vop2_crtc_atomic_enable` → `vop2_plane_atomic_update` → `vop2_cfg_done` sequence (and/or the simpler barebox/petabyt sequence, which is valid because we now run from a pristine state). Window/control registers use the RK3588 hiword write-mask; data/address registers are full 32-bit. Acceptance is framebuffer bands on the monitor.

---

## Constraints & non-goals

- **Constraint:** the rkbin DDR training blob is the single accepted closed component. No other vendor blobs (no vendor U-Boot, no ATF unless we later choose open TF-A).
- **Non-goal:** reimplementing DDR PHY training.
- **Non-goal:** the Mali G610 GPU. "GPU" here means the VOP2 display controller only.
- **Non-goal:** multi-VP / multi-display, scaling, AFBC, overlay compositing. One VP (VP0) → one window → one full-screen framebuffer over HDMI.

---

## References

- On disk under `.state/hdmi-ref/`: `petabyt_{vop2,pmu,sgrf,video}.c`, `barebox_vop2.c`, `linux/rockchip_drm_vop2.c`, `linux/rockchip_vop2_reg.c`, `linux/rockchip_drm_vop2.h`, `linux/rk3588-base.dtsi`.
- [danielc.dev — RK3588 bare-metal bringup](https://danielc.dev/rk/rk3588/boot/)
- [rkbin RK3588 release notes](https://github.com/rockchip-linux/rkbin/blob/master/doc/release/RK3588_EN.md)
- [Collabora — almost fully open-source RK3588 boot chain](https://www.collabora.com/news-and-blog/blog/2024/02/21/almost-a-fully-open-source-boot-chain-for-rockchips-rk3588/)
- Backup of the prior session's experimental changes: `.state/backups/2026-06-13-hdmi-session/`.
