//! Timelines: what the medical GUI's scenario format cannot express.
//!
//! A scenario (`.agents/nexusai/medical/scenarios/*.json`) describes vitals:
//! steady values, ramps, sensor faults.  Alarm tests also need beats and
//! breaths to stop, driver technical conditions, and key presses.  Those are
//! layered over a scenario from a separate file here, so nothing is added
//! under `.agents/nexusai/` (which would stale the agentic and KV seeds).
//!
//! ```json
//! {"events": [
//!   {"at_ms": 20000, "beats": false},
//!   {"at_ms": 25000, "breaths": false},
//!   {"at_ms": 15000, "tech": {"code": 2, "signal": "spo2", "active": true}, "mute": "spo2"},
//!   {"at_ms": 30000, "key": "audio_pause"},
//!   {"at_ms": 31000, "key": "confirm"}
//! ]}
//! ```
//!
//! `mute` / `unmute` stop and resume feeding a signal's measurements to the
//! core (a probe that is off measures nothing).

use crate::json_lite::{self, Value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Beats(bool),
    Breaths(bool),
    /// `signal` is a table signal id, or empty for none.
    Tech {
        code: u16,
        signal: String,
        active: bool,
    },
    Mute(String),
    Unmute(String),
    AudioPause,
    Confirm,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimedEvent {
    pub at_ms: u64,
    pub action: Action,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Timeline {
    /// Sorted by time.
    pub events: Vec<TimedEvent>,
}

fn number(v: &Value, what: &str) -> Result<u64, String> {
    let f = v.as_f32().ok_or(format!("{what} must be a number"))?;
    if f < 0.0 || f.fract() != 0.0 {
        return Err(format!("{what} must be a non-negative integer"));
    }
    Ok(f as u64)
}

impl Timeline {
    pub fn empty() -> Timeline {
        Timeline::default()
    }

    pub fn parse(json: &[u8]) -> Result<Timeline, String> {
        let text = core::str::from_utf8(json).map_err(|_| "timeline is not UTF-8".to_string())?;
        let root = json_lite::parse(text).map_err(|e| format!("timeline JSON: {e:?}"))?;
        let list = root
            .get("events")
            .and_then(Value::as_arr)
            .ok_or("timeline needs an \"events\" array")?;
        let mut events = Vec::new();
        for (i, e) in list.iter().enumerate() {
            let at_ms = number(
                e.get("at_ms").ok_or(format!("event {i}: at_ms missing"))?,
                "at_ms",
            )?;
            let before = events.len();
            let mut push = |action| events.push(TimedEvent { at_ms, action });
            if let Some(v) = e.get("beats") {
                push(Action::Beats(
                    v.as_bool()
                        .ok_or(format!("event {i}: beats must be true or false"))?,
                ));
            }
            if let Some(v) = e.get("breaths") {
                push(Action::Breaths(v.as_bool().ok_or(format!(
                    "event {i}: breaths must be true or false"
                ))?));
            }
            if let Some(t) = e.get("tech") {
                let code = number(
                    t.get("code")
                        .ok_or(format!("event {i}: tech.code missing"))?,
                    "tech.code",
                )?;
                push(Action::Tech {
                    code: u16::try_from(code)
                        .map_err(|_| format!("event {i}: tech.code too large"))?,
                    signal: t
                        .get("signal")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    active: t
                        .get("active")
                        .and_then(Value::as_bool)
                        .ok_or(format!("event {i}: tech.active must be true or false"))?,
                });
            }
            if let Some(v) = e.get("mute") {
                push(Action::Mute(
                    v.as_str()
                        .ok_or(format!("event {i}: mute must be a signal id"))?
                        .to_string(),
                ));
            }
            if let Some(v) = e.get("unmute") {
                push(Action::Unmute(
                    v.as_str()
                        .ok_or(format!("event {i}: unmute must be a signal id"))?
                        .to_string(),
                ));
            }
            if let Some(v) = e.get("key") {
                push(match v.as_str() {
                    Some("audio_pause") => Action::AudioPause,
                    Some("confirm") => Action::Confirm,
                    _ => {
                        return Err(format!(
                            "event {i}: key must be \"audio_pause\" or \"confirm\""
                        ))
                    }
                });
            }
            if events.len() == before {
                return Err(format!("event {i}: nothing to do"));
            }
        }
        events.sort_by_key(|e| e.at_ms);
        Ok(Timeline { events })
    }
}
