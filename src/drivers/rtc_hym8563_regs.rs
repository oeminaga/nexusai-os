//! HYM8563 real-time-clock register codec (pure; UCF TIME-001).
//!
//! Part: Haoyu HYM8563 (PCF8563-compatible) at 7-bit address 0x51 on I2C6 of
//! the Orange Pi 5B — `.state/tmp/rk3588s-orangepi-5b.dts:3691-3700`
//! (`rtc@51 { compatible = "haoyu,hym8563"; reg = <0x51>; }` under
//! i2c@fec80000); mainline source arch/arm64/boot/dts/rockchip/
//! rk3588s-orangepi-5.dtsi.  Register map and semantics from Linux
//! drivers/rtc/rtc-hym8563.c: 7 bytes from SEC (0x02) with auto-increment;
//! SEC bit 7 = VL (clock integrity not guaranteed, e.g. after battery loss);
//! year register holds 00-99 = 2000-2099 (Linux ignores the century bit).
//! board-verify: first silicon read is TIME-B1 in the gap-time-service plan.

use crate::kernel::time_civil::{civil_from_unix, unix_from_civil, weekday, Civil};

// I2C_BUS (6) / I2C_ADDR (0x51) moved out 2026-12-16: board wiring, now the
// board table's `rtc` (`crate::boards`, read by rtc_hym8563.rs).
pub const REG_CTL1: u8 = 0x00;
pub const CTL1_STOP: u8 = 1 << 5;
pub const REG_SEC: u8 = 0x02;
pub const SEC_VL: u8 = 1 << 7;
const SEC_MASK: u8 = 0x7F;
const MIN_MASK: u8 = 0x7F;
const HOUR_MASK: u8 = 0x3F;
const DAY_MASK: u8 = 0x3F;
const MONTH_MASK: u8 = 0x1F;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hym8563Error {
    /// I2C NAK/timeout talking to 0x51.
    Bus,
    /// VL bit set: the oscillator stopped (battery absent/flat) — the value
    /// is not a time.
    IntegrityLost,
    BadBcd,
    BadDate,
    /// Outside 2000-01-01 .. 2099-12-31 (register range).
    OutOfRange,
}

fn bcd(v: u8) -> Result<u8, Hym8563Error> {
    let (hi, lo) = (v >> 4, v & 0x0F);
    if hi > 9 || lo > 9 {
        Err(Hym8563Error::BadBcd)
    } else {
        Ok(hi * 10 + lo)
    }
}

fn to_bcd(v: u8) -> u8 {
    ((v / 10) << 4) | (v % 10)
}

/// Decode SEC..YEAR (7 registers) into Unix seconds.
pub fn decode(r: &[u8; 7]) -> Result<u64, Hym8563Error> {
    if r[0] & SEC_VL != 0 {
        return Err(Hym8563Error::IntegrityLost);
    }
    let c = Civil {
        second: bcd(r[0] & SEC_MASK)?,
        minute: bcd(r[1] & MIN_MASK)?,
        hour: bcd(r[2] & HOUR_MASK)?,
        day: bcd(r[3] & DAY_MASK)?,
        month: bcd(r[5] & MONTH_MASK)?,
        year: 2000 + bcd(r[6])? as u32,
    };
    unix_from_civil(&c).ok_or(Hym8563Error::BadDate)
}

/// Encode Unix seconds into SEC..YEAR.  SEC is written with VL = 0, which
/// clears the integrity-lost flag (same as Linux set_time).
pub fn encode(unix: u64) -> Result<[u8; 7], Hym8563Error> {
    let c = civil_from_unix(unix);
    if c.year < 2000 || c.year > 2099 {
        return Err(Hym8563Error::OutOfRange);
    }
    Ok([
        to_bcd(c.second),
        to_bcd(c.minute),
        to_bcd(c.hour),
        to_bcd(c.day),
        weekday(unix),
        to_bcd(c.month),
        to_bcd((c.year - 2000) as u8),
    ])
}
