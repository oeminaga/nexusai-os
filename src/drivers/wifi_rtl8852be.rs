// SPDX-License-Identifier: GPL-2.0-only
//! Realtek RTL8852BE (802.11ax 2x2, PCIe 10ec:b852) on the Orange Pi 5 Plus
//! M.2 E-key slot (pcie2x1l0, port index 0). 2026-12-16, BOARD-UNVERIFIED.
//!
//! Ported from mainline Linux rtw89 (rtw8852b.c `rtw8852b_pwr_on_func`,
//! mac.c `rtw89_mac_write_xtal_si_ax` / `reset_pwr_state_ax`, efuse.c
//! `rtw89_dump_physical_efuse_map_ddv`), Copyright(c) 2019-2020 Realtek
//! Corporation, GPL-2.0 OR BSD-3-Clause; register values from reg.h/mac.h
//! of torvalds/linux master fetched 2026-12-16.
//!
//! This slice: link + BAR 2, MAC power-on (PCIe path), chip cut, eFuse
//! physical dump -> logical map -> MAC address / RFE type, and the embedded
//! firmware (`rtw89/rtw8852b_fw-2.bin`) parsed for the cut. Console readout
//! `wifi hw`. NOT yet done: the firmware DOWNLOAD itself (needs DLE/HFC
//! quota init for FWDL, the PCIe HCI DMA ring set-up of `rtw89_pci_ops_
//! mac_pre_init` and the H2C channel-12 TX path), MAC/BB/RF init, RF
//! calibration, the TX/RX data rings, scan, association and WPA2 - those
//! are listed in the hand-off report, not stubbed here.
//!
//! Every wait is bounded; MMIO only after `assign_bar` (link up, clocks on).

use crate::drivers::pcie_rk3588;
use crate::drivers::rtw8852b_fw as fwp;

const R_AX_SYS_ISO_CTRL: usize = 0x0000;
const R_AX_SYS_PW_CTRL: usize = 0x0004;
const R_AX_SYS_WL_EFUSE_CTRL: usize = 0x000A;
const R_AX_SYS_ADIE_PAD_PWR_CTRL: usize = 0x0018;
const R_AX_AFE_LDO_CTRL: usize = 0x0020;
const R_AX_EFUSE_CTRL: usize = 0x0030;
const R_AX_SYS_SDIO_CTRL: usize = 0x0070;
const R_AX_PLATFORM_ENABLE: usize = 0x0088;
const R_AX_WLLPS_CTRL: usize = 0x0090;
const R_AX_PMC_DBG_CTRL2: usize = 0x00CC;
const R_AX_SYS_CFG1: usize = 0x00F0;
const R_AX_WCPU_FW_CTRL: usize = 0x01E0;
const R_AX_SPS_ANA_ON_CTRL2: usize = 0x0228;
const R_AX_WLAN_XTAL_SI_CTRL: usize = 0x0270;
const R_AX_EECS_EESK_FUNC_SEL: usize = 0x02D8;
const R_AX_IC_PWR_STATE: usize = 0x03F0;
const R_AX_SPS_DIG_OFF_CTRL0: usize = 0x0400;
const R_AX_DMAC_FUNC_EN: usize = 0x8400;
const R_AX_CMAC_FUNC_EN: usize = 0xC000;

const RTL8852B_DEFAULT_SPS_ANA: u16 = 0x4F42;

// R_AX_SYS_PW_CTRL bits.
const B_AX_APFN_ONMAC: u32 = 1 << 8;
const B_AX_APFM_SWLPS: u32 = 1 << 10;
const B_AX_AFSM_WLSUS_EN: u32 = 1 << 11;
const B_AX_AFSM_PCIE_SUS_EN: u32 = 1 << 12;
const B_AX_APDM_HPDN: u32 = 1 << 15;
const B_AX_EN_WLON: u32 = 1 << 16;
const B_AX_RDY_SYSPWR: u32 = 1 << 17;
const B_AX_DIS_WLBT_PDNSUSEN_SOPC: u32 = 1 << 18;
// Misc.
const B_AX_DIS_WLBT_LPSEN_LOPC: u32 = 1 << 1;
const B_AX_AON_OFF_PC_EN: u32 = 1 << 23;
const B_AX_PLATFORM_EN: u8 = 1 << 0;
const B_AX_PCIE_CALIB_EN_V1: u32 = 1 << 12;
const B_AX_SYM_PADPDN_WL_RFC_1P3: u32 = 1 << 5;
const B_AX_SYM_PADPDN_WL_PTA_1P3: u32 = 1 << 6;
const B_AX_SYSON_DIS_PMCR_AX_WRMSK: u32 = 1 << 2;
const B_AX_ISO_EB2CORE: u32 = 1 << 8;
const B_AX_PWC_EV2EF_B14: u32 = 1 << 14;
const B_AX_PWC_EV2EF_B15: u32 = 1 << 15;
const B_AX_EF_RDY: u32 = 1 << 29;
const B_AX_AUTOLOAD_SUS: u16 = 1 << 5;
const B_AX_WL_XTAL_SI_CMD_POLL: u32 = 1 << 31;

// R_AX_DMAC_FUNC_EN set (MAC_FUNC .. DMACREG_GCKEN) and R_AX_CMAC_FUNC_EN
// set, the bit lists of rtw8852b_pwr_on_func's func_en label.
const DMAC_FUNC_ALL: u32 = (1 << 30)
    | (1 << 29)
    | (1 << 28)
    | (1 << 27)
    | (1 << 26)
    | (1 << 25)
    | (1 << 24)
    | (1 << 23)
    | (1 << 22)
    | (1 << 21)
    | (1 << 20)
    | (1 << 19)
    | (1 << 18)
    | (1 << 17)
    | (1 << 16)
    | (1 << 15);
// CMAC_EN 30, TXEN 29, RXEN 28, FORCE_CMACREG_GCKEN 15, PHYINTF 5,
// CMAC_DMA 4, PTCLTOP 3, SCHEDULER 2, TMAC 1, RMAC 0 (reg.h).
const CMAC_FUNC_ALL: u32 = (1 << 30)
    | (1 << 29)
    | (1 << 28)
    | (1 << 15)
    | (1 << 5)
    | (1 << 4)
    | (1 << 3)
    | (1 << 2)
    | (1 << 1)
    | 1;

// XTAL SI (mac.h enum + bit names).
const XTAL_SI_XTAL_XMD_2: u8 = 0x24;
const XTAL_SI_XTAL_XMD_4: u8 = 0x26;
const XTAL_SI_ANAPAR_WL: u8 = 0x90;
const XTAL_SI_SRAM_CTRL: u8 = 0xA1;
const XTAL_SI_PON_WEI: u8 = 1 << 0;
const XTAL_SI_PON_EI: u8 = 1 << 1;
const XTAL_SI_OFF_WEI: u8 = 1 << 2;
const XTAL_SI_OFF_EI: u8 = 1 << 3;
const XTAL_SI_RFC2RF: u8 = 1 << 4;
const XTAL_SI_SHDN_WL: u8 = 1 << 5;
const XTAL_SI_GND_SHDN_WL: u8 = 1 << 6;
const XTAL_SI_SRAM2RFC: u8 = 1 << 7;
const XTAL_SI_SRAM_DIS: u8 = 1 << 1;
const XTAL_SI_LDO_LPS: u8 = 0x70;
const XTAL_SI_LPS_CAP: u8 = 0x0F;

const BAR_INDEX: usize = 2; // rtw89 pci.c: bar_id = 2 (64-bit memory BAR)
const VENDOR_REALTEK: u16 = 0x10EC;
const DEVICE_8852BE: [u16; 2] = [0xB852, 0xB85B];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwError {
    NoLink,
    WrongDevice(u16, u16),
    NoBar,
    Timeout(&'static str),
    AlreadyOn,
    Efuse,
}

#[derive(Clone, Copy, Debug)]
pub struct HwInfo {
    pub device: u16,
    pub bar: usize,
    pub cv: u8,
    pub powered: bool,
    pub was_on: bool,
    pub efuse_autoload: bool,
    pub mac: Option<[u8; 6]>,
    pub rfe_type: u8,
    pub xtal_k: u8,
    pub country: [u8; 2],
    pub wcpu_fw_ctrl: u32,
    /// Physical eFuse 0x5EC/0x5ED (MSS secure-boot selector).
    pub secure_efuse: [u8; 2],
    /// TSSI / thermal calibration values of the logical map
    /// (`rtw8852bx_read_efuse` -> `efuse->...`), for the RF calibrations.
    pub rfk_efuse: super::rtw8852b_rfk::RfkEfuse,
    /// Receive-gain offsets of the logical map (`efuse_gain.offset*`).
    pub gain_efuse: super::rtw8852b_phy::bb_gain::GainEfuse,
    /// The PHY-capability block (`rtw89_parse_phycap_map_ax`: 128 bytes of
    /// the physical eFuse at 0x580 - gain compensation, thermal and PA
    /// bias trim).  Not programmed when the read failed.
    pub phycap: super::rtw8852b_phy::bb_gain::PhyCap,
    /// The phycap read succeeded (false = `phycap` is the default).
    pub phycap_read: bool,
}

static mut INFO: Option<HwInfo> = None;
static mut LAST_ERR: Option<HwError> = None;

/// Last probe outcome without touching the hardware.
pub fn cached() -> Option<Result<HwInfo, HwError>> {
    // Safety: single-threaded console path.
    unsafe {
        if let Some(i) = *core::ptr::addr_of!(INFO) {
            return Some(Ok(i));
        }
        (*core::ptr::addr_of!(LAST_ERR)).map(Err)
    }
}

pub(crate) struct Mmio(pub(crate) usize);

impl Mmio {
    // Every access is ONE general-register load or store written in
    // assembly (2026-12-20, board).  With `read_volatile` the release
    // build turned a run of register reads in `rtw8852b_rfk::tssi` into
    // SIMD loads (`ldr s0, [x9]` + `ld1`), and the first of them took a
    // synchronous external abort on BB register 0x49c0 - the register the
    // same function had read through `ldr w9` a few instructions earlier
    // (`wifi scan` trap, ELR in `tssi`).  Why this PCIe window refuses the
    // SIMD form is not known; a volatile read does not forbid it, so the
    // instruction is fixed here.  Host tests keep the plain form.
    #[inline(always)]
    pub(crate) fn r32(&self, o: usize) -> u32 {
        let p = self.0 + o;
        #[cfg(target_arch = "aarch64")]
        // Safety: `self.0` is the assigned BAR (link up, decode on).
        unsafe {
            let v: u32;
            core::arch::asm!("ldr {v:w}, [{p}]", p = in(reg) p, v = out(reg) v,
                options(nostack, readonly, preserves_flags));
            v
        }
        #[cfg(not(target_arch = "aarch64"))]
        unsafe {
            (p as *const u32).read_volatile()
        }
    }
    #[inline(always)]
    pub(crate) fn w32(&self, o: usize, v: u32) {
        let p = self.0 + o;
        #[cfg(target_arch = "aarch64")]
        unsafe {
            core::arch::asm!("str {v:w}, [{p}]", p = in(reg) p, v = in(reg) v,
                options(nostack, preserves_flags));
        }
        #[cfg(not(target_arch = "aarch64"))]
        unsafe {
            (p as *mut u32).write_volatile(v)
        }
    }
    #[inline(always)]
    pub(crate) fn r16(&self, o: usize) -> u16 {
        let p = self.0 + o;
        #[cfg(target_arch = "aarch64")]
        unsafe {
            let v: u32;
            core::arch::asm!("ldrh {v:w}, [{p}]", p = in(reg) p, v = out(reg) v,
                options(nostack, readonly, preserves_flags));
            v as u16
        }
        #[cfg(not(target_arch = "aarch64"))]
        unsafe {
            (p as *const u16).read_volatile()
        }
    }
    #[inline(always)]
    pub(crate) fn w16(&self, o: usize, v: u16) {
        let p = self.0 + o;
        #[cfg(target_arch = "aarch64")]
        unsafe {
            core::arch::asm!("strh {v:w}, [{p}]", p = in(reg) p, v = in(reg) u32::from(v),
                options(nostack, preserves_flags));
        }
        #[cfg(not(target_arch = "aarch64"))]
        unsafe {
            (p as *mut u16).write_volatile(v)
        }
    }
    #[inline(always)]
    pub(crate) fn r8(&self, o: usize) -> u8 {
        let p = self.0 + o;
        #[cfg(target_arch = "aarch64")]
        unsafe {
            let v: u32;
            core::arch::asm!("ldrb {v:w}, [{p}]", p = in(reg) p, v = out(reg) v,
                options(nostack, readonly, preserves_flags));
            v as u8
        }
        #[cfg(not(target_arch = "aarch64"))]
        unsafe {
            (p as *const u8).read_volatile()
        }
    }
    #[inline(always)]
    pub(crate) fn w8(&self, o: usize, v: u8) {
        let p = self.0 + o;
        #[cfg(target_arch = "aarch64")]
        unsafe {
            core::arch::asm!("strb {v:w}, [{p}]", p = in(reg) p, v = in(reg) u32::from(v),
                options(nostack, preserves_flags));
        }
        #[cfg(not(target_arch = "aarch64"))]
        unsafe {
            (p as *mut u8).write_volatile(v)
        }
    }
    pub(crate) fn set32(&self, o: usize, b: u32) {
        self.w32(o, self.r32(o) | b);
    }
    pub(crate) fn clr32(&self, o: usize, b: u32) {
        self.w32(o, self.r32(o) & !b);
    }
    pub(crate) fn mask32(&self, o: usize, mask: u32, v: u32) {
        let sh = mask.trailing_zeros();
        self.w32(o, (self.r32(o) & !mask) | ((v << sh) & mask));
    }
    pub(crate) fn set8(&self, o: usize, b: u8) {
        self.w8(o, self.r8(o) | b);
    }
    pub(crate) fn clr8(&self, o: usize, b: u8) {
        self.w8(o, self.r8(o) & !b);
    }
    /// Poll `cond(r32(o))` every `step_us`, at most `max_us`.
    pub(crate) fn poll(
        &self,
        o: usize,
        step_us: u64,
        max_us: u64,
        cond: impl Fn(u32) -> bool,
    ) -> bool {
        let mut t = 0;
        loop {
            if cond(self.r32(o)) {
                return true;
            }
            if t >= max_us {
                return false;
            }
            delay_us(step_us);
            t += step_us;
        }
    }
}

pub(crate) fn delay_us(us: u64) {
    let f = crate::arch::aarch64::counter_frequency_hz();
    let start = crate::arch::aarch64::counter_value();
    let ticks = (f / 1_000_000).max(1) * us;
    while crate::arch::aarch64::counter_value().wrapping_sub(start) < ticks {
        core::hint::spin_loop();
    }
}

/// `rtw89_mac_write_xtal_si_ax`: one write through the crystal serial
/// interface, polled (50 us steps, 50 ms bound as rtw89).
fn xtal_si_write(m: &Mmio, offset: u8, val: u8, mask: u8) -> Result<(), HwError> {
    let v = u32::from(offset)
        | (u32::from(val) << 8)
        | (u32::from(mask) << 16)
        | B_AX_WL_XTAL_SI_CMD_POLL; // mode 0 = normal write
    m.w32(R_AX_WLAN_XTAL_SI_CTRL, v);
    if m.poll(R_AX_WLAN_XTAL_SI_CTRL, 50, 50_000, |v| {
        v & B_AX_WL_XTAL_SI_CMD_POLL == 0
    }) {
        Ok(())
    } else {
        Err(HwError::Timeout("xtal-si"))
    }
}

/// `rtw8852b_pwr_on_func` for PCIe at first probe (eFuse not read yet, so
/// rfe_type = 0 and the "efuse valid && !power_k" voltage trim is skipped
/// exactly as rtw89 skips it on its first power-on).
fn pwr_on(m: &Mmio) -> Result<(), HwError> {
    m.w16(R_AX_SPS_ANA_ON_CTRL2, RTL8852B_DEFAULT_SPS_ANA);
    m.clr32(R_AX_SYS_PW_CTRL, B_AX_AFSM_WLSUS_EN | B_AX_AFSM_PCIE_SUS_EN);
    m.set32(R_AX_SYS_PW_CTRL, B_AX_DIS_WLBT_PDNSUSEN_SOPC);
    m.set32(R_AX_WLLPS_CTRL, B_AX_DIS_WLBT_LPSEN_LOPC);
    m.clr32(R_AX_SYS_PW_CTRL, B_AX_APDM_HPDN);
    m.clr32(R_AX_SYS_PW_CTRL, B_AX_APFM_SWLPS);
    if !m.poll(R_AX_SYS_PW_CTRL, 1000, 20_000, |v| v & B_AX_RDY_SYSPWR != 0) {
        return Err(HwError::Timeout("rdy-syspwr"));
    }
    m.set32(R_AX_AFE_LDO_CTRL, B_AX_AON_OFF_PC_EN);
    if !m.poll(R_AX_AFE_LDO_CTRL, 1000, 20_000, |v| {
        v & B_AX_AON_OFF_PC_EN != 0
    }) {
        return Err(HwError::Timeout("aon-off-pc"));
    }
    // rtw8852b_pwr_sps_dig_off, rfe_type != 5 branch.
    m.mask32(R_AX_SPS_DIG_OFF_CTRL0, 0x3, 0x1);
    m.mask32(R_AX_SPS_DIG_OFF_CTRL0, 0x30, 0x3);
    m.set32(R_AX_SYS_PW_CTRL, B_AX_EN_WLON);
    m.set32(R_AX_SYS_PW_CTRL, B_AX_APFN_ONMAC);
    if !m.poll(R_AX_SYS_PW_CTRL, 1000, 20_000, |v| v & B_AX_APFN_ONMAC == 0) {
        return Err(HwError::Timeout("apfn-onmac"));
    }
    for _ in 0..2 {
        m.set8(R_AX_PLATFORM_ENABLE, B_AX_PLATFORM_EN);
        m.clr8(R_AX_PLATFORM_ENABLE, B_AX_PLATFORM_EN);
    }
    m.set8(R_AX_PLATFORM_ENABLE, B_AX_PLATFORM_EN);
    m.clr32(R_AX_SYS_SDIO_CTRL, B_AX_PCIE_CALIB_EN_V1);
    m.set32(R_AX_SYS_ADIE_PAD_PWR_CTRL, B_AX_SYM_PADPDN_WL_PTA_1P3);
    xtal_si_write(
        m,
        XTAL_SI_ANAPAR_WL,
        XTAL_SI_GND_SHDN_WL,
        XTAL_SI_GND_SHDN_WL,
    )?;
    m.set32(R_AX_SYS_ADIE_PAD_PWR_CTRL, B_AX_SYM_PADPDN_WL_RFC_1P3);
    xtal_si_write(m, XTAL_SI_ANAPAR_WL, XTAL_SI_SHDN_WL, XTAL_SI_SHDN_WL)?;
    xtal_si_write(m, XTAL_SI_ANAPAR_WL, XTAL_SI_OFF_WEI, XTAL_SI_OFF_WEI)?;
    xtal_si_write(m, XTAL_SI_ANAPAR_WL, XTAL_SI_OFF_EI, XTAL_SI_OFF_EI)?;
    xtal_si_write(m, XTAL_SI_ANAPAR_WL, 0, XTAL_SI_RFC2RF)?;
    xtal_si_write(m, XTAL_SI_ANAPAR_WL, XTAL_SI_PON_WEI, XTAL_SI_PON_WEI)?;
    xtal_si_write(m, XTAL_SI_ANAPAR_WL, XTAL_SI_PON_EI, XTAL_SI_PON_EI)?;
    xtal_si_write(m, XTAL_SI_ANAPAR_WL, 0, XTAL_SI_SRAM2RFC)?;
    xtal_si_write(m, XTAL_SI_SRAM_CTRL, 0, XTAL_SI_SRAM_DIS)?;
    xtal_si_write(m, XTAL_SI_XTAL_XMD_2, 0, XTAL_SI_LDO_LPS)?;
    xtal_si_write(m, XTAL_SI_XTAL_XMD_4, 0, XTAL_SI_LPS_CAP)?;
    m.set32(R_AX_PMC_DBG_CTRL2, B_AX_SYSON_DIS_PMCR_AX_WRMSK);
    m.set32(R_AX_SYS_ISO_CTRL, B_AX_ISO_EB2CORE);
    m.clr32(R_AX_SYS_ISO_CTRL, B_AX_PWC_EV2EF_B15);
    delay_us(1000);
    m.clr32(R_AX_SYS_ISO_CTRL, B_AX_PWC_EV2EF_B14);
    m.clr32(R_AX_PMC_DBG_CTRL2, B_AX_SYSON_DIS_PMCR_AX_WRMSK);
    // func_en.
    m.set32(R_AX_DMAC_FUNC_EN, DMAC_FUNC_ALL);
    m.set32(R_AX_CMAC_FUNC_EN, CMAC_FUNC_ALL);
    m.mask32(R_AX_EECS_EESK_FUNC_SEL, 0xF0, 0x1); // PINMUX_EESK_FUNC_SEL_BT_LOG
    Ok(())
}

/// `rtw8852b_pwr_off_func` for PCIe (2026-12-16, BOARD-UNVERIFIED).
/// `rtw89_mac_set_vcore_reset` before it is a no-op here (no thermal
/// protection voltage was ever set).
fn pwr_off(m: &Mmio) -> Result<(), HwError> {
    const R_AX_SYS_FUNC_EN: usize = 0x0002;
    const R_AX_SYS_SWR_CTRL1: usize = 0x0010;
    const R_AX_SPS_DIG_ON_CTRL0: usize = 0x0200;
    const R_AX_WLRF_CTRL: usize = 0x02F0;
    const B_AX_APFM_OFFMAC: u32 = 1 << 9;
    const B_AX_AFC_AFEDIG: u32 = 1 << 17;
    const B_AX_SYM_CTRL_SPS_PWMFREQ: u32 = 1 << 10;
    const SW_LPS_OPTION: u32 = 0x0001_A0B2;
    const XTAL_SI_WL_RFC_S0: u8 = 0x80;
    const XTAL_SI_WL_RFC_S1: u8 = 0x81;
    const XTAL_SI_RF00: u8 = 1 << 0;
    const XTAL_SI_RF10: u8 = 1 << 0;
    m.w16(R_AX_SPS_ANA_ON_CTRL2, RTL8852B_DEFAULT_SPS_ANA); // pwr_sps_ana
    xtal_si_write(m, XTAL_SI_ANAPAR_WL, XTAL_SI_RFC2RF, XTAL_SI_RFC2RF)?;
    xtal_si_write(m, XTAL_SI_ANAPAR_WL, 0, XTAL_SI_OFF_EI)?;
    xtal_si_write(m, XTAL_SI_ANAPAR_WL, 0, XTAL_SI_OFF_WEI)?;
    xtal_si_write(m, XTAL_SI_WL_RFC_S0, 0, XTAL_SI_RF00)?;
    xtal_si_write(m, XTAL_SI_WL_RFC_S1, 0, XTAL_SI_RF10)?;
    xtal_si_write(m, XTAL_SI_ANAPAR_WL, XTAL_SI_SRAM2RFC, XTAL_SI_SRAM2RFC)?;
    xtal_si_write(m, XTAL_SI_ANAPAR_WL, 0, XTAL_SI_PON_EI)?;
    xtal_si_write(m, XTAL_SI_ANAPAR_WL, 0, XTAL_SI_PON_WEI)?;
    m.set32(R_AX_SYS_PW_CTRL, B_AX_EN_WLON);
    m.clr32(R_AX_WLRF_CTRL, B_AX_AFC_AFEDIG);
    m.clr8(R_AX_SYS_FUNC_EN, 0x3); // FEN_BB_GLB_RSTN | FEN_BBRSTB
    m.clr32(R_AX_SYS_ADIE_PAD_PWR_CTRL, B_AX_SYM_PADPDN_WL_RFC_1P3);
    xtal_si_write(m, XTAL_SI_ANAPAR_WL, 0, XTAL_SI_SHDN_WL)?;
    m.clr32(R_AX_SYS_ADIE_PAD_PWR_CTRL, B_AX_SYM_PADPDN_WL_PTA_1P3);
    xtal_si_write(m, XTAL_SI_ANAPAR_WL, 0, XTAL_SI_GND_SHDN_WL)?;
    m.set32(R_AX_SYS_PW_CTRL, B_AX_APFM_OFFMAC);
    if !m.poll(R_AX_SYS_PW_CTRL, 1000, 20_000, |v| {
        v & B_AX_APFM_OFFMAC == 0
    }) {
        return Err(HwError::Timeout("apfm-offmac"));
    }
    m.w32(R_AX_WLLPS_CTRL, SW_LPS_OPTION);
    m.set32(R_AX_SYS_SWR_CTRL1, B_AX_SYM_CTRL_SPS_PWMFREQ);
    m.mask32(R_AX_SPS_DIG_ON_CTRL0, 0x3 << 17, 0x3); // REG_ZCDC_H
    m.set32(R_AX_SYS_PW_CTRL, B_AX_APFM_SWLPS);
    Ok(())
}

/// `wifi hw off`: stop the HCI DMA and power the MAC off (rtw89_core_stop
/// -> rtw89_mac_pwr_off), so the next `wifi hw probe` starts from cold
/// without a slot reset. Forgets the cached probe.
pub fn power_off() -> Result<(), HwError> {
    // Safety: single-threaded console path.
    let Some(info) = (unsafe { *core::ptr::addr_of!(INFO) }) else {
        return Err(HwError::NoBar);
    };
    crate::drivers::wifi_rtl8852be_fwdl::stop();
    let m = Mmio(info.bar);
    let r = pwr_off(&m);
    // Safety: single-threaded console path.
    unsafe {
        *core::ptr::addr_of_mut!(INFO) = None;
        *core::ptr::addr_of_mut!(LAST_ERR) = r.err();
    }
    r
}

/// `rtw89_dump_physical_efuse_map_ddv` (8852B: CBV and later, no burst
/// mode; the CAV burst-mode toggle is applied when `cv == 0`).
fn efuse_dump(m: &Mmio, cv: u8, start: usize, phy: &mut [u8]) -> Result<(), HwError> {
    const R_AX_EFUSE_CTRL_1_V1: usize = 0x0038;
    const B_AX_EF_BURST: u32 = 1 << 19;
    m.w8(
        R_AX_PMC_DBG_CTRL2,
        m.r8(R_AX_PMC_DBG_CTRL2) | B_AX_SYSON_DIS_PMCR_AX_WRMSK as u8,
    );
    m.w16(
        R_AX_SYS_ISO_CTRL,
        m.r16(R_AX_SYS_ISO_CTRL) | B_AX_PWC_EV2EF_B14 as u16,
    );
    delay_us(1000);
    m.w16(
        R_AX_SYS_ISO_CTRL,
        m.r16(R_AX_SYS_ISO_CTRL) | B_AX_PWC_EV2EF_B15 as u16,
    );
    m.w16(
        R_AX_SYS_ISO_CTRL,
        m.r16(R_AX_SYS_ISO_CTRL) & !(B_AX_ISO_EB2CORE as u16),
    );
    if cv == 0 {
        m.set32(R_AX_EFUSE_CTRL_1_V1, B_AX_EF_BURST);
    }
    let mut res = Ok(());
    for (i, b) in phy.iter_mut().enumerate() {
        let addr = start + i;
        let ctl = ((addr as u32) << 16) & 0x07FF_0000;
        m.w32(R_AX_EFUSE_CTRL, ctl & !B_AX_EF_RDY);
        if !m.poll(R_AX_EFUSE_CTRL, 1, 100_000, |v| v & B_AX_EF_RDY != 0) {
            res = Err(HwError::Efuse);
            break;
        }
        *b = m.r32(R_AX_EFUSE_CTRL) as u8;
    }
    if cv == 0 {
        m.clr32(R_AX_EFUSE_CTRL_1_V1, B_AX_EF_BURST);
    }
    m.w16(
        R_AX_SYS_ISO_CTRL,
        m.r16(R_AX_SYS_ISO_CTRL) | B_AX_ISO_EB2CORE as u16,
    );
    m.w16(
        R_AX_SYS_ISO_CTRL,
        m.r16(R_AX_SYS_ISO_CTRL) & !(B_AX_PWC_EV2EF_B15 as u16),
    );
    delay_us(1000);
    m.w16(
        R_AX_SYS_ISO_CTRL,
        m.r16(R_AX_SYS_ISO_CTRL) & !(B_AX_PWC_EV2EF_B14 as u16),
    );
    m.w8(
        R_AX_PMC_DBG_CTRL2,
        m.r8(R_AX_PMC_DBG_CTRL2) & !(B_AX_SYSON_DIS_PMCR_AX_WRMSK as u8),
    );
    res
}

/// Link, BAR, power-on, eFuse. Cached: a second call returns the first
/// result (power-on is not idempotent; rtw89 refuses an already-on MAC).
pub fn probe() -> Result<HwInfo, HwError> {
    let r = probe_inner();
    if let Err(e) = r {
        // Safety: single-threaded console path.
        unsafe { *core::ptr::addr_of_mut!(LAST_ERR) = Some(e) };
    }
    r
}

fn probe_inner() -> Result<HwInfo, HwError> {
    // Safety: single-threaded console path.
    if let Some(i) = unsafe { *core::ptr::addr_of!(INFO) } {
        return Ok(i);
    }
    let st = pcie_rk3588::probe_all()[0];
    if !st.link {
        return Err(HwError::NoLink);
    }
    if st.vendor != VENDOR_REALTEK || !DEVICE_8852BE.contains(&st.device) {
        return Err(HwError::WrongDevice(st.vendor, st.device));
    }
    let bar = pcie_rk3588::assign_bar(0, BAR_INDEX).ok_or(HwError::NoBar)?;
    let m = Mmio(bar);
    let cv = ((m.r32(R_AX_SYS_CFG1) >> 12) & 0xF) as u8;
    // An already powered MAC (warm reboot without PERST of the slot):
    // rtw89_mac_pwr_on's answer to reset_pwr_state's -EBUSY - power off,
    // then on again (2026-12-16, BOARD-UNVERIFIED).
    let was_on = (m.r32(R_AX_IC_PWR_STATE) >> 8) & 0x3 == 1;
    if was_on {
        pwr_off(&m)?;
    }
    pwr_on(&m)?;
    let efuse_autoload = m.r16(R_AX_SYS_WL_EFUSE_CTRL) & B_AX_AUTOLOAD_SUS != 0;
    let mut phy = alloc::vec![0u8; fwp::EFUSE_PHYSICAL_SIZE];
    let mut log = alloc::vec![0xFFu8; fwp::EFUSE_LOGICAL_SIZE];
    efuse_dump(&m, cv, 0, &mut phy)?;
    // rtw89_efuse_read_fw_secure_ax: physical 0x5EC/0x5ED both 0xFF = no
    // secure boot (the only case this driver downloads firmware for).
    let mut sec = [0u8; 2];
    efuse_dump(&m, cv, 0x5EC, &mut sec)?;
    let secure_boot = sec != [0xFF, 0xFF];
    fwp::efuse_logical(&phy, &mut log).map_err(|()| HwError::Efuse)?;
    // rtw89_parse_phycap_map_ax (2026-12-20, BOARD-UNVERIFIED): the block
    // lies behind the 1216-byte map, read with the same dump as 0x5EC.  A
    // failed read is not fatal: the PHY then runs without the trims, as on
    // a chip whose block is not programmed.
    let mut cap = [0xFFu8; 128];
    let phycap_read = efuse_dump(&m, cv, 0x580, &mut cap).is_ok();
    let phycap = if phycap_read {
        super::rtw8852b_phy::bb_gain::PhyCap::parse(&cap)
    } else {
        super::rtw8852b_phy::bb_gain::PhyCap::none()
    };
    // rtw8852bx_phycap_parsing_tssi: eight bytes per path, addresses in
    // decreasing order from 0x5D6 (A) / 0x5AB (B); all 0xFF = not
    // programmed = trim 0.
    let mut rfk_efuse = super::rtw8852b_rfk::RfkEfuse::parse(&log);
    if phycap_read {
        let mut trim = [[0i8; 8]; 2];
        let mut pg = false;
        for (i, top) in [0x5D6usize, 0x5AB].into_iter().enumerate() {
            for (j, t) in trim[i].iter_mut().enumerate() {
                let v = cap[top - 0x580 - j];
                *t = v as i8;
                pg |= v != 0xFF;
            }
        }
        if pg {
            rfk_efuse.tssi_trim = trim;
        }
    }
    let info = HwInfo {
        device: st.device,
        bar,
        cv,
        powered: true,
        was_on,
        efuse_autoload,
        mac: fwp::efuse_mac(&log),
        rfe_type: log[fwp::EFUSE_RFE_TYPE_OFFSET],
        xtal_k: log[fwp::EFUSE_XTAL_K_OFFSET],
        country: [
            log[fwp::EFUSE_COUNTRY_OFFSET],
            log[fwp::EFUSE_COUNTRY_OFFSET + 1],
        ],
        wcpu_fw_ctrl: m.r32(R_AX_WCPU_FW_CTRL),
        secure_efuse: sec,
        rfk_efuse,
        gain_efuse: super::rtw8852b_phy::bb_gain::GainEfuse::parse(&log),
        phycap,
        phycap_read,
    };
    // Firmware download (2026-12-16): result kept in the FWDL diagnostics
    // whatever happens; `probe` itself succeeds once the chip is powered.
    crate::drivers::wifi_rtl8852be_fwdl::run(&m, cv, secure_boot, firmware());
    // Safety: single-threaded console path.
    unsafe { *core::ptr::addr_of_mut!(INFO) = Some(info) };
    Ok(info)
}

/// The embedded firmware container, when `make stage-rtw8852b-fw` staged it.
pub fn firmware() -> Option<&'static [u8]> {
    crate::drivers::rtw8852b_blob::firmware()
}

/// `wifi hw` console readout.
pub fn report(uart: &mut crate::drivers::uart::Uart) {
    use alloc::string::String;
    use core::fmt::Write;
    let mut s = String::new();
    // Never touches the hardware: prints what `wifi hw probe` cached.
    match cached() {
        None => {
            uart.write_line("wifi hw: not probed yet (wifi hw probe powers the chip on)");
        }
        Some(Err(e)) => {
            let _ = write!(s, "wifi hw: rtl8852be not ready: {e:?}");
            uart.write_line(&s);
        }
        Some(Ok(i)) => {
            let cut = (b'A' + i.cv) as char;
            let _ = write!(
                s,
                "wifi hw: rtl8852be 10ec:{:04x} bar=0x{:x} cut=C{}V (cv={}) power={}{}",
                i.device,
                i.bar,
                cut,
                i.cv,
                if i.powered { "on" } else { "off" },
                if i.was_on { " (was on)" } else { "" }
            );
            uart.write_line(&s);
            s.clear();
            match i.mac {
                Some(m) => {
                    let _ = write!(
                        s,
                        "wifi hw: mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} rfe={} xtal_k=0x{:02x} country={}{} efuse_autoload={}",
                        m[0], m[1], m[2], m[3], m[4], m[5], i.rfe_type, i.xtal_k,
                        i.country[0] as char, i.country[1] as char, i.efuse_autoload
                    );
                }
                None => {
                    let _ = write!(
                        s,
                        "wifi hw: mac not programmed in eFuse (autoload={})",
                        i.efuse_autoload
                    );
                }
            }
            uart.write_line(&s);
        }
    }
    s.clear();
    match firmware() {
        None => {
            let _ = write!(
                s,
                "wifi hw: firmware {} not embedded (make stage-rtw8852b-fw)",
                fwp::FW_NAME
            );
        }
        Some(f) => {
            let cv = match cached() {
                Some(Ok(i)) => i.cv,
                _ => 1,
            };
            match fwp::select_normal(f, cv)
                .and_then(|img| fwp::parse_header(img).map(|h| (img.len(), h)))
            {
                Ok((len, h)) => {
                    let _ = write!(
                        s,
                        "wifi hw: firmware {} v{}.{}.{}.{} commit {:08x} {} bytes {} sections (download result below)",
                        fwp::FW_NAME, h.major, h.minor, h.sub, h.idx, h.commit, len, h.section_num
                    );
                }
                Err(e) => {
                    let _ = write!(s, "wifi hw: firmware {} unusable: {e:?}", fwp::FW_NAME);
                }
            }
        }
    }
    uart.write_line(&s);
    crate::drivers::wifi_rtl8852be_fwdl::report(uart);
    crate::drivers::wifi_rtl8852be_radio::report(uart);
}
