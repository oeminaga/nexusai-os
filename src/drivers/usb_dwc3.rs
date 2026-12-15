/// USB 3.0/2.0 host controller driver — DesignWare DWC3 + xHCI
///
/// Supports the RK3588 DWC3 USB controller which provides:
///   - 2× USB 3.0 OTG (DWC3) ports at 5 Gbps each
///   - 2× USB 2.0 dedicated host (EHCI/OHCI) ports
///
/// The DWC3 core wraps a Synopsys xHCI host controller.  This driver
/// configures the DWC3 glue layer (global registers, PHY selection, mode)
/// and then operates the xHCI host for device enumeration and data transfer.
///
/// Orange Pi 5 Ultra pinout:
///   - USB3 OTG0 → rear USB 3.0 Type-A port
///   - USB3 OTG1 → USB 3.0 Type-C (host mode)
///   - USB2 Host0 → front USB 2.0 port (pair)
///   - USB2 Host1 → internal USB 2.0 header
///
/// Orange Pi 5B (vendor DT `opi5-5.10.dtsi`, confirmed 2026-11-16):
///   - USB3 OTG0 → the USB-C port (`usbdrd_dwc3_0` ↔ `usbc0` FUSB302 on
///     I2C6, `vbus5v0_typec` = GPIO3_C0); with `usb-mtp` its role (host /
///     MTP device) is owned by `kernel::usb_role_svc`.
///
/// Source: Rockchip RK3588 TRM §14 — USB, Synopsys DWC3 Programmer's Guide.
use crate::kernel::memory;

/// Maximum number of USB ports managed by this driver.
pub const MAX_PORTS: usize = 4;

// ---------------------------------------------------------------------------
// DWC3 Global registers (offset from DWC3 base)
// Source: Synopsys DWC3 Programmer's Guide, Table 1-1.
// ---------------------------------------------------------------------------
mod dwc3_reg {
    /// Global SoC Bus Configuration 0.
    pub const GSBUSCFG0: usize = 0xC100;
    /// Global SoC Bus Configuration 1.
    pub const GSBUSCFG1: usize = 0xC104;
    /// Global Core Control.
    pub const GCTL: usize = 0xC110;
    /// Global Status.
    pub const GSTS: usize = 0xC118;
    /// Global USB2 PHY Configuration 0.
    pub const GUSB2PHYCFG0: usize = 0xC200;
    /// Global USB3 PIPE Control 0.
    pub const GUSB3PIPECTL0: usize = 0xC2C0;
    /// Global TX Threshold Control.
    pub const GTXTHRCFG: usize = 0xC108;
    /// Global RX Threshold Control.
    pub const GRXTHRCFG: usize = 0xC10C;
    /// Global Hardware Parameters 0 (read-only).
    pub const GHWPARAMS0: usize = 0xC140;
    /// Global Hardware Parameters 3 (read-only, contains number of ports).
    pub const GHWPARAMS3: usize = 0xC14C;
}

// GCTL bits
const GCTL_DSBLCLKGTNG: u32 = 1 << 0; // Disable clock gating
const GCTL_PRTCAPDIR_HOST: u32 = 1 << 12; // Port capability direction: host
const GCTL_CORESOFTRESET: u32 = 1 << 11; // Core soft reset

// GUSB2PHYCFG bits
const USB2PHY_SUSPHY: u32 = 1 << 6; // Suspend USB2 PHY
const USB2PHY_ENBLSLPM: u32 = 1 << 8; // Enable sleep mode

// GUSB3PIPECTL bits
const PIPECTL_SUSPHY: u32 = 1 << 17; // Suspend USB3 PHY
const PIPECTL_DELAYP1TRANS: u32 = 1 << 18;

// ---------------------------------------------------------------------------
// xHCI registers (offset 0x0000 from DWC3 base — xHCI is mapped at base)
// Source: xHCI Specification 1.2, Table 5-1 through 5-20.
// ---------------------------------------------------------------------------
mod xhci_reg {
    // Capability registers
    pub const CAPLENGTH: usize = 0x00; // u8: capability register length
    pub const HCSPARAMS1: usize = 0x04; // Structural Parameters 1
    pub const HCSPARAMS2: usize = 0x08;
    pub const HCCPARAMS1: usize = 0x10; // Capability Parameters 1
    pub const DBOFF: usize = 0x14; // Doorbell Offset
    pub const RTSOFF: usize = 0x18; // Runtime Register Space Offset

    // Operational registers (offset = CAPLENGTH)
    pub const USBCMD: usize = 0x00; // USB Command
    pub const USBSTS: usize = 0x04; // USB Status
    pub const PAGESIZE: usize = 0x08; // Page Size
    pub const DNCTRL: usize = 0x14; // Device Notification Control
    pub const CRCR: usize = 0x18; // Command Ring Control (u64)
    pub const DCBAAP: usize = 0x30; // Device Context Base Address Array Pointer (u64)
    pub const CONFIG: usize = 0x38; // Configure

    // Port Status and Control (offset from operational base + 0x400 + 0x10*n)
    pub const PORTSC_OFFSET: usize = 0x400;
    pub const PORTSC_STRIDE: usize = 0x10;
}

// USBCMD bits
const USBCMD_RUN: u32 = 1 << 0;
const USBCMD_HCRST: u32 = 1 << 1; // Host Controller Reset
const USBCMD_INTE: u32 = 1 << 2; // Interrupter Enable

// USBSTS bits
const USBSTS_HCH: u32 = 1 << 0; // HC Halted
const USBSTS_CNR: u32 = 1 << 11; // Controller Not Ready

// PORTSC bits
const PORTSC_CCS: u32 = 1 << 0; // Current Connect Status
const PORTSC_PED: u32 = 1 << 1; // Port Enabled/Disabled
const PORTSC_PR: u32 = 1 << 4; // Port Reset
const PORTSC_PLS_MASK: u32 = 0xF << 5; // Port Link State
const PORTSC_PP: u32 = 1 << 9; // Port Power
const PORTSC_SPEED_MASK: u32 = 0xF << 10; // Port Speed

// Port speed values (PORTSC bits [13:10])
const SPEED_FULL: u32 = 1;
const SPEED_LOW: u32 = 2;
const SPEED_HIGH: u32 = 3;
const SPEED_SUPER: u32 = 4;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UsbSpeed {
    Low,   // 1.5 Mbps (USB 1.0)
    Full,  // 12 Mbps (USB 1.1)
    High,  // 480 Mbps (USB 2.0)
    Super, // 5 Gbps (USB 3.0)
    Unknown,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UsbPortState {
    Uninitialised,
    Ready,
    NoDevice,
    Fault,
}

#[derive(Copy, Clone, Debug)]
pub struct UsbPortInfo {
    pub port_id: u8,
    pub connected: bool,
    pub enabled: bool,
    pub speed: UsbSpeed,
    pub powered: bool,
}

/// State for one DWC3 controller (USB3 OTG or USB2 Host).
pub struct Dwc3Controller {
    base: usize,
    op_base: usize, // operational register base (base + CAPLENGTH)
    state: UsbPortState,
    num_ports: u8,
    is_usb3: bool,
}

impl Dwc3Controller {
    pub const fn new(base: usize, is_usb3: bool) -> Self {
        Self {
            base,
            op_base: 0,
            state: UsbPortState::Uninitialised,
            num_ports: 0,
            is_usb3,
        }
    }

    // -- MMIO helpers --
    unsafe fn read32(&self, addr: usize) -> u32 {
        (addr as *const u32).read_volatile()
    }

    unsafe fn write32(&self, addr: usize, val: u32) {
        (addr as *mut u32).write_volatile(val);
    }

    /// Probe whether this controller is physically present.
    pub fn probe(&self) -> bool {
        if !memory::ENABLE_USB_DWC3 || self.base == 0 {
            return false;
        }
        let val = unsafe { self.read32(self.base + xhci_reg::CAPLENGTH) };
        val != 0 && val != 0xFFFF_FFFF
    }

    /// Initialise the DWC3 glue layer and the xHCI host controller.
    ///
    /// Sequence:
    ///   1. Reset DWC3 core
    ///   2. Configure DWC3 for host mode
    ///   3. Disable PHY suspend (for reliable enumeration)
    ///   4. Reset xHCI host
    ///   5. Read capabilities
    ///   6. Power on all ports
    pub fn init(&mut self) -> Result<(), ()> {
        if !self.probe() {
            return Err(());
        }
        unsafe {
            // ── Step 1: DWC3 core soft reset ────────────────────────────
            let gctl = self.read32(self.base + dwc3_reg::GCTL);
            self.write32(self.base + dwc3_reg::GCTL, gctl | GCTL_CORESOFTRESET);
            // Brief delay for reset
            for _ in 0..100_000 {
                core::hint::spin_loop();
            }
            // Deassert reset
            let gctl = self.read32(self.base + dwc3_reg::GCTL);
            self.write32(self.base + dwc3_reg::GCTL, gctl & !GCTL_CORESOFTRESET);
            for _ in 0..10_000 {
                core::hint::spin_loop();
            }

            // ── Step 2: Set host mode ───────────────────────────────────
            let gctl = self.read32(self.base + dwc3_reg::GCTL);
            self.write32(
                self.base + dwc3_reg::GCTL,
                (gctl & !(0x3 << 12)) | GCTL_PRTCAPDIR_HOST | GCTL_DSBLCLKGTNG,
            );

            // ── Step 3: Disable PHY suspend for reliable detection ──────
            if self.is_usb3 {
                let pipe = self.read32(self.base + dwc3_reg::GUSB3PIPECTL0);
                self.write32(
                    self.base + dwc3_reg::GUSB3PIPECTL0,
                    pipe & !PIPECTL_SUSPHY | PIPECTL_DELAYP1TRANS,
                );
            }
            let phy2 = self.read32(self.base + dwc3_reg::GUSB2PHYCFG0);
            self.write32(
                self.base + dwc3_reg::GUSB2PHYCFG0,
                phy2 & !(USB2PHY_SUSPHY | USB2PHY_ENBLSLPM),
            );

            // ── Step 4: Reset xHCI ──────────────────────────────────────
            let cap_len = (self.read32(self.base + xhci_reg::CAPLENGTH) & 0xFF) as usize;
            self.op_base = self.base + cap_len;

            // Halt controller first
            let cmd = self.read32(self.op_base + xhci_reg::USBCMD);
            self.write32(self.op_base + xhci_reg::USBCMD, cmd & !USBCMD_RUN);
            let mut n = 0u32;
            while self.read32(self.op_base + xhci_reg::USBSTS) & USBSTS_HCH == 0 {
                n += 1;
                if n > 100_000 {
                    return Err(());
                }
                core::hint::spin_loop();
            }

            // Issue host reset
            self.write32(self.op_base + xhci_reg::USBCMD, USBCMD_HCRST);
            n = 0;
            while self.read32(self.op_base + xhci_reg::USBCMD) & USBCMD_HCRST != 0 {
                n += 1;
                if n > 100_000 {
                    return Err(());
                }
                core::hint::spin_loop();
            }
            // Wait for Controller Not Ready to clear
            n = 0;
            while self.read32(self.op_base + xhci_reg::USBSTS) & USBSTS_CNR != 0 {
                n += 1;
                if n > 100_000 {
                    return Err(());
                }
                core::hint::spin_loop();
            }

            // ── Step 5: Read capabilities ───────────────────────────────
            let hcs1 = self.read32(self.base + xhci_reg::HCSPARAMS1);
            self.num_ports = ((hcs1 >> 24) & 0xFF) as u8;
            if self.num_ports > MAX_PORTS as u8 {
                self.num_ports = MAX_PORTS as u8;
            }

            // ── Step 6: Power on all ports ──────────────────────────────
            for i in 0..self.num_ports as usize {
                let portsc_addr =
                    self.op_base + xhci_reg::PORTSC_OFFSET + i * xhci_reg::PORTSC_STRIDE;
                let portsc = self.read32(portsc_addr);
                if portsc & PORTSC_PP == 0 {
                    self.write32(portsc_addr, portsc | PORTSC_PP);
                    for _ in 0..50_000 {
                        core::hint::spin_loop();
                    }
                }
            }
        }
        self.state = UsbPortState::Ready;
        Ok(())
    }

    /// Query the status of a specific port (0-based index).
    pub fn port_info(&self, port: u8) -> Option<UsbPortInfo> {
        if self.state != UsbPortState::Ready || port >= self.num_ports {
            return None;
        }
        let portsc_addr =
            self.op_base + xhci_reg::PORTSC_OFFSET + port as usize * xhci_reg::PORTSC_STRIDE;
        let portsc = unsafe { self.read32(portsc_addr) };
        Some(decode_portsc(portsc, port))
    }

    /// Reset a specific port to trigger device re-enumeration.
    pub fn port_reset(&self, port: u8) -> Result<(), ()> {
        if self.state != UsbPortState::Ready || port >= self.num_ports {
            return Err(());
        }
        let portsc_addr =
            self.op_base + xhci_reg::PORTSC_OFFSET + port as usize * xhci_reg::PORTSC_STRIDE;
        unsafe {
            let portsc = self.read32(portsc_addr);
            self.write32(portsc_addr, portsc | PORTSC_PR);
            // Wait for reset to complete (bit clears automatically).
            let mut n = 0u32;
            while self.read32(portsc_addr) & PORTSC_PR != 0 {
                n += 1;
                if n > 200_000 {
                    return Err(());
                }
                core::hint::spin_loop();
            }
        }
        Ok(())
    }

    /// Number of physical ports on this controller.
    pub fn num_ports(&self) -> u8 {
        self.num_ports
    }

    /// Raw PORTSC register for `port` (None until `init()` succeeds or if out
    /// of range). Lets callers inspect Port Link State / connect bits directly.
    pub fn read_portsc(&self, port: u8) -> Option<u32> {
        if self.state != UsbPortState::Ready || port >= self.num_ports {
            return None;
        }
        let addr = self.op_base + xhci_reg::PORTSC_OFFSET + port as usize * xhci_reg::PORTSC_STRIDE;
        Some(unsafe { self.read32(addr) })
    }

    pub fn state(&self) -> UsbPortState {
        self.state
    }

    /// Human-readable speed string.
    pub fn speed_name(speed: UsbSpeed) -> &'static str {
        match speed {
            UsbSpeed::Low => "Low (1.5 Mbps)",
            UsbSpeed::Full => "Full (12 Mbps)",
            UsbSpeed::High => "High (480 Mbps)",
            UsbSpeed::Super => "Super (5 Gbps)",
            UsbSpeed::Unknown => "Unknown",
        }
    }
}

// ---------------------------------------------------------------------------
// Default controller instances
// ---------------------------------------------------------------------------

/// USB3 OTG0 (rear Type-A USB 3.0 port).
pub fn usb3_otg0() -> Dwc3Controller {
    Dwc3Controller::new(memory::RK3588_USB3_OTG0_BASE, true)
}

/// USB3 OTG1 (Type-C USB 3.0 port).
pub fn usb3_otg1() -> Dwc3Controller {
    Dwc3Controller::new(memory::RK3588_USB3_OTG1_BASE, true)
}

/// USB2 Host 0 (front USB 2.0 ports — EHCI base).
pub fn usb2_host0() -> Dwc3Controller {
    Dwc3Controller::new(memory::RK3588_USB2_HOST0_EHCI_BASE, false)
}

/// USB2 Host 1 (internal USB 2.0 header — EHCI base).
pub fn usb2_host1() -> Dwc3Controller {
    Dwc3Controller::new(memory::RK3588_USB2_HOST1_EHCI_BASE, false)
}

/// USB3 Host 2 — DWC3/xHCI controller (blue USB3.0 Type-A on Orange Pi 5B).
/// dr_mode=host, always-on VBUS. SuperSpeed-only on RK3588S: HOST2 has no
/// USB2 PHY (Rockchip USB docs; vendor/mainline DT list only combphy2_psu),
/// so LS/FS/HS devices in the blue port never raise a connect event — see
/// `memory::RK3588_USB_HOST2_XHCI_BASE`. USB2 keyboards/mice belong in the
/// black USB2 ports (OHCI) or the Type-C port.
pub fn usb_host2() -> Dwc3Controller {
    Dwc3Controller::new(memory::RK3588_USB_HOST2_XHCI_BASE, true)
}

// ---------------------------------------------------------------------------
// Pure decode helpers (no MMIO) — shared by port_info() and the boot
// diagnostic, and host-testable in isolation.
// ---------------------------------------------------------------------------

/// Read-only snapshot of one controller's xHCI capability registers.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct UsbCapSnapshot {
    /// Controller responded with a plausible value (not 0, not all-ones).
    pub present: bool,
    /// CAPLENGTH — operational register offset from base (low byte of dword 0).
    pub caplength: u8,
    /// HCIVERSION — xHCI interface version (high half of dword 0).
    pub hci_version: u16,
    /// Number of root-hub ports (HCSPARAMS1[31:24]).
    pub num_ports: u8,
}

/// Decode the xHCI CAPLENGTH/HCIVERSION dword + HCSPARAMS1 into a snapshot.
///
/// `caplength_reg` is the 32-bit read at offset 0x00 (CAPLENGTH in [7:0],
/// HCIVERSION in [31:16]); `hcsparams1` is the read at offset 0x04. A
/// clock-gated or unmapped controller floats the bus to all-ones (or reads
/// back zero), so both are treated as "absent".
pub fn decode_cap(caplength_reg: u32, hcsparams1: u32) -> UsbCapSnapshot {
    UsbCapSnapshot {
        present: caplength_reg != 0 && caplength_reg != 0xFFFF_FFFF,
        caplength: (caplength_reg & 0xFF) as u8,
        hci_version: ((caplength_reg >> 16) & 0xFFFF) as u16,
        num_ports: ((hcsparams1 >> 24) & 0xFF) as u8,
    }
}

/// Decode a raw PORTSC register value into structured port info.
pub fn decode_portsc(portsc: u32, port_id: u8) -> UsbPortInfo {
    let speed_val = (portsc & PORTSC_SPEED_MASK) >> 10;
    UsbPortInfo {
        port_id,
        connected: portsc & PORTSC_CCS != 0,
        enabled: portsc & PORTSC_PED != 0,
        speed: match speed_val {
            SPEED_LOW => UsbSpeed::Low,
            SPEED_FULL => UsbSpeed::Full,
            SPEED_HIGH => UsbSpeed::High,
            SPEED_SUPER => UsbSpeed::Super,
            _ => UsbSpeed::Unknown,
        },
        powered: portsc & PORTSC_PP != 0,
    }
}

// ---------------------------------------------------------------------------
// Boot-time diagnostic
// ---------------------------------------------------------------------------

/// Read-only boot diagnostic: probe every RK3588 USB controller and report
/// presence + raw root-hub port state over the serial console.
///
/// This does NOT mutate any controller — no core reset, no port power-cycle,
/// no enumeration. It answers the empirical question "is the USB host hardware
/// alive and is anything plugged in?" before the full xHCI/HID stack exists.
/// Output goes to the UART because USB-HID input is not yet wired on RK3588
/// (see the RK3588 input path in `main.rs`), so the serial console is the only
/// place a developer can read it.
///
/// SAFETY/PRECONDITION: the caller must have enabled the USB peripheral clocks
/// (RK3588 CRU `enable_all_peripherals`) first — an MMIO read against a
/// clock-gated controller can stall the bus. The USB register window lives in
/// the device-mapped peripheral region `[0xF000_0000, 4 GiB)`, so the reads
/// themselves do not fault.
pub fn diagnostic(uart: &mut crate::drivers::uart::Uart) {
    uart.write_line("nexusai: usb diagnostic (RK3588 DWC3/xHCI, read-only)");

    if !memory::ENABLE_USB_DWC3 {
        uart.write_line("  usb-host disabled at build time (ENABLE_USB_DWC3=false)");
        return;
    }

    // (label, xHCI/DWC3 base) for each controller. Read-only, so USB2 vs USB3
    // glue differences don't matter here.
    let controllers: [(&str, usize); MAX_PORTS] = [
        ("usb3-otg0 (rear Type-A)", memory::RK3588_USB3_OTG0_BASE),
        ("usb3-otg1 (Type-C)", memory::RK3588_USB3_OTG1_BASE),
        ("usb2-host0 (front)", memory::RK3588_USB2_HOST0_EHCI_BASE),
        ("usb2-host1 (header)", memory::RK3588_USB2_HOST1_EHCI_BASE),
    ];

    let mut present_count = 0u32;
    let mut connected_count = 0u32;

    for (name, base) in controllers.iter().copied() {
        uart.write(b"  ");
        uart.write(name.as_bytes());
        uart.write(b" @0x");
        uart.write_hex_u64(base as u64);
        uart.write(b": ");

        let cap_reg =
            unsafe { core::ptr::read_volatile((base + xhci_reg::CAPLENGTH) as *const u32) };
        let hcs1 = unsafe { core::ptr::read_volatile((base + xhci_reg::HCSPARAMS1) as *const u32) };
        let snap = decode_cap(cap_reg, hcs1);

        if !snap.present {
            uart.write(b"ABSENT (CAPLENGTH=0x");
            uart.write_hex_u64(cap_reg as u64);
            uart.write_line(")");
            continue;
        }
        present_count += 1;

        uart.write(b"present hciver=0x");
        uart.write_hex_u64(snap.hci_version as u64);
        uart.write(b" caplen=0x");
        uart.write_hex_u64(snap.caplength as u64);
        uart.write(b" ports=");
        uart.write_dec(snap.num_ports as u32);
        uart.write_line("");

        let op_base = base + snap.caplength as usize;
        let nports = core::cmp::min(snap.num_ports as usize, MAX_PORTS);
        for p in 0..nports {
            let portsc_addr = op_base + xhci_reg::PORTSC_OFFSET + p * xhci_reg::PORTSC_STRIDE;
            let portsc = unsafe { core::ptr::read_volatile(portsc_addr as *const u32) };
            let info = decode_portsc(portsc, p as u8);
            uart.write(b"    port");
            uart.write_dec(p as u32);
            uart.write(b": ");
            if info.connected {
                connected_count += 1;
                uart.write(b"CONNECTED ");
            } else {
                uart.write(b"empty ");
            }
            uart.write(b"speed=");
            uart.write(Dwc3Controller::speed_name(info.speed).as_bytes());
            uart.write(if info.powered {
                b" powered"
            } else {
                b" UNPOWERED"
            });
            uart.write(b" portsc=0x");
            uart.write_hex_u64(portsc as u64);
            uart.write_line("");
        }
    }

    uart.write(b"  usb summary: ");
    uart.write_dec(present_count);
    uart.write(b"/4 controllers present, ");
    uart.write_dec(connected_count);
    uart.write_line(" device(s) connected");
    if present_count == 0 {
        uart.write_line(
            "  => no controller responded (clocks/PHY off, wrong base, or held in reset)",
        );
    } else if connected_count == 0 {
        uart.write_line(
            "  => controllers alive; ports not initialised yet (read-only probe cannot sense devices — see active-probe)",
        );
    }
}

// ---------------------------------------------------------------------------
// Active probe — bring the xHCI host up and re-check for a connected device
// ---------------------------------------------------------------------------

/// Spin-wait roughly `ms` milliseconds using the architected counter, with a
/// crude fallback if the counter frequency reads back zero.
fn delay_ms(ms: u64) {
    let freq = crate::arch::aarch64::counter_frequency_hz();
    if freq == 0 {
        for _ in 0..(ms as usize).saturating_mul(200_000) {
            core::hint::spin_loop();
        }
        return;
    }
    crate::arch::aarch64::wait_cycles(freq.saturating_mul(ms) / 1000);
}

/// Active USB bring-up probe for boot-time hardware testing.
///
/// UNLIKE [`diagnostic`] (which is strictly read-only), this MUTATES controller
/// state: it runs the DWC3/xHCI `init()` sequence (core reset → host mode →
/// disable USB2-PHY suspend → xHCI reset → power ports) on the two OTG (xHCI)
/// controllers, waits for the root-hub connect-detect logic to settle, then
/// re-reads each port. This is the decisive test of whether `init()` alone is
/// enough to sense a plugged-in USB2 device, or whether the RK3588 USB2 PHY
/// needs separate GRF bring-up.
///
/// PRECONDITION: same as `diagnostic` — CRU USB clocks enabled first.
pub fn active_probe(uart: &mut crate::drivers::uart::Uart) {
    uart.write_line("nexusai: usb active-probe (init + re-read; MUTATES controller state)");

    if !memory::ENABLE_USB_DWC3 {
        uart.write_line("  usb-host disabled at build time");
        return;
    }

    let mut controllers = [
        ("usb3-otg0", usb3_otg0()),
        ("usb3-otg1", usb3_otg1()),
        ("usb-host2 (blue Type-A)", usb_host2()),
    ];
    let mut any_connected = false;

    for (name, ctrl) in controllers.iter_mut() {
        uart.write(b"  ");
        uart.write(name.as_bytes());
        uart.write(b": init ");
        match ctrl.init() {
            Ok(()) => {
                uart.write(b"OK ports=");
                uart.write_dec(ctrl.num_ports() as u32);
                uart.write_line("");
            }
            Err(()) => {
                uart.write_line("FAILED (reset/halt timeout)");
                continue;
            }
        }

        // Let the PHY + root-hub port logic sense a device pull-up.
        delay_ms(300);

        for p in 0..ctrl.num_ports() {
            let portsc = ctrl.read_portsc(p).unwrap_or(0);
            let pls = (portsc >> 5) & 0xF;
            let connected = portsc & PORTSC_CCS != 0;

            uart.write(b"    port");
            uart.write_dec(p as u32);
            uart.write(b": portsc=0x");
            uart.write_hex_u64(portsc as u64);
            uart.write(b" pls=");
            uart.write_dec(pls);

            if connected {
                any_connected = true;
                uart.write(b" CONNECTED -> reset ");
                match ctrl.port_reset(p) {
                    Ok(()) => uart.write(b"ok"),
                    Err(()) => uart.write(b"FAILED"),
                }
                if let Some(info) = ctrl.port_info(p) {
                    uart.write(b" speed=");
                    uart.write(Dwc3Controller::speed_name(info.speed).as_bytes());
                }
            } else {
                uart.write(b" no-connect");
            }
            uart.write_line("");
        }
    }

    if any_connected {
        uart.write_line(
            "  => DEVICE SENSED after init — USB2 path works; Phase 2 = finish enumeration",
        );
    } else {
        uart.write_line(
            "  => still no connect after init — RK3588 USB2 PHY likely needs GRF bring-up (plan Appendix A)",
        );
    }
}
