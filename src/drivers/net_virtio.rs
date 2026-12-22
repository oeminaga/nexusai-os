// Virtio-Net MMIO driver for QEMU aarch64 virt
//
// Probes all 32 virtio MMIO slots for device_id == 1 (NET).
// Follows the exact same register layout used by display_virtio_gpu.rs.
// Provides raw Ethernet frame send/receive; the IP/TCP layer lives in kernel/net.rs.

use core::sync::atomic::{fence, AtomicU32, Ordering};
extern crate alloc;

// ── MMIO layout (virtio spec 2.0, MMIO transport) ────────────────────────────
const VIRTIO_MMIO_START: usize = 0x0A00_0000;
const VIRTIO_MMIO_STRIDE: usize = 0x200;
const VIRTIO_MMIO_SLOTS: usize = 32;

const REG_MAGIC: usize = 0x000;
const REG_DEVICE_ID: usize = 0x008;
const REG_DEVICE_FEATURES: usize = 0x010;
const REG_DEVICE_FEATURES_SEL: usize = 0x014;
const REG_DRIVER_FEATURES: usize = 0x020;
const REG_DRIVER_FEATURES_SEL: usize = 0x024;
const REG_QUEUE_SEL: usize = 0x030;
const REG_QUEUE_NUM_MAX: usize = 0x034;
const REG_QUEUE_NUM: usize = 0x038;
const REG_QUEUE_READY: usize = 0x044;
const REG_QUEUE_NOTIFY: usize = 0x050;
const REG_STATUS: usize = 0x070;
const REG_QUEUE_DESC_LO: usize = 0x080;
const REG_QUEUE_DESC_HI: usize = 0x084;
const REG_QUEUE_DRIVER_LO: usize = 0x090;
const REG_QUEUE_DRIVER_HI: usize = 0x094;
const REG_QUEUE_DEVICE_LO: usize = 0x0A0;
const REG_QUEUE_DEVICE_HI: usize = 0x0A4;
const REG_CONFIG: usize = 0x100;

const VIRTIO_MAGIC: u32 = 0x7472_6976;
const VIRTIO_NET_DEVICE_ID: u32 = 1;
const VIRTIO_NET_F_MAC: u32 = 1 << 5;
/// `status` field in device config (2026-12-02): bit 0 = `LINK_UP`.  Lets QEMU's
/// `set_link` (QMP) reach `net.link` - the agent world-model corpus and any
/// link-down test need it.  Negotiated only when the device offers it.
const VIRTIO_NET_F_STATUS: u32 = 1 << 16;
const VIRTIO_NET_S_LINK_UP: u16 = 1;
/// Offset of `status` in virtio-net device config (after the 6-byte MAC).
const NET_CFG_STATUS: usize = 6;

/// Address of the device-config `status` word, 0 when `F_STATUS` was not
/// negotiated (link then reads as always up, the pre-2026-12-02 behaviour).
static NET_STATUS_ADDR: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
const VIRTIO_F_VERSION_1: u32 = 1; // bit 32 overall, bit 0 in high-word (page 1)

const STATUS_ACK: u32 = 1;
const STATUS_DRV: u32 = 2;
const STATUS_FEAT_OK: u32 = 8;
const STATUS_DRV_OK: u32 = 4;

// Virtqueue flags
const VDESC_F_WRITE: u16 = 2; // device writes (RX buffers)

// virtio_net_hdr with VIRTIO_F_VERSION_1: 12 bytes (includes num_buffers field)
const NET_HDR: usize = 12;
/// Maximum Ethernet payload (no FCS).
pub const ETH_MTU: usize = 1514;
const FRAME_CAP: usize = NET_HDR + ETH_MTU;

const QSIZE: usize = 256; // virtqueue depth (power of 2)

const QUEUE_RX: u32 = 0;
const QUEUE_TX: u32 = 1;

// ── Virtqueue structures ──────────────────────────────────────────────────────

#[repr(C)]
#[derive(Copy, Clone)]
struct Desc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}
impl Desc {
    const Z: Self = Self {
        addr: 0,
        len: 0,
        flags: 0,
        next: 0,
    };
}

#[repr(C)]
struct Avail {
    flags: u16,
    idx: u16,
    ring: [u16; QSIZE],
    _used_event: u16,
}
impl Avail {
    const Z: Self = Self {
        flags: 0,
        idx: 0,
        ring: [0; QSIZE],
        _used_event: 0,
    };
}

#[repr(C)]
#[derive(Copy, Clone)]
struct UsedElem {
    id: u32,
    len: u32,
}
impl UsedElem {
    const Z: Self = Self { id: 0, len: 0 };
}

#[repr(C)]
struct Used {
    flags: u16,
    idx: u16,
    ring: [UsedElem; QSIZE],
    _avail_event: u16,
}
impl Used {
    const Z: Self = Self {
        flags: 0,
        idx: 0,
        ring: [UsedElem::Z; QSIZE],
        _avail_event: 0,
    };
}

// Alignment wrappers required by the virtio spec
#[repr(C, align(4096))]
struct LegacyQueue {
    desc: [Desc; QSIZE],
    avail: Avail,
    _pad: [u8; 8192 - 4096 - 518],
    used: Used,
}
impl LegacyQueue {
    const Z: Self = Self {
        desc: [Desc::Z; QSIZE],
        avail: Avail::Z,
        _pad: [0; 8192 - 4096 - 518],
        used: Used::Z,
    };
}

// DMA buffer type aliases
type DmaBufs = [[u8; FRAME_CAP]; QSIZE];

// Pointers to heap-allocated DMA buffers. Using the heap allocator places
// them beyond the ELF LOAD segments, avoiding QEMU TCG TLB aliasing where
// ROM-blob-covered BSS pages route CPU writes to a shadow host address
// invisible to device DMA.
static mut RX_QUEUE: *mut LegacyQueue = core::ptr::null_mut();
static mut RX_BUFS: *mut DmaBufs = core::ptr::null_mut();
static mut TX_QUEUE: *mut LegacyQueue = core::ptr::null_mut();
static mut TX_BUFS: *mut DmaBufs = core::ptr::null_mut();

#[inline]
fn ptr_looks_valid<T>(ptr: *mut T) -> bool {
    let addr = ptr as usize;
    !ptr.is_null() && addr >= 0x1_0000 && (addr & (core::mem::align_of::<T>() - 1)) == 0
}

#[inline]
fn dma_queues_ready() -> bool {
    // Safety: these globals are only mutated during probe/init in this single-threaded kernel.
    unsafe {
        ptr_looks_valid(RX_QUEUE)
            && ptr_looks_valid(TX_QUEUE)
            && ptr_looks_valid(RX_BUFS)
            && ptr_looks_valid(TX_BUFS)
    }
}

/// Allocate DMA queue structures from the heap.
fn alloc_dma_queues() -> bool {
    use core::alloc::Layout;
    // Safety: pointer and length are derived from a valid allocation; length is bounded to the allocated region.
    unsafe {
        if dma_queues_ready() {
            return true;
        }

        RX_QUEUE = alloc::alloc::alloc_zeroed(Layout::new::<LegacyQueue>()).cast::<LegacyQueue>();
        TX_QUEUE = alloc::alloc::alloc_zeroed(Layout::new::<LegacyQueue>()).cast::<LegacyQueue>();
        RX_BUFS = alloc::alloc::alloc_zeroed(Layout::new::<DmaBufs>()).cast::<DmaBufs>();
        TX_BUFS = alloc::alloc::alloc_zeroed(Layout::new::<DmaBufs>()).cast::<DmaBufs>();

        if !dma_queues_ready() {
            RX_QUEUE = core::ptr::null_mut();
            TX_QUEUE = core::ptr::null_mut();
            RX_BUFS = core::ptr::null_mut();
            TX_BUFS = core::ptr::null_mut();
            return false;
        }

        true
    }
}
// PCI-mode globals — populated by init_device_pci() when the device is on the
// PCI bus (the common case with -device virtio-net-pci in QEMU).
static mut NET_PCI_DEVICE: Option<crate::drivers::pci::VirtioPciDevice> = None;
static mut NET_PCI_MODE: bool = false;
static mut NET_NOTIFY_RX: usize = 0; // physical address to kick RX queue
static mut NET_NOTIFY_TX: usize = 0; // physical address to kick TX queue

static NET_TX_SUBMITS: AtomicU32 = AtomicU32::new(0);
static NET_TX_NOTIFY: AtomicU32 = AtomicU32::new(0);
static NET_TX_RING_FULL: AtomicU32 = AtomicU32::new(0);
static NET_TX_OUTSTANDING_MAX: AtomicU32 = AtomicU32::new(0);
static NET_RX_FRAMES: AtomicU32 = AtomicU32::new(0);
static NET_RX_NOTIFY: AtomicU32 = AtomicU32::new(0);

fn update_outstanding_max(current: u32) {
    let mut prev = NET_TX_OUTSTANDING_MAX.load(Ordering::Relaxed);
    while current > prev {
        match NET_TX_OUTSTANDING_MAX.compare_exchange_weak(
            prev,
            current,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(next_prev) => prev = next_prev,
        }
    }
}

// ── Driver struct ─────────────────────────────────────────────────────────────

pub struct VirtioNet {
    base: usize,
    /// Hardware MAC address read from device config space.
    pub mac: [u8; 6],
    rx_avail_idx: u16,
    rx_used_idx: u16,
    tx_avail_idx: u16,
    tx_used_idx: u16,
}

// ── MMIO helpers ──────────────────────────────────────────────────────────────

#[inline]
fn r32(base: usize, off: usize) -> u32 {
    // Safety: MMIO address is valid for this virtio device BAR; single-threaded cooperative kernel prevents concurrent access.
    unsafe { ((base + off) as *const u32).read_volatile() }
}
#[inline]
fn w32(base: usize, off: usize, v: u32) {
    // Safety: MMIO address is valid for this virtio device BAR; single-threaded cooperative kernel prevents concurrent access.
    unsafe { ((base + off) as *mut u32).write_volatile(v) }
}

// ── Probe ─────────────────────────────────────────────────────────────────────

/// Search for a virtio net device on both MMIO (legacy) and PCI buses.
pub fn probe() -> Option<VirtioNet> {
    #[cfg(feature = "soc-rk3588")]
    {
        return None;
    }

    #[cfg(not(feature = "soc-rk3588"))]
    {
        if !alloc_dma_queues() {
            return None;
        }

        // Try MMIO first (legacy)
        if let Some(dev) = probe_mmio() {
            return Some(dev);
        }

        // Try PCI (modern)
        if let Some(dev) = probe_pci() {
            return Some(dev);
        }

        None
    }
}

/// Search the virtio MMIO bus for a net device and initialise it.
fn probe_mmio() -> Option<VirtioNet> {
    for slot in 0..VIRTIO_MMIO_SLOTS {
        let base = VIRTIO_MMIO_START + slot * VIRTIO_MMIO_STRIDE;
        if r32(base, REG_MAGIC) != VIRTIO_MAGIC {
            continue;
        }
        if r32(base, REG_DEVICE_ID) == VIRTIO_NET_DEVICE_ID {
            return Some(init_device(base));
        }
    }
    None
}

/// Search for virtio-net-pci via PCI bus enumeration.
/// Uses the same BAR programming mechanism as the GPU driver.
fn probe_pci() -> Option<VirtioNet> {
    // Virtio-net-pci device IDs
    const VIRTIO_NET_PCI_DEVICE_ID: u16 = 0x1000;
    const VIRTIO_PCI_VENDOR_ID: u16 = 0x1AF4;

    // Scan bus 0, standard PCI ECAM access
    for device in 0..32 {
        for function in 0..8 {
            let base = super::pci::calculate_config_address(0, device, function);

            // 2026-10-29 (IEC 62304 §5.5.2): keep the explicit `+ 0x00` —
            // the ECAM register offset is load-bearing documentation next to
            // the `+ 0x02` device-ID read below.
            #[allow(clippy::identity_op)]
            let vendor = unsafe {
                // Safety: MMIO address is valid for this virtio device BAR; single-threaded cooperative kernel prevents concurrent access.
                core::ptr::read_volatile((base + 0x00) as *const u16)
            };
            if vendor == 0xFFFF || vendor == 0x0000 {
                continue;
            }

            // Safety: MMIO address is valid for this virtio device BAR; single-threaded cooperative kernel prevents concurrent access.
            let device_id = unsafe { core::ptr::read_volatile((base + 0x02) as *const u16) };

            // Check if this is a virtio-net device
            if vendor == VIRTIO_PCI_VENDOR_ID && device_id == VIRTIO_NET_PCI_DEVICE_ID {
                let pci_dev = super::pci::PciDevice {
                    bus: 0,
                    device,
                    function,
                    vendor_id: vendor,
                    device_id,
                    class_code: 0,
                    subclass: 0,
                };

                if let Some(virtio) = init_device_pci(pci_dev) {
                    return Some(virtio);
                }
            }
        }
    }

    None
}

/// Initialise a virtio-net-pci device using the modern virtio PCI transport.
/// This is the correct path for -device virtio-net-pci; it uses `VirtioPciDevice`
/// (same abstraction as the GPU driver) so the global MMIO allocator assigns it
/// a non-conflicting BAR range.
fn init_device_pci(pci: super::pci::PciDevice) -> Option<VirtioNet> {
    use crate::drivers::pci::{
        VirtioPciDevice, VIRTIO_MSI_NO_VECTOR, VIRTIO_PCI_COMMON_GF, VIRTIO_PCI_COMMON_GFSELECT,
        VIRTIO_PCI_COMMON_Q_AVAILHI, VIRTIO_PCI_COMMON_Q_AVAILLO, VIRTIO_PCI_COMMON_Q_DESCHI,
        VIRTIO_PCI_COMMON_Q_DESCLO, VIRTIO_PCI_COMMON_Q_ENABLE, VIRTIO_PCI_COMMON_Q_MSIX,
        VIRTIO_PCI_COMMON_Q_NOFF, VIRTIO_PCI_COMMON_Q_SELECT, VIRTIO_PCI_COMMON_Q_SIZE,
        VIRTIO_PCI_COMMON_Q_USEDHI, VIRTIO_PCI_COMMON_Q_USEDLO, VIRTIO_PCI_COMMON_STATUS,
    };

    let virtio = VirtioPciDevice::new_silent(pci)?;
    virtio.enable_device();

    // Step 1: ACK + DRIVER
    virtio.write_common_u8(VIRTIO_PCI_COMMON_STATUS, (STATUS_ACK | STATUS_DRV) as u8)?;

    // Step 2: Feature negotiation
    virtio.write_common_u32(crate::drivers::pci::VIRTIO_PCI_COMMON_DFSELECT, 0)?;
    let offered = virtio
        .read_common_u32(crate::drivers::pci::VIRTIO_PCI_COMMON_DF)
        .unwrap_or(0);
    let want_status = offered & VIRTIO_NET_F_STATUS != 0;
    virtio.write_common_u32(VIRTIO_PCI_COMMON_GFSELECT, 0)?;
    virtio.write_common_u32(
        VIRTIO_PCI_COMMON_GF,
        VIRTIO_NET_F_MAC | if want_status { VIRTIO_NET_F_STATUS } else { 0 },
    )?;
    virtio.write_common_u32(VIRTIO_PCI_COMMON_GFSELECT, 1)?;
    virtio.write_common_u32(VIRTIO_PCI_COMMON_GF, VIRTIO_F_VERSION_1)?;

    // Step 3: FEATURES_OK
    virtio.write_common_u8(
        VIRTIO_PCI_COMMON_STATUS,
        (STATUS_ACK | STATUS_DRV | STATUS_FEAT_OK) as u8,
    )?;
    let status = virtio.read_common_u8(VIRTIO_PCI_COMMON_STATUS)?;
    if (status & STATUS_FEAT_OK as u8) == 0 {
        return None;
    }

    // Step 4a: Set up RX queue (index 0)
    virtio.write_common_u16(VIRTIO_PCI_COMMON_Q_SELECT, QUEUE_RX as u16)?;
    let rx_max = virtio
        .read_common_u16(VIRTIO_PCI_COMMON_Q_SIZE)
        .unwrap_or(0) as usize;
    let rx_size = rx_max.min(QSIZE);
    if rx_size == 0 {
        return None;
    }
    let rx_notify_off = virtio.read_common_u16(VIRTIO_PCI_COMMON_Q_NOFF)?;
    virtio.write_common_u16(VIRTIO_PCI_COMMON_Q_SIZE, rx_size as u16)?;
    virtio.write_common_u16(VIRTIO_PCI_COMMON_Q_MSIX, VIRTIO_MSI_NO_VECTOR)?;
    // Safety: pointer and length are derived from a valid allocation; length is bounded to the allocated region.
    unsafe {
        for i in 0..rx_size {
            let d = Desc {
                addr: (*RX_BUFS)[i].as_ptr() as u64,
                len: FRAME_CAP as u32,
                flags: VDESC_F_WRITE,
                next: 0,
            };
            core::ptr::write_volatile(&raw mut (*RX_QUEUE).desc[i], d);
            core::ptr::write_volatile(&raw mut (*RX_QUEUE).avail.ring[i], i as u16);
        }
        core::ptr::write_volatile(&raw mut (*RX_QUEUE).avail.flags, 0);
        core::ptr::write_volatile(&raw mut (*RX_QUEUE).avail.idx, rx_size as u16);
        core::arch::asm!("dsb sy");
        let rx_desc_addr = (*RX_QUEUE).desc.as_ptr() as u64;
        let rx_avail_addr = &raw const (*RX_QUEUE).avail as u64;
        let rx_used_addr = &raw const (*RX_QUEUE).used as u64;

        let rq_start = RX_QUEUE as usize;
        crate::arch::aarch64::flush_data_cache_range(
            rq_start,
            rq_start + core::mem::size_of::<LegacyQueue>(),
        );
        let rb_start = RX_BUFS as usize;
        crate::arch::aarch64::flush_data_cache_range(
            rb_start,
            rb_start + core::mem::size_of::<DmaBufs>(),
        );
        virtio.write_common_u32(VIRTIO_PCI_COMMON_Q_DESCLO, rx_desc_addr as u32)?;
        virtio.write_common_u32(VIRTIO_PCI_COMMON_Q_DESCHI, (rx_desc_addr >> 32) as u32)?;
        virtio.write_common_u32(VIRTIO_PCI_COMMON_Q_AVAILLO, rx_avail_addr as u32)?;
        virtio.write_common_u32(VIRTIO_PCI_COMMON_Q_AVAILHI, (rx_avail_addr >> 32) as u32)?;
        virtio.write_common_u32(VIRTIO_PCI_COMMON_Q_USEDLO, rx_used_addr as u32)?;
        virtio.write_common_u32(VIRTIO_PCI_COMMON_Q_USEDHI, (rx_used_addr >> 32) as u32)?;
    }
    virtio.write_common_u16(VIRTIO_PCI_COMMON_Q_ENABLE, 1)?;

    // Step 4b: Set up TX queue (index 1)
    virtio.write_common_u16(VIRTIO_PCI_COMMON_Q_SELECT, QUEUE_TX as u16)?;
    let tx_max = virtio
        .read_common_u16(VIRTIO_PCI_COMMON_Q_SIZE)
        .unwrap_or(0) as usize;
    let tx_size = tx_max.min(QSIZE);
    let tx_notify_off = virtio.read_common_u16(VIRTIO_PCI_COMMON_Q_NOFF)?;
    virtio.write_common_u16(VIRTIO_PCI_COMMON_Q_SIZE, tx_size as u16)?;
    virtio.write_common_u16(VIRTIO_PCI_COMMON_Q_MSIX, VIRTIO_MSI_NO_VECTOR)?;
    // Safety: pointer and length are derived from a valid allocation; length is bounded to the allocated region.
    unsafe {
        let tx_desc_addr = (*TX_QUEUE).desc.as_ptr() as u64;
        let tx_avail_addr = &raw const (*TX_QUEUE).avail as u64;
        let tx_used_addr = &raw const (*TX_QUEUE).used as u64;
        virtio.write_common_u32(VIRTIO_PCI_COMMON_Q_DESCLO, tx_desc_addr as u32)?;
        virtio.write_common_u32(VIRTIO_PCI_COMMON_Q_DESCHI, (tx_desc_addr >> 32) as u32)?;
        virtio.write_common_u32(VIRTIO_PCI_COMMON_Q_AVAILLO, tx_avail_addr as u32)?;
        virtio.write_common_u32(VIRTIO_PCI_COMMON_Q_AVAILHI, (tx_avail_addr >> 32) as u32)?;
        virtio.write_common_u32(VIRTIO_PCI_COMMON_Q_USEDLO, tx_used_addr as u32)?;
        virtio.write_common_u32(VIRTIO_PCI_COMMON_Q_USEDHI, (tx_used_addr >> 32) as u32)?;
        let tq_start = TX_QUEUE as usize;
        crate::arch::aarch64::flush_data_cache_range(
            tq_start,
            tq_start + core::mem::size_of::<LegacyQueue>(),
        );
    }
    virtio.write_common_u16(VIRTIO_PCI_COMMON_Q_ENABLE, 1)?;

    // Step 5: DRIVER_OK
    virtio.write_common_u8(
        VIRTIO_PCI_COMMON_STATUS,
        (STATUS_ACK | STATUS_DRV | STATUS_FEAT_OK | STATUS_DRV_OK) as u8,
    )?;

    // Read MAC from the device-specific configuration region.
    let mut mac = [0u8; 6];
    if let Some(dev_base) = virtio.get_device_cfg_base() {
        if want_status {
            NET_STATUS_ADDR.store(dev_base + NET_CFG_STATUS, Ordering::Release);
        }
        for (i, item) in mac.iter_mut().enumerate() {
            // Safety: MMIO address is valid for this virtio device BAR; single-threaded cooperative kernel prevents concurrent access.
            (*item) = unsafe { core::ptr::read_volatile((dev_base + i) as *const u8) };
        }
    }

    let rx_notify = virtio.get_notify_addr(rx_notify_off)?;
    let tx_notify = virtio.get_notify_addr(tx_notify_off)?;

    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    unsafe {
        NET_NOTIFY_RX = rx_notify;
        NET_NOTIFY_TX = tx_notify;
        NET_PCI_DEVICE = Some(virtio);
        NET_PCI_MODE = true;
    }

    // Kick RX queue so the device knows descriptors are ready.
    // Safety: MMIO address is valid for this virtio device BAR; single-threaded cooperative kernel prevents concurrent access.
    unsafe {
        core::ptr::write_volatile(NET_NOTIFY_RX as *mut u16, QUEUE_RX as u16);
    }
    fence(Ordering::SeqCst);

    Some(VirtioNet {
        base: 0,
        mac,
        rx_avail_idx: rx_size as u16,
        rx_used_idx: 0,
        tx_avail_idx: 0,
        tx_used_idx: 0,
    })
}

fn init_device(base: usize) -> VirtioNet {
    // --- Reset ---
    w32(base, REG_STATUS, 0);
    fence(Ordering::SeqCst);

    // --- Acknowledge + Driver ---
    w32(base, REG_STATUS, STATUS_ACK | STATUS_DRV);

    // --- Feature negotiation: request MAC bit only (page 0) ---
    w32(base, REG_DEVICE_FEATURES_SEL, 0);
    let want_status = r32(base, REG_DEVICE_FEATURES) & VIRTIO_NET_F_STATUS != 0;
    w32(base, REG_DRIVER_FEATURES_SEL, 0);
    w32(
        base,
        REG_DRIVER_FEATURES,
        VIRTIO_NET_F_MAC | if want_status { VIRTIO_NET_F_STATUS } else { 0 },
    );
    if want_status {
        NET_STATUS_ADDR.store(base + REG_CONFIG + NET_CFG_STATUS, Ordering::Release);
    }
    w32(base, REG_DRIVER_FEATURES_SEL, 1);
    w32(base, REG_DRIVER_FEATURES, VIRTIO_F_VERSION_1); // Negotiate VERSION_1 in high word
    w32(base, REG_STATUS, STATUS_ACK | STATUS_DRV | STATUS_FEAT_OK);
    fence(Ordering::SeqCst);

    // --- Read MAC from config space (6 bytes at REG_CONFIG) ---
    let mut mac = [0u8; 6];
    for (i, item) in mac.iter_mut().enumerate() {
        // Safety: MMIO address is valid for this virtio device BAR; single-threaded cooperative kernel prevents concurrent access.
        (*item) = unsafe { ((base + REG_CONFIG + i) as *const u8).read_volatile() };
    }

    // --- Negotiate per-queue size BEFORE pre-filling the avail ring ---
    // The previous code unconditionally pre-filled all QSIZE (256)
    // descriptors and set avail.idx = QSIZE, then later called
    // setup_queue() which programs REG_QUEUE_NUM = min(REG_QUEUE_NUM_MAX,
    // QSIZE).  If QEMU exposes QUEUE_NUM_MAX < 256 (TCG legacy virtio-
    // net-device commonly does), we'd publish more descriptors than
    // the negotiated queue actually holds — QEMU aborts the VM with
    // "Virtqueue size exceeded".  HVF was permissive enough to ignore
    // it; TCG enforces strictly.  Fix: read QUEUE_NUM_MAX up front, cap
    // the pre-fill loop and the initial avail.idx to that value.
    w32(base, REG_QUEUE_SEL, QUEUE_RX);
    let rx_qmax = r32(base, REG_QUEUE_NUM_MAX) as usize;
    let rx_size = rx_qmax.clamp(1, QSIZE);
    w32(base, REG_QUEUE_NUM, rx_size as u32);

    // --- Set up RX queue (index 0) ---
    // Safety: pointer and length are derived from a valid allocation; length is bounded to the allocated region.
    unsafe {
        for i in 0..rx_size {
            // Pre-fill descriptor: device-writable, points at (*RX_BUFS)[i]
            (*RX_QUEUE).desc[i] = Desc {
                addr: (*RX_BUFS)[i].as_ptr() as u64,
                len: FRAME_CAP as u32,
                flags: VDESC_F_WRITE,
                next: 0,
            };
            (*RX_QUEUE).avail.ring[i] = i as u16;
        }
        (*RX_QUEUE).avail.flags = 0; // No interrupt suppression
        core::ptr::write_volatile(&raw mut (*RX_QUEUE).avail.idx, rx_size as u16);
        // DSB SY: drain store buffer so descriptor writes are visible to device DMA.
        core::arch::asm!("dsb sy");
        setup_queue(
            base,
            QUEUE_RX,
            (*RX_QUEUE).desc.as_ptr() as usize,
            &raw const (*RX_QUEUE).avail as usize,
            &raw const (*RX_QUEUE).used as usize,
        );
    }

    // --- Set up TX queue (index 1) ---
    // Safety: pointer and length are derived from a valid allocation; length is bounded to the allocated region.
    unsafe {
        setup_queue(
            base,
            QUEUE_TX,
            (*TX_QUEUE).desc.as_ptr() as usize,
            &raw const (*TX_QUEUE).avail as usize,
            &raw const (*TX_QUEUE).used as usize,
        );
    }

    // --- Driver OK ---
    w32(
        base,
        REG_STATUS,
        STATUS_ACK | STATUS_DRV | STATUS_FEAT_OK | STATUS_DRV_OK,
    );
    fence(Ordering::SeqCst);

    // Kick RX queue so device knows about the pre-filled buffers
    w32(base, REG_QUEUE_NOTIFY, QUEUE_RX);

    VirtioNet {
        base,
        mac,
        // Mirror the negotiated RX queue size — was `QSIZE as u16`
        // which under-counted available slots when the negotiated
        // size was smaller than QSIZE and over-claimed when QEMU
        // refused to grant 256, both of which caused subsequent
        // notify kicks to over-publish.
        rx_avail_idx: rx_size as u16,
        rx_used_idx: 0,
        tx_avail_idx: 0,
        tx_used_idx: 0,
    }
}

fn setup_queue(base: usize, qi: u32, desc: usize, avail: usize, used: usize) {
    w32(base, REG_QUEUE_SEL, qi);
    // RX queue_num was already programmed up front in `init_device`
    // (see comment above the pre-fill).  For TX (and any future qi
    // that lands here without prior programming) negotiate now.
    // Re-programming an already-set queue_num is benign — virtio
    // legacy spec allows the driver to write QUEUE_NUM at any time
    // before QUEUE_READY / DRIVER_OK so long as the value is ≤
    // QUEUE_NUM_MAX.
    let qmax = r32(base, REG_QUEUE_NUM_MAX).min(QSIZE as u32);
    w32(base, REG_QUEUE_NUM, qmax);
    w32(base, REG_QUEUE_DESC_LO, (desc as u64 & 0xFFFF_FFFF) as u32);
    w32(
        base,
        REG_QUEUE_DESC_HI,
        ((desc as u64 >> 32) & 0xFFFF_FFFF) as u32,
    );
    w32(
        base,
        REG_QUEUE_DRIVER_LO,
        (avail as u64 & 0xFFFF_FFFF) as u32,
    );
    w32(
        base,
        REG_QUEUE_DRIVER_HI,
        ((avail as u64 >> 32) & 0xFFFF_FFFF) as u32,
    );
    w32(
        base,
        REG_QUEUE_DEVICE_LO,
        (used as u64 & 0xFFFF_FFFF) as u32,
    );
    w32(
        base,
        REG_QUEUE_DEVICE_HI,
        ((used as u64 >> 32) & 0xFFFF_FFFF) as u32,
    );
    w32(base, REG_QUEUE_READY, 1);
}

// ── Send / Receive ────────────────────────────────────────────────────────────

impl VirtioNet {
    fn tx_reap_used(&mut self) {
        fence(Ordering::Acquire);
        // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
        unsafe {
            // Invalidate the TX used ring from cache so we see QEMU's latest DMA writes.
            // Without this, the CPU may read a stale used.idx and think the TX queue
            // is full, silently dropping ACKs and window updates until TCP stalls.
            let used_start = &raw const (*TX_QUEUE).used as usize;
            crate::arch::aarch64::flush_data_cache_range(
                used_start,
                used_start + core::mem::size_of::<Used>(),
            );
            let used = core::ptr::read_volatile(&raw const (*TX_QUEUE).used.idx);
            self.tx_used_idx = used;
        }
    }

    /// Send one Ethernet frame (without FCS).  The `virtio_net_hdr` is prepended.
    /// Returns `true` if the frame was queued, `false` if TX ring was full.
    pub fn send_frame(&mut self, data: &[u8]) -> bool {
        if !dma_queues_ready() {
            return false;
        }
        if data.len() > ETH_MTU {
            return false;
        }
        let total = NET_HDR + data.len();

        // Make sure we do not reuse TX descriptors that are still owned by the device.
        self.tx_reap_used();
        let outstanding = self.tx_avail_idx.wrapping_sub(self.tx_used_idx) as usize;
        update_outstanding_max(outstanding as u32);
        if outstanding >= (QSIZE - 1) {
            NET_TX_RING_FULL.fetch_add(1, Ordering::Relaxed);
            return false;
        }

        // Safety: pointer and length are derived from a valid allocation; length is bounded to the allocated region.
        unsafe {
            let di = (self.tx_avail_idx as usize) % QSIZE;
            let buf_ptr = (*TX_BUFS)[di].as_mut_ptr();
            core::ptr::write_bytes(buf_ptr, 0, NET_HDR);
            core::ptr::copy_nonoverlapping(data.as_ptr(), buf_ptr.add(NET_HDR), data.len());

            core::ptr::write_volatile(
                &raw mut (*TX_QUEUE).desc[di],
                Desc {
                    addr: (*TX_BUFS)[di].as_ptr() as u64,
                    len: total as u32,
                    flags: 0,
                    next: 0,
                },
            );
            let ai = (self.tx_avail_idx as usize) % QSIZE;
            core::ptr::write_volatile(&raw mut (*TX_QUEUE).avail.ring[ai], di as u16);
            fence(Ordering::SeqCst);
            self.tx_avail_idx = self.tx_avail_idx.wrapping_add(1);
            core::ptr::write_volatile(&raw mut (*TX_QUEUE).avail.idx, self.tx_avail_idx);
            // Flush packet data and the descriptor + avail update to RAM before kicking QEMU.
            let buf_start = (*TX_BUFS)[di].as_ptr() as usize;
            crate::arch::aarch64::flush_data_cache_range(buf_start, buf_start + total);
            let desc_start = &raw const (*TX_QUEUE).desc[di] as usize;
            crate::arch::aarch64::flush_data_cache_range(
                desc_start,
                desc_start + core::mem::size_of::<Desc>(),
            );
            let avail_start = &raw const (*TX_QUEUE).avail as usize;
            crate::arch::aarch64::flush_data_cache_range(
                avail_start,
                avail_start + core::mem::size_of::<Avail>(),
            );
            // DSB SY: ensure all stores and cache cleans are complete
            // before kicking the device — the device reads via DMA.
            core::arch::asm!("dsb sy");
        }
        // Notify device: use the PCI notify region in PCI mode, MMIO register otherwise.
        // Safety: MMIO address is valid for this virtio device BAR; single-threaded cooperative kernel prevents concurrent access.
        unsafe {
            if NET_PCI_MODE {
                core::ptr::write_volatile(NET_NOTIFY_TX as *mut u16, QUEUE_TX as u16);
            } else {
                w32(self.base, REG_QUEUE_NOTIFY, QUEUE_TX);
            }
        }
        NET_TX_SUBMITS.fetch_add(1, Ordering::Relaxed);
        NET_TX_NOTIFY.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Poll for a received Ethernet frame.
    /// Returns the number of bytes written into `out` (without the `virtio_net_hdr`).
    pub fn recv_frame(&mut self, out: &mut [u8]) -> Option<usize> {
        if !dma_queues_ready() {
            return None;
        }
        fence(Ordering::Acquire);
        // Safety: pointer and length are derived from a valid allocation; length is bounded to the allocated region.
        unsafe {
            // Invalidate the used ring from cache so we see QEMU's latest DMA writes.
            let used_start = &raw const (*RX_QUEUE).used as usize;
            crate::arch::aarch64::flush_data_cache_range(
                used_start,
                used_start + core::mem::size_of::<Used>(),
            );
            let used = core::ptr::read_volatile(&raw const (*RX_QUEUE).used.idx);
            if used == self.rx_used_idx {
                return None;
            }

            let ring_idx = (self.rx_used_idx as usize) % QSIZE;
            let elem = (*RX_QUEUE).used.ring[ring_idx];
            self.rx_used_idx = self.rx_used_idx.wrapping_add(1);

            let desc_idx = elem.id as usize;
            let frame_len = elem.len as usize;

            if desc_idx >= QSIZE {
                return None;
            }

            if frame_len > FRAME_CAP {
                self.give_rx_back(desc_idx);
                return None;
            }

            if frame_len <= NET_HDR {
                self.give_rx_back(desc_idx);
                return None;
            }

            let payload_len = (frame_len - NET_HDR).min(out.len());
            // Invalidate the receive buffer so we read QEMU's fresh packet data, not stale cache.
            let rx_buf_start = (*RX_BUFS)[desc_idx].as_ptr() as usize;
            crate::arch::aarch64::flush_data_cache_range(rx_buf_start, rx_buf_start + frame_len);
            let src_ptr = (*RX_BUFS)[desc_idx].as_ptr().add(NET_HDR);
            core::ptr::copy_nonoverlapping(src_ptr, out.as_mut_ptr(), payload_len);

            self.give_rx_back(desc_idx);
            NET_RX_FRAMES.fetch_add(1, Ordering::Relaxed);
            Some(payload_len)
        }
    }

    /// Link sample for `kernel::net::link_poll`.  Since 2026-12-02 the driver
    /// negotiates `VIRTIO_NET_F_STATUS` when offered and reads `LINK_UP` from
    /// the device config, so QEMU's QMP `set_link` is visible; a device without
    /// the feature keeps the old "always up" answer.
    // 2026-10-29 (IEC 62304 §5.5.2): `poll_link` keeps the uniform NIC-driver poll shape.
    #[allow(clippy::unused_self)]
    pub fn poll_link(&mut self) -> bool {
        let addr = NET_STATUS_ADDR.load(Ordering::Acquire);
        if addr == 0 {
            return true;
        }
        // Safety: `addr` is this device's config `status` word (PCI device-cfg
        // BAR or MMIO REG_CONFIG + 6), recorded at init; single-threaded
        // cooperative kernel, no concurrent access.
        let status = unsafe { core::ptr::read_volatile(addr as *const u16) };
        status & VIRTIO_NET_S_LINK_UP != 0
    }

    fn give_rx_back(&mut self, di: usize) {
        // Safety: pointer and length are derived from a valid allocation; length is bounded to the allocated region.
        unsafe {
            core::ptr::write_volatile(
                &raw mut (*RX_QUEUE).desc[di],
                Desc {
                    addr: (*RX_BUFS)[di].as_ptr() as u64,
                    len: FRAME_CAP as u32,
                    flags: VDESC_F_WRITE,
                    next: 0,
                },
            );
            let ai = (self.rx_avail_idx as usize) % QSIZE;
            core::ptr::write_volatile(&raw mut (*RX_QUEUE).avail.ring[ai], di as u16);
            fence(Ordering::SeqCst);
            self.rx_avail_idx = self.rx_avail_idx.wrapping_add(1);
            core::ptr::write_volatile(&raw mut (*RX_QUEUE).avail.idx, self.rx_avail_idx);
            // Flush descriptor + avail update to RAM, and clean+invalidate the RX buffer
            // so QEMU can DMA-write a fresh packet into physically visible memory.
            let desc_start = &raw const (*RX_QUEUE).desc[di] as usize;
            crate::arch::aarch64::flush_data_cache_range(
                desc_start,
                desc_start + core::mem::size_of::<Desc>(),
            );
            let avail_start = &raw const (*RX_QUEUE).avail as usize;
            crate::arch::aarch64::flush_data_cache_range(
                avail_start,
                avail_start + core::mem::size_of::<Avail>(),
            );
            let buf_start = (*RX_BUFS)[di].as_ptr() as usize;
            crate::arch::aarch64::flush_data_cache_range(buf_start, buf_start + FRAME_CAP);
            core::arch::asm!("dsb sy");
        }
        // Notify device: use the PCI notify region in PCI mode, MMIO register otherwise.
        // Safety: MMIO address is valid for this virtio device BAR; single-threaded cooperative kernel prevents concurrent access.
        unsafe {
            if NET_PCI_MODE {
                core::ptr::write_volatile(NET_NOTIFY_RX as *mut u16, QUEUE_RX as u16);
            } else {
                w32(self.base, REG_QUEUE_NOTIFY, QUEUE_RX);
            }
        }
        NET_RX_NOTIFY.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn write_queue_diagnostics(uart: &mut crate::drivers::uart::Uart) {
    let mode = unsafe {
        if NET_PCI_MODE {
            "pci"
        } else {
            "mmio"
        }
    };
    uart.write_line(&alloc::format!(
        "virtio-net: mode={} tx_submits={} tx_notify={} tx_ring_full={} tx_outstanding_max={} rx_frames={} rx_notify={}",
        mode,
        NET_TX_SUBMITS.load(Ordering::Relaxed),
        NET_TX_NOTIFY.load(Ordering::Relaxed),
        NET_TX_RING_FULL.load(Ordering::Relaxed),
        NET_TX_OUTSTANDING_MAX.load(Ordering::Relaxed),
        NET_RX_FRAMES.load(Ordering::Relaxed),
        NET_RX_NOTIFY.load(Ordering::Relaxed),
    ));
}
