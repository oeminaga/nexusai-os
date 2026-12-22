//! Pure Rockchip IOMMU page-table domain core (no MMIO, no device memory).
//!
//! Host-testable (`core` only, no kernel-internal imports) so the host test
//! crate can `#[path]`-mount the REAL table logic.  The driver layer owns the
//! registers (`DTE_ADDR`, `ZAP_CACHE`, paging enable) and supplies table pages
//! through [`PageAlloc`]; this module only builds and walks the two-level
//! tables that the RK3588 NPU IOMMU hardware walks, and decides what a DMA
//! master may reach.  Isolation rationale: IEC 81001-5-1 / HIPAA §164.312(a)
//! -- a mis-programmed NPU descriptor must fault in the IOMMU instead of
//! scribbling over kernel or PHI memory.  Formats follow the description in
//! mainline `drivers/iommu/rockchip-iommu.c` (implemented from the format,
//! not copied):
//!
//! * Directory table (DT) and page table (PT): 1024 x u32 each, 4 KiB pages.
//!   DT index = `iova >> 22`, PT index = `(iova >> 12) & 0x3ff`.
//! * V1 (RK3288-class `rockchip,iommu`): 32-bit table/page addresses in bits
//!   31:12.  DTE bit0 = valid.  PTE bit0 = valid, bit1 = read, bit2 = write.
//! * V2 (RK3568/RK3588 `rockchip,rk3568-iommu`): 40-bit addresses.  Bits 31:12
//!   stay put, PA bits 35:32 move to entry bits 11:8 and PA bits 39:36 to
//!   bits 7:4 (so the low 4 flag bits and 12-bit page offset stay free).  PTE
//!   bit3 is the security bit; we never set it (the NPU masters are
//!   non-secure).
//!
//! Every mutation is all-or-nothing: `map` pre-checks the whole range before
//! writing, and rolls back newly allocated PT pages and written PTEs on an
//! allocation failure, so a failed call leaves the tables bit-identical.

/// Table entry format of the target IOMMU generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    V1,
    V2,
}

pub const PROT_READ: u8 = 1;
pub const PROT_WRITE: u8 = 2;

const PAGE: u64 = 4096;
const ENTRIES: usize = 1024;
const VALID: u32 = 1;
const PTE_READ: u32 = 1 << 1;
const PTE_WRITE: u32 = 1 << 2;

/// Source of 4 KiB table pages.  `alloc_page` MUST return a zeroed page (a
/// stale valid bit in a fresh PT would be an unintended mapping).
pub trait PageAlloc {
    fn alloc_page(&mut self) -> Option<u64>;
    fn free_page(&mut self, pa: u64);
    fn write_u32(&mut self, pa: u64, idx: usize, v: u32);
    fn read_u32(&self, pa: u64, idx: usize) -> u32;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IommuError {
    /// IOVA/PA/length not 4 KiB aligned, or PA beyond the format's range.
    Unaligned,
    ZeroLen,
    /// Some page of the range is already mapped.
    Overlap,
    /// Translation/unmap hit an invalid entry (also used by `translate` for a
    /// write to a read-only page: the hardware faults identically).
    NotMapped,
    OutOfWindow,
    NoMemory,
    /// Domain quarantined by `block()`; nothing else maps to this variant.
    Blocked,
    /// `prot` is 0 or carries unknown bits.
    BadProt,
    /// PA (or PA + len) is beyond the format's addressable range.
    PaRange,
    /// `Domain::new` window is inverted or not 4 KiB aligned.
    BadWindow,
}

/// One device address space: a DT plus lazily allocated PTs.
pub struct Domain {
    fmt: Format,
    /// Allowed IOVA window `[start, end)`; everything outside faults.
    window: (u32, u32),
    dt: u64,
    mapped: usize,
    blocked: bool,
}

fn addr_ok(fmt: Format, pa: u64) -> bool {
    pa & (PAGE - 1) == 0
        && match fmt {
            Format::V1 => pa < (1u64 << 32),
            Format::V2 => pa < (1u64 << 40),
        }
}

/// Place a page-aligned physical address into entry bits (flags excluded).
fn enc_addr(fmt: Format, pa: u64) -> u32 {
    let low = (pa & 0xffff_f000) as u32;
    match fmt {
        Format::V1 => low,
        Format::V2 => low | (((pa >> 32) & 0xf) as u32) << 8 | (((pa >> 36) & 0xf) as u32) << 4,
    }
}

fn dec_addr(fmt: Format, e: u32) -> u64 {
    let low = u64::from(e & 0xffff_f000);
    match fmt {
        Format::V1 => low,
        Format::V2 => low | (u64::from((e >> 8) & 0xf) << 32) | (u64::from((e >> 4) & 0xf) << 36),
    }
}

/// Encode a PTE for `pa` with `prot` (public so the driver self-test and the
/// host tests can pin the on-wire values).
#[must_use]
pub fn encode_pte(fmt: Format, pa: u64, prot: u8) -> u32 {
    let mut f = VALID;
    if prot & PROT_READ != 0 {
        f |= PTE_READ;
    }
    if prot & PROT_WRITE != 0 {
        f |= PTE_WRITE;
    }
    enc_addr(fmt, pa) | f
}

fn dt_idx(iova: u32) -> usize {
    (iova >> 22) as usize
}
fn pt_idx(iova: u32) -> usize {
    ((iova >> 12) & 0x3ff) as usize
}

impl Domain {
    /// Allocate the (empty) DT.  `window` is `[start, end)` in IOVA space;
    /// `end` is exclusive, so the last page `0xFFFF_F000` can never be inside a
    /// window and is unreachable by design.
    pub fn new<A: PageAlloc>(
        fmt: Format,
        window: (u32, u32),
        a: &mut A,
    ) -> Result<Domain, IommuError> {
        if window.0 >= window.1 || window.0 & 0xfff != 0 || window.1 & 0xfff != 0 {
            return Err(IommuError::BadWindow);
        }
        let dt = a.alloc_page().ok_or(IommuError::NoMemory)?;
        if !addr_ok(fmt, dt) {
            a.free_page(dt);
            return Err(IommuError::PaRange);
        }
        Ok(Domain {
            fmt,
            window,
            dt,
            mapped: 0,
            blocked: false,
        })
    }

    /// Physical address to program into the IOMMU's `DTE_ADDR` register.
    #[must_use]
    pub fn dte_base(&self) -> u64 {
        self.dt
    }

    #[must_use]
    pub fn is_blocked(&self) -> bool {
        self.blocked
    }

    #[must_use]
    pub fn mapped_bytes(&self) -> usize {
        self.mapped
    }

    /// Deny all further map/unmap/translate (fault containment: after an
    /// IOMMU fault the NPU domain is quarantined until reboot).
    pub fn block(&mut self) {
        self.blocked = true;
    }

    fn check_range(&self, iova: u32, len: usize) -> Result<u32, IommuError> {
        if self.blocked {
            return Err(IommuError::Blocked);
        }
        if len == 0 {
            return Err(IommuError::ZeroLen);
        }
        if u64::from(iova) & (PAGE - 1) != 0 || (len as u64) & (PAGE - 1) != 0 {
            return Err(IommuError::Unaligned);
        }
        // Cap len before any addition: a huge len used to wrap `iova + len`
        // back inside the window and truncate the page count (review
        // 2026-11-01).  The IOVA space is 32-bit, so nothing larger can fit.
        if len as u64 > u64::from(u32::MAX) {
            return Err(IommuError::OutOfWindow);
        }
        let end = u64::from(iova)
            .checked_add(len as u64)
            .ok_or(IommuError::OutOfWindow)?;
        if iova < self.window.0 || end > u64::from(self.window.1) {
            return Err(IommuError::OutOfWindow);
        }
        Ok((len as u64 / PAGE) as u32)
    }

    /// Raw `(DTE, PTE)` the tables hold for `iova` (PTE 0 when the DTE is
    /// invalid), read even on a blocked domain.  Diagnostic (2026-12-17, the
    /// Orange Pi 5 Plus NPU fault report): a VALID software entry at a page
    /// the hardware faulted on means the walker used something other than
    /// these tables (a stale cached entry or a corrupted table page), an
    /// invalid one means the address really was never mapped.
    #[must_use]
    pub fn entries<A: PageAlloc>(&self, a: &A, iova: u32) -> (u32, u32) {
        let dte = a.read_u32(self.dt, dt_idx(iova));
        (dte, self.pte(a, iova))
    }

    /// Current PTE for `iova` (0 if its PT is absent).
    fn pte<A: PageAlloc>(&self, a: &A, iova: u32) -> u32 {
        let dte = a.read_u32(self.dt, dt_idx(iova));
        if dte & VALID == 0 {
            return 0;
        }
        a.read_u32(dec_addr(self.fmt, dte), pt_idx(iova))
    }

    /// Map `[iova, iova+len)` to `[pa, pa+len)`.  All-or-nothing.
    pub fn map<A: PageAlloc>(
        &mut self,
        a: &mut A,
        iova: u32,
        pa: u64,
        len: usize,
        prot: u8,
    ) -> Result<(), IommuError> {
        let pages = self.check_range(iova, len)?;
        if prot == 0 || prot & !(PROT_READ | PROT_WRITE) != 0 {
            return Err(IommuError::BadProt);
        }
        if pa & (PAGE - 1) != 0 {
            return Err(IommuError::Unaligned);
        }
        match pa.checked_add(len as u64) {
            Some(end) if end <= self.pa_limit() => {}
            _ => return Err(IommuError::PaRange),
        }
        // Pass 1: read-only overlap check so a rejected call writes nothing.
        for i in 0..pages {
            if self.pte(a, iova + i * 0x1000) & VALID != 0 {
                return Err(IommuError::Overlap);
            }
        }
        // Pass 2: write, tracking new PTs and written PTEs for rollback.
        for i in 0..pages {
            let va = iova + i * 0x1000;
            let di = dt_idx(va);
            let mut dte = a.read_u32(self.dt, di);
            if dte & VALID == 0 {
                let pt = match a.alloc_page() {
                    Some(p) if addr_ok(self.fmt, p) => p,
                    other => {
                        // A page the hardware cannot address must go back to
                        // the allocator, not leak (review 2026-11-01).
                        if let Some(p) = other {
                            a.free_page(p);
                        }
                        self.rollback(a, iova, i);
                        return Err(IommuError::NoMemory);
                    }
                };
                dte = enc_addr(self.fmt, pt) | VALID;
                a.write_u32(self.dt, di, dte);
            }
            let pt = dec_addr(self.fmt, dte);
            a.write_u32(
                pt,
                pt_idx(va),
                encode_pte(self.fmt, pa + u64::from(i) * PAGE, prot),
            );
        }
        self.mapped += len;
        Ok(())
    }

    fn pa_limit(&self) -> u64 {
        match self.fmt {
            Format::V1 => 1 << 32,
            Format::V2 => 1 << 40,
        }
    }

    /// Undo the first `done` pages of a failed map.  Page-table pages this
    /// call created stay allocated with their DTE valid (all entries zero):
    /// see `unmap` for why a valid DTE is never taken back before `destroy`.
    fn rollback<A: PageAlloc>(&self, a: &mut A, iova: u32, done: u32) {
        for i in 0..done {
            let va = iova + i * 0x1000;
            let dte = a.read_u32(self.dt, dt_idx(va));
            if dte & VALID != 0 {
                a.write_u32(dec_addr(self.fmt, dte), pt_idx(va), 0);
            }
        }
    }

    /// Unmap `[iova, iova+len)`; every page must be mapped.  Returns `len`.
    ///
    /// Page-table pages are NOT returned when they empty (2026-12-17): a DTE
    /// that was ever valid stays valid, pointing at the same PT, until
    /// `destroy` - mainline rockchip-iommu behaviour (`rk_iommu_unmap` never
    /// frees a PT; only domain teardown does).  Freeing them let a 4 MiB
    /// region go DTE valid -> invalid -> valid on ANOTHER page while an
    /// IOMMU could still hold the old directory entry: the caller zaps only
    /// TLB lines (`ZAP_ONE_LINE`) of the pages it touches, on banks live at
    /// that moment, and a bank re-armed later or a cached DTE line pointing
    /// at the returned (and by then reused) frame would walk garbage.
    /// Orange Pi 5 Plus 2026-12-17: two NPU cores read-faulted at mapped-
    /// looking pages of ONE 4 MiB region (DTE 0x20) right after ~17 MB of
    /// self-check buffers were unmapped and remapped there - this is one of
    /// the candidate causes, removed here rather than proven.  Cost: at most
    /// one 4 KiB PT per 4 MiB of IOVA ever used (<= 4 MiB for the whole
    /// 32-bit space), freed by `destroy`.
    pub fn unmap<A: PageAlloc>(
        &mut self,
        a: &mut A,
        iova: u32,
        len: usize,
    ) -> Result<usize, IommuError> {
        let pages = self.check_range(iova, len)?;
        for i in 0..pages {
            if self.pte(a, iova + i * 0x1000) & VALID == 0 {
                return Err(IommuError::NotMapped);
            }
        }
        for i in 0..pages {
            let va = iova + i * 0x1000;
            let dte = a.read_u32(self.dt, dt_idx(va));
            a.write_u32(dec_addr(self.fmt, dte), pt_idx(va), 0);
        }
        self.mapped -= len;
        Ok(len)
    }

    /// Tear the domain down: free every PT the DT references, then the DT.
    /// Consumes the domain so a stale `dte_base` cannot be reprogrammed.
    /// Works on a blocked domain too (quarantine must not leak table pages).
    /// The caller must have taken every bank off this DT first (paging
    /// disabled or `DTE_ADDR` switched): the hardware may still be walking it.
    pub fn destroy<A: PageAlloc>(self, a: &mut A) {
        for di in 0..ENTRIES {
            let dte = a.read_u32(self.dt, di);
            if dte & VALID != 0 {
                a.write_u32(self.dt, di, 0);
                a.free_page(dec_addr(self.fmt, dte));
            }
        }
        a.free_page(self.dt);
    }

    /// Software walk mirroring what the hardware does: the physical address
    /// `iova` resolves to, or the fault the device would take.
    pub fn translate<A: PageAlloc>(
        &self,
        a: &A,
        iova: u32,
        write: bool,
    ) -> Result<u64, IommuError> {
        if self.blocked {
            return Err(IommuError::Blocked);
        }
        if iova < self.window.0 || iova >= self.window.1 {
            return Err(IommuError::OutOfWindow);
        }
        let pte = self.pte(a, iova);
        if pte & VALID == 0 || pte & PTE_READ == 0 && pte & PTE_WRITE == 0 {
            return Err(IommuError::NotMapped);
        }
        if write && pte & PTE_WRITE == 0 || !write && pte & PTE_READ == 0 {
            return Err(IommuError::NotMapped);
        }
        Ok(dec_addr(self.fmt, pte) | u64::from(iova & 0xfff))
    }
}

/// Fixed-granule IOVA aperture allocator (2026-11-09): a bitmap over
/// `WORDS * 64` granules of `granule` bytes starting at `base`.  The RKNPU
/// isolation layer uses it for high-DRAM staging maps, whose IOVAs must
/// come from an aperture no identity-mapped buffer can collide with.
/// First-fit (lowest free run), deterministic, O(slots) — slot counts are
/// hundreds by construction.  `core`-only so the host tests pin it.
pub struct IovaPool<const WORDS: usize> {
    base: u32,
    granule: u32,
    used: [u64; WORDS],
}

impl<const WORDS: usize> IovaPool<WORDS> {
    pub const fn new(base: u32, granule: u32) -> Self {
        Self {
            base,
            granule,
            used: [0; WORDS],
        }
    }

    pub const fn slots(&self) -> usize {
        WORDS * 64
    }

    pub fn used_slots(&self) -> usize {
        self.used.iter().map(|w| w.count_ones() as usize).sum()
    }

    /// Granules needed to cover `len` bytes (0 for an empty range).
    fn granules_for(&self, len: usize) -> usize {
        let g = self.granule as usize;
        if g == 0 {
            return usize::MAX;
        }
        len / g + usize::from(!len.is_multiple_of(g))
    }

    /// Allocate the lowest free run covering `len` bytes; returns its IOVA.
    pub fn alloc(&mut self, len: usize) -> Option<u32> {
        let need = self.granules_for(len);
        if need == 0 || need > self.slots() {
            return None;
        }
        let mut start = 0usize;
        while start + need <= self.slots() {
            let mut free = true;
            for i in start..start + need {
                if self.used[i / 64] >> (i % 64) & 1 != 0 {
                    free = false;
                    break;
                }
            }
            if free {
                for i in start..start + need {
                    self.used[i / 64] |= 1 << (i % 64);
                }
                let iova = u64::from(self.base) + (start as u64) * u64::from(self.granule);
                return u32::try_from(iova).ok();
            }
            start += 1;
        }
        None
    }

    /// Free the run at `iova` covering `len` bytes.  Out-of-range or
    /// misaligned `iova` is ignored (double-free would silently clear a
    /// LIVE slot — callers must pass the exact pair `alloc` produced).
    pub fn free(&mut self, iova: u32, len: usize) {
        if self.granule == 0 {
            return;
        }
        let need = self.granules_for(len);
        if need == 0 || need > self.slots() || iova < self.base {
            return;
        }
        let rel = (iova - self.base) as usize;
        let g = self.granule as usize;
        if !rel.is_multiple_of(g) {
            return;
        }
        let start = rel / g;
        if start + need > self.slots() {
            return;
        }
        for i in start..start + need {
            self.used[i / 64] &= !(1 << (i % 64));
        }
    }
}
