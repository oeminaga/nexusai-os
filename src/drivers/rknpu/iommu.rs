//! Rockchip IOMMU register sequences for the RK3588 NPU (Task 3 of the
//! IOMMU-isolation plan, spec `docs/superpowers/specs/2026-11-01-iommu-isolation-design.md`).
//!
//! All register access goes through the [`Bank`] trait so the ordering and
//! the bounded-poll behaviour are unit-tested on the host with a fake bank;
//! only [`MmioBank`] (aarch64 bare-metal) touches real MMIO.
//!
//! Register map (offsets from the bank base; RK3588 TRM "IOMMU" chapter,
//! cross-checked against the mainline `drivers/iommu/rockchip-iommu.c`
//! `RK_MMU_*` definitions - register facts only, no code copied):
//! DTE_ADDR 0x00, STATUS 0x04, COMMAND 0x08, PAGE_FAULT_ADDR 0x0C,
//! ZAP_ONE_LINE 0x10, INT_RAWSTAT 0x14, INT_CLEAR 0x18, INT_MASK 0x1C,
//! INT_STATUS 0x20, AUTO_GATING 0x24.
//!
//! Sequence follows mainline's `rk_iommu_enable`: stall -> (per bank) DTE
//! address, zap TLB, unmask fault IRQs, enable paging -> un-stall.

pub const REG_DTE_ADDR: usize = 0x00;
pub const REG_STATUS: usize = 0x04;
pub const REG_COMMAND: usize = 0x08;
pub const REG_PAGE_FAULT_ADDR: usize = 0x0C;
pub const REG_ZAP_ONE_LINE: usize = 0x10;
pub const REG_INT_RAWSTAT: usize = 0x14;
pub const REG_INT_CLEAR: usize = 0x18;
pub const REG_INT_MASK: usize = 0x1C;
pub const REG_INT_STATUS: usize = 0x20;
pub const REG_AUTO_GATING: usize = 0x24;

pub const CMD_ENABLE_PAGING: u32 = 0;
pub const CMD_DISABLE_PAGING: u32 = 1;
pub const CMD_ENABLE_STALL: u32 = 2;
pub const CMD_DISABLE_STALL: u32 = 3;
pub const CMD_ZAP_CACHE: u32 = 4;
pub const CMD_PAGE_FAULT_DONE: u32 = 5;
pub const CMD_FORCE_RESET: u32 = 6;

pub const STATUS_PAGING: u32 = 1 << 0;
pub const STATUS_PAGE_FAULT: u32 = 1 << 1;
pub const STATUS_STALL_ACTIVE: u32 = 1 << 2;
pub const STATUS_FAULT_IS_WRITE: u32 = 1 << 5;

/// AUTO_GATING bit31 = mainline `DISABLE_FETCH_DTE_TIME_LIMIT`: without it the
/// walker gives up fetching a directory entry after a short time limit and
/// raises spurious faults under NPU DMA load. Set read-modify-write so the
/// clock-gating bits the reset default carries are preserved.
pub const AUTO_GATING_DISABLE_FETCH_LIMIT: u32 = 1 << 31;

/// INT_STATUS bits: 0 = page fault, 1 = bus error (mainline RK_MMU_IRQ_*).
pub const INT_PAGE_FAULT: u32 = 1 << 0;
pub const INT_BUS_ERROR: u32 = 1 << 1;

/// INT_MASK value: page-fault (bit0) + bus-error (bit1) interrupts.
pub const INT_MASK_ALL: u32 = 0x3;

/// Mainline polls every 100 us for at most 1000 us.
pub const POLL_PERIOD_US: u32 = 100;
pub const POLL_TIMEOUT_US: u32 = 1000;

/// Pattern used by [`probe`]: mainline's `DTE_ADDR_DUMMY` (0xCAFEBABE) as it
/// actually writes it, i.e. passed through `pt_address()` first, which clears
/// the low 12 bits (`rk_iommu_force_reset`).  The register does not hold the
/// low flag bits, so a raw 0xCAFEBABE read-back would never match on silicon
/// and every probe would fail (found in the Task 4 review pass 2026-11-01).
pub const PROBE_PATTERN: u32 = 0xCAFE_B000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnableError {
    /// Paging never reported active within the bounded poll.
    Timeout,
    /// DTE_ADDR is a 32-bit register; the directory must sit below 4 GiB.
    AddrTooHigh,
    /// Empty bank list: nothing would be translated, so isolation must not
    /// be reported as enabled.
    NoBanks,
    /// Enable failed AND a bank still reported paging after the rollback;
    /// the caller must alert (the NPU may be translating with a dead table).
    StuckPaging,
    /// The directory base must be 4 KiB aligned.
    Unaligned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaultInfo {
    /// Faulting IOVA; 0 when only `bus_error` was raised (meaningless then).
    pub iova: u32,
    /// Fault was a write; false when only `bus_error` was raised.
    pub write: bool,
    /// INT_STATUS bit1 (bus error) was set.
    pub bus_error: bool,
    /// `INT_STATUS` bit0 (page fault) was set.  Explicit because a page fault
    /// at IOVA 0 is indistinguishable from "no page fault" by `iova` alone
    /// and the audit row must say which one happened (Task 4).
    pub page_fault: bool,
}

/// One IOMMU register bank (a core has two on RK3588).
pub trait Bank {
    fn read(&self, off: usize) -> u32;
    fn write(&mut self, off: usize, v: u32);
    fn delay_us(&mut self, us: u32);
}

/// Poll `STATUS & mask == want` for at most [`POLL_TIMEOUT_US`]; bounded so
/// a wedged bank can never hang the boot path.
fn poll_status<B: Bank>(b: &mut B, mask: u32, want: u32) -> bool {
    let mut waited = 0;
    loop {
        if b.read(REG_STATUS) & mask == want {
            return true;
        }
        if waited >= POLL_TIMEOUT_US {
            return false;
        }
        b.delay_us(POLL_PERIOD_US);
        waited += POLL_PERIOD_US;
    }
}

/// Stall the bank. Mainline `rk_iommu_enable_stall`: the stall only takes
/// effect when paging is already enabled, so a non-paging bank is skipped -
/// STALL_ACTIVE never asserts there and nothing can be in flight through a
/// translation that is off.  Polling it anyway burned the full timeout per
/// bank on every re-arm (board 2026-11-01: 1 ms per bank per job, 531 vs 127
/// ms/token).  On a paging bank we poll bounded and ignore a timeout.
fn stall<B: Bank>(b: &mut B) {
    if b.read(REG_STATUS) & STATUS_PAGING == 0 {
        return;
    }
    b.write(REG_COMMAND, CMD_ENABLE_STALL);
    let _ = poll_status(b, STATUS_STALL_ACTIVE, STATUS_STALL_ACTIVE);
}

fn unstall<B: Bank>(b: &mut B) {
    b.write(REG_COMMAND, CMD_DISABLE_STALL);
}

/// Write then read back a pattern in DTE_ADDR, restoring the old value.
/// `false` means the bank is not alive (unpowered, wrong address, or the
/// register is not writable) and must not be enabled.
pub fn probe<B: Bank>(b: &mut B) -> bool {
    let old = b.read(REG_DTE_ADDR);
    b.write(REG_DTE_ADDR, PROBE_PATTERN);
    let ok = b.read(REG_DTE_ADDR) == PROBE_PATTERN;
    b.write(REG_DTE_ADDR, old);
    ok
}

/// Enable translation on every bank with the directory at `dte`.
/// Mainline two-phase order: stall all, configure ALL banks (DTE, zap, IRQ
/// mask, auto-gating), then enable paging on all (each polled), un-stall.
/// On failure the same sequence as [`disable`] runs, and its result is
/// verified: a bank still paging yields `StuckPaging`, else `Timeout`.
pub fn enable<B: Bank>(banks: &mut [B], dte: u64) -> Result<(), EnableError> {
    if banks.is_empty() {
        return Err(EnableError::NoBanks);
    }
    // Checked before any register write (DTE_ADDR is 32-bit; mainline always
    // allocates the directory below 4 GiB).
    if dte >> 32 != 0 {
        return Err(EnableError::AddrTooHigh);
    }
    if dte & 0xFFF != 0 {
        return Err(EnableError::Unaligned);
    }
    #[allow(clippy::cast_possible_truncation)]
    let dte32 = dte as u32;

    for b in banks.iter_mut() {
        stall(b);
    }
    for b in banks.iter_mut() {
        b.write(REG_DTE_ADDR, dte32);
        b.write(REG_COMMAND, CMD_ZAP_CACHE);
        b.write(REG_INT_MASK, INT_MASK_ALL);
        let g = b.read(REG_AUTO_GATING);
        b.write(REG_AUTO_GATING, g | AUTO_GATING_DISABLE_FETCH_LIMIT);
    }
    let mut ok = true;
    for b in banks.iter_mut() {
        b.write(REG_COMMAND, CMD_ENABLE_PAGING);
        if !poll_status(b, STATUS_PAGING, STATUS_PAGING) {
            ok = false;
            break;
        }
    }
    if ok {
        for b in banks.iter_mut() {
            unstall(b);
        }
        return Ok(());
    }
    if disable_checked(banks) {
        Err(EnableError::Timeout)
    } else {
        Err(EnableError::StuckPaging)
    }
}

/// Turn translation off and clear the directory pointer on every bank.
pub fn disable<B: Bank>(banks: &mut [B]) {
    let _ = disable_checked(banks);
}

/// [`disable`] that reports whether every bank confirmed paging off.
fn disable_checked<B: Bank>(banks: &mut [B]) -> bool {
    let mut off = true;
    for b in banks.iter_mut() {
        stall(b);
    }
    for b in banks.iter_mut() {
        b.write(REG_COMMAND, CMD_DISABLE_PAGING);
        off &= poll_status(b, STATUS_PAGING, 0);
        b.write(REG_INT_MASK, 0);
        b.write(REG_DTE_ADDR, 0);
    }
    for b in banks.iter_mut() {
        unstall(b);
    }
    off
}

/// State-loss check: `true` only if there is at least one bank and EVERY
/// bank still reports paging on with `DTE_ADDR` pointing at `dte` (low 12
/// bits ignored — the register holds a page address).  Core 0 has two banks;
/// a bank that lost its state (reset, power blip) would otherwise translate
/// nothing while the other keeps the core looking isolated.
pub fn banks_intact<B: Bank>(banks: &[B], dte: u64) -> bool {
    !banks.is_empty()
        && banks.iter().all(|b| {
            b.read(REG_STATUS) & STATUS_PAGING != 0
                && u64::from(b.read(REG_DTE_ADDR) & 0xFFFF_F000) == dte
        })
}

/// Invalidate the TLB line of every 4 KiB page in `[iova, iova + len)`
/// (mainline `rk_iommu_zap_lines`).  Run on live banks after an unmap so a
/// freed buffer cannot still be reached through a cached PTE, and on the
/// first/last page after a map so a cached invalid entry cannot fault a
/// fresh mapping.  `len == 0` writes nothing.
pub fn zap_lines<B: Bank>(b: &mut B, iova: u32, len: usize) {
    let pages = len.div_ceil(4096);
    for i in 0..pages {
        #[allow(clippy::cast_possible_truncation)]
        b.write(REG_ZAP_ONE_LINE, iova.wrapping_add((i as u32) << 12));
    }
}

/// Re-point live banks at another directory without leaving paging: stall
/// all, write `DTE_ADDR` + `ZAP_CACHE` on each, un-stall.  Used to quarantine an
/// NPU after an IOMMU fault (an empty directory = every DMA faults) while
/// keeping translation ON — turning paging off would hand the faulting
/// master all of DRAM, the opposite of containment.  `INT_MASK` is left as the
/// caller set it (masked after the first fault: no IRQ storm).  Same address
/// constraints as [`enable`], checked before any register write.
pub fn switch_dte<B: Bank>(banks: &mut [B], dte: u64) -> Result<(), EnableError> {
    if banks.is_empty() {
        return Err(EnableError::NoBanks);
    }
    if dte >> 32 != 0 {
        return Err(EnableError::AddrTooHigh);
    }
    if dte & 0xFFF != 0 {
        return Err(EnableError::Unaligned);
    }
    #[allow(clippy::cast_possible_truncation)]
    let dte32 = dte as u32;
    for b in banks.iter_mut() {
        stall(b);
    }
    for b in banks.iter_mut() {
        b.write(REG_DTE_ADDR, dte32);
        b.write(REG_COMMAND, CMD_ZAP_CACHE);
    }
    for b in banks.iter_mut() {
        unstall(b);
    }
    Ok(())
}

/// Decode and acknowledge a pending interrupt. `None` when INT_STATUS is
/// clear. Page-fault bookkeeping (PAGE_FAULT_ADDR, STATUS bit5, ZAP_CACHE,
/// PAGE_FAULT_DONE) runs only when INT_STATUS bit0 is set; a bus error alone
/// just reports `bus_error` and is cleared via INT_CLEAR (writing
/// PAGE_FAULT_DONE with no fault pending would be wrong).
///
/// The consumer MUST stop/reset the NPU job after a fault: the stalled
/// master retries against the still-blocked tables and would re-fire the IRQ.
pub fn take_fault<B: Bank>(b: &mut B) -> Option<FaultInfo> {
    // Only the two documented causes count (final review 2026-11-01): an
    // unknown/reserved bit must not be reported as a fault with no kind and
    // quarantine the NPU.
    let int = b.read(REG_INT_STATUS) & (INT_PAGE_FAULT | INT_BUS_ERROR);
    if int == 0 {
        return None;
    }
    let mut info = FaultInfo {
        iova: 0,
        write: false,
        bus_error: int & INT_BUS_ERROR != 0,
        page_fault: int & INT_PAGE_FAULT != 0,
    };
    if int & INT_PAGE_FAULT != 0 {
        info.iova = b.read(REG_PAGE_FAULT_ADDR);
        info.write = b.read(REG_STATUS) & STATUS_FAULT_IS_WRITE != 0;
        b.write(REG_COMMAND, CMD_ZAP_CACHE);
        b.write(REG_COMMAND, CMD_PAGE_FAULT_DONE);
    }
    b.write(REG_INT_CLEAR, int & (INT_PAGE_FAULT | INT_BUS_ERROR));
    Some(info)
}

/// Volatile MMIO bank, real hardware only.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub struct MmioBank(pub usize);

#[cfg(all(target_arch = "aarch64", target_os = "none"))]
impl Bank for MmioBank {
    fn read(&self, off: usize) -> u32 {
        // SAFETY: self.0 is an NPU IOMMU bank base (caps table); offsets are
        // the 4-byte-aligned RK_MMU registers above.
        unsafe { core::ptr::read_volatile((self.0 + off) as *const u32) }
    }
    fn write(&mut self, off: usize, v: u32) {
        // SAFETY: as in `read`; device memory, volatile store.
        unsafe { core::ptr::write_volatile((self.0 + off) as *mut u32, v) }
    }
    fn delay_us(&mut self, us: u32) {
        let (freq, start): (u64, u64);
        // SAFETY: read-only generic-timer system registers. `isb` first so
        // the counter read is not speculated ahead of preceding MMIO.
        unsafe {
            core::arch::asm!("mrs {}, cntfrq_el0", out(reg) freq);
            core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) start);
        }
        let ticks = freq * u64::from(us) / 1_000_000;
        loop {
            let now: u64;
            // SAFETY: as above.
            unsafe { core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) now) };
            if now.wrapping_sub(start) >= ticks {
                break;
            }
            core::hint::spin_loop();
        }
    }
}
