/// M.2 PCIe 2.0 Gigabit Ethernet — RTL8111/RTL8168 driver
///
/// PCI vendor 0x10EC (Realtek), device 0x8168.
/// The driver targets an RTL8111H or compatible device seated in an M.2 Key-E
/// or Key-M slot with PCIe 2.0 x1 lanes, as found on the Orange Pi AI Station
/// and similar SBC carrier boards.
///
/// The host BAR0/BAR2 MMIO window is resolved by the PCI bus at runtime and
/// passed into `M2GbeDevice::new(base)`.  The constant `M2_GBE_MMIO_BAR_STUB`
/// in `kernel::memory` is a placeholder for QEMU/emulation; on real hardware
/// use the PCI configuration-space BAR value.
///
/// Only enabled when the `net-m2-pcie-gbe` Cargo feature is set.
use crate::kernel::memory;
use core::sync::atomic::{AtomicU32, Ordering};

// ---------------------------------------------------------------------------
// Feature gate — compile nothing when the board does not have an M.2 GbE slot
// ---------------------------------------------------------------------------
#[allow(unused)]
pub const ENABLED: bool = memory::ENABLE_M2_PCIE_GBE;

// ---------------------------------------------------------------------------
// PCI identifiers
// ---------------------------------------------------------------------------
pub const RTL_VENDOR_ID: u16 = 0x10EC;
pub const RTL8168_DEVICE_ID: u16 = 0x8168;

// ---------------------------------------------------------------------------
// RTL8111/8168 MMIO register offsets (BAR0, 256-byte space)
// ---------------------------------------------------------------------------
mod reg {
    /// MAC address bytes 0-3 (4-byte read).
    pub const IDR0: usize = 0x00;
    /// MAC address bytes 4-5 (2-byte read).
    pub const IDR4: usize = 0x04;
    /// Transmit Normal Priority Descriptor ring base address (64-bit, low 32).
    pub const TNPDS_LO: usize = 0x20;
    /// Transmit Normal Priority Descriptor ring base address (64-bit, high 32).
    pub const TNPDS_HI: usize = 0x24;
    /// Receive Descriptor Start Address (64-bit, low 32).
    pub const RDSAR_LO: usize = 0x30;
    /// Receive Descriptor Start Address (64-bit, high 32).
    pub const RDSAR_HI: usize = 0x34;
    /// Command register — TE (transmit enable) bit 2, RE (receive enable) bit 3, RST bit 4.
    pub const CR: usize = 0x37;
    /// Transmit Priority Polling — sets NormalPriority poll bit.
    pub const TPPOLL: usize = 0x38;
    /// Interrupt Mask Register.
    pub const IMR: usize = 0x3C;
    /// Interrupt Status Register.
    pub const ISR: usize = 0x3E;
    /// Transmit Configuration Register.
    pub const TCR: usize = 0x40;
    /// Receive Configuration Register.
    pub const RCR: usize = 0x44;
    /// PHY Status Register — link up/speed/duplex.
    pub const PHYSTATUS: usize = 0x6C;
}

// ---------------------------------------------------------------------------
// CR bit masks
// ---------------------------------------------------------------------------
const CR_RST: u8 = 1 << 4;
const CR_RE: u8 = 1 << 3;
const CR_TE: u8 = 1 << 2;

// ---------------------------------------------------------------------------
// ISR bit masks (16-bit)
// ---------------------------------------------------------------------------
const ISR_TOK: u16 = 1 << 2; // Transmit OK
const ISR_ROK: u16 = 1 << 0; // Receive OK
const ISR_PUN: u16 = 1 << 5; // Packet Underrun / Link Change

// ---------------------------------------------------------------------------
// PHY status bits
// ---------------------------------------------------------------------------
const PHY_LINK_UP: u8 = 1 << 1;
const PHY_SPEED_1000: u8 = 1 << 4;
const PHY_SPEED_100: u8 = 1 << 3;
const PHY_FULL_DUPLEX: u8 = 1 << 0;

// ---------------------------------------------------------------------------
// RCR flags
// ---------------------------------------------------------------------------
const RCR_AAP: u32 = 1 << 0; // Accept All Packets (promiscuous)
const RCR_APM: u32 = 1 << 1; // Accept Physical Match
const RCR_AM: u32 = 1 << 2; // Accept Multicast
const RCR_AB: u32 = 1 << 3; // Accept Broadcast
const RCR_RXFTH_UNLIM: u32 = 7 << 13; // Rx FIFO threshold = unlimited

// ---------------------------------------------------------------------------
// Link speed enumeration
// ---------------------------------------------------------------------------
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum LinkSpeed {
    Down,
    Mbps100,
    Mbps1000,
}

// ---------------------------------------------------------------------------
// RTL8168 Tx/Rx descriptor (16 bytes each, 256-byte aligned ring)
// ---------------------------------------------------------------------------
// Layout per RTL8111H datasheet §5:
//   [0..3]   opts1: OWN(31) | EOR(30) | FS(29) | LS(28) | length(13:0)
//   [4..7]   opts2: VLAN tag / offload flags
//   [8..11]  buf_lo: buffer physical address low 32
//   [12..15] buf_hi: buffer physical address high 32
// ---------------------------------------------------------------------------

/// OWN bit — when set, descriptor is owned by the NIC hardware.
const DESC_OWN: u32 = 1 << 31;
/// End-Of-Ring — last descriptor wraps back to descriptor 0.
const DESC_EOR: u32 = 1 << 30;
/// First Segment of the packet.
const DESC_FS: u32 = 1 << 29;
/// Last Segment of the packet.
const DESC_LS: u32 = 1 << 28;

const TX_RING_SIZE: usize = 64;
const RX_RING_SIZE: usize = 64;
/// Max Ethernet frame including VLAN tag.
const MAX_FRAME: usize = 1522;
/// Rx buffer size — 2 KiB aligned, larger than any single frame.
const RX_BUF_SIZE: usize = 2048;

/// 16-byte hardware descriptor, naturally aligned.
#[repr(C, align(16))]
#[derive(Copy, Clone)]
struct HwDesc {
    opts1: u32,
    opts2: u32,
    buf_lo: u32,
    buf_hi: u32,
}

impl HwDesc {
    const fn zeroed() -> Self {
        Self {
            opts1: 0,
            opts2: 0,
            buf_lo: 0,
            buf_hi: 0,
        }
    }
}

/// Static Tx descriptor ring — 256-byte aligned.
#[repr(C, align(256))]
struct TxRing {
    descs: [HwDesc; TX_RING_SIZE],
}

/// Static Rx descriptor ring — 256-byte aligned.
#[repr(C, align(256))]
struct RxRing {
    descs: [HwDesc; RX_RING_SIZE],
}

/// Per-slot Tx packet buffer.
#[repr(C, align(4))]
struct TxBuf {
    data: [u8; MAX_FRAME],
}

/// Per-slot Rx packet buffer.
#[repr(C, align(4))]
struct RxBuf {
    data: [u8; RX_BUF_SIZE],
}

// Static ring storage (bare-metal — identity-mapped physical = virtual)
static mut TX_RING: TxRing = TxRing {
    descs: [HwDesc::zeroed(); TX_RING_SIZE],
};
static mut RX_RING: RxRing = RxRing {
    descs: [HwDesc::zeroed(); RX_RING_SIZE],
};
static mut TX_BUFS: [TxBuf; TX_RING_SIZE] = {
    const ZERO: TxBuf = TxBuf {
        data: [0u8; MAX_FRAME],
    };
    [ZERO; TX_RING_SIZE]
};
static mut RX_BUFS: [RxBuf; RX_RING_SIZE] = {
    const ZERO: RxBuf = RxBuf {
        data: [0u8; RX_BUF_SIZE],
    };
    [ZERO; RX_RING_SIZE]
};

static TX_TAIL: AtomicU32 = AtomicU32::new(0);
static RX_TAIL: AtomicU32 = AtomicU32::new(0);

// ---------------------------------------------------------------------------
// Driver state
// ---------------------------------------------------------------------------
pub struct M2GbeDevice {
    /// MMIO BAR base address resolved by the PCI subsystem.
    base: usize,
    /// Cached MAC address read during init.
    mac: [u8; 6],
    /// Whether the device has been successfully reset + configured.
    ready: bool,
    /// Current Tx ring tail (next slot to use).
    tx_tail: usize,
    /// Current Rx ring consumer index.
    rx_cur: usize,
}

impl M2GbeDevice {
    /// Construct a device handle for the MMIO window at `base`.
    ///
    /// Call `init()` before using `tx_packet()` or `rx_poll()`.
    pub const fn new(base: usize) -> Self {
        Self {
            base,
            mac: [0u8; 6],
            ready: false,
            tx_tail: 0,
            rx_cur: 0,
        }
    }

    // -----------------------------------------------------------------------
    // Low-level MMIO helpers
    // -----------------------------------------------------------------------

    #[inline(always)]
    unsafe fn read8(&self, offset: usize) -> u8 {
        ((self.base + offset) as *const u8).read_volatile()
    }

    #[inline(always)]
    unsafe fn read16(&self, offset: usize) -> u16 {
        ((self.base + offset) as *const u16).read_volatile()
    }

    #[inline(always)]
    unsafe fn read32(&self, offset: usize) -> u32 {
        ((self.base + offset) as *const u32).read_volatile()
    }

    #[inline(always)]
    unsafe fn write8(&self, offset: usize, val: u8) {
        ((self.base + offset) as *mut u8).write_volatile(val);
    }

    #[inline(always)]
    unsafe fn write16(&self, offset: usize, val: u16) {
        ((self.base + offset) as *mut u16).write_volatile(val);
    }

    #[inline(always)]
    unsafe fn write32(&self, offset: usize, val: u32) {
        ((self.base + offset) as *mut u32).write_volatile(val);
    }

    // -----------------------------------------------------------------------
    // Public API
    // -----------------------------------------------------------------------

    /// Probe the device at the configured MMIO base.
    ///
    /// Returns `true` when the feature is enabled and the base address is
    /// non-zero.  On real hardware this would read a PCI config-space
    /// vendor/device ID from the BAR; in this scaffold it is a compile-time +
    /// address check.
    pub fn probe(&self) -> bool {
        if !ENABLED {
            return false;
        }
        self.base != 0 && self.base != memory::M2_GBE_MMIO_BAR_STUB
    }

    /// Soft-reset the NIC and configure Rx/Tx for basic operation.
    ///
    /// After `init()` returns `Ok(())` the link state can be read with
    /// `link_speed()` and packets can be exchanged with `tx_packet()` /
    /// `rx_poll()`.
    pub fn init(&mut self) -> Result<(), ()> {
        if !ENABLED || self.base == 0 {
            return Err(());
        }

        // Safety: bare-metal MMIO; we own the device exclusively.
        unsafe {
            // 1. Software reset — wait for RST bit to clear (up to 1000 spins).
            self.write8(reg::CR, CR_RST);
            let mut spins = 0u32;
            while self.read8(reg::CR) & CR_RST != 0 {
                spins += 1;
                if spins > 1_000 {
                    return Err(()); // Reset timed out
                }
                core::hint::spin_loop();
            }

            // 2. Read MAC address burned into the IDR registers.
            let mac_lo = self.read32(reg::IDR0);
            let mac_hi = self.read16(reg::IDR4);
            self.mac[0] = (mac_lo & 0xFF) as u8;
            self.mac[1] = ((mac_lo >> 8) & 0xFF) as u8;
            self.mac[2] = ((mac_lo >> 16) & 0xFF) as u8;
            self.mac[3] = ((mac_lo >> 24) & 0xFF) as u8;
            self.mac[4] = (mac_hi & 0xFF) as u8;
            self.mac[5] = ((mac_hi >> 8) & 0xFF) as u8;

            // 3. Mask all interrupts during init, then clear any pending.
            self.write16(reg::IMR, 0x0000);
            self.write16(reg::ISR, 0xFFFF);

            // 4. Initialise Tx descriptor ring.
            for i in 0..TX_RING_SIZE {
                let buf_phys = core::ptr::addr_of!(TX_BUFS[i]) as usize;
                TX_RING.descs[i] = HwDesc {
                    opts1: 0, // OWN=0 → CPU owns; will set when transmitting
                    opts2: 0,
                    buf_lo: buf_phys as u32,
                    buf_hi: (buf_phys >> 32) as u32,
                };
            }
            // Mark last descriptor as EOR (End-Of-Ring).
            TX_RING.descs[TX_RING_SIZE - 1].opts1 |= DESC_EOR;
            self.tx_tail = 0;

            // 5. Initialise Rx descriptor ring — hand all buffers to hardware.
            for i in 0..RX_RING_SIZE {
                let buf_phys = core::ptr::addr_of!(RX_BUFS[i]) as usize;
                let mut opts1 = DESC_OWN | (RX_BUF_SIZE as u32 & 0x3FFF);
                if i == RX_RING_SIZE - 1 {
                    opts1 |= DESC_EOR;
                }
                RX_RING.descs[i] = HwDesc {
                    opts1,
                    opts2: 0,
                    buf_lo: buf_phys as u32,
                    buf_hi: (buf_phys >> 32) as u32,
                };
            }
            self.rx_cur = 0;

            // 6. Program descriptor ring base addresses into the NIC.
            let tx_phys = core::ptr::addr_of!(TX_RING) as usize;
            self.write32(reg::TNPDS_LO, tx_phys as u32);
            self.write32(reg::TNPDS_HI, (tx_phys >> 32) as u32);
            let rx_phys = core::ptr::addr_of!(RX_RING) as usize;
            self.write32(reg::RDSAR_LO, rx_phys as u32);
            self.write32(reg::RDSAR_HI, (rx_phys >> 32) as u32);

            // 7. Configure Rx: accept unicast + broadcast + multicast, unlimited FIFO.
            self.write32(reg::RCR, RCR_APM | RCR_AB | RCR_AM | RCR_RXFTH_UNLIM);

            // 8. Enable Tx + Rx.
            self.write8(reg::CR, CR_TE | CR_RE);

            // 9. Unmask Tx-OK, Rx-OK, and link-change interrupts.
            self.write16(reg::IMR, ISR_TOK | ISR_ROK | ISR_PUN);
        }

        self.ready = true;
        Ok(())
    }

    /// Read current PHY link speed.
    pub fn link_speed(&self) -> LinkSpeed {
        if !self.ready {
            return LinkSpeed::Down;
        }
        let phy = unsafe { self.read8(reg::PHYSTATUS) };
        if phy & PHY_LINK_UP == 0 {
            return LinkSpeed::Down;
        }
        if phy & PHY_SPEED_1000 != 0 {
            LinkSpeed::Mbps1000
        } else if phy & PHY_SPEED_100 != 0 {
            LinkSpeed::Mbps100
        } else {
            LinkSpeed::Down
        }
    }

    /// Return the device's burned-in MAC address (valid after `init()`).
    pub fn mac_address(&self) -> [u8; 6] {
        self.mac
    }

    /// Transmit a raw Ethernet frame via the Tx descriptor ring.
    ///
    /// Copies the frame into a Tx buffer slot, programs the descriptor with
    /// OWN+FS+LS, and writes TPPOLL to kick the Tx DMA engine.
    pub fn tx_packet(&mut self, frame: &[u8]) -> Result<(), ()> {
        if !self.ready || frame.len() > MAX_FRAME || frame.is_empty() {
            return Err(());
        }
        unsafe {
            let idx = self.tx_tail;
            let desc = &mut TX_RING.descs[idx];

            // Check that the NIC has released this descriptor (OWN = 0).
            if core::ptr::read_volatile(&desc.opts1) & DESC_OWN != 0 {
                return Err(()); // Ring full — caller should retry
            }

            // Copy frame into the Tx buffer slot.
            let buf = &mut TX_BUFS[idx].data;
            buf[..frame.len()].copy_from_slice(frame);

            // Build opts1: OWN | FS | LS | length, preserve EOR on last slot.
            let mut opts1 = DESC_OWN | DESC_FS | DESC_LS | (frame.len() as u32 & 0x3FFF);
            if idx == TX_RING_SIZE - 1 {
                opts1 |= DESC_EOR;
            }
            // Write descriptor atomically (opts1 last — OWN hand-off).
            core::ptr::write_volatile(&mut desc.opts2, 0);
            core::sync::atomic::fence(Ordering::Release);
            core::ptr::write_volatile(&mut desc.opts1, opts1);

            // Kick Tx engine — write bit 6 (NPQ = Normal Priority Queue poll).
            self.write8(reg::TPPOLL, 1 << 6);

            self.tx_tail = (idx + 1) % TX_RING_SIZE;
        }
        Ok(())
    }

    /// Poll for a received Ethernet frame from the Rx descriptor ring.
    ///
    /// Copies the received payload into `buf` and returns `Some(len)`.
    /// Returns `None` if no frame is available.
    pub fn rx_poll(&mut self, buf: &mut [u8]) -> Option<usize> {
        if !self.ready {
            return None;
        }
        unsafe {
            let idx = self.rx_cur;
            let desc = &mut RX_RING.descs[idx];
            let opts1 = core::ptr::read_volatile(&desc.opts1);

            // OWN = 1 means hardware still owns this slot.
            if opts1 & DESC_OWN != 0 {
                return None;
            }

            // Check FS + LS — we only handle single-descriptor frames.
            if opts1 & (DESC_FS | DESC_LS) != (DESC_FS | DESC_LS) {
                // Multi-descriptor frame — reclaim and skip.
                self.rx_reclaim(idx);
                return None;
            }

            // Extract received length (bits 13:0).
            let len = (opts1 & 0x3FFF) as usize;
            // RTL8168 includes the 4-byte CRC — strip it.
            let payload_len = if len > 4 { len - 4 } else { len };
            if payload_len > buf.len() {
                // Caller buffer too small — reclaim descriptor.
                self.rx_reclaim(idx);
                return None;
            }

            buf[..payload_len].copy_from_slice(&RX_BUFS[idx].data[..payload_len]);

            // Hand the descriptor back to hardware.
            self.rx_reclaim(idx);
            Some(payload_len)
        }
    }

    /// Reclaim an Rx descriptor slot — set OWN back to hardware.
    unsafe fn rx_reclaim(&mut self, idx: usize) {
        let desc = &mut RX_RING.descs[idx];
        let mut opts1 = DESC_OWN | (RX_BUF_SIZE as u32 & 0x3FFF);
        if idx == RX_RING_SIZE - 1 {
            opts1 |= DESC_EOR;
        }
        core::ptr::write_volatile(&mut desc.opts1, opts1);
        self.rx_cur = (idx + 1) % RX_RING_SIZE;
    }

    /// Return `true` if a link-change event is pending in ISR.
    pub fn link_changed(&mut self) -> bool {
        if !self.ready {
            return false;
        }
        let isr = unsafe { self.read16(reg::ISR) };
        if isr & ISR_PUN != 0 {
            unsafe { self.write16(reg::ISR, ISR_PUN) };
            true
        } else {
            false
        }
    }
}

/// Create the default device handle from the stub MMIO base (for QEMU/testing).
#[cfg(feature = "net-m2-pcie-gbe")]
pub fn default_device() -> M2GbeDevice {
    M2GbeDevice::new(memory::M2_GBE_MMIO_BAR_STUB)
}
