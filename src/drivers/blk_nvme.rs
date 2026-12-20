/// M.2 PCIe 4.0 x4 NVMe SSD driver
///
/// Supports M.2 2280 NVMe drives (256 GB / 512 GB / 1 TB / 2 TB) via the
/// RK3588S PCIe3 controller (PCIe 4.0, x4 lanes).  The NVMe controller
/// BAR0 MMIO window is resolved at runtime by the PCI enumerator and passed
/// into `NvmeDevice::new(bar0)`.  `M2_NVME_BAR_STUB` in `kernel::memory` is
/// a pre-enumeration sentinel only.
///
/// Implements the NVMe 1.4 register set for Admin queue setup,
/// Identify Namespace, and block I/O command submission via static rings.
///
/// Only enabled when the `blk-nvme-m2` Cargo feature is set.
use crate::kernel::memory;
use core::sync::atomic::{AtomicU16, Ordering};

pub const ENABLED: bool = memory::ENABLE_NVME_M2;

// ---------------------------------------------------------------------------
// NVMe 1.4 controller property offsets (BAR0, little-endian)
// ---------------------------------------------------------------------------
mod reg {
    pub const CAP: usize = 0x00; // Controller Capabilities (8 B)
    pub const VS: usize = 0x08; // Version (4 B)
    pub const INTMS: usize = 0x0C; // Interrupt Mask Set
    pub const INTMC: usize = 0x10; // Interrupt Mask Clear
    pub const CC: usize = 0x14; // Controller Configuration (4 B)
    pub const CSTS: usize = 0x1C; // Controller Status (4 B)
    pub const NSSR: usize = 0x20; // NVM Subsystem Reset
    pub const AQA: usize = 0x24; // Admin Queue Attributes (4 B)
    pub const ASQ_LO: usize = 0x28; // Admin SQ Base Address low  32 b
    pub const ASQ_HI: usize = 0x2C; // Admin SQ Base Address high 32 b
    pub const ACQ_LO: usize = 0x30; // Admin CQ Base Address low  32 b
    pub const ACQ_HI: usize = 0x34; // Admin CQ Base Address high 32 b
    /// Admin Submission Queue tail doorbell (2 × stride bytes from 0x1000).
    pub const SQ0TDBL: usize = 0x1000;
    /// Admin Completion Queue head doorbell.
    pub const CQ0HDBL: usize = 0x1004;
}

// CC register
const CC_EN: u32 = 1 << 0; // Enable
const CC_CSS_NVM: u32 = 0 << 4; // I/O Command Set = NVM
const CC_MPS_4K: u32 = 0 << 7; // Memory Page Size = 4 KiB (MPS = 0)
const CC_AQS_16: u32 = 0 << 11; // Admin Queue Submission Entry = 64 B
const CC_IOCQES: u32 = 4 << 20; // I/O CQ entry size = 2^4 = 16 B
const CC_IOSQES: u32 = 6 << 16; // I/O SQ entry size = 2^6 = 64 B

// CSTS register
const CSTS_RDY: u32 = 1 << 0; // Controller ready
const CSTS_CFS: u32 = 1 << 1; // Controller Fatal Status

/// Extract CAP.TO (timeout) — bits 31:24, unit = 500 ms.
/// RK3588 PCIe is not cache coherent (2026-12-16, Orange Pi 5 Plus): clean
/// what the controller reads, invalidate what it wrote. Harmless on QEMU.
fn dma_clean<T>(p: *const T, n: usize) {
    crate::arch::aarch64::clean_data_cache_range(p as usize, p as usize + n);
}
fn dma_inval<T>(p: *const T, n: usize) {
    crate::arch::aarch64::invalidate_data_cache_range(p as usize, p as usize + n);
}

fn cap_timeout_ms(cap: u64) -> u32 {
    (((cap >> 24) & 0xFF) as u32 + 1) * 500
}

/// Extract CAP.DSTRD (doorbell stride) — bits 35:32, stride = 2^(2+DSTRD) bytes.
fn cap_doorbell_stride(cap: u64) -> usize {
    1 << (2 + ((cap >> 32) & 0xF) as usize)
}

// ---------------------------------------------------------------------------
// NVMe Submission Queue Entry (64 bytes) and Completion Queue Entry (16 bytes)
// ---------------------------------------------------------------------------

/// 64-byte NVMe Submission Queue Entry (SQE).
#[repr(C, align(64))]
#[derive(Copy, Clone)]
struct Sqe {
    /// CDW0: opcode(7:0), fuse(9:8), psdt(15:14), cid(31:16)
    cdw0: u32,
    /// Namespace ID
    nsid: u32,
    /// Reserved
    cdw2: u32,
    cdw3: u32,
    /// Metadata pointer
    mptr_lo: u32,
    mptr_hi: u32,
    /// PRP Entry 1
    prp1_lo: u32,
    prp1_hi: u32,
    /// PRP Entry 2
    prp2_lo: u32,
    prp2_hi: u32,
    /// Command-specific DWORDs
    cdw10: u32,
    cdw11: u32,
    cdw12: u32,
    cdw13: u32,
    cdw14: u32,
    cdw15: u32,
}

impl Sqe {
    const fn zeroed() -> Self {
        Self {
            cdw0: 0,
            nsid: 0,
            cdw2: 0,
            cdw3: 0,
            mptr_lo: 0,
            mptr_hi: 0,
            prp1_lo: 0,
            prp1_hi: 0,
            prp2_lo: 0,
            prp2_hi: 0,
            cdw10: 0,
            cdw11: 0,
            cdw12: 0,
            cdw13: 0,
            cdw14: 0,
            cdw15: 0,
        }
    }
}

/// 16-byte NVMe Completion Queue Entry (CQE).
#[repr(C, align(16))]
#[derive(Copy, Clone)]
struct Cqe {
    /// Command-specific result
    dw0: u32,
    /// Reserved
    dw1: u32,
    /// SQ Head Pointer (15:0) | SQ ID (31:16)
    sq_head_sqid: u32,
    /// Command ID (15:0) | Phase (16) | Status Field (31:17)
    cid_status: u32,
}

impl Cqe {
    const fn zeroed() -> Self {
        Self {
            dw0: 0,
            dw1: 0,
            sq_head_sqid: 0,
            cid_status: 0,
        }
    }
    // NVMe 1.4 §4.6, CQE DW3: CID = bits 15:0, P = bit 16, SF = 31:17.
    // The scaffold read the phase from bit 0 (a CID bit), so no completion
    // was ever recognised — first exercised under QEMU's nvme 2026-12-09.
    fn phase(&self) -> bool {
        self.cid_status & (1 << 16) != 0
    }
    fn status(&self) -> u16 {
        ((self.cid_status >> 17) & 0x7FFF) as u16
    }
    fn cid(&self) -> u16 {
        (self.cid_status & 0xFFFF) as u16
    }
}

// Queue depth: 16 entries for admin, 64 for I/O.
const ADMIN_QUEUE_DEPTH: usize = 16;
const IO_QUEUE_DEPTH: usize = 64;

/// Static Admin Submission Queue — 4 KiB aligned for NVMe MPS=0.
#[repr(C, align(4096))]
struct AdminSq {
    entries: [Sqe; ADMIN_QUEUE_DEPTH],
}

/// Static Admin Completion Queue.
#[repr(C, align(4096))]
struct AdminCq {
    entries: [Cqe; ADMIN_QUEUE_DEPTH],
}

/// Static I/O Submission Queue.
#[repr(C, align(4096))]
struct IoSq {
    entries: [Sqe; IO_QUEUE_DEPTH],
}

/// Static I/O Completion Queue.
#[repr(C, align(4096))]
struct IoCq {
    entries: [Cqe; IO_QUEUE_DEPTH],
}

static mut ADMIN_SQ: AdminSq = AdminSq {
    entries: [Sqe::zeroed(); ADMIN_QUEUE_DEPTH],
};
static mut ADMIN_CQ: AdminCq = AdminCq {
    entries: [Cqe::zeroed(); ADMIN_QUEUE_DEPTH],
};
static mut IO_SQ: IoSq = IoSq {
    entries: [Sqe::zeroed(); IO_QUEUE_DEPTH],
};
static mut IO_CQ: IoCq = IoCq {
    entries: [Cqe::zeroed(); IO_QUEUE_DEPTH],
};

/// 4 KiB page used as Identify data target.
#[repr(C, align(4096))]
struct IdentifyPage {
    data: [u8; 4096],
}
static mut IDENTIFY_BUF: IdentifyPage = IdentifyPage { data: [0u8; 4096] };

static ADMIN_CID: AtomicU16 = AtomicU16::new(0);
static IO_CID: AtomicU16 = AtomicU16::new(0);

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum NvmeState {
    Uninitialised,
    Ready,
    Fault,
}

pub struct NvmeDevice {
    bar0: usize,
    state: NvmeState,
    /// Namespace 1 LBA count (set by Identify Namespace — CMD 0x06 CNS=0).
    pub ns_lba_count: u64,
    /// Formatted LBA size in bytes (512 or 4096).
    pub lba_size: u32,
    /// Doorbell stride in bytes (from CAP.DSTRD).
    db_stride: usize,
    /// Admin SQ tail index.
    admin_sq_tail: u16,
    /// Admin CQ head index.
    admin_cq_head: u16,
    /// Admin CQ expected phase bit.
    admin_cq_phase: bool,
    /// I/O SQ tail index.
    io_sq_tail: u16,
    /// I/O CQ head index.
    io_cq_head: u16,
    /// I/O CQ expected phase bit.
    io_cq_phase: bool,
}

impl NvmeDevice {
    pub const fn new(bar0: usize) -> Self {
        Self {
            bar0,
            state: NvmeState::Uninitialised,
            ns_lba_count: 0,
            lba_size: 512,
            db_stride: 4,
            admin_sq_tail: 0,
            admin_cq_head: 0,
            admin_cq_phase: true,
            io_sq_tail: 0,
            io_cq_head: 0,
            io_cq_phase: true,
        }
    }

    // -- MMIO helpers --

    unsafe fn read32(&self, off: usize) -> u32 {
        ((self.bar0 + off) as *const u32).read_volatile()
    }

    unsafe fn read64(&self, off: usize) -> u64 {
        let lo = ((self.bar0 + off) as *const u32).read_volatile() as u64;
        let hi = ((self.bar0 + off + 4) as *const u32).read_volatile() as u64;
        lo | (hi << 32)
    }

    unsafe fn write32(&self, off: usize, val: u32) {
        ((self.bar0 + off) as *mut u32).write_volatile(val);
    }

    unsafe fn write64(&self, off: usize, val: u64) {
        ((self.bar0 + off) as *mut u32).write_volatile(val as u32);
        ((self.bar0 + off + 4) as *mut u32).write_volatile((val >> 32) as u32);
    }

    // -- Public API --

    /// Read VS and CAP to confirm a live NVMe controller at BAR0.
    ///
    /// Returns `false` for the stub BAR placeholder.
    pub fn probe(&self) -> bool {
        if !ENABLED || self.bar0 == 0 || self.bar0 == memory::M2_NVME_BAR_STUB {
            return false;
        }
        // VS = 0x0000_0000 or 0xFFFF_FFFF → absent / not enumerated yet.
        let vs = unsafe { self.read32(reg::VS) };
        vs != 0 && vs != 0xFFFF_FFFF
    }

    /// Reset the controller and bring it to Ready state (CSTS.RDY = 1).
    ///
    /// Allocates Admin SQ/CQ from static buffers, enables the controller,
    /// creates I/O queue pair 1, and runs Identify Namespace to populate
    /// `ns_lba_count` and `lba_size`.
    pub fn init(&mut self) -> Result<(), ()> {
        if !self.probe() {
            return Err(());
        }
        unsafe {
            let cap = self.read64(reg::CAP);
            self.db_stride = cap_doorbell_stride(cap);

            // 1. If already enabled, clear CC.EN and wait for CSTS.RDY = 0.
            if self.read32(reg::CC) & CC_EN != 0 {
                self.write32(reg::CC, 0);
                let mut n = 0u32;
                while self.read32(reg::CSTS) & CSTS_RDY != 0 {
                    n += 1;
                    if n > 200_000 {
                        return Err(());
                    }
                    core::hint::spin_loop();
                }
            }

            // 2. Zero out admin queues.
            core::ptr::write_bytes(
                core::ptr::addr_of_mut!(ADMIN_SQ) as *mut u8,
                0,
                core::mem::size_of::<AdminSq>(),
            );
            core::ptr::write_bytes(
                core::ptr::addr_of_mut!(ADMIN_CQ) as *mut u8,
                0,
                core::mem::size_of::<AdminCq>(),
            );
            dma_clean(
                core::ptr::addr_of!(ADMIN_SQ),
                core::mem::size_of::<AdminSq>(),
            );
            dma_clean(
                core::ptr::addr_of!(ADMIN_CQ),
                core::mem::size_of::<AdminCq>(),
            );
            self.admin_sq_tail = 0;
            self.admin_cq_head = 0;
            self.admin_cq_phase = true;

            // 3. Set Admin Queue Attributes (depth − 1).
            self.write32(
                reg::AQA,
                (((ADMIN_QUEUE_DEPTH - 1) as u32) << 16) | ((ADMIN_QUEUE_DEPTH - 1) as u32),
            );

            // 4. Write physical base addresses of admin rings.
            let asq_phys = core::ptr::addr_of!(ADMIN_SQ) as u64;
            self.write32(reg::ASQ_LO, asq_phys as u32);
            self.write32(reg::ASQ_HI, (asq_phys >> 32) as u32);
            let acq_phys = core::ptr::addr_of!(ADMIN_CQ) as u64;
            self.write32(reg::ACQ_LO, acq_phys as u32);
            self.write32(reg::ACQ_HI, (acq_phys >> 32) as u32);

            // 5. Configure CC: 4 KiB pages, NVM command set, SQ/CQ entry sizes.
            self.write32(
                reg::CC,
                CC_MPS_4K | CC_CSS_NVM | CC_AQS_16 | CC_IOSQES | CC_IOCQES,
            );

            // 6. Enable.
            let cc = self.read32(reg::CC) | CC_EN;
            self.write32(reg::CC, cc);

            // 7. Poll CSTS.RDY within CAP.TO window.
            let timeout_iters = (cap_timeout_ms(cap) as usize) * 200;
            let mut n = 0usize;
            loop {
                let csts = self.read32(reg::CSTS);
                if csts & CSTS_CFS != 0 {
                    return Err(());
                }
                if csts & CSTS_RDY != 0 {
                    break;
                }
                n += 1;
                if n >= timeout_iters {
                    return Err(());
                }
                core::hint::spin_loop();
            }

            // 8. Create I/O Completion Queue 1 (admin opcode 0x05).
            self.admin_create_io_cq()?;

            // 9. Create I/O Submission Queue 1 (admin opcode 0x01).
            self.admin_create_io_sq()?;

            // 10. Identify Namespace 1 — read LBA count and format.
            self.admin_identify_ns()?;
        }
        self.state = NvmeState::Ready;
        Ok(())
    }

    // ── Admin queue helpers ───────────────────────────────────────────────

    /// Submit an admin command and poll for its completion.
    unsafe fn admin_submit_and_wait(&mut self, sqe: Sqe) -> Result<Cqe, ()> {
        let tail = self.admin_sq_tail as usize;
        core::ptr::write_volatile(&mut ADMIN_SQ.entries[tail] as *mut Sqe, sqe);
        dma_clean(
            &ADMIN_SQ.entries[tail] as *const Sqe,
            core::mem::size_of::<Sqe>(),
        );
        core::arch::asm!("dsb sy");
        self.admin_sq_tail = ((tail + 1) % ADMIN_QUEUE_DEPTH) as u16;

        // Ring Admin SQ doorbell (queue 0, SQ).
        self.write32(reg::SQ0TDBL, self.admin_sq_tail as u32);

        // Poll Admin CQ for completion.
        let head = self.admin_cq_head as usize;
        let mut n = 0u32;
        loop {
            dma_inval(
                &ADMIN_CQ.entries[head] as *const Cqe,
                core::mem::size_of::<Cqe>(),
            );
            let cqe = core::ptr::read_volatile(&ADMIN_CQ.entries[head]);
            if cqe.phase() == self.admin_cq_phase {
                // Advance CQ head and ring doorbell.
                self.admin_cq_head = ((head + 1) % ADMIN_QUEUE_DEPTH) as u16;
                if self.admin_cq_head == 0 {
                    self.admin_cq_phase = !self.admin_cq_phase;
                }
                // CQ head doorbell = SQ0TDBL + db_stride
                self.write32(reg::SQ0TDBL + self.db_stride, self.admin_cq_head as u32);
                if cqe.status() != 0 {
                    return Err(());
                }
                return Ok(cqe);
            }
            n += 1;
            if n > 1_000_000 {
                return Err(());
            }
            core::hint::spin_loop();
        }
    }

    /// Admin: Create I/O Completion Queue 1.
    unsafe fn admin_create_io_cq(&mut self) -> Result<(), ()> {
        core::ptr::write_bytes(
            core::ptr::addr_of_mut!(IO_CQ) as *mut u8,
            0,
            core::mem::size_of::<IoCq>(),
        );
        dma_clean(core::ptr::addr_of!(IO_CQ), core::mem::size_of::<IoCq>());
        let cq_phys = core::ptr::addr_of!(IO_CQ) as u64;
        let cid = ADMIN_CID.fetch_add(1, Ordering::Relaxed);
        let sqe = Sqe {
            cdw0: 0x05 | ((cid as u32) << 16), // opcode=CreateIOCQ
            nsid: 0,
            cdw2: 0,
            cdw3: 0,
            mptr_lo: 0,
            mptr_hi: 0,
            prp1_lo: cq_phys as u32,
            prp1_hi: (cq_phys >> 32) as u32,
            prp2_lo: 0,
            prp2_hi: 0,
            // CDW10: QSIZE(31:16) = depth-1, QID(15:0) = 1
            cdw10: (((IO_QUEUE_DEPTH - 1) as u32) << 16) | 1,
            // CDW11: PC=1 (physically contiguous), IEN=0, IV=0
            cdw11: 1,
            cdw12: 0,
            cdw13: 0,
            cdw14: 0,
            cdw15: 0,
        };
        self.admin_submit_and_wait(sqe)?;
        self.io_cq_head = 0;
        self.io_cq_phase = true;
        Ok(())
    }

    /// Admin: Create I/O Submission Queue 1.
    unsafe fn admin_create_io_sq(&mut self) -> Result<(), ()> {
        let sq_phys = core::ptr::addr_of!(IO_SQ) as u64;
        let cid = ADMIN_CID.fetch_add(1, Ordering::Relaxed);
        let sqe = Sqe {
            cdw0: 0x01 | ((cid as u32) << 16), // opcode=CreateIOSQ
            nsid: 0,
            cdw2: 0,
            cdw3: 0,
            mptr_lo: 0,
            mptr_hi: 0,
            prp1_lo: sq_phys as u32,
            prp1_hi: (sq_phys >> 32) as u32,
            prp2_lo: 0,
            prp2_hi: 0,
            // CDW10: QSIZE(31:16) = depth-1, QID(15:0) = 1
            cdw10: (((IO_QUEUE_DEPTH - 1) as u32) << 16) | 1,
            // CDW11: PC=1, QPRIO=0 (urgent), CQID(31:16) = 1
            cdw11: 1 | (1 << 16),
            cdw12: 0,
            cdw13: 0,
            cdw14: 0,
            cdw15: 0,
        };
        self.admin_submit_and_wait(sqe)?;
        self.io_sq_tail = 0;
        Ok(())
    }

    /// Admin: Identify Namespace 1 — populate ns_lba_count and lba_size.
    unsafe fn admin_identify_ns(&mut self) -> Result<(), ()> {
        let buf_phys = core::ptr::addr_of!(IDENTIFY_BUF) as u64;
        let cid = ADMIN_CID.fetch_add(1, Ordering::Relaxed);
        let sqe = Sqe {
            cdw0: 0x06 | ((cid as u32) << 16), // opcode=Identify
            nsid: 1,
            cdw2: 0,
            cdw3: 0,
            mptr_lo: 0,
            mptr_hi: 0,
            prp1_lo: buf_phys as u32,
            prp1_hi: (buf_phys >> 32) as u32,
            prp2_lo: 0,
            prp2_hi: 0,
            cdw10: 0, // CNS=0 → Identify Namespace
            cdw11: 0,
            cdw12: 0,
            cdw13: 0,
            cdw14: 0,
            cdw15: 0,
        };
        dma_inval(core::ptr::addr_of!(IDENTIFY_BUF), 4096);
        self.admin_submit_and_wait(sqe)?;
        dma_inval(core::ptr::addr_of!(IDENTIFY_BUF), 4096);

        // Parse Identify Namespace data structure:
        //   NSZE (bytes 0..7)  — namespace size in LBAs
        //   FLBAS (byte 26)    — formatted LBA size index
        //   LBAF0 (bytes 128..131) — LBA format 0 descriptor
        let buf = &IDENTIFY_BUF.data;
        self.ns_lba_count = u64::from_le_bytes([
            buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
        ]);
        let flbas = buf[26] & 0x0F;
        let lbaf_off = 128 + (flbas as usize) * 4;
        // LBAF[n] bits 23:16 = LBADS (LBA data size as power of 2).
        let lbads = buf[lbaf_off + 2];
        self.lba_size = if lbads >= 9 && lbads <= 16 {
            1u32 << lbads
        } else {
            512
        };
        Ok(())
    }

    // ── I/O queue helpers ─────────────────────────────────────────────────

    /// Submit an I/O command and poll for completion.
    unsafe fn io_submit_and_wait(&mut self, sqe: Sqe) -> Result<(), ()> {
        let tail = self.io_sq_tail as usize;
        core::ptr::write_volatile(&mut IO_SQ.entries[tail] as *mut Sqe, sqe);
        dma_clean(
            &IO_SQ.entries[tail] as *const Sqe,
            core::mem::size_of::<Sqe>(),
        );
        core::arch::asm!("dsb sy");
        self.io_sq_tail = ((tail + 1) % IO_QUEUE_DEPTH) as u16;

        // I/O SQ 1 doorbell: offset = 0x1000 + 2 * 1 * db_stride
        // (Queue 1 SQ doorbell = base + (2*QID) * stride)
        let sq_db = 0x1000 + 2 * self.db_stride;
        self.write32(sq_db, self.io_sq_tail as u32);

        // Poll I/O CQ for completion.
        let head = self.io_cq_head as usize;
        let mut n = 0u32;
        loop {
            dma_inval(
                &IO_CQ.entries[head] as *const Cqe,
                core::mem::size_of::<Cqe>(),
            );
            let cqe = core::ptr::read_volatile(&IO_CQ.entries[head]);
            if cqe.phase() == self.io_cq_phase {
                self.io_cq_head = ((head + 1) % IO_QUEUE_DEPTH) as u16;
                if self.io_cq_head == 0 {
                    self.io_cq_phase = !self.io_cq_phase;
                }
                // I/O CQ 1 doorbell: offset = 0x1000 + (2*QID+1) * stride
                let cq_db = 0x1000 + (2 + 1) * self.db_stride;
                self.write32(cq_db, self.io_cq_head as u32);
                if cqe.status() != 0 {
                    return Err(());
                }
                return Ok(());
            }
            n += 1;
            if n > 5_000_000 {
                return Err(());
            }
            core::hint::spin_loop();
        }
    }

    pub fn state(&self) -> NvmeState {
        self.state
    }

    /// NVMe version string (e.g. "1.4" for VS = 0x0001_0400).
    pub fn version(&self) -> u32 {
        unsafe { self.read32(reg::VS) }
    }

    /// Submit a Read command (NVM opcode 0x02) for one logical block.
    ///
    /// Builds an NVM Read SQE, submits it to I/O SQ 1, and polls CQ 1
    /// for the completion entry.
    pub fn read_lba(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), ()> {
        if self.state != NvmeState::Ready {
            return Err(());
        }
        if buf.len() < self.lba_size as usize {
            return Err(());
        }
        if self.ns_lba_count > 0 && lba >= self.ns_lba_count {
            return Err(());
        }
        unsafe {
            let buf_phys = buf.as_ptr() as u64;
            // NVMe PRP1 is 64-bit, so no u32 cap — but the controller DMAs
            // straight into DRAM, so the BL31 carve-out floor still applies
            // (board 2026-10-09). A violation is a caller bug: panic.
            assert!(
                buf_phys >= crate::kernel::memory::DMA_FLOOR_PA,
                "nvme: read PRP1 PA {buf_phys:#x} below the DMA floor: would corrupt the BL31 carve-out"
            );
            let cid = IO_CID.fetch_add(1, Ordering::Relaxed);
            let sqe = Sqe {
                cdw0: 0x02 | ((cid as u32) << 16), // NVM Read
                nsid: 1,
                cdw2: 0,
                cdw3: 0,
                mptr_lo: 0,
                mptr_hi: 0,
                prp1_lo: buf_phys as u32,
                prp1_hi: (buf_phys >> 32) as u32,
                prp2_lo: 0,
                prp2_hi: 0,
                cdw10: lba as u32,         // Starting LBA low
                cdw11: (lba >> 32) as u32, // Starting LBA high
                cdw12: 0,                  // NLB = 0 → 1 block
                cdw13: 0,
                cdw14: 0,
                cdw15: 0,
            };
            self.io_submit_and_wait(sqe)
        }
    }

    /// Submit a Write command (NVM opcode 0x01) for one logical block.
    pub fn write_lba(&mut self, lba: u64, buf: &[u8]) -> Result<(), ()> {
        if self.state != NvmeState::Ready {
            return Err(());
        }
        if buf.len() < self.lba_size as usize {
            return Err(());
        }
        if self.ns_lba_count > 0 && lba >= self.ns_lba_count {
            return Err(());
        }
        unsafe {
            let buf_phys = buf.as_ptr() as u64;
            // NVMe PRP1 is 64-bit, so no u32 cap — but the controller DMAs
            // straight into DRAM, so the BL31 carve-out floor still applies
            // (board 2026-10-09). A violation is a caller bug: panic.
            assert!(
                buf_phys >= crate::kernel::memory::DMA_FLOOR_PA,
                "nvme: write PRP1 PA {buf_phys:#x} below the DMA floor: would corrupt the BL31 carve-out"
            );
            let cid = IO_CID.fetch_add(1, Ordering::Relaxed);
            let sqe = Sqe {
                cdw0: 0x01 | ((cid as u32) << 16), // NVM Write
                nsid: 1,
                cdw2: 0,
                cdw3: 0,
                mptr_lo: 0,
                mptr_hi: 0,
                prp1_lo: buf_phys as u32,
                prp1_hi: (buf_phys >> 32) as u32,
                prp2_lo: 0,
                prp2_hi: 0,
                cdw10: lba as u32,
                cdw11: (lba >> 32) as u32,
                cdw12: 0, // NLB = 0 → 1 block
                cdw13: 0,
                cdw14: 0,
                cdw15: 0,
            };
            self.io_submit_and_wait(sqe)
        }
    }
}

/// Construct the default handle with the stub BAR (replaced after PCI enum).
#[cfg(feature = "blk-nvme-m2")]
pub fn default_device() -> NvmeDevice {
    NvmeDevice::new(memory::M2_NVME_BAR_STUB)
}
