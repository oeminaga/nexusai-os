//! Storage devices for the interaction-log raw regions (2026-12-09).
//!
//! One 512-byte-sector read/write over every device the collector may live
//! on: the boot medium (virtio-blk under QEMU, the microSD on the 5B LLM
//! images), an eMMC (`blk_emmc`: the RK3588 SDHCI, or an SDHCI found on PCI
//! under QEMU) and an NVMe SSD (`blk_nvme`, found by PCI class 01:08:02).
//! Which device is the collector is decided by `io_collector_pick`.
//!
//! Limits, stated so nobody mistakes them for verified paths:
//! - RK3588 has no PCIe host driver yet (`pci::enumerate_devices` returns
//!   nothing there), so NVMe is found only under QEMU today; the M.2 boards
//!   (5 Plus / Ultra / AI Station) need that driver first.  The 5B has no
//!   M.2 M-key slot: its eMMC is the second device there.
//! - eMMC runs the driver's PIO path at the identification clock the
//!   controller comes up with; no HS200 tuning.  Board-unverified.
//! - NVMe drives formatted with 4 KiB sectors are written by
//!   read-modify-write of the 4 KiB block holding the 512-byte sector.
//!
//! Main-loop only (the interaction log's pump); every device sits behind a
//! try-lock so a re-entrant call fails instead of corrupting a transfer.

use super::io_collector_pick::{Dev, SECTOR};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

#[cfg(feature = "board-local-llm")]
use crate::drivers::blk_dwmmc as boot;
#[cfg(not(feature = "board-local-llm"))]
use crate::drivers::blk_virtio as boot;

/// Test hook: devices that refuse every transfer (`fault inject
/// io-log-dev-fail <dev>`), one bit per `Dev::index`.
static FAILING: AtomicU8 = AtomicU8::new(0);

pub fn fault_fail(dev: Dev, on: bool) {
    let bit = 1u8 << dev.index();
    if on {
        FAILING.fetch_or(bit, Ordering::Relaxed);
    } else {
        FAILING.fetch_and(!bit, Ordering::Relaxed);
    }
}

fn failing(dev: Dev) -> bool {
    FAILING.load(Ordering::Relaxed) & (1u8 << dev.index()) != 0
}

struct Slot<T> {
    busy: AtomicBool,
    value: UnsafeCell<Option<T>>,
}

// SAFETY: `value` is only reached through `with`, which holds `busy`.
unsafe impl<T> Sync for Slot<T> {}

impl<T> Slot<T> {
    #[allow(dead_code)]
    const fn new() -> Self {
        Self {
            busy: AtomicBool::new(false),
            value: UnsafeCell::new(None),
        }
    }

    #[allow(dead_code)]
    fn with<R>(&self, f: impl FnOnce(&mut Option<T>) -> R) -> Option<R> {
        if self.busy.swap(true, Ordering::Acquire) {
            return None;
        }
        // SAFETY: `busy` is held, so this is the only reference.
        let r = f(unsafe { &mut *self.value.get() });
        self.busy.store(false, Ordering::Release);
        Some(r)
    }
}

/// Bring every device up once (idempotent).  Returns nothing: `capacity`
/// tells afterwards which devices answered.
pub fn probe_all() {
    #[cfg(feature = "blk-emmc")]
    emmc::probe();
    #[cfg(feature = "blk-nvme-m2")]
    nvme::probe();
}

/// Device size in 512-byte sectors; `None` = absent / did not answer.
pub fn capacity(dev: Dev) -> Option<u64> {
    match dev {
        Dev::Boot => boot::capacity_sectors(),
        #[cfg(feature = "blk-emmc")]
        Dev::Emmc => emmc::capacity(),
        #[cfg(feature = "blk-nvme-m2")]
        Dev::Nvme => nvme::capacity(),
        #[allow(unreachable_patterns)]
        _ => None,
    }
}

pub fn read(dev: Dev, lba: u64, out: &mut [u8; SECTOR]) -> bool {
    if failing(dev) {
        return false;
    }
    match dev {
        Dev::Boot => usize::try_from(lba).is_ok_and(|l| boot::read_blocks(l, &mut out[..]).is_ok()),
        #[cfg(feature = "blk-emmc")]
        Dev::Emmc => emmc::read(lba, out),
        #[cfg(feature = "blk-nvme-m2")]
        Dev::Nvme => nvme::read(lba, out),
        #[allow(unreachable_patterns)]
        _ => false,
    }
}

pub fn write(dev: Dev, lba: u64, sector: &[u8; SECTOR]) -> bool {
    if failing(dev) {
        return false;
    }
    match dev {
        Dev::Boot => {
            let Ok(l) = usize::try_from(lba) else {
                return false;
            };
            #[cfg(feature = "board-local-llm")]
            {
                boot::write_blocks(l, core::slice::from_ref(sector)).is_ok()
            }
            #[cfg(not(feature = "board-local-llm"))]
            {
                boot::write_blocks(l, &sector[..]).is_ok()
            }
        }
        #[cfg(feature = "blk-emmc")]
        Dev::Emmc => emmc::write(lba, sector),
        #[cfg(feature = "blk-nvme-m2")]
        Dev::Nvme => nvme::write(lba, sector),
        #[allow(unreachable_patterns)]
        _ => false,
    }
}

/// Where the device was found, for `log io collector`.
pub fn describe(dev: Dev) -> &'static str {
    match dev {
        Dev::Boot => {
            if cfg!(feature = "board-local-llm") {
                "boot microSD"
            } else {
                "boot virtio-blk"
            }
        }
        Dev::Emmc => {
            if !cfg!(feature = "blk-emmc") {
                "no driver in this build"
            } else if cfg!(feature = "soc-rk3588") {
                "RK3588 SDHCI"
            } else {
                "SDHCI on PCI"
            }
        }
        Dev::Nvme => {
            if !cfg!(feature = "blk-nvme-m2") {
                "no driver in this build"
            } else if cfg!(feature = "board-orangepi-5-plus") {
                "M.2 NVMe on pcie3x4"
            } else if cfg!(feature = "soc-rk3588") {
                "M.2 (needs the RK3588 PCIe host driver)"
            } else {
                "NVMe on PCI"
            }
        }
    }
}

/// Find BAR0 of the first PCI function of `class`/`subclass` (QEMU's flat
/// ECAM; empty on RK3588 until its PCIe host driver exists).
#[cfg(any(feature = "blk-emmc", feature = "blk-nvme-m2"))]
#[allow(dead_code)]
fn pci_bar0(class: u8, subclass: u8) -> Option<usize> {
    // Orange Pi 5 Plus (2026-12-16): the M.2 slot sits behind pcie3x4.
    #[cfg(feature = "board-orangepi-5-plus")]
    {
        use crate::drivers::pcie_rk3588 as rc;
        let st = rc::probe_all();
        for (i, s) in st.iter().enumerate() {
            if s.link && (s.class >> 16) as u8 == class && (s.class >> 8) as u8 == subclass {
                return rc::assign_bar(i, 0);
            }
        }
        return None;
    }
    #[allow(unreachable_code)]
    use crate::drivers::pci;
    let mut found = None;
    pci::enumerate_devices(|d| {
        if d.class_code == class && d.subclass == subclass {
            found = pci::alloc_and_program_bar0(&d);
            return found.is_none();
        }
        true
    });
    found
}

#[cfg(feature = "blk-emmc")]
mod emmc {
    use super::{Slot, SECTOR};
    use crate::drivers::blk_emmc::{EmmcDevice, EmmcState, BLOCK_SIZE};

    const _: () = assert!(BLOCK_SIZE == SECTOR);

    static DEV: Slot<EmmcDevice> = Slot::new();
    static mut PROBED: bool = false;

    fn base() -> Option<usize> {
        #[cfg(feature = "soc-rk3588")]
        {
            Some(crate::kernel::memory::RK3588S_EMMC_BASE)
        }
        #[cfg(not(feature = "soc-rk3588"))]
        {
            // PCI class 08 (base system peripheral), subclass 05 (SD host).
            super::pci_bar0(0x08, 0x05)
        }
    }

    pub fn probe() {
        // SAFETY: main-loop only (module doc).
        unsafe {
            if PROBED {
                return;
            }
            PROBED = true;
        }
        let Some(b) = base() else { return };
        let mut dev = EmmcDevice::new(b);
        if dev.init().is_ok() && dev.state() == EmmcState::Ready && dev.block_count > 0 {
            let _ = DEV.with(|s| *s = Some(dev));
        }
    }

    pub fn capacity() -> Option<u64> {
        DEV.with(|s| s.as_ref().map(|d| d.block_count)).flatten()
    }

    pub fn read(lba: u64, out: &mut [u8; SECTOR]) -> bool {
        DEV.with(|s| s.as_mut().is_some_and(|d| d.read_block(lba, out).is_ok()))
            .unwrap_or(false)
    }

    pub fn write(lba: u64, sector: &[u8; SECTOR]) -> bool {
        DEV.with(|s| {
            s.as_mut()
                .is_some_and(|d| d.write_block(lba, sector).is_ok())
        })
        .unwrap_or(false)
    }
}

#[cfg(feature = "blk-nvme-m2")]
mod nvme {
    use super::{Slot, SECTOR};
    use crate::drivers::blk_nvme::{NvmeDevice, NvmeState};

    /// Largest logical block the bounce buffer holds.
    const MAX_LBA: usize = 4096;

    /// DMA bounce buffer: page-aligned so PRP1 alone covers it.
    #[repr(C, align(4096))]
    struct Bounce([u8; MAX_LBA]);

    struct Nvme {
        dev: NvmeDevice,
        /// 512-byte sectors per device logical block (1 or 8).
        per: u64,
    }

    static DEV: Slot<Nvme> = Slot::new();
    static mut PROBED: bool = false;
    static mut BUF: Bounce = Bounce([0; MAX_LBA]);

    pub fn probe() {
        // SAFETY: main-loop only (module doc).
        unsafe {
            if PROBED {
                return;
            }
            PROBED = true;
        }
        // PCI class 01 (mass storage), subclass 08 (non-volatile memory).
        let Some(bar0) = super::pci_bar0(0x01, 0x08) else {
            return;
        };
        let mut dev = NvmeDevice::new(bar0);
        if dev.init().is_err() || dev.state() != NvmeState::Ready {
            return;
        }
        let size = dev.lba_size as usize;
        if size < SECTOR || size > MAX_LBA || size % SECTOR != 0 || dev.ns_lba_count == 0 {
            return;
        }
        let per = (size / SECTOR) as u64;
        let _ = DEV.with(|s| *s = Some(Nvme { dev, per }));
    }

    pub fn capacity() -> Option<u64> {
        DEV.with(|s| s.as_ref().map(|n| n.dev.ns_lba_count.saturating_mul(n.per)))
            .flatten()
    }

    fn buf() -> &'static mut [u8; MAX_LBA] {
        // SAFETY: only reached under the `DEV` try-lock, main loop only.
        unsafe { &mut (*core::ptr::addr_of_mut!(BUF)).0 }
    }

    fn dma_clean(b: &[u8]) {
        let start = b.as_ptr() as usize;
        crate::arch::aarch64::clean_data_cache_range(start, start + b.len());
    }

    fn dma_inval(b: &[u8]) {
        let start = b.as_ptr() as usize;
        crate::arch::aarch64::invalidate_data_cache_range(start, start + b.len());
    }

    fn read_block(n: &mut Nvme, block: u64, size: usize) -> bool {
        let b = &mut buf()[..size];
        dma_clean(b);
        let ok = n.dev.read_lba(block, b).is_ok();
        dma_inval(b);
        ok
    }

    pub fn read(lba: u64, out: &mut [u8; SECTOR]) -> bool {
        DEV.with(|s| {
            let Some(n) = s.as_mut() else { return false };
            let size = n.dev.lba_size as usize;
            let off = ((lba % n.per) as usize) * SECTOR;
            if !read_block(n, lba / n.per, size) {
                return false;
            }
            out.copy_from_slice(&buf()[off..off + SECTOR]);
            true
        })
        .unwrap_or(false)
    }

    pub fn write(lba: u64, sector: &[u8; SECTOR]) -> bool {
        DEV.with(|s| {
            let Some(n) = s.as_mut() else { return false };
            let size = n.dev.lba_size as usize;
            let block = lba / n.per;
            // 4 KiB-sector drive: read the block first, change one sector.
            if n.per > 1 && !read_block(n, block, size) {
                return false;
            }
            let off = ((lba % n.per) as usize) * SECTOR;
            buf()[off..off + SECTOR].copy_from_slice(sector);
            let b = &buf()[..size];
            dma_clean(b);
            n.dev.write_lba(block, b).is_ok()
        })
        .unwrap_or(false)
    }
}
