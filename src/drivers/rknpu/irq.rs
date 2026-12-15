//! RKNPU2 IRQ-driven completion.
//!
//! Replaces the polling loop inside `Rk3588Npu::run_llm_q4_matvec`
//! with an event-driven wait.  Mirrors the Linux driver's
//! `rknpu_irq_handler` (in `rknpu_drv.c`): the ISR reads
//! `INT_RAW_STATUS`, writes it back to `INT_CLEAR` to ACK, and signals
//! a completion event.  Job submitters wait on that event with a
//! configurable timeout instead of spinning the CPU.
//!
//! This is the "frees CPU during NPU work" piece.  Without it,
//! the dispatching core spins reading a register and the scheduler
//! sees the core as busy; with it, the core enters WFE between IRQ
//! ticks and the scheduler can run other work (camera, FHIR, GUI,
//! agent runtime — exactly the medical-device-console workload mix
//! Orange Pi 5 is targeted at).

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::regs;

/// Latched completion event from the most recent IRQ.  Submitters
/// clear it before kicking a job, then wait for it to become true.
static IRQ_COMPLETION_LATCH: AtomicBool = AtomicBool::new(false);

/// Last `INT_RAW_STATUS` snapshot captured at ISR entry.  Lets the
/// submitter distinguish DONE from FAULT after waking.
static LAST_RAW_STATUS: AtomicU32 = AtomicU32::new(0);

/// Reset the completion latch.  Submitter calls this BEFORE
/// programming the MMIO registers so a stale latched IRQ from a
/// previous job doesn't immediately satisfy the new wait.
#[inline]
pub fn arm_completion_wait() {
    LAST_RAW_STATUS.store(0, Ordering::Release);
    IRQ_COMPLETION_LATCH.store(false, Ordering::Release);
}

/// ISR-side hook.  Captures `INT_RAW_STATUS`, ACKs by writing it
/// back to `INT_CLEAR`, and sets the completion latch.  Called from
/// `npu::handle_mmio_irq` when the GIC raises `NPU_IRQ_ID`.
///
/// Safe to call from interrupt context — no locks, no allocations.
pub fn isr_handle(base: usize) {
    // SAFETY: `base` is the NPU's MMIO BAR (set at probe time);
    // INT_RAW_STATUS and INT_CLEAR are device registers; volatile
    // reads/writes can race with the device but not with each other.
    unsafe {
        let raw = core::ptr::read_volatile((base + regs::INT_RAW_STATUS) as *const u32);
        if raw != 0 {
            // ACK by writing the same bits back to INT_CLEAR.
            core::ptr::write_volatile((base + regs::INT_CLEAR) as *mut u32, raw);
            LAST_RAW_STATUS.store(raw, Ordering::Release);
            IRQ_COMPLETION_LATCH.store(true, Ordering::Release);
            crate::arch::aarch64::signal_event();
        }
    }
}

/// Wait for the next IRQ-driven completion event.  Returns
/// `Ok(raw_status)` on success, `Err(())` on timeout.
///
/// The wait uses `wait_for_event()` (WFE) between checks, so the
/// dispatching core parks itself in low-power mode while the NPU
/// works.  The scheduler can run other work on the core's idle
/// slot via the timer-tick path.
///
/// `max_spins` bounds the loop so a wedged NPU doesn't park the
/// scheduler indefinitely — each spin is one WFE wake (timer or
/// IRQ), so this is roughly a wall-clock budget rather than a CPU
/// budget.  256 covers tens of milliseconds at typical timer rates,
/// enough for any single matvec.
pub fn wait_completion(max_spins: usize) -> Result<u32, ()> {
    for _ in 0..max_spins {
        if IRQ_COMPLETION_LATCH.load(Ordering::Acquire) {
            let raw = LAST_RAW_STATUS.load(Ordering::Acquire);
            // Latch is one-shot; clear so the next wait blocks until
            // the next IRQ.
            IRQ_COMPLETION_LATCH.store(false, Ordering::Release);
            return Ok(raw);
        }
        // Defence in depth (2026-09-22): callers are expected to check
        // `irqs_unmasked()` before choosing this path, but a WFE with IRQs
        // masked has NO wake source — not the NPU's SEV, not a timer tick —
        // and parks the core permanently, under every deadline its callers
        // maintain. Spin instead of parking when that is the case, so a new
        // caller in an unexpected context degrades to burning CPU rather
        // than freezing the boot at "staging npu weight caches".
        if crate::arch::aarch64::irqs_unmasked() {
            crate::arch::aarch64::wait_for_event();
        } else {
            core::hint::spin_loop();
        }
    }
    Err(())
}

/// Polling fallback for environments where the IRQ isn't wired
/// (single-core HVF, host tests, debug runs without GIC).  Spins on
/// `INT_RAW_STATUS` directly — burns CPU but doesn't depend on the
/// interrupt path.
///
/// Used by `job::submit_and_wait` when `wait_completion` returns
/// `Err(())` quickly (suggesting the IRQ never fired).
pub fn poll_completion(base: usize, max_iters: usize) -> Result<u32, ()> {
    // TIME-based deadline, not a raw iteration count.  Real matvecs at
    // 594 MHz range from ~5 ms (256×2048) to ~180 ms per classifier chunk
    // (8000×2048) to ~934 ms for the largest single geometry; an
    // iteration-count budget calibrated for the small ones silently
    // TIMES OUT the big ones (board 2026-07-04: `npu status` offloads
    // stuck at ~9 = only the small geometries completed, the rest fell
    // back to CPU → 0.10 tok/s).  A 3 s wall-clock cap covers every real
    // matvec with margin and still bounds a genuinely wedged job.
    let deadline_ticks = crate::arch::aarch64::counter_frequency_hz().saturating_mul(3);
    let start = crate::arch::aarch64::counter_value();
    let _ = max_iters; // superseded by the wall-clock deadline
    loop {
        if crate::arch::aarch64::counter_value().wrapping_sub(start) > deadline_ticks {
            break;
        }
        // Poll INT_STATUS (0x28), the MASKED status — the completion contract
        // per the GPL driver (`rknpu_irq_handler` + `rknpu_fuzz_status`):
        // done = the 0x300 DPU pair asserted (either bit; fuzz collapses the
        // 2-bit group).  INT_RAW_STATUS is NOT a completion source — its low
        // bits are per-unit done pairs that latch as each pipeline stage
        // finishes (CNA latches long before the DPU writes output), plus
        // sticky bits 30/31 outside the clear mask.  Accepting any raw bit
        // as "done" returns before the output exists in DRAM (the exact
        // all-zero-output failure this replaced).  Faults are timeout-only,
        // exactly like the GPL driver.
        // SAFETY: NPU MMIO BAR; volatile read.
        let status = unsafe { core::ptr::read_volatile((base + regs::INT_STATUS) as *const u32) };
        if status & regs::DPU_DONE_MASK != 0 {
            // Capture raw cause bits BEFORE the ACK/clear for telemetry.
            let raw =
                unsafe { core::ptr::read_volatile((base + regs::INT_RAW_STATUS) as *const u32) };
            LAST_RAW_STATUS.store(raw, Ordering::Release);
            // SAFETY: NPU MMIO BAR; volatile write.
            unsafe {
                core::ptr::write_volatile(
                    (base + regs::INT_CLEAR) as *mut u32,
                    regs::INT_CLEAR_ALL,
                );
            }
            return Ok(status);
        }
    }
    // Timeout: latch the raw snapshot so diagnostics can see which pipeline
    // units DID finish (e.g. CNA-done with no DPU-done = stalled mid-pipe).
    // Deliberately do NOT clear interrupt state — leave it for `npu regdump`;
    // the next submit's INT_CLEAR_ALL + pre-submit reset pulse starts clean.
    let raw = unsafe { core::ptr::read_volatile((base + regs::INT_RAW_STATUS) as *const u32) };
    LAST_RAW_STATUS.store(raw, Ordering::Release);
    Err(())
}

/// Last raw interrupt status captured by either IRQ ISR or polling completion.
#[inline]
pub fn last_raw_status() -> u32 {
    LAST_RAW_STATUS.load(Ordering::Acquire)
}

/// Record a raw status snapshot from polling code that times out before an
/// IRQ-driven completion path runs.
#[inline]
pub fn record_raw_status(raw: u32) {
    LAST_RAW_STATUS.store(raw, Ordering::Release);
}
