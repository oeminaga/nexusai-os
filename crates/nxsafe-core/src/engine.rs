//! The core itself: wires signal state, conditions, alarms, settings and the
//! host watch together, runs the MCU end of the link, and builds what the
//! host is sent.
//!
//! One evaluation (`tick`) is: settings paging and expiry, then every alarm
//! condition, then the alarm state machine, then the host watch.  Drivers
//! call `tick` at a fixed rate and after delivering events; alarm delays are
//! therefore multiples of that rate plus the configured times, which is what
//! the emulator's delay measurement reports for the IFU.
//!
//! What a host frame can do here, in full:
//! - `Heartbeat`: judged by the host watch.  Its only possible effect is the
//!   display-failure technical alarm and, later, a reset request for the
//!   host.
//! - `SettingsPropose`: staged; applied only by the hardware CONFIRM key.
//! - `AiAdvisory`: counted.  `TimeSync`: stored for log timestamps.
//!
//! Nothing else is read from the host, and none of it reaches the
//! physiological alarms (`tests/core_tests.rs`,
//! `host_traffic_cannot_change_physiological_alarms`).
//!
//! (The module is named `engine` because a module called `core` would shadow
//! the `core` crate at the crate root.)

use crate::alarms::{Alarm, Alarms, Annunciation, Phase};
use crate::conditions::{Cause, Conditions};
use crate::hostwatch::{HostWatch, Sent};
use crate::settings::Settings;
use crate::signals::Signals;
use crate::storage::{Storage, LOG_REC_LEN};
use nxsafe_link::auth::Platform;
use nxsafe_link::endpoint::{Endpoint, Event, Identity, LinkState, Role, ALARM_STATE_PERIOD_MS};
use nxsafe_link::frame::MAX_PAYLOAD;
use nxsafe_link::msg::{self, *};
use nxsafe_link::table::{AltDef, Kind, SignalDef, Table};
use nxsafe_link::text::{alarm_text, convert, display_safe, fmt_x10};

/// Numerics are re-sent at least this often.
pub const NUMERICS_PERIOD_MS: u64 = 1000;
/// Numerics change on the wire at most this often (the display update rate).
pub const NUMERICS_MIN_CHANGE_MS: u64 = 500;
/// More than this many rejected or lost frames within `LINK_ERR_WINDOW_MS`
/// is a burst (spec section 8: the builder's values).
pub const LINK_ERR_BURST: u32 = 10;
pub const LINK_ERR_WINDOW_MS: u64 = 1000;
/// The link-errors alarm is held this long after the last burst.
pub const LINK_ERR_HOLD_MS: u64 = 5000;

const NO_DATA: &str = "---";
const MAX_LOGGED: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    AudioPause,
    Confirm,
}

/// Text for the small MCU-driven display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrustedView<'a> {
    pub hr: &'a str,
    pub spo2: &'a str,
    /// Highest alarm priority present: 0 none, 1 low, 2 medium, 3 high.
    pub alarm: u8,
    /// The staged settings value awaiting CONFIRM, if any.
    pub staged: Option<&'a str>,
}

pub struct Core<P: Platform, S: Storage> {
    table: &'static Table,
    endpoint: Endpoint<P>,
    storage: S,
    signals: Signals,
    conditions: Conditions,
    alarms: Alarms,
    settings: Settings,
    watch: HostWatch,
    settings_bad: bool,
    hr_idx: Option<u16>,
    spo2_idx: Option<u16>,

    alarm_payload: [u8; MAX_PAYLOAD],
    alarm_len: usize,
    alarm_sent_seq: Option<u32>,
    alarm_sent_ms: u64,
    alarm_changed_ms: u64,

    num_payload: [u8; MAX_PAYLOAD],
    num_len: usize,
    block_seq: u32,
    num_sent_ms: Option<u64>,
    block_changed_ms: u64,

    tech_sent_seq: Option<u32>,
    echo: Option<(SettingsEchoHead, u8)>,

    err_seen: u32,
    err_window_start_ms: u64,
    err_window_count: u32,
    link_err_until_ms: Option<u64>,

    logged: [u16; MAX_LOGGED],
    ap_reset: bool,
    ai_advisories: u32,
    wall_offset_ms: Option<u64>,
}

/// The unit alternative in force for a signal, if not the base unit.
fn alt_for<'t>(table: &'t Table, settings: &Settings, def: &SignalDef) -> Option<&'t AltDef> {
    let q = table.quantities.get(usize::from(def.quantity))?;
    let chosen = usize::from(settings.unit(def.quantity));
    q.alts.get(chosen.checked_sub(1)?)
}

fn text_of(buf: &[u8], len: usize) -> &str {
    core::str::from_utf8(buf.get(..len).unwrap_or(&[])).unwrap_or("")
}

impl<P: Platform, S: Storage> Core<P, S> {
    pub fn new(
        table: &'static Table,
        platform: P,
        mut storage: S,
        device_key: [u8; 32],
        identity: Identity,
        now_ms: u64,
    ) -> Self {
        let (settings, settings_bad) = Settings::load(table, &mut storage);
        Core {
            table,
            endpoint: Endpoint::new(Role::Mcu, platform, device_key, identity),
            storage,
            signals: Signals::new(),
            conditions: Conditions::new(),
            alarms: Alarms::new(),
            settings,
            watch: HostWatch::new(table, now_ms),
            settings_bad,
            hr_idx: table.index_of("hr"),
            spo2_idx: table.index_of("spo2"),
            alarm_payload: [0; MAX_PAYLOAD],
            alarm_len: 0,
            alarm_sent_seq: None,
            alarm_sent_ms: now_ms,
            alarm_changed_ms: now_ms,
            num_payload: [0; MAX_PAYLOAD],
            num_len: 0,
            block_seq: 0,
            num_sent_ms: None,
            block_changed_ms: now_ms,
            tech_sent_seq: None,
            echo: None,
            err_seen: 0,
            err_window_start_ms: now_ms,
            err_window_count: 0,
            link_err_until_ms: None,
            logged: [0; MAX_LOGGED],
            ap_reset: false,
            ai_advisories: 0,
            wall_offset_ms: None,
        }
    }

    // ── Inputs from drivers ────────────────────────────────────────────────

    pub fn measurement(
        &mut self,
        signal_idx: u16,
        part: u8,
        value_x10: i32,
        quality: u8,
        now_ms: u64,
    ) {
        self.signals
            .measurement(self.table, signal_idx, part, value_x10, quality, now_ms);
    }

    /// A detected heartbeat.
    pub fn beat(&mut self, now_ms: u64) {
        self.conditions.beat(now_ms);
        self.signals.rearm(self.table.clinical.beat_source);
    }

    /// A detected breath.
    pub fn breath(&mut self, now_ms: u64) {
        self.conditions.breath(now_ms);
        self.signals.rearm(self.table.clinical.breath_source);
    }

    /// A driver reports a technical condition starting or ending.  A signal
    /// index the table does not have is ignored.  A sensor reported back on
    /// ends an operator disarm of that signal.
    pub fn technical(&mut self, code: u16, signal_idx: u16, active: bool, now_ms: u64) {
        if signal_idx != SIGNAL_NONE && self.table.signal(signal_idx).is_none() {
            return;
        }
        self.conditions.technical(code, signal_idx, active);
        if !active && matches!(code, TECH_LEAD_OFF | TECH_SENSOR_OFF) {
            self.signals.reattach(signal_idx, now_ms);
        }
    }

    /// A hardware key.  These two keys are the only way to pause audio,
    /// acknowledge an alarm or apply a setting.
    pub fn key(&mut self, key: Key, now_ms: u64) {
        match key {
            Key::AudioPause => {
                let out = self.alarms.audio_pause_key(self.table, now_ms);
                for s in out.disarm.iter().take(usize::from(out.disarm_len)) {
                    self.signals.disarm(*s);
                }
                // The operator has seen the settings-storage alarm.
                self.settings_bad = false;
            }
            Key::Confirm => {
                self.settings
                    .confirm_key(self.table, &mut self.storage, now_ms);
                if self.settings.storage_failed() {
                    self.settings_bad = true;
                }
            }
        }
    }

    // ── Link ───────────────────────────────────────────────────────────────

    /// One frame from the host.  Returns the length of a reply written to
    /// `reply` (handshake answers and `Nak`), 0 if none.
    pub fn link_rx(&mut self, frame: &[u8], now_ms: u64, reply: &mut [u8]) -> usize {
        let event = self.endpoint.receive(frame, now_ms, reply);
        match event {
            Ok(Event::Reply { len }) => len,
            Ok(Event::Established { reply_len, .. }) => {
                self.on_established();
                reply_len
            }
            Ok(Event::Message { msg, .. }) => {
                self.on_message(msg, now_ms);
                0
            }
            Ok(Event::PeerReset) => 0,
            Err(_) => self.endpoint.take_reply_len(),
        }
    }

    /// A new session: the host knows nothing, send everything again.
    fn on_established(&mut self) {
        self.alarm_sent_seq = None;
        self.num_sent_ms = None;
        self.tech_sent_seq = None;
        self.settings.request_echo();
    }

    fn on_message(&mut self, msg: Message<'_>, now_ms: u64) {
        match msg {
            Message::Heartbeat(hb) => {
                let mut alarms = [AlarmEntry {
                    alarm_id: 0,
                    signal_idx: SIGNAL_NONE,
                    priority: PRIO_LOW,
                    flags: 0,
                    onset_ms: 0,
                    text: "",
                }; MAX_ALARMS];
                let mut numerics = [NumericEntry {
                    signal_idx: SIGNAL_NONE,
                    part: PART_NONE,
                    quality: QUALITY_INVALID,
                    value_x10: 0,
                    text: "",
                    unit: "",
                }; MAX_NUMERICS];
                let (mut alarm_seq, mut n_alarms) = (0u32, 0usize);
                if let Ok(Message::AlarmState(a)) = msg::decode(
                    MsgType::AlarmState,
                    self.alarm_payload.get(..self.alarm_len).unwrap_or(&[]),
                ) {
                    alarm_seq = a.alarm_seq;
                    for (dst, src) in alarms.iter_mut().zip(a.entries()) {
                        *dst = src;
                        n_alarms += 1;
                    }
                }
                let (mut block_seq, mut n_numerics) = (0u32, 0usize);
                if let Ok(Message::Numerics(n)) = msg::decode(
                    MsgType::Numerics,
                    self.num_payload.get(..self.num_len).unwrap_or(&[]),
                ) {
                    block_seq = n.block_seq;
                    for (dst, src) in numerics.iter_mut().zip(n.entries()) {
                        *dst = src;
                        n_numerics += 1;
                    }
                }
                let sent = Sent {
                    alarm_seq,
                    alarm_changed_ms: self.alarm_changed_ms,
                    alarms: alarms.get(..n_alarms).unwrap_or(&[]),
                    block_seq,
                    block_changed_ms: self.block_changed_ms,
                    numerics: numerics.get(..n_numerics).unwrap_or(&[]),
                };
                self.watch.heartbeat(self.table, &hb, &sent, now_ms);
            }
            Message::SettingsPropose(p) => {
                let mut entries = [SettingEntry {
                    signal_idx: 0,
                    part: 0,
                    field: 0,
                    value: 0,
                }; MAX_SETTINGS_PROPOSE];
                let mut n = 0usize;
                for (dst, src) in entries.iter_mut().zip(p.entries()) {
                    *dst = src;
                    n += 1;
                }
                self.settings.propose(
                    self.table,
                    p.proposal_id,
                    entries.get(..n).unwrap_or(&[]),
                    now_ms,
                );
            }
            // Logged for traceability only; it never reaches the alarms.
            Message::AiAdvisory(_) => self.ai_advisories = self.ai_advisories.saturating_add(1),
            // For log timestamps only; alarm timing uses the MCU clock.
            Message::TimeSync(t) => self.wall_offset_ms = Some(t.unix_ms.wrapping_sub(now_ms)),
            _ => {}
        }
    }

    // ── Evaluation ─────────────────────────────────────────────────────────

    pub fn tick(&mut self, now_ms: u64) {
        let table = self.table;
        self.settings.tick(table, now_ms);
        self.track_link_errors(now_ms);

        self.alarms.begin();
        {
            let alarms = &mut self.alarms;
            self.conditions.evaluate(
                table,
                &self.signals,
                self.settings.limits(),
                now_ms,
                &mut |cause| alarms.hold(table, cause, now_ms),
            );
        }
        let own = |code: u16| Cause::Technical {
            code,
            signal_idx: SIGNAL_NONE,
        };
        if self.watch.display_failure() {
            self.alarms.hold(table, own(TECH_DISPLAY_FAIL), now_ms);
        }
        if self.link_err_until_ms.is_some_and(|until| now_ms < until) {
            self.alarms.hold(table, own(TECH_LINK_ERRORS), now_ms);
        }
        if self.endpoint.peer().is_some_and(|p| !p.catalog_match) {
            self.alarms.hold(table, own(TECH_CATALOG_MISMATCH), now_ms);
        }
        if self.settings_bad {
            self.alarms.hold(table, own(TECH_SETTINGS_STORAGE), now_ms);
        }
        self.alarms.end(table, now_ms);

        self.watch
            .tick(table, self.endpoint.silent_for_ms(now_ms), now_ms);
        if self.watch.take_ap_reset() {
            self.ap_reset = true;
        }
        self.log_high_priority(now_ms);
    }

    fn track_link_errors(&mut self, now_ms: u64) {
        let s = self.endpoint.stats();
        let total = s
            .crc_fail
            .saturating_add(s.tag_fail)
            .saturating_add(s.replay)
            .saturating_add(s.wrong_session)
            .saturating_add(s.malformed)
            .saturating_add(s.lost_frames);
        let new = total.saturating_sub(self.err_seen);
        self.err_seen = total;
        if now_ms.saturating_sub(self.err_window_start_ms) >= LINK_ERR_WINDOW_MS {
            self.err_window_start_ms = now_ms;
            self.err_window_count = 0;
        }
        self.err_window_count = self.err_window_count.saturating_add(new);
        if self.err_window_count > LINK_ERR_BURST {
            self.link_err_until_ms = Some(now_ms.saturating_add(LINK_ERR_HOLD_MS));
        }
    }

    /// Onset and end of every high-priority alarm go to non-volatile storage
    /// (the minimal log IEC 60601-1-8 expects; the full history is the
    /// host's audit chain).  Record: kind (1 onset, 2 end), 0, alarm id,
    /// MCU time, padding.
    fn log_high_priority(&mut self, now_ms: u64) {
        let record = |kind: u8, id: u16| {
            let mut rec = [0u8; LOG_REC_LEN];
            let [a, b] = id.to_le_bytes();
            let t = now_ms.to_le_bytes();
            for (dst, src) in rec.iter_mut().zip([kind, 0, a, b].iter().chain(t.iter())) {
                *dst = *src;
            }
            rec
        };
        let alarms = &self.alarms;
        let active = |id: u16| {
            alarms
                .iter()
                .any(|a| a.id == id && a.prio == PRIO_HIGH && a.phase == Phase::Active)
        };
        for slot in self.logged.iter_mut().filter(|id| **id != 0) {
            if !active(*slot) {
                self.storage.append_log(&record(2, *slot));
                *slot = 0;
            }
        }
        for a in alarms
            .iter()
            .filter(|a| a.prio == PRIO_HIGH && a.phase == Phase::Active)
        {
            if self.logged.contains(&a.id) {
                continue;
            }
            // A full table only costs the matching "end" record.
            if let Some(free) = self.logged.iter_mut().find(|id| **id == 0) {
                *free = a.id;
            }
            self.storage.append_log(&record(1, a.id));
        }
    }

    // ── Outputs ────────────────────────────────────────────────────────────

    /// The next frame due for the host, or 0.  Call until it returns 0.
    pub fn next_frame(&mut self, now_ms: u64, out: &mut [u8]) -> usize {
        if self.endpoint.state() != LinkState::Established {
            return 0;
        }
        let seq = self.alarms.seq();
        if self.alarm_sent_seq != Some(seq)
            || now_ms.saturating_sub(self.alarm_sent_ms) >= ALARM_STATE_PERIOD_MS
        {
            return self.send_alarm_state(seq, now_ms, out);
        }
        if let Some(n) = self.send_numerics_if_due(now_ms, out) {
            return n;
        }
        if self.tech_sent_seq != Some(seq) {
            self.tech_sent_seq = Some(seq);
            return self.send_tech_status(now_ms, out);
        }
        self.send_settings_echo(now_ms, out)
    }

    fn send_alarm_state(&mut self, seq: u32, now_ms: u64, out: &mut [u8]) -> usize {
        let table = self.table;
        let mut top = [Alarm::EMPTY; 10];
        let (n, total) = self.alarms.top(&mut top);
        let mut texts = [[0u8; 32]; 10];
        let mut lens = [0usize; 10];
        for ((alarm, buf), len) in top
            .iter()
            .take(n)
            .zip(texts.iter_mut())
            .zip(lens.iter_mut())
        {
            let text = match alarm.cause {
                Cause::Limit {
                    signal_idx,
                    low,
                    value_x10,
                    limit_x10,
                    ..
                } => match table.signal(signal_idx) {
                    Some(def) => alarm_text(
                        def.label,
                        value_x10,
                        limit_x10,
                        low,
                        def.digits,
                        alt_for(table, &self.settings, def),
                        buf,
                    ),
                    None => "",
                },
                Cause::Asystole => table.clinical.asystole_text,
                Cause::Apnea => table.clinical.apnea_text,
                Cause::Technical { code, .. } => table.tech(code).map_or("", |t| t.text),
            };
            // Table texts are copied so every entry borrows from `texts`.
            let bytes = text.as_bytes();
            let mut copy = [0u8; 32];
            let take = bytes.len().min(copy.len());
            if let (Some(dst), Some(src)) = (copy.get_mut(..take), bytes.get(..take)) {
                dst.copy_from_slice(src);
            }
            *buf = copy;
            *len = take;
        }
        let mut entries = [AlarmEntry {
            alarm_id: 0,
            signal_idx: SIGNAL_NONE,
            priority: PRIO_LOW,
            flags: 0,
            onset_ms: 0,
            text: "",
        }; 10];
        for (((entry, alarm), buf), len) in entries
            .iter_mut()
            .zip(top.iter().take(n))
            .zip(texts.iter())
            .zip(lens.iter())
        {
            *entry = AlarmEntry {
                alarm_id: alarm.id,
                signal_idx: alarm.signal_idx,
                priority: alarm.prio.clamp(PRIO_LOW, PRIO_HIGH),
                flags: if alarm.phase == Phase::Latched {
                    ALARM_LATCHED
                } else {
                    0
                } | if alarm.acknowledged {
                    ALARM_ACKNOWLEDGED
                } else {
                    0
                } | if alarm.technical { ALARM_TECHNICAL } else { 0 },
                onset_ms: alarm.onset_ms,
                text: text_of(buf, *len),
            };
        }
        let total = u8::try_from(total).unwrap_or(u8::MAX);
        let Ok(len) = msg::encode_alarm_state(
            seq,
            self.alarms.pause_remaining_s(now_ms),
            total,
            entries.get(..n).unwrap_or(&[]),
            &mut self.alarm_payload,
        ) else {
            return 0;
        };
        self.alarm_len = len;
        if self.alarm_sent_seq != Some(seq) {
            self.alarm_changed_ms = now_ms;
        }
        self.alarm_sent_seq = Some(seq);
        self.alarm_sent_ms = now_ms;
        self.endpoint
            .send(
                MsgType::AlarmState,
                self.alarm_payload.get(..len).unwrap_or(&[]),
                now_ms,
                out,
            )
            .unwrap_or(0)
    }

    /// Value text, unit text and wire quality of one numeric.
    fn numeric_text<'a>(
        &self,
        signal_idx: u16,
        def: &SignalDef,
        part: u8,
        now_ms: u64,
        value_buf: &'a mut [u8; 16],
        unit_buf: &'a mut [u8; 16],
    ) -> (&'a str, &'a str, u8, i32) {
        let alt = alt_for(self.table, &self.settings, def);
        let unit = display_safe(alt.map_or(def.unit, |a| a.label), unit_buf);
        let fresh = self
            .signals
            .last_ok_ms(signal_idx)
            .map(|t| now_ms.saturating_sub(t) <= u64::from(def.stale_ms));
        let (value, quality) = match (self.signals.value(signal_idx, part), fresh) {
            (None, _) | (_, None) => (None, QUALITY_DISCONNECTED),
            (Some(_), Some(false)) => (None, QUALITY_STALE),
            (Some((v, QUALITY_OK)), Some(true)) => (Some(v), QUALITY_OK),
            (Some((_, q)), Some(true)) => (None, q.min(QUALITY_INVALID)),
        };
        match value {
            Some(v) => {
                let shown = alt.map_or(v, |a| convert(v, a));
                let digits = alt.map_or(def.digits, |a| a.digits);
                (fmt_x10(shown, digits, value_buf), unit, quality, v)
            }
            None => (NO_DATA, unit, quality, 0),
        }
    }

    fn send_numerics_if_due(&mut self, now_ms: u64, out: &mut [u8]) -> Option<usize> {
        let table = self.table;
        let mut values = [[0u8; 16]; MAX_NUMERICS];
        let mut units = [[0u8; 16]; MAX_NUMERICS];
        let mut entries = [NumericEntry {
            signal_idx: SIGNAL_NONE,
            part: PART_NONE,
            quality: QUALITY_INVALID,
            value_x10: 0,
            text: "",
            unit: "",
        }; MAX_NUMERICS];
        let mut slots = entries
            .iter_mut()
            .zip(values.iter_mut().zip(units.iter_mut()));
        let mut n = 0usize;
        for (s, def) in table.signals.iter().enumerate() {
            let Ok(signal_idx) = u16::try_from(s) else {
                break;
            };
            let parts = match def.kind {
                Kind::Numeric => 1,
                Kind::Group => def.parts.len(),
                Kind::Wave => 0,
            };
            for p in 0..parts {
                let Some((entry, (value_buf, unit_buf))) = slots.next() else {
                    break;
                };
                let part = if def.kind == Kind::Numeric {
                    PART_NONE
                } else {
                    u8::try_from(p).unwrap_or(PART_NONE)
                };
                let (text, unit, quality, value_x10) =
                    self.numeric_text(signal_idx, def, part, now_ms, value_buf, unit_buf);
                *entry = NumericEntry {
                    signal_idx,
                    part,
                    quality,
                    value_x10,
                    text,
                    unit,
                };
                n += 1;
            }
        }
        drop(slots);
        // Encode under the current sequence number and compare with what was
        // last sent: the sequence only moves when the content does.
        let mut fresh = [0u8; MAX_PAYLOAD];
        let len = msg::encode_numerics(self.block_seq, entries.get(..n).unwrap_or(&[]), &mut fresh)
            .ok()?;
        let unchanged =
            self.num_sent_ms.is_some() && fresh.get(..len) == self.num_payload.get(..self.num_len);
        let since_sent = self.num_sent_ms.map(|t| now_ms.saturating_sub(t));
        let due = since_sent.is_none_or(|d| d >= NUMERICS_PERIOD_MS);
        if unchanged && !due {
            return None;
        }
        // Changed content is held back until the previous block has been out
        // for `NUMERICS_MIN_CHANGE_MS`: the host needs a block to stay current
        // long enough to render it and report on it, or the host watch could
        // never verify what is on screen.
        if !unchanged && since_sent.is_some_and(|d| d < NUMERICS_MIN_CHANGE_MS) {
            return None;
        }
        if !unchanged {
            self.block_seq = self.block_seq.wrapping_add(1);
            self.block_changed_ms = now_ms;
            if let Some(dst) = fresh.get_mut(..4) {
                dst.copy_from_slice(&self.block_seq.to_le_bytes());
            }
        }
        self.num_payload = fresh;
        self.num_len = len;
        self.num_sent_ms = Some(now_ms);
        Some(
            self.endpoint
                .send(
                    MsgType::Numerics,
                    self.num_payload.get(..len).unwrap_or(&[]),
                    now_ms,
                    out,
                )
                .unwrap_or(0),
        )
    }

    fn send_tech_status(&mut self, now_ms: u64, out: &mut [u8]) -> usize {
        let mut entries = [TechEntry {
            code: TECH_LEAD_OFF,
            signal_idx: SIGNAL_NONE,
            active: 0,
        }; MAX_TECH];
        let mut n = 0usize;
        for alarm in self.alarms.iter() {
            let Cause::Technical { code, signal_idx } = alarm.cause else {
                continue;
            };
            let Some(slot) = entries.get_mut(n) else {
                break;
            };
            *slot = TechEntry {
                code,
                signal_idx,
                active: 1,
            };
            n += 1;
        }
        let mut payload = [0u8; 1 + MAX_TECH * 5];
        let Ok(len) = msg::encode_tech_status(entries.get(..n).unwrap_or(&[]), &mut payload) else {
            return 0;
        };
        self.endpoint
            .send(
                MsgType::TechStatus,
                payload.get(..len).unwrap_or(&[]),
                now_ms,
                out,
            )
            .unwrap_or(0)
    }

    fn send_settings_echo(&mut self, now_ms: u64, out: &mut [u8]) -> usize {
        if self.echo.is_none() && self.settings.take_echo() {
            self.echo = Some((self.settings.echo_head(), 0));
        }
        let Some((mut head, page)) = self.echo else {
            return 0;
        };
        let mut all = [SettingEntry {
            signal_idx: 0,
            part: 0,
            field: 0,
            value: 0,
        }; 128];
        let total = self.settings.echo_entries(self.table, &mut all);
        let pages = total.div_ceil(MAX_SETTINGS_ECHO).max(1);
        let start = usize::from(page) * MAX_SETTINGS_ECHO;
        let end = (start + MAX_SETTINGS_ECHO).min(total);
        head.page = page;
        head.pages = u8::try_from(pages).unwrap_or(u8::MAX);
        self.echo = if usize::from(page) + 1 < pages {
            Some((head, page + 1))
        } else {
            None
        };
        let mut payload = [0u8; MAX_PAYLOAD];
        let Ok(len) =
            msg::encode_settings_echo(&head, all.get(start..end).unwrap_or(&[]), &mut payload)
        else {
            return 0;
        };
        self.endpoint
            .send(
                MsgType::SettingsEcho,
                payload.get(..len).unwrap_or(&[]),
                now_ms,
                out,
            )
            .unwrap_or(0)
    }

    /// What must sound and light now.
    pub fn annunciation(&self, now_ms: u64) -> Annunciation {
        self.alarms.annunciation(now_ms)
    }

    /// Text for the MCU's own display: HR, SpO2, the highest alarm priority,
    /// and the staged settings value during a confirm.  This is the display
    /// the clinician falls back on when the host is not trusted, so a value
    /// that is no longer being measured shows as dashes here too.
    pub fn trusted_view<'a>(&self, now_ms: u64, buf: &'a mut [u8; 64]) -> TrustedView<'a> {
        let (hr_buf, rest) = buf.split_at_mut(16);
        let (spo2_buf, staged_buf) = rest.split_at_mut(16);
        let numeric = |idx: Option<u16>, out: &'a mut [u8]| -> &'a str {
            let Ok(out) = <&mut [u8; 16]>::try_from(out) else {
                return NO_DATA;
            };
            let Some((signal_idx, def)) = idx.and_then(|i| Some((i, self.table.signal(i)?))) else {
                return NO_DATA;
            };
            let fresh = self
                .signals
                .last_ok_ms(signal_idx)
                .is_some_and(|t| now_ms.saturating_sub(t) <= u64::from(def.stale_ms));
            match self.signals.value(signal_idx, PART_NONE) {
                Some((v, QUALITY_OK)) if fresh => fmt_x10(v, def.digits, out),
                _ => NO_DATA,
            }
        };
        let hr = numeric(self.hr_idx, hr_buf);
        let spo2 = numeric(self.spo2_idx, spo2_buf);
        let staged = <&mut [u8; 32]>::try_from(staged_buf)
            .ok()
            .and_then(|b| self.settings.staged_line(self.table, b));
        TrustedView {
            hr,
            spo2,
            alarm: self.alarms.iter().map(|a| a.prio).max().unwrap_or(0),
            staged,
        }
    }

    /// True once when the host should be reset (display failure persisted).
    pub fn take_ap_reset(&mut self) -> bool {
        core::mem::take(&mut self.ap_reset)
    }

    pub fn alarms(&self) -> impl Iterator<Item = &Alarm> {
        self.alarms.iter()
    }

    pub fn link_state(&self) -> LinkState {
        self.endpoint.state()
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn storage(&self) -> &S {
        &self.storage
    }

    /// How many AI advisories the host has sent (they are only counted).
    pub fn ai_advisories(&self) -> u32 {
        self.ai_advisories
    }

    /// Wall-clock offset from the host's last `TimeSync`, for log display.
    pub fn wall_offset_ms(&self) -> Option<u64> {
        self.wall_offset_ms
    }
}
