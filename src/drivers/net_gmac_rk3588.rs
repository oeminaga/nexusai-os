//! RK3588 GMAC (Synopsys DesignWare MAC 4.20a / "dwmac4") + RTL8211F PHY
//! driver — the onboard wired Ethernet of the Orange Pi 5B (GMAC1).
//!
//! Only enabled when the `net-gmac-rk3588` Cargo feature is set (pulled in by
//! `board-orangepi-5b`). Clocks, pinmux, GRF interface select and the PHY
//! reset pulse live in `cru_rk3588.rs` (`enable_gmac1`); this file owns the
//! DWMAC core: DMA rings, MDIO clause-22, PHY bring-up, and polled frame I/O.
//!
//! Board facts (.state/tmp/rk3588s-orangepi-5b.dts, decompiled 5B DTS):
//!   ethernet@fe1c0000: "rockchip,rk3588-gmac","snps,dwmac-4.20a",
//!   phy-mode = "rgmii-rxid" (PHY supplies the RX delay; the GRF supplies the
//!   TX delay, tx_delay = 0x42), MDIO PHY address = 1, PHY = RTL8211F,
//!   PHY reset = GPIO3_B2 (pin 10) ACTIVE LOW (20 ms assert / 100 ms release).
//!
//! Register sources (all offsets cited inline where used):
//!   - mainline drivers/net/ethernet/stmicro/stmmac/dwmac4.h        (MAC/MTL)
//!   - mainline drivers/net/ethernet/stmicro/stmmac/dwmac4_dma.h    (DMA)
//!   - mainline drivers/net/ethernet/stmicro/stmmac/dwmac4_descs.h  (descriptors)
//!   - mainline drivers/net/ethernet/stmicro/stmmac/stmmac_mdio.c   (MDIO enc.)
//!   - mainline drivers/net/phy/realtek.c (v6.12)                   (RTL8211F)
//!
//! Host-mountable: the pure bit-packing helpers below are crate-free; the
//! MMIO device (`GmacNet`) is behind `#[cfg(target_os = "none")]` (same
//! pattern as `rk806.rs`), so `tests/kernel_unit_tests.rs` covers the
//! descriptor/MDIO/address encoders without hardware.

/// Maximum Ethernet payload accepted by `net.rs` (mirrors
/// `net_virtio::ETH_MTU` — the two NIC backends are interchangeable).
pub const ETH_MTU: usize = 1514;

// ===========================================================================
// DWMAC4 register map (mainline dwmac4.h / dwmac4_dma.h, dwmac-4.20a)
// ===========================================================================

/// MAC Configuration (dwmac4.h `GMAC_CONFIG`).
const MAC_CONFIGURATION: usize = 0x000;
/// MAC Packet Filter (dwmac4.h `GMAC_PACKET_FILTER`).
const MAC_PACKET_FILTER: usize = 0x008;
/// MAC Receive Queue Control 0 (dwmac4.h `GMAC_RXQ_CTRL0`): two bits per
/// RX queue, 0 = queue DISABLED (frames dropped inside the MAC), 1 = AV,
/// 2 = DCB/generic.  stmmac enables every RX queue in
/// `stmmac_mac_enable_rx_queues` → `dwmac4_rx_queue_enable`
/// (`GMAC_RX_DCB_QUEUE_ENABLE(q)` = 2 << 2q for the default MTL_QUEUE_DCB);
/// this driver never did until 2026-11-20, which drops every received frame
/// (board: rx_frames=0 with the link up).
const MAC_RXQ_CTRL0: usize = 0x0A0;
const RXQ0_ENABLE_DCB: u32 = 0b10;
/// MAC Debug (dwmac4.h `GMAC_DEBUG`): TX/RX protocol-engine FSM status,
/// shown raw in `gmac diag`.
const MAC_DEBUG: usize = 0x114;
/// MMC statistics block (stmmac mmc.h `MMC_GMAC4_OFFSET` = 0x700; counter
/// offsets from mmc_core.c).  Counted at the MAC, BEFORE the MTL queues, so
/// they separate "nothing on the wire" from "dropped inside".
const MMC_TX_FRAMECOUNT_GB: usize = 0x700 + 0x18;
const MMC_TX_UNDERFLOW_ERROR: usize = 0x700 + 0x48;
const MMC_TX_CARRIER_ERROR: usize = 0x700 + 0x60;
const MMC_RX_FRAMECOUNT_GB: usize = 0x700 + 0x80;
const MMC_RX_CRC_ERROR: usize = 0x700 + 0x94;
const MMC_RX_RUNT_ERROR: usize = 0x700 + 0x9C;
/// MTL queue debug (dwmac4.h `MTL_CHAN_TX_DEBUG`/`_RX_DEBUG`, channel 0):
/// TX bit 4 TXQSTS = queue not empty, [18:16] PTXQ packets queued; RX
/// [5:4] RXQSTS fill level, [29:16] PRXQ packets queued.
const MTL_TXQ0_DEBUG: usize = 0xD08;
const MTL_RXQ0_DEBUG: usize = 0xD38;
/// MAC Interrupt Enable (dwmac4.h `GMAC_INT_EN`) — kept 0 (polled driver).
const MAC_INTERRUPT_ENABLE: usize = 0x0B4;
/// MAC HW Feature 0/1 (dwmac4.h `GMAC_HW_FEATURE0/1`) — probe sanity + FIFO
/// size decode (dwmac4_dma.c `dwmac4_get_hw_feature`).
const MAC_HW_FEATURE0: usize = 0x11C;
const MAC_HW_FEATURE1: usize = 0x120;
/// MDIO clause-22 address/data (dwmac4.h `GMAC_MDIO_ADDR`/`GMAC_MDIO_DATA`;
/// field layout from dwmac4_core.c `mac->mii.addr_mask = GENMASK(25,21)`,
/// `reg_mask = GENMASK(20,16)`, `clk_csr_mask = GENMASK(11,8)` and
/// stmmac_mdio.c `MII_ADDR_GBUSY`/`MII_GMAC4_*`).
const MAC_MDIO_ADDRESS: usize = 0x200;
const MAC_MDIO_DATA: usize = 0x204;
/// MAC Address 0 high/low (dwmac4.h `GMAC_ADDR_HIGH(0)`/`GMAC_ADDR_LOW(0)`).
const MAC_ADDRESS0_HIGH: usize = 0x300;
const MAC_ADDRESS0_LOW: usize = 0x304;

/// MTL TxQ0/RxQ0 Operation Mode (dwmac4.h `MTL_CHAN_TX_OP_MODE`/`_RX_OP_MODE`
/// for channel 0: base 0xD00, rx at +0x30).
const MTL_TXQ0_OPERATION_MODE: usize = 0xD00;
const MTL_RXQ0_OPERATION_MODE: usize = 0xD30;

/// DMA Bus Mode — SWR soft-reset bit 0 (dwmac4_dma.h `DMA_BUS_MODE`,
/// dwmac4_lib.c `dwmac4_dma_reset`).
const DMA_MODE: usize = 0x1000;
/// DMA System Bus Mode — MB bit 14, AAL bit 12, BLEN bits [7:1]
/// (dwmac4_dma.h `DMA_SYS_BUS_MODE`, stmmac.h `DMA_AXI_BLEN_*`).
const DMA_SYS_BUS_MODE: usize = 0x1004;
/// AXI outstanding-request limits live IN DMA_SYS_BUS_MODE on dwmac4
/// (dwmac4_dma.c `dwmac4_dma_axi`: WR_OSR_LMT [27:24], RD_OSR_LMT [19:16]);
/// values from the 5B DTS `snps,axi-config` (wr_osr_lmt=4, rd_osr_lmt=8).
/// Until 2026-11-20 they went to 0x1028, dwmac1000's `DMA_AXI_BUS_MODE`,
/// which does not exist on this core.
const DMA_AXI_WR_OSR_LMT: u32 = 4 << 24;
const DMA_AXI_RD_OSR_LMT: u32 = 8 << 16;

/// DMA channel 0 registers (dwmac4_dma.h: `DMA_CHAN_BASE_ADDR` = 0x1100,
/// channel stride 0x80 — we use channel 0 only).
const DMA_CH0_CONTROL: usize = 0x1100;
const DMA_CH0_TX_CONTROL: usize = 0x1104;
const DMA_CH0_RX_CONTROL: usize = 0x1108;
const DMA_CH0_TXDESC_LIST_ADDRESS_HI: usize = 0x1110;
const DMA_CH0_TXDESC_LIST_ADDRESS: usize = 0x1114;
const DMA_CH0_RXDESC_LIST_ADDRESS_HI: usize = 0x1118;
const DMA_CH0_RXDESC_LIST_ADDRESS: usize = 0x111C;
/// Tail pointers (dwmac4_dma.h `DMA_CHAN_TX_END_ADDR`/`_RX_END_ADDR`) —
/// writing kicks the DMA engine.
const DMA_CH0_TXDESC_TAIL_POINTER: usize = 0x1120;
const DMA_CH0_RXDESC_TAIL_POINTER: usize = 0x1128;
/// Ring lengths, value = entries - 1 (dwmac4_dma.h `DMA_CHAN_*_RING_LEN`).
const DMA_CH0_TXDESC_RING_LENGTH: usize = 0x112C;
const DMA_CH0_RXDESC_RING_LENGTH: usize = 0x1130;
/// Per-channel interrupt enable (dwmac4_dma.h `DMA_CHAN_INTR_ENA`) — kept 0.
const DMA_CH0_INTERRUPT_ENABLE: usize = 0x1134;
/// Channel status (dwmac4_dma.h `DMA_CHAN_STATUS`) — diagnostics only.
const DMA_CH0_STATUS: usize = 0x1160;

// ===========================================================================
// Bit constants (dwmac4.h / dwmac4_dma.h / dwmac4_descs.h)
// ===========================================================================

// MAC_CONFIGURATION
const GMAC_CONFIG_TE: u32 = 1 << 1;
const GMAC_CONFIG_RE: u32 = 1 << 0;
const GMAC_CONFIG_DCRS: u32 = 1 << 9;
const GMAC_CONFIG_LM: u32 = 1 << 12; // MAC internal loopback (dwmac4.h)
const GMAC_CONFIG_DM: u32 = 1 << 13; // full duplex
const GMAC_CONFIG_FES: u32 = 1 << 14; // 100 Mbps (with PS)
const GMAC_CONFIG_PS: u32 = 1 << 15; // port select: 1 = MII 10/100, 0 = GMII 1000
const GMAC_CONFIG_JE: u32 = 1 << 16;
const GMAC_CONFIG_JD: u32 = 1 << 17;
const GMAC_CONFIG_BE: u32 = 1 << 18;
/// dwmac4.h `GMAC_CORE_INIT` minus PS (PS/FES are speed-dependent and applied
/// separately after the PHY link readback).
const GMAC_CORE_INIT_BASE: u32 = GMAC_CONFIG_JD | GMAC_CONFIG_BE | GMAC_CONFIG_DCRS;

// MAC_PACKET_FILTER (dwmac4.h `GMAC_PACKET_FILTER_*`; mainline
// drivers/net/ethernet/stmicro/stmmac/dwmac4.h, dwmac4_core.c
// dwmac4_set_filter).  board-verify.
//
// 2026-09-29 (SVC / networking-16): the driver ran in RA (receive-all) mode,
// so every unicast frame on a busy VLAN landed in a polled 64-slot ring that
// is only drained 20×/s.  Normal operation now mirrors mainline for an
// interface with no multicast list: HPF with HUC/HMC clear = perfect filter
// on MAC_Address0 (programmed in probe step 6) + broadcast (DBF clear), so
// ARP and DHCP still arrive.  `gmac filter promisc` restores RA at runtime.
const GMAC_PACKET_FILTER_HPF: u32 = 1 << 10;
const GMAC_PACKET_FILTER_RA: u32 = 1 << 31;

/// MAC_PACKET_FILTER value: `false` = perfect(MAC0)+broadcast, `true` = RA.
pub const fn packet_filter_value(promiscuous: bool) -> u32 {
    if promiscuous {
        GMAC_PACKET_FILTER_RA
    } else {
        GMAC_PACKET_FILTER_HPF
    }
}

// DMA
const DMA_BUS_MODE_SWR: u32 = 1 << 0; // DMA_MODE software reset
const DMA_SYS_BUS_MB: u32 = 1 << 14; // mixed burst (DTS: snps,mixed-burst)
const DMA_AXI_BLEN_4_8_16: u32 = (1 << 1) | (1 << 2) | (1 << 3); // DTS snps,blen
const DMA_CONTROL_ST: u32 = 1 << 0; // start TX DMA
const DMA_CONTROL_SR: u32 = 1 << 0; // start RX DMA
const DMA_CONTROL_OSP: u32 = 1 << 4; // operate on second packet (TX perf)

// MTL (dwmac4.h)
const MTL_OP_MODE_TSF: u32 = 1 << 1; // TX store-and-forward
const MTL_OP_MODE_TXQEN: u32 = 0b10 << 2; // Tx queue enable (enabled)
const MTL_OP_MODE_RSF: u32 = 1 << 5; // RX store-and-forward

// Descriptors (dwmac4_descs.h) — normal read/write-back format, 16 bytes.
const TDES3_OWN: u32 = 1 << 31;
const TDES3_FD: u32 = 1 << 29; // first descriptor of frame
const TDES3_LD: u32 = 1 << 28; // last descriptor of frame
const TDES2_IOC: u32 = 1 << 31; // interrupt on completion (harmless when masked)
const RDES3_OWN: u32 = 1 << 31;
const RDES3_IOC: u32 = 1 << 30;
const RDES3_BUF1V: u32 = 1 << 24; // buffer 1 address valid
const RDES3_FD: u32 = 1 << 29;
const RDES3_LD: u32 = 1 << 28;
const RDES3_ES: u32 = 1 << 15; // error summary
const RDES3_PL_MASK: u32 = 0x7FFF; // packet length [14:0] (incl. CRC, ACS=0)

/// Ring depths. TX 64 matches the net_m2_pcie_gbe ring shape.
pub const TX_RING_SIZE: usize = 64;
/// 256 (was 64, 2026-09-29): 12.8 ms of line-rate 64-byte frames at
/// 100 Mb/s between 20 Hz polls instead of 3.2 ms; stmmac's
/// DMA_DEFAULT_RX_SIZE is 512. RX_BUFS grows 128 → 512 KiB of BSS.
/// board-verify.
pub const RX_RING_SIZE: usize = 256;
/// Per-slot buffer; comfortably holds ETH_MTU + headroom, 64-byte aligned so
/// cache maintenance never straddles two buffers.
pub const RX_BUF_SIZE: usize = 2048;
pub const TX_BUF_SIZE: usize = 2048;

/// MDIO CR field for a 125 MHz CSR clock: STMMAC_CSR_100_150M = 0x1 →
/// MDC = clk_csr/62 ≈ 2.02 MHz (stmmac.h `STMMAC_CSR_*` table selected by
/// stmmac_mdio.c `stmmac_clk_csr_set`). GMAC1's CSR clock is clk_gmac_125m.
const MDIO_CR_125MHZ: u32 = 1;

/// On-board PHY address (5B DTS: ethernet-phy@1, `reg = <1>`).
const PHY_ADDR: u32 = 1;
/// RTL8211F PHY identifier (mainline realtek.c `PHY_ID_MATCH_EXACT`).
const RTL8211F_PHY_ID: u32 = 0x001C_C916;
/// Motorcomm YT8531 PHY identifier (mainline motorcomm.c `PHY_ID_YT8531`,
/// `PHY_ID_MATCH_EXACT`).  Board 2026-11-20: a 5B answered MDIO with
/// 0x4f51e91b — this revision carries a YT8531, not the RTL8211F the decompiled
/// DTS comment assumed (the DTS PHY node is the generic
/// "ethernet-phy-ieee802.3-c22", so it never named the part).  Treating it as
/// RTL8211F read link-down from a meaningless register, so the MAC stayed
/// clocked for 1000 Mb/s on a 100 Mb/s link: 13 TX submits, 0 frames seen
/// by the peer.
const YT8531_PHY_ID: u32 = 0x4F51_E91B;

// YT8531 registers (mainline drivers/net/phy/motorcomm.c).  Extended
// registers are reached through an address/data pair (`ytphy_read_ext`:
// write the ext address to 0x1E, then read/write 0x1F).  NOTE 0x1F is
// RTL8211F's page-select register — a "page select" write on a YT8531 lands
// in whatever extended register 0x1E points at, so the RTL paged helpers
// must never run against this PHY.
const YTPHY_EXT_ADDR: u32 = 0x1E;
const YTPHY_EXT_DATA: u32 = 0x1F;
/// PHY-specific status (`YTPHY_SPECIFIC_STATUS_REG`): bits [15:14] speed
/// (0 = 10M, 1 = 100M, 2 = 1000M), bit 13 duplex, bit 11 speed/duplex
/// resolved, bit 10 link (real time), bit 9 = 2.5G extension.
const YTPHY_SPECIFIC_STATUS: u32 = 0x11;
/// `YT8521_CHIP_CONFIG_REG`, bit 8 `YT8521_CCR_RXC_DLY_EN` (fixed ~1.9 ns
/// RXC delay).
const YT8521_CHIP_CONFIG: u16 = 0xA001;
const YT8521_CCR_RXC_DLY_EN: u16 = 1 << 8;
/// `YT8521_RGMII_CONFIG1_REG`: RX delay [13:10], GE TX delay [3:0] (150 ps
/// steps; FE TX delay [7:4] is never written by Linux and not here either).
const YT8521_RGMII_CONFIG1: u16 = 0xA003;
const YT8521_RC1R_RX_DELAY_MASK: u16 = 0xF << 10;
const YT8521_RC1R_GE_TX_DELAY_MASK: u16 = 0xF;
/// `YT8521_RC1R_RGMII_1_950_NS` — the Linux default when the DTS has no
/// `rx-internal-delay-ps` (the 5B DTS has none).
const YT8521_RC1R_RGMII_1_950_NS: u16 = 13;

// RTL8211F registers (mainline drivers/net/phy/realtek.c, v6.12).
const MII_BMCR: u32 = 0x00;
const MII_BMSR: u32 = 0x01;
const MII_PHYSID1: u32 = 0x02;
const MII_PHYSID2: u32 = 0x03;
const MII_ANAR: u32 = 0x04;
const MII_GBCR: u32 = 0x09; // 1000BASE-T control
const MII_ANLPAR: u32 = 0x05; // link partner ability
const MII_GBSR: u32 = 0x0A; // 1000BASE-T status (partner abilities)
const RTL821X_PAGE_SELECT: u32 = 0x1F; // page select register (all pages regs 0-31)
const BMCR_RESET: u16 = 1 << 15;
const BMCR_ANENABLE: u16 = 1 << 12;
const BMCR_ANRESTART: u16 = 1 << 9;
const BMCR_LOOPBACK: u16 = 1 << 14;
const BMCR_SPEED100: u16 = 1 << 13;
const BMCR_SPEED1000: u16 = 1 << 6;
const BMCR_FULLDPLX: u16 = 1 << 8;
const BMSR_LSTATUS: u16 = 1 << 2;
const ANAR_BASE: u16 = 0x01E1; // selector 1 + 10HD/10FD/100HD/100FD
const GBCR_1000_FD_HD: u16 = 0x0300; // advertise 1000FD + 1000HD
/// RGMII internal delays: page 0xD08, reg 0x11 bit 8 = TX delay,
/// reg 0x15 bit 3 = RX delay (realtek.c `rtl8211f_config_init`). For
/// phy-mode = "rgmii-rxid" the PHY provides the RX delay only; the MAC-side
/// TX delay comes from the GRF delayline (tx_delay = 0x42, see cru_rk3588).
const RTL8211F_PAGE_DELAY: u16 = 0x0D08;
const RTL8211F_TXDELAY_REG: u32 = 0x11;
const RTL8211F_TXDELAY_BIT: u16 = 1 << 8;
const RTL8211F_RXDELAY_REG: u32 = 0x15;
const RTL8211F_RXDELAY_BIT: u16 = 1 << 3;
/// PHY-specific status: page 0xA43 reg 0x1A — bit 2 link, bit 3 duplex,
/// bits [5:4] speed (00 = 10M, 01 = 100M, 10 = 1000M) per the RTL8211F
/// datasheet (the same register U-Boot/vendor code reads for link state).
const RTL8211F_PAGE_STATUS: u16 = 0x0A43;
const RTL8211F_PHYSR: u32 = 0x1A;

// ===========================================================================
// Pure helpers — no MMIO, no crate imports; host-tested in
// tests/kernel_unit_tests.rs.
// ===========================================================================

/// Encode a MAC_MDIO_Address value for a clause-22 transaction
/// (stmmac_mdio.c `stmmac_mdio_format_addr` + GMAC4 command encoding
/// `MII_GMAC4_WRITE = 1 << 2`, `MII_GMAC4_READ = 3 << 2`, busy = bit 0,
/// CR field bits [11:8], reg bits [20:16], PHY bits [25:21]).
pub const fn mdio_addr_c22(phy: u32, reg: u32, write: bool) -> u32 {
    let goc = if write { 1u32 << 2 } else { 3u32 << 2 };
    1 // GMII busy — the controller clears it when the transfer completes
        | goc
        | (MDIO_CR_125MHZ << 8)
        | ((reg & 0x1F) << 16)
        | ((phy & 0x1F) << 21)
}

/// Split a MAC address into the MAC_Address0_High/Low register pair
/// (dwmac4_lib.c `stmmac_dwmac4_set_mac_addr`: high = addr[5]<<8 | addr[4],
/// low = addr[3..0] little-endian). The Address-Enable bit (bit 31 of HIGH)
/// is set — on register 0 that bit is read-only-always-enabled, so setting
/// it is harmless for index 0.
pub const fn mac_addr_to_regs(mac: [u8; 6]) -> (u32, u32) {
    let high = ((mac[5] as u32) << 8) | mac[4] as u32 | (1 << 31);
    let low =
        ((mac[3] as u32) << 24) | ((mac[2] as u32) << 16) | ((mac[1] as u32) << 8) | mac[0] as u32;
    (high, low)
}

/// Inverse of `mac_addr_to_regs` (ignores the AE bit).
pub const fn mac_addr_from_regs(high: u32, low: u32) -> [u8; 6] {
    [
        (low & 0xFF) as u8,
        ((low >> 8) & 0xFF) as u8,
        ((low >> 16) & 0xFF) as u8,
        ((low >> 24) & 0xFF) as u8,
        (high & 0xFF) as u8,
        ((high >> 8) & 0xFF) as u8,
    ]
}

/// A MAC read back from the hardware is usable when it is neither all-zero
/// nor all-ones, and is a unicast address (I/G bit clear).
pub const fn mac_addr_usable(mac: [u8; 6]) -> bool {
    let mut all_zero = true;
    let mut all_ones = true;
    let mut i = 0;
    while i < 6 {
        if mac[i] != 0 {
            all_zero = false;
        }
        if mac[i] != 0xFF {
            all_ones = false;
        }
        i += 1;
    }
    !all_zero && !all_ones && (mac[0] & 1) == 0
}

/// Where the programmed GMAC1 address came from.  KEYS-13 (2026-09-29 gap
/// review [platform-boot-time-power-16], [networking-v03]): every Orange Pi
/// 5B used the same locally-administered FALLBACK_MAC, so two boards on one
/// hospital VLAN flapped the switch CAM table and DHCP handed both the same
/// lease (client-id = MAC).
#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum MacSource {
    Unknown = 0,
    /// Operator-assigned NEXUSAI_GMAC_MAC (build env, validated by build.rs).
    Override = 1,
    /// Already programmed in MAC_Address0 (e.g. left by U-Boot).
    Hardware = 2,
    /// HKDF("nexusai-gmac1-mac-v1") of the provisioned FS root seed.
    SeedDerived = 3,
    /// Seedless dev build only: the historic shared LAA.
    SharedFallback = 4,
}

impl MacSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Override => "override",
            Self::Hardware => "hardware",
            Self::SeedDerived => "seed-derived",
            Self::SharedFallback => "shared-fallback",
        }
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Override,
            2 => Self::Hardware,
            3 => Self::SeedDerived,
            4 => Self::SharedFallback,
            _ => Self::Unknown,
        }
    }
}

/// KDF output → unicast (I/G bit 0 clear), locally administered (U/L bit 1
/// set) address, IEEE 802-2014 §8.2.
pub const fn laa_from_digest(d: [u8; 6]) -> [u8; 6] {
    [(d[0] & 0xFC) | 0x02, d[1], d[2], d[3], d[4], d[5]]
}

/// Parse "aa:bb:cc:dd:ee:ff" (either case); unicast, non-zero only.
pub fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let mut out = [0u8; 6];
    let mut parts = s.split(':');
    for byte in out.iter_mut() {
        let part = parts.next()?;
        if part.len() != 2 {
            return None;
        }
        *byte = u8::from_str_radix(part, 16).ok()?;
    }
    if parts.next().is_some() || !mac_addr_usable(out) {
        return None;
    }
    Some(out)
}

/// Precedence: operator override > address already in the core >
/// seed-derived LAA > shared fallback (seedless dev builds only).
pub const fn select_mac(
    override_mac: Option<[u8; 6]>,
    hardware: [u8; 6],
    seed_derived: Option<[u8; 6]>,
    fallback: [u8; 6],
) -> ([u8; 6], MacSource) {
    if let Some(mac) = override_mac {
        if mac_addr_usable(mac) {
            return (mac, MacSource::Override);
        }
    }
    if mac_addr_usable(hardware) {
        return (hardware, MacSource::Hardware);
    }
    if let Some(mac) = seed_derived {
        return (mac, MacSource::SeedDerived);
    }
    (fallback, MacSource::SharedFallback)
}

/// Mirror of `kernel::memory::DMA_FLOOR_PA`. This file is `#[path]`-included
/// by the host test crates, where `crate::kernel::memory` does not resolve,
/// so the shared guard cannot be referenced from the descriptor encoders
/// below (which are `const fn`s exercised on the host). Keep the value in
/// sync. The encoders assert against it: a descriptor buffer PA below the
/// floor DMAs into the TF-A BL31 carve-out (board 2026-10-09), and one above
/// u32::MAX would truncate into it via the low-word write.
const DMA_FLOOR_PA: u64 = 0x20_0000;

/// Build the four 32-bit words of a normal TX descriptor (read format),
/// single-descriptor frame: TDES0/1 = buffer address, TDES2 = length + IOC,
/// TDES3 = OWN | FD | LD | packet length (dwmac4_descs.h).
pub const fn tx_desc_encode(buf_addr: u64, len: u32) -> [u32; 4] {
    assert!(
        buf_addr >= DMA_FLOOR_PA && buf_addr <= u32::MAX as u64,
        "gmac: TX descriptor buffer PA outside [DMA_FLOOR_PA, 4GiB): would corrupt the BL31 carve-out"
    );
    [
        buf_addr as u32,
        (buf_addr >> 32) as u32,
        (len & 0x3FFF) | TDES2_IOC,
        TDES3_OWN | TDES3_FD | TDES3_LD | (len & 0x7FFF),
    ]
}

/// Does the hardware still own this TX descriptor?
pub const fn tx_desc_owned(tdes3: u32) -> bool {
    tdes3 & TDES3_OWN != 0
}

/// Build the four words of a normal RX descriptor (read format) handing
/// `buf_addr` to the hardware: RDES3 = OWN | IOC | BUF1V (dwmac4_descs.h;
/// dwmac4_rd_init_rx_desc also clears RDES1/2 when no RSS/hash — we keep
/// them zeroed).
pub const fn rx_desc_encode(buf_addr: u64) -> [u32; 4] {
    assert!(
        buf_addr >= DMA_FLOOR_PA && buf_addr <= u32::MAX as u64,
        "gmac: RX descriptor buffer PA outside [DMA_FLOOR_PA, 4GiB): would corrupt the BL31 carve-out"
    );
    [
        buf_addr as u32,
        (buf_addr >> 32) as u32,
        0,
        RDES3_OWN | RDES3_IOC | RDES3_BUF1V,
    ]
}

/// Parsed view of a write-back RX descriptor (RDES3, dwmac4_descs.h).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct RxDescInfo {
    /// Hardware still owns the descriptor (no frame received).
    pub owned: bool,
    /// First descriptor of a frame.
    pub first: bool,
    /// Last descriptor of a frame.
    pub last: bool,
    /// Error summary bit (CRC/overflow/dribble/…).
    pub error: bool,
    /// Packet length field [14:0] — includes the 4-byte FCS because we run
    /// with GMAC_CONFIG_ACS = 0 (no automatic CRC strip).
    pub len: u32,
}

/// Decode a write-back RDES3 word.
pub const fn rx_desc_parse(rdes3: u32) -> RxDescInfo {
    RxDescInfo {
        owned: rdes3 & RDES3_OWN != 0,
        first: rdes3 & RDES3_FD != 0,
        last: rdes3 & RDES3_LD != 0,
        error: rdes3 & RDES3_ES != 0,
        len: rdes3 & RDES3_PL_MASK,
    }
}

/// Clamp a GRF delayline value to the 8-bit field the RK3588 exposes
/// (dwmac-rk.c `RK3588_GMAC_CLK_{TX,RX}_DL_CFG` = HIWORD_UPDATE(val, 0xFF, …)).
pub const fn clamp_delay(val: u32) -> u32 {
    if val > 0xFF {
        0xFF
    } else {
        val
    }
}

/// RGMII clock-divider encoding for the PHP_GRF clock register (dwmac-rk.c
/// `rk_gmac_rgmii_clk_div`: 1000M → DIV1 = 0, 100M → DIV5 = 3, 10M →
/// DIV50 = 2). `None` for unsupported speeds.
pub const fn rgmii_clk_div(speed_mbps: u32) -> Option<u32> {
    match speed_mbps {
        1000 => Some(0),
        100 => Some(3),
        10 => Some(2),
        _ => None,
    }
}

/// MAC_Configuration speed bits for a negotiated link speed
/// (dwmac4_core.c `mac->link.speed10 = PS`, `speed100 = FES|PS`,
/// `speed1000 = 0`). `None` for unsupported speeds.
pub const fn mac_config_speed_bits(speed_mbps: u32) -> Option<u32> {
    match speed_mbps {
        1000 => Some(0),
        100 => Some(GMAC_CONFIG_FES | GMAC_CONFIG_PS),
        10 => Some(GMAC_CONFIG_PS),
        _ => None,
    }
}

/// HIWORD-masked GRF write value: upper 16 bits are the per-bit write-enable
/// (Rockchip convention used throughout cru_rk3588.rs).
pub const fn hiword(mask: u32, val: u32) -> u32 {
    (mask << 16) | (val & mask)
}

/// Link state decoded from the RTL8211F PHY-specific status register
/// (page 0xA43, reg 0x1A).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct LinkInfo {
    pub up: bool,
    pub speed_mbps: u32,
    pub full_duplex: bool,
}

/// Decode RTL8211F PHYSR (page 0xA43 reg 0x1A): bit 2 = link up,
/// bit 3 = full duplex, bits [5:4] = speed (00 = 10M, 01 = 100M, 10 = 1000M).
pub const fn rtl8211f_decode_physr(v: u16) -> LinkInfo {
    let up = v & (1 << 2) != 0;
    let full_duplex = v & (1 << 3) != 0;
    let speed_mbps = match (v >> 4) & 0b11 {
        0b10 => 1000,
        0b01 => 100,
        _ => 10,
    };
    LinkInfo {
        up,
        speed_mbps,
        full_duplex,
    }
}

/// Which PHY answered on MDIO — selects the status register and init
/// sequence.  `Generic` gets clause-22 registers only (BMSR link bit, no
/// speed), never vendor paged/extended writes.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum PhyKind {
    Rtl8211f,
    Yt8531,
    Generic,
}

pub const fn phy_kind(phy_id: u32) -> PhyKind {
    match phy_id {
        RTL8211F_PHY_ID => PhyKind::Rtl8211f,
        YT8531_PHY_ID => PhyKind::Yt8531,
        _ => PhyKind::Generic,
    }
}

/// Decode the YT8531 PHY-specific status register (0x11, motorcomm.c
/// `yt8521_adjust_status`).  Speed is reported only once bit 11 says
/// speed/duplex are resolved; an unresolved or non-10/100/1000 sample has
/// speed 0, which `link_needs_reprogram` ignores (the MAC keeps its mode
/// until a resolved sample arrives).
pub const fn yt8531_decode_ssr(v: u16) -> LinkInfo {
    let up = v & (1 << 10) != 0;
    let resolved = v & (1 << 11) != 0;
    let full_duplex = v & (1 << 13) != 0;
    let speed_mbps = if !resolved || v & (1 << 9) != 0 {
        0
    } else {
        match (v >> 14) & 0b11 {
            0 => 10,
            1 => 100,
            2 => 1000,
            _ => 0,
        }
    };
    LinkInfo {
        up,
        speed_mbps,
        full_duplex,
    }
}

/// YT8531 RGMII_CONFIG1 value for phy-mode "rgmii-rxid" with no DTS delay
/// properties, exactly as motorcomm.c `ytphy_rgmii_clk_delay_config` writes
/// it: RX delay = 1.950 ns code, GE TX delay = 0 (the GRF supplies the TX
/// delay, tx_delay = 0x42), every other bit preserved.  Linux clears
/// CHIP_CONFIG RXC_DLY_EN in the same mode (the 1.95 ns code replaces the
/// fixed 1.9 ns delay rather than adding to it).
pub const fn yt8531_rgmii_rxid_config1(cur: u16) -> u16 {
    (cur & !(YT8521_RC1R_RX_DELAY_MASK | YT8521_RC1R_GE_TX_DELAY_MASK))
        | (YT8521_RC1R_RGMII_1_950_NS << 10)
}

/// Divider plan for one GMAC reference clock: parent (`cpll` = CPLL, else
/// GPLL), integer divider, resulting rate and its error vs the target.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct ClkChoice {
    pub cpll: bool,
    pub div: u32,
    pub hz: u64,
    pub err_ppm: u64,
}

/// Plan for CLK_GMAC_125M + CLK_GMAC_50M from the live PLL rates.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct ClkPlan {
    pub clk125: ClkChoice,
    pub clk50: ClkChoice,
    /// No running parent yields 125 MHz within `RGMII_CLK_TOL_PPM`: CPLL must
    /// be brought up to 1500 MHz first (the plan already assumes it).
    pub need_cpll_1500: bool,
}

/// RGMII TXC tolerance.  The 1000BASE-T reference is ±100 ppm (IEEE 802.3
/// 40.6.1.2.1); integer CRU dividers either hit a rate exactly or miss by
/// percent, so this only separates "exact" from "wrong parent".
pub const RGMII_CLK_TOL_PPM: u64 = 100;
const CPLL_TF_A_HZ: u64 = 1_500_000_000;

/// Best integer divider (1..=128, the CLKSEL 7-bit field) of `parent_hz`
/// toward `target_hz`.  `None` for a dead parent.
pub const fn clk_divider(parent_hz: u64, target_hz: u64, cpll: bool) -> Option<ClkChoice> {
    if parent_hz == 0 || target_hz == 0 {
        return None;
    }
    let mut div = (parent_hz + target_hz / 2) / target_hz;
    if div == 0 {
        div = 1;
    }
    if div > 128 {
        div = 128;
    }
    let hz = parent_hz / div;
    let diff = if hz > target_hz {
        hz - target_hz
    } else {
        target_hz - hz
    };
    Some(ClkChoice {
        cpll,
        div: div as u32,
        hz,
        err_ppm: diff * 1_000_000 / target_hz,
    })
}

const fn pick(cpll_hz: u64, gpll_hz: u64, target: u64) -> Option<ClkChoice> {
    // CPLL first (the 5B/TF-A arrangement), then GPLL; first within
    // tolerance wins.
    if let Some(c) = clk_divider(cpll_hz, target, true) {
        if c.err_ppm <= RGMII_CLK_TOL_PPM {
            return Some(c);
        }
    }
    if let Some(g) = clk_divider(gpll_hz, target, false) {
        if g.err_ppm <= RGMII_CLK_TOL_PPM {
            return Some(g);
        }
    }
    None
}

/// Plan the GMAC reference clocks from the LIVE CPLL/GPLL rates (0 = PLL
/// not running).  Board 2026-11-20 motivation: `enable_gmac1` hard-coded
/// CPLL/12 assuming TF-A's 1500 MHz CPLL, but the skeleton boot path is
/// known to leave GPLL at the BootROM's 297 MHz (2026-07-02), so the CPLL
/// assumption is unverified; a wrong 125 MHz kills RGMII TX/RX in both
/// directions while MDIO (a slow divided clock) still works — matching the
/// board's symptom.  When neither running PLL divides to 125 MHz, the plan
/// asks for CPLL = 1500 MHz (CPLL/12 = 125, CPLL/30 = 50).
pub const fn gmac_clk_plan(cpll_hz: u64, gpll_hz: u64) -> ClkPlan {
    let c125 = pick(cpll_hz, gpll_hz, 125_000_000);
    let c50 = pick(cpll_hz, gpll_hz, 50_000_000);
    match (c125, c50) {
        (Some(clk125), Some(clk50)) => ClkPlan {
            clk125,
            clk50,
            need_cpll_1500: false,
        },
        _ => {
            let (Some(clk125), Some(clk50)) = (
                clk_divider(CPLL_TF_A_HZ, 125_000_000, true),
                clk_divider(CPLL_TF_A_HZ, 50_000_000, true),
            ) else {
                unreachable!()
            };
            ClkPlan {
                clk125,
                clk50,
                need_cpll_1500: true,
            }
        }
    }
}

/// Loopback self-test frame: dst = src = our MAC, a local-experimental
/// EtherType, a tag and a sequence-dependent pattern.  64 bytes, so the MAC
/// never pads it and the received copy (FCS stripped) compares byte for byte.
pub const SELFTEST_ETHERTYPE: u16 = 0x88B5; // IEEE 802 local experimental 1
pub const SELFTEST_FRAME_LEN: usize = 64;

pub fn selftest_frame(mac: [u8; 6], seq: u8) -> [u8; SELFTEST_FRAME_LEN] {
    let mut f = [0u8; SELFTEST_FRAME_LEN];
    f[..6].copy_from_slice(&mac);
    f[6..12].copy_from_slice(&mac);
    f[12..14].copy_from_slice(&SELFTEST_ETHERTYPE.to_be_bytes());
    f[14..20].copy_from_slice(b"NXGMAC");
    f[20] = seq;
    for (i, b) in f.iter_mut().enumerate().skip(21) {
        // Mixed 0x55/0xAA/counter pattern exercises every data line.
        *b = match i % 3 {
            0 => 0x55,
            1 => 0xAA,
            _ => (i as u8) ^ seq,
        };
    }
    f
}

/// Longest run of passing points in a delay sweep:
/// `(start, len, centre)`, `None` when nothing passed.
pub fn best_window(pass: &[bool]) -> Option<(usize, usize, usize)> {
    let (mut best_start, mut best_len) = (0, 0);
    let mut i = 0;
    while i < pass.len() {
        if pass[i] {
            let start = i;
            while i < pass.len() && pass[i] {
                i += 1;
            }
            if i - start > best_len {
                best_start = start;
                best_len = i - start;
            }
        } else {
            i += 1;
        }
    }
    if best_len == 0 {
        None
    } else {
        Some((best_start, best_len, best_start + best_len / 2))
    }
}

/// True when the PHY must be told to (re)negotiate: autonegotiation is off,
/// or its advertisement differs from the driver's (compared under the
/// mode/pause bits only, as `genphy_config_advert` / `genphy_c37_config_aneg`
/// do).  When it already matches, the negotiation the PHY started by itself
/// after its hardware reset is left to finish — an unconditional restart
/// dropped a link that was coming up (board 2026-11-21: some boots then
/// failed to re-link at 100 Mb/s and auto-downgraded to 10).
pub const fn aneg_needs_restart(bmcr: u16, anar: u16, gbcr: u16) -> bool {
    const ANAR_MODE_MASK: u16 = 0x0FE0; // 10/100 HD+FD, 100BASE-T4, pause
    const GBCR_MODE_MASK: u16 = 0x0300; // 1000 HD+FD
    bmcr & BMCR_ANENABLE == 0
        || (anar & ANAR_MODE_MASK) != (ANAR_BASE & ANAR_MODE_MASK)
        || (gbcr & GBCR_MODE_MASK) != (GBCR_1000_FD_HD & GBCR_MODE_MASK)
}

/// Fastest speed (Mb/s) the link partner offers that the driver's full
/// advertisement also covers, from ANLPAR (reg 5) and the 1000BASE-T status
/// (reg 0x0A: bit 11 = partner 1000 FD, bit 10 = 1000 HD).  0 = the partner
/// sent no advertisement (parallel detection): nothing to aim for.
pub const fn best_common_mbps(anlpar: u16, gbsr: u16) -> u32 {
    if gbsr & 0x0C00 != 0 {
        1000
    } else if anlpar & 0x0180 != 0 {
        100
    } else if anlpar & 0x0060 != 0 {
        10
    } else {
        0
    }
}

/// Seconds a link may sit below the best common speed before each
/// renegotiation attempt.  Three bounded tries, then the link is left
/// alone: every attempt drops a working (slow) link for a few seconds.
pub const SPEED_RETRY_DELAYS_S: [u32; 3] = [30, 120, 600];
/// A link down this long is a real unplug, not our own renegotiation
/// (a failing 100 Mb/s attempt takes the YT8531 ~15 s to give up on):
/// the next cable/peer gets a fresh set of tries.
pub const SPEED_RETRY_RESET_DOWN_S: u32 = 30;

/// Automatic speed selection (2026-11-21).  Autonegotiation already picks
/// the best common mode, but the YT8531 lowers its own advertisement after
/// a few failed link attempts ("speed downgrade", SSR bit 5) and then stays
/// at 10 Mb/s for good — board 2026-11-21: some boots linked at 10 against
/// a 100 Mb/s peer until a power cycle.  Fed once per second from the link
/// poll, this asks for the full advertisement again when the link sits
/// below what the peer offers.  `gmac speed <mode>` (an operator
/// restriction) switches it off, `gmac speed auto` back on.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct SpeedRecovery {
    pub manual: bool,
    pub tries: u8,
    wait_s: u32,
    down_s: u32,
}

impl SpeedRecovery {
    pub const fn new() -> Self {
        Self {
            manual: false,
            tries: 0,
            wait_s: 0,
            down_s: 0,
        }
    }

    /// Operator set (`Some` mode = manual) or cleared the restriction.
    pub fn set_manual(&mut self, manual: bool) {
        *self = Self::new();
        self.manual = manual;
    }

    /// One 1 Hz sample.  True = restore the full advertisement and restart
    /// autonegotiation now.
    pub fn tick(&mut self, link: LinkInfo, best_common: u32) -> bool {
        if self.manual {
            return false;
        }
        if !link.up {
            self.down_s = self.down_s.saturating_add(1);
            if self.down_s >= SPEED_RETRY_RESET_DOWN_S {
                self.tries = 0;
                self.wait_s = 0;
            }
            return false;
        }
        self.down_s = 0;
        if link.speed_mbps >= best_common {
            self.tries = 0;
            self.wait_s = 0;
            return false;
        }
        let Some(&delay) = SPEED_RETRY_DELAYS_S.get(self.tries as usize) else {
            return false; // out of tries: keep the working slow link
        };
        self.wait_s += 1;
        if self.wait_s < delay {
            return false;
        }
        self.wait_s = 0;
        self.tries += 1;
        true
    }
}

/// ANAR + GBCR advertising exactly one mode, or everything for `None`.
/// `gmac speed` restricts autonegotiation instead of forcing a mode:
/// forcing one side while the peer autonegotiates resolves to HALF duplex
/// by parallel detection (IEEE 802.3 28.2.3.1).
pub const fn advertise_for(mode: Option<(u32, bool)>) -> (u16, u16) {
    match mode {
        Some((10, false)) => (0x0021, 0),
        Some((10, true)) => (0x0041, 0),
        Some((100, false)) => (0x0081, 0),
        Some((100, true)) => (0x0101, 0),
        Some((1000, _)) => (0x0001, 0x0200),
        _ => (ANAR_BASE, GBCR_1000_FD_HD),
    }
}

/// Parse a console number: `0x`-prefixed hex or decimal.
pub fn parse_num(t: &str) -> Option<u32> {
    let t = t.trim();
    match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => t.parse().ok(),
    }
}

/// Parse a `gmac speed` mode: `auto` → `Some(None)`, `10h|10f|100h|100f|
/// 1000f` → `Some(Some((speed, full)))`, anything else → `None`.
pub fn parse_speed_mode(t: &str) -> Option<Option<(u32, bool)>> {
    Some(match t.trim() {
        "auto" => None,
        "10h" => Some((10, false)),
        "10f" => Some((10, true)),
        "100h" => Some((100, false)),
        "100f" => Some((100, true)),
        "1000f" => Some((1000, true)),
        _ => return None,
    })
}

/// `gmac` console help (the board bring-up toolkit, 2026-11-20).
pub const CONSOLE_USAGE: &str = "gmac: usage: gmac [diag] | filter promisc|perfect | selftest mac|phy [10|100|1000] | sweep | delay <tx 0..0xff> [phy-rx 0..15] | speed auto|10h|10f|100h|100f|1000f | mdio <reg> [val] | ext <reg> [val] | reg <off> [val]";

/// True when a fresh PHY sample requires MAC_Configuration + RGMII clock
/// re-programming: the link is up and it was down before, or the
/// negotiated speed/duplex changed.  A BMSR-fallback sample (speed 0) never
/// triggers — `mac_config_speed_bits(0)` has no encoding.  Until 2026-09
/// `apply_link_speed` ran only at probe, so a cable re-plugged into a
/// 100 Mb/s port left the MAC clocked for 1000 Mb/s (gap review
/// networking-04).
pub const fn link_needs_reprogram(prev: LinkInfo, now: LinkInfo) -> bool {
    now.up
        && now.speed_mbps != 0
        && (!prev.up || prev.speed_mbps != now.speed_mbps || prev.full_duplex != now.full_duplex)
}

/// Decode the TX/RX FIFO sizes (bytes) from MAC_HW_Feature1
/// (dwmac4_dma.c `dwmac4_get_hw_feature`: `128 << field`).
pub const fn fifo_sizes_from_hwfeat1(hw_feat1: u32) -> (u32, u32) {
    let tx = 128u32 << ((hw_feat1 >> 6) & 0x1F);
    let rx = 128u32 << (hw_feat1 & 0x1F);
    (tx, rx)
}

/// MTL queue-size field value (TQS/RQS): fifo_bytes/256 - 1
/// (dwmac4_dma.c `dwmac4_dma_{tx,rx}_chan_op_mode`: `fifosz / 256 - 1`).
pub const fn mtl_queue_size_field(fifo_bytes: u32) -> u32 {
    if fifo_bytes >= 256 {
        fifo_bytes / 256 - 1
    } else {
        0
    }
}

// ===========================================================================
// MMIO device — bare-metal only (host unit tests exercise the pure helpers).
// ===========================================================================
#[cfg(target_os = "none")]
mod hw {
    use super::*;
    use core::sync::atomic::{fence, AtomicU32, Ordering};

    /// GMAC1 MMIO base (5B DTS `ethernet@fe1c0000`, `reg = <0 0xfe1c0000 …>`;
    /// mainline dwmac-rk.c `rk3588_ops.regs[1]`).
    const GMAC1_BASE: usize = 0xFE1C_0000;

    static FILTER_READY: core::sync::atomic::AtomicBool =
        core::sync::atomic::AtomicBool::new(false);

    /// Runtime escape hatch (`gmac filter promisc|perfect`).  False before
    /// probe finished (no MMIO touch on an unprobed controller).
    pub fn set_promiscuous(on: bool) -> bool {
        if !FILTER_READY.load(core::sync::atomic::Ordering::Acquire) {
            return false;
        }
        w32(
            GMAC1_BASE,
            MAC_PACKET_FILTER,
            super::packet_filter_value(on),
        );
        true
    }

    /// Shared LAA, used ONLY on seedless dev builds since KEYS-13 (2026-09-29);
    /// see select_mac().  02:4E:58:41:49:01 = local bit + "NXAI" + slot 1.
    const FALLBACK_MAC: [u8; 6] = [0x02, 0x4E, 0x58, 0x41, 0x49, 0x01];
    static MAC_SOURCE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

    /// 16-byte DWMAC4 normal descriptor (dwmac4_descs.h: des0..des3).
    #[repr(C, align(16))]
    #[derive(Copy, Clone)]
    struct Desc {
        d0: u32,
        d1: u32,
        d2: u32,
        d3: u32,
    }

    impl Desc {
        const fn zeroed() -> Self {
            Self {
                d0: 0,
                d1: 0,
                d2: 0,
                d3: 0,
            }
        }
    }

    // Static DMA storage (bare-metal, identity-mapped PA = VA, all well below
    // 4 GiB so the 32-bit descriptor address fields suffice — EAME stays off).
    // 64-byte alignment keeps every buffer cache-line aligned; the descriptor
    // rings are 16-byte entries and DO share cache lines between CPU-owned and
    // HW-owned slots — see the cache-maintenance note on `send_frame`. This is
    // the same convention the working usb_xhci/dwmmc drivers use on this SoC.
    #[repr(C, align(64))]
    struct TxRing {
        descs: [Desc; TX_RING_SIZE],
    }
    #[repr(C, align(64))]
    struct RxRing {
        descs: [Desc; RX_RING_SIZE],
    }
    #[repr(C, align(64))]
    struct TxBuf {
        data: [u8; TX_BUF_SIZE],
    }
    #[repr(C, align(64))]
    struct RxBuf {
        data: [u8; RX_BUF_SIZE],
    }

    static mut TX_RING: TxRing = TxRing {
        descs: [Desc::zeroed(); TX_RING_SIZE],
    };
    static mut RX_RING: RxRing = RxRing {
        descs: [Desc::zeroed(); RX_RING_SIZE],
    };
    static mut TX_BUFS: [TxBuf; TX_RING_SIZE] = {
        const ZERO: TxBuf = TxBuf {
            data: [0u8; TX_BUF_SIZE],
        };
        [ZERO; TX_RING_SIZE]
    };
    static mut RX_BUFS: [RxBuf; RX_RING_SIZE] = {
        const ZERO: RxBuf = RxBuf {
            data: [0u8; RX_BUF_SIZE],
        };
        [ZERO; RX_RING_SIZE]
    };

    // Diagnostics counters (surfaced by `write_ring_diagnostics`).
    static TX_SUBMITS: AtomicU32 = AtomicU32::new(0);
    static TX_RING_FULL: AtomicU32 = AtomicU32::new(0);
    static RX_FRAMES: AtomicU32 = AtomicU32::new(0);
    static RX_DROPPED: AtomicU32 = AtomicU32::new(0);
    static MDIO_TIMEOUTS: AtomicU32 = AtomicU32::new(0);
    static PHY_ID_SEEN: AtomicU32 = AtomicU32::new(0);
    /// Clock report from `clock_fixup`, in kHz: CPLL before/after, GPLL,
    /// CLK_GMAC_125M actual; flags bit0 = CPLL brought up, bit1 = could not
    /// make 125 MHz exactly, bit2 = 125M parented on CPLL.
    static CLK_CPLL_BEFORE_KHZ: AtomicU32 = AtomicU32::new(0);
    static CLK_CPLL_AFTER_KHZ: AtomicU32 = AtomicU32::new(0);
    static CLK_GPLL_KHZ: AtomicU32 = AtomicU32::new(0);
    static CLK_125_KHZ: AtomicU32 = AtomicU32::new(0);
    static CLK_FLAGS: AtomicU32 = AtomicU32::new(0);

    fn live_cpll_hz() -> u64 {
        if crate::drivers::cru_rk3588::cpll_running() {
            crate::drivers::cru_rk3588::cpll_rate_hz()
        } else {
            0
        }
    }

    /// Re-plan CLK_GMAC_125M / 50M from the live PLLs; bring CPLL up to
    /// 1500 MHz only if it is not running at all (a running CPLL that may
    /// feed other blocks is never re-rated here).
    fn clock_fixup() {
        let gpll = crate::drivers::cru_rk3588::gpll_rate_hz();
        let mut cpll = live_cpll_hz();
        CLK_CPLL_BEFORE_KHZ.store((cpll / 1000) as u32, Ordering::Relaxed);
        CLK_GPLL_KHZ.store((gpll / 1000) as u32, Ordering::Relaxed);
        let mut flags = 0;
        let mut plan = gmac_clk_plan(cpll, gpll);
        if plan.need_cpll_1500 {
            if cpll == 0 && crate::drivers::cru_rk3588::cpll_bring_up_1500() {
                flags |= 1;
                cpll = live_cpll_hz();
                plan = gmac_clk_plan(cpll, gpll);
            }
            if plan.need_cpll_1500 {
                // CPLL runs at a rate that cannot make 125 MHz (other blocks
                // may depend on it), or bring-up failed: report it.
                flags |= 2;
            }
        }
        CLK_CPLL_AFTER_KHZ.store((cpll / 1000) as u32, Ordering::Relaxed);
        let (c125, c50) = (plan.clk125, plan.clk50);
        let parent = if c125.cpll { cpll } else { gpll };
        if c125.cpll {
            flags |= 4;
        }
        CLK_125_KHZ.store(
            (parent / u64::from(c125.div) / 1000) as u32,
            Ordering::Relaxed,
        );
        CLK_FLAGS.store(flags, Ordering::Relaxed);
        crate::drivers::cru_rk3588::gmac1_set_ref_clocks(c125.cpll, c125.div, c50.cpll, c50.div);
    }

    /// `phy_kind(PHY_ID_SEEN)`, fixed at probe: 0 = Generic, 1 = RTL8211F,
    /// 2 = YT8531.
    static PHY_KIND: AtomicU32 = AtomicU32::new(0);
    /// Automatic speed selection, for `gmac diag`: renegotiations issued,
    /// and bit 0 = manual, [15:8] = tries used, [31:16] = best common Mb/s.
    static SPEED_RETRIES: AtomicU32 = AtomicU32::new(0);
    static SPEED_STATE: AtomicU32 = AtomicU32::new(0);

    fn current_phy_kind() -> PhyKind {
        match PHY_KIND.load(Ordering::Relaxed) {
            1 => PhyKind::Rtl8211f,
            2 => PhyKind::Yt8531,
            _ => PhyKind::Generic,
        }
    }
    /// probe() outcome detail for the CLI: 0 = never probed, 1 = ok,
    /// otherwise a stage code (2 = DMA reset timeout, 3 = feature regs dead,
    /// 4 = MDIO/PHY non-response).
    static PROBE_STAGE: AtomicU32 = AtomicU32::new(0);

    #[inline(always)]
    fn r32(base: usize, off: usize) -> u32 {
        unsafe { ((base + off) as *const u32).read_volatile() }
    }
    #[inline(always)]
    fn w32(base: usize, off: usize, val: u32) {
        unsafe { ((base + off) as *mut u32).write_volatile(val) };
    }

    /// Bounded wait until `mask` bits of `reg` clear. Returns false on
    /// timeout. All device waits in this driver are counter-bounded — an
    /// unplugged/mis-clocked GMAC must fail probe, never wedge the boot.
    fn wait_bits_clear(base: usize, off: usize, mask: u32, timeout_cycles: u64) -> bool {
        let start = crate::arch::aarch64::counter_value();
        loop {
            if r32(base, off) & mask == 0 {
                return true;
            }
            if crate::arch::aarch64::counter_value().wrapping_sub(start) > timeout_cycles {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// Clause-22 MDIO read (stmmac_mdio.c `stmmac_mdio_read_c22` flow:
    /// wait GB clear, write addr|GB, wait GB clear, return data). `None` on
    /// timeout — the caller treats repeated timeouts as "no PHY".
    fn mdio_read(base: usize, phy: u32, reg: u32) -> Option<u16> {
        let to = crate::arch::aarch64::counter_frequency_hz() / 100; // ~10 ms
        if !wait_bits_clear(base, MAC_MDIO_ADDRESS, 1, to) {
            MDIO_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        w32(base, MAC_MDIO_ADDRESS, mdio_addr_c22(phy, reg, false));
        if !wait_bits_clear(base, MAC_MDIO_ADDRESS, 1, to) {
            MDIO_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        Some((r32(base, MAC_MDIO_DATA) & 0xFFFF) as u16)
    }

    /// Clause-22 MDIO write. `false` on timeout.
    fn mdio_write(base: usize, phy: u32, reg: u32, val: u16) -> bool {
        let to = crate::arch::aarch64::counter_frequency_hz() / 100;
        if !wait_bits_clear(base, MAC_MDIO_ADDRESS, 1, to) {
            MDIO_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        w32(base, MAC_MDIO_DATA, val as u32);
        w32(base, MAC_MDIO_ADDRESS, mdio_addr_c22(phy, reg, true));
        if !wait_bits_clear(base, MAC_MDIO_ADDRESS, 1, to) {
            MDIO_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        true
    }

    /// Paged PHY read (RTL8211F keeps 32 registers per page, page select =
    /// reg 0x1F — realtek.c `rtl821x_read_page`). Restores page 0 afterwards.
    fn phy_read_paged(base: usize, page: u16, reg: u32) -> Option<u16> {
        if !mdio_write(base, PHY_ADDR, RTL821X_PAGE_SELECT, page) {
            return None;
        }
        let v = mdio_read(base, PHY_ADDR, reg);
        let _ = mdio_write(base, PHY_ADDR, RTL821X_PAGE_SELECT, 0);
        v
    }

    /// Paged PHY modify (read-modify-write on page `page`).
    fn phy_modify_paged(base: usize, page: u16, reg: u32, set: u16, clear: u16) -> bool {
        let cur = match phy_read_paged(base, page, reg) {
            Some(v) => v,
            None => return false,
        };
        if !mdio_write(base, PHY_ADDR, RTL821X_PAGE_SELECT, page) {
            return false;
        }
        let ok = mdio_write(base, PHY_ADDR, reg, (cur & !clear) | set);
        let _ = mdio_write(base, PHY_ADDR, RTL821X_PAGE_SELECT, 0);
        ok
    }

    /// Clause-22 link bit only (no speed) — the fallback for a failed
    /// vendor read and the whole answer for an unknown PHY.
    fn bmsr_link_info(base: usize) -> LinkInfo {
        LinkInfo {
            up: mdio_read(base, PHY_ADDR, MII_BMSR).is_some_and(|b| b & BMSR_LSTATUS != 0),
            speed_mbps: 0,
            full_duplex: false,
        }
    }

    /// Read link/speed/duplex from the PHY that probe identified:
    /// RTL8211F PHYSR (page 0xA43 reg 0x1A) or YT8531 specific status
    /// (reg 0x11, no paging).  Never issues RTL page writes to another PHY.
    fn phy_link_info(base: usize) -> LinkInfo {
        let sample = match current_phy_kind() {
            PhyKind::Rtl8211f => phy_read_paged(base, RTL8211F_PAGE_STATUS, RTL8211F_PHYSR)
                .map(rtl8211f_decode_physr),
            PhyKind::Yt8531 => {
                mdio_read(base, PHY_ADDR, YTPHY_SPECIFIC_STATUS).map(yt8531_decode_ssr)
            }
            PhyKind::Generic => None,
        };
        sample.unwrap_or_else(|| bmsr_link_info(base))
    }

    /// YT8531 extended-register read-modify-write (motorcomm.c
    /// `ytphy_modify_ext`: select via 0x1E, data via 0x1F).
    fn yt_modify_ext(base: usize, reg: u16, f: impl FnOnce(u16) -> u16) -> bool {
        if !mdio_write(base, PHY_ADDR, YTPHY_EXT_ADDR, reg) {
            return false;
        }
        let Some(cur) = mdio_read(base, PHY_ADDR, YTPHY_EXT_DATA) else {
            return false;
        };
        mdio_write(base, PHY_ADDR, YTPHY_EXT_ADDR, reg)
            && mdio_write(base, PHY_ADDR, YTPHY_EXT_DATA, f(cur))
    }

    /// BMCR soft reset with a bounded wait for the self-clearing bit
    /// (both PHYs: realtek.c genphy path, motorcomm.c `yt8521_soft_reset`).
    fn phy_soft_reset(base: usize) -> bool {
        if !mdio_write(base, PHY_ADDR, MII_BMCR, BMCR_RESET) {
            return false;
        }
        let start = crate::arch::aarch64::counter_value();
        let to = crate::arch::aarch64::counter_frequency_hz(); // 1 s cap
        loop {
            match mdio_read(base, PHY_ADDR, MII_BMCR) {
                Some(v) if v & BMCR_RESET == 0 => return true,
                Some(_) => {}
                None => return false,
            }
            if crate::arch::aarch64::counter_value().wrapping_sub(start) > to {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// Advertise 10/100 FD+HD and 1000 FD+HD, restart autoneg (C22).
    fn phy_advertise_and_restart(base: usize) -> bool {
        mdio_write(base, PHY_ADDR, MII_ANAR, ANAR_BASE)
            && mdio_write(base, PHY_ADDR, MII_GBCR, GBCR_1000_FD_HD)
            && mdio_write(base, PHY_ADDR, MII_BMCR, BMCR_ANENABLE | BMCR_ANRESTART)
    }

    /// As `phy_advertise_and_restart`, but only when `aneg_needs_restart`
    /// says the PHY is not already negotiating our advertisement (Linux
    /// `genphy_config_aneg`: restart only on a change).
    fn phy_advertise_if_changed(base: usize) -> bool {
        let (Some(bmcr), Some(anar), Some(gbcr)) = (
            mdio_read(base, PHY_ADDR, MII_BMCR),
            mdio_read(base, PHY_ADDR, MII_ANAR),
            mdio_read(base, PHY_ADDR, MII_GBCR),
        ) else {
            return false;
        };
        !aneg_needs_restart(bmcr, anar, gbcr) || phy_advertise_and_restart(base)
    }

    /// Bring up the YT8531 for phy-mode "rgmii-rxid" the way motorcomm.c
    /// `yt8531_config_init` → `ytphy_rgmii_clk_delay_config` does with no
    /// DTS delay properties: CHIP_CONFIG RXC_DLY_EN cleared, RGMII_CONFIG1
    /// RX delay 1.950 ns + GE TX delay 0.  Pad drive strength
    /// (`yt8531_set_ds`) is left at the strap default.  Board-verified
    /// 2026-11-21 (100 FD, clean pings, HTTP/3).
    ///
    /// No BMCR soft reset and no unconditional autoneg restart (2026-11-21):
    /// `cru_rk3588::enable_gmac1` has just pulsed the PHY's hardware reset,
    /// motorcomm.c defines no `soft_reset` for this part, and the RGMII
    /// delay registers do not need one.  The PHY starts negotiating by
    /// itself out of hardware reset; a second reset 100 ms later plus a
    /// restart dropped that link twice at every boot.  Board-verify of the
    /// boot-to-boot effect pending.
    fn yt8531_init(base: usize) -> bool {
        yt_modify_ext(base, YT8521_CHIP_CONFIG, |v| v & !YT8521_CCR_RXC_DLY_EN)
            && yt_modify_ext(base, YT8521_RGMII_CONFIG1, yt8531_rgmii_rxid_config1)
            && phy_advertise_if_changed(base)
    }

    /// Bring up the RTL8211F at `PHY_ADDR`: soft reset, RGMII delay config
    /// (rgmii-rxid: RX delay in the PHY, TX delay via GRF), AN advertise
    /// 10/100/1000 FD, restart AN. Returns false only on hard MDIO failure;
    /// link-down is NOT a failure (the cable may be unplugged at boot).
    fn phy_init(base: usize) -> bool {
        if !phy_soft_reset(base) {
            return false;
        }

        // RGMII delays (realtek.c `rtl8211f_config_init`, RGMII_RXID branch):
        // TX delay OFF in the PHY (the GRF supplies 0x42), RX delay ON.
        if !phy_modify_paged(
            base,
            RTL8211F_PAGE_DELAY,
            RTL8211F_TXDELAY_REG,
            0,
            RTL8211F_TXDELAY_BIT,
        ) {
            return false;
        }
        if !phy_modify_paged(
            base,
            RTL8211F_PAGE_DELAY,
            RTL8211F_RXDELAY_REG,
            RTL8211F_RXDELAY_BIT,
            0,
        ) {
            return false;
        }

        phy_advertise_and_restart(base)
    }

    /// Poll BMSR until link is up or `cycles` elapse.
    fn phy_wait_link(base: usize, cycles: u64) -> bool {
        let start = crate::arch::aarch64::counter_value();
        loop {
            if let Some(bmsr) = mdio_read(base, PHY_ADDR, MII_BMSR) {
                if bmsr & BMSR_LSTATUS != 0 {
                    return true;
                }
            }
            if crate::arch::aarch64::counter_value().wrapping_sub(start) > cycles {
                return false;
            }
            // ~5 ms between polls — MDIO reads are cheap but the PHY needs
            // real time to negotiate gigabit.
            crate::arch::aarch64::wait_cycles(crate::arch::aarch64::counter_frequency_hz() / 200);
        }
    }

    /// Program the MAC for the negotiated speed/duplex: MAC_Configuration
    /// PS/FES/DM fields + the GRF RGMII clock divider (the GMAC TX clock
    /// must track the link speed: 125/25/2.5 MHz).
    fn apply_link_speed(base: usize, link: LinkInfo) {
        if !link.up {
            return;
        }
        if let Some(bits) = mac_config_speed_bits(link.speed_mbps) {
            let mut cfg = r32(base, MAC_CONFIGURATION);
            cfg &= !(GMAC_CONFIG_PS | GMAC_CONFIG_FES | GMAC_CONFIG_DM);
            cfg |= bits;
            if link.full_duplex {
                cfg |= GMAC_CONFIG_DM;
            }
            w32(base, MAC_CONFIGURATION, cfg);
        }
        if let Some(div) = rgmii_clk_div(link.speed_mbps) {
            crate::drivers::cru_rk3588::gmac1_set_rgmii_clk_div(div);
        }
    }

    /// Device handle consumed by `kernel::net` (same shape as `VirtioNet`).
    pub struct GmacNet {
        /// Our MAC address (read from MAC_Address0, or the fallback LAA).
        pub mac: [u8; 6],
        base: usize,
        /// Next TX slot to fill.
        tx_next: usize,
        /// Oldest TX slot not yet confirmed complete.
        tx_dirty: usize,
        /// Next RX slot to consume.
        rx_next: usize,
        /// Link state captured at probe (and refreshed by `link_status`).
        link: LinkInfo,
        /// Automatic speed selection state (see `SpeedRecovery`).
        speed: SpeedRecovery,
    }

    impl GmacNet {
        /// Transmit one Ethernet frame (without FCS — the MAC appends CRC).
        /// Returns false when the TX ring is full; the caller retries.
        pub fn send_frame(&mut self, frame: &[u8]) -> bool {
            if frame.len() > ETH_MTU || frame.is_empty() {
                return false;
            }
            self.tx_reap();
            if (self.tx_next + 1) % TX_RING_SIZE == self.tx_dirty {
                TX_RING_FULL.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            let idx = self.tx_next;
            unsafe {
                let buf = core::ptr::addr_of_mut!(TX_BUFS[idx].data);
                (&mut *buf)[..frame.len()].copy_from_slice(frame);
                let buf_addr = buf as *const u8 as usize;
                crate::arch::aarch64::clean_data_cache_range(buf_addr, buf_addr + frame.len());

                let words = tx_desc_encode(buf_addr as u64, frame.len() as u32);
                let desc = &mut TX_RING.descs[idx];
                core::ptr::write_volatile(&mut desc.d0, words[0]);
                core::ptr::write_volatile(&mut desc.d1, words[1]);
                core::ptr::write_volatile(&mut desc.d2, words[2]);
                // OWN (d3) last, release-ordered: the DMA must observe the
                // address/length before ownership transfers.
                fence(Ordering::Release);
                core::ptr::write_volatile(&mut desc.d3, words[3]);
                // Descriptor cache note: DWMAC4 descriptors are 16 bytes, so
                // a 64-byte cache line covers 4 slots and can mix CPU-owned
                // and HW-owned entries. CIVAC of a *dirty* line could in
                // theory resurrect a neighbour's OWN bit the DMA just
                // cleared in RAM; the window is a handful of cycles and the
                // consequence is a duplicated TX frame (TCP-harmless) — the
                // same trade-off usb_xhci's TRB rings already make on this
                // SoC. Buffers never share lines (64-byte aligned).
                let daddr = desc as *const Desc as usize;
                crate::arch::aarch64::flush_data_cache_range(daddr, daddr + 16);
            }
            self.tx_next = (self.tx_next + 1) % TX_RING_SIZE;
            // Kick the TX DMA: tail = address of the next slot to fill
            // (stmmac: tx_tail_addr = dma_tx_phy + cur_tx * desc_size).
            let tail = (core::ptr::addr_of!(TX_RING) as usize) + self.tx_next * 16;
            w32(self.base, DMA_CH0_TXDESC_TAIL_POINTER, tail as u32);
            TX_SUBMITS.fetch_add(1, Ordering::Relaxed);
            true
        }

        /// Advance `tx_dirty` past every completed TX descriptor.
        fn tx_reap(&mut self) {
            while self.tx_dirty != self.tx_next {
                let idx = self.tx_dirty;
                let d3 = unsafe {
                    let desc = &mut TX_RING.descs[idx];
                    let daddr = desc as *const Desc as usize;
                    crate::arch::aarch64::flush_data_cache_range(daddr, daddr + 16);
                    core::ptr::read_volatile(&desc.d3)
                };
                if tx_desc_owned(d3) {
                    break;
                }
                self.tx_dirty = (self.tx_dirty + 1) % TX_RING_SIZE;
            }
        }

        /// Poll for a received frame. Returns `Some(len)` with the frame
        /// copied into `buf` (FCS stripped — the DWMAC4 delivers it since we
        /// run ACS=0), or `None` when no complete frame is pending.
        pub fn recv_frame(&mut self, buf: &mut [u8]) -> Option<usize> {
            let idx = self.rx_next;
            let info = unsafe {
                let desc = &mut RX_RING.descs[idx];
                let daddr = desc as *const Desc as usize;
                crate::arch::aarch64::flush_data_cache_range(daddr, daddr + 16);
                rx_desc_parse(core::ptr::read_volatile(&desc.d3))
            };
            if info.owned {
                return None;
            }
            // Single-descriptor frames only; error or chained frames are
            // dropped but the slot is still reclaimed.
            let good = info.first && info.last && !info.error && info.len >= 4 + 14;
            let mut result = None;
            if good {
                // Strip the trailing FCS the MAC left in the buffer.
                let payload = (info.len - 4) as usize;
                if payload <= buf.len() && payload <= RX_BUF_SIZE {
                    unsafe {
                        let src = core::ptr::addr_of!(RX_BUFS[idx].data) as usize;
                        crate::arch::aarch64::invalidate_data_cache_range(src, src + payload);
                        buf[..payload].copy_from_slice(&RX_BUFS[idx].data[..payload]);
                    }
                    result = Some(payload);
                    RX_FRAMES.fetch_add(1, Ordering::Relaxed);
                } else {
                    RX_DROPPED.fetch_add(1, Ordering::Relaxed);
                }
            } else {
                RX_DROPPED.fetch_add(1, Ordering::Relaxed);
            }
            // Re-arm the slot and hand it back to the DMA.
            unsafe {
                let buf_addr = core::ptr::addr_of!(RX_BUFS[idx].data) as *const u8 as usize;
                // The DMA writes this buffer; drop any stale CPU view first.
                crate::arch::aarch64::invalidate_data_cache_range(buf_addr, buf_addr + RX_BUF_SIZE);
                let words = rx_desc_encode(buf_addr as u64);
                let desc = &mut RX_RING.descs[idx];
                core::ptr::write_volatile(&mut desc.d0, words[0]);
                core::ptr::write_volatile(&mut desc.d1, words[1]);
                core::ptr::write_volatile(&mut desc.d2, words[2]);
                fence(Ordering::Release);
                core::ptr::write_volatile(&mut desc.d3, words[3]);
                let daddr = desc as *const Desc as usize;
                crate::arch::aarch64::flush_data_cache_range(daddr, daddr + 16);
            }
            self.rx_next = (self.rx_next + 1) % RX_RING_SIZE;
            let tail = (core::ptr::addr_of!(RX_RING) as usize) + self.rx_next * 16;
            w32(self.base, DMA_CH0_RXDESC_TAIL_POINTER, tail as u32);
            result
        }

        /// Re-read the PHY link state (live MDIO). Cheap enough for CLI.
        pub fn link_status(&mut self) -> LinkInfo {
            self.link = phy_link_info(self.base);
            self.link
        }

        /// 1 Hz link sample for `kernel::net::link_poll`.  Re-reads the PHY
        /// (PHYSR page 0xA43 reg 0x1A, BMSR fallback) and re-applies the
        /// MAC speed/duplex + GRF RGMII clock divider when the negotiated
        /// mode changed — the same `apply_link_speed` probe uses
        /// (dwmac4_core.c / dwmac-rk.c sequence; board-verify).
        pub fn poll_link(&mut self) -> bool {
            let now = phy_link_info(self.base);
            if link_needs_reprogram(self.link, now) {
                apply_link_speed(self.base, now);
            }
            self.link = now;
            // Automatic speed selection: two extra MDIO reads per second
            // only while the link is up below gigabit.
            let best = if now.up && now.speed_mbps < 1000 {
                best_common_mbps(
                    mdio_read(self.base, PHY_ADDR, MII_ANLPAR).unwrap_or(0),
                    mdio_read(self.base, PHY_ADDR, MII_GBSR).unwrap_or(0),
                )
            } else if now.up {
                1000
            } else {
                0
            };
            SPEED_STATE.store(
                u32::from(self.speed.manual) | (u32::from(self.speed.tries) << 8) | (best << 16),
                Ordering::Relaxed,
            );
            if self.speed.tick(now, best) {
                SPEED_RETRIES.fetch_add(1, Ordering::Relaxed);
                crate::kernel::logging::log_network(
                    crate::arch::aarch64::counter_value(),
                    "net",
                    "link-speed-retry",
                    "eth",
                    crate::kernel::logging::LogOutcome::Info,
                    "below-best-common-speed",
                );
                let _ = phy_advertise_and_restart(self.base);
            }
            now.up
        }
    }

    /// `gmac1: clocks …` line (also printed when probe failed, since a
    /// clock fault is a probe-failure cause).
    pub fn write_clock_report(uart: &mut crate::drivers::uart::Uart) {
        let flags = CLK_FLAGS.load(Ordering::Relaxed);
        let (c83, c84) = crate::drivers::cru_rk3588::gmac1_ref_clock_regs();
        uart.write_line(&alloc::format!(
            "gmac1: clocks cpll_before={}kHz cpll={}kHz gpll={}kHz clk_125m={}kHz parent={} cpll_brought_up={} exact={} clksel83={:#06x} clksel84={:#06x}",
            CLK_CPLL_BEFORE_KHZ.load(Ordering::Relaxed),
            CLK_CPLL_AFTER_KHZ.load(Ordering::Relaxed),
            CLK_GPLL_KHZ.load(Ordering::Relaxed),
            CLK_125_KHZ.load(Ordering::Relaxed),
            if flags & 4 != 0 { "cpll" } else { "gpll" },
            flags & 1 != 0,
            flags & 2 == 0,
            c83 & 0xFFFF,
            c84 & 0xFFFF,
        ));
    }

    /// Raw clause-22 PHY register read/write for `gmac mdio`.
    pub fn mdio_rw(reg: u32, val: Option<u16>) -> Option<u16> {
        if PROBE_STAGE.load(Ordering::Relaxed) != 1 || reg > 31 {
            return None;
        }
        if let Some(v) = val {
            if !mdio_write(GMAC1_BASE, PHY_ADDR, reg, v) {
                return None;
            }
        }
        mdio_read(GMAC1_BASE, PHY_ADDR, reg)
    }

    /// Raw YT8531 extended register read/write for `gmac ext` (refused on
    /// any other PHY: 0x1E/0x1F mean something else there).
    pub fn ext_rw(reg: u16, val: Option<u16>) -> Option<u16> {
        if PROBE_STAGE.load(Ordering::Relaxed) != 1 || current_phy_kind() != PhyKind::Yt8531 {
            return None;
        }
        if let Some(v) = val {
            if !yt_modify_ext(GMAC1_BASE, reg, |_| v) {
                return None;
            }
        }
        if !mdio_write(GMAC1_BASE, PHY_ADDR, YTPHY_EXT_ADDR, reg) {
            return None;
        }
        mdio_read(GMAC1_BASE, PHY_ADDR, YTPHY_EXT_DATA)
    }

    /// Raw MAC/MTL/DMA register read/write for `gmac reg`, confined to the
    /// GMAC1 block's populated window (0..0x1200, word aligned).
    pub fn reg_rw(off: usize, val: Option<u32>) -> Option<u32> {
        if PROBE_STAGE.load(Ordering::Relaxed) != 1 || off >= 0x1200 || off % 4 != 0 {
            return None;
        }
        if let Some(v) = val {
            w32(GMAC1_BASE, off, v);
        }
        Some(r32(GMAC1_BASE, off))
    }

    /// Set the YT8531 RX delay code (RGMII_CONFIG1 [13:10], 150 ps steps)
    /// and the fixed ~1.9 ns RXC delay enable (CHIP_CONFIG bit 8).
    pub fn set_phy_rx_delay(code: u16, rxc_dly_en: bool) -> bool {
        if current_phy_kind() != PhyKind::Yt8531 || code > 15 {
            return false;
        }
        yt_modify_ext(GMAC1_BASE, YT8521_RGMII_CONFIG1, |v| {
            (v & !YT8521_RC1R_RX_DELAY_MASK) | (code << 10)
        }) && yt_modify_ext(GMAC1_BASE, YT8521_CHIP_CONFIG, |v| {
            if rxc_dly_en {
                v | YT8521_CCR_RXC_DLY_EN
            } else {
                v & !YT8521_CCR_RXC_DLY_EN
            }
        })
    }

    /// Which loopback a self-test uses.
    #[derive(Copy, Clone, PartialEq, Eq, Debug)]
    pub enum Loopback {
        /// MAC_CONFIGURATION.LM: DMA → MTL → MAC → back, never leaves the
        /// SoC.  Proves DMA/descriptors/cache/RX queue; needs the MAC clocks.
        Mac,
        /// PHY BMCR loopback at a forced speed: crosses the RGMII pins and
        /// the PHY both ways — proves pinmux, TXC, delays.
        Phy,
    }

    /// Outcome of `GmacNet::selftest`.
    #[derive(Copy, Clone, Debug, Default)]
    pub struct SelftestReport {
        pub sent: u32,
        pub matched: u32,
        pub corrupt: u32,
        pub other: u32,
        pub tx_done: bool,
        pub mmc_tx: u32,
        pub mmc_rx: u32,
        pub mmc_crc: u32,
    }

    fn mmc_snapshot(base: usize) -> (u32, u32, u32) {
        (
            r32(base, MMC_TX_FRAMECOUNT_GB),
            r32(base, MMC_RX_FRAMECOUNT_GB),
            r32(base, MMC_RX_CRC_ERROR),
        )
    }

    fn wait_ms(ms: u64) {
        crate::arch::aarch64::wait_cycles(crate::arch::aarch64::counter_frequency_hz() * ms / 1000);
    }

    impl GmacNet {
        /// Send `frames` self-addressed test frames and count what returns.
        /// The caller has already put the path into loopback; this only
        /// moves frames (it also drains and discards unrelated RX).
        fn loop_frames(&mut self, frames: u32) -> SelftestReport {
            let mut rep = SelftestReport::default();
            let mut buf = [0u8; ETH_MTU];
            while self.recv_frame(&mut buf).is_some() {}
            let (tx0, rx0, crc0) = mmc_snapshot(self.base);
            let hz = crate::arch::aarch64::counter_frequency_hz();
            for seq in 0..frames {
                // A full `gmac sweep` runs ~1500 of these; keep the armed
                // hardware watchdog fed (drivers/wdt.rs).
                crate::drivers::wdt::pet();
                let f = selftest_frame(self.mac, seq as u8);
                if !self.send_frame(&f) {
                    continue;
                }
                rep.sent += 1;
                let start = crate::arch::aarch64::counter_value();
                while crate::arch::aarch64::counter_value().wrapping_sub(start) < hz / 50 {
                    match self.recv_frame(&mut buf) {
                        Some(n) if n == f.len() && buf[..n] == f[..] => {
                            rep.matched += 1;
                            break;
                        }
                        Some(n) if n >= 20 && buf[12..14] == SELFTEST_ETHERTYPE.to_be_bytes() => {
                            rep.corrupt += 1;
                            break;
                        }
                        Some(_) => rep.other += 1,
                        None => core::hint::spin_loop(),
                    }
                }
            }
            self.tx_reap();
            rep.tx_done = self.tx_dirty == self.tx_next;
            let (tx1, rx1, crc1) = mmc_snapshot(self.base);
            rep.mmc_tx = tx1.wrapping_sub(tx0);
            rep.mmc_rx = rx1.wrapping_sub(rx0);
            rep.mmc_crc = crc1.wrapping_sub(crc0);
            rep
        }

        /// Enter `lb` at `speed_mbps` (full duplex); returns the state to
        /// restore.
        fn enter_loopback(&mut self, lb: Loopback, speed_mbps: u32) -> (u32, Option<u16>) {
            let cfg = r32(self.base, MAC_CONFIGURATION);
            let link = LinkInfo {
                up: true,
                speed_mbps,
                full_duplex: true,
            };
            let bmcr = match lb {
                Loopback::Mac => {
                    apply_link_speed(self.base, link);
                    w32(
                        self.base,
                        MAC_CONFIGURATION,
                        r32(self.base, MAC_CONFIGURATION) | GMAC_CONFIG_LM | GMAC_CONFIG_DM,
                    );
                    None
                }
                Loopback::Phy => {
                    let old = mdio_read(self.base, PHY_ADDR, MII_BMCR);
                    let speed_bits = match speed_mbps {
                        1000 => BMCR_SPEED1000,
                        100 => BMCR_SPEED100,
                        _ => 0,
                    };
                    let _ = mdio_write(
                        self.base,
                        PHY_ADDR,
                        MII_BMCR,
                        BMCR_LOOPBACK | BMCR_FULLDPLX | speed_bits,
                    );
                    apply_link_speed(self.base, link);
                    wait_ms(50); // PHY loopback path settles
                    old
                }
            };
            (cfg, bmcr)
        }

        fn leave_loopback(&mut self, saved: (u32, Option<u16>)) {
            w32(self.base, MAC_CONFIGURATION, saved.0 & !GMAC_CONFIG_LM);
            if saved.1.is_some() {
                // Back to autonegotiation (the advertisement is untouched).
                let _ = mdio_write(
                    self.base,
                    PHY_ADDR,
                    MII_BMCR,
                    BMCR_ANENABLE | BMCR_ANRESTART,
                );
            }
            // Resample and reprogram for whatever the wire negotiates; the
            // 1 Hz link poll keeps following it.
            self.link = phy_link_info(self.base);
            apply_link_speed(self.base, self.link);
        }

        /// Loopback self-test: `frames` frames through `lb` at
        /// `speed_mbps`, everything restored afterwards.  Isolates the
        /// fault: MAC loopback fails = DMA/queues/clocks inside the SoC;
        /// MAC passes but PHY fails = RGMII pins/TXC/delays; both pass but
        /// the wire fails = the PHY's line side or the link partner.
        pub fn selftest(&mut self, lb: Loopback, speed_mbps: u32, frames: u32) -> SelftestReport {
            let saved = self.enter_loopback(lb, speed_mbps);
            let rep = self.loop_frames(frames);
            self.leave_loopback(saved);
            rep
        }

        /// RGMII delay scan at 1000 Mb/s through PHY loopback (the
        /// Rockchip delayline-scan procedure): for each YT8531 RX delay
        /// code 0..=15 (fixed RXC delay off) and each MAC TX delayline value
        /// 0..=0x7F step 4, pass = all 3 frames return intact.  Calls
        /// `row(rx_code, pass_bits)` per RX code; returns the chosen
        /// `(tx, rx_code)` (centre of the widest TX window of the RX code
        /// with the widest window) and APPLIES it, or restores the boot
        /// values when nothing passed.
        pub fn sweep_delays(&mut self, mut row: impl FnMut(u16, &[bool; 32])) -> Option<(u8, u16)> {
            let saved = self.enter_loopback(Loopback::Phy, 1000);
            let mut best: Option<(usize, u8, u16)> = None; // (window len, tx, rx)
            for rx in 0..16u16 {
                let _ = set_phy_rx_delay(rx, false);
                let mut pass = [false; 32];
                for (i, p) in pass.iter_mut().enumerate() {
                    crate::drivers::cru_rk3588::gmac1_set_delays((i * 4) as u8, 0, true, true);
                    *p = self.loop_frames(3).matched == 3;
                }
                row(rx, &pass);
                if let Some((_, len, centre)) = best_window(&pass) {
                    // PHY loopback does not exercise the RX delay, so most
                    // rows tie: keep the Linux default code on a tie
                    // instead of the first row (board 2026-11-21 picked 0).
                    if best.is_none_or(|(l, _, _)| {
                        len > l || (len == l && rx == YT8521_RC1R_RGMII_1_950_NS)
                    }) {
                        best = Some((len, (centre * 4) as u8, rx));
                    }
                }
            }
            let chosen = best.map(|(_, tx, rx)| (tx, rx));
            let (tx, rx) = chosen.unwrap_or((0x42, YT8521_RC1R_RGMII_1_950_NS));
            crate::drivers::cru_rk3588::gmac1_set_delays(tx, 0, true, true);
            let _ = set_phy_rx_delay(rx, false);
            self.leave_loopback(saved);
            chosen
        }

        /// Restrict the advertisement to one mode (or all, `None`) and
        /// restart autonegotiation.
        pub fn set_advertisement(&mut self, mode: Option<(u32, bool)>) -> bool {
            // An operator restriction must not be undone by the automatic
            // speed selection; `auto` hands control back with fresh tries.
            self.speed.set_manual(mode.is_some());
            let (anar, gbcr) = advertise_for(mode);
            mdio_write(self.base, PHY_ADDR, MII_ANAR, anar)
                && mdio_write(self.base, PHY_ADDR, MII_GBCR, gbcr)
                && mdio_write(
                    self.base,
                    PHY_ADDR,
                    MII_BMCR,
                    BMCR_ANENABLE | BMCR_ANRESTART,
                )
        }
    }

    fn print_selftest(uart: &mut crate::drivers::uart::Uart, what: &str, r: &SelftestReport) {
        let verdict = if r.sent > 0 && r.matched == r.sent {
            "PASS"
        } else {
            "FAIL"
        };
        uart.write_line(&alloc::format!(
            "gmac selftest {}: {} sent={} ok={} corrupt={} other_rx={} tx_done={} mmc_tx+={} mmc_rx+={} mmc_crc+={}",
            what, verdict, r.sent, r.matched, r.corrupt, r.other, r.tx_done, r.mmc_tx, r.mmc_rx, r.mmc_crc
        ));
    }

    /// Bring-up console verbs beyond `diag`/`filter` (cli.rs dispatches
    /// here).  Everything is runtime-only: a reboot restores the probe
    /// defaults, so a bad value can never brick the network config.
    pub fn console(sub: &str, arg: &str, uart: &mut crate::drivers::uart::Uart) {
        if PROBE_STAGE.load(Ordering::Relaxed) != 1 {
            uart.write_line("gmac: controller not probed (see `gmac diag`)");
            return;
        }
        let mut words = arg.split_whitespace();
        let a0 = words.next();
        let a1 = words.next();
        match sub {
            "selftest" => {
                let lb = match a0 {
                    Some("mac") | None => Loopback::Mac,
                    Some("phy") => Loopback::Phy,
                    _ => {
                        uart.write_line(CONSOLE_USAGE);
                        return;
                    }
                };
                let speed = match a1.and_then(parse_num) {
                    Some(v @ (10 | 100 | 1000)) => v,
                    None => 1000,
                    Some(_) => {
                        uart.write_line(CONSOLE_USAGE);
                        return;
                    }
                };
                let what = alloc::format!(
                    "{}@{}",
                    if lb == Loopback::Mac { "mac" } else { "phy" },
                    speed
                );
                match crate::kernel::net::with_nic(|d| d.selftest(lb, speed, 8)) {
                    Some(r) => print_selftest(uart, &what, &r),
                    None => uart.write_line("gmac: network stack not initialised"),
                }
            }
            "sweep" => {
                uart.write_line("gmac sweep: PHY loopback @1000, rows = PHY rx code, cols = MAC tx 0x00..0x7c step 4");
                let res = crate::kernel::net::with_nic(|d| {
                    d.sweep_delays(|rx, pass| {
                        let mut line = alloc::format!("gmac sweep rx={rx:2} ");
                        for &p in pass {
                            line.push(if p { '#' } else { '.' });
                        }
                        uart.write_line(&line);
                    })
                });
                match res {
                    Some(Some((tx, rx))) => uart.write_line(&alloc::format!(
                        "gmac sweep: applied tx={tx:#04x} phy-rx={rx} (runtime only; send these to bake as defaults)"
                    )),
                    Some(None) => uart.write_line(
                        "gmac sweep: NO passing point — not a delay problem (check `gmac selftest mac` and the clock line)",
                    ),
                    None => uart.write_line("gmac: network stack not initialised"),
                }
            }
            "delay" => {
                let Some(tx) = a0.and_then(parse_num).filter(|v| *v <= 0xFF) else {
                    uart.write_line(CONSOLE_USAGE);
                    return;
                };
                crate::drivers::cru_rk3588::gmac1_set_delays(tx as u8, 0, true, true);
                if let Some(rx) = a1.and_then(parse_num) {
                    if rx > 15 || !set_phy_rx_delay(rx as u16, false) {
                        uart.write_line("gmac: phy-rx must be 0..15 on a YT8531");
                        return;
                    }
                }
                uart.write_line(&alloc::format!(
                    "gmac: delay tx={tx:#04x} applied (runtime only)"
                ));
            }
            "speed" => {
                let Some(mode) = a0.and_then(parse_speed_mode) else {
                    uart.write_line(CONSOLE_USAGE);
                    return;
                };
                match crate::kernel::net::with_nic(|d| d.set_advertisement(mode)) {
                    Some(true) => uart.write_line(
                        "gmac: advertisement set, autonegotiation restarted — check `gmac diag` in ~3 s",
                    ),
                    _ => uart.write_line("gmac: MDIO write failed"),
                }
            }
            "mdio" | "ext" | "reg" => {
                let Some(r) = a0.and_then(parse_num) else {
                    uart.write_line(CONSOLE_USAGE);
                    return;
                };
                let v = a1.and_then(parse_num);
                let out = match sub {
                    "mdio" => mdio_rw(r, v.map(|x| x as u16)).map(u32::from),
                    "ext" => ext_rw(r as u16, v.map(|x| x as u16)).map(u32::from),
                    _ => reg_rw(r as usize, v),
                };
                match out {
                    Some(x) => uart.write_line(&alloc::format!("gmac {sub} {r:#x} = {x:#x}")),
                    None => uart.write_line(&alloc::format!(
                        "gmac {sub}: refused (range, alignment, PHY type or MDIO timeout)"
                    )),
                }
            }
            _ => uart.write_line(CONSOLE_USAGE),
        }
    }

    /// Probe GMAC1 and bring up the MAC + PHY. Defensive: every device wait
    /// is bounded, and any hard failure returns `None` so the caller falls
    /// back to "no network" instead of hanging the boot. A missing link
    /// (cable out) still returns `Some` — DHCP just won't find a lease.
    ///
    /// Prerequisite: `cru_rk3588::enable_all_peripherals()` has already run
    /// (clocks, pinmux, GRF, PHY reset). Touching the GMAC MMIO with gated
    /// clocks would stall the bus with no abort, so this ordering is a hard
    /// requirement, documented at `enable_gmac1`.
    pub fn probe() -> Option<GmacNet> {
        let base = GMAC1_BASE;
        let hz = crate::arch::aarch64::counter_frequency_hz();

        // 0. Reference clocks from the LIVE PLL rates (see gmac_clk_plan).
        //    Must precede the DMA reset: SWR completes only with the MAC's
        //    clocks running.
        clock_fixup();

        // 1. DMA soft reset (dwmac4_lib.c `dwmac4_dma_reset`: SWR bit, poll
        //    clear; Linux allows 1 s — we cap at 100 ms).
        w32(base, DMA_MODE, r32(base, DMA_MODE) | DMA_BUS_MODE_SWR);
        if !wait_bits_clear(base, DMA_MODE, DMA_BUS_MODE_SWR, hz / 10) {
            PROBE_STAGE.store(2, Ordering::Relaxed);
            return None;
        }

        // 2. Sanity: HW feature registers must look alive (a dead/unclocked
        //    block reads back 0xFFFF_FFFF or 0 on this SoC).
        let feat0 = r32(base, MAC_HW_FEATURE0);
        let feat1 = r32(base, MAC_HW_FEATURE1);
        if feat0 == 0 || feat0 == 0xFFFF_FFFF {
            PROBE_STAGE.store(3, Ordering::Relaxed);
            return None;
        }
        let (tx_fifo, rx_fifo) = fifo_sizes_from_hwfeat1(feat1);

        // 3. PHY presence: read ID1/ID2. All-zero / all-ones = MDIO pulled
        //    idle or no responder → unusable NIC.
        let id1 = mdio_read(base, PHY_ADDR, MII_PHYSID1)?;
        let id2 = mdio_read(base, PHY_ADDR, MII_PHYSID2)?;
        let phy_id = ((id1 as u32) << 16) | id2 as u32;
        PHY_ID_SEEN.store(phy_id, Ordering::Relaxed);
        if phy_id == 0 || phy_id == 0xFFFF_FFFF {
            PROBE_STAGE.store(4, Ordering::Relaxed);
            return None;
        }

        // 4. PHY init, per identified part.  5B revisions ship either an
        //    RTL8211F or a Motorcomm YT8531 (board 2026-11-20); vendor
        //    paged/extended writes only ever go to the part they were
        //    written for.
        let kind = phy_kind(phy_id);
        PHY_KIND.store(
            match kind {
                PhyKind::Generic => 0,
                PhyKind::Rtl8211f => 1,
                PhyKind::Yt8531 => 2,
            },
            Ordering::Relaxed,
        );
        let ok = match kind {
            PhyKind::Rtl8211f => phy_init(base),
            PhyKind::Yt8531 => yt8531_init(base),
            PhyKind::Generic => phy_advertise_and_restart(base),
        };
        if !ok {
            PROBE_STAGE.store(4, Ordering::Relaxed);
            return None;
        }

        // 5. Wait for link (bounded ~5 s; autoneg at gigabit takes a while).
        //    Link-down is fine — the net stack still gets a device and DHCP
        //    simply times out.
        let _ = phy_wait_link(base, hz * 5);
        let link = phy_link_info(base);

        // 6. MAC address (KEYS-13, 2026-09-29): override > core > seed-derived
        //    > shared fallback.  The seed-derived LAA is stable per device
        //    and unique per provisioned seed; only seedless dev builds fall
        //    back to the shared address (boot log + `gmac` show the source).
        let mac = {
            let hardware =
                mac_addr_from_regs(r32(base, MAC_ADDRESS0_HIGH), r32(base, MAC_ADDRESS0_LOW));
            let override_mac = option_env!("NEXUSAI_GMAC_MAC").and_then(parse_mac);
            let seed_derived = if crate::kernel::key_hierarchy::require_provisioned_seed().is_ok() {
                let mut k = crate::kernel::key_hierarchy::derive_key_32(b"nexusai-gmac1-mac-v1");
                let mac = laa_from_digest([k[0], k[1], k[2], k[3], k[4], k[5]]);
                k.fill(0);
                Some(mac)
            } else {
                None
            };
            let (mac, source) = select_mac(override_mac, hardware, seed_derived, FALLBACK_MAC);
            if source != MacSource::Hardware {
                let (h, l) = mac_addr_to_regs(mac);
                w32(base, MAC_ADDRESS0_HIGH, h);
                w32(base, MAC_ADDRESS0_LOW, l);
            }
            MAC_SOURCE.store(source as u8, Ordering::Relaxed);
            mac
        };

        // 7. Descriptor rings: hand every RX buffer to the DMA, leave all TX
        //    descriptors CPU-owned (OWN = 0).
        unsafe {
            for i in 0..RX_RING_SIZE {
                let buf_addr = core::ptr::addr_of!(RX_BUFS[i].data) as *const u8 as usize;
                let words = rx_desc_encode(buf_addr as u64);
                RX_RING.descs[i] = Desc {
                    d0: words[0],
                    d1: words[1],
                    d2: words[2],
                    d3: words[3],
                };
            }
            for i in 0..TX_RING_SIZE {
                TX_RING.descs[i] = Desc::zeroed();
            }
            let rx_ring_addr = core::ptr::addr_of!(RX_RING) as usize;
            let tx_ring_addr = core::ptr::addr_of!(TX_RING) as usize;
            crate::arch::aarch64::flush_data_cache_range(
                rx_ring_addr,
                rx_ring_addr + core::mem::size_of::<RxRing>(),
            );
            crate::arch::aarch64::flush_data_cache_range(
                tx_ring_addr,
                tx_ring_addr + core::mem::size_of::<TxRing>(),
            );

            // 8. DMA engine config.
            //    SysBus: mixed burst + BLEN 4/8/16 (5B DTS snps,mixed-burst /
            //    snps,blen = <0 0 0 0 16 8 4>) + AXI wr/rd outstanding limits
            //    from snps,axi-config (wr_osr_lmt=4, rd_osr_lmt=8), all in
            //    DMA_SYS_BUS_MODE as dwmac4_dma_axi does.
            w32(
                base,
                DMA_SYS_BUS_MODE,
                DMA_SYS_BUS_MB | DMA_AXI_BLEN_4_8_16 | DMA_AXI_WR_OSR_LMT | DMA_AXI_RD_OSR_LMT,
            );
            //    Mask all DMA/MAC interrupts — this driver is purely polled
            //    (the net stack polls from the scheduler at ~20 Hz).
            w32(base, DMA_CH0_INTERRUPT_ENABLE, 0);
            w32(base, MAC_INTERRUPT_ENABLE, 0);
            //    Channel 0: PBL 8 both directions, OSP on TX; RBSZ holds the
            //    RX buffer size in bytes at bits [14:1] (dwmac4_dma.c
            //    `dwmac4_set_bfsize` + DMA_RBSZ_MASK).
            w32(base, DMA_CH0_CONTROL, 0);
            w32(base, DMA_CH0_TX_CONTROL, DMA_CONTROL_OSP | (8 << 16));
            w32(
                base,
                DMA_CH0_RX_CONTROL,
                (8 << 16) | ((RX_BUF_SIZE as u32) << 1),
            );
            //    Ring base + length (len field = entries - 1).
            w32(base, DMA_CH0_TXDESC_LIST_ADDRESS_HI, 0);
            w32(base, DMA_CH0_TXDESC_LIST_ADDRESS, tx_ring_addr as u32);
            w32(base, DMA_CH0_RXDESC_LIST_ADDRESS_HI, 0);
            w32(base, DMA_CH0_RXDESC_LIST_ADDRESS, rx_ring_addr as u32);
            w32(base, DMA_CH0_TXDESC_RING_LENGTH, (TX_RING_SIZE - 1) as u32);
            w32(base, DMA_CH0_RXDESC_RING_LENGTH, (RX_RING_SIZE - 1) as u32);
            //    RX tail = one past the last descriptor (all slots valid).
            w32(
                base,
                DMA_CH0_RXDESC_TAIL_POINTER,
                (rx_ring_addr + RX_RING_SIZE * 16) as u32,
            );

            // 9. MTL: single queue, store-and-forward both ways, queue size
            //    from the decoded FIFO (dwmac4_dma.c `*_chan_op_mode`).
            w32(
                base,
                MTL_TXQ0_OPERATION_MODE,
                MTL_OP_MODE_TSF | MTL_OP_MODE_TXQEN | (mtl_queue_size_field(tx_fifo) << 16),
            );
            w32(
                base,
                MTL_RXQ0_OPERATION_MODE,
                MTL_OP_MODE_RSF | (mtl_queue_size_field(rx_fifo) << 20),
            );

            // 10. MAC core: GMAC_CORE_INIT baseline (jabber disable, burst
            //     enable, DCRS) + full duplex + speed bits; perfect filter on
            //     MAC0 (preprogrammed above) + broadcast for ARP/DHCP —
            //     mainline dwmac4_set_filter's no-list case (SVC 2026-09-29;
            //     `gmac filter promisc` restores RA).  board-verify.
            // RX queue 0 on (DCB/generic), as stmmac_mac_enable_rx_queues.
            w32(base, MAC_RXQ_CTRL0, RXQ0_ENABLE_DCB);
            w32(base, MAC_PACKET_FILTER, super::packet_filter_value(false));
            FILTER_READY.store(true, core::sync::atomic::Ordering::Release);
            w32(
                base,
                MAC_CONFIGURATION,
                GMAC_CORE_INIT_BASE | GMAC_CONFIG_DM,
            );
        }

        // 11. Speed-specific MAC/GRF programming once the link is known.
        let mut dev = GmacNet {
            mac,
            base,
            tx_next: 0,
            tx_dirty: 0,
            rx_next: 0,
            link,
            speed: SpeedRecovery::new(),
        };
        apply_link_speed(base, link);

        // 12. Start the engines: DMA TX/RX then MAC TE/RE
        //     (dwmac4_dma_start_tx/rx + stmmac_dwmac4_set_mac order).
        w32(
            base,
            DMA_CH0_TX_CONTROL,
            r32(base, DMA_CH0_TX_CONTROL) | DMA_CONTROL_ST,
        );
        w32(
            base,
            DMA_CH0_RX_CONTROL,
            r32(base, DMA_CH0_RX_CONTROL) | DMA_CONTROL_SR,
        );
        w32(
            base,
            MAC_CONFIGURATION,
            r32(base, MAC_CONFIGURATION) | GMAC_CONFIG_TE | GMAC_CONFIG_RE,
        );

        PROBE_STAGE.store(1, Ordering::Relaxed);
        let _ = &mut dev;
        Some(dev)
    }

    /// Last known link state without touching the PHY (set at probe, refresh
    /// via `GmacNet::link_status`).
    pub fn probe_stage() -> u32 {
        PROBE_STAGE.load(Ordering::Relaxed)
    }

    /// Live PHY link state (one MDIO read), or `None` before a successful
    /// probe.  Feeds the `media:` line of `ifconfig`.
    pub fn link_now() -> Option<LinkInfo> {
        (PROBE_STAGE.load(Ordering::Relaxed) == 1).then(|| phy_link_info(GMAC1_BASE))
    }

    /// Where the programmed MAC came from (KEYS-13).
    pub fn mac_source() -> MacSource {
        MacSource::from_u8(MAC_SOURCE.load(Ordering::Relaxed))
    }

    /// Ring/counter diagnostics for the CLI, mirroring
    /// `net_virtio::write_queue_diagnostics`.
    pub fn write_ring_diagnostics(uart: &mut crate::drivers::uart::Uart) {
        uart.write_line(&alloc::format!(
            "gmac1: probe_stage={} phy_id=0x{:x} tx_submits={} tx_ring_full={} rx_frames={} rx_dropped={} mdio_timeouts={} dma_ch0_status=0x{:x} mac_source={}",
            PROBE_STAGE.load(Ordering::Relaxed),
            PHY_ID_SEEN.load(Ordering::Relaxed),
            TX_SUBMITS.load(Ordering::Relaxed),
            TX_RING_FULL.load(Ordering::Relaxed),
            RX_FRAMES.load(Ordering::Relaxed),
            RX_DROPPED.load(Ordering::Relaxed),
            MDIO_TIMEOUTS.load(Ordering::Relaxed),
            r32(GMAC1_BASE, DMA_CH0_STATUS),
            MacSource::from_u8(MAC_SOURCE.load(Ordering::Relaxed)).label(),
        ));
        // Live PHY + MAC speed view (2026-11-20, YT8531 bring-up): the PHY's
        // negotiated mode next to what MAC_Configuration is clocked for — a
        // mismatch (phy 100, mac 1000) means TX leaves at the wrong rate.
        if PROBE_STAGE.load(Ordering::Relaxed) == 1 {
            let link = phy_link_info(GMAC1_BASE);
            let cfg = r32(GMAC1_BASE, MAC_CONFIGURATION);
            let mac_speed = match (cfg & GMAC_CONFIG_PS != 0, cfg & GMAC_CONFIG_FES != 0) {
                (false, _) => 1000,
                (true, true) => 100,
                (true, false) => 10,
            };
            uart.write_line(&alloc::format!(
                "gmac1: phy={} link={} phy_speed={} duplex={} mac_speed={} mac_duplex={}",
                match current_phy_kind() {
                    PhyKind::Rtl8211f => "rtl8211f",
                    PhyKind::Yt8531 => "yt8531",
                    PhyKind::Generic => "generic-c22",
                },
                if link.up { "up" } else { "down" },
                link.speed_mbps,
                if link.full_duplex { "full" } else { "half" },
                mac_speed,
                if cfg & GMAC_CONFIG_DM != 0 {
                    "full"
                } else {
                    "half"
                },
            ));
            let st = SPEED_STATE.load(Ordering::Relaxed);
            uart.write_line(&alloc::format!(
                "gmac1: speed-select={} best_common={} retries_used={}/{} renegotiations={}",
                if st & 1 != 0 { "manual" } else { "auto" },
                st >> 16,
                (st >> 8) & 0xFF,
                SPEED_RETRY_DELAYS_S.len(),
                SPEED_RETRIES.load(Ordering::Relaxed),
            ));
            // Raw negotiation registers (C22: BMCR, BMSR, ANAR, ANLPAR,
            // GBCR, GBSR) + the vendor status word, and the MAC/GRF words
            // that gate the data path — one line to tell a negotiation
            // fault from a MAC/clock fault.
            let rd = |r: u32| mdio_read(GMAC1_BASE, PHY_ADDR, r).map_or(-1, i32::from);
            let ssr = match current_phy_kind() {
                PhyKind::Yt8531 => rd(YTPHY_SPECIFIC_STATUS),
                _ => -1,
            };
            uart.write_line(&alloc::format!(
                "gmac1: phy-regs bmcr={:#06x} bmsr={:#06x} anar={:#06x} anlpar={:#06x} gbcr={:#06x} gbsr={:#06x} ssr={:#06x}",
                rd(MII_BMCR), rd(MII_BMSR), rd(MII_ANAR), rd(0x05), rd(MII_GBCR), rd(0x0A), ssr,
            ));
            let (con0, clk1, con7, con9) = crate::drivers::cru_rk3588::gmac1_grf_readback();
            uart.write_line(&alloc::format!(
                "gmac1: mac-regs cfg={:#010x} rxq_ctrl0={:#x} debug={:#010x} grf con0={:#06x} clk_con1={:#06x} sys con7={:#06x} con9={:#06x}",
                cfg,
                r32(GMAC1_BASE, MAC_RXQ_CTRL0),
                r32(GMAC1_BASE, MAC_DEBUG),
                con0 & 0xFFFF, clk1 & 0xFFFF, con7 & 0xFFFF, con9 & 0xFFFF,
            ));
            uart.write_line(&alloc::format!(
                "gmac1: mmc tx_frames={} tx_underflow={} tx_carrier_err={} rx_frames={} rx_crc_err={} rx_runt={} mtl txq_dbg={:#x} rxq_dbg={:#x}",
                r32(GMAC1_BASE, MMC_TX_FRAMECOUNT_GB),
                r32(GMAC1_BASE, MMC_TX_UNDERFLOW_ERROR),
                r32(GMAC1_BASE, MMC_TX_CARRIER_ERROR),
                r32(GMAC1_BASE, MMC_RX_FRAMECOUNT_GB),
                r32(GMAC1_BASE, MMC_RX_CRC_ERROR),
                r32(GMAC1_BASE, MMC_RX_RUNT_ERROR),
                r32(GMAC1_BASE, MTL_TXQ0_DEBUG),
                r32(GMAC1_BASE, MTL_RXQ0_DEBUG),
            ));
        }
        write_clock_report(uart);
    }
}

#[cfg(target_os = "none")]
pub use hw::{
    console, link_now, mac_source, probe, probe_stage, set_promiscuous, write_ring_diagnostics,
    GmacNet,
};
