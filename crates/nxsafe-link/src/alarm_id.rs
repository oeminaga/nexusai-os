//! Alarm ids: stable numbers the host keys on and the display token covers.
//!
//! They are derived, never assigned by hand, so the two ends cannot disagree:
//!
//! | Alarm | Id |
//! |---|---|
//! | asystole | 1 |
//! | apnea | 2 |
//! | limit `l` of signal `s` | `0x0100 + s * 16 + l` |
//! | technical `code` on signal `s` | `0x8000 + code * 256 + s + 1` |
//! | technical `code`, no signal | `0x8000 + code * 256` |
//!
//! Signal and limit indices are append-only (see the signal table), so an id
//! never changes meaning.  The ranges cannot collide while a signal has at
//! most 16 limits and the table at most 255 signals; the table test checks
//! the generated table for duplicates.

use crate::msg::SIGNAL_NONE;

pub const ASYSTOLE: u16 = 1;
pub const APNEA: u16 = 2;

pub fn limit(signal_idx: u16, limit_idx: u8) -> u16 {
    0x0100u16
        .wrapping_add(signal_idx.wrapping_mul(16))
        .wrapping_add(u16::from(limit_idx))
}

pub fn technical(code: u16, signal_idx: u16) -> u16 {
    let signal = if signal_idx == SIGNAL_NONE {
        0
    } else {
        signal_idx.wrapping_add(1)
    };
    0x8000u16
        .wrapping_add(code.wrapping_mul(256))
        .wrapping_add(signal)
}
