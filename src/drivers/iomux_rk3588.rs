//! RK3588 IOC pinmux + peripheral clock/reset bit tables (pure leaf).
//!
//! Standalone on purpose (2026-11-04, I2C/SPI app-access Task 2): takes scalar
//! `(bank, pin, func)` so host tests can mount this file with `#[path]`
//! without dragging in the MMIO-laden `cru_rk3588.rs`. Only `set_iomux` touches
//! hardware, and it is compiled for `target_os = "none"` only.
//!
//! IEC 62304 §5.5.2 (driver unit), SOC 2 CC8.1 (change traceability).
//!
//! Pin numbering within a bank: A0..A7 = 0..7, B0..B7 = 8..15, C0..C7 = 16..23,
//! D0..D7 = 24..31. Offsets returned are relative to `IOC_BASE` (0xFD5F0000).

/// IOC regmap base (same as `cru_rk3588::IOC_BASE`).
#[cfg(target_os = "none")]
const IOC_BASE: usize = 0xFD5F_0000;

/// PMU2_IOC offset within the IOC regmap (mainline pinctrl-rockchip.c RK3588).
const PMU2_IOC: usize = 0x4000;
/// BUS_IOC offset within the IOC regmap.
const BUS_IOC: usize = 0x8000;

/// Compute the HIWORD-masked IOC register writes that mux `bank`/`pin` to
/// `func`. Returns `(offset, value)` pairs relative to `IOC_BASE`; unused
/// slots are `(0, 0)`.
///
/// * Banks 1-4: one BUS_IOC write at `0x8000 + bank*0x20 + (pin/4)*4`, 4-bit
///   field at `(pin%4)*4` (matches the former `enable_i2c6m3_pins` 0x8088
///   and the former `enable_i2s1m0_pins` playback pads 0x8080/0x808C for
///   bank 4; since 2026-12-16
///   `cru_rk3588::apply_pads` drives the board-table pads through here).
/// * Bank 0, pins B4..D7 (12..31): mainline split iomux. `func < 8` -> one
///   PMU2_IOC write at `0x4000 + (pin/4)*4 - 0xC` (see `enable_i2c0m2_pins`);
///   `func >= 8` -> PMU2 route marker 8 plus BUS_IOC write of `func`
///   (see `enable_i2c2_pins`).
/// * Bank 0 pins A0..B3 live in PMU1_IOC (different regmap offsets, not
///   verified here) and out-of-range input yield `[(0,0);2]` - callers must
///   treat that as "refuse", never as success.
#[must_use]
pub fn iomux_writes(bank: u8, pin: u8, func: u8) -> [(usize, u32); 2] {
    const NONE: [(usize, u32); 2] = [(0, 0), (0, 0)];
    if pin > 31 || func > 15 || bank > 4 {
        return NONE;
    }
    let sh = u32::from(pin % 4) * 4;
    let word = |f: u32| (0xfu32 << (16 + sh)) | (f << sh);
    let grp = usize::from(pin / 4) * 4;
    if bank == 0 {
        if pin < 12 {
            return NONE; // PMU1_IOC region, not mapped by this helper.
        }
        let pmu2 = PMU2_IOC + grp - 0xC;
        let bus = BUS_IOC + grp;
        if func < 8 {
            [(pmu2, word(u32::from(func))), (0, 0)]
        } else {
            [(pmu2, word(8)), (bus, word(u32::from(func)))]
        }
    } else {
        [
            (
                BUS_IOC + usize::from(bank) * 0x20 + grp,
                word(u32::from(func)),
            ),
            (0, 0),
        ]
    }
}

/// Apply the writes from [`iomux_writes`] to the IOC block.
#[cfg(target_os = "none")]
pub fn set_iomux(bank: u8, pin: u8, func: u8) {
    for (off, val) in iomux_writes(bank, pin, func) {
        if off != 0 {
            // SAFETY: IOC_BASE + off is a documented HIWORD-masked IOC register.
            unsafe { ((IOC_BASE + off) as *mut u32).write_volatile(val) };
        }
    }
}

/// CRU gate/reset coordinates for one peripheral: `(register index, bit)`.
/// Gate regs are CLKGATE_CON<n>; reset regs are SOFTRST_CON<n> (mainline
/// reset id = n*16 + bit, `RK3588_CRU_RESET_OFFSET`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClkBits {
    pub pclk: (usize, u32),
    pub clk: (usize, u32),
    pub srst_p: (usize, u32),
    pub srst: (usize, u32),
}

/// Main-CRU I2C1..I2C8 gate/reset bits (None for 0, which lives in PMU1 CRU).
///
/// 2026-11-04 fix: `enable_i2c` used CON10 bit (bus-1) for BOTH gate and reset
/// of buses 1-5, which is wrong (those bits are other clocks). Authoritative:
/// * PCLK_I2C1..8 = CLKGATE_CON10 bits 8..15 (clk-rk3588.c:1108-1123)
/// * CLK_I2C1..8  = CLKGATE_CON11 bits 0..7  (clk-rk3588.c:1124-1147; mux
///   CLKSEL_CON38 bits 6..13, 0 = 200 MHz)
/// * SRST_P_I2C1..8 = SOFTRST_CON10 bits 8..15 (got-rst-rk3588.c:109-116)
/// * SRST_I2C1..8   = SOFTRST_CON11 bits 0..7  (got-rst-rk3588.c:119-126)
#[must_use]
pub fn i2c_clock_bits(bus: u8) -> Option<ClkBits> {
    if !(1..=8).contains(&bus) {
        return None;
    }
    let n = u32::from(bus - 1);
    Some(ClkBits {
        pclk: (10, 8 + n),
        clk: (11, n),
        srst_p: (10, 8 + n),
        srst: (11, n),
    })
}

/// Main-CRU SPI gate/reset bits for controllers 0 and 4 (None otherwise).
/// * PCLK_SPIn = CLKGATE_CON14 bit 6+n; CLK_SPIn = CLKGATE_CON14 bit 11+n
///   (clk-rk3588.c:1166-1175, 1176-1190)
/// * SRST_P_SPIn = SOFTRST_CON14 bit 6+n; SRST_SPIn = bit 11+n
///   (got-rst-rk3588.c:160-169)
#[must_use]
pub fn spi_clock_bits(n: u8) -> Option<ClkBits> {
    if n != 0 && n != 4 {
        return None;
    }
    let n = u32::from(n);
    Some(ClkBits {
        pclk: (14, 6 + n),
        clk: (14, 11 + n),
        srst_p: (14, 6 + n),
        srst: (14, 11 + n),
    })
}

/// CLKSEL_CON59 mux shift (2-bit field) for `clk_spiN`; value 0 = clk_200m_src
/// (clk-rk3588.c:455 `mux_200m_150m_24m_p`, :1176-1189 SPI0 shift 2, SPI4
/// shift 10).
#[must_use]
pub fn spi_clksel_shift(n: u8) -> Option<u32> {
    match n {
        0 => Some(2),
        4 => Some(10),
        _ => None,
    }
}
