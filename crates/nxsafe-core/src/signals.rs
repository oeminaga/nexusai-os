//! What the core knows about each signal: its latest values, and whether it
//! is "armed".
//!
//! Arming is the operator's policy (spec section 9): a signal is expected
//! only after its first valid measurement, so a monitor with nothing attached
//! does not alarm at power-up.  Once armed, losing the signal is an alarm.
//! A deliberate disconnect is acknowledged with the AUDIO-PAUSE key, which
//! disarms the signal until it measures again.

use crate::{MAX_PARTS, MAX_SIGNALS};
use nxsafe_link::msg::{PART_NONE, QUALITY_OK};
use nxsafe_link::table::{Kind, Table};

#[derive(Clone, Copy)]
struct Part {
    value_x10: i32,
    quality: u8,
    seen: bool,
}

#[derive(Clone, Copy)]
struct Signal {
    armed: bool,
    disarmed: bool,
    last_ok_ms: u64,
    parts: [Part; MAX_PARTS],
}

const EMPTY: Signal = Signal {
    armed: false,
    disarmed: false,
    last_ok_ms: 0,
    parts: [Part {
        value_x10: 0,
        quality: 0,
        seen: false,
    }; MAX_PARTS],
};

pub struct Signals {
    signals: [Signal; MAX_SIGNALS],
}

impl Default for Signals {
    fn default() -> Self {
        Signals::new()
    }
}

/// Slot of a part inside a signal: a plain numeric uses slot 0.
fn slot(part: u8) -> usize {
    if part == PART_NONE {
        0
    } else {
        usize::from(part)
    }
}

impl Signals {
    pub fn new() -> Self {
        Signals {
            signals: [EMPTY; MAX_SIGNALS],
        }
    }

    /// Records one reading.  Readings for an unknown signal, a wave, or a
    /// part the signal does not have are ignored.  A reading with OK quality
    /// arms the signal and ends an operator disarm.
    pub fn measurement(
        &mut self,
        table: &Table,
        signal_idx: u16,
        part: u8,
        value_x10: i32,
        quality: u8,
        now_ms: u64,
    ) {
        let Some(def) = table.signal(signal_idx) else {
            return;
        };
        let valid_part = match def.kind {
            Kind::Numeric => part == PART_NONE,
            Kind::Group => usize::from(part) < def.parts.len().min(MAX_PARTS),
            Kind::Wave => false,
        };
        if !valid_part {
            return;
        }
        let Some(signal) = self.signals.get_mut(usize::from(signal_idx)) else {
            return;
        };
        let Some(p) = signal.parts.get_mut(slot(part)) else {
            return;
        };
        *p = Part {
            value_x10,
            quality,
            seen: true,
        };
        if quality == QUALITY_OK {
            signal.armed = true;
            signal.disarmed = false;
            signal.last_ok_ms = now_ms;
        }
    }

    /// Latest value and quality of a part; `None` if it was never measured.
    pub fn value(&self, signal_idx: u16, part: u8) -> Option<(i32, u8)> {
        let p = self
            .signals
            .get(usize::from(signal_idx))?
            .parts
            .get(slot(part))?;
        p.seen.then_some((p.value_x10, p.quality))
    }

    /// Expected to be measuring: armed and not disarmed by the operator.
    pub fn armed(&self, signal_idx: u16) -> bool {
        self.signals
            .get(usize::from(signal_idx))
            .is_some_and(|s| s.armed && !s.disarmed)
    }

    pub fn is_disarmed(&self, signal_idx: u16) -> bool {
        self.signals
            .get(usize::from(signal_idx))
            .is_some_and(|s| s.disarmed)
    }

    /// Time of the last OK reading, if the signal is armed.
    pub fn last_ok_ms(&self, signal_idx: u16) -> Option<u64> {
        let s = self.signals.get(usize::from(signal_idx))?;
        (s.armed && !s.disarmed).then_some(s.last_ok_ms)
    }

    /// The operator acknowledged that this signal is gone on purpose.
    pub fn disarm(&mut self, signal_idx: u16) {
        if let Some(s) = self.signals.get_mut(usize::from(signal_idx)) {
            s.disarmed = true;
        }
    }

    /// The driver reports the sensor back on.  An operator disarm ends here
    /// even if no valid reading follows: a reattached probe that measures
    /// nothing must raise the stale alarm, not stay silently unsupervised.
    /// The stale timer restarts now.
    pub fn reattach(&mut self, signal_idx: u16, now_ms: u64) {
        if let Some(s) = self.signals.get_mut(usize::from(signal_idx)) {
            if s.disarmed {
                s.disarmed = false;
                s.last_ok_ms = now_ms;
            }
        }
    }

    /// Ends an operator disarm without a numeric reading: used for the wave
    /// signals that carry beats and breaths, which have no numeric of their
    /// own.
    pub fn rearm(&mut self, signal_idx: u16) {
        if let Some(s) = self.signals.get_mut(usize::from(signal_idx)) {
            s.disarmed = false;
        }
    }
}
