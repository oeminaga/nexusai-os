//! The host end of the safety link (2026-11-21, host-link slice; system
//! design `docs/superpowers/specs/2026-11-17-icu-monitor-safety-architecture-design.md`
//! section 5.6, slice design `2026-11-21-safety-host-link-design.md`).
//!
//! The safety MCU decides the alarms and the numbers; this side shows them
//! and reports back what it showed.  This leaf is everything about that
//! which needs no hardware: the `nxsafe-link` endpoint in host role, when to
//! handshake and heartbeat, the latest alarm list / numerics / technical
//! status the MCU sent (`DeviceView`), and the render report with its
//! display token.  `safety_link_svc` adds the lock, the UART, crypto, the
//! vitals bus and the audit rows; the emulator's tests drive this leaf
//! against the real alarm core.
//!
//! Rules (slice design section 2, anti-goals):
//! - The host never decides that an alarm exists, never edits one and never
//!   drops one silently.  The view is a copy of what arrived, in the MCU's
//!   order.
//! - A string the host cannot draw exactly as sent is reported as NOT shown
//!   (`font_safe`), so the MCU's host watch fails instead of the screen
//!   quietly differing from the token.
//! - A list that may be stale is never offered as current: `live` drops as
//!   soon as the MCU has been silent for `PEER_SILENT_MS`, and a new session
//!   starts from an empty view.
//!
//! Pure: `alloc` and `nxsafe-link` only.

use alloc::string::String;
use alloc::vec::Vec;

use nxsafe_link::auth::Platform;
use nxsafe_link::endpoint::{
    Endpoint, Event, Identity, LinkState, LinkStats, PeerInfo, Role, DISPLAY_FAIL_MS,
    HEARTBEAT_PERIOD_MS, PEER_SILENT_MS,
};
use nxsafe_link::frame::MAX_FRAME;
use nxsafe_link::msg::{
    self, AlarmEntry, Heartbeat, Message, MsgType, NumericEntry, TechEntry, ALARM_TECHNICAL,
};
use nxsafe_link::token::display_token;

/// How often an idle host offers a new handshake.
pub const HELLO_RETRY_MS: u64 = 1000;
/// An alarm list older than this is not current (final review C1,
/// 2026-11-21).  The MCU repeats `AlarmState` every `ALARM_STATE_PERIOD_MS`
/// (250 ms), so this is two missed repeats.  Judged per message kind: other
/// traffic keeping the link alive says nothing about the alarm list.
pub const ALARMS_FRESH_MS: u64 = PEER_SILENT_MS;
/// A numerics block older than this is not current: the MCU's block period
/// (`nxsafe_core::engine::NUMERICS_PERIOD_MS`, 1000 ms; the emulator's tests
/// hold the two together) plus `PEER_SILENT_MS`.
pub const NUMERICS_FRESH_MS: u64 = 1000 + PEER_SILENT_MS;
/// A render report not renewed for this long is no longer claimed (final
/// review I1): the window closed or the GUI froze.  Also how long a window
/// keeps ownership of the report after its last one (I4).
pub const REPORT_FRESH_MS: u64 = PEER_SILENT_MS;
/// A gap between two `tick`s longer than this is a host stall (the pump
/// runs at 20 Hz or faster when core 0 is not blocked).
pub const STALL_GAP_MS: u64 = 200;
/// After a stall, silence and freshness are not judged for this long: the
/// first tick runs before the backlog on the wire has been read, and the
/// MCU must not be called silent because the HOST was away.  Bounded: with
/// nothing arriving, the view goes down this much later than it otherwise
/// would.  (The screen was not refreshing during the stall either, and the
/// MCU's host watch sees the stall through the heartbeat gap.)
pub const STALL_HOLD_MS: u64 = 300;
/// Note under a device value while the link is not live.
pub const NO_LINK_NOTE: &str = "NO LINK";
/// Alarm-bar line while the link is not live.  A host status, not a patient
/// alarm: the MCU's own speaker and lamps carry the alarms then.
pub const NO_DATA_TEXT: &str = "NO DATA FROM SAFETY MCU";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevNumeric {
    pub signal_idx: u16,
    pub part: u8,
    pub quality: u8,
    pub value_x10: i32,
    pub text: String,
    pub unit: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevAlarm {
    pub alarm_id: u16,
    pub signal_idx: u16,
    pub priority: u8,
    pub flags: u8,
    pub onset_ms: u64,
    pub text: String,
}

/// What the MCU last said.  `alarms` and `numerics` are in the MCU's order;
/// the display token is defined over that order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceView {
    /// A session has been established at least once since boot: device
    /// signals are the MCU's from then on, live or not.
    pub ever_up: bool,
    /// The MCU was heard within `PEER_SILENT_MS` on the current session.
    pub live: bool,
    pub peer: Option<PeerInfo>,
    pub have_alarms: bool,
    pub alarm_seq: u32,
    pub total_active: u8,
    pub pause_remaining_s: u16,
    pub alarms: Vec<DevAlarm>,
    pub have_numerics: bool,
    pub block_seq: u32,
    pub numerics: Vec<DevNumeric>,
    pub tech: Vec<TechEntry>,
    pub mcu_time_ms: u64,
}

impl DeviceView {
    /// Entry index and entry of one numeric (`part` = `msg::PART_NONE` for a
    /// plain numeric).
    pub fn numeric(&self, signal_idx: u16, part: u8) -> Option<(usize, &DevNumeric)> {
        self.numerics
            .iter()
            .enumerate()
            .find(|(_, n)| n.signal_idx == signal_idx && n.part == part)
    }

    /// The first (most severe, the MCU sorts) physiological alarm on a
    /// signal.  Technical alarms are shown on the alarm bar only.
    pub fn alarm_for(&self, signal_idx: u16) -> Option<&DevAlarm> {
        self.alarms
            .iter()
            .find(|a| a.signal_idx == signal_idx && a.flags & ALARM_TECHNICAL == 0)
    }

    /// The alarm list may be drawn as current.
    pub fn alarms_current(&self) -> bool {
        self.live && self.have_alarms
    }

    /// The numerics may be drawn as current.
    pub fn numerics_current(&self) -> bool {
        self.live && self.have_numerics
    }
}

/// True when the device font draws `s` exactly as sent.  Mirrors
/// `vitals_bus::display_safe` (which drops the degree sign and maps micro
/// and the middle dot): `font_safe(s)` is `display_safe(s) == s`; the host
/// test `safety_host_tests::font_safe_matches_display_safe` holds them
/// together.  The MCU already applies the same mapping, so a string that
/// fails here is one the host must not claim to have shown.
pub fn font_safe(s: &str) -> bool {
    !s.chars()
        .any(|c| matches!(c, '\u{b0}' | '\u{b5}' | '\u{3bc}' | '\u{b7}'))
}

/// A group's value from its parts' texts, with the separators
/// `vitals_bus::group_text` uses (`120/80 (93)`); the texts themselves are
/// the MCU's, untouched.
pub fn group_text_strs(layout: &str, parts: &[&str]) -> String {
    let f = |i: usize| parts.get(i).copied().unwrap_or("---");
    match layout {
        "bp" => alloc::format!("{}/{} ({})", f(0), f(1), f(2)),
        "pair" => alloc::format!("{} / {}", f(0), f(1)),
        _ => alloc::format!("{} / {} / {}", f(0), f(1), f(2)),
    }
}

/// What one `vital` / `vital_group` tile shows for a device signal.  Every
/// string is the MCU's; the host adds only a group's separators.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TileText {
    /// The value text (`---` when there is nothing current to show).
    pub shown: String,
    /// The MCU's unit, when it sent the entry.
    pub unit: Option<String>,
    /// Entry bits this tile covers in the numerics block (`shown_mask`).
    pub mask: u16,
    /// Wire quality: of the entry, or the first non-OK part of a group.
    pub quality: u8,
    /// The MCU's alarm on this signal: priority and text.
    pub alarm: Option<(u8, String)>,
    /// False when the numerics are not current (link not live, or nothing
    /// received on this session yet).
    pub current: bool,
}

/// The tile for `signal_idx`: a plain numeric when `parts == 0`, else a group
/// of that many parts in `layout`.  A group with any part missing shows
/// nothing rather than a mix (the bus rule for groups, 2026-11-04 I8).
pub fn tile(view: &DeviceView, signal_idx: u16, parts: usize, layout: &str) -> TileText {
    let nothing = |current: bool| TileText {
        shown: String::from("---"),
        unit: None,
        mask: 0,
        quality: msg::QUALITY_DISCONNECTED,
        alarm: None,
        current,
    };
    if !view.numerics_current() {
        return nothing(false);
    }
    let alarm = if view.alarms_current() {
        view.alarm_for(signal_idx)
            .map(|a| (a.priority, a.text.clone()))
    } else {
        None
    };
    let bit = |i: usize| if i < 16 { 1u16 << i } else { 0 };
    if parts == 0 {
        return match view.numeric(signal_idx, msg::PART_NONE) {
            Some((i, n)) => TileText {
                shown: n.text.clone(),
                unit: Some(n.unit.clone()),
                mask: bit(i),
                quality: n.quality,
                alarm,
                current: true,
            },
            None => TileText {
                alarm,
                ..nothing(true)
            },
        };
    }
    let mut texts: Vec<&str> = Vec::with_capacity(parts);
    let mut mask = 0u16;
    let mut quality = msg::QUALITY_OK;
    let mut unit = None;
    for p in 0..parts {
        let entry = u8::try_from(p)
            .ok()
            .and_then(|part| view.numeric(signal_idx, part));
        let Some((i, n)) = entry else {
            return TileText {
                alarm,
                ..nothing(true)
            };
        };
        texts.push(&n.text);
        mask |= bit(i);
        if quality == msg::QUALITY_OK {
            quality = n.quality;
        }
        if unit.is_none() {
            unit = Some(n.unit.clone());
        }
    }
    TileText {
        shown: group_text_strs(layout, &texts),
        unit,
        mask,
        quality,
        alarm,
        current: true,
    }
}

/// What the screen was handed, as the heartbeat carries it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RenderReport {
    pub alarm_seq: u32,
    pub alarms_shown: u8,
    pub block_seq: u32,
    pub shown_mask: u16,
    pub token: u32,
    pub frame_counter: u32,
}

/// Builds a report for one rendered snapshot.  The sequence numbers are the
/// snapshot's, not the link's latest: the MCU compares the token with what
/// it sent under those numbers (plan Review Focus 1).
pub struct ReportBuilder<'a> {
    view: &'a DeviceView,
    alarms_shown: u8,
    shown_mask: u16,
}

impl<'a> ReportBuilder<'a> {
    pub fn new(view: &'a DeviceView) -> Self {
        ReportBuilder {
            view,
            alarms_shown: 0,
            shown_mask: 0,
        }
    }

    /// Numeric entry `entry` was drawn whole.  Ignored when the numerics are
    /// not current, the index is out of range, or its text or unit is not
    /// drawn as sent.
    pub fn numeric(&mut self, entry: usize) {
        if !self.view.numerics_current() || entry >= 16 {
            return;
        }
        if let Some(n) = self.view.numerics.get(entry) {
            if font_safe(&n.text) && font_safe(&n.unit) {
                self.shown_mask |= 1 << entry;
            }
        }
    }

    /// The first `fitted` alarms of the MCU's list were drawn whole.  The
    /// count stops at the first alarm whose text is not drawn as sent.
    pub fn alarms(&mut self, fitted: usize) {
        if !self.view.alarms_current() {
            return;
        }
        let verbatim = self
            .view
            .alarms
            .iter()
            .take(fitted)
            .take_while(|a| font_safe(&a.text))
            .count();
        self.alarms_shown = u8::try_from(verbatim).unwrap_or(u8::MAX);
    }

    pub fn finish(self, frame_counter: u32) -> RenderReport {
        let alarms: Vec<AlarmEntry<'_>> = self
            .view
            .alarms
            .iter()
            .map(|a| AlarmEntry {
                alarm_id: a.alarm_id,
                signal_idx: a.signal_idx,
                priority: a.priority,
                flags: a.flags,
                onset_ms: a.onset_ms,
                text: &a.text,
            })
            .collect();
        let numerics: Vec<NumericEntry<'_>> = self
            .view
            .numerics
            .iter()
            .map(|n| NumericEntry {
                signal_idx: n.signal_idx,
                part: n.part,
                quality: n.quality,
                value_x10: n.value_x10,
                text: &n.text,
                unit: &n.unit,
            })
            .collect();
        RenderReport {
            alarm_seq: self.view.alarm_seq,
            alarms_shown: self.alarms_shown,
            block_seq: self.view.block_seq,
            shown_mask: self.shown_mask,
            token: display_token(&alarms, self.alarms_shown, &numerics, self.shown_mask),
            frame_counter,
        }
    }
}

/// What the draw decided for one device tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileFit {
    /// Numerics-block entries the tile covers (`TileText::mask`).
    pub mask: u16,
    /// The tile is in view and its value was drawn whole (no `###`).
    pub drawn_whole: bool,
}

/// The report for one refresh, as a pure function of what the draw decided
/// (final review I5, plan Review Focus 4): only tiles drawn whole claim
/// their entries, and the alarm bar claims at most the MCU alarms that
/// fitted.  `bar_fitted`: how many leading alarm-bar entries were drawn
/// whole, `None` when the screen has no alarm bar in view.
pub fn build_report(
    view: &DeviceView,
    tiles: &[TileFit],
    bar_fitted: Option<usize>,
    frame_counter: u32,
) -> RenderReport {
    let mut report = ReportBuilder::new(view);
    for tile in tiles.iter().filter(|t| t.drawn_whole) {
        for entry in 0..16 {
            if tile.mask & (1 << entry) != 0 {
                report.numeric(entry);
            }
        }
    }
    if let Some(fitted) = bar_fitted {
        report.alarms(fitted);
    }
    report.finish(frame_counter)
}

/// Things worth an audit row.  No alarm text: it can carry values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostEvent {
    /// A session is up, or the MCU is heard again on the current one.
    Up {
        fw_version: u32,
        catalog_match: bool,
    },
    /// The MCU went silent or lost its session.
    Down,
    /// The MCU's alarm list changed.
    Alarms {
        seq: u32,
        total: u8,
        top_priority: u8,
    },
    /// A new numerics block arrived (publish it to the bus).
    Numerics,
    /// Frames were lost before an accepted one.
    Lost { frames: u32 },
}

pub struct HostLink<P: Platform> {
    /// `None`: no device key, so the link never starts.
    ep: Option<Endpoint<P>>,
    view: DeviceView,
    report: RenderReport,
    /// Which window wrote `report`, and when.
    report_owner: Option<(u32, u64)>,
    /// When the current alarm list / numerics block arrived.
    alarms_rx_ms: u64,
    numerics_rx_ms: u64,
    last_tick_ms: Option<u64>,
    /// No silence / freshness judgement before this (`STALL_HOLD_MS`).
    hold_until_ms: u64,
    next_hello_ms: u64,
    next_hb_ms: u64,
}

impl<P: Platform> HostLink<P> {
    pub fn new(platform: P, device_key: Option<[u8; 32]>, identity: Identity) -> Self {
        HostLink {
            ep: device_key.map(|key| Endpoint::new(Role::Host, platform, key, identity)),
            view: DeviceView::default(),
            report: RenderReport::default(),
            report_owner: None,
            alarms_rx_ms: 0,
            numerics_rx_ms: 0,
            last_tick_ms: None,
            hold_until_ms: 0,
            next_hello_ms: 0,
            next_hb_ms: 0,
        }
    }

    pub fn has_key(&self) -> bool {
        self.ep.is_some()
    }

    pub fn state(&self) -> LinkState {
        self.ep.as_ref().map_or(LinkState::Idle, Endpoint::state)
    }

    pub fn stats(&self) -> LinkStats {
        self.ep
            .as_ref()
            .map_or(LinkStats::default(), Endpoint::stats)
    }

    pub fn view(&self) -> &DeviceView {
        &self.view
    }

    pub fn report(&self) -> RenderReport {
        self.report
    }

    /// The report of window `owner` for the refresh it just did.  One
    /// window owns the report at a time: another window's is ignored until
    /// the owner has not reported for `REPORT_FRESH_MS`.  Otherwise two
    /// windows would interleave, and the second one's moving frame counter
    /// would hide a frozen first one (final review I4).
    pub fn set_report(&mut self, owner: u32, report: RenderReport, now_ms: u64) {
        if let Some((current, at_ms)) = self.report_owner {
            if current != owner && now_ms.saturating_sub(at_ms) <= REPORT_FRESH_MS {
                return;
            }
        }
        self.report_owner = Some((owner, now_ms));
        self.report = report;
    }

    /// What the next heartbeat claims.  A report that was not renewed within
    /// `REPORT_FRESH_MS` claims nothing: only its frame counter is kept, and
    /// stands still, which is how the MCU sees a closed or frozen screen
    /// (final review I1).
    pub fn heartbeat_report(&self, now_ms: u64) -> RenderReport {
        let fresh = self
            .report_owner
            .is_some_and(|(_, at_ms)| now_ms.saturating_sub(at_ms) <= REPORT_FRESH_MS);
        if fresh {
            self.report
        } else {
            RenderReport {
                frame_counter: self.report.frame_counter,
                ..RenderReport::default()
            }
        }
    }

    /// Nothing known may be offered again later as if it were current: a
    /// link that comes back starts from what it is then told.
    fn forget_alarms(&mut self) {
        self.view.have_alarms = false;
        self.view.alarms.clear();
        self.view.total_active = 0;
        self.view.pause_remaining_s = 0;
    }

    fn forget_numerics(&mut self) {
        self.view.have_numerics = false;
        self.view.numerics.clear();
    }

    fn go_down(&mut self, events: &mut Vec<HostEvent>) {
        self.forget_alarms();
        self.forget_numerics();
        if self.view.live {
            self.view.live = false;
            events.push(HostEvent::Down);
        }
    }

    fn hello(&mut self, now_ms: u64, tx: &mut dyn FnMut(&[u8])) {
        let Some(ep) = self.ep.as_mut() else {
            return;
        };
        let mut out = [0u8; MAX_FRAME];
        if let Ok(n) = ep.start_handshake(now_ms, &mut out) {
            tx(out.get(..n).unwrap_or(&[]));
        }
        self.next_hello_ms = now_ms.saturating_add(HELLO_RETRY_MS);
    }

    /// One received frame.  Replies go to `tx`.
    pub fn on_frame(
        &mut self,
        frame: &[u8],
        now_ms: u64,
        tx: &mut dyn FnMut(&[u8]),
        events: &mut Vec<HostEvent>,
    ) {
        let Some(ep) = self.ep.as_mut() else {
            return;
        };
        let mut reply = [0u8; MAX_FRAME];
        let Ok(event) = ep.receive(frame, now_ms, &mut reply) else {
            return; // counted in `stats`
        };
        match event {
            Event::Reply { len } => tx(reply.get(..len).unwrap_or(&[])),
            Event::Established { peer, reply_len } => {
                if reply_len > 0 {
                    tx(reply.get(..reply_len).unwrap_or(&[]));
                }
                // A new session: the MCU may have restarted, so nothing from
                // the old one may be shown as current.
                self.view = DeviceView {
                    ever_up: true,
                    live: true,
                    peer: Some(peer),
                    ..DeviceView::default()
                };
                // Nor may the old session's report be claimed on this one.
                self.report = RenderReport {
                    frame_counter: self.report.frame_counter,
                    ..RenderReport::default()
                };
                self.report_owner = None;
                self.next_hb_ms = now_ms;
                events.push(HostEvent::Up {
                    fw_version: peer.fw_version,
                    catalog_match: peer.catalog_match,
                });
            }
            Event::PeerReset => {
                self.go_down(events);
                // At most one `Hello` per `HELLO_RETRY_MS`, however fast the
                // MCU refuses: `tick` sends the next one when it is due.
                if now_ms >= self.next_hello_ms {
                    self.hello(now_ms, tx);
                }
            }
            Event::Message {
                msg,
                mcu_time_ms,
                lost_before,
            } => {
                if !self.view.live {
                    self.view.live = true;
                    if let Some(peer) = self.view.peer {
                        events.push(HostEvent::Up {
                            fw_version: peer.fw_version,
                            catalog_match: peer.catalog_match,
                        });
                    }
                }
                self.view.mcu_time_ms = mcu_time_ms;
                if lost_before > 0 {
                    events.push(HostEvent::Lost {
                        frames: lost_before,
                    });
                }
                self.on_message(&msg, now_ms, events);
            }
        }
    }

    fn on_message(&mut self, msg: &Message<'_>, now_ms: u64, events: &mut Vec<HostEvent>) {
        match msg {
            Message::AlarmState(a) => {
                self.alarms_rx_ms = now_ms;
                let changed = !self.view.have_alarms || self.view.alarm_seq != a.alarm_seq;
                self.view.have_alarms = true;
                self.view.alarm_seq = a.alarm_seq;
                self.view.total_active = a.total_active;
                self.view.pause_remaining_s = a.audio_pause_remaining_s;
                self.view.alarms = a
                    .entries()
                    .map(|e| DevAlarm {
                        alarm_id: e.alarm_id,
                        signal_idx: e.signal_idx,
                        priority: e.priority,
                        flags: e.flags,
                        onset_ms: e.onset_ms,
                        text: String::from(e.text),
                    })
                    .collect();
                if changed {
                    events.push(HostEvent::Alarms {
                        seq: a.alarm_seq,
                        total: a.total_active,
                        top_priority: self
                            .view
                            .alarms
                            .iter()
                            .map(|x| x.priority)
                            .max()
                            .unwrap_or(0),
                    });
                }
            }
            Message::Numerics(n) => {
                self.numerics_rx_ms = now_ms;
                self.view.have_numerics = true;
                self.view.block_seq = n.block_seq;
                self.view.numerics = n
                    .entries()
                    .map(|e| DevNumeric {
                        signal_idx: e.signal_idx,
                        part: e.part,
                        quality: e.quality,
                        value_x10: e.value_x10,
                        text: String::from(e.text),
                        unit: String::from(e.unit),
                    })
                    .collect();
                events.push(HostEvent::Numerics);
            }
            Message::TechStatus(t) => self.view.tech = t.entries().collect(),
            // Settings echo and waveforms belong to later slices; they are
            // authenticated and counted, and change nothing here.
            _ => {}
        }
    }

    /// Call often (every pump pass).  Sends the handshake and the heartbeat
    /// when due and tracks silence.
    pub fn tick(&mut self, now_ms: u64, tx: &mut dyn FnMut(&[u8]), events: &mut Vec<HostEvent>) {
        let stalled = self
            .last_tick_ms
            .is_some_and(|t| now_ms.saturating_sub(t) > STALL_GAP_MS);
        self.last_tick_ms = Some(now_ms);
        if stalled {
            self.hold_until_ms = now_ms.saturating_add(STALL_HOLD_MS);
        }
        let Some(ep) = self.ep.as_mut() else {
            return;
        };
        match ep.poll(now_ms) {
            LinkState::Idle => {
                self.go_down(events);
                if now_ms >= self.next_hello_ms {
                    self.hello(now_ms, tx);
                }
            }
            LinkState::Handshaking => self.go_down(events),
            LinkState::Established => {
                let silent = ep.silent_for_ms(now_ms);
                if now_ms < self.hold_until_ms {
                    // Just back from a host stall: read the backlog first.
                    if now_ms >= self.next_hb_ms {
                        self.heartbeat(now_ms, tx);
                    }
                    return;
                }
                if silent > DISPLAY_FAIL_MS {
                    // Gone for good, or it lost the session without telling
                    // us: start again.  `start_handshake` drops the session.
                    self.go_down(events);
                    self.hello(now_ms, tx);
                    return;
                }
                if silent > PEER_SILENT_MS {
                    self.go_down(events);
                }
                // Per kind: frames of one kind can be lost while the other
                // keeps the link alive (final review C1).
                if now_ms.saturating_sub(self.alarms_rx_ms) > ALARMS_FRESH_MS {
                    self.forget_alarms();
                }
                if now_ms.saturating_sub(self.numerics_rx_ms) > NUMERICS_FRESH_MS {
                    self.forget_numerics();
                }
                if now_ms >= self.next_hb_ms {
                    self.heartbeat(now_ms, tx);
                }
            }
        }
    }

    fn heartbeat(&mut self, now_ms: u64, tx: &mut dyn FnMut(&[u8])) {
        let report = self.heartbeat_report(now_ms);
        let Some(ep) = self.ep.as_mut() else {
            return;
        };
        let hb = Heartbeat {
            rendered_alarm_seq: report.alarm_seq,
            alarms_shown: report.alarms_shown,
            rendered_block_seq: report.block_seq,
            shown_mask: report.shown_mask,
            token: report.token,
            frame_counter: report.frame_counter,
        };
        let mut payload = [0u8; 32];
        let mut out = [0u8; MAX_FRAME];
        let sent = msg::encode_heartbeat(&hb, &mut payload).and_then(|n| {
            ep.send(
                MsgType::Heartbeat,
                payload.get(..n).unwrap_or(&[]),
                now_ms,
                &mut out,
            )
        });
        if let Ok(n) = sent {
            tx(out.get(..n).unwrap_or(&[]));
        }
        self.next_hb_ms = now_ms.saturating_add(HEARTBEAT_PERIOD_MS);
    }
}
