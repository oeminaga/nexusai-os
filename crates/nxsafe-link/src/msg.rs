//! Message payloads: one codec per message type, no allocation.
//!
//! Types `0x1x` travel MCU -> host only and `0x2x` host -> MCU only
//! (`endpoint` enforces the direction).  The table is deliberately closed:
//! there is NO message that pauses audio, acknowledges an alarm or applies a
//! setting.  A host can only propose settings (`SettingsPropose`); the MCU
//! applies them after its own hardware CONFIRM key (spec section 5.3,
//! compromised host in scope).  `tests/msg_tests.rs` pins the table.
//!
//! Strings are UTF-8 without control characters, already display-ready: the
//! host draws them verbatim, so a decoder that let a malformed string
//! through would put it on a clinical screen.  Variable-length payloads are
//! validated in full by [`decode`]; the `entries()` iterators then re-read
//! bytes that are known good and cannot fail.
//!
//! Layouts are little-endian and listed in
//! `docs/architecture/safety-link-protocol.md`.

use crate::frame::MAX_PAYLOAD;
use crate::LinkError;

/// Caps (entries per message, bytes per string).
pub const MAX_ALARMS: usize = 10;
pub const MAX_NUMERICS: usize = 16;
pub const MAX_TECH: usize = 32;
pub const MAX_SETTINGS_ECHO: usize = 64;
pub const MAX_SETTINGS_PROPOSE: usize = 32;
pub const MAX_WAVE_CHANNELS: usize = 8;
pub const MAX_ALARM_TEXT: usize = 32;
pub const MAX_VALUE_TEXT: usize = 12;
pub const MAX_UNIT_TEXT: usize = 8;

/// "No signal" / "no part" markers.
pub const SIGNAL_NONE: u16 = 0xFFFF;
pub const PART_NONE: u8 = 0xFF;

/// Alarm priorities (IEC 60601-1-8).
pub const PRIO_LOW: u8 = 1;
pub const PRIO_MEDIUM: u8 = 2;
pub const PRIO_HIGH: u8 = 3;

/// `AlarmEntry::flags` bits.
pub const ALARM_LATCHED: u8 = 0b001;
pub const ALARM_ACKNOWLEDGED: u8 = 0b010;
pub const ALARM_TECHNICAL: u8 = 0b100;

/// `NumericEntry::quality` (0..=3 match `vitals_bus::Quality` order).
pub const QUALITY_OK: u8 = 0;
pub const QUALITY_STALE: u8 = 1;
pub const QUALITY_DISCONNECTED: u8 = 2;
pub const QUALITY_LEAD_OFF: u8 = 3;
pub const QUALITY_INVALID: u8 = 4;

/// `Wave::fmt`.
pub const WAVE_I16: u8 = 1;
pub const WAVE_I24: u8 = 2;

/// `TechEntry::code`.
pub const TECH_LEAD_OFF: u16 = 1;
pub const TECH_SENSOR_OFF: u16 = 2;
pub const TECH_LOW_PERFUSION: u16 = 3;
pub const TECH_MODULE_FAULT: u16 = 4;
pub const TECH_BATTERY_LOW: u16 = 5;
pub const TECH_ON_BATTERY: u16 = 6;
pub const TECH_SELF_TEST_FAIL: u16 = 7;
pub const TECH_SPEAKER_FAIL: u16 = 8;
pub const TECH_CATALOG_MISMATCH: u16 = 9;
pub const TECH_LINK_ERRORS: u16 = 10;
pub const TECH_DISPLAY_FAIL: u16 = 11;
/// A signal that was being measured stopped arriving (alarm core, 2026-11-17).
pub const TECH_STALE_SIGNAL: u16 = 12;
/// Neither stored settings copy was valid; the MCU fell back to defaults.
pub const TECH_SETTINGS_STORAGE: u16 = 13;
/// Highest technical code; codes are `1..=TECH_MAX`.
pub const TECH_MAX: u16 = TECH_SETTINGS_STORAGE;

/// `SettingEntry::signal_idx` values that are not a signal.
pub const SETTING_GLOBAL: u16 = 0xFFFF;
/// Unit choice: `part` is the quantity index, `value` the alt index (0 = base).
pub const SETTING_UNIT: u16 = 0xFFFE;

/// `SettingEntry::field` for a signal.
pub const FIELD_LO_MEDIUM: u8 = 1;
pub const FIELD_HI_MEDIUM: u8 = 2;
pub const FIELD_LO_HIGH: u8 = 3;
pub const FIELD_HI_HIGH: u8 = 4;
pub const FIELD_DELAY_S: u8 = 5;
pub const FIELD_ENABLED: u8 = 6;
/// `SettingEntry::field` when `signal_idx == SETTING_GLOBAL`.
pub const GLOBAL_PAUSE_DURATION_S: u8 = 1;
pub const GLOBAL_MIN_VOLUME: u8 = 2;

/// `SettingsEchoHead::staged`.
pub const STAGED_NONE: u8 = 0;
pub const STAGED_PENDING: u8 = 1;
pub const STAGED_APPLIED: u8 = 2;
pub const STAGED_REJECTED: u8 = 3;
pub const STAGED_TIMED_OUT: u8 = 4;

/// `SettingsEchoHead::reject_reason` when `staged == STAGED_REJECTED`.
pub const REJECT_OUT_OF_BOUNDS: u8 = 1;
pub const REJECT_NOT_ADJUSTABLE: u8 = 2;
pub const REJECT_UNKNOWN: u8 = 3;
pub const REJECT_PENDING: u8 = 4;
pub const REJECT_MALFORMED: u8 = 5;
/// The settings could not be written to storage; nothing was applied.
pub const REJECT_STORAGE: u8 = 6;

/// `Nak::reason`.
pub const NAK_NO_SESSION: u8 = 1;
pub const NAK_BAD_VERSION: u8 = 2;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MsgType {
    Hello = 0x01,
    HelloAck = 0x02,
    HelloFin = 0x03,
    Nak = 0x04,
    AlarmState = 0x10,
    Numerics = 0x11,
    Wave = 0x12,
    TechStatus = 0x13,
    SettingsEcho = 0x14,
    Heartbeat = 0x20,
    SettingsPropose = 0x21,
    AiAdvisory = 0x22,
    TimeSync = 0x23,
}

impl MsgType {
    pub fn from_u8(b: u8) -> Option<MsgType> {
        Some(match b {
            0x01 => MsgType::Hello,
            0x02 => MsgType::HelloAck,
            0x03 => MsgType::HelloFin,
            0x04 => MsgType::Nak,
            0x10 => MsgType::AlarmState,
            0x11 => MsgType::Numerics,
            0x12 => MsgType::Wave,
            0x13 => MsgType::TechStatus,
            0x14 => MsgType::SettingsEcho,
            0x20 => MsgType::Heartbeat,
            0x21 => MsgType::SettingsPropose,
            0x22 => MsgType::AiAdvisory,
            0x23 => MsgType::TimeSync,
            _ => return None,
        })
    }

    /// True for the types only the MCU may send.
    pub fn sent_by_mcu(self) -> bool {
        matches!(
            self,
            MsgType::HelloAck
                | MsgType::Nak
                | MsgType::AlarmState
                | MsgType::Numerics
                | MsgType::Wave
                | MsgType::TechStatus
                | MsgType::SettingsEcho
        )
    }

    pub fn is_handshake(self) -> bool {
        matches!(
            self,
            MsgType::Hello | MsgType::HelloAck | MsgType::HelloFin | MsgType::Nak
        )
    }
}

// ── Fixed-size messages ─────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hello {
    pub proto: u8,
    pub nonce: [u8; 16],
    pub fw_version: u32,
    /// The host's catalog digest.  `Hello` is untagged, so the whole payload
    /// is bound into the session key instead (`auth::session_key`): altered
    /// in flight, the handshake fails.
    pub catalog_digest: [u8; 32],
}

/// Encoded size of [`Hello`].
pub const HELLO_LEN: usize = 53;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HelloAck {
    pub proto: u8,
    pub nonce: [u8; 16],
    pub fw_version: u32,
    pub fw_hash: [u8; 32],
    pub catalog_digest: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HelloFin {
    pub catalog_digest: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Nak {
    pub reason: u8,
}

/// What the host reports it drew.  `frame_counter` counts GUI frames and must
/// keep advancing; `token` is `token::display_token` over what was shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Heartbeat {
    pub rendered_alarm_seq: u32,
    pub alarms_shown: u8,
    pub rendered_block_seq: u32,
    pub shown_mask: u16,
    pub token: u32,
    pub frame_counter: u32,
}

/// Logged by the MCU for traceability only; never enters its alarm engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiAdvisory {
    pub advisory_id: u32,
    pub model_id: u16,
    pub model_ver: u32,
    pub score_x1000: u16,
    pub inputs_hash: [u8; 32],
}

/// Wall-clock offset for the MCU's logs; alarm timing never uses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeSync {
    pub unix_ms: u64,
}

// ── Entries ────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlarmEntry<'a> {
    pub alarm_id: u16,
    pub signal_idx: u16,
    pub priority: u8,
    pub flags: u8,
    pub onset_ms: u64,
    pub text: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NumericEntry<'a> {
    pub signal_idx: u16,
    pub part: u8,
    pub quality: u8,
    pub value_x10: i32,
    pub text: &'a str,
    pub unit: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TechEntry {
    pub code: u16,
    pub signal_idx: u16,
    pub active: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingEntry {
    pub signal_idx: u16,
    pub part: u8,
    pub field: u8,
    pub value: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsEchoHead {
    pub settings_rev: u32,
    pub staged: u8,
    pub proposal_id: u32,
    pub reject_reason: u8,
    pub page: u8,
    pub pages: u8,
}

// ── Views over validated variable-length payloads ───────────────────────────

/// Active alarms.  `total_active` may exceed `count`: the MCU sends the
/// highest-priority `MAX_ALARMS` and says how many exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlarmState<'a> {
    pub alarm_seq: u32,
    pub audio_pause_remaining_s: u16,
    pub total_active: u8,
    pub count: u8,
    body: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Numerics<'a> {
    pub block_seq: u32,
    pub count: u8,
    body: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TechStatus<'a> {
    pub count: u8,
    body: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsEcho<'a> {
    pub head: SettingsEchoHead,
    pub count: u8,
    body: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsPropose<'a> {
    pub proposal_id: u32,
    pub count: u8,
    body: &'a [u8],
}

/// One block of interleaved waveform samples.  `lsb_nv` is nanovolts per
/// count (0 for arbitrary-unit waves such as pleth).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wave<'a> {
    pub first_sample_no: u32,
    pub lsb_nv: u32,
    pub fmt: u8,
    pub channels: u8,
    pub n: u8,
    signals: &'a [u8],
    data: &'a [u8],
}

impl Wave<'_> {
    /// Signal index of channel `ch`.
    pub fn signal(&self, ch: u8) -> Option<u16> {
        if ch >= self.channels {
            return None;
        }
        let at = usize::from(ch) * 2;
        let bytes = self.signals.get(at..at + 2)?;
        Some(u16::from_le_bytes(<[u8; 2]>::try_from(bytes).ok()?))
    }

    /// Sample `i` of channel `ch`, sign-extended.
    pub fn sample(&self, ch: u8, i: u8) -> Option<i32> {
        if ch >= self.channels || i >= self.n {
            return None;
        }
        let width = wave_width(self.fmt)?;
        let at = (usize::from(i) * usize::from(self.channels) + usize::from(ch)) * width;
        let bytes = self.data.get(at..at + width)?;
        match *bytes {
            [a, b] => Some(i32::from(i16::from_le_bytes([a, b]))),
            // Place the 24 bits at the top, then shift back arithmetically.
            [a, b, c] => Some(i32::from_le_bytes([0, a, b, c]) >> 8),
            _ => None,
        }
    }
}

fn wave_width(fmt: u8) -> Option<usize> {
    match fmt {
        WAVE_I16 => Some(2),
        WAVE_I24 => Some(3),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message<'a> {
    Hello(Hello),
    HelloAck(HelloAck),
    HelloFin(HelloFin),
    Nak(Nak),
    AlarmState(AlarmState<'a>),
    Numerics(Numerics<'a>),
    Wave(Wave<'a>),
    TechStatus(TechStatus<'a>),
    SettingsEcho(SettingsEcho<'a>),
    Heartbeat(Heartbeat),
    SettingsPropose(SettingsPropose<'a>),
    AiAdvisory(AiAdvisory),
    TimeSync(TimeSync),
}

// ── Cursors: every access is bounds-checked, nothing can panic ──────────────

fn text_ok(s: &str) -> bool {
    !s.chars().any(char::is_control)
}

#[derive(Clone, Copy)]
struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], LinkError> {
        if n > self.buf.len() {
            return Err(LinkError::BadPayload);
        }
        let (head, tail) = self.buf.split_at(n);
        self.buf = tail;
        Ok(head)
    }
    fn arr<const N: usize>(&mut self) -> Result<[u8; N], LinkError> {
        <[u8; N]>::try_from(self.take(N)?).map_err(|_| LinkError::BadPayload)
    }
    fn u8(&mut self) -> Result<u8, LinkError> {
        Ok(u8::from_le_bytes(self.arr()?))
    }
    fn u16(&mut self) -> Result<u16, LinkError> {
        Ok(u16::from_le_bytes(self.arr()?))
    }
    fn u32(&mut self) -> Result<u32, LinkError> {
        Ok(u32::from_le_bytes(self.arr()?))
    }
    fn u64(&mut self) -> Result<u64, LinkError> {
        Ok(u64::from_le_bytes(self.arr()?))
    }
    fn i32(&mut self) -> Result<i32, LinkError> {
        Ok(i32::from_le_bytes(self.arr()?))
    }
    fn text(&mut self, cap: usize) -> Result<&'a str, LinkError> {
        let len = usize::from(self.u8()?);
        if len > cap {
            return Err(LinkError::BadPayload);
        }
        let s = core::str::from_utf8(self.take(len)?).map_err(|_| LinkError::BadPayload)?;
        if text_ok(s) {
            Ok(s)
        } else {
            Err(LinkError::BadPayload)
        }
    }
    fn finish(&self) -> Result<(), LinkError> {
        if self.buf.is_empty() {
            Ok(())
        } else {
            Err(LinkError::BadPayload)
        }
    }
}

struct Writer<'a> {
    out: &'a mut [u8],
    at: usize,
}

impl Writer<'_> {
    fn put(&mut self, bytes: &[u8]) -> Result<(), LinkError> {
        let end = self
            .at
            .checked_add(bytes.len())
            .ok_or(LinkError::PayloadTooLarge)?;
        if end > MAX_PAYLOAD {
            return Err(LinkError::PayloadTooLarge);
        }
        self.out
            .get_mut(self.at..end)
            .ok_or(LinkError::BufferTooSmall)?
            .copy_from_slice(bytes);
        self.at = end;
        Ok(())
    }
    fn text(&mut self, s: &str, cap: usize) -> Result<(), LinkError> {
        if s.len() > cap {
            return Err(LinkError::PayloadTooLarge);
        }
        if !text_ok(s) {
            return Err(LinkError::BadPayload);
        }
        let len = u8::try_from(s.len()).map_err(|_| LinkError::PayloadTooLarge)?;
        self.put(&[len])?;
        self.put(s.as_bytes())
    }
}

fn count_u8(len: usize, cap: usize) -> Result<u8, LinkError> {
    if len > cap {
        return Err(LinkError::PayloadTooLarge);
    }
    u8::try_from(len).map_err(|_| LinkError::PayloadTooLarge)
}

// ── Entry codecs (shared by decode validation, iterators and encoders) ──────

fn read_alarm<'a>(r: &mut Reader<'a>) -> Result<AlarmEntry<'a>, LinkError> {
    let e = AlarmEntry {
        alarm_id: r.u16()?,
        signal_idx: r.u16()?,
        priority: r.u8()?,
        flags: r.u8()?,
        onset_ms: r.u64()?,
        text: r.text(MAX_ALARM_TEXT)?,
    };
    check_alarm(&e)?;
    Ok(e)
}

fn check_alarm(e: &AlarmEntry<'_>) -> Result<(), LinkError> {
    let known = ALARM_LATCHED | ALARM_ACKNOWLEDGED | ALARM_TECHNICAL;
    if !(PRIO_LOW..=PRIO_HIGH).contains(&e.priority) || e.flags & !known != 0 {
        return Err(LinkError::BadPayload);
    }
    Ok(())
}

fn read_numeric<'a>(r: &mut Reader<'a>) -> Result<NumericEntry<'a>, LinkError> {
    let e = NumericEntry {
        signal_idx: r.u16()?,
        part: r.u8()?,
        quality: r.u8()?,
        value_x10: r.i32()?,
        text: r.text(MAX_VALUE_TEXT)?,
        unit: r.text(MAX_UNIT_TEXT)?,
    };
    if e.quality > QUALITY_INVALID {
        return Err(LinkError::BadPayload);
    }
    Ok(e)
}

fn read_tech(r: &mut Reader<'_>) -> Result<TechEntry, LinkError> {
    let e = TechEntry {
        code: r.u16()?,
        signal_idx: r.u16()?,
        active: r.u8()?,
    };
    check_tech(&e)?;
    Ok(e)
}

fn check_tech(e: &TechEntry) -> Result<(), LinkError> {
    if !(TECH_LEAD_OFF..=TECH_MAX).contains(&e.code) || e.active > 1 {
        return Err(LinkError::BadPayload);
    }
    Ok(())
}

fn read_setting(r: &mut Reader<'_>) -> Result<SettingEntry, LinkError> {
    Ok(SettingEntry {
        signal_idx: r.u16()?,
        part: r.u8()?,
        field: r.u8()?,
        value: r.i32()?,
    })
}

fn put_setting(w: &mut Writer<'_>, e: &SettingEntry) -> Result<(), LinkError> {
    w.put(&e.signal_idx.to_le_bytes())?;
    w.put(&[e.part, e.field])?;
    w.put(&e.value.to_le_bytes())
}

macro_rules! entries {
    ($view:ident, $iter:ident, $item:ty, $read:ident) => {
        /// Iterator over a validated payload's entries.
        #[derive(Clone)]
        pub struct $iter<'a> {
            r: Reader<'a>,
            left: u8,
        }
        impl<'a> Iterator for $iter<'a> {
            type Item = $item;
            fn next(&mut self) -> Option<$item> {
                if self.left == 0 {
                    return None;
                }
                self.left -= 1;
                $read(&mut self.r).ok()
            }
        }
        impl<'a> $view<'a> {
            pub fn entries(&self) -> $iter<'a> {
                $iter {
                    r: Reader { buf: self.body },
                    left: self.count,
                }
            }
        }
    };
}

entries!(AlarmState, AlarmEntries, AlarmEntry<'a>, read_alarm);
entries!(Numerics, NumericEntries, NumericEntry<'a>, read_numeric);
entries!(TechStatus, TechEntries, TechEntry, read_tech);
entries!(
    SettingsEcho,
    SettingsEchoEntries,
    SettingEntry,
    read_setting
);
entries!(
    SettingsPropose,
    SettingsProposeEntries,
    SettingEntry,
    read_setting
);

/// Reads `count` entries (bounded by `cap`) and requires the payload to end
/// exactly there; returns the entry bytes.
fn validated_body<'a, T>(
    r: &mut Reader<'a>,
    count: u8,
    cap: usize,
    read: impl Fn(&mut Reader<'a>) -> Result<T, LinkError>,
) -> Result<&'a [u8], LinkError> {
    if usize::from(count) > cap {
        return Err(LinkError::BadPayload);
    }
    let body = r.buf;
    for _ in 0..count {
        read(r)?;
    }
    r.finish()?;
    Ok(body)
}

// ── Decode ────────────────────────────────────────────────────────────────

/// Decodes and fully validates one payload.
pub fn decode(t: MsgType, payload: &[u8]) -> Result<Message<'_>, LinkError> {
    let mut r = Reader { buf: payload };
    let msg = match t {
        MsgType::Hello => Message::Hello(Hello {
            proto: r.u8()?,
            nonce: r.arr()?,
            fw_version: r.u32()?,
            catalog_digest: r.arr()?,
        }),
        MsgType::HelloAck => Message::HelloAck(HelloAck {
            proto: r.u8()?,
            nonce: r.arr()?,
            fw_version: r.u32()?,
            fw_hash: r.arr()?,
            catalog_digest: r.arr()?,
        }),
        MsgType::HelloFin => Message::HelloFin(HelloFin {
            catalog_digest: r.arr()?,
        }),
        MsgType::Nak => {
            let reason = r.u8()?;
            if !(NAK_NO_SESSION..=NAK_BAD_VERSION).contains(&reason) {
                return Err(LinkError::BadPayload);
            }
            Message::Nak(Nak { reason })
        }
        MsgType::AlarmState => {
            let (alarm_seq, audio_pause_remaining_s) = (r.u32()?, r.u16()?);
            let (total_active, count) = (r.u8()?, r.u8()?);
            let body = validated_body(&mut r, count, MAX_ALARMS, read_alarm)?;
            Message::AlarmState(AlarmState {
                alarm_seq,
                audio_pause_remaining_s,
                total_active,
                count,
                body,
            })
        }
        MsgType::Numerics => {
            let (block_seq, count) = (r.u32()?, r.u8()?);
            let body = validated_body(&mut r, count, MAX_NUMERICS, read_numeric)?;
            Message::Numerics(Numerics {
                block_seq,
                count,
                body,
            })
        }
        MsgType::Wave => {
            let (first_sample_no, lsb_nv) = (r.u32()?, r.u32()?);
            let (fmt, channels, n) = (r.u8()?, r.u8()?, r.u8()?);
            let width = wave_width(fmt).ok_or(LinkError::BadPayload)?;
            if channels == 0 || usize::from(channels) > MAX_WAVE_CHANNELS {
                return Err(LinkError::BadPayload);
            }
            let signals = r.take(usize::from(channels) * 2)?;
            let data = r.take(usize::from(n) * usize::from(channels) * width)?;
            Message::Wave(Wave {
                first_sample_no,
                lsb_nv,
                fmt,
                channels,
                n,
                signals,
                data,
            })
        }
        MsgType::TechStatus => {
            let count = r.u8()?;
            let body = validated_body(&mut r, count, MAX_TECH, read_tech)?;
            Message::TechStatus(TechStatus { count, body })
        }
        MsgType::SettingsEcho => {
            let head = SettingsEchoHead {
                settings_rev: r.u32()?,
                staged: r.u8()?,
                proposal_id: r.u32()?,
                reject_reason: r.u8()?,
                page: r.u8()?,
                pages: r.u8()?,
            };
            if head.staged > STAGED_TIMED_OUT {
                return Err(LinkError::BadPayload);
            }
            let count = r.u8()?;
            let body = validated_body(&mut r, count, MAX_SETTINGS_ECHO, read_setting)?;
            Message::SettingsEcho(SettingsEcho { head, count, body })
        }
        MsgType::Heartbeat => Message::Heartbeat(Heartbeat {
            rendered_alarm_seq: r.u32()?,
            alarms_shown: r.u8()?,
            rendered_block_seq: r.u32()?,
            shown_mask: r.u16()?,
            token: r.u32()?,
            frame_counter: r.u32()?,
        }),
        MsgType::SettingsPropose => {
            let (proposal_id, count) = (r.u32()?, r.u8()?);
            let body = validated_body(&mut r, count, MAX_SETTINGS_PROPOSE, read_setting)?;
            Message::SettingsPropose(SettingsPropose {
                proposal_id,
                count,
                body,
            })
        }
        MsgType::AiAdvisory => Message::AiAdvisory(AiAdvisory {
            advisory_id: r.u32()?,
            model_id: r.u16()?,
            model_ver: r.u32()?,
            score_x1000: r.u16()?,
            inputs_hash: r.arr()?,
        }),
        MsgType::TimeSync => Message::TimeSync(TimeSync { unix_ms: r.u64()? }),
    };
    r.finish()?;
    Ok(msg)
}

// ── Encode ────────────────────────────────────────────────────────────────

pub fn encode_hello(m: &Hello, out: &mut [u8]) -> Result<usize, LinkError> {
    let mut w = Writer { out, at: 0 };
    w.put(&[m.proto])?;
    w.put(&m.nonce)?;
    w.put(&m.fw_version.to_le_bytes())?;
    w.put(&m.catalog_digest)?;
    Ok(w.at)
}

pub fn encode_hello_ack(m: &HelloAck, out: &mut [u8]) -> Result<usize, LinkError> {
    let mut w = Writer { out, at: 0 };
    w.put(&[m.proto])?;
    w.put(&m.nonce)?;
    w.put(&m.fw_version.to_le_bytes())?;
    w.put(&m.fw_hash)?;
    w.put(&m.catalog_digest)?;
    Ok(w.at)
}

pub fn encode_hello_fin(m: &HelloFin, out: &mut [u8]) -> Result<usize, LinkError> {
    let mut w = Writer { out, at: 0 };
    w.put(&m.catalog_digest)?;
    Ok(w.at)
}

pub fn encode_nak(reason: u8, out: &mut [u8]) -> Result<usize, LinkError> {
    if !(NAK_NO_SESSION..=NAK_BAD_VERSION).contains(&reason) {
        return Err(LinkError::BadPayload);
    }
    let mut w = Writer { out, at: 0 };
    w.put(&[reason])?;
    Ok(w.at)
}

pub fn encode_alarm_state(
    alarm_seq: u32,
    audio_pause_remaining_s: u16,
    total_active: u8,
    entries: &[AlarmEntry<'_>],
    out: &mut [u8],
) -> Result<usize, LinkError> {
    let count = count_u8(entries.len(), MAX_ALARMS)?;
    let mut w = Writer { out, at: 0 };
    w.put(&alarm_seq.to_le_bytes())?;
    w.put(&audio_pause_remaining_s.to_le_bytes())?;
    w.put(&[total_active, count])?;
    for e in entries {
        check_alarm(e)?;
        w.put(&e.alarm_id.to_le_bytes())?;
        w.put(&e.signal_idx.to_le_bytes())?;
        w.put(&[e.priority, e.flags])?;
        w.put(&e.onset_ms.to_le_bytes())?;
        w.text(e.text, MAX_ALARM_TEXT)?;
    }
    Ok(w.at)
}

pub fn encode_numerics(
    block_seq: u32,
    entries: &[NumericEntry<'_>],
    out: &mut [u8],
) -> Result<usize, LinkError> {
    let count = count_u8(entries.len(), MAX_NUMERICS)?;
    let mut w = Writer { out, at: 0 };
    w.put(&block_seq.to_le_bytes())?;
    w.put(&[count])?;
    for e in entries {
        if e.quality > QUALITY_INVALID {
            return Err(LinkError::BadPayload);
        }
        w.put(&e.signal_idx.to_le_bytes())?;
        w.put(&[e.part, e.quality])?;
        w.put(&e.value_x10.to_le_bytes())?;
        w.text(e.text, MAX_VALUE_TEXT)?;
        w.text(e.unit, MAX_UNIT_TEXT)?;
    }
    Ok(w.at)
}

/// `samples` are interleaved (`sample 0 of every channel`, then sample 1, …)
/// and must fit the format's range.
pub fn encode_wave(
    first_sample_no: u32,
    lsb_nv: u32,
    fmt: u8,
    signals: &[u16],
    samples: &[i32],
    out: &mut [u8],
) -> Result<usize, LinkError> {
    let width = wave_width(fmt).ok_or(LinkError::BadPayload)?;
    if signals.is_empty() || signals.len() > MAX_WAVE_CHANNELS {
        return Err(LinkError::BadPayload);
    }
    // `is_multiple_of` needs Rust 1.87; this crate's floor is 1.82.
    #[allow(clippy::manual_is_multiple_of)]
    if samples.len() % signals.len() != 0 {
        return Err(LinkError::BadPayload);
    }
    let channels = u8::try_from(signals.len()).map_err(|_| LinkError::BadPayload)?;
    let n = u8::try_from(samples.len() / signals.len()).map_err(|_| LinkError::PayloadTooLarge)?;
    let mut w = Writer { out, at: 0 };
    w.put(&first_sample_no.to_le_bytes())?;
    w.put(&lsb_nv.to_le_bytes())?;
    w.put(&[fmt, channels, n])?;
    for s in signals {
        w.put(&s.to_le_bytes())?;
    }
    if w.at + samples.len() * width > MAX_PAYLOAD {
        return Err(LinkError::PayloadTooLarge);
    }
    for &s in samples {
        if width == 2 {
            let v = i16::try_from(s).map_err(|_| LinkError::BadPayload)?;
            w.put(&v.to_le_bytes())?;
        } else {
            if !(-0x80_0000..=0x7F_FFFF).contains(&s) {
                return Err(LinkError::BadPayload);
            }
            let [a, b, c, _] = s.to_le_bytes();
            w.put(&[a, b, c])?;
        }
    }
    Ok(w.at)
}

pub fn encode_tech_status(entries: &[TechEntry], out: &mut [u8]) -> Result<usize, LinkError> {
    let count = count_u8(entries.len(), MAX_TECH)?;
    let mut w = Writer { out, at: 0 };
    w.put(&[count])?;
    for e in entries {
        check_tech(e)?;
        w.put(&e.code.to_le_bytes())?;
        w.put(&e.signal_idx.to_le_bytes())?;
        w.put(&[e.active])?;
    }
    Ok(w.at)
}

pub fn encode_settings_echo(
    head: &SettingsEchoHead,
    entries: &[SettingEntry],
    out: &mut [u8],
) -> Result<usize, LinkError> {
    let count = count_u8(entries.len(), MAX_SETTINGS_ECHO)?;
    if head.staged > STAGED_TIMED_OUT {
        return Err(LinkError::BadPayload);
    }
    let mut w = Writer { out, at: 0 };
    w.put(&head.settings_rev.to_le_bytes())?;
    w.put(&[head.staged])?;
    w.put(&head.proposal_id.to_le_bytes())?;
    w.put(&[head.reject_reason, head.page, head.pages, count])?;
    for e in entries {
        put_setting(&mut w, e)?;
    }
    Ok(w.at)
}

pub fn encode_settings_propose(
    proposal_id: u32,
    entries: &[SettingEntry],
    out: &mut [u8],
) -> Result<usize, LinkError> {
    let count = count_u8(entries.len(), MAX_SETTINGS_PROPOSE)?;
    let mut w = Writer { out, at: 0 };
    w.put(&proposal_id.to_le_bytes())?;
    w.put(&[count])?;
    for e in entries {
        put_setting(&mut w, e)?;
    }
    Ok(w.at)
}

pub fn encode_heartbeat(m: &Heartbeat, out: &mut [u8]) -> Result<usize, LinkError> {
    let mut w = Writer { out, at: 0 };
    w.put(&m.rendered_alarm_seq.to_le_bytes())?;
    w.put(&[m.alarms_shown])?;
    w.put(&m.rendered_block_seq.to_le_bytes())?;
    w.put(&m.shown_mask.to_le_bytes())?;
    w.put(&m.token.to_le_bytes())?;
    w.put(&m.frame_counter.to_le_bytes())?;
    Ok(w.at)
}

pub fn encode_ai_advisory(m: &AiAdvisory, out: &mut [u8]) -> Result<usize, LinkError> {
    let mut w = Writer { out, at: 0 };
    w.put(&m.advisory_id.to_le_bytes())?;
    w.put(&m.model_id.to_le_bytes())?;
    w.put(&m.model_ver.to_le_bytes())?;
    w.put(&m.score_x1000.to_le_bytes())?;
    w.put(&m.inputs_hash)?;
    Ok(w.at)
}

pub fn encode_time_sync(unix_ms: u64, out: &mut [u8]) -> Result<usize, LinkError> {
    let mut w = Writer { out, at: 0 };
    w.put(&unix_ms.to_le_bytes())?;
    Ok(w.at)
}
