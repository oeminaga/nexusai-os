//! Live-content markers (2026-11-26, cert-sync fix round 3, review I-A).
//!
//! A scheduled background job that holds core 0 inline (the trust-bundle
//! check-in: up to its 15 s budget plus DNS) freezes whatever the foreground
//! app draws.  Input idleness is no gate for that: a bedside monitor, an
//! endoscopy preview or a USB-share window is watched, not touched.  The
//! producers of live content stamp it here every time they serve a frame,
//! and the job's gate refuses to start while any stamp is fresh:
//!   * `Medical`  — `ui_engine::poll` with medical widgets (vitals, waveforms,
//!     the alarm bar, frame-backed imaging/video panes: `e.med.refresh`);
//!   * `Video`    — a running demo video stream (`ui_engine::poll`) or a camera
//!     / HDMI-in / UVC frame read from Python (`nexusai_cam_read`);
//!   * `UsbShare` — the USB-share / sign-in window (`ui_engine::poll`).
//!
//! Audio recording is a state, not a stamp (`audio_es8316`), and is read by
//! the gate itself.  `do_not_interrupt` is the app's own declaration
//! (`_gui.do_not_interrupt(True)`), cleared when the script that set it ends.
//!
//! A stamp is fresh for `FRESH_MS`: the frame loops stamp at least every
//! 100 ms (the idle-doze clamp), so a closed window stops counting within
//! seconds.  Lock-free atomics only — callable from any frame loop.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Medical = 0,
    Video = 1,
    UsbShare = 2,
}

const KINDS: [Kind; 3] = [Kind::Medical, Kind::Video, Kind::UsbShare];

/// How long one stamp counts as live content.
pub const FRESH_MS: u64 = 3_000;

static LAST_MS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static DO_NOT_INTERRUPT: AtomicBool = AtomicBool::new(false);

/// `kind` was served on screen just now.
pub fn mark(kind: Kind) {
    LAST_MS[kind as usize].store(
        crate::kernel::wallclock::monotonic_ms().max(1),
        Ordering::Relaxed,
    );
}

/// The first kind stamped within `FRESH_MS`, if any.
pub fn fresh() -> Option<Kind> {
    let now = crate::kernel::wallclock::monotonic_ms();
    KINDS.into_iter().find(|&kind| {
        let at = LAST_MS[kind as usize].load(Ordering::Relaxed);
        at != 0 && now.saturating_sub(at) < FRESH_MS
    })
}

/// The foreground app's own "do not interrupt me" switch.
pub fn set_do_not_interrupt(on: bool) {
    DO_NOT_INTERRUPT.store(on, Ordering::Release);
}

pub fn do_not_interrupt() -> bool {
    DO_NOT_INTERRUPT.load(Ordering::Acquire)
}
