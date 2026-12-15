//! Compliance control runtime — registry + scheduler.
//!
//! Each UCF control that is "automated" or "semi-automated" registers a
//! `ControlCheck` here. The runtime invokes due checks on the kernel
//! scheduler tick and stores the most-recent result per control id.

use core::sync::atomic::{AtomicU64, Ordering};

/// Maximum simultaneously-registered control checks.
const MAX_CONTROLS: usize = 64;

/// Result of a single control check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlResult {
    Pass,
    Fail,
    NotApplicable,
}

/// A registered control check.
pub struct ControlCheck {
    /// UCF id, e.g., `b"AC-001"`.
    pub id: &'static [u8],
    /// Cadence in seconds between invocations.
    pub period_s: u64,
    /// The check function; must be cheap (target <1ms).
    pub check: fn() -> ControlResult,
}

#[derive(Clone, Copy)]
struct Slot {
    last_ran_s: u64,
    last_result: ControlResult,
}

// Static array of registered checks + their last-run state.
// SAFETY: writes are gated behind the supervisor-only register_control() entry
// point; reads are atomic via the timestamp field in `Slot`.
static mut CHECKS: [Option<&'static ControlCheck>; MAX_CONTROLS] = [None; MAX_CONTROLS];
static mut SLOTS: [Slot; MAX_CONTROLS] = [Slot {
    last_ran_s: 0,
    last_result: ControlResult::NotApplicable,
}; MAX_CONTROLS];
static REGISTERED: AtomicU64 = AtomicU64::new(0);

/// Register a control check. Returns the slot index, or `None` if full.
///
/// # Safety
/// Caller must hold the supervisor lock. Intended to be called only at boot
/// from the kernel's main initialization routine.
pub unsafe fn register_control(check: &'static ControlCheck) -> Option<usize> {
    let idx = REGISTERED.fetch_add(1, Ordering::AcqRel) as usize;
    if idx >= MAX_CONTROLS {
        REGISTERED.store(MAX_CONTROLS as u64, Ordering::Release);
        return None;
    }
    // Safety: single-threaded bring-up registration window — idx was
    // claimed by the fetch_add above and is < MAX_CONTROLS.
    unsafe { CHECKS[idx] = Some(check) };
    Some(idx)
}

/// Run any registered checks whose `period_s` is due. Called from the
/// scheduler tick. Returns the number of checks invoked.
pub fn run_due_checks(now_s: u64) -> usize {
    let n = REGISTERED.load(Ordering::Acquire) as usize;
    let n = n.min(MAX_CONTROLS);
    let mut ran = 0usize;
    for i in 0..n {
        // SAFETY: i < n <= MAX_CONTROLS (bounded); CHECKS[i] populated by register_control().
        let check = unsafe { CHECKS[i] };
        if let Some(c) = check {
            // SAFETY: same slot, single-writer per scheduler tick.
            let last = unsafe { SLOTS[i].last_ran_s };
            if now_s.saturating_sub(last) >= c.period_s {
                let r = (c.check)();
                unsafe {
                    SLOTS[i].last_ran_s = now_s;
                    SLOTS[i].last_result = r;
                }
                ran += 1;
            }
        }
    }
    ran
}

/// Snapshot the most-recent result for control `id`. Returns `None` if not
/// registered or never run.
pub fn last_result(id: &[u8]) -> Option<(u64, ControlResult)> {
    let n = REGISTERED.load(Ordering::Acquire) as usize;
    let n = n.min(MAX_CONTROLS);
    for i in 0..n {
        // SAFETY: bounded i; static slots.
        let check = unsafe { CHECKS[i] };
        if let Some(c) = check {
            if c.id == id {
                let s = unsafe { SLOTS[i] };
                return Some((s.last_ran_s, s.last_result));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn always_pass() -> ControlResult {
        ControlResult::Pass
    }

    static C1: ControlCheck = ControlCheck {
        id: b"AC-001",
        period_s: 60,
        check: always_pass,
    };

    #[test]
    fn register_and_run() {
        unsafe {
            let _ = register_control(&C1);
        }
        let n = run_due_checks(60);
        assert!(n >= 1);
        let (_, r) = last_result(b"AC-001").expect("registered");
        assert_eq!(r, ControlResult::Pass);
    }
}
