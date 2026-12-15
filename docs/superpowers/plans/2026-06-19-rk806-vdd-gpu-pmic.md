# RK806 VDD_GPU PMIC Enablement Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the no-op `cru_rk3588::enable_vdd_gpu()` stub with a real RK806-over-SPI2 driver that enables the VDD_GPU rail (RK806 DCDC-REG1) at a safe voltage, so the Mali-G610 M0 compute self-test can power the GPU on silicon.

**Architecture:** A minimal RK3588 SPI master (`spi_rk3588.rs`, reusing the proven `spi_flash.rs` DesignWare transfer sequence) drives an RK806 register map (`rk806.rs`); a thin VDD_GPU op sets BUCK1 voltage + enables DCDC1 + verifies by readback; `enable_vdd_gpu()` calls it and propagates failure. The pure protocol/voltage logic is host-tested; the MMIO is hardware-gated and validated by the on-silicon M0 self-test.

**Tech Stack:** Bare-metal AArch64 Rust (`no_std`, target `aarch64-unknown-none`); host tests via `cargo test-host` (= `cargo test --target aarch64-apple-darwin`) in `tests/kernel_unit_tests.rs`, mounting source via `#[path]`. Spec: `docs/superpowers/specs/2026-06-19-rk806-vdd-gpu-pmic-design.md`.

## Global Constraints

- **Work directly on `main`. NO feature branches / worktrees.** Commit directly; `cargo fmt` only the files you changed; do NOT push unless asked.
- **Path-scoped `git add` ONLY. NEVER `git add -A` / `.`.** Unrelated user WIP must stay untouched/unstaged: `scripts/prepare_board_images.sh`, `src/drivers/usb_xhci.rs`, `src/drivers/vga.rs`, `src/drivers/vop2_rk3588.rs`, `src/main.rs`. **None of this plan's files are in that list** — every file you touch (`spi_rk3588.rs`, `rk806.rs`, `cru_rk3588.rs`, `mali/power.rs`, `drivers/mod.rs`, `kernel/memory.rs`, `tests/kernel_unit_tests.rs`) is clean; stage each by exact path.
- **Default build target is bare-metal `aarch64-unknown-none`.** Host tests MUST use `cargo test-host`. `cargo check` (no args) = the bare-metal build.
- **Host-mountability rule:** files mounted by `#[path]` in the host tests (`rk806.rs`, `spi_rk3588.rs`) MUST keep all `use crate::…` and all MMIO behind `#[cfg(target_os = "none")]`. Pure consts/functions stay at top level, crate-free, so the host test compiles only them.
- **Exact RK806 facts (from mainline, verbatim — use these values):** `RK806_CMD_WRITE = 0x80` (BIT 7), `RK806_CMD_READ = 0x00`, CRC disabled, 16-bit register address **little-endian (low byte first)**, length nibble = (data bytes − 1). `RK806_POWER_EN0 = 0x00`, DCDC1 enable value = `0x11` (`BIT(0)|BIT(4)`). `RK806_BUCK1_ON_VSEL = 0x1A`, vsel mask `0xff`. Buck range 1: base `500_000` µV, step `6_250` µV, sel 0..=159. VDD_GPU DTS window: `550_000..=950_000` µV. Nominal: `800_000` µV → vsel `48`.
- **SPI2:** controller @ `0xFEB2_0000` (`rockchip,rk3588-spi`, same register layout as `spi_flash.rs`), CS0, SCLK ≤ 1 MHz.
- **rkbin-inherited SPI2 assumption (documented):** the rkbin DDR-init blob programs the RK806 over SPI2 (DDR/core voltages), so SPI2 clocks + pinmux are live at kernel entry. This plan therefore drives transactions on the inherited setup and does NOT program CLKGATE/pinmux (those bits aren't pinned without the TRM). Readback verification (§ Task 3) is the check; if it fails on silicon, explicit SPI2 clock/pinmux bring-up is the diagnosed follow-up.
- **HARDWARE-UNVERIFIED until booted on the Orange Pi 5B** — the on-device M0 self-test (Task 4) is the acceptance gate.

---

### Task 1: RK806 pure protocol + voltage logic (host-tested)

The crate-free core: SPI frame builders, the µV→vsel encoder, and the DCDC1 enable value. This is the bulk of the host-testable correctness and has no hardware dependency.

**Files:**
- Create: `src/drivers/rk806.rs` (pure section only; MMIO added in Task 3)
- Modify: `src/drivers/mod.rs` (add `pub mod rk806;`)
- Test: `tests/kernel_unit_tests.rs` (mount + tests)

**Interfaces:**
- Produces (all `pub`, crate-free):
  - `RK806_CMD_WRITE: u8 = 0x80`, `RK806_CMD_READ: u8 = 0x00`
  - `RK806_POWER_EN0: u16 = 0x0000`, `RK806_BUCK1_ON_VSEL: u16 = 0x001A`, `RK806_DCDC1_ENABLE: u8 = 0x11`
  - `VDD_GPU_MIN_UV: u32 = 550_000`, `VDD_GPU_MAX_UV: u32 = 950_000`, `VDD_GPU_NOMINAL_UV: u32 = 800_000`
  - `fn write_frame(reg: u16, val: u8) -> [u8; 4]`
  - `fn read_cmd(reg: u16) -> [u8; 3]`
  - `fn vdd_gpu_uv_to_vsel(uv: u32) -> Option<u8>`

- [ ] **Step 1: Write the failing test**

Add to `tests/kernel_unit_tests.rs` (mount near the other `#[path]` mounts at the top):

```rust
#[path = "../src/drivers/rk806.rs"]
mod rk806_under_test;

#[test]
fn rk806_write_frame_is_cmd_le_addr_data() {
    use rk806_under_test::{write_frame, RK806_BUCK1_ON_VSEL};
    // write BUCK1_ON_VSEL (0x1A) = vsel 48: [0x80, reg_lo, reg_hi, val]
    assert_eq!(
        write_frame(RK806_BUCK1_ON_VSEL, 48),
        [0x80, 0x1A, 0x00, 48],
        "write = WRITE cmd, 16-bit LE address (low first), data byte"
    );
}

#[test]
fn rk806_read_cmd_is_cmd_le_addr() {
    use rk806_under_test::{read_cmd, RK806_BUCK1_ON_VSEL};
    assert_eq!(read_cmd(RK806_BUCK1_ON_VSEL), [0x00, 0x1A, 0x00]);
}

#[test]
fn rk806_vdd_gpu_voltage_encoding() {
    use rk806_under_test::{vdd_gpu_uv_to_vsel, VDD_GPU_NOMINAL_UV};
    // range 1: base 500000, step 6250
    assert_eq!(vdd_gpu_uv_to_vsel(800_000), Some(48), "0.8 V nominal");
    assert_eq!(vdd_gpu_uv_to_vsel(VDD_GPU_NOMINAL_UV), Some(48));
    assert_eq!(vdd_gpu_uv_to_vsel(550_000), Some(8), "0.55 V min");
    assert_eq!(vdd_gpu_uv_to_vsel(950_000), Some(72), "0.95 V max");
    assert_eq!(vdd_gpu_uv_to_vsel(500_000), None, "below DTS min => reject");
    assert_eq!(vdd_gpu_uv_to_vsel(1_000_000), None, "above DTS max => reject");
}

#[test]
fn rk806_dcdc1_enable_value() {
    use rk806_under_test::{RK806_DCDC1_ENABLE, RK806_POWER_EN0};
    assert_eq!(RK806_POWER_EN0, 0x0000);
    assert_eq!(RK806_DCDC1_ENABLE, 0x11, "ENABLE_MASK(0) = BIT(0)|BIT(4)");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test-host rk806_`
Expected: FAIL — `rk806.rs` / functions don't exist (compile error).

- [ ] **Step 3: Write minimal implementation**

Create `src/drivers/rk806.rs`:

```rust
//! RK806 PMIC register map + VDD_GPU (DCDC-REG1) enablement.
//!
//! The RK806 on the Orange Pi 5B is on SPI2 (`/spi@feb20000/pmic@0`), CS0.
//! VDD_GPU = DCDC-REG1 ("vdd_gpu_s0"), 0.55–0.95 V. This module owns the
//! RK806-over-SPI register protocol and the buck voltage encoding.
//!
//! Protocol facts (mainline `drivers/mfd/rk8xx-spi.c`, `include/linux/mfd/
//! rk808.h`): a transfer is `[cmd][reg_lo][reg_hi][data…]`, 16-bit register
//! address little-endian, CRC disabled; `cmd = CMD | (data_bytes - 1)`.
//! Register/voltage facts: `drivers/regulator/rk808-regulator.c`
//! (`rk806_buck_voltage_ranges` range 1 = 500000 µV base / 6250 µV step / sel
//! 0..=159; DCDC1 enable = `ENABLE_MASK(0)` = 0x11 in `POWER_EN0`;
//! `BUCK1_ON_VSEL` = 0x1A).
//!
//! Host-mountable: the pure logic below is crate-free; the MMIO driver
//! (`Rk806`) is behind `#[cfg(target_os = "none")]` (added in the SPI task).

/// SPI command byte: write (BIT 7), CRC disabled, length nibble added per call.
pub const RK806_CMD_WRITE: u8 = 0x80;
/// SPI command byte: read (0), CRC disabled.
pub const RK806_CMD_READ: u8 = 0x00;

/// DCDC enable register (bucks 1..). DCDC1 enable lives here.
pub const RK806_POWER_EN0: u16 = 0x0000;
/// BUCK1 (VDD_GPU) "on" voltage-select register (vsel mask 0xff).
pub const RK806_BUCK1_ON_VSEL: u16 = 0x001A;
/// Enable DCDC1: `ENABLE_MASK(0)` = BIT(0)|BIT(4) — high nibble is the
/// per-bit write-mask, low nibble the value.
pub const RK806_DCDC1_ENABLE: u8 = 0x11;

/// VDD_GPU hardware window (Orange Pi 5B DTS dcdc-reg1).
pub const VDD_GPU_MIN_UV: u32 = 550_000;
pub const VDD_GPU_MAX_UV: u32 = 950_000;
/// Chosen nominal: 0.8 V (vsel 48) — inside the window with margin for the GPU
/// clock the mali bring-up programs. Tune anchor (see spec §2.3).
pub const VDD_GPU_NOMINAL_UV: u32 = 800_000;

// RK806 buck linear range 1 (covers the whole VDD_GPU window).
const BUCK_RANGE1_BASE_UV: u32 = 500_000;
const BUCK_RANGE1_STEP_UV: u32 = 6_250;

/// Build a single-register write transfer: `[cmd, reg_lo, reg_hi, val]`.
/// One data byte → length nibble 0 → cmd stays `RK806_CMD_WRITE`.
pub fn write_frame(reg: u16, val: u8) -> [u8; 4] {
    [RK806_CMD_WRITE, (reg & 0xff) as u8, (reg >> 8) as u8, val]
}

/// Build a single-register read command: `[cmd, reg_lo, reg_hi]`.
/// Caller clocks one read byte after sending this. Length nibble 0.
pub fn read_cmd(reg: u16) -> [u8; 3] {
    [RK806_CMD_READ, (reg & 0xff) as u8, (reg >> 8) as u8]
}

/// Encode a VDD_GPU microvolt target to an RK806 BUCK1 vsel (range 1).
/// Returns `None` outside the DTS-permitted 0.55–0.95 V window (fail-closed —
/// never program a wild vsel).
pub fn vdd_gpu_uv_to_vsel(uv: u32) -> Option<u8> {
    if uv < VDD_GPU_MIN_UV || uv > VDD_GPU_MAX_UV {
        return None;
    }
    Some(((uv - BUCK_RANGE1_BASE_UV) / BUCK_RANGE1_STEP_UV) as u8)
}
```

Add to `src/drivers/mod.rs` (next to the other `pub mod` lines):

```rust
pub mod rk806;
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test-host rk806_`
Expected: PASS (4 tests).

- [ ] **Step 5: Build bare-metal**

Run: `cargo check 2>&1 | tail -1`
Expected: `Finished` (pure module compiles; unused warnings OK until wired in Task 3).

- [ ] **Step 6: Commit (path-scoped)**

```bash
cd /path/to/nexusai-os
cargo fmt -- src/drivers/rk806.rs
git add src/drivers/rk806.rs src/drivers/mod.rs tests/kernel_unit_tests.rs
git commit -m "$(cat <<'EOF'
feat(rk806): pure RK806 SPI protocol + VDD_GPU voltage encoding

RK806 register/voltage logic grounded in mainline rk8xx-spi/rk808:
write/read SPI frame builders (cmd + 16-bit LE addr + data), the
0.55-0.95V -> BUCK1 vsel encoder (range 1, 6250uV step), and the DCDC1
enable value (0x11). Host-tested; crate-free for #[path] mount.

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>
EOF
)"
```

---

### Task 2: RK3588 SPI2 master (blocking transfer)

A minimal SPI master for SPI2 @ `0xFEB2_0000`, reusing the `spi_flash.rs` DesignWare transfer sequence (CTRLR0 8-bit / standard / mode 0, BAUDR divider, SSIENR, CS0, SR-FIFO poll). The baud-divider math is host-tested; the MMIO is hardware-gated. Per the rkbin-inherited assumption (Global Constraints), this does NOT touch SPI2 clocks/pinmux.

**Files:**
- Create: `src/drivers/spi_rk3588.rs`
- Modify: `src/drivers/mod.rs` (add `pub mod spi_rk3588;`)
- Modify: `src/kernel/memory.rs` (add `RK3588_SPI2_BASE`)
- Test: `tests/kernel_unit_tests.rs` (mount + baud test)

**Interfaces:**
- Consumes: nothing from prior tasks.
- Produces:
  - `fn baud_divider(src_hz: u32, target_hz: u32) -> u16` (pure, crate-free)
  - `#[cfg(target_os = "none")] struct SpiMaster { base: usize }` with
    `pub fn new(base: usize) -> Self`, `pub fn begin(&self, baudr: u16)`,
    `pub fn cs(&self, on: bool)`, `pub fn xfer(&self, tx: u8) -> u8`,
    `pub fn end(&self)`
  - `kernel::memory::RK3588_SPI2_BASE: usize = 0xFEB2_0000`

- [ ] **Step 1: Write the failing test**

Add to `tests/kernel_unit_tests.rs`:

```rust
#[path = "../src/drivers/spi_rk3588.rs"]
mod spi_rk3588_under_test;

#[test]
fn spi_baud_divider_is_even_and_meets_target() {
    use spi_rk3588_under_test::baud_divider;
    // DW SSI: SCLK = src/BAUDR, BAUDR even and >= 2.
    assert_eq!(baud_divider(200_000_000, 1_000_000), 200, "200MHz src -> /200 = 1MHz");
    assert_eq!(baud_divider(24_000_000, 1_000_000), 24, "24MHz src -> /24 = 1MHz");
    assert_eq!(baud_divider(3, 1) % 2, 0, "always even");
    assert!(baud_divider(1_000_000, 1_000_000) >= 2, "min divider 2");
    // never exceed the target rate: src/divider <= target
    let d = baud_divider(25_000_000, 1_000_000);
    assert!(25_000_000u32 / (d as u32) <= 1_000_000, "SCLK must not exceed target");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test-host spi_baud_divider`
Expected: FAIL — `spi_rk3588.rs` / `baud_divider` doesn't exist.

- [ ] **Step 3: Write minimal implementation**

Create `src/drivers/spi_rk3588.rs`:

```rust
//! Minimal RK3588 SPI master (DesignWare DW_apb_ssi), blocking 8-bit transfers.
//!
//! Register layout mirrors `spi_flash.rs` (RK3588 SPI0); SPI2 @ 0xFEB2_0000 is
//! identical. Used to talk to the RK806 PMIC on SPI2 CS0. Per the rkbin-inherited
//! assumption (the DDR-init blob programs the RK806 over SPI2), this driver does
//! NOT configure SPI2 clocks or pinmux — it drives transactions on the inherited
//! setup. Readback by the caller verifies the link.
//!
//! Host-mountable: `baud_divider` is crate-free; the MMIO `SpiMaster` is behind
//! `#[cfg(target_os = "none")]`.

/// Compute an even SPI BAUDR so that SCLK = `src_hz / BAUDR <= target_hz`.
/// DW SSI requires BAUDR even and >= 2.
pub fn baud_divider(src_hz: u32, target_hz: u32) -> u16 {
    if target_hz == 0 {
        return 0xFFFE;
    }
    let mut d = src_hz.div_ceil(target_hz);
    if d < 2 {
        d = 2;
    }
    if d & 1 == 1 {
        d += 1; // round up to even
    }
    if d > 0xFFFE {
        d = 0xFFFE;
    }
    d as u16
}

#[cfg(target_os = "none")]
mod hw {
    // DesignWare APB SPI register offsets (RK3588), same as spi_flash.rs.
    const CTRLR0: usize = 0x0000;
    const SSIENR: usize = 0x0008;
    const SER: usize = 0x0010;
    const BAUDR: usize = 0x0014;
    const SR: usize = 0x0028;
    const DR0: usize = 0x0060;

    const SR_BUSY: u32 = 1 << 0;
    const SR_TFNF: u32 = 1 << 1; // TX FIFO not full
    const SR_RFNE: u32 = 1 << 3; // RX FIFO not empty

    // CTRLR0: 8-bit data frame size, standard SPI frame, motorola mode 0.
    const CTRLR0_DFS_8: u32 = 7; // DFS field = 7 -> 8-bit
    const CTRLR0_SPI_FRF_STD: u32 = 0b00 << 21;

    pub struct SpiMaster {
        base: usize,
    }

    impl SpiMaster {
        pub fn new(base: usize) -> Self {
            Self { base }
        }

        #[inline(always)]
        unsafe fn r(&self, off: usize) -> u32 {
            ((self.base + off) as *const u32).read_volatile()
        }
        #[inline(always)]
        unsafe fn w(&self, off: usize, v: u32) {
            ((self.base + off) as *mut u32).write_volatile(v);
        }

        /// Configure the controller for 8-bit standard SPI mode 0 at the given
        /// BAUDR, then enable it. Must be called before `cs`/`xfer`.
        pub fn begin(&self, baudr: u16) {
            unsafe {
                self.w(SSIENR, 0); // must be disabled to write CTRLR0/BAUDR
                self.w(CTRLR0, CTRLR0_SPI_FRF_STD | CTRLR0_DFS_8);
                self.w(BAUDR, baudr as u32);
                self.w(SSIENR, 1);
            }
        }

        /// Assert (on=true) / deassert CS0.
        pub fn cs(&self, on: bool) {
            unsafe {
                self.w(SER, if on { 1 } else { 0 });
            }
        }

        /// Full-duplex transfer of one byte; returns the received byte.
        pub fn xfer(&self, tx: u8) -> u8 {
            unsafe {
                let mut g = 0usize;
                while self.r(SR) & SR_TFNF == 0 {
                    g += 1;
                    if g > 1_000_000 {
                        return 0xFF;
                    }
                    core::hint::spin_loop();
                }
                self.w(DR0, tx as u32);
                let mut g = 0usize;
                while self.r(SR) & SR_RFNE == 0 {
                    g += 1;
                    if g > 1_000_000 {
                        return 0xFF;
                    }
                    core::hint::spin_loop();
                }
                (self.r(DR0) & 0xFF) as u8
            }
        }

        /// Wait for the serialiser to drain, then disable the controller.
        pub fn end(&self) {
            unsafe {
                let mut g = 0usize;
                while self.r(SR) & SR_BUSY != 0 {
                    g += 1;
                    if g > 1_000_000 {
                        break;
                    }
                    core::hint::spin_loop();
                }
                self.w(SSIENR, 0);
            }
        }
    }
}

#[cfg(target_os = "none")]
pub use hw::SpiMaster;
```

Add to `src/drivers/mod.rs`:

```rust
pub mod spi_rk3588;
```

Add to `src/kernel/memory.rs` (near the RK3588 USB controller bases ~line 178):

```rust
/// SPI2 master controller (RK806 PMIC bus — VDD_GPU/DCDC-REG1 lives here).
pub const RK3588_SPI2_BASE: usize = 0xFEB2_0000;
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test-host spi_baud_divider`
Expected: PASS.

- [ ] **Step 5: Build bare-metal + host suite**

Run: `cargo check 2>&1 | tail -1` → `Finished`
Run: `cargo test-host 2>&1 | tail -3` → all pass.

- [ ] **Step 6: Commit (path-scoped)**

```bash
cd /path/to/nexusai-os
cargo fmt -- src/drivers/spi_rk3588.rs
git add src/drivers/spi_rk3588.rs src/drivers/mod.rs src/kernel/memory.rs tests/kernel_unit_tests.rs
git commit -m "$(cat <<'EOF'
feat(spi): minimal RK3588 SPI2 master for the RK806 PMIC bus

DW_apb_ssi 8-bit blocking transfer (mode 0, CS0) mirroring spi_flash.rs,
bound to SPI2 @0xFEB20000. Drives transactions on the rkbin-inherited
SPI2 setup (no clock/pinmux programming). Host-tested even BAUDR divider.

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>
EOF
)"
```

---

### Task 3: RK806 VDD_GPU enable + wire into `enable_vdd_gpu()`

The hardware-gated glue: an `Rk806` driver that writes BUCK1 vsel, enables DCDC1, waits the ramp, and verifies by readback; `cru_rk3588::enable_vdd_gpu()` calls it and returns a `Result`; `mali::power::bring_up` propagates failure. Builds under `mali-csf`; validated on silicon in Task 4.

**Files:**
- Modify: `src/drivers/rk806.rs` (add the `#[cfg(target_os = "none")]` MMIO section)
- Modify: `src/drivers/cru_rk3588.rs` (`enable_vdd_gpu` stub → real call, returns `Result<(), ()>`)
- Modify: `src/drivers/mali/power.rs` (propagate the `enable_vdd_gpu` result)

**Interfaces:**
- Consumes: `rk806::{write_frame, read_cmd, vdd_gpu_uv_to_vsel, RK806_POWER_EN0, RK806_BUCK1_ON_VSEL, RK806_DCDC1_ENABLE, VDD_GPU_NOMINAL_UV}` (Task 1); `spi_rk3588::SpiMaster` (Task 2); `kernel::memory::RK3588_SPI2_BASE` (Task 2).
- Produces: `#[cfg(target_os = "none")] rk806::enable_vdd_gpu_rail() -> Result<(), ()>`; `cru_rk3588::enable_vdd_gpu() -> Result<(), ()>`.

- [ ] **Step 1: Add the MMIO driver to `rk806.rs`**

Append to `src/drivers/rk806.rs` (after the pure section; all crate refs behind cfg):

```rust
#[cfg(target_os = "none")]
mod hw {
    use super::*;
    use crate::arch::aarch64;
    use crate::drivers::spi_rk3588::SpiMaster;
    use crate::kernel::memory::RK3588_SPI2_BASE;

    /// SCLK target for the RK806 (DTS spi-max-frequency = 1 MHz).
    const RK806_SCLK_HZ: u32 = 1_000_000;
    /// Conservative SPI2 source-clock assumption (worst case); a lower real
    /// source just yields a slower SCLK, which the RK806 tolerates. CONFIRM
    /// anchor — the real spiclk2 rate is set by rkbin/CRU.
    const SPI2_SRC_HZ_ASSUMED: u32 = 200_000_000;

    fn spi() -> SpiMaster {
        SpiMaster::new(RK3588_SPI2_BASE)
    }

    /// Write one RK806 register over SPI2 CS0.
    fn write_reg(spi: &SpiMaster, reg: u16, val: u8) {
        let frame = write_frame(reg, val);
        spi.cs(true);
        for b in frame {
            spi.xfer(b);
        }
        spi.cs(false);
    }

    /// Read one RK806 register over SPI2 CS0.
    fn read_reg(spi: &SpiMaster, reg: u16) -> u8 {
        let cmd = read_cmd(reg);
        spi.cs(true);
        for b in cmd {
            spi.xfer(b);
        }
        let v = spi.xfer(0x00);
        spi.cs(false);
        v
    }

    /// Enable the VDD_GPU rail (RK806 DCDC-REG1) at the nominal voltage and
    /// verify by readback. Fail-closed: any out-of-range vsel or readback
    /// mismatch returns Err (GPU stays off; software GLES unaffected).
    pub fn enable_vdd_gpu_rail() -> Result<(), ()> {
        let vsel = vdd_gpu_uv_to_vsel(VDD_GPU_NOMINAL_UV).ok_or(())?;
        let spi = spi();
        let baudr = crate::drivers::spi_rk3588::baud_divider(SPI2_SRC_HZ_ASSUMED, RK806_SCLK_HZ);
        spi.begin(baudr);

        write_reg(&spi, RK806_BUCK1_ON_VSEL, vsel);
        write_reg(&spi, RK806_POWER_EN0, RK806_DCDC1_ENABLE);

        // DTS enable-ramp-delay = 400 µs; wait generously before readback.
        aarch64::wait_cycles(aarch64::counter_frequency_hz() / 1000); // ~1 ms

        let vsel_rb = read_reg(&spi, RK806_BUCK1_ON_VSEL);
        let en_rb = read_reg(&spi, RK806_POWER_EN0);
        spi.end();

        // BUCK1 vsel must read back exactly; DCDC1 enable bit (bit0) must be set.
        if vsel_rb == vsel && (en_rb & 0x01) != 0 {
            Ok(())
        } else {
            Err(())
        }
    }
}

#[cfg(target_os = "none")]
pub use hw::enable_vdd_gpu_rail;
```

- [ ] **Step 2: Wire `cru_rk3588::enable_vdd_gpu()`**

In `src/drivers/cru_rk3588.rs`, replace the stub body (`src/drivers/cru_rk3588.rs:904`) and its signature:

```rust
/// Enable the VDD_GPU rail via the RK806 PMIC (DCDC-REG1) on SPI2.
///
/// MUST run before PD_GPU power-on (RK3588 "VDD before PD" trap). Returns
/// `Err(())` if the PMIC transaction or its readback verification fails; the
/// caller treats that as a GPU power-up failure (fail-closed).
pub fn enable_vdd_gpu() -> Result<(), ()> {
    #[cfg(target_os = "none")]
    {
        crate::drivers::rk806::enable_vdd_gpu_rail()
    }
    #[cfg(not(target_os = "none"))]
    {
        Ok(())
    }
}
```

- [ ] **Step 3: Propagate the result in `mali::power::bring_up`**

In `src/drivers/mali/power.rs`, replace the stub call (`cru_rk3588::enable_vdd_gpu();` ~line 82) with:

```rust
    if cru_rk3588::enable_vdd_gpu().is_err() {
        uart.write_line("mali: ERROR — VDD_GPU enable failed (RK806/SPI2)");
        return Err(MaliError::PowerTimeout);
    }
```

- [ ] **Step 4: Build all configs**

Run: `cargo check 2>&1 | tail -1` → `Finished`
Run: `cargo check --features mali-csf 2>&1 | tail -1` → `Finished` (the MMIO path compiles)
Run: `cargo check --features soc-rk3588 2>&1 | tail -1` → `Finished`

- [ ] **Step 5: Host tests (no regression)**

Run: `cargo test-host 2>&1 | tail -3`
Expected: all pass (the Task 1/2 pure tests still green; MMIO is not host-compiled).

- [ ] **Step 6: Commit (path-scoped)**

```bash
cd /path/to/nexusai-os
cargo fmt -- src/drivers/rk806.rs src/drivers/cru_rk3588.rs src/drivers/mali/power.rs
git add src/drivers/rk806.rs src/drivers/cru_rk3588.rs src/drivers/mali/power.rs
git commit -m "$(cat <<'EOF'
feat(rk806): enable VDD_GPU (DCDC1) over SPI2 + wire into mali bring-up

enable_vdd_gpu() now programs RK806 BUCK1 vsel (0.8V) + enables DCDC1 over
SPI2 and verifies by readback (fail-closed). mali::power::bring_up
propagates failure as PowerTimeout. Replaces the no-op PMIC stub.
HARDWARE-UNVERIFIED (validated by the on-silicon M0 self-test).

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>
EOF
)"
```

---

### Task 4: On-silicon M0 integration test (operator-driven)

The acceptance gate. No host substitute.

**Files:** none (build + flash + observe).

- [ ] **Step 1: Build the mali-csf BL31 image**

The board bundle must pull in `mali-csf` so the M0 self-test compiles in. Build the BL31 SMP image with the mali-csf feature added:

Run: `make image-orangepi-5b-bl31 BOARD_FEATURE=board-orangepi-5b EXTRA_FEATURES=mali-csf` (if the Makefile lacks an `EXTRA_FEATURES` hook, temporarily add `mali-csf` to the `board-orangepi-5b` feature list in `Cargo.toml` for this build, then revert — note it in the report).
Expected: image builds.

- [ ] **Step 2: Flash**

Run (operator): `make flash-skeleton SKEL_DISK=/dev/rdiskN SKEL_IMG=.state/rk3588-boot/nexusai-5b-bl31.img`

- [ ] **Step 3: Boot and read the M0 self-test output (UART2 @ 1.5M)**

Confirm:
- `mali: bring-up — enabling VDD_GPU regulator` (no `VDD_GPU enable failed` line → the RK806 readback verified).
- `mali: bring-up — powering PD_GPU` proceeds (no `PD_GPU power-on timed out`).
- **The M0 `soft_reset` no longer times out** — the GPU acknowledges reset (this is the DoD).

- [ ] **Step 4: DoD gate — interpret the result**

- If VDD_GPU readback fails (`VDD_GPU enable failed`): the rkbin-inherited SPI2 assumption was wrong — the follow-up is explicit SPI2 clock/pinmux bring-up (pin the CLKGATE/BUS_IOC bits from the RK3588 TRM). Do NOT fake success.
- If VDD_GPU succeeds but `soft_reset` still times out: VDD_GPU was not the only blocker — the follow-up is the PD_GPU domain / clock / CSF-firmware path (separate sub-project, as the spec anticipated).
- If `soft_reset` succeeds: this sub-project is DONE; the GPU powers on silicon.

- [ ] **Step 5: Record the result in memory**

Update the project memory with the on-silicon outcome (VDD_GPU verified? soft_reset pass/fail?) so the next session has ground truth.

---

## Self-Review

**Spec coverage:**
- §2.1 SPI2 bring-up + transfer → Task 2 ✅ (transfer; clocks/pinmux deferred per the rkbin-inherited refinement — documented in Global Constraints + Task 4 Step 4, a conscious deviation from the spec's "ungate + pinmux", justified by the rkbin-drives-RK806 finding).
- §2.2 `rk806.rs` regmap → Task 1 (frames) + Task 3 (write_reg/read_reg) ✅
- §2.3 VDD_GPU op (vsel + enable + ramp + readback) → Task 1 (vsel) + Task 3 (`enable_vdd_gpu_rail`) ✅
- §2.4 wiring into `enable_vdd_gpu` + propagation → Task 3 ✅
- §3 fail-closed (out-of-range/timeout/readback → Err, no panic) → Task 3 (`ok_or(())`, readback gate, no panic) ✅
- §4 host tests (frames, vsel, enable value, baud) → Task 1 + Task 2 ✅; on-device M0 DoD → Task 4 ✅
- §6 scope: M1 explicitly out — no task implements rendering ✅

**Placeholder scan:** No TBD/TODO. The `SPI2_SRC_HZ_ASSUMED` and the rkbin-inherited clocks/pinmux are explicit, justified assumptions with a documented on-silicon check + named follow-up (not vague placeholders). The Task 4 `EXTRA_FEATURES` fallback gives a concrete alternative (edit Cargo.toml + revert).

**Type consistency:** `enable_vdd_gpu() -> Result<(), ()>` is defined in Task 3 and consumed identically in `power.rs` (Task 3 Step 3). `enable_vdd_gpu_rail() -> Result<(), ()>`, `SpiMaster::{new,begin,cs,xfer,end}`, `baud_divider(u32,u32)->u16`, `write_frame`/`read_cmd`/`vdd_gpu_uv_to_vsel`, and the consts match across tasks. `RK3588_SPI2_BASE` defined in Task 2, used in Task 3.
