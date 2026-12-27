// SPDX-License-Identifier: GPL-2.0-only
//! RTL8852BE firmware download over PCIe (2026-12-16, BOARD-UNVERIFIED).
//!
//! A port of the rtw89 path `rtw89_mac_partial_init` -> `rtw89_fw_download`
//! for the 8852B on PCIe, from torvalds/linux master fetched 2026-12-16
//! (mac.c, pci.c, fw.c, core.c; Copyright(c) 2019-2022 Realtek
//! Corporation, GPL-2.0 OR BSD-3-Clause):
//!
//!  1. `rtw89_mac_ctrl_hci_dma_trx(true)`
//!  2. `rtw89_mac_dmac_pre_init`: hci_func_en, dmac_func_pre_en,
//!     `dle_init(DLFW, SCC)`, `hfc_init(reset, en=0, h2c_en=1)`
//!  3. `rtw89_pci_ops_mac_pre_init_ax` (the 8852B branches only)
//!  4. `__rtw89_fw_download`: disable_cpu, enable_cpu(dlfw), H2C path
//!     ready, FWHDR_DL, FWDL path ready, sections in 2020-byte parts,
//!     5 ms, `fw_check_rdy` (WCPU_FW_CTRL status 7)
//!
//! Every H2C goes through TX channel 12 (the FWCMD queue, no WD pages):
//! one TXBD -> [WD body 24 B][H2C header][payload], kicked by writing the
//! host index and POLLED until the hardware read index catches up (no
//! interrupts, no reclaim queue). DMA memory is low heap (< 4 GiB,
//! identity), cleaned before the chip reads it (RK3588 PCIe is not cache
//! coherent).
//!
//! Debuggable in one board run: the stage reached, the register and value
//! of the poll that timed out, the firmware status code and the program
//! counter dump of `rtw89_fw_dl_fail_dump` are kept and printed by
//! `wifi hw`. Secure-boot parts (eFuse 0x5EC/0x5ED programmed) are refused
//! before anything is sent: the MSS key selection is not ported.
//! Not ported (no effect on the 8852B path, or optional): PCI BER quirk
//! (not set for 8852BE), 8852A/8852C-only steps, ASPM/LTR/CLKREQ
//! (`rtw89_pci_basic_cfg`), BB MCU firmware (8852B has none), C2H
//! handlers (C2H are received and counted, the firmware log text kept).
//!
//! Also here (same day): the 5 tries of `rtw89_fw_download`, the polled
//! normal data path for the station layer (`start_data_path`, `tx_mgmt`
//! on CH8, `tx_data` on ACH0 with the rtw89 WD page, `rx_poll` over RXQ
//! and RPQ) and `stop` for `wifi hw off`. The firmware never reports its
//! version back during or after the download (rtw89 reads it from the
//! file header too), so the version shown is the header's.

use crate::arch::aarch64::{clean_data_cache_range, invalidate_data_cache_range};
use crate::drivers::rtw8852b_fw as fwp;
use crate::drivers::rtw89_sta as sta;
use crate::drivers::wifi_rtl8852be::{delay_us, Mmio};
use alloc::alloc::{alloc_zeroed, Layout};

// MAC / DLE / HFC / CPU (reg.h).
const R_AX_SYS_PW_CTRL: usize = 0x0004;
const R_AX_SYS_CLK_CTRL: usize = 0x0008;
const R_AX_SYS_SDIO_CTRL: usize = 0x0070;
const R_AX_HCI_OPT_CTRL: usize = 0x0074;
const R_AX_PLATFORM_ENABLE: usize = 0x0088;
const R_AX_DBG_CTRL: usize = 0x0058;
const R_AX_DBG_PORT_SEL: usize = 0x00C0;
const R_AX_SYS_STATUS1: usize = 0x00F4;
const R_AX_HALT_H2C_CTRL: usize = 0x0160;
const R_AX_HALT_C2H_CTRL: usize = 0x0164;
const R_AX_HALT_H2C: usize = 0x0168;
const R_AX_HALT_C2H: usize = 0x016C;
const R_AX_WCPU_FW_CTRL: usize = 0x01E0;
const R_AX_BOOT_REASON: usize = 0x01E6;
const R_AX_UDM1: usize = 0x01F4;
const R_AX_UDM2: usize = 0x01F8;
const R_AX_SEC_CTRL: usize = 0x0C00;
const R_AX_HCI_FUNC_EN: usize = 0x8380;
const R_AX_BOOT_DBG: usize = 0x83F0;
const R_AX_DMAC_FUNC_EN: usize = 0x8400;
const R_AX_DMAC_CLK_EN: usize = 0x8404;
const R_AX_HCI_FC_CTRL: usize = 0x8A00;
const R_AX_CH_PAGE_CTRL: usize = 0x8A04;
const R_AX_WDE_PKTBUF_CFG: usize = 0x8C08;
const R_AX_WDE_INI_STATUS: usize = 0x8D00;
const R_AX_PLE_PKTBUF_CFG: usize = 0x9008;
const R_AX_PLE_INI_STATUS: usize = 0x9100;
const R_AX_TX_ADDRESS_INFO_MODE_SETTING: usize = 0x8810;
const R_AX_PKTIN_SETTING: usize = 0x9A00;

const B_AX_WCPU_EN: u32 = 1 << 1;
const B_AX_PLATFORM_EN: u32 = 1 << 0;
const B_AX_APB_WRAP_EN: u32 = 1 << 2;
const B_AX_CPU_CLK_EN: u32 = 1 << 14;
const B_AX_WCPU_FWDL_EN: u32 = 1 << 0;
const B_AX_H2C_PATH_RDY: u32 = 1 << 1;
const B_AX_FWDL_PATH_RDY: u32 = 1 << 2;
const B_AX_HCI_TXDMA_EN: u32 = 1 << 0;
const B_AX_HCI_RXDMA_EN: u32 = 1 << 1;
// DMAC_FUNC_EN: MAC_FUNC 30, DMAC_FUNC 29, DLE_WDE 26, DLE_PLE 23,
// PKT_BUF 22, DISPATCHER 18.
const HCI_FUNC_EN_VAL: u32 = (1 << 30) | (1 << 29) | (1 << 18) | (1 << 22);
const B_AX_DLE_WDE_EN: u32 = 1 << 26;
const B_AX_DLE_PLE_EN: u32 = 1 << 23;
const B_AX_DISPATCHER_CLK_EN: u32 = 1 << 18;
const B_AX_DLE_WDE_CLK_EN: u32 = 1 << 26;
const B_AX_DLE_PLE_CLK_EN: u32 = 1 << 23;
const B_AX_HCI_FC_EN: u32 = 1 << 0;
const B_AX_HCI_FC_CH12_EN: u32 = 1 << 3;

// PCIe HCI (pci.h).
const R_AX_PCIE_INIT_CFG1: usize = 0x1000;
const R_AX_PCIE_INIT_CFG2: usize = 0x1004;
const R_AX_PCIE_PS_CTRL: usize = 0x1008;
const R_AX_PCIE_DMA_STOP1: usize = 0x1010;
const R_AX_TXBD_RWPTR_CLR1: usize = 0x1014;
const R_AX_RXBD_RWPTR_CLR: usize = 0x1018;
const R_AX_PCIE_DMA_BUSY1: usize = 0x101C;
const R_AX_RXQ_RXBD_NUM: usize = 0x1020;
const R_AX_RPQ_RXBD_NUM: usize = 0x1022;
const R_AX_ACH0_TXBD_NUM: usize = 0x1024;
const R_AX_CH8_TXBD_NUM: usize = 0x1034;
const R_AX_CH12_TXBD_NUM: usize = 0x1038;
const R_AX_RXQ_RXBD_IDX: usize = 0x1050;
const R_AX_RPQ_RXBD_IDX: usize = 0x1054;
const R_AX_ACH0_TXBD_IDX: usize = 0x1058;
const R_AX_CH8_TXBD_IDX: usize = 0x1078;
const R_AX_ACH0_TXBD_DESA_L: usize = 0x1110;
const R_AX_CH8_TXBD_DESA_L: usize = 0x1150;
const R_AX_ACH0_BDRAM_CTRL: usize = 0x1200;
const R_AX_CH8_BDRAM_CTRL: usize = 0x1220;
const R_AX_CH12_TXBD_IDX: usize = 0x1080;
const R_AX_MDIO_CFG: usize = 0x10A0;
const R_AX_MDIO_WDATA: usize = 0x10A4;
const R_AX_MDIO_RDATA: usize = 0x10A6;
const R_AX_RXQ_RXBD_DESA_L: usize = 0x1100;
const R_AX_RPQ_RXBD_DESA_L: usize = 0x1108;
const R_AX_CH12_TXBD_DESA_L: usize = 0x1160;
const R_AX_PCIE_DBG_CTRL: usize = 0x11C0;
const R_AX_LBC_WATCHDOG: usize = 0x11D8;
const R_AX_CH12_BDRAM_CTRL: usize = 0x1228;
const R_AX_PCIE_EXP_CTRL: usize = 0x13F0;

const B_AX_RST_BDRAM: u32 = 1 << 3;
const B_AX_TXHCI_EN: u32 = 1 << 11;
const B_AX_LATENCY_CONTROL: u32 = 1 << 12;
const B_AX_RXHCI_EN: u32 = 1 << 13;
const B_AX_RXBD_MODE: u32 = 1 << 18;
const B_AX_PCIE_TXRST_KEEP_REG: u32 = 1 << 22;
const B_AX_PCIE_RXRST_KEEP_REG: u32 = 1 << 23;
const B_AX_STOP_CH12: u32 = 1 << 18;
const B_AX_STOP_WPDMA: u32 = 1 << 19;
const B_AX_STOP_PCIEIO: u32 = 1 << 20;
/// ACH0-3 (8-11), CH8 16, CH9 17, CH12 18.
const TX_STOP1_MASK_V1: u32 = (0xF << 8) | (1 << 16) | (1 << 17) | (1 << 18);
const DMA_BUSY1_CHECK_V1: u32 = TX_STOP1_MASK_V1;
const RX_BUSY: u32 = 0x3; // RXQ_BUSY | RPQ_BUSY
const CLR_TX_IDX: u32 = 0xF | (1 << 8) | (1 << 9) | (1 << 10);
const CLR_RX_IDX: u32 = 0x3;
const B_AX_L1OFF_PWR_OFF_EN: u32 = 1 << 5;
const B_AX_PSUS_OFF_CAPC_EN: u32 = 1 << 14;
const B_AX_PCIE_DIS_WLSUS_AFT_PDN: u32 = 1 << 14;
const B_AX_PCIE_DIS_L2_CTRL_LDO_HCI: u32 = 1 << 15;
const BIT_WAKE_CTRL: u32 = 1 << 5;
const B_AX_SIC_EN_FORCE_CLKREQ: u32 = 1 << 4;
const B_AX_EN_STUCK_DBG: u32 = 1 << 0;
const B_AX_ASFF_FULL_NO_STK: u32 = 1 << 1;
const B_AX_MDIO_WFLAG: u16 = 1 << 8;
const B_AX_MDIO_RFLAG: u16 = 1 << 9;

// MDIO PHY registers (pci.h) and the config-space bytes.
const RAC_REG_REV2: u8 = 0x1B;
const RAC_REG_FLD_0: u8 = 0x1D;
const RAC_CTRL_PPR_V1: u8 = 0x30;
const B_AX_CALIB_EN: u16 = 1 << 13;
const RTW89_PCIE_PHY_RATE: usize = 0x82;
const RTW89_PCIE_L1_CTRL: usize = 0x719;
const RTW89_PCIE_BIT_L1: u8 = 1 << 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Gen {
    G1,
    G2,
}

/// The stage `run` reached; the last one is where it stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Stage {
    #[default]
    NotRun,
    NoFirmware,
    FirmwareUnusable,
    SecureBootUnsupported,
    DmaAlloc,
    DlePreInit,
    HfcPreInit,
    PciPreInit,
    DisableCpu,
    EnableCpu,
    H2cPathReady,
    HeaderSent,
    FwdlPathReady,
    Sections,
    FwReady,
    Done,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Diag {
    pub stage: Stage,
    pub ok: bool,
    /// The poll that timed out: (what, register, last value read).
    pub timeout: Option<(&'static str, usize, u32)>,
    pub fw_status: u8,
    pub wcpu_fw_ctrl: u32,
    pub boot_dbg: u32,
    pub pc: [u32; 15],
    pub h2c_sent: u32,
    pub bytes_sent: u32,
    pub fw_ver: (u8, u8, u8, u8),
    pub phy_rate: u8,
    pub attempts: u8,
    pub h2c_seq: u8,
}

static mut DIAG: Diag = Diag {
    stage: Stage::NotRun,
    ok: false,
    timeout: None,
    fw_status: 0,
    wcpu_fw_ctrl: 0,
    boot_dbg: 0,
    pc: [0; 15],
    h2c_sent: 0,
    bytes_sent: 0,
    fw_ver: (0, 0, 0, 0),
    phy_rate: 0,
    attempts: 0,
    h2c_seq: 0,
};

pub fn diag() -> Diag {
    // Safety: single-threaded console path.
    unsafe { *core::ptr::addr_of!(DIAG) }
}

fn set_diag(d: &Diag) {
    // Safety: single-threaded console path.
    unsafe { *core::ptr::addr_of_mut!(DIAG) = *d };
}

const CH12_LEN: usize = 16;
/// 64, not 16 (2026-12-20).  rtw89 keeps `RTW89_PCI_TXBD_NUM_MAX` BDs and
/// `RTW89_PCI_TXWD_NUM_MAX` WD pages per data ring (256 / 512 from memory:
/// pci.h is not in the reference copy); with 16 slots and one report per
/// poll a burst filled the ring (`busy=`).  64 = the width of the `busy`
/// word and a full A-MPDU window.  A WD page is now picked from the free
/// ones (as rtw89's `txwd` pool), no longer tied to the BD index, so one
/// frame whose report is late does not block the ring.
const ACH0_LEN: usize = 64;
const CH8_LEN: usize = 16;
/// 128, not 32 (2026-12-19): the MAC adds one entry per PPDU it hears
/// (status reports, 12-39 thousand against about a thousand frames on the
/// board), so 32 entries filled between two polls on a busy channel and
/// the chip dropped replies it had already acknowledged.  Linux: 512,
/// drained by interrupt.
const RXQ_LEN: usize = 128;
const RPQ_LEN: usize = 16;
/// `RTW89_PCI_RX_BUF_SIZE`.
const RX_BUF: usize = 11454 + 40 + 4;
const TX_BUF: usize = 2048;
/// One 802.11 frame (no FCS) per TX slot: 2304 MSDU + header + CCMP.
const FRAME_BUF: usize = 2560;

/// A normal TX channel: TXBDs, one WD page and one frame buffer per slot.
/// `busy` has a bit per slot from kick until its release report (RPP on
/// RPQ) names that WD seq, as rtw89 keeps a WD page until its RPP.
struct TxRing {
    bd: *mut u8,
    wd: *mut u8,
    buf: *mut u8,
    len: usize,
    wp: u16,
    busy: u64,
    idx_reg: usize,
}

/// An RX ring: RXBDs, each pointing at its own `RX_BUF` buffer for good.
struct RxRing {
    bd: *mut u8,
    bufs: [*mut u8; RXQ_LEN],
    len: usize,
    /// Next entry to read = rtw89 `bd_ring->wp` (the host index).
    rp: u16,
    idx_reg: usize,
}

struct Dma {
    ch12: *mut u8,
    txbuf: *mut u8,
    /// CH12 host write index.
    wp: u16,
    ach0: TxRing,
    ch8: TxRing,
    rxq: RxRing,
    rpq: RxRing,
}

fn dma_alloc(bytes: usize) -> Option<*mut u8> {
    let l = Layout::from_size_align(bytes, 256).ok()?;
    // Safety: non-zero size, valid layout.
    let p = unsafe { alloc_zeroed(l) };
    if p.is_null() || (p as usize) + bytes > 0x1_0000_0000 {
        return None;
    }
    Some(p)
}

fn clean(p: *const u8, n: usize) {
    clean_data_cache_range(p as usize, p as usize + n);
}

fn inval(p: *const u8, n: usize) {
    invalidate_data_cache_range(p as usize, p as usize + n);
}

/// RXBD {buf_size, opt, dma} each pointing at a buffer (rtw89 keeps the
/// ring full of buffers from allocation on).
fn rx_ring(len: usize, idx_reg: usize) -> Option<RxRing> {
    let bd = dma_alloc(len * 8)?;
    let mut bufs = [core::ptr::null_mut(); RXQ_LEN];
    for (i, slot) in bufs.iter_mut().enumerate().take(len) {
        let b = dma_alloc(RX_BUF)?;
        clean(b, RX_BUF);
        *slot = b;
        // Safety: bd has `len` 8-byte entries.
        unsafe {
            let e = bd.add(i * 8);
            (e as *mut u16).write_volatile(RX_BUF as u16);
            (e.add(2) as *mut u16).write_volatile(0);
            (e.add(4) as *mut u32).write_volatile(b as u32);
        }
    }
    clean(bd, len * 8);
    Some(RxRing {
        bd,
        bufs,
        len,
        rp: 0,
        idx_reg,
    })
}

fn tx_ring(len: usize, idx_reg: usize) -> Option<TxRing> {
    let bd = dma_alloc(len * 8)?;
    let wd = dma_alloc(len * fwp::TXWD_PAGE_LEN)?;
    let buf = dma_alloc(len * FRAME_BUF)?;
    clean(bd, len * 8);
    Some(TxRing {
        bd,
        wd,
        buf,
        len,
        wp: 0,
        busy: 0,
        idx_reg,
    })
}

fn dma_new() -> Option<Dma> {
    let ch12 = dma_alloc(CH12_LEN * 8)?;
    clean(ch12, CH12_LEN * 8);
    Some(Dma {
        ch12,
        txbuf: dma_alloc(TX_BUF)?,
        wp: 0,
        ach0: tx_ring(ACH0_LEN, R_AX_ACH0_TXBD_IDX)?,
        ch8: tx_ring(CH8_LEN, R_AX_CH8_TXBD_IDX)?,
        rxq: rx_ring(RXQ_LEN, R_AX_RXQ_RXBD_IDX)?,
        rpq: rx_ring(RPQ_LEN, R_AX_RPQ_RXBD_IDX)?,
    })
}

/// The rings and the MMIO base after a download; the data path runs on
/// them. Allocated once per boot (the low heap is a bump allocator) and
/// reused by a later `wifi hw probe` after `wifi hw off`.
struct Hw {
    bar: usize,
    dma: Dma,
    data_on: bool,
}

static mut HW: Option<Hw> = None;
static mut DMA_SPARE: Option<Dma> = None;

fn hw() -> Option<&'static mut Hw> {
    // Safety: single-threaded console / station-layer path.
    unsafe { (*core::ptr::addr_of_mut!(HW)).as_mut() }
}

struct Fw<'a> {
    m: &'a Mmio,
    d: Diag,
}

impl Fw<'_> {
    fn poll32(
        &mut self,
        what: &'static str,
        reg: usize,
        step: u64,
        max: u64,
        f: impl Fn(u32) -> bool,
    ) -> bool {
        if self.m.poll(reg, step, max, &f) {
            true
        } else {
            self.d.timeout = Some((what, reg, self.m.r32(reg)));
            false
        }
    }

    // ── MDIO (pci.c rtw89_pci_check_mdio and friends) ──
    fn mdio_go(&mut self, addr: u8, gen: Gen, rw: u16) -> bool {
        let m = self.m;
        m.w8(R_AX_MDIO_CFG, addr & 0x1F);
        let mut v = m.r16(R_AX_MDIO_CFG);
        let page: u16 = match (gen, addr < 0x20) {
            (Gen::G1, true) => 0,
            (Gen::G1, false) => 1,
            (Gen::G2, true) => 2,
            (Gen::G2, false) => 3,
        };
        v = (v & !(0x3 << 12)) | (page << 12);
        m.w16(R_AX_MDIO_CFG, v);
        m.w16(R_AX_MDIO_CFG, m.r16(R_AX_MDIO_CFG) | rw);
        let mut t = 0;
        loop {
            let r = m.r16(R_AX_MDIO_CFG);
            if r & rw == 0 {
                return true;
            }
            if t >= 2000 {
                self.d.timeout = Some(("mdio", R_AX_MDIO_CFG, u32::from(r)));
                return false;
            }
            delay_us(10);
            t += 10;
        }
    }
    fn mdio_r(&mut self, addr: u8, gen: Gen) -> Option<u16> {
        self.mdio_go(addr, gen, B_AX_MDIO_RFLAG)
            .then(|| self.m.r16(R_AX_MDIO_RDATA))
    }
    fn mdio_w(&mut self, addr: u8, v: u16, gen: Gen) -> bool {
        self.m.w16(R_AX_MDIO_WDATA, v);
        self.mdio_go(addr, gen, B_AX_MDIO_WFLAG)
    }
    fn mdio_mask(&mut self, addr: u8, mask: u16, data: u16, gen: Gen) -> bool {
        let Some(v) = self.mdio_r(addr, gen) else {
            return false;
        };
        let sh = mask.trailing_zeros();
        self.mdio_w(addr, (v & !mask) | ((data << sh) & mask), gen)
    }

    // ── step 2: rtw89_mac_dmac_pre_init ──
    fn dmac_pre_init(&mut self) -> bool {
        let m = self.m;
        self.d.stage = Stage::DlePreInit;
        m.w32(R_AX_DMAC_FUNC_EN, HCI_FUNC_EN_VAL); // hci_func_en_ax
        m.w32(R_AX_DMAC_CLK_EN, B_AX_DISPATCHER_CLK_EN); // dmac_func_pre_en_ax
                                                         // dle_init(DLFW): check_mac_en(DMAC), func off, clk on, mix, quota.
        let fe = m.r32(R_AX_DMAC_FUNC_EN);
        if fe & ((1 << 30) | (1 << 29)) != (1 << 30) | (1 << 29) {
            self.d.timeout = Some(("dmac-en", R_AX_DMAC_FUNC_EN, fe));
            return false;
        }
        m.clr32(R_AX_DMAC_FUNC_EN, B_AX_DLE_WDE_EN | B_AX_DLE_PLE_EN);
        m.set32(R_AX_DMAC_CLK_EN, B_AX_DLE_WDE_CLK_EN | B_AX_DLE_PLE_CLK_EN);
        let (w, p) = fwp::dlfw_pktbuf_cfg(m.r32(R_AX_WDE_PKTBUF_CFG), m.r32(R_AX_PLE_PKTBUF_CFG));
        m.w32(R_AX_WDE_PKTBUF_CFG, w);
        m.w32(R_AX_PLE_PKTBUF_CFG, p);
        for (r, v) in fwp::DLFW_QUOTAS {
            m.w32(r, v);
        }
        m.set32(R_AX_DMAC_FUNC_EN, B_AX_DLE_WDE_EN | B_AX_DLE_PLE_EN);
        if !self.poll32("wde-ini-rdy", R_AX_WDE_INI_STATUS, 1, 2000, |v| v & 3 == 3)
            || !self.poll32("ple-ini-rdy", R_AX_PLE_INI_STATUS, 1, 2000, |v| v & 3 == 3)
        {
            m.clr32(R_AX_DMAC_FUNC_EN, B_AX_DLE_WDE_EN | B_AX_DLE_PLE_EN);
            return false;
        }
        // hfc_init(reset, en = false, h2c_en = true): func off, then only
        // the H2C precedence (hfc_preccfg_pcie: h2c_prec 40, full_cond 0)
        // and CH12 flow control on.
        self.d.stage = Stage::HfcPreInit;
        let v = m.r32(R_AX_HCI_FC_CTRL) & !(B_AX_HCI_FC_EN | B_AX_HCI_FC_CH12_EN);
        m.w32(R_AX_HCI_FC_CTRL, v);
        m.w32(R_AX_CH_PAGE_CTRL, 40 << 16);
        m.mask32(R_AX_HCI_FC_CTRL, 0x3 << 10, 0);
        let v = (m.r32(R_AX_HCI_FC_CTRL) & !B_AX_HCI_FC_EN) | B_AX_HCI_FC_CH12_EN;
        m.w32(R_AX_HCI_FC_CTRL, v);
        true
    }

    // ── step 3: rtw89_pci_ops_mac_pre_init_ax, 8852B branches ──
    fn pci_pre_init(&mut self, dma: &mut Dma) -> bool {
        let m = self.m;
        self.d.stage = Stage::PciPreInit;
        // ber: quirk not set; rxdma_prefth: 8852A only.
        m.clr32(R_AX_PCIE_PS_CTRL, B_AX_L1OFF_PWR_OFF_EN); // l1off_pwroff
                                                           // deglitch_setting, l2_rxen_lat: 8852A/C only.
        m.clr32(R_AX_SYS_PW_CTRL, B_AX_PSUS_OFF_CAPC_EN); // aphy_pwrcut
        m.set32(R_AX_SYS_SDIO_CTRL, B_AX_PCIE_DIS_L2_CTRL_LDO_HCI); // hci_ldo
        m.clr32(R_AX_SYS_SDIO_CTRL, B_AX_PCIE_DIS_WLSUS_AFT_PDN);
        // dphy_delay: RAC_REG_REV2 CMU_EN_DLY (15:12) = 25 us, Gen1.
        if !self.mdio_mask(RAC_REG_REV2, 0xF << 12, 0x1, Gen::G1) {
            return false;
        }
        // autok_x: RAC_REG_FLD_0 AUTOK_N (3:2) = 4, Gen1.
        if !self.mdio_mask(RAC_REG_FLD_0, 0x3 << 2, 0x3, Gen::G1) {
            return false;
        }
        if !self.auto_refclk_cal() {
            return false;
        }
        m.set32(R_AX_HCI_OPT_CTRL, BIT_WAKE_CTRL); // power_wake_ax(true)
                                                   // autoload_hang, l12_vmain, gen2_force_ib, l1_ent_lat, wd_exit_l1:
                                                   // 8852C only.
        m.clr32(R_AX_PCIE_EXP_CTRL, B_AX_SIC_EN_FORCE_CLKREQ); // set_sic
                                                               // set_lbc: lbc_en, timer 2 ms (enum 8), flag + en, then set again.
        let mut lbc = m.r32(R_AX_LBC_WATCHDOG);
        lbc = (lbc & !(0xF << 4)) | (8 << 4) | (1 << 1) | 1;
        m.w32(R_AX_LBC_WATCHDOG, lbc);
        m.set32(R_AX_LBC_WATCHDOG, lbc);
        // set_io_rcy: 8852C only. set_dbg:
        m.set32(
            R_AX_PCIE_DBG_CTRL,
            B_AX_ASFF_FULL_NO_STK | B_AX_EN_STUCK_DBG,
        );
        m.mask32(
            R_AX_PCIE_EXP_CTRL,
            B_AX_EN_STUCK_DBG | B_AX_ASFF_FULL_NO_STK,
            B_AX_EN_STUCK_DBG,
        );
        m.set32(
            R_AX_PCIE_INIT_CFG1,
            B_AX_PCIE_TXRST_KEEP_REG | B_AX_PCIE_RXRST_KEEP_REG,
        ); // keep_reg

        m.set32(R_AX_PCIE_DMA_STOP1, B_AX_STOP_WPDMA);
        // ctrl_dma_all(false): dma_io stop, then TX/RX HCI off.
        m.set32(R_AX_PCIE_DMA_STOP1, B_AX_STOP_PCIEIO);
        m.clr32(R_AX_PCIE_INIT_CFG1, B_AX_RXHCI_EN | B_AX_TXHCI_EN);
        if !self.poll32("txdma-idle", R_AX_PCIE_DMA_BUSY1, 10, 100, |v| {
            v & DMA_BUSY1_CHECK_V1 == 0
        }) || !self.poll32("rxdma-idle", R_AX_PCIE_DMA_BUSY1, 10, 100, |v| {
            v & RX_BUSY == 0
        }) {
            return false;
        }
        m.set32(R_AX_TXBD_RWPTR_CLR1, CLR_TX_IDX); // clr_idx_all
        m.set32(R_AX_RXBD_RWPTR_CLR, CLR_RX_IDX);
        self.mode_op();
        self.reset_rings(dma);
        m.set32(R_AX_PCIE_INIT_CFG1, B_AX_RST_BDRAM); // rst_bdram_ax
        if !self.poll32("rst-bdram", R_AX_PCIE_INIT_CFG1, 1, 100, |v| {
            v & B_AX_RST_BDRAM == 0
        }) {
            return false;
        }
        m.set32(R_AX_PCIE_DMA_STOP1, TX_STOP1_MASK_V1); // all TX channels off
        m.clr32(R_AX_PCIE_DMA_STOP1, B_AX_STOP_CH12); // ... but the FW one
                                                      // ctrl_dma_all(true).
        m.clr32(R_AX_PCIE_DMA_STOP1, B_AX_STOP_PCIEIO);
        m.set32(R_AX_PCIE_INIT_CFG1, B_AX_RXHCI_EN | B_AX_TXHCI_EN);
        true
    }

    /// `rtw89_pci_auto_refclk_cal(rtwdev, false)`: with autook_en false it
    /// only switches the reference-clock calibration OFF, with ASPM L1
    /// held off in config space meanwhile.
    fn auto_refclk_cal(&mut self) -> bool {
        use crate::drivers::pcie_rk3588 as pc;
        let Some(rate) = pc::ep_cfg_read8(0, RTW89_PCIE_PHY_RATE) else {
            self.d.timeout = Some(("cfg-phy-rate", RTW89_PCIE_PHY_RATE, 0));
            return false;
        };
        self.d.phy_rate = rate;
        let gen = match rate & 0x3 {
            1 => Gen::G1,
            2 => Gen::G2,
            _ => {
                self.d.timeout = Some(("phy-rate", RTW89_PCIE_PHY_RATE, u32::from(rate)));
                return false;
            }
        };
        let bdr = pc::ep_cfg_read8(0, RTW89_PCIE_L1_CTRL).unwrap_or(0);
        let l1 = bdr & RTW89_PCIE_BIT_L1 != 0;
        if l1 {
            pc::ep_cfg_write8(0, RTW89_PCIE_L1_CTRL, bdr & !RTW89_PCIE_BIT_L1);
        }
        let mut ok = true;
        match self.mdio_r(RAC_CTRL_PPR_V1, gen) {
            Some(v) if v & B_AX_CALIB_EN != 0 => {
                ok = self.mdio_w(RAC_CTRL_PPR_V1, v & !B_AX_CALIB_EN, gen);
            }
            Some(_) => {}
            None => ok = false,
        }
        if l1 {
            pc::ep_cfg_write8(0, RTW89_PCIE_L1_CTRL, bdr);
        }
        ok
    }

    /// `rtw89_pci_mode_op` with the rtw8852b_pci_info values.
    fn mode_op(&mut self) {
        let m = self.m;
        // txbd/rxbd trunc mode TRUNC: no write for 8852B. rxbd_mode PKT:
        m.clr32(R_AX_PCIE_INIT_CFG1, B_AX_RXBD_MODE);
        m.mask32(R_AX_PCIE_INIT_CFG1, 0x7 << 8, 7); // MAX_TXDMA = 2048 B (7)
        m.mask32(R_AX_PCIE_INIT_CFG1, 0x7 << 14, 3); // MAX_RXDMA = 128 B (3)
        m.set32(R_AX_PCIE_INIT_CFG1, B_AX_LATENCY_CONTROL); // tag MULTI
        m.mask32(R_AX_PCIE_EXP_CTRL, 0x7 << 16, 7); // MAX_TAG_NUM = 8 (7)
        m.mask32(R_AX_PCIE_INIT_CFG2, 0xF << 24, 1); // WD_ITVL_IDLE 256 ns
        m.mask32(R_AX_PCIE_INIT_CFG2, 0xF << 16, 1); // WD_ITVL_ACT 256 ns
        m.set32(R_AX_TX_ADDRESS_INFO_MODE_SETTING, 1); // HOST_ADDR_INFO_8B_SEL
        m.clr32(R_AX_PKTIN_SETTING, 1 << 1); // WD_ADDR_INFO_LENGTH
    }

    /// `rtw89_pci_reset_trx_rings` for the channels this driver uses:
    /// ACH0 (BD RAM single table: start 0, max 5, min 2), CH8 (20, 4, 1),
    /// CH12 (28, 4, 1), RXQ and RPQ. ACH1-3 and CH9 get no ring and stay
    /// stopped (rtw89 rings them too; nothing here queues on them).
    fn reset_rings(&mut self, dma: &mut Dma) {
        let m = self.m;
        dma.wp = 0;
        m.w16(R_AX_CH12_TXBD_NUM, CH12_LEN as u16);
        m.w32(R_AX_CH12_BDRAM_CTRL, 28 | (4 << 8) | (1 << 16));
        m.w32(R_AX_CH12_TXBD_DESA_L, dma.ch12 as u32);
        m.w32(R_AX_CH12_TXBD_DESA_L + 4, 0);
        for (r, num, ctrl, bdram, desa) in [
            (
                &mut dma.ach0,
                R_AX_ACH0_TXBD_NUM,
                R_AX_ACH0_BDRAM_CTRL,
                2 << 16 | 5 << 8,
                R_AX_ACH0_TXBD_DESA_L,
            ),
            (
                &mut dma.ch8,
                R_AX_CH8_TXBD_NUM,
                R_AX_CH8_BDRAM_CTRL,
                1 << 16 | 4 << 8 | 20,
                R_AX_CH8_TXBD_DESA_L,
            ),
        ] {
            r.wp = 0;
            r.busy = 0;
            m.w16(num, r.len as u16);
            m.w32(ctrl, bdram);
            m.w32(desa, r.bd as u32);
            m.w32(desa + 4, 0);
        }
        for (r, num, desa) in [
            (&mut dma.rxq, R_AX_RXQ_RXBD_NUM, R_AX_RXQ_RXBD_DESA_L),
            (&mut dma.rpq, R_AX_RPQ_RXBD_NUM, R_AX_RPQ_RXBD_DESA_L),
        ] {
            r.rp = 0;
            m.w16(num, r.len as u16);
            m.w32(desa, r.bd as u32);
            m.w32(desa + 4, 0);
        }
    }

    /// One FWCMD on CH12: WD body + `pkt` copied to the bounce buffer, one
    /// TXBD (LS), host index kicked, hardware read index polled.
    fn h2c(&mut self, dma: &mut Dma, parts: &[&[u8]], fw_dl: bool) -> bool {
        let pkt: usize = parts.iter().map(|p| p.len()).sum();
        let total = fwp::TXWD_BODY_LEN + pkt;
        if total > TX_BUF {
            return false;
        }
        let wd = fwp::txwd_fwcmd(pkt, fw_dl);
        // Safety: txbuf is TX_BUF bytes; ch12 has CH12_LEN entries.
        unsafe {
            core::ptr::copy_nonoverlapping(wd.as_ptr(), dma.txbuf, wd.len());
            let mut o = fwp::TXWD_BODY_LEN;
            for p in parts {
                core::ptr::copy_nonoverlapping(p.as_ptr(), dma.txbuf.add(o), p.len());
                o += p.len();
            }
            clean(dma.txbuf, total);
            let e = dma.ch12.add(dma.wp as usize * 8);
            (e as *mut u16).write_volatile(total as u16);
            (e.add(2) as *mut u16).write_volatile(1 << 14); // OPT_LS, DMA_HI 0
            (e.add(4) as *mut u32).write_volatile(dma.txbuf as u32);
            clean(e, 8);
        }
        dma.wp = (dma.wp + 1) % CH12_LEN as u16;
        self.m.w16(R_AX_CH12_TXBD_IDX, dma.wp);
        let want = u32::from(dma.wp);
        if !self.poll32("ch12-hw-idx", R_AX_CH12_TXBD_IDX, 10, 100_000, |v| {
            (v >> 16) & 0xFFF == want
        }) {
            return false;
        }
        self.d.h2c_sent += 1;
        self.d.bytes_sent += pkt as u32;
        true
    }

    // ── step 4: __rtw89_fw_download ──
    fn disable_cpu(&mut self) {
        let m = self.m;
        self.d.stage = Stage::DisableCpu;
        m.clr32(R_AX_PLATFORM_ENABLE, B_AX_WCPU_EN);
        m.clr32(
            R_AX_WCPU_FW_CTRL,
            B_AX_WCPU_FWDL_EN | B_AX_H2C_PATH_RDY | B_AX_FWDL_PATH_RDY,
        );
        m.clr32(R_AX_SYS_CLK_CTRL, B_AX_CPU_CLK_EN);
        // rtw89_disable_fw_watchdog, rtl885xb branch.
        m.clr32(R_AX_PLATFORM_ENABLE, B_AX_APB_WRAP_EN);
        m.set32(R_AX_PLATFORM_ENABLE, B_AX_APB_WRAP_EN);
        m.clr32(R_AX_PLATFORM_ENABLE, B_AX_PLATFORM_EN);
        m.set32(R_AX_PLATFORM_ENABLE, B_AX_PLATFORM_EN);
    }

    fn enable_cpu(&mut self) -> bool {
        let m = self.m;
        self.d.stage = Stage::EnableCpu;
        let pe = m.r32(R_AX_PLATFORM_ENABLE);
        if pe & B_AX_WCPU_EN != 0 {
            self.d.timeout = Some(("wcpu-already-on", R_AX_PLATFORM_ENABLE, pe));
            return false;
        }
        for r in [
            R_AX_UDM1,
            R_AX_UDM2,
            R_AX_HALT_H2C_CTRL,
            R_AX_HALT_C2H_CTRL,
            R_AX_HALT_H2C,
            R_AX_HALT_C2H,
        ] {
            m.w32(r, 0);
        }
        m.set32(R_AX_SYS_CLK_CTRL, B_AX_CPU_CLK_EN);
        let mut v = m.r32(R_AX_WCPU_FW_CTRL);
        v &= !(B_AX_WCPU_FWDL_EN | B_AX_H2C_PATH_RDY | B_AX_FWDL_PATH_RDY);
        v &= !(0x7 << 5); // FWDL_STS = INITIAL_STATE (0)
        v |= B_AX_WCPU_FWDL_EN; // dlfw
        m.w32(R_AX_WCPU_FW_CTRL, v);
        m.mask32(R_AX_SEC_CTRL, 0x3 << 16, 0x2); // rtl885xb IDMEM size
        m.w16(R_AX_BOOT_REASON, m.r16(R_AX_BOOT_REASON) & !0x7); // boot reason 0
        m.set32(R_AX_PLATFORM_ENABLE, B_AX_WCPU_EN);
        true
    }

    fn path_ready(&mut self, bit: u32, what: &'static str) -> bool {
        // read_poll_timeout_atomic(read8, 1 us, FWDL_WAIT_CNT = 400000).
        self.poll32(what, R_AX_WCPU_FW_CTRL, 1, 400_000, |v| v & bit != 0)
    }

    fn fail_dump(&mut self) {
        let m = self.m;
        self.d.wcpu_fw_ctrl = m.r32(R_AX_WCPU_FW_CTRL);
        self.d.boot_dbg = m.r32(R_AX_BOOT_DBG);
        // rtw89_fw_prog_cnt_dump: DBG_SEL0/1 = 0xF2, SYS_STATUS1 sel = 1.
        m.w32(R_AX_DBG_CTRL, 0xF2 | (0xF2 << 16));
        m.mask32(R_AX_SYS_STATUS1, 0x3 << 16, 1);
        for i in 0..15 {
            self.d.pc[i] = m.r32(R_AX_DBG_PORT_SEL);
            delay_us(10);
        }
    }
}

/// Power-on's sequel: DMA/PCI pre-init once, then the download with
/// rtw89's 5 tries (`rtw89_fw_download`). The outcome is kept for
/// `wifi hw`; on success the rings stay for the data path.
pub fn run(m: &Mmio, cv: u8, secure_boot: bool, file: Option<&'static [u8]>) {
    let mut f = Fw {
        m,
        d: Diag::default(),
    };
    // Safety: single-threaded console path.
    let spare = unsafe { (*core::ptr::addr_of_mut!(DMA_SPARE)).take() };
    let mut dma = spare.or_else(dma_new);
    let ok = run_inner(&mut f, cv, secure_boot, file, dma.as_mut());
    f.d.ok = ok;
    if ok {
        f.d.stage = Stage::Done;
    } else if !matches!(
        f.d.stage,
        Stage::NoFirmware
            | Stage::FirmwareUnusable
            | Stage::SecureBootUnsupported
            | Stage::DmaAlloc
    ) {
        f.fail_dump();
    }
    f.d.wcpu_fw_ctrl = m.r32(R_AX_WCPU_FW_CTRL);
    set_diag(&f.d);
    if let Some(dma) = dma {
        // Safety: single-threaded console path.
        unsafe {
            if ok {
                *core::ptr::addr_of_mut!(HW) = Some(Hw {
                    bar: m.0,
                    dma,
                    data_on: false,
                });
            } else {
                *core::ptr::addr_of_mut!(DMA_SPARE) = Some(dma);
            }
        }
    }
    if ok {
        // Pick up what the firmware sends after boot (C2H logs, acks).
        delay_us(10_000);
        let _ = rx_poll(&mut |_, _| {});
    }
}

fn run_inner(
    f: &mut Fw,
    cv: u8,
    secure_boot: bool,
    file: Option<&'static [u8]>,
    dma: Option<&mut Dma>,
) -> bool {
    let Some(file) = file else {
        f.d.stage = Stage::NoFirmware;
        return false;
    };
    let parsed =
        fwp::select_normal(file, cv).and_then(|img| fwp::parse_header(img).map(|h| (img, h)));
    let Ok((img, info)) = parsed else {
        f.d.stage = Stage::FirmwareUnusable;
        return false;
    };
    f.d.fw_ver = (info.major, info.minor, info.sub, info.idx);
    if secure_boot {
        f.d.stage = Stage::SecureBootUnsupported;
        return false;
    }
    f.d.stage = Stage::DmaAlloc;
    let Some(dma) = dma else {
        return false;
    };
    let mut hdr = [0u8; 256];
    let Some(hn) = fwp::fwdl_header(img, &info, &mut hdr) else {
        f.d.stage = Stage::FirmwareUnusable;
        return false;
    };
    let m = f.m;
    // 1. rtw89_mac_ctrl_hci_dma_trx(true).
    m.set32(R_AX_HCI_FUNC_EN, B_AX_HCI_TXDMA_EN | B_AX_HCI_RXDMA_EN);
    // 2./3.
    if !f.dmac_pre_init() || !f.pci_pre_init(dma) {
        return false;
    }
    // 4. rtw89_fw_download: up to 5 tries of __rtw89_fw_download (no
    // re-init between tries, as rtw89). The timeout shown is the last
    // try's; `attempts` says how many ran.
    for attempt in 1..=5u8 {
        f.d.attempts = attempt;
        f.d.timeout = None;
        if fw_try(f, dma, img, &info, &hdr[..hn]) {
            return true;
        }
    }
    false
}

/// `__rtw89_fw_download` (secure IDMEM share mode is a no-op: not secure).
fn fw_try(f: &mut Fw, dma: &mut Dma, img: &[u8], info: &fwp::FwInfo, hdr: &[u8]) -> bool {
    let m = f.m;
    f.disable_cpu();
    if !f.enable_cpu() {
        return false;
    }
    f.d.stage = Stage::H2cPathReady;
    if !f.path_ready(B_AX_H2C_PATH_RDY, "h2c-path-rdy") {
        return false;
    }
    f.d.stage = Stage::HeaderSent;
    // rtw89 numbers every H2C (fw.h2c_seq); one per try here.
    let h2c = fwp::h2c_fwdl_hdr(f.d.h2c_seq, hdr.len());
    f.d.h2c_seq = f.d.h2c_seq.wrapping_add(1);
    if !f.h2c(dma, &[&h2c, hdr], false) {
        return false;
    }
    f.d.stage = Stage::FwdlPathReady;
    if !f.path_ready(B_AX_FWDL_PATH_RDY, "fwdl-path-rdy") {
        return false;
    }
    m.w32(R_AX_HALT_H2C_CTRL, 0);
    m.w32(R_AX_HALT_C2H_CTRL, 0);
    f.d.stage = Stage::Sections;
    let mut parts = [(0u32, 0u32); 256];
    for s in &info.sections[..info.section_num] {
        let n = fwp::section_parts(s, &mut parts);
        for &(off, len) in &parts[..n] {
            let chunk = &img[off as usize..(off + len) as usize];
            if !f.h2c(dma, &[chunk], true) {
                return false;
            }
        }
    }
    delay_us(5000);
    // rtw89_fw_check_rdy(FREERTOS_DONE): WCPU_FW_CTRL[7:5] == 7.
    f.d.stage = Stage::FwReady;
    let ok = f.poll32("fw-init-rdy", R_AX_WCPU_FW_CTRL, 1, 400_000, |v| {
        (v >> 5) & 7 == 7
    });
    f.d.fw_status = ((m.r32(R_AX_WCPU_FW_CTRL) >> 5) & 7) as u8;
    ok
}

fn status_name(s: u8) -> &'static str {
    match s {
        0 => "initial",
        2 => "checksum-fail",
        3 => "security-fail",
        4 => "cv-not-match",
        7 => "wcpu-fw-init-rdy",
        _ => "other",
    }
}

// ── C2H and data-path counters (read by `wifi hw`, no MMIO) ──

const C2H_LOG_MAX: usize = 96;

#[derive(Clone, Copy)]
pub struct RxStats {
    pub c2h: u32,
    /// Last C2H: (category, class, func, len).
    pub c2h_last: (u8, u8, u8, u16),
    /// Last firmware log text (C2H MAC/INFO/C2H_LOG), ASCII, cut short.
    pub c2h_log: [u8; C2H_LOG_MAX],
    pub c2h_log_len: usize,
    pub wifi: u32,
    pub crc_err: u32,
    pub ppdu_sts: u32,
    pub other: u32,
    pub seg_drop: u32,
    /// Polls that found the hardware RX ring full (the chip had nowhere to
    /// put the next entry: frames were lost before this driver saw them),
    /// and the most entries one poll found waiting.
    pub rx_ring_full: u32,
    pub rx_ring_peak: u16,
    pub rpp: u32,
    pub rpp_fail: u32,
    /// Status of the last failed release report (rtw89
    /// `RTW89_TX_RETRY_LIMIT` 1 = no ACK, `LIFE_TIME` 2, `MACID_DROP` 3).
    pub rpp_last_fail: u8,
    /// Release reports for the DATA queue alone (board 2026-12-19,
    /// `handshake-no-msg3`: rpp equalled tx mgmt while tx data=2, so it
    /// could not be read whether message 2 ever left the chip).
    pub rpp_data: u32,
    pub rpp_data_fail: u32,
    /// Data slots given back at link down without a release report.
    pub tx_reclaimed: u32,
    /// Frames queued to ONE receiver (they need an ACK; broadcast probe
    /// requests do not), and received frames addressed to one receiver.
    /// Board 2026-12-19 (`sae-no-answer`): rpp_fail=36 could not be read
    /// against 2272 mostly-broadcast frames.
    pub tx_uc: u32,
    pub rx_uc: u32,
    pub tx_mgmt: u32,
    pub tx_data: u32,
    pub tx_busy: u32,
    pub last_rssi: i8,
    /// Last firmware RA report (C2H OUTSRC/RA/STS_RPT), header + w2 + w3,
    /// and how many arrived (`rtw89_phy_c2h_ra_rpt`).
    pub ra_rpt: [u8; 16],
    pub ra_rpts: u32,
    /// Release-report packets whose descriptor length disagrees with the
    /// RXBD length (rtw89 walks by the RXBD length; so does this since
    /// 2026-12-20), and reports that named a slot nobody waited for.
    pub rpp_len_mismatch: u32,
    pub rpp_stray: u32,
    /// Reports with status `RTW89_TX_MACID_DROP` (after a packet drop H2C).
    pub rpp_dropped: u32,
    /// TX refused because the BD ring had no free entry (the chip had not
    /// fetched the earlier ones) - apart from `tx_busy` (no free WD page).
    pub tx_bd_full: u32,
    /// Frames handed up with the PPDU status of their own PPDU, and
    /// without one (status missing, late, or of another PPDU).
    pub rx_paired: u32,
    pub rx_unpaired: u32,
    /// The last PPDU status parsed, whatever frame it described.
    pub last_physts: Option<fwp::PhySts>,
    /// `rtwsta_link->avg_rssi`: raw RSSI of PPDUs addressed to this
    /// station (`rtw89_core_rx_process_phy_ppdu_iter`).
    pub avg_rssi: sta::RssiEwma,
    /// `rtwsta_link->rssi[RF_PATH_A/B]`: per-path raw averages of the
    /// same PPDUs (`rtw89_core_rx_process_phy_ppdu_iter`), read by TX
    /// path diversity (2026-12-21).
    pub avg_rssi_path: [sta::RssiEwma; 2],
}

static mut STATS: RxStats = RxStats {
    c2h: 0,
    c2h_last: (0, 0, 0, 0),
    c2h_log: [0; C2H_LOG_MAX],
    c2h_log_len: 0,
    wifi: 0,
    crc_err: 0,
    ppdu_sts: 0,
    other: 0,
    seg_drop: 0,
    rx_ring_full: 0,
    rx_ring_peak: 0,
    rpp: 0,
    rpp_fail: 0,
    rpp_last_fail: 0,
    rpp_data: 0,
    rpp_data_fail: 0,
    tx_reclaimed: 0,
    tx_uc: 0,
    rx_uc: 0,
    tx_mgmt: 0,
    tx_data: 0,
    tx_busy: 0,
    last_rssi: -100,
    ra_rpt: [0; 16],
    ra_rpts: 0,
    rpp_len_mismatch: 0,
    rpp_stray: 0,
    rpp_dropped: 0,
    tx_bd_full: 0,
    rx_paired: 0,
    rx_unpaired: 0,
    last_physts: None,
    avg_rssi: sta::RssiEwma::new(),
    avg_rssi_path: [sta::RssiEwma::new(), sta::RssiEwma::new()],
};

fn stats() -> &'static mut RxStats {
    // Safety: single-threaded console / station-layer path.
    unsafe { &mut *core::ptr::addr_of_mut!(STATS) }
}

// ── Normal-mode data path (2026-12-16, BOARD-UNVERIFIED) ──
//
// rtw89 pci.c rtw89_pci_txwd_submit / rtw89_pci_txbd_submit (TX) and
// rtw89_pci_rxbd_deliver_skbs / rtw89_pci_release_tx_skbs (RX), polled:
// no interrupts, no NAPI. The MAC must have been initialised (DMAC/CMAC
// quotas, PHY, addr CAM: rtw8852b_phy.rs, not this file) before
// `start_data_path`; until then only the RX side (C2H) runs.

/// Metadata of a delivered 802.11 frame.
#[derive(Clone, Copy, Debug)]
pub struct RxMeta {
    /// `RTW89_HW_RATE_*` the frame came in at.
    pub rate: u16,
    pub a1_match: bool,
    /// The MAC reported an ICV error (hardware decryption; not used, the
    /// station layer decrypts in software).
    pub icv_err: bool,
    /// dBm: of the frame's own PPDU status when `phy` is `Some` (paired
    /// by ppdu_cnt, rate, GI/LTF and bandwidth as `rtw89_core_rx_ppdu_
    /// match`), else of the most recent PPDU status of any frame.
    pub rssi: i8,
    /// The PPDU status of this frame's PPDU, when one was paired.
    pub phy: Option<fwp::PhySts>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxError {
    /// No firmware running / `start_data_path` not called.
    NotReady,
    /// Frame longer than a TX slot, or shorter than a 802.11 header.
    BadLength,
    /// No free WD page (every one waits for its release report) or no
    /// free BD entry.
    Busy,
}

/// `rtw89_pci_ops_mac_post_init_ax` minus LTR (not ported): 8-byte ADDR
/// info mode, TX DMA on for the channels with rings (ACH0, CH8, CH12),
/// PCI IO released. Call once after MAC/PHY init.
pub fn start_data_path() -> Result<(), TxError> {
    let h = hw().ok_or(TxError::NotReady)?;
    let m = Mmio(h.bar);
    m.set32(R_AX_TX_ADDRESS_INFO_MODE_SETTING, 1);
    m.clr32(R_AX_PKTIN_SETTING, 1 << 1);
    m.clr32(R_AX_PCIE_DMA_STOP1, (1 << 8) | (1 << 16) | B_AX_STOP_CH12);
    m.clr32(R_AX_PCIE_DMA_STOP1, B_AX_STOP_WPDMA | B_AX_STOP_PCIEIO);
    h.data_on = true;
    Ok(())
}

/// What the TX descriptor takes from the station entry (rtw89 reads these
/// from `rtwsta_link` / `link_sta` per frame; here the radio glue sets
/// them at association and clears them at link down).
#[derive(Clone, Copy, Debug)]
pub struct TxCfg {
    /// `rtw89_core_get_mgmt_rate` with a station link: band lowest rate +
    /// lowest BASIC rate of the BSS.  `None` = the band's lowest rate.
    pub mgmt_rate: Option<u16>,
    /// `rtw89_core_get_data_rate`: band lowest + lowest SUPPORTED rate.
    pub data_lowest: Option<u16>,
    /// `rtwsta_link->ra.ldpc_cap` / `.stbc_cap`.
    pub ldpc: bool,
    pub stbc: bool,
    /// `link_sta->ht_cap.ampdu_density` (A-MPDU parameters bits 4:2).
    pub ampdu_density: u8,
    /// EAPOL at the firmware's own rate, as rtw89 sends it.  Default
    /// false: the fixed lowest rate (see `tx_data`, board 2026-12-19).
    pub eapol_fw_rate: bool,
    /// Every data frame at this fixed rate, after a stall of the
    /// firmware's rate on this link (`sta::TxWatch`, 2026-12-27).
    pub data_fixed: Option<u16>,
}

impl TxCfg {
    pub const NONE: TxCfg = TxCfg {
        mgmt_rate: None,
        data_lowest: None,
        ldpc: false,
        stbc: false,
        ampdu_density: 0,
        eapol_fw_rate: false,
        data_fixed: None,
    };
}

static mut TXCFG: TxCfg = TxCfg::NONE;

/// Set the per-station TX descriptor values (`TxCfg::NONE` at link down).
pub fn set_tx_cfg(c: TxCfg) {
    // Safety: single-threaded station-layer path.
    unsafe { *core::ptr::addr_of_mut!(TXCFG) = c };
}

pub fn tx_cfg() -> TxCfg {
    // Safety: single-threaded station-layer path.
    unsafe { *core::ptr::addr_of!(TXCFG) }
}

/// Queue a management frame on CH8 at the lowest basic rate
/// (`rtw89_core_tx_update_mgmt_info`; hardware sequence number).
pub fn tx_mgmt(frame: &[u8], band_5g: bool) -> Result<(), TxError> {
    tx(frame, true, band_5g, 0, true, None, false).map(|_| ())
}

/// Poll the release reports until the chosen rings have no frame in
/// flight or `max_ms` passed (bounded).  Returns the frames still waiting.
/// rtw89: `rtw89_ops_flush` -> `rtw89_hci_flush_queues` +
/// `rtw89_mac_flush_txq`, which wait for the same reports by interrupt.
pub fn tx_drain(max_ms: u32, data: bool, mgmt: bool) -> u32 {
    let left = |h: &Hw| {
        (if data {
            h.dma.ach0.busy.count_ones()
        } else {
            0
        }) + (if mgmt { h.dma.ch8.busy.count_ones() } else { 0 })
    };
    let mut n = 0;
    for _ in 0..=max_ms.min(1000) * 10 {
        let Some(h) = hw() else {
            return 0;
        };
        let m = Mmio(h.bar);
        rpq_poll(&m, &mut h.dma);
        n = left(h);
        if n == 0 {
            break;
        }
        delay_us(100);
    }
    n
}

/// Station link down: give the data ring's unreleased slots back.  Board
/// 2026-12-19: 16 data frames queued during failed joins never got a
/// release report (`slots_busy=0xffff`), so the ring stayed full and every
/// later data frame of the boot was refused as busy.  A late report for a
/// reclaimed slot only clears a bit.  Returns how many were reclaimed.
///
/// Since 2026-12-20 the radio first sends the packet drop H2C
/// (`rtw89_mac_pkt_drop_sta`) and waits with `tx_drain`, so what is left
/// here is only what the firmware never reported at all.  A WD page given
/// back this way may still be referenced by the chip; rtw89 only does this
/// in `rtw89_pci_release_txwd_skb` at a reset.  Accepted: the alternative
/// is a ring that stays full for the boot.
pub fn tx_data_reclaim() -> u32 {
    let Some(h) = hw() else {
        return 0;
    };
    let m = Mmio(h.bar);
    rpq_poll(&m, &mut h.dma);
    let n = h.dma.ach0.busy.count_ones();
    h.dma.ach0.busy = 0;
    UC_DATA.store(0, core::sync::atomic::Ordering::Relaxed);
    stats().tx_reclaimed += n;
    n
}

static mut WATCH: sta::TxWatch = sta::TxWatch::new();

fn now_ms() -> u64 {
    let f = crate::arch::aarch64::counter_frequency_hz().max(1);
    crate::arch::aarch64::counter_value() / (f / 1000).max(1)
}

/// The chip holds a data frame at the firmware's rate and does not report
/// it (`sta::TxWatch`).  Reads the report ring first, so a report that is
/// only unread does not count.
pub fn data_stalled() -> bool {
    let Some(h) = hw() else {
        return false;
    };
    if h.dma.ach0.busy == 0 {
        return false;
    }
    // Safety: single-threaded station-layer path.
    let w = unsafe { &mut *core::ptr::addr_of_mut!(WATCH) };
    if !w.stalled(h.dma.ach0.busy, now_ms()) {
        return false;
    }
    let m = Mmio(h.bar);
    rpq_poll(&m, &mut h.dma);
    w.stalled(h.dma.ach0.busy, now_ms())
}

/// Queue a data frame on ACH0 (BE queue; `rtw89_core_tx_update_data_info`
/// with firmware rate adaptation and the station's lowest retry rate from
/// `set_tx_cfg`). The frame is sent as given: protection is the station
/// layer's (software CCMP), no hardware key.
///
/// `agg_num` > 0: TID 0 has a TX Block Ack session with that buffer size,
/// so a QoS data frame of TID 0 is sent as part of an A-MPDU (any other
/// frame goes out alone).
pub fn tx_data(frame: &[u8], band_5g: bool, agg_num: u16) -> Result<(), TxError> {
    // QoS data (FC type 2, subtype bit 3) with TID 0 in QoS control.
    let qos = frame.len() >= 26 && frame[0] & 0x8C == 0x88;
    let qos_tid0 = qos && frame[24] & 0x0F == 0;
    // EAPOL in the clear (LLC/SNAP + EtherType 0x888E right after the
    // header) goes out at the fixed lowest rate, like management frames.
    // Board 2026-12-19: 703 management frames at the fixed rate were all
    // acknowledged while 22 data frames at the firmware's own rate got no
    // acknowledgement at all (6 reported failed, 16 never released), so
    // message 2 of the four-way handshake never reached the access point.
    // Why the firmware's rate fails is open (TSSI and DPK are not ported;
    // the RA command is board-unverified).
    //
    // 2026-12-20: rtw89 itself sends EAPOL at the firmware's rate and only
    // marks it (`desc_info->bk`, never aggregated).  The BK mark is set
    // now; the fixed rate stays the default until a board run shows the
    // firmware's rate acknowledged - `TxCfg::eapol_fw_rate` is the switch.
    let llc = usize::from(fwp::hdr_len_80211(frame[0], frame[1]));
    let eapol = frame[1] & 0x40 == 0
        && frame.get(llc..llc + 8) == Some(&[0xAA, 0xAA, 0x03, 0, 0, 0, 0x88, 0x8E]);
    let fixed = tx_cfg().data_fixed.filter(|_| !eapol);
    tx(
        frame,
        false,
        band_5g,
        if qos_tid0 && !eapol { agg_num } else { 0 },
        fixed.is_some() || (eapol && !tx_cfg().eapol_fw_rate),
        fixed,
        eapol,
    )
    .map(|_| ())
}

/// Unicast frames in flight per ring (bit = WD page), and the release
/// status of each management slot (0xFE = no report yet): `wifi trace`
/// names the acknowledgement of every unicast frame, `wifi txtest` waits
/// for one.
static UC_MGMT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static UC_DATA: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static MGMT_SLOT_STATUS: [core::sync::atomic::AtomicU8; CH8_LEN] =
    [const { core::sync::atomic::AtomicU8::new(0) }; CH8_LEN];

/// `wifi txtest`: send one management frame at the given hardware rate
/// (`RTW89_HW_RATE_*`) and wait up to 300 ms for its release report.
/// `Ok(status)`: 0 = acknowledged, 1 = retry limit (no ACK), others as the
/// firmware reports them; `Ok(0xFE)` = no report came.
pub fn tx_test(frame: &[u8], rate: u16) -> Result<u8, TxError> {
    use core::sync::atomic::Ordering;
    let slot = tx(frame, true, false, 0, true, Some(rate), false)?;
    for _ in 0..3000 {
        let Some(h) = hw() else { break };
        let m = Mmio(h.bar);
        rpq_poll(&m, &mut h.dma);
        if h.dma.ch8.busy & (1 << slot) == 0 {
            return Ok(MGMT_SLOT_STATUS[slot].load(Ordering::Relaxed));
        }
        delay_us(100);
    }
    Ok(0xFE)
}

/// One frame to a TX ring; returns the WD page (= the sequence number its
/// release report will name).  rtw89 `rtw89_pci_tx_write` ->
/// `rtw89_pci_txwd_submit` + `rtw89_pci_txbd_submit`: a free WD page from
/// the pool, the next BD entry if the chip has fetched the one before the
/// host index wraps onto (`rtw89_pci_get_avail_txbd_num`).
fn tx(
    frame: &[u8],
    mgmt: bool,
    band_5g: bool,
    agg_num: u16,
    fixed_rate: bool,
    rate: Option<u16>,
    eapol: bool,
) -> Result<usize, TxError> {
    let h = hw().ok_or(TxError::NotReady)?;
    if !h.data_on {
        return Err(TxError::NotReady);
    }
    if frame.len() < 24 || frame.len() > FRAME_BUF {
        return Err(TxError::BadLength);
    }
    let m = Mmio(h.bar);
    let free = |h: &Hw| {
        let r = if mgmt { &h.dma.ch8 } else { &h.dma.ach0 };
        let id = (!r.busy).trailing_zeros() as usize;
        (id < r.len).then_some(id)
    };
    let slot = match free(h) {
        Some(s) => s,
        None => {
            rpq_poll(&m, &mut h.dma);
            match free(h) {
                Some(s) => s,
                None => {
                    stats().tx_busy += 1;
                    return Err(TxError::Busy);
                }
            }
        }
    };
    let cfg = tx_cfg();
    let lowest = if band_5g {
        fwp::HW_RATE_OFDM6
    } else {
        fwp::HW_RATE_CCK1
    };
    // Fixed rate: management and (by default) EAPOL at the lowest basic
    // rate; otherwise `rate` is the lowest retry rate of the firmware's
    // rate adaptation.
    let fixed = mgmt || fixed_rate;
    let the_rate = rate.unwrap_or(if fixed {
        cfg.mgmt_rate.unwrap_or(lowest)
    } else {
        cfg.data_lowest.unwrap_or(lowest)
    });
    let is_bmc = frame[4] & 1 != 0;
    let qos = !mgmt && frame.len() >= 26 && frame[0] & 0x8C == 0x88;
    let r = if mgmt {
        &mut h.dma.ch8
    } else {
        &mut h.dma.ach0
    };
    // The BD ring holds len - 1 entries (host index == hardware index is
    // "empty"); the hardware index is IDX[27:16].
    let bd = r.wp as usize;
    let hw_idx = ((m.r32(r.idx_reg) >> 16) & 0xFFF) as usize;
    if (bd + 1) % r.len == hw_idx {
        stats().tx_bd_full += 1;
        return Err(TxError::Busy);
    }
    // Safety: slot, bd < r.len; buffers sized len * FRAME_BUF /
    // TXWD_PAGE_LEN / 8.
    unsafe {
        let buf = r.buf.add(slot * FRAME_BUF);
        core::ptr::copy_nonoverlapping(frame.as_ptr(), buf, frame.len());
        clean(buf, frame.len());
        let d = fwp::TxDesc {
            mgmt,
            pkt_len: frame.len(),
            seq: u16::from_le_bytes([frame[22], frame[23]]) >> 4,
            wd_seq: slot as u16,
            dma: buf as u32,
            rate: the_rate,
            is_bmc,
            agg_num: if is_bmc { 0 } else { agg_num },
            fixed_rate,
            hdr_len: fwp::hdr_len_80211(frame[0], frame[1]),
            tid: if qos { frame[24] & 0x0F } else { 0 },
            bk: eapol,
            ldpc: cfg.ldpc && !is_bmc,
            stbc: cfg.stbc && !is_bmc,
            ampdu_density: cfg.ampdu_density,
        };
        let mut page = [0u8; fwp::TXWD_PAGE_LEN];
        let n = fwp::txwd_page(&d, &mut page);
        let wd = r.wd.add(slot * fwp::TXWD_PAGE_LEN);
        core::ptr::copy_nonoverlapping(page.as_ptr(), wd, n);
        clean(wd, n);
        // rtw89_pci_txbd_submit: length = WD page, LS, dma = WD page.
        let e = r.bd.add(bd * 8);
        (e as *mut u16).write_volatile(n as u16);
        (e.add(2) as *mut u16).write_volatile(1 << 14);
        (e.add(4) as *mut u32).write_volatile(wd as u32);
        clean(e, 8);
    }
    r.busy |= 1 << slot;
    if !mgmt {
        // Safety: single-threaded station-layer path.
        unsafe { &mut *core::ptr::addr_of_mut!(WATCH) }.queued(slot, !fixed, now_ms());
    }
    r.wp = ((bd + 1) % r.len) as u16;
    m.w16(r.idx_reg, r.wp);
    {
        use core::sync::atomic::Ordering;
        let uc = if mgmt { &UC_MGMT } else { &UC_DATA };
        if mgmt {
            MGMT_SLOT_STATUS[slot].store(0xFE, Ordering::Relaxed);
        }
        if !is_bmc {
            uc.fetch_or(1 << slot, Ordering::Relaxed);
            super::wifi_trace::push(
                "radio tx",
                if mgmt { "mgmt queue" } else { "data queue" },
                [
                    ("slot", slot as u32),
                    ("len", frame.len() as u32),
                    (if fixed { "rate" } else { "fw_rate" }, u32::from(the_rate)),
                ],
            );
        } else {
            uc.fetch_and(!(1 << slot), Ordering::Relaxed);
        }
    }
    if !is_bmc {
        stats().tx_uc += 1;
    }
    if mgmt {
        stats().tx_mgmt += 1;
    } else {
        stats().tx_data += 1;
    }
    Ok(slot)
}

/// One received frame waiting for the PPDU status of its PPDU
/// (`rtw89_core_rx_to_mac80211` is deferred the same way: rtw89 queues the
/// frames of the current ppdu_cnt in `ppdu_sts.rx_queue` and hands them up
/// when the status arrives or a frame of another PPDU does,
/// `rtw89_core_rx`).  ONE frame here: of an A-MPDU only the last subframe
/// is paired, the earlier ones go up with the previous status - the same
/// AP a few milliseconds earlier.
const HOLD_MAX: usize = 2400;

struct Hold {
    buf: [u8; HOLD_MAX],
    len: usize,
    d: Option<fwp::RxDesc>,
    /// Polls this frame has waited (bounded: handed up at the end of the
    /// poll after the one that received it).
    polls: u8,
}

static mut HOLD: Hold = Hold {
    buf: [0; HOLD_MAX],
    len: 0,
    d: None,
    polls: 0,
};

fn hold() -> &'static mut Hold {
    // Safety: single-threaded station-layer path.
    unsafe { &mut *core::ptr::addr_of_mut!(HOLD) }
}

fn hand_up(
    deliver: &mut dyn FnMut(&[u8], &RxMeta),
    body: &[u8],
    d: &fwp::RxDesc,
    phy: Option<fwp::PhySts>,
) {
    let st = stats();
    if phy.is_some() {
        st.rx_paired += 1;
    } else {
        st.rx_unpaired += 1;
    }
    deliver(
        body,
        &RxMeta {
            rate: d.data_rate,
            rssi: phy.map_or(st.last_rssi, |p| p.dbm()),
            a1_match: d.a1_match,
            icv_err: d.icv_err,
            phy,
        },
    );
}

/// Hand the held frame up, with `phy` when its status came.
fn hold_flush(deliver: &mut dyn FnMut(&[u8], &RxMeta), phy: Option<fwp::PhySts>) -> usize {
    let h = hold();
    let Some(d) = h.d.take() else {
        return 0;
    };
    hand_up(deliver, &h.buf[..h.len], &d, phy);
    1
}

/// The most recent PPDU status (of any frame heard), for `wifi hw` and the
/// tracking hooks (CFO, DIG).  No MMIO.
pub fn last_physts() -> Option<fwp::PhySts> {
    stats().last_physts
}

/// `ewma_rssi_read(&rtwsta_link->avg_rssi)`: raw average RSSI (0.5 dB
/// steps above -110 dBm) of the PPDUs addressed to this station since
/// `avg_rssi_reset`; `None` before the first one.
pub fn avg_rssi_raw() -> Option<u8> {
    let a = stats().avg_rssi;
    a.is_set().then(|| a.read())
}

/// Per-path averages (A, B) as `avg_rssi_raw`; `None` before the first.
pub fn avg_rssi_path_raw() -> Option<(u8, u8)> {
    let p = stats().avg_rssi_path;
    (p[0].is_set() && p[1].is_set()).then(|| (p[0].read(), p[1].read()))
}

/// A new station entry starts with an empty average (`rtw89_core_sta_link_
/// add`: `ewma_rssi_init`).
pub fn avg_rssi_reset() {
    stats().avg_rssi.reset();
    stats().avg_rssi_path[0].reset();
    stats().avg_rssi_path[1].reset();
}

/// Poll both RX rings once: release reports free TX slots, C2H are
/// recorded, PPDU status is skipped, and every received 802.11 frame
/// without a CRC error goes to `deliver` as the MAC hands it (rtw89
/// passes the same bytes to mac80211). Returns the number
/// of frames delivered.
pub fn rx_poll(deliver: &mut dyn FnMut(&[u8], &RxMeta)) -> usize {
    let Some(h) = hw() else {
        return 0;
    };
    let m = Mmio(h.bar);
    rpq_poll(&m, &mut h.dma);
    let mut n = 0;
    let (waiting, cap) = rx_ring_waiting(&m, &h.dma.rxq);
    if waiting > stats().rx_ring_peak {
        stats().rx_ring_peak = waiting;
    }
    // The ring holds at most len - 1 entries (host index == hw index is
    // "empty"), so len - 1 waiting means the chip was stopped.
    if waiting + 1 >= cap {
        stats().rx_ring_full += 1;
    }
    rx_ring_poll(&m, &mut h.dma.rxq, &mut |b| {
        let Some(d) = fwp::parse_rxdesc(b) else {
            stats().other += 1;
            return;
        };
        let body = &b[d.payload..d.payload + d.pkt_size];
        match d.pkt_type {
            fwp::RX_TYPE_WIFI => {
                if d.crc32_err {
                    stats().crc_err += 1;
                    return;
                }
                // The chip appends the FCS; the layers above take frames
                // without it (`fwp::wifi_frame`).
                let Some(body) = fwp::wifi_frame(b, &d) else {
                    stats().other += 1;
                    return;
                };
                stats().wifi += 1;
                if body.len() >= 10 && body[4] & 1 == 0 {
                    stats().rx_uc += 1;
                }
                // A frame of another PPDU (or a second one of the same)
                // ends the wait of the held one: order is kept.
                n += hold_flush(deliver, None);
                // rtw89_core_rx: only frames with the long descriptor
                // (management and data) are paired with a status.
                let ctrl = body.first().is_some_and(|fc| fc & 0x0C == 0x04);
                if d.long && !ctrl && body.len() <= HOLD_MAX {
                    let h = hold();
                    h.buf[..body.len()].copy_from_slice(body);
                    h.len = body.len();
                    h.d = Some(d);
                    h.polls = 0;
                } else {
                    hand_up(deliver, body, &d, None);
                    n += 1;
                }
            }
            fwp::RX_TYPE_C2H => c2h(body),
            fwp::RX_TYPE_PPDU_STAT => {
                stats().ppdu_sts += 1;
                // `.to_self = desc_ppdu->addr1_match` (core.c:4055).
                let Some(p) = fwp::parse_physts(body, d.mac_info_valid, d.data_rate, d.a1_match)
                else {
                    return;
                };
                let st = stats();
                st.last_physts = Some(p);
                st.last_rssi = p.dbm();
                // rtw89_core_rx_process_phy_ppdu_iter (the macid of the
                // one station is 0; a status of a frame to this address
                // can only be the AP's while a link is up, and the radio
                // resets the average at every association).
                if d.a1_match {
                    st.avg_rssi.add(p.rssi_avg);
                    st.avg_rssi_path[0].add(p.rssi[0]);
                    st.avg_rssi_path[1].add(p.rssi[1]);
                }
                // rtw89_core_rx_ppdu_match.
                let same = hold().d.is_some_and(|f| {
                    f.ppdu_cnt == d.ppdu_cnt
                        && f.data_rate == d.data_rate
                        && f.gi_ltf == d.gi_ltf
                        && f.bw == d.bw
                });
                if same {
                    n += hold_flush(deliver, Some(p));
                }
            }
            _ => stats().other += 1,
        }
    });
    // Bounded hold: a frame whose status did not come in the poll that
    // received it nor in the next one goes up without it.
    if hold().d.is_some() {
        if hold().polls >= 1 {
            n += hold_flush(deliver, None);
        } else {
            hold().polls += 1;
        }
    }
    n
}

/// Record one C2H (rtw89_fw_c2h_cmd_handle is not ported: no handler
/// acts on them yet). MAC/INFO/C2H_LOG text is kept for `wifi hw`.
fn c2h(b: &[u8]) {
    let st = stats();
    st.c2h += 1;
    let Some((cat, class, func, len)) = fwp::c2h_hdr(b) else {
        return;
    };
    st.c2h_last = (cat, class, func, len as u16);
    // RTW89_C2H_CAT_OUTSRC 2, RTW89_PHY_C2H_CLASS_RA 1, FUNC_STS_RPT 0.
    if (cat, class, func) == (2, 1, 0) && b.len() >= 16 {
        st.ra_rpt.copy_from_slice(&b[..16]);
        st.ra_rpts += 1;
    }
    // RTW89_C2H_CAT_MAC 1, RTW89_MAC_C2H_CLASS_INFO 0, FUNC_C2H_LOG 2.
    if (cat, class, func) == (1, 0, 2) {
        let text = &b[fwp::H2C_HEADER_LEN.min(b.len())..len.min(b.len()).max(8)];
        let k = text.len().min(C2H_LOG_MAX);
        for (o, &c) in st.c2h_log.iter_mut().zip(&text[..k]) {
            *o = if (0x20..0x7F).contains(&c) { c } else { b'.' };
        }
        st.c2h_log_len = k;
    }
}

/// RPQ: each buffer holds an RX descriptor of type TX_REL_HOST followed
/// by 4-byte RPP entries (`rtw89_pci_release_tx_skbs`).
///
/// 2026-12-20, against pci.c:644-690: rtw89 walks from the end of the RX
/// descriptor to the RXBD length (`offset + rpp_size <= rx_info->len`) and
/// never reads the descriptor's `pkt_size`.  This walked to `pkt_size`;
/// whether the two ever differ on this firmware is not known (a report
/// beyond `pkt_size` would have been a slot that "never released", which
/// the board showed) - `len_mismatch` in `wifi hw` counts it.  A report for a page nobody waits for is counted and
/// otherwise ignored (rtw89 warns and drops it too:
/// `rtw89_pci_release_rpp`, "page not transmitted").
fn rpq_poll(m: &Mmio, dma: &mut Dma) {
    let (ach0, ch8) = (&mut dma.ach0, &mut dma.ch8);
    rx_ring_poll(m, &mut dma.rpq, &mut |b| {
        let Some(d) = fwp::parse_rxdesc_hdr(b) else {
            return;
        };
        if d.payload + d.pkt_size != b.len() {
            stats().rpp_len_mismatch += 1;
        }
        let mut o = d.payload;
        while o + 4 <= b.len() {
            let dw = u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
            o += 4;
            let (seq, status, qsel) = fwp::rpp(dw);
            let mgmt = qsel == fwp::QSEL_B0_MGMT;
            let r = if mgmt { &mut *ch8 } else { &mut *ach0 };
            if usize::from(seq) >= r.len || r.busy & (1 << seq) == 0 {
                stats().rpp_stray += 1;
                continue;
            }
            stats().rpp += 1;
            if status != 0 {
                stats().rpp_fail += 1;
                stats().rpp_last_fail = status;
            }
            if status == fwp::TX_MACID_DROP {
                stats().rpp_dropped += 1;
            }
            if !mgmt {
                stats().rpp_data += 1;
                if status != 0 {
                    stats().rpp_data_fail += 1;
                }
            }
            use core::sync::atomic::Ordering;
            r.busy &= !(1 << seq);
            if mgmt {
                MGMT_SLOT_STATUS[usize::from(seq)].store(status, Ordering::Relaxed);
            }
            let uc = if mgmt { &UC_MGMT } else { &UC_DATA };
            if uc.fetch_and(!(1 << seq), Ordering::Relaxed) & (1 << seq) != 0 {
                super::wifi_trace::note2(
                    if status == 0 {
                        "radio ack"
                    } else {
                        "radio NO-ACK"
                    },
                    if mgmt { "mgmt queue" } else { "data queue" },
                    ("slot", u32::from(seq)),
                    ("status", u32::from(status)),
                );
            }
        }
    });
}

/// Walk one RX ring from the host index to the hardware index
/// (IDX[27:16]), hand each single-segment buffer (after the 4-byte
/// rxbd_info) to `f`, then return the entries (host index = IDX[15:0]).
/// Multi-segment frames cannot occur with an `RX_BUF` buffer for the
/// sizes this MAC receives; they are dropped and counted if they do.
/// Entries the chip has filled and this driver has not read, and the ring
/// length.
fn rx_ring_waiting(m: &Mmio, r: &RxRing) -> (u16, u16) {
    let hw_idx = ((m.r32(r.idx_reg) >> 16) & 0xFFF) as u16;
    let len = r.len as u16;
    ((hw_idx + len - r.rp) % len, len)
}

fn rx_ring_poll(m: &Mmio, r: &mut RxRing, f: &mut dyn FnMut(&[u8])) {
    let hw_idx = ((m.r32(r.idx_reg) >> 16) & 0xFFF) as u16;
    let mut moved = false;
    while r.rp != hw_idx {
        let buf = r.bufs[r.rp as usize];
        inval(buf, RX_BUF);
        // Safety: buf is RX_BUF bytes, just invalidated.
        let b = unsafe { core::slice::from_raw_parts(buf, RX_BUF) };
        let (fs, ls, len, _tag) = fwp::rxbd_info(u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        // `rx_info->len` counts from the start of the buffer, the 4-byte
        // rxbd_info included (rtw89_pci_rxbd_deliver_skbs copies
        // `rx_info->len - offset` bytes from `data + offset`, where
        // `offset` already holds those 4 bytes).  Until 2026-12-20 this
        // passed 4 bytes beyond the write; harmless while every reader
        // stopped at the descriptor's `pkt_size`, but the report ring now
        // walks to the end of this slice as rtw89 does, where 4 bytes too
        // many would be one stale report of an earlier packet.
        if fs && ls && (4..=RX_BUF).contains(&usize::from(len)) {
            f(&b[4..usize::from(len)]);
        } else {
            stats().seg_drop += 1;
        }
        // Nothing of ours is dirty in the buffer; invalidate once more so
        // no line the walk pulled in outlives the next DMA write.
        inval(buf, RX_BUF);
        r.rp = (r.rp + 1) % r.len as u16;
        moved = true;
    }
    if moved {
        m.w16(r.idx_reg, r.rp);
    }
}

/// Stop the HCI DMA and forget the rings (`wifi hw off` before power-off;
/// rtw89_pci_ops_stop + the ctrl_dma_all(false) of a reset). The memory
/// is kept for the next probe.
pub fn stop() {
    // Safety: single-threaded console path.
    let Some(h) = (unsafe { (*core::ptr::addr_of_mut!(HW)).take() }) else {
        return;
    };
    let m = Mmio(h.bar);
    m.set32(R_AX_PCIE_DMA_STOP1, B_AX_STOP_PCIEIO | B_AX_STOP_WPDMA);
    m.clr32(R_AX_PCIE_INIT_CFG1, B_AX_RXHCI_EN | B_AX_TXHCI_EN);
    m.clr32(R_AX_HCI_FUNC_EN, B_AX_HCI_TXDMA_EN | B_AX_HCI_RXDMA_EN);
    // Safety: single-threaded console path.
    unsafe { *core::ptr::addr_of_mut!(DMA_SPARE) = Some(h.dma) };
}

/// Lines for `wifi hw` (no MMIO).
pub fn report(uart: &mut crate::drivers::uart::Uart) {
    use alloc::string::String;
    use core::fmt::Write;
    let d = diag();
    if d.stage == Stage::NotRun {
        return;
    }
    let mut s = String::new();
    let _ = write!(
        s,
        "wifi hw: fwdl {} stage={:?} tries={} fw=v{}.{}.{}.{} (file header) h2c={} bytes={} status={} ({}) wcpu_fw_ctrl=0x{:08x} pcie_phy_rate=0x{:02x}",
        if d.ok { "OK" } else { "FAILED" },
        d.stage,
        d.attempts,
        d.fw_ver.0,
        d.fw_ver.1,
        d.fw_ver.2,
        d.fw_ver.3,
        d.h2c_sent,
        d.bytes_sent,
        d.fw_status,
        status_name(d.fw_status),
        d.wcpu_fw_ctrl,
        d.phy_rate
    );
    uart.write_line(&s);
    if let Some((what, reg, val)) = d.timeout {
        s.clear();
        let _ = write!(
            s,
            "wifi hw: fwdl timeout {what} reg=0x{reg:04x} value=0x{val:08x}"
        );
        uart.write_line(&s);
    }
    if !d.ok && d.pc.iter().any(|&p| p != 0) {
        s.clear();
        let _ = write!(s, "wifi hw: fwdl boot_dbg=0x{:08x} pc=", d.boot_dbg);
        for p in d.pc {
            let _ = write!(s, "{p:08x} ");
        }
        uart.write_line(&s);
    }
    let st = *stats();
    s.clear();
    let _ = write!(
        s,
        "wifi hw: rx c2h={} last=cat{}/class{}/func{}/len{} wifi={} unicast={} crc_err={} ppdu_sts={} other={} seg_drop={} ring_full={} ring_peak={}/{} | tx mgmt={} data={} unicast={} busy={} rpp={} rpp_fail={} last_fail_status={} data_path={}",
        st.c2h,
        st.c2h_last.0,
        st.c2h_last.1,
        st.c2h_last.2,
        st.c2h_last.3,
        st.wifi,
        st.rx_uc,
        st.crc_err,
        st.ppdu_sts,
        st.other,
        st.seg_drop,
        st.rx_ring_full,
        st.rx_ring_peak,
        RXQ_LEN,
        st.tx_mgmt,
        st.tx_data,
        st.tx_uc,
        st.tx_busy,
        st.rpp,
        st.rpp_fail,
        st.rpp_last_fail,
        hw().is_some_and(|h| h.data_on)
    );
    uart.write_line(&s);
    if let Some(h) = hw() {
        // TXBD index registers: host index 11:0, hardware index 27:16 -
        // equal halves = the chip fetched every descriptor of that ring.
        let m = Mmio(h.bar);
        s.clear();
        let _ = write!(
            s,
            "wifi hw: tx data queue rpp={} rpp_fail={} reclaimed={} slots_busy=0x{:016x} idx=0x{:08x} | mgmt slots_busy=0x{:04x} idx=0x{:08x} | ctn_txen=0x{:04x}",
            st.rpp_data,
            st.rpp_data_fail,
            st.tx_reclaimed,
            h.dma.ach0.busy,
            m.r32(R_AX_ACH0_TXBD_IDX),
            h.dma.ch8.busy,
            m.r32(R_AX_CH8_TXBD_IDX),
            m.r32(0xC348) & 0xFFFF
        );
        uart.write_line(&s);
    }
    s.clear();
    let _ = write!(
        s,
        "wifi hw: tx reports stray={} len_mismatch={} dropped={} bd_full={} | rx paired={} unpaired={} avg_rssi_raw={} last_ppdu=",
        st.rpp_stray,
        st.rpp_len_mismatch,
        st.rpp_dropped,
        st.tx_bd_full,
        st.rx_paired,
        st.rx_unpaired,
        if st.avg_rssi.is_set() {
            i32::from(st.avg_rssi.read())
        } else {
            -1
        },
    );
    match st.last_physts {
        Some(p) => {
            let _ = write!(
                s,
                "{} dBm (A {} B {}) cfo={:?} ie_map={}",
                p.dbm(),
                p.path_dbm(0),
                p.path_dbm(1),
                p.cfo,
                p.ie_map
            );
        }
        None => s.push_str("none"),
    }
    uart.write_line(&s);
    if st.c2h_log_len > 0 {
        s.clear();
        s.push_str("wifi hw: fw log: ");
        for &c in &st.c2h_log[..st.c2h_log_len] {
            s.push(char::from(c));
        }
        uart.write_line(&s);
    }
}

/// One normal-mode H2C on CH12 (`rtw89_h2c_pkt_set_hdr` + `rtw89_h2c_tx`
/// with no wait for the firmware's ack, as rtw89 for commands sent without
/// `rtw89_h2c_tx_and_wait`). False before a download or on a stuck ring.
pub fn h2c_send(cat: u8, class: u8, func: u8, rack: bool, dack: bool, payload: &[u8]) -> bool {
    let Some(h) = hw() else {
        return false;
    };
    let m = Mmio(h.bar);
    let mut f = Fw { m: &m, d: diag() };
    let hdr = fwp::h2c_hdr(f.d.h2c_seq, cat, class, func, rack, dack, payload.len());
    f.d.h2c_seq = f.d.h2c_seq.wrapping_add(1);
    let ok = f.h2c(&mut h.dma, &[&hdr, payload], false);
    set_diag(&f.d);
    ok
}

/// The chip's BAR once the firmware runs.
pub fn bar() -> Option<usize> {
    hw().map(|h| h.bar)
}

/// The last RA report, if any arrived (no MMIO).
pub fn ra_report() -> Option<[u8; 16]> {
    let st = stats();
    (st.ra_rpts > 0).then_some(st.ra_rpt)
}
