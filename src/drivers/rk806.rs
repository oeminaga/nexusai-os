//! RK806 PMIC register map + `VDD_GPU` (DCDC-REG1) enablement.
//!
//! The RK806 on the Orange Pi 5B is on SPI2 (`/spi@feb20000/pmic@0`), CS0.
//! `VDD_GPU` = DCDC-REG1 ("`vdd_gpu_s0`"), 0.55–0.95 V. This module owns the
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
/// BUCK1 (`VDD_GPU`) "on" voltage-select register (vsel mask 0xff).
pub const RK806_BUCK1_ON_VSEL: u16 = 0x001A;
/// Enable DCDC1: `ENABLE_MASK(0)` = BIT(0)|BIT(4) — high nibble is the
/// per-bit write-mask, low nibble the value.
pub const RK806_DCDC1_ENABLE: u8 = 0x11;

/// `VDD_GPU` hardware window (Orange Pi 5B DTS dcdc-reg1).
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

/// Encode a `VDD_GPU` microvolt target to an RK806 BUCK1 vsel (range 1).
/// Returns `None` outside the DTS-permitted 0.55–0.95 V window (fail-closed —
/// never program a wild vsel).
pub fn vdd_gpu_uv_to_vsel(uv: u32) -> Option<u8> {
    if !(VDD_GPU_MIN_UV..=VDD_GPU_MAX_UV).contains(&uv) {
        return None;
    }
    Some(((uv - BUCK_RANGE1_BASE_UV) / BUCK_RANGE1_STEP_UV) as u8)
}

/// PLDO5 "on" voltage-select register — `vccio_sd_s0`, the SD-card IO rail
/// (vqmmc) on the Orange Pi 5 family (`pldo-reg5` in the board DTS).
/// Register + encoding from mainline `drivers/regulator/rk808-regulator.c`:
/// `RK806_PLDO5_ON_VSEL = 0x52`, `rk806_ldo_voltage_ranges` =
/// 500 mV + sel × 12.5 mV for sel 0..=231 (500 mV – 3.4 V).
pub const RK806_PLDO5_ON_VSEL: u16 = 0x0052;

const LDO_RANGE_BASE_UV: u32 = 500_000;
const LDO_RANGE_STEP_UV: u32 = 12_500;
const LDO_RANGE_MAX_SEL: u32 = 231;

/// SD IO-rail targets for the UHS signal-voltage switch.
pub const VCCIO_SD_3V3_UV: u32 = 3_300_000;
pub const VCCIO_SD_1V8_UV: u32 = 1_800_000;

/// Encode an LDO microvolt target to an RK806 PLDO vsel.  Fail-closed on
/// anything outside the linear range or off the 12.5 mV grid ends.
pub fn pldo_uv_to_vsel(uv: u32) -> Option<u8> {
    if uv < LDO_RANGE_BASE_UV {
        return None;
    }
    let sel = (uv - LDO_RANGE_BASE_UV) / LDO_RANGE_STEP_UV;
    if sel > LDO_RANGE_MAX_SEL {
        return None;
    }
    Some(sel as u8)
}

/// Chip identification registers (`include/linux/mfd/rk808.h`:
/// `RK806_CHIP_NAME = 0x5A`, `RK806_CHIP_VER = 0x5B`; `drivers/mfd/rk8xx-core.c`
/// reads both, forms `name << 8 | ver` and masks with `RK8XX_ID_MSK = 0xFFF0`
/// before comparing against `RK806_ID = 0x8060`).  The earlier 0x17 probe was
/// NOT an id register — it could never prove a good read (SOAK-10 step 2).
pub const RK806_CHIP_NAME: u16 = 0x005A;
pub const RK806_CHIP_VER: u16 = 0x005B;
pub const RK806_ID: u16 = 0x8060;
pub const RK8XX_ID_MSK: u16 = 0xFFF0;

/// True iff `(name, ver)` read back from the chip identifies an RK806
/// (low nibble of `CHIP_VER` is the silicon revision and is masked off).
/// 0x00/0x00 (dead MISO) and 0xFF/0xFF (RX never filled) both fail.
pub fn chip_id_ok(name: u8, ver: u8) -> bool {
    ((u16::from(name) << 8) | u16::from(ver)) & RK8XX_ID_MSK == RK806_ID
}

/// How the RK806 read reply is clocked in — SOAK-10 hypothesis (b).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Framing {
    /// One 4-byte full-duplex frame `[cmd, lo, hi, 0x00]`, reply in byte 3
    /// (what production used before SOAK-10).
    FullDuplex,
    /// Mainline `spi_write_then_read`: 3-byte TX-only phase, then an RX-only
    /// phase with MOSI idle and CS held.
    WriteThenRead,
}

/// One cell of the `pmic diag` matrix.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct DiagVariant {
    pub framing: Framing,
    pub cfg: crate::drivers::spi_rk3588::SpiConfig,
}

/// Index into `diag_variants()` that production reads use.
///
/// ROOT CAUSE (board 2026-10-16, `pmic diag`): all 16 full-duplex cells read
/// 0x00 for `CHIP_NAME/CHIP_VER/BUCK2` while all 16 write-then-read cells
/// returned 0x80/0x62/0x28 — independent of SPI mode, RX sample delay and
/// SCLK.  The RK806 does not drive MISO while MOSI is still being clocked
/// in the same frame; mainline's `spi_write_then_read` shape (TX-only
/// command, then RX-only with MOSI idle, CS held) is required.  Cell 16 =
/// write-then-read, mode 0, rsd 0, 1 MHz (the DTS `spi-max-frequency`).
pub const PRODUCTION_VARIANT: u8 = 16;

/// The `pmic diag` sweep: {full-duplex, write-then-read} × {rsd 0..=3} ×
/// {mode 0, 3} × {1 MHz, 100 kHz} = 32 variants, the pre-SOAK-10 framing
/// first so lines 1–16 reproduce the historical symptom as regression
/// evidence.  Order: framing (outer) → sclk → mode → rsd (inner).
pub fn diag_variants() -> [DiagVariant; 32] {
    use crate::drivers::spi_rk3588::SpiConfig;
    let mut out = [DiagVariant {
        framing: Framing::FullDuplex,
        cfg: SpiConfig::RK806_DEFAULT,
    }; 32];
    let mut i = 0;
    for framing in [Framing::FullDuplex, Framing::WriteThenRead] {
        for sclk_hz in [1_000_000u32, 100_000] {
            for mode in [0u8, 3] {
                for rsd in 0u8..=3 {
                    out[i] = DiagVariant {
                        framing,
                        cfg: SpiConfig { mode, rsd, sclk_hz },
                    };
                    i += 1;
                }
            }
        }
    }
    out
}

#[cfg(target_os = "none")]
mod hw {
    use super::{
        chip_id_ok, diag_variants, pldo_uv_to_vsel, read_cmd, vdd_gpu_uv_to_vsel, write_frame,
        DiagVariant, Framing, PRODUCTION_VARIANT, RK806_BUCK1_ON_VSEL, RK806_CHIP_NAME,
        RK806_CHIP_VER, RK806_DCDC1_ENABLE, RK806_PLDO5_ON_VSEL, RK806_POWER_EN0,
        VDD_GPU_NOMINAL_UV,
    };
    use crate::arch::aarch64;
    use crate::drivers::spi_rk3588::{with_spi, SpiMaster};
    use crate::kernel::memory::RK3588_SPI2_BASE;

    /// SCLK target for the RK806 (DTS spi-max-frequency = 1 MHz).
    const RK806_SCLK_HZ: u32 = 1_000_000;
    /// SPI2 functional-clock source. We program `CLK_SPI2`'s mux to 200 MHz in
    /// `cru_rk3588::enable_spi2_clocks()` (called below), so this is the real
    /// source rate, not an assumption — the BAUDR divider derives ~1 MHz SCLK.
    const SPI2_SRC_HZ_ASSUMED: u32 = 200_000_000;

    /// Run `f` on SPI2 under the shared per-controller lock (hw-bus task 4,
    /// 2026-11-04: apps can now reach SPI0/4 and SPI2 through `with_spi`; the
    /// PMIC takes the same lock so an app transfer can never interleave with a
    /// rail write).  `None` = lock not acquired within 50 ms (Busy).  The
    /// register-level sequence inside `f` is exactly the board-verified
    /// SOAK-10 one; no function below nests `on_spi2` (IEC 62304 §5.5.2).
    fn on_spi2<R>(f: impl FnOnce(&SpiMaster) -> R) -> Option<R> {
        with_spi(RK3588_SPI2_BASE, f).ok()
    }

    /// Write one RK806 register over SPI2 CS0 (one 4-byte transaction).
    fn write_reg(spi: &SpiMaster, baudr: u16, reg: u16, val: u8) {
        let tx = write_frame(reg, val); // [cmd, reg_lo, reg_hi, val]
        let mut rx = [0u8; 4];
        spi.transfer(0, baudr, &tx, &mut rx);
    }

    /// Index into `diag_variants()` that `read_reg` uses; boots at
    /// `PRODUCTION_VARIANT` (write-then-read, board-verified 2026-10-16).
    /// `pmic diag` re-promotes the first variant whose `CHIP_NAME/CHIP_VER`
    /// pass `chip_id_ok`, so a future board revision that needs a different
    /// cell still gets a working read for that boot.
    pub static ACTIVE_VARIANT: core::sync::atomic::AtomicU8 =
        core::sync::atomic::AtomicU8::new(PRODUCTION_VARIANT);

    fn active_variant() -> DiagVariant {
        let vs = diag_variants();
        let i = ACTIVE_VARIANT.load(core::sync::atomic::Ordering::Relaxed) as usize;
        vs[i.min(vs.len() - 1)]
    }

    /// Read one RK806 register with an explicit framing/mode/rsd/sclk.
    /// Returns `(byte, peak_txflr, busy_cleared)`; `byte` is 0xFF when the RX
    /// FIFO never filled (dead link) — distinct from 0x00 = MISO sampled low.
    fn read_reg_variant(spi: &SpiMaster, v: &DiagVariant, reg: u16) -> (u8, u32, bool) {
        let baudr = crate::drivers::spi_rk3588::baud_divider(SPI2_SRC_HZ_ASSUMED, v.cfg.sclk_hz);
        let c = read_cmd(reg); // [cmd, reg_lo, reg_hi]
        match v.framing {
            Framing::FullDuplex => {
                let tx = [c[0], c[1], c[2], 0x00];
                let mut rx = [0xFFu8; 4];
                let (p, b) = spi.transfer_cfg(0, baudr, v.cfg, &tx, &mut rx);
                (rx[3], p, b)
            }
            Framing::WriteThenRead => {
                let mut rx = [0xFFu8; 1];
                let (p, b) = spi.write_then_read(0, baudr, v.cfg, &c, &mut rx);
                (rx[0], p, b)
            }
        }
    }

    /// Read one RK806 register over SPI2 CS0 using the active variant
    /// (see `ACTIVE_VARIANT`).  `baudr` is kept in the signature for the
    /// write-side callers' symmetry but the variant's own SCLK wins.
    fn read_reg(spi: &SpiMaster, _baudr: u16, reg: u16) -> u8 {
        read_reg_variant(spi, &active_variant(), reg).0
    }

    /// SPI2 bring-up for the RK806 bus — the ONE copy (SOAK-10 step 1; the
    /// four earlier inline copies drifted: `set_vdd_cpu_lit_uv*` applied the
    /// mux but never the pull/drive config, so its MISO depended on the GPU or
    /// SD path having run first — hypothesis (a)).  Idempotent HIWORD writes.
    ///
    /// ROOT-CAUSE FIX (2026-06-20): rkbin does NOT leave SPI2 clocked for the
    /// kernel. Ungate `PCLK_SPI2` + `CLK_SPI2` and select the 200 MHz source so the
    /// controller actually shifts. Without this the FIFO never drains: MOSI
    /// stays idle (writes never reach the RK806) and reads return 0x00 from an
    /// empty RX FIFO — exactly the on-silicon symptom. Register values from
    /// mainline `drivers/clk/rockchip/clk-rk3588.c` (main CRU @ `0xFD7C_0000)`:
    ///   `PCLK_SPI2` = `CLKGATE_CON(14)` bit 8;  `CLK_SPI2` = `CLKGATE_CON(14)` bit 13,
    ///   source mux `CLKSEL_CON(59)`[7:6] (0=200M, 1=150M, 2=24M → select 200M).
    /// Rockchip CRU is hiword-masked: upper 16 bits enable writing the low bits;
    /// a gate bit = 0 means ungated.
    ///
    /// Pinmux: on-silicon dump showed `GPIO0A_SEL_H` (`PMU1_IOC+0x04`) = 0x0021
    /// (A5=func2, A6=func0) and `GPIO0B_SEL_L` (+0x08) = 0x0000 (B1=B3=func0) —
    /// i.e. the SPI2 pins were NOT muxed, so MISO read low (0x00). Standard
    /// rockchip `PMU1_IOC` layout: `GPIO0A_SEL_L@0x00`, `SEL_H@0x04`, `GPIO0B_SEL_L@0x08`;
    /// 4 bits/pin; hiword write-enable mask. SPI2-m2 (DTS spi2m2): A5/A6/B3
    /// (clk/mosi/miso) + B1 (cs0), all func 1.
    ///
    /// Pin CONFIG the kernel pinctrl driver applies (spi2m2 pins all use
    /// `pcfg-pull-up-drv-level-1`: bias-pull-up + drive-strength level 1).
    /// Without the pull-up, MISO (`GPIO0_B3`) floats/reads low, and weak default
    /// drive can leave CLK/MOSI marginal. Register math from mainline
    /// `pinctrl-rockchip.c` rk3588 tables (`PMU1_IOC` @ `0xFD5F_0000`), all four
    /// pins in GPIO0:
    ///   DRIVE (4 bits/pin, level 1): A4-A7 @ +0x14, B0-B3 @ +0x18
    ///     A5 [7:4], A6 [11:8]; B1 [7:4], B3 [15:12]
    ///   PULL  (2 bits/pin, 0b01 = pull-up): A0-A7 @ +0x20, B0-B7 @ +0x24
    ///     A5 [11:10], A6 [13:12]; B1 [3:2], B3 [7:6]
    pub fn spi2_bringup() {
        unsafe {
            let cru = 0xFD7C_0000usize;
            // CLKSEL_CON(59) = 0x300 + 59*4 = 0x3EC: mux [7:6] = 0 (200 MHz).
            ((cru + 0x3EC) as *mut u32).write_volatile((0b11u32 << 6) << 16);
            // CLKGATE_CON(14) = 0x800 + 14*4 = 0x838: ungate bit 8 (PCLK) + bit 13 (CLK).
            ((cru + 0x838) as *mut u32).write_volatile((1u32 << (8 + 16)) | (1u32 << (13 + 16)));

            let pmu1_ioc = 0xFD5F_0000usize;
            // GPIO0A_SEL_H: A5 [7:4]=1, A6 [11:8]=1.
            ((pmu1_ioc + 0x04) as *mut u32).write_volatile((0x0FF0u32 << 16) | 0x0110);
            // GPIO0B_SEL_L: B1 [7:4]=1, B3 [15:12]=1.
            ((pmu1_ioc + 0x08) as *mut u32).write_volatile((0xF0F0u32 << 16) | 0x1010);
            // DRIVE: A5+A6 (clk/mosi) level 1.
            ((pmu1_ioc + 0x14) as *mut u32).write_volatile((0x0FF0u32 << 16) | 0x0110);
            // DRIVE: B1+B3 (cs0/miso) level 1.
            ((pmu1_ioc + 0x18) as *mut u32).write_volatile((0xF0F0u32 << 16) | 0x1010);
            // PULL: A5+A6 (clk/mosi) pull-up (0b01).
            ((pmu1_ioc + 0x20) as *mut u32).write_volatile((0x3C00u32 << 16) | 0x1400);
            // PULL: B1+B3 (cs0/miso) pull-up (0b01).
            ((pmu1_ioc + 0x24) as *mut u32).write_volatile((0x00CCu32 << 16) | 0x0044);
        }
    }

    /// Dump the `PMU1_IOC` mux/drive/pull registers `spi2_bringup` wrote, so a
    /// boot log shows the config took (kept from the original bring-up).
    fn print_pinctrl(uart: &mut crate::drivers::uart::Uart) {
        unsafe {
            let pmu1_ioc = 0xFD5F_0000usize;
            let a = ((pmu1_ioc + 0x04) as *const u32).read_volatile();
            let b = ((pmu1_ioc + 0x08) as *const u32).read_volatile();
            uart.write(b"  rk806/pinmux: SPI2-m2 -> func1; GPIO0A_SEL_H=0x");
            uart.write_hex_u64(u64::from(a));
            uart.write(b" GPIO0B_SEL_L=0x");
            uart.write_hex_u64(u64::from(b));
            uart.write_line("");
            let dsa = ((pmu1_ioc + 0x14) as *const u32).read_volatile();
            let dsb = ((pmu1_ioc + 0x18) as *const u32).read_volatile();
            let pua = ((pmu1_ioc + 0x20) as *const u32).read_volatile();
            let pub_ = ((pmu1_ioc + 0x24) as *const u32).read_volatile();
            uart.write(b"  rk806/pincfg: DRV_A=0x");
            uart.write_hex_u64(u64::from(dsa));
            uart.write(b" DRV_B=0x");
            uart.write_hex_u64(u64::from(dsb));
            uart.write(b" PULL_A=0x");
            uart.write_hex_u64(u64::from(pua));
            uart.write(b" PULL_B=0x");
            uart.write_hex_u64(u64::from(pub_));
            uart.write_line("");
        }
    }

    /// Level of the MISO pad (`GPIO0_B3` = bank 0 pin 11) with CS idle, read
    /// from GPIO0 `EXT_PORT` (GPIO0 @ `0xFD8A_0000` + 0x70, mainline
    /// `gpio-rockchip.c` v2 `ext_port`; same register `gpio_rk3588::read_pin`
    /// uses — read directly here because that module is display-feature-gated).
    /// Board 2026-10-16: reads 0 even though write-then-read works, so the
    /// RK806 actively drives MISO low when idle rather than tri-stating; a
    /// 0 here is NOT evidence of a board-level short.  Only informational.
    fn miso_pad_level() -> bool {
        let v = unsafe { ((0xFD8A_0000usize + 0x70) as *const u32).read_volatile() };
        v & (1 << 11) != 0
    }

    /// `pmic diag`: sweep every `diag_variants()` cell, print raw `CHIP_NAME` /
    /// `CHIP_VER` / `BUCK2_ON_VSEL` bytes plus shifter health, and promote the
    /// first cell that passes `chip_id_ok` to `ACTIVE_VARIANT`.  Read-only on
    /// the PMIC (no writes), safe to run any time.
    pub fn diag(uart: &mut crate::drivers::uart::Uart) {
        spi2_bringup();
        print_pinctrl(uart);
        uart.write(b"pmic diag: gpio0_b3_idle=");
        uart.write_dec(u32::from(miso_pad_level()));
        uart.write_line(" (informational: RK806 drives MISO low when idle, 0 is normal)");
        let r = on_spi2(|spi| {
            let vs = diag_variants();
            let mut winner: Option<usize> = None;
            for (i, v) in vs.iter().enumerate() {
                let (name, p1, b1) = read_reg_variant(spi, v, RK806_CHIP_NAME);
                let (ver, _, _) = read_reg_variant(spi, v, RK806_CHIP_VER);
                let (b2, _, _) = read_reg_variant(spi, v, RK806_BUCK2_ON_VSEL_REG);
                let ok = chip_id_ok(name, ver);
                uart.write(b"  v");
                uart.write_dec(i as u32);
                uart.write(match v.framing {
                    Framing::FullDuplex => b" fdx ",
                    Framing::WriteThenRead => b" wtr ",
                });
                uart.write(b"mode=");
                uart.write_dec(u32::from(v.cfg.mode));
                uart.write(b" rsd=");
                uart.write_dec(u32::from(v.cfg.rsd));
                uart.write(b" sclk=");
                uart.write_dec(v.cfg.sclk_hz / 1000);
                uart.write(b"k name=0x");
                uart.write_hex_u64(u64::from(name));
                uart.write(b" ver=0x");
                uart.write_hex_u64(u64::from(ver));
                uart.write(b" buck2=0x");
                uart.write_hex_u64(u64::from(b2));
                uart.write(b" peak_txflr=");
                uart.write_dec(p1);
                uart.write(b" busy_cleared=");
                uart.write_dec(u32::from(b1));
                uart.write_line(if ok { "  <== chip_id_ok" } else { "" });
                if ok && winner.is_none() {
                    winner = Some(i);
                }
            }
            match winner {
                Some(i) => {
                    ACTIVE_VARIANT.store(i as u8, core::sync::atomic::Ordering::Relaxed);
                    uart.write(b"pmic diag: readback=verified variant=");
                    uart.write_dec(i as u32);
                    uart.write_line(" (promoted to read_reg default for this boot)");
                }
                None => {
                    uart.write_line("pmic diag: readback=dead (no variant returned the RK806 id)")
                }
            }
        });
        if r.is_none() {
            uart.write_line("pmic diag: SPI2 busy (lock timeout)");
        }
    }

    /// `pmic status`: one id read on the active variant.
    pub fn status(uart: &mut crate::drivers::uart::Uart) {
        spi2_bringup();
        let r = on_spi2(|spi| {
            let v = active_variant();
            let (name, p, b) = read_reg_variant(spi, &v, RK806_CHIP_NAME);
            let (ver, _, _) = read_reg_variant(spi, &v, RK806_CHIP_VER);
            uart.write(b"pmic: variant=");
            uart.write_dec(u32::from(
                ACTIVE_VARIANT.load(core::sync::atomic::Ordering::Relaxed),
            ));
            uart.write(b" name=0x");
            uart.write_hex_u64(u64::from(name));
            uart.write(b" ver=0x");
            uart.write_hex_u64(u64::from(ver));
            uart.write(b" peak_txflr=");
            uart.write_dec(p);
            uart.write(b" busy_cleared=");
            uart.write_dec(u32::from(b));
            uart.write_line(if chip_id_ok(name, ver) {
                " readback=verified"
            } else {
                " readback=dead (run `pmic diag`)"
            });
        });
        if r.is_none() {
            uart.write_line("pmic: SPI2 busy (lock timeout)");
        }
    }

    /// Enable the `VDD_GPU` rail (RK806 DCDC-REG1) at the nominal voltage and
    /// verify by readback. Fail-closed: any out-of-range vsel or readback
    /// mismatch returns Err (GPU stays off; software GLES unaffected).
    pub fn enable_vdd_gpu_rail(uart: &mut crate::drivers::uart::Uart) -> Result<(), ()> {
        let vsel = vdd_gpu_uv_to_vsel(VDD_GPU_NOMINAL_UV).ok_or(())?;

        // Clocks + pinmux + pin config (see `spi2_bringup`); dump so the boot
        // log shows the config took.
        spi2_bringup();
        print_pinctrl(uart);

        let r = on_spi2(|spi| {
            let baudr =
                crate::drivers::spi_rk3588::baud_divider(SPI2_SRC_HZ_ASSUMED, RK806_SCLK_HZ);

            write_reg(spi, baudr, RK806_BUCK1_ON_VSEL, vsel);
            write_reg(spi, baudr, RK806_POWER_EN0, RK806_DCDC1_ENABLE);

            // DTS enable-ramp-delay = 400 µs; wait generously before readback.
            aarch64::wait_cycles(aarch64::counter_frequency_hz() / 1000); // ~1 ms

            let vsel_rb = read_reg(spi, baudr, RK806_BUCK1_ON_VSEL);
            let en_rb = read_reg(spi, baudr, RK806_POWER_EN0);
            // Id probe (CHIP_NAME/CHIP_VER, SOAK-10 — the old 0x17 read was not an
            // id register): distinguishes a dead SPI2 link (rx stays 0xFF) from
            // MISO-low (0x00) from a genuine read (`chip_id_ok`).  The diagnostic
            // transfer also captures FIFO/shifter health: if peak_txflr stays
            // pinned and busy never clears, the SPI2 functional clock is still gated.
            let v = active_variant();
            let (chip_name, peak_tx, busy_cleared) = read_reg_variant(spi, &v, RK806_CHIP_NAME);
            let (chip_ver, _, _) = read_reg_variant(spi, &v, RK806_CHIP_VER);

            // Diagnostic: surface the raw readbacks so the failure mode is visible.
            uart.write(b"  rk806/spi2: baudr=");
            uart.write_dec(u32::from(baudr));
            uart.write(b" vsel_w=0x");
            uart.write_hex_u64(u64::from(vsel));
            uart.write(b" vsel_rb=0x");
            uart.write_hex_u64(u64::from(vsel_rb));
            uart.write(b" en_rb=0x");
            uart.write_hex_u64(u64::from(en_rb));
            uart.write(b" chip_name=0x");
            uart.write_hex_u64(u64::from(chip_name));
            uart.write(b" chip_ver=0x");
            uart.write_hex_u64(u64::from(chip_ver));
            uart.write(b" id_ok=");
            uart.write_dec(u32::from(chip_id_ok(chip_name, chip_ver)));
            uart.write(b" peak_txflr=");
            uart.write_dec(peak_tx);
            uart.write(b" busy_cleared=");
            uart.write_dec(u32::from(busy_cleared));
            uart.write_line("");

            // BUCK1 vsel must read back exactly; DCDC1 enable bit (bit0) must be set.
            if vsel_rb == vsel && (en_rb & 0x01) != 0 {
                Ok(())
            } else {
                Err(())
            }
        });
        r.unwrap_or(Err(()))
    }

    /// Set the SD IO rail (`vccio_sd_s0` = PLDO5) voltage — the vqmmc leg of
    /// the SD UHS signal-voltage switch (mirrors what
    /// `mmc_regulator_set_vqmmc` does through the regulator framework; the
    /// rail is already enabled/boot-on, only VSEL changes).  Reuses the same
    /// SPI2 clock-ungate + pinmux bring-up as `enable_vdd_gpu_rail` (HIWORD
    /// writes, idempotent).  Verifies by readback; ramp is 12.5 mV/µs per
    /// the DTS `regulator-ramp-delay`, so the 1.5 V swing settles in ~120 µs
    /// — we wait ~1 ms.
    pub fn set_vccio_sd_uv(uv: u32) -> Result<(), ()> {
        let vsel = pldo_uv_to_vsel(uv).ok_or(())?;

        // SPI2 clocks + SPI2-m2 pinmux/pincfg; repeated here because the GPU
        // rail may not have been brought up yet.
        spi2_bringup();

        let r = on_spi2(|spi| {
            let baudr =
                crate::drivers::spi_rk3588::baud_divider(SPI2_SRC_HZ_ASSUMED, RK806_SCLK_HZ);
            write_reg(spi, baudr, RK806_PLDO5_ON_VSEL, vsel);
            aarch64::wait_cycles(aarch64::counter_frequency_hz() / 1000); // ~1 ms
                                                                          // Diagnostic readback: also capture whether the controller actually
                                                                          // shifted (peak TX FIFO level rises then drains; busy clears) — the
                                                                          // discriminator between "SPI2 not shifting" (clock/pinmux) and
                                                                          // "slave silent" (MISO low) when the verify fails.
            let c = read_cmd(RK806_PLDO5_ON_VSEL);
            let tx = [c[0], c[1], c[2], 0x00];
            let mut rx = [0xFFu8; 4];
            let (peak_tx, busy_cleared) = spi.transfer_diag(0, baudr, &tx, &mut rx);
            let rb = rx[3];
            LAST_PLDO5_READBACK.store(rb, core::sync::atomic::Ordering::Relaxed);
            LAST_PLDO5_PEAK_TX.store(
                peak_tx.min(255) as u8,
                core::sync::atomic::Ordering::Relaxed,
            );
            LAST_PLDO5_BUSY_CLEARED.store(busy_cleared, core::sync::atomic::Ordering::Relaxed);
            // Return the readback-verify result, but NOT as a hard gate for the
            // SD path: on this board MISO reads 0 while the controller
            // demonstrably shifts (peak_tx>0, busy_cleared=1), i.e. the write
            // (MOSI) reaches the RK806 but the read leg is dead.  `Ok` iff the
            // readback matched; the SD UHS caller uses the `_best_effort`
            // wrapper below so a dead MISO cannot veto a working write — the
            // card's DAT-release handshake is the real arbiter there.
            if rb == vsel && busy_cleared {
                Ok(())
            } else {
                Err(())
            }
        });
        // 2026-11-04 (review fix, fail-closed): on Busy nothing was written, so
        // reset the forensics statics that `set_vccio_sd_uv_best_effort` reads;
        // otherwise a stale success from an earlier call would report "shifted"
        // on the SD UHS voltage-switch path.
        if r.is_none() {
            LAST_PLDO5_BUSY_CLEARED.store(false, core::sync::atomic::Ordering::Relaxed);
            LAST_PLDO5_PEAK_TX.store(0, core::sync::atomic::Ordering::Relaxed);
            LAST_PLDO5_READBACK.store(0xFF, core::sync::atomic::Ordering::Relaxed);
        }
        r.unwrap_or(Err(()))
    }

    /// Write `vccio_sd` (PLDO5) and return whether the SPI controller
    /// actually shifted the frame (peak TX FIFO rose then drained, busy
    /// cleared) — NOT whether the MISO readback matched.  For the SD UHS
    /// voltage switch, where a broken MISO must not block a working write:
    /// if this returns true the rail was (best-effort) commanded to `uv`
    /// and the caller relies on the SD DAT-release handshake to confirm the
    /// switch actually took.  Returns false only when the controller never
    /// shifted (clock/pinmux dead) — in which case the write cannot have
    /// reached the chip and UHS should abort.
    pub fn set_vccio_sd_uv_best_effort(uv: u32) -> bool {
        let _ = set_vccio_sd_uv(uv);
        LAST_PLDO5_BUSY_CLEARED.load(core::sync::atomic::Ordering::Relaxed)
            && LAST_PLDO5_PEAK_TX.load(core::sync::atomic::Ordering::Relaxed) > 0
    }

    /// `vdd_cpu_lit_s0` (RK806 DCDC-REG2, `BUCK2_ON_VSEL` = 0x1B per rk808.h;
    /// buck range 1: 500 mV + sel x 6.25 mV) — the A55 little-cluster core
    /// rail on the Orange Pi 5 family (DTS window 550-950 mV, ramp
    /// 12500 uV/us).  Set + readback-verify; ONLY raises: refuses any
    /// target below the DTS floor or above the ceiling.
    pub fn set_vdd_cpu_lit_uv(uv: u32) -> Result<(), ()> {
        if !(550_000..=950_000).contains(&uv) {
            return Err(());
        }
        let vsel = ((uv - 500_000) / 6_250) as u8;
        // Same SPI2 bring-up as the other rails (idempotent; now includes the
        // pull/drive config this path used to skip).
        spi2_bringup();
        let r = on_spi2(|spi| {
            let baudr =
                crate::drivers::spi_rk3588::baud_divider(SPI2_SRC_HZ_ASSUMED, RK806_SCLK_HZ);
            // Never LOWER the rail here: read current first.
            let cur = read_reg(spi, baudr, RK806_BUCK2_ON_VSEL_REG);
            if cur != 0xFF && cur >= vsel {
                return Ok(()); // already at or above the target
            }
            write_reg(spi, baudr, RK806_BUCK2_ON_VSEL_REG, vsel);
            // DTS ramp 12500 uV/us -> 400 mV swing ~ 32 us; wait ~1 ms.
            aarch64::wait_cycles(aarch64::counter_frequency_hz() / 1000);
            let rb = read_reg(spi, baudr, RK806_BUCK2_ON_VSEL_REG);
            if rb == vsel {
                Ok(())
            } else {
                Err(())
            }
        });
        r.unwrap_or(Err(()))
    }

    /// Best-effort `vdd_cpu_lit` raise: write BUCK2 to `uv` and return whether
    /// the SPI controller actually shifted the frame (MOSI reached the
    /// RK806), NOT whether the MISO readback matched.  On this board MISO
    /// reads 0 while writes take — PROVEN on 2026-07-03 when the SD PLDO5
    /// switch (same chip, same MOSI leg) drove vqmmc to 1.8 V and the card
    /// negotiated SDR104.  Used by `cpu clk` so a dead readback cannot
    /// block a real voltage raise before a clock increase.  Refuses targets
    /// outside the DTS 550-950 mV window (fail-closed → false).
    pub fn set_vdd_cpu_lit_uv_best_effort(uv: u32) -> bool {
        if !(550_000..=950_000).contains(&uv) {
            return false;
        }
        let vsel = ((uv - 500_000) / 6_250) as u8;
        spi2_bringup();
        let r = on_spi2(|spi| {
            let baudr =
                crate::drivers::spi_rk3588::baud_divider(SPI2_SRC_HZ_ASSUMED, RK806_SCLK_HZ);
            let tx = write_frame(RK806_BUCK2_ON_VSEL_REG, vsel);
            let mut rx = [0u8; 4];
            let (peak_tx, busy_cleared) = spi.transfer_diag(0, baudr, &tx, &mut rx);
            // Ramp settle before the caller raises the clock.
            aarch64::wait_cycles(aarch64::counter_frequency_hz() / 1000);
            busy_cleared && peak_tx > 0
        });
        r.unwrap_or(false)
    }

    const RK806_BUCK2_ON_VSEL_REG: u16 = 0x001B;

    /// Readback byte from the most recent PLDO5 vsel verify — forensics for
    /// a failed SD vqmmc switch: 0xFF = dead SPI link, the old vsel = write
    /// ignored, anything else = protocol/framing trouble.
    pub static LAST_PLDO5_READBACK: core::sync::atomic::AtomicU8 =
        core::sync::atomic::AtomicU8::new(0);
    /// Peak TXFLR + busy-cleared from the diagnostic readback transfer.
    pub static LAST_PLDO5_PEAK_TX: core::sync::atomic::AtomicU8 =
        core::sync::atomic::AtomicU8::new(0);
    pub static LAST_PLDO5_BUSY_CLEARED: core::sync::atomic::AtomicBool =
        core::sync::atomic::AtomicBool::new(false);

    pub fn last_pldo5_readback() -> u8 {
        LAST_PLDO5_READBACK.load(core::sync::atomic::Ordering::Relaxed)
    }

    pub fn last_pldo5_diag() -> (u8, bool) {
        (
            LAST_PLDO5_PEAK_TX.load(core::sync::atomic::Ordering::Relaxed),
            LAST_PLDO5_BUSY_CLEARED.load(core::sync::atomic::Ordering::Relaxed),
        )
    }
}

#[cfg(target_os = "none")]
pub use hw::{
    diag, enable_vdd_gpu_rail, last_pldo5_diag, last_pldo5_readback, set_vccio_sd_uv,
    set_vccio_sd_uv_best_effort, set_vdd_cpu_lit_uv, set_vdd_cpu_lit_uv_best_effort, status,
    ACTIVE_VARIANT,
};
