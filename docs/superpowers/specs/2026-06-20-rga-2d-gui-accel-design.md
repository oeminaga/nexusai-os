# RGA2 2D Hardware-Accelerated GUI (Increment 1) — Design

**Date:** 2026-06-20
**Status:** Approved (design); ready for implementation plan
**Target:** Real RK3588 hardware (Orange Pi 5B) — NOT QEMU/software
**Relates to:** [[gui_accel_strategy_2026_06_20]] (RGA2 2D now, Mali-G610 3D later)

## Goal

Make the GUI (`gui run`, `gui widgets`) offload its heavy 2D operations to the
RK3588 **RGA2** fixed-function 2D raster engine on the Orange Pi 5, by default,
with CPU fallback always. No shaders, no Mali, no Mesa.

## Why RGA2 (not Mali)

Mali-G610 is a Valhall 3D GPU — every pixel needs compiled shaders + the full
graphics command stream (Mesa-Panfrost-scale; reserved for the *later* 3D effort,
see [[mali_gpu_alive_2026_06_20]]). RGA2 is RK3588's dedicated fixed-function 2D
blitter (`@0xFDB80000`): FILL, BITBLT, scale (≤8×/axis), alpha, CSC. It is the
purpose-built tool for a 2D GUI and is already substantially implemented in
`src/drivers/rga_rk3588.rs`.

## Current state (what exists / the gap)

- `rga_rk3588.rs` (651 lines): pure register builders (`build_fill_regs`,
  `build_blit_regs`/`_fmt`, `build_csc_regs`, `should_offload`, `scale_ratio_ok`)
  + `#[cfg(target_os="none")] mod hw` MMIO engine (`fill_rect`, `blit`,
  `csc_blit_nv12`, `convert_blit`) with per-op cache clean+invalidate.
- Feature `rga-2d` (Cargo.toml) — **default OFF**; CPU fallback always.
- Wired into `vga.rs`: `vga::fill_rect` calls `rga_rk3588::fill_rect`; boot
  self-tests for fill/blit/scale/csc exist.
- **Two internal enable flags gate the engine:**
  - `RGA_BLIT_ENABLED = true` — BITBLT validated off-screen (byte-verified). **Ready.**
  - `RGA_FILL_ENABLED = false` — solid-fill DISABLED because the XRGB→RGA
    color-channel mapping was never calibrated. So `vga::fill_rect`'s RGA path is
    currently a **no-op** → all GUI fills run on the CPU.
- **GUI render model:** dirty→full-redraw (`wm.rs gui_move_window` sets
  `dirty=true`; the desktop repaints every widget). RGA's leverage is therefore
  the **large solid fills** (desktop/window/panel/taskbar backgrounds) and
  **image/icon blits** — not per-window pixel moves. Small ops (text glyphs, thin
  borders, gradients, rounded corners) are below RGA's worthwhile size and stay CPU.

## Architecture

Keep the existing dirty→redraw GUI. Offload its heavy 2D ops to RGA2 behind the
existing fail-safe dispatch (`should_offload()` guard → `&& rga::...()` → bool;
`false`/any error falls through to the CPU path). Increment 1 has three parts:

### 1. Calibrate + enable RGA solid FILL (the main win)

`RGA_FILL_ENABLED=false` is the single biggest blocker — it disables HW fill for
the large GUI backgrounds. The fill color register's channel order (ARGB vs ABGR
vs the RGA2 fill-color field layout) must be calibrated so a requested `0xAARRGGBB`
renders the correct on-screen color, then the flag flipped to `true`.

- Calibration is **on-silicon** (the RGA2 fill-color field layout is the unknown):
  the existing fill self-test draws a known-color box; iterate the channel mapping
  in `build_fill_regs` until the box is the requested color on the panel.
- Acceptance: fill self-test box is the correct color; `RGA_FILL_ENABLED=true`.

### 2. Enable `rga-2d` by default on RK3588

Add `rga-2d` to the `soc-rk3588`-bearing board profiles (`board-orangepi-5b` etc.)
so HW 2D is on by default on real hardware. CPU fallback remains for every op, so
this is safe even if an op declines.

### 3. RGA-backed image blits + scroll copy

- **Image/icon draws:** route `vga::blit_rgb888_to_handoff` (and the icon-draw
  path) through `rga_rk3588::blit(...)` (BITBLT, 1:1 or scaled), CPU fallback on
  `false`. `RGA_BLIT_ENABLED` is already on.
- **Scroll:** add `vga::copy_rect(src_x,src_y,w,h,dst_x,dst_y)` (FB→FB) backed by
  `rga_rk3588::blit` (1:1, same buffer, non-overlapping or RGA-safe direction);
  `wm.rs` scroll uses it to move the scrolled region instead of full-repaint.

## Components / files

- `src/drivers/rga_rk3588.rs` — calibrate `build_fill_regs` color field; flip
  `RGA_FILL_ENABLED`; expose an FB→FB `copy_rect` helper if not already covered by
  `blit`. (editable, not WIP)
- `Cargo.toml` — `rga-2d` in the `soc-rk3588` board bundles. (editable)
- `src/drivers/vga.rs` — image-blit + `copy_rect` RGA dispatch (mirror the
  `fill_rect` RGA pattern). (**user WIP — edit authorized for this work**)
- `src/kernel/wm.rs` — scroll path uses `vga::copy_rect`. (editable)
- Boot self-tests (`vga.rs`) — already present; used for on-silicon validation.

## Data flow

`wm.rs` widget redraw → `vga::fill_rect` (big fills) → `rga::fill_rect` (HW) or CPU
· `vga::blit_rgb888_to_handoff` (images) → `rga::blit` (HW) or CPU · scroll →
`vga::copy_rect` → `rga::blit` (HW) or CPU. RGA ops clean+invalidate the affected
FB rows (RGA bypasses CPU cache) — already done in the `hw` module.

## Error handling

Every RGA entry point returns `bool`; `should_offload`/`scale_ratio_ok`/size
guards reject unsuitable ops; the engine's `available()` probe gates use. Any
`false` → CPU path. RGA is never a hard dependency; a missing/declining engine
degrades to the current software rendering with no functional change.

## Testing

- **Host:** existing register-builder unit tests (`build_fill_regs`/`build_blit_regs`
  /`scale_axis`); add one for `copy_rect`'s FB→FB arg mapping if a new builder path
  is introduced.
- **On-silicon (Orange Pi 5B):** boot self-tests (fill correct-color, blit
  byte-verify, scale) pass; `gui run`/`gui widgets` render correctly with RGA on by
  default; visually smoother large fills / image draws.

## Out of scope (Increment 2+, deferred)

- Damage-tracked / blit-composited window manager (extract more from the
  full-redraw model).
- VOP2 overlay planes for zero-copy window/cursor compositing.
- `fill_rounded_rect` / `fill_gradient_v` decomposition to RGA (corner sprites,
  1×N gradient texture scaled) — stay CPU for now.
- Mali-G610 3D (separate, later: Mesa Valhall compiler → compute → graphics).
