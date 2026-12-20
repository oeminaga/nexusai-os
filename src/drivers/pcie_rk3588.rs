//! RK3588 PCIe 2.0 x1 root complexes on the Orange Pi 5 Plus (2026-12-16,
//! BOARD-UNVERIFIED).
//!
//! Three DesignWare controllers each own one Naneng combo PHY lane:
//!   idx 0 pcie2x1l0 -> combphy1: RTL8852BE Wi-Fi (M.2 E key)
//!   idx 1 pcie2x1l1 -> combphy2: RTL8125B, right RJ45
//!   idx 2 pcie2x1l2 -> combphy0: RTL8125B, left RJ45
//! Sequence and register values from mainline pcie-dw-rockchip.c,
//! pcie-designware-host.c and phy-rockchip-naneng-combphy.c, addresses from
//! rk3588-orangepi-5-plus.dts (facts collected 2026-12-16). This slice brings
//! the link up and reads config space (`pcie scan`); the endpoint drivers
//! come after a board run shows the IDs.
//!
//! Every MMIO touch follows the clocks of its block (a gated block stalls
//! the bus with no abort) and every wait is bounded.

use crate::boards::{self, PcieCtl};
use crate::drivers::gpio_rk3588::{self as gpio, Direction, GpioPin};

/// SoC facts of one controller (rk3588-base.dtsi / rk3588-extra.dtsi) plus
/// the 5 Plus label `what` (this module is built for the 5 Plus only).
/// 2026-12-16 (board tables): PERST# and the slot power switch are no longer
/// here - they are board wiring and come from the board DT's
/// `reset-gpios` / `vpcie3v3-supply` (`crate::boards`, `Board::pcie`).  A
/// controller the board's DT leaves disabled is skipped.
pub struct Port {
    pub name: &'static str,
    pub what: &'static str,
    ctl: PcieCtl,
    apb: usize,
    dbi: usize,
    cfg: usize,
    pub mem32: usize,
    phy: u32,
    phy_base: usize,
    phy_grf: usize,
}

/// iATU/config window: 1 MiB at `cfg`; 32-bit memory window follows it.
pub const PORTS: [Port; 4] = [
    Port {
        name: "pcie2x1l0",
        what: "wifi",
        ctl: PcieCtl::Pcie2x1l0,
        apb: 0xFE17_0000,
        dbi: 0xA_4080_0000,
        cfg: 0xF200_0000,
        mem32: 0xF220_0000,
        phy: 1,
        phy_base: 0xFEE1_0000,
        phy_grf: 0xFD5C_0000,
    },
    Port {
        name: "pcie2x1l1",
        what: "eth-right",
        ctl: PcieCtl::Pcie2x1l1,
        apb: 0xFE18_0000,
        dbi: 0xA_40C0_0000,
        cfg: 0xF300_0000,
        mem32: 0xF320_0000,
        phy: 2,
        phy_base: 0xFEE2_0000,
        phy_grf: 0xFD5C_4000,
    },
    Port {
        name: "pcie2x1l2",
        what: "eth-left",
        ctl: PcieCtl::Pcie2x1l2,
        apb: 0xFE19_0000,
        dbi: 0xA_4100_0000,
        cfg: 0xF400_0000,
        mem32: 0xF420_0000,
        phy: 0,
        phy_base: 0xFEE0_0000,
        phy_grf: 0xFD5B_C000,
    },
    // pcie3x4 (2026-12-16): the M.2 M-key NVMe slot, PCIe 3.0 x4 through
    // the SNPS pcie30phy (phy 3 = not a combo PHY). Gen3 x4.
    Port {
        name: "pcie3x4",
        what: "nvme",
        ctl: PcieCtl::Pcie3x4,
        apb: 0xFE15_0000,
        dbi: 0xA_4000_0000,
        cfg: 0xF000_0000,
        mem32: 0xF020_0000,
        phy: 3,
        phy_base: 0xFEE8_0000,
        phy_grf: 0xFD5B_8000,
    },
];

const PHP_GRF: usize = 0xFD5B_0000;

const APB_GENERAL_CON: usize = 0x000;
const APB_HOT_RESET_CTRL: usize = 0x180;
const APB_LTSSM_STATUS: usize = 0x300;

const DBI_RO_WR_EN: usize = 0x8BC;
const DBI_PORT_LINK_CTRL: usize = 0x710;
const DBI_GEN2_CTRL: usize = 0x80C;
const IATU_BASE: usize = 0x30_0000;

#[derive(Clone, Copy, Default)]
pub struct Status {
    pub link: bool,
    pub ltssm: u32,
    pub vendor: u16,
    pub device: u16,
    pub class: u32,
}

static mut STATE: [Option<Status>; 4] = [None; 4];

#[inline]
unsafe fn r32(a: usize) -> u32 {
    (a as *const u32).read_volatile()
}
#[inline]
unsafe fn w32(a: usize, v: u32) {
    (a as *mut u32).write_volatile(v);
}

fn delay_ms(ms: u64) {
    let f = crate::arch::aarch64::counter_frequency_hz();
    let start = crate::arch::aarch64::counter_value();
    let ticks = f / 1000 * ms;
    while crate::arch::aarch64::counter_value().wrapping_sub(start) < ticks {
        core::hint::spin_loop();
    }
}

/// Board wiring of port `p` (`None` = the board's DT leaves it disabled).
fn wiring(p: &Port) -> Option<&'static boards::Pcie> {
    boards::current().pcie(p.ctl)
}

/// Switch the slot's 3.3 V rail on (the board DT's `vpcie3v3-supply`).
/// 5 Plus (generated table, same pins and levels as the hand-coded version):
/// pcie3x4 vcc3v3_pcie30 GPIO2_B6 active high; pcie2x1l0 (Wi-Fi) vcc3v3_wf
/// GPIO2_C5 active high; pcie2x1l1/l2 (RJ45s) vcc3v3_pcie_eth GPIO3_B4
/// active LOW.  Since 2026-12-16 the pad is muxed to GPIO first, as the DT's
/// pinctrl (`pcie3_vcc3v3_en`, RK_FUNC_GPIO) does under Linux, instead of
/// trusting the reset default after the vendor SPL ran.
fn power_on(w: &boards::Pcie) {
    if let Some(r) = w.supply {
        crate::drivers::cru_rk3588::mux_gpio(r.enable);
        let pin = GpioPin::new(r.enable.bank, r.enable.pin);
        gpio::set_direction(pin, Direction::Output);
        gpio::write_pin(pin, r.enable.physical(true));
    }
}

/// combphy in PCIe mode (rk3588_combphy_cfg, PHY held in reset meanwhile).
unsafe fn combphy_setup(p: &Port) {
    use crate::drivers::cru_rk3588 as cru;
    let (locked, c0, c1, c2) = cru::ppll_state();
    let plan = crate::drivers::combphy_rk3588::ref_plan(
        locked,
        crate::drivers::combphy_rk3588::pll_rate_hz(c0, c1, c2),
    );
    let div = match plan {
        crate::drivers::combphy_rk3588::RefClk::Pll100 { div } => Some(div),
        crate::drivers::combphy_rk3588::RefClk::Osc24 => None,
    };
    cru::combphy_pcie_clocks_on(p.phy, div);
    cru::combphy_pcie_reset(p.phy, true);
    w32(p.phy_grf, 0xFFFF_1000);
    w32(p.phy_grf + 0x4, 0xFFFF_0000);
    w32(p.phy_grf + 0x8, 0xFFFF_0101);
    w32(p.phy_grf + 0xC, 0xFFFF_0200);
    match p.phy {
        1 => w32(PHP_GRF + 0x100, 0x0001_0000),
        2 => w32(PHP_GRF + 0x100, 0x0002_0000),
        _ => {}
    }
    if div.is_some() {
        // 100 MHz reference (pipe_clk_100m + PCIe PLL tuning).
        w32(p.phy_grf + 0x4, 0x6000_4000);
        let v = r32(p.phy_base + 0x80);
        w32(p.phy_base + 0x80, (v & !(0x7 << 2)) | (4 << 2));
        w32(p.phy_base + 0x2C, 4);
        w32(p.phy_base + 0x6C, 0x4C);
        w32(p.phy_base + 0x28, 0xF0);
    }
    cru::combphy_pcie_reset(p.phy, false);
}

/// SNPS PCIe 3.0 PHY (phy-rockchip-snps-pcie3.c, rk3588_p3phy_init):
/// pclk on, PHY in reset, CMN_CON0 = x4 aggregation (mode 4, mask 0x7),
/// nothing in PHP_GRF PCIESEL for aggregation, release, wait for both PHY
/// halves' SRAM init (GRF 0x904 / 0xA04 bit 0, bounded 20 ms).
unsafe fn pcie30phy_setup(p: &Port) -> bool {
    use crate::drivers::cru_rk3588 as cru;
    cru::pcie30phy_clock_reset(true);
    delay_ms(1);
    // CMN_CON0: deassert the PMA output clamp (BIT 8, mainline
    // rockchip_p3phy_rk3588_init "Deassert PCIe PMA output clamp mode") -
    // missing until 2026-12-16, when the 5 Plus hung on the first pcie3x4 DBI
    // read - then x4 lane aggregation (BIT 2).
    w32(p.phy_grf, (1 << 24) | (1 << 8));
    w32(p.phy_grf, 0x0007_0004);
    cru::pcie30phy_clock_reset(false);
    for _ in 0..100 {
        // Rockchip BSP: ready = STATUS1 [3:0] all set (SRAM init done plus
        // the lock/ready bits); mainline checks bit 0 only. A PHY without its
        // pipe clock hangs the first DBI read, so wait for the stricter state.
        // Board 2026-12-16: both PHYs reach 0x7 here and stop - bit 3 is not
        // set before the controller is out of reset (the Rockchip BSP polls
        // 0xF only AFTER releasing the controller resets). Mainline gates on
        // bit 0 (SRAM init done); require bits [2:0] here and the full 0xF
        // later in `bring_up`, before the first DBI access.
        if r32(p.phy_grf + 0x904) & 0x7 == 0x7 && r32(p.phy_grf + 0xA04) & 0x7 == 0x7 {
            return true;
        }
        delay_ms(1);
    }
    false
}

/// Outbound iATU region `i` (unrolled layout).
unsafe fn atu_outbound(p: &Port, i: usize, kind: u32, cpu: u64, size: u64, target: u64) {
    let b = p.dbi + IATU_BASE + i * 0x200;
    let limit = cpu + size - 1;
    w32(b + 0x08, cpu as u32);
    w32(b + 0x0C, (cpu >> 32) as u32);
    w32(b + 0x10, limit as u32);
    w32(b + 0x20, (limit >> 32) as u32);
    w32(b + 0x14, target as u32);
    w32(b + 0x18, (target >> 32) as u32);
    w32(b + 0x00, kind);
    w32(b + 0x04, 1 << 31);
    for _ in 0..1000 {
        if r32(b + 0x04) & (1 << 31) != 0 {
            break;
        }
    }
}

/// Bring-up breadcrumb (2026-12-16: `pcie` hung on the 5 Plus with no output,
/// so the stalling MMIO step is unknown). Printed BEFORE each step.
static mut TRACE: Option<*mut crate::drivers::uart::Uart> = None;
fn step(idx: usize, what: &str) {
    // Safety: console path only; TRACE is set by `scan` for its own duration.
    unsafe {
        if let Some(u) = TRACE {
            let u = &mut *u;
            u.write("  pcie".as_bytes());
            u.write(&[b'0' + idx as u8]);
            u.write(": ".as_bytes());
            u.write_line(what);
        }
    }
}

unsafe fn bring_up(idx: usize) -> Status {
    use crate::drivers::cru_rk3588 as cru;
    let p = &PORTS[idx];
    let Some(w) = wiring(p) else {
        step(
            idx,
            "not enabled in this board's DT (board table) - port skipped",
        );
        return Status::default();
    };
    step(idx, "reset assert");
    cru::pcie_x1_reset(idx, true);
    step(idx, "power on");
    power_on(w);
    delay_ms(50);
    step(idx, "phy setup");
    if p.phy == 3 {
        if !pcie30phy_setup(p) {
            // No PHY SRAM-init-done = no pipe clock: a DBI read would stall
            // the bus (board 2026-12-16). Report instead of touching it.
            let msg = alloc::format!(
                "phy not ready (STATUS1 phy0=0x{:x} phy1=0x{:x} cmn_con0=0x{:x}; no 100 MHz refclk or rail?) - port skipped",
                r32(p.phy_grf + 0x904),
                r32(p.phy_grf + 0xA04),
                r32(p.phy_grf)
            );
            step(idx, &msg);
            return Status::default();
        }
    } else {
        combphy_setup(p);
    }
    step(idx, "clocks on");
    cru::pcie_x1_clocks_on(idx);
    step(idx, "reset release");
    cru::pcie_x1_reset(idx, false);
    // Link-request interrupt off, RC mode (pcie-dw-rockchip.c).
    if p.phy == 3 {
        // BSP order: PHY fully ready (STATUS1 [3:0] = 0xF) only after the
        // controller resets are released; without it the pipe clock is absent
        // and the first DBI read hangs the bus (board 2026-12-16).
        let mut ok = false;
        for _ in 0..200 {
            if r32(p.phy_grf + 0x904) & 0xF == 0xF && r32(p.phy_grf + 0xA04) & 0xF == 0xF {
                ok = true;
                break;
            }
            delay_ms(1);
        }
        if !ok {
            let msg = alloc::format!(
                "phy not fully ready after controller reset (STATUS1 phy0=0x{:x} phy1=0x{:x}) - port skipped",
                r32(p.phy_grf + 0x904),
                r32(p.phy_grf + 0xA04)
            );
            step(idx, &msg);
            return Status::default();
        }
    }
    step(idx, "apb write");
    w32(p.apb + APB_HOT_RESET_CTRL, 0x0010_0010);
    // RC mode: DEVICE_TYPE [7:4] = 4 with the full 4-bit write mask, as both
    // Linux and U-Boot pcie-dw-rockchip write it (0x00F0_0040).
    w32(p.apb + APB_GENERAL_CON, 0x00F0_0040);

    step(idx, "dbi access");
    let d = p.dbi;
    w32(d + DBI_RO_WR_EN, r32(d + DBI_RO_WR_EN) | 1);
    let mut v = r32(d + DBI_PORT_LINK_CTRL);
    v &= !(1 << 7) & !(0x3F << 16);
    let lanes: u32 = if p.phy == 3 { 0x7 } else { 0x1 };
    v |= (1 << 5) | (lanes << 16); // DLL link enable, lane count
    w32(d + DBI_PORT_LINK_CTRL, v);
    let v = r32(d + DBI_GEN2_CTRL);
    w32(
        d + DBI_GEN2_CTRL,
        (v & !(0x1F << 8)) | (if p.phy == 3 { 4 } else { 1 } << 8) | (1 << 17),
    );
    w32(d + 0x10, 0x4);
    w32(d + 0x14, 0);
    w32(d + 0x18, 0x00FF_0100); // primary 0, secondary 1, subordinate 0xff
    w32(d + 0x04, r32(d + 0x04) | 0x0107); // IO|MEM|MASTER|SERR
    w32(d + 0x10, 0);
    // Class = PCI bridge (0x0604) in the upper 16 bits of 0x08.
    w32(d + 0x08, (r32(d + 0x08) & 0xFFFF) | (0x0604 << 16));
    w32(d + DBI_RO_WR_EN, r32(d + DBI_RO_WR_EN) & !1);
    // Region 1: 32-bit memory window, identity mapped.
    step(idx, "atu");
    atu_outbound(p, 1, 0, p.mem32 as u64, 0x00E0_0000, p.mem32 as u64);

    step(idx, "perst + ltssm");
    // PERST# pulse around LTSSM enable.  Logical values as pcie-dw-rockchip.c
    // drives `reset-gpios` (0 = in reset, 1 = released); the 5 Plus DT flags
    // every PERST# line ACTIVE_HIGH, so physically low then high, as before.
    let perst = w.perst.map(|g| (GpioPin::new(g.bank, g.pin), g));
    if let Some((pin, g)) = perst {
        // Pad to GPIO as the DT's `pcie3x4_rst` / `pcie2x1lN_rst` pinctrl
        // does (2026-12-16; before, the reset default was assumed).
        cru::mux_gpio(g);
        gpio::set_direction(pin, Direction::Output);
        gpio::write_pin(pin, g.physical(false));
    }
    w32(p.apb + APB_GENERAL_CON, 0x000C_000C);
    delay_ms(100);
    if let Some((pin, g)) = perst {
        gpio::write_pin(pin, g.physical(true));
    }

    // Link wait: 900 ms as before, sampled every millisecond so the states
    // the LTSSM passed through are known when it fails (2026-12-16: pcie3x4
    // read 0x00000000 every time - a parked LTSSM and a detect loop that
    // finds no receiver look alike in one sample).
    let mut st = Status::default();
    let mut seen: u64 = 0;
    for _ in 0..900 {
        let s = r32(p.apb + APB_LTSSM_STATUS);
        st.ltssm = s;
        seen |= 1u64 << (s & 0x3F);
        if s & (3 << 16) == 3 << 16 && s & 0x3F == 0x11 {
            st.link = true;
            break;
        }
        delay_ms(1);
    }
    step(idx, "link check done");
    if !st.link {
        // 0x00 only = LTSSM never left Detect.Quiet (not running); 0x00+0x01
        // = it runs and finds no receiver (no card, no slot power, PERST#
        // held, or no reference clock at the card).
        let lvl = |g: Option<boards::Gpio>| match g {
            Some(g) => {
                if gpio::read_pin(GpioPin::new(g.bank, g.pin)) {
                    "high"
                } else {
                    "low"
                }
            }
            None => "-",
        };
        let mut msg = alloc::format!(
            "no link: ltssm states seen 0x{:x}, perst pad {} (want {}), supply pad {} (want {})",
            seen,
            lvl(w.perst),
            match w.perst {
                Some(g) => {
                    if g.physical(true) {
                        "high"
                    } else {
                        "low"
                    }
                }
                None => "-",
            },
            lvl(w.supply.map(|r| r.enable)),
            match w.supply {
                Some(r) => {
                    if r.enable.physical(true) {
                        "high"
                    } else {
                        "low"
                    }
                }
                None => "-",
            },
        );
        if p.phy == 3 {
            use core::fmt::Write;
            let _ = write!(
                msg,
                ", phy STATUS1 0x{:x}/0x{:x}",
                r32(p.phy_grf + 0x904),
                r32(p.phy_grf + 0xA04)
            );
        }
        step(idx, &msg);
    }
    if st.link {
        delay_ms(100);
        let (vd, class) = cfg_read_id(p, 1, 0, 0);
        st.vendor = vd as u16;
        st.device = (vd >> 16) as u16;
        st.class = class >> 8;
    }
    st
}

/// Type-0 config read through iATU region 0 onto the 1 MiB cfg window.
unsafe fn cfg_read_id(p: &Port, bus: u32, dev: u32, func: u32) -> (u32, u32) {
    let target = u64::from((bus << 24) | (dev << 19) | (func << 16));
    atu_outbound(p, 0, 4, p.cfg as u64, 0x10_0000, target);
    (r32(p.cfg), r32(p.cfg + 0x08))
}

/// Bring up all three ports once; later calls return the cached result.
pub fn probe_all() -> [Status; 4] {
    let mut out = [Status::default(); 4];
    for (i, o) in out.iter_mut().enumerate() {
        // Safety: single-threaded console path; MMIO addresses are the
        // board's PCIe blocks, mapped as device memory by vm.rs.
        unsafe {
            let slot = &mut *core::ptr::addr_of_mut!(STATE[i]);
            *o = match slot {
                Some(s) => *s,
                None => {
                    let s = bring_up(i);
                    *slot = Some(s);
                    s
                }
            };
        }
    }
    out
}

pub fn scan(uart: &mut crate::drivers::uart::Uart) {
    // Safety: cleared again before return; console path only.
    unsafe { TRACE = Some(uart as *mut _) };
    let st = probe_all();
    unsafe { TRACE = None };
    for (p, s) in PORTS.iter().zip(st.iter()) {
        let mut b = alloc::string::String::new();
        use core::fmt::Write;
        if s.link {
            let _ = write!(
                b,
                "{} ({}): link up, {:04x}:{:04x} class {:06x}",
                p.name, p.what, s.vendor, s.device, s.class
            );
        } else {
            let _ = write!(
                b,
                "{} ({}): no link (ltssm 0x{:08x})",
                p.name, p.what, s.ltssm
            );
        }
        uart.write_line(&b);
    }
}

/// Endpoint 1:0.0 config write (iATU region 0 already points at it after
/// `cfg_read_id`; re-pointed here so the order of calls does not matter).
unsafe fn cfg_write(p: &Port, off: usize, v: u32) {
    atu_outbound(p, 0, 4, p.cfg as u64, 0x10_0000, 1 << 24);
    w32(p.cfg + off, v);
}

unsafe fn cfg_read(p: &Port, off: usize) -> u32 {
    atu_outbound(p, 0, 4, p.cfg as u64, 0x10_0000, 1 << 24);
    r32(p.cfg + off)
}

/// Endpoint 1:0.0 config byte read (aligned dword read, byte picked);
/// `None` without a link. For the RTL8852BE PHY-rate / L1 bytes
/// (rtw89 `rtw89_pci_read_config_byte`, 2026-12-16).
pub fn ep_cfg_read8(idx: usize, off: usize) -> Option<u8> {
    if !probe_all()[idx].link || off >= 0x1000 {
        return None;
    }
    // Safety: link up, clocks on; off is within the 4 KiB function space.
    let v = unsafe { cfg_read(&PORTS[idx], off & !3) };
    Some((v >> ((off & 3) * 8)) as u8)
}

/// Endpoint config byte write as a dword read-modify-write.
pub fn ep_cfg_write8(idx: usize, off: usize, val: u8) -> bool {
    if !probe_all()[idx].link || off >= 0x1000 {
        return false;
    }
    let p = &PORTS[idx];
    let sh = (off & 3) * 8;
    // Safety: as ep_cfg_read8.
    unsafe {
        let v = cfg_read(p, off & !3);
        cfg_write(p, off & !3, (v & !(0xFF << sh)) | (u32::from(val) << sh));
    }
    true
}

/// Give the endpoint on port `idx` one memory BAR at the start of the port's
/// 32-bit window and turn on memory decode + bus mastering. `bar` is the BAR
/// index (RTL8125: 2, 64-bit). The RC's own bridge memory window (type-1
/// 0x20) is opened over the same range. Returns the CPU address of the BAR,
/// or `None` without a link.
pub fn assign_bar(idx: usize, bar: usize) -> Option<usize> {
    let st = probe_all()[idx];
    if !st.link {
        return None;
    }
    let p = &PORTS[idx];
    // Safety: link is up, clocks on; addresses are this port's windows.
    unsafe {
        let base = p.mem32 as u32;
        let limit = base + 0x00E0_0000 - 1;
        let d = p.dbi;
        w32(d + 0x20, (limit & 0xFFF0_0000) | (base >> 16));
        let off = 0x10 + bar * 4;
        let is64 = cfg_read(p, off) & 0x6 == 0x4;
        cfg_write(p, off, base);
        if is64 {
            cfg_write(p, off + 4, 0);
        }
        cfg_write(p, 0x04, cfg_read(p, 0x04) | 0x6); // MEM | MASTER
        Some(base as usize)
    }
}
