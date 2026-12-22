//! Per-board hardware tables (2026-12-16).  PURE LEAF: no MMIO, no `alloc`,
//! no kernel imports, so the host test crates mount it with `#[path]`.
//!
//! Why: drivers hard-coded the Orange Pi 5B's pins, buses and addresses and
//! then grew `#[cfg(feature = "board-...")]` exceptions for every other
//! board.  All of the Orange Pi 5 Plus bring-up faults of 2026-12-16 came
//! from that: the 5B's I2C6-M3 mux stole the 5 Plus USB-C VBUS enable
//! (`GPIO4_B0`) and HDMI0 `tx_on` (`GPIO4_B1`), the codec sat on another bus and
//! address, and the HDMI-RX pinmux was written to a wrong block.  Owner
//! decision the same day: the board facts come from ONE place, the board's
//! mainline Linux device tree, read on the HOST by
//! `tools/gen_board_desc.py` into one generated Rust table per board
//! (`orangepi_*.rs` here, DO NOT EDIT).  `make lint-boards` (pre-commit +
//! CI) fails when a table and its DTB disagree.  Nothing parses a device
//! tree on the device.
//!
//! Rules (IEC 62304 5.5.2 / 8.1.2 configuration items, SOC 2 CC8.1):
//! * never invent a pin: every value comes from a DTB in `assets/boards/`
//!   (sha256 in `SOURCES.md` there), a cited upstream supplement in
//!   `assets/boards/supplements.json`, or - AI Station only, which has no
//!   mainline DT - the values the drivers used before this table existed;
//! * a fact the DT does not state is `None` / empty, and the driver that
//!   would need it skips cleanly;
//! * GPIO polarity is the Linux one: `Gpio::active_low` is the specifier
//!   flag (or, for `regulator-fixed`, the absence of `enable-active-high`,
//!   Linux `of_gpio_flags_quirks`), and drivers say what LOGICAL value they
//!   want; `Gpio::physical` turns it into the pad level.
//!
//! Guide: docs/development/board-tables.md.

#[rustfmt::skip]
pub mod orangepi_5;
#[rustfmt::skip]
pub mod orangepi_5_plus;
#[rustfmt::skip]
pub mod orangepi_5_ultra;
#[rustfmt::skip]
pub mod orangepi_5b;
pub mod orangepi_ai_station;

/// IOC register block (`PMU1_IOC` at +0x0000, `PMU2_IOC` at +0x4000, `BUS_IOC` at
/// +0x8000; mainline `rk3588-base.dtsi` `ioc: syscon@fd5f0000`).
pub const IOC_BASE: usize = 0xFD5F_0000;
/// `BUS_IOC` offset within the IOC block (GPIO1..GPIO4 iomux).
pub const BUS_IOC: usize = 0x8000;

/// One pad and the iomux function the board's pinctrl gives it.
/// `pin` is 0..=31 within the bank: A0..A7 = 0..7, B = 8..15, C = 16..23,
/// D = 24..31 (`RK_PA0`.. in dt-bindings/pinctrl/rockchip.h).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pad {
    pub bank: u8,
    pub pin: u8,
    pub func: u8,
}

impl Pad {
    pub const fn new(bank: u8, pin: u8, func: u8) -> Self {
        Self { bank, pin, func }
    }

    /// The one `BUS_IOC` write that muxes this pad (banks 1-4), see
    /// [`bus_ioc_iomux`].  `None` for GPIO0.
    pub const fn bus_ioc(self) -> Option<(usize, u32)> {
        bus_ioc_iomux(self.bank, self.pin, self.func)
    }

    pub const fn domain(self) -> IocDomain {
        ioc_domain(self.bank, self.pin)
    }
}

/// One GPIO line as a DT `<&gpioN pin flags>` specifier states it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gpio {
    pub bank: u8,
    pub pin: u8,
    /// `GPIO_ACTIVE_LOW` (specifier flag bit 0), or for a `regulator-fixed`
    /// enable: no `enable-active-high` property.
    pub active_low: bool,
}

impl Gpio {
    pub const fn new(bank: u8, pin: u8, active_low: bool) -> Self {
        Self {
            bank,
            pin,
            active_low,
        }
    }

    /// Pad level for the Linux logical value `logical` (what
    /// `gpiod_set_value(.., logical)` would drive): `logical XOR active_low`.
    pub const fn physical(self, logical: bool) -> bool {
        logical != self.active_low
    }

    /// The pad muxed to GPIO (`RK_FUNC_GPIO` = 0).
    pub const fn pad(self) -> Pad {
        Pad::new(self.bank, self.pin, 0)
    }
}

/// A `regulator-fixed` switched by one GPIO.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Regulator {
    pub name: &'static str,
    /// Logical 1 = rail on (the polarity is in `active_low`).
    pub enable: Gpio,
    /// `startup-delay-us`, 0 when the DT gives none.
    pub startup_us: u32,
}

/// Where a table came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Generated from `assets/boards/<file>` with this sha256.
    Dtb {
        file: &'static str,
        sha256: &'static str,
    },
    /// Written by hand: no mainline DT exists.  `from` says what it copies.
    HandWritten { from: &'static str },
    /// No board feature selected: every block absent.
    None,
}

/// An HDMI TX port (`rockchip,rk3588-dw-hdmi-qp`, enabled in the DT).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HdmiTx {
    /// 0 = hdmi@fde80000, 1 = hdmi@fdea0000.
    pub id: u8,
    /// The node's `pinctrl-0` (cec, hpd, scl, sda, ...).
    pub pads: &'static [Pad],
    /// `frl-enable-gpios`: asserted for HDMI 2.1 FRL, DEASSERTED for
    /// HDMI 1.4/2.0 TMDS (binding rockchip,rk3588-dw-hdmi-qp.yaml).  It
    /// biases the data-line level shifter; mainline drives logical 0 because
    /// FRL is unsupported, and so do we.
    pub frl_enable: Option<Gpio>,
    /// VOP2 video port driving it (the DT `vpN_out_hdmiN` endpoint).
    pub vp: Option<u8>,
}

/// The HDMI receiver (`rockchip,rk3588-hdmirx-ctrler`, RK3588 non-S only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HdmiRx {
    pub pads: &'static [Pad],
    /// `hpd-gpios`: the source's +5 V detect (mainline `snps_hdmirx`
    /// `detect_5v_gpio`); logical 1 = +5 V present.
    pub det_5v: Option<Gpio>,
}

/// RK3588 `PCIe` controllers, keyed by their `apb` register block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcieCtl {
    /// pcie@fe150000, 4 lanes, `PCIe` 3.0 PHY.
    Pcie3x4,
    /// pcie@fe160000, 2 lanes, `PCIe` 3.0 PHY.
    Pcie3x2,
    /// pcie@fe170000, 1 lane, combo PHY.
    Pcie2x1l0,
    /// pcie@fe180000, 1 lane, combo PHY.
    Pcie2x1l1,
    /// pcie@fe190000, 1 lane, combo PHY.
    Pcie2x1l2,
}

/// The PHY a `PCIe` controller's `phys` names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PciePhy {
    /// Naneng combo PHY N (phy@fee00000 = 0, fee10000 = 1, fee20000 = 2).
    Combo(u8),
    /// The Synopsys `PCIe` 3.0 PHY at phy@fee80000.
    Pcie30,
}

/// One enabled `PCIe` controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pcie {
    pub ctl: PcieCtl,
    pub phy: PciePhy,
    /// `reset-gpios` (PERST#).  Rockchip DTs flag it `ACTIVE_HIGH` and
    /// pcie-dw-rockchip.c drives logical 0 = held in reset, 1 = released.
    pub perst: Option<Gpio>,
    /// `vpcie3v3-supply` when it is a GPIO-switched regulator-fixed.
    pub supply: Option<Regulator>,
    /// `compatible` of an endpoint node under the root port, when the DT
    /// names one (soldered devices only; slots are found by enumeration).
    pub endpoint: Option<&'static str>,
}

/// A device on an I2C controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct I2cDev {
    /// Controller number (`/aliases` i2cN).
    pub bus: u8,
    /// The controller's `pinctrl-0`.
    pub bus_pads: &'static [Pad],
    /// 7-bit address (`reg`).
    pub addr: u8,
    /// `interrupts` on a GPIO bank, as a GPIO (level/edge low = active low).
    pub int: Option<Gpio>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecKind {
    Es8388,
    Es8316,
}

/// Which side of the I2S link drives BCLK and LRCK (2026-12-16).  The
/// `simple-audio-card` rule (mainline simple-card-utils.c
/// `simple_util_parse_daifmt`): the card's `bitclock-master` /
/// `frame-master` phandles name the codec or the cpu sub-node; with neither
/// at card level, the codec sub-node's legacy `bitclock-master` /
/// `frame-master` flags decide; with none at all the codec is the consumer
/// (soc-core.c `snd_soc_daifmt_clock_provider_from_bitmap` default
/// `SND_SOC_DAIFMT_CBC_CFC`), i.e. the CPU is the master.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockMaster {
    /// The `SoC`'s I2S controller drives BCLK/LRCK (`I2S_CKR_MSS_MASTER`).
    Cpu,
    /// The codec drives them; the I2S controller runs as slave.
    Codec,
}

/// `rockchip,trcm-sync-tx-only` / `-rx-only` on the I2S node (binding
/// rockchip,i2s-tdm.yaml): RX and TX share one clock pair.  Mainline
/// `rockchip_i2s_tdm.c` programs it into `I2S_CKR` TRCM [29:28] at probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trcm {
    /// Neither property: TX and RX have their own clocks (`TRCM_TXRX` = 0).
    Independent,
    /// `rockchip,trcm-sync-tx-only` (`TRCM_TXONLY` = 1).
    TxOnly,
    /// `rockchip,trcm-sync-rx-only` (`TRCM_RXONLY` = 2).
    RxOnly,
}

/// The I2S controller a `simple-audio-card` joins to the codec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct I2sLink {
    /// Controller base (i2s@fe470000 = I2S0, fe480000 = I2S1, ...).
    pub base: usize,
    pub pads: &'static [Pad],
    /// `rockchip,i2s-tx-route` / `rockchip,i2s-rx-route` (empty = none:
    /// the binding's default, lanes mapped one-to-one).
    pub tx_route: &'static [u8],
    pub rx_route: &'static [u8],
    /// Who drives BCLK/LRCK on this link, from the sound card.
    pub clock_master: ClockMaster,
    pub trcm: Trcm,
    /// The node's `interrupts` = `<GIC_SPI n ...>`: `n` (`None` = the DT
    /// names none).  GIC interrupt id = 32 + n, see [`I2sLink::gic_irq`].
    pub irq_spi: Option<u16>,
}

impl I2sLink {
    /// GIC interrupt id of the controller (SPI n = id 32 + n, `GICv3`).
    pub const fn gic_irq(&self) -> Option<u32> {
        match self.irq_spi {
            Some(n) => Some(32 + n as u32),
            None => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Codec {
    pub kind: CodecKind,
    pub compatible: &'static str,
    pub dev: I2cDev,
    pub i2s: Option<I2sLink>,
    /// `simple-audio-card,hp-det-gpios`.
    pub hp_det: Option<Gpio>,
    /// `enable-gpios` of the `simple-audio-amplifier` in the card's
    /// `aux-devs` whose `<prefix> OUTL`/`OUTR` the card's `routing` feeds to
    /// a `Headphone` widget (2026-12-16).  Linux (simple-amplifier.c)
    /// drives it to logical 1 when DAPM powers that path, 0 otherwise; an
    /// amplifier in `aux-devs` that no route reaches stays off in Linux, so
    /// it is `None` here too.
    pub hp_amp: Option<Gpio>,
}

/// FUSB302 Type-C controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypeC {
    pub dev: I2cDev,
    /// `vbus-supply` (the port's 5 V source switch).
    pub vbus: Option<Regulator>,
}

/// A Bluetooth controller on a UART (`serial@.../bluetooth`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bluetooth {
    /// UART number (`/aliases` serialN).
    pub uart: u8,
    pub compatible: &'static str,
    pub shutdown: Option<Gpio>,
    pub device_wakeup: Option<Gpio>,
    pub host_wakeup: Option<Gpio>,
}

/// The MDIO PHY behind a GMAC (`phy-handle`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EthPhy {
    pub addr: u8,
    pub reset: Option<Gpio>,
    pub reset_assert_us: u32,
    pub reset_deassert_us: u32,
}

/// An enabled on-SoC GMAC (`rockchip,rk3588-gmac`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gmac {
    /// 0 = ethernet@fe1b0000, 1 = ethernet@fe1c0000.
    pub id: u8,
    pub phy_mode: &'static str,
    pub clock_in_out: &'static str,
    pub pads: &'static [Pad],
    pub tx_delay: Option<u8>,
    pub rx_delay: Option<u8>,
    pub phy: Option<EthPhy>,
}

/// How the board reaches wired Ethernet, as far as its DT says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ethernet {
    /// On-SoC GMAC + external PHY.
    Gmac(Gmac),
    /// No GMAC; `PCIe` controllers are enabled.  A NIC on them is found by
    /// enumeration - the DT names none (5 Plus / 5 Ultra RTL8125).
    PcieOnly,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbPort {
    Otg,
    Host,
}

/// A USB2 PHY port whose `vbus-supply` / `phy-supply` is GPIO-switched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsbVbus {
    /// usb2phy N (GRF fd5d0000 = 0, fd5d4000 = 1, fd5d8000 = 2, fd5dc000 = 3).
    pub phy: u8,
    pub port: UsbPort,
    pub supply: Regulator,
}

/// Everything the drivers need to know about one board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Board {
    pub name: &'static str,
    pub model: &'static str,
    pub compatible: &'static str,
    pub source: Source,
    pub hdmi_tx: &'static [HdmiTx],
    pub hdmi_rx: Option<HdmiRx>,
    pub pcie: &'static [Pcie],
    pub codec: Option<Codec>,
    pub typec: Option<TypeC>,
    pub rtc: Option<I2cDev>,
    /// The NPU core supply `vdd_npu_s0`: an RK8602 buck that
    /// `cru_rk3588::npu_rail_set_uv` programs with the mainline fan53555.c
    /// recipe (`fcs,suspend-voltage-selector = <1>`: active voltage reg
    /// 0x06).  2026-12-17: the 5B/5 have it on I2C2 (i2c2m0), the 5 Plus /
    /// 5 Ultra on I2C1 (i2c1m2); the driver used to hard-code I2C2, so the
    /// 5 Plus rail was never set and its NPU ran on the 900 MHz fallback.
    /// `None` = no rail control (the driver keeps the power-on voltage).
    pub vdd_npu: Option<I2cDev>,
    /// `rfkill-gpio` with `radio-type = "wlan"`: its `shutdown-gpios`.
    pub wlan_rfkill: Option<Gpio>,
    pub bluetooth: Option<Bluetooth>,
    pub gmac: Option<Gmac>,
    pub usb_vbus: &'static [UsbVbus],
}

impl Board {
    pub fn hdmi_tx(&self, id: u8) -> Option<&'static HdmiTx> {
        self.hdmi_tx.iter().find(|t| t.id == id)
    }

    pub fn pcie(&self, ctl: PcieCtl) -> Option<&'static Pcie> {
        self.pcie.iter().find(|p| p.ctl == ctl)
    }

    pub const fn ethernet(&self) -> Ethernet {
        match self.gmac {
            Some(g) => Ethernet::Gmac(g),
            None if !self.pcie.is_empty() => Ethernet::PcieOnly,
            None => Ethernet::None,
        }
    }
}

/// Which IOC block muxes a pad (mainline pinctrl-rockchip.c
/// `rk3588_set_mux`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IocDomain {
    /// `GPIO0_A0..GPIO0_B3`: `PMU1_IOC` (+0x0000).  No driver here maps it:
    /// a table pad in this range is REFUSED by the iomux helpers.
    Pmu1,
    /// `GPIO0_B4..GPIO0_D7`: `PMU2_IOC` (+0x4000 - 0xC), and for func >= 8 a
    /// route value 8 there plus the function in `BUS_IOC`.  Implemented by
    /// `drivers/iomux_rk3588.rs`; board-proven only for the i2c0m2 and
    /// i2c2m0 pads (2026-07 / 2026-11), so other GPIO0 pads are unverified.
    Pmu2,
    /// GPIO1..GPIO4: `BUS_IOC` only.
    Bus,
}

pub const fn ioc_domain(bank: u8, pin: u8) -> IocDomain {
    match (bank, pin) {
        (0, 0..=11) => IocDomain::Pmu1,
        (0, _) => IocDomain::Pmu2,
        _ => IocDomain::Bus,
    }
}

/// `BUS_IOC` iomux write for a GPIO1..GPIO4 pad: offset from [`IOC_BASE`]
/// `0x8000 + bank*0x20 + port*8 + (pin%8 >= 4 ? 4 : 0)` (port = pin/8; the
/// same as `(pin/4)*4`), 4-bit field at `(pin%4)*4`, hiword write-enable at
/// field+16 (mainline `rk3588_set_mux`: `reg += 0x8000`, `IOMUX_WIDTH_4BIT`).
/// `None` for GPIO0 (PMU IOC, see [`IocDomain`]) and out-of-range input.
pub const fn bus_ioc_iomux(bank: u8, pin: u8, func: u8) -> Option<(usize, u32)> {
    if bank == 0 || bank > 4 || pin > 31 || func > 15 {
        return None;
    }
    let port = (pin / 8) as usize;
    let high = if pin % 8 >= 4 { 4 } else { 0 };
    let off = BUS_IOC + bank as usize * 0x20 + port * 8 + high;
    let sh = (pin % 4) as u32 * 4;
    Some((off, (0xF << (sh + 16)) | ((func as u32) << sh)))
}

/// No board feature: every block absent, so every board-table driver path
/// skips.  Builds such as `make build-rk3588s` (generic RK3588S, no board).
pub static NONE: Board = Board {
    name: "none",
    model: "no board selected",
    compatible: "",
    source: Source::None,
    hdmi_tx: &[],
    hdmi_rx: None,
    pcie: &[],
    codec: None,
    typec: None,
    rtc: None,
    vdd_npu: None,
    wlan_rfkill: None,
    bluetooth: None,
    gmac: None,
    usb_vbus: &[],
};

/// The board this image is built for, chosen by board feature at compile
/// time.  When several board features are on, the precedence is the one the
/// drivers' cfg chains used before this table: 5B, then 5 Plus, then
/// 5 Ultra, then AI Station.  The plain Orange Pi 5 has no feature yet (its
/// table is host-tested only).  `const`, so drivers can fold a table value
/// into a `const` (e.g. an I2C address) with no runtime lookup.
pub const fn current() -> &'static Board {
    CURRENT
}

#[cfg(feature = "board-orangepi-5b")]
const CURRENT: &Board = &orangepi_5b::BOARD;
#[cfg(all(feature = "board-orangepi-5-plus", not(feature = "board-orangepi-5b")))]
const CURRENT: &Board = &orangepi_5_plus::BOARD;
#[cfg(all(
    feature = "board-orangepi-5-ultra",
    not(any(feature = "board-orangepi-5b", feature = "board-orangepi-5-plus"))
))]
const CURRENT: &Board = &orangepi_5_ultra::BOARD;
#[cfg(all(
    feature = "board-orangepi-ai-station",
    not(any(
        feature = "board-orangepi-5b",
        feature = "board-orangepi-5-plus",
        feature = "board-orangepi-5-ultra"
    ))
))]
const CURRENT: &Board = &orangepi_ai_station::BOARD;
#[cfg(not(any(
    feature = "board-orangepi-5b",
    feature = "board-orangepi-5-plus",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
)))]
const CURRENT: &Board = &NONE;

/// Every table, for host tests and diagnostics.
pub static ALL: [&Board; 5] = [
    &orangepi_5b::BOARD,
    &orangepi_5::BOARD,
    &orangepi_5_plus::BOARD,
    &orangepi_5_ultra::BOARD,
    &orangepi_ai_station::BOARD,
];
