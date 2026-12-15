# Display Configuration for Raspberry Pi and Orange Pi 5

> Status note (2026-12-13). This is the original bring-up plan, kept for
> its reasoning. It no longer describes the Orange Pi 5B. On the 5B there
> is no U-Boot: the first-stage skeleton (`boot/rk3588-skeleton`) brings up
> HDMI, and the kernel has native drivers for the display path
> (`src/drivers/vop2_rk3588.rs`, the RK3588 HDMI/MIPI drivers, page-flip
> scanout in `src/drivers/vga_scanout.rs`). The DT `simple-framebuffer`
> parser exists in `src/kernel/bootinfo.rs`. The Raspberry Pi path has not
> been run on hardware.

## Scope and Assumptions
- Target: NexusAI OS bare-metal Rust kernel (`no_std`) with current software framebuffer and optional MMIO flush.
- Goal: reliable early display output on real boards with minimal boot risk.
- Strategy: use **bootloader/firmware framebuffer handoff first**, then add native display drivers.

## Recommended Bring-up Strategy

### Phase 1 (Recommended now): Firmware/Bootloader Framebuffer Handoff
- Let board firmware/U-Boot initialize HDMI/DSI and mode selection.
- Read framebuffer metadata from boot interface (DT `/chosen` / simple-framebuffer or boot protocol handoff).
- Point NexusAI OS scanout writes to handed-off framebuffer, keep your existing software renderer.

Why this first:
- Lowest risk and shortest path to visible output.
- Avoids immediate dependency on full DRM/KMS-like driver complexity.
- Works with your current architecture and deterministic boot goals.

### Phase 2 (Later): Native Display Controller Driver
- Implement board-native display pipeline in kernel.
- Keep framebuffer handoff as fallback path for recovery and diagnostics.

---

## Raspberry Pi Configuration Notes

### Boot/Firmware Facts Relevant to NexusAI OS
- Raspberry Pi boot flow is firmware-driven (`config.txt`).
- Common display setup uses `dtoverlay=vc4-kms-v3d` on Linux-oriented stacks.
- On Pi 5-class devices, `config.txt` presence and some boot checks (`os_check`) matter for boot behavior.
- Bare-metal-friendly boot flags exist (for example custom firmware paths and UART/boot diagnostics).

### Practical NexusAI OS Path (Raspberry)
1. Keep firmware in charge of initial HDMI timing/mode.
2. Boot NexusAI OS with UART enabled for diagnostics.
3. Parse handed-off display info from boot data (prefer DT/simple-framebuffer style handoff).
4. Bind NexusAI OS VGA/software framebuffer backend to that memory region.

### Minimal Config Checklist (Raspberry media partition)
- Ensure `enable_uart=1` for early bring-up logs.
- Ensure 64-bit kernel boot path is selected for your image.
- Keep display auto-detect enabled unless fixed timing is needed.
- For Pi 5 bring-up, keep compatibility checks in mind if using custom/non-Linux payloads.

---

## Orange Pi 5 (RK3588S) Configuration Notes

### Bootloader Facts Relevant to NexusAI OS
- Orange Pi 5 (`orangepi-5-rk3588s`) is supported in upstream U-Boot board lists.
- RK3588 boot pipelines commonly involve TF-A (`BL31`) + Rockchip DDR/TPL components.
- U-Boot is the practical place to initialize display before handing control to a bare-metal kernel.

### Practical NexusAI OS Path (Orange Pi 5)
1. Use U-Boot to initialize video output and preferred mode.
2. Pass framebuffer information via DT `simple-framebuffer` (or equivalent boot handoff).
3. NexusAI OS consumes this handoff and renders via existing software framebuffer pipeline.

### Native Driver Later (RK3588)
- Native path will require display pipeline blocks (e.g., VOP2 + HDMI/DP/DSI components and PHY/clock/reset integration).
- This is significantly larger scope than current VGA software path; treat as dedicated milestone.

---

## NexusAI OS Integration Plan

### 1) Add Boot Display Handoff Parser
- New kernel module to read framebuffer base/stride/width/height/pixel-format from boot data.
- Validate bounds against physical memory map before use.

### 2) Add Board Profiles
- `board = raspberry` and `board = orangepi5` compile-time profiles.
- Each profile selects handoff parser quirks and fallback order.

### 3) Wire into `drivers::vga`
- If handoff exists: render directly to handed-off framebuffer.
- If no handoff: keep current software-only buffer + dump path.

### 4) Add CLI Diagnostics
- Extend `vga status` to include handoff source (`none|dt-simplefb|other`) and pixel format.
- Add `vga probe` to print parsed metadata and validation result.

---

## Risk and Validation

### Risks
- Handoff format differences across firmware/U-Boot versions.
- Pixel format mismatches (ARGB vs XRGB vs RGB565).
- Cache coherency / flush behavior on scanout memory.

### Validation Matrix
- Raspberry Pi + HDMI monitor: boot banner, test pattern, clear, repeated updates.
- Orange Pi 5 + HDMI monitor: same tests plus warm reboot consistency.
- Fallback test: if no handoff detected, `vga dump` path still works.

---

## Recommended Next Step for This Repo
Implement **Phase 1 only** now:
- Add DT/simple-framebuffer handoff parser and connect it to `drivers::vga`.
- Keep native controller work out of MVP until board-level handoff is stable.
