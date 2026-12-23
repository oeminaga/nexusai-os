//! Keys still down from the screen before (pure leaf).
//!
//! A window closes on the PRESS of ESC (or ENTER on its Close button).  The
//! panel or window that opens next then met the queued or auto-repeated press
//! of that same key: Refine was cancelled with nobody choosing (2026-11-28),
//! and an NXUI window quit within a second of opening (2026-12-22,
//! QEMU-reproduced on the `sysinfo` template).  A new screen therefore ignores
//! a guarded key until the release of that key has been read.
//!
//! A panel guards EVERY key: `Y` answers the confirm prompt, so a `Y` held
//! from before must not (security review 2026-12-22).  An app window guards
//! the keys that act on it and keeps letters typed ahead for its fields.

/// ESC and ENTER (Linux codes): presses queued before a window are never
/// meant for it.
pub const CLOSING: [u16; 2] = [1, 28];
const SPACE: u16 = 57;

/// The keys an app window guards: the closing keys, and SPACE, which presses
/// the focused button.
pub fn window_guards(code: u16) -> bool {
    CLOSING.contains(&code) || code == SPACE
}

pub struct CarriedKeys {
    held: [u64; 4],
}

impl CarriedKeys {
    /// `guards` = which keys matter; `is_down` = the driver's held-key state
    /// when the new screen opens.
    pub fn new(guards: impl Fn(u16) -> bool, is_down: impl Fn(u16) -> bool) -> Self {
        let mut held = [0u64; 4];
        for code in (0..256u16).filter(|&c| guards(c) && is_down(c)) {
            held[usize::from(code / 64)] |= 1 << (code % 64);
        }
        Self { held }
    }

    pub fn holds(&self, code: u16) -> bool {
        self.held
            .get(usize::from(code / 64))
            .is_some_and(|w| w & (1 << (code % 64)) != 0)
    }

    fn forget(&mut self, code: u16) {
        if let Some(w) = self.held.get_mut(usize::from(code / 64)) {
            *w &= !(1 << (code % 64));
        }
    }

    /// Feed every key event in queue order; `true` = drop it.  The guard ends
    /// at the queued RELEASE, not when the driver says the key is up: repeat
    /// presses can still be waiting in front of that release.
    pub fn swallows(&mut self, code: u16, pressed: bool) -> bool {
        let was_held = self.holds(code);
        if !pressed {
            self.forget(code);
        }
        was_held
    }

    /// Call when the queue is empty: a key that is up by then counts from now
    /// on, also when its release was lost to a full queue.
    pub fn queue_empty(&mut self, is_down: impl Fn(u16) -> bool) {
        if self.held == [0; 4] {
            return;
        }
        for code in 0..256u16 {
            if self.holds(code) && !is_down(code) {
                self.forget(code);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ESC: u16 = 1;
    const KEY_Y: u16 = 21;

    #[test]
    fn repeats_queued_before_the_release_are_dropped() {
        let mut c = CarriedKeys::new(window_guards, |k| k == ESC);
        assert!(c.swallows(ESC, true));
        assert!(c.swallows(ESC, true));
        assert!(c.swallows(ESC, false));
        assert!(
            !c.swallows(ESC, true),
            "a new press after the release counts"
        );
    }

    #[test]
    fn a_held_y_never_answers_a_panel_but_stays_text_for_a_window() {
        let mut panel = CarriedKeys::new(|_| true, |k| k == KEY_Y);
        assert!(panel.swallows(KEY_Y, true));
        assert!(!panel.swallows(ESC, true), "ESC was up: it still cancels");
        assert!(panel.swallows(KEY_Y, false));
        assert!(!panel.swallows(KEY_Y, true));
        let mut window = CarriedKeys::new(window_guards, |k| k == KEY_Y);
        assert!(!window.swallows(KEY_Y, true));
    }

    #[test]
    fn the_whole_code_range_is_covered_and_out_of_range_passes() {
        let mut c = CarriedKeys::new(|_| true, |_| true);
        assert!(c.swallows(0, true) && c.swallows(255, true));
        assert!(!c.swallows(256, true) && !c.swallows(u16::MAX, false));
    }

    #[test]
    fn a_lost_release_does_not_block_the_key_for_good() {
        let mut c = CarriedKeys::new(window_guards, |k| k == ESC);
        c.queue_empty(|_| true);
        assert!(c.swallows(ESC, true), "still held");
        c.queue_empty(|_| false);
        assert!(!c.swallows(ESC, true));
    }
}
