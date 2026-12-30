//! RK3588 USB2 PHY (Innosilicon "inno-usb2") host-mode bring-up.
//!
//! The DWC3/xHCI controllers respond and `usb_dwc3::init()` succeeds, but a
//! plugged-in USB2 device is never sensed (PORTSC stays CCS=0) because the
//! USB2 PHY itself is not configured — the skeleton boot does no USB init and
//! DWC3 `init()` only clears the UTMI *suspend* bit inside the controller, not
//! the RK3588 USB2 PHY GRF state.
//!
//! This module performs the minimal, register-verified bring-up for the two
//! usbdrd3 DWC3 OTG ports (u2phy0/u2phy1), so a USB2 (HS/FS/LS) keyboard/mouse
//! can be detected WITHOUT bringing up the USBDP combo PHY. See the spec
//! `docs/superpowers/specs/2026-06-17-rk3588-usb2-phy-bringup.md` for the full
//! register map and citations (mainline `phy-rockchip-inno-usb2.c`, rk3588
//! DTS, U-Boot rk3588 USB patches — adversarially verified).
//!
//! All GRF writes use the Rockchip hiword convention: low 16 bits = value,
//! high 16 bits = per-bit write-enable mask. GRF syscons are always-on, so
//! these writes cannot stall on a gated clock.
#![allow(dead_code)]

use crate::kernel::memory;

// ── GRF base addresses (silicon-fixed; RK3588 TRM / mainline DTS) ───────────
/// USB2 PHY 0 GRF — serves usbdrd3 DWC3 OTG0 @ 0xFC00_0000.
const USB2PHY0_GRF: usize = 0xFD5D_0000;
/// USB2 PHY 1 GRF — serves usbdrd3 DWC3 OTG1 @ 0xFC40_0000.
const USB2PHY1_GRF: usize = 0xFD5D_4000;
/// USB2 PHY 2 GRF — host port; serves usb_host0_ehci/ohci @ 0xFC80/0xFC84_0000
/// (black USB2.0 Type-A). It does NOT serve usb_host2_xhci (blue USB3.0
/// Type-A @ 0xFCD0_0000): HOST2 is SuperSpeed-only, no USB2 PHY — see
/// `memory::RK3588_USB_HOST2_XHCI_BASE`.
const USB2PHY2_GRF: usize = 0xFD5D_8000;
/// USB2 PHY 3 GRF — host port; serves usb_host1_ehci/ohci @ 0xFC88/0xFC8C_0000.
const USB2PHY3_GRF: usize = 0xFD5D_C000;
/// usbdrd3 wrapper GRF — U3-disable / clock-mux control.
const USB3OTG_GRF: usize = 0xFD5A_C000;

// ── CRU soft-resets for the USB2 PHYs (rst-rk3588.c LUT, HIGH confidence) ────
// The APB/syscon reset must be DEASSERTED before the usb2phyN_grf syscon is
// writable; the PHY-core reset is pulsed around GRF power-up. Hiword convention:
// deassert = (1<<(bit+16)); assert = (1<<(bit+16)) | (1<<bit).
/// Main CRU SOFTRST_CON72 — holds the four USB2PHY APB/GRF resets.
const CRU_SOFTRST_CON72: usize = 0xFD7C_0B20;
/// PMU1CRU SOFTRST_CON04 — holds the four OTGPHY core resets.
const PMU1CRU_SOFTRST_CON04: usize = 0xFD7F_0A10;
/// PMU CLKGATE_CON04 — gates the shared USB2 PHY reference clock
/// (CLK_USB2PHY_HDPTXRXPHY_REF, id 672). In the PMU CRU (0xFD7F_0000), not the
/// main CRU. SET_TO_DISABLE: bit=0 enables, bit=1 gates. Enable = write
/// (1<<(7+16)) | (0<<7) = 0x0080_0000. Marked CLK_IS_CRITICAL in Linux.
const PMU_CLKGATE_CON04: usize = 0xFD7F_0810;
const USB2PHY_REF_CLK_ENABLE: u32 = 0x0080_0000;
/// APB-reset bits in CRU_SOFTRST_CON72: u2phy0=8, u2phy1=9, u2phy2=10, u2phy3=11.
const APB_RST_BIT_U2PHY0: u32 = 8;
const APB_RST_BIT_U2PHY1: u32 = 9;
const APB_RST_BIT_U2PHY2: u32 = 10;
const APB_RST_BIT_U2PHY3: u32 = 11;
/// PHY-core reset bits in PMU1CRU_SOFTRST_CON04: u2phy0=7, u2phy1=8, u2phy2=9, u2phy3=10.
const PHY_RST_BIT_U2PHY0: u32 = 7;
const PHY_RST_BIT_U2PHY1: u32 = 8;
const PHY_RST_BIT_U2PHY2: u32 = 9;
const PHY_RST_BIT_U2PHY3: u32 = 10;

// ── usbdrd3 wrapper GRF offsets + the PIPE→UTMI clock-switch value ──────────
// Disables the U3 (SuperSpeed) port and switches the usb3otg clock source from
// the default PIPE clk to UTMI clk, letting USB2 work with the USBDP combo PHY
// left uninitialised. Verbatim from the U-Boot rk3588 "Disable USB3OTG U3
// ports early" patch (writel(0xffff0188, ...)).
const USB3OTG0_CON1: usize = 0x001C;
const USB3OTG1_CON1: usize = 0x0034;
const USB3OTG_U2_ONLY: u32 = 0xFFFF_0188;

// ── inno-usb2 OTG-port field offsets (added to each u2phyN_grf base) ────────
/// phy_sus: bit 11. value 0 = active (out of suspend), 1 = suspended.
const OTG_PHY_SUS: usize = 0x000C;
/// Detection enable: ls_det b0, bvalid_det b1, disrise b5, disfall b6.
const OTG_DET_EN: usize = 0x0080;
/// UTMI status (read-only): bvalid b6, avalid b7, linestate b10:9.
const OTG_UTMI_STATUS: usize = 0x00C0;

/// Rockchip hiword-masked GRF write: data in [15:0], per-bit write-enable in
/// [31:16]. Independent writes to the same register never clobber each other.
/// For PHY tuning fields at bit positions >= 16, the effective position within
/// the 16-bit data field is (bitstart/bitend - 16).
const fn hiword(value: u32, bitstart: u32, bitend: u32) -> u32 {
    let eff_start = if bitstart >= 16 {
        bitstart - 16
    } else {
        bitstart
    };
    let eff_end = if bitend >= 16 { bitend - 16 } else { bitend };
    let full = if eff_end >= 15 {
        0xFFFF
    } else {
        (1u32 << (eff_end + 1)) - 1
    };
    let mask = full & !((1u32 << eff_start) - 1); // GENMASK(eff_end, eff_start)
    (mask << 16) | (value << eff_start)
}

// ── inno-usb2 HOST-port field offsets (u2phy2/u2phy3) ───────────────────────
// All hiword-masked. Values transcribed from mainline phy-rockchip-inno-usb2.c.
/// Host-port phy_sus: offset 0x0008 bit 2 (vs OTG-port 0x000C bit 11).
const HOST_PHY_SUS: usize = 0x0008;
/// Clear HOST phy_sus bit 2 → PHY active.
const HOST_PHY_SUS_RESUME: u32 = hiword(0, 2, 2); // 0x0004_0000
/// Deassert SIDDQ (power on analog block): offset 0x0008 data bit13 = 0.
const HOST_SIDDQ_DEASSERT: u32 = hiword(0, 13, 13); // 0x2000_0000
/// Suspend cfg (host opmode/termsel): offset 0x000C [20:16] = 0x14.
const HOST_SUSPEND_CFG_REG: usize = 0x000C;
const HOST_SUSPEND_CFG: u32 = hiword(0x14, 16, 20); // 0x001F_0014
/// HS DC voltage level +5.89%: offset 0x0004 [27:24] = 0x9.
const HOST_HS_DC_LEVEL_REG: usize = 0x0004;
const HOST_HS_DC_LEVEL: u32 = hiword(0x9, 24, 27); // 0x0F00_0900
/// HS pre-emphasis 2x: offset 0x0008 [20:19] = 0b10.
const HOST_PRE_EMPHASIS: u32 = hiword(0b10, 19, 20); // 0x0018_0010
/// ls_det_en: offset 0x0080 bit0 = 1 (enable linestate/connect detect).
const HOST_LS_DET_EN_REG: usize = 0x0080;
const HOST_LS_DET_ENABLE: u32 = hiword(1, 0, 0); // 0x0001_0001
/// ls_det_clr: offset 0x0088 bit0 = 1 (W1C clear stale status).
const HOST_LS_DET_CLR_REG: usize = 0x0088;
const HOST_LS_DET_CLR: u32 = hiword(1, 0, 0); // 0x0001_0001
/// utmi_ls linestate readback: offset 0x00C0 bits[10:9].
const HOST_UTMI_STATUS: usize = 0x00C0;

/// Decode linestate from host UTMI status register (bits [10:9]).
/// 0 = SE0/no device, 1 = J/FS, 2 = K/LS, 3 = SE1.
#[inline]
fn host_linestate(utmi: u32) -> u32 {
    (utmi >> 9) & 3
}

// Pre-computed hiword writes (value | (mask << 16)):
/// Clear OTG phy_sus bit 11 → PHY active. (0 << 11) | (1 << (11+16)).
const PHY_SUS_RESUME: u32 = 0x0800_0000;
/// Clear HOST phy_sus bit 2 → PHY active. Alias for HOST_PHY_SUS_RESUME.
const PHY_SUS_RESUME_HOST: u32 = HOST_PHY_SUS_RESUME;
/// Enable ls/bvalid/disrise/disfall detection. bits {0,1,5,6} = 0x63.
const DET_EN_ALL: u32 = 0x0063_0063;

#[inline]
unsafe fn w32(addr: usize, val: u32) {
    (addr as *mut u32).write_volatile(val);
}

#[inline]
unsafe fn r32(addr: usize) -> u32 {
    (addr as *const u32).read_volatile()
}

/// Spin roughly `us` microseconds via the architected counter.
fn delay_us(us: u64) {
    let freq = crate::arch::aarch64::counter_frequency_hz();
    if freq == 0 {
        for _ in 0..(us as usize).saturating_mul(200) {
            core::hint::spin_loop();
        }
        return;
    }
    // round up: cycles = ceil(freq * us / 1_000_000)
    let cycles = (freq.saturating_mul(us) + 999_999) / 1_000_000;
    crate::arch::aarch64::wait_cycles(cycles.max(1));
}

/// Deassert a CRU soft-reset bit (release from reset). Hiword write-enable.
unsafe fn cru_reset_deassert(addr: usize, bit: u32) {
    w32(addr, 1u32 << (bit + 16));
}

/// Assert a CRU soft-reset bit (hold in reset). Hiword write-enable.
unsafe fn cru_reset_assert(addr: usize, bit: u32) {
    w32(addr, (1u32 << (bit + 16)) | (1u32 << bit));
}

/// Switch on every GPIO-gated supply the board table lists for a HOST port
/// (2026-12-19, called on `bt-usb` builds only; BOARD-UNVERIFIED).  The
/// table comes from the board's mainline device tree (`phy-supply` of a
/// `u2phyN_host` node), and the same pin is driven once however many ports
/// name it.  OTG supplies are deliberately left out: on the 5B the Type-C
/// rail belongs to the role service (`usb_role_svc`, the VBUS rule).
///
/// Why Bluetooth needs it on the Orange Pi 5 Plus: the device tree's
/// `vcc5v0_usb20` (GPIO3_B7, active high) is, per the schematic (V1.3.1
/// sheets 19 and 25, `USB_HUB_PWREN_H`), the enable of the switch feeding
/// the GL3523 hub and the USB 3 Type-A sockets.  With the pin at its reset
/// pull-down the hub has no power, so nothing behind it - the M.2 card's
/// Bluetooth half included - ever appears on the xHCI.  Level first, then
/// direction, so the pin never drives low on the way.
#[cfg(all(feature = "bt-usb", feature = "soc-rk3588"))]
pub fn enable_host_port_supplies(uart: &mut crate::drivers::uart::Uart) {
    use crate::boards::UsbPort;
    use crate::drivers::gpio_rk3588 as gpio;
    let table = crate::boards::current().usb_vbus;
    for (i, v) in table.iter().enumerate() {
        if v.port != UsbPort::Host {
            continue;
        }
        let g = v.supply.enable;
        let seen = table[..i]
            .iter()
            .any(|o| o.port == UsbPort::Host && o.supply.enable == g);
        if seen {
            continue;
        }
        crate::drivers::cru_rk3588::mux_gpio(g);
        let pin = gpio::GpioPin::new(g.bank, g.pin);
        gpio::write_pin(pin, g.physical(true));
        gpio::set_direction(pin, gpio::Direction::Output);
        if v.supply.startup_us != 0 {
            delay_us(u64::from(v.supply.startup_us));
        }
        uart.write(b"nexusai: usb host supply on (");
        uart.write(v.supply.name.as_bytes());
        uart.write(b", GPIO");
        uart.write_dec(u32::from(g.bank));
        uart.write(b" pin ");
        uart.write_dec(u32::from(g.pin));
        uart.write_line(")");
    }
}

/// What `bt status` prints when no hub was found (2026-12-30): is the PHY of
/// the OTG1 xHCI powered down, the line state it sees (0 = nothing
/// attached), and the pad level of the first host supply's enable pin.  Reads only.
#[cfg(all(feature = "bt-usb", feature = "soc-rk3588"))]
pub fn hub_path_state() -> (bool, u32, Option<bool>) {
    use crate::boards::UsbPort;
    use crate::drivers::gpio_rk3588 as gpio;
    // SAFETY: always-on GRF syscon, released from reset by `bring_up_otg`.
    let (con2, utmi) = unsafe {
        (
            r32(USB2PHY1_GRF + HOST_PHY_SUS),
            r32(USB2PHY1_GRF + OTG_UTMI_STATUS),
        )
    };
    let supply = crate::boards::current()
        .usb_vbus
        .iter()
        .find(|v| v.port == UsbPort::Host)
        .map(|v| {
            let g = v.supply.enable;
            crate::drivers::cru_rk3588::enable_gpio_bank(g.bank);
            gpio::read_pin(gpio::GpioPin::new(g.bank, g.pin)) == g.physical(true)
        });
    (con2 & (1 << 13) != 0, host_linestate(utmi), supply)
}

/// Orange Pi 5B: switch on the GPIO-gated 5 V VBUS supply of the usbdrd3
/// OTG0 port (`vbus_typec` regulator in the vendor DT: GPIO3_C0,
/// enable-active-high). The vendor kernel drives this via the regulator
/// framework; bare-metal must set the pin explicitly — after a full power
/// cycle it resets low and a plugged device gets no power at all (optical
/// LED dark, PORTSC CCS never asserts). The blue Type-A host port is fed
/// straight from always-on vcc5v0_sys and needs nothing. Idempotent.
#[cfg(feature = "board-orangepi-5b")]
pub fn enable_otg_vbus(uart: &mut crate::drivers::uart::Uart) {
    use crate::drivers::gpio_rk3588 as gpio;
    // Pinmux GPIO3_C0 to plain GPIO: BUS_IOC (0xFD5F_8000) GPIO3C_L (+0x70),
    // C0 select = bits [3:0], hiword write-enable convention, func 0.
    unsafe {
        (0xFD5F_8070usize as *mut u32).write_volatile(0xF << 16);
    }
    let pin = gpio::GpioPin::from_group(3, 2, 0); // GPIO3_C0
    gpio::write_pin(pin, true); // level first, so the pin never drives low
    gpio::set_direction(pin, gpio::Direction::Output);
    uart.write_line("nexusai: usb vbus on (otg0 port, GPIO3_C0 high)");
}

/// Drive the OTG0 Type-C port's 5 V gate (`GPIO3_C0`, `vbus_typec`) LOW
/// (2026-11-16, USB MTP plan 3 Task 2, feature `usb-mtp`).  The role service
/// calls this at init — U-Boot / a warm reset may have left the rail on — and
/// on every `Act::VbusOff`, which is applied immediately, before any role
/// change.  Same pinmux as `enable_otg_vbus`; level first, then direction,
/// so the pin never glitches high.  Idempotent, silent (called per detach).
#[cfg(all(feature = "board-orangepi-5b", feature = "usb-mtp"))]
pub fn disable_otg_vbus() {
    use crate::drivers::gpio_rk3588 as gpio;
    unsafe {
        (0xFD5F_8070usize as *mut u32).write_volatile(0xF << 16);
    }
    let pin = gpio::GpioPin::from_group(3, 2, 0); // GPIO3_C0
    gpio::write_pin(pin, false);
    gpio::set_direction(pin, gpio::Direction::Output);
}

/// Readback of the OTG0 VBUS gate: the PAD level of GPIO3_C0
/// (`GPIO_EXT_PORT`, which reflects the pin as driven, not the DR latch) —
/// i.e. what the regulator's enable input actually sees.  The role service
/// asserts it before every `VbusOn` and after every `VbusOff` and logs
/// `usb: vbus gate mismatch` on disagreement (2026-11-16, feature `usb-mtp`).
#[cfg(all(feature = "board-orangepi-5b", feature = "usb-mtp"))]
pub fn otg_vbus_gate_on() -> bool {
    use crate::drivers::gpio_rk3588 as gpio;
    gpio::read_pin(gpio::GpioPin::from_group(3, 2, 0))
}

/// u2phy0 OTG port `bvalid` software override (2026-11-16, USB MTP plan 3
/// Task 5, feature `usb-mtp`; review fix: values now read from the vendor
/// source, not recalled).  In device mode the DWC3 only connects (D+
/// pull-up) while the PHY reports a valid session (UTMI bvalid).  The
/// Orange Pi 5B Type-C port routes VBUS to the FUSB302, not to the PHY's
/// VBUSDET comparator, so bvalid is driven from the GRF while the role
/// service has the port in Device role — what the vendor kernel does on a
/// Type-C attach.
///
/// Sources (fetched 2026-11-16, rockchip-linux/kernel branch develop-5.10;
/// develop-6.1 identical):
/// * `drivers/phy/rockchip/phy-rockchip-usbdp.c`, `rk3588_udphy_cfgs.grfcfg`
///   (the "u2phy-grf" pair):
///   `.bvalid_phy_con = { 0x0008, 1, 0, 0x2, 0x3 }` and
///   `.bvalid_grf_con = { 0x0010, 3, 2, 0x2, 0x3 }` (offset, bitend,
///   bitstart, disable, enable).  `udphy_orien_sw_set` calls
///   `udphy_usb_bvalid_enable(udphy, true)` on attach (orientation !=
///   NONE) and `false` on detach; it writes BOTH registers through
///   `grfreg_write`: `(value << bitstart) | (GENMASK(bitend, bitstart) <<
///   16)` — the hiword convention of this module.
/// * `phy-rockchip-inno-usb2.c`, `rk3588_phy_cfgs[]` entry `.reg = 0x0000`,
///   `port_cfgs[USB2PHY_PORT_OTG]`: the same two fields
///   (`.bvalid_grf_con = { 0x0010, 3, 2, 2, 3 }`,
///   `.bvalid_phy_con = { 0x0008, 1, 0, 2, 3 }`), applied by
///   `rockchip_usb2phy_usb_bvalid_enable` from its own orientation switch.
/// * Board mapping: vendor `rk3588s.dtsi` `usbdrd_dwc3_0: usb@fc000000`
///   has `phys = <&u2phy0_otg>, …`, u2phy0 lives in `usb2phy0_grf:
///   syscon@fd5d0000` (`USB2PHY0_GRF`), and `usbdp_phy0` carries
///   `rockchip,u2phy-grf = <&usb2phy0_grf>`.  Orange Pi `rk3588s-orangepi-5.dtsi`
///   (included by `rk3588s-orangepi-5b.dts`, orangepi-xunlong/linux-orangepi
///   orange-pi-5.10-rk3588) sets `&u2phy0_otg { rockchip,typec-vbus-det; }`
///   and routes the FUSB302 orientation switch to `usbdp_phy0` — so on the
///   5B it is the USBDP driver that performs these two writes.
/// * Mainline `phy-rockchip-inno-usb2.c` has neither field for rk3588.
const OTG_BVALID_PHY_CON: usize = 0x0008; // [1:0]
const OTG_BVALID_GRF_CON: usize = 0x0010; // [3:2]
const BVALID_ENABLE: u32 = 0x3;

/// Force u2phy0 bvalid high (both vendor writes).  Returns the previous
/// fields packed as `phy_con[1:0] | grf_con[3:2]` so `otg0_restore_bvalid`
/// puts the host configuration back exactly.
#[cfg(all(feature = "board-orangepi-5b", feature = "usb-mtp"))]
pub fn otg0_force_bvalid() -> u32 {
    unsafe {
        let prev = (r32(USB2PHY0_GRF + OTG_BVALID_PHY_CON) & 0b11)
            | (r32(USB2PHY0_GRF + OTG_BVALID_GRF_CON) & 0b1100);
        w32(
            USB2PHY0_GRF + OTG_BVALID_PHY_CON,
            hiword(BVALID_ENABLE, 0, 1),
        );
        w32(
            USB2PHY0_GRF + OTG_BVALID_GRF_CON,
            hiword(BVALID_ENABLE, 2, 3),
        );
        prev
    }
}

/// Restore the fields saved by `otg0_force_bvalid`.  The vendor detach path
/// writes `disable` (0x2: GRF-selected, bvalid low) instead; we put back
/// whatever was there before device mode (boot / U-Boot value —
/// `bring_up_otg` never writes either register), which is the host
/// configuration this port ran with.
#[cfg(all(feature = "board-orangepi-5b", feature = "usb-mtp"))]
pub fn otg0_restore_bvalid(prev: u32) {
    unsafe {
        w32(USB2PHY0_GRF + OTG_BVALID_PHY_CON, hiword(prev & 0b11, 0, 1));
        w32(
            USB2PHY0_GRF + OTG_BVALID_GRF_CON,
            hiword((prev >> 2) & 0b11, 2, 3),
        );
    }
}

/// u2phy0 UTMI bvalid readback (`OTG_UTMI_STATUS` bit 6), for the gadget's
/// start line.
#[cfg(all(feature = "board-orangepi-5b", feature = "usb-mtp"))]
pub fn otg0_bvalid() -> bool {
    unsafe { (r32(USB2PHY0_GRF + OTG_UTMI_STATUS) >> 6) & 1 == 1 }
}

/// Bring up the two usbdrd3 DWC3 OTG-port USB2 PHYs (u2phy0/u2phy1) for host
/// operation: switch the usb3otg clock PIPE→UTMI (U3 disabled), take each PHY
/// out of suspend, enable connect/disconnect detection, then read back UTMI
/// status. Call AFTER CRU clocks are enabled and BEFORE `usb_dwc3::init()`.
pub fn bring_up_otg(uart: &mut crate::drivers::uart::Uart) {
    uart.write_line("nexusai: rk3588 usb2-phy OTG bring-up (u2phy0/u2phy1)");

    if !memory::ENABLE_USB_DWC3 {
        uart.write_line("  usb-host disabled at build time");
        return;
    }

    unsafe {
        // 0) Enable the shared USB2 PHY reference clock FIRST (clocks before
        //    resets/GRF). The analog VBUS comparators (bvalid/avalid) work
        //    without it, but the digital UTMI linestate / HS detection path —
        //    and therefore the controller's connect detection — does not.
        w32(PMU_CLKGATE_CON04, USB2PHY_REF_CLK_ENABLE);

        // 1) Deassert the APB/syscon reset for both OTG PHYs — the usb2phyN_grf
        //    syscon is not writable until this is released, so any GRF write
        //    before this is silently dropped.
        cru_reset_deassert(CRU_SOFTRST_CON72, APB_RST_BIT_U2PHY0);
        cru_reset_deassert(CRU_SOFTRST_CON72, APB_RST_BIT_U2PHY1);

        // 2) Disable U3 + switch usb3otg clock PIPE→UTMI on both OTG controllers
        //    so USB2 works without the USBDP combo PHY.
        w32(USB3OTG_GRF + USB3OTG0_CON1, USB3OTG_U2_ONLY);
        w32(USB3OTG_GRF + USB3OTG1_CON1, USB3OTG_U2_ONLY);

        // 3) For each OTG PHY: take out of suspend + enable detection.
        for grf in [USB2PHY0_GRF, USB2PHY1_GRF] {
            w32(grf + OTG_PHY_SUS, PHY_SUS_RESUME);
            w32(grf + OTG_DET_EN, DET_EN_ALL);
        }

        // 3b) Power the analog block on (SIDDQ off) BEFORE the core reset, as
        //    mainline rk3588_usb2phy_tuning does for all four PHYs.  Missing
        //    here until 2026-12-30: u2phy0 worked without it on the 5B, but
        //    on the 5 Plus the xHCI behind u2phy1 never saw the on-board hub
        //    ("no connected port found").  The value found is printed, so a
        //    board log shows whether the bit was set.  With it the 5 Plus
        //    finds its hub (board, 2026-12-30); not yet run on a 5B.
        for (name, grf) in [("u2phy0", USB2PHY0_GRF), ("u2phy1", USB2PHY1_GRF)] {
            let before = r32(grf + HOST_PHY_SUS);
            w32(grf + HOST_PHY_SUS, HOST_SIDDQ_DEASSERT);
            uart.write(b"  ");
            uart.write(name.as_bytes());
            uart.write(b": con2=0x");
            uart.write_hex_u64(u64::from(before));
            uart.write(b" -> 0x");
            uart.write_hex_u64(u64::from(r32(grf + HOST_PHY_SUS)));
            uart.write_line(" (bit 13 set = was powered down)");
        }

        // 4) Pulse the PHY-core reset (canonical inno-usb2 sequence:
        //    assert → 10 us → deassert → settle), so the PHY relatches its new
        //    GRF config and powers up its analog front-end.
        cru_reset_assert(PMU1CRU_SOFTRST_CON04, PHY_RST_BIT_U2PHY0);
        cru_reset_assert(PMU1CRU_SOFTRST_CON04, PHY_RST_BIT_U2PHY1);
        delay_us(15);
        cru_reset_deassert(PMU1CRU_SOFTRST_CON04, PHY_RST_BIT_U2PHY0);
        cru_reset_deassert(PMU1CRU_SOFTRST_CON04, PHY_RST_BIT_U2PHY1);
    }

    // 5) Let the PHY analog front-end + linestate detector settle.
    delay_us(5000);

    // 4) Read back UTMI status so the serial log shows whether the PHY now
    //    senses a device (bvalid / linestate change from idle).
    for (name, grf) in [("u2phy0", USB2PHY0_GRF), ("u2phy1", USB2PHY1_GRF)] {
        let utmi = unsafe { r32(grf + OTG_UTMI_STATUS) };
        let bvalid = (utmi >> 6) & 1;
        let avalid = (utmi >> 7) & 1;
        let linestate = (utmi >> 9) & 3;
        uart.write(b"  ");
        uart.write(name.as_bytes());
        uart.write(b": utmi=0x");
        uart.write_hex_u64(utmi as u64);
        uart.write(b" bvalid=");
        uart.write_dec(bvalid);
        uart.write(b" avalid=");
        uart.write_dec(avalid);
        uart.write(b" linestate=");
        uart.write_dec(linestate);
        uart.write_line("");
    }
    uart.write_line("  (linestate!=0 or bvalid=1 => PHY now senses the device)");
}

/// Bring up the two HOST-port USB2 PHYs (u2phy2/u2phy3). These serve the two
/// dedicated USB2.0 Type-A EHCI ports AND the shared USB2 root-hub of
/// usb_host2_xhci (the blue USB3.0 Type-A @ 0xFCD0_0000). Sequence: deassert
/// SIDDQ (power on analog block), pulse PHY-core reset, apply phy_tuning (suspend
/// cfg, HS DC level, pre-emphasis), clear linestate-detect status, enable linestate
/// detection, then read utmi_ls. Register values from mainline phy-rockchip-inno-usb2.c
/// (rk3588 host port_cfg + tuning); analog tuning is hardware-verification-pending.
/// linestate != 0 means PHY senses a connected device.
pub fn bring_up_host(uart: &mut crate::drivers::uart::Uart) {
    uart.write_line("nexusai: rk3588 usb2-phy HOST bring-up (u2phy2/u2phy3)");

    if !memory::ENABLE_USB_DWC3 {
        uart.write_line("  usb-host disabled at build time");
        return;
    }

    unsafe {
        // Shared ref clock (idempotent — also enabled in bring_up_otg).
        w32(PMU_CLKGATE_CON04, USB2PHY_REF_CLK_ENABLE);

        // Deassert APB/syscon resets so the host u2phy GRF syscons are writable.
        cru_reset_deassert(CRU_SOFTRST_CON72, APB_RST_BIT_U2PHY2);
        cru_reset_deassert(CRU_SOFTRST_CON72, APB_RST_BIT_U2PHY3);

        // 1) phy_tuning: deassert SIDDQ FIRST to power on the analog front-end.
        //    Without this the host PHY is in IDDQ power-down and never senses
        //    linestate (root cause of the all-zero utmi reads). Then pulse the
        //    PHY-core reset (rockchip_usb2phy_reset runs right after SIDDQ-off).
        for grf in [USB2PHY2_GRF, USB2PHY3_GRF] {
            w32(grf + HOST_PHY_SUS, HOST_SIDDQ_DEASSERT); // 0x0008 bit13 -> 0
        }
        cru_reset_assert(PMU1CRU_SOFTRST_CON04, PHY_RST_BIT_U2PHY2);
        cru_reset_assert(PMU1CRU_SOFTRST_CON04, PHY_RST_BIT_U2PHY3);
        delay_us(15);
        cru_reset_deassert(PMU1CRU_SOFTRST_CON04, PHY_RST_BIT_U2PHY2);
        cru_reset_deassert(PMU1CRU_SOFTRST_CON04, PHY_RST_BIT_U2PHY3);
        delay_us(200);

        // 2) Remaining phy_tuning + resume + linestate detect (all hiword writes,
        //    independent — order within this block is not load-bearing).
        for grf in [USB2PHY2_GRF, USB2PHY3_GRF] {
            w32(grf + HOST_PHY_SUS, HOST_PHY_SUS_RESUME); // clear phy_sus bit2
            w32(grf + HOST_SUSPEND_CFG_REG, HOST_SUSPEND_CFG); // 0x000C [20:16]=0x14
            w32(grf + HOST_HS_DC_LEVEL_REG, HOST_HS_DC_LEVEL); // 0x0004 [27:24]=0x9
            w32(grf + HOST_PHY_SUS, HOST_PRE_EMPHASIS); // 0x0008 [20:19]=0b10
            w32(grf + HOST_LS_DET_CLR_REG, HOST_LS_DET_CLR); // clear stale status
            w32(grf + HOST_LS_DET_EN_REG, HOST_LS_DET_ENABLE); // enable detect
        }
    }

    delay_us(5000); // utmi_clk settle (reference waits 1.5-2 ms after power_on)

    for (name, grf) in [("u2phy2", USB2PHY2_GRF), ("u2phy3", USB2PHY3_GRF)] {
        let sus = unsafe { r32(grf + HOST_PHY_SUS) };
        let utmi = unsafe { r32(grf + HOST_UTMI_STATUS) };
        let linestate = host_linestate(utmi);
        uart.write(b"  ");
        uart.write(name.as_bytes());
        uart.write(b": phy_sus=0x");
        uart.write_hex_u64(sus as u64);
        uart.write(b" utmi=0x");
        uart.write_hex_u64(utmi as u64);
        uart.write(b" linestate=");
        uart.write_dec(linestate);
        uart.write_line("");
    }
    uart.write_line("  (host linestate!=0 => PHY senses device on a Type-A port)");
}
