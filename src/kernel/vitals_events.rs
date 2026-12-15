//! Per-bed event log (2026-11-04, medical GUI phase 2a, Task 3).
//!
//! Anesthesia-record style events ("Induction", "Incision", a drug given):
//! a label and the monotonic millisecond stamp it was entered at.  Pure leaf
//! (`alloc` only) so `tests/medical_gui_tests.rs` mounts the REAL module.
//!
//! Events are display data (spec Global Constraints): nothing on screen is
//! computed from them except elapsed times (`case_timer`, countdowns).  The
//! log holds bed labels' events only, never patient identity.
//!
//! Bounded: `EVENT_CAP` events, the oldest dropped first, so an unattended
//! bed (or a scripted scenario looping all night) cannot grow the heap.  A
//! drop shifts 255 small structs - events arrive at human rates, so the
//! simpler contiguous `Vec` (which `events()` can hand out as one slice)
//! beats a ring here.
//!
//! Time uses `u32` wrapping arithmetic like `vitals_bus` (49.7-day wrap).

use alloc::string::String;
use alloc::vec::Vec;

pub const EVENT_CAP: usize = 256;
/// Label that starts the case clock; without one the first event does.
pub const CASE_START_LABEL: &str = "Induction";
/// Label that starts a `case_timer kind=tourniquet` (its newest entry).
pub const TOURNIQUET_LABEL: &str = "Tourniquet";
/// Label that starts a `case_timer kind=redose` (its newest entry).
pub const REDOSE_LABEL: &str = "Antibiotic";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub label: String,
    pub t_ms: u32,
}

pub struct EventLog {
    events: Vec<Event>,
}

impl Default for EventLog {
    fn default() -> Self {
        Self::new()
    }
}

impl EventLog {
    pub fn new() -> EventLog {
        EventLog { events: Vec::new() }
    }

    pub fn push(&mut self, label: &str, t_ms: u32) {
        if self.events.len() >= EVENT_CAP {
            self.events.remove(0);
        }
        self.events.push(Event {
            label: String::from(label),
            t_ms,
        });
    }

    /// Oldest first.
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// The first `Induction` still held, else the first event; `None` for an
    /// empty log (the case timer then shows `--:--`, never 00:00).
    pub fn case_start(&self) -> Option<u32> {
        self.events
            .iter()
            .find(|e| e.label == CASE_START_LABEL)
            .or_else(|| self.events.first())
            .map(|e| e.t_ms)
    }

    /// Stamp of the newest event with exactly this label.
    pub fn last(&self, label: &str) -> Option<u32> {
        self.events
            .iter()
            .rev()
            .find(|e| e.label == label)
            .map(|e| e.t_ms)
    }
}

/// An operator-entered label: 1..=24 printable ASCII characters (the same
/// 24-char cap as every other on-device name; the console font has every
/// printable ASCII glyph, so nothing turns into a notdef box on screen).
pub fn valid_label(label: &str) -> bool {
    (1..=24).contains(&label.len()) && label.bytes().all(|b| (0x20..0x7f).contains(&b))
}

/// `MM:SS` below an hour, `H:MM:SS` from there on.
fn clock(secs: u32) -> String {
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    if h == 0 {
        alloc::format!("{m:02}:{s:02}")
    } else {
        alloc::format!("{h}:{m:02}:{s:02}")
    }
}

/// Milliseconds from `start` to `now_ms`, wrapping; a start slightly in the
/// future (an event stamped a few ms after the caller sampled its clock,
/// phase 2a Task 6) reads 0, never ~49 days.
fn since_ms(start: u32, now_ms: u32) -> u32 {
    let d = now_ms.wrapping_sub(start);
    if d > u32::MAX / 2 {
        0
    } else {
        d
    }
}

/// Time since `start`; `--:--` when nothing started the clock.
pub fn elapsed_text(start: Option<u32>, now_ms: u32) -> String {
    match start {
        None => String::from("--:--"),
        Some(s) => clock(since_ms(s, now_ms) / 1000),
    }
}

/// Time left of a `seconds` countdown from `start`: `--:--` before it
/// started, `DUE` once it reaches 0 (never a negative or wrapped value).
pub fn countdown_text(start: Option<u32>, seconds: u32, now_ms: u32) -> String {
    let Some(s) = start else {
        return String::from("--:--");
    };
    let el = since_ms(s, now_ms) / 1000;
    if el >= seconds {
        String::from("DUE")
    } else {
        clock(seconds - el)
    }
}

/// Start of a `case_timer` of `kind` (phase 2a Task 6, 2026-11-04): `case`
/// = `case_start`, `tourniquet` = the newest `Tourniquet`, `redose` = the
/// newest `Antibiotic` (a re-inflation or a new dose restarts the clock);
/// `None` before any such event, or for an unknown kind.
pub fn timer_start(log: &EventLog, kind: &str) -> Option<u32> {
    match kind {
        "case" => log.case_start(),
        "tourniquet" => log.last(TOURNIQUET_LABEL),
        "redose" => log.last(REDOSE_LABEL),
        _ => None,
    }
}

/// `Next BP MM:SS` for an NIBP group whose last reading is `age_ms` old on
/// a `cycle_s` cycle; `--:--` before any reading, `DUE` once the cycle has
/// run out (a missed cycle never shows a negative time).
pub fn nibp_next_text(age_ms: Option<u32>, cycle_s: u32) -> String {
    let left = match age_ms {
        None => countdown_text(None, cycle_s, 0),
        Some(age) => countdown_text(Some(0), cycle_s, age),
    };
    alloc::format!("Next BP {left}")
}
