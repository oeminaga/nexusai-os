//! Realtek RTL8125B 2.5GbE on the Orange Pi 5 Plus (both RJ45 ports, PCIe
//! 2.0 x1 each; 2026-12-16, BOARD-UNVERIFIED).
//!
//! The same `probe / mac / send_frame / recv_frame / poll_link` contract as
//! `net_gmac_rk3588` and `net_virtio`, so `kernel::net` picks it by feature.
//! No interrupts: polled from the net stack like the GMAC.
//!
//! 2026-12-16 rewrite (BOARD-UNVERIFIED; the first version never moved a
//! frame on the board): the start sequence is now a port of the two drivers
//! that run this chip, and every register write below names its source.
//!  * U-Boot mainline `drivers/net/rtl8169.c` (RTL8125B support added for
//!    the Rock 5B; a polled bare-metal driver, the closest model): chip
//!    reset (`rtl8169_init_board`), ring layout (`rtl8169_init_ring`), start
//!    order (`rtl8169_hw_start`, `rtl8169_set_rx_mode`), the RXDV-gate
//!    workaround (`rtl8169_eth_probe`), TxPoll_8125 (`rtl_send_common`), the
//!    PHY autonegotiation values (`rtl_init`), the RX/TX loops.
//!  * Linux `drivers/net/ethernet/realtek/r8169_main.c` where U-Boot is
//!    silent or uses an 8169-only path that the 8125 does not have: the
//!    MAC-OCP / PHY-OCP / EPHY accessors (U-Boot reads the PHY through the
//!    legacy PHYAR register 0x60, which r8169 never uses from RTL8168g on;
//!    `r8168g_mdio_read/write` go through GPHY_OCP 0xB8), `rtl_hw_init_8125`,
//!    `rtl_hw_start` / `rtl_hw_start_8125` / `rtl_hw_start_8125b` /
//!    `rtl_hw_start_8125_common`, `rtl_init_rxcfg` (RTL_GIGA_MAC_VER_63),
//!    `rtl_set_tx_config_registers`, the MAC address source
//!    (`rtl_init_mac_address`, backup register MAC0_BKP 0x19E0), and
//!    `rtl_rar_set`.
//!  * Linux `drivers/net/phy/realtek/realtek_main.c` for the 2.5G advert
//!    (`rtl822x_config_aneg`, RTL_MDIO_AN_10GBT_CTRL 0xA5D4), the resume
//!    delay (`rtlgen_resume`) and the speed in PHYSR 0xA434
//!    (`rtlgen_decode_physr`).
//!
//! NOT ported (deliberately): the PHY firmware patch of
//! `rtl8125b_hw_phy_config` (`r8169_apply_firmware` is a no-op without
//! `rtl8125b-2.fw`, which our image does not carry; U-Boot runs the 8125B
//! without it), RSS, checksum offload, ASPM enable (left OFF: we do not
//! manage ASPM, which is what r8169 does when `aspm_manageable` is false).
//!
//! 2026-12-17 (BOARD-UNVERIFIED; board readout of image 51e7e2a2: the picked
//! eth-left showed bmsr=0x7989 = no link and autonegotiation never complete
//! minutes after boot, phystatus=0x0088, and eth-right had been HALTED by the
//! 3 s port pick, so a cable in that port - or any link later than 3 s, and
//! a 2.5GBASE-T link takes 3-5 s - was never used):
//!  * Both ports stay started (`Rtl8125Ports`), with the SAME station MAC
//!    written into both (the `rtl_rar_set` sequence). The stack drives the
//!    ACTIVE port; the other's RX ring is drained and dropped and it never
//!    transmits. The active port is kept while it has link; when it has lost
//!    link and the other has had link for `net_route::FAILOVER_SAMPLES` link
//!    polls, the other becomes active; all of those polls, the switching one
//!    included, report "link down", so the stack's debounce sees WentDown and
//!    then CameUp (ARP flush, DHCP re-check, ARP announcement on the new
//!    port; pure rule `net_route::PortFailover`, host-tested).
//!  * PHY start now follows r8169 `rtl8169_init_phy` (+ U-Boot `rtl_init`'s
//!    register values for the advertisement):
//!    resume (PDOWN clear + 20 ms), the `rtl8125b_hw_phy_config` parameter
//!    table (incl. ALDPS off and the EEE PHY settings), `genphy_soft_reset`,
//!    the advertisement, and an UNCONDITIONAL ANENABLE|ANRESTART. Until this
//!    date the PHY was never reset and autonegotiation restarted only when a
//!    register had to change (never, with the power-on defaults), and ALDPS
//!    was left as the firmware set it.
//!
//! DMA: the RK3588 PCIe x1 controllers are not cache coherent. Descriptors
//! are 16 bytes, so one 64-byte cache line holds four of them; cleaning a
//! line the NIC wrote a neighbour into would overwrite the NIC's write-back
//! (U-Boot's comment above `rtl_inval_rx_desc` describes exactly this). So:
//!  * RX: descriptors go back to the NIC a whole cache line at a time, only
//!    when every descriptor in that line is CPU-owned; the NIC never writes
//!    a line the CPU is about to clean.
//!  * TX: at most one descriptor is in flight. The next send first waits
//!    (bounded) for it to complete, so the NIC is not writing any TX
//!    descriptor when the CPU cleans one. A wait that times out latches TX
//!    stuck (no more spinning) and, after 1 s (doubling to 64 s), the ring
//!    is recovered with r8169 `rtl_reset_work`.
//!  * Order on send: write buffer -> clean buffer -> write addr/opts2 ->
//!    barrier -> write opts1 with OWN -> clean descriptor -> dsb -> TxPoll.
//!    On receive: invalidate descriptor -> read OWN -> invalidate buffer ->
//!    copy.
//! Rings and buffers come from the low heap (below 4 GiB, identity mapped;
//! the RC has no inbound translation, so CPU address = bus address).

use crate::arch::aarch64::{
    clean_data_cache_range, flush_data_cache_range, invalidate_data_cache_range,
};
use crate::drivers::pcie_rk3588;
use alloc::alloc::{alloc_zeroed, Layout};

pub const ETH_MTU: usize = 1514;

// ── Registers (r8169_main.c `enum rtl_registers` / `enum rtl8125_registers`,
//    U-Boot rtl8169.c `enum RTL8169_registers` / `enum RTL8125_registers`) ──
const MAC0: usize = 0x00;
const MAC4: usize = 0x04;
const MAR0: usize = 0x08;
const TX_DESC_LO: usize = 0x20;
const TX_DESC_HI: usize = 0x24;
const INT_CFG0_8125: usize = 0x34;
const CHIP_CMD: usize = 0x37;
const INTR_MASK_8125: usize = 0x38;
const INTR_STATUS_8125: usize = 0x3C;
const TX_CONFIG: usize = 0x40;
const RX_CONFIG: usize = 0x44;
const RX_MISSED: usize = 0x4C;
const CFG9346: usize = 0x50;
const CONFIG1: usize = 0x52;
const CONFIG2: usize = 0x53;
const CONFIG3: usize = 0x54;
const CONFIG5: usize = 0x56;
const MULTI_INTR: usize = 0x5C;
const PHY_STATUS: usize = 0x6C;
const INT_CFG1_8125: usize = 0x7A;
const EPHYAR: usize = 0x80;
const TX_POLL_8125: usize = 0x90;
const OCPDR: usize = 0xB0;
const GPHY_OCP: usize = 0xB8;
const MCU: usize = 0xD3;
const RX_MAX_SIZE: usize = 0xDA;
const CPLUS_CMD: usize = 0xE0;
const INTR_MITIGATE: usize = 0xE2;
const RX_DESC_LO: usize = 0xE4;
const RX_DESC_HI: usize = 0xE8;
const EARLY_TX_THRES: usize = 0xEC;
const MISC: usize = 0xF0;
const MAC0_BKP: usize = 0x19E0;
const RSS_CTRL_8125: usize = 0x4500;
const Q_NUM_CTRL_8125: usize = 0x4800;
const EEE_TXIDLE_TIMER_8125: usize = 0x6048;

// ── Bits ──────────────────────────────────────────────────────────────────
const CMD_STOP_REQ: u8 = 0x80;
const CMD_RESET: u8 = 0x10;
const CMD_RX: u8 = 0x08;
const CMD_TX: u8 = 0x04;
const CFG_UNLOCK: u8 = 0xC0;
const CFG_LOCK: u8 = 0x00;
const RXDV_GATED_EN: u32 = 1 << 19;
const MCU_NOW_IS_OOB: u8 = 1 << 7;
const MCU_RXTX_EMPTY: u8 = 0x30;
const MCU_LINK_LIST_RDY: u8 = 1 << 1;
const OCPAR_FLAG: u32 = 0x8000_0000;
const EPHYAR_FLAG: u32 = 0x8000_0000;
// RxConfig (r8169_main.c): RX_FETCH_DFLT_8125 | RX_DMA_BURST | RX_PAUSE_SLOT_ON.
const RX_FETCH_DFLT_8125: u32 = 8 << 27;
const RX_DMA_BURST: u32 = 7 << 8;
const RX_PAUSE_SLOT_ON: u32 = 1 << 11;
const ACCEPT_BROADCAST: u32 = 0x08;
const ACCEPT_MULTICAST: u32 = 0x04;
const ACCEPT_MY_PHYS: u32 = 0x02;
const RX_CONFIG_ACCEPT_OK_MASK: u32 = 0x0F;
// rtl_rx_close clears all six accept bits (r8169 RX_CONFIG_ACCEPT_MASK).
const RX_CONFIG_ACCEPT_MASK: u32 = 0x3F;
// TxConfig (r8169_main.c rtl_set_tx_config_registers).
const TX_DMA_BURST: u32 = 7 << 8;
const TX_IFG: u32 = 3 << 24;
// CPlusCmd keep-mask (r8169_main.c CPCMD_MASK).
const CPCMD_MASK: u16 = (1 << 13) | (1 << 6) | (1 << 5) | 0x3;
// IntrStatus bits U-Boot leaves un-acked (rtl_recv_common).
const INT_SYS_ERR: u32 = 0x8000;
const INT_TX_ERR: u32 = 0x08;
const INT_RX_ERR: u32 = 0x02;
// PHYstatus (U-Boot `rtl8169_PHYstatus`). 2500F (0x400) appears in neither
// r8169 nor U-Boot (UNVERIFIED; both read the speed from PHYSR, as
// `speed_mbps` does first). Bit 0x80 is the 8169-era TBI_Enable; the vendor
// r8125 driver is said to call it PowerSaveStatus (ALDPS asleep, no energy
// on the wire) - not in our references, so `net status` prints the raw word.
const PHYS_LINK: u16 = 0x02;
const PHYS_10: u16 = 0x04;
const PHYS_100: u16 = 0x08;
const PHYS_1000F: u16 = 0x10;
const PHYS_2500F: u16 = 0x400;

// ── PHY (standard MII through PHY OCP; r8168g_mdio_*: OCP = 0xA400 + 2*reg) ──
const OCP_STD_PHY_BASE: u32 = 0xA400;
const MII_BMCR: u32 = 0;
const MII_BMSR: u32 = 1;
const MII_ADVERTISE: u32 = 4;
const MII_CTRL1000: u32 = 9;
const PHY_OCP_PHYSR: u32 = 0xA434; // MII_RESV2 (0x1A) at OCP_STD_PHY_BASE
const PHY_OCP_AN_10GBT_CTRL: u32 = 0xA5D4;
/// Page 0xa42 reg 0x10, low 3 bits: PHY state in the vendor r8125 driver
/// (3 = LAN_ON). NOT in r8169 / U-Boot: printed by `net status` only, never
/// acted on (2026-12-17).
const PHY_OCP_STATE: u32 = 0xA420;
const BMCR_RESET: u16 = 0x8000;
const BMCR_PDOWN: u16 = 1 << 11;
const BMCR_ISOLATE: u16 = 0x0400;
const BMCR_ANENABLE: u16 = 0x1000;
const BMCR_ANRESTART: u16 = 0x0200;
// r8169 `r8168g_phy_param` (page 0x0a43 regs 0x13/0x14) and
// `rtl8125_phy_param` (MMD VEND2 0xb87c/0xb87e, which r8169's c45 accessors
// map straight to PHY OCP) address/data pairs.
const PHY_OCP_PARAM_ADDR: u32 = 0xA436;
const PHY_OCP_PARAM_DATA: u32 = 0xA438;
const PHY_OCP_PARAM8125_ADDR: u32 = 0xB87C;
const PHY_OCP_PARAM8125_DATA: u32 = 0xB87E;

/// OCP address of a paged PHY register (r8169 `r8168g_mdio_write`: page
/// select sets `ocp_base = page << 4`, then `reg -= 0x10`, OCP =
/// `ocp_base + reg * 2`). Only for reg >= 0x10, as every caller below.
const fn paged(page: u32, reg: u32) -> u32 {
    (page << 4) + (reg - 0x10) * 2
}

const ADV_10_100: u16 = 0x0020 | 0x0040 | 0x0080 | 0x0100;
const CTRL1000_FULL: u16 = 0x0200;
const ADV2_5G: u16 = 0x0080;
const ADV5G_10G: u16 = 0x0100 | 0x1000;

// ── Descriptors (U-Boot `_DescStatusBit`, RxRES) ──────────────────────────
const OWN: u32 = 1 << 31;
const EOR: u32 = 1 << 30;
const FS: u32 = 1 << 29;
const LS: u32 = 1 << 28;
const RX_RES: u32 = 1 << 21;
const RX_LEN_MASK: u32 = 0x3FFF;

const RING: usize = 64;
const BUF: usize = 2048;
const DESC: usize = 16;
/// Bound on one wait for the in-flight TX descriptor (a 1514-byte frame is
/// 1.2 ms on the wire at 10 Mb/s). Spent only while TX is healthy: once a
/// wait times out TX is latched stuck and later sends look at OWN once and
/// return at once (review 2026-12-16: the first rewrite spun 5 ms on EVERY
/// send of a wedged ring, freezing the cooperative primary core for
/// N x 5 ms per burst, forever).
const TX_WAIT_US: u64 = 1_500;
/// Stuck TX is recovered with r8169 `rtl_reset_work` (what its
/// `rtl8169_tx_timeout` schedules) after this long, doubling after each
/// recovery up to `TX_RESET_MAX_SHIFT` (1 s .. 64 s) so a DMA path that is
/// broken for good costs one short reset per minute, not a reset loop.
const TX_STUCK_RESET_MS: u64 = 1_000;
const TX_RESET_MAX_SHIFT: u32 = 6;

#[repr(C)]
#[derive(Clone, Copy)]
struct Desc {
    opts1: u32,
    opts2: u32,
    addr: u64,
}

/// Where the MAC address came from (`rtl_init_mac_address` order).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MacSource {
    /// MAC0_BKP 0x19E0 (`rtl_read_mac_address`, 8125 branch).
    Backup,
    /// MAC0 0x00 (`rtl_read_mac_from_reg(tp, mac, MAC0)`).
    Idr,
    /// Neither held a valid address: locally administered, per port.
    Generated,
}

impl MacSource {
    pub fn label(self) -> &'static str {
        match self {
            MacSource::Backup => "mac0-bkp",
            MacSource::Idr => "idr",
            MacSource::Generated => "generated",
        }
    }
}

/// Driver-side counters (all frames, since probe).
#[derive(Clone, Copy, Default)]
pub struct Counters {
    pub tx_frames: u64,
    pub tx_done: u64,
    pub tx_busy: u64,
    pub tx_timeouts: u64,
    /// `rtl_reset_work` recoveries of a stuck TX ring.
    pub tx_resets: u64,
    /// RX descriptors the NIC handed back (OWN cleared), good or bad.
    pub rx_returned: u64,
    pub rx_frames: u64,
    pub rx_errors: u64,
    /// Good frames longer than the stack's buffer (dropped, also counted in
    /// `rx_errors`; RxMaxSize admits 2048, the stack takes ETH_MTU).
    pub rx_oversize: u64,
    /// Frames received while this port was the standby one (drained and
    /// dropped by `Rtl8125Ports`, 2026-12-17; also counted in `rx_frames`).
    pub rx_standby_dropped: u64,
}

/// Outcome of the last `init_phy` (2026-12-17, for `net status`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PhyInit {
    NotRun,
    /// BMCR never answered over PHY OCP (U-Boot's `mdio_read` bound): the
    /// PHY was left untouched.
    OcpTimeout,
    /// `genphy_soft_reset` did not see BMCR_RESET clear within 600 ms;
    /// the rest of the start ran anyway (r8169 ignores that error too).
    ResetTimeout,
    Ok,
}

impl PhyInit {
    pub fn label(self) -> &'static str {
        match self {
            PhyInit::NotRun => "not-run",
            PhyInit::OcpTimeout => "ocp-timeout",
            PhyInit::ResetTimeout => "reset-timeout",
            PhyInit::Ok => "ok",
        }
    }
}

/// One snapshot for `net status` (`diag`).
#[derive(Clone, Copy)]
pub struct Diag {
    pub port: &'static str,
    pub xid: u16,
    /// Station address programmed into MAC0/MAC4 (both ports carry the
    /// same one since 2026-12-17).
    pub mac: [u8; 6],
    /// This port's own address (MAC0_BKP / IDR / generated).
    pub own_mac: [u8; 6],
    pub mac_src: MacSource,
    pub phy_init: PhyInit,
    /// `PHY_OCP_STATE & 7`; `None` = OCP read timed out.
    pub phy_state: Option<u16>,
    pub phy_status: u16,
    pub link: bool,
    pub speed_mbps: u32,
    pub chip_cmd: u8,
    pub rx_config: u32,
    pub tx_config: u32,
    pub misc: u32,
    pub intr_status: u32,
    pub tx_i: usize,
    pub rx_i: usize,
    pub tx_inflight: bool,
    pub tx_stuck: bool,
    pub counters: Counters,
    /// PHY registers via PHY OCP; `None` = OCP read timed out.
    pub bmcr: Option<u16>,
    pub bmsr: Option<u16>,
    pub physr: Option<u16>,
    pub adv_2g5: Option<u16>,
}

fn fmt_mac(m: [u8; 6]) -> alloc::string::String {
    alloc::format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        m[0],
        m[1],
        m[2],
        m[3],
        m[4],
        m[5]
    )
}

impl Diag {
    /// The `net status` lines for this port; `role` = "active" / "standby".
    pub fn write_lines(&self, role: &str, out: &mut dyn FnMut(&str)) {
        let hx = |v: Option<u16>| match v {
            Some(v) => alloc::format!("0x{v:04x}"),
            None => alloc::string::String::from("timeout"),
        };
        let tag = alloc::format!("net rtl8125 {} ({role}):", self.port);
        out(&alloc::format!(
            "{tag} xid=0x{:03x}{} mac={} own_mac={} mac_source={}",
            self.xid,
            if self.xid & 0x7CF == 0x641 {
                " (8125B)"
            } else {
                " (NOT 8125B: untested)"
            },
            fmt_mac(self.mac),
            fmt_mac(self.own_mac),
            self.mac_src.label()
        ));
        out(&alloc::format!(
            "{tag} link={} speed={} Mb/s phystatus=0x{:04x} bmcr={} bmsr={} physr={} adv2g5={} phystate={} phy_init={}",
            if self.link { "up" } else { "down" },
            self.speed_mbps,
            self.phy_status,
            hx(self.bmcr),
            hx(self.bmsr),
            hx(self.physr),
            hx(self.adv_2g5),
            hx(self.phy_state),
            self.phy_init.label()
        ));
        out(&alloc::format!(
            "{tag} chipcmd=0x{:02x} rxcfg=0x{:08x} txcfg=0x{:08x} misc=0x{:08x}{} isr=0x{:08x}",
            self.chip_cmd,
            self.rx_config,
            self.tx_config,
            self.misc,
            if self.misc & RXDV_GATED_EN != 0 {
                " (RXDV GATED)"
            } else {
                ""
            },
            self.intr_status
        ));
        let c = self.counters;
        out(&alloc::format!(
            "{tag} tx_i={} tx_inflight={} tx_stuck={} tx={} done={} busy={} timeouts={} resets={} | rx_i={} returned={} rx={} errors={} oversize={} standby_dropped={}",
            self.tx_i,
            u8::from(self.tx_inflight),
            u8::from(self.tx_stuck),
            c.tx_frames,
            c.tx_done,
            c.tx_busy,
            c.tx_timeouts,
            c.tx_resets,
            self.rx_i,
            c.rx_returned,
            c.rx_frames,
            c.rx_errors,
            c.rx_oversize,
            c.rx_standby_dropped
        ));
    }
}

/// Result of one port's `open` (for `net status` even when probe failed).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PortState {
    NotProbed,
    NoPcieLink,
    NotRtl8125,
    BarFailed,
    AllocFailed,
    ResetTimeout,
    /// Started and kept started (until 2026-12-17 the port not picked was
    /// halted for good at probe).
    Started,
}

impl PortState {
    fn label(self) -> &'static str {
        match self {
            PortState::NotProbed => "not probed",
            PortState::NoPcieLink => "no PCIe link",
            PortState::NotRtl8125 => "not an RTL8125",
            PortState::BarFailed => "BAR assignment failed",
            PortState::AllocFailed => "DMA allocation failed",
            PortState::ResetTimeout => "chip reset timed out",
            PortState::Started => "started",
        }
    }
}

#[derive(Clone, Copy)]
pub struct ProbeReport {
    /// [eth-left, eth-right]: name, open result, link seen at probe end.
    pub ports: [(&'static str, PortState, bool); 2],
    /// The port active when probe returned (the stack may move to the other
    /// one later: `Status`).
    pub picked: Option<&'static str>,
    pub why: &'static str,
}

static mut REPORT: ProbeReport = ProbeReport {
    ports: [
        ("eth-left", PortState::NotProbed, false),
        ("eth-right", PortState::NotProbed, false),
    ],
    picked: None,
    why: "probe not run",
};

/// What the last `probe` found and picked.
pub fn probe_report() -> ProbeReport {
    // Safety: written once by the single-threaded boot probe, read later.
    unsafe { *core::ptr::addr_of!(REPORT) }
}

impl ProbeReport {
    pub fn write_lines(&self, out: &mut dyn FnMut(&str)) {
        let mut s = alloc::string::String::from("net rtl8125 ports:");
        for (name, st, link) in self.ports {
            s.push_str(&alloc::format!(
                " {name}={}{}",
                st.label(),
                if link { ",link" } else { "" }
            ));
        }
        out(&s);
        out(&alloc::format!(
            "net rtl8125 active at probe: {} ({})",
            self.picked.unwrap_or("none"),
            self.why
        ));
    }
}

pub struct Rtl8125Net {
    /// Station address in MAC0/MAC4 (`rar_set`).
    pub mac: [u8; 6],
    /// This port's own address (`init_mac`).
    pub own_mac: [u8; 6],
    pub port: &'static str,
    pub mac_src: MacSource,
    pub xid: u16,
    pub phy_init: PhyInit,
    idx: usize,
    base: usize,
    tx: *mut Desc,
    rx: *mut Desc,
    txbuf: *mut u8,
    rxbuf: *mut u8,
    tx_i: usize,
    rx_i: usize,
    tx_inflight: Option<usize>,
    /// Counter value when the in-flight TX descriptor first timed out;
    /// `Some` = TX latched stuck (see `TX_WAIT_US`).
    tx_stuck_since: Option<u64>,
    /// Descriptors per cache line (RX is returned a whole line at a time).
    per_line: usize,
    st: Counters,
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

fn delay_us(us: u64) {
    let f = crate::arch::aarch64::counter_frequency_hz().max(1);
    let t0 = crate::arch::aarch64::counter_value();
    let ticks = (f / 1_000_000).max(1) * us;
    while crate::arch::aarch64::counter_value().wrapping_sub(t0) < ticks {
        core::hint::spin_loop();
    }
}

/// Largest data cache line the CPU may write back as a unit (CTR_EL0
/// DminLine and CWG), in descriptors, clamped to [1, RING].
fn descs_per_line() -> usize {
    let ctr: u64;
    // Safety: CTR_EL0 is readable at EL1.
    unsafe { core::arch::asm!("mrs {0}, ctr_el0", out(reg) ctr, options(nomem, nostack)) };
    let dmin = 4usize << ((ctr >> 16) & 0xF);
    let cwg_f = (ctr >> 24) & 0xF;
    let cwg = if cwg_f == 0 { 2048 } else { 4usize << cwg_f };
    // CWG = 0 means "not reported" (architected maximum 2 KiB); trust the
    // DminLine then, the A76/A55 report 64 for both.
    let line = if cwg_f == 0 { dmin } else { dmin.max(cwg) };
    (line / DESC).clamp(1, RING)
}

fn valid_mac(m: &[u8; 6]) -> bool {
    *m != [0; 6] && m[0] & 1 == 0
}

impl Rtl8125Net {
    #[inline]
    unsafe fn r8(&self, o: usize) -> u8 {
        ((self.base + o) as *const u8).read_volatile()
    }
    #[inline]
    unsafe fn w8(&self, o: usize, v: u8) {
        ((self.base + o) as *mut u8).write_volatile(v);
    }
    #[inline]
    unsafe fn r16(&self, o: usize) -> u16 {
        ((self.base + o) as *const u16).read_volatile()
    }
    #[inline]
    unsafe fn w16(&self, o: usize, v: u16) {
        ((self.base + o) as *mut u16).write_volatile(v);
    }
    #[inline]
    unsafe fn r32(&self, o: usize) -> u32 {
        ((self.base + o) as *const u32).read_volatile()
    }
    #[inline]
    unsafe fn w32(&self, o: usize, v: u32) {
        ((self.base + o) as *mut u32).write_volatile(v);
    }

    /// Wait until `cond` holds, polling `n` times `d_us` apart
    /// (r8169 `rtl_loop_wait_high/low`).
    unsafe fn wait(&self, d_us: u64, n: u32, cond: impl Fn(&Self) -> bool) -> bool {
        for _ in 0..n {
            if cond(self) {
                return true;
            }
            delay_us(d_us);
        }
        cond(self)
    }

    // ── MAC OCP (r8169 `__r8168_mac_ocp_write/read`, OCPDR 0xB0) ─────────
    unsafe fn mac_ocp_w(&self, reg: u32, data: u16) {
        self.w32(OCPDR, OCPAR_FLAG | (reg << 15) | u32::from(data));
    }
    unsafe fn mac_ocp_r(&self, reg: u32) -> u16 {
        self.w32(OCPDR, reg << 15);
        self.r32(OCPDR) as u16
    }
    /// r8169 `r8168_mac_ocp_modify(tp, reg, mask, set)`.
    unsafe fn mac_ocp_mod(&self, reg: u32, mask: u16, set: u16) {
        let v = self.mac_ocp_r(reg);
        self.mac_ocp_w(reg, (v & !mask) | set);
    }

    // ── PHY OCP (r8169 `r8168_phy_ocp_write/read`, GPHY_OCP 0xB8; 10 polls 25 us apart) ─
    unsafe fn phy_ocp_w(&self, reg: u32, data: u16) -> bool {
        self.w32(GPHY_OCP, OCPAR_FLAG | (reg << 15) | u32::from(data));
        self.wait(25, 10, |s| s.r32(GPHY_OCP) & OCPAR_FLAG == 0)
    }
    unsafe fn phy_ocp_r(&self, reg: u32) -> Option<u16> {
        self.w32(GPHY_OCP, reg << 15);
        if self.wait(25, 10, |s| s.r32(GPHY_OCP) & OCPAR_FLAG != 0) {
            Some(self.r32(GPHY_OCP) as u16)
        } else {
            None
        }
    }
    /// Standard MII register through PHY OCP (r8169 `r8168g_mdio_read`,
    /// page 0: OCP_STD_PHY_BASE + reg * 2).
    unsafe fn mdio_r(&self, reg: u32) -> Option<u16> {
        self.phy_ocp_r(OCP_STD_PHY_BASE + reg * 2)
    }
    unsafe fn mdio_w(&self, reg: u32, v: u16) -> bool {
        self.phy_ocp_w(OCP_STD_PHY_BASE + reg * 2, v)
    }
    /// r8169 `phy_modify_paged` / `__phy_modify` on a PHY OCP address:
    /// `(v & !mask) | set`. A read that times out writes nothing.
    unsafe fn phy_ocp_mod(&self, reg: u32, mask: u16, set: u16) {
        if let Some(v) = self.phy_ocp_r(reg) {
            self.phy_ocp_w(reg, (v & !mask) | set);
        }
    }
    /// r8169 `r8168g_phy_param`: page 0x0a43 reg 0x13 = parameter, then
    /// modify reg 0x14.
    unsafe fn phy_param_8168g(&self, parm: u16, mask: u16, set: u16) {
        self.phy_ocp_w(PHY_OCP_PARAM_ADDR, parm);
        self.phy_ocp_mod(PHY_OCP_PARAM_DATA, mask, set);
    }
    /// r8169 `rtl8125_phy_param`: MMD VEND2 0xb87c = parameter, then modify
    /// 0xb87e (VEND2 registers are PHY OCP addresses in r8169's c45 path).
    unsafe fn phy_param_8125(&self, parm: u16, mask: u16, set: u16) {
        self.phy_ocp_w(PHY_OCP_PARAM8125_ADDR, parm);
        self.phy_ocp_mod(PHY_OCP_PARAM8125_DATA, mask, set);
    }

    // ── EPHY (r8169 `rtl_ephy_write/read`, EPHYAR 0x80; 100 x 10 us) ─────
    unsafe fn ephy_w(&self, reg: u32, v: u16) {
        self.w32(EPHYAR, EPHYAR_FLAG | u32::from(v) | ((reg & 0x1F) << 16));
        self.wait(10, 100, |s| s.r32(EPHYAR) & EPHYAR_FLAG == 0);
        delay_us(10);
    }
    unsafe fn ephy_r(&self, reg: u32) -> u16 {
        self.w32(EPHYAR, (reg & 0x1F) << 16);
        if self.wait(10, 100, |s| s.r32(EPHYAR) & EPHYAR_FLAG != 0) {
            self.r32(EPHYAR) as u16
        } else {
            0xFFFF
        }
    }

    /// r8169 `r8168g_wait_ll_share_fifo_ready` (MCU LINK_LIST_RDY, 42 polls 100 us apart).
    unsafe fn wait_ll_ready(&self) -> bool {
        self.wait(100, 42, |s| s.r8(MCU) & MCU_LINK_LIST_RDY != 0)
    }

    /// r8169 `rtl_hw_init_8125` (via `rtl_hw_initialize`, RTL_GIGA_MAC_VER_61+),
    /// run at probe before the chip reset, exactly as `rtl_init_one` does.
    unsafe fn hw_init_8125(&self) {
        // rtl_enable_rxdvgate: MISC |= RXDV_GATED_EN, fsleep(2000),
        // rtl_wait_txrx_fifo_empty (VER_63 branch: StopReq, then MCU
        // RXTX_EMPTY and IntrMitigate 0x0103, 42 polls 100 us apart each).
        self.w32(MISC, self.r32(MISC) | RXDV_GATED_EN);
        delay_us(2000);
        self.w8(CHIP_CMD, self.r8(CHIP_CMD) | CMD_STOP_REQ);
        self.wait(100, 42, |s| s.r8(MCU) & MCU_RXTX_EMPTY == MCU_RXTX_EMPTY);
        self.wait(100, 42, |s| s.r16(INTR_MITIGATE) & 0x0103 == 0x0103);
        // ChipCmd &= ~(CmdTxEnb | CmdRxEnb); msleep(1).
        self.w8(CHIP_CMD, self.r8(CHIP_CMD) & !(CMD_TX | CMD_RX));
        delay_us(1000);
        // MCU &= ~NOW_IS_OOB.
        self.w8(MCU, self.r8(MCU) & !MCU_NOW_IS_OOB);
        // r8168_mac_ocp_modify(0xe8de, BIT(14), 0); wait LL ready.
        self.mac_ocp_mod(0xE8DE, 1 << 14, 0);
        self.wait_ll_ready();
        // r8168_mac_ocp_write 0xc0aa=0x07d0, 0xc0a6=0x0150, 0xc01e=0x5555.
        self.mac_ocp_w(0xC0AA, 0x07D0);
        self.mac_ocp_w(0xC0A6, 0x0150);
        self.mac_ocp_w(0xC01E, 0x5555);
        self.wait_ll_ready();
    }

    /// Chip soft reset: U-Boot `rtl8169_init_board` (ChipCmd = CmdReset,
    /// poll) with r8169 `rtl_hw_reset`'s bound (100 x 100 us).
    unsafe fn hw_reset(&self) -> bool {
        self.w8(CHIP_CMD, CMD_RESET);
        self.wait(100, 100, |s| s.r8(CHIP_CMD) & CMD_RESET == 0)
    }

    /// MAC address: r8169 `rtl_init_mac_address` order (MAC0_BKP 0x19E0 for
    /// the 8125 in `rtl_read_mac_address`, then MAC0, then a made-up one)
    /// and `rtl_rar_set` (MAC4 then MAC0 as 32-bit writes, config unlocked)
    /// so AcceptMyPhys matches the address the stack uses. The first
    /// version never wrote the generated address back: with an empty IDR
    /// every unicast frame to us (DHCP OFFER, ARP replies) was dropped.
    unsafe fn init_mac(&mut self) {
        let mut m = [0u8; 6];
        for (i, b) in m.iter_mut().enumerate() {
            *b = self.r8(MAC0_BKP + i);
        }
        self.mac_src = MacSource::Backup;
        if !valid_mac(&m) {
            for (i, b) in m.iter_mut().enumerate() {
                *b = self.r8(MAC0 + i);
            }
            self.mac_src = MacSource::Idr;
        }
        if !valid_mac(&m) {
            // Locally administered, unicast, stable per port (r8169 uses
            // eth_random_addr; a stable one keeps the DHCP lease).
            m = [0x02, 0x4E, 0x58, 0x81, 0x25, 0x40 | self.idx as u8];
            self.mac_src = MacSource::Generated;
        }
        self.own_mac = m;
        self.rar_set(m);
    }

    /// r8169 `rtl_rar_set`: config unlocked, MAC4 (low 16 bits = bytes
    /// 4..5) then MAC0 (bytes 0..3) as 32-bit writes, each followed by
    /// `rtl_pci_commit`, config locked. Also used by `probe` (2026-12-17) to
    /// give the second port the stack's station address, so either port's
    /// AcceptMyPhys matches the unicast the stack is sent.
    unsafe fn rar_set(&mut self, m: [u8; 6]) {
        self.mac = m;
        self.w8(CFG9346, CFG_UNLOCK);
        self.w32(MAC4, u32::from(u16::from_le_bytes([m[4], m[5]])));
        let _ = self.r8(CHIP_CMD); // rtl_pci_commit
        self.w32(MAC0, u32::from_le_bytes([m[0], m[1], m[2], m[3]]));
        let _ = self.r8(CHIP_CMD);
        self.w8(CFG9346, CFG_LOCK);
    }

    /// r8169 `rtl8125b_hw_phy_config` (r8169_phy_config.c, RTL_GIGA_MAC_VER_63)
    /// minus `r8169_apply_firmware`, which is a no-op there too when no
    /// firmware was loaded (`if (tp->rtl_fw)`): Linux applies the rest of the
    /// table on every 8125B with or without `rtl8125b-2.fw`. Paged addresses
    /// via `paged()` (page, reg) exactly as r8169's paged accessors compute
    /// them. 2026-12-17, BOARD-UNVERIFIED.
    unsafe fn hw_phy_config_8125b(&self) {
        // rtl8168g_enable_gphy_10m: page 0x0a44 reg 0x11 |= BIT(11).
        self.phy_ocp_mod(paged(0xA44, 0x11), 0, 1 << 11);
        self.phy_ocp_mod(paged(0xAC4, 0x13), 0x00F0, 0x0090);
        self.phy_ocp_mod(paged(0xAD3, 0x10), 0x0003, 0x0001);
        self.phy_param_8125(0x80F5, 0xFFFF, 0x760E);
        self.phy_param_8125(0x8107, 0xFFFF, 0x360E);
        self.phy_param_8125(0x8551, 0xFF00, 0x0800);
        self.phy_ocp_mod(paged(0xBF0, 0x10), 0xE000, 0xA000);
        self.phy_ocp_mod(paged(0xBF4, 0x13), 0x0F00, 0x0300);
        for parm in [
            0x8044u16, 0x804A, 0x8050, 0x8056, 0x805C, 0x8062, 0x8068, 0x806E, 0x8074, 0x807A,
        ] {
            self.phy_param_8168g(parm, 0xFFFF, 0x2417);
        }
        self.phy_ocp_mod(paged(0xA4C, 0x15), 0x0000, 0x0040);
        self.phy_ocp_mod(paged(0xBF8, 0x12), 0xE000, 0xA000);
        // rtl8125_legacy_force_mode: page 0xa5b reg 0x12 &= ~BIT(15).
        self.phy_ocp_mod(paged(0xA5B, 0x12), 1 << 15, 0);
        // rtl8168g_disable_aldps: page 0x0a43 reg 0x10 &= ~BIT(2). The board
        // readout's phystatus bit 7 suggests the PHY was in ALDPS sleep.
        self.phy_ocp_mod(paged(0xA43, 0x10), 1 << 2, 0);
        // rtl8125_config_eee_phy = rtl8168g_config_eee_phy (page 0x0a43
        // reg 0x11 |= BIT(4)) + rtl8125_common_config_eee_phy.
        self.phy_ocp_mod(paged(0xA43, 0x11), 0, 1 << 4);
        self.phy_ocp_mod(paged(0xA6D, 0x14), 0x0010, 0);
        self.phy_ocp_mod(paged(0xA42, 0x14), 0x0080, 0);
        self.phy_ocp_mod(paged(0xA4A, 0x11), 0x0200, 0);
    }

    /// PHY bring-up (rewritten 2026-12-17, BOARD-UNVERIFIED), in the order of
    /// r8169 `rtl8169_init_phy` followed by the autonegotiation start:
    ///  1. First BMCR read retried for U-Boot `mdio_read`'s bound (1 ms +
    ///     2000 x 100 us; each try also waits out the OCP poll, 10 x 25 us,
    ///     so ~0.7 s worst case): a PHY still starting after PERST used to
    ///     make this function return silently and leave the PHY untouched.
    ///  2. `phy_resume` -> `rtlgen_resume`: `genphy_resume` (clear PDOWN)
    ///     then msleep(20) unconditionally ("Internal PHY's from RTL8168h up
    ///     may not be instantly ready").
    ///  3. `r8169_hw_phy_config` -> `hw_phy_config_8125b` (8125B only; for
    ///     other xids r8169 has other tables, so none is applied).
    ///  4. `genphy_soft_reset` (the LAST step of `rtl8169_init_phy`): BMCR =
    ///     (BMCR & ~ISOLATE) | RESET | ANRESTART, then `phy_poll_reset`
    ///     (RESET clear, 50 ms polls, 600 ms bound, then 1 ms; Linux
    ///     phy_device.c - not in the downloaded references).
    ///  5. Advertisement: U-Boot `rtl_init` (ADVERTISE 10/100 half+full
    ///     keeping bits 4:0, no pause; CTRL1000 = 1000 full) and Linux
    ///     `rtl822x_config_aneg` (OCP 0xA5D4: ADV2_5G set, 5G/10G clear).
    ///  6. BMCR = ANENABLE | ANRESTART, unconditionally: Linux restarts
    ///     autonegotiation in `genphy_soft_reset` (step 4) and again when
    ///     phylib applies the advertisement (`rtl822x_config_aneg` ->
    ///     `__genphy_config_aneg`). U-Boot `rtl_init` writes the same BMCR,
    ///     but its whole PHY block is guarded by `!(PHYstatus & TBI_Enable)`
    ///     (rtl8169.c:940, TBI_Enable = 0x80) and the 5 Plus read
    ///     phystatus=0x0088 (2026-12-17), so U-Boot would have skipped every
    ///     PHY write here: it is no evidence for this step on this chip.
    ///     The U-Boot citations in step 5 are for the register values only.
    ///
    /// Until this date the PHY was never reset and the autonegotiation was
    /// restarted only when a register had to change - never with power-on
    /// defaults - to spare a link that was already up the ~3 s restart
    /// inside the old 3 s port pick. That window no longer decides anything
    /// (`Rtl8125Ports` fails over on link), so the start is the upstream one.
    unsafe fn init_phy(&mut self) {
        let mut bmcr = None;
        delay_us(1000);
        for _ in 0..2000 {
            bmcr = self.mdio_r(MII_BMCR);
            if bmcr.is_some() {
                break;
            }
            delay_us(100);
        }
        let Some(bmcr) = bmcr else {
            self.phy_init = PhyInit::OcpTimeout;
            return;
        };
        if bmcr & BMCR_PDOWN != 0 {
            self.mdio_w(MII_BMCR, bmcr & !BMCR_PDOWN);
        }
        delay_us(20_000);
        if self.xid & 0x7CF == 0x641 {
            self.hw_phy_config_8125b();
        }
        let cur = self.mdio_r(MII_BMCR).unwrap_or(BMCR_ANENABLE);
        self.mdio_w(
            MII_BMCR,
            (cur & !(BMCR_ISOLATE | BMCR_PDOWN)) | BMCR_RESET | BMCR_ANRESTART,
        );
        let mut reset_done = false;
        for _ in 0..12 {
            delay_us(50_000);
            if self.mdio_r(MII_BMCR).is_some_and(|v| v & BMCR_RESET == 0) {
                reset_done = true;
                break;
            }
        }
        delay_us(1000);
        if let Some(adv) = self.mdio_r(MII_ADVERTISE) {
            self.mdio_w(MII_ADVERTISE, ADV_10_100 | (adv & 0x1F));
        }
        self.mdio_w(MII_CTRL1000, CTRL1000_FULL);
        self.phy_ocp_mod(PHY_OCP_AN_10GBT_CTRL, ADV2_5G | ADV5G_10G, ADV2_5G);
        self.mdio_w(MII_BMCR, BMCR_ANENABLE | BMCR_ANRESTART);
        self.phy_init = if reset_done {
            PhyInit::Ok
        } else {
            PhyInit::ResetTimeout
        };
    }

    /// U-Boot `rtl8169_init_ring`: RX descriptors OWN | RX_BUF_SIZE (EOR on
    /// the last), TX descriptors zero (EOR on the last). Rings and buffers
    /// are cleaned+invalidated so no CPU line (the zeroing) is dirty when
    /// the NIC starts writing.
    unsafe fn init_ring(&mut self) {
        for i in 0..RING {
            let rb = self.rxbuf.add(i * BUF) as u64;
            let eor = if i == RING - 1 { EOR } else { 0 };
            self.rx.add(i).write_volatile(Desc {
                opts1: OWN | eor | BUF as u32,
                opts2: 0,
                addr: rb,
            });
            self.tx.add(i).write_volatile(Desc {
                opts1: eor,
                opts2: 0,
                addr: self.txbuf.add(i * BUF) as u64,
            });
        }
        flush_data_cache_range(self.rxbuf as usize, self.rxbuf as usize + RING * BUF);
        flush_data_cache_range(self.rx as usize, self.rx as usize + RING * DESC);
        flush_data_cache_range(self.tx as usize, self.tx as usize + RING * DESC);
        self.tx_i = 0;
        self.rx_i = 0;
        self.tx_inflight = None;
        self.tx_stuck_since = None;
    }

    /// Start: r8169 `rtl_hw_start` (8125 path, VER_63 = 8125B) with U-Boot
    /// `rtl8169_hw_start` / `rtl8169_set_rx_mode` for what r8169 leaves to
    /// the kernel net core.
    unsafe fn hw_start(&self) {
        // rtl_hw_start: rtl_unlock_config_regs.
        self.w8(CFG9346, CFG_UNLOCK);
        // rtl_hw_aspm_clkreq_enable(tp, false) (VER_61+): mac ocp 0xe092
        // low byte 0, Config2 &= ~ClkReqEn, Config5 &= ~ASPM_en. The later
        // `enable(true)` takes the same branch when ASPM is not OS-managed,
        // which is our case, so ASPM/CLKREQ stay off.
        self.mac_ocp_mod(0xE092, 0x00FF, 0);
        self.w8(CONFIG2, self.r8(CONFIG2) & !0x80);
        self.w8(CONFIG5, self.r8(CONFIG5) & !0x01);
        // RTL_W16(CPlusCmd, tp->cp_cmd), cp_cmd = CPlusCmd & CPCMD_MASK
        // (rtl_init_one).
        self.w16(CPLUS_CMD, self.r16(CPLUS_CMD) & CPCMD_MASK);
        // rtl_set_eee_txidle_timer (VER_61+): mtu + ETH_HLEN + 0x20.
        self.w16(EEE_TXIDLE_TIMER_8125, 1500 + 14 + 0x20);

        // rtl_hw_start_8125: INT_CFG0_8125 = 0; VER_63 interrupt
        // coalescing off (0xa00..0xa80 = 0, INT_CFG1_8125 = 0); extended
        // tally counter (mac ocp 0xea84 |= BIT1|BIT0).
        self.w8(INT_CFG0_8125, 0x00);
        let mut r = 0xA00;
        while r < 0xA80 {
            self.w32(r, 0);
            r += 4;
        }
        self.w16(INT_CFG1_8125, 0x0000);
        self.mac_ocp_mod(0xEA84, 0, 0x0003);

        // rtl_hw_start_8125b: rtl_set_def_aspm_entry_latency (config
        // space byte 0x70f = 0x27) and the e_info_8125b EPHY table.
        // r8169 masks the EPHY register with EPHYAR_REG_MASK 0x1f, so
        // 0x4b/0x5e/0x62 land on 0x0b/0x1e/0x02 there too: replayed as-is.
        let _ = pcie_rk3588::ep_cfg_write8(self.idx, 0x070F, 0x27);
        for &(reg, mask, bits) in &[
            (0x0Bu32, 0xFFFFu16, 0xA908u16),
            (0x1E, 0xFFFF, 0x20EB),
            (0x4B, 0xFFFF, 0xA908),
            (0x5E, 0xFFFF, 0x20EB),
            (0x22, 0x0030, 0x0020),
            (0x62, 0x0030, 0x0020),
        ] {
            let w = (self.ephy_r(reg) & !mask) | bits;
            self.ephy_w(reg, w);
        }

        // rtl_hw_start_8125_common (VER_63 values).
        self.w8(CONFIG3, self.r8(CONFIG3) & !0x02); // rtl_pcie_state_l2l3_disable: ~Rdy_to_L23
        self.w16(0x382, 0x221B);
        self.w32(RSS_CTRL_8125, 0);
        self.w16(Q_NUM_CTRL_8125, 0);
        self.mac_ocp_mod(0xD40A, 0x0010, 0x0000); // disable UPS
        self.w8(CONFIG1, self.r8(CONFIG1) & !0x10);
        self.mac_ocp_w(0xC140, 0xFFFF);
        self.mac_ocp_w(0xC142, 0xFFFF);
        self.mac_ocp_mod(0xD3E2, 0x0FFF, 0x03A9);
        self.mac_ocp_mod(0xD3E4, 0x00FF, 0x0000);
        self.mac_ocp_mod(0xE860, 0x0000, 0x0080);
        // Disable the new TX descriptor format: the rings use the legacy
        // 16-byte 8169 descriptor.
        self.mac_ocp_mod(0xEB58, 0x0001, 0x0000);
        self.mac_ocp_mod(0xE614, 0x0700, 0x0200); // VER_63
        self.mac_ocp_mod(0xE63E, 0x0C30, 0x0000); // VER_63
        self.mac_ocp_mod(0xC0B4, 0x0000, 0x000C);
        self.mac_ocp_mod(0xEB6A, 0x00FF, 0x0033);
        self.mac_ocp_mod(0xEB50, 0x03E0, 0x0040);
        self.mac_ocp_mod(0xE056, 0x00F0, 0x0000);
        self.mac_ocp_mod(0xE040, 0x1000, 0x0000);
        self.mac_ocp_mod(0xEA1C, 0x0003, 0x0001);
        self.mac_ocp_mod(0xEA1C, 0x0004, 0x0000);
        self.mac_ocp_mod(0xE0C0, 0x4F0F, 0x4403);
        self.mac_ocp_mod(0xE052, 0x0080, 0x0068);
        self.mac_ocp_mod(0xD430, 0x0FFF, 0x047F);
        self.mac_ocp_mod(0xEA1C, 0x0004, 0x0000);
        self.mac_ocp_mod(0xEB54, 0x0000, 0x0001);
        delay_us(1);
        self.mac_ocp_mod(0xEB54, 0x0001, 0x0000);
        self.w16(0x1880, self.r16(0x1880) & !0x0030);
        self.mac_ocp_w(0xE098, 0xC302);
        // rtl_loop_wait_low(rtl_mac_ocp_e00e_cond, 1000, 10): BIT(13).
        self.wait(1000, 10, |s| s.mac_ocp_r(0xE00E) & (1 << 13) == 0);
        // rtl_disable_rxdvgate (also U-Boot `rtl8169_eth_probe` WAR).
        self.w32(MISC, self.r32(MISC) & !RXDV_GATED_EN);

        // rtl_hw_start: rtl_enable_exit_l1 (VER_40+: mac ocp 0xc0ac |= 0x1f80).
        self.mac_ocp_mod(0xC0AC, 0, 0x1F80);
        // U-Boot rtl8169_hw_start: EarlyTxThres = 0x3F (no early TX),
        // RxMaxSize = 0x0800 (our 2 KiB buffers; r8169 uses 16K - 1 with
        // 16 KiB buffers).
        self.w8(EARLY_TX_THRES, 0x3F);
        self.w16(RX_MAX_SIZE, BUF as u16);
        // rtl_set_rx_tx_desc_registers: high before low ("magic spell").
        let (t, r) = (self.tx as u64, self.rx as u64);
        self.w32(TX_DESC_HI, (t >> 32) as u32);
        self.w32(TX_DESC_LO, t as u32);
        self.w32(RX_DESC_HI, (r >> 32) as u32);
        self.w32(RX_DESC_LO, r as u32);
        // rtl_hw_start, 8125, one RX ring: RSS_CTRL_8125 = 0.
        self.w32(RSS_CTRL_8125, 0);
        // rtl_lock_config_regs; rtl_pci_commit.
        self.w8(CFG9346, CFG_LOCK);
        let _ = self.r8(CHIP_CMD);

        // RTL_W8(ChipCmd, CmdTxEnb | CmdRxEnb).
        self.w8(CHIP_CMD, CMD_TX | CMD_RX);
        // rtl_init_rxcfg, RTL_GIGA_MAC_VER_63. U-Boot instead keeps the
        // reset value of bits 31:24 (RxConfigMask 0xff7e1880) and writes
        // the 8169 FIFO/DMA fields; r8169 is explicit for this chip.
        self.w32(
            RX_CONFIG,
            RX_FETCH_DFLT_8125 | RX_DMA_BURST | RX_PAUSE_SLOT_ON,
        );
        // rtl_set_tx_config_registers: DMA burst unlimited, IFG 96 bit.
        // No TXCFG_AUTO_FIFO: `rtl_is_8168evl_up` is VER_34..=VER_52 and
        // the 8125B is VER_63; U-Boot writes no AUTO_FIFO either (review
        // 2026-12-16: the first rewrite set it, and also set mac ocp 0xe8de
        // BIT(15) here, which is `rtl_hw_init_8168g` only - removed).
        self.w32(TX_CONFIG, TX_DMA_BURST | TX_IFG);

        // U-Boot rtl8169_hw_start: RxMissed = 0; no early-RX interrupts.
        self.w32(RX_MISSED, 0);
        self.w16(MULTI_INTR, self.r16(MULTI_INTR) & 0xF000);
        // rtl_set_rx_mode / U-Boot rtl8169_set_rx_mode: all multicast (MAR
        // = all ones, MAR0+4 first as r8169), broadcast + own address.
        self.w32(MAR0 + 4, 0xFFFF_FFFF);
        self.w32(MAR0, 0xFFFF_FFFF);
        let v = self.r32(RX_CONFIG) & !RX_CONFIG_ACCEPT_OK_MASK;
        self.w32(
            RX_CONFIG,
            v | ACCEPT_BROADCAST | ACCEPT_MULTICAST | ACCEPT_MY_PHYS,
        );
        // Polled: every interrupt source masked (r8169 rtl_irq_disable,
        // 32-bit on the 8125) and acknowledged.
        self.w32(INTR_MASK_8125, 0);
        self.w32(INTR_STATUS_8125, 0xFFFF_FFFF);
    }

    /// r8169 `rtl_reset_work` (scheduled by `rtl8169_tx_timeout`):
    /// `rtl8169_cleanup` for VER_40+ (irq mask + ack, `rtl_rx_close`, RXDV
    /// gate on + 2 ms, `rtl_hw_reset`, TX clear, ring indexes), RX
    /// descriptors back to the NIC, `rtl_hw_start`. The MAC address
    /// registers survive the soft reset (r8169 does not rewrite them here);
    /// the PHY is not touched.
    unsafe fn reset_work(&mut self) {
        self.w32(INTR_MASK_8125, 0);
        self.w32(INTR_STATUS_8125, 0xFFFF_FFFF);
        let _ = self.r8(CHIP_CMD);
        self.w32(RX_CONFIG, self.r32(RX_CONFIG) & !RX_CONFIG_ACCEPT_MASK);
        self.w32(MISC, self.r32(MISC) | RXDV_GATED_EN);
        delay_us(2000);
        let _ = self.hw_reset();
        self.init_ring();
        self.hw_start();
        self.tx_stuck_since = None;
        self.st.tx_resets += 1;
    }

    /// Bounded wait for the in-flight TX descriptor (see module docs: one in
    /// flight keeps the NIC from writing a TX line the CPU cleans). While TX
    /// is latched stuck it looks once and does not spin.
    fn tx_reap(&mut self, wait_us: u64) -> bool {
        let Some(s) = self.tx_inflight else {
            return true;
        };
        let f = crate::arch::aarch64::counter_frequency_hz().max(1);
        let t0 = crate::arch::aarch64::counter_value();
        let wait_us = if self.tx_stuck_since.is_some() {
            0
        } else {
            wait_us
        };
        let ticks = (f / 1_000_000).max(1) * wait_us;
        // Safety: s < RING; the ring is ours.
        let d = unsafe { self.tx.add(s) };
        loop {
            inval(d as *const u8, DESC);
            // Safety: as above.
            if unsafe { d.read_volatile() }.opts1 & OWN == 0 {
                self.tx_inflight = None;
                self.tx_stuck_since = None;
                self.st.tx_done += 1;
                return true;
            }
            if crate::arch::aarch64::counter_value().wrapping_sub(t0) >= ticks {
                if self.tx_stuck_since.is_none() {
                    self.tx_stuck_since = Some(t0);
                    self.st.tx_timeouts += 1;
                }
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// Stuck for `TX_STUCK_RESET_MS << min(resets, TX_RESET_MAX_SHIFT)`:
    /// `reset_work`. The frame being sent is dropped; the next send runs on
    /// the fresh ring.
    fn tx_recover_if_due(&mut self) {
        let Some(since) = self.tx_stuck_since else {
            return;
        };
        let f = crate::arch::aarch64::counter_frequency_hz().max(1);
        let shift = self.st.tx_resets.min(u64::from(TX_RESET_MAX_SHIFT)) as u32;
        let due = (f / 1000).max(1) * (TX_STUCK_RESET_MS << shift);
        if crate::arch::aarch64::counter_value().wrapping_sub(since) >= due {
            // Safety: BAR mapped, rings owned by this device; the chip is
            // reset before the rings are rewritten, so no DMA is in flight.
            unsafe { self.reset_work() };
        }
    }

    /// U-Boot `rtl_send_common`, with the completion wait moved to the next
    /// send (`tx_reap`).
    pub fn send_frame(&mut self, frame: &[u8]) -> bool {
        if frame.len() > ETH_MTU {
            return false;
        }
        if !self.tx_reap(TX_WAIT_US) {
            self.st.tx_busy += 1;
            self.tx_recover_if_due();
            return false;
        }
        // Safety: ring pointers are owned by this device; single-threaded.
        unsafe {
            let i = self.tx_i;
            let d = self.tx.add(i);
            // The line is clean (last touched by clean below); invalidate to
            // see the NIC's write-back of an earlier slot in it.
            inval(d as *const u8, DESC);
            if d.read_volatile().opts1 & OWN != 0 {
                self.st.tx_busy += 1;
                return false;
            }
            let b = self.txbuf.add(i * BUF);
            core::ptr::copy_nonoverlapping(frame.as_ptr(), b, frame.len());
            // ETH_ZLEN padding (U-Boot: `while (len < ETH_ZLEN) ptxb[len++] = 0`).
            let len = frame.len().max(60);
            if len > frame.len() {
                core::ptr::write_bytes(b.add(frame.len()), 0, len - frame.len());
            }
            clean(b, len);
            core::ptr::addr_of_mut!((*d).addr).write_volatile(b as u64);
            core::ptr::addr_of_mut!((*d).opts2).write_volatile(0);
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            let eor = if i == RING - 1 { EOR } else { 0 };
            core::ptr::addr_of_mut!((*d).opts1).write_volatile(OWN | eor | FS | LS | len as u32);
            clean(d as *const u8, DESC);
            core::arch::asm!("dsb sy", options(nostack));
            // r8169 rtl8169_doorbell: RTL_W16(TxPoll_8125, BIT(0)); U-Boot
            // writes the same bit as a byte.
            self.w16(TX_POLL_8125, 1);
            self.tx_inflight = Some(i);
            self.tx_i = (i + 1) % RING;
            self.st.tx_frames += 1;
        }
        true
    }

    /// Hand the whole cache line ending at `last` back to the NIC (every
    /// descriptor in it is CPU-owned at this point).
    unsafe fn rx_return_line(&mut self, last: usize) {
        let first = last + 1 - self.per_line;
        for j in first..=last {
            let d = self.rx.add(j);
            core::ptr::addr_of_mut!((*d).addr).write_volatile(self.rxbuf.add(j * BUF) as u64);
            core::ptr::addr_of_mut!((*d).opts2).write_volatile(0);
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        for j in first..=last {
            let d = self.rx.add(j);
            let eor = if j == RING - 1 { EOR } else { 0 };
            core::ptr::addr_of_mut!((*d).opts1).write_volatile(OWN | eor | BUF as u32);
        }
        clean(self.rx.add(first) as *const u8, self.per_line * DESC);
    }

    /// U-Boot `rtl_recv_common` with line-granular descriptor return.
    /// `Some(0)` = a descriptor was consumed but held no usable frame.
    pub fn recv_frame(&mut self, buf: &mut [u8]) -> Option<usize> {
        self.rx_next(Some(buf))
    }

    /// Standby port (2026-12-17): hand up to `max` received descriptors back
    /// to the NIC without copying, so its ring never sits full; returns how
    /// many it consumed.
    pub fn drain_rx(&mut self, max: usize) -> usize {
        let mut n = 0;
        while n < max && self.rx_next(None).is_some() {
            n += 1;
        }
        n
    }

    /// One RX descriptor: copied into `buf`, or dropped (counted in
    /// `rx_standby_dropped`) when `buf` is `None`.
    fn rx_next(&mut self, buf: Option<&mut [u8]>) -> Option<usize> {
        // Safety: as in send_frame.
        unsafe {
            let i = self.rx_i;
            let d = self.rx.add(i);
            inval(d as *const u8, DESC);
            let o1 = core::ptr::addr_of!((*d).opts1).read_volatile();
            if o1 & OWN != 0 {
                // U-Boot: ack IntrStatus except TxErr | RxErr | SYSErr
                // (32-bit on the 8125, r8169 rtl_ack_events).
                let sts = self.r32(INTR_STATUS_8125);
                let ack = sts & !(INT_TX_ERR | INT_RX_ERR | INT_SYS_ERR);
                if ack != 0 {
                    self.w32(INTR_STATUS_8125, ack);
                }
                return None;
            }
            self.st.rx_returned += 1;
            let b = self.rxbuf.add(i * BUF);
            let len = (o1 & RX_LEN_MASK) as usize;
            let good = o1 & RX_RES == 0 && o1 & (FS | LS) == FS | LS && (4..=BUF).contains(&len);
            let got = if good && buf.is_none() {
                // Standby port: the CPU never reads the buffer, so nothing
                // to invalidate (the NIC's write is not shadowed by a dirty
                // CPU line: the buffers are only ever invalidated).
                self.st.rx_frames += 1;
                self.st.rx_standby_dropped += 1;
                0
            } else if good && buf.as_ref().is_some_and(|b| len - 4 > b.len()) {
                // Longer than the stack's buffer (802.1Q-tagged 1518, baby
                // jumbo): dropped, never passed up truncated as a good frame.
                self.st.rx_oversize += 1;
                self.st.rx_errors += 1;
                0
            } else if let (true, Some(buf)) = (good, buf) {
                let n = len - 4;
                inval(b, len);
                core::ptr::copy_nonoverlapping(b, buf.as_mut_ptr(), n);
                self.st.rx_frames += 1;
                n
            } else {
                self.st.rx_errors += 1;
                0
            };
            self.rx_i = (i + 1) % RING;
            if (i + 1).is_multiple_of(self.per_line) {
                self.rx_return_line(i);
            }
            Some(got)
        }
    }

    pub fn poll_link(&mut self) -> bool {
        // Safety: MMIO read of this device.
        unsafe { self.r16(PHY_STATUS) & PHYS_LINK != 0 }
    }

    /// Link speed in Mb/s: PHYSR (OCP 0xA434, `rtlgen_decode_physr`) when
    /// readable, else the MAC's PHYstatus bits.
    pub fn speed_mbps(&self) -> u32 {
        // Safety: MMIO access of this device.
        unsafe {
            if let Some(p) = self.phy_ocp_r(PHY_OCP_PHYSR) {
                match p & 0x0630 {
                    0x0000 => return 10,
                    0x0010 => return 100,
                    0x0020 => return 1000,
                    0x0210 => return 2500,
                    0x0220 => return 5000,
                    0x0200 => return 10000,
                    _ => {}
                }
            }
            let s = self.r16(PHY_STATUS);
            if s & PHYS_2500F != 0 {
                2500
            } else if s & PHYS_1000F != 0 {
                1000
            } else if s & PHYS_100 != 0 {
                100
            } else if s & PHYS_10 != 0 {
                10
            } else {
                0
            }
        }
    }

    /// Snapshot for `net status`. Reads registers only (the PHY OCP read is
    /// a write of the address register; it does not change PHY state).
    pub fn diag(&self) -> Diag {
        // Safety: MMIO access of this device; ring indices are plain fields.
        unsafe {
            let phy_status = self.r16(PHY_STATUS);
            Diag {
                port: self.port,
                xid: self.xid,
                mac: self.mac,
                own_mac: self.own_mac,
                mac_src: self.mac_src,
                phy_init: self.phy_init,
                phy_state: self.phy_ocp_r(PHY_OCP_STATE).map(|v| v & 0x7),
                phy_status,
                link: phy_status & PHYS_LINK != 0,
                speed_mbps: if phy_status & PHYS_LINK != 0 {
                    self.speed_mbps()
                } else {
                    0
                },
                chip_cmd: self.r8(CHIP_CMD),
                rx_config: self.r32(RX_CONFIG),
                tx_config: self.r32(TX_CONFIG),
                misc: self.r32(MISC),
                intr_status: self.r32(INTR_STATUS_8125),
                tx_i: self.tx_i,
                rx_i: self.rx_i,
                tx_inflight: self.tx_inflight.is_some(),
                tx_stuck: self.tx_stuck_since.is_some(),
                counters: self.st,
                bmcr: self.mdio_r(MII_BMCR),
                bmsr: self.mdio_r(MII_BMSR),
                physr: self.phy_ocp_r(PHY_OCP_PHYSR),
                adv_2g5: self.phy_ocp_r(PHY_OCP_AN_10GBT_CTRL),
            }
        }
    }
}

/// Bring one port up. `idx` is the `pcie_rk3588::PORTS` index.
fn open(idx: usize) -> Result<Rtl8125Net, PortState> {
    let st = pcie_rk3588::probe_all()[idx];
    if !st.link {
        return Err(PortState::NoPcieLink);
    }
    if st.vendor != 0x10EC || st.device != 0x8125 {
        return Err(PortState::NotRtl8125);
    }
    // BAR2 = 64-bit MMIO (U-Boot rtl8169_eth_probe: region 2 for 0x8125).
    let base = pcie_rk3588::assign_bar(idx, 2).ok_or(PortState::BarFailed)?;
    let a = |n| dma_alloc(n).ok_or(PortState::AllocFailed);
    let mut n = Rtl8125Net {
        mac: [0; 6],
        own_mac: [0; 6],
        port: pcie_rk3588::PORTS[idx].what,
        mac_src: MacSource::Generated,
        xid: 0,
        phy_init: PhyInit::NotRun,
        idx,
        base,
        tx: a(RING * DESC)?.cast::<Desc>(),
        rx: a(RING * DESC)?.cast::<Desc>(),
        txbuf: a(RING * BUF)?,
        rxbuf: a(RING * BUF)?,
        tx_i: 0,
        rx_i: 0,
        tx_inflight: None,
        tx_stuck_since: None,
        per_line: descs_per_line(),
        st: Counters::default(),
    };
    // Safety: BAR assigned, memory decode and bus mastering on.
    unsafe {
        // r8169 rtl_init_one order: rtl_hw_initialize, rtl_hw_reset,
        // rtl_init_mac_address; then rtl_open: init_phy, rtl_hw_start.
        n.hw_init_8125();
        if !n.hw_reset() {
            return Err(PortState::ResetTimeout);
        }
        // r8169 rtl_init_one: xid = (TxConfig >> 20) & 0xfcf (8125B: 0x641).
        n.xid = ((n.r32(TX_CONFIG) >> 20) & 0xFCF) as u16;
        n.w32(INTR_MASK_8125, 0);
        n.w32(INTR_STATUS_8125, 0xFFFF_FFFF);
        n.init_mac();
        // U-Boot rtl8169_eth_probe: clear RxDv_Gated_En (left set by a
        // previous r8169 / by `hw_init_8125` above).
        n.w32(MISC, n.r32(MISC) & !RXDV_GATED_EN);
        n.init_phy();
        n.init_ring();
        n.hw_start();
    }
    Ok(n)
}

/// One link sample of `Rtl8125Ports::sample_link`: the pure rule and its
/// type live in `net_route` (host-tested with the stack's `LinkMonitor`).
pub use crate::kernel::net_route::LinkSample;
use crate::kernel::net_route::PortFailover;

/// `net status` view of both ports (2026-12-17).
#[derive(Clone, Copy)]
pub struct Status {
    /// [eth-left, eth-right]; `None` = that port did not start.
    pub ports: [Option<Diag>; 2],
    pub active: usize,
    pub failovers: u32,
    pub station_mac: [u8; 6],
}

impl Status {
    pub fn write_lines(&self, out: &mut dyn FnMut(&str)) {
        out(&alloc::format!(
            "net rtl8125 active: {} station_mac={} failovers={}",
            self.ports[self.active].map_or("none", |d| d.port),
            fmt_mac(self.station_mac),
            self.failovers
        ));
        for (i, d) in self.ports.iter().enumerate() {
            if let Some(d) = d {
                d.write_lines(
                    if i == self.active {
                        "active"
                    } else {
                        "standby"
                    },
                    out,
                );
            }
        }
    }
}

/// Both RTL8125B ports of the Orange Pi 5 Plus as ONE NIC for the stack
/// (2026-12-17, BOARD-UNVERIFIED). Replaces the 2026-12-16 probe, which
/// waited 3 s for a link, then HALTED the other port for good: a cable in
/// that port, or any link later than 3 s (2.5GBASE-T autonegotiation plus
/// training is typically 3-5 s; U-Boot `rtl_init` waits >= 11 s), was
/// never used.
///  * Both ports stay started; both carry the station MAC `mac` (the first
///    active port's own address, `rtl_rar_set` into the other), so either
///    port's AcceptMyPhys passes the unicast the stack is sent, and a
///    failover keeps the stack's MAC, peers' ARP entries and the DHCP client
///    id. Only the active port ever transmits, so a switch learns the
///    address on one port at a time even with both cables on one switch.
///  * The stack sends and receives on the ACTIVE port. The standby port's
///    RX ring is drained and dropped whenever the active one has nothing
///    (`Counters::rx_standby_dropped`).
///  * `poll_link` (once per second from `net::link_poll`): the active port
///    is kept while it has link; when it has been down and the other up for
///    `net_route::FAILOVER_SAMPLES` consecutive samples, the other becomes
///    active, and every one of those samples (the switching one included)
///    reports DOWN to the stack. No reset or restart: it has been running
///    all along.
pub struct Rtl8125Ports {
    pub mac: [u8; 6],
    /// [eth-left (pcie2x1l2, idx 2), eth-right (pcie2x1l1, idx 1)].
    ports: [Option<Rtl8125Net>; 2],
    active: usize,
    failover: PortFailover,
}

impl Rtl8125Ports {
    fn port_link(&mut self, i: usize) -> bool {
        self.ports[i].as_mut().is_some_and(Rtl8125Net::poll_link)
    }

    pub fn send_frame(&mut self, frame: &[u8]) -> bool {
        self.ports[self.active]
            .as_mut()
            .is_some_and(|p| p.send_frame(frame))
    }

    pub fn recv_frame(&mut self, buf: &mut [u8]) -> Option<usize> {
        let a = self.active;
        let got = self.ports[a].as_mut().and_then(|p| p.recv_frame(buf));
        if got.is_none() {
            if let Some(p) = self.ports[1 - a].as_mut() {
                p.drain_rx(RING);
            }
        }
        got
    }

    /// One link sample with the port failover (see the type docs and
    /// `net_route::PortFailover`: the switching sample reports DOWN).
    pub fn sample_link(&mut self) -> LinkSample {
        let up = [self.port_link(0), self.port_link(1)];
        let s = self.failover.step(up);
        self.active = self.failover.active();
        s
    }

    pub fn poll_link(&mut self) -> bool {
        self.sample_link().up
    }

    /// Name of the port the stack is on.
    pub fn active_port(&self) -> &'static str {
        self.ports[self.active].as_ref().map_or("none", |p| p.port)
    }

    pub fn status(&self) -> Status {
        Status {
            ports: [
                self.ports[0].as_ref().map(Rtl8125Net::diag),
                self.ports[1].as_ref().map(Rtl8125Net::diag),
            ],
            active: self.active,
            failovers: self.failover.failovers(),
            station_mac: self.mac,
        }
    }
}

/// Open both ports and return them as one NIC (`Rtl8125Ports`). Waits up to
/// 3 s for a link on either; the first port with one is active, else the
/// left one. Nothing is halted any more (2026-12-17): a later link on either
/// port is taken by the failover in `Rtl8125Ports::sample_link`.
/// `probe_report` / `net status` say what was found.
pub fn probe() -> Option<Rtl8125Ports> {
    let mut rep = ProbeReport {
        ports: [
            ("eth-left", PortState::NotProbed, false),
            ("eth-right", PortState::NotProbed, false),
        ],
        picked: None,
        why: "",
    };
    // [eth-left = PORTS idx 2, eth-right = PORTS idx 1].
    let mut ports = [
        open(2).map_err(|e| rep.ports[0].1 = e).ok(),
        open(1).map_err(|e| rep.ports[1].1 = e).ok(),
    ];
    for (i, p) in ports.iter().enumerate() {
        if p.is_some() {
            rep.ports[i].1 = PortState::Started;
        }
    }
    let link = |ports: &mut [Option<Rtl8125Net>; 2], i: usize| {
        ports[i].as_mut().is_some_and(Rtl8125Net::poll_link)
    };
    let f = crate::arch::aarch64::counter_frequency_hz();
    let t0 = crate::arch::aarch64::counter_value();
    let mut pick: Option<usize> = None; // 0 = left, 1 = right
    if ports.iter().any(Option::is_some) {
        while crate::arch::aarch64::counter_value().wrapping_sub(t0) < 3 * f {
            if link(&mut ports, 0) {
                pick = Some(0);
                break;
            }
            if link(&mut ports, 1) {
                pick = Some(1);
                break;
            }
            delay_us(1000);
        }
    }
    rep.ports[0].2 = link(&mut ports, 0);
    rep.ports[1].2 = link(&mut ports, 1);
    // The reason names the port that was actually taken: with no link the
    // fallback is the first STARTED port, which is eth-right when eth-left
    // did not open (review 2026-12-17: the text said "left" regardless).
    rep.why = match (pick, ports.iter().position(Option::is_some)) {
        (Some(_), _) => "link up",
        (None, Some(0)) => {
            "no link within 3 s: eth-left (first started port), the first port with link takes over"
        }
        (None, Some(_)) => {
            "no link within 3 s: eth-right (eth-left did not start), takes over when it links"
        }
        (None, None) => "no port started",
    };
    let pick = pick.or_else(|| ports.iter().position(Option::is_some));
    let Some(pick) = pick else {
        rep.why = "no port started";
        // Safety: single-threaded boot probe; read later by `probe_report`.
        unsafe { *core::ptr::addr_of_mut!(REPORT) = rep };
        return None;
    };
    let mac = ports[pick].as_ref().map_or([0; 6], |p| p.mac);
    if let Some(o) = ports[1 - pick].as_mut() {
        // Safety: started device, BAR mapped; `rtl_rar_set` is also what
        // r8169 runs on a live NIC (`rtl_set_mac_address`).
        unsafe { o.rar_set(mac) };
    }
    rep.picked = ports[pick].as_ref().map(|n| n.port);
    // Safety: single-threaded boot probe; read later by `probe_report`.
    unsafe { *core::ptr::addr_of_mut!(REPORT) = rep };
    Some(Rtl8125Ports {
        mac,
        ports,
        active: pick,
        failover: PortFailover::new(pick),
    })
}
