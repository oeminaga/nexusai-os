//! NXSS host session (2026-11-30, sensor sources): the host half of the
//! universal sensor driver, as a pure state machine.
//!
//! Bytes from the transport go in, frames for the transport and publish
//! calls come out.  No I/O, no clock (every call takes `now_ms`), no lock:
//! `sensor_svc` owns the transport and the vitals lock, and the host tests
//! drive this module against the emulated sensor (`nxss_emu`) and a real
//! `Bus`.
//!
//! Safety decisions made here (ISO 14971 - a wrong or stale number on a
//! clinical display):
//! * nothing is published before the operator confirmed the sensor
//!   (`confirm`), and never from a descriptor the catalog check refused;
//! * a channel whose `STATUS` is not `Ok`/`LowBattery` publishes no value;
//!   "no contact" is published as `LeadOff`, everything else as silence, so
//!   the bus goes `Stale` and the screen shows `---`;
//! * a value that does not scale (`to_x10` / `wave_i16` refuse) is dropped
//!   and counted, never clamped into a plausible number;
//! * a silent sensor is `Lost` after `LOST_MS`; the host stops publishing.
//! * after `confirm` the publish path does not allocate.
#![allow(dead_code)]

use super::medical_catalog::Catalog;
use super::medical_catalog::SignalKind;
use super::nxss_proto::{
    bind, encode, parse_status, status_allows_values, to_x10, wave_i16, Bound, ChanKind, Channel,
    Data, Deframer, Descriptor, MsgType, Refusal, SampleFmt, StatusCode, MAX_CHANNELS,
    STATUS_DEVICE, VERSION,
};
use super::nxss_text::{self, LineReader, TextMsg};
use alloc::string::String;
use alloc::vec::Vec;

/// `HELLO` is repeated at this interval until a descriptor arrives.
pub const HELLO_MS: u32 = 1000;
/// A streaming sensor that sent nothing for this long is lost.
pub const LOST_MS: u32 = 3000;
/// Wave samples one `DATA` message may carry (100 ms at 1 kHz).
pub const MAX_WAVE_BATCH: usize = 256;
/// Parts of the largest group signal.
const MAX_PARTS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Not started.
    Idle,
    /// `HELLO` sent, waiting for the descriptor.
    Hello,
    /// Descriptor accepted; waiting for the operator to confirm.
    Found,
    /// Confirmed and streaming.
    Streaming,
    /// The descriptor failed the catalog check (see `refusal`).
    Refused,
    /// Was streaming, went silent.
    Lost,
}

/// Which form of the stream the sensor speaks.  Chosen by whoever opens the
/// transport (the sensor's profile); everything after the framing is shared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Wire {
    /// `nxss_proto` frames with CRC-32C.
    #[default]
    Binary,
    /// `nxss_text` checksummed ASCII lines.
    Text,
    /// Plug and play: not known yet.  Hello goes out in both forms and the
    /// form of the first valid description decides; from then on the
    /// session is `Binary` or `Text`.
    Auto,
}

/// Where a session's values go.  Implemented by the service over the vitals
/// bus (`Origin::Sensor`) and by the tests.
pub trait Publish {
    fn numeric(&mut self, slot: usize, x10: i32);
    fn group(&mut self, slot: usize, parts: &[i32]);
    fn wave(&mut self, slot: usize, samples: &[i16]);
    /// The channel reports no contact / lead off.
    fn no_contact(&mut self, slot: usize, kind: ChanKind);
}

pub struct Session {
    /// Opened as `Wire::Auto` (kept after the form is detected).
    auto: bool,
    wire: Wire,
    de: Deframer,
    lines: LineReader,
    /// Text form: the description being received (`$NXI` .. `$NXE`).
    pending: Option<Descriptor>,
    phase: Phase,
    desc: Option<Descriptor>,
    bounds: Vec<Bound>,
    /// Latest status per bound channel (same order as `bounds`).
    status: Vec<StatusCode>,
    device_status: StatusCode,
    refusal: Option<Refusal>,
    seq: u8,
    hello_at: u32,
    last_rx: u32,
    wave: Vec<i16>,
    raw: Vec<i32>,
    /// A hello was sent while `Lost`.
    rehello: bool,
    /// The same sensor answered that hello: send go on the next `tick`.
    resume: bool,
    /// Values dropped because they did not scale or did not fit the channel.
    pub dropped_values: u32,
}

impl Default for Session {
    fn default() -> Self {
        Self::new(Wire::Binary)
    }
}

impl Session {
    pub fn new(wire: Wire) -> Session {
        Session {
            auto: wire == Wire::Auto,
            wire,
            de: Deframer::new(),
            lines: LineReader::new(),
            pending: None,
            phase: Phase::Idle,
            desc: None,
            bounds: Vec::new(),
            status: Vec::new(),
            device_status: StatusCode::Ok,
            refusal: None,
            seq: 0,
            hello_at: 0,
            last_rx: 0,
            wave: Vec::with_capacity(MAX_WAVE_BATCH),
            raw: Vec::with_capacity(MAX_WAVE_BATCH),
            rehello: false,
            resume: false,
            dropped_values: 0,
        }
    }

    pub fn wire(&self) -> Wire {
        self.wire
    }
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn descriptor(&self) -> Option<&Descriptor> {
        self.desc.as_ref()
    }
    pub fn bounds(&self) -> &[Bound] {
        &self.bounds
    }
    pub fn refusal(&self) -> Option<&Refusal> {
        self.refusal.as_ref()
    }
    pub fn device_status(&self) -> StatusCode {
        self.device_status
    }
    /// Frames or lines dropped by the framing layer (bad checksum, unknown
    /// type, oversized).
    pub fn dropped_frames(&self) -> u32 {
        self.de.dropped.saturating_add(self.lines.dropped)
    }

    fn send(&mut self, ty: MsgType, tx: &mut Vec<u8>) {
        if matches!(self.wire, Wire::Binary | Wire::Auto) {
            let payload: &[u8] = if ty == MsgType::Hello {
                &[VERSION]
            } else {
                &[]
            };
            let _ = encode(ty, self.seq, payload, tx);
            self.seq = self.seq.wrapping_add(1);
        }
        if matches!(self.wire, Wire::Text | Wire::Auto) {
            match ty {
                MsgType::Hello => {
                    nxss_text::encode_line(&alloc::format!("NXH,{VERSION}"), tx);
                }
                MsgType::Start => nxss_text::encode_line("NXG", tx),
                MsgType::Stop => nxss_text::encode_line("NXP", tx),
                _ => {}
            }
        }
    }

    /// Begin (or begin again): forget the previous sensor and send hello.
    /// A session opened as `Auto` detects the form again.
    pub fn start(&mut self, now_ms: u32, tx: &mut Vec<u8>) {
        *self = Session::new(if self.auto { Wire::Auto } else { self.wire });
        self.phase = Phase::Hello;
        self.hello_at = now_ms;
        self.send(MsgType::Hello, tx);
    }

    /// The operator accepted the sensor found.  `false` unless in `Found`.
    pub fn confirm(&mut self, now_ms: u32, tx: &mut Vec<u8>) -> bool {
        if self.phase != Phase::Found {
            return false;
        }
        self.phase = Phase::Streaming;
        self.last_rx = now_ms;
        self.send(MsgType::Start, tx);
        true
    }

    /// Stop streaming and return to `Idle`.
    pub fn stop(&mut self, tx: &mut Vec<u8>) {
        if self.phase != Phase::Idle {
            self.send(MsgType::Stop, tx);
        }
        self.phase = Phase::Idle;
    }

    /// Timers: repeat hello, detect a silent sensor, resume a returned one.
    pub fn tick(&mut self, now_ms: u32, tx: &mut Vec<u8>) {
        if self.resume {
            self.resume = false;
            self.rehello = false;
            if self.phase == Phase::Lost {
                self.phase = Phase::Streaming;
                self.last_rx = now_ms;
                // Every channel starts not-ready again until it says ok.
                for s in &mut self.status {
                    *s = StatusCode::NotReady;
                }
                self.device_status = StatusCode::Ok;
                self.send(MsgType::Start, tx);
            }
        }
        match self.phase {
            Phase::Hello if now_ms.wrapping_sub(self.hello_at) >= HELLO_MS => {
                self.hello_at = now_ms;
                self.send(MsgType::Hello, tx);
            }
            Phase::Streaming if now_ms.wrapping_sub(self.last_rx) >= LOST_MS => {
                self.phase = Phase::Lost;
                self.hello_at = now_ms;
                // A sensor that was unplugged and powered up again waits
                // for hello; one that only paused ignores it.
                self.send(MsgType::Hello, tx);
                self.rehello = true;
            }
            Phase::Lost if now_ms.wrapping_sub(self.hello_at) >= HELLO_MS => {
                self.hello_at = now_ms;
                self.send(MsgType::Hello, tx);
                self.rehello = true;
            }
            _ => {}
        }
    }

    /// Bytes from the transport.
    pub fn on_bytes(&mut self, bytes: &[u8], now_ms: u32, cat: &Catalog, out: &mut impl Publish) {
        // The framing state is moved out for the call so the handlers can
        // borrow the rest of `self`.
        match self.wire {
            Wire::Binary => {
                let mut de = core::mem::take(&mut self.de);
                de.feed(bytes, |ty, _seq, payload| {
                    self.on_frame(ty, payload, now_ms, cat, out);
                });
                self.de = de;
            }
            Wire::Text => {
                let mut lines = core::mem::take(&mut self.lines);
                lines.feed(bytes, |body| self.on_line(body, now_ms, cat, out));
                self.lines = lines;
            }
            Wire::Auto => {
                // Both readers see the bytes; each ignores the other form
                // (a text line is never a valid frame and the reverse).  The
                // first description decides.
                let mut de = core::mem::take(&mut self.de);
                de.feed(bytes, |ty, _seq, payload| {
                    if ty == MsgType::Descriptor && self.wire == Wire::Auto {
                        self.wire = Wire::Binary;
                    }
                    if self.wire == Wire::Binary {
                        self.on_frame(ty, payload, now_ms, cat, out);
                    }
                });
                self.de = de;
                if self.wire == Wire::Binary {
                    self.lines = LineReader::new();
                    return;
                }
                let mut lines = core::mem::take(&mut self.lines);
                lines.feed(bytes, |body| {
                    if self.wire == Wire::Auto && body.starts_with("NXI,") {
                        self.wire = Wire::Text;
                    }
                    if self.wire == Wire::Text {
                        self.on_line(body, now_ms, cat, out);
                    }
                });
                self.lines = lines;
                if self.wire == Wire::Text {
                    // Text lines the other reader counted as bad frames.
                    self.de = Deframer::new();
                }
            }
        }
    }

    fn on_frame(
        &mut self,
        ty: MsgType,
        payload: &[u8],
        now_ms: u32,
        cat: &Catalog,
        out: &mut impl Publish,
    ) {
        match ty {
            MsgType::Descriptor => self.accept_descriptor(Descriptor::parse(payload), cat),
            MsgType::Status => {
                if let Some((ch, code)) = parse_status(payload) {
                    self.accept_status(ch, code, now_ms, out);
                }
            }
            MsgType::Data => {
                if !matches!(self.phase, Phase::Streaming | Phase::Lost) {
                    return;
                }
                let mut raw = core::mem::take(&mut self.raw);
                raw.clear();
                let channel = match Data::parse(payload, &self.bounds) {
                    Some((d, b)) if d.count <= MAX_WAVE_BATCH => {
                        raw.extend((0..d.count).filter_map(|i| d.raw(i, b.sample)));
                        Some(b.channel)
                    }
                    _ => None,
                };
                match channel {
                    Some(ch) => self.accept_values(ch, &raw, now_ms, out),
                    None => self.dropped_values = self.dropped_values.saturating_add(1),
                }
                self.raw = raw;
            }
            // Host-to-sensor types echoed back: ignored.
            MsgType::Hello | MsgType::Start | MsgType::Stop => {}
        }
    }

    fn on_line(&mut self, body: &str, now_ms: u32, cat: &Catalog, out: &mut impl Publish) {
        let Some(msg) = nxss_text::parse(body) else {
            return;
        };
        match msg {
            TextMsg::Ident {
                version,
                vendor,
                model,
                serial,
            } => {
                if matches!(self.phase, Phase::Hello | Phase::Lost) {
                    self.pending = Some(Descriptor {
                        version,
                        vendor,
                        model,
                        serial,
                        firmware: String::new(),
                        channels: Vec::new(),
                    });
                }
            }
            TextMsg::Channel(c) => {
                let Some(d) = self.pending.as_mut() else {
                    return;
                };
                if d.channels.len() >= MAX_CHANNELS {
                    // Too many: the description can no longer be accepted.
                    self.pending = None;
                    self.accept_descriptor(None, cat);
                    return;
                }
                // The kind is the catalog's.  An id the catalog does not
                // have stays Numeric and is refused by `bind` (unknown-input).
                let kind = match cat.signals.iter().find(|s| s.id == c.id).map(|s| s.kind) {
                    Some(SignalKind::Wave) => ChanKind::Wave,
                    Some(SignalKind::Group) => ChanKind::Group,
                    _ => ChanKind::Numeric,
                };
                d.channels.push(Channel {
                    channel: c.channel,
                    id: c.id,
                    kind,
                    unit: c.unit,
                    scale_exp: c.scale_exp,
                    rate_hz: c.rate_hz,
                    sample: SampleFmt::I32,
                });
            }
            TextMsg::End => {
                if let Some(d) = self.pending.take() {
                    self.accept_descriptor((!d.channels.is_empty()).then_some(d), cat);
                }
            }
            TextMsg::Status { channel, code } => self.accept_status(channel, code, now_ms, out),
            TextMsg::Data { channel, values } => {
                if !matches!(self.phase, Phase::Streaming | Phase::Lost) {
                    return;
                }
                let mut raw = core::mem::take(&mut self.raw);
                if nxss_text::values(values, MAX_WAVE_BATCH, &mut raw).is_some()
                    && self.bounds.iter().any(|b| b.channel == channel)
                {
                    self.accept_values(channel, &raw, now_ms, out);
                } else {
                    self.dropped_values = self.dropped_values.saturating_add(1);
                }
                self.raw = raw;
            }
            // Host-to-sensor sentences echoed back: ignored.
            TextMsg::Hello { .. } | TextMsg::Go | TextMsg::Stop => {}
        }
    }

    /// The sensor came back after a silence and described itself again.
    /// The operator confirmed ONE sensor: only the identical description
    /// resumes (the caller then sends go); a different device on the same
    /// wire is refused and needs a new confirmation.
    fn redescribed(&mut self, d: Option<Descriptor>) {
        if !self.rehello {
            return;
        }
        if d.is_some() && d == self.desc {
            self.resume = true;
        } else {
            self.refusal = Some(Refusal {
                code: "sensor-changed",
                channel: None,
            });
            self.phase = Phase::Refused;
        }
    }

    /// A description arrived (`None` = it could not be parsed).  Only the
    /// first one after hello counts.
    fn accept_descriptor(&mut self, d: Option<Descriptor>, cat: &Catalog) {
        if self.phase == Phase::Lost {
            self.redescribed(d);
            return;
        }
        if self.phase != Phase::Hello {
            return;
        }
        let Some(d) = d else {
            self.refusal = Some(Refusal {
                code: "bad-descriptor",
                channel: None,
            });
            self.phase = Phase::Refused;
            return;
        };
        match bind(&d, cat) {
            Ok(b) => {
                self.status = alloc::vec![StatusCode::NotReady; b.len()];
                self.bounds = b;
                self.phase = Phase::Found;
            }
            Err(r) => {
                self.refusal = Some(r);
                self.phase = Phase::Refused;
            }
        }
        self.desc = Some(d);
    }

    fn accept_status(&mut self, ch: u8, code: StatusCode, now_ms: u32, out: &mut impl Publish) {
        if !matches!(self.phase, Phase::Found | Phase::Streaming | Phase::Lost) {
            return;
        }
        self.alive(now_ms);
        if ch == STATUS_DEVICE {
            self.device_status = code;
            return;
        }
        if let Some(k) = self.bounds.iter().position(|b| b.channel == ch) {
            self.status[k] = code;
            if code == StatusCode::NoContact && self.phase == Phase::Streaming {
                out.no_contact(self.bounds[k].slot, self.bounds[k].kind);
            }
        }
    }

    fn alive(&mut self, now_ms: u32) {
        self.last_rx = now_ms;
        if self.phase == Phase::Lost {
            self.phase = Phase::Streaming;
            self.rehello = false;
        }
    }

    /// Raw integer values of one bound channel, from either wire form.
    fn accept_values(&mut self, ch: u8, raw: &[i32], now_ms: u32, out: &mut impl Publish) {
        let was_lost = self.phase == Phase::Lost;
        self.alive(now_ms);
        if was_lost || self.phase != Phase::Streaming || raw.is_empty() {
            // The message that ends a silence only proves the sensor is back.
            return;
        }
        let Some(k) = self.bounds.iter().position(|b| b.channel == ch) else {
            return;
        };
        // A device-wide fault silences every channel.
        if !status_allows_values(self.status[k]) || !status_allows_values(self.device_status) {
            return;
        }
        let b = &self.bounds[k];
        let (slot, exp, range, parts) = (b.slot, b.scale_exp, b.range, b.parts);
        let mut drop = false;
        match b.kind {
            // The newest value of the message.
            ChanKind::Numeric => match to_x10(raw[raw.len() - 1], exp) {
                Some(v) => out.numeric(slot, v),
                None => drop = true,
            },
            ChanKind::Group => {
                let mut vals = [0i32; MAX_PARTS];
                if raw.len() != parts || parts == 0 || parts > MAX_PARTS {
                    drop = true;
                } else {
                    for (v, r) in vals.iter_mut().zip(raw) {
                        match to_x10(*r, exp) {
                            Some(x) => *v = x,
                            None => drop = true,
                        }
                    }
                    if !drop {
                        out.group(slot, &vals[..parts]);
                    }
                }
            }
            ChanKind::Wave => {
                if raw.len() > MAX_WAVE_BATCH {
                    drop = true;
                } else {
                    self.wave.clear();
                    for r in raw {
                        match wave_i16(*r, exp, range) {
                            Some(s) => self.wave.push(s),
                            // A gap in a trace would shift time: drop the batch.
                            None => drop = true,
                        }
                    }
                    if !drop {
                        out.wave(slot, &self.wave);
                    }
                }
            }
        }
        if drop {
            self.dropped_values = self.dropped_values.saturating_add(1);
        }
    }
}
