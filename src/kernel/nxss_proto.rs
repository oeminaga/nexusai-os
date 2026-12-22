//! NXSS - the `NexusAI` sensor stream protocol (2026-11-30, sensor sources).
//!
//! The wire format of the universal sensor driver: a sensor with its own
//! microcontroller describes itself (`DESCRIPTOR`) and streams values
//! (`DATA`, `STATUS`) over a byte stream (UART header, USB CDC-ACM), so a
//! product needs a data profile and no `NexusAI` driver.  Vendor-facing
//! reference: `docs/development/sensor-developer-framework.md` section 4.
//!
//! Pure leaf: `alloc` + `medical_catalog` only, no I/O, no clock, so
//! `tests/medical_gui_tests.rs` mounts the REAL module.  Everything here
//! parses bytes from an UNTRUSTED device: every read is bounds-checked, every
//! length is capped, no input can panic or allocate without bound
//! (IEC 81001-5-1 input validation; the Group G lesson - checked UTF-8 only).
//!
//! What this module decides and what it does not:
//! * a descriptor is accepted only when every channel names a catalog signal
//!   with the catalog's kind, unit and (waves) sample rate - a sensor cannot
//!   introduce a signal or relabel a unit;
//! * values are scaled to the bus's fixed point here, with overflow refused
//!   (`None`), never wrapped;
//! * nothing here publishes: the caller publishes as `Origin::Sensor`, which
//!   the GUI shows without limit checks (`vitals_bus::violation_from`).
#![allow(dead_code)] // transports and the source service come in later steps

use super::medical_catalog::{Catalog, SignalKind};
use alloc::string::String;
use alloc::vec::Vec;

/// Start of frame, `"NX"`.
pub const SOF: [u8; 2] = [0x4E, 0x58];
/// The protocol version this host speaks.
pub const VERSION: u8 = 1;
/// Largest payload a frame may carry.
pub const MAX_PAYLOAD: usize = 1024;
/// SOF + type + seq + len.
pub const HEADER_LEN: usize = 6;
pub const CRC_LEN: usize = 4;
/// Channels one sensor may declare.
pub const MAX_CHANNELS: usize = 32;
/// Longest descriptor string (vendor, model, serial, firmware, id, unit).
pub const MAX_STR: usize = 32;
/// `scale_exp` bounds: value = raw * 10^exp.
pub const MAX_SCALE_EXP: i8 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MsgType {
    Hello = 1,
    Descriptor = 2,
    Start = 3,
    Stop = 4,
    Data = 5,
    Status = 6,
}

impl MsgType {
    pub fn from_u8(b: u8) -> Option<MsgType> {
        Some(match b {
            1 => MsgType::Hello,
            2 => MsgType::Descriptor,
            3 => MsgType::Start,
            4 => MsgType::Stop,
            5 => MsgType::Data,
            6 => MsgType::Status,
            _ => return None,
        })
    }
}

/// CRC-32C (Castagnoli, reflected, init and final XOR `0xFFFF_FFFF`) - the
/// polynomial the safety link uses.  Bitwise: frames are small and this
/// module must stay table-free and dependency-free.
pub fn crc32c(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0x82F6_3B78 & mask);
        }
    }
    !crc
}

/// Append one frame to `out`.  `None` (nothing appended) when the payload is
/// too long.
pub fn encode(ty: MsgType, seq: u8, payload: &[u8], out: &mut Vec<u8>) -> Option<()> {
    if payload.len() > MAX_PAYLOAD {
        return None;
    }
    let len = u16::try_from(payload.len()).ok()?;
    let start = out.len();
    out.extend_from_slice(&SOF);
    out.push(ty as u8);
    out.push(seq);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(payload);
    let crc = crc32c(&out[start + 2..]);
    out.extend_from_slice(&crc.to_le_bytes());
    Some(())
}

/// Byte-stream deframer.  Feed whatever the transport delivered; it finds
/// `SOF`, checks the length and the CRC, and resynchronises after garbage.
/// The buffer never grows past one maximal frame.
pub struct Deframer {
    buf: Vec<u8>,
    /// Frames dropped for a bad CRC, an unknown type or an oversized length.
    pub dropped: u32,
}

impl Default for Deframer {
    fn default() -> Self {
        Self::new()
    }
}

impl Deframer {
    pub fn new() -> Deframer {
        Deframer {
            buf: Vec::with_capacity(HEADER_LEN + MAX_PAYLOAD + CRC_LEN),
            dropped: 0,
        }
    }

    /// Consume `bytes`, calling `sink(type, seq, payload)` for every valid
    /// frame in order.
    pub fn feed(&mut self, bytes: &[u8], mut sink: impl FnMut(MsgType, u8, &[u8])) {
        for &b in bytes {
            self.buf.push(b);
            self.drain(&mut sink);
        }
    }

    fn drain(&mut self, sink: &mut impl FnMut(MsgType, u8, &[u8])) {
        loop {
            // Align on SOF.
            match self.buf.len() {
                0 => return,
                1 => {
                    if self.buf[0] != SOF[0] {
                        self.buf.clear();
                    }
                    return;
                }
                _ => {}
            }
            if self.buf[0] != SOF[0] || self.buf[1] != SOF[1] {
                self.buf.remove(0);
                continue;
            }
            if self.buf.len() < HEADER_LEN {
                return;
            }
            let len = usize::from(u16::from_le_bytes([self.buf[4], self.buf[5]]));
            if len > MAX_PAYLOAD || MsgType::from_u8(self.buf[2]).is_none() {
                // Not a frame we accept: skip this SOF and look for the next.
                self.dropped = self.dropped.saturating_add(1);
                self.buf.remove(0);
                continue;
            }
            let total = HEADER_LEN + len + CRC_LEN;
            if self.buf.len() < total {
                return;
            }
            let body_end = HEADER_LEN + len;
            let want = u32::from_le_bytes([
                self.buf[body_end],
                self.buf[body_end + 1],
                self.buf[body_end + 2],
                self.buf[body_end + 3],
            ]);
            if crc32c(&self.buf[2..body_end]) == want {
                if let Some(ty) = MsgType::from_u8(self.buf[2]) {
                    // Borrowed: no allocation per frame (the publish path
                    // must not depend on the heap).
                    sink(ty, self.buf[3], &self.buf[HEADER_LEN..body_end]);
                }
                self.buf.drain(..total);
            } else {
                self.dropped = self.dropped.saturating_add(1);
                self.buf.remove(0);
            }
        }
    }
}

/// Bounds-checked little-endian reader over an untrusted payload.
struct Rd<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Rd<'a> {
    fn new(b: &'a [u8]) -> Rd<'a> {
        Rd { b, at: 0 }
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let s = self.b.get(self.at..end)?;
        self.at = end;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|s| s[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|s| u16::from_le_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    /// Length-prefixed printable ASCII, at most `MAX_STR` bytes.  ASCII only:
    /// these strings reach the console and the audit log.
    fn text(&mut self) -> Option<String> {
        let n = usize::from(self.u8()?);
        if n > MAX_STR {
            return None;
        }
        let s = self.take(n)?;
        if !s.iter().all(|c| (0x20..0x7F).contains(c)) {
            return None;
        }
        core::str::from_utf8(s).ok().map(String::from)
    }
    fn done(&self) -> bool {
        self.at == self.b.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChanKind {
    Numeric,
    Group,
    Wave,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleFmt {
    I16,
    I32,
}

impl SampleFmt {
    pub fn width(self) -> usize {
        match self {
            SampleFmt::I16 => 2,
            SampleFmt::I32 => 4,
        }
    }
}

/// One channel as the sensor declared it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel {
    pub channel: u8,
    /// Catalog signal id the channel claims to feed.
    pub id: String,
    pub kind: ChanKind,
    pub unit: String,
    /// value = raw * 10^`scale_exp`.
    pub scale_exp: i8,
    /// Waves only.
    pub rate_hz: u16,
    pub sample: SampleFmt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Descriptor {
    pub version: u8,
    pub vendor: String,
    pub model: String,
    pub serial: String,
    pub firmware: String,
    pub channels: Vec<Channel>,
}

impl Descriptor {
    /// Parse a `DESCRIPTOR` payload.  `None` for anything malformed,
    /// truncated, over a cap or with trailing bytes.
    pub fn parse(payload: &[u8]) -> Option<Descriptor> {
        let mut r = Rd::new(payload);
        let version = r.u8()?;
        let vendor = r.text()?;
        let model = r.text()?;
        let serial = r.text()?;
        let firmware = r.text()?;
        let n = usize::from(r.u8()?);
        if n == 0 || n > MAX_CHANNELS {
            return None;
        }
        let mut channels = Vec::with_capacity(n);
        for _ in 0..n {
            let channel = r.u8()?;
            let id = r.text()?;
            let kind = match r.u8()? {
                0 => ChanKind::Numeric,
                1 => ChanKind::Group,
                2 => ChanKind::Wave,
                _ => return None,
            };
            let unit = r.text()?;
            let scale_exp = i8::from_le_bytes([r.u8()?]);
            let rate_hz = r.u16()?;
            let sample = match r.u8()? {
                0 => SampleFmt::I16,
                1 => SampleFmt::I32,
                _ => return None,
            };
            channels.push(Channel {
                channel,
                id,
                kind,
                unit,
                scale_exp,
                rate_hz,
                sample,
            });
        }
        if !r.done() {
            return None;
        }
        Some(Descriptor {
            version,
            vendor,
            model,
            serial,
            firmware,
            channels,
        })
    }

    /// Serialise (the emulator, the conformance tool's fixtures and the
    /// tests build descriptors with the same code the parser is tested
    /// against).  `None` when a string is too long.
    pub fn encode(&self) -> Option<Vec<u8>> {
        fn text(out: &mut Vec<u8>, s: &str) -> Option<()> {
            if s.len() > MAX_STR {
                return None;
            }
            out.push(u8::try_from(s.len()).ok()?);
            out.extend_from_slice(s.as_bytes());
            Some(())
        }
        let mut out = Vec::new();
        out.push(self.version);
        text(&mut out, &self.vendor)?;
        text(&mut out, &self.model)?;
        text(&mut out, &self.serial)?;
        text(&mut out, &self.firmware)?;
        out.push(u8::try_from(self.channels.len()).ok()?);
        for c in &self.channels {
            out.push(c.channel);
            text(&mut out, &c.id)?;
            out.push(match c.kind {
                ChanKind::Numeric => 0,
                ChanKind::Group => 1,
                ChanKind::Wave => 2,
            });
            text(&mut out, &c.unit)?;
            out.extend_from_slice(&c.scale_exp.to_le_bytes());
            out.extend_from_slice(&c.rate_hz.to_le_bytes());
            out.push(match c.sample {
                SampleFmt::I16 => 0,
                SampleFmt::I32 => 1,
            });
        }
        Some(out)
    }
}

/// Why a sensor was refused.  The codes are the stable contract with the
/// conformance tool and the wizard text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    /// The channel at fault (`None` for a whole-descriptor refusal).
    pub channel: Option<u8>,
}

/// A descriptor channel resolved against the catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bound {
    pub channel: u8,
    /// Catalog index = bus slot.
    pub slot: usize,
    pub kind: ChanKind,
    pub scale_exp: i8,
    pub sample: SampleFmt,
    /// Group signals: how many parts one `DATA` message must carry.
    pub parts: usize,
    /// Waves: the catalog display range x10.
    pub range: (i32, i32),
}

/// A catalog unit as it is written on the wire.  Descriptions are printable
/// ASCII (they reach the console and the audit log, and a sensor's firmware
/// should not need UTF-8), but the catalog shows `°C`, `µV`, `µS` and has a
/// signal with no unit at all - which the text form cannot carry as an empty
/// field.  The rule, also in the standard (section 5.2):
/// `°` -> `deg`, `µ` -> `u`, no unit -> `1` (the UCUM code for unity).  Any
/// other non-ASCII character becomes `?`, which no sensor can send, and a
/// host test keeps the shipped catalog free of that case.
pub fn wire_unit(unit: &str) -> String {
    if unit.is_empty() {
        return String::from("1");
    }
    let mut out = String::with_capacity(unit.len() + 2);
    for ch in unit.chars() {
        match ch {
            '\u{b0}' => out.push_str("deg"),
            // MICRO SIGN and GREEK SMALL LETTER MU.
            '\u{b5}' | '\u{3bc}' => out.push('u'),
            c if c.is_ascii() && !c.is_ascii_control() => out.push(c),
            _ => out.push('?'),
        }
    }
    out
}

/// Check a descriptor against the catalog.  All channels must pass: a sensor
/// that is wrong about one signal is not trusted for the others.
pub fn bind(d: &Descriptor, cat: &Catalog) -> Result<Vec<Bound>, Refusal> {
    let refuse = |code: &'static str, channel: Option<u8>| Err(Refusal { code, channel });
    if d.version != VERSION {
        return refuse("bad-version", None);
    }
    let mut out: Vec<Bound> = Vec::with_capacity(d.channels.len());
    for c in &d.channels {
        let ch = Some(c.channel);
        if out.iter().any(|b| b.channel == c.channel) {
            return refuse("dup-channel", ch);
        }
        let Some(slot) = cat.signals.iter().position(|s| s.id == c.id) else {
            return refuse("unknown-input", ch);
        };
        if out.iter().any(|b| b.slot == slot) {
            return refuse("dup-input", ch);
        }
        let sig = &cat.signals[slot];
        let kind_ok = matches!(
            (c.kind, sig.kind),
            (ChanKind::Numeric, SignalKind::Numeric)
                | (ChanKind::Group, SignalKind::Group)
                | (ChanKind::Wave, SignalKind::Wave)
        );
        if !kind_ok {
            return refuse("bad-kind", ch);
        }
        // The catalog unit, exactly (in its wire spelling): a host-side unit
        // conversion would be a second place a clinical number can go wrong.
        if c.unit != wire_unit(&sig.unit) {
            return refuse("bad-unit", ch);
        }
        if !(-MAX_SCALE_EXP..=MAX_SCALE_EXP).contains(&c.scale_exp) {
            return refuse("bad-scale", ch);
        }
        if c.kind == ChanKind::Wave {
            if c.rate_hz == 0 || c.rate_hz != sig.rate_hz {
                return refuse("bad-rate", ch);
            }
            if sig.range.1 <= sig.range.0 {
                return refuse("no-range", ch);
            }
        }
        out.push(Bound {
            channel: c.channel,
            slot,
            kind: c.kind,
            scale_exp: c.scale_exp,
            sample: c.sample,
            parts: sig.parts.len(),
            range: sig.range,
        });
    }
    Ok(out)
}

/// A `DATA` payload's header; the samples follow at `samples`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Data<'a> {
    pub channel: u8,
    /// The sensor's own clock.  Informational: the bus stamps with the host
    /// clock, so a sensor cannot make an old value look fresh.
    pub t_ms: u32,
    pub count: usize,
    samples: &'a [u8],
}

impl<'a> Data<'a> {
    /// Parse a `DATA` payload for a bound channel.  `None` for an unbound
    /// channel, an empty message, or a length that does not match `count`
    /// samples of the channel's declared width.
    pub fn parse<'b>(payload: &'a [u8], bounds: &'b [Bound]) -> Option<(Data<'a>, &'b Bound)> {
        let mut r = Rd::new(payload);
        let channel = r.u8()?;
        let t_ms = r.u32()?;
        let count = usize::from(r.u16()?);
        let b = bounds.iter().find(|b| b.channel == channel)?;
        let samples = r.take(count.checked_mul(b.sample.width())?)?;
        if !r.done() || count == 0 {
            return None;
        }
        Some((
            Data {
                channel,
                t_ms,
                count,
                samples,
            },
            b,
        ))
    }

    /// Raw sample `i`.
    pub fn raw(&self, i: usize, fmt: SampleFmt) -> Option<i32> {
        let w = fmt.width();
        let at = i.checked_mul(w)?;
        let s = self.samples.get(at..at.checked_add(w)?)?;
        Some(match fmt {
            SampleFmt::I16 => i32::from(i16::from_le_bytes([s[0], s[1]])),
            SampleFmt::I32 => i32::from_le_bytes([s[0], s[1], s[2], s[3]]),
        })
    }
}

fn pow10(e: u32) -> i128 {
    10i128.pow(e)
}

/// `raw * 10^scale_exp` as the bus's x10 fixed point, rounded half away
/// from zero.  `None` on overflow or an out-of-bounds exponent - never a
/// wrapped number.
pub fn to_x10(raw: i32, scale_exp: i8) -> Option<i32> {
    if !(-MAX_SCALE_EXP..=MAX_SCALE_EXP).contains(&scale_exp) {
        return None;
    }
    let e = i32::from(scale_exp) + 1;
    let v = i128::from(raw);
    let x = if e >= 0 {
        v.checked_mul(pow10(e.unsigned_abs()))?
    } else {
        let d = pow10(e.unsigned_abs());
        let half = d / 2;
        if v >= 0 {
            (v + half) / d
        } else {
            (v - half) / d
        }
    };
    i32::try_from(x).ok()
}

/// A wave sample (`raw * 10^scale_exp`, in the catalog unit) mapped onto the
/// bus's i16 the way the simulator maps it (`range` x10 spans the whole
/// i16).  Computed from the raw value, not through x10, so a small-range
/// wave (pleth 0..1) keeps its resolution.  Out-of-range values clamp.
pub fn wave_i16(raw: i32, scale_exp: i8, range: (i32, i32)) -> Option<i16> {
    if !(-MAX_SCALE_EXP..=MAX_SCALE_EXP).contains(&scale_exp) || range.1 <= range.0 {
        return None;
    }
    let e = i32::from(scale_exp) + 1;
    let p = pow10(e.unsigned_abs());
    let span = i128::from(range.1) - i128::from(range.0);
    // (value_x10 - lo) / span, as num / den.
    let (num, den) = if e >= 0 {
        (i128::from(raw) * p - i128::from(range.0), span)
    } else {
        (i128::from(raw) - i128::from(range.0) * p, span * p)
    };
    let scaled = num.checked_mul(65535)?;
    let pos = (2 * scaled + den).div_euclid(2 * den);
    let s = pos.clamp(0, 65535) - 32768;
    i16::try_from(s).ok()
}

/// `STATUS` codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusCode {
    Ok,
    NotReady,
    /// Lead off / no contact.
    NoContact,
    OutOfRange,
    LowBattery,
    SelfTestFailed,
}

impl StatusCode {
    pub fn from_u8(b: u8) -> Option<StatusCode> {
        Some(match b {
            0 => StatusCode::Ok,
            1 => StatusCode::NotReady,
            2 => StatusCode::NoContact,
            3 => StatusCode::OutOfRange,
            4 => StatusCode::LowBattery,
            5 => StatusCode::SelfTestFailed,
            _ => return None,
        })
    }
    pub fn as_u8(self) -> u8 {
        match self {
            StatusCode::Ok => 0,
            StatusCode::NotReady => 1,
            StatusCode::NoContact => 2,
            StatusCode::OutOfRange => 3,
            StatusCode::LowBattery => 4,
            StatusCode::SelfTestFailed => 5,
        }
    }
}

/// Channel a `STATUS` uses for the whole device.
pub const STATUS_DEVICE: u8 = 0xFF;

/// Parse a `STATUS` payload: (channel, code).
pub fn parse_status(payload: &[u8]) -> Option<(u8, StatusCode)> {
    let mut r = Rd::new(payload);
    let channel = r.u8()?;
    let code = StatusCode::from_u8(r.u8()?)?;
    r.done().then_some((channel, code))
}

/// May values of a channel in this state be published?  Only `Ok` and
/// `LowBattery` (still measuring; the wizard shows the battery note).
/// Everything else publishes nothing, so the bus goes `Stale` and the screen
/// shows `---` - a sensor's "not ready" must never look like a reading.
pub fn status_allows_values(c: StatusCode) -> bool {
    matches!(c, StatusCode::Ok | StatusCode::LowBattery)
}
