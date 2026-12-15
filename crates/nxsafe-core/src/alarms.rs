//! What an alarm does once its cause exists: the state machine, the audio
//! pause, and what must sound and light.
//!
//! Behaviour (operator policy, spec section 9; IEC 60601-1-8 terms):
//!
//! - A cause that starts to hold makes an `Active`, unacknowledged alarm.
//! - When the cause ends, a high-priority alarm that was never acknowledged
//!   becomes `Latched` (if the table says high alarms latch): it keeps
//!   sounding, so a short lethal event is not missed by someone out of the
//!   room.  Every other alarm ends.
//! - The AUDIO-PAUSE key, when no pause is running and something is active:
//!   acknowledges every active alarm, clears every latched one, and pauses
//!   audio for the table's pause duration.  With only latched alarms it
//!   clears them and starts no pause.  During a pause it ends the pause and
//!   does nothing else.
//! - A new alarm ends the pause at once.
//! - Lamps are never paused.  Equipment failure is never paused either: it
//!   sounds at high priority through a pause.
//! - Host-origin technical alarms (display failure, link errors, catalog
//!   mismatch) stand OUTSIDE the pause.  They are raised by what the host
//!   does; if they could end a pause, or if acknowledging them could start
//!   one, a host could change what a key press does to physiological alarms
//!   (spec G3, "nothing the host sends can change an alarm").  So they never
//!   end a pause, a pause does not silence them, a key press acknowledges
//!   them (which silences them until they clear), and the rest of the key's
//!   logic runs on the other alarms exactly as if they were not there.
//!
//! Output is the desired STATE (which priority sounds, which lamps are on).
//! Tone bursts and flash rates are the drivers' job.
//!
//! Each evaluation pass is `begin`, one `hold` per cause that holds, `end`.

use crate::conditions::Cause;
use crate::{MAX_LIMITS, MAX_SIGNALS, MAX_TECH_SLOTS};
use nxsafe_link::alarm_id;
use nxsafe_link::msg::{
    PRIO_HIGH, PRIO_LOW, PRIO_MEDIUM, SIGNAL_NONE, TECH_CATALOG_MISMATCH, TECH_DISPLAY_FAIL,
    TECH_LEAD_OFF, TECH_LINK_ERRORS, TECH_SELF_TEST_FAIL, TECH_SENSOR_OFF,
};
use nxsafe_link::table::Table;

/// Every limit, asystole, apnea, every driver technical slot, a stale alarm
/// per signal, and the core's own technical alarms.
pub const MAX_ALARMS: usize = MAX_LIMITS + 2 + MAX_TECH_SLOTS + MAX_SIGNALS + 8;

/// How many signals one key press can disarm.
pub const MAX_DISARM: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Active,
    Latched,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alarm {
    pub id: u16,
    pub signal_idx: u16,
    /// 1 low, 2 medium, 3 high.
    pub prio: u8,
    pub phase: Phase,
    pub acknowledged: bool,
    pub technical: bool,
    pub onset_ms: u64,
    /// When it was acknowledged (meaningful while `acknowledged`).
    pub ack_ms: u64,
    pub cause: Cause,
    held: bool,
}

impl Alarm {
    /// A free slot; also a filler for output arrays.
    pub const EMPTY: Alarm = Alarm {
        id: 0,
        signal_idx: SIGNAL_NONE,
        prio: 0,
        phase: Phase::Active,
        acknowledged: false,
        technical: false,
        onset_ms: 0,
        ack_ms: 0,
        cause: Cause::Asystole,
        held: false,
    };

    fn used(&self) -> bool {
        self.id != 0
    }

    /// Raised by the host's behaviour, not by the patient or the sensors.
    pub fn host_origin(&self) -> bool {
        matches!(
            self.cause,
            Cause::Technical {
                code: TECH_DISPLAY_FAIL | TECH_LINK_ERRORS | TECH_CATALOG_MISMATCH,
                ..
            }
        )
    }

    fn equipment_failure(&self) -> bool {
        matches!(
            self.cause,
            Cause::Technical {
                code: TECH_SELF_TEST_FAIL,
                ..
            }
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Annunciation {
    /// Priority that must sound now, if any.
    pub audio: Option<u8>,
    pub lamp_high: bool,
    pub lamp_medium: bool,
    pub lamp_low: bool,
    pub equipment_failure: bool,
    pub audio_paused: bool,
    /// The part of `audio` owed to alarms the host cannot raise (everything
    /// but host-origin alarms).  Nothing a host sends may change it.
    pub audio_own: Option<u8>,
}

/// Signals the operator declared gone on purpose by acknowledging their
/// sensor alarm while the signal was absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyOutcome {
    pub disarm: [u16; MAX_DISARM],
    pub disarm_len: u8,
}

pub struct Alarms {
    slots: [Alarm; MAX_ALARMS],
    pause_until_ms: Option<u64>,
    changed: bool,
    seq: u32,
}

impl Default for Alarms {
    fn default() -> Self {
        Alarms::new()
    }
}

fn describe(table: &Table, cause: Cause) -> (u16, u16, u8, bool) {
    let c = &table.clinical;
    match cause {
        Cause::Limit {
            signal_idx,
            limit_idx,
            ..
        } => {
            let prio = table
                .signal(signal_idx)
                .and_then(|s| s.limits.get(usize::from(limit_idx)))
                .map_or(PRIO_MEDIUM, |l| l.prio as u8);
            (
                alarm_id::limit(signal_idx, limit_idx),
                signal_idx,
                prio,
                false,
            )
        }
        Cause::Asystole => (
            alarm_id::ASYSTOLE,
            c.beat_source,
            c.asystole_prio as u8,
            false,
        ),
        Cause::Apnea => (alarm_id::APNEA, c.breath_source, c.apnea_prio as u8, false),
        Cause::Technical { code, signal_idx } => (
            alarm_id::technical(code, signal_idx),
            signal_idx,
            table.tech(code).map_or(PRIO_LOW, |t| t.prio as u8),
            true,
        ),
    }
}

impl Alarms {
    pub fn new() -> Self {
        Alarms {
            slots: [Alarm::EMPTY; MAX_ALARMS],
            pause_until_ms: None,
            changed: false,
            seq: 0,
        }
    }

    /// Starts an evaluation pass.
    pub fn begin(&mut self) {
        self.changed = false;
        for a in self.slots.iter_mut() {
            a.held = false;
        }
    }

    /// The cause holds in this pass.
    pub fn hold(&mut self, table: &Table, cause: Cause, now_ms: u64) {
        let (id, signal_idx, prio, technical) = describe(table, cause);
        if id == 0 {
            return; // 0 marks a free slot; no real alarm has it
        }
        if let Some(a) = self.slots.iter_mut().find(|a| a.used() && a.id == id) {
            a.held = true;
            if a.phase == Phase::Latched {
                // The cause is back: a new event, to be acknowledged again.
                a.phase = Phase::Active;
                a.acknowledged = false;
                a.onset_ms = now_ms;
                if !a.host_origin() {
                    self.pause_until_ms = None;
                }
                self.changed = true;
            }
            if a.cause != cause {
                a.cause = cause; // the value in its text moved
                self.changed = true;
            }
            return;
        }
        // Slots cover every possible alarm (see MAX_ALARMS), so a free one
        // always exists; if that ever failed the cause is simply held again
        // on the next pass.
        if let Some(free) = self.slots.iter_mut().find(|a| !a.used()) {
            *free = Alarm {
                id,
                signal_idx,
                prio,
                phase: Phase::Active,
                acknowledged: false,
                technical,
                onset_ms: now_ms,
                ack_ms: 0,
                cause,
                held: true,
            };
            if !free.host_origin() {
                self.pause_until_ms = None; // a new alarm ends the pause
            }
            self.changed = true;
        }
    }

    /// Closes the pass: alarms whose cause no longer holds end or latch, and
    /// an expired pause ends.  Returns whether anything the host shows
    /// changed.
    pub fn end(&mut self, table: &Table, now_ms: u64) -> bool {
        let latch_high = table.clinical.latch_high;
        for a in self.slots.iter_mut().filter(|a| a.used() && !a.held) {
            if a.phase != Phase::Active {
                continue; // latched: waits for the key
            }
            if a.prio == PRIO_HIGH && latch_high && !a.acknowledged {
                a.phase = Phase::Latched;
            } else {
                *a = Alarm::EMPTY;
            }
            self.changed = true;
        }
        if self.pause_until_ms.is_some_and(|until| now_ms >= until) {
            self.pause_until_ms = None;
            self.changed = true;
        }
        // A host-origin alarm's acknowledgement lasts one pause duration and
        // then it sounds again, like the other alarms do when the pause ends.
        // Otherwise one press would silence a dead display for good.
        let pause_ms = u64::from(table.clinical.pause_duration_s).saturating_mul(1000);
        for a in self
            .slots
            .iter_mut()
            .filter(|a| a.used() && a.host_origin() && a.acknowledged)
        {
            if now_ms.saturating_sub(a.ack_ms) >= pause_ms {
                a.acknowledged = false;
                self.changed = true;
            }
        }
        if self.changed {
            self.seq = self.seq.wrapping_add(1);
        }
        self.changed
    }

    /// The hardware AUDIO-PAUSE key.  The outcome lists the signals whose
    /// sensor the DRIVER reports off (lead-off, sensor-off) and whose alarm
    /// this press acknowledged: the operator took them off on purpose, and
    /// they are disarmed until the sensor is back.  A signal that is only
    /// stale (a probe on the patient reading badly) is never disarmed.
    pub fn audio_pause_key(&mut self, table: &Table, now_ms: u64) -> KeyOutcome {
        let mut out = KeyOutcome {
            disarm: [SIGNAL_NONE; MAX_DISARM],
            disarm_len: 0,
        };
        // Host-origin alarms first, and separately: acknowledged whatever
        // else the press does, and never counted below.
        let mut host_acked = false;
        for a in self
            .slots
            .iter_mut()
            .filter(|a| a.used() && a.host_origin() && !a.acknowledged)
        {
            a.acknowledged = true;
            a.ack_ms = now_ms;
            host_acked = true;
        }
        if self.pause_until_ms.is_some_and(|until| now_ms < until) {
            self.pause_until_ms = None;
            self.seq = self.seq.wrapping_add(1);
            return out;
        }
        let own = |a: &&Alarm| a.used() && !a.host_origin();
        let any_active = self
            .slots
            .iter()
            .filter(own)
            .any(|a| a.phase == Phase::Active);
        let any_latched = self
            .slots
            .iter()
            .filter(own)
            .any(|a| a.phase == Phase::Latched);
        if !any_active && !any_latched {
            if host_acked {
                self.seq = self.seq.wrapping_add(1);
            }
            return out;
        }
        for a in self
            .slots
            .iter_mut()
            .filter(|a| a.used() && !a.host_origin())
        {
            match a.phase {
                Phase::Latched => *a = Alarm::EMPTY,
                Phase::Active => {
                    a.acknowledged = true;
                    a.ack_ms = now_ms;
                    let sensor_alarm = matches!(
                        a.cause,
                        Cause::Technical {
                            code: TECH_LEAD_OFF | TECH_SENSOR_OFF,
                            ..
                        }
                    );
                    if sensor_alarm && a.signal_idx != SIGNAL_NONE {
                        let listed = out
                            .disarm
                            .iter()
                            .take(usize::from(out.disarm_len))
                            .any(|s| *s == a.signal_idx);
                        if !listed {
                            if let Some(slot) = out.disarm.get_mut(usize::from(out.disarm_len)) {
                                *slot = a.signal_idx;
                                out.disarm_len += 1;
                            }
                        }
                    }
                }
            }
        }
        if any_active {
            let pause_ms = u64::from(table.clinical.pause_duration_s).saturating_mul(1000);
            self.pause_until_ms = Some(now_ms.saturating_add(pause_ms));
        }
        self.seq = self.seq.wrapping_add(1);
        out
    }

    pub fn annunciation(&self, now_ms: u64) -> Annunciation {
        let paused = self.pause_until_ms.is_some_and(|until| now_ms < until);
        let mut highest = 0u8; // of the alarms the pause applies to
        let mut host = 0u8; // of unacknowledged host-origin alarms
        let mut equipment_failure = false;
        for a in self.slots.iter().filter(|a| a.used()) {
            if a.host_origin() {
                if !a.acknowledged {
                    host = host.max(a.prio);
                }
            } else {
                highest = highest.max(a.prio);
            }
            equipment_failure |= a.equipment_failure();
        }
        let own = if paused { 0 } else { highest };
        let sounding = own.max(host);
        let audio = if equipment_failure {
            Some(PRIO_HIGH)
        } else if sounding == 0 {
            None
        } else {
            Some(sounding)
        };
        let lamp = |prio: u8| self.slots.iter().any(|a| a.used() && a.prio == prio);
        Annunciation {
            audio,
            lamp_high: lamp(PRIO_HIGH),
            lamp_medium: lamp(PRIO_MEDIUM),
            lamp_low: lamp(PRIO_LOW),
            equipment_failure,
            audio_paused: paused,
            audio_own: if equipment_failure {
                Some(PRIO_HIGH)
            } else if own == 0 {
                None
            } else {
                Some(own)
            },
        }
    }

    /// Seconds of pause left, rounded up; 0 when not paused.
    pub fn pause_remaining_s(&self, now_ms: u64) -> u16 {
        let Some(until) = self.pause_until_ms else {
            return 0;
        };
        let left_ms = until.saturating_sub(now_ms);
        u16::try_from(left_ms.div_ceil(1000)).unwrap_or(u16::MAX)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Alarm> {
        self.slots.iter().filter(|a| a.used())
    }

    /// The up-to-ten alarms the host is sent: highest priority first, then
    /// earliest onset.  Returns how many were written and how many exist.
    pub fn top(&self, out: &mut [Alarm; 10]) -> (usize, usize) {
        let total = self.iter().count();
        let mut written = 0usize;
        let mut last: Option<(u8, u64, u16)> = None; // the key of the previous pick
        while written < out.len() {
            // Next alarm in (priority desc, onset asc, id asc) order after `last`.
            let key = |a: &Alarm| (a.prio, a.onset_ms, a.id);
            let after = |k: (u8, u64, u16)| match last {
                None => true,
                Some(l) => (l.0 > k.0) || (l.0 == k.0 && (k.1, k.2) > (l.1, l.2)),
            };
            let better = |a: (u8, u64, u16), b: (u8, u64, u16)| {
                a.0 > b.0 || (a.0 == b.0 && (a.1, a.2) < (b.1, b.2))
            };
            let mut best: Option<&Alarm> = None;
            for a in self.iter().filter(|a| after(key(a))) {
                if best.is_none_or(|b| better(key(a), key(b))) {
                    best = Some(a);
                }
            }
            let Some(pick) = best else {
                break;
            };
            if let Some(slot) = out.get_mut(written) {
                *slot = *pick;
            }
            last = Some(key(pick));
            written += 1;
        }
        (written, total)
    }

    /// Bumps whenever the host must redraw the alarm list or pause state.
    pub fn seq(&self) -> u32 {
        self.seq
    }
}
