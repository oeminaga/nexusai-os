# HDMI-RX → RGA → Display Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans (inline) or subagent-driven-development. Steps use `- [ ]` checkboxes.

**Goal:** Capture an HDMI input frame, scale/convert it via RGA, and show it on the panel — the first external video source through the pipeline (full-RK3588 boards; built now, BOOT-UNVERIFIED on the RK3588S/5B which has no HDMI-in).

**Architecture:** Reuse the existing `hdmi_rx_rk3588.rs` driver (capture ARGB8888 into a DMA buffer) + a small RGA source-format extension (`build_blit_regs_fmt`/`convert_blit`) to scale+convert the capture into the framebuffer. New `video_source.rs` glue + a `video hdmi` CLI verb. All behind the `hdmi-rx` feature (5B builds unchanged).

**Tech Stack:** Rust `no_std`; host tests on `aarch64-apple-darwin`. RGA src ARGB8888 = `0x10` (ABGR8888|RB_SWAP), dst XRGB8888 = `0x11` (per the verified CSC dst). Both parameterized (R-HDMI-1: exact pairing tuned on a full-RK3588 board).

**Spec:** `docs/superpowers/specs/2026-06-16-hdmi-rx-to-display-design.md`.

**Standing process:** main only; targeted `git commit --only`; `rustfmt --edition 2021` pre-commit; do NOT push. **Verification note:** the 5B can't boot-test this (no HDMI-in). Host-test the RGA math; mark the capture→display path BOOT-UNVERIFIED. To compile-check this feature, use a full-RK3588 board feature (it pulls `hdmi-rx` + `display-native-rk3588` + `camera-rk3588`):
```
cargo check --no-default-features --features "board-orangepi-5-plus,single_core" 2>&1 | tail -3
cargo check --no-default-features 2>&1 | tail -1   # default stays green
cargo test-host rga 2>&1 | tail -3
```

**hdmi_rx API (existing):** `HdmiRx::new()` (defaults Argb8888); `set_pixel_format(HdmiRxPixelFormat::Argb8888)`; `init() -> Result<HdmiInputFormat{width:u16,height:u16,..}, HdmiRxError>`; `set_capture_buffer(buf_phys: usize)`; `capture_frame() -> Result<(),HdmiRxError>`; `is_connected() -> bool`; `format() -> HdmiInputFormat`.

---

## File structure

| File | Change | Responsibility |
|------|--------|----------------|
| `src/drivers/rga_rk3588.rs` | modify | `build_blit_regs_fmt(src_format, dst_format, ...)` (pure, host-tested); `build_blit_regs` delegates (src==dst==XBGR8888); `convert_blit(...)` dispatcher (arbitrary src/dst format); export `convert_blit` |
| `src/drivers/video_source.rs` | create | `hdmi_rx_show_frame() -> bool` (capture one frame → `convert_blit` → FB) |
| `src/drivers/mod.rs` | modify | `#[cfg(feature="hdmi-rx")] pub mod video_source;` |
| `src/kernel/cli.rs` | modify | `video hdmi` verb (gated) → `video_source::hdmi_rx_show_frame()` |
| `tests/kernel_unit_tests.rs` | modify | host test for `build_blit_regs_fmt` |

---

## Task 1: RGA source-format extension (host-tested)

**Files:** `src/drivers/rga_rk3588.rs`, `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Refactor `build_blit_regs` to delegate to a format-parameterized builder**

Replace the body of `build_blit_regs` (keep its signature) so it calls a new `build_blit_regs_fmt` with src==dst==XBGR8888 (current verbatim behavior unchanged), and add the new fn above it:
```rust
/// Like `build_blit_regs` but with explicit src/dst pixel formats (SRC_INFO /
/// DST_INFO base values). A converting/scaling blit: src_format != dst_format
/// applies RGA's channel/format conversion (e.g. ARGB capture -> XRGB display).
pub fn build_blit_regs_fmt(
    src_format: u32,
    dst_format: u32,
    src_phys: usize,
    src_stride: usize,
    src_w: u32,
    src_h: u32,
    dst_phys: usize,
    dst_stride: usize,
    dst_x: u32,
    dst_y: u32,
    dst_w: u32,
    dst_h: u32,
) -> RgaBlitRegs {
    let sw = (src_stride / 4) as u32;
    let dw = (dst_stride / 4) as u32;
    let (hscl, x_factor) = scale_axis(src_w, dst_w);
    let (vscl, y_factor) = scale_axis(src_h, dst_h);
    RgaBlitRegs {
        mode_ctrl: RGA2_MODE_BITBLT,
        src_info: src_format | (hscl << 14) | (vscl << 16),
        src_base: src_phys as u32,
        src_vir: (sw & 0x7FFF) | ((sw & 0x3FF) << 16),
        src_act: (src_h.saturating_sub(1) << 16) | src_w.saturating_sub(1),
        src_x_factor: x_factor,
        src_y_factor: y_factor,
        src_cb: 0,
        src_cr: 0,
        dst_info: dst_format,
        dst_base: (dst_phys + (dst_y as usize) * dst_stride + (dst_x as usize) * 4) as u32,
        dst_vir: dw & 0x7FFF,
        dst_act: (dst_h.saturating_sub(1) << 16) | dst_w.saturating_sub(1),
    }
}
```
Then make `build_blit_regs` delegate (replace its body):
```rust
pub fn build_blit_regs(
    src_phys: usize,
    src_stride: usize,
    src_w: u32,
    src_h: u32,
    dst_phys: usize,
    dst_stride: usize,
    dst_x: u32,
    dst_y: u32,
    dst_w: u32,
    dst_h: u32,
) -> RgaBlitRegs {
    build_blit_regs_fmt(
        RGA2_BLIT_INFO_XBGR8888,
        RGA2_BLIT_INFO_XBGR8888,
        src_phys, src_stride, src_w, src_h,
        dst_phys, dst_stride, dst_x, dst_y, dst_w, dst_h,
    )
}
```

- [ ] **Step 2: Add the host test**

In `tests/kernel_unit_tests.rs` after `test_rga_build_blit_regs`:
```rust
#[test]
fn test_rga_build_blit_regs_fmt_convert() {
    // ARGB8888 (0x10) src 320x240 -> XRGB8888 (0x11) dst at (0,0), downscale to 160x120.
    let r = driver_rga::build_blit_regs_fmt(
        0x10, 0x11, 0x100_0000, 320 * 4, 320, 240, 0x2000_0000, 3840 * 4, 0, 0, 160, 120,
    );
    assert_eq!(r.src_info & 0xFF, 0x10); // src format ARGB
    assert_eq!(r.dst_info, 0x11); // dst format XRGB
    assert_eq!(r.src_info >> 14 & 0x3, 1); // hscl = DOWN
    assert_eq!(r.src_act, (239 << 16) | 319);
    assert_eq!(r.dst_act, (119 << 16) | 159);
    // delegation: plain build_blit_regs stays verbatim XBGR
    let v = driver_rga::build_blit_regs(0x100_0000, 320 * 4, 320, 240, 0x2000_0000, 3840 * 4, 0, 0, 320, 240);
    assert_eq!(v.src_info & 0xFF, 0x1);
    assert_eq!(v.dst_info, 0x1);
}
```

- [ ] **Step 3: Add the `convert_blit` dispatcher (in `mod hw`, after `blit`)**
```rust
    /// Scale + format-convert blit: src (`src_format`, W×H, stride bytes) -> dst
    /// (`dst_format`, dst_w×dst_h) at (dst_x,dst_y). For e.g. an ARGB capture ->
    /// XRGB display. Returns true iff RGA2 handled it.
    #[allow(clippy::too_many_arguments)]
    pub fn convert_blit(
        src_format: u32,
        dst_format: u32,
        src_phys: usize,
        src_stride: usize,
        src_w: u32,
        src_h: u32,
        dst_phys: usize,
        dst_stride: usize,
        dst_x: u32,
        dst_y: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> bool {
        if !RGA_BLIT_ENABLED {
            return false;
        }
        if src_w < 2 || src_h < 2 || dst_w < 2 || dst_h < 2 || dst_w > RGA2_MAX_DIM || dst_h > RGA2_MAX_DIM {
            return false;
        }
        unsafe {
            let rga = &mut *core::ptr::addr_of_mut!(RGA2);
            if !rga.available() {
                return false;
            }
            let regs = build_blit_regs_fmt(
                src_format, dst_format, src_phys, src_stride, src_w, src_h, dst_phys, dst_stride, dst_x,
                dst_y, dst_w, dst_h,
            );
            crate::arch::aarch64::flush_data_cache_range(src_phys, src_phys + (src_h as usize) * src_stride);
            let drow0 = dst_phys + (dst_y as usize) * dst_stride;
            let dspan = (dst_h as usize) * dst_stride;
            crate::arch::aarch64::flush_data_cache_range(drow0, drow0 + dspan);
            match rga.blit(&regs) {
                Ok(()) => {
                    crate::arch::aarch64::flush_data_cache_range(drow0, drow0 + dspan);
                    true
                }
                Err(_) => false,
            }
        }
    }
```
And export it: change `pub use hw::{blit, fill_rect, init};` → `pub use hw::{blit, convert_blit, fill_rect, init};`

- [ ] **Step 4: Test + build-check + commit**
```
cargo test-host rga 2>&1 | grep -E 'test result|FAILED'
cargo check --no-default-features --features "board-orangepi-5-plus,single_core" 2>&1 | tail -3
cargo check --no-default-features 2>&1 | tail -1
rustfmt --edition 2021 src/drivers/rga_rk3588.rs tests/kernel_unit_tests.rs
git commit --only src/drivers/rga_rk3588.rs tests/kernel_unit_tests.rs \
  -m "feat(rga): convert_blit + build_blit_regs_fmt (scale+format-convert blit)"
```

---

## Task 2: `video_source.rs` — capture → RGA → display

**Files:** `src/drivers/video_source.rs` (create), `src/drivers/mod.rs`

- [ ] **Step 1: Create `src/drivers/video_source.rs`**
```rust
//! Video source glue: capture an HDMI-RX frame and present it via RGA on the
//! display. Full-RK3588 only (HDMI input). BOOT-UNVERIFIED on RK3588S/5B.
#![allow(dead_code)]

use crate::drivers::hdmi_rx_rk3588::{HdmiRx, HdmiRxPixelFormat};

/// RGA source format for an ARGB8888 capture (ABGR8888 | RB_SWAP). Tune on HW (R-HDMI-1).
const SRC_ARGB8888: u32 = 0x10;
/// RGA dest format for the XRGB framebuffer (matches the verified CSC dst).
const DST_XRGB8888: u32 = 0x11;

/// Capture one HDMI-RX frame and blit+scale it onto the active framebuffer.
/// Returns true on success. No-op (false) if no input is connected.
pub fn hdmi_rx_show_frame() -> bool {
    // Capture buffer: max 1920x1080 ARGB = ~8 MB -> 2025 pages. Use a fixed pool.
    const CAP_W: usize = 1920;
    const CAP_H: usize = 1080;
    let pages = (CAP_W * CAP_H * 4 + 4095) / 4096;
    let cap_phys = match crate::kernel::frame_allocator::global().alloc_frames(pages) {
        Some(p) => p,
        None => return false,
    };

    let mut rx = HdmiRx::new();
    rx.set_pixel_format(HdmiRxPixelFormat::Argb8888);
    let fmt = match rx.init() {
        Ok(f) => f,
        Err(_) => return false,
    };
    if !rx.is_connected() {
        return false;
    }
    let (sw, sh) = (fmt.width as u32, fmt.height as u32);
    if sw < 2 || sh < 2 || sw as usize > CAP_W || sh as usize > CAP_H {
        return false;
    }
    rx.set_capture_buffer(cap_phys);
    if rx.capture_frame().is_err() {
        return false;
    }

    crate::drivers::vga::with_active_handoff(|fb_base, fb_stride, disp_w, disp_h| {
        crate::drivers::rga_rk3588::convert_blit(
            SRC_ARGB8888,
            DST_XRGB8888,
            cap_phys,
            (sw as usize) * 4, // ARGB capture stride
            sw,
            sh,
            fb_base,
            fb_stride,
            0,
            0,
            disp_w,
            disp_h,
        )
    })
    .unwrap_or(false)
}
```
(NOTE: `vga::with_active_handoff(|base, stride, w, h| ...)` is a small accessor added in Step 2 to expose the handoff FB to non-vga modules; if an equivalent already exists, use it.)

- [ ] **Step 2: Add the `vga` handoff accessor (if absent)**

In `src/drivers/vga.rs`, add (near `rga_blit_selftest`):
```rust
/// Run `f(fb_base, fb_stride_bytes, width, height)` with the active direct-handoff
/// framebuffer, if one is active. Returns `f`'s result, or None if no handoff FB.
#[cfg(feature = "hdmi-rx")]
pub fn with_active_handoff<R>(f: impl FnOnce(usize, usize, u32, u32) -> R) -> Option<R> {
    DISPLAYS.with_display_ref(active(), |state| {
        if use_direct_handoff_fb(state) {
            let fb = state.handoff.unwrap();
            Some(f(fb.base, fb.stride, state.mode_width as u32, state.mode_height as u32))
        } else {
            None
        }
    })
}
```

- [ ] **Step 3: Register the module**

In `src/drivers/mod.rs`:
```rust
#[cfg(feature = "hdmi-rx")]
pub mod video_source;
```

- [ ] **Step 4: Build-check + commit**
```
cargo check --no-default-features --features "board-orangepi-5-plus,single_core" 2>&1 | tail -3
cargo check --no-default-features 2>&1 | tail -1
rustfmt --edition 2021 src/drivers/video_source.rs src/drivers/vga.rs src/drivers/mod.rs
git commit --only src/drivers/video_source.rs src/drivers/vga.rs src/drivers/mod.rs \
  -m "feat(hdmi-rx): video_source capture -> RGA convert/scale -> display (5B-unverified)"
```

---

## Task 3: `video hdmi` CLI verb

**Files:** `src/kernel/cli.rs`

- [ ] **Step 1: Add the verb**

Find the CLI command dispatch (where verbs like `gui`/`free`/`virtio` are matched) and add, gated:
```rust
        #[cfg(feature = "hdmi-rx")]
        b"video hdmi" => {
            if crate::drivers::video_source::hdmi_rx_show_frame() {
                uart.write_line("video: HDMI-RX frame shown");
            } else {
                uart.write_line("video: no HDMI input / capture failed");
            }
        }
```
(Match the file's existing command-dispatch style — `b"..."` arm + `uart.write_line`. If the CLI uses a different handler signature, adapt to it.)

- [ ] **Step 2: Build-check + commit**
```
cargo check --no-default-features --features "board-orangepi-5-plus,single_core" 2>&1 | tail -3
cargo check --no-default-features 2>&1 | tail -1
rustfmt --edition 2021 src/kernel/cli.rs
git commit --only src/kernel/cli.rs \
  -m "feat(hdmi-rx): 'video hdmi' CLI verb (capture+show one frame)"
```

---

## Task 4: Verification status

- [ ] **Step 1: Confirm builds**

Default (feature off) byte-identical; `board-orangepi-5-plus` compiles with the HDMI-RX path. Host `build_blit_regs_fmt` test passes.

- [ ] **Step 2: Record BOOT-UNVERIFIED**

Update memory `graphics_video_accel_roadmap_2026_06_15.md`: HDMI-RX → RGA → display path BUILT, host-tested RGA math, **BOOT-UNVERIFIED** (needs a full-RK3588 board: Orange Pi 5/5 Plus/5 Ultra with an HDMI source). On that board: `video hdmi`, confirm the captured image appears scaled on the panel; resolve **R-HDMI-1** (the `SRC_ARGB8888`/`DST_XRGB8888` pairing) if colors are off.

---

## Risks
- **R-HDMI-1** — ARGB byte order / src-dst format pairing: empirical, parameterized (`SRC_ARGB8888=0x10`, `DST_XRGB8888=0x11` are the documented starting values).
- **R-HDMI-2** — the `hdmi_rx` driver is not confirmed silicon-tested; first real-board bring-up may need PHY/timing debugging.
- **5B** — cannot verify any of this (no HDMI-in); all marked BOOT-UNVERIFIED.
- **`frame_allocator::global()`** — confirm the accessor name when implementing (Task 2 Step 1); if the API differs, use the project's contiguous-pages allocator entry point.
