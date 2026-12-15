# GUI Render Hot-Path Optimization Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make GUI text rendering fast by eliminating `draw_char_scaled`'s per-pixel `vga::set_pixel`/`get_pixel` re-entry overhead (rasterize each glyph in one pixel-buffer borrow, dirty-marked once) — output byte-identical — plus add an invalidate-only cache primitive folding in the Mali tech-debt.

**Architecture:** Extract the pure per-pixel glyph color math (`glyph_pixel_argb` + `blend_color` + the sRGB tables) into a new host-testable leaf `src/kernel/font_raster.rs`; rewrite `font::draw_char_scaled` to rasterize through one `vga::with_pixels_mut` borrow using that pure fn, reading the bg sample directly from the buffer and marking dirty once. Add `arch::aarch64::invalidate_data_cache_range` and use it on device-written reads in the Mali path.

**Tech Stack:** Rust `no_std` kernel (target `aarch64-unknown-none`); host tests via `cargo test-host` (`cargo test --target aarch64-apple-darwin`).

**Spec:** `docs/superpowers/specs/2026-06-21-gui-render-optimization-design.md` (read its **REVISION 2** note — `div255` is dropped as a verified no-op; this plan is authoritative).

## Global Constraints

- **Output-preserving:** every change must produce byte-identical pixels. The glyph AA math (scale==1 8-direction; scale>1 bilinear+sharpen) and `blend_color` are extracted/moved **verbatim** — no algorithm changes.
- **`div255` is NOT implemented** (opt-level 2 strength-reduces `/255`; verified no-op). Keep the existing `/255` expressions as-is.
- `src/main.rs` is user WIP — do NOT edit. Unrelated WIP in `vop2_rk3588.rs`/`usb_xhci.rs`/`prepare_board_images.sh` — never stage. The files this plan edits (`arch/aarch64.rs`, `drivers/vga.rs`, `kernel/font.rs`, new `kernel/font_raster.rs`, `drivers/mali/{graphics,csf}.rs`, `tests/kernel_unit_tests.rs`) are NOT WIP.
- Cache safety: `invalidate_data_cache_range` (DC IVAC) discards the CPU line — use ONLY on device-written buffers the CPU hasn't dirtied (the Mali RT readback, the CSF iface page).
- git: `main` trunk, **path-scoped `git add` only**, `cargo fmt -- <path>` before commit, do not push.
- Builds: `cargo check` (default) and `cargo check --no-default-features --features board-orangepi-5b` (the soc/HW path) must both `Finished`. Host: `cargo test-host` stays green.

---

### Task 1: `invalidate_data_cache_range` + Mali CIVAC→IVAC swaps

**Files:**
- Modify: `src/arch/aarch64.rs` (add fn after `clean_data_cache_range`, ≈ line 320)
- Modify: `src/drivers/mali/graphics.rs` (the RT readback after `wait_idle` in `clear_to_color`)
- Modify: `src/drivers/mali/csf.rs` (the iface-page read in `wait_idle`)

**Interfaces:**
- Produces: `pub fn invalidate_data_cache_range(start_addr: usize, end_addr: usize)` — DC IVAC over the range; same CTR_EL0 line-size + `dsb sy` structure as `clean_data_cache_range`.

- [ ] **Step 1: Add the primitive** to `src/arch/aarch64.rs`, immediately after `clean_data_cache_range`'s closing brace:

```rust
/// Invalidate (without cleaning) the data cache for `[start_addr, end_addr)`.
///
/// DC IVAC discards the CPU's cache lines so the next read re-fetches from main
/// memory. Use ONLY for buffers written by a DMA device (GPU/firmware) that the
/// CPU has NOT dirtied — any dirty CPU data in the range is lost. For
/// CPU-written buffers use `clean_data_cache_range`; for both, `flush_data_cache_range`.
pub fn invalidate_data_cache_range(start_addr: usize, end_addr: usize) {
    unsafe {
        let ctr_el0: u64;
        core::arch::asm!("mrs {0}, ctr_el0", out(reg) ctr_el0, options(nomem, nostack));
        let dminline = (ctr_el0 >> 16) & 0xF;
        let line_size = 1usize << (dminline + 2);
        let mut addr = start_addr & !(line_size - 1);
        while addr < end_addr {
            // DC IVAC: Data Cache Invalidate by VA to Point of Coherency.
            core::arch::asm!("dc ivac, {0}", in(reg) addr, options(nostack));
            addr += line_size;
        }
        core::arch::asm!("dsb sy", options(nostack));
    }
}
```

- [ ] **Step 2: Use it in the Mali RT readback.** In `src/drivers/mali/graphics.rs`, in `clear_to_color`, the post-`wait_idle` line that flushes the render target before VOP2 reads it currently calls `crate::arch::aarch64::flush_data_cache_range(rt_bo.cpu_va, rt_bo.cpu_va + rt_bo.len)`. The RT is GPU-written and the CPU has not dirtied it, so change that single call to:

```rust
        crate::arch::aarch64::invalidate_data_cache_range(rt_bo.cpu_va, rt_bo.cpu_va + rt_bo.len);
```

(Change ONLY the post-completion RT readback flush. Leave the pre-submit `flush_data_cache_range` clean calls on the CPU-written BOs unchanged — those push CPU writes to DRAM.)

- [ ] **Step 3: Use it in the CSF iface read.** In `src/drivers/mali/csf.rs`, `wait_idle` reads the firmware-written `output.extract` from the iface page and currently calls `crate::arch::aarch64::flush_data_cache_range(q.iface_bo.cpu_va, q.iface_bo.cpu_va + 64)` before the read. The iface output half is firmware-written and CPU-unread-dirty, so change that single call (the one inside the `wait_idle` poll loop) to:

```rust
            crate::arch::aarch64::invalidate_data_cache_range(q.iface_bo.cpu_va, q.iface_bo.cpu_va + 64);
```

(Leave `submit`'s `flush_data_cache_range` calls — those clean CPU-written ring/iface input — unchanged. Update the stale `// CONFIRM` comment about CIVAC to note IVAC is now used.)

- [ ] **Step 4: Verify builds** (the cache asm is aarch64; not host-executed):

Run: `cargo check 2>&1 | tail -3` → `Finished`.
Run: `cargo check --no-default-features --features board-orangepi-5b 2>&1 | tail -3` → `Finished`.
Run: `cargo test-host --test kernel_unit_tests 2>&1 | tail -3` → `test result: ok.` (unchanged count).

- [ ] **Step 5: Format + commit**

```bash
cargo fmt -- src/arch/aarch64.rs src/drivers/mali/graphics.rs src/drivers/mali/csf.rs
git add src/arch/aarch64.rs src/drivers/mali/graphics.rs src/drivers/mali/csf.rs
git commit -m "perf(mali): invalidate_data_cache_range (DC IVAC) for device-written reads"
```

---

### Task 2: Extract pure glyph raster math into host-testable `font_raster.rs`

**Files:**
- Create: `src/kernel/font_raster.rs`
- Modify: `src/kernel/font.rs` (move `blend_color` + the sRGB tables out; add the extracted `glyph_pixel_argb`; rewire `draw_char_scaled` to call it — still per-pixel `set_pixel` in THIS task, output-identical)
- Modify: `src/kernel/mod.rs` (add `pub mod font_raster;`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces (in `font_raster`):
  - `pub fn blend_color(fg: u32, bg: u32, alpha: u32) -> u32` (moved verbatim from font.rs, incl. `SRGB_TO_LINEAR`/`LINEAR_TO_SRGB`).
  - `pub fn glyph_pixel_argb(rows: &[u16], gw: usize, char_h: usize, scale: usize, ox: isize, oy: isize, fg: u32, bg_sample: u32) -> Option<u32>` — the color to write at output-relative `(ox, oy)` for a glyph whose bitmap is `rows` (width `gw`, height `char_h`), or `None` to leave the pixel untouched. Encapsulates the EXACT scale==1 (8-direction AA) and scale>1 (bilinear + sharpen) logic from the current `draw_char_scaled`, computing the final blended color via `blend_color`. `bg_sample` is the destination color the AA blends over (the caller supplies it).
- Consumes: nothing (pure leaf — `#![allow(dead_code)]`, no `vga`/`alloc` deps).

- [ ] **Step 1: Write the failing tests** — mount the new module + assert golden values. Append to `tests/kernel_unit_tests.rs`:

```rust
#[allow(dead_code)]
#[path = "../src/kernel/font_raster.rs"]
mod font_raster;

#[test]
fn font_raster_blend_color_endpoints() {
    // alpha 255 => pure fg (opaque); alpha 0 => pure bg.
    assert_eq!(font_raster::blend_color(0x00FF0000, 0x000000FF, 255) & 0xFFFFFF, 0xFF0000);
    assert_eq!(font_raster::blend_color(0x00FF0000, 0x000000FF, 0) & 0xFFFFFF, 0x0000FF);
    // result always opaque (alpha byte forced to 0xFF)
    assert_eq!(font_raster::blend_color(0x00FF0000, 0x00000000, 128) >> 24, 0xFF);
}

#[test]
fn font_raster_glyph_pixel_inside_solid_block_is_fg() {
    // A glyph row that is fully set across width 6, height 1 cell; at scale 1 the
    // center of a set cell returns fg (opaque).
    let rows = [0b111111u16, 0, 0, 0, 0, 0, 0, 0]; // CHAR_H=8 example; row 0 fully set
    let c = font_raster::glyph_pixel_argb(&rows, 6, 8, 1, 0, 0, 0x00FFFFFF, 0x00000000);
    assert_eq!(c, Some(0xFFFFFFFF), "set pixel at (0,0) scale1 => opaque fg");
    // A pixel far outside the glyph with no neighbors => None (untouched).
    let c2 = font_raster::glyph_pixel_argb(&rows, 6, 8, 1, 20, 20, 0x00FFFFFF, 0x00000000);
    assert_eq!(c2, None);
}
```

(Adjust the `rows` literal / expected fg encoding to match the real `CHAR_H` and bit order once the glyph layout is confirmed from `font.rs` — the implementer pins these to the actual `glyph.rows` semantics. The two assertions are: a definitely-set pixel returns `Some(opaque fg)`; a definitely-empty far pixel returns `None`.)

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test-host --test kernel_unit_tests font_raster 2>&1 | tail -15`
Expected: compile error (module/functions missing).

- [ ] **Step 3: Create `src/kernel/font_raster.rs`.** Move `blend_color` and the `SRGB_TO_LINEAR`/`LINEAR_TO_SRGB` tables here **verbatim** from `font.rs` (make them `pub`/module-private as needed). Add `glyph_pixel_argb` by extracting the body of the current `draw_char_scaled` (`src/kernel/font.rs`, the `scale == 1` block and the `scale > 1` block) **verbatim**, with these transformations:
  - It takes the glyph bitmap as `rows: &[u16]` + `gw` + `char_h` instead of closing over `glyph`; the `is_fg(r, c)` closure becomes a local fn over `rows`/`gw`/`char_h`.
  - It computes for ONE output-relative pixel `(ox, oy)` (the loops over `sx/sy` move to the caller): given `(ox, oy)`, run the same neighbor/bilinear math the old loop ran for that pixel.
  - Where the old code did `vga::set_pixel(.., fg)` (a fully-set pixel) → `return Some(0xFF00_0000 | (fg & 0x00FF_FFFF))`.
  - Where it did `vga::set_pixel(.., blend_color(fg, bg_sample, alpha))` → `return Some(blend_color(fg, bg_sample, alpha))` using the passed `bg_sample`.
  - Where it `continue`d (no coverage) → `return None`.
  - Use `char_h` for the `CHAR_H` references.

```rust
//! Pure glyph rasterization math (host-testable, no vga/alloc deps).
//! `blend_color` + the sRGB tables + `glyph_pixel_argb` are moved/extracted
//! VERBATIM from font.rs so output is byte-identical. See
//! docs/superpowers/specs/2026-06-21-gui-render-optimization-design.md
#![allow(dead_code)]

// (SRGB_TO_LINEAR / LINEAR_TO_SRGB tables moved verbatim from font.rs)

pub fn blend_color(fg: u32, bg: u32, alpha: u32) -> u32 {
    // ... verbatim from font.rs ...
}

/// Color to write at glyph-output-relative (ox, oy), or None to skip.
/// `rows`/`gw`/`char_h` describe the glyph bitmap; `bg_sample` is the dest color
/// AA blends over. Encapsulates the exact scale==1 and scale>1 logic.
pub fn glyph_pixel_argb(
    rows: &[u16], gw: usize, char_h: usize, scale: usize,
    ox: isize, oy: isize, fg: u32, bg_sample: u32,
) -> Option<u32> {
    let scale = if scale == 0 { 1 } else { scale };
    let is_fg = |r: isize, c: isize| -> bool {
        if r < 0 || r >= char_h as isize || c < 0 || c >= gw as isize { return false; }
        rows[r as usize] & (1u16 << c as usize) != 0
    };
    if scale == 1 {
        // ... the scale==1 8-direction AA body, for cell (oy, ox), returning
        //     Some(color)/None instead of calling vga::set_pixel ...
    } else {
        // ... the scale>1 bilinear+sharpen body, for output pixel (ox, oy),
        //     returning Some(color)/None ...
    }
}
```

- [ ] **Step 4: Register the module.** In `src/kernel/mod.rs`, add `pub mod font_raster;` near `pub mod font;`.

- [ ] **Step 5: Rewire `font.rs` to use the extracted code (output-identical, still per-pixel).** In `font.rs`: delete the moved `blend_color` + tables (or re-export `use crate::kernel::font_raster::blend_color;`); rewrite `draw_char_scaled`'s two loops so each iteration calls `font_raster::glyph_pixel_argb(...)` and, on `Some(color)`, does `vga::set_pixel(px, py, color)` (the bg_sample is `bg.unwrap_or_else(|| vga::get_pixel(px, py))`). This keeps the per-pixel structure (perf unchanged) but routes the math through the tested pure fn — output identical. (Task 3 removes the per-pixel `set_pixel`/`get_pixel`.)

- [ ] **Step 6: Run tests to verify they pass + build**

Run: `cargo test-host --test kernel_unit_tests font_raster 2>&1 | tail -8` → `ok.`
Run: `cargo check 2>&1 | tail -3` → `Finished`.

- [ ] **Step 7: Format + commit**

```bash
cargo fmt -- src/kernel/font_raster.rs src/kernel/font.rs src/kernel/mod.rs
git add src/kernel/font_raster.rs src/kernel/font.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "refactor(font): extract pure glyph_pixel_argb + blend_color (host-tested)"
```

---

### Task 3: Single-borrow `draw_char_scaled` (the perf win)

**Files:**
- Modify: `src/drivers/vga.rs` (add `with_pixels_mut` lend + `mark_dirty_rect` pub helper)
- Modify: `src/kernel/font.rs` (`draw_char_scaled` rasterizes through one borrow)

**Interfaces:**
- Consumes: `font_raster::glyph_pixel_argb` (Task 2).
- Produces (in `vga`):
  - `pub fn with_pixels_mut<R>(f: impl FnOnce(&mut [u32], usize, usize, usize) -> R) -> R` — enters `DISPLAYS.with_display_mut(active(), …)` once, calls `f(pixels, stride=mode_width, mode_w, mode_h)`; does NOT flush or mark dirty (leaf lend).
  - `pub fn mark_dirty_rect(y: usize, h: usize)` — pub wrapper over the private `mark_dirty_rows`.

- [ ] **Step 1: Add the `vga` helpers.** In `src/drivers/vga.rs`, add (near `set_pixel`):

```rust
/// Lend the active display's pixel buffer for a single batched draw: calls `f`
/// with `(pixels, stride, mode_w, mode_h)` inside one `with_display_mut`. Does
/// NOT flush or touch the dirty tracker — the caller marks dirty via
/// `mark_dirty_rect` and the frame is presented by `end_frame`. Leaf lend: `f`
/// must not call back into other `vga::` draw functions.
pub fn with_pixels_mut<R>(f: impl FnOnce(&mut [u32], usize, usize, usize) -> R) -> R {
    DISPLAYS.with_display_mut(active(), |state| {
        let stride = state.mode_width;
        let mode_w = state.mode_width;
        let mode_h = state.mode_height;
        f(state.pixels_mut(), stride, mode_w, mode_h)
    })
}

/// Mark rows `y .. y+h` dirty for the next present (pub wrapper over the internal
/// dirty-row tracker, for callers that draw via `with_pixels_mut`).
pub fn mark_dirty_rect(y: usize, h: usize) {
    mark_dirty_rows(y, h);
}
```

- [ ] **Step 2: Verify it builds**

Run: `cargo check 2>&1 | tail -3` → `Finished`.

- [ ] **Step 3: Rewrite `draw_char_scaled` to one borrow.** In `src/kernel/font.rs`, replace the per-pixel `set_pixel`/`get_pixel` loops with a single `vga::with_pixels_mut` borrow that iterates the same output-pixel ranges, reads `bg_sample` directly from the buffer (`pixels[py*stride + px]`) when `bg` is `None`, computes the color via `font_raster::glyph_pixel_argb`, and writes it directly into `pixels[..]`; bounds-check `px < mode_w && py < mode_h` per pixel (a comparison, not a closure). Track the min/max touched rows and call `vga::mark_dirty_rect(y_min, y_max - y_min)` once at the end (outside the borrow, or inside via the returned bbox):

```rust
pub fn draw_char_scaled(x: usize, y: usize, ch: char, fg: u32, bg: Option<u32>, scale: usize) {
    let glyph = glyph_for_char(ch);
    let gw = glyph.width;
    let scale = if scale == 0 { 1 } else { scale };
    // Output-pixel extent (same ranges the old loops covered, incl. the -1/-scale
    // AA border). Compute (ox,oy) ranges; for each, the buffer (px,py) = (x+ox, y+oy).
    let (y0, y1) = /* the oy range used by the scale==1 / scale>1 loop */;
    let (x0, x1) = /* the ox range */;
    let dirty = vga::with_pixels_mut(|pixels, stride, mode_w, mode_h| {
        let mut ymin = usize::MAX;
        let mut ymax = 0usize;
        let mut oy = y0;
        while oy <= y1 {
            let py_i = y as isize + oy;
            let mut ox = x0;
            while ox <= x1 {
                let px_i = x as isize + ox;
                if px_i >= 0 && py_i >= 0 {
                    let px = px_i as usize;
                    let py = py_i as usize;
                    if px < mode_w && py < mode_h {
                        let idx = py * stride + px;
                        let bg_sample = bg.unwrap_or(pixels[idx]);
                        if let Some(c) = font_raster::glyph_pixel_argb(
                            &glyph.rows, gw, CHAR_H, scale, ox, oy, fg, bg_sample,
                        ) {
                            pixels[idx] = c;
                            if py < ymin { ymin = py; }
                            if py > ymax { ymax = py; }
                        }
                    }
                }
                ox += 1;
            }
            oy += 1;
        }
        if ymin <= ymax { Some((ymin, ymax - ymin + 1)) } else { None }
    });
    if let Some((y0d, hd)) = dirty {
        vga::mark_dirty_rect(y0d, hd);
    }
}
```

(The implementer fills `(y0,y1)`/`(x0,x1)` from the exact loop bounds in the pre-Task-2 code: scale==1 used `-1..=CHAR_H` rows and `-1..=gw` cols; scale>1 used `-(scale)..ih+scale` and `-(scale)..iw+scale`. `glyph.rows` must be `&[u16]`-coercible; pass `&glyph.rows`.)

- [ ] **Step 4: Verify builds + host tests**

Run: `cargo check 2>&1 | tail -3` → `Finished`.
Run: `cargo check --no-default-features --features board-orangepi-5b 2>&1 | tail -3` → `Finished`.
Run: `cargo test-host --test kernel_unit_tests 2>&1 | tail -3` → `ok.` (the Task-2 `font_raster` tests still pass — they pin the math that this task reuses unchanged).

- [ ] **Step 5: Format + commit**

```bash
cargo fmt -- src/drivers/vga.rs src/kernel/font.rs
git add src/drivers/vga.rs src/kernel/font.rs
git commit -m "perf(font): single-borrow draw_char_scaled (one with_pixels_mut, dirty once)"
```

---

## On-silicon verification (manual — by the user, after Task 3)

`make image-orangepi-5b`, flash, boot. `gui widgets` must render **identically** (same fonts/AA/colors — any visual change is a bug, since the math is unchanged) and text/widget redraw should be **noticeably faster** (no per-pixel `with_display_mut` re-entry).

## Self-Review (plan author)

- **Spec coverage:** §1 draw_char_scaled single-borrow → Tasks 2 (extract math) + 3 (restructure); §3 invalidate_data_cache_range → Task 1; §2 div255 → intentionally NOT implemented per the spec's REVISION 2 (verified no-op).
- **Placeholder scan:** Task 1 is fully concrete. Tasks 2–3 specify the extraction as "move/extract verbatim from the named existing functions" with the exact transformation rules + signatures + tests shown — appropriate for a verbatim-extraction refactor (re-transcribing the ~80-line AA body risks introducing the very visual diff we must avoid; the implementer moves the real lines). The `(y0,y1)/(x0,x1)` ranges are given by reference to the exact pre-refactor loop bounds.
- **Type consistency:** `glyph_pixel_argb(rows:&[u16], gw, char_h, scale, ox:isize, oy:isize, fg, bg_sample) -> Option<u32>` and `vga::with_pixels_mut`/`mark_dirty_rect` are consistent across Tasks 2/3 and the tests. `blend_color` lives in `font_raster` after Task 2; `font.rs` re-exports or qualifies it.
- **Output-preserving:** the AA/blend math is moved verbatim (Task 2, golden-tested); Task 3 only changes borrow structure + bg-sample source + dirty-marking frequency, not the per-pixel color.
