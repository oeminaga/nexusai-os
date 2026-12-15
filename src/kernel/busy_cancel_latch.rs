//! Ctrl-C / Ctrl-X latch for busy-console work — pure leaf (Plan D Task 4
//! e2e, 2026-11-26), host-tested in `tests/real_modules.rs`.
//!
//! While a command (or the scheduled cert check-in) runs, `https_client`'s
//! wait loops call `cli::poll()`, which DRAINS console input so a typed line
//! cannot run nested inside the request.  That drain used to discard Ctrl-C
//! too, so the cooperative cancel check (`cli::cooperative_busy_check_cancel`)
//! only saw a Ctrl-C that happened to land between two drains: in the first
//! QEMU run of `cert sync` against a stalled service, Ctrl-C was eaten every
//! time and the check-in ran until the service closed.  The drain now
//! records the cancel key here and the cancel check consumes it.  The latch
//! is cleared when the OUTERMOST busy scope starts, so a Ctrl-C pressed
//! during an earlier command that never checked for it cannot cancel the
//! next one.

use core::sync::atomic::{AtomicBool, Ordering};

pub struct BusyCancelLatch(AtomicBool);

impl BusyCancelLatch {
    pub const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    /// A byte drained while busy: Ctrl-C (0x03) or Ctrl-X (0x18) latch.
    pub fn note_drained_byte(&self, byte: u8) {
        if byte == 0x03 || byte == 0x18 {
            self.0.store(true, Ordering::Release);
        }
    }

    /// Consume a latched cancel (true once per key press).
    pub fn take(&self) -> bool {
        self.0.swap(false, Ordering::AcqRel)
    }

    /// The outermost busy scope begins: forget stale presses.
    pub fn clear(&self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Default for BusyCancelLatch {
    fn default() -> Self {
        Self::new()
    }
}

/// The console's latch (core 0: written by the busy drain, read by the
/// cooperative cancel check).
pub static BUSY_CANCEL: BusyCancelLatch = BusyCancelLatch::new();

/// Background-input overflow (cert-sync fix round 3, 2026-11-26, review
/// m-C; here because it is the same busy-console input path): the type-ahead queue
/// kept the FIRST bytes and dropped the rest, including the Enter, so the
/// head of a line sat at the prompt and the next Enter ran it truncated (a
/// pasted `writehex` ...).  The unfinished line is discarded whole: returns
/// how many trailing bytes of `queued` follow its last CR / LF (all of them
/// when there is none), and whether a terminator exists (none = the line
/// that was typed BEFORE the job, if any, is part of the cut line too).
pub fn unfinished_tail(queued: &[u8]) -> (usize, bool) {
    match queued.iter().rposition(|&b| b == b'\r' || b == b'\n') {
        Some(at) => (queued.len() - at - 1, true),
        None => (queued.len(), false),
    }
}
