# Page-Flip / Zero-Copy Scanout (Increment 1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate the per-frame full-framebuffer copy + cache flush on the RK3588 native scanout path by pointing VOP2 directly at the GUI working buffer and cleaning only dirty rows in `end_frame`.

**Architecture:** A new pure-logic leaf module `src/drivers/vga_scanout.rs` holds the two decisions (can-enable predicate + dirty-row byte range) so they are host-testable. `src/drivers/vga.rs` calls them: it forces the pixel-buffer allocation to a page-aligned address, and `flush_outputs` gains (1) a fast path that, once direct scanout is enabled, only cleans the dirty rows (no copy), and (2) a one-shot lazy enable that — on a `soc-rk3588` build with a live VOP2 plane whose geometry matches and stride is packed — repoints VOP2 at the working buffer via the existing `vop2_rk3588::repoint_plane_fb` (a tear-safe address swap + `cfg_done`). Direct-scanout state lives in module statics (mirroring the existing `DIRTY_Y_MIN/MAX` pattern), so `flush_outputs`'s signature and its ~15 call sites are untouched.

**Tech Stack:** Rust `no_std` (kernel, target `aarch64-unknown-none`); host tests on `aarch64-apple-darwin` via `cargo test-host`; RK3588 VOP2 MMIO via existing `vop2_rk3588` helpers.

**Spec:** `docs/superpowers/specs/2026-06-20-page-flip-zero-copy-scanout-design.md`

## Global Constraints

- **Scope = Increment 1 only** (single-buffer zero-copy). Tear-free double-buffer page-flip is Increment 2 — NOT in this plan.
- **`src/main.rs` is user WIP — do NOT edit it.** The boot repoint (`repoint_plane_fb(p.yrgb_off, FB)` + `set_native_handoff_fb`) stays as is.
- All work is in: NEW `src/drivers/vga_scanout.rs`; MODIFY `src/drivers/vga.rs` (user WIP, edit-authorized), `src/drivers/mod.rs`, `tests/kernel_unit_tests.rs`. **Reuse** `vop2_rk3588::probe_uboot_plane`/`repoint_plane_fb` — no new vop2 code.
- **CPU fallback is mandatory.** Any failed enable condition ⇒ permanent copy-path fallback. Never a black screen.
- The VOP2 probe + repoint MUST be gated `#[cfg(feature = "soc-rk3588")]` (the probe reads RK3588 VOP2 MMIO; invalid elsewhere). Provide a `#[cfg(not(feature = "soc-rk3588"))]` no-op stub.
- Enable predicate (ALL required): handoff present, NOT virtio, live plane found, `plane_width == mode_width && plane_height == mode_height`, **packed stride** `plane_stride == plane_width`, and working-buffer phys aligned to `SCANOUT_ALIGN` (64).
- Physical address == virtual address for the pixel buffer (the kernel identity-maps DRAM; existing code already passes `pixels().as_ptr()` where a phys address is required, e.g. the virtio resource path).
- git: `main` trunk, **path-scoped `git add` only** (never `-A`/`.`), do not push. Pre-commit hook runs `cargo fmt --check` on staged Rust files; run `cargo fmt -- <path>` on changed files before committing.

---

### Task 1: Pure scanout-decision logic (`vga_scanout.rs`) + host tests

**Files:**
- Create: `src/drivers/vga_scanout.rs`
- Modify: `src/drivers/mod.rs:120` (add `pub mod vga_scanout;` after `pub mod vga;`)
- Test: `tests/kernel_unit_tests.rs` (mount the module + add tests)

**Interfaces:**
- Consumes: nothing (pure leaf, `no_std`, no deps).
- Produces:
  - `pub const SCANOUT_ALIGN: usize = 64;`
  - `pub fn can_direct_scanout(handoff_present: bool, virtio_active: bool, plane_found: bool, plane_width: usize, plane_height: usize, plane_stride: usize, mode_width: usize, mode_height: usize, pixels_phys: usize) -> bool`
  - `pub fn dirty_clean_range(pixels_phys: usize, dy_min: usize, dy_max: usize, mode_height: usize, mode_width: usize) -> Option<(usize, usize)>` — returns the `[start, end)` byte range to clean, or `None` if nothing dirty.

- [ ] **Step 1: Mount the module in the host test harness**

In `tests/kernel_unit_tests.rs`, after the `mod driver_vta_insn;` block (near line 27), add:

```rust
#[allow(dead_code)]
#[path = "../src/drivers/vga_scanout.rs"]
mod driver_vga_scanout;
```

- [ ] **Step 2: Write the failing tests**

Append to `tests/kernel_unit_tests.rs` (end of file):

```rust
#[test]
fn vga_scanout_enabled_when_all_conditions_hold() {
    assert!(driver_vga_scanout::can_direct_scanout(
        true, false, true, 1920, 1080, 1920, 1920, 1080, 0x1000_0000
    ));
}

#[test]
fn vga_scanout_refused_for_virtio() {
    assert!(!driver_vga_scanout::can_direct_scanout(
        true, true, true, 1920, 1080, 1920, 1920, 1080, 0x1000_0000
    ));
}

#[test]
fn vga_scanout_refused_without_handoff() {
    assert!(!driver_vga_scanout::can_direct_scanout(
        false, false, true, 1920, 1080, 1920, 1920, 1080, 0x1000_0000
    ));
}

#[test]
fn vga_scanout_refused_when_no_plane() {
    assert!(!driver_vga_scanout::can_direct_scanout(
        true, false, false, 0, 0, 0, 1920, 1080, 0x1000_0000
    ));
}

#[test]
fn vga_scanout_refused_for_padded_stride() {
    // plane_stride 2048 != plane_width 1920 ⇒ would shear ⇒ refuse.
    assert!(!driver_vga_scanout::can_direct_scanout(
        true, false, true, 1920, 1080, 2048, 1920, 1080, 0x1000_0000
    ));
}

#[test]
fn vga_scanout_refused_for_geometry_mismatch() {
    assert!(!driver_vga_scanout::can_direct_scanout(
        true, false, true, 1280, 1080, 1280, 1920, 1080, 0x1000_0000
    ));
}

#[test]
fn vga_scanout_refused_for_misaligned_buffer() {
    assert!(!driver_vga_scanout::can_direct_scanout(
        true, false, true, 1920, 1080, 1920, 1920, 1080, 0x1000_0001
    ));
}

#[test]
fn vga_scanout_dirty_range_basic() {
    // rows 10..20, 1920px * 4B = 7680 B/row, base 0x1000.
    assert_eq!(
        driver_vga_scanout::dirty_clean_range(0x1000, 10, 20, 1080, 1920),
        Some((0x1000 + 10 * 7680, 0x1000 + 20 * 7680))
    );
}

#[test]
fn vga_scanout_dirty_range_empty_when_nothing_dirty() {
    // DIRTY_Y_MIN=usize::MAX, DIRTY_Y_MAX=0 (the reset sentinel) ⇒ None.
    assert_eq!(
        driver_vga_scanout::dirty_clean_range(0x1000, usize::MAX, 0, 1080, 1920),
        None
    );
}

#[test]
fn vga_scanout_dirty_range_clamps_to_mode_height() {
    // dy_max 2000 clamps to mode_height 1080.
    assert_eq!(
        driver_vga_scanout::dirty_clean_range(0, 0, 2000, 1080, 1920),
        Some((0, 1080 * 7680))
    );
}
```

- [ ] **Step 3: Run the tests to verify they fail**

Run: `cargo test-host --test kernel_unit_tests vga_scanout 2>&1 | tail -20`
Expected: compile error (`unresolved module` / `cannot find function`) — `vga_scanout.rs` does not exist yet.

- [ ] **Step 4: Create `src/drivers/vga_scanout.rs`**

```rust
//! Pure decision logic for zero-copy direct scanout (page-flip Increment 1).
//!
//! No hardware, no allocation, `no_std` — fully host-testable. See
//! `docs/superpowers/specs/2026-06-20-page-flip-zero-copy-scanout-design.md`.
//!
//! Increment 1 makes VOP2 scan the GUI working buffer directly so `end_frame`
//! drops the per-frame full-framebuffer copy and only cleans the dirty rows.

#![allow(dead_code)]

/// Required physical-address alignment for a VOP2 linear scanout base.
pub const SCANOUT_ALIGN: usize = 64;

/// Decide whether direct (zero-copy) scanout can be enabled for a display.
///
/// All conditions must hold:
/// - the display has a boot/handoff FB and is NOT virtio-gpu,
/// - a live VOP2 plane was found,
/// - the plane geometry matches the GUI mode,
/// - the plane stride is packed (`plane_stride == plane_width`, VIR in pixels) —
///   a padded plane would shear when scanning the packed working buffer,
/// - the working buffer base is non-zero and aligned to `SCANOUT_ALIGN`.
#[inline]
pub fn can_direct_scanout(
    handoff_present: bool,
    virtio_active: bool,
    plane_found: bool,
    plane_width: usize,
    plane_height: usize,
    plane_stride: usize,
    mode_width: usize,
    mode_height: usize,
    pixels_phys: usize,
) -> bool {
    handoff_present
        && !virtio_active
        && plane_found
        && plane_width == mode_width
        && plane_height == mode_height
        && plane_stride == plane_width
        && pixels_phys != 0
        && pixels_phys % SCANOUT_ALIGN == 0
}

/// Byte range `[start, end)` to clean from the working buffer so the VOP2 DMA
/// sees the newly-drawn dirty rows. Returns `None` when nothing is dirty.
///
/// `dy_max` is exclusive (one past the last dirty row), matching the
/// `DIRTY_Y_MAX` convention; it is clamped to `mode_height`. The buffer is
/// packed at `mode_width` (4 bytes/pixel).
#[inline]
pub fn dirty_clean_range(
    pixels_phys: usize,
    dy_min: usize,
    dy_max: usize,
    mode_height: usize,
    mode_width: usize,
) -> Option<(usize, usize)> {
    let dy_max = if dy_max > mode_height { mode_height } else { dy_max };
    if dy_min >= dy_max {
        return None;
    }
    let row_bytes = mode_width.saturating_mul(4);
    let start = pixels_phys.saturating_add(dy_min.saturating_mul(row_bytes));
    let end = pixels_phys.saturating_add(dy_max.saturating_mul(row_bytes));
    Some((start, end))
}
```

- [ ] **Step 5: Register the module**

In `src/drivers/mod.rs`, immediately after `pub mod vga;` (line 120), add:

```rust
pub mod vga_scanout;
```

- [ ] **Step 6: Run the tests to verify they pass**

Run: `cargo test-host --test kernel_unit_tests vga_scanout 2>&1 | tail -20`
Expected: `test result: ok. 10 passed` (the 10 `vga_scanout_*` tests).

- [ ] **Step 7: Verify the bare-metal build still compiles**

Run: `cargo check 2>&1 | tail -3`
Expected: `Finished` (the new module compiles for `aarch64-unknown-none`).

- [ ] **Step 8: Format + commit**

```bash
cargo fmt -- src/drivers/vga_scanout.rs
git add src/drivers/vga_scanout.rs src/drivers/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(vga): pure direct-scanout decision logic + host tests"
```

---

### Task 2: vga.rs plumbing — page-aligned pixel buffer + `pixels_phys()`

**Files:**
- Modify: `src/drivers/vga.rs` — `ensure_display_pixels` (≈ line 197), and add a `pixels_phys` method to `PerDisplayState` (near `pixels`/`pixels_mut`, ≈ line 126).

**Interfaces:**
- Consumes: nothing new.
- Produces: `PerDisplayState::pixels_phys(&self) -> usize` (physical base of this display's working buffer); the pixel-buffer allocation is now aligned to 4096 bytes (so every per-display sub-buffer is ≥ 64-byte aligned).

- [ ] **Step 1: Page-align the pixel-buffer allocation**

In `src/drivers/vga.rs`, in `ensure_display_pixels`, replace:

```rust
    let layout = core::alloc::Layout::new::<[[u32; VGA_PIXELS]; MAX_DISPLAYS]>();
```

with:

```rust
    // Page-align the framebuffer storage so it can serve as a VOP2 linear
    // scanout base (direct/zero-copy scanout). VGA_PIXELS*4 is a multiple of
    // 4096, so every per-display sub-buffer inherits this alignment.
    let layout = core::alloc::Layout::from_size_align(
        core::mem::size_of::<[[u32; VGA_PIXELS]; MAX_DISPLAYS]>(),
        4096,
    )
    .expect("vga: pixel buffer layout");
```

- [ ] **Step 2: Add the `pixels_phys` accessor**

In `src/drivers/vga.rs`, in `impl PerDisplayState`, immediately after `pixels_mut` (≈ line 125), add:

```rust
    /// Physical base address of this display's working buffer.
    ///
    /// The kernel identity-maps DRAM, so the buffer's virtual address equals
    /// its physical address (the same assumption the virtio resource path
    /// already relies on). Used to point VOP2 at the buffer for direct scanout.
    #[inline(always)]
    fn pixels_phys(&self) -> usize {
        self.pixels().as_ptr() as usize
    }
}
```

NOTE: the closing `}` above replaces the existing `}` that ends `impl PerDisplayState` — i.e. insert the method *before* that closing brace; do not add a second brace.

- [ ] **Step 3: Verify the bare-metal build compiles**

Run: `cargo check 2>&1 | tail -3`
Expected: `Finished`. (`pixels_phys` is currently unused — if a dead-code warning appears, that is acceptable; it is consumed in Task 3. Do NOT add `#[allow(dead_code)]`; Task 3 uses it within this same commit series.)

- [ ] **Step 4: Verify host tests still pass**

Run: `cargo test-host --test kernel_unit_tests 2>&1 | tail -3`
Expected: `test result: ok.` (same count as before + the 10 from Task 1).

- [ ] **Step 5: Format + commit**

```bash
cargo fmt -- src/drivers/vga.rs
git add src/drivers/vga.rs
git commit -m "feat(vga): page-align pixel buffer + pixels_phys() for direct scanout"
```

---

### Task 3: Wire zero-copy direct scanout into `flush_outputs`

**Files:**
- Modify: `src/drivers/vga.rs` — add direct-scanout statics near `DIRTY_Y_MIN`/`DIRTY_Y_MAX` (≈ line 731); add the fast path + lazy-enable into `flush_outputs` (≈ line 2554); add `maybe_enable_direct_scanout` (two cfg variants).

**Interfaces:**
- Consumes: `vga_scanout::can_direct_scanout`, `vga_scanout::dirty_clean_range`, `PerDisplayState::pixels_phys` (Task 2), `crate::arch::aarch64::clean_data_cache_range`, `crate::drivers::vop2_rk3588::{probe_uboot_plane, repoint_plane_fb}`, `DIRTY_Y_MIN`/`DIRTY_Y_MAX`.
- Produces: once enabled, `flush_outputs` performs a dirty-row-only D-cache clean instead of the full-FB copy; VOP2 scans the working buffer directly.

- [ ] **Step 1: Add the per-display direct-scanout statics**

In `src/drivers/vga.rs`, immediately after the `DIRTY_Y_MAX` declaration (≈ line 731), add:

```rust
/// Direct (zero-copy) scanout state, per display. Module statics mirror the
/// `DIRTY_Y_MIN`/`DIRTY_Y_MAX` / `DEFER_SCANOUT_FLUSH` pattern (single-threaded
/// cooperative kernel), so `flush_outputs` keeps its `&PerDisplayState`
/// signature and all ~15 call sites stay unchanged.
///
/// `DIRECT_SCANOUT[d]` true ⇒ VOP2 scans display `d`'s working buffer directly;
/// `end_frame` only cleans dirty rows (no copy). `DIRECT_SCANOUT_TRIED[d]`
/// makes the lazy enable a one-shot (no per-frame VOP2 probe on fallback).
static mut DIRECT_SCANOUT: [bool; MAX_DISPLAYS] = [false; MAX_DISPLAYS];
static mut DIRECT_SCANOUT_TRIED: [bool; MAX_DISPLAYS] = [false; MAX_DISPLAYS];
```

- [ ] **Step 2: Add the fast path + lazy enable to `flush_outputs`**

In `src/drivers/vga.rs`, find `fn flush_outputs(display: usize, state: &PerDisplayState) -> bool {` (≈ line 2554). Insert this block as the very first statements in the function body (before `let native_ok = ...`):

```rust
    let di = state.display_idx.min(MAX_DISPLAYS - 1);

    // ── Zero-copy direct scanout (page-flip Increment 1) ──────────────────
    // Once enabled, VOP2 scans state.pixels() directly: skip the full-FB copy
    // and only clean the dirty rows so the (non-coherent) VOP2 DMA sees the
    // new pixels.
    if unsafe { DIRECT_SCANOUT[di] } {
        let (dy_min, dy_max) = unsafe { (DIRTY_Y_MIN, DIRTY_Y_MAX) };
        unsafe {
            DIRTY_Y_MIN = usize::MAX;
            DIRTY_Y_MAX = 0;
        }
        if let Some((start, end)) = vga_scanout::dirty_clean_range(
            state.pixels_phys(),
            dy_min,
            dy_max,
            state.mode_height,
            state.mode_width,
        ) {
            crate::arch::aarch64::clean_data_cache_range(start, end);
        }
        return true;
    }
```

Then, at the END of `flush_outputs`, replace the final return expression:

```rust
    native_ok || mmio_ok || virtio_ok
```

with:

```rust
    // The copy above already put this frame on the live FB (continuity). Try to
    // switch to zero-copy scanout for subsequent frames (one-shot, HW-gated).
    maybe_enable_direct_scanout(state);

    native_ok || mmio_ok || virtio_ok
```

- [ ] **Step 3: Add `maybe_enable_direct_scanout` (both cfg variants)**

In `src/drivers/vga.rs`, immediately AFTER the `flush_outputs` function's closing brace, add:

```rust
/// One-shot, hardware-gated attempt to switch this display to zero-copy direct
/// scanout: point VOP2 at the working buffer (a tear-safe address swap +
/// `cfg_done`) and from then on clean only dirty rows in `flush_outputs`.
///
/// Only attempted on a `soc-rk3588` build, because `probe_uboot_plane` reads
/// RK3588 VOP2 MMIO. Any failed condition leaves the display on the copy path
/// permanently (CPU fallback — never a black screen).
#[cfg(feature = "soc-rk3588")]
fn maybe_enable_direct_scanout(state: &PerDisplayState) {
    let di = state.display_idx.min(MAX_DISPLAYS - 1);
    if unsafe { DIRECT_SCANOUT[di] || DIRECT_SCANOUT_TRIED[di] } {
        return;
    }
    unsafe {
        DIRECT_SCANOUT_TRIED[di] = true;
    }
    // Only the RK3588 inherited-plane/handoff path (not virtio) is a candidate;
    // skip the VOP2 probe otherwise.
    if state.handoff.is_none() || state.virtio_gpu_active {
        return;
    }
    let (found, pw, ph, pstride, yrgb_off) =
        match crate::drivers::vop2_rk3588::probe_uboot_plane() {
            Some(p) => (true, p.width, p.height, p.stride, p.yrgb_off),
            None => (false, 0, 0, 0, 0),
        };
    let pixels_phys = state.pixels_phys();
    if !vga_scanout::can_direct_scanout(
        state.handoff.is_some(),
        state.virtio_gpu_active,
        found,
        pw,
        ph,
        pstride,
        state.mode_width,
        state.mode_height,
        pixels_phys,
    ) {
        return;
    }
    // Clean the whole working buffer once so the VOP2 DMA sees the current
    // frame, then point VOP2 at it (tear-safe address swap + cfg_done) and
    // start fresh dirty-row tracking.
    let full = state
        .mode_width
        .saturating_mul(state.mode_height)
        .saturating_mul(4);
    crate::arch::aarch64::clean_data_cache_range(pixels_phys, pixels_phys + full);
    crate::drivers::vop2_rk3588::repoint_plane_fb(yrgb_off, pixels_phys);
    unsafe {
        DIRECT_SCANOUT[di] = true;
        DIRTY_Y_MIN = usize::MAX;
        DIRTY_Y_MAX = 0;
    }
    let mut uart = crate::drivers::uart::Uart::new();
    uart.write_line("nexusai: VGA: direct scanout enabled (zero-copy)");
}

/// Non-RK3588 builds never attempt direct scanout (no VOP2 to probe).
#[cfg(not(feature = "soc-rk3588"))]
fn maybe_enable_direct_scanout(_state: &PerDisplayState) {}
```

- [ ] **Step 4: Verify the default (non-soc) bare-metal build compiles**

Run: `cargo check 2>&1 | tail -3`
Expected: `Finished`. (Exercises the `#[cfg(not(feature = "soc-rk3588"))]` stub + the generic fast path.)

- [ ] **Step 5: Verify the soc-rk3588 build compiles**

Run: `cargo check --features soc-rk3588 2>&1 | tail -3`
Expected: `Finished`. (Exercises the real `maybe_enable_direct_scanout`, including the `probe_uboot_plane`/`repoint_plane_fb` calls.)
If the bare `--features soc-rk3588` errors due to a default-feature conflict, instead run `cargo check --no-default-features --features board-orangepi-5b 2>&1 | tail -3` and expect `Finished`.

- [ ] **Step 6: Verify host tests still pass**

Run: `cargo test-host --test kernel_unit_tests 2>&1 | tail -3`
Expected: `test result: ok.` (unchanged count; the wiring is HW-only and not host-exercised, but it must not break the build).

- [ ] **Step 7: Format + commit**

```bash
cargo fmt -- src/drivers/vga.rs
git add src/drivers/vga.rs
git commit -m "feat(vga): zero-copy direct scanout in flush_outputs (page-flip Inc 1)

Once enabled (soc-rk3588, live plane, matching packed geometry, aligned
buffer), VOP2 scans the GUI working buffer directly: end_frame drops the
per-frame full-FB copy + cache flush and cleans only dirty rows. One-shot
lazy enable via the existing vop2 repoint_plane_fb (tear-safe address swap).
CPU copy-path fallback on any failed condition. main.rs untouched."
```

---

## On-silicon verification (manual — after Task 3, by the user)

Not a code task; recorded here so it is not forgotten:

1. Build + flash the Orange Pi 5B image (`make image-orangepi-5b`), insert SD card, flash.
2. Boot; in the log confirm `nexusai: VGA: direct scanout enabled (zero-copy)` appears (means the predicate passed — geometry matched, stride packed, buffer aligned). If it does NOT appear, the boot's `probe_uboot_plane` `stride=`/`w=` line tells which condition failed (most likely padded stride) → still on the copy path, no regression.
3. Run `gui widgets`: confirm it renders correctly (no shear/garbage ⇒ stride + alignment + PA==VA all correct) and animates **noticeably smoother** than before.
4. Single-buffer tearing on fast redraws is expected and acceptable (fixed in Increment 2).

## Self-Review (completed by plan author)

- **Spec coverage:** root-cause copy → Task 3 fast path; `repoint_plane_fb` flip → Task 3 enable; `probe_uboot_plane` live plane → Task 3; packed-stride + geometry + alignment gates → Task 1 predicate, enforced Task 3; dirty-row clean → Task 1 `dirty_clean_range` + Task 3; lazy enable on first flush + one-time full clean → Task 3; alignment → Task 2; CPU fallback → Task 3 (`TRIED` + predicate); soc-rk3588 gate → Task 3 cfg; main.rs untouched → no main.rs in any task; tests → Task 1 (10 host tests). All spec sections map to a task.
- **Deviation from spec (justified):** state is held in module statics (`DIRECT_SCANOUT[]`, `DIRECT_SCANOUT_TRIED[]`) rather than `PerDisplayState` fields, to avoid changing `flush_outputs`'s signature (~15 call sites) and to match the existing `DIRTY_Y_MIN/MAX` pattern. `scanout_yrgb_off` is dropped (only needed for Increment 2's per-frame re-flip; single-buffer never re-flips). Same behavior.
- **Placeholder scan:** none — every code step has complete code; every run step has an exact command + expected output.
- **Type consistency:** `can_direct_scanout`/`dirty_clean_range` signatures identical in Task 1 definition, Task 1 tests, and Task 3 call sites; `pixels_phys(&self) -> usize` defined Task 2, used Task 3.
