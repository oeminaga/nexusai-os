# RGA2 Blit → Display (P1 first slice) — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** RGA2 hardware-copies a CPU-authored RGB color-bar buffer 1:1 into a framebuffer window, proving the BITBLT path + buffer + coherency + color on real silicon.

**Architecture:** Extend `src/drivers/rga_rk3588.rs` with a pure host-tested `build_blit_regs` + a gated `blit()` (register/slave-mode BITBLT, internal MMU off = physical addrs). A `static` identity-mapped source buffer (`<4 GiB`) holds the bars; `vga::rga_blit_selftest()` fills + blits it; `main.rs` calls it late (after the boot splash) so the bars persist on the panel. Matching src/dst descriptors ⇒ verbatim byte copy ⇒ correct colors by construction.

**Tech Stack:** Rust `no_std` (`aarch64-unknown-none`); host tests on `aarch64-apple-darwin` via `cargo test-host`. RGA2 @ `0xFDB80000`, BITBLT mode, registers verified vs RK3288 TRM ch28 + mainline `rga-hw.h/.c`.

**Spec:** `docs/superpowers/specs/2026-06-15-rga2-blit-display-design.md`.

**Standing process:** work on `main`, no branches; targeted `git commit --only <file>...`; `rustfmt --edition 2021 <file>` before commit; pre-commit hook runs `cargo check --no-default-features` + `cargo fmt --check`; do NOT push. Build the feature-on image by temporarily appending `,rga-2d` to the `kernel-bin BOARD_FEATURE=` line in the `image-orangepi-5b` recipe (`Makefile` ~line 4387), `make image-orangepi-5b`, then revert that line. Flash: `make flash-skeleton SKEL_IMG=.state/rk3588-boot/nexusai-5b.img SKEL_DISK=/dev/rdisk28` (the **user boots/UART-monitors**). Card check: `diskutil list /dev/disk28`.

**Per-task build check:**
```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rga-2d" 2>&1 | tail -3
cargo check --no-default-features 2>&1 | tail -1   # default (feature off) stays green
```

---

## File structure

| File | Change | Responsibility |
|------|--------|----------------|
| `src/drivers/rga_rk3588.rs` | modify | `RgaBlitRegs` + `build_blit_regs` (pure); SRC offsets + `Rga2::blit` + dispatcher `blit()` + `RGA_BLIT_ENABLED` (gated); export `blit` |
| `src/drivers/vga.rs` | modify | `rga_blit_selftest()` (static color-bar buffer, fill, clean, blit) |
| `src/main.rs` | modify | drop the early fill selftest call; add the late blit selftest (after splash) |
| `tests/kernel_unit_tests.rs` | modify | host test for `build_blit_regs` |

---

## Task 1: Pure `build_blit_regs` + host test (TDD)

**Files:**
- Modify: `src/drivers/rga_rk3588.rs` (add after `build_fill_regs`/`should_offload`, before the `#[cfg(target_os="none")]` hw section)
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Add the pure blit register math**

In `src/drivers/rga_rk3588.rs`, immediately after the `should_offload` fn (before the `// ---- Hardware path ----` comment), add:
```rust
/// The mode + source + destination registers for one 1:1 opaque BITBLT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RgaBlitRegs {
    pub mode_ctrl: u32,
    pub src_info: u32,
    pub src_base: u32,
    pub src_vir: u32,
    pub src_act: u32,
    pub dst_info: u32,
    pub dst_base: u32,
    pub dst_vir: u32,
    pub dst_act: u32,
}

/// MODE_CTRL for BITBLT (render=BITBLT(0), bitblt=SRC_TO_DST(0), gradient_sat bit6).
pub const RGA2_MODE_BITBLT: u32 = 0x40;
/// SRC_INFO/DST_INFO for a 32-bit XBGR8888 surface, no swap/scale/csc.
/// Using the SAME value for src and dst makes the blit a verbatim byte copy
/// (decode==encode), so colors are preserved regardless of the absolute mapping.
pub const RGA2_BLIT_INFO_XBGR8888: u32 = 0x1;

/// Build the registers for a 1:1 opaque BITBLT of a `w`x`h` 32bpp image from
/// `src_phys` (origin 0,0, row stride `src_stride` bytes) to `dst_phys` at
/// `(dst_x,dst_y)` (row stride `dst_stride` bytes). Callers guarantee
/// 2 <= w,h <= 4096 and both buffers < 4 GiB physical.
pub fn build_blit_regs(
    src_phys: usize,
    src_stride: usize,
    dst_phys: usize,
    dst_stride: usize,
    dst_x: u32,
    dst_y: u32,
    w: u32,
    h: u32,
) -> RgaBlitRegs {
    let sw = (src_stride / 4) as u32; // src pitch in words
    let dw = (dst_stride / 4) as u32; // dst pitch in words
    let act = (h.saturating_sub(1) << 16) | w.saturating_sub(1);
    RgaBlitRegs {
        mode_ctrl: RGA2_MODE_BITBLT,
        src_info: RGA2_BLIT_INFO_XBGR8888,
        src_base: src_phys as u32,
        // pitch in vir_width[0:14] (15-bit, holds 4K); mirror low-10 into [16:25]
        // (legacy vir_stride) as mainline does.
        src_vir: (sw & 0x7FFF) | ((sw & 0x3FF) << 16),
        src_act: act,
        dst_info: RGA2_BLIT_INFO_XBGR8888,
        dst_base: (dst_phys + (dst_y as usize) * dst_stride + (dst_x as usize) * 4) as u32,
        dst_vir: dw & 0x7FFF,
        dst_act: act,
    }
}
```

- [ ] **Step 2: Add the host test**

In `tests/kernel_unit_tests.rs`, after `test_rga_should_offload`, add:
```rust
#[test]
fn test_rga_build_blit_regs() {
    // src 256x128 (stride 1024) at 0x600000 -> dst FB (stride 15360) window (100,100), 1:1.
    let r = driver_rga::build_blit_regs(0x60_0000, 256 * 4, 0x2000_0000, 3840 * 4, 100, 100, 256, 128);
    assert_eq!(r.mode_ctrl, 0x40);
    assert_eq!(r.src_info, 0x1);
    assert_eq!(r.dst_info, 0x1);
    assert_eq!(r.src_base, 0x60_0000);
    assert_eq!(r.src_vir, 0x100 | (0x100 << 16)); // 0x0100_0100
    assert_eq!(r.src_act, (127 << 16) | 255); // 0x007F_00FF
    // 0x2000_0000 + 100*15360 + 100*4 = 0x2017_7190
    assert_eq!(r.dst_base, 0x2017_7190);
    assert_eq!(r.dst_vir, 3840); // 0xF00
    assert_eq!(r.dst_act, (127 << 16) | 255);
}
```

- [ ] **Step 3: Run the host tests**

Run: `cargo test-host rga 2>&1 | tail -8`
Expected: `test_rga_build_blit_regs ... ok` (and the existing `test_rga_*` still pass). If `dst_base` fails, recheck the byte math.

- [ ] **Step 4: Build-check + commit**

```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rga-2d" 2>&1 | tail -3
rustfmt --edition 2021 src/drivers/rga_rk3588.rs tests/kernel_unit_tests.rs
git commit --only src/drivers/rga_rk3588.rs tests/kernel_unit_tests.rs \
  -m "feat(rga): pure RGA2 BITBLT register math (build_blit_regs, host-tested)"
```

---

## Task 2: SRC offsets + `Rga2::blit` MMIO + dispatcher (gated)

**Files:**
- Modify: `src/drivers/rga_rk3588.rs` (the `#[cfg(target_os="none")] mod hw` block + the `pub use`)

- [ ] **Step 1: Export `blit` from the hw module**

Change the existing line:
```rust
pub use hw::{fill_rect, init};
```
to:
```rust
pub use hw::{blit, fill_rect, init};
```

- [ ] **Step 2: Add SRC register offsets + the blit-enable gate**

In `mod hw`, after the existing `const MMU_CTRL1: usize = 0x16c;` line, add:
```rust
    // BITBLT source-surface registers (mainline rga-hw.h).
    const SRC_INFO: usize = 0x104;
    const SRC_Y_RGB_BASE: usize = 0x108;
    const SRC_VIR_INFO: usize = 0x118;
    const SRC_ACT_INFO: usize = 0x11c;
    const SRC_X_FACTOR: usize = 0x120;
    const SRC_Y_FACTOR: usize = 0x124;
```
And after the existing `const RGA_FILL_ENABLED: bool = false;` block, add:
```rust
    /// Blit (BITBLT) is the verbatim-color path (matching src/dst descriptors),
    /// so it is enabled by default. Flip false if a HW issue appears.
    const RGA_BLIT_ENABLED: bool = true;
```

- [ ] **Step 3: Add `Rga2::blit`**

In `impl Rga2`, after the `fill` method, add:
```rust
        /// Submit one 1:1 opaque BITBLT (register/slave mode) and poll to done.
        pub unsafe fn blit(&self, regs: &RgaBlitRegs) -> Result<(), &'static str> {
            let mut n = POLL_CAP;
            while r(STATUS) & STATUS_BUSY != 0 {
                if n == 0 {
                    return Err("rga2: busy timeout");
                }
                n -= 1;
                core::hint::spin_loop();
            }
            w(MMU_CTRL0, 0); // physical addressing (src + dst channels)
            w(MMU_CTRL1, 0);
            w(MODE_CTRL, regs.mode_ctrl);
            w(SRC_INFO, regs.src_info);
            w(SRC_Y_RGB_BASE, regs.src_base);
            w(SRC_VIR_INFO, regs.src_vir);
            w(SRC_ACT_INFO, regs.src_act);
            w(SRC_X_FACTOR, 0); // no horizontal scale
            w(SRC_Y_FACTOR, 0); // no vertical scale
            w(DST_INFO, regs.dst_info);
            w(DST_BASE0, regs.dst_base);
            w(DST_VIR_INFO, regs.dst_vir);
            w(DST_ACT_INFO, regs.dst_act);
            w(ALPHA_CTRL0, 0);
            w(ALPHA_CTRL1, 0);
            w(INT, 0);
            w(SYS_CTRL, 0x00);
            w(SYS_CTRL, SYS_START);

            let mut n = POLL_CAP;
            while r(STATUS) & STATUS_BUSY != 0 {
                if n == 0 {
                    w(SYS_CTRL, SYS_RESET);
                    return Err("rga2: blit timeout");
                }
                n -= 1;
                core::hint::spin_loop();
            }
            Ok(())
        }
```

- [ ] **Step 4: Add the dispatcher `blit` fn**

In `mod hw`, after the existing `pub fn fill_rect(...)`, add:
```rust
    /// Try to BITBLT-copy a `w`x`h` 32bpp image from `src_phys` (origin 0,0,
    /// stride `src_stride` bytes) into `dst_phys` at `(dst_x,dst_y)` (stride
    /// `dst_stride` bytes). Returns true iff RGA2 handled it. Both buffers must
    /// be < 4 GiB physical; src and dst formats are identical (verbatim copy).
    pub fn blit(
        src_phys: usize,
        src_stride: usize,
        dst_phys: usize,
        dst_stride: usize,
        dst_x: u32,
        dst_y: u32,
        w: u32,
        h: u32,
    ) -> bool {
        if !RGA_BLIT_ENABLED {
            return false;
        }
        if w < 2 || h < 2 || w > RGA2_MAX_DIM || h > RGA2_MAX_DIM {
            return false;
        }
        unsafe {
            let rga = &mut *core::ptr::addr_of_mut!(RGA2);
            if !rga.available() {
                return false;
            }
            let regs = build_blit_regs(src_phys, src_stride, dst_phys, dst_stride, dst_x, dst_y, w, h);
            // Coherency: clean the SOURCE rows (CPU authored them) so RGA reads
            // current DRAM; clean+invalidate the dst window before, invalidate after.
            crate::arch::aarch64::flush_data_cache_range(src_phys, src_phys + (h as usize) * src_stride);
            let drow0 = dst_phys + (dst_y as usize) * dst_stride;
            let dspan = (h as usize) * dst_stride;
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

- [ ] **Step 5: Build-check + commit**

```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rga-2d" 2>&1 | tail -3
cargo check --no-default-features 2>&1 | tail -1
cargo test-host rga 2>&1 | tail -3
rustfmt --edition 2021 src/drivers/rga_rk3588.rs
git commit --only src/drivers/rga_rk3588.rs \
  -m "feat(rga): RGA2 BITBLT MMIO (Rga2::blit) + dispatcher + src coherency"
```

---

## Task 3: Color-bar `rga_blit_selftest` in `vga.rs`

**Files:**
- Modify: `src/drivers/vga.rs` (add next to `rga_selftest`, near `read_row_rgb888`)

- [ ] **Step 1: Add the selftest**

In `src/drivers/vga.rs`, immediately after the existing `#[cfg(feature = "rga-2d")] pub fn rga_selftest()` function, add:
```rust
/// Blit a CPU-authored RGB color-bar pattern into a framebuffer window via RGA2.
/// The source is a `static` (identity-mapped => phys == &, in the kernel image so
/// < 4 GiB). Matching src/dst format => verbatim copy => correct colors. Returns
/// true if RGA2 handled it. Used at boot to prove the blit path on-screen.
#[cfg(feature = "rga-2d")]
pub fn rga_blit_selftest() -> bool {
    const BW: usize = 256;
    const BH: usize = 128;
    static mut BLIT_SRC: [u32; BW * BH] = [0; BW * BH];
    // R, G, B, White, Black in 0xAARRGGBB (same convention as write_pixel/the FB).
    const BARS: [u32; 5] = [0xFFFF_0000, 0xFF00_FF00, 0xFF00_00FF, 0xFFFF_FFFF, 0xFF00_0000];

    unsafe {
        let base = core::ptr::addr_of_mut!(BLIT_SRC) as *mut u32;
        for y in 0..BH {
            for x in 0..BW {
                let bar = (x * BARS.len()) / BW;
                base.add(y * BW + x).write_volatile(BARS[bar]);
            }
        }
        let src_phys = base as usize;
        let src_stride = BW * 4;
        crate::arch::aarch64::flush_data_cache_range(src_phys, src_phys + BH * src_stride);

        DISPLAYS.with_display_ref(active(), |state| {
            if use_direct_handoff_fb(state) {
                let fb = state.handoff.unwrap();
                crate::drivers::rga_rk3588::blit(
                    src_phys,
                    src_stride,
                    fb.base,
                    fb.stride,
                    64,
                    64,
                    BW as u32,
                    BH as u32,
                )
            } else {
                false
            }
        })
    }
}
```

- [ ] **Step 2: Build-check + commit**

```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rga-2d" 2>&1 | tail -3
rustfmt --edition 2021 src/drivers/vga.rs
git commit --only src/drivers/vga.rs \
  -m "feat(rga): color-bar rga_blit_selftest (static src -> FB window via RGA2)"
```

---

## Task 4: Boot wiring in `main.rs`

**Files:**
- Modify: `src/main.rs` — the early `rga-2d` block (~line 1804) and a late call after the boot splash.

- [ ] **Step 1: Trim the early block to probe-only**

In `src/main.rs`, replace the existing early block:
```rust
    #[cfg(feature = "rga-2d")]
    {
        // Progressive bracketing so a bring-up hang (R1: PD_VDPU power / the first
        // RGA MMIO read) is pinpointed on the first boot rather than a second one:
        //   see only "probing..."        -> hung in power_on_pd_vdpu / STATUS read
        //   see "...probe done..." too   -> hung in the selftest fill
        //   see a final result line      -> bring-up survived; check the screen
        uart.write_line("rga2: probing PD_VDPU power + clocks...");
        drivers::rga_rk3588::init();
        uart.write_line("rga2: probe done; running selftest fill (magenta @64,64)...");
        let ok = drivers::vga::rga_selftest();
        uart.write_line(if ok {
            "rga2: selftest fill OK (RGA handled it)"
        } else {
            "rga2: selftest fell back to CPU (RGA unavailable/too small)"
        });
    }
```
with:
```rust
    #[cfg(feature = "rga-2d")]
    {
        // Bring up RGA2 (PD_VDPU power + clocks + probe). The visible blit selftest
        // runs LATE (after the boot splash) so it isn't overdrawn by the bg fill.
        uart.write_line("rga2: probing PD_VDPU power + clocks...");
        drivers::rga_rk3588::init();
        uart.write_line("rga2: 2D engine bring-up done");
    }
```

- [ ] **Step 2: Add the late blit selftest after the splash**

In `src/main.rs`, find the final boot step:
```rust
    boot_module_step(&mut uart, "nexusai: boot modules loaded", 100);
```
and insert immediately after it:
```rust
    #[cfg(feature = "rga-2d")]
    {
        // After the boot splash is drawn: blit color bars into a window so they
        // overlay the splash and persist on the panel for visual verification.
        let ok = drivers::vga::rga_blit_selftest();
        uart.write_line(if ok {
            "rga2: blit selftest OK (color bars @64,64) — verify colors on panel"
        } else {
            "rga2: blit selftest fell back (RGA unavailable)"
        });
    }
```
(If `uart` is not in scope at that exact line, match the surrounding `boot_module_step(&mut uart, ...)` usage — `uart` is the boot-path local.)

- [ ] **Step 3: Build-check + commit**

```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rga-2d" 2>&1 | tail -3
cargo check --no-default-features 2>&1 | tail -1
rustfmt --edition 2021 src/main.rs
git commit --only src/main.rs \
  -m "feat(rga): run color-bar blit selftest late at boot (after splash)"
```

---

## Task 5: Hardware validation (build → flash → user boots)

**Files:** none (temporary feature-on image build; `rga-2d` is NOT added to the board feature).

- [ ] **Step 1: Build the feature-on image**

Temporarily append `,rga-2d` to the `image-orangepi-5b` recipe's kernel-bin line (`Makefile`):
```
	  $(MAKE) kernel-bin BOARD_FEATURE=board-orangepi-5b,single_core,rga-2d
```
Then:
```
make image-orangepi-5b 2>&1 | tail -3
```
Expected: `image-orangepi-5b: .state/rk3588-boot/nexusai-5b.img`. **Revert the Makefile line** immediately after (do not commit it).

- [ ] **Step 2: Flash**

```
diskutil list /dev/disk28 2>&1 | head -3
make flash-skeleton SKEL_IMG=.state/rk3588-boot/nexusai-5b.img SKEL_DISK=/dev/rdisk28 2>&1 | tail -5
```

- [ ] **Step 3: User boots + reports**

Ask the user to boot the 5B and report:
1. UART: `rga2: 2D engine bring-up done` then (late) `rga2: blit selftest OK (color bars @64,64)`.
2. **The panel:** five vertical bars at top-left (~64,64): **Red, Green, Blue, White, Black**, in that order, correct colors.
   - Correct bars → ✅ blit path + verbatim color + buffer + coherency all proven. The RGA color question is resolved on the real path.
   - **Sheared/diagonal** bars → `SRC_VIR_INFO` pitch field (B2): the pitch must be in `vir_width[0:14]`; adjust and reflash.
   - **Wrong colors** (R/B swapped etc.) → src/dst descriptor mismatch (unexpected with matching `0x1`); recheck `src_info`/`dst_info`.
   - **No bars** but UART OK → `dst_base`/stride or coherency; recheck `fb.stride` units.
3. Boot still reaches `root@DigiCyst`.

- [ ] **Step 4: Record the outcome**

Update memory `graphics_video_accel_roadmap_2026_06_15.md`: blit path HW status + whether the verbatim-color property held (and thus whether RGA color is usable for the video pipeline). If correct, note that scale + CSC are the next P1 increments.

---

## Notes / carried risks

- **B1 (`<4 GiB` src):** the `static BLIT_SRC` lives in the kernel image (≈0x480000) — satisfied. Documented for future dynamic buffers.
- **B2 (`SRC_VIR_INFO` pitch):** pitch goes in `vir_width[0:14]` (15-bit, holds 4K); the 10-bit `vir_stride` is mirrored only as legacy. A wide-blit shear would point here.
- **B3 (selftest visibility):** the blit selftest MUST run after the boot splash (Task 4 Step 2) or the bg fill overdraws it — same trap the fill selftest hit.
- **`static mut BLIT_SRC`** is sound under `single_core`; `addr_of_mut!` raw-pointer writes avoid the `static_mut_refs` lint and any aliasing borrow.
- **Verbatim-copy invariant:** keep `src_info == dst_info`; if a later increment converts format/scale, that's where CSC/swap intentionally enter.
