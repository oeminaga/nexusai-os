//! Hardware watchdog backends (FAULT workstream, 2026-09-29).
//!
//! RK3588: the non-secure `DesignWare` WDT at `0xFEAF_0000` (register facts in
//! `kernel::wdt_regs`, shared with the first stage, which already armed it at
//! TOP 15 ≈ 89 s; the kernel re-programs TOP 13 ≈ 22.4 s).  `WDT_EN` cannot
//! be cleared by software once set (`dw_wdt.c` `stop()` needs a reset line), so
//! every kernel that boots after the skeleton MUST pet it.  Reset routing
//! (`CRU_GLB_RST_CON`, SGRF wdt reset enable) is done at EL3 by the skeleton
//! and again by TF-A BL31.  board-verify: Board batch A1/A5.
//!
//! QEMU virt: the Intel 6300ESB PCI watchdog (`-device i6300esb`), programmed
//! per qemu `hw/watchdog/wdt_i6300esb.c`.  QEMU virt has NO SP805 — `0x0901_0000`
//! is the PL031 RTC — which is why power.rs's SP805 driver was deleted.
//! Without the device (make run, HVF) there is no hardware watchdog and
//! `kernel::fault` says so at boot.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    None = 0,
    DwWdt = 1,
    I6300esb = 2,
}

impl Backend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::DwWdt => "dw-wdt",
            Self::I6300esb => "i6300esb",
        }
    }
}

static BACKEND: AtomicU8 = AtomicU8::new(Backend::None as u8);
static ARMED: AtomicBool = AtomicBool::new(false);
static TIMEOUT_MS: AtomicU32 = AtomicU32::new(0);
static PETS: AtomicU32 = AtomicU32::new(0);

pub fn backend() -> Backend {
    match BACKEND.load(Ordering::Acquire) {
        1 => Backend::DwWdt,
        2 => Backend::I6300esb,
        _ => Backend::None,
    }
}

pub fn armed() -> bool {
    ARMED.load(Ordering::Acquire)
}

pub fn timeout_ms() -> u32 {
    TIMEOUT_MS.load(Ordering::Acquire)
}

pub fn pet_count() -> u32 {
    PETS.load(Ordering::Relaxed)
}

pub fn probe() -> Backend {
    let b = imp::probe();
    BACKEND.store(b as u8, Ordering::Release);
    b
}

/// QEMU: read-and-clear the i6300esb "previous reboot was the watchdog"
/// flag.  RK3588: always false (the evidence is `CRU_GLB_RST_ST`).
pub fn take_previous_reset_was_watchdog() -> bool {
    imp::take_previous_reset_was_watchdog()
}

/// Arm (or re-program) the watchdog; returns the effective timeout.
pub fn arm(timeout_ms: u32) -> Option<u32> {
    if backend() == Backend::None {
        return None;
    }
    let effective = imp::arm(timeout_ms);
    TIMEOUT_MS.store(effective, Ordering::Release);
    ARMED.store(true, Ordering::Release);
    Some(effective)
}

#[inline]
pub fn pet() {
    if ARMED.load(Ordering::Relaxed) {
        imp::pet();
        PETS.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(feature = "soc-rk3588")]
pub fn comp_params_1() -> u32 {
    imp::comp_params_1()
}

#[cfg(feature = "soc-rk3588")]
mod imp {
    use super::Backend;
    use crate::kernel::wdt_regs as r;

    #[inline(always)]
    unsafe fn w(off: usize, v: u32) {
        ((r::WDT_NS_BASE + off) as *mut u32).write_volatile(v)
    }

    #[inline(always)]
    unsafe fn rd(off: usize) -> u32 {
        ((r::WDT_NS_BASE + off) as *const u32).read_volatile()
    }

    pub fn probe() -> Backend {
        // Ungate pclk/tclk BEFORE the first WDT access: an MMIO access to an
        // unclocked RK3588 block stalls the bus with no abort (2026-07-02
        // GPIO4 freeze, blk_dwmmc.rs power_cycle_card).
        // SAFETY: CRU CLKGATE_CON15 is in the Device window; HIWORD write.
        unsafe {
            ((r::CRU_BASE + r::CRU_CLKGATE_CON15) as *mut u32).write_volatile(r::WDT0_CLK_UNGATE)
        };
        Backend::DwWdt
    }

    pub fn take_previous_reset_was_watchdog() -> bool {
        false
    }

    pub fn arm(timeout_ms: u32) -> u32 {
        let top = r::dw_wdt_top_for_ms(timeout_ms, r::DW_WDT_CLK_HZ);
        // SAFETY: WDT MMIO in the Device window; sequence per Linux
        // dw_wdt_start(): TORR, kick, CR (EN, RMOD=0 = reset on expiry).
        unsafe {
            w(r::WDT_TORR, r::torr_value(top));
            w(r::WDT_CRR, r::DW_WDT_KICK);
            let cr = rd(r::WDT_CR);
            w(r::WDT_CR, (cr & !r::WDT_CR_RMOD) | r::WDT_CR_EN);
        }
        r::dw_wdt_period_ms(top, r::DW_WDT_CLK_HZ) as u32
    }

    #[inline]
    pub fn pet() {
        // SAFETY: WDT MMIO; the kick value restarts the counter.
        unsafe { w(r::WDT_CRR, r::DW_WDT_KICK) }
    }

    pub fn comp_params_1() -> u32 {
        // SAFETY: read-only ID register.
        unsafe { rd(r::WDT_COMP_PARAMS_1) }
    }
}

#[cfg(not(feature = "soc-rk3588"))]
mod imp {
    use super::Backend;
    use crate::drivers::pci::PciDevice;
    use crate::kernel::fault_policy as fp;
    use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

    // qemu include/hw/pci/pci_ids.h: PCI_VENDOR_ID_INTEL, PCI_DEVICE_ID_INTEL_ESB_9.
    const VENDOR_INTEL: u16 = 0x8086;
    const DEVICE_6300ESB: u16 = 0x25AB;
    // qemu hw/watchdog/wdt_i6300esb.c register map.
    const ESB_CONFIG_REG: usize = 0x60;
    const ESB_LOCK_REG: usize = 0x68;
    const ESB_TIMER1_REG: usize = 0x00;
    const ESB_TIMER2_REG: usize = 0x04;
    const ESB_RELOAD_REG: usize = 0x0C;
    const ESB_WDT_ENABLE: u8 = 1 << 1;
    /// CONFIG: reboot enabled (bit5=0), 1 kHz scale (bit2=0), stage-1 IRQ off (0b11).
    const ESB_CONFIG_REBOOT_1KHZ_NOIRQ: u16 = 0x0003;
    const ESB_UNLOCK1: u16 = 0x80;
    const ESB_UNLOCK2: u16 = 0x86;
    const ESB_WDT_RELOAD: u16 = 1 << 8;
    const ESB_WDT_TIMEOUT_FLAG: u16 = 1 << 9;

    static BAR: AtomicUsize = AtomicUsize::new(0);
    static BUS: AtomicU8 = AtomicU8::new(0);
    static DEV: AtomicU8 = AtomicU8::new(0);
    static FUNC: AtomicU8 = AtomicU8::new(0);

    fn dev() -> PciDevice {
        PciDevice {
            bus: BUS.load(Ordering::Relaxed),
            device: DEV.load(Ordering::Relaxed),
            function: FUNC.load(Ordering::Relaxed),
            vendor_id: VENDOR_INTEL,
            device_id: DEVICE_6300ESB,
            class_code: 0,
            subclass: 0,
        }
    }

    unsafe fn w16(off: usize, v: u16) {
        // Safety: BAR holds the 6300ESB's assigned MMIO base (captured at
        // PCI probe); off is a fixed TCO-register offset within that window.
        unsafe { ((BAR.load(Ordering::Relaxed) + off) as *mut u16).write_volatile(v) };
    }

    unsafe fn w32(off: usize, v: u32) {
        // Safety: same BAR-window contract as w16.
        unsafe { ((BAR.load(Ordering::Relaxed) + off) as *mut u32).write_volatile(v) };
    }

    unsafe fn r16(off: usize) -> u16 {
        // Safety: same BAR-window contract as w16.
        unsafe { ((BAR.load(Ordering::Relaxed) + off) as *const u16).read_volatile() }
    }

    /// Every timer/reload write must be preceded by the 0x80, 0x86 unlock.
    unsafe fn unlock() {
        // Safety: forwards w16's BAR-window contract.
        unsafe {
            w16(ESB_RELOAD_REG, ESB_UNLOCK1);
            w16(ESB_RELOAD_REG, ESB_UNLOCK2);
        }
    }

    pub fn probe() -> Backend {
        let mut found: Option<PciDevice> = None;
        crate::drivers::pci::enumerate_devices(|d| {
            if d.vendor_id == VENDOR_INTEL && d.device_id == DEVICE_6300ESB {
                found = Some(d);
                false
            } else {
                true
            }
        });
        let Some(d) = found else {
            return Backend::None;
        };
        let Some(bar) = crate::drivers::pci::alloc_and_program_bar0(&d) else {
            return Backend::None;
        };
        BUS.store(d.bus, Ordering::Relaxed);
        DEV.store(d.device, Ordering::Relaxed);
        FUNC.store(d.function, Ordering::Relaxed);
        BAR.store(bar, Ordering::Release);
        Backend::I6300esb
    }

    pub fn take_previous_reset_was_watchdog() -> bool {
        if BAR.load(Ordering::Acquire) == 0 {
            return false;
        }
        // SAFETY: BAR0 programmed inside the PCI MMIO window by probe().
        unsafe {
            let fired = r16(ESB_RELOAD_REG) & ESB_WDT_TIMEOUT_FLAG != 0;
            if fired {
                unlock();
                w16(ESB_RELOAD_REG, ESB_WDT_TIMEOUT_FLAG);
            }
            fired
        }
    }

    pub fn arm(timeout_ms: u32) -> u32 {
        let preload = fp::esb_preload_for_stage_ms(timeout_ms / 2);
        let d = dev();
        d.write_u16(ESB_CONFIG_REG, ESB_CONFIG_REBOOT_1KHZ_NOIRQ);
        // SAFETY: BAR0 MMIO as above.
        unsafe {
            unlock();
            w32(ESB_TIMER1_REG, preload);
            unlock();
            w32(ESB_TIMER2_REG, preload);
            unlock();
            w16(ESB_RELOAD_REG, ESB_WDT_RELOAD);
        }
        // Enable, NOT locked: a later arm() may re-program it.
        d.write_u8(ESB_LOCK_REG, ESB_WDT_ENABLE);
        fp::esb_total_ms(preload)
    }

    pub fn pet() {
        // SAFETY: BAR0 MMIO as above.
        unsafe {
            unlock();
            w16(ESB_RELOAD_REG, ESB_WDT_RELOAD);
        }
    }
}
