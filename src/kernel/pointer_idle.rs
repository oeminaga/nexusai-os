//! Idle-hide policy for the automatic GUI pointer (2026-11-07, operator: "the
//! cursor should only be visible when we move the mouse").  Pure leaf — no
//! hardware, no clock: the caller passes what it observed, so the rule is
//! host-testable.  A monitoring screen is looked at, not clicked, and a
//! stationary arrow sits on top of a waveform or a number.

/// The pointer is taken down this long after the mouse last moved.
pub const HIDE_AFTER_MS: u64 = 2_500;

/// What the caller does next with the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// First sample of a window: remember the position, draw nothing (a
    /// window never opens with the pointer on it).
    Baseline,
    /// The mouse moved: draw or move the pointer, restart the idle timer.
    Show,
    /// Shown and idle for `HIDE_AFTER_MS`: take the pointer down once.
    Hide,
    /// Nothing to do.
    Keep,
}

/// `first`: no position recorded yet for this window; `moved`: the position
/// differs from the last sample; `shown`: the pointer is currently up;
/// `idle_ms`: time since the mouse last moved.
pub fn step(first: bool, moved: bool, shown: bool, idle_ms: u64) -> Step {
    if first {
        Step::Baseline
    } else if moved {
        Step::Show
    } else if shown && idle_ms >= HIDE_AFTER_MS {
        Step::Hide
    } else {
        Step::Keep
    }
}
