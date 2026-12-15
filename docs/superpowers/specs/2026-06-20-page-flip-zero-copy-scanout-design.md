# Page-Flip / Zero-Copy Scanout (Increment 1) — Design

**Date:** 2026-06-20
**Status:** Approved (design); scope = Increment 1 only
**Target:** Real RK3588 hardware (Orange Pi 5B) — NOT QEMU/software
**Relates to:** [[gui_accel_strategy_2026_06_20]] (HW-accel GUI on Orange Pi 5);
supersedes the dead `wm.rs` damage-system and the reverted RGA2-fill approach
as the GUI-speed fix.

## Problem (root cause, confirmed in code)

On real RK3588 hardware the GUI animates slowly because **every frame copies the
whole back buffer to the scanout framebuffer and then does a full-framebuffer
cache flush**, in software, at 4K.

- `vga::end_frame` → `flush_outputs` (src/drivers/vga.rs). On the native /
  handoff path it calls `display_native::flush(full pixel buffer)` **and**
  `flush_mmio(state.pixels(), …, state.mmio_base)` — a full `pixels() → fb.base`
  copy plus a D-cache clean over the copied region.
- At 4K (`VGA_MAX_WIDTH=3840 × VGA_MAX_HEIGHT=2160`) that is ~16–33 MB of memcpy
  **plus** a comparable cache flush, **per frame**, regardless of how little
  changed.
- The QEMU / virtio-gpu branch already avoids this using the dirty-row tracker
  (`DIRTY_Y_MIN`/`DIRTY_Y_MAX`, `flush_scanout_rows`). The RK3588 **native**
  branch does not — it always does the full copy + flush.

## Core idea

Don't copy. Have VOP2 **scan the buffer the GUI already drew into**, then per
frame only clean the dirty rows so the VOP2 DMA sees the new pixels.

This is feasible with primitives already in the tree:

- `vop2_rk3588::repoint_plane_fb(yrgb_off, addr)` performs a **tear-safe
  page-flip** — it writes the plane's `YRGB_MST` (framebuffer base) and commits
  via `cfg_done` (the double-buffered shadow latches on the VP CFG_DONE edge).
  The code comment states this verbatim: *"A plain address swap is the same
  operation a normal page-flip performs."*
- `vop2_rk3588::probe_uboot_plane()` returns the live plane (`width, height,
  stride, yrgb_off`) that the skeleton/boot handoff is already scanning.
- The GUI's draw primitives write the back buffer **packed at
  `state.mode_width`** (verified: `fill_rect` uses `stride = state.mode_width`;
  pixel writes use `y * mode_width + x` at vga.rs:1065, 1131, 1701, 1836, 2001).
  This is the **same packed layout** the live scanout plane uses, so the plane's
  inherited VIR (virtual stride) already matches `pixels()` — VOP2 can scan the
  working buffer directly with **only a base repoint**, no stride reprogramming.
- The dirty-row tracker is already fed by ~16 primitives (`mark_dirty_rows`
  called throughout vga.rs), so a dirty-row-only clean is correct.

## Scope: Increment 1 only (single-buffer, zero-copy)

This spec covers **Increment 1**: eliminate the per-frame copy by pointing VOP2
at the GUI's working buffer and cleaning only dirty rows. It is **single
buffered** — VOP2 scans the same buffer the GUI draws into — so a fast redraw can
briefly tear. That tradeoff is accepted for Increment 1.

**Increment 2 (deferred, NOT in this spec):** double-buffer page-flip for
tear-free output — alternate two packed buffers, flip via `repoint_plane_fb` at
vblank. Designed later once Increment 1 is verified on silicon.

## Constraints

- **main.rs is user WIP — do NOT edit it.** The boot repoint
  (`repoint_plane_fb(p.yrgb_off, FB)` + `set_native_handoff_fb(...)` at
  main.rs:781–826) stays exactly as is. Increment 1 lives entirely in
  `src/drivers/vga.rs` (user WIP, **edit-authorized for this work**) and reuses
  the existing `vop2_rk3588.rs` helpers (user WIP, edit-authorized; no new vop2
  code required beyond what exists).
- **CPU fallback is mandatory.** If the live plane can't be found, the geometry
  is unexpected, or the buffer is unsuitable, keep the current copy path. Never a
  black screen.
- Path-scoped `git add` only; `main` trunk; no feature branches.

## Architecture

### State

Add to `PerDisplayState` (vga.rs):
- `direct_scanout: bool` — once true, `end_frame` skips the copy and only cleans
  dirty rows.
- `scanout_yrgb_off: usize` — the live plane's `YRGB_MST` register offset
  (captured from `probe_uboot_plane()`), used for the repoint.

### Lazy enable on first `end_frame` (no main.rs change, no blank flash)

The repoint happens lazily inside `vga::end_frame` the first time all enable
conditions hold, so no external caller (and no main.rs edit) is needed, and the
just-drawn frame is preserved:

On `end_frame`, native/handoff path, when `direct_scanout == false`:
1. Run the **normal copy once** (current behavior) so the frame the GUI just drew
   is on the live FB — continuity, no flash.
2. Attempt enable: if `use_direct_handoff_fb(state)` (handoff present, not
   virtio) **and** `probe_uboot_plane()` returns `Some(p)` **and** the working
   buffer's physical address is suitably aligned (≥ 64 bytes — see below) **and**
   `p.width == state.mode_width && p.height == state.mode_height` **and** the
   plane stride is **packed** (`p.stride == p.width`, VIR in pixels):
   - The packed-stride check is **required for correctness**: the GUI buffer is
     packed at `mode_width`, so a plane with a padded stride (`p.stride >
     p.width`) would shear if VOP2 scanned the packed buffer directly. A padded
     plane falls back to the copy path (which converts packed → padded).
   - `repoint_plane_fb(p.yrgb_off, pixels_phys)` — VOP2 now scans `pixels()`.
   - store `scanout_yrgb_off = p.yrgb_off`, set `direct_scanout = true`.
   - If any condition fails: leave `direct_scanout == false` (permanent copy-path
     fallback for this display).

On `end_frame`, native/handoff path, when `direct_scanout == true`:
1. **Skip** `display_native::flush` and `flush_mmio` (no copy).
2. Clean the D-cache for the dirty rows only: rows `DIRTY_Y_MIN..DIRTY_Y_MAX`
   (clamped to `mode_height`) of `pixels()`, at `mode_width` stride —
   `clean_data_cache_range(pixels_phys + dy_min*mode_width*4,
   pixels_phys + dy_max*mode_width*4)`.
3. Reset `DIRTY_Y_MIN = usize::MAX; DIRTY_Y_MAX = 0`.
4. If the dirty range is empty (`dy_min >= dy_max`), clean nothing (nothing
   changed this frame).

The virtio-gpu branch and the non-handoff branches are unchanged.

### Buffer physical address + alignment

- Expose the active display's working-buffer physical address. The pointer is
  already tracked as `DISPLAY_PIXELS_PTR` (vga.rs:180); add a small accessor
  `fn pixels_phys(display) -> usize` returning it (flat map: VA == phys).
- VOP2 linear-mode `YRGB_MST` must be aligned. Guarantee the backing storage is
  aligned to **≥ 64 bytes** (force with `#[repr(align(64))]` on the backing
  buffer type if it isn't already). The enable predicate also checks
  `pixels_phys % 64 == 0` and refuses (falls back) otherwise.

## Components / files

- `src/drivers/vga.rs` (user WIP, edit-authorized):
  - `PerDisplayState`: add `direct_scanout: bool`, `scanout_yrgb_off: usize`.
  - `pixels_phys()` accessor; ensure backing-buffer 64-byte alignment.
  - `end_frame`/`flush_outputs`: lazy-enable + dirty-row-clean branch as above.
- `src/drivers/vop2_rk3588.rs` (user WIP, edit-authorized): **reuse**
  `probe_uboot_plane()` and `repoint_plane_fb()` — no new code expected.
- `tests/kernel_unit_tests.rs`: host tests for the dirty-row clean range math and
  the enable-gating predicate (pure logic).

## Data flow

GUI draw primitives → `pixels()` (packed at `mode_width`, `mark_dirty_rows`
fed) → `end_frame`: **before enable** → copy once + try-enable; **after enable**
→ clean dirty rows only; VOP2 scans `pixels()` directly to HDMI. No per-frame
copy.

## Error handling

- `probe_uboot_plane()` → `None`, geometry mismatch, padded stride
  (`p.stride != p.width`), or misaligned buffer ⇒ `direct_scanout` stays false ⇒
  permanent copy-path fallback for that display.
- Empty dirty range ⇒ clean nothing.
- virtio / non-handoff ⇒ untouched existing paths.

## Testing

- **Host (`cargo test-host`):**
  - dirty-row clean range: given `(dy_min, dy_max, mode_height, mode_width)`,
    the cleaned byte range is `[dy_min*mode_width*4, min(dy_max,mode_height)*
    mode_width*4)`; empty when `dy_min >= dy_max`.
  - enable predicate: true only when handoff present, not virtio, plane found,
    geometry matches, stride packed (`p.stride == p.width`), and
    `pixels_phys % 64 == 0`.
- **On-silicon (Orange Pi 5B):**
  - `gui widgets` renders correctly (no garbage / shear ⇒ alignment + stride
    correct), and animates **noticeably smoother** (no per-frame multi-MB copy).
  - Single-buffer tearing on fast redraws is expected and acceptable until
    Increment 2.

## Out of scope (deferred)

- **Increment 2:** double-buffer page-flip (tear-free).
- VOP2 overlay-plane compositing for cursor/windows.
- Any change to the Python GUI render model or to `main.rs`.
- Mali-G610 3D acceleration (separate track).
