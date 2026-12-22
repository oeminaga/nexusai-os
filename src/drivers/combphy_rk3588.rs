//! RK3588 Naneng combo PHY 2 ("combphy2_psu", PCIe / SATA / USB3) in USB3
//! mode — the SuperSpeed lanes of `usb_host2_xhci`, the BLUE USB 3.0 Type-A
//! connector on the Orange Pi 5 / 5B.
//!
//! Why this exists (2026-12-07): HOST2 on the RK3588S has no USB2 PHY, its
//! only pins are `USB30_2_SSTX/SSRX` (see `memory::RK3588_USB_HOST2_XHCI_BASE`),
//! and nothing in this kernel ever initialised the PHY behind them. The blue
//! port therefore never raised PORTSC.CCS for ANY device — found when a USB 3
//! camera plugged into it left every `camera diag` counter at zero.
//!
//! Every register fact is taken from mainline Linux v6.12:
//!   * `drivers/phy/rockchip/phy-rockchip-naneng-combphy.c`
//!     (`rk3588_combphy_cfg`, case `PHY_TYPE_USB3`; `rk3588_combphy_grfcfgs`;
//!     `rockchip_combphy_init`),
//!   * `arch/arm64/boot/dts/rockchip/rk3588-base.dtsi` (`combphy2_psu`:
//!     reg 0xfee20000, pipe-phy-grf = `pipe_phy2_grf` 0xfd5c4000, clocks
//!     CLK_REF_PIPE_PHY2 / PCLK_PCIE_COMBO_PIPE_PHY2 / PCLK_PHP_ROOT, resets
//!     SRST_REF_PIPE_PHY2 "phy" / SRST_P_PCIE2_PHY2 "apb"),
//!   * `rk3588s-orangepi-5.dts` (`&combphy2_psu` okay, no `enable-ssc`, no
//!     `ext-refclk`; `&usb_host2_xhci` phys = `<&combphy2_psu PHY_TYPE_USB3>`).
//! The clock and reset register positions are in `cru_rk3588::combphy2_*`.
//!
//! BOARD-UNVERIFIED. Nothing here has run on silicon yet.

/// One PHY register step: `reg = (reg & !mask) | value`. A mask of
/// `u32::MAX` is Linux's plain `writel`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PhyWrite {
    pub offset: usize,
    pub mask: u32,
    pub value: u32,
}

const fn upd(offset: usize, mask: u32, value: u32) -> PhyWrite {
    PhyWrite {
        offset,
        mask,
        value,
    }
}

// PHY register offsets (phy-rockchip-naneng-combphy.c `PHYREGn`).
pub const PHYREG6: usize = 0x14;
pub const PHYREG11: usize = 0x28;
pub const PHYREG12: usize = 0x2C;
pub const PHYREG15: usize = 0x38;
pub const PHYREG16: usize = 0x3C;
pub const PHYREG18: usize = 0x44;
pub const PHYREG32: usize = 0x7C;
pub const PHYREG33: usize = 0x80;

/// `rk3588_combphy_cfg`, `PHY_TYPE_USB3`, in Linux's order. These seven are
/// written for every reference clock rate.
pub const USB3_WRITES: [PhyWrite; 7] = [
    // SSC downward spread spectrum: PHYREG32[7:4] = SSC_DOWNWARD << 4.
    upd(PHYREG32, 0xF0, 1 << 4),
    // Adaptive CTLE for the USB3 receiver: PHYREG15 |= BIT(0).
    upd(PHYREG15, 0x01, 0x01),
    // PLL KVCO fine tuning: PHYREG33[4:2] = 2.
    upd(PHYREG33, 0x1C, 2 << 2),
    // Random-jitter control: PHYREG12 = PLL_LPF_ADJ_VALUE.
    upd(PHYREG12, u32::MAX, 4),
    // PLL input clock divider 1/2: PHYREG6[7:6] = 1.
    upd(PHYREG6, 0xC0, 1 << 6),
    // PHYREG18 = PLL_LOOP, PHYREG11 = SU_TRIM_0_7.
    upd(PHYREG18, u32::MAX, 0x32),
    upd(PHYREG11, u32::MAX, 0xF0),
];

/// Extra steps for a 24 MHz reference (`case REF_CLOCK_24MHz`, USB3/SATA):
/// `ssc_cnt`[9:0] = 0101111101, 31.5 kHz.
pub const USB3_WRITES_24M: [PhyWrite; 2] =
    [upd(PHYREG15, 0xC0, 1 << 6), upd(PHYREG16, u32::MAX, 0x5F)];

/// Rockchip BSP (develop-5.10) USB3 step mainline lacks (2026-12-10):
/// "Set Rx squelch input filler bandwidth", `writel(0x0d, mmio + (0x14 << 2))`.
/// The squelch filter gates LFPS reception - the `SuperSpeed` link's first
/// handshake after receiver detection.
pub const PHYREG21: usize = 0x50;
pub const USB3_WRITES_BSP: [PhyWrite; 1] = [upd(PHYREG21, u32::MAX, 0x0D)];

/// `php_grf` `PCIESEL_CON` (0x100) bit 1: the BSP device tree writes it to 0
/// for combphy2 in EVERY mode (`rockchip,pcie1ln-sel-bits = <0x100 1 1 0>`,
/// applied in `rockchip_combphy_parse_dt`); mainline writes it only for
/// `PCIe`.  Board 2026-12-10 read 3 there (bit 1 set) with the blue port's
/// `SuperSpeed` side stuck in `RxDetect`, so we follow the BSP.  HIWORD form.
pub const PHP_GRF_PCIESEL: usize = 0x100;
pub const PHP_GRF_PCIESEL_BSP: u32 = 1 << (1 + 16);

/// Apply one step to a register value.
pub fn apply(old: u32, w: PhyWrite) -> u32 {
    (old & !w.mask) | (w.value & w.mask)
}

// pipe-phy-grf words, already in Rockchip HIWORD form (upper 16 bits = write
// enables). From `rk3588_combphy_grfcfgs`.
/// `pipe_txcomp_sel` {0x0008, 15, 15} and `pipe_txelec_sel` {0x0008, 12, 12},
/// both written with their `disable` value 0 (Linux writes them one by one;
/// one word here).
pub const GRF_CON2: usize = 0x0008;
pub const GRF_CON2_USB3: u32 = ((1 << 15) | (1 << 12)) << 16;
/// `usb_mode_set` {0x0000, 5, 0, enable 0x04}.
pub const GRF_CON0: usize = 0x0000;
pub const GRF_CON0_USB3: u32 = (0x3F << 16) | 0x04;
/// `pipe_clk_100m` {0x0004, 14, 13, enable 0x02}; the 24 MHz case writes
/// nothing in Linux and so relies on the field's reset value 0. This driver
/// writes that 0 explicitly so a loader's leftover cannot select the wrong
/// reference (our addition, not a Linux step).
pub const GRF_CON1: usize = 0x0004;
pub const GRF_CON1_CLK_100M: u32 = (0x3 << (13 + 16)) | (0x2 << 13);
pub const GRF_CON1_CLK_24M: u32 = 0x3 << (13 + 16);
/// `pipe_phy_status` {0x0034, 6, 6}: ready when the bit reads 0.
pub const GRF_STATUS: usize = 0x0034;
pub const GRF_STATUS_NOT_READY: u32 = 1 << 6;

/// Where the PHY reference clock comes from.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RefClk {
    /// PPLL divided to exactly 100 MHz — what the mainline device tree
    /// assigns (`assigned-clock-rates = <100000000>`). `div` is the real
    /// divider (register value is `div - 1`).
    Pll100 { div: u32 },
    /// The 24 MHz crystal — the driver's own `REF_CLOCK_24MHz` case, taken
    /// when PPLL is not locked or cannot give exactly 100 MHz.
    Osc24,
}

/// Rate of an RK3588 PLL from its CON0/CON1/CON2 words
/// (`rockchip_rk3588_pll_recalc_rate`: 24 MHz × M / P >> S, M = CON0[9:0],
/// P = CON1[5:0], S = CON1[8:6]). A fractional setting (K = CON2[15:0] ≠ 0)
/// or P = 0 returns `None`: this driver only needs "is it a clean multiple
/// of 100 MHz".
pub fn pll_rate_hz(con0: u32, con1: u32, con2: u32) -> Option<u64> {
    let m = u64::from(con0 & 0x3FF);
    let p = u64::from(con1 & 0x3F);
    let s = (con1 >> 6) & 0x7;
    if p == 0 || con2 & 0xFFFF != 0 {
        return None;
    }
    Some((24_000_000 * m / p) >> s)
}

/// Choose the reference: PPLL when it is locked and an integer divider of at
/// most 64 (the 6-bit `CLKSEL_CON(177)[5:0]` field) lands exactly on
/// 100 MHz, else the crystal.
pub fn ref_plan(pll_locked: bool, pll_hz: Option<u64>) -> RefClk {
    match pll_hz {
        Some(hz) if pll_locked && hz >= 100_000_000 && hz % 100_000_000 == 0 => {
            let div = hz / 100_000_000;
            if div <= 64 {
                RefClk::Pll100 { div: div as u32 }
            } else {
                RefClk::Osc24
            }
        }
        _ => RefClk::Osc24,
    }
}

/// DWC3 GUSB3PIPECTL for a controller whose `SuperSpeed` PHY is a Naneng
/// combphy (2026-12-07). Mainline `usb_host2_xhci` carries
/// `snps,dis_rxdet_inp3_quirk` and `snps,dis-del-phy-power-chg-quirk`
/// (rk3588-base.dtsi); `dwc3_phy_setup` turns them into: DISRXDETINP3 (bit
/// 28) set - this PHY cannot run receiver detection in P3, so without it the
/// port never notices a `SuperSpeed` device and the device falls back to its
/// USB 2 pins (the board symptom: the camera in the blue port enumerated on
/// OHCI) - and DEPOCHANGE (bit 18) clear. SUSPHY (bit 17) is left clear as
/// `dwc3_phy_setup` does during bring-up; we never set it again (costs idle
/// power only). PHYSOFTRST (bit 31) is never carried over.
/// BOARD-UNVERIFIED.
pub fn dwc3_pipectl_for_combphy(old: u32) -> u32 {
    (old & !((1 << 31) | (1 << 18) | (1 << 17))) | (1 << 28)
}

#[cfg(all(target_os = "none", feature = "board-orangepi-5b"))]
pub mod hw {
    use super::*;

    /// `combphy2_psu` register block (rk3588-base.dtsi `phy@fee20000`).
    const COMBPHY2_BASE: usize = 0xFEE2_0000;
    /// `pipe_phy2_grf` (rk3588-base.dtsi `syscon@fd5c4000`).
    const PIPE_PHY2_GRF: usize = 0xFD5C_4000;
    /// `php_grf` (rk3588s.dtsi `syscon@fd5b0000`).
    const PHP_GRF: usize = 0xFD5B_0000;

    #[inline]
    unsafe fn r32(a: usize) -> u32 {
        (a as *const u32).read_volatile()
    }
    #[inline]
    unsafe fn w32(a: usize, v: u32) {
        (a as *mut u32).write_volatile(v);
    }
    fn delay_us(us: u64) {
        let f = crate::arch::aarch64::counter_frequency_hz();
        if f == 0 {
            for _ in 0..(us as usize).saturating_mul(200) {
                core::hint::spin_loop();
            }
            return;
        }
        crate::arch::aarch64::wait_cycles(f.saturating_mul(us).div_ceil(1_000_000));
    }

    /// Bring combphy2 up in USB3 mode. Call after `cru_rk3588::enable_usb()`
    /// and BEFORE the host2 xHCI is started (Linux initialises the PHY
    /// before the DWC3 core reset). Returns whether the PHY reported ready.
    ///
    /// Order (rockchip_combphy_probe + rockchip_combphy_init): clocks on,
    /// PHY held in reset, mode and tuning written, reset released, wait for
    /// `pipe_phy_status`. Only the "phy" reset is held while the registers
    /// are written; the "apb" reset is released first so the writes land
    /// (mainline moved to exactly this split after v6.12).
    pub fn bring_up_usb3(uart: &mut crate::drivers::uart::Uart) -> bool {
        uart.write_line("nexusai: rk3588 combphy2 USB3 bring-up (blue USB 3.0 port)");
        if !crate::kernel::memory::ENABLE_USB_DWC3 {
            uart.write_line("  usb-host disabled at build time");
            return false;
        }
        let (locked, c0, c1, c2) = crate::drivers::cru_rk3588::ppll_state();
        let plan = ref_plan(locked, pll_rate_hz(c0, c1, c2));
        crate::drivers::cru_rk3588::combphy2_clocks_on(plan);
        crate::drivers::cru_rk3588::combphy2_phy_reset(true);
        delay_us(50);
        unsafe {
            w32(PHP_GRF + PHP_GRF_PCIESEL, PHP_GRF_PCIESEL_BSP);
            for w in USB3_WRITES.into_iter().chain(USB3_WRITES_BSP) {
                let a = COMBPHY2_BASE + w.offset;
                w32(a, apply(r32(a), w));
            }
            w32(PIPE_PHY2_GRF + GRF_CON2, GRF_CON2_USB3);
            w32(PIPE_PHY2_GRF + GRF_CON0, GRF_CON0_USB3);
            match plan {
                RefClk::Osc24 => {
                    for w in USB3_WRITES_24M {
                        let a = COMBPHY2_BASE + w.offset;
                        w32(a, apply(r32(a), w));
                    }
                    w32(PIPE_PHY2_GRF + GRF_CON1, GRF_CON1_CLK_24M);
                }
                RefClk::Pll100 { .. } => {
                    w32(PIPE_PHY2_GRF + GRF_CON1, GRF_CON1_CLK_100M);
                }
            }
        }
        crate::drivers::cru_rk3588::combphy2_phy_reset(false);
        // Linux polls 1 ms in 10 us steps and only warns; 10 ms here.
        let mut ready = false;
        for _ in 0..1000 {
            if unsafe { r32(PIPE_PHY2_GRF + GRF_STATUS) } & GRF_STATUS_NOT_READY == 0 {
                ready = true;
                break;
            }
            delay_us(10);
        }
        uart.write(b"  combphy2: ref=");
        match plan {
            RefClk::Pll100 { div } => {
                uart.write(b"ppll/");
                uart.write_dec(div);
                uart.write(b" (100 MHz)");
            }
            RefClk::Osc24 => uart.write(b"xin24m (24 MHz)"),
        }
        uart.write(b" status=0x");
        uart.write_hex_u64(u64::from(unsafe { r32(PIPE_PHY2_GRF + GRF_STATUS) }));
        uart.write_line(if ready {
            " ready"
        } else {
            " NOT READY (blue port stays dead)"
        });
        ready
    }

    /// `camera usb3 reset` (2026-12-10): warm-reset every host2 root port
    /// (xHCI PORTSC.WPR, bit 31; RW1C change bits written 0, PP kept) and
    /// print each PORTSC 200 ms later.  A device that only went to USB 2
    /// because the SuperSpeed side was not ready gets a second chance; an
    /// odd PORTSC (CCS) means the 5 Gb/s link trained.
    pub fn warm_reset(uart: &mut crate::drivers::uart::Uart) {
        if !crate::kernel::memory::ENABLE_USB_DWC3 {
            return;
        }
        unsafe {
            let h2 = crate::kernel::memory::RK3588_USB_HOST2_XHCI_BASE;
            let cap = r32(h2);
            if cap == 0 || cap == 0xFFFF_FFFF {
                uart.write_line("usb3: host2 not running");
                return;
            }
            let ports = ((r32(h2 + 0x04) >> 24) & 0xFF).min(4) as usize;
            let op = h2 + (cap & 0xFF) as usize;
            // RW1C: CSC PEC WRC OCC PRC PLC CEC (bits 17..23) and PED (1).
            const KEEP: u32 = !((0x7F << 17) | (1 << 1));
            for p in 0..ports {
                let a = op + 0x400 + 0x10 * p;
                w32(a, (r32(a) & KEEP) | (1 << 31));
            }
            delay_us(200_000);
            for p in 0..ports {
                let v = r32(op + 0x400 + 0x10 * p);
                uart.write(b"usb3: host2_port");
                uart.write_dec(p as u32 + 1);
                uart.write(b"_portsc=0x");
                uart.write_hex_u64(u64::from(v));
                uart.write_line(if v & 1 != 0 {
                    " CONNECTED (SuperSpeed link up)"
                } else {
                    " no device"
                });
            }
        }
    }

    /// Live readout for `camera diag` (2026-12-07): `log show` reaches only
    /// the last 200 console lines, so the boot-time `combphy2:` and
    /// `host2 pipectl` lines cannot be read back on a running board. Raw
    /// register reads only; every block read here is clocked from boot
    /// (`usb2phy_rk3588::bring_up_host`, `bring_up_usb3`).
    pub fn port_report(uart: &mut crate::drivers::uart::Uart) {
        fn hex(uart: &mut crate::drivers::uart::Uart, label: &[u8], v: u32) {
            uart.write(label);
            uart.write(b"0x");
            uart.write_hex_u64(u64::from(v));
        }
        if !crate::kernel::memory::ENABLE_USB_DWC3 {
            return;
        }
        unsafe {
            let st = r32(PIPE_PHY2_GRF + GRF_STATUS);
            hex(uart, b"combphy2_status=", st);
            uart.write_line(if st & GRF_STATUS_NOT_READY == 0 {
                " ready"
            } else {
                " NOT-READY"
            });
            // host2 xHCI (blue port SuperSpeed side).
            let h2 = crate::kernel::memory::RK3588_USB_HOST2_XHCI_BASE;
            hex(uart, b"host2_pipectl=", r32(h2 + 0xC2C0));
            let cap = r32(h2);
            let ports = (r32(h2 + 0x04) >> 24) & 0xFF;
            hex(uart, b" usbcmd=", r32(h2 + (cap & 0xFF) as usize));
            uart.write_line("");
            if cap != 0 && cap != 0xFFFF_FFFF {
                for p in 0..ports.min(4) as usize {
                    uart.write(b"host2_port");
                    uart.write_dec(p as u32 + 1);
                    hex(
                        uart,
                        b"_portsc=",
                        r32(h2 + (cap & 0xFF) as usize + 0x400 + 0x10 * p),
                    );
                    uart.write_line("");
                }
            }
            // The two USB 2 pairs: EHCI (high speed) + OHCI (full speed).
            for (i, (e, o)) in [
                (0xFC80_0000usize, 0xFC84_0000usize),
                (0xFC88_0000, 0xFC8C_0000),
            ]
            .into_iter()
            .enumerate()
            {
                let op = e + (r32(e) & 0xFF) as usize;
                uart.write(b"usb2_pair");
                uart.write_dec(i as u32);
                hex(uart, b": ehci_cmd=", r32(op));
                hex(uart, b" cfgflag=", r32(op + 0x40));
                hex(uart, b" ehci_portsc=", r32(op + 0x44));
                hex(uart, b" ohci_port1=", r32(o + 0x54));
                uart.write_line("");
            }
        }
    }
}
