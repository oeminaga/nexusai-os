# RKVDEC2 Phase 0 (Bring-up + Probe) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Power, clock, and reset the RK3588 RKVDEC2 "vdec0" core and read its HW-ID register at boot — the first on-board proof the decoder is alive (de-risks the multi-phase H.264 build).

**Architecture:** A new feature-gated `src/drivers/rkvdec/` module (regs + bring-up/probe) that reuses the proven `cru_rk3588` PMU/CRU pattern (`power_on_pd_vdpu` clone) to bring up `PD_RKVDEC0` + its 5 clocks + resets, then reads the function-block HW-ID register. No decode, no DMA, no IOMMU in Phase 0. Testable on the RK3588S/5B (the decoder is present on the 'S').

**Tech Stack:** Rust `no_std` (`aarch64-unknown-none`), feature `rkvdec` (default off). Register values pinned from mainline `pm-domains.c` / `clk-rk3588.c` / `rst-rk3588.c` / `rkvdec` driver + vendor `mpp_rkvdec2.h`.

**Spec:** `docs/superpowers/specs/2026-06-16-rkvdec-h264-decoder-design.md` (Phase 0 section).

**Standing process:** work on `main`, no branches; targeted `git commit --only <file>...`; `rustfmt --edition 2021 <file>` before commit; pre-commit runs `cargo check --no-default-features` + `cargo fmt --check`; do NOT push. Board image: temporarily append `,rkvdec` to the `kernel-bin BOARD_FEATURE=` line in the `image-orangepi-5b` recipe (`Makefile` ~line 4387), `make image-orangepi-5b`, then revert. Flash: `make flash-skeleton SKEL_IMG=.state/rk3588-boot/nexusai-5b.img SKEL_DISK=/dev/rdisk28` (**user boots/UART-monitors**).

**Per-task build check:**
```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rkvdec" 2>&1 | tail -3
cargo check --no-default-features 2>&1 | tail -1   # default (feature off) stays green
```

**Pinned register facts (RK3588 vdec0):**
- MMIO: link/node `0xFDC38000`, **function (readable regs) `0xFDC38100`**, cache `0xFDC38600`, IOMMU `0xFDC38700` (Phase 1+).
- **HW-ID** = function block + `0x000`; product = bits[31:16] (alive iff id != 0xFFFFFFFF and product != 0). (vendor `mpp_rkvdec2.h` `RKVDEC_REG_HW_ID_INDEX`.)
- **PD_RKVDEC0**: pwr **BIT(8)** at `pwr_gate_con[0]` 0x140 / `pwr_gate_sftcon[0]` 0x14c; up-check repair_status `0x290` **bit 7 == 1**; mem `0x1a0` bit8 / `pwr_mem_sts` 0x1f8 **bit 16**; BIU `0x10c` bit6 / ack 0x118 / sts 0x120 **bit 6**. (dt enum RK3588_PD_RKVDEC0=14 is NOT the bit.)
- **Clocks** `CLKGATE_CON40`: bits {0 hclk_root, 1 aclk_root, 2 ccu, 3 ACLK, 4 HCLK, 7 CABAC, 8 HEVC_CA, 9 CORE}.
- **Resets** `SOFTRST_CON40`: bits {3 A, 4 H, 7 CABAC, 8 HEVC_CA, 9 CORE}.

---

## File structure

| File | Change | Responsibility |
|------|--------|----------------|
| `Cargo.toml` | add `rkvdec = []` | feature flag |
| `src/drivers/rkvdec/regs.rs` | create | RKVDEC2 block bases + Phase-0 register offsets (pure consts) |
| `src/drivers/rkvdec/mod.rs` | create | `init() -> Option<u32>`: bring-up + HW-ID read |
| `src/drivers/mod.rs` | modify | `#[cfg(feature="rkvdec")] pub mod rkvdec;` |
| `src/drivers/cru_rk3588.rs` | add | `power_on_pd_rkvdec0()` + `reset_rkvdec0()` |
| `src/main.rs` | modify | call `rkvdec::init()` at boot, log HW-ID |
| `tools/rkvdec_golden.py` | create | host: tiny H.264 baseline IDR + expected NV12/CRC (Phase 1 asset) |

---

## Task 1: Feature + module skeleton

**Files:** `Cargo.toml`, `src/drivers/rkvdec/regs.rs` (create), `src/drivers/rkvdec/mod.rs` (create), `src/drivers/mod.rs`

- [ ] **Step 1: Add the feature**

In `Cargo.toml` `[features]` (near `rga-2d = []`):
```toml
rkvdec = []
```

- [ ] **Step 2: Create `src/drivers/rkvdec/regs.rs`**
```rust
//! RKVDEC2 (VDPU381) register bases/offsets — RK3588 vdec0. Phase 0 subset.
#![allow(dead_code)]

/// Link/node block base (RCB / link-mode regs).
pub const LINK_BASE: usize = 0xFDC3_8000;
/// Function block base — the readable IP registers live HERE.
pub const FUNCTION_BASE: usize = 0xFDC3_8100;
/// Cache block base.
pub const CACHE_BASE: usize = 0xFDC3_8600;
/// vdec0 IOMMU (two 0x40 windows) — only used once the engine DMAs (Phase 1+).
pub const MMU_BASE: usize = 0xFDC3_8700;

/// HW-ID / product register (function block + 0x0). product = bits[31:16].
pub const REG_HW_ID: usize = 0x000;
/// Status/INT register (function block + 0x380) — reset value 0, abort-safe.
pub const REG_STA_INT: usize = 0x380;
```

- [ ] **Step 3: Create `src/drivers/rkvdec/mod.rs` (stub init)**
```rust
//! RK3588 RKVDEC2 (VDPU381) video decoder.
//!
//! Phase 0: power/clock/reset bring-up + HW-ID probe (no decode, no DMA, no
//! IOMMU). Kernel-only (MMIO). Reuses the cru_rk3588 PMU/CRU bring-up pattern.
#![allow(dead_code)]

pub mod regs;

/// Bring up RKVDEC0 and read its HW-ID. `Some(id)` if the core responds,
/// `None` if bring-up failed. (Implemented in Task 3.)
pub fn init() -> Option<u32> {
    None
}
```

- [ ] **Step 4: Register the module**

In `src/drivers/mod.rs`, near the other rk3588 drivers:
```rust
#[cfg(feature = "rkvdec")]
pub mod rkvdec;
```

- [ ] **Step 5: Build-check + commit**
```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rkvdec" 2>&1 | tail -3
cargo check --no-default-features 2>&1 | tail -1
rustfmt --edition 2021 src/drivers/rkvdec/regs.rs src/drivers/rkvdec/mod.rs
git add Cargo.toml src/drivers/rkvdec/regs.rs src/drivers/rkvdec/mod.rs src/drivers/mod.rs
git commit --only Cargo.toml src/drivers/rkvdec/regs.rs src/drivers/rkvdec/mod.rs src/drivers/mod.rs \
  -m "feat(rkvdec): rkvdec feature + module skeleton (regs + init stub)"
```

---

## Task 2: PD_RKVDEC0 power-on + clock/reset (`cru_rk3588.rs`)

**Files:** `src/drivers/cru_rk3588.rs` (append near `power_on_pd_vdpu`/`reset_rga2`)

- [ ] **Step 1: Add `power_on_pd_rkvdec0()` and `reset_rkvdec0()`**
```rust
/// Power up `PD_RKVDEC0` (the RKVDEC2 vdec0 video-decoder domain) + ungate its
/// clock tree, mirroring `power_on_pd_vdpu`. Returns true only when the PMU
/// repair-status confirms the domain is up. Register facts: mainline
/// pm-domains.c rk3588_pm_domains[PD_RKVDEC0] (pwr BIT(8), repair 0x290 bit7,
/// mem 0x1f8 bit16, BIU 0x10c/0x118/0x120 bit6) + clk-rk3588.c CLKGATE_CON40.
#[cfg(feature = "rkvdec")]
pub fn power_on_pd_rkvdec0() -> bool {
    const CAP: u32 = 1_000_000;
    // Globals (idempotent): HW self-repair + auto-BIU.
    pmu_w(0x204, 0xffff_ffff);
    pmu_w(0x208, 0xffff_ffff);
    pmu_w(0x20c, 0xffff_ffff);
    pmu_w(0x128, 0xffff_ffff);
    pmu_w(0x12c, 0xffff_ffff);

    // 1. Clocks FIRST (CON40): roots 0/1/2 + leaves 3/4 + 7/8/9 (parents incl.).
    for b in [0u32, 1, 2, 3, 4, 7, 8, 9] {
        clk_enable(40, b);
    }

    // 2. Power up: clear HW + SW power-down (pwr bit 8, con/sftcon[0]).
    pmu_w(0x140, 1u32 << (8 + 16)); // pwr_gate_con[0] bit8 = 0
    pmu_w(0x14c, 1u32 << (8 + 16)); // pwr_gate_sftcon[0] bit8 = 0
    let mut n = 0u32;
    while pmu_r(0x290) & (1 << 7) == 0 {
        // repair_status bit7: 1 = ON
        n += 1;
        if n > CAP {
            return false;
        }
        core::hint::spin_loop();
    }

    // 3. Memory power-cycle: gate -> ~1ms -> ungate -> wait mem up.
    pmu_w(0x1a0, (1u32 << (8 + 16)) | (1u32 << 8)); // mem gate bit8 = 1
    let mut d = 0u32;
    while d < 500_000 {
        d += 1;
        core::hint::spin_loop();
    }
    pmu_w(0x1a0, 1u32 << (8 + 16)); // bit8 = 0 (ungate)
    n = 0;
    while pmu_r(0x1f8) & (1 << 16) != 0 {
        n += 1;
        if n > CAP {
            return false;
        }
        core::hint::spin_loop();
    }

    // 4. De-assert the BIU bus-idle request.
    pmu_w(0x10c, 1u32 << (6 + 16)); // biu_idle_sftcon[0] bit6 = 0
    n = 0;
    while (pmu_r(0x118) & (1 << 6)) != 0 || (pmu_r(0x120) & (1 << 6)) != 0 {
        n += 1;
        if n > CAP {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// Pulse the RKVDEC0 soft-resets (SOFTRST_CON40 bits 3=A,4=H,7=CABAC,8=HEVC_CA,
/// 9=CORE). Clocks + power are handled by `power_on_pd_rkvdec0`.
#[cfg(feature = "rkvdec")]
pub fn reset_rkvdec0() {
    for b in [3u32, 4, 7, 8, 9] {
        softrst_assert(40, b);
    }
    let mut d = 0u32;
    while d < 2000 {
        d += 1;
        core::hint::spin_loop();
    }
    for b in [3u32, 4, 7, 8, 9] {
        softrst_deassert(40, b);
    }
}
```

- [ ] **Step 2: Build-check + commit**
```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rkvdec" 2>&1 | tail -3
rustfmt --edition 2021 src/drivers/cru_rk3588.rs
git commit --only src/drivers/cru_rk3588.rs \
  -m "feat(rkvdec): PD_RKVDEC0 power-on + clock/reset bring-up (cru_rk3588)"
```

---

## Task 3: `rkvdec::init()` — bring-up + HW-ID probe

**Files:** `src/drivers/rkvdec/mod.rs`

- [ ] **Step 1: Replace the stub `init()`**
```rust
#[inline(always)]
unsafe fn rd(off: usize) -> u32 {
    ((regs::FUNCTION_BASE + off) as *const u32).read_volatile()
}

/// Bring up RKVDEC0 (power + clocks + reset) and read its HW-ID. Returns
/// `Some(id)` if the core responds (id != 0xFFFFFFFF and product[31:16] != 0),
/// else `None`. Phase 0 only: no decode, no DMA, IOMMU untouched.
pub fn init() -> Option<u32> {
    unsafe {
        if !crate::drivers::cru_rk3588::power_on_pd_rkvdec0() {
            return None;
        }
        crate::drivers::cru_rk3588::reset_rkvdec0();
        // Domain confirmed up, so this MMIO read is safe (won't external-abort).
        let id = rd(regs::REG_HW_ID);
        if id == 0xFFFF_FFFF || (id >> 16) == 0 {
            return None;
        }
        Some(id)
    }
}
```
(Delete the old `pub fn init() -> Option<u32> { None }` stub.)

- [ ] **Step 2: Build-check + commit**
```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rkvdec" 2>&1 | tail -3
cargo check --no-default-features 2>&1 | tail -1
rustfmt --edition 2021 src/drivers/rkvdec/mod.rs
git commit --only src/drivers/rkvdec/mod.rs \
  -m "feat(rkvdec): init() — RKVDEC0 bring-up + HW-ID probe"
```

---

## Task 4: Boot wiring (`main.rs`)

**Files:** `src/main.rs` — after the `rga-2d` boot block (the RGA self-checks, ~line 2807); `uart` is in scope there.

- [ ] **Step 1: Call `rkvdec::init()` and log the HW-ID**

Insert after the `#[cfg(feature = "rga-2d")] { ... }` boot block:
```rust
    #[cfg(feature = "rkvdec")]
    {
        match drivers::rkvdec::init() {
            Some(id) => {
                uart.write(b"rkvdec0: bring-up OK, hw-id=0x");
                uart.write_hex_u64(id as u64);
                uart.write_line("");
            }
            None => uart.write_line("rkvdec0: bring-up FAILED"),
        }
    }
```

- [ ] **Step 2: Build-check + commit**
```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rkvdec" 2>&1 | tail -3
rustfmt --edition 2021 src/main.rs
git commit --only src/main.rs \
  -m "feat(rkvdec): probe RKVDEC0 at boot, log HW-ID (feature-gated)"
```

---

## Task 5: Host golden-vector tool (Phase 1 prep)

**Files:** `tools/rkvdec_golden.py` (create). Host-only; requires `ffmpeg` on PATH.

- [ ] **Step 1: Create the tool**
```python
#!/usr/bin/env python3
"""Generate a tiny H.264 Constrained-Baseline IDR test vector + its expected
NV12 decode + CRC, for RKVDEC Phase 1 verification. Requires ffmpeg.

Output: .state/rkvdec/idr.h264 (Annex-B bitstream), idr.nv12 (expected output),
idr.meta (W H crc32) — bundled into the kernel image for Phase 1's pixel/CRC check.
"""
import subprocess, pathlib, zlib, sys

OUT = pathlib.Path(".state/rkvdec")
OUT.mkdir(parents=True, exist_ok=True)
W, H = 320, 240

# 1 frame, constrained baseline, single IDR, CAVLC, yuv420p.
h264 = OUT / "idr.h264"
subprocess.run([
    "ffmpeg", "-y", "-f", "lavfi", "-i", f"testsrc=size={W}x{H}:rate=1",
    "-frames:v", "1", "-c:v", "libx264", "-profile:v", "baseline",
    "-x264-params", "cabac=0:ref=0:bframes=0:aud=1", "-pix_fmt", "yuv420p",
    "-bsf:v", "h264_mp4toannexb", "-f", "h264", str(h264),
], check=True)

# Expected NV12 (semi-planar) decode of that same frame.
nv12 = OUT / "idr.nv12"
subprocess.run([
    "ffmpeg", "-y", "-i", str(h264), "-pix_fmt", "nv12", "-f", "rawvideo", str(nv12),
], check=True)

data = nv12.read_bytes()
crc = zlib.crc32(data) & 0xFFFFFFFF
(OUT / "idr.meta").write_text(f"{W} {H} 0x{crc:08x}\n")
print(f"wrote {h264} ({h264.stat().st_size} B), {nv12} ({len(data)} B), crc=0x{crc:08x}")
```

- [ ] **Step 2: Run it (host) + verify outputs**
```
python3 tools/rkvdec_golden.py
ls -la .state/rkvdec/   # expect idr.h264, idr.nv12, idr.meta
cat .state/rkvdec/idr.meta   # "320 240 0x........"
```
Expected: three files; `idr.nv12` size = 320*240*3/2 = 115200 bytes. (If ffmpeg is absent, install it; this asset is only needed for Phase 1, not the Phase 0 boot test.)

- [ ] **Step 3: Commit the tool (not the generated .state assets)**
```
git commit --only tools/rkvdec_golden.py \
  -m "feat(rkvdec): host golden-vector tool (H.264 IDR + expected NV12/CRC) for Phase 1"
```

---

## Task 6: Hardware validation (build → flash → user boots)

**Files:** none (temporary feature-on image; `rkvdec` NOT added to the board feature).

- [ ] **Step 1: Build the feature-on image**

Temporarily append `,rkvdec` to the `image-orangepi-5b` recipe's kernel-bin line (`Makefile`):
```
	  $(MAKE) kernel-bin BOARD_FEATURE=board-orangepi-5b,single_core,rkvdec
```
Then `make image-orangepi-5b 2>&1 | tail -3` → expect `.state/rk3588-boot/nexusai-5b.img`. **Revert the line** after (don't commit).

- [ ] **Step 2: Flash**
```
diskutil list /dev/disk28 2>&1 | head -3
make flash-skeleton SKEL_IMG=.state/rk3588-boot/nexusai-5b.img SKEL_DISK=/dev/rdisk28 2>&1 | tail -5
```

- [ ] **Step 3: User boots + reports**

Ask the user to boot and report the line:
- `rkvdec0: bring-up OK, hw-id=0x........` → ✅ Phase 0 done: power/clock/reset path correct, core responds. Note the hw-id (product = top 16 bits) in memory.
- `rkvdec0: bring-up FAILED` → power-up didn't confirm (R-VDEC-1: a PMU bit/CON offset). Instrument `power_on_pd_rkvdec0` with UART prints bracketing each step and re-test — do NOT guess. Bounded waits mean it falls back cleanly (no hang).
- Boot still reaches `root@DigiCyst`.

- [ ] **Step 4: Record the outcome**

Update memory `graphics_video_accel_roadmap_2026_06_15.md`: RKVDEC0 bring-up HW status + the hw-id value. If OK, Phase 1 (the actual single-IDR decode) is unblocked.

---

## Notes / carried risks
- **R-VDEC-1 (bring-up bit):** PD_RKVDEC0=BIT(8) and CON40 bits are pinned from mainline, but the PMU-bit-vs-enum trap (PD_VDPU lesson) means verify on the bench; bounded waits + "don't read MMIO unless up" make a wrong bit a clean FAILED, not a hang or abort.
- **HW-ID expected value (MEDIUM):** the exact RK3588 product number isn't pinned; the probe only asserts "id != 0xFFFFFFFF and product != 0" = alive. Log the value for the record.
- **IOMMU/DMA:** untouched in Phase 0 (only matters once the engine DMAs in Phase 1). `MMU_BASE` recorded for later.
- **Golden vector:** host tooling for Phase 1; not needed for the Phase 0 boot test.
