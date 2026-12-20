// Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
unsafe extern "C" {
    static mut __bss_start: u8;
    static mut __bss_end: u8;
}

pub fn zero_bss() {
    // Safety: pointer is non-null and valid for the type; bounds checked before use.
    unsafe {
        let start = core::ptr::addr_of_mut!(__bss_start) as usize;
        let end = core::ptr::addr_of_mut!(__bss_end) as usize;
        let len = end.saturating_sub(start);
        // Use fast STP-based zeroing (16 bytes/store, 128 bytes/iteration)
        // instead of byte-by-byte.  This is ~16× faster for the typical
        // multi-KB BSS section.  DC ZVA acceleration kicks in after
        // cpufeatures::init() has probed DCZID_EL0 and is used in later
        // paths; at this stage it is safe to use STP since FP/SIMD may not
        // be enabled yet but xzr is always available.
        crate::kernel::cpufeatures::fast_zero_stp_pub(start, len);
    }
}

pub fn counter_frequency_hz() -> u64 {
    let value: u64;
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        core::arch::asm!("mrs {0}, cntfrq_el0", out(reg) value);
    }
    value
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: single-instruction arch primitive (barriers/counters/MSRs); the wrapper must be free at -O2.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn counter_value() -> u64 {
    let value: u64;
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        core::arch::asm!("mrs {0}, cntvct_el0", out(reg) value);
    }
    value
}

/// Logical CPU index (`MPIDR_EL1` Aff0, masked to the 0..=7 range the
/// per-CPU accounting arrays are sized for).  Used by the allocator's
/// per-service attribution to pick the current owner slot.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: single-instruction arch primitive (barriers/counters/MSRs); the wrapper must be free at -O2.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn current_cpu_idx() -> usize {
    let mpidr: u64;
    // Safety: MPIDR_EL1 is a read-only system register accessible at EL1.
    unsafe {
        core::arch::asm!("mrs {0}, mpidr_el1", out(reg) mpidr, options(nomem, nostack));
    }
    (mpidr & 0x07) as usize
}

#[allow(dead_code)]
pub fn wait_cycles(cycles: u64) {
    let start = counter_value();
    // Spin on the architected counter rather than WFE. WFE sleeps until an *event*
    // (IRQ/SEV); on a boot without ATF the virtual-timer IRQ that would wake WFE
    // never fires, so WFE blocks forever even while CNTVCT advances — which hung the
    // boot here. A spin both works when the counter advances and, via the iteration
    // cap, can't hang the boot if the counter itself is ever frozen. (QEMU still
    // advances CNTVCT under TCG, so the cycle check exits normally there too.)
    let mut guard: u64 = 200_000_000;
    loop {
        if counter_value().wrapping_sub(start) >= cycles {
            break;
        }
        guard -= 1;
        if guard == 0 {
            break;
        }
        core::hint::spin_loop();
    }
}

pub fn enable_interrupts() {
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        // DSB ensures all pending memory operations complete before interrupts are
        // unmasked, preventing a stale store from racing with a newly delivered IRQ.
        core::arch::asm!("dsb ish", options(nomem, nostack, preserves_flags));
        // Clear both FIQ (bit 0) and IRQ (bit 1) mask bits so that both
        // interrupt types are delivered.  Using #0b0010 (IRQ only) left FIQ
        // permanently masked, breaking any FIQ-based timer or IPI path.
        core::arch::asm!(
            "msr daifclr, #0b0011",
            options(nomem, nostack, preserves_flags)
        );
        core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
    }
}

pub fn disable_interrupts() {
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        // Set both FIQ (bit 0) and IRQ (bit 1) mask bits symmetrically.
        core::arch::asm!(
            "msr daifset, #0b0011",
            options(nomem, nostack, preserves_flags)
        );
    }
}

/// Read the DAIF mask, then mask IRQ + FIQ.  Returns the prior DAIF value so
/// it can be restored later via [`restore_daif`].  Used to build re-entrant
/// IRQ-safe critical sections — nested guards leave the outer mask intact.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: single-instruction arch primitive (barriers/counters/MSRs); the wrapper must be free at -O2.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn save_and_disable_interrupts() -> u64 {
    let prior: u64;
    // Safety: reads DAIF and sets IRQ/FIQ mask; both are EL1-permitted.
    unsafe {
        core::arch::asm!("mrs {0}, daif", out(reg) prior, options(nomem, nostack, preserves_flags));
        core::arch::asm!(
            "msr daifset, #0b0011",
            options(nomem, nostack, preserves_flags)
        );
    }
    prior
}

/// True when IRQs are currently deliverable on this core (DAIF.I clear).
///
/// A WFE park only wakes on an event, an SEV, or an interrupt. Code that
/// parks in WFE expecting "the next timer tick" to wake it is relying on
/// IRQs being unmasked; with DAIF.I set there is no wake source at all and
/// the park is permanent — no deadline above it can ever be evaluated. Call
/// this before choosing a WFE-based wait, so the precondition is CHECKED
/// rather than assumed (2026-09-22: the boot model auto-load ran the NPU
/// warmup in a context the WFE path was never written for, and froze at
/// "staging npu weight caches" with no timeout).
#[inline]
pub fn irqs_unmasked() -> bool {
    let daif: u64;
    // Safety: reads DAIF; EL1-permitted.
    unsafe {
        core::arch::asm!("mrs {0}, daif", out(reg) daif, options(nomem, nostack, preserves_flags));
    }
    // DAIF.I is bit 7.
    daif & (1 << 7) == 0
}

/// Restore the DAIF mask saved by [`save_and_disable_interrupts`].
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: single-instruction arch primitive (barriers/counters/MSRs); the wrapper must be free at -O2.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn restore_daif(prior: u64) {
    // Safety: writes DAIF; EL1-permitted.
    unsafe {
        core::arch::asm!("msr daif, {0}", in(reg) prior, options(nomem, nostack));
    }
}

/// `ISR_EL1.A` (bit 8): an `SError` is pending on this core.
pub fn serror_pending() -> bool {
    let isr: u64;
    // Safety: ISR_EL1 read, EL1-permitted, no side effects.
    unsafe {
        core::arch::asm!("mrs {0}, isr_el1", out(reg) isr, options(nomem, nostack, preserves_flags));
    }
    isr & (1 << 8) != 0
}

/// Set by `drain_pending_serror`, read and cleared by the `SError` vector
/// (`serror_current_el_spx_entry` in boot.S).
#[no_mangle]
pub static SERROR_DRAIN_ARMED: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0);
/// `ESR_EL1` of the last drained `SError`.
#[no_mangle]
pub static SERROR_DRAIN_ESR: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Take a pending, masked `SError` on purpose and return its `ESR_EL1`.
///
/// Board 2026-12-19 (Orange Pi 5 Plus): an `SError` latched during boot stayed
/// masked (the default, see `fault::serror_init`), and the next SMC - the SD
/// clock request to BL31 - ended in "PANIC at PC" inside BL31, which reflects
/// a pending abort to EL1 and panics when it is still pending after 100
/// rounds.  Every SMC caller drains first.  `None` = nothing was pending.
/// The abort is recorded, not fatal: with A masked it was being ignored
/// anyway.  Call with a valid stack (the vector uses 16 bytes of it).
pub fn drain_pending_serror() -> Option<u64> {
    use core::sync::atomic::Ordering;
    if !serror_pending() {
        return None;
    }
    SERROR_DRAIN_ARMED.store(1, Ordering::SeqCst);
    let prior: u64;
    // Safety: DAIF read/write, EL1-permitted; the armed vector returns here.
    unsafe {
        core::arch::asm!("mrs {0}, daif", out(reg) prior, options(nomem, nostack));
        core::arch::asm!("msr daifclr, #0b0100", "isb", "nop", options(nostack));
        core::arch::asm!("msr daif, {0}", in(reg) prior, options(nomem, nostack));
    }
    if SERROR_DRAIN_ARMED.swap(0, Ordering::SeqCst) != 0 {
        return None; // not delivered
    }
    Some(SERROR_DRAIN_ESR.load(Ordering::SeqCst))
}

/// Drain before an SMC and say so on the console (`who` = the caller).
pub fn drain_serror_before_smc(who: &str) {
    if let Some(esr) = drain_pending_serror() {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write(b"nexusai: serror: pending abort taken before ");
        uart.write(who.as_bytes());
        uart.write(b" esr=");
        uart.write_hex_u64(esr);
        uart.write_line(" (recorded, not fatal)");
    }
}

/// Clear PSTATE.A so asynchronous external aborts are TAKEN (vector 0x380 ->
/// `exception_no_recover_entry` -> fatal dump -> `safe_reset`) instead of pended
/// forever (review APPX core-kernel-v02: boot.S masks D/A/I/F at entry and
/// `enable_interrupts` only ever cleared I+F).
pub fn unmask_serror() {
    // Safety: DAIF write, EL1-permitted.
    unsafe {
        core::arch::asm!(
            "msr daifclr, #0b0100",
            options(nomem, nostack, preserves_flags)
        );
        core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
    }
}

/// Invalidate a single virtual address's TLB entry on EL1 (all ASIDs).
///
/// `tlbi vaae1, Xn` takes the VA shifted right by 12 (page number) in bits
/// `[43:0]`.  The DSB ensures completion; the ISB ensures subsequent
/// instructions observe the new translation regime.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: single-instruction arch primitive (barriers/counters/MSRs); the wrapper must be free at -O2.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn tlb_invalidate_page_e1(va: usize) {
    let page = (va as u64) >> 12;
    // Safety: EL1 permits TLB maintenance instructions.
    unsafe {
        core::arch::asm!(
            "dsb ishst",
            "tlbi vaae1is, {0}",
            "dsb ish",
            "isb",
            in(reg) page,
            options(nostack, preserves_flags)
        );
    }
}

/// Full TLB flush (all ASIDs) at EL1, with synchronisation barriers.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: single-instruction arch primitive (barriers/counters/MSRs); the wrapper must be free at -O2.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn tlb_invalidate_all_e1() {
    // Safety: EL1 permits TLB maintenance instructions.
    unsafe {
        core::arch::asm!(
            "dsb ishst",
            "tlbi vmalle1is",
            "dsb ish",
            "isb",
            options(nostack, preserves_flags)
        );
    }
}

pub fn enable_fp_simd() {
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        let mut cpacr_el1: u64;
        core::arch::asm!("mrs {0}, cpacr_el1", out(reg) cpacr_el1, options(nomem, nostack));
        cpacr_el1 |= 0b11 << 20;
        core::arch::asm!("msr cpacr_el1, {0}", in(reg) cpacr_el1, options(nomem, nostack));
        core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
    }
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: single-instruction arch primitive (barriers/counters/MSRs); the wrapper must be free at -O2.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn wait_for_event() {
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        core::arch::asm!("wfe", options(nomem, nostack, preserves_flags));
    }
}

pub fn signal_event() {
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        core::arch::asm!("sev", options(nomem, nostack, preserves_flags));
    }
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: single-instruction arch primitive (barriers/counters/MSRs); the wrapper must be free at -O2.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn wait_for_interrupt() {
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        // ISB to ensure any pending interrupts are visible before WFI
        core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
        core::arch::asm!("wfi", options(nomem, nostack, preserves_flags));
    }
}

pub fn set_virtual_timer_tval(cycles: u32) {
    let cycles64 = u64::from(cycles);
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        core::arch::asm!("msr cntv_tval_el0, {0}", in(reg) cycles64, options(nomem, nostack));
    }
}

pub fn set_virtual_timer_control(value: u32) {
    let value64 = u64::from(value);
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        core::arch::asm!("msr cntv_ctl_el0, {0}", in(reg) value64, options(nomem, nostack));
    }
}

#[allow(dead_code)]
pub fn virtual_timer_control() -> u32 {
    let value: u64;
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        core::arch::asm!("mrs {0}, cntv_ctl_el0", out(reg) value, options(nomem, nostack));
    }
    value as u32
}

pub fn set_vbar_el1(vector_base: usize) {
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        core::arch::asm!("msr vbar_el1, {0}", in(reg) vector_base, options(nomem, nostack));
        core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
    }
}

pub fn configure_translation_el1(ttbr0_base: usize, tcr_el1: u64, mair_el1: u64) {
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        core::arch::asm!("dsb sy", options(nomem, nostack, preserves_flags));
        core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
        core::arch::asm!("tlbi vmalle1", options(nomem, nostack, preserves_flags));
        core::arch::asm!("dsb sy", options(nomem, nostack, preserves_flags));
        core::arch::asm!("isb", options(nomem, nostack, preserves_flags));

        core::arch::asm!("msr mair_el1, {0}", in(reg) mair_el1, options(nomem, nostack));
        core::arch::asm!("msr tcr_el1, {0}", in(reg) tcr_el1, options(nomem, nostack));
        core::arch::asm!("msr ttbr0_el1, {0}", in(reg) ttbr0_base, options(nomem, nostack));
        core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
    }
}

pub fn enable_mmu_and_caches() {
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        let mut sctlr: u64;
        core::arch::asm!("mrs {0}, sctlr_el1", out(reg) sctlr, options(nomem, nostack));

        sctlr |= 1 << 0;
        sctlr |= 1 << 2;
        sctlr |= 1 << 12;

        core::arch::asm!("msr sctlr_el1, {0}", in(reg) sctlr, options(nomem, nostack));
        core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
    }
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: single-instruction arch primitive (barriers/counters/MSRs); the wrapper must be free at -O2.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn get_core_id() -> u64 {
    let mpidr: u64;
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        core::arch::asm!("mrs {0}, mpidr_el1", out(reg) mpidr, options(nomem, nostack));
    }
    // Logical core id = Aff0 | Aff1.  QEMU-virt puts the index in Aff0
    // (Aff1=0); RK3588 puts it in Aff1 (Aff0=0 — cores are at MPIDR 0x000,
    // 0x100, 0x400, 0x600 ... per rk3588-base.dtsi cpu `reg`).  One form
    // yields the correct 0..7 on both, since the index is never in both
    // fields on either platform.  Fixes RK3588 workers all reading id 0.
    (mpidr & 0xFF) | ((mpidr >> 8) & 0xFF)
}

/// Flushes the data cache by virtual address range to the Point of Coherency (`PoC`).
/// This ensures that writes by this core are visible to other observers (like
/// other cores with MMU off, or DMA devices) that read from system memory.
pub fn flush_data_cache_range(start_addr: usize, end_addr: usize) {
    // Safety: ARM64 system register access requires EL1 or higher; kernel runs at EL1.
    unsafe {
        // Read Cache Type Register (CTR_EL0) to get minimum data cache line size.
        let ctr_el0: u64;
        core::arch::asm!("mrs {0}, ctr_el0", out(reg) ctr_el0, options(nomem, nostack));

        let dminline = (ctr_el0 >> 16) & 0xF;
        let line_starts_bytes_log2 = dminline + 2; // +2 for log2(4 bytes)
        let line_size = 1usize << line_starts_bytes_log2;

        let mut addr = start_addr & !(line_size - 1); // Align start address to cache line boundary

        while addr < end_addr {
            // DC CIVAC: Data Cache Clean and Invalidate by VA to Point of Coherency.
            // Clean ensures dirty CPU writes reach RAM (needed before device DMA reads).
            // Invalidate ensures the next CPU read fetches from RAM (needed after device DMA writes).
            core::arch::asm!("dc civac, {0}", in(reg) addr, options(nostack));
            addr += line_size;
        }

        // DSB SY: Data Synchronization Barrier, full System.
        // Ensures all preceding cache maintenance and stores are complete and
        // globally visible to all observers including DMA devices.
        core::arch::asm!("dsb sy", options(nostack));
    }
}

/// Clean (but do NOT invalidate) the data cache for `[start_addr, end_addr)`.
///
/// This pushes dirty cache lines to main memory so DMA devices can read them,
/// but keeps the lines valid in cache so subsequent CPU writes hit in cache
/// instead of re-fetching from memory.  Use this for write-only buffers that
/// are repeatedly overwritten (e.g. framebuffers) to avoid the read-penalty of
/// re-populating cache lines after CIVAC invalidation.
pub fn clean_data_cache_range(start_addr: usize, end_addr: usize) {
    unsafe {
        let ctr_el0: u64;
        core::arch::asm!("mrs {0}, ctr_el0", out(reg) ctr_el0, options(nomem, nostack));
        let dminline = (ctr_el0 >> 16) & 0xF;
        let line_size = 1usize << (dminline + 2);
        let mut addr = start_addr & !(line_size - 1);
        while addr < end_addr {
            // DC CVAC: Data Cache Clean by VA to Point of Coherency.
            // Writes dirty data to memory but keeps the line in cache.
            core::arch::asm!("dc cvac, {0}", in(reg) addr, options(nostack));
            addr += line_size;
        }
        core::arch::asm!("dsb sy", options(nostack));
    }
}

/// Invalidate (without cleaning) the data cache for `[start_addr, end_addr)`.
///
/// DC IVAC discards the CPU's cache lines so the next read re-fetches from main
/// memory. Use ONLY for buffers written by a DMA device (GPU/firmware) that the
/// CPU has NOT dirtied — any dirty CPU data in the range is lost. For
/// CPU-written buffers use `clean_data_cache_range`; for both, `flush_data_cache_range`.
pub fn invalidate_data_cache_range(start_addr: usize, end_addr: usize) {
    unsafe {
        let ctr_el0: u64;
        core::arch::asm!("mrs {0}, ctr_el0", out(reg) ctr_el0, options(nomem, nostack));
        let dminline = (ctr_el0 >> 16) & 0xF;
        let line_size = 1usize << (dminline + 2);
        let mut addr = start_addr & !(line_size - 1);
        while addr < end_addr {
            // DC IVAC: Data Cache Invalidate by VA to Point of Coherency.
            core::arch::asm!("dc ivac, {0}", in(reg) addr, options(nostack));
            addr += line_size;
        }
        core::arch::asm!("dsb sy", options(nostack));
    }
}

/// Atomically switch the user-space page table by writing `TTBR0_EL1` and
/// performing a full TLB invalidation.
///
/// This is the low-level primitive used by the context switcher when
/// transitioning between processes that have different address spaces.
pub fn switch_ttbr0(ttbr0: u64) {
    // Safety: ARM64 page-table switch sequence (ARMv8-A § D5.10.1).
    unsafe {
        core::arch::asm!(
            "msr ttbr0_el1, {val}",
            "isb",
            "tlbi vmalle1",
            "dsb sy",
            "isb",
            val = in(reg) ttbr0,
            options(nostack)
        );
    }
}

/// Read the current value of `TTBR0_EL1`.
pub fn read_ttbr0() -> u64 {
    let val: u64;
    unsafe {
        core::arch::asm!("mrs {0}, ttbr0_el1", out(reg) val, options(nomem, nostack));
    }
    val
}
