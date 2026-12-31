//! Kernel fault response (FAULT workstream, 2026-09-29).
//!
//! One defined path for every way the kernel stops being trustworthy:
//!   panic / fatal trap / supervisor escalation / operator `reboot`
//!     -> persist the reason where it survives a warm reset
//!     -> scrub the root key, return the SD card to 3.3 V signalling
//!     -> reset through the path proven on the target
//! and one place (`boot_init`) where the next boot reads that evidence
//! back and prints it (the audit entry follows once the audit chain is up,
//! see `emit_boot_audit`).  Decisions live in `fault_policy` (pure,
//! host-tested); this file is the MMIO half.
//!
//! Persistence (two copies — neither alone is proven on silicon):
//!   * `.noinit` RAM (`NOINIT_FAULT`): scratch word + 128-byte record.  It
//!     survives a QEMU guest reset (RAM is not cleared; .noinit is NOLOAD).
//!     On RK3588 a warm reset re-runs the DDR init blob — DRAM survival is
//!     board-verify (Board batch A3).
//!   * RK3588: `PMU1GRF_OS_REG7` (`0xFD58_A21C`) holds the scratch word.
//!     PMU1GRF is held across the first global reset by `PMU1GRF_SOC_CON7`
//!     (`wdt_regs::RESET_ROUTING`, from TF-A `system_reset_init()`).
//!     board-verify: the rkbin DDR blob leaves `os_reg`[7] alone (A1/A3).
//!
//! Reset path:
//!   * QEMU virt: PSCI `SYSTEM_RESET` over HVC.
//!   * RK3588 + resident BL31: PSCI `SYSTEM_RESET` over SMC (TF-A
//!     `rockchip_soc_soft_reset`: PLLs to slow mode, then `CRU_GLB_SRST_FST`).
//!   * RK3588 without BL31 (image-orangepi-5b-llm: the skeleton ERETs
//!     straight into the kernel; an SMC has no handler), or if PSCI
//!     returns: write 0xFDB9 to `CRU_GLB_SRST_FST` — exactly Linux's
//!     `rockchip_restart_notify` (drivers/clk/rockchip/clk.c).
//!   * Last resort: spin with IRQs masked; the armed hardware watchdog
//!     (`drivers::wdt`) resets the `SoC`.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use crate::drivers::uart::Uart;
use crate::kernel::fault_policy::{
    self, BootCause, HwResetEvidence, ResetReason, ResetRecord, ScratchWord, RECORD_BYTES,
};

#[repr(C, align(64))]
struct NoinitFault {
    scratch: u32,
    _pad: [u8; 60],
    record: [u8; RECORD_BYTES],
}

// .noinit: not cleared by the BSS zero pass (same pattern and 8 KiB
// reservation as memory_agent's ring: 7184 + 192 bytes < 8192, enforced by
// the linker ASSERT in linker.ld / linker_rk3588.ld).
#[used]
#[cfg_attr(not(target_vendor = "apple"), link_section = ".noinit")]
static mut NOINIT_FAULT: NoinitFault = NoinitFault {
    scratch: 0,
    _pad: [0; 60],
    record: [0; RECORD_BYTES],
};

static RESET_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
static BL31_RESIDENT: AtomicBool = AtomicBool::new(false);
static LAST_CAUSE: AtomicU8 = AtomicU8::new(0);
static STREAK: AtomicU8 = AtomicU8::new(0);
/// `boot_init` has classified this boot and STREAK is authoritative (FAULT
/// final review I1: a fault before that must derive its streak itself).
static BOOT_INIT_DONE: AtomicBool = AtomicBool::new(false);
static HW_RST_RAW: AtomicU32 = AtomicU32::new(0);
static PMU1_RST_RAW: AtomicU32 = AtomicU32::new(0);
static RECORD_VALID: AtomicBool = AtomicBool::new(false);
static mut BOOT_RECORD: [u8; RECORD_BYTES] = [0; RECORD_BYTES];

fn clean_noinit() {
    let base = core::ptr::addr_of!(NOINIT_FAULT) as usize;
    crate::arch::aarch64::clean_data_cache_range(base, base + core::mem::size_of::<NoinitFault>());
}

fn scratch_read() -> u32 {
    #[cfg(feature = "soc-rk3588")]
    {
        use crate::kernel::wdt_regs as r;
        // SAFETY: PMU1GRF is inside the Device-nGnRnE peripheral window of
        // the RK3588 identity map (vm.rs, [0xF000_0000, 4 GiB)).
        let hw = unsafe { ((r::PMU1GRF_BASE + r::PMU1GRF_OS_REG7) as *const u32).read_volatile() };
        if ScratchWord::decode(hw).is_some() {
            return hw;
        }
    }
    // SAFETY: .noinit is mapped Normal memory (vm::ensure_noinit_mapped);
    // raw-place read, no reference to the static mut is formed.
    unsafe { core::ptr::addr_of!(NOINIT_FAULT.scratch).read_volatile() }
}

fn scratch_write(word: u32) {
    // SAFETY: as scratch_read.
    unsafe { core::ptr::addr_of_mut!(NOINIT_FAULT.scratch).write_volatile(word) };
    #[cfg(feature = "soc-rk3588")]
    {
        use crate::kernel::wdt_regs as r;
        // SAFETY: as scratch_read; os_reg[7] is a plain RW scratch register.
        unsafe { ((r::PMU1GRF_BASE + r::PMU1GRF_OS_REG7) as *mut u32).write_volatile(word) };
    }
    clean_noinit();
}

fn record_write(rec: &ResetRecord) {
    let bytes = rec.encode();
    // SAFETY: as scratch_read.
    unsafe { core::ptr::addr_of_mut!(NOINIT_FAULT.record).write_volatile(bytes) };
    clean_noinit();
}

fn record_take_noinit() -> Option<ResetRecord> {
    // SAFETY: as scratch_read.
    let bytes = unsafe { core::ptr::addr_of!(NOINIT_FAULT.record).read_volatile() };
    // Invalidate: a record is attributed to exactly one boot.
    unsafe { core::ptr::addr_of_mut!(NOINIT_FAULT.record).write_volatile([0u8; RECORD_BYTES]) };
    ResetRecord::decode(&bytes)
}

pub fn set_bl31_resident(resident: bool) {
    BL31_RESIDENT.store(resident, Ordering::Release);
}

pub fn bl31_resident() -> bool {
    BL31_RESIDENT.load(Ordering::Acquire)
}

pub fn last_boot_cause() -> BootCause {
    BootCause::from_u8(LAST_CAUSE.load(Ordering::Acquire))
}

pub fn last_reset_reason() -> Option<ResetReason> {
    match last_boot_cause() {
        BootCause::Reset(r) => Some(r),
        _ => None,
    }
}

pub fn boot_record() -> Option<ResetRecord> {
    if !RECORD_VALID.load(Ordering::Acquire) {
        return None;
    }
    // SAFETY: written once in boot_init before RECORD_VALID is released.
    let bytes = unsafe { core::ptr::addr_of!(BOOT_RECORD).read() };
    ResetRecord::decode(&bytes)
}

fn hardware_evidence() -> HwResetEvidence {
    #[cfg(feature = "soc-rk3588")]
    {
        use crate::kernel::wdt_regs as r;
        // SAFETY: CRU and PMU1GRF are in the Device window; reads only.
        let glb = unsafe { ((r::CRU_BASE + r::CRU_GLB_RST_ST) as *const u32).read_volatile() };
        let pmu1 =
            unsafe { ((r::PMU1GRF_BASE + r::PMU1GRF_RST_STS) as *const u32).read_volatile() };
        HW_RST_RAW.store(glb, Ordering::Relaxed);
        PMU1_RST_RAW.store(pmu1, Ordering::Relaxed);
        fault_policy::decode_glb_rst_st(glb)
    }
    #[cfg(not(feature = "soc-rk3588"))]
    {
        HwResetEvidence {
            watchdog: crate::drivers::wdt::take_previous_reset_was_watchdog(),
            ..HwResetEvidence::default()
        }
    }
}

fn clear_hardware_evidence() {
    #[cfg(feature = "soc-rk3588")]
    {
        use crate::kernel::wdt_regs as r;
        // board-verify (A5): U-Boot/TRM do not state whether GLB_RST_ST is
        // write-1-to-clear; writing ones to a read-only register is benign,
        // and `fault status` re-reads it so the batch shows what stuck.
        unsafe { ((r::CRU_BASE + r::CRU_GLB_RST_ST) as *mut u32).write_volatile(0xFFFF) };
    }
}

/// Read back why the previous boot ended, before anything can fault again.
/// Called once from kmain right before interrupts are enabled.
pub fn boot_init(uart: &mut Uart) -> BootCause {
    let _ = crate::drivers::wdt::probe();
    let prev = ScratchWord::decode(scratch_read());
    let hw = hardware_evidence();
    let cause = fault_policy::classify_boot(prev, hw);
    let streak = fault_policy::next_streak(prev, cause);
    LAST_CAUSE.store(cause.to_u8(), Ordering::Release);
    STREAK.store(streak, Ordering::Release);
    BOOT_INIT_DONE.store(true, Ordering::Release);
    if let Some(rec) = record_take_noinit() {
        if matches!(cause, BootCause::Reset(r) if r == rec.reason) {
            // SAFETY: single-threaded early boot; published by RECORD_VALID.
            unsafe { core::ptr::addr_of_mut!(BOOT_RECORD).write(rec.encode()) };
            RECORD_VALID.store(true, Ordering::Release);
        }
    }
    scratch_write(ScratchWord::running(streak).encode());
    clear_hardware_evidence();
    uart.write(b"nexusai: last reset: ");
    uart.write(cause.as_str().as_bytes());
    uart.write(b" streak=");
    uart.write_dec(u32::from(streak));
    uart.write(b" hw=0x");
    uart.write_hex_u64(u64::from(HW_RST_RAW.load(Ordering::Relaxed)));
    uart.write_line("");
    if let Some(hint) = fault_policy::power_hint(cause) {
        uart.write_line(hint);
    }
    // SError is unmasked at end_boot_phase, after the driver probes (FAULT
    // final review I4): a latent async abort from a probe of an unclocked
    // block used to pend silently; unmasking it here made a board that
    // booted yesterday boot-loop into safe hold.
    arm_watchdog(uart);
    if fault_policy::boot_loop_tripped(streak) {
        safe_hold(fault_policy::HoldCause::BootLoop {
            last: cause,
            streak,
        });
    }
    cause
}

/// Scrub secrets and return the SD card to 3.3 V before power-off/reset.
pub fn prepare_power_off() {
    crate::kernel::key_hierarchy::seal_root_key_for_shutdown();
    #[cfg(feature = "blk-tf-sdmmc")]
    let _ = crate::drivers::blk_dwmmc::try_prepare_for_reboot();
}

pub fn safe_reset(reason: ResetReason) -> ! {
    let mut rec = ResetRecord::empty(reason);
    rec.core = crate::arch::aarch64::get_core_id() as u8;
    safe_reset_with(rec)
}

/// Persist `rec`, scrub, reset.  Allocation-free and lock-free: callable
/// from the panic handler, the exception handler and IRQ-masked contexts.
pub fn safe_reset_with(rec: ResetRecord) -> ! {
    crate::arch::aarch64::disable_interrupts();
    if RESET_IN_PROGRESS.swap(true, Ordering::AcqRel) {
        // Re-entered from inside the reset path (a trap in the SD/PMIC
        // prepare, a panic in a formatter): the first entry already
        // persisted a reason — go straight to the hardware, and on RK3588
        // do it WITHOUT firmware: the likeliest re-entry is a trap from the
        // PSCI SYSTEM_RESET SMC itself (board 2026-10-09: corrupted BL31 →
        // EC=0x21 level-0 translation fault at the SMC, the fatal-trap
        // handler re-entered here, and the re-issued SMC trapped again — an
        // infinite loop the one-shot TRAP_EC marker rendered silent).
        firmware_free_reset();
    }
    crate::drivers::uart::begin_panic_uart();
    let mut uart = Uart::new();
    let boot_init_done = BOOT_INIT_DONE.load(Ordering::Acquire);
    let (streak, early_cause) = if boot_init_done {
        (STREAK.load(Ordering::Acquire), None)
    } else {
        // Fault before boot_init (FAULT final review I1): continue the
        // persisted streak exactly as boot_init would have, so a
        // deterministic early-boot failure converges to safe hold.
        let prev = ScratchWord::decode(scratch_read());
        let hw = hardware_evidence();
        let cause = fault_policy::classify_boot(prev, hw);
        (
            fault_policy::streak_at_fault(false, 0, prev, hw),
            Some(cause),
        )
    };
    if let Some(last) = early_cause {
        if fault_policy::boot_loop_tripped(streak) {
            uart.flush_tx();
            safe_hold(fault_policy::HoldCause::BootLoop { last, streak });
        }
    }
    scratch_write(
        ScratchWord {
            reason: Some(rec.reason),
            streak,
        }
        .encode(),
    );
    record_write(&rec);
    crate::kernel::key_hierarchy::seal_root_key_for_shutdown();
    #[cfg(feature = "blk-tf-sdmmc")]
    if !crate::drivers::blk_dwmmc::try_prepare_for_reboot() {
        uart.write_line(
            "nexusai: safe-reset: sd controller busy — card may stay at 1.8 V (power-cycle if the board does not return)",
        );
    }
    uart.write(b"nexusai: safe-reset reason=");
    uart.write(rec.reason.as_str().as_bytes());
    uart.write_line("");
    uart.flush_tx();
    // Pre-FAULT behaviour by default (2026-10-02 Orange Pi 5B reboot loop):
    // a panic / fatal trap halts with its message on screen instead of
    // resetting into the same fault every boot.  Fault resets — and the
    // boot-loop guard that bounds them — come with `hw-watchdog`, until the
    // FAULT board batch proves the reset record survives on the 5B.
    // Operator `reboot` still resets.
    let halt_on_fault = !cfg!(feature = "hw-watchdog") && rec.reason.is_fault();
    if halt_on_fault {
        uart.write_line(
            "nexusai: fault halt — not resetting (default build; hw-watchdog enables fault resets). Power-cycle to restart.",
        );
        uart.flush_tx();
        crate::drivers::uart::end_panic_uart();
        loop {
            crate::arch::aarch64::wait_for_event();
        }
    }
    if cfg!(feature = "fault-halt-debug") {
        uart.write_line("nexusai: fault-halt-debug build — halting instead of resetting");
        uart.flush_tx();
        crate::drivers::uart::end_panic_uart();
        loop {
            crate::arch::aarch64::wait_for_event();
        }
    }
    platform_reset()
}

fn platform_reset() -> ! {
    #[cfg(feature = "soc-rk3588")]
    {
        // CRU-first, unconditionally (board 2026-10-09, second strike): the
        // PSCI SYSTEM_RESET SMC has now aborted TWICE on this chain with
        // EC=0x21 / ESR=0x86000004, and an aborting SMC never returns, so
        // the "PSCI first, CRU fallback" order was unreachably optimistic —
        // whether BL31 is corrupted underneath EL3 or TF-A's reset path is
        // simply broken on this build, firmware cannot be trusted to reset
        // the SoC.  The CRU global soft reset is proven on the target and
        // needs no EL3.  `psci-system-reset` re-enables the firmware-first
        // order for boot chains with a healthy TF-A.
        #[cfg(feature = "psci-system-reset")]
        if BL31_RESIDENT.load(Ordering::Acquire) {
            let _ = crate::kernel::psci::system_reset_request();
        }
        cru_global_reset();
    }
    #[cfg(not(feature = "soc-rk3588"))]
    {
        let _ = crate::kernel::psci::system_reset_request();
        loop {
            core::hint::spin_loop();
        }
    }
}

/// Reset with no dependence on EL3.  Identical to `platform_reset` by
/// default (RK3588 resets are CRU-first since 2026-10-09, QEMU `virt` PSCI
/// over HVC has no resident firmware to distrust); distinct only in
/// `psci-system-reset` builds, where the re-entry path must skip the
/// firmware attempt that just trapped.
fn firmware_free_reset() -> ! {
    #[cfg(feature = "soc-rk3588")]
    cru_global_reset();
    #[cfg(not(feature = "soc-rk3588"))]
    platform_reset();
}

/// CRU GLB_SRST_FST global soft reset — the platform_reset fallback, proven
/// on the target.  Needs no firmware, so it is the only reset that still
/// works when BL31 is corrupted underneath EL3.
#[cfg(feature = "soc-rk3588")]
fn cru_global_reset() -> ! {
    use crate::kernel::wdt_regs as r;
    // SAFETY: CRU is in the Device window; this write resets the SoC.
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
        ((r::CRU_BASE + r::CRU_GLB_SRST_FST) as *mut u32).write_volatile(r::GLB_SRST_FST_VALUE);
    }
    loop {
        core::hint::spin_loop();
    }
}

fn split_word(s: &[u8]) -> (&[u8], &[u8]) {
    let s = trim(s);
    match s.iter().position(|&b| b == b' ') {
        Some(i) => (&s[..i], trim(&s[i + 1..])),
        None => (s, &[]),
    }
}

fn trim(s: &[u8]) -> &[u8] {
    let start = s
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(s.len());
    let end = s
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |e| e + 1);
    &s[start..end]
}

pub fn handle_cli(args: &[u8], uart: &mut Uart) {
    let (sub, rest) = split_word(args);
    match sub {
        b"" | b"status" => write_status(uart),
        #[cfg(feature = "fault-injection")]
        b"inject" => inject(rest, uart),
        _ => {
            let _ = rest;
            uart.write_line(if cfg!(feature = "fault-injection") {
                "fault: usage: fault [status] | fault inject <kind>"
            } else {
                "fault: usage: fault [status]"
            });
        }
    }
}

fn write_status(uart: &mut Uart) {
    uart.write(b"fault: last-reset=");
    uart.write(last_boot_cause().as_str().as_bytes());
    uart.write(b" streak=");
    uart.write_dec(u32::from(STREAK.load(Ordering::Acquire)));
    uart.write_line("");
    #[cfg(feature = "soc-rk3588")]
    {
        use crate::kernel::wdt_regs as r;
        uart.write(b"fault: hw glb_rst_st(boot)=0x");
        uart.write_hex_u64(HW_RST_RAW.load(Ordering::Relaxed) as u64);
        uart.write(b" glb_rst_st(now)=0x");
        uart.write_hex_u64(unsafe {
            ((r::CRU_BASE + r::CRU_GLB_RST_ST) as *const u32).read_volatile()
        } as u64);
        uart.write(b" glb_rst_con=0x");
        uart.write_hex_u64(unsafe {
            ((r::CRU_BASE + r::CRU_GLB_RST_CON) as *const u32).read_volatile()
        } as u64);
        uart.write(b" pmu1_rst_sts=0x");
        uart.write_hex_u64(PMU1_RST_RAW.load(Ordering::Relaxed) as u64);
        uart.write(b" os_reg7=0x");
        uart.write_hex_u64(unsafe {
            ((r::PMU1GRF_BASE + r::PMU1GRF_OS_REG7) as *const u32).read_volatile()
        } as u64);
        uart.write_line("");
    }
    match boot_record() {
        Some(rec) => {
            uart.write(b"fault: record reason=");
            uart.write(rec.reason.as_str().as_bytes());
            uart.write(b" core=");
            uart.write_dec(u32::from(rec.core));
            uart.write(b" esr=0x");
            uart.write_hex_u64(rec.esr);
            uart.write(b" elr=0x");
            uart.write_hex_u64(rec.elr);
            uart.write(b" far=0x");
            uart.write_hex_u64(rec.far);
            uart.write(b" line=");
            uart.write_dec(rec.line);
            uart.write(b" file_hash=0x");
            uart.write_hex_u64(u64::from(rec.file_hash));
            uart.write(b" msg=");
            uart.write(rec.msg());
            uart.write_line("");
        }
        None => uart.write_line("fault: record none"),
    }
    // ISR_EL1.A is live: with A masked it shows whether an asynchronous
    // abort is pending now (the 2026-10-02 board evidence we need).
    let serror: &[u8] = match (
        SERROR_LEFT_MASKED.load(Ordering::Acquire),
        crate::arch::aarch64::serror_pending(),
    ) {
        (true, true) => b"masked PENDING",
        (true, false) => b"masked none-pending",
        (false, _) => b"unmasked",
    };
    uart.write(b"fault: serror=");
    uart.write(serror);
    uart.write(b" faulted_cores=0x");
    uart.write_hex_u64(u64::from(faulted_core_mask()));
    uart.write_line("");
    uart.write(b"fault: watchdog=");
    uart.write(crate::drivers::wdt::backend().as_str().as_bytes());
    uart.write(b" armed=");
    uart.write_dec(u32::from(crate::drivers::wdt::armed()));
    uart.write(b" timeout_ms=");
    uart.write_dec(crate::drivers::wdt::timeout_ms());
    uart.write(b" pets=");
    uart.write_dec(crate::drivers::wdt::pet_count());
    uart.write(b" decision=");
    uart.write(
        fault_policy::PetDecision::from_u8(LAST_DECISION.load(Ordering::Relaxed))
            .as_str()
            .as_bytes(),
    );
    uart.write(b" boot_phase=");
    uart.write_dec(u32::from(BOOT_PHASE.load(Ordering::Relaxed)));
    uart.write(b" stall_secs=");
    uart.write_dec(STALL_SECS.load(Ordering::Relaxed) as u32);
    uart.write_line("");
    #[cfg(feature = "soc-rk3588")]
    {
        uart.write(b"fault: dw-wdt comp_params_1=0x");
        uart.write_hex_u64(crate::drivers::wdt::comp_params_1() as u64);
        uart.write_line(" (bit6 USE_FIX_TOP expected set)");
    }
    for service in crate::kernel::supervisor::ALL_SERVICES {
        uart.write(b"fault: svc ");
        uart.write(service.as_str().as_bytes());
        uart.write(b" state=");
        uart.write(
            crate::kernel::supervisor::state(service)
                .as_str()
                .as_bytes(),
        );
        uart.write(b" restarts=");
        uart.write_dec(crate::kernel::supervisor::restart_count(service));
        if crate::kernel::supervisor::stall_exempt(service) {
            uart.write(b" exempt=1");
        }
        uart.write_line("");
    }
    let path: &[u8] = if !cfg!(feature = "soc-rk3588") {
        b"psci"
    } else if bl31_resident() {
        b"psci+cru-glb-srst"
    } else {
        b"cru-glb-srst"
    };
    uart.write(b"fault: reset-path=");
    uart.write(path);
    if !cfg!(feature = "soc-rk3588") || bl31_resident() {
        uart.write(b" psci_version=0x");
        uart.write_hex_u64(u64::from(crate::kernel::psci::version() as u32));
    }
    uart.write_line("");
}

static PANIC_DEPTH: AtomicU32 = AtomicU32::new(0);

/// The whole #[`panic_handler`] (main.rs keeps only its raw 'P' breadcrumb).
/// No heap, no locks: a nested panic (panic inside Display, OOM while the
/// allocator lock is held) skips formatting and resets.
pub fn on_panic(info: &core::panic::PanicInfo) -> ! {
    crate::arch::aarch64::disable_interrupts();
    let depth = PANIC_DEPTH.fetch_add(1, Ordering::AcqRel);
    crate::drivers::uart::begin_panic_uart();
    let mut uart = Uart::new();
    let mut rec = ResetRecord::empty(ResetReason::Panic);
    rec.core = crate::arch::aarch64::get_core_id() as u8;
    if depth > 0 {
        uart.write_line(
            "\r\nPANIC nested (panic inside the panic path) — resetting without formatting",
        );
        rec.set_msg(b"nested panic");
        safe_reset_with(rec)
    }
    uart.write(b"\r\nPANIC raw loc=");
    if let Some(loc) = info.location() {
        uart.write(loc.file().as_bytes());
        uart.write(b":");
        uart.write_dec(loc.line());
        rec.line = loc.line();
        rec.file_hash = fault_policy::fnv1a32(loc.file().as_bytes());
    }
    uart.write_line("");
    let mut text: fault_policy::StackText<192> = fault_policy::StackText::new();
    let _ = core::fmt::write(&mut text, format_args!("{}", info.message()));
    uart.write(b"PANIC msg: ");
    uart.write(text.as_bytes());
    uart.write_line("");
    rec.set_msg(text.as_bytes());
    safe_reset_with(rec)
}

#[cfg_attr(not(feature = "fault-injection"), allow(dead_code))]
fn parse_u64(s: &[u8]) -> Option<u64> {
    let s = trim(s);
    if s.is_empty() {
        return None;
    }
    let mut v: u64 = 0;
    for &b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
    }
    Some(v)
}

/// Kernel heap taken by `fault inject heap-hold`; never read.
#[cfg(feature = "fault-injection")]
static HELD_HEAP: spin::Mutex<alloc::vec::Vec<alloc::vec::Vec<u8>>> =
    spin::Mutex::new(alloc::vec::Vec::new());

/// Take the heap down to one free block of about `keep` bytes and scraps
/// under 64 KiB.  Returns the largest block left.
#[cfg(feature = "fault-injection")]
fn heap_hold(keep: usize) -> usize {
    use crate::kernel::allocator::BOOT_ALLOCATOR;
    let block = |n: usize| {
        let mut v: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
        v.try_reserve_exact(n).ok().map(|()| v)
    };
    let mut held = HELD_HEAP.lock();
    held.clear();
    BOOT_ALLOCATOR.set_quiet_oom(true);
    let kept = block(keep);
    let mut n = 64 << 20;
    while n >= 64 << 10 {
        match block(n) {
            Some(v) if held.try_reserve(1).is_ok() => held.push(v),
            _ => n /= 2,
        }
    }
    drop(kept);
    BOOT_ALLOCATOR.set_quiet_oom(false);
    BOOT_ALLOCATOR.largest_allocatable()
}

/// Arm the plan-step fault for one tool (`-once` or `-always`): the body of
/// `fault inject loop-step-fail-once|-always <tool>`, also called by `agent
/// loop bench` per corpus line (2026-12-18, eval task 3).  Touches only the
/// step fault, never a pending `loop-cancel-after`.
#[cfg(feature = "fault-injection")]
pub fn loop_step_fault_arm(tool: &str, always: bool) {
    crate::kernel::cli::fault_loop_step(Some(tool), always);
}

/// Clear the plan-step fault (`loop-step-ok` minus the cancel fault): the
/// bench runs this after every line, so a fault the plan never reached
/// (it did not name the tool) cannot fail a later line or a typed request.
#[cfg(feature = "fault-injection")]
pub fn loop_step_fault_clear() {
    crate::kernel::cli::fault_loop_step(None, false);
}

#[cfg(feature = "fault-injection")]
fn inject(args: &[u8], uart: &mut Uart) {
    let (kind, rest) = split_word(args);
    match kind {
        b"panic" => panic!("fault-injection: operator-requested panic"),
        b"oom" => {
            // Same path a real allocation failure takes: the stable no_std
            // default alloc-error handler panics.
            let layout = core::alloc::Layout::from_size_align(1usize << 40, 16)
                .unwrap_or(core::alloc::Layout::new::<u64>());
            alloc::alloc::handle_alloc_error(layout)
        }
        b"nested" => {
            struct Boom;
            impl core::fmt::Display for Boom {
                fn fmt(&self, _f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                    panic!("fault-injection: panic inside the panic formatter")
                }
            }
            panic!("{}", Boom)
        }
        // Interaction log (2026-12-09): make every write to the log FILE
        // fail, or stop doing so — the only way a test can reach the
        // held-rows / console / backup path (`make test-interaction-backup`).
        b"io-log-file-fail" => {
            crate::kernel::interaction_svc::fault_fail_file(true);
            uart.write_line("fault: interaction log file writes now fail");
        }
        // The kernel heap runs short (2026-12-25, `make test-medstream`): every
        // block of 64 KiB and more is taken except one of <KiB>, until
        // `heap-release`.
        b"heap-hold" => match parse_u64(rest).and_then(|k| usize::try_from(k).ok()) {
            Some(kib) if (32..=1 << 20).contains(&kib) => {
                let left = heap_hold(kib * 1024);
                uart.write_line(&alloc::format!("fault: heap-hold largest_free={left}"));
            }
            _ => uart.write_line("fault: usage: fault inject heap-hold <KiB to leave, 32..1048576>"),
        },
        b"heap-release" => {
            HELD_HEAP.lock().clear();
            uart.write_line("fault: heap-release ok");
        }
        // The next <n> outgoing FIN / RST segments are lost (2026-12-26,
        // `make test-medstream`); 0 = none.
        b"net-lose-close" => {
            let n = parse_u64(rest).and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
            crate::kernel::net::FAULT_LOSE_CLOSE.store(n, core::sync::atomic::Ordering::Relaxed);
            uart.write_line(&alloc::format!("fault: net-lose-close {n}"));
        }
        // The interpreter starts fresh (2026-12-24, `make test-python-fresh`).
        #[cfg(feature = "micropython")]
        b"python-reset" | b"python-wipe" => {
            use crate::kernel::python;
            let wipe = kind == b"python-wipe";
            let word = if wipe { "wipe" } else { "reset" };
            // What was there before, so that a test sees something go.
            let was = u8::from(python::background_app_active());
            let was_taint = u8::from(python::bg_taint());
            let ok = if wipe {
                python::wipe_heap()
            } else {
                python::reset_interpreter()
            };
            if ok {
                let f = crate::kernel::frame_allocator::frame_stats();
                let h = crate::kernel::allocator::heap_stats();
                uart.write_line(&alloc::format!(
                    "fault: python-{word} ok heap={} frames={} bg={was}>{} taint={was_taint}>{}",
                    h.bytes_allocated.saturating_sub(h.bytes_freed),
                    f.frames_allocated.saturating_sub(f.frames_freed),
                    u8::from(python::background_app_active()),
                    u8::from(python::bg_taint()),
                ));
            } else {
                uart.write_line(&alloc::format!(
                    "fault: python-{word} refused - {}",
                    python::last_reset_problem().unwrap_or_default()
                ));
            }
        }
        #[cfg(feature = "micropython")]
        b"python-reset-busy" => {
            crate::kernel::python::arm_reset_probe();
            uart.write_line("fault: the next script tries to reset its own interpreter");
        }
        // The gate of `medical app` for this line's origin, or from inside the
        // next script (2026-12-24, `make test-app-identity`).
        #[cfg(feature = "medical-remote")]
        b"med-app-gate" | b"med-app-probe" => {
            use crate::kernel::med_app_svc::probe;
            let what = core::str::from_utf8(rest).unwrap_or("");
            if kind == b"med-app-gate" {
                probe::run(what);
            } else {
                probe::arm(what);
                uart.write_line("fault: the next script meets the gate");
            }
        }
        // The approvals of app `rest` go while the next release panel asks.
        #[cfg(feature = "medical-send")]
        b"med-app-drop" => {
            let app = core::str::from_utf8(trim(rest)).unwrap_or("");
            crate::kernel::med_app_svc::probe::drop_at_question(app);
            uart.write_line("fault: the approvals go while the next panel asks");
        }
        // The list of approvals does not reach its file, and a `medical send`
        // entry goes away while a question about it is open (2026-12-24).
        #[cfg(feature = "medical-remote")]
        b"med-app-save-fail" | b"med-app-save-ok" => {
            let on = kind == b"med-app-save-fail";
            crate::kernel::med_app_svc::FAIL_SAVE.store(on, core::sync::atomic::Ordering::Relaxed);
            uart.write_line(if on {
                "fault: writes of the approvals fail"
            } else {
                "fault: writes of the approvals work"
            });
        }
        // The hourly counts do not reach their file (2026-12-24).
        #[cfg(feature = "medical-remote")]
        b"med-app-count-fail" | b"med-app-count-ok" => {
            let on = kind == b"med-app-count-fail";
            crate::kernel::med_app_svc::FAIL_COUNT.store(on, core::sync::atomic::Ordering::Relaxed);
            uart.write_line(if on {
                "fault: writes of the hourly counts fail"
            } else {
                "fault: writes of the hourly counts work"
            });
        }
        #[cfg(feature = "medical-send")]
        b"med-send-drop" => {
            let name = core::str::from_utf8(trim(rest)).unwrap_or("");
            uart.write_line(match crate::kernel::med_send_svc::remove(name) {
                Ok(()) => "fault: med-send-drop done",
                Err(_) => "fault: med-send-drop: no such entry",
            });
        }
        // Never prints what it found, only how often.
        #[cfg(feature = "micropython")]
        b"python-find" => uart.write_line(&alloc::format!(
            "fault: python-find {}",
            crate::kernel::python::find_in_heap(rest)
        )),
        // `fs check` / `fs repair` (2026-12-18, `make test-fs-check`): one
        // committed log record damaged on the medium under a mounted volume.
        b"fs-log-damage" => match crate::kernel::fs::fault_damage_log_slot() {
            Some(slot) => uart.write_line(&alloc::format!(
                "fault: log slot {slot} damaged on the medium"
            )),
            None => uart.write_line("fault: no committed log record to damage"),
        },
        b"io-log-file-ok" => {
            crate::kernel::interaction_svc::fault_fail_file(false);
            uart.write_line("fault: interaction log file writes work again");
        }
        // Real-time detection (2026-12-09, `make test-detect`): every model
        // run of the detector fails, or works again - proves a failed frame
        // is never published and `AI PAUSED` rises after 500 ms.
        b"detect-infer-fail" => {
            crate::kernel::det_svc::fault_fail_infer(true);
            uart.write_line("fault: detector model runs now fail");
        }
        b"detect-infer-ok" => {
            crate::kernel::det_svc::fault_fail_infer(false);
            uart.write_line("fault: detector model runs work again");
        }
        // Live video pane (2026-12-10): the synthetic source stops / resumes
        // delivering frames - the pane must turn to `NO SIGNAL`.
        b"detect-src-stall" => {
            crate::kernel::det_svc::fault_stall_src(true);
            uart.write_line("fault: detection source now delivers no frames");
        }
        b"detect-src-ok" => {
            crate::kernel::det_svc::fault_stall_src(false);
            uart.write_line("fault: detection source delivers frames again");
        }
        // Segmentation layer (M1 Task 8): only the SEG model runs fail - the
        // frame's detections must still publish, seg results must not.
        b"detect-seg-fail" => {
            crate::kernel::det_svc::fault_fail_seg(true);
            uart.write_line("fault: segmentation model runs now fail");
        }
        b"detect-seg-ok" => {
            crate::kernel::det_svc::fault_fail_seg(false);
            uart.write_line("fault: segmentation model runs work again");
        }
        // Text layer (M1 Task 9): only caption runs fail.
        b"detect-txt-fail" => {
            crate::kernel::det_svc::fault_fail_txt(true);
            uart.write_line("fault: caption runs now fail");
        }
        b"detect-txt-slow" => {
            crate::kernel::det_svc::fault_slow_txt(true);
            uart.write_line("fault: caption runs now take 30 ms (over the tick budget)");
        }
        b"detect-txt-ok" => {
            crate::kernel::det_svc::fault_slow_txt(false);
            crate::kernel::det_svc::fault_fail_txt(false);
            uart.write_line("fault: caption runs work again");
        }
        // The refusal without a clock (`make test-smart`).
        #[cfg(all(feature = "smart-on-fhir", feature = "mllp"))]
        b"smart-no-clock" => {
            crate::kernel::smart_rs_svc::fault_no_clock(true);
            uart.write_line("fault: SMART token checks see no clock");
        }
        #[cfg(all(feature = "smart-on-fhir", feature = "mllp"))]
        b"smart-clock-ok" => {
            crate::kernel::smart_rs_svc::fault_no_clock(false);
            uart.write_line("fault: SMART token checks see the clock again");
        }
        #[cfg(all(feature = "smart-on-fhir", feature = "mllp"))]
        b"smart-seq-damage" => {
            uart.write_line(if crate::kernel::smart_rs_svc::fault_damage_seq() {
                "fault: the first copy of the SMART file number is damaged"
            } else {
                "fault: the SMART file number could not be damaged"
            });
        }
        // Keys of `medical remote` / `medical send` that do not reach their file.
        #[cfg(feature = "medical-remote")]
        b"med-key-save-fail" | b"med-key-save-ok" => {
            let on = kind == b"med-key-save-fail";
            crate::kernel::med_link::FAIL_KEY_SAVE
                .store(on, core::sync::atomic::Ordering::Relaxed);
            uart.write_line(if on {
                "fault: medical key file writes fail"
            } else {
                "fault: medical key file writes work"
            });
        }
        // One or both copies of the kept state (2026-12-25, `make test-mdm-lock`).
        b"mdm-state-damage" => {
            crate::kernel::mdm_svc::fault_damage(trim(rest) == b"both");
            uart.write_line("fault: management state damaged and read again");
        }
        #[cfg(feature = "bt-sim")]
        b"bt-sim-io" => {
            let n = core::str::from_utf8(trim(rest)).ok();
            let n = n.and_then(|t| t.parse().ok()).unwrap_or(u8::MAX);
            crate::kernel::bt_svc::SIM_IO.store(n, Ordering::Relaxed);
            uart.write_line("fault: simulated sensor changed; counts when Bluetooth starts");
        }
        // A sensor that is slow after a connect (2026-12-30, `make test-bt`).
        #[cfg(feature = "bt-sim")]
        b"bt-sim-slow" => {
            let n = core::str::from_utf8(trim(rest)).ok();
            let n = n.and_then(|t| t.parse().ok()).unwrap_or(0);
            crate::kernel::bt_svc::SIM_SLOW_MS.store(n, Ordering::Relaxed);
            uart.write_line("fault: simulated sensor changed; counts when Bluetooth starts");
        }
        // Every place for a pairing taken, in RAM only (2026-12-30, `make test-bt`).
        #[cfg(feature = "bt-sim")]
        b"bt-bonds-full" => {
            crate::kernel::bt_svc::fault_fill_bonds();
            uart.write_line("fault: every place for a Bluetooth pairing is taken until it restarts");
        }
        // The signed Bluetooth policy (2026-12-29, `make test-bt-policy`).
        #[cfg(feature = "bluetooth")]
        b"bt-policy-damage" => {
            crate::kernel::bt_policy::fault_damage();
            uart.write_line("fault: Bluetooth policy damaged; restart to see it");
        }
        // Both quiet times of the unattended restart (2026-12-25, `make test-mdm`).
        b"mdm-quiet-seconds" => {
            let n = core::str::from_utf8(trim(rest))
                .ok()
                .and_then(|t| t.parse().ok());
            crate::kernel::mdm_svc::fault_quiet_seconds(n.unwrap_or(0));
            uart.write_line("fault: quiet times of an unattended restart set");
        }
        // The model's replies and the length of an agent session (2026-12-23).
        #[cfg(feature = "medical-remote")]
        b"med-agent-say" => {
            crate::kernel::med_agent_svc::script::say(core::str::from_utf8(trim(rest)).unwrap_or(""));
            uart.write_line("fault: the session's model will say that");
        }
        // A session that opens while a script runs, which no console line can do
        // (2026-12-24, `make test-app-records`); `end` closes it.
        #[cfg(feature = "medical-remote")]
        b"med-agent-open" => {
            crate::kernel::med_agent_svc::script::arm_open();
            uart.write_line("fault: an agent session opens inside the next script");
        }
        // A remote model that is set up while an app holds an answer.
        #[cfg(feature = "medical-remote")]
        b"med-agent-remote" => {
            crate::kernel::med_agent_svc::script::arm_remote();
            uart.write_line("fault: a remote model is set up after the next app's first answer");
        }
        #[cfg(feature = "medical-remote")]
        b"med-agent-clear" => {
            crate::kernel::med_agent_svc::script::clear();
            uart.write_line("fault: no scripted reply is left");
        }
        #[cfg(feature = "medical-remote")]
        b"med-agent-seconds" => {
            let n = core::str::from_utf8(trim(rest))
                .ok()
                .and_then(|v| v.parse().ok());
            crate::kernel::med_agent_svc::script::seconds(n.unwrap_or(1));
            uart.write_line("fault: the next agent session is that short");
        }
        // A wrong SSH login from an address QEMU cannot give a client: its
        // network shows every host client as the same one (`make
        // test-svc-liveness`).
        b"ssh-wrong-login" => match crate::kernel::firewall::parse_ipv4(trim(rest)) {
            Some(ip) => {
                let hz = crate::arch::aarch64::counter_frequency_hz().max(1);
                let now_sec = crate::arch::aarch64::counter_value() / hz;
                crate::kernel::agent_control::note_ssh_login(ip.to_be_bytes(), false, now_sec);
                uart.write_line("fault: one wrong SSH login counted for that address");
            }
            None => uart.write_line("fault: usage: fault inject ssh-wrong-login <a.b.c.d>"),
        },
        // Raw regions fail too: with the file failing as well, no store
        // works and the flag must rise (`make test-interaction-backup`).
        b"io-log-store-fail" => {
            crate::kernel::interaction_svc::fault_fail_regions(true);
            uart.write_line("fault: interaction log raw-region writes now fail");
        }
        b"io-log-store-ok" => {
            crate::kernel::interaction_svc::fault_fail_regions(false);
            uart.write_line("fault: interaction log raw-region writes work again");
        }
        // One collector device refuses every transfer (2026-12-09,
        // `make test-interaction-collector`): drives the failover.
        #[cfg(feature = "io-log-backup")]
        b"io-log-dev-fail-nvme" | b"io-log-dev-fail-emmc" | b"io-log-dev-fail-boot"
        | b"io-log-dev-ok-nvme" | b"io-log-dev-ok-emmc" | b"io-log-dev-ok-boot" => {
            let name = core::str::from_utf8(kind).unwrap_or("");
            let fail = name.starts_with("io-log-dev-fail-");
            let dev = name.rsplit('-').next().and_then(crate::kernel::io_collector_pick::Dev::parse);
            if let Some(d) = dev {
                crate::kernel::io_store_dev::fault_fail(d, fail);
                uart.write_line(if fail {
                    "fault: that collector device now refuses transfers"
                } else {
                    "fault: that collector device works again"
                });
            }
        }
        // Agent loop (2026-12-17, `make test-agent-loop`): a plan step that
        // runs the named tool fails without running - once, or every time -
        // so the loop's re-plan is reachable without a step that really
        // breaks.  Matching rule: `cli::loop_step_fault_hit`.
        b"loop-step-fail-once" | b"loop-step-fail-always" => {
            let always = kind == b"loop-step-fail-always";
            match core::str::from_utf8(trim(rest)) {
                Ok(tool) if !tool.is_empty() && !tool.contains(' ') => {
                    // The verb also ends a pending `loop-cancel-after` (as
                    // it always did); `loop_step_fault_arm` alone does not.
                    crate::kernel::cli::fault_loop_cancel_after(0);
                    loop_step_fault_arm(tool, always);
                    uart.write_line(&alloc::format!(
                        "fault: {} {tool} step fails",
                        if always { "every" } else { "the next" }
                    ));
                }
                _ => uart.write_line("fault: usage: fault inject loop-step-fail-once|loop-step-fail-always <tool>"),
            }
        }
        b"loop-cancel-after" => match core::str::from_utf8(trim(rest))
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
        {
            Some(n) if n > 0 => {
                crate::kernel::cli::fault_loop_cancel_after(n);
                uart.write_line(&alloc::format!(
                    "fault: the agent loop is cancelled after {n} round(s)"
                ));
            }
            _ => uart.write_line("fault: usage: fault inject loop-cancel-after <n>"),
        },
        b"loop-step-ok" => {
            crate::kernel::cli::fault_loop_cancel_after(0);
            loop_step_fault_clear();
            uart.write_line("fault: plan steps run normally again");
        }
        b"clear-streak" => {
            STREAK.store(0, Ordering::Release);
            scratch_write(ScratchWord::running(0).encode());
            uart.write_line("fault: streak cleared");
        }
        b"brk" => {
            // SAFETY: deliberate BRK #1 — ESR 0xF2000001, now fatal.
            unsafe { core::arch::asm!("brk #0x1") };
        }
        b"abort" => {
            // 0x80_0000_0000 is just past the 39-bit TTBR0 range (T0SZ=25):
            // a translation-fault data abort on QEMU and RK3588 alike.
            // SAFETY: deliberately faulting read.
            let _ = unsafe { core::ptr::read_volatile(0x0000_0080_0000_0000usize as *const u64) };
        }
        b"hang-irqoff" => {
            uart.write_line("fault: hanging core 0 with IRQs masked — expect a watchdog reset");
            uart.flush_tx();
            crate::arch::aarch64::disable_interrupts();
            loop {
                core::hint::spin_loop();
            }
        }
        b"hang-irqon" => {
            uart.write_line("fault: hanging core 0 with IRQs live — expect a watchdog reset after stall-secs");
            uart.flush_tx();
            loop {
                core::hint::spin_loop();
            }
        }
        b"busy" => {
            let secs = parse_u64(rest).unwrap_or(30);
            let freq = crate::arch::aarch64::counter_frequency_hz();
            let end = crate::arch::aarch64::counter_value().saturating_add(secs.saturating_mul(freq));
            while crate::arch::aarch64::counter_value() < end {
                core::hint::spin_loop();
            }
            uart.write_line("fault: busy done");
        }
        b"stall-secs" => {
            let secs = parse_u64(rest).unwrap_or(fault_policy::MAIN_LOOP_STALL_SECS).max(1);
            STALL_SECS.store(secs, Ordering::Release);
            uart.write(b"fault: main-loop stall window=");
            uart.write_dec(secs as u32);
            uart.write_line(" s");
        }
        b"escalate" => {
            let now = crate::arch::aarch64::counter_value();
            if crate::kernel::supervisor::inject_fault(crate::kernel::supervisor::ServiceId::ServiceIo, now) {
                uart.write_line("fault: service-io marked Faulted — expect supervisor escalation");
            } else {
                uart.write_line("fault: service-io not Running/Starting; nothing injected");
            }
        }
        b"worker-trap" => {
            // ONE worker traps (first to claim): with every worker trapping at
            // once the concurrent boot.S TRAP_EC markers (lock-free, before
            // the gated dump) interleaved on the UART and the scenario could
            // not read them (FAULT-10 ruling).  The rest finish their tiles;
            // the dead worker's tile never completes — the bounded-wait case.
            static TRAPPED: AtomicBool = AtomicBool::new(false);
            unsafe fn trap_on_worker(_ctx: *const (), _start: usize, _end: usize) {
                if crate::arch::aarch64::get_core_id() != 0 && !TRAPPED.swap(true, Ordering::AcqRel) {
                    // SAFETY: deliberate BRK on a worker core.
                    unsafe { core::arch::asm!("brk #0x2") };
                } else {
                    crate::arch::aarch64::wait_cycles(crate::arch::aarch64::counter_frequency_hz() / 10);
                }
            }
            // SAFETY: the kernel touches no memory; ctx is never dereferenced.
            let r = unsafe { crate::kernel::llm_workers::parallel_for(64, 1, 2, core::ptr::null(), trap_on_worker) };
            uart.write_line(if r.is_ok() {
                "fault: worker-trap job completed (no worker claimed a tile)"
            } else {
                "fault: worker-trap job fell back (parallel path unavailable)"
            });
        }
        _ => uart.write_line(
            "fault: inject <panic|oom|nested|brk|abort|hang-irqoff|hang-irqon|busy <s>|stall-secs <s>|escalate|worker-trap|clear-streak|loop-step-fail-once <tool>|loop-step-fail-always <tool>|loop-cancel-after <n>|loop-step-ok|python-reset|python-wipe|python-reset-busy|python-find <text>|heap-hold <KiB>|heap-release|net-lose-close <n>|ssh-wrong-login <a.b.c.d>>",
        ),
    }
}

static FAULTED_CORES: AtomicU32 = AtomicU32::new(0);
static SERROR_LEFT_MASKED: AtomicBool = AtomicBool::new(false);

/// Called by `exception_default_handler` before it resets (or, in
/// fault-halt-debug builds, parks) — lets `llm_workers` abandon a job a dead
/// worker can never finish (review reliability-resilience-10).
pub fn note_core_faulted(core: usize) {
    if core < 32 {
        FAULTED_CORES.fetch_or(1u32 << core, Ordering::AcqRel);
    }
}

pub fn faulted_core_mask() -> u32 {
    FAULTED_CORES.load(Ordering::Acquire)
}

/// C entry for unrecoverable native faults in the `MicroPython` port
/// (`nlr_jump_fail`, `nexusai_assert_fail`) — review APPX
/// reliability-resilience-v05: they used to spin in WFI with no output.
/// kind: 1 = `nlr_jump_fail`, 2 = assert.  detail: NLR value / source line.
#[no_mangle]
pub extern "C" fn nexusai_fatal(kind: u32, detail: u64) -> ! {
    crate::arch::aarch64::disable_interrupts();
    let mut rec = ResetRecord::empty(ResetReason::Panic);
    rec.core = crate::arch::aarch64::get_core_id() as u8;
    rec.far = detail;
    let what: &[u8] = match kind {
        1 => b"micropython nlr_jump_fail",
        2 => b"micropython assert",
        _ => b"native fatal",
    };
    rec.set_msg(what);
    crate::drivers::uart::begin_panic_uart();
    let mut uart = Uart::new();
    uart.write(b"\r\nFATAL native: ");
    uart.write(rec.msg());
    uart.write(b" detail=0x");
    uart.write_hex_u64(detail);
    uart.write_line("");
    safe_reset_with(rec)
}

fn serror_init(uart: &mut Uart) {
    // Board 2026-10-02: unmasking SError by default turned the Orange Pi 5B
    // into a reboot loop — the first asynchronous abort during the boot
    // model load (DWMMC IDMAC failing over to PIO) became a fatal trap and a
    // reset, every boot.  Until each SError source on the board is
    // understood, A stays masked (the pre-FAULT behaviour) and `fault
    // status` reports a pending abort instead.  Build with `serror-fatal`
    // to trap them (the QEMU fault tests do).
    if !cfg!(feature = "serror-fatal") {
        SERROR_LEFT_MASKED.store(true, Ordering::Release);
        // 2026-10-27 console-notices: status notes route through the gate
        // (log-only by default); `make test-cli` builds with
        // NEXUSAI_CONSOLE_NOTICES=1 because its scenario greps this line.
        crate::kernel::console_log::status_note(
            "nexusai: serror: left masked (not fatal; build with serror-fatal to trap) — pending aborts show in `fault status`",
        );
        return;
    }
    if crate::arch::aarch64::serror_pending() {
        // An SError latched before this point (e.g. an early MMIO probe of
        // an unclocked block) would fire the instant we unmask, and would
        // then fire on every boot: leave A masked, say so, keep booting.
        SERROR_LEFT_MASKED.store(true, Ordering::Release);
        crate::kernel::console_log::status_note(
            "nexusai: serror: pending at boot (ISR_EL1.A=1) — left masked; see `fault status`",
        );
    } else {
        crate::arch::aarch64::unmask_serror();
        uart.write_line("nexusai: serror: unmasked (asynchronous external aborts are fatal)");
    }
}

/// SVC-owned switch (C-SVC): once SVC's `service_pump` calls `note_checkpoint`
/// from the `MicroPython` VM hook, SVC sets this to false and "the interpreter
/// is busy" stops being sufficient proof of life.  Until then a foreground
/// Python/GUI session (which blocks core 0's loop for hours by design) would
/// otherwise be reset.  Owner decision #3.
pub const INTERIM_PYTHON_BUSY_PETS: bool = true;

static BOOT_PHASE: AtomicBool = AtomicBool::new(true);
static BOOT_START: AtomicU64 = AtomicU64::new(0);
static LAST_MAIN_LOOP: AtomicU64 = AtomicU64::new(0);
static LAST_CHECKPOINT: AtomicU64 = AtomicU64::new(0);
static LAST_PET: AtomicU64 = AtomicU64::new(0);
static LAST_DECISION: AtomicU8 = AtomicU8::new(0);
static STALL_SECS: AtomicU64 = AtomicU64::new(fault_policy::MAIN_LOOP_STALL_SECS);

pub fn watchdog_armed() -> bool {
    crate::drivers::wdt::armed()
}

fn arm_watchdog(uart: &mut Uart) {
    let now = crate::arch::aarch64::counter_value();
    BOOT_START.store(now, Ordering::Release);
    LAST_MAIN_LOOP.store(now, Ordering::Release);
    if cfg!(feature = "fault-halt-debug") {
        uart.write_line("nexusai: watchdog: NOT armed (fault-halt-debug build)");
        return;
    }
    // Opt-in since the 2026-10-02 Orange Pi 5B reboot loop: the board reset
    // silently during the boot model load on every boot once FAULT's
    // watchdog/SError changes were in the image.  Until the FAULT board
    // batch passes on the 5B, a default image never arms the watchdog; the
    // QEMU fault tests build with `hw-watchdog`.
    if !cfg!(feature = "hw-watchdog") {
        uart.write_line("nexusai: watchdog: not armed (default; build with hw-watchdog to arm)");
        return;
    }
    match crate::drivers::wdt::arm(fault_policy::WATCHDOG_TIMEOUT_MS) {
        Some(ms) => {
            uart.write(b"nexusai: watchdog: ");
            uart.write(crate::drivers::wdt::backend().as_str().as_bytes());
            uart.write(b" armed timeout_ms=");
            uart.write_dec(ms);
            uart.write_line("");
        }
        None => uart.write_line(
            "nexusai: watchdog: no hardware watchdog on this machine (QEMU without -device i6300esb) — hangs are NOT auto-recovered",
        ),
    }
}

/// Core-0 timer IRQ hook (500 Hz).  At most one pet per `PET_INTERVAL_MS`, and
/// only when `fault_policy::pet_decision` sees proof of progress (review
/// core-kernel-03: "petted only from a verified-healthy heartbeat").
pub fn on_timer_irq() {
    pet_tick();
}

/// The same rate-limited, progress-gated pet from task context.
///
/// Board 2026-10-02: on the Orange Pi 5B no-BL31 chain the `GICv3` timer
/// interrupt never reaches the kernel (EL3 GIC setup is TF-A's job), so a
/// pet that lived ONLY in `on_timer_irq` never ran and the board reset ~22 s
/// after the kernel armed the watchdog — mid model load, every boot.  The
/// main loop's polled tick, progress checkpoints and boot progress now pet
/// too.  A wedged kernel still stops all of them; `pet_decision` still
/// requires proof of progress.  Calls from IRQ and task context may race;
/// a double pet is harmless.
pub fn pet_tick() {
    if !crate::drivers::wdt::armed() {
        return;
    }
    let now = crate::arch::aarch64::counter_value();
    let freq = crate::arch::aarch64::counter_frequency_hz();
    let interval = freq / 1000 * fault_policy::PET_INTERVAL_MS;
    if now.saturating_sub(LAST_PET.load(Ordering::Relaxed)) < interval {
        return;
    }
    let checkpoint = LAST_CHECKPOINT.load(Ordering::Relaxed);
    let inputs = fault_policy::PetInputs {
        now,
        freq_hz: freq,
        boot_phase: BOOT_PHASE.load(Ordering::Relaxed),
        boot_start: BOOT_START.load(Ordering::Relaxed),
        last_main_loop: LAST_MAIN_LOOP.load(Ordering::Relaxed),
        last_checkpoint: if checkpoint == 0 {
            None
        } else {
            Some(checkpoint)
        },
        python_busy: crate::kernel::python::interpreter_busy(),
        interim_python_ok: INTERIM_PYTHON_BUSY_PETS,
        reset_in_progress: RESET_IN_PROGRESS.load(Ordering::Relaxed),
        stall_secs: STALL_SECS.load(Ordering::Relaxed),
    };
    let decision = fault_policy::pet_decision(&inputs);
    LAST_DECISION.store(decision as u8, Ordering::Relaxed);
    // Healthy-uptime clear from the IRQ side too (FAULT final review I2): a
    // foreground GUI app blocks the main loop for days, and three recovered
    // faults weeks apart must not add up to a safe hold.
    if !HEALTHY_MARKED.load(Ordering::Relaxed)
        && fault_policy::healthy_clear_due(
            inputs.boot_phase,
            decision,
            now.saturating_sub(inputs.boot_start),
            freq,
        )
    {
        mark_healthy();
    }
    if decision == fault_policy::PetDecision::Pet {
        crate::drivers::wdt::pet();
        LAST_PET.store(now, Ordering::Relaxed);
    }
}

#[inline]
pub fn note_main_loop_progress(now_ticks: u64) {
    LAST_MAIN_LOOP.store(now_ticks, Ordering::Relaxed);
    pet_tick();
    if !HEALTHY_MARKED.load(Ordering::Relaxed) {
        let freq = crate::arch::aarch64::counter_frequency_hz();
        let up = now_ticks.saturating_sub(BOOT_START.load(Ordering::Relaxed));
        if freq != 0 && up >= fault_policy::HEALTHY_UPTIME_SECS.saturating_mul(freq) {
            mark_healthy();
        }
    }
}

fn mark_healthy() {
    HEALTHY_MARKED.store(true, Ordering::Relaxed);
    if STREAK.swap(0, Ordering::AcqRel) != 0 {
        scratch_write(ScratchWord::running(0).encode());
    }
}

/// C-SVC: `service_pump` reports progress made while core 0's loop is blocked.
pub fn note_checkpoint(source: fault_policy::ProgressSource, now_ticks: u64) {
    let _ = source;
    LAST_CHECKPOINT.store(now_ticks.max(1), Ordering::Relaxed);
    // Progress is proof of life: pet here too, not only from the timer IRQ
    // (which the 5B no-BL31 chain never delivers).
    pet_tick();
    // USB MTP final-review Important 2 (2026-11-16): a long job that only
    // reaches checkpoints (llm open / NPU staging, rec export copies) must
    // still drop OTG0's 5 V when the peripheral is swapped for a PC.
    // VBUS-off only, non-blocking, never takes usb_export (held by `rec
    // export` here) — see `usb_role_svc::safety_tick`.
    #[cfg(all(feature = "usb-mtp", feature = "board-orangepi-5b"))]
    crate::kernel::usb_role_svc::safety_tick();
}

/// kmain reached its main loop: from now on progress must be proven.
pub fn end_boot_phase(now_ticks: u64) {
    LAST_MAIN_LOOP.store(now_ticks, Ordering::Release);
    BOOT_PHASE.store(false, Ordering::Release);
    serror_init(&mut Uart::new());
}

static HEALTHY_MARKED: AtomicBool = AtomicBool::new(false);

/// Defined safe state for failures a reset cannot fix (HIPAA seed gate; a
/// boot loop).  Services are never started; the watchdog is petted from
/// here (a known state, not a hang); a status line repeats every 30 s so an
/// operator attaching later still sees why.  Exits only by power cycle or
/// reflash.  Review platform-boot-time-power-19.
pub fn safe_hold(cause: fault_policy::HoldCause) -> ! {
    crate::arch::aarch64::disable_interrupts();
    if let fault_policy::HoldCause::SeedGate = cause {
        let streak = STREAK.load(Ordering::Acquire);
        scratch_write(
            ScratchWord {
                reason: Some(ResetReason::SeedGate),
                streak,
            }
            .encode(),
        );
    }
    crate::kernel::key_hierarchy::seal_root_key_for_shutdown();
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let mut next_pet = 0u64;
    let mut next_msg = 0u64;
    loop {
        let now = crate::arch::aarch64::counter_value();
        if now >= next_pet {
            crate::drivers::wdt::pet();
            next_pet = now.saturating_add(freq);
        }
        if now >= next_msg {
            let mut uart = Uart::new();
            uart.write(b"nexusai: SAFE-HOLD cause=");
            uart.write(cause.as_str().as_bytes());
            match cause {
                fault_policy::HoldCause::SeedGate => {
                    uart.write_line(" — HIPAA mode requires a provisioned root seed; reflash a provisioned image (HANDBOOK: Fault response)");
                }
                fault_policy::HoldCause::BootLoop { last, streak } => {
                    uart.write(b" last=");
                    uart.write(last.as_str().as_bytes());
                    uart.write(b" streak=");
                    uart.write_dec(u32::from(streak));
                    uart.write_line(" — services not started; power-cycle to retry, or reflash (HANDBOOK: Fault response)");
                }
            }
            next_msg = now.saturating_add(30u64.saturating_mul(freq));
        }
        core::hint::spin_loop();
    }
}

/// Once, after the audit chain is up: audit why the previous boot ended
/// (review audit-logging-observability-09, platform-boot-time-power-v05,
/// reliability-resilience-v06).
pub fn emit_boot_audit(uart: &mut Uart, now_ticks: u64) {
    let cause = last_boot_cause();
    let streak = STREAK.load(Ordering::Acquire);
    let fault = cause.is_fault();
    let data_hash = u32::from(cause.to_u8())
        | (u32::from(streak) << 8)
        | ((HW_RST_RAW.load(Ordering::Relaxed) & 0xFFFF) << 16);
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::SystemReset,
        "system",
        if fault {
            crate::kernel::audit::AuditResult::Failure
        } else {
            crate::kernel::audit::AuditResult::Success
        },
        data_hash,
    );
    let detail = match boot_record() {
        Some(rec) => alloc::format!(
            "cause={} streak={} core={} esr=0x{:x} elr=0x{:x} far=0x{:x} line={} file_hash=0x{:08x}",
            cause.as_str(), streak, rec.core, rec.esr, rec.elr, rec.far, rec.line, rec.file_hash
        ),
        None => alloc::format!("cause={} streak={} record=none", cause.as_str(), streak),
    };
    crate::kernel::logging::log_security(
        now_ticks,
        "kernel",
        "previous-reset",
        "system",
        if fault {
            crate::kernel::logging::LogOutcome::Failure
        } else {
            crate::kernel::logging::LogOutcome::Info
        },
        &detail,
    );
    #[cfg(feature = "memory-agent")]
    {
        let pending = crate::kernel::memory_agent::pending_count();
        if pending > 0 {
            uart.write(b"nexusai: memory-agent: ");
            uart.write_dec(pending as u32);
            uart.write_line(" captured fault record(s) from earlier boots pending review (surfaced at the console)");
            crate::kernel::logging::log_security(
                now_ticks,
                "kernel",
                "fault-records-pending",
                "memory-agent",
                crate::kernel::logging::LogOutcome::Failure,
                &alloc::format!("pending={}", pending),
            );
        }
    }
    let _ = uart;
}
