//! Device behaviour rows: when to write one, and its text (2026-12-26).
//!
//! Pure leaf over `world_fact`; host tests in `tests/world_model_tests.rs`,
//! glue `world_device_svc.rs`, host reader `tools/device_model.py`.  These
//! rows are the data for a model of how the OS behaves while medical devices
//! connect, send and go silent.  The agent's own rows (`W1`,
//! `world_features`) are written per tool run and cannot show that.
//!
//! ```text
//! D1 ms=<boot ms> ev=<start|change|beat> | key=value key=value ...
//! ```
//!
//! Each row holds the whole state, so a lost row costs one step and never the
//! rest.  `start` begins a new sequence: nothing may be concluded across it.
//! Only bools, closed symbols and counts are written (PHI rule).

use super::world_fact::{Snapshot, Value};
use alloc::format;
use alloc::string::String;

pub const ROW_TAG: &str = "D1";
/// The state is looked at once a second, so this is also the shortest
/// distance between two rows.
pub const SAMPLE_MS: u64 = 1_000;
/// A row at least this often, or a quiet device could not be told from a
/// stopped recorder.
pub const BEAT_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Start,
    Change,
    Beat,
}

impl Event {
    pub fn label(self) -> &'static str {
        match self {
            Event::Start => "start",
            Event::Change => "change",
            Event::Beat => "beat",
        }
    }
}

/// Decides which samples become rows.
#[derive(Default)]
pub struct Recorder {
    last: Option<(u64, Snapshot)>,
}

impl Recorder {
    pub const fn new() -> Self {
        Self { last: None }
    }

    /// `Some` when this sample is to be written.  Counts alone never cause a
    /// row before the beat: they move all the time.
    pub fn step(&mut self, now_ms: u64, snap: &Snapshot) -> Option<Event> {
        let ev = match &self.last {
            None => Event::Start,
            Some((_, old)) if states_differ(old, snap) => Event::Change,
            Some((at, _)) if now_ms.saturating_sub(*at) >= BEAT_MS => Event::Beat,
            Some(_) => return None,
        };
        self.last = Some((now_ms, snap.clone()));
        Some(ev)
    }
}

fn is_state(v: &Value) -> bool {
    matches!(v, Value::Bool(_) | Value::Sym(_) | Value::Unknown)
}

fn states_differ(a: &Snapshot, b: &Snapshot) -> bool {
    let one_way = |x: &Snapshot, y: &Snapshot| {
        x.facts()
            .iter()
            .any(|f| is_state(&f.value) && y.get(&f.key) != Some(&f.value))
    };
    one_way(a, b) || one_way(b, a)
}

pub fn format_row(ms: u64, ev: Event, snap: &Snapshot) -> String {
    let mut s = format!("{ROW_TAG} ms={ms} ev={} |", ev.label());
    for f in snap.facts() {
        if matches!(f.value, Value::Text(_)) {
            continue;
        }
        s.push(' ');
        s.push_str(&f.key);
        s.push('=');
        f.value.render(&mut s);
    }
    s
}
