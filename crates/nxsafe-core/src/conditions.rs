//! Which alarm conditions hold right now.
//!
//! This module only answers "is the cause present"; what an alarm then does
//! (latch, sound, pause) is `alarms`.  The conditions:
//!
//! - **Limit**: an armed signal with OK quality, not stale, outside an
//!   enabled limit for at least `limit_delay_ms`.  Comparisons are strict, as
//!   in the kernel's `vitals_bus::violation`: a value exactly on a limit is
//!   in range.
//! - **Stale** (numeric and group signals): armed, but no OK reading for the
//!   signal's `stale_ms`.  A stale signal raises no limit alarm: its last
//!   value is no longer a measurement.
//! - **Asystole**: a beat has been seen at some point, the leads are on, and
//!   no beat for `asystole_ms`.  With the leads off the lead-off alarm is
//!   raised instead (a flat line with no electrodes is not asystole), and the
//!   moment they are back on the timer restarts: supervision survives a
//!   lead-off.  It must: a patient who arrests while a lead is loose produces
//!   no beat to "re-arm" anything (final review, 2026-11-17).
//! - **Apnea**: the same with breaths and the breath source's sensor.
//! - **Technical** conditions reported by drivers, passed through, except
//!   sensor conditions of a signal the operator disarmed.

use crate::signals::Signals;
use crate::{MAX_LIMITS, MAX_SIGNALS, MAX_TECH_SLOTS};
use nxsafe_link::msg::{
    PART_NONE, QUALITY_OK, SIGNAL_NONE, TECH_LEAD_OFF, TECH_LOW_PERFUSION, TECH_MAX,
    TECH_MODULE_FAULT, TECH_SENSOR_OFF, TECH_STALE_SIGNAL,
};
use nxsafe_link::table::{Kind, Table};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    Limit {
        signal_idx: u16,
        limit_idx: u8,
        low: bool,
        value_x10: i32,
        limit_x10: i32,
    },
    Asystole,
    Apnea,
    Technical {
        code: u16,
        signal_idx: u16,
    },
}

/// The adjustable part of one limit (settings own the storage).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitValue {
    pub lo_x10: Option<i32>,
    pub hi_x10: Option<i32>,
    pub enabled: bool,
}

/// Limit values in flattened table order: every limit of signal 0, then of
/// signal 1, and so on.  Limits beyond `MAX_LIMITS` are not representable
/// (the generator's table is far below it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitValues {
    values: [LimitValue; MAX_LIMITS],
    len: usize,
}

const NO_LIMIT: LimitValue = LimitValue {
    lo_x10: None,
    hi_x10: None,
    enabled: false,
};

impl LimitValues {
    /// The table's defaults, all enabled.
    pub fn from_table(table: &Table) -> Self {
        let mut out = LimitValues {
            values: [NO_LIMIT; MAX_LIMITS],
            len: 0,
        };
        for def in table.signals.iter().flat_map(|s| s.limits.iter()) {
            let Some(slot) = out.values.get_mut(out.len) else {
                break;
            };
            *slot = LimitValue {
                lo_x10: def.lo_x10,
                hi_x10: def.hi_x10,
                enabled: true,
            };
            out.len += 1;
        }
        out
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, k: usize) -> Option<LimitValue> {
        if k < self.len {
            self.values.get(k).copied()
        } else {
            None
        }
    }

    pub fn set(&mut self, k: usize, v: LimitValue) {
        if k < self.len {
            if let Some(slot) = self.values.get_mut(k) {
                *slot = v;
            }
        }
    }
}

/// Flattened index of limit `limit_idx` of signal `signal_idx`.
pub fn limit_index(table: &Table, signal_idx: u16, limit_idx: u8) -> Option<usize> {
    let def = table.signal(signal_idx)?;
    if usize::from(limit_idx) >= def.limits.len() {
        return None;
    }
    let before: usize = table
        .signals
        .iter()
        .take(usize::from(signal_idx))
        .map(|s| s.limits.len())
        .sum();
    let k = before + usize::from(limit_idx);
    (k < MAX_LIMITS).then_some(k)
}

#[derive(Clone, Copy)]
struct TechFlag {
    code: u16,
    signal_idx: u16,
    active: bool,
}

/// Beat or breath supervision.
#[derive(Clone, Copy)]
struct Rhythm {
    /// An event has been seen at least once.
    armed: bool,
    last_ms: u64,
    /// The sensor was off at the last evaluation.
    off: bool,
}

const UNARMED: Rhythm = Rhythm {
    armed: false,
    last_ms: 0,
    off: false,
};

impl Rhythm {
    fn event(&mut self, now_ms: u64) {
        self.armed = true;
        self.last_ms = now_ms;
    }

    /// True when an armed source with its sensor on has been silent for
    /// `timeout_ms`.  While the sensor is off (or the operator disarmed the
    /// source) nothing is overdue; when it comes back the silence is timed
    /// from that moment.  Once armed, a rhythm stays armed.
    fn overdue(&mut self, sensor_off: bool, timeout_ms: u32, now_ms: u64) -> bool {
        if sensor_off {
            self.off = true;
            return false;
        }
        if self.off {
            self.off = false;
            self.last_ms = now_ms;
        }
        self.armed && now_ms.saturating_sub(self.last_ms) >= u64::from(timeout_ms)
    }
}

pub struct Conditions {
    beats: Rhythm,
    breaths: Rhythm,
    tech: [TechFlag; MAX_TECH_SLOTS],
    /// More driver conditions than slots: reported as a module fault, never
    /// dropped silently.
    tech_overflow: bool,
    /// When each limit's current violation began.
    limit_since: [Option<u64>; MAX_LIMITS],
}

impl Default for Conditions {
    fn default() -> Self {
        Conditions::new()
    }
}

impl Conditions {
    pub fn new() -> Self {
        Conditions {
            beats: UNARMED,
            breaths: UNARMED,
            tech: [TechFlag {
                code: 0,
                signal_idx: SIGNAL_NONE,
                active: false,
            }; MAX_TECH_SLOTS],
            tech_overflow: false,
            limit_since: [None; MAX_LIMITS],
        }
    }

    pub fn beat(&mut self, now_ms: u64) {
        self.beats.event(now_ms);
    }

    pub fn breath(&mut self, now_ms: u64) {
        self.breaths.event(now_ms);
    }

    /// A driver reports a technical condition starting or ending.  Unknown
    /// codes are ignored, and so is a signal index no table can have: it
    /// would wrap the derived alarm id onto another alarm's.
    pub fn technical(&mut self, code: u16, signal_idx: u16, active: bool) {
        if !(TECH_LEAD_OFF..=TECH_MAX).contains(&code) {
            return;
        }
        if signal_idx != SIGNAL_NONE && usize::from(signal_idx) >= MAX_SIGNALS {
            return;
        }
        if let Some(flag) = self
            .tech
            .iter_mut()
            .find(|f| f.code == code && f.signal_idx == signal_idx)
        {
            flag.active = active;
            return;
        }
        if !active {
            return;
        }
        match self.tech.iter_mut().find(|f| !f.active) {
            Some(free) => {
                *free = TechFlag {
                    code,
                    signal_idx,
                    active: true,
                }
            }
            None => self.tech_overflow = true,
        }
    }

    fn tech_active(&self, code: u16, signal_idx: u16) -> bool {
        self.tech
            .iter()
            .any(|f| f.active && f.code == code && f.signal_idx == signal_idx)
    }

    /// Calls `f` once for every condition that holds at `now_ms`.
    pub fn evaluate(
        &mut self,
        table: &Table,
        signals: &Signals,
        limits: &LimitValues,
        now_ms: u64,
        f: &mut dyn FnMut(Cause),
    ) {
        let clinical = &table.clinical;
        let mut k = 0usize;
        for (s, def) in table.signals.iter().enumerate() {
            let Ok(signal_idx) = u16::try_from(s) else {
                break;
            };
            let numeric = matches!(def.kind, Kind::Numeric | Kind::Group);
            let stale = numeric
                && signals
                    .last_ok_ms(signal_idx)
                    .is_some_and(|t| now_ms.saturating_sub(t) > u64::from(def.stale_ms));
            if stale {
                f(Cause::Technical {
                    code: TECH_STALE_SIGNAL,
                    signal_idx,
                });
            }
            for (l, limit) in def.limits.iter().enumerate() {
                let index = k;
                k += 1;
                let Some(since) = self.limit_since.get_mut(index) else {
                    continue;
                };
                let violated = match (limits.get(index), signals.value(signal_idx, limit.part)) {
                    (Some(v), Some((value, QUALITY_OK)))
                        if v.enabled && !stale && signals.armed(signal_idx) =>
                    {
                        match (v.lo_x10, v.hi_x10) {
                            (Some(lo), _) if value < lo => Some((true, value, lo)),
                            (_, Some(hi)) if value > hi => Some((false, value, hi)),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                let Some((low, value_x10, limit_x10)) = violated else {
                    *since = None;
                    continue;
                };
                let began = *since.get_or_insert(now_ms);
                if now_ms.saturating_sub(began) >= u64::from(clinical.limit_delay_ms) {
                    f(Cause::Limit {
                        signal_idx,
                        limit_idx: u8::try_from(l).unwrap_or(u8::MAX),
                        low,
                        value_x10,
                        limit_x10,
                    });
                }
            }
        }

        let leads_off = self.tech_active(TECH_LEAD_OFF, clinical.beat_source)
            || signals.is_disarmed(clinical.beat_source);
        if self.beats.overdue(leads_off, clinical.asystole_ms, now_ms) {
            f(Cause::Asystole);
        }
        let breath_sensor_off = self.tech_active(TECH_SENSOR_OFF, clinical.breath_source)
            || signals.is_disarmed(clinical.breath_source);
        if self
            .breaths
            .overdue(breath_sensor_off, clinical.apnea_ms, now_ms)
        {
            f(Cause::Apnea);
        }

        for flag in self.tech.iter().filter(|flag| flag.active) {
            let sensor_condition = matches!(
                flag.code,
                TECH_LEAD_OFF | TECH_SENSOR_OFF | TECH_LOW_PERFUSION
            );
            if sensor_condition
                && flag.signal_idx != SIGNAL_NONE
                && signals.is_disarmed(flag.signal_idx)
            {
                continue;
            }
            f(Cause::Technical {
                code: flag.code,
                signal_idx: flag.signal_idx,
            });
        }
        if self.tech_overflow {
            f(Cause::Technical {
                code: TECH_MODULE_FAULT,
                signal_idx: SIGNAL_NONE,
            });
        }
    }
}

// `PART_NONE` is the part of a plain numeric's limit; re-exported for callers
// that build causes by hand.
pub const NO_PART: u8 = PART_NONE;
