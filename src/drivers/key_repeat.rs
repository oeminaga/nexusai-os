//! Software key auto-repeat (typematic) state machine.
//!
//! Pure leaf split out of `virtio_input.rs` (the same split as `key_char.rs`)
//! so the host suite can exercise the cadence logic directly: `virtio_input`
//! reaches MMIO and `crate::drivers::pci`, so it cannot be `#[path]`-included
//! into the test crate.
//!
//! Why this exists (2026-10-27): a USB boot-protocol keyboard sends one
//! interrupt report when a key goes down and then resends the *identical*
//! report while the key is held, so `usb_hid::diff_keyboard_report` emits
//! exactly one press event no matter how long the key is held.  QEMU's
//! virtio-keyboard likewise never emits `EV_KEY` value=2 repeat events -- repeat
//! is always the guest's job.  Without this tracker a held key (Backspace in
//! the console editor, arrows in `edit`) types exactly once.
//!
//! The driver side feeds every real key event through `on_key_event` and calls
//! `poll_due` from the input poll path; each `Some(code)` becomes one
//! synthesized *press* on the shared key ring, indistinguishable to consumers
//! from a real press.

/// Linux evdev codes that must never auto-repeat: the eight modifiers and the
/// three lock keys.  Repeating a modifier would corrupt the shift-state the
/// console reads via `is_key_down`, and a repeating Caps Lock would toggle
/// (well, re-latch) state the operator did not ask for.
const NON_REPEATABLE: [u16; 11] = [
    29,  // KEY_LEFTCTRL
    97,  // KEY_RIGHTCTRL
    42,  // KEY_LEFTSHIFT
    54,  // KEY_RIGHTSHIFT
    56,  // KEY_LEFTALT
    100, // KEY_RIGHTALT
    125, // KEY_LEFTGUI
    126, // KEY_RIGHTGUI
    58,  // KEY_CAPSLOCK
    69,  // KEY_NUMLOCK
    70,  // KEY_SCROLLLOCK
];

/// Whether a held key with this evdev code should auto-repeat.
pub fn is_repeatable(code: u16) -> bool {
    !NON_REPEATABLE.contains(&code)
}

/// Tracks at most one held key (the most recently pressed repeatable one,
/// matching desktop typematic behaviour) and decides when synthesized repeat
/// presses are due.  All time values are raw counter ticks; the caller
/// converts milliseconds via the counter frequency so behaviour is identical
/// on QEMU and RK3588.
pub struct KeyRepeat {
    /// Currently tracked (held, repeatable) key code.
    tracked: Option<u16>,
    /// Next tick at which a repeat press is due.
    next_tick: u64,
    /// Ticks from key-down to the first repeat (the typematic delay).
    delay_ticks: u64,
    /// Ticks between subsequent repeats (the typematic interval).
    interval_ticks: u64,
}

impl KeyRepeat {
    pub const fn new(delay_ticks: u64, interval_ticks: u64) -> Self {
        Self {
            tracked: None,
            next_tick: 0,
            delay_ticks,
            interval_ticks,
        }
    }

    /// Feed a real key event.  `now_ticks` is the current counter value.
    ///
    /// A press of a repeatable key starts (or switches) tracking; a press of
    /// the already-tracked code is a no-op so the synthesized repeat presses
    /// the driver emits do not reset the cadence.  Modifier/lock presses
    /// neither start nor steal tracking -- holding `a` and tapping Shift keeps
    /// repeating `a`.  Releasing the tracked key cancels repeat; releasing
    /// anything else (e.g. a modifier) leaves it running.
    pub fn on_key_event(&mut self, code: u16, pressed: bool, now_ticks: u64) {
        if pressed {
            if !is_repeatable(code) || self.tracked == Some(code) {
                return;
            }
            self.tracked = Some(code);
            self.next_tick = now_ticks.saturating_add(self.delay_ticks);
        } else if self.tracked == Some(code) {
            self.tracked = None;
        }
    }

    /// Returns the tracked code when a repeat press is due at `now_ticks`.
    ///
    /// `still_down` must reflect the driver's held-key bitmap for the tracked
    /// code; `false` clears tracking and returns `None` (lost-release guard:
    /// if a release event was ever dropped, repeat stops instead of typing
    /// forever).  At most one emission per call -- after a scheduling stall
    /// the missed intervals are skipped (`next_tick` catches up in one step)
    /// rather than bursting stale characters into the ring.
    pub fn poll_due(&mut self, now_ticks: u64, still_down: bool) -> Option<u16> {
        let code = self.tracked?;
        if !still_down {
            self.tracked = None;
            return None;
        }
        if now_ticks < self.next_tick {
            return None;
        }
        let interval = self.interval_ticks.max(1);
        let missed = (now_ticks - self.next_tick) / interval + 1;
        self.next_tick = self
            .next_tick
            .saturating_add(missed.saturating_mul(interval));
        Some(code)
    }

    /// The currently tracked key, if any (diagnostics only).
    pub fn tracked_key(&self) -> Option<u16> {
        self.tracked
    }

    /// (Re)set the cadence.  The driver constructs the static with zeroes and
    /// configures it lazily on first use, because the tick conversion needs
    /// `CNTFRQ_EL0` (a system-register read, not const-evaluable).
    pub fn configure(&mut self, delay_ticks: u64, interval_ticks: u64) {
        self.delay_ticks = delay_ticks;
        self.interval_ticks = interval_ticks;
    }
}
