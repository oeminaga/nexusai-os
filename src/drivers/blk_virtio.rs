extern crate alloc;

use core::alloc::Layout;
use core::cell::UnsafeCell;
use core::sync::atomic::{fence, AtomicU32, Ordering};

use crate::drivers::pci::{
    self, PciDevice, VirtioPciDevice, VIRTIO_MSI_NO_VECTOR, VIRTIO_PCI_COMMON_GF,
    VIRTIO_PCI_COMMON_GFSELECT, VIRTIO_PCI_COMMON_Q_AVAILHI, VIRTIO_PCI_COMMON_Q_AVAILLO,
    VIRTIO_PCI_COMMON_Q_DESCHI, VIRTIO_PCI_COMMON_Q_DESCLO, VIRTIO_PCI_COMMON_Q_ENABLE,
    VIRTIO_PCI_COMMON_Q_MSIX, VIRTIO_PCI_COMMON_Q_NOFF, VIRTIO_PCI_COMMON_Q_SELECT,
    VIRTIO_PCI_COMMON_Q_SIZE, VIRTIO_PCI_COMMON_Q_USEDHI, VIRTIO_PCI_COMMON_Q_USEDLO,
    VIRTIO_PCI_COMMON_STATUS,
};

const VIRTIO_PCI_VENDOR_ID: u16 = 0x1AF4;
const VIRTIO_BLK_TRANSITIONAL_DEVICE_ID: u16 = 0x1001;
const VIRTIO_BLK_MODERN_DEVICE_ID: u16 = 0x1042;

const STATUS_ACK: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FEATURES_OK: u8 = 8;

const VIRTIO_F_VERSION_1: u32 = 1;

const VIRTQ_DESC_F_NEXT: u16 = 1;
const VIRTQ_DESC_F_WRITE: u16 = 2;

const VIRTIO_BLK_T_IN: u32 = 0;
const VIRTIO_BLK_T_OUT: u32 = 1;
const VIRTIO_BLK_S_OK: u8 = 0;

const QUEUE_INDEX: u16 = 0;
const QUEUE_SIZE: u16 = 4;
pub const SECTOR_SIZE: usize = 512;
const REQUEST_TIMEOUT_SPINS: usize = 2_000_000;

#[repr(C)]
#[derive(Copy, Clone)]
struct Desc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

#[repr(C)]
struct Avail {
    flags: u16,
    idx: u16,
    ring: [u16; QUEUE_SIZE as usize],
    used_event: u16,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct UsedElem {
    id: u32,
    len: u32,
}

#[repr(C)]
struct Used {
    flags: u16,
    idx: u16,
    ring: [UsedElem; QUEUE_SIZE as usize],
    avail_event: u16,
}

#[repr(C, align(16))]
struct DescTable {
    entries: [Desc; QUEUE_SIZE as usize],
}

#[repr(C, align(2))]
struct AvailRing {
    inner: Avail,
}

#[repr(C, align(4))]
struct UsedRing {
    inner: Used,
}

#[repr(C, align(16))]
struct RequestState {
    header: BlkReqHeader,
    data: [u8; SECTOR_SIZE],
    status: u8,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct BlkReqHeader {
    request_type: u32,
    reserved: u32,
    sector: u64,
}

struct VirtioBlk {
    capacity_sectors: u64,
    notify_addr: usize,
    desc: *mut DescTable,
    avail: *mut AvailRing,
    used: *mut UsedRing,
    request: *mut RequestState,
    avail_idx: u16,
    used_idx: u16,
}

struct GlobalVirtioBlk {
    inner: UnsafeCell<Option<VirtioBlk>>,
}

unsafe impl Sync for GlobalVirtioBlk {}

impl GlobalVirtioBlk {
    const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(None),
        }
    }

    fn with_mut<R>(&self, f: impl FnOnce(&mut Option<VirtioBlk>) -> R) -> R {
        // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
        let slot = unsafe { &mut *self.inner.get() };
        f(slot)
    }

    fn with_ref<R>(&self, f: impl FnOnce(&Option<VirtioBlk>) -> R) -> R {
        // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
        let slot = unsafe { &*self.inner.get() };
        f(slot)
    }
}

static DRIVER: GlobalVirtioBlk = GlobalVirtioBlk::new();

static BLK_REQ_START: AtomicU32 = AtomicU32::new(0);
static BLK_REQ_OK: AtomicU32 = AtomicU32::new(0);
static BLK_REQ_ERR: AtomicU32 = AtomicU32::new(0);
static BLK_REQ_TIMEOUT: AtomicU32 = AtomicU32::new(0);
static BLK_REQ_LAST_SPINS: AtomicU32 = AtomicU32::new(0);

// Safety: pointer and length are derived from a valid allocation; length is bounded to the allocated region.
unsafe fn alloc_zeroed<T>() -> Option<*mut T> {
    // Safety: Layout::new::<T>() is a valid layout by construction; the
    // null check below handles allocation failure.
    let ptr = unsafe { alloc::alloc::alloc_zeroed(Layout::new::<T>()) }.cast::<T>();
    if ptr.is_null() {
        None
    } else {
        Some(ptr)
    }
}

fn find_block_device() -> Option<PciDevice> {
    let mut found = None;
    pci::enumerate_devices(|device| {
        if device.vendor_id == VIRTIO_PCI_VENDOR_ID
            && (device.device_id == VIRTIO_BLK_TRANSITIONAL_DEVICE_ID
                || device.device_id == VIRTIO_BLK_MODERN_DEVICE_ID)
        {
            found = Some(device);
            return false;
        }
        true
    });
    found
}

fn read_device_capacity(transport: &VirtioPciDevice) -> Option<u64> {
    let base = transport.get_device_cfg_base()?;
    // Safety: MMIO address is valid for this virtio device BAR; single-threaded cooperative kernel prevents concurrent access.
    Some(unsafe { core::ptr::read_volatile(base as *const u64) })
}

fn flush_range(start: usize, len: usize) {
    crate::arch::aarch64::flush_data_cache_range(start, start + len);
}

fn init_driver() -> Option<VirtioBlk> {
    let pci_device = find_block_device()?;
    let transport = VirtioPciDevice::new_silent(pci_device)?;
    transport.enable_device();

    transport.write_common_u8(VIRTIO_PCI_COMMON_STATUS, 0)?;
    transport.write_common_u8(VIRTIO_PCI_COMMON_STATUS, STATUS_ACK | STATUS_DRIVER)?;

    // C-BLK write-fence note (OTA-1, 2026-10-10): we deliberately do NOT ack
    // VIRTIO_BLK_F_FLUSH (feature bit 9) here. QEMU's `virtio_blk_set_features`
    // (hw/block/virtio-blk.c) only enables its host-side write cache when the
    // guest acks that bit (virtio 1.2 §5.2.3/§5.2.5); unacked, the device runs
    // write-through, so every completed CMD24/CMD25-equivalent request is
    // already durable and `block_dev::VirtioBlkDevice::flush` can be a no-op
    // `Ok(())` instead of implementing VIRTIO_BLK_T_FLUSH.
    transport.write_common_u32(VIRTIO_PCI_COMMON_GFSELECT, 0)?;
    transport.write_common_u32(VIRTIO_PCI_COMMON_GF, 0)?;
    transport.write_common_u32(VIRTIO_PCI_COMMON_GFSELECT, 1)?;
    transport.write_common_u32(VIRTIO_PCI_COMMON_GF, VIRTIO_F_VERSION_1)?;

    transport.write_common_u8(
        VIRTIO_PCI_COMMON_STATUS,
        STATUS_ACK | STATUS_DRIVER | STATUS_FEATURES_OK,
    )?;
    let status = transport.read_common_u8(VIRTIO_PCI_COMMON_STATUS)?;
    if (status & STATUS_FEATURES_OK) == 0 {
        return None;
    }

    // Safety: pointer and length are derived from a valid allocation; length is bounded to the allocated region.
    let desc = unsafe { alloc_zeroed::<DescTable>()? };
    // Safety: pointer and length are derived from a valid allocation; length is bounded to the allocated region.
    let avail = unsafe { alloc_zeroed::<AvailRing>()? };
    // Safety: pointer and length are derived from a valid allocation; length is bounded to the allocated region.
    let used = unsafe { alloc_zeroed::<UsedRing>()? };
    // Safety: pointer and length are derived from a valid allocation; length is bounded to the allocated region.
    let request = unsafe { alloc_zeroed::<RequestState>()? };

    transport.write_common_u16(VIRTIO_PCI_COMMON_Q_SELECT, QUEUE_INDEX)?;
    let queue_max = transport.read_common_u16(VIRTIO_PCI_COMMON_Q_SIZE)?;
    if queue_max == 0 {
        return None;
    }
    let queue_notify_off = transport.read_common_u16(VIRTIO_PCI_COMMON_Q_NOFF)?;
    transport.write_common_u16(VIRTIO_PCI_COMMON_Q_SIZE, QUEUE_SIZE)?;
    transport.write_common_u16(VIRTIO_PCI_COMMON_Q_MSIX, VIRTIO_MSI_NO_VECTOR)?;

    let desc_addr = desc as u64;
    let avail_addr = avail as u64;
    let used_addr = used as u64;

    transport.write_common_u32(VIRTIO_PCI_COMMON_Q_DESCLO, desc_addr as u32)?;
    transport.write_common_u32(VIRTIO_PCI_COMMON_Q_DESCHI, (desc_addr >> 32) as u32)?;
    transport.write_common_u32(VIRTIO_PCI_COMMON_Q_AVAILLO, avail_addr as u32)?;
    transport.write_common_u32(VIRTIO_PCI_COMMON_Q_AVAILHI, (avail_addr >> 32) as u32)?;
    transport.write_common_u32(VIRTIO_PCI_COMMON_Q_USEDLO, used_addr as u32)?;
    transport.write_common_u32(VIRTIO_PCI_COMMON_Q_USEDHI, (used_addr >> 32) as u32)?;
    transport.write_common_u16(VIRTIO_PCI_COMMON_Q_ENABLE, 1)?;

    let notify_addr = transport.get_notify_addr(queue_notify_off)?;
    let capacity_sectors = read_device_capacity(&transport)?;

    flush_range(desc as usize, core::mem::size_of::<DescTable>());
    flush_range(avail as usize, core::mem::size_of::<AvailRing>());
    flush_range(used as usize, core::mem::size_of::<UsedRing>());
    flush_range(request as usize, core::mem::size_of::<RequestState>());

    transport.write_common_u8(
        VIRTIO_PCI_COMMON_STATUS,
        STATUS_ACK | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK,
    )?;

    Some(VirtioBlk {
        capacity_sectors,
        notify_addr,
        desc,
        avail,
        used,
        request,
        avail_idx: 0,
        used_idx: 0,
    })
}

impl VirtioBlk {
    fn transfer(
        &mut self,
        sector: u64,
        buffer: &mut [u8; SECTOR_SIZE],
        write: bool,
    ) -> Result<(), ()> {
        BLK_REQ_START.fetch_add(1, Ordering::Relaxed);
        // Safety: MMIO address is valid for this virtio device BAR; single-threaded cooperative kernel prevents concurrent access.
        unsafe {
            let head: u16 = 0;
            let avail_slot = (self.avail_idx as usize) % (QUEUE_SIZE as usize);

            (*self.request).header = BlkReqHeader {
                request_type: if write {
                    VIRTIO_BLK_T_OUT
                } else {
                    VIRTIO_BLK_T_IN
                },
                reserved: 0,
                sector,
            };
            if write {
                (*self.request).data.copy_from_slice(buffer);
            }
            (*self.request).status = 0xFF;

            core::ptr::write_volatile(
                &raw mut (*self.desc).entries[0],
                Desc {
                    addr: core::ptr::addr_of!((*self.request).header) as u64,
                    len: core::mem::size_of::<BlkReqHeader>() as u32,
                    flags: VIRTQ_DESC_F_NEXT,
                    next: 1,
                },
            );
            core::ptr::write_volatile(
                &raw mut (*self.desc).entries[1],
                Desc {
                    addr: core::ptr::addr_of!((*self.request).data) as u64,
                    len: SECTOR_SIZE as u32,
                    flags: if write {
                        VIRTQ_DESC_F_NEXT
                    } else {
                        VIRTQ_DESC_F_NEXT | VIRTQ_DESC_F_WRITE
                    },
                    next: 2,
                },
            );
            core::ptr::write_volatile(
                &raw mut (*self.desc).entries[2],
                Desc {
                    addr: core::ptr::addr_of!((*self.request).status) as u64,
                    len: 1,
                    flags: VIRTQ_DESC_F_WRITE,
                    next: 0,
                },
            );

            // Guard against malformed requests; never notify the device when
            // descriptors look invalid.
            let d0 = core::ptr::read_volatile(&raw const (*self.desc).entries[0]);
            let d1 = core::ptr::read_volatile(&raw const (*self.desc).entries[1]);
            let d2 = core::ptr::read_volatile(&raw const (*self.desc).entries[2]);
            if d0.addr == 0
                || d1.addr == 0
                || d2.addr == 0
                || d0.len == 0
                || d1.len == 0
                || d2.len == 0
            {
                BLK_REQ_ERR.fetch_add(1, Ordering::Relaxed);
                return Err(());
            }

            core::ptr::write_volatile(&raw mut (*self.avail).inner.ring[avail_slot], head);
            fence(Ordering::SeqCst);
            self.avail_idx = self.avail_idx.wrapping_add(1);
            core::ptr::write_volatile(&raw mut (*self.avail).inner.idx, self.avail_idx);

            flush_range(
                core::ptr::addr_of!((*self.request).header) as usize,
                core::mem::size_of::<BlkReqHeader>(),
            );
            flush_range(
                core::ptr::addr_of!((*self.request).data) as usize,
                SECTOR_SIZE,
            );
            flush_range(core::ptr::addr_of!((*self.request).status) as usize, 1);
            flush_range(self.desc as usize, core::mem::size_of::<DescTable>());
            flush_range(self.avail as usize, core::mem::size_of::<AvailRing>());

            fence(Ordering::SeqCst);
            core::ptr::write_volatile(self.notify_addr as *mut u16, QUEUE_INDEX);
            fence(Ordering::SeqCst);

            let expected_used = self.used_idx.wrapping_add(1);
            let mut spins = 0usize;
            while spins < REQUEST_TIMEOUT_SPINS {
                flush_range(self.used as usize, core::mem::size_of::<UsedRing>());
                let current_used = (*self.used).inner.idx;
                if current_used == expected_used {
                    let used_slot = (self.used_idx as usize) % (QUEUE_SIZE as usize);
                    let used_elem =
                        core::ptr::read_volatile(&raw const (*self.used).inner.ring[used_slot]);
                    if used_elem.id != u32::from(head) {
                        BLK_REQ_ERR.fetch_add(1, Ordering::Relaxed);
                        BLK_REQ_LAST_SPINS.store(spins as u32, Ordering::Relaxed);
                        return Err(());
                    }
                    self.used_idx = current_used;
                    flush_range(core::ptr::addr_of!((*self.request).status) as usize, 1);
                    flush_range(
                        core::ptr::addr_of!((*self.request).data) as usize,
                        SECTOR_SIZE,
                    );
                    if (*self.request).status != VIRTIO_BLK_S_OK {
                        BLK_REQ_ERR.fetch_add(1, Ordering::Relaxed);
                        BLK_REQ_LAST_SPINS.store(spins as u32, Ordering::Relaxed);
                        return Err(());
                    }
                    if !write {
                        buffer.copy_from_slice(&(*self.request).data);
                    }
                    BLK_REQ_OK.fetch_add(1, Ordering::Relaxed);
                    BLK_REQ_LAST_SPINS.store(spins as u32, Ordering::Relaxed);
                    return Ok(());
                }
                spins += 1;
                core::hint::spin_loop();
            }
        }

        BLK_REQ_TIMEOUT.fetch_add(1, Ordering::Relaxed);
        BLK_REQ_ERR.fetch_add(1, Ordering::Relaxed);
        BLK_REQ_LAST_SPINS.store(REQUEST_TIMEOUT_SPINS as u32, Ordering::Relaxed);
        Err(())
    }

    /// Bulk multi-sector transfer. Same descriptor layout as `transfer` but
    /// the data descriptor points at the caller-supplied buffer with a
    /// `len` equal to N × `SECTOR_SIZE`, so the device fills all N sectors
    /// in one round-trip.
    fn transfer_bulk(
        &mut self,
        start_sector: u64,
        buffer: &mut [u8],
        write: bool,
    ) -> Result<(), ()> {
        BLK_REQ_START.fetch_add(1, Ordering::Relaxed);
        let buf_ptr = buffer.as_mut_ptr() as u64;
        let buf_len = buffer.len() as u32;
        // Safety: see `transfer`; single-threaded cooperative kernel and
        // identity-mapped heap (VA == PA) make the descriptor address valid.
        unsafe {
            let head: u16 = 0;
            let avail_slot = (self.avail_idx as usize) % (QUEUE_SIZE as usize);

            (*self.request).header = BlkReqHeader {
                request_type: if write {
                    VIRTIO_BLK_T_OUT
                } else {
                    VIRTIO_BLK_T_IN
                },
                reserved: 0,
                sector: start_sector,
            };
            (*self.request).status = 0xFF;

            core::ptr::write_volatile(
                &raw mut (*self.desc).entries[0],
                Desc {
                    addr: core::ptr::addr_of!((*self.request).header) as u64,
                    len: core::mem::size_of::<BlkReqHeader>() as u32,
                    flags: VIRTQ_DESC_F_NEXT,
                    next: 1,
                },
            );
            core::ptr::write_volatile(
                &raw mut (*self.desc).entries[1],
                Desc {
                    addr: buf_ptr,
                    len: buf_len,
                    flags: if write {
                        VIRTQ_DESC_F_NEXT
                    } else {
                        VIRTQ_DESC_F_NEXT | VIRTQ_DESC_F_WRITE
                    },
                    next: 2,
                },
            );
            core::ptr::write_volatile(
                &raw mut (*self.desc).entries[2],
                Desc {
                    addr: core::ptr::addr_of!((*self.request).status) as u64,
                    len: 1,
                    flags: VIRTQ_DESC_F_WRITE,
                    next: 0,
                },
            );

            let d0 = core::ptr::read_volatile(&raw const (*self.desc).entries[0]);
            let d1 = core::ptr::read_volatile(&raw const (*self.desc).entries[1]);
            let d2 = core::ptr::read_volatile(&raw const (*self.desc).entries[2]);
            if d0.addr == 0
                || d1.addr == 0
                || d2.addr == 0
                || d0.len == 0
                || d1.len == 0
                || d2.len == 0
            {
                BLK_REQ_ERR.fetch_add(1, Ordering::Relaxed);
                return Err(());
            }

            core::ptr::write_volatile(&raw mut (*self.avail).inner.ring[avail_slot], head);
            fence(Ordering::SeqCst);
            self.avail_idx = self.avail_idx.wrapping_add(1);
            core::ptr::write_volatile(&raw mut (*self.avail).inner.idx, self.avail_idx);

            flush_range(
                core::ptr::addr_of!((*self.request).header) as usize,
                core::mem::size_of::<BlkReqHeader>(),
            );
            flush_range(buf_ptr as usize, buf_len as usize);
            flush_range(core::ptr::addr_of!((*self.request).status) as usize, 1);
            flush_range(self.desc as usize, core::mem::size_of::<DescTable>());
            flush_range(self.avail as usize, core::mem::size_of::<AvailRing>());

            fence(Ordering::SeqCst);
            core::ptr::write_volatile(self.notify_addr as *mut u16, QUEUE_INDEX);
            fence(Ordering::SeqCst);

            let expected_used = self.used_idx.wrapping_add(1);
            // Bulk reads can legitimately take longer than a single sector
            // (the device pread()s N×512 bytes from the host file). Scale
            // the spin budget linearly with the request size so a 1 MiB
            // read doesn't trip the per-sector timeout.
            let sector_count = (buf_len as usize) / SECTOR_SIZE;
            let timeout_budget = REQUEST_TIMEOUT_SPINS.saturating_mul(sector_count.max(1));
            let mut spins = 0usize;
            while spins < timeout_budget {
                flush_range(self.used as usize, core::mem::size_of::<UsedRing>());
                let current_used = (*self.used).inner.idx;
                if current_used == expected_used {
                    let used_slot = (self.used_idx as usize) % (QUEUE_SIZE as usize);
                    let used_elem =
                        core::ptr::read_volatile(&raw const (*self.used).inner.ring[used_slot]);
                    if used_elem.id != u32::from(head) {
                        BLK_REQ_ERR.fetch_add(1, Ordering::Relaxed);
                        BLK_REQ_LAST_SPINS.store(spins as u32, Ordering::Relaxed);
                        return Err(());
                    }
                    self.used_idx = current_used;
                    flush_range(core::ptr::addr_of!((*self.request).status) as usize, 1);
                    flush_range(buf_ptr as usize, buf_len as usize);
                    if (*self.request).status != VIRTIO_BLK_S_OK {
                        BLK_REQ_ERR.fetch_add(1, Ordering::Relaxed);
                        BLK_REQ_LAST_SPINS.store(spins as u32, Ordering::Relaxed);
                        return Err(());
                    }
                    BLK_REQ_OK.fetch_add(1, Ordering::Relaxed);
                    BLK_REQ_LAST_SPINS.store(spins as u32, Ordering::Relaxed);
                    return Ok(());
                }
                spins += 1;
                core::hint::spin_loop();
            }
        }

        BLK_REQ_TIMEOUT.fetch_add(1, Ordering::Relaxed);
        BLK_REQ_ERR.fetch_add(1, Ordering::Relaxed);
        BLK_REQ_LAST_SPINS.store(
            timeout_budget_for_telemetry(buf_len) as u32,
            Ordering::Relaxed,
        );
        Err(())
    }
}

#[inline]
fn timeout_budget_for_telemetry(buf_len: u32) -> usize {
    let sector_count = (buf_len as usize) / SECTOR_SIZE;
    REQUEST_TIMEOUT_SPINS.saturating_mul(sector_count.max(1))
}

pub fn write_queue_diagnostics(uart: &mut crate::drivers::uart::Uart) {
    DRIVER.with_ref(|slot| {
        if let Some(driver) = slot.as_ref() {
            let inflight = driver.avail_idx.wrapping_sub(driver.used_idx);
            uart.write_line(&alloc::format!(
                "virtio-blk: avail={} used={} inflight={} req_start={} req_ok={} req_err={} req_timeout={} last_spins={}",
                driver.avail_idx,
                driver.used_idx,
                inflight,
                BLK_REQ_START.load(Ordering::Relaxed),
                BLK_REQ_OK.load(Ordering::Relaxed),
                BLK_REQ_ERR.load(Ordering::Relaxed),
                BLK_REQ_TIMEOUT.load(Ordering::Relaxed),
                BLK_REQ_LAST_SPINS.load(Ordering::Relaxed),
            ));
        } else {
            uart.write_line("virtio-blk: driver not initialized");
        }
    });
}

pub fn init() -> bool {
    DRIVER.with_mut(|slot| {
        if slot.is_some() {
            return true;
        }
        *slot = init_driver();
        slot.is_some()
    })
}

pub fn capacity_sectors() -> Option<u64> {
    DRIVER.with_ref(|slot| slot.as_ref().map(|driver| driver.capacity_sectors))
}

pub fn read_block(block_index: usize, out: &mut [u8; SECTOR_SIZE]) -> Result<(), ()> {
    DRIVER.with_mut(|slot| {
        if slot.is_none() {
            *slot = init_driver();
        }

        let needs_retry;
        let result = {
            let Some(driver) = slot.as_mut() else {
                return Err(());
            };
            if block_index as u64 >= driver.capacity_sectors {
                return Err(());
            }
            let result = driver.transfer(block_index as u64, out, false);
            needs_retry = result.is_err();
            result
        };

        if result.is_ok() || !needs_retry {
            return result;
        }

        *slot = init_driver();
        let Some(driver) = slot.as_mut() else {
            return Err(());
        };
        if block_index as u64 >= driver.capacity_sectors {
            return Err(());
        }
        driver.transfer(block_index as u64, out, false)
    })
}

/// Bulk multi-sector read. Issues ONE virtio request whose data descriptor
/// points directly at `out` (length must be a multiple of `SECTOR_SIZE`),
/// so a 1 MiB read collapses ~2048 single-sector VMEXITs into a single
/// device round-trip. Critical for unblocking model load on qemu-hvf, where
/// every per-sector request pays a full host-side VMEXIT + pread + IRQ.
///
/// Caller buffer must be backed by the kernel heap (VA == PA via the
/// identity map) so the descriptor's physical-address field is correct;
/// this matches every other DMA buffer in the driver.
pub fn read_blocks(start_block: usize, out: &mut [u8]) -> Result<(), ()> {
    if out.is_empty() || !out.len().is_multiple_of(SECTOR_SIZE) {
        return Err(());
    }
    let sectors = (out.len() / SECTOR_SIZE) as u64;
    DRIVER.with_mut(|slot| {
        if slot.is_none() {
            *slot = init_driver();
        }
        let needs_retry;
        let result = {
            let Some(driver) = slot.as_mut() else {
                return Err(());
            };
            if (start_block as u64).saturating_add(sectors) > driver.capacity_sectors {
                return Err(());
            }
            let r = driver.transfer_bulk(start_block as u64, out, false);
            needs_retry = r.is_err();
            r
        };
        if result.is_ok() || !needs_retry {
            return result;
        }
        *slot = init_driver();
        let Some(driver) = slot.as_mut() else {
            return Err(());
        };
        if (start_block as u64).saturating_add(sectors) > driver.capacity_sectors {
            return Err(());
        }
        driver.transfer_bulk(start_block as u64, out, false)
    })
}

pub fn write_block(block_index: usize, data: &[u8; SECTOR_SIZE]) -> Result<(), ()> {
    DRIVER.with_mut(|slot| {
        if slot.is_none() {
            *slot = init_driver();
        }

        let mut scratch = *data;
        let needs_retry;
        let result = {
            let Some(driver) = slot.as_mut() else {
                return Err(());
            };
            if block_index as u64 >= driver.capacity_sectors {
                return Err(());
            }
            let result = driver.transfer(block_index as u64, &mut scratch, true);
            needs_retry = result.is_err();
            result
        };

        if result.is_ok() || !needs_retry {
            return result;
        }

        *slot = init_driver();
        let Some(driver) = slot.as_mut() else {
            return Err(());
        };
        if block_index as u64 >= driver.capacity_sectors {
            return Err(());
        }
        let mut retry_scratch = *data;
        driver.transfer(block_index as u64, &mut retry_scratch, true)
    })
}

/// Bulk multi-sector write — the write-direction mirror of [`read_blocks`]
/// (RFC 0002 Phase 3, kernel OTA doorbell).  Issues ONE virtio request whose
/// data descriptor covers all N sectors, so a 32 KiB candidate-slot chunk
/// collapses 64 single-sector VMEXITs into a single device round-trip.
///
/// The caller's `data` is copied into a kernel-heap bounce buffer first:
/// `transfer_bulk` needs a `&mut [u8]` for the DMA descriptor, and the
/// identity map (VA == PA) makes any heap buffer's physical-address field
/// correct — the same constraint [`read_blocks`] documents for its `out`
/// buffer.  `data.len()` must be a non-zero multiple of `SECTOR_SIZE`;
/// callers with a partial tail sector zero-pad before calling (the OTA
/// doorbell does this in `ota_doorbell::write_slot_image`).
pub fn write_blocks(start_block: usize, data: &[u8]) -> Result<(), ()> {
    if data.is_empty() || !data.len().is_multiple_of(SECTOR_SIZE) {
        return Err(());
    }
    let sectors = (data.len() / SECTOR_SIZE) as u64;
    // Bounce the caller bytes onto the kernel heap.  Surface allocator
    // failure as `Err` rather than panicking inside `extend_from_slice`.
    let mut scratch = alloc::vec::Vec::new();
    if scratch.try_reserve_exact(data.len()).is_err() {
        return Err(());
    }
    scratch.extend_from_slice(data);
    DRIVER.with_mut(|slot| {
        if slot.is_none() {
            *slot = init_driver();
        }
        let needs_retry;
        let result = {
            let Some(driver) = slot.as_mut() else {
                return Err(());
            };
            if (start_block as u64).saturating_add(sectors) > driver.capacity_sectors {
                return Err(());
            }
            let r = driver.transfer_bulk(start_block as u64, &mut scratch, true);
            needs_retry = r.is_err();
            r
        };
        if result.is_ok() || !needs_retry {
            return result;
        }
        *slot = init_driver();
        let Some(driver) = slot.as_mut() else {
            return Err(());
        };
        if (start_block as u64).saturating_add(sectors) > driver.capacity_sectors {
            return Err(());
        }
        driver.transfer_bulk(start_block as u64, &mut scratch, true)
    })
}
