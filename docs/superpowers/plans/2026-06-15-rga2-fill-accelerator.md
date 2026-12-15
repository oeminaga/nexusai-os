# RGA2 Hardware 2D Fill Accelerator — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Offload solid-color rectangle fills (boot bg, clears, `fill_rect`) from the CPU to the RK3588 RGA2 2D engine, behind feature `rga-2d` (default off), with a CPU fallback that can never brick boot.

**Architecture:** A new `src/drivers/rga_rk3588.rs` with a pure, host-testable register-math core (`build_fill_regs`, `should_offload`) and an MMIO probe/fill/dispatcher gated to `target_os = "none"`. Power/clock bring-up clones the proven `cru_rk3588::power_on_pd_vop` PMU pattern. `vga.rs` fill paths try RGA first and fall back to the existing CPU loop. RGA writes DRAM directly (VOP scans DRAM directly), so fills are coherent via a bar-range `flush_data_cache_range` and need no scanout flush.

**Tech Stack:** Rust `no_std` (`aarch64-unknown-none`), host tests on `aarch64-apple-darwin` via `cargo test-host` + `#[path]` module include. RK3588 RGA2 @ `0xFDB80000`, register/slave mode, internal MMU off = physical addressing.

**Spec:** `docs/superpowers/specs/2026-06-15-rga2-fill-accelerator-design.md` (P0 of `2026-06-15-video-pipeline-roadmap.md`).

**Standing process (this repo):** work on `main`, no branches; targeted commits with `git commit --only <file>...`; `rustfmt --edition 2021 <file>` before commit; pre-commit hook runs `cargo check --no-default-features` + `cargo fmt --check`; do NOT push unless asked. Build the board image with `make image-orangepi-5b`; flash with `make flash-skeleton SKEL_IMG=.state/rk3588-boot/nexusai-5b.img SKEL_DISK=/dev/rdisk28` (the **user boots/UART-monitors**; don't auto-capture). Card present check: `diskutil list /dev/disk28`.

**Per-task build check (board build with the feature):**
```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rga-2d" 2>&1 | tail -3
```
Expected: `Finished ...`. The default (`--no-default-features`, no `rga-2d`) build must also stay green (the module is feature-gated).

---

## File structure

| File | Responsibility | Change |
|------|----------------|--------|
| `Cargo.toml` | feature flags | add `rga-2d = []` |
| `src/drivers/rga_rk3588.rs` | RGA2 driver: pure register math (host-testable) + MMIO probe/fill + dispatcher | **create** |
| `src/drivers/mod.rs` | module registry | add feature-gated `pub mod rga_rk3588;` |
| `src/drivers/cru_rk3588.rs` | PMU/CRU helpers | add `power_on_pd_vdpu()`, `ungate_reset_rga2()` |
| `src/drivers/vga.rs` | framebuffer fills | RGA-first in `fill_rect` fast-path + `draw_boot_background_handoff`; add `rga_selftest()` |
| `src/main.rs` | boot sequence | call `rga_rk3588::init()` + `vga::rga_selftest()` after `vga::init()` |
| `tests/kernel_unit_tests.rs` | host unit tests | `#[path]`-include + tests for `build_fill_regs`/`should_offload` |

---

## Task 1: Feature flag + pure register-math core (TDD, host-tested)

**Files:**
- Modify: `Cargo.toml` (after `single_core = []`, line 91 area)
- Create: `src/drivers/rga_rk3588.rs`
- Modify: `src/drivers/mod.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Add the feature flag**

In `Cargo.toml`, in `[features]`, add a line near `single_core = []`:
```toml
rga-2d = []
```

- [ ] **Step 2: Create the module with the pure core (struct + constants + functions)**

Create `src/drivers/rga_rk3588.rs`:
```rust
//! RK3588 RGA2 hardware 2D solid-fill accelerator (P0 of the video roadmap).
//!
//! Pure register math (host-testable, no `crate::` refs) lives at the top and
//! compiles on every target. The MMIO probe/fill/dispatcher is gated to
//! `target_os = "none"` (the bare-metal kernel) so this file can be `#[path]`
//! -included by the host test harness (`aarch64-apple-darwin`).
//!
//! Engine: RGA2 @ 0xFDB80000, register/slave mode, internal per-channel MMU OFF
//! => raw 32-bit physical destination addressing (FB must be < 4 GiB). Fills are
//! RGA2-exclusive on RK3588 (RGA3 has no color-fill). See the design spec.
#![allow(dead_code)]

// ---- pure values used by both host tests and the kernel ----
/// MODE_CTRL render_mode = rectangle/color fill (solid).
pub const RGA2_MODE_FILL: u32 = 0x2;
/// DST_INFO for an XRGB8888 framebuffer (sw_dst_fmt=1 XBGR888, no swap).
/// VERIFY on hardware (risk R3): swap to 0x0 if R/B come out swapped.
pub const RGA2_DST_INFO_XRGB8888: u32 = 0x1;
/// Below this pixel area the per-op setup costs more than the CPU loop.
pub const RGA2_MIN_FILL_AREA: u32 = 64 * 64;
/// RGA2 max output dimension (per axis).
pub const RGA2_MAX_DIM: u32 = 4096;

/// The six destination/mode/color registers for one solid fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RgaFillRegs {
    pub mode_ctrl: u32,
    pub fg_color: u32,
    pub dst_info: u32,
    pub dst_base0: u32,
    pub dst_vir_info: u32,
    pub dst_act_info: u32,
}

/// Build the RGA2 fill registers for an already-clipped rect into a
/// physically-addressed XRGB8888 framebuffer. `stride_bytes` is the FB row
/// stride in BYTES. Callers guarantee w>=1, h>=1.
pub fn build_fill_regs(
    fb_phys: usize,
    stride_bytes: usize,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    xrgb: u32,
) -> RgaFillRegs {
    let dst_base0 = (fb_phys + (y as usize) * stride_bytes + (x as usize) * 4) as u32;
    RgaFillRegs {
        mode_ctrl: RGA2_MODE_FILL,
        fg_color: xrgb,
        dst_info: RGA2_DST_INFO_XRGB8888,
        dst_base0,
        dst_vir_info: (stride_bytes / 4) as u32,
        dst_act_info: (h.saturating_sub(1) << 16) | w.saturating_sub(1),
    }
}

/// Whether a fill of this size is worth offloading to RGA2 (size + bounds).
pub fn should_offload(w: u32, h: u32) -> bool {
    w >= 2
        && h >= 2
        && w <= RGA2_MAX_DIM
        && h <= RGA2_MAX_DIM
        && w.saturating_mul(h) >= RGA2_MIN_FILL_AREA
}
```

- [ ] **Step 3: Register the module (feature-gated)**

In `src/drivers/mod.rs`, near the other rk3588 drivers (e.g. after `pub mod cru_rk3588;`), add:
```rust
#[cfg(feature = "rga-2d")]
pub mod rga_rk3588;
```

- [ ] **Step 4: Write the failing host tests**

In `tests/kernel_unit_tests.rs`, add the include near the other `#[path]` modules (top of file, by `driver_vta_insn`):
```rust
#[allow(dead_code)]
#[path = "../src/drivers/rga_rk3588.rs"]
mod driver_rga;
```
Then add tests (anywhere in the file, e.g. end):
```rust
#[test]
fn test_rga_build_fill_regs_basic() {
    // FB at 0x2000_0000, 3840-wide XRGB8888 (stride 15360 B), rect (64,64,256,128).
    let r = driver_rga::build_fill_regs(0x2000_0000, 3840 * 4, 64, 64, 256, 128, 0xFFFF_00FF);
    assert_eq!(r.mode_ctrl, 0x2);
    assert_eq!(r.fg_color, 0xFFFF_00FF);
    assert_eq!(r.dst_info, 0x1);
    // 0x2000_0000 + 64*15360 + 64*4 = 0x200F_0100
    assert_eq!(r.dst_base0, 0x200F_0100);
    assert_eq!(r.dst_vir_info, 3840); // stride/4 in words
    assert_eq!(r.dst_act_info, (127 << 16) | 255); // (h-1,w-1)
}

#[test]
fn test_rga_should_offload() {
    assert!(driver_rga::should_offload(256, 128)); // big enough
    assert!(!driver_rga::should_offload(10, 10)); // area 100 < 4096
    assert!(!driver_rga::should_offload(5000, 10)); // w > 4096
    assert!(!driver_rga::should_offload(1, 1)); // degenerate
}
```

- [ ] **Step 5: Run the tests — expect FAIL until the module compiles, then PASS**

Run: `cargo test-host rga 2>&1 | tail -20`
Expected: the two `test_rga_*` tests **PASS** (the pure functions are already implemented in Step 2). If they fail, fix the math in `build_fill_regs`. (If the include fails to compile, ensure no `crate::` ref leaked into ungated code.)

- [ ] **Step 6: Build-check the board target + commit**

```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rga-2d" 2>&1 | tail -3
rustfmt --edition 2021 src/drivers/rga_rk3588.rs
git commit --only Cargo.toml src/drivers/rga_rk3588.rs src/drivers/mod.rs tests/kernel_unit_tests.rs \
  -m "feat(rga): rga-2d feature + pure RGA2 fill register math (host-tested)"
```

---

## Task 2: PD_VDPU power-on + RGA2 clock/reset bring-up (`cru_rk3588.rs`)

**Files:**
- Modify: `src/drivers/cru_rk3588.rs` (add two `pub fn` near `power_on_pd_vop`, ~line 475)

No host unit test (pure MMIO bring-up). Verification = board build-check now + the HW walking-skeleton in Task 6.

- [ ] **Step 1: Add `power_on_pd_vdpu()` and `ungate_reset_rga2()`**

Append to `src/drivers/cru_rk3588.rs` (after `power_on_pd_vop`'s closing brace):
```rust
/// Power up `PD_VDPU` (the video-decoder power island that contains RGA2) via the
/// PMU, mirroring `power_on_pd_vop`'s proven sequence. Returns `true` only when
/// the PMU status confirms the domain is up — callers MUST NOT touch RGA2 MMIO
/// (0xFDB80000) unless this returns true (an unpowered-domain access hangs AXI).
///
/// RISK R1: `RK3588_PD_VDPU = 21` (verify in include/dt-bindings/power/rk3588-power.h
/// and the petabyt power-domain table). `power_on_pd_vop` establishes that the PMU
/// bit == the PD enum index (PD_VOP=17 -> con[1] bit (17-16)=1, status bit 17).
pub fn power_on_pd_vdpu() -> bool {
    // Globals (idempotent; same as power_on_pd_vop): HW self-repair + auto-BIU.
    pmu_w(0x204, 0xffff_ffff);
    pmu_w(0x208, 0xffff_ffff);
    pmu_w(0x20c, 0xffff_ffff);
    pmu_w(0x128, 0xffff_ffff);
    pmu_w(0x12c, 0xffff_ffff);

    const VDPU_BIT: u32 = 21; // RK3588_PD_VDPU index (== PMU bit) — VERIFY (R1)
    let con_bit = VDPU_BIT - 16; // pwr_gate_con[1]/sftcon[1] cover PD 16..31
    pmu_w(0x144, 1u32 << (con_bit + 16)); // pwr_gate_con[1]: clear HW power-down
    pmu_w(0x150, 1u32 << (con_bit + 16)); // pwr_gate_sftcon[1]: clear SW power-down

    let mut spins = 0u32;
    while pmu_r(0x180) & (1 << VDPU_BIT) != 0 {
        spins += 1;
        if spins > 1_000_000 {
            return false; // never came up -> caller stays on CPU fallback
        }
        core::hint::spin_loop();
    }
    true
}

/// Ungate RGA2's clocks and pulse its soft-resets (CRU CLKGATE_CON45 /
/// SOFTRST_CON45, bits 7=HCLK, 8=ACLK, 9=CORE). Call only after PD_VDPU is up.
pub fn ungate_reset_rga2() {
    let gate45 = CLKGATE_CON_BASE + 45 * 4; // 0x08B4
    // hiword-masked: write-enable bits 7..9, value 0 => clock ENABLED.
    cru_write(gate45, 0b111u32 << (7 + 16));

    let srst45 = SOFTRST_CON_BASE + 45 * 4; // 0x0AB4
    cru_write(srst45, (0b111u32 << (7 + 16)) | (0b111u32 << 7)); // assert resets
    let mut d = 0u32;
    while d < 2000 {
        d += 1;
        core::hint::spin_loop();
    }
    cru_write(srst45, 0b111u32 << (7 + 16)); // deassert resets
}
```

- [ ] **Step 2: Build-check + commit**

```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rga-2d" 2>&1 | tail -3
rustfmt --edition 2021 src/drivers/cru_rk3588.rs
git commit --only src/drivers/cru_rk3588.rs \
  -m "feat(rga): PD_VDPU power-on + RGA2 clock/reset bring-up (cru_rk3588)"
```

---

## Task 3: RGA2 MMIO backend — probe + fill (gated, `rga_rk3588.rs`)

**Files:**
- Modify: `src/drivers/rga_rk3588.rs` (append the `#[cfg(target_os = "none")]` hardware module)

No host test (MMIO). Build-check via the feature build.

- [ ] **Step 1: Append the hardware module**

Append to `src/drivers/rga_rk3588.rs`:
```rust
// ---------------------------------------------------------------------------
// Hardware path — kernel only (target_os = "none"). Excluded from host tests
// so the file stays `#[path]`-includable (no `crate::` refs reach the host).
// ---------------------------------------------------------------------------
#[cfg(target_os = "none")]
pub use hw::{fill_rect, init};

#[cfg(target_os = "none")]
mod hw {
    use super::*;

    const RGA2_BASE: usize = 0xFDB8_0000;

    // Register offsets (from base). See design spec Appendix A.
    const SYS_CTRL: usize = 0x000;
    const STATUS: usize = 0x00c;
    const INT: usize = 0x010;
    const MMU_CTRL0: usize = 0x014;
    const MODE_CTRL: usize = 0x100;
    const SRC_FG_COLOR: usize = 0x12c;
    const DST_INFO: usize = 0x138;
    const DST_BASE0: usize = 0x13c;
    const DST_VIR_INFO: usize = 0x148;
    const DST_ACT_INFO: usize = 0x14c;
    const ALPHA_CTRL0: usize = 0x150;
    const ALPHA_CTRL1: usize = 0x154;
    const MMU_CTRL1: usize = 0x16c;

    const SYS_START: u32 = 0x01; // slave-mode operation start (SYS_CTRL bit0)
    const SYS_RESET: u32 = 0x18; // aclk+cclk soft reset (bits 3,4)
    const STATUS_BUSY: u32 = 1 << 0;
    const POLL_CAP: u32 = 2_000_000;

    #[inline(always)]
    unsafe fn w(off: usize, val: u32) {
        ((RGA2_BASE + off) as *mut u32).write_volatile(val);
    }
    #[inline(always)]
    unsafe fn r(off: usize) -> u32 {
        ((RGA2_BASE + off) as *const u32).read_volatile()
    }

    pub struct Rga2 {
        ok: bool,
    }

    impl Rga2 {
        pub const fn new() -> Self {
            Self { ok: false }
        }

        /// Power domain on + clocks/reset + sanity read. Safe even if the domain
        /// is off (power-on confirms via PMU status before any RGA MMIO access).
        pub unsafe fn probe(&mut self) -> bool {
            self.ok = false;
            if !crate::drivers::cru_rk3588::power_on_pd_vdpu() {
                return false;
            }
            crate::drivers::cru_rk3588::ungate_reset_rga2();
            // Domain confirmed up by power_on_pd_vdpu(), so this read is safe.
            let st = r(STATUS);
            self.ok = st != 0xFFFF_FFFF;
            self.ok
        }

        pub fn available(&self) -> bool {
            self.ok
        }

        /// Submit one solid fill (register/slave mode) and poll to completion.
        pub unsafe fn fill(&self, regs: &RgaFillRegs) -> Result<(), &'static str> {
            // Wait for any prior op to finish.
            let mut n = POLL_CAP;
            while r(STATUS) & STATUS_BUSY != 0 {
                if n == 0 {
                    return Err("rga2: busy timeout");
                }
                n -= 1;
                core::hint::spin_loop();
            }
            w(MMU_CTRL0, 0); // physical addressing (all channels)
            w(MMU_CTRL1, 0);
            w(MODE_CTRL, regs.mode_ctrl);
            w(SRC_FG_COLOR, regs.fg_color);
            w(DST_INFO, regs.dst_info);
            w(DST_BASE0, regs.dst_base0);
            w(DST_VIR_INFO, regs.dst_vir_info);
            w(DST_ACT_INFO, regs.dst_act_info);
            w(ALPHA_CTRL0, 0); // opaque, no blend
            w(ALPHA_CTRL1, 0);
            w(INT, 0); // polling mode
            w(SYS_CTRL, 0x00); // clear stale start/reset
            w(SYS_CTRL, SYS_START); // go (slave mode)

            let mut n = POLL_CAP;
            while r(STATUS) & STATUS_BUSY != 0 {
                if n == 0 {
                    w(SYS_CTRL, SYS_RESET);
                    return Err("rga2: fill timeout");
                }
                n -= 1;
                core::hint::spin_loop();
            }
            Ok(())
        }
    }

    static mut RGA2: Rga2 = Rga2::new();

    /// Probe RGA2 once at boot (no-op if it can't be brought up).
    pub fn init() {
        unsafe {
            let rga = &mut *core::ptr::addr_of_mut!(RGA2);
            let _ = rga.probe();
        }
    }

    /// Try to fill `[x,y,w,h]` (XRGB8888) with `xrgb` via RGA2. Returns true iff
    /// the hardware handled it (caller then skips its CPU loop). `stride_bytes`
    /// is the FB row stride in BYTES.
    pub fn fill_rect(
        fb_phys: usize,
        stride_bytes: usize,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        xrgb: u32,
    ) -> bool {
        if !should_offload(w, h) {
            return false;
        }
        unsafe {
            let rga = &mut *core::ptr::addr_of_mut!(RGA2);
            if !rga.available() {
                return false;
            }
            let regs = build_fill_regs(fb_phys, stride_bytes, x, y, w, h, xrgb);
            // Coherency: RGA bypasses the CPU cache; clean+invalidate the rect's
            // rows before (no stale dirty lines) and after (CPU sees RGA output).
            let row0 = fb_phys + (y as usize) * stride_bytes;
            let span = (h as usize) * stride_bytes;
            crate::arch::aarch64::flush_data_cache_range(row0, row0 + span);
            match rga.fill(&regs) {
                Ok(()) => {
                    crate::arch::aarch64::flush_data_cache_range(row0, row0 + span);
                    true
                }
                Err(_) => false,
            }
        }
    }
}
```

- [ ] **Step 2: Build-check (both feature on and the default) + commit**

```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rga-2d" 2>&1 | tail -3
cargo check --no-default-features 2>&1 | tail -3   # default build still green (module gated)
cargo test-host rga 2>&1 | tail -5                  # host tests still pass (hw mod excluded)
rustfmt --edition 2021 src/drivers/rga_rk3588.rs
git commit --only src/drivers/rga_rk3588.rs \
  -m "feat(rga): RGA2 MMIO backend — probe + register-mode solid fill + dispatcher"
```

---

## Task 4: Wire RGA into `vga.rs` fill paths + selftest

**Files:**
- Modify: `src/drivers/vga.rs` — `fill_rect` handoff fast-path (~line 1232), `draw_boot_background_handoff` solid fallback (~line 2470), and add `rga_selftest()` + `init()` hook.

No host test (display path). Build-check.

- [ ] **Step 1: RGA-first in the `fill_rect` handoff fast-path**

In `src/drivers/vga.rs`, the bpp==4 handoff fast-path currently starts (line ~1232):
```rust
                let base = fb.base as *mut u32;
                for y in 0..draw_h {
```
Insert, immediately before `let base = fb.base as *mut u32;`:
```rust
                #[cfg(feature = "rga-2d")]
                {
                    // stride_px is the row stride in PIXELS here; RGA wants BYTES.
                    if crate::drivers::rga_rk3588::fill_rect(
                        fb.base,
                        stride_px * 4,
                        x_start as u32,
                        y_start as u32,
                        draw_w as u32,
                        draw_h as u32,
                        argb,
                    ) {
                        state.frames_rendered = state.frames_rendered.saturating_add(1);
                        state.last_flush_ok = true;
                        state.frames_flushed = state.frames_flushed.saturating_add(1);
                        return;
                    }
                }
```
(Confirm `stride_px`, `x_start`, `y_start`, `draw_w`, `draw_h`, `argb` are in scope here — they are used by the loop just below. If the local is named differently, match it.)

- [ ] **Step 2: RGA-first in the boot-background solid fallback**

In `draw_boot_background_handoff`, the solid fallback currently reads:
```rust
    // Fallback: solid black
    let bpp = handoff_bpp(fb.format);
    let needed = fb.stride.saturating_mul(fb.height);
    if needed == 0 || needed > fb.size {
        return;
    }
```
Insert, immediately after the `// Fallback: solid black` comment and before `let bpp = ...`:
```rust
    #[cfg(feature = "rga-2d")]
    {
        if handoff_bpp(fb.format) == 4
            && crate::drivers::rga_rk3588::fill_rect(
                fb.base,
                fb.stride, // byte-oriented path: fb.stride is in BYTES
                0,
                0,
                width as u32,
                height as u32,
                0xFF00_0000,
            )
        {
            return;
        }
    }
```

- [ ] **Step 3: Add `rga_selftest()` (HW channel-order probe) near `read_row_rgb888`**

Add a new public function in `src/drivers/vga.rs` (e.g. right after `read_row_rgb888`):
```rust
/// One-shot RGA2 self-test: fill a known magenta box top-left of the handoff FB.
/// Returns true if RGA2 handled it. Used at boot to confirm bring-up and to
/// resolve the fill-color channel order (risk R3) visually.
#[cfg(feature = "rga-2d")]
pub fn rga_selftest() -> bool {
    DISPLAYS.with_display_ref(active(), |state| {
        if use_direct_handoff_fb(state) {
            let fb = state.handoff.unwrap();
            crate::drivers::rga_rk3588::fill_rect(fb.base, fb.stride, 64, 64, 256, 128, 0xFFFF_00FF)
        } else {
            false
        }
    })
}
```

- [ ] **Step 4: Build-check + commit**

```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rga-2d" 2>&1 | tail -3
cargo check --no-default-features 2>&1 | tail -3
rustfmt --edition 2021 src/drivers/vga.rs
git commit --only src/drivers/vga.rs \
  -m "feat(rga): try RGA2 fill in vga fill_rect + boot bg; add rga_selftest"
```

---

## Task 5: Boot-time init + selftest call (`main.rs`)

**Files:**
- Modify: `src/main.rs` — right after `drivers::vga::init();` (line ~1803; `uart` is in scope in that boot path).

- [ ] **Step 1: Call init + selftest after `vga::init()`**

In `src/main.rs`, find:
```rust
    drivers::vga::init();
```
(at ~line 1803) and insert immediately after it:
```rust
    #[cfg(feature = "rga-2d")]
    {
        drivers::rga_rk3588::init();
        let ok = drivers::vga::rga_selftest();
        uart.write_line(if ok {
            "rga2: probe+selftest fill OK (magenta box @64,64)"
        } else {
            "rga2: unavailable — CPU fallback"
        });
    }
```
(If `uart`'s line-print method is named differently here, match the surrounding calls, e.g. `boot_module_step`'s `uart`. Confirm `uart` is the local in scope at this point.)

- [ ] **Step 2: Build-check + commit**

```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rga-2d" 2>&1 | tail -3
rustfmt --edition 2021 src/main.rs
git commit --only src/main.rs \
  -m "feat(rga): probe RGA2 + run fill selftest at boot (feature-gated)"
```

---

## Task 6: Hardware validation walking-skeleton (build → flash → user boots)

**Files:** none (uses a temporary feature-on image build; `rga-2d` is NOT added to the board feature yet).

- [ ] **Step 1: Build a feature-on image**

Temporarily add `rga-2d` to the board build for this test only. Either edit the Makefile's `BOARD_FEATURE` for `image-orangepi-5b` to append `,rga-2d`, or run the kernel build with the extra feature, then assemble:
```
make image-orangepi-5b BOARD_FEATURE=board-orangepi-5b,single_core,rga-2d 2>&1 | tail -8
```
Expected: `image-orangepi-5b: .state/rk3588-boot/nexusai-5b.img`. (If `BOARD_FEATURE` isn't overridable, temporarily add `rga-2d` to `board-orangepi-5b` in `Cargo.toml`, build, and revert after — do NOT commit that line yet.)

- [ ] **Step 2: Flash (card present check first)**

```
diskutil list /dev/disk28 2>&1 | head -3
make flash-skeleton SKEL_IMG=.state/rk3588-boot/nexusai-5b.img SKEL_DISK=/dev/rdisk28 2>&1 | tail -6
```

- [ ] **Step 3: User boots + reports UART + screen**

Ask the user to boot the 5B and report:
1. The UART line `rga2: probe+selftest fill OK ...` (probe/power/clock all worked) **or** `rga2: unavailable` (fell back — if so, this is the R1/R2 bring-up issue; instrument `power_on_pd_vdpu`/`ungate_reset_rga2` with UART prints bracketing each step and re-test — do NOT guess).
2. **A magenta box** near the top-left of the panel.
   - If a box appears but the **color is wrong** (cyan/yellow/etc.) → risk **R3**: the channel order. Try `RGA2_DST_INFO_XRGB8888 = 0x0` (swap), or byte-swap `fg_color`, rebuild/flash, re-test. Iterate until magenta is magenta.
   - If **no box** but UART says OK → check `DST_BASE0`/stride (the `fb.stride` unit) and that the FB is the inherited plane.
3. The boot still reaching the CLI (`root@DigiCyst`), i.e. nothing hung.

- [ ] **Step 4: Confirm the result; record findings**

Once magenta renders correctly and boot is clean, note the final `RGA2_DST_INFO_XRGB8888` / color packing in the spec (resolve R3) and update memory `graphics_video_accel_roadmap_2026_06_15.md` with the HW-verified status and any bit/offset corrections (R1 PD_VDPU bit, R2 CON45 offsets).

---

## Task 7: Promote to default-on for the board + remove the selftest

**Files:**
- Modify: `Cargo.toml` (board feature), `src/main.rs` (drop/guard the selftest), `src/drivers/vga.rs` (keep `rga_selftest` but it's now unused — `#[allow(dead_code)]` or remove).

Only after Task 6 passes on hardware.

- [ ] **Step 1: Enable on the board**

In `Cargo.toml`, add `rga-2d` to the `board-orangepi-5b` feature list:
```toml
board-orangepi-5b = [..., "gpu-mali-rk3588", "rga-2d"]
```

- [ ] **Step 2: Reduce the selftest to a one-line probe log (keep the diagnostic, drop the magenta box)**

In `src/main.rs`, replace the Task 5 block's `rga_selftest()` call with just the probe log (so boots don't paint a debug box):
```rust
    #[cfg(feature = "rga-2d")]
    {
        drivers::rga_rk3588::init();
        uart.write_line("rga2: 2D fill accelerator initialised");
    }
```
Mark `vga::rga_selftest` with `#[allow(dead_code)]` (retain for future bring-up) or delete it.

- [ ] **Step 3: Full build + flash + final boot check**

```
make image-orangepi-5b 2>&1 | tail -5
diskutil list /dev/disk28 2>&1 | head -3
make flash-skeleton SKEL_IMG=.state/rk3588-boot/nexusai-5b.img SKEL_DISK=/dev/rdisk28 2>&1 | tail -6
```
User boots: confirm the boot background/clears render correctly (now RGA-filled) and the boot is clean.

- [ ] **Step 4: Commit**

```
rustfmt --edition 2021 src/main.rs src/drivers/vga.rs
git commit --only Cargo.toml src/main.rs src/drivers/vga.rs \
  -m "feat(rga): enable RGA2 fills on Orange Pi 5B; retire debug selftest"
```

---

## Notes / carried risks

- **R1 (PD_VDPU power bit)** — highest hang risk. `VDPU_BIT=21` assumes PMU bit == PD enum index (validated by PD_VOP=17 in `power_on_pd_vop`). Verify against `rk3588-power.h` + petabyt; bounded spins + "don't touch MMIO unless PMU status confirms up" prevent an infinite hang, and Task 5's UART line localizes a failure.
- **R2 (CRU CON45 offsets)** — `CLKGATE_CON45=0x08B4`, `SOFTRST_CON45=0x0AB4` via the existing `CLKGATE_CON_BASE`/`SOFTRST_CON_BASE` convention. If clocks don't start, verify the CON index vs the RK3588 TRM CRU map.
- **R3 (fill color channel order)** — resolved empirically in Task 6 (magenta box).
- **Tiling deferred (YAGNI):** `should_offload` rejects dims >4096, so >4K fills use the CPU path. The 5B panel is ≤3840×2160, so this never triggers in practice.
- **`static mut RGA2`** is sound under `single_core` (no concurrent access); `addr_of_mut!` avoids the `static_mut_refs` lint.
```
