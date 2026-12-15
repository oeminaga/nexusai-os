# NexusAI "Our-Boot" First-Stage — Boot the Kernel on Orange Pi 5B (Sub-project 1)

**Status:** Design (approved 2026-06-15)
**Board:** Orange Pi 5B (RK3588S)
**Epic:** Boot the real NexusAI OS on the board with a real login screen and continuous UART.

---

## Goal

Make the existing bare-metal boot skeleton (`boot/rk3588-skeleton/`) act as a **first-stage bootloader** that loads and starts the real NexusAI kernel, so the kernel reaches its **CLI banner over UART** on the Orange Pi 5B — with serial output continuous from the first skeleton instruction through kernel boot.

This is **sub-project 1 of 3** in the epic:
1. **(this spec)** our-boot loads the kernel → kernel CLI over UART (single-core, no display yet).
2. Kernel owns the HDMI display (port the skeleton's PHY/ROPLL/EDID/VOP/aclk bring-up into the kernel; framebuffer handoff).
3. NexusAI login screen (build the GUI, render at boot, wire to `rbac`/`smart_auth`).

Sub-project 1 is the foundation; 2 and 3 depend on it and are out of scope here.

## Non-goals (this sub-project)

- No HDMI display from the kernel yet (skeleton may still paint bars; kernel runs headless over UART).
- No SMP (single-core boot is acceptable; PSCI/secondary cores deferred).
- No login screen.
- No vendor U-Boot (explicitly replaced by our boot, per decision "use our boot for NexusAI").

## Background / current state

- **Skeleton** boots via `BootROM → rkbin DDR init → skeleton @ EL3`, links/loads at DRAM `0x0`, brings up DDR + PMU/SGRF + UART (+ display), then loops forever. Packed by `tools/rk3588_pack_skeleton.sh` → `makeboot --v2 --ddr <blob> --os <skeleton.bin>` → RKNS-v2 image (header@0x8000, DDR@0x8800, OS payload after). The OS payload is loaded **to DRAM** by the post-DDR-init stage (confirmed: the skeleton links at `0x0` and runs).
- **Kernel** is an AArch64 image: entry `src/boot.S`, link/load address **`0x480000`** (`linker_rk3588.ld`), expects to start at **EL2** and drops to **EL1** in `boot.S`. On RK3588 it takes the **no-FDT path** (`x0` zeroed). Flat binary via `make kernel-bin` (rust-objcopy), ~29 MB (MicroPython + embedded models).
- **UART** is the same on both: UART2 @ `0xFEB5_0000`, DesignWare 16550, **1.5 Mbaud** — so reuse (no re-init) gives continuous logging.

## Architecture

### Combined image (no SD driver, no memcpy)

The kernel rides into DRAM alongside the skeleton as one OS payload, laid out so the kernel lands exactly at its link address:

```
OS payload (loaded by BootROM/rkbin to DRAM 0x0):
  [ 0x000000 ] skeleton .text/.rodata/.data   (tiny, ~tens of KB)
  [ skel_end .. 0x480000 ) skeleton .bss + stack live here at runtime; zero-pad in the image
  [ 0x480000 ] kernel.bin                      (~29 MB) → lands exactly at the kernel link address
```

- Build a combined payload = `skeleton.bin` + zero-pad to `0x480000` + `kernel.bin`.
- BootROM/rkbin loads the whole payload to DRAM `0x0`; the kernel is therefore already at `0x480000`.
- Skeleton runs at `0x0`, does its bring-up, then **jumps to `0x480000`** — **no copy needed**.
- Skeleton footprint (.bss + stack) must stay below `0x480000` (4.5 MB headroom; the skeleton is tiny). The skeleton framebuffer (`0x2000_0000`) is far above the kernel region — no conflict.

### Handoff sequence

```
BootROM
  → rkbin DDR init (DRAM up)
  → load OS payload to DRAM 0x0
  → enter skeleton @ EL3 (0x0)
      skeleton: UART init (UART2, 1.5M) + "NexusAI first-stage" banner
      skeleton: (existing DDR/PMU/SGRF already done by this point)
      skeleton: prepare EL3→EL2 transition:
          SCR_EL3  = NS=1, RW=1 (EL2 aarch64), HCE=1, SMD as needed
          SPSR_EL3 = EL2h (0x3c9: D,A,I,F masked, M=EL2h)
          ELR_EL3  = 0x480000
          x0 = 0   (no-FDT path the kernel expects on RK3588)
          ERET
  → kernel @ EL2 (0x480000)
      boot.S: raw "BOOT" UART probe (same UART2) → continuity proof
      boot.S: EL2→EL1 drop (unchanged kernel code)
      kmain: UART reused (no re-init) → kernel logs + CLI banner over the same serial
```

### Continuous UART

Both stages use UART2 @ `0xFEB5_0000` @ 1.5 Mbaud. The skeleton initializes it; the kernel's early `boot.S` writes raw bytes to the same THR and `kmain` reuses the driver without re-init. Serial therefore streams unbroken: `skeleton banner … → BOOT → kernel logs → CLI prompt`. This is both the user requirement ("UART to the end") and the milestone's pass/fail signal.

## Components / changes

1. **Pack tooling** (`tools/rk3588_pack_skeleton.sh` + Makefile `skeleton-orangepi-5b`, or a new `image-orangepi-5b` target):
   - Produce the combined OS payload (`skeleton.bin` ‖ pad→`0x480000` ‖ `kernel.bin`) and feed it to `makeboot --os`.
   - Build the kernel flat binary first (reuse `make kernel-bin` / `build-rk3588s`).
2. **Skeleton first-stage** (`boot/rk3588-skeleton/src/main.rs`):
   - Replace the terminal `loop { wfe }` (for this build/path) with the EL3→EL2 `ERET` into `0x480000`.
   - Add the EL3 transition routine (set `SCR_EL3`/`SPSR_EL3`/`ELR_EL3`, `x0=0`, `eret`).
   - Keep UART init; add a clear "jumping to NexusAI kernel @ 0x480000" log line.
   - Gate the jump behind a build/feature flag so the standalone display-bring-up skeleton (sub-projects done earlier) still builds/loops when desired.
3. **Skeleton linker** (`boot/rk3588-skeleton/link.ld`): assert/keep the skeleton image small; document the `<0x480000` footprint constraint (optionally add an `ASSERT`).

## Error handling / fallbacks (verify-early)

- **R1 — BootROM/rkbin load-size cap for a ~33.5 MB payload.** Unknown if the loader accepts it. *Mitigation:* first test is to build the combined image and confirm the kernel's `BOOT`/banner appears. *Fallback:* add a minimal RK3588 SD/MMC (DesignWare MMC/SDHCI) read in the skeleton to load `kernel.bin` from a known card offset into `0x480000` instead of riding in the payload.
- **R2 — No ATF ⇒ no PSCI.** The kernel may `SMC` for PSCI (secondary-core `cpu_on`, also `cpu_off`/`system_reset`). With no EL3 handler after `ERET`, an `SMC` traps with nothing to service it. *Mitigation (milestone 1):* boot single-core; confirm the kernel degrades gracefully when secondaries don't come up (or build with SMP disabled). *Fallback/next:* install a tiny resident EL3 PSCI shim (vectors at EL3 handling `CPU_ON`/`PSCI_VERSION`) before `ERET`, so the kernel can bring up secondaries — deferred unless milestone 1 needs it.
- **R3 — EL3→EL2 `ERET` correctness.** Wrong `SCR_EL3`/`SPSR_EL3` → immediate abort / wrong EL / aarch32. *Mitigation:* the `BOOT` raw-UART probe in the kernel's `boot.S` runs before any complex setup, so it isolates "did we land in the kernel at the right EL" from later faults.
- **R4 — Memory overlap.** Skeleton `.bss`/stack must not cross `0x480000`; kernel region `[0x480000 .. ~34 MB]` must be free. *Mitigation:* linker keeps skeleton tiny; framebuffer is at `0x2000_0000` (clear).

## Testing / acceptance

- **Build:** combined image builds; `xxd` shows RKNS magic at `0x8000`; payload size ≈ `0x480000 + kernel.bin`.
- **Boot (hardware, the only real test):** flash to SD (`/dev/rdiskNN`), boot the 5B, watch UART. **Pass = continuous serial showing the skeleton banner → kernel `BOOT` → kernel boot logs → CLI prompt.** Single-core is acceptable.
- **Negative signals to diagnose:** stops after skeleton banner (ERET/EL or load-size — check R1/R3); `BOOT` but then hangs (EL2→EL1 or early kmain — R3/R2); nothing at all (pack/load).
- No host unit test is meaningful for the boot transition; verification is on-board over UART (matches how the skeleton has been validated all along).

## Open decisions deferred to the plan

- Whether to add a dedicated `image-orangepi-5b` / `flash-nexusai-5b` Make target vs. extending `skeleton-orangepi-5b`.
- Exact feature/flag name to switch the skeleton between "standalone display bring-up" and "first-stage that jumps to the kernel".
