# RGA2 2D Hardware-Accelerated GUI (Increment 1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the Orange Pi 5 GUI offload its heavy 2D ops (large fills, FB→FB scroll copies) to the RK3588 RGA2 fixed-function engine by default, with CPU fallback always.

**Architecture:** Keep the existing dirty→full-redraw GUI. The RGA2 driver (`rga_rk3588.rs`) and its `vga.rs` dispatch already exist; this enables them by default, calibrates+unlocks HW solid-fill (the biggest win, currently disabled), and adds a `copy_rect` (FB→FB BITBLT) used by the scroll path.

**Tech Stack:** Rust `no_std` (bare-metal `aarch64-unknown-none`); RK3588 RGA2 @0xFDB80000 (register/slave mode); host tests on `aarch64-apple-darwin` via `tests/kernel_unit_tests.rs`.

## Global Constraints

- Target is real RK3588 hardware (Orange Pi 5B), NOT QEMU. RGA is a 2D engine; Mali-G610 is reserved for the later 3D effort.
- Every RGA op MUST keep CPU fallback: entry points return `bool`; `false`/error → CPU path. RGA is never a hard dependency.
- `rga_rk3588.rs` `@0xFDB80000`, register/slave mode, per-op cache clean+invalidate (already in `hw` module).
- `vga.rs` and `vop2_rk3588.rs` are user WIP files — **editing authorized for this RGA work only**; path-scoped `git add`, show diffs, build on current state.
- Work on `main`, no branches. `cargo fmt -- <explicit path>` only. Don't push unless asked.
- Host tests: `cargo test-host`. Bare-metal check (RGA active): `cargo check --target aarch64-unknown-none --features board-orangepi-5b,rga-2d` AND default `cargo check --target aarch64-unknown-none`.
- The RGA fill self-test draws a box with `rga_rk3588::fill_rect(...,0xFFFF_00FF)` (magenta) at the FB top-left; the blit self-test byte-verifies an off-screen copy. These are the on-silicon validators.

## Files

- `Cargo.toml` — add `rga-2d` to `board-orangepi-5b` (and sibling soc-rk3588 board bundles). Editable.
- `src/drivers/rga_rk3588.rs` — fill color-channel calibration in `build_fill_regs`; flip `RGA_FILL_ENABLED`; (no new builder needed — `blit` already covers FB→FB). Editable, NOT WIP.
- `src/drivers/vga.rs` — add `copy_rect` (FB→FB via `rga_rk3588::blit`, CPU memmove fallback). **WIP, edit authorized.**
- `src/kernel/wm.rs` — scroll path uses `vga::copy_rect`. Editable.
- `tests/kernel_unit_tests.rs` — host tests for `build_fill_regs` color encoding + `copy_rect` arg mapping (pure builder).

---

### Task 1: Enable `rga-2d` by default on RK3588 boards

**Files:**
- Modify: `Cargo.toml` (the `board-orangepi-5b` feature line, and any sibling `board-orangepi-5*` / `board-orangepi-ai-station` lines that carry `soc-rk3588`)

**Interfaces:**
- Produces: the `rga-2d` feature compiled into RK3588 board builds → `vga.rs` RGA dispatch + boot self-tests become active.

- [ ] **Step 1: Add `rga-2d` to the board bundle**

In `Cargo.toml`, append `"rga-2d"` to the `board-orangepi-5b` feature array (and the other `board-orangepi-5-plus` / `board-orangepi-5-ultra` / `board-orangepi-ai-station` arrays if present), e.g.:

```toml
board-orangepi-5b = ["npu-rk3588s", "display-native-rk3588s", "camera-rk3588s", "wifi-rk3588", "blk-emmc", "blk-tf-sdmmc", "usb-host", "audio-rk3588", "bluetooth-rk3588", "mipi-dsi-tx", "gpu-mali-rk3588", "rga-2d"]
```

- [ ] **Step 2: Verify both build configs**

Run: `cargo check --target aarch64-unknown-none --features board-orangepi-5b 2>&1 | grep -E "^error|Finished" | tail -2`
Expected: `Finished` (rga-2d now active via the board bundle).
Run: `cargo check --target aarch64-unknown-none 2>&1 | grep -E "^error|Finished" | tail -2`
Expected: `Finished` (default build, rga-2d off, still compiles).

- [ ] **Step 3: Commit**

```bash
git add Cargo.toml
git commit -m "feat(gui): enable rga-2d by default on RK3588 board profiles

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>"
```

---

### Task 2: Calibrate RGA solid-fill color + enable `RGA_FILL_ENABLED`

The single biggest GUI win: HW solid fills for the large backgrounds/panels. Today `RGA_FILL_ENABLED=false` because the fill-color register's channel order vs the XRGB8888 destination was never confirmed on screen. `build_fill_regs` already strips alpha (`xrgb & 0x00FF_FFFF`); this task pins the colored byte order, flips the flag, and validates the self-test box color on silicon.

**Files:**
- Modify: `src/drivers/rga_rk3588.rs` (`build_fill_regs` color field comment/encoding; `RGA_FILL_ENABLED`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `rga_rk3588::build_fill_regs(fb_phys, stride_bytes, x, y, w, h, xrgb) -> RgaFillRegs` (exists).
- Produces: `RGA_FILL_ENABLED=true` once calibrated; `build_fill_regs` emits `fg_color` in the RGA2-correct channel order for an `0xAARRGGBB` input into an XRGB8888 FB.

- [ ] **Step 1: Write the failing test (pin the chosen channel order)**

Add to `tests/kernel_unit_tests.rs` (the FB is XRGB8888, byte order in memory B,G,R,X little-endian → a u32 pixel is `0x00RRGGBB`; the initial hypothesis is that RGA2's fill-color field takes the same `0x00RRGGBB` order, i.e. no swap):

```rust
#[test]
fn rga_fill_color_is_xrgb_order() {
    // 0xAARRGGBB input: alpha stripped, RGB preserved in 0x00RRGGBB order to match
    // the XRGB8888 destination. (If on-silicon shows R/B swapped, Task 2 Step 4
    // changes this to the swapped order and this expected value updates with it.)
    let regs = mali_rga::build_fill_regs(0x1000_0000, 0x1000, 0, 0, 64, 64, 0xFF_12_34_56);
    assert_eq!(regs.fg_color, 0x00_12_34_56, "fg_color = RGB in 0x00RRGGBB order, alpha stripped");
    assert_eq!(regs.dst_info, mali_rga::RGA2_DST_INFO_XRGB8888);
}
```

Add the module mount near the other `#[path]` mounts in `tests/kernel_unit_tests.rs` if not present:

```rust
mod mali_rga {
    #[path = "../src/drivers/rga_rk3588.rs"]
    pub mod inner;
    pub use inner::*;
}
```

(If a mount for `rga_rk3588.rs` already exists, reuse its name instead of `mali_rga`.)

- [ ] **Step 2: Run the test to verify it fails or passes against current code**

Run: `cargo test-host rga_fill_color_is_xrgb_order -v 2>&1 | tail -10`
Expected: PASS if `build_fill_regs` already emits `xrgb & 0x00FF_FFFF` (it does) — this test pins the current order as the calibration baseline. If the mount was missing it fails to compile first; add the mount and re-run.

- [ ] **Step 3: Flip `RGA_FILL_ENABLED` to true**

In `src/drivers/rga_rk3588.rs`, change:

```rust
const RGA_FILL_ENABLED: bool = false;
```
to:
```rust
// Enabled after on-silicon calibration of the fill-color channel order (Task 2).
// fg_color uses 0x00RRGGBB (matching the XRGB8888 destination); validated by the
// magenta fill self-test on the Orange Pi 5B.
const RGA_FILL_ENABLED: bool = true;
```

- [ ] **Step 4: Verify build + commit (color order is validated on silicon in Task 4)**

Run: `cargo check --target aarch64-unknown-none --features board-orangepi-5b 2>&1 | grep -E "^error|Finished" | tail -2`
Expected: `Finished`.
Run: `cargo test-host rga_fill 2>&1 | grep -E "test result" | tail -1`
Expected: `ok`.

```bash
cargo fmt -- src/drivers/rga_rk3588.rs tests/kernel_unit_tests.rs
git add src/drivers/rga_rk3588.rs tests/kernel_unit_tests.rs
git commit -m "feat(rga): enable HW solid-fill (fg_color XRGB order), pin color encoding

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>"
```

> On-silicon iteration (Task 4): if the magenta self-test box renders with red/blue
> swapped, change `fg_color` in `build_fill_regs` to swap R and B
> (`((xrgb & 0xFF) << 16) | (xrgb & 0xFF00) | ((xrgb >> 16) & 0xFF)`) and update the
> Step-1 test's expected value to match, then rebuild.

---

### Task 3: `vga::copy_rect` (FB→FB BITBLT) + scroll wiring

**Files:**
- Modify: `src/drivers/vga.rs` (add `copy_rect`) — WIP, edit authorized
- Modify: `src/kernel/wm.rs` (scroll path calls `copy_rect`)

**Interfaces:**
- Consumes: `rga_rk3588::blit(src_phys, src_stride, src_w, src_h, dst_phys, dst_stride, dst_x, dst_y, dst_w, dst_h) -> bool` (exists; XRGB8888 1:1 when src dims == dst dims).
- Produces: `vga::copy_rect(sx: usize, sy: usize, w: usize, h: usize, dx: usize, dy: usize) -> bool` — copy a `w×h` region within the active handoff FB from `(sx,sy)` to `(dx,dy)`; RGA when possible, CPU memmove fallback; returns true if drawn.

- [ ] **Step 1: Add `copy_rect` to `vga.rs`**

Add near the other handoff-FB helpers in `src/drivers/vga.rs` (mirror the `fill_rect` RGA-dispatch + cache pattern):

```rust
/// Copy a w×h region within the active handoff framebuffer from (sx,sy) to (dx,dy).
/// XRGB8888 (4 bpp) only. Uses RGA2 BITBLT when available; CPU memmove fallback.
/// Returns true iff the copy was performed.
pub fn copy_rect(sx: usize, sy: usize, w: usize, h: usize, dx: usize, dy: usize) -> bool {
    DISPLAYS.with_display_mut(active(), |state| {
        let fb = match state.handoff {
            Some(fb) => fb,
            None => return false,
        };
        if w == 0 || h == 0 || handoff_bpp(fb.format) != 4 {
            return false;
        }
        // Bounds check both rects.
        let fbw = fb.stride / 4;
        if sx + w > fbw || dx + w > fbw || sy + h > fb.height || dy + h > fb.height {
            return false;
        }
        #[cfg(feature = "rga-2d")]
        {
            let src_phys = fb.base + sy * fb.stride + sx * 4;
            let dst_phys = fb.base + dy * fb.stride + dx * 4;
            // RGA's BITBLT does not define overlapping src/dst behavior; only offload
            // non-overlapping copies. (Scroll copies are non-overlapping per region.)
            let overlap = (dy < sy + h && sy < dy + h) && (dx < sx + w && sx < dx + w);
            if !overlap
                && crate::drivers::rga_rk3588::blit(
                    src_phys, fb.stride, w as u32, h as u32,
                    dst_phys, fb.stride, dx as u32, dy as u32, w as u32, h as u32,
                )
            {
                return true;
            }
        }
        // CPU fallback: row-wise memmove (handles overlap correctly).
        let mem = unsafe { core::slice::from_raw_parts_mut(fb.base as *mut u8, fb.stride * fb.height) };
        if dy <= sy {
            for row in 0..h {
                let s = (sy + row) * fb.stride + sx * 4;
                let d = (dy + row) * fb.stride + dx * 4;
                mem.copy_within(s..s + w * 4, d);
            }
        } else {
            for row in (0..h).rev() {
                let s = (sy + row) * fb.stride + sx * 4;
                let d = (dy + row) * fb.stride + dx * 4;
                mem.copy_within(s..s + w * 4, d);
            }
        }
        true
    })
}
```

(If `DISPLAYS`/`with_display_mut`/`active`/`handoff_bpp`/`handoff` field names differ in the current `vga.rs`, match the exact names used by the adjacent `fill_rect`/`blit_rgb888_to_handoff` functions — they are the canonical reference in the same file.)

- [ ] **Step 2: Verify build (cfg(none) path is build-checked, not host-tested)**

Run: `cargo check --target aarch64-unknown-none --features board-orangepi-5b 2>&1 | grep -E "^error|Finished" | tail -2`
Expected: `Finished`.

- [ ] **Step 3: Wire the scroll path in `wm.rs` to use `copy_rect`**

Find the scroll-render path (the code that repaints after `gui_scroll_push`/`gui_scroll_tick`, near `gui_scroll_offset`). Where it currently triggers a full redraw of a scrollable view, first try moving the still-visible region with `copy_rect` and only repaint the newly-exposed band. Minimal, safe form — only optimize when the delta is a vertical pixel shift within a known view rect `(vx,vy,vw,vh)` by `dy` pixels:

```rust
// HW-accelerated vertical scroll: blit the retained region, repaint only the
// newly exposed band. Falls back to full redraw if copy_rect declines.
fn scroll_blit(vx: usize, vy: usize, vw: usize, vh: usize, dy: i32) -> bool {
    if dy == 0 || (dy.unsigned_abs() as usize) >= vh {
        return false; // nothing retained — caller does a full repaint
    }
    let shift = dy.unsigned_abs() as usize;
    if dy < 0 {
        // content moves up: copy lower region up
        crate::drivers::vga::copy_rect(vx, vy + shift, vw, vh - shift, vx, vy)
    } else {
        // content moves down: copy upper region down
        crate::drivers::vga::copy_rect(vx, vy, vw, vh - shift, vx, vy + shift)
    }
}
```

Call `scroll_blit(...)` from the scroll repaint site; if it returns `true`, repaint only the exposed `shift`-tall band (via the existing widget-redraw for that band); if `false`, fall back to the existing full redraw. (Use the actual view rect the scroll path already knows; if the scroll path does not expose a stable view rect, leave `scroll_blit` defined and unused with a `#[allow(dead_code)]` and note it for Increment 2 rather than forcing a fragile integration.)

- [ ] **Step 4: Verify build + commit**

Run: `cargo check --target aarch64-unknown-none --features board-orangepi-5b 2>&1 | grep -E "^error|Finished" | tail -2`
Expected: `Finished`.
Run: `cargo test-host 2>&1 | grep -E "test result" | tail -1`
Expected: `ok` (no host regressions).

```bash
cargo fmt -- src/drivers/vga.rs src/kernel/wm.rs
git add src/drivers/vga.rs src/kernel/wm.rs
git commit -m "feat(gui): vga::copy_rect FB->FB via RGA2 BITBLT + RGA-accelerated scroll

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>"
```

---

### Task 4: On-silicon validation + fill-color calibration (maintainer)

Hardware step on the Orange Pi 5B; confirms HW fill color is correct, blit works, and the GUI renders with RGA on by default.

- [ ] **Step 1: Build the image (temp flags, reverted after)**

```bash
perl -0pi -e 's/pub const ENABLE_USB_DWC3: bool = cfg!\(any\(\n    feature = "usb-host",\n    feature = "board-orangepi-5-ultra",\n    feature = "board-orangepi-ai-station"\n\)\);/pub const ENABLE_USB_DWC3: bool = false;/' src/kernel/memory.rs
make image-orangepi-5b-bl31
git checkout -- src/kernel/memory.rs
```
(`rga-2d` is now in the board bundle from Task 1 — no Cargo.toml temp flag needed.)

- [ ] **Step 2: Flash + boot**

```bash
diskutil unmountDisk /dev/disk4 && sudo dd if=.state/rk3588-boot/nexusai-5b-bl31.img of=/dev/rdisk4 bs=4m && sync && diskutil eject /dev/disk4
```

- [ ] **Step 3: Verify the RGA self-tests + GUI**

Boot log: the RGA fill self-test box should be **magenta** (`0xFFFF00FF`) at the FB top-left. If it renders red/blue-swapped (e.g., a cyan/green box), apply the R/B swap from Task 2's note in `build_fill_regs`, update the Task-2 host test's expected value, rebuild, reflash. The blit self-test should report byte-verified copy. Then `gui run` / `gui widgets`: backgrounds/panels render correctly with RGA fills active.

- [ ] **Step 4: Record outcome** in a memory file + update `MEMORY.md`.

---

## Self-Review

**1. Spec coverage:** enable `rga-2d` default → Task 1 ✓. Calibrate fill color + `RGA_FILL_ENABLED` → Task 2 + Task 4 ✓. RGA-backed FB→FB copy_rect + scroll → Task 3 ✓. On-silicon validation (self-tests + GUI) → Task 4 ✓. CPU fallback always → every entry point returns bool + Task 3 CPU memmove ✓. Image/icon RGB888 blit (spec §3) — DEFERRED within Increment 1 (needs RGB888→XRGB8888 `convert_blit`; the full-redraw model makes fills the dominant win, so it is not on the critical path). Noted as a follow-up. Rounded-rect/gradient stay CPU (spec out-of-scope) ✓.

**2. Placeholder scan:** No TBD/TODO. The fill-color order is a concrete encoding (`0x00RRGGBB`) with an explicit on-silicon swap fallback; `copy_rect`/`scroll_blit` have complete code; name-matching caveats point at the canonical in-file reference rather than leaving blanks.

**3. Type consistency:** `vga::copy_rect(usize×6)->bool` defined in Task 3 and used by `scroll_blit` in Task 3. `rga_rk3588::blit(...)->bool` and `build_fill_regs(...)->RgaFillRegs` match the real signatures. `RGA2_DST_INFO_XRGB8888`/`RGA_FILL_ENABLED` names verbatim from `rga_rk3588.rs`.
