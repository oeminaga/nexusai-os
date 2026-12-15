# GUI Render Hot-Path Optimization — Design

**Date:** 2026-06-21 (rev 2 — retargeted text opt; div255 DROPPED as a verified no-op)
**Status:** Approved (design); rev 2

> **REVISION 2 (verified, not guessed):** `div255` (§2 below) is **DROPPED**.
> `[profile.dev] opt-level = 2` and release builds with LTO, so LLVM already
> strength-reduces constant `/255` to a multiply+shift — a hand-written `div255`
> is identical machine code (zero speedup) and only adds the risk of a visual
> bug. The real optimization is **two items**: (1) the `draw_char_scaled`
> single-borrow rasterization (§1 — the genuine GUI-text win) and (3)
> `invalidate_data_cache_range` (§3 — minor Mali cleanup). Ignore §2 and the
> div255 mentions in Components/Data-flow/Testing; the implementation plan is
> authoritative.
**Target:** CPU-side software rendering (all targets); benefits the RK3588 GUI most
**Relates to:** [[gui_pageflip_scanout_2026_06_20]] (page-flip fixed the per-frame
*present* cost; this fixes the per-frame *draw* cost) and the Mali tech-debt in
[[mali_gpu_clear_scanout_2026_06_21]] (the `invalidate_data_cache_range` fold-in).

## Goal

Speed up the CPU software rendering the page-flip did not touch — the per-frame
*drawing* — with **output-preserving** optimizations (zero visual change, pure
speed). Hot paths were found by reading the code (per "never guess").

## Hot paths (grounded in the code) — REVISED

- **GUI text** (`_gui.draw_text` → `font::draw_str_scaled` → **`font::draw_char_scaled`**,
  the real widgets text path): the dominant cost is **per-pixel `vga::set_pixel`
  and `vga::get_pixel`** — each call re-enters `DISPLAYS.with_display_mut/ref`
  (closure + id clamp + `ensure_display_pixels` atomic load + bounds check) and
  `set_pixel` runs **`mark_dirty_rows` per pixel**. A scale-2/3 glyph emits
  hundreds of these per glyph, thousands per word. This per-pixel re-entry
  overhead dwarfs the arithmetic.
- **AA blend** (`font::blend_color` — used per AA pixel in `draw_char_scaled`):
  3 integer `/255` divides per pixel, on **linear-space** operands up to
  `4095×255 = 1_044_225`. (Secondary to the re-entry overhead, but cheap to fix.)
  The `vga::blend_over`/`blend_pixel_coverage`/`fill_pixels_rect_argb` divides
  (operands ≤ `65025`) are the other blend sites.
- **Already optimized — DO NOT touch:** `clear`/`fill_rect` (`slice::fill`,
  vectorized); `fill_gradient_v` (incremental per-row fixed-point);
  `fill_rounded_rect_pixels` (span-fills interior/edges; only corner arcs
  per-pixel). `draw_str_scaled` already avoids a `Vec` for ASCII.
- **Mali tech-debt:** device-written buffers (Mali clear RT, CSF iface page) use
  `flush_data_cache_range` (DC CIVAC); the clean half is wasted — no
  invalidate-only primitive exists.

## What changed from the first draft

The first draft targeted `font::for_each_text_pixel` (heap `Vec` per call +
per-pixel closure) and proposed `for_each_text_span`. A deeper read showed the
**GUI widgets** text path is `draw_char_scaled`, which does NOT use
`for_each_text_pixel` and already avoids the `Vec`. So the text optimization is
retargeted at `draw_char_scaled`'s per-pixel re-entry overhead. `for_each_text_pixel`
(used only by boot/wm splash text) is left alone (deferred — not the animation
complaint).

## Architecture

Three contained, output-preserving optimizations.

### 1. `draw_char_scaled` single-borrow rasterization (the primary GUI text win)

Restructure `font::draw_char_scaled` so the whole glyph is rasterized inside
**one** pixel-buffer borrow instead of per-pixel `vga::set_pixel`/`get_pixel`:

- Add a `vga` entry that lends the active display's pixel buffer + geometry for a
  closure: `vga::with_pixels_mut(|pixels: &mut [u32], stride, mode_w, mode_h| …)`
  (one `with_display_mut`; does NOT flush or touch the dirty tracker). And a way
  to mark a dirty rect once: reuse `mark_dirty_rows` via a `vga` helper or fold the
  dirty-marking into the lend.
- Rewrite `draw_char_scaled` to compute each output pixel's color (the existing
  scale==1 8-direction AA and the scale>1 bilinear+sharpen logic are kept
  **verbatim** so output is identical) and write it directly into `pixels[py*stride+px]`
  — reading the bg sample directly from `pixels[..]` when `bg` is `None`, instead
  of `vga::get_pixel`. Bounds checks are done once against `mode_w/mode_h` per
  pixel (a comparison, not a closure entry).
- Mark the glyph's bounding rows dirty **once** at the end (not per pixel).
- Net: per glyph, one closure entry + one dirty-mark, vs hundreds today. Output
  is byte-identical (same AA math, same blend).

### 2. Fast `/255` blend (bit-exact)

Add a pure `div255` helper, **host-verified bit-exact** vs the current
`(v + 127) / 255` (round-to-nearest) over each call site's full operand range —
two forms because the ranges differ:
- `blend_over`/`blend_pixel_coverage`/`fill_pixels_rect_argb`: operands ≤ `65025`
  → `(v + 128 + ((v + 128) >> 8)) >> 8` (exact for `v ≤ 65535`).
- `blend_color` (linear-space): operands ≤ `1_044_225` → an exact wider form,
  e.g. the reciprocal multiply `((v as u64 * 0x8081) >> 23) as u32` (exact `v/255`
  for `v` ≤ ~16.7M; round-to-nearest variant `(((v as u64) * 0x8081 + (0x8081/2))
  >> 23)` — the implementation picks whichever form the exactness test confirms
  matches `(v + 127)/255` over `0..=1_044_225`).
Both are bit-exact → zero visual change.

### 3. `invalidate_data_cache_range` (`arch/aarch64.rs`)

Add `pub fn invalidate_data_cache_range(start, end)` — a `dc ivac` loop mirroring
`clean_data_cache_range` (CTR_EL0 line size, align start down, `dsb sy`). Use it in
`mali::graphics::clear_to_color` (RT readback) and `csf::wait_idle` (iface read) in
place of CIVAC, where the buffer is device-written and the CPU has no dirty data.

## Components / files

- `src/arch/aarch64.rs` — `invalidate_data_cache_range`.
- `src/drivers/vga.rs` — `with_pixels_mut` lend helper (one borrow, no flush);
  `div255` helper; `blend_over`/`blend_pixel_coverage`/`fill_pixels_rect_argb`
  use `div255`.
- `src/kernel/font.rs` — `draw_char_scaled` rewritten on `with_pixels_mut`
  (direct buffer writes, dirty-once); `blend_color` uses `div255`.
- `src/drivers/mali/{graphics.rs,csf.rs}` — CIVAC→IVAC on device-written reads.
- `tests/kernel_unit_tests.rs` — host tests (below).

## Data flow

GUI text → `draw_str_scaled` → `draw_char_scaled` → one `vga::with_pixels_mut`
borrow → direct per-pixel AA/blend into `pixels[]` (via `blend_color`→`div255`),
dirty-marked once. Other blends → `blend_over`/coverage/argb → `div255`. Mali RT /
CSF iface readback → `invalidate_data_cache_range`.

## Error handling / correctness

Output-preserving: `draw_char_scaled` keeps the exact AA/blend math, only changing
*where* it reads bg and *how often* it borrows — same pixels written; `div255` is
bit-exact (test-enforced); the only behavior-sensitive change is
`invalidate_data_cache_range` (DC IVAC discards the CPU line — used only on
device-written buffers the CPU hasn't dirtied: the GPU RT, the firmware iface page).
`with_pixels_mut` must not flush or recurse into other `with_display_mut` callers
(it is a leaf lend).

## Testing

- **Host (`cargo test-host`):**
  - `div255` bit-exact vs `(v + 127)/255` over `0..=65025` (narrow form) and
    `0..=1_044_225` (wide form).
  - `draw_char_scaled` equivalence: rasterize a sample char at scale 1, 2, 3 via a
    host-side harness that captures writes into a `Vec<u32>` buffer, and assert the
    resulting buffer is **identical** to the pre-refactor per-pixel reference
    (extract the AA logic into a pure `glyph_pixel_color(...)` the test can call, so
    the test pins byte-for-byte output). (If full host-mounting of `font.rs` is
    impractical, test the extracted pure `glyph_pixel_color`/`blend_color`+`div255`
    paths and rely on the on-silicon visual check for the buffer wiring.)
  - `invalidate_data_cache_range` line-range math mirrors the `clean_data_cache_range`
    test (start aligned down, end coverage), if such a test exists.
- **On-silicon (Orange Pi 5B):** `gui widgets` renders **identically** (no visual
  change) and text/widget redraw is noticeably faster.

## Out of scope (deferred)

- `for_each_text_pixel` / boot-splash text optimization (not the animation complaint).
- Damage-tracked / partial redraw (defeated by the Python full-frame model).
- Glyph caching / NEON SIMD.
- `fill_gradient_v`, rounded-rect interior (already optimal).
