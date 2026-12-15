//! The display token: how the MCU checks what the host says it drew.
//!
//! The MCU sends display-ready strings (`msg::Numerics`, `msg::AlarmState`).
//! The host computes this token over the exact strings it handed to the
//! renderer, after layout (how many alarm entries fitted, which numerics the
//! screen shows), and returns it in its `Heartbeat` with `alarms_shown` and
//! `shown_mask`.  The MCU computes the same function over what it sent; a
//! mismatch is the "wrong numbers on screen" technical alarm (spec 5.4).
//!
//! What it proves: the host's render path was given the right strings.  What
//! it does not prove: that the right pixels reached the panel.  That residual
//! risk is bounded by the MCU's own trusted display (spec section 9).
//!
//! Definition: CRC-32C over, for each of the first `alarms_shown` alarms in
//! order, `0xA1, alarm_id (LE), priority, text, 0x00`; then for each numeric
//! entry `i` whose bit `i` is set in `shown_mask`, in entry order,
//! `0xB1, signal_idx (LE), part, quality, text, 0x00, unit, 0x00`.  Strings
//! cannot contain 0x00 (control characters are refused on the wire), so the
//! terminators make field boundaries unambiguous.  Priority and quality are
//! included because the host picks the colour from them: an alarm drawn in
//! the wrong priority colour must not pass.
//!
//! THE TOKEN ALONE IS NOT THE CHECK.  It matches trivially when the host
//! reports that it showed nothing, so the MCU must also require, on every
//! heartbeat (sub-project 2):
//!
//! 1. `rendered_alarm_seq` and `rendered_block_seq` are the latest it sent
//!    (within the allowed lag);
//! 2. `alarms_shown >= min(count sent, the screen's alarm slots)`, and at
//!    least 1 whenever an alarm is active;
//! 3. `shown_mask` contains every numeric the active screen must show;
//! 4. `frame_counter` keeps advancing (a frozen GUI still heartbeats);
//! 5. only then, that the token equals its own.
//!
//! Any failure is the "display failure" / "wrong numbers on screen"
//! technical alarm of spec section 5.4.

use crate::crc::Crc32c;
use crate::msg::{AlarmEntry, NumericEntry};

/// `alarms_shown` beyond the slice is clamped; mask bits beyond the slice
/// are ignored.
pub fn display_token(
    alarms: &[AlarmEntry<'_>],
    alarms_shown: u8,
    numerics: &[NumericEntry<'_>],
    shown_mask: u16,
) -> u32 {
    let mut crc = Crc32c::new();
    for alarm in alarms.iter().take(usize::from(alarms_shown)) {
        crc.update(&[0xA1]);
        crc.update(&alarm.alarm_id.to_le_bytes());
        crc.update(&[alarm.priority]);
        crc.update(alarm.text.as_bytes());
        crc.update(&[0]);
    }
    for (i, numeric) in numerics.iter().enumerate().take(16) {
        if shown_mask & (1 << i) == 0 {
            continue;
        }
        crc.update(&[0xB1]);
        crc.update(&numeric.signal_idx.to_le_bytes());
        crc.update(&[numeric.part, numeric.quality]);
        crc.update(numeric.text.as_bytes());
        crc.update(&[0]);
        crc.update(numeric.unit.as_bytes());
        crc.update(&[0]);
    }
    crc.finish()
}
