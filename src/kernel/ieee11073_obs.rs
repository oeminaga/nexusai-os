//! ISO/IEEE 11073-20601 observation decode and the bounded store of recent
//! measurements (2026-12-12).
//!
//! Pure leaf: `core` only, no allocation, no I/O, so the host test crates
//! mount it directly.  Every byte it reads comes from an UNTRUSTED peer
//! (bounded walks, checked slicing, no panics, exact length fields).
//!
//! Until this file the manager (`ieee11073d.rs`) counted event reports and
//! dropped them: `ieee11073::parse_prst_event_report` returns header metadata
//! and, for one event type, an observation COUNT.  This leaf decodes the
//! values of the report forms below and keeps the newest ones per agent in
//! RAM.  Measurement values are PHI: nothing here formats a value into a
//! log, audit or error string - `ObsError` variants carry no payload, and
//! the only reader is the operator's console verb.
//!
//! Report forms decoded (`decode_event_info`):
//!
//! - `0xF001` COMPACT: the NexusAI report `ieee11073::
//!   build_prst_measurements` emits (handle, 16-bit code, unit, signed
//!   16-bit value, decimal precision).  A PRIVATE event type: until
//!   2026-12-12 it was sent as 0x0D1C, which is MDC_NOTI_CONFIG in
//!   ISO/IEEE 11073-10101.  A configuration report (0x0D1C) is not decoded
//!   here; the listener answers it.
//! - `0x0D1D` MDC_NOTI_SCAN_REPORT_FIXED and `0x0D1F` ..._MP_FIXED: the
//!   attribute layout comes from the agent's configuration, so only the
//!   STANDARD configurations in `STD_OBJECTS` decode, and - since
//!   2026-12-13 - an EXTENDED configuration whose configuration report
//!   [`parse_config_report`] accepted for this association ([`ExtConfig`]).
//! - `0x0D1E` MDC_NOTI_SCAN_REPORT_VAR and `0x0D20` ..._MP_VAR: attribute
//!   lists are self-describing, so any configuration decodes; type and unit
//!   come from the report's own attributes, else from the standard
//!   configuration, else stay 0 (shown as unknown).
//!
//! The nomenclature codes and standard-configuration layouts below were
//! written from the published 11073-10101 / -104xx tables without a test
//! suite or a real agent to check against: treat them as unverified until a
//! device has been seen on the wire.
#![allow(dead_code)]

// ── Event types (11073-10101 partition 3) ───────────────────────────────────
/// The NexusAI compact report (`ieee11073::NX_NOTI_SCAN_REPORT_COMPACT`).
pub const NOTI_NX_COMPACT: u16 = 0xF001;
pub const NOTI_SCAN_FIXED: u16 = 0x0D1D;
pub const NOTI_SCAN_VAR: u16 = 0x0D1E;
pub const NOTI_SCAN_MP_FIXED: u16 = 0x0D1F;
pub const NOTI_SCAN_MP_VAR: u16 = 0x0D20;

// ── Attribute ids (11073-10101 partition 1) ─────────────────────────────────
pub const ATTR_ID_TYPE: u16 = 2351;
pub const ATTR_NU_VAL_OBS: u16 = 2384;
pub const ATTR_TIME_STAMP_ABS: u16 = 2448;
/// Relative times (2026-12-23), numbers and lengths (4 and 8 octets) from the
/// Antidote library's `src/dim/nomenclature.h` and `src/asn1/phd_types.h`
/// (github.com/signove/antidote).
pub const ATTR_TIME_STAMP_REL: u16 = 2449;
pub const ATTR_TIME_STAMP_REL_HI_RES: u16 = 2537;
/// The base-offset time stamp, which that header does not have: the HL7
/// Personal Health Device guide lists MDC_ATTR_TIME_STAMP_BO = 68226 =
/// partition 1, attribute 2690
/// (hl7.org/fhir/uv/phd/en/ValueSet-MDCClockTypes.html).  Not decoded, and no
/// source here gives its length, so any length is taken.
pub const ATTR_TIME_STAMP_BO: u16 = 2690;
pub const ATTR_UNIT_CODE: u16 = 2454;
pub const ATTR_NU_VAL_OBS_BASIC: u16 = 2636;
pub const ATTR_NU_VAL_OBS_SIMP: u16 = 2646;
pub const ATTR_NU_CMPD_VAL_OBS_SIMP: u16 = 2676;
pub const ATTR_NU_CMPD_VAL_OBS_BASIC: u16 = 2677;
pub const ATTR_ID_PHYSIO_LIST: u16 = 2678;

// ── Standard dev-config-ids (11073-104xx) ───────────────────────────────────
pub const CFG_PULSE_OXIMETER: u16 = 400; // 10404
pub const CFG_BLOOD_PRESSURE: u16 = 700; // 10407
pub const CFG_THERMOMETER: u16 = 800; // 10408
pub const CFG_WEIGHING_SCALE: u16 = 1500; // 10415
pub const CFG_GLUCOSE: u16 = 1700; // 10417
/// An agent that reports in the compact form
/// (`ieee11073::NX_CONFIG_COMPACT`).
pub const CFG_NX_COMPACT: u16 = 0x4E58;

/// Most observations kept from ONE event report; the rest are counted in
/// `Report::skipped`.  One APDU is at most 64 KiB, so a peer could otherwise
/// flush every agent's ring with a single report.
pub const MAX_OBS_PER_REPORT: usize = 24;
/// Most components of one compound value (blood pressure has three).
pub const MAX_COMPOUND: usize = 4;
/// `Obs::person` when the report is not a multi-person one.
pub const NO_PERSON: u16 = 0xFFFF;

/// A decoded FLOAT / SFLOAT (11073-20601 Annex F): `mantissa x 10^exp`, or
/// one of the reserved "no number" codes.  Never converted to a binary
/// float: the wire value is decimal and is shown as sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    Num {
        mantissa: i32,
        exp: i8,
    },
    /// Not a number.
    NaN,
    /// Not at this resolution.
    NRes,
    PosInf,
    NegInf,
    /// The reserved code: the agent sent a value that has no meaning.
    Reserved,
}

/// 32-bit FLOAT: signed 8-bit exponent, signed 24-bit mantissa.
pub fn decode_float(raw: u32) -> Value {
    let m = raw & 0x00FF_FFFF;
    match m {
        0x007F_FFFF => Value::NaN,
        0x0080_0000 => Value::NRes,
        0x007F_FFFE => Value::PosInf,
        0x0080_0002 => Value::NegInf,
        0x0080_0001 => Value::Reserved,
        _ => {
            // Sign-extend 24 -> 32 bits.
            let mantissa = ((m << 8) as i32) >> 8;
            Value::Num {
                mantissa,
                exp: (raw >> 24) as u8 as i8,
            }
        }
    }
}

/// 16-bit SFLOAT: signed 4-bit exponent, signed 12-bit mantissa.
pub fn decode_sfloat(raw: u16) -> Value {
    let m = raw & 0x0FFF;
    match m {
        0x07FF => Value::NaN,
        0x0800 => Value::NRes,
        0x07FE => Value::PosInf,
        0x0802 => Value::NegInf,
        0x0801 => Value::Reserved,
        _ => {
            let mantissa = i32::from(((m << 4) as i16) >> 4);
            let exp = (((raw >> 12) as u8) << 4) as i8 >> 4;
            Value::Num { mantissa, exp }
        }
    }
}

/// Write a value in decimal, exactly as the digits were sent (no rounding).
/// Exponents outside -9..=9 are printed as `<mantissa>e<exp>`.
pub fn fmt_value(v: Value, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
    match v {
        Value::NaN => out.write_str("NaN"),
        Value::NRes => out.write_str("NRes"),
        Value::PosInf => out.write_str("+INF"),
        Value::NegInf => out.write_str("-INF"),
        Value::Reserved => out.write_str("reserved"),
        Value::Num { mantissa, exp } => {
            if !(-9..=9).contains(&exp) {
                return write!(out, "{mantissa}e{exp}");
            }
            if exp >= 0 {
                write!(out, "{mantissa}")?;
                for _ in 0..exp {
                    out.write_char('0')?;
                }
                return Ok(());
            }
            let scale = 10u64.pow(u32::from(exp.unsigned_abs()));
            let abs = u64::from(mantissa.unsigned_abs());
            if mantissa < 0 {
                out.write_char('-')?;
            }
            write!(
                out,
                "{}.{:0width$}",
                abs / scale,
                abs % scale,
                width = usize::from(exp.unsigned_abs())
            )
        }
    }
}

/// AbsoluteTime (11073-20601): eight BCD bytes, the AGENT's own clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AbsTime {
    /// Four-digit year (century x 100 + year).
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub hundredths: u8,
}

fn bcd(b: u8) -> Option<u8> {
    let (hi, lo) = (b >> 4, b & 0x0F);
    if hi > 9 || lo > 9 {
        return None;
    }
    Some(hi * 10 + lo)
}

/// Decode an AbsoluteTime.  A non-BCD digit or an impossible field gives
/// `None`: the observation is kept without a time, never with a wrong one.
pub fn decode_abs_time(b: &[u8]) -> Option<AbsTime> {
    if b.len() != 8 {
        return None;
    }
    let t = AbsTime {
        year: u16::from(bcd(b[0])?) * 100 + u16::from(bcd(b[1])?),
        month: bcd(b[2])?,
        day: bcd(b[3])?,
        hour: bcd(b[4])?,
        minute: bcd(b[5])?,
        second: bcd(b[6])?,
        hundredths: bcd(b[7])?,
    };
    if !(1..=12).contains(&t.month)
        || !(1..=31).contains(&t.day)
        || t.hour > 23
        || t.minute > 59
        || t.second > 59
    {
        return None;
    }
    Some(t)
}

/// One decoded observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Obs {
    /// Person id of a multi-person report, else `NO_PERSON`.
    pub person: u16,
    /// Handle of the reporting metric object.
    pub handle: u16,
    /// Nomenclature code of the quantity; 0 = the report did not say and no
    /// standard configuration supplied it.
    pub code: u16,
    /// Nomenclature code of the unit; 0 = unknown, as above.
    pub unit: u16,
    pub value: Value,
    /// The agent's timestamp, if it sent a valid one.
    pub time: Option<AbsTime>,
    /// A time was sent that the device cannot turn into a date (2026-12-23):
    /// an absolute stamp that does not decode, or a relative one.  Whoever
    /// sends the value on must not treat it like a reading that never had a
    /// time.  `time` can still hold an absolute stamp sent beside it.
    pub bad_stamp: bool,
}

const EMPTY_OBS: Obs = Obs {
    person: NO_PERSON,
    handle: 0,
    code: 0,
    unit: 0,
    value: Value::Reserved,
    time: None,
    bad_stamp: false,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Compact,
    Fixed,
    Var,
    MpFixed,
    MpVar,
}

impl Form {
    /// Content-free label for logs.
    pub fn label(self) -> &'static str {
        match self {
            Form::Compact => "scan-report-compact",
            Form::Fixed => "scan-report-fixed",
            Form::Var => "scan-report-var",
            Form::MpFixed => "scan-report-mp-fixed",
            Form::MpVar => "scan-report-mp-var",
        }
    }
}

/// Why a report yielded no observations.  No variant carries peer bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObsError {
    /// Not a scan report this leaf decodes (configuration report, PM-store
    /// events, ...).
    Unsupported,
    /// A fixed-format report under a configuration that is not one of the
    /// standard ones: the layout is unknown without the configuration
    /// report.
    UnknownConfig,
    /// A length field disagrees with the bytes present.
    Malformed,
}

/// The observations of one event report.
#[derive(Clone, Copy, Debug)]
pub struct Report {
    pub form: Form,
    obs: [Obs; MAX_OBS_PER_REPORT],
    n: usize,
    /// Observations not kept: over `MAX_OBS_PER_REPORT`, over `MAX_COMPOUND`,
    /// an object with no numeric value, or (fixed form) a handle the
    /// standard configuration does not define.
    pub skipped: u16,
}

impl Report {
    pub fn obs(&self) -> &[Obs] {
        self.obs.get(..self.n).unwrap_or(&[])
    }
    fn push(&mut self, o: Obs) {
        match self.obs.get_mut(self.n) {
            Some(slot) => {
                *slot = o;
                self.n += 1;
            }
            None => self.skipped = self.skipped.saturating_add(1),
        }
    }
}

/// Bounded big-endian reader over untrusted bytes.
struct Rd<'a> {
    b: &'a [u8],
}

impl<'a> Rd<'a> {
    fn u16(&mut self) -> Option<u16> {
        let (h, t) = self.b.split_first_chunk::<2>()?;
        self.b = t;
        Some(u16::from_be_bytes(*h))
    }
    fn u32(&mut self) -> Option<u32> {
        let (h, t) = self.b.split_first_chunk::<4>()?;
        self.b = t;
        Some(u32::from_be_bytes(*h))
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.b.len() < n {
            return None;
        }
        let (h, t) = self.b.split_at(n);
        self.b = t;
        Some(h)
    }
    fn done(&self) -> bool {
        self.b.is_empty()
    }
}

/// One metric object of a standard configuration.
struct StdObj {
    cfg: u16,
    handle: u16,
    code: u16,
    unit: u16,
    /// The attribute-value-map: what a FIXED report carries, in order.
    map: &'static [(u16, usize)],
    /// Component codes of a compound value.
    parts: &'static [u16],
}

const MAP_BASIC: &[(u16, usize)] = &[(ATTR_NU_VAL_OBS_BASIC, 2)];
const MAP_BASIC_TIME: &[(u16, usize)] = &[(ATTR_NU_VAL_OBS_BASIC, 2), (ATTR_TIME_STAMP_ABS, 8)];
const MAP_SIMP_TIME: &[(u16, usize)] = &[(ATTR_NU_VAL_OBS_SIMP, 4), (ATTR_TIME_STAMP_ABS, 8)];
const MAP_CMPD3_TIME: &[(u16, usize)] =
    &[(ATTR_NU_CMPD_VAL_OBS_BASIC, 10), (ATTR_TIME_STAMP_ABS, 8)];

/// Standard configurations of the five common specializations (codes are
/// 11073-10101 partition 2; units partition 4).
const STD_OBJECTS: &[StdObj] = &[
    // 10404 pulse oximeter: SpO2 (%), pulse rate (bpm).
    StdObj {
        cfg: CFG_PULSE_OXIMETER,
        handle: 1,
        code: 19384,
        unit: 544,
        map: MAP_BASIC,
        parts: &[],
    },
    StdObj {
        cfg: CFG_PULSE_OXIMETER,
        handle: 10,
        code: 18458,
        unit: 2720,
        map: MAP_BASIC,
        parts: &[],
    },
    // 10407 blood pressure: systolic / diastolic / mean (mmHg), pulse (bpm).
    StdObj {
        cfg: CFG_BLOOD_PRESSURE,
        handle: 1,
        code: 18948,
        unit: 3872,
        map: MAP_CMPD3_TIME,
        parts: &[18949, 18950, 18951],
    },
    StdObj {
        cfg: CFG_BLOOD_PRESSURE,
        handle: 2,
        code: 18474,
        unit: 2720,
        map: MAP_BASIC_TIME,
        parts: &[],
    },
    // 10408 thermometer: body temperature (degrees C).
    StdObj {
        cfg: CFG_THERMOMETER,
        handle: 1,
        code: 19292,
        unit: 6048,
        map: MAP_BASIC_TIME,
        parts: &[],
    },
    // 10415 weighing scale: body mass (kg).
    StdObj {
        cfg: CFG_WEIGHING_SCALE,
        handle: 1,
        code: 57664,
        unit: 1731,
        map: MAP_SIMP_TIME,
        parts: &[],
    },
    // 10417 glucose meter: capillary whole blood (mg/dL).
    StdObj {
        cfg: CFG_GLUCOSE,
        handle: 1,
        code: 29112,
        unit: 2130,
        map: MAP_BASIC_TIME,
        parts: &[],
    },
];

// ── Extended configurations (2026-12-13) ────────────────────────────────────

pub const ATTR_VAL_MAP: u16 = 2645;
/// MDC_MOC_VMO_METRIC_NU: the numeric metric object class.
pub const MOC_METRIC_NU: u16 = 6;
/// Extended dev-config-ids (20601: 0x4000..=0x7FFF).  A report that
/// redefines a standard id is never taken.
pub const EXT_CFG_FIRST: u16 = 0x4000;
pub const EXT_CFG_LAST: u16 = 0x7FFF;
/// Numeric objects kept from one configuration report.
pub const EXT_MAX_OBJECTS: usize = 16;
/// Entries of one attribute-value-map.
pub const EXT_MAX_MAP: usize = 4;

/// One numeric object of an extended configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtObj {
    pub handle: u16,
    pub code: u16,
    pub unit: u16,
    /// What a FIXED report carries for this object, in order.
    map: [(u16, u16); EXT_MAX_MAP],
    map_n: u8,
}

/// The layout an agent described in its configuration report.  Held per
/// ASSOCIATION by the listener and gone with it: it is the agent's own,
/// self-asserted description, good only for reading that agent's reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtConfig {
    pub id: u16,
    objs: [ExtObj; EXT_MAX_OBJECTS],
    n: u8,
}

const EMPTY_EXT_OBJ: ExtObj = ExtObj {
    handle: 0,
    code: 0,
    unit: 0,
    map: [(0, 0); EXT_MAX_MAP],
    map_n: 0,
};

impl ExtConfig {
    /// No configuration reported.
    pub const NONE: ExtConfig = ExtConfig {
        id: 0,
        objs: [EMPTY_EXT_OBJ; EXT_MAX_OBJECTS],
        n: 0,
    };

    pub fn objects(&self) -> &[ExtObj] {
        self.objs.get(..usize::from(self.n)).unwrap_or(&[])
    }

    fn obj(&self, cfg: u16, handle: u16) -> Option<&ExtObj> {
        if self.id == 0 || self.id != cfg {
            return None;
        }
        self.objects().iter().find(|o| o.handle == handle)
    }
}

/// The length a value-map entry must name for an attribute this leaf
/// reads in a fixed report; `None` = an attribute it cannot place.
fn fixed_attr_len(id: u16, len: u16) -> bool {
    match id {
        ATTR_NU_VAL_OBS_BASIC => len == 2,
        ATTR_NU_VAL_OBS_SIMP => len == 4,
        ATTR_NU_VAL_OBS => len == 10,
        ATTR_TIME_STAMP_ABS => len == 8,
        ATTR_TIME_STAMP_REL => len == 4,
        ATTR_TIME_STAMP_REL_HI_RES => len == 8,
        ATTR_TIME_STAMP_BO => len > 0,
        // count (2) + length (2) + 1..=MAX_COMPOUND values.
        ATTR_NU_CMPD_VAL_OBS_BASIC => {
            len >= 6 && (len - 4) % 2 == 0 && usize::from(len - 4) / 2 <= MAX_COMPOUND
        }
        ATTR_NU_CMPD_VAL_OBS_SIMP => {
            len >= 8 && (len - 4) % 4 == 0 && usize::from(len - 4) / 4 <= MAX_COMPOUND
        }
        _ => false,
    }
}

/// Read a configuration report (the event-info of MDC_NOTI_CONFIG):
/// `config-report-id (2) | count (2) | length (2) | objects`, each
/// `obj-class (2) | obj-handle (2) | attr count (2) | attr length (2) |
/// attributes (id (2) + length (2) + value)`.
///
/// `Ok` only for a configuration this leaf can then decode WHOLE: an id in
/// the extended range, exact lengths throughout, at least one numeric
/// object, and for every numeric object a type and an attribute-value-map
/// made only of attributes [`Acc::apply`] reads, with the lengths they
/// have.  Anything else is `UnknownConfig` (the listener answers
/// unsupported-config, and the agent may offer another one) - a
/// configuration accepted but half understood would store wrong numbers.
/// Objects of other classes (enumerations, waveforms, scanners) are passed
/// over: their entries in a fixed report are length-framed and skipped.
///
/// Written from the 20601 text; no real agent's extended configuration has
/// been seen - UNVERIFIED on the wire.
pub fn parse_config_report(info: &[u8]) -> Result<ExtConfig, ObsError> {
    let bad = ObsError::Malformed;
    let mut r = Rd { b: info };
    let id = r.u16().ok_or(bad)?;
    let count = r.u16().ok_or(bad)?;
    let len = usize::from(r.u16().ok_or(bad)?);
    let mut list = Rd {
        b: r.take(len).ok_or(bad)?,
    };
    if !r.done() {
        return Err(bad);
    }
    if !(EXT_CFG_FIRST..=EXT_CFG_LAST).contains(&id) {
        return Err(ObsError::UnknownConfig);
    }
    let mut cfg = ExtConfig::NONE;
    cfg.id = id;
    for _ in 0..count {
        let class = list.u16().ok_or(bad)?;
        let handle = list.u16().ok_or(bad)?;
        let acount = list.u16().ok_or(bad)?;
        let alen = usize::from(list.u16().ok_or(bad)?);
        let mut attrs = Rd {
            b: list.take(alen).ok_or(bad)?,
        };
        let mut o = ExtObj {
            handle,
            ..EMPTY_EXT_OBJ
        };
        let mut has_type = false;
        for _ in 0..acount {
            let aid = attrs.u16().ok_or(bad)?;
            let vlen = usize::from(attrs.u16().ok_or(bad)?);
            let mut v = Rd {
                b: attrs.take(vlen).ok_or(bad)?,
            };
            if class != MOC_METRIC_NU {
                continue;
            }
            match aid {
                ATTR_ID_TYPE => {
                    let _partition = v.u16().ok_or(bad)?;
                    o.code = v.u16().ok_or(bad)?;
                    has_type = v.done();
                }
                ATTR_UNIT_CODE => {
                    o.unit = v.u16().ok_or(bad)?;
                }
                ATTR_VAL_MAP => {
                    let n = usize::from(v.u16().ok_or(bad)?);
                    let mlen = usize::from(v.u16().ok_or(bad)?);
                    if mlen != v.b.len() || n.checked_mul(4) != Some(mlen) {
                        return Err(bad);
                    }
                    if n == 0 || n > EXT_MAX_MAP {
                        return Err(ObsError::UnknownConfig);
                    }
                    for slot in o.map.iter_mut().take(n) {
                        let e = (v.u16().ok_or(bad)?, v.u16().ok_or(bad)?);
                        if !fixed_attr_len(e.0, e.1) {
                            return Err(ObsError::UnknownConfig);
                        }
                        *slot = e;
                    }
                    o.map_n = n as u8;
                }
                _ => {}
            }
        }
        if !attrs.done() {
            return Err(bad);
        }
        if class != MOC_METRIC_NU {
            continue;
        }
        if !has_type || o.map_n == 0 || cfg.objects().iter().any(|p| p.handle == handle) {
            return Err(ObsError::UnknownConfig);
        }
        let Some(slot) = cfg.objs.get_mut(usize::from(cfg.n)) else {
            return Err(ObsError::UnknownConfig);
        };
        *slot = o;
        cfg.n += 1;
    }
    if !list.done() {
        return Err(bad);
    }
    if cfg.n == 0 {
        return Err(ObsError::UnknownConfig);
    }
    Ok(cfg)
}

fn std_obj(cfg: u16, handle: u16) -> Option<&'static StdObj> {
    STD_OBJECTS
        .iter()
        .find(|o| o.cfg == cfg && o.handle == handle)
}

/// True when the manager knows the layout of `cfg` without a configuration
/// report: the five standard configurations and the compact one.
pub fn is_known_config(cfg: u16) -> bool {
    cfg == CFG_NX_COMPACT || is_std_config(cfg)
}

/// True when `cfg` is a standard configuration this leaf knows.
pub fn is_std_config(cfg: u16) -> bool {
    STD_OBJECTS.iter().any(|o| o.cfg == cfg)
}

/// What the attributes of one metric object added up to.
struct Acc {
    code: u16,
    unit: u16,
    time: Option<AbsTime>,
    bad_stamp: bool,
    vals: [Value; MAX_COMPOUND],
    nvals: usize,
    /// Component codes sent in the report itself.
    physio: [u16; MAX_COMPOUND],
    nphysio: usize,
    std_parts: &'static [u16],
    compound: bool,
    over: u16,
}

impl Acc {
    fn new(std: Option<&'static StdObj>) -> Self {
        Acc {
            code: std.map_or(0, |o| o.code),
            unit: std.map_or(0, |o| o.unit),
            time: None,
            bad_stamp: false,
            vals: [Value::Reserved; MAX_COMPOUND],
            nvals: 0,
            physio: [0; MAX_COMPOUND],
            nphysio: 0,
            std_parts: std.map_or(&[], |o| o.parts),
            compound: false,
            over: 0,
        }
    }

    fn set_one(&mut self, v: Value) {
        self.vals[0] = v;
        self.nvals = 1;
        self.compound = false;
    }

    /// `count (2) | length (2) | count x width bytes`.
    fn set_compound(&mut self, b: &[u8], width: usize) -> Option<()> {
        let mut r = Rd { b };
        let count = usize::from(r.u16()?);
        let len = usize::from(r.u16()?);
        if len != r.b.len() || count.checked_mul(width)? != len {
            return None;
        }
        self.nvals = 0;
        self.compound = true;
        for _ in 0..count {
            let v = if width == 2 {
                decode_sfloat(r.u16()?)
            } else {
                decode_float(r.u32()?)
            };
            match self.vals.get_mut(self.nvals) {
                Some(slot) => {
                    *slot = v;
                    self.nvals += 1;
                }
                None => self.over = self.over.saturating_add(1),
            }
        }
        Some(())
    }

    /// Apply one attribute.  A KNOWN attribute with a wrong length is an
    /// error; an unknown attribute is skipped (the list is length-framed).
    fn apply(&mut self, id: u16, b: &[u8]) -> Option<()> {
        let mut r = Rd { b };
        match id {
            ATTR_NU_VAL_OBS_BASIC => {
                let v = decode_sfloat(r.u16()?);
                self.set_one(v);
            }
            ATTR_NU_VAL_OBS_SIMP => {
                let v = decode_float(r.u32()?);
                self.set_one(v);
            }
            ATTR_NU_VAL_OBS => {
                // metric-id (2) | state (2) | unit (2) | FLOAT (4)
                self.code = r.u16()?;
                let _state = r.u16()?;
                self.unit = r.u16()?;
                let v = decode_float(r.u32()?);
                self.set_one(v);
            }
            ATTR_NU_CMPD_VAL_OBS_BASIC => return self.set_compound(b, 2),
            ATTR_NU_CMPD_VAL_OBS_SIMP => return self.set_compound(b, 4),
            ATTR_TIME_STAMP_ABS => {
                // Wrong length is an error; bad digits only lose the time.
                self.time = decode_abs_time(r.take(8)?);
                // Never cleared: attribute order must not decide.
                self.bad_stamp |= self.time.is_none();
            }
            ATTR_TIME_STAMP_REL => {
                r.take(4)?;
                self.bad_stamp = true;
            }
            ATTR_TIME_STAMP_REL_HI_RES => {
                r.take(8)?;
                self.bad_stamp = true;
            }
            ATTR_UNIT_CODE => self.unit = r.u16()?,
            ATTR_ID_TYPE => {
                let _partition = r.u16()?;
                self.code = r.u16()?;
            }
            ATTR_TIME_STAMP_BO => {
                // The whole attribute, whatever it holds.
                self.bad_stamp = true;
                return Some(());
            }
            ATTR_ID_PHYSIO_LIST => {
                let count = usize::from(r.u16()?);
                let len = usize::from(r.u16()?);
                if len != r.b.len() || count.checked_mul(2)? != len {
                    return None;
                }
                self.nphysio = 0;
                for _ in 0..count {
                    let c = r.u16()?;
                    if let Some(slot) = self.physio.get_mut(self.nphysio) {
                        *slot = c;
                        self.nphysio += 1;
                    }
                }
            }
            _ => return Some(()),
        }
        if r.done() {
            Some(())
        } else {
            None
        }
    }

    fn emit(&self, person: u16, handle: u16, rep: &mut Report) {
        rep.skipped = rep.skipped.saturating_add(self.over);
        if self.nvals == 0 {
            // Attributes only (a unit or a time on its own): not a value.
            rep.skipped = rep.skipped.saturating_add(1);
            return;
        }
        for (i, v) in self.vals.iter().take(self.nvals).enumerate() {
            let code = if self.compound {
                if i < self.nphysio {
                    self.physio.get(i).copied().unwrap_or(0)
                } else {
                    self.std_parts.get(i).copied().unwrap_or(0)
                }
            } else {
                self.code
            };
            rep.push(Obs {
                person,
                handle,
                code,
                unit: self.unit,
                value: *v,
                time: self.time,
                bad_stamp: self.bad_stamp,
            });
        }
    }
}

/// `count (2) | length (2) | entries`: the entries of one observation scan
/// list; `length` must cover exactly the rest of `r`'s enclosing frame as
/// given by the caller.
fn scan_list(
    r: &mut Rd<'_>,
    fixed: bool,
    cfg: u16,
    ext: &ExtConfig,
    person: u16,
    rep: &mut Report,
) -> Result<(), ObsError> {
    let count = r.u16().ok_or(ObsError::Malformed)?;
    let len = usize::from(r.u16().ok_or(ObsError::Malformed)?);
    let mut list = Rd {
        b: r.take(len).ok_or(ObsError::Malformed)?,
    };
    for _ in 0..count {
        let handle = list.u16().ok_or(ObsError::Malformed)?;
        if fixed {
            // obj-handle (2) | obs-val-data: length (2) + bytes in the
            // order of the object's attribute-value-map.
            let dlen = usize::from(list.u16().ok_or(ObsError::Malformed)?);
            let mut data = Rd {
                b: list.take(dlen).ok_or(ObsError::Malformed)?,
            };
            let mut acc;
            if let Some(std) = std_obj(cfg, handle) {
                acc = Acc::new(Some(std));
                for (id, alen) in std.map {
                    let bytes = data.take(*alen).ok_or(ObsError::Malformed)?;
                    acc.apply(*id, bytes).ok_or(ObsError::Malformed)?;
                }
            } else if let Some(o) = ext.obj(cfg, handle) {
                acc = Acc::new(None);
                acc.code = o.code;
                acc.unit = o.unit;
                for (id, alen) in o.map.iter().take(usize::from(o.map_n)) {
                    let bytes = data.take(usize::from(*alen)).ok_or(ObsError::Malformed)?;
                    acc.apply(*id, bytes).ok_or(ObsError::Malformed)?;
                }
            } else {
                // An object the configuration did not describe as numeric.
                rep.skipped = rep.skipped.saturating_add(1);
                continue;
            }
            if !data.done() {
                return Err(ObsError::Malformed);
            }
            acc.emit(person, handle, rep);
        } else {
            // obj-handle (2) | AttributeList: count (2) | length (2) |
            // per attribute id (2) + length (2) + value.
            let acount = list.u16().ok_or(ObsError::Malformed)?;
            let alen = usize::from(list.u16().ok_or(ObsError::Malformed)?);
            let mut attrs = Rd {
                b: list.take(alen).ok_or(ObsError::Malformed)?,
            };
            let mut acc = Acc::new(std_obj(cfg, handle));
            if let Some(o) = ext.obj(cfg, handle) {
                acc.code = o.code;
                acc.unit = o.unit;
            }
            for _ in 0..acount {
                let id = attrs.u16().ok_or(ObsError::Malformed)?;
                let vlen = usize::from(attrs.u16().ok_or(ObsError::Malformed)?);
                let bytes = attrs.take(vlen).ok_or(ObsError::Malformed)?;
                acc.apply(id, bytes).ok_or(ObsError::Malformed)?;
            }
            if !attrs.done() {
                return Err(ObsError::Malformed);
            }
            acc.emit(person, handle, rep);
        }
    }
    if list.done() {
        Ok(())
    } else {
        Err(ObsError::Malformed)
    }
}

/// The compact form: `data-req-id (2) | scan-report-no (2) | count (2) |
/// entry-length (2) | entries`, each entry `handle (2) | code (2) | unit (2)
/// | value i16 (2) | precision (2)` (+ ignored bytes when entry-length > 10).
fn compact(info: &[u8], rep: &mut Report) -> Result<(), ObsError> {
    let mut r = Rd { b: info };
    r.take(4).ok_or(ObsError::Malformed)?;
    let count = usize::from(r.u16().ok_or(ObsError::Malformed)?);
    let entry_len = usize::from(r.u16().ok_or(ObsError::Malformed)?);
    if entry_len < 10 || count.checked_mul(entry_len) != Some(r.b.len()) {
        return Err(ObsError::Malformed);
    }
    for _ in 0..count {
        let mut e = Rd {
            b: r.take(entry_len).ok_or(ObsError::Malformed)?,
        };
        let handle = e.u16().ok_or(ObsError::Malformed)?;
        let code = e.u16().ok_or(ObsError::Malformed)?;
        let unit = e.u16().ok_or(ObsError::Malformed)?;
        let raw = e.u16().ok_or(ObsError::Malformed)? as i16;
        let precision = e.u16().ok_or(ObsError::Malformed)?;
        // A precision no decimal instrument has is a value with no meaning.
        let value = if precision <= 9 {
            Value::Num {
                mantissa: i32::from(raw),
                exp: -(precision as i8),
            }
        } else {
            Value::Reserved
        };
        rep.push(Obs {
            person: NO_PERSON,
            handle,
            code,
            unit,
            value,
            time: None,
            bad_stamp: false,
        });
    }
    Ok(())
}

/// Decode the event-info of one event report.  `dev_config_id` is the
/// agent's configuration from its association request (0 = unknown).
/// All-or-nothing: an error returns no observations at all.
pub fn decode_event_info(
    event_type: u16,
    info: &[u8],
    dev_config_id: u16,
) -> Result<Report, ObsError> {
    decode_event_info_ext(event_type, info, dev_config_id, &ExtConfig::NONE)
}

/// [`decode_event_info`] for an association that may have reported an
/// extended configuration (`ext.id == dev_config_id` when it applies).
pub fn decode_event_info_ext(
    event_type: u16,
    info: &[u8],
    dev_config_id: u16,
    ext: &ExtConfig,
) -> Result<Report, ObsError> {
    let (form, fixed, multi) = match event_type {
        NOTI_NX_COMPACT => (Form::Compact, true, false),
        NOTI_SCAN_FIXED => (Form::Fixed, true, false),
        NOTI_SCAN_VAR => (Form::Var, false, false),
        NOTI_SCAN_MP_FIXED => (Form::MpFixed, true, true),
        NOTI_SCAN_MP_VAR => (Form::MpVar, false, true),
        _ => return Err(ObsError::Unsupported),
    };
    let mut rep = Report {
        form,
        obs: [EMPTY_OBS; MAX_OBS_PER_REPORT],
        n: 0,
        skipped: 0,
    };
    if form == Form::Compact {
        compact(info, &mut rep)?;
        return Ok(rep);
    }
    let described = ext.id != 0 && ext.id == dev_config_id;
    if fixed && !is_std_config(dev_config_id) && !described {
        return Err(ObsError::UnknownConfig);
    }
    let mut r = Rd { b: info };
    // data-req-id (2) | scan-report-no (2)
    r.take(4).ok_or(ObsError::Malformed)?;
    if multi {
        // scan-per list: count (2) | length (2) | per person: person-id (2)
        // + an observation scan list.
        let persons = r.u16().ok_or(ObsError::Malformed)?;
        let len = usize::from(r.u16().ok_or(ObsError::Malformed)?);
        let mut pl = Rd {
            b: r.take(len).ok_or(ObsError::Malformed)?,
        };
        for _ in 0..persons {
            let person = pl.u16().ok_or(ObsError::Malformed)?;
            scan_list(&mut pl, fixed, dev_config_id, ext, person, &mut rep)?;
        }
        if !pl.done() {
            return Err(ObsError::Malformed);
        }
    } else {
        scan_list(&mut r, fixed, dev_config_id, ext, NO_PERSON, &mut rep)?;
    }
    if !r.done() {
        return Err(ObsError::Malformed);
    }
    Ok(rep)
}

/// The event-info bytes of a PRST payload that `ieee11073::
/// parse_prst_event_report` accepted: octet-string length (2) + DataApdu
/// header (6) + EventReportArgumentSimple header (10)
/// (`ieee11073::PRST_EVENT_INFO_OFFSET`).
pub fn event_info(prst_payload: &[u8]) -> &[u8] {
    prst_payload.get(18..).unwrap_or(&[])
}

/// What an association request says about the agent
/// (`ieee11073::AarqInfo`).  SELF-ASSERTED: it labels the stored
/// measurements, it is never an access decision (that is the verified mTLS
/// client certificate).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct AgentIdent {
    /// 8-byte system-id (EUI-64).
    pub sys_id: [u8; 8],
    pub dev_config_id: u16,
}

// ── Nomenclature names (console display only) ───────────────────────────────

/// Short name of a quantity code, for the console.
pub fn code_name(code: u16) -> &'static str {
    match code {
        19384 => "SpO2",
        18458 | 18474 => "pulse rate",
        16770 => "heart rate",
        18949 => "systolic",
        18950 => "diastolic",
        18951 => "mean pressure",
        19292 => "body temperature",
        57664 => "body mass",
        57680 => "body mass index",
        29112 => "glucose",
        20490 => "respiration rate",
        19232 => "peak flow",
        0 => "unknown",
        _ => "other",
    }
}

/// Short name of a unit code, for the console.
pub fn unit_name(unit: u16) -> &'static str {
    match unit {
        544 => "%",
        // Beats, and breaths (MDC_DIM_RESP_PER_MIN, read in the Antidote
        // library's nomenclature.h, 2026-12-23).
        2720 | 2784 => "/min",
        3872 => "mmHg",
        3843 => "kPa",
        6048 => "degC",
        4416 => "degF",
        1731 => "kg",
        1760 => "lb",
        1952 => "kg/m2",
        2130 => "mg/dL",
        4722 => "mmol/L",
        3968 => "L/min",
        512 => "",
        0 => "?",
        _ => "(unit)",
    }
}

// ── Bounded store of recent measurements ────────────────────────────────────
//
// RAM only, by decision (2026-12-12): EFS2 has no lock, so a listener that
// runs from every pump origin may not write a file; the default FS key is
// per-boot, so a file would not outlive the boot anyway; and no retention
// policy for PHI at rest has been signed off.  What is kept is bounded three
// ways: agents, records per agent, and age.

/// Agents kept.  A further agent replaces the one heard from longest ago.
pub const MAX_AGENTS: usize = 8;
/// Observations kept per agent; the oldest is overwritten.
pub const RECS_PER_AGENT: usize = 32;
/// Records older than this are erased (24 h of uptime).
pub const RETAIN_MS: u64 = 24 * 60 * 60 * 1000;
/// Bytes of the verified client-certificate identity kept per agent.
pub const PEER_LEN: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rec {
    pub obs: Obs,
    /// Uptime (ms) when the manager received it.
    pub rx_ms: u64,
    /// Names this value for the whole boot (2026-12-23): never used again,
    /// not after its agent is evicted and not after `clear`, so a choice
    /// made from a list cannot come to mean a later reading.
    pub number: u64,
    /// The same for all values of one [`Store::record`] call.
    pub report: u64,
}

const EMPTY_REC: Rec = Rec {
    obs: EMPTY_OBS,
    rx_ms: 0,
    number: 0,
    report: 0,
};

#[derive(Clone, Copy)]
pub struct Agent {
    used: bool,
    /// Verified mTLS identity the measurements arrived under.
    pub peer: [u8; PEER_LEN],
    /// Self-asserted system-id.
    pub sys_id: [u8; 8],
    pub dev_config_id: u16,
    /// Uptime (ms) of the newest record.
    pub last_ms: u64,
    /// Observations received since this agent got its slot (wraps).
    pub total: u32,
    ring: [Rec; RECS_PER_AGENT],
    /// Index the NEXT record is written at.
    head: usize,
    len: usize,
}

const EMPTY_AGENT: Agent = Agent {
    used: false,
    peer: [0; PEER_LEN],
    sys_id: [0; 8],
    dev_config_id: 0,
    last_ms: 0,
    total: 0,
    ring: [EMPTY_REC; RECS_PER_AGENT],
    head: 0,
    len: 0,
};

impl Agent {
    /// Records held, newest first.
    pub fn recent(&self) -> impl Iterator<Item = &Rec> + '_ {
        (0..self.len).filter_map(move |i| {
            let at = (self.head + RECS_PER_AGENT - 1 - i) % RECS_PER_AGENT;
            self.ring.get(at)
        })
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn push(&mut self, rec: Rec) {
        if let Some(slot) = self.ring.get_mut(self.head) {
            *slot = rec;
        }
        self.head = (self.head + 1) % RECS_PER_AGENT;
        self.len = (self.len + 1).min(RECS_PER_AGENT);
        self.total = self.total.wrapping_add(1);
        self.last_ms = rec.rx_ms;
    }

    /// Erase records older than the retention limit.  The ring is in
    /// arrival order, so the expired ones are the oldest `k`.
    fn expire(&mut self, now_ms: u64) {
        while self.len > 0 {
            let oldest = (self.head + RECS_PER_AGENT - self.len) % RECS_PER_AGENT;
            let Some(slot) = self.ring.get_mut(oldest) else {
                break;
            };
            if now_ms.saturating_sub(slot.rx_ms) <= RETAIN_MS {
                break;
            }
            *slot = EMPTY_REC;
            self.len -= 1;
        }
    }
}

pub struct Store {
    agents: [Agent; MAX_AGENTS],
    /// Agents whose records were dropped to make room for another agent.
    pub evicted: u32,
    /// Last [`Rec::number`] and [`Rec::report`] given out.  Outside the
    /// agent slots, so that neither eviction nor `clear` resets them.
    number: u64,
    report: u64,
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

impl Store {
    pub const fn new() -> Self {
        Store {
            agents: [EMPTY_AGENT; MAX_AGENTS],
            evicted: 0,
            number: 0,
            report: 0,
        }
    }

    /// Keep the observations of one report.  The agent is keyed by the
    /// verified peer identity AND the self-asserted system-id, so one
    /// certificate holder cannot write into another certificate's records
    /// by claiming its system-id.
    pub fn record(&mut self, peer: &[u8; PEER_LEN], ident: AgentIdent, obs: &[Obs], now_ms: u64) {
        if obs.is_empty() {
            return;
        }
        self.expire(now_ms);
        let at = match self
            .agents
            .iter()
            .position(|a| a.used && a.peer == *peer && a.sys_id == ident.sys_id)
        {
            Some(i) => i,
            None => {
                let i = match self.agents.iter().position(|a| !a.used) {
                    Some(i) => i,
                    None => {
                        self.evicted = self.evicted.wrapping_add(1);
                        self.agents
                            .iter()
                            .enumerate()
                            .min_by_key(|(_, a)| a.last_ms)
                            .map_or(0, |(i, _)| i)
                    }
                };
                if let Some(a) = self.agents.get_mut(i) {
                    *a = EMPTY_AGENT;
                    a.used = true;
                    a.peer = *peer;
                    a.sys_id = ident.sys_id;
                }
                i
            }
        };
        if let Some(a) = self.agents.get_mut(at) {
            a.dev_config_id = ident.dev_config_id;
            self.report += 1;
            for o in obs {
                self.number += 1;
                a.push(Rec {
                    obs: *o,
                    rx_ms: now_ms,
                    number: self.number,
                    report: self.report,
                });
            }
        }
    }

    /// Erase what is past the retention limit; an agent left with nothing
    /// gives its slot back.
    pub fn expire(&mut self, now_ms: u64) {
        for a in self.agents.iter_mut().filter(|a| a.used) {
            a.expire(now_ms);
            if a.len == 0 {
                *a = EMPTY_AGENT;
            }
        }
    }

    /// Agents with records, in slot order.
    pub fn agents(&self) -> impl Iterator<Item = &Agent> + '_ {
        self.agents.iter().filter(|a| a.used)
    }

    /// Records held over all agents.
    pub fn held(&self) -> usize {
        self.agents().map(Agent::len).sum()
    }

    /// Erase everything (overwrites the values, not just the counts).
    pub fn clear(&mut self) -> usize {
        let n = self.held();
        self.agents = [EMPTY_AGENT; MAX_AGENTS];
        n
    }
}
