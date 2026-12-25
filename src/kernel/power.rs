//! Scheduled power actions (`reboot` / `shutdown`).
//!
//! 2026-09-29 (FAULT): the SP805 "watchdog" that lived here is gone.  It was
//! never armed (no caller), and its base `0x0901_0000` is the PL031 RTC on QEMU
//! virt (qemu hw/arm/virt.c `VIRT_RTC` — arming it would have written RTCLR)
//! and plain DRAM on RK3588.  The real watchdogs are `drivers::wdt`, owned by
//! `kernel::fault`.  `reboot` goes through `kernel::fault::safe_reset(Operator)`,
//! which persists the reason and uses the reset path proven on the target;
//! the 2026-09-14 reset_va/bl31_map/psci-version probes were retired after
//! a932dda root-caused the SMC abort (BL31 carve-out mapped at EL1).

use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use crate::kernel::psci;

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum PowerAction {
    None = 0,
    Shutdown = 1,
    Reboot = 2,
}

static ACTION: AtomicU8 = AtomicU8::new(PowerAction::None as u8);
static DEADLINE_TICKS: AtomicU64 = AtomicU64::new(0);

pub fn schedule_shutdown(delay_ticks: u64) {
    let now = crate::arch::aarch64::counter_value();
    DEADLINE_TICKS.store(now + delay_ticks, Ordering::Release);
    ACTION.store(PowerAction::Shutdown as u8, Ordering::Release);
}

pub fn schedule_reboot(delay_ticks: u64) {
    let now = crate::arch::aarch64::counter_value();
    DEADLINE_TICKS.store(now + delay_ticks, Ordering::Release);
    ACTION.store(PowerAction::Reboot as u8, Ordering::Release);
}

pub fn cancel() {
    ACTION.store(PowerAction::None as u8, Ordering::Release);
}

/// Main-loop hook: fire a scheduled action once its deadline passes.
pub fn poll() {
    let action_raw = ACTION.load(Ordering::Acquire);
    if action_raw == PowerAction::None as u8 {
        return;
    }
    if crate::arch::aarch64::counter_value() < DEADLINE_TICKS.load(Ordering::Acquire) {
        return;
    }
    keep_rows();
    match action_raw {
        1 => shutdown_now(),
        2 => crate::kernel::fault::safe_reset(crate::kernel::fault_policy::ResetReason::Operator),
        _ => {}
    }
}

/// What waits for a file in `/var/log` would be gone (2026-12-24).  Only here,
/// for a planned action from the main loop, where a file write is legal: a panic
/// or watchdog reset never waits for the medium.
fn keep_rows() {
    crate::kernel::refusal_svc::end();
    // Before the audit queue: it adds rows there.
    crate::kernel::interaction_svc::flush(usize::MAX);
    crate::kernel::audit::flush_before_power_off();
    crate::kernel::logging::flush_pending_limited(usize::MAX);
    crate::kernel::console_log::flush_pending_limited(usize::MAX);
}

fn shutdown_now() {
    let mut uart = crate::drivers::uart::Uart::new();
    // PSCI SYSTEM_OFF needs an EL3 runtime.  The image-orangepi-5b-llm
    // chain has none (the skeleton ERETs straight into the kernel), and an
    // SMC there has no handler — refuse instead of hanging (review
    // platform-boot-time-power-07: `shutdown` was as unverified as `reboot`).
    #[cfg(feature = "soc-rk3588")]
    if !crate::kernel::fault::bl31_resident() {
        uart.write_line(
            "nexusai: shutdown unsupported on this boot chain (no resident BL31 for PSCI SYSTEM_OFF); use `reboot`, or remove power",
        );
        ACTION.store(PowerAction::None as u8, Ordering::Release);
        return;
    }
    crate::kernel::fault::prepare_power_off();
    uart.write_line("nexusai: system power off now");
    uart.flush_tx();
    psci::system_off();
}
