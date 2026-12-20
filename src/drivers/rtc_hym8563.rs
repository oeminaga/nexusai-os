//! HYM8563 RTC transport on the Orange Pi 5B (feature `rtc-hym8563`,
//! UCF TIME-001).  Shares I2C6 with the ES8388 codec (0x10); bring-up reuses
//! the silicon-proven i2c6m3 mux + CRU gate path (audio_es8388.rs
//! `bus_bringup`, 2026-07-12).  board-verify: TIME-B1..B5.

use crate::drivers::rtc_hym8563_regs::{self as regs, Hym8563Error};
use crate::drivers::{cru_rk3588, i2c_rk3588};

/// The board's HYM8563 (2026-12-16, board tables: the board DT's
/// `haoyu,hym8563` node via `crate::boards`; 5B: I2C6 @ 0x51 on the i2c6m3
/// pads - the values this file hard-coded before).  `None` = no RTC in the
/// board's DT: every operation fails `Hym8563Error::Bus` without touching
/// the bus.
const RTC: Option<crate::boards::I2cDev> = crate::boards::current().rtc;
const I2C_ADDR: u8 = match RTC {
    Some(d) => d.addr,
    None => 0,
};

/// Run `f` on I2C6 under its lock, after the (idempotent) pin/clock bring-up
/// and `init()`.  2026-11-04 (hw-bus task 3): replaces the old `bus()`
/// handle-returning helper so each RTC operation is ONE locked section —
/// the codec on the same bus cannot interleave between the CTL1.STOP hold
/// and the time-register write.  `f` must not call `with_bus` itself.
fn on_bus<R>(
    f: impl FnOnce(&i2c_rk3588::I2cBus) -> Result<R, Hym8563Error>,
) -> Result<R, Hym8563Error> {
    let Some(dev) = RTC else {
        return Err(Hym8563Error::Bus);
    };
    cru_rk3588::enable_i2c(dev.bus); // pclk+clk gates (idempotent)

    // Bus pads from the board table (5B: i2c6m3 GPIO4_B1/B0 func 9; idempotent).
    let _ = cru_rk3588::apply_pads(dev.bus_pads);
    i2c_rk3588::with_bus(dev.bus, |i2c| {
        i2c.init();
        f(i2c)
    })
    .map_err(|_| Hym8563Error::Bus)?
}

pub fn read_unix() -> Result<u64, Hym8563Error> {
    let r = on_bus(|i2c| {
        let mut r = [0u8; 7];
        if i2c.read_reg(I2C_ADDR, regs::REG_SEC, &mut r).is_err() {
            i2c.recover();
            return Err(Hym8563Error::Bus);
        }
        Ok(r)
    })?;
    regs::decode(&r)
}

pub fn write_unix(unix: u64) -> Result<(), Hym8563Error> {
    let r = regs::encode(unix)?;
    on_bus(|i2c| {
        // rtc-hym8563.c set_time: hold the divider chain (CTL1.STOP) while the
        // seven time registers are written so no carry lands mid-write.
        let res = i2c
            .write_reg(I2C_ADDR, regs::REG_CTL1, &[regs::CTL1_STOP])
            .and_then(|_| i2c.write_reg(I2C_ADDR, regs::REG_SEC, &r))
            .and_then(|_| i2c.write_reg(I2C_ADDR, regs::REG_CTL1, &[0]));
        if res.is_err() {
            let _ = i2c.write_reg(I2C_ADDR, regs::REG_CTL1, &[0]);
            i2c.recover();
            return Err(Hym8563Error::Bus);
        }
        Ok(())
    })
}
