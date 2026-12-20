// SPDX-License-Identifier: GPL-2.0-only
//! Register and H2C access traits for the RTL8852B MAC/BB/RF port
//! (2026-12-16, BOARD-UNVERIFIED).
//!
//! The MAC init, BB/RF table apply, channel switch and RF calibration
//! modules (`rtw8852b_mac`, `rtw8852b_phy`, `rtw8852b_rfk`) do not depend on
//! the PCIe driver's own structs: they take an [`Io`] (32/16/8-bit MMIO on
//! the chip's BAR + a microsecond delay) and an [`H2c`] (one firmware
//! command on the FWCMD queue).  The PCIe driver implements both; the host
//! tests implement them over a register map.
//!
//! Semantics follow rtw89 core.h / phy.c / phy.h (torvalds/linux master,
//! 2026-12-16; Copyright(c) 2019-2022 Realtek Corporation, GPL-2.0 OR
//! BSD-3-Clause): `write32_mask` shifts the value by the mask's lowest set
//! bit, BB ("phy") registers sit at `cr_base` 0x10000 (AX generation), RF
//! registers are reached through `rtw89_phy_read/write_rf_v1` (direct
//! window at 0xE000/0xF000 for addresses with bit 16 set, else the SWSI
//! serial interface).  Only PHY 0 / MAC 0 exist here: DBCC is never
//! enabled, so `*_idx` helpers are the plain ones.

/// Chip register access.  Offsets are byte offsets into the WLAN BAR.
pub trait Io {
    fn r32(&mut self, addr: u32) -> u32;
    fn w32(&mut self, addr: u32, val: u32);
    fn r16(&mut self, addr: u32) -> u16;
    fn w16(&mut self, addr: u32, val: u16);
    fn r8(&mut self, addr: u32) -> u8;
    fn w8(&mut self, addr: u32, val: u8);
    /// Busy-wait at least `us` microseconds.
    fn udelay(&mut self, us: u32);
}

/// H2C failure as reported by the transport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct H2cError;

/// One firmware command (`rtw89_h2c_pkt_set_hdr` + `rtw89_h2c_tx`): the
/// transport adds the 8-byte FWCMD header (type H2C, cat, class, func,
/// sequence, total length, ack bits) and queues it on CH12.
pub trait H2c {
    fn send(
        &mut self,
        cat: u8,
        class: u8,
        func: u8,
        rack: bool,
        dack: bool,
        payload: &[u8],
    ) -> Result<(), H2cError>;
}

/// `rtw89_reg5_def` (phy.h): one step of an RFK register table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reg5 {
    /// RTW89_RFK_F_WRF: RF write (path, addr, mask, data).
    Wrf(u8, u32, u32, u32),
    /// RTW89_RFK_F_WM: BB write32_mask (addr, mask, data).
    Wm(u32, u32, u32),
    /// RTW89_RFK_F_WS: BB write32_set (addr, bits).
    Ws(u32, u32),
    /// RTW89_RFK_F_WC: BB write32_clr (addr, bits).
    Wc(u32, u32),
    /// RTW89_RFK_F_DELAY: udelay(us).
    Delay(u32),
}

/// AX `rtw89_phy_gen_ax.cr_base`.
pub const PHY_CR_BASE: u32 = 0x10000;
/// rtw8852b `rf_base_addr`.
pub const RF_BASE: [u32; 2] = [0xE000, 0xF000];
pub const RFREG_MASK: u32 = 0xFFFFF;
pub const INV_RF_DATA: u32 = 0xFFFF_FFFF;
pub const MASKDWORD: u32 = 0xFFFF_FFFF;
/// `RTW89_RF_ADDR_ADSEL_MASK`: direct (BB-window) RF access.
pub const RF_ADDR_ADSEL: u32 = 1 << 16;

pub const RF_PATH_A: u8 = 0;
pub const RF_PATH_B: u8 = 1;

const R_SWSI_DATA_V1: u32 = 0x0370;
const R_SWSI_BIT_MASK_V1: u32 = 0x0374;
const R_SWSI_READ_ADDR_V1: u32 = 0x0378;
const B_SWSI_READ_ADDR_V1: u32 = 0x7FF;
const R_SWSI_V1: u32 = 0x174C;
const B_SWSI_W_BUSY_V1: u32 = 1 << 24;
const B_SWSI_R_BUSY_V1: u32 = 1 << 25;
const B_SWSI_R_DATA_DONE_V1: u32 = 1 << 26;

/// Poll gave up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeout {
    pub addr: u32,
    pub last: u32,
}

#[inline]
pub fn ffs(mask: u32) -> u32 {
    if mask == 0 {
        0
    } else {
        mask.trailing_zeros()
    }
}

/// `u32_get_bits`/`FIELD_GET`.
#[inline]
pub fn field_get(v: u32, mask: u32) -> u32 {
    (v & mask) >> ffs(mask)
}

/// `u32_encode_bits`/`FIELD_PREP`.
#[inline]
pub fn field_prep(v: u32, mask: u32) -> u32 {
    (v << ffs(mask)) & mask
}

/// `u32_replace_bits`.
#[inline]
pub fn field_replace(old: u32, v: u32, mask: u32) -> u32 {
    (old & !mask) | field_prep(v, mask)
}

/// Helpers every [`Io`] gets (core.h `rtw89_write32_set` & co, phy.h
/// `rtw89_phy_*`, phy.c RF access v1).
pub trait IoExt: Io {
    fn set32(&mut self, a: u32, bits: u32) {
        let v = self.r32(a);
        self.w32(a, v | bits);
    }
    fn clr32(&mut self, a: u32, bits: u32) {
        let v = self.r32(a);
        self.w32(a, v & !bits);
    }
    /// `rtw89_write32_mask`: read-modify-write, `data` shifted to the mask.
    fn mask32(&mut self, a: u32, mask: u32, data: u32) {
        let v = self.r32(a);
        self.w32(a, field_replace(v, data, mask));
    }
    fn get32(&mut self, a: u32, mask: u32) -> u32 {
        field_get(self.r32(a), mask)
    }
    fn set16(&mut self, a: u32, bits: u16) {
        let v = self.r16(a);
        self.w16(a, v | bits);
    }
    fn clr16(&mut self, a: u32, bits: u16) {
        let v = self.r16(a);
        self.w16(a, v & !bits);
    }
    fn mask16(&mut self, a: u32, mask: u16, data: u16) {
        let v = self.r16(a);
        let sh = ffs(u32::from(mask));
        self.w16(a, (v & !mask) | ((data << sh) & mask));
    }
    fn set8(&mut self, a: u32, bits: u8) {
        let v = self.r8(a);
        self.w8(a, v | bits);
    }
    fn clr8(&mut self, a: u32, bits: u8) {
        let v = self.r8(a);
        self.w8(a, v & !bits);
    }
    fn mask8(&mut self, a: u32, mask: u8, data: u8) {
        let v = self.r8(a);
        let sh = ffs(u32::from(mask));
        self.w8(a, (v & !mask) | ((data << sh) & mask));
    }
    /// `read_poll_timeout(rtw89_read32, ...)`: poll every `step_us` up to
    /// `max_us`; one final read after the timeout like the kernel macro.
    fn poll32(
        &mut self,
        a: u32,
        step_us: u32,
        max_us: u32,
        cond: impl Fn(u32) -> bool,
    ) -> Result<u32, Timeout> {
        let mut t = 0u32;
        loop {
            let v = self.r32(a);
            if cond(v) {
                return Ok(v);
            }
            if t >= max_us {
                return Err(Timeout { addr: a, last: v });
            }
            self.udelay(step_us.max(1));
            t = t.saturating_add(step_us.max(1));
        }
    }
    fn poll8(
        &mut self,
        a: u32,
        step_us: u32,
        max_us: u32,
        cond: impl Fn(u8) -> bool,
    ) -> Result<u8, Timeout> {
        let mut t = 0u32;
        loop {
            let v = self.r8(a);
            if cond(v) {
                return Ok(v);
            }
            if t >= max_us {
                return Err(Timeout {
                    addr: a,
                    last: u32::from(v),
                });
            }
            self.udelay(step_us.max(1));
            t = t.saturating_add(step_us.max(1));
        }
    }

    // ── BB (phy.h, cr_base 0x10000) ──
    fn phy_r32(&mut self, a: u32) -> u32 {
        self.r32(a + PHY_CR_BASE)
    }
    fn phy_w32(&mut self, a: u32, v: u32) {
        self.w32(a + PHY_CR_BASE, v);
    }
    fn phy_mask(&mut self, a: u32, mask: u32, data: u32) {
        self.mask32(a + PHY_CR_BASE, mask, data);
    }
    fn phy_get(&mut self, a: u32, mask: u32) -> u32 {
        self.get32(a + PHY_CR_BASE, mask)
    }
    fn phy_set(&mut self, a: u32, bits: u32) {
        self.set32(a + PHY_CR_BASE, bits);
    }
    fn phy_clr(&mut self, a: u32, bits: u32) {
        self.clr32(a + PHY_CR_BASE, bits);
    }
    fn phy_r8(&mut self, a: u32) -> u8 {
        self.r8(a + PHY_CR_BASE)
    }
    fn phy_w8(&mut self, a: u32, v: u8) {
        self.w8(a + PHY_CR_BASE, v);
    }

    // ── RF (phy.c rtw89_phy_read_rf_v1 / write_rf_v1) ──
    fn swsi_busy(&mut self) -> bool {
        let v = self.phy_r32(R_SWSI_V1);
        v & (B_SWSI_W_BUSY_V1 | B_SWSI_R_BUSY_V1) != 0
    }
    fn wait_swsi_idle(&mut self) -> bool {
        // read_poll_timeout_atomic(..., 1, 30, ...)
        for _ in 0..=30 {
            if !self.swsi_busy() {
                return true;
            }
            self.udelay(1);
        }
        false
    }
    fn read_rf(&mut self, path: u8, addr: u32, mask: u32) -> u32 {
        if path > RF_PATH_B {
            return INV_RF_DATA;
        }
        if addr & RF_ADDR_ADSEL != 0 {
            let direct = RF_BASE[path as usize] + ((addr & 0xFF) << 2);
            return self.phy_get(direct, mask & RFREG_MASK);
        }
        if !self.wait_swsi_idle() {
            return INV_RF_DATA;
        }
        let val = (u32::from(path) << 8) | (addr & 0xFF);
        self.phy_mask(R_SWSI_READ_ADDR_V1, B_SWSI_READ_ADDR_V1, val);
        self.udelay(2);
        let mut done = false;
        for _ in 0..=30 {
            if self.phy_r32(R_SWSI_V1) & B_SWSI_R_DATA_DONE_V1 != 0 {
                done = true;
                break;
            }
            self.udelay(1);
        }
        if !done {
            return INV_RF_DATA;
        }
        self.phy_get(R_SWSI_V1, mask & RFREG_MASK)
    }
    fn write_rf(&mut self, path: u8, addr: u32, mask: u32, data: u32) -> bool {
        if path > RF_PATH_B {
            return false;
        }
        if addr & RF_ADDR_ADSEL != 0 {
            let direct = RF_BASE[path as usize] + ((addr & 0xFF) << 2);
            self.phy_mask(direct, mask & RFREG_MASK, data);
            self.udelay(1);
            return true;
        }
        if !self.wait_swsi_idle() {
            return false;
        }
        let mask = mask & RFREG_MASK;
        let mut data = data & RFREG_MASK;
        let mut msk_en = false;
        if mask != RFREG_MASK {
            msk_en = true;
            self.phy_mask(R_SWSI_BIT_MASK_V1, RFREG_MASK, mask);
            data = (data << ffs(mask)) & RFREG_MASK;
        }
        let val =
            (u32::from(msk_en) << 31) | (u32::from(path) << 28) | ((addr & 0xFF) << 20) | data;
        self.phy_w32(R_SWSI_DATA_V1, val);
        true
    }

    /// `rtw89_rfk_parser`.
    fn rfk_parse(&mut self, tbl: &[Reg5]) {
        for d in tbl {
            match *d {
                Reg5::Wrf(p, a, m, v) => {
                    self.write_rf(p, a, m, v);
                }
                Reg5::Wm(a, m, v) => self.phy_mask(a, m, v),
                Reg5::Ws(a, m) => self.phy_set(a, m),
                Reg5::Wc(a, m) => self.phy_clr(a, m),
                Reg5::Delay(us) => self.udelay(us),
            }
        }
    }
}

impl<T: Io + ?Sized> IoExt for T {}
