//! Sending device measurements to a hospital's EHR (2026-12-23): the entries,
//! the code table and which readings a clinician may be offered.
//!
//! Pure leaf: no clock, file, network or randomness; the caller passes the
//! time in.  `med_remote` stays the read-only side; only its address, trust
//! and text checks are used here.  Permission to read is never permission to
//! send, so the entries are separate types in a separate file.
//!
//! A wrong time, unit or pairing here would be filed for a patient.  Whatever
//! is not certain is therefore left out and counted by reason, never guessed.

use super::ieee11073_obs::{AbsTime, NO_PERSON};
use super::json_lite::{self, Value};
use super::med_remote::{
    hex, host_port, parse_exact_url, parse_hex32, parse_url, printable, show_url, Refused, Trust,
    Url,
};
use crate::kernel::time_civil::{self, Civil};
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

pub const MAX_ENTRIES: usize = 8;
pub const MAX_LABELS: usize = 16;
/// Saved file: at most this long.  Eight entries with every text at its
/// limit and sixteen labels fit (host test).
pub const CONF_MAX: usize = 16 * 1024;
const NAME_MAX: usize = 24;
const TEXT_MAX: usize = 200;
/// Application, facility and authority names.
const HD_MAX: usize = 64;

// ── Entries ─────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bad {
    Name,
    Address(Refused),
    Trust,
    Option,
    Text,
    Authority,
    Lookup,
    Client,
    IdSystem,
    Scope,
    TooMany,
    TooManyLabels,
    Twice,
    Label,
    Offset,
    Conf,
    Codes,
    NotADestination,
    NeedsLookup,
    NeedsReview,
}

impl Bad {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Name => "name: 1-24 letters, digits, - or _",
            Self::Address(r) => r.as_str(),
            Self::Trust => Refused::Trust.as_str(),
            Self::Option => "unknown, repeated, missing or empty option",
            Self::Text => "app, facility and authority: up to 64 characters, none of | ^ ~ \\ &",
            Self::Authority => "authority=<x> is required: who issued the patient IDs",
            Self::Lookup => "lookup= takes the name of a pdq entry",
            Self::Client => Refused::Client.as_str(),
            Self::IdSystem => "idsystem=<uri> is required: the system of the patient IDs",
            Self::Scope => {
                "scope= takes system/Patient (.read, .r, .s, .rs) and system/Observation (.c, .cs, .write) only"
            }
            Self::TooMany => "no room for another entry (8)",
            Self::TooManyLabels => "no room for another device label (16)",
            Self::Twice => "an entry of that name exists",
            Self::Label => {
                "label: 1-24 letters, digits, - or _, one per device and used for one device only"
            }
            Self::Offset => "utc-offset is +hh:mm or -hh:mm, quarter hours, -12:00 to +14:00",
            Self::Conf => "saved settings unreadable",
            Self::Codes => "code table unreadable",
            Self::NotADestination => "that entry only looks patients up; results cannot go there",
            Self::NeedsLookup => {
                "mode=production needs lookup=<name> of an existing pdq entry: the admission list can be out of date"
            }
            Self::NeedsReview => "mode=production needs a clinically reviewed code table",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Test,
    Production,
}

impl Mode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Test => "test",
            Self::Production => "production",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dest {
    Hl7 {
        host: String,
        port: u16,
        app: String,
        facility: String,
        /// Name or OID of the patient IDs' issuer.
        authority: String,
        /// Name of a [`Dest::Pdq`] entry.
        lookup: Option<String>,
        mode: Mode,
    },
    Fhir {
        base: Url,
        client: String,
        /// Space separated, as the token request sends it.
        scope: String,
        idsystem: String,
        authority: Option<String>,
        /// The Admin's own token address; without it the server is asked.
        token: Option<Url>,
        mode: Mode,
    },
    /// Patient query server: looked up, never sent results.
    Pdq {
        host: String,
        port: u16,
        app: String,
        facility: String,
    },
}

impl Dest {
    /// `None` for an entry that receives no results.
    #[must_use]
    pub fn mode(&self) -> Option<Mode> {
        match self {
            Self::Hl7 { mode, .. } | Self::Fhir { mode, .. } => Some(*mode),
            Self::Pdq { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub trust: Trust,
    pub dest: Dest,
}

/// A measuring device: the client certificate it signed in with, and the
/// system-id it claims.  Several devices may share one gateway's certificate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceId {
    pub peer: [u8; 32],
    pub sys_id: [u8; 8],
}

impl DeviceId {
    /// 12 hex digits an Admin can read and type.
    #[must_use]
    pub fn short(&self) -> String {
        let mut b = self.peer.to_vec();
        b.extend_from_slice(&self.sys_id);
        let mut s = hex(&crate::kernel::crypto::sha256(&b));
        s.truncate(12);
        s
    }
}

/// Every scope an entry may hold: find the patient, create the results.
const SCOPES: [&str; 7] = [
    "system/Patient.read",
    "system/Patient.r",
    "system/Patient.s",
    "system/Patient.rs",
    "system/Observation.c",
    "system/Observation.cs",
    "system/Observation.write",
];
const DEFAULT_SCOPE: &str = "system/Patient.rs,system/Observation.c";

/// Entry names and device labels.
#[must_use]
pub fn label_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= NAME_MAX
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A text that becomes one HL7 field component: a delimiter in it would make
/// two of one (2026-12-23).
fn hd(v: &str) -> Result<String, Bad> {
    if printable(v, HD_MAX) && !v.contains(['|', '^', '~', '\\', '&']) {
        Ok(v.into())
    } else {
        Err(Bad::Text)
    }
}

fn scopes(list: &str) -> Result<String, Bad> {
    let mut out: Vec<&str> = Vec::new();
    for s in list.split(',') {
        if !SCOPES.contains(&s) || out.contains(&s) {
            return Err(Bad::Scope);
        }
        out.push(s);
    }
    Ok(out.join(" "))
}

/// The words after `medical send add`; also one saved line.
pub fn parse_entry(words: &[&str]) -> Result<Entry, Bad> {
    let [kind, name, addr, opts @ ..] = words else {
        return Err(Bad::Option);
    };
    let taken: &[&str] = match *kind {
        "hl7" => &["authority", "lookup", "app", "facility", "mode"],
        "fhir" => &["client", "idsystem", "authority", "scope", "token", "mode"],
        "pdq" => &["app", "facility"],
        _ => return Err(Bad::Option),
    };
    if !label_ok(name) {
        return Err(Bad::Name);
    }
    let mut trust = None;
    let mut given: Vec<(&str, &str)> = Vec::new();
    for o in opts {
        let (k, v) = o.split_once('=').ok_or(Bad::Option)?;
        if v.is_empty() {
            return Err(Bad::Option);
        }
        if k == "ca" || k == "leaf" {
            let fp = parse_hex32(v).ok_or(Bad::Trust)?;
            let t = if k == "ca" {
                Trust::Ca(fp)
            } else {
                Trust::Leaf(fp)
            };
            if trust.replace(t).is_some() {
                return Err(Bad::Trust);
            }
            continue;
        }
        if !taken.contains(&k) || given.iter().any(|(g, _)| *g == k) {
            return Err(Bad::Option);
        }
        given.push((k, v));
    }
    let opt = |k: &str| given.iter().find(|(g, _)| *g == k).map(|(_, v)| *v);
    let trust = trust.ok_or(Bad::Trust)?;
    // Production is a word somebody types, never what was left out.
    let mode = match opt("mode") {
        None | Some("test") => Mode::Test,
        Some("production") => Mode::Production,
        Some(_) => return Err(Bad::Option),
    };
    let app = |or: &str| hd(opt("app").unwrap_or(or));
    let facility = || hd(opt("facility").unwrap_or("HOSPITAL"));
    let dest = match *kind {
        "hl7" => {
            let (host, port) = host_port(addr, None).map_err(Bad::Address)?;
            let lookup = opt("lookup");
            if lookup.is_some_and(|l| !label_ok(l)) {
                return Err(Bad::Lookup);
            }
            Dest::Hl7 {
                host,
                port,
                app: app("EHR")?,
                facility: facility()?,
                authority: hd(opt("authority").ok_or(Bad::Authority)?)?,
                lookup: lookup.map(String::from),
                mode,
            }
        }
        "fhir" => {
            let client = opt("client").ok_or(Bad::Client)?;
            // Into a JSON string and a saved line: no quote, no backslash.
            if !printable(client, TEXT_MAX) || client.contains(['"', '\\']) {
                return Err(Bad::Client);
            }
            // `,`, `$` and `|` separate values in a FHIR search: with one in
            // it, `identifier=<idsystem>|<id>` would ask something else.  The
            // `:` catches an authority's name typed for its URI.
            let idsystem = opt("idsystem").ok_or(Bad::IdSystem)?;
            if !printable(idsystem, TEXT_MAX)
                || idsystem.contains(['"', '\\', ',', '$', '|'])
                || !idsystem.contains(':')
            {
                return Err(Bad::IdSystem);
            }
            Dest::Fhir {
                base: parse_url(addr).map_err(Bad::Address)?,
                client: client.into(),
                scope: scopes(opt("scope").unwrap_or(DEFAULT_SCOPE))?,
                idsystem: idsystem.into(),
                authority: opt("authority").map(hd).transpose()?,
                token: opt("token")
                    .map(parse_exact_url)
                    .transpose()
                    .map_err(Bad::Address)?,
                mode,
            }
        }
        _ => {
            let (host, port) = host_port(addr, None).map_err(Bad::Address)?;
            Dest::Pdq {
                host,
                port,
                app: app("PDQ")?,
                facility: facility()?,
            }
        }
    };
    Ok(Entry {
        name: (*name).into(),
        trust,
        dest,
    })
}

/// The words [`parse_entry`] reads back.
#[must_use]
pub fn render_entry(e: &Entry) -> String {
    let trust = match e.trust {
        Trust::Ca(f) => alloc::format!("ca={}", hex(&f)),
        Trust::Leaf(f) => alloc::format!("leaf={}", hex(&f)),
    };
    let name = &e.name;
    let mut o;
    match &e.dest {
        Dest::Hl7 {
            host,
            port,
            app,
            facility,
            authority,
            lookup,
            mode,
        } => {
            o = alloc::format!(
                "hl7 {name} {host}:{port} {trust} authority={authority} app={app} facility={facility} mode={}",
                mode.as_str()
            );
            if let Some(l) = lookup {
                let _ = write!(o, " lookup={l}");
            }
        }
        Dest::Fhir {
            base,
            client,
            scope,
            idsystem,
            authority,
            token,
            mode,
        } => {
            o = alloc::format!(
                "fhir {name} {} {trust} client={client} idsystem={idsystem} scope={} mode={}",
                show_url(base),
                scope.replace(' ', ","),
                mode.as_str()
            );
            if let Some(a) = authority {
                let _ = write!(o, " authority={a}");
            }
            if let Some(t) = token {
                let _ = write!(o, " token={}", show_url(t));
            }
        }
        Dest::Pdq {
            host,
            port,
            app,
            facility,
        } => {
            o = alloc::format!("pdq {name} {host}:{port} {trust} app={app} facility={facility}");
        }
    }
    o
}

/// Whether results may go to `e` at all.  The on/off switch is the caller's.
pub fn may_send(e: &Entry, c: &Conf, reviewed: bool) -> Result<(), Bad> {
    match e.dest.mode() {
        None => return Err(Bad::NotADestination),
        Some(Mode::Test) => return Ok(()),
        Some(Mode::Production) => {}
    }
    // The admission list processes no merges and can be out of date, so HL7
    // production asks the hospital's own patient index (owner, 2026-12-23).
    // A FHIR destination is asked for the patient itself.
    if let Dest::Hl7 { lookup, .. } = &e.dest {
        let found = lookup.as_ref().is_some_and(|l| {
            c.entries
                .iter()
                .any(|x| x.name == *l && matches!(x.dest, Dest::Pdq { .. }))
        });
        if !found {
            return Err(Bad::NeedsLookup);
        }
    }
    if reviewed {
        Ok(())
    } else {
        Err(Bad::NeedsReview)
    }
}

// ── Saved settings ──────────────────────────────────────────────────────────

/// The default is what a device without a file has: off, nothing entered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Conf {
    pub on: bool,
    /// Minutes east of UTC of the measuring devices' clocks.
    pub offset_min: Option<i16>,
    pub entries: Vec<Entry>,
    pub labels: Vec<(DeviceId, String)>,
}

impl Conf {
    /// The mode a message about the entry `name` is shown with.  Test for one
    /// that is gone or receives no results: nothing went to a production entry.
    #[must_use]
    pub fn mode_of(&self, name: &str) -> Mode {
        let entry = self.entries.iter().find(|e| e.name == name);
        entry.and_then(|e| e.dest.mode()).unwrap_or(Mode::Test)
    }

    /// Limits and names used twice.  Call it before saving a change: a file
    /// that breaks one of these does not read back, and unreadable means off.
    pub fn check(&self) -> Result<(), Bad> {
        if self.entries.len() > MAX_ENTRIES {
            return Err(Bad::TooMany);
        }
        if self.labels.len() > MAX_LABELS {
            return Err(Bad::TooManyLabels);
        }
        for (i, e) in self.entries.iter().enumerate() {
            if self.entries.iter().skip(i + 1).any(|o| o.name == e.name) {
                return Err(Bad::Twice);
            }
        }
        for (i, (d, l)) in self.labels.iter().enumerate() {
            // The label is how the clinician picks the device: two devices
            // that read alike would send one patient's values as another's.
            let clash = |(od, ol): &(DeviceId, String)| od == d || ol.eq_ignore_ascii_case(l);
            if !label_ok(l) || self.labels.iter().skip(i + 1).any(clash) {
                return Err(Bad::Label);
            }
        }
        Ok(())
    }
}

/// `+hh:mm` or `-hh:mm` in minutes.
pub fn parse_offset(s: &str) -> Result<i16, Bad> {
    let [sign, h1, h0, b':', m1, m0] = s.as_bytes() else {
        return Err(Bad::Offset);
    };
    let mut n = [0i16; 4];
    for (o, b) in n.iter_mut().zip([h1, h0, m1, m0]) {
        if !b.is_ascii_digit() {
            return Err(Bad::Offset);
        }
        *o = i16::from(b - b'0');
    }
    let [h1, h0, m1, m0] = n;
    let (hours, minutes) = (h1 * 10 + h0, m1 * 10 + m0);
    let total = match sign {
        b'+' => hours * 60 + minutes,
        b'-' => -(hours * 60 + minutes),
        _ => return Err(Bad::Offset),
    };
    if minutes > 59 || minutes % 15 != 0 || !(-12 * 60..=14 * 60).contains(&total) {
        return Err(Bad::Offset);
    }
    Ok(total)
}

/// The text [`parse_offset`] reads back.
#[must_use]
pub fn show_offset(min: i16) -> String {
    let a = min.unsigned_abs();
    let sign = if min < 0 { '-' } else { '+' };
    alloc::format!("{sign}{:02}:{:02}", a / 60, a % 60)
}

#[must_use]
pub fn conf_render(c: &Conf) -> String {
    let mut o = alloc::format!("nxsend 1\non={}\n", u8::from(c.on));
    if let Some(m) = c.offset_min {
        let _ = writeln!(o, "utc-offset={}", show_offset(m));
    }
    for e in &c.entries {
        o.push_str(&render_entry(e));
        o.push('\n');
    }
    for (d, l) in &c.labels {
        let _ = writeln!(o, "device {} {} {l}", hex(&d.peer), hex(&d.sys_id));
    }
    o.push_str("end\n");
    o
}

fn parse_device(peer: &str, sys: &str, label: &str) -> Option<(DeviceId, String)> {
    if sys.len() != 16 {
        return None;
    }
    // `parse_hex32` reads 64 digits: the system-id is padded to that.
    let sys = parse_hex32(&alloc::format!("{sys}{}", "0".repeat(48)))?;
    let id = DeviceId {
        peer: parse_hex32(peer)?,
        sys_id: *sys.first_chunk::<8>()?,
    };
    Some((id, label.into()))
}

/// A file cut short, or one line that does not read, is no file at all.
pub fn conf_parse(t: &str) -> Result<Conf, Bad> {
    let mut lines = t.lines().peekable();
    if lines.next() != Some("nxsend 1") {
        return Err(Bad::Conf);
    }
    let mut c = Conf {
        on: match lines.next() {
            Some("on=1") => true,
            Some("on=0") => false,
            _ => return Err(Bad::Conf),
        },
        ..Conf::default()
    };
    if let Some(o) = lines.peek().and_then(|l| l.strip_prefix("utc-offset=")) {
        c.offset_min = Some(parse_offset(o).map_err(|_| Bad::Conf)?);
        lines.next();
    }
    while let Some(l) = lines.next() {
        if l == "end" {
            if lines.next().is_some() {
                return Err(Bad::Conf);
            }
            c.check().map_err(|_| Bad::Conf)?;
            return Ok(c);
        }
        let words: Vec<&str> = l.split(' ').collect();
        if let ["device", peer, sys, label] = words.as_slice() {
            c.labels
                .push(parse_device(peer, sys, label).ok_or(Bad::Conf)?);
        } else {
            c.entries.push(parse_entry(&words).map_err(|_| Bad::Conf)?);
        }
        if c.entries.len() > MAX_ENTRIES || c.labels.len() > MAX_LABELS {
            return Err(Bad::Conf);
        }
    }
    Err(Bad::Conf)
}

// ── Code table ──────────────────────────────────────────────────────────────

/// The table as shipped.  Its `review` is filled in by the clinical reviewer
/// and by nobody else, no assistant included (2026-12-23).
pub const CODES_JSON: &str = include_str!("../../assets/medical/send_codes.json");

#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    mdc: u16,
    loinc: String,
    also: Vec<String>,
    name: String,
    /// 11073 unit code and its UCUM text.
    units: Vec<(u16, String)>,
}

impl Row {
    fn ucum(&self, unit: u16) -> Option<&str> {
        self.units
            .iter()
            .find(|(u, _)| *u == unit)
            .map(|(_, s)| s.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Codes {
    /// A clinical reviewer signed the table.
    pub reviewed: bool,
    rows: Vec<Row>,
    /// LOINC of a whole blood pressure.
    panel: String,
    /// 11073 codes of systolic, diastolic and mean.
    pressure: [u16; 3],
}

impl Codes {
    fn row(&self, mdc: u16) -> Option<&Row> {
        self.rows.iter().find(|r| r.mdc == mdc)
    }
}

/// The members of an object that has exactly these keys, in this order.  An
/// unknown or repeated key is refused: a second `review` or a misspelt field
/// must not pass unnoticed.
fn members<'a, const N: usize>(v: &'a Value, keys: [&str; N]) -> Option<[&'a Value; N]> {
    let o = v.as_obj()?;
    if o.len() != N {
        return None;
    }
    let mut out = [v; N];
    for (slot, k) in out.iter_mut().zip(keys) {
        *slot = v.get(k)?;
    }
    Some(out)
}

fn code(v: &Value) -> Option<u16> {
    let n = v.as_f32()?;
    // Every u16 is exact as f32.  The cast saturates; the way back finds it.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let c = n as u16;
    (f32::from(c).to_bits() == n.to_bits()).then_some(c)
}

/// `digits-digit`.
fn loinc(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    let (n, check) = s.split_once('-')?;
    let digits =
        |s: &str, max| (1..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    (digits(n, 7) && digits(check, 1)).then(|| s.into())
}

/// A name a person reads.
fn shown(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    let ok = s.len() <= 40 && s.trim() == s && !s.is_empty() && !s.chars().any(char::is_control);
    ok.then(|| s.into())
}

fn row(v: &Value) -> Option<Row> {
    let [mdc, l, also, name, units] = members(v, ["mdc", "loinc", "also", "name", "units"])?;
    let mut out = Row {
        mdc: code(mdc)?,
        loinc: loinc(l)?,
        also: also.as_arr()?.iter().map(loinc).collect::<Option<_>>()?,
        name: shown(name)?,
        units: Vec::new(),
    };
    for (k, u) in units.as_obj()? {
        let n: u16 = k.parse().ok()?;
        let ucum = u.as_str()?;
        if alloc::format!("{n}") != *k
            || out.ucum(n).is_some()
            || !printable(ucum, 16)
            || ucum.contains(['|', '^', '~', '\\', '&', '"'])
        {
            return None;
        }
        out.units.push((n, ucum.into()));
    }
    (!out.units.is_empty()).then_some(out)
}

/// `Some(true)` = signed, `Some(false)` = `null`, `None` = neither.
fn review(v: &Value) -> Option<bool> {
    if *v == Value::Null {
        return Some(false);
    }
    let [name, date] = members(v, ["name", "date"])?;
    shown(name)?;
    let d = date.as_str()?;
    time_civil::parse_iso8601_utc(alloc::format!("{d}T00:00:00Z").as_bytes())?;
    Some(true)
}

fn codes(v: &Value) -> Option<Codes> {
    let [format, rev, list, bp] = members(v, ["format", "review", "rows", "pressure"])?;
    if format.as_str() != Some("nxsendcodes/1") {
        return None;
    }
    let [panel, sys, dia, mean] = members(bp, ["panel", "systolic", "diastolic", "mean"])?;
    let mut out = Codes {
        reviewed: review(rev)?,
        rows: Vec::new(),
        panel: loinc(panel)?,
        pressure: [code(sys)?, code(dia)?, code(mean)?],
    };
    for r in list.as_arr()? {
        let r = row(r)?;
        if out.row(r.mdc).is_some() {
            return None;
        }
        out.rows.push(r);
    }
    let [s, d, m] = out.pressure;
    if s == d || d == m || s == m || out.pressure.iter().any(|c| out.row(*c).is_none()) {
        return None;
    }
    Some(out)
}

pub fn codes_parse(json: &str) -> Result<Codes, Bad> {
    json_lite::parse(json)
        .ok()
        .as_ref()
        .and_then(codes)
        .ok_or(Bad::Codes)
}

// ── Which readings are offered ──────────────────────────────────────────────

/// Received longer ago than this: not offered.
pub const MAX_AGE_S: u64 = 15 * 60;
/// Farthest a device's stamp may be from the time of receipt.
pub const MAX_SKEW_S: u64 = 5 * 60;
/// 2025-01-01T00:00:00Z.  This device's clock before it: not set.
const CLOCK_SET_UNIX: u64 = 1_735_689_600;

/// One kept 11073 record of ONE device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Raw {
    /// Number of this record and of the report it came in.
    pub number: u64,
    pub report: u64,
    pub handle: u16,
    /// `NO_PERSON` unless the device reported for several people.
    pub person: u16,
    pub code: u16,
    pub unit: u16,
    /// `ieee11073_obs::fmt_value`: the digits the device sent, never a float.
    pub value: String,
    pub finite: bool,
    /// The device's own wall clock, no time zone.
    pub time: Option<AbsTime>,
    /// It sent a stamp that did not decode.
    pub bad_stamp: bool,
    pub rx_unix: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub loinc: String,
    pub also: Vec<String>,
    /// 11073-10101 code with its partition (`2 * 65536 + code`), the number
    /// FHIR writes; the same as in `fhir_uscore`.
    pub mdc: u32,
    pub name: String,
    pub value: String,
    pub ucum: String,
}

/// What a clinician picks and what is sent: one value, or one blood pressure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    /// Record number of each part, in the order of `parts`.
    pub numbers: Vec<u64>,
    pub name: String,
    pub panel: Option<String>,
    pub parts: Vec<Part>,
    pub at_unix: u64,
    /// `at_unix` is the device's own time; otherwise it is the time of receipt.
    pub stamped: bool,
}

/// Why a record is not offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    Old,
    /// The stamp is too far from the time of receipt: an old stored reading,
    /// a wrong clock or a wrong `utc-offset`.  Or this device's own clock is
    /// not set.
    Clock,
    BadStamp,
    /// Stamped, and no Admin has set the `utc-offset`.
    NoOffset,
    NotANumber,
    Person,
    NoCode,
    /// A blood pressure value whose partners are missing or cannot be told.
    HalfPressure,
    /// Filed for this patient by this server: it said so, and the device's
    /// own time tells that it is this very reading.
    Used,
    /// It was in a production send, but not all of that is certain.
    Unsure,
    Repeat,
}

/// What is known of a record that was in a production send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Before {
    /// The server this set is for accepted it, for the same patient, at the
    /// first try or at a retry.
    Accepted,
    /// Accepted by another server or for another patient, or it is not known
    /// yet whom the set is for.
    Elsewhere,
    /// No clear answer came.  It stays so when the send was discarded: what
    /// the person found in the EHR is not known here.
    Unsure,
}

impl Left {
    /// The order the reasons are listed in.
    pub const ALL: [Self; 11] = [
        Self::Old,
        Self::Clock,
        Self::BadStamp,
        Self::NoOffset,
        Self::NotANumber,
        Self::Person,
        Self::NoCode,
        Self::HalfPressure,
        Self::Used,
        Self::Unsure,
        Self::Repeat,
    ];
}

/// `36.50`, `-1`, `0.5`: what an HL7 `NM` field and a JSON number both take.
/// `fmt_value` writes a very large or small value as `5e12`, which `NM` does
/// not know.
fn plain_number(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = s.split_once('.').map_or((s, None), |(i, f)| (i, Some(f)));
    let digits = |d: &str| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit());
    digits(int) && (int == "0" || !int.starts_with('0')) && frac.is_none_or(digits)
}

/// Seconds since 1970 of a device's wall clock read as UTC; `None` for a day
/// that does not exist, which `decode_abs_time` lets through.
fn wall_unix(t: AbsTime) -> Option<u64> {
    time_civil::unix_from_civil(&Civil {
        year: u32::from(t.year),
        month: t.month,
        day: t.day,
        hour: t.hour,
        minute: t.minute,
        second: t.second,
    })
}

/// Time of the reading.
fn when(r: &Raw, offset_min: Option<i16>) -> Result<u64, Left> {
    if r.bad_stamp {
        return Err(Left::BadStamp);
    }
    let Some(t) = r.time else {
        return Ok(r.rx_unix);
    };
    let local = wall_unix(t).ok_or(Left::BadStamp)?;
    let offset = offset_min.ok_or(Left::NoOffset)?;
    // Local time is UTC plus the offset.
    let unix = local
        .checked_add_signed(-i64::from(offset) * 60)
        .ok_or(Left::Clock)?;
    if unix.abs_diff(r.rx_unix) > MAX_SKEW_S {
        return Err(Left::Clock);
    }
    Ok(unix)
}

/// A record that passed every rule about itself.
struct Fit<'a> {
    raw: &'a Raw,
    row: &'a Row,
    ucum: &'a str,
    at_unix: u64,
}

impl Fit<'_> {
    fn part(&self) -> Part {
        Part {
            loinc: self.row.loinc.clone(),
            also: self.row.also.clone(),
            mdc: mdc(self.raw.code),
            name: self.row.name.clone(),
            value: self.raw.value.clone(),
            ucum: self.ucum.into(),
        }
    }
}

fn fit<'a>(
    raw: &'a Raw,
    codes: &'a Codes,
    offset_min: Option<i16>,
    now_unix: u64,
) -> Result<Fit<'a>, Left> {
    // A clock nobody set starts near 1970, for receipt and for now alike, so
    // the ages would still look right (2026-12-23).
    if now_unix < CLOCK_SET_UNIX {
        return Err(Left::Clock);
    }
    // Received later than now: the clock was set back, no age can be told.
    let age = now_unix.checked_sub(raw.rx_unix).ok_or(Left::Clock)?;
    if age > MAX_AGE_S {
        return Err(Left::Old);
    }
    if !raw.finite || !plain_number(&raw.value) {
        return Err(Left::NotANumber);
    }
    if raw.person != NO_PERSON {
        return Err(Left::Person);
    }
    let row = codes.row(raw.code).ok_or(Left::NoCode)?;
    let ucum = row.ucum(raw.unit).ok_or(Left::NoCode)?;
    let at_unix = when(raw, offset_min)?;
    Ok(Fit {
        raw,
        row,
        ucum,
        at_unix,
    })
}

/// Same report, object, person and stamp: the values of one measurement.  The
/// stamp counts because one report can carry several stored measurements.
fn together(a: &Raw, b: &Raw) -> bool {
    (a.report, a.handle, a.person, a.time, a.bad_stamp)
        == (b.report, b.handle, b.person, b.time, b.bad_stamp)
}

/// Same object, stamp and value: one reading uploaded twice.  Without a stamp
/// two equal readings cannot be told from one.
fn same_reading(a: &Raw, b: &Raw) -> bool {
    a.time.is_some()
        && (a.time, a.handle, a.code, a.unit, a.value.as_str())
            == (b.time, b.handle, b.code, b.unit, b.value.as_str())
}

/// Whether `all` holds two different values of `code` for the measurement of
/// `one`.  Records that failed a rule count too: of 120/NaN and NaN/80 in one
/// report, 120/80 must not be made.
fn ambiguous(all: &[Raw], one: &Raw, code: u16) -> bool {
    let mut of = all.iter().filter(|r| r.code == code && together(r, one));
    of.next()
        .is_some_and(|first| of.any(|r| !same_reading(first, r)))
}

/// Adds `n` records to the count of `why`.
pub fn add(left: &mut Vec<(Left, usize)>, why: Left, n: usize) {
    if n == 0 {
        return;
    }
    match left.iter_mut().find(|(l, _)| *l == why) {
        Some((_, c)) => *c += n,
        None => left.push((why, n)),
    }
}

/// The number of a code in its partition, as FHIR writes it.
fn mdc(code: u16) -> u32 {
    const MDC_PART_SCADA: u32 = 2;
    (MDC_PART_SCADA << 16) | u32::from(code)
}

/// The code and the time under which a stamped record is remembered once it
/// was sent.  Whether the stamp fits the time of receipt does not matter: a
/// late copy of a sent reading is still a copy.
#[must_use]
pub fn known_by(r: &Raw, offset_min: Option<i16>) -> Option<(u32, u64)> {
    let local = r.time.filter(|_| !r.bad_stamp).and_then(wall_unix)?;
    let at = local.checked_add_signed(-i64::from(offset_min?) * 60)?;
    Some((mdc(r.code), at))
}

/// The records of one device that were in a production send.
struct Sent<'a> {
    accepted: Vec<&'a Raw>,
    elsewhere: Vec<&'a Raw>,
    unsure: Vec<&'a Raw>,
}

impl<'a> Sent<'a> {
    fn of(raw: &'a [Raw], before: &dyn Fn(u64) -> Option<Before>) -> Self {
        let which = |b| raw.iter().filter(move |r| before(r.number) == Some(b));
        Self {
            accepted: which(Before::Accepted).collect(),
            elsewhere: which(Before::Elsewhere).collect(),
            unsure: which(Before::Unsure).collect(),
        }
    }

    fn all(&self) -> impl Iterator<Item = &&'a Raw> {
        let certain = self.accepted.iter().chain(&self.elsewhere);
        certain.chain(&self.unsure)
    }

    /// The record itself was in a send.
    fn holds(&self, r: &Raw) -> bool {
        self.all().any(|s| s.number == r.number)
    }

    /// The record, or the same reading under another number, was in a send
    /// that is not known to have arrived.
    fn may_have(&self, r: &Raw) -> bool {
        let mut all = self.unsure.iter();
        all.any(|s| s.number == r.number || same_reading(r, s))
    }

    /// Every one of `all` was in a send, under whatever number.
    fn repeats(&self, all: &[&Raw]) -> bool {
        all.iter().all(|r| self.all().any(|s| same_reading(r, s)))
    }

    /// What to say of `all`, which were in a send.  "Already sent" lets the
    /// agent go on without a person, so each of them has to be certain; an
    /// unstamped reading never is (`same_reading`).
    fn why(&self, all: &[&Raw]) -> Left {
        let sure = |r: &&Raw| self.accepted.iter().any(|s| same_reading(r, s));
        if all.iter().all(sure) {
            Left::Used
        } else {
            Left::Unsure
        }
    }
}

/// The blood pressure whose first value is `fits[at]`: systolic, diastolic
/// and, when there is one, mean.  `None` when `at` is not the first value of
/// its measurement, or when the measurement is left out; `left` then says why.
fn pressure<'f, 'a>(
    raw: &[Raw],
    fits: &'f [Fit<'a>],
    at: usize,
    codes: &Codes,
    sent: &Sent<'_>,
    left: &mut Vec<(Left, usize)>,
) -> Option<Vec<&'f Fit<'a>>> {
    let one = fits.get(at)?.raw;
    let of = |r: &Raw| codes.pressure.contains(&r.code) && together(r, one);
    if fits.iter().take(at).any(|x| of(x.raw)) {
        return None; // done with its first member
    }
    let group: Vec<&Fit<'_>> = fits.iter().filter(|x| of(x.raw)).collect();
    let first = |code| group.iter().copied().find(|x| x.raw.code == code);
    // Records that failed a rule count here too, as in `ambiguous`: one
    // measurement has one unit, or its values do not belong together.
    let mixed = raw.iter().any(|r| of(r) && r.unit != one.unit)
        || codes.pressure.iter().any(|c| ambiguous(raw, one, *c));
    let [sys, dia, mean] = codes.pressure;
    let (Some(s), Some(d), false) = (first(sys), first(dia), mixed) else {
        add(left, Left::HalfPressure, group.len());
        return None;
    };
    if group.iter().any(|x| sent.holds(x.raw)) {
        let all: Vec<&Raw> = group.iter().map(|x| x.raw).collect();
        add(left, sent.why(&all), group.len());
        return None;
    }
    let mut members = alloc::vec![s, d];
    members.extend(first(mean));
    add(left, Left::Repeat, group.len() - members.len());
    Some(members)
}

/// The readings of one device a clinician may choose from, in the order of
/// `raw`, and how many records were left out for which reason.
///
/// `before` says what is known of a record that was in a production send.
pub fn offered(
    raw: &[Raw],
    codes: &Codes,
    offset_min: Option<i16>,
    now_unix: u64,
    before: &dyn Fn(u64) -> Option<Before>,
) -> (Vec<Reading>, Vec<(Left, usize)>) {
    // A device that uploads a sent reading again gives it a new number.  It
    // must not be filed twice, so every sent record is remembered here, also
    // one too old to be offered itself.
    let sent = Sent::of(raw, before);
    let mut left = Vec::new();
    let mut fits: Vec<Fit<'_>> = Vec::new();
    for r in raw {
        match fit(r, codes, offset_min, now_unix) {
            Ok(f) => fits.push(f),
            // Too old settles a reading, a send without an answer does not:
            // somebody still has to look for it in the EHR.
            Err(Left::Old) if sent.may_have(r) => add(&mut left, Left::Unsure, 1),
            Err(why) => add(&mut left, why, 1),
        }
    }
    let mut kept: Vec<Vec<&Raw>> = Vec::new();
    let mut out = Vec::new();
    let [_, _, mean] = codes.pressure;
    for (i, f) in fits.iter().enumerate() {
        let is_bp = codes.pressure.contains(&f.raw.code);
        let members = if is_bp {
            match pressure(raw, &fits, i, codes, &sent, &mut left) {
                Some(m) => m,
                None => continue,
            }
        } else if sent.holds(f.raw) {
            add(&mut left, sent.why(&[f.raw]), 1);
            continue;
        } else {
            alloc::vec![f]
        };
        // The mean is worked out from the other two; a second upload without
        // it is still the same pressure.
        let own: Vec<&Raw> = members
            .iter()
            .map(|m| m.raw)
            .filter(|r| !is_bp || r.code != mean)
            .collect();
        let all_in = |have: &[&Raw]| own.iter().all(|r| have.iter().any(|h| same_reading(r, h)));
        if sent.repeats(&own) {
            // The mean counts here: one that was not sent is not "sent".
            let all: Vec<&Raw> = members.iter().map(|m| m.raw).collect();
            add(&mut left, sent.why(&all), members.len());
            continue;
        }
        if kept.iter().any(|k| all_in(k)) {
            add(&mut left, Left::Repeat, members.len());
            continue;
        }
        kept.push(own);
        out.push(Reading {
            numbers: members.iter().map(|m| m.raw.number).collect(),
            name: if is_bp {
                "blood pressure".into()
            } else {
                f.row.name.clone()
            },
            panel: is_bp.then(|| codes.panel.clone()),
            parts: members.iter().map(|m| m.part()).collect(),
            at_unix: f.at_unix,
            stamped: f.raw.time.is_some(),
        });
    }
    left.sort_by_key(|(l, _)| Left::ALL.iter().position(|a| a == l));
    (out, left)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::time_civil::parse_iso8601_utc;

    const FP: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    fn add(line: &str) -> Result<Entry, Bad> {
        let line = line.replace("FP", FP);
        let w: Vec<&str> = line.split(' ').collect();
        parse_entry(&w)
    }

    fn dev(n: u8) -> DeviceId {
        DeviceId {
            peer: [n; 32],
            sys_id: [n; 8],
        }
    }

    fn conf() -> Conf {
        Conf {
            on: true,
            offset_min: Some(-210),
            entries: alloc::vec![
                add("hl7 ehr EHR.example:2575 ca=FP authority=HOSP lookup=mpi app=ADT facility=H1 mode=production").unwrap(),
                add("fhir two https://10.0.2.2:9443/r4/ client=c leaf=FP idsystem=urn:oid:1.2 authority=1.2 token=https://login.example/t/").unwrap(),
                add("pdq mpi pdq.example:2576 ca=FP").unwrap(),
            ],
            labels: alloc::vec![(dev(1), "Oximeter-Room-4".into()), (dev(2), "BP_2".into())],
        }
    }

    // ── Entries and the saved file ──────────────────────────────────────────

    #[test]
    fn the_mode_is_that_of_the_entry() {
        let c = conf();
        for e in &c.entries {
            assert_eq!(c.mode_of(&e.name), e.dest.mode().unwrap_or(Mode::Test));
        }
        let modes: Vec<Mode> = c.entries.iter().map(|e| c.mode_of(&e.name)).collect();
        assert!(modes.contains(&Mode::Production), "{modes:?}");
        assert_eq!(c.mode_of("nobody"), Mode::Test);
    }

    #[test]
    fn entries_round_trip() {
        let c = conf();
        let text = conf_render(&c);
        assert_eq!(conf_parse(&text), Ok(c.clone()));
        for cut in 0..text.len() - 1 {
            assert!(conf_parse(&text[..cut]).is_err(), "cut at {cut}");
        }
        assert!(conf_parse(&alloc::format!("{text}on=1\n")).is_err());
        assert!(conf_parse(&text.replace("fhir two", "fhir ehr")).is_err());
        let empty = Conf::default();
        assert!(!empty.on);
        assert_eq!(conf_parse(&conf_render(&empty)), Ok(empty));

        let mut full = Conf::default();
        for i in 0..MAX_ENTRIES {
            full.entries
                .push(add(&alloc::format!("pdq p{i} h:1 ca=FP")).unwrap());
        }
        assert_eq!(full.check(), Ok(()));
        assert!(conf_parse(&conf_render(&full)).is_ok());
        full.entries.push(add("pdq ninth h:1 ca=FP").unwrap());
        assert_eq!(full.check(), Err(Bad::TooMany));
        assert!(conf_parse(&conf_render(&full)).is_err());
    }

    #[test]
    fn the_longest_file_fits() {
        let mut c = Conf::default();
        let long = |n: usize| "a".repeat(n);
        let host = [long(60), long(60)].join(".");
        for i in 0..MAX_ENTRIES {
            let url = alloc::format!("https://{host}:65535/{}", long(199));
            c.entries.push(
                add(&alloc::format!(
                    "fhir {i}{} {url} client={} leaf=FP idsystem=urn:{} authority={} token={url} scope={}",
                    long(23), long(200), long(196), long(64), SCOPES.join(",")
                ))
                .unwrap(),
            );
        }
        for i in 0..MAX_LABELS {
            c.labels
                .push((dev(i as u8), alloc::format!("{i:02}{}", long(22))));
        }
        let text = conf_render(&c);
        assert!(text.len() <= CONF_MAX, "{}", text.len());
        assert_eq!(conf_parse(&text), Ok(c));
    }

    #[test]
    fn labels_name_one_device_each() {
        let mut c = conf();
        c.labels.push((dev(3), "bp_2".into()));
        assert_eq!(c.check(), Err(Bad::Label), "two devices, one name");
        c.labels.pop();
        c.labels.push((dev(2), "other".into()));
        assert_eq!(c.check(), Err(Bad::Label), "one device, two names");
        assert!(conf_parse(&conf_render(&c)).is_err());
        c.labels = (0..17).map(|i| (dev(i), alloc::format!("d{i}"))).collect();
        assert_eq!(c.check(), Err(Bad::TooManyLabels));
        for good in ["a", "A-b_9", "123456789012345678901234"] {
            assert!(label_ok(good), "{good}");
        }
        for bad in ["", "a b", "ä", "a\n", "1234567890123456789012345"] {
            assert!(!label_ok(bad), "{bad}");
        }
    }

    #[test]
    fn device_id_is_twelve_digits_of_certificate_and_system_id() {
        let d = dev(0);
        // sha256 of 40 zero bytes, computed outside this repository.
        assert_eq!(d.short(), ZERO40);
        let other = DeviceId {
            sys_id: [1; 8],
            ..dev(0)
        };
        assert_ne!(d.short(), other.short());
    }
    const ZERO40: &str = "2c34ce1df23b";

    #[test]
    fn new_entry_is_a_test_entry() {
        for line in [
            "hl7 e h:1 ca=FP authority=A",
            "fhir e https://h/f client=c ca=FP idsystem=urn:x",
        ] {
            assert_eq!(add(line).unwrap().dest.mode(), Some(Mode::Test), "{line}");
            let p = add(&alloc::format!("{line} mode=production")).unwrap();
            assert_eq!(p.dest.mode(), Some(Mode::Production));
            for m in ["Production", "prod", "", "live"] {
                assert!(add(&alloc::format!("{line} mode={m}")).is_err(), "{m}");
            }
        }
        assert_eq!(add("pdq e h:1 ca=FP").unwrap().dest.mode(), None);
    }

    #[test]
    fn an_entry_is_refused_for_the_right_reason() {
        use crate::med_remote::Refused;
        for (line, why) in [
            ("hl7 a/b h:1 ca=FP authority=A", Bad::Name),
            ("hl7 e h ca=FP authority=A", Bad::Address(Refused::Port)),
            ("hl7 e h:1 authority=A", Bad::Trust),
            ("hl7 e h:1 ca=FP leaf=FP authority=A", Bad::Trust),
            ("hl7 e h:1 ca=12 authority=A", Bad::Trust),
            ("hl7 e h:1 ca=FP", Bad::Authority),
            ("hl7 e h:1 ca=FP authority=A&B", Bad::Text),
            ("hl7 e h:1 ca=FP authority=A app=x|y", Bad::Text),
            ("hl7 e h:1 ca=FP authority=A lookup=a/b", Bad::Lookup),
            ("hl7 e h:1 ca=FP authority=A client=c", Bad::Option),
            ("hl7 e h:1 ca=FP authority=A authority=B", Bad::Option),
            ("pdq e h:1 ca=FP mode=test", Bad::Option),
            ("pdq e h:1 ca=FP authority=A", Bad::Option),
            ("mllp e h:1 ca=FP", Bad::Option),
            (
                "fhir e http://h client=c ca=FP idsystem=urn:x",
                Bad::Address(Refused::Url),
            ),
            ("fhir e https://h ca=FP idsystem=urn:x", Bad::Client),
            (
                "fhir e https://h client=a\"b ca=FP idsystem=urn:x",
                Bad::Client,
            ),
            ("fhir e https://h client=c ca=FP", Bad::IdSystem),
            (
                "fhir e https://h client=c ca=FP idsystem=HOSP",
                Bad::IdSystem,
            ),
            (
                "fhir e https://h client=c ca=FP idsystem=urn:a|b",
                Bad::IdSystem,
            ),
            (
                "fhir e https://h client=c ca=FP idsystem=urn:a,b",
                Bad::IdSystem,
            ),
            (
                "fhir e https://h client=c ca=FP idsystem=urn:x lookup=p",
                Bad::Option,
            ),
        ] {
            assert_eq!(add(line), Err(why), "{line}");
        }
        assert_eq!(parse_entry(&["hl7", "e"]), Err(Bad::Option));
    }

    #[test]
    fn scope_allows_only_what_sending_needs() {
        let with = |s: &str| {
            add(&alloc::format!(
                "fhir e https://h/f client=c ca=FP idsystem=urn:x scope={s}"
            ))
        };
        for good in [
            "system/Patient.read",
            "system/Patient.r",
            "system/Patient.s",
            "system/Patient.rs",
            "system/Observation.c",
            "system/Observation.cs",
            "system/Observation.write",
            "system/Patient.read,system/Observation.write",
        ] {
            let Dest::Fhir { scope, .. } = with(good).unwrap().dest else {
                panic!()
            };
            assert_eq!(scope, good.replace(',', " "));
        }
        for bad in [
            "system/*.c",
            "system/Observation.cruds",
            "system/Observation.read",
            "system/Patient.write",
            "system/Encounter.read",
            "user/Observation.c",
            "system/Patient.rs,system/*.c",
            "system/Patient.rs,",
            "system/Patient.rs,system/Patient.rs",
        ] {
            assert_eq!(with(bad), Err(Bad::Scope), "{bad}");
        }
        let d = add("fhir e https://h/f client=c ca=FP idsystem=urn:x").unwrap();
        let Dest::Fhir { scope, .. } = d.dest else {
            panic!()
        };
        assert_eq!(scope, "system/Patient.rs system/Observation.c");
    }

    #[test]
    fn production_needs_review_and_lookup() {
        let mut c = conf();
        let hl7 = |o: &str| add(&alloc::format!("hl7 x h:1 ca=FP authority=A{o}")).unwrap();
        let fhir = |o: &str| {
            add(&alloc::format!(
                "fhir y https://h client=c ca=FP idsystem=urn:x{o}"
            ))
            .unwrap()
        };
        let p = " mode=production";
        assert_eq!(may_send(&hl7(p), &c, true), Err(Bad::NeedsLookup));
        // Naming nothing, and naming an entry that is no patient query server.
        for l in ["gone", "ehr", "two"] {
            let e = hl7(&alloc::format!(" lookup={l}{p}"));
            assert_eq!(may_send(&e, &c, true), Err(Bad::NeedsLookup), "{l}");
        }
        let good = hl7(&alloc::format!(" lookup=mpi{p}"));
        assert_eq!(may_send(&good, &c, true), Ok(()));
        assert_eq!(may_send(&good, &c, false), Err(Bad::NeedsReview));
        assert_eq!(may_send(&fhir(p), &c, false), Err(Bad::NeedsReview));
        assert_eq!(may_send(&fhir(p), &c, true), Ok(()));
        for e in [hl7(""), hl7(" lookup=gone"), fhir("")] {
            assert_eq!(may_send(&e, &c, false), Ok(()));
        }
        let pdq = c.entries.pop().unwrap();
        assert_eq!(may_send(&pdq, &c, true), Err(Bad::NotADestination));
        assert_eq!(may_send(&good, &c, true), Err(Bad::NeedsLookup));
    }

    #[test]
    fn offsets_are_quarter_hours_within_the_earth() {
        for (s, m) in [
            ("+01:00", 60),
            ("-12:00", -720),
            ("+14:00", 840),
            ("-03:30", -210),
            ("+05:45", 345),
            ("+00:00", 0),
        ] {
            assert_eq!(parse_offset(s), Ok(m), "{s}");
        }
        for s in [
            "", "1", "01:00", "+1:00", "+01:10", "+01:60", "+14:15", "-12:15", "+99:00", "+01:00 ",
            "+0a:00", "Z", "+0100",
        ] {
            assert_eq!(parse_offset(s), Err(Bad::Offset), "{s}");
        }
    }

    // ── Code table ──────────────────────────────────────────────────────────

    /// The check digit every LOINC number ends in (mod 10).
    fn loinc_digit_ok(s: &str) -> bool {
        let (body, check) = s.split_once('-').unwrap();
        let sum: u32 = body
            .bytes()
            .rev()
            .enumerate()
            .map(|(i, b)| {
                let d = u32::from(b - b'0') * if i % 2 == 0 { 2 } else { 1 };
                d / 10 + d % 10
            })
            .sum();
        check == alloc::format!("{}", (10 - sum % 10) % 10)
    }

    #[test]
    fn shipped_table_is_not_reviewed_and_parses() {
        let c = codes_parse(CODES_JSON).unwrap();
        // Only the clinical reviewer changes this, never this test's author.
        assert!(!c.reviewed);
        for left_out in [29112, 57680, 19232] {
            assert!(c.row(left_out).is_none(), "{left_out}");
        }
        for (mdc, loinc, units) in [
            (19384, "59408-5", &[(544, "%")][..]),
            (18458, "8867-4", &[(2720, "/min")]),
            (18474, "8867-4", &[(2720, "/min")]),
            (16770, "8867-4", &[(2720, "/min")]),
            (18949, "8480-6", &[(3872, "mm[Hg]"), (3843, "kPa")]),
            (18950, "8462-4", &[(3872, "mm[Hg]"), (3843, "kPa")]),
            (18951, "8478-0", &[(3872, "mm[Hg]"), (3843, "kPa")]),
            (19292, "8310-5", &[(6048, "Cel"), (4416, "[degF]")]),
            (57664, "29463-7", &[(1731, "kg"), (1760, "[lb_av]")]),
            (20490, "9279-1", &[(2720, "/min"), (2784, "/min")]),
        ] {
            let r = c.row(mdc).unwrap();
            assert_eq!(r.loinc, loinc);
            assert_eq!(r.units.len(), units.len(), "{mdc}");
            for (u, ucum) in units {
                assert_eq!(r.ucum(*u), Some(*ucum), "{mdc} {u}");
            }
            assert!(loinc_digit_ok(&r.loinc));
            assert!(r.also.iter().all(|l| loinc_digit_ok(l)));
        }
        assert_eq!(c.rows.len(), 10);
        assert_eq!(c.row(19384).unwrap().also, ["2708-6"]);
        assert_eq!(c.panel, "85354-9");
        assert!(loinc_digit_ok(&c.panel));
    }

    #[test]
    fn a_review_has_a_name_and_a_date() {
        let with = |r: &str| {
            codes_parse(&CODES_JSON.replace("\"review\": null", &alloc::format!("\"review\": {r}")))
                .map(|c| c.reviewed)
        };
        assert_eq!(with(r#"{"name":"Dr. A","date":"2027-01-31"}"#), Ok(true));
        for bad in [
            "true",
            "{}",
            "\"yes\"",
            r#"{"name":"Dr. A"}"#,
            r#"{"name":" ","date":"2027-01-31"}"#,
            r#"{"name":"Dr. A","date":"2027-02-30"}"#,
            r#"{"name":"Dr. A","date":"31.01.2027"}"#,
            r#"{"name":"Dr. A","date":"2027-01-31","by":"x"}"#,
        ] {
            assert_eq!(with(bad), Err(Bad::Codes), "{bad}");
        }
        // Said twice, or not said at all: not a table.
        let twice = r#"{"name":"A","date":"2027-01-31"}, "review": null"#;
        assert_eq!(with(twice), Err(Bad::Codes));
        let gone = CODES_JSON.replace("\"review\": null,", "");
        assert_eq!(codes_parse(&gone).map(|c| c.reviewed), Err(Bad::Codes));
    }

    #[test]
    fn a_damaged_table_is_none() {
        for (from, to) in [
            ("nxsendcodes/1", "nxsendcodes/2"),
            ("\"mdc\": 18474", "\"mdc\": 18458"),
            ("\"mdc\": 18474", "\"mdc\": 70000"),
            ("\"mdc\": 18474", "\"mdc\": 18474.5"),
            ("59408-5", "59408"),
            ("59408-5", "59408-55"),
            ("\"544\"", "\"0544\""),
            ("\"544\"", "\"x\""),
            ("\"%\"", "\"\""),
            ("\"%\"", "\"a^b\""),
            ("{\"544\": \"%\"}", "{}"),
            ("\"SpO2\"", "\"Sp\\nO2\""),
            ("\"systolic\": 18949", "\"systolic\": 1"),
            ("\"mean\": 18951", "\"mean\": 18950"),
            ("\"panel\"", "\"pannel\""),
        ] {
            let t = CODES_JSON.replacen(from, to, 1);
            assert_ne!(t, CODES_JSON, "{from}");
            assert!(codes_parse(&t).is_err(), "{from} -> {to}");
        }
    }

    // ── Which readings are offered ──────────────────────────────────────────

    fn at(iso: &str) -> u64 {
        parse_iso8601_utc(iso.as_bytes()).unwrap()
    }

    /// Wall time of a device clock that shows `unix` in UTC.
    fn stamp(unix: u64) -> AbsTime {
        let c = time_civil::civil_from_unix(unix);
        AbsTime {
            year: c.year as u16,
            month: c.month,
            day: c.day,
            hour: c.hour,
            minute: c.minute,
            second: c.second,
            hundredths: 0,
        }
    }

    const NOW: u64 = 1_798_022_400;

    /// SpO2 97 %, unstamped, received this second.
    fn spo2(number: u64) -> Raw {
        Raw {
            number,
            report: number,
            handle: 1,
            person: NO_PERSON,
            code: 19384,
            unit: 544,
            value: "97".into(),
            finite: true,
            time: None,
            bad_stamp: false,
            rx_unix: NOW,
        }
    }

    fn run(raw: &[Raw], offset: Option<i16>) -> (Vec<u64>, Vec<(Left, usize)>) {
        run_used(raw, offset, &|_| false)
    }

    fn run_used(
        raw: &[Raw],
        offset: Option<i16>,
        used: &dyn Fn(u64) -> bool,
    ) -> (Vec<u64>, Vec<(Left, usize)>) {
        run_before(raw, offset, &|n| used(n).then_some(Before::Accepted))
    }

    fn run_before(
        raw: &[Raw],
        offset: Option<i16>,
        used: &dyn Fn(u64) -> Option<Before>,
    ) -> (Vec<u64>, Vec<(Left, usize)>) {
        let codes = codes_parse(CODES_JSON).unwrap();
        let (r, left) = offered(raw, &codes, offset, NOW, used);
        (r.into_iter().flat_map(|r| r.numbers).collect(), left)
    }

    #[test]
    fn offered_rules() {
        let cases: [(&str, Left, Raw, Raw); 16] = [
            (
                "age",
                Left::Old,
                Raw {
                    rx_unix: NOW - 901,
                    ..spo2(1)
                },
                Raw {
                    rx_unix: NOW - 900,
                    ..spo2(2)
                },
            ),
            (
                "slow device clock",
                Left::Clock,
                Raw {
                    time: Some(stamp(NOW - 301)),
                    ..spo2(1)
                },
                Raw {
                    time: Some(stamp(NOW - 300)),
                    ..spo2(2)
                },
            ),
            (
                "fast device clock",
                Left::Clock,
                Raw {
                    time: Some(stamp(NOW + 301)),
                    ..spo2(1)
                },
                Raw {
                    time: Some(stamp(NOW + 300)),
                    ..spo2(2)
                },
            ),
            (
                "stamp against receipt, not against now",
                Left::Clock,
                Raw {
                    time: Some(stamp(NOW)),
                    rx_unix: NOW - 301,
                    ..spo2(1)
                },
                Raw {
                    time: Some(stamp(NOW - 1100)),
                    rx_unix: NOW - 800,
                    ..spo2(2)
                },
            ),
            (
                "received later than now",
                Left::Clock,
                Raw {
                    rx_unix: NOW + 1,
                    ..spo2(1)
                },
                spo2(2),
            ),
            (
                "undecodable stamp",
                Left::BadStamp,
                Raw {
                    bad_stamp: true,
                    ..spo2(1)
                },
                spo2(2),
            ),
            (
                "a date that does not exist",
                Left::BadStamp,
                Raw {
                    time: Some(AbsTime {
                        month: 2,
                        day: 30,
                        ..stamp(NOW)
                    }),
                    ..spo2(1)
                },
                Raw {
                    time: Some(stamp(NOW)),
                    ..spo2(2)
                },
            ),
            (
                "not finite",
                Left::NotANumber,
                Raw {
                    value: "NaN".into(),
                    finite: false,
                    ..spo2(1)
                },
                spo2(2),
            ),
            (
                "no plain number",
                Left::NotANumber,
                Raw {
                    value: "5e12".into(),
                    ..spo2(1)
                },
                Raw {
                    value: "97.0".into(),
                    ..spo2(2)
                },
            ),
            (
                "person 1",
                Left::Person,
                Raw {
                    person: 1,
                    ..spo2(1)
                },
                spo2(2),
            ),
            (
                "person 0",
                Left::Person,
                Raw {
                    person: 0,
                    ..spo2(1)
                },
                spo2(2),
            ),
            (
                "glucose",
                Left::NoCode,
                Raw {
                    code: 29112,
                    unit: 2130,
                    ..spo2(1)
                },
                spo2(2),
            ),
            (
                "wrong unit",
                Left::NoCode,
                Raw {
                    unit: 2720,
                    ..spo2(1)
                },
                spo2(2),
            ),
            (
                "systolic alone",
                Left::HalfPressure,
                Raw {
                    code: 18949,
                    unit: 3872,
                    ..spo2(1)
                },
                spo2(2),
            ),
            (
                "mean alone",
                Left::HalfPressure,
                Raw {
                    code: 18951,
                    unit: 3872,
                    ..spo2(1)
                },
                spo2(2),
            ),
            (
                "same stamp, same value",
                Left::Repeat,
                Raw {
                    time: Some(stamp(NOW)),
                    ..spo2(1)
                },
                Raw {
                    time: Some(stamp(NOW)),
                    ..spo2(2)
                },
            ),
        ];
        for (what, left, bad, good) in cases {
            // The neighbour stands first: of two equal readings it is the one kept.
            let got = run(&[good, bad], Some(0));
            assert_eq!(got, (alloc::vec![2], alloc::vec![(left, 1)]), "{what}");
        }
        // No offset: a stamped reading waits for one, an unstamped one does not.
        let stamped = Raw {
            time: Some(stamp(NOW)),
            ..spo2(1)
        };
        assert_eq!(
            run(&[stamped, spo2(2)], None),
            (alloc::vec![2], alloc::vec![(Left::NoOffset, 1)])
        );
        assert_eq!(
            run_used(&[spo2(1), spo2(2)], None, &|n| n == 1),
            (alloc::vec![2], alloc::vec![(Left::Unsure, 1)])
        );
        // Counts add up, in one fixed order.
        let old = |n| Raw {
            rx_unix: 5,
            ..spo2(n)
        };
        let nan = Raw {
            finite: false,
            ..spo2(9)
        };
        assert_eq!(
            run(&[nan, old(1), old(2)], None).1,
            [(Left::Old, 2), (Left::NotANumber, 1)]
        );
        assert_eq!(run(&[], None), (Vec::new(), Vec::new()));
    }

    #[test]
    fn without_a_plausible_clock_nothing_is_offered() {
        let codes = codes_parse(CODES_JSON).unwrap();
        let first = at("2025-01-01T00:00:00Z");
        let one = |now: u64| {
            let raw = [Raw {
                rx_unix: now,
                ..spo2(1)
            }];
            let (r, left) = offered(&raw, &codes, None, now, &|_| None);
            (r.len(), left)
        };
        for unset in [0, 60, first - 1] {
            assert_eq!(one(unset), (0, alloc::vec![(Left::Clock, 1)]), "{unset}");
        }
        assert_eq!(one(first), (1, Vec::new()));
        // Every record, whatever else is wrong with it.
        let nan = Raw {
            finite: false,
            ..spo2(2)
        };
        let (r, left) = offered(&[spo2(1), nan], &codes, None, 0, &|_| None);
        assert!(r.is_empty());
        assert_eq!(left, [(Left::Clock, 2)]);
    }

    #[test]
    fn only_plain_decimals_are_offered_and_never_rewritten() {
        let codes = codes_parse(CODES_JSON).unwrap();
        let one = |v: &str| {
            let raw = [Raw {
                value: v.into(),
                ..spo2(1)
            }];
            let (r, left) = offered(&raw, &codes, None, NOW, &|_| None);
            (r.first().map(|r| r.parts[0].value.clone()), left)
        };
        for good in ["0", "97", "97.0", "36.50", "0.5", "-1", "-0.25", "100"] {
            assert_eq!(one(good), (Some(good.into()), Vec::new()), "{good}");
        }
        for bad in [
            "", "-", "+1", "--1", "1.", ".5", "-.5", "1.2.3", "007", "00", "-01.5", "5e12", "1E3",
            "1e-3", "NaN", "+INF", "-INF", "1,5", " 1", "1 ", "0x10", "\u{0661}",
        ] {
            assert_eq!(
                one(bad),
                (None, alloc::vec![(Left::NotANumber, 1)]),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_pressure_in_two_units_is_not_offered() {
        // kPa (3843) among mmHg, then a unit the table does not have.
        for part in 0..3 {
            let mut raw = cuff(1, 7, ["120", "80", "93"]);
            raw[part].unit = 3843;
            assert_eq!(
                run(&raw, None),
                (Vec::new(), alloc::vec![(Left::HalfPressure, 3)]),
                "{part}"
            );
        }
        let mut raw = cuff(1, 7, ["120", "80", "93"]);
        raw[2].unit = 512;
        assert_eq!(
            run(&raw, None),
            (
                Vec::new(),
                alloc::vec![(Left::NoCode, 1), (Left::HalfPressure, 2)]
            )
        );
        // One unit throughout, whichever it is.
        let mut raw = cuff(1, 7, ["16.0", "10.7", "12.4"]);
        for r in &mut raw {
            r.unit = 3843;
        }
        assert_eq!(run(&raw, None), (alloc::vec![1, 2, 3], Vec::new()));
    }

    #[test]
    fn breaths_per_minute_has_a_unit_code_of_its_own() {
        use crate::ieee11073_obs::unit_name;
        let codes = codes_parse(CODES_JSON).unwrap();
        for unit in [2720, 2784] {
            assert_eq!(unit_name(unit), "/min");
            let raw = [Raw {
                code: 20490,
                unit,
                value: "16".into(),
                ..spo2(1)
            }];
            let (r, _) = offered(&raw, &codes, None, NOW, &|_| None);
            assert_eq!(r.first().map(|r| r.parts[0].ucum.as_str()), Some("/min"));
        }
        // It counts breaths, not heart beats.
        for code in [18458, 18474, 16770] {
            assert_eq!(codes.row(code).unwrap().ucum(2784), None);
        }
    }

    #[test]
    fn a_reading_carries_what_the_device_reported() {
        let codes = codes_parse(CODES_JSON).unwrap();
        let raw = Raw {
            code: 19292,
            unit: 6048,
            value: "36.50".into(),
            rx_unix: NOW - 7,
            ..spo2(4)
        };
        let (r, left) = offered(&[raw, spo2(5)], &codes, None, NOW, &|_| None);
        assert!(left.is_empty());
        assert_eq!(
            r[0],
            Reading {
                numbers: alloc::vec![4],
                name: "body temperature".into(),
                panel: None,
                parts: alloc::vec![Part {
                    loinc: "8310-5".into(),
                    also: Vec::new(),
                    // 2 * 65536 + 19292, as in the served FHIR resources.
                    mdc: 150_364,
                    name: "body temperature".into(),
                    value: "36.50".into(),
                    ucum: "Cel".into(),
                }],
                at_unix: NOW - 7,
                stamped: false,
            }
        );
        assert_eq!(r[1].parts[0].also, ["2708-6"]);
    }

    #[test]
    fn offset_crosses_midnight() {
        let codes = codes_parse(CODES_JSON).unwrap();
        let rx = at("2026-12-23T23:01:30Z");
        let one = |local: &str, offset: i16, rx: u64| {
            let raw = Raw {
                time: Some(stamp(at(local))),
                rx_unix: rx,
                ..spo2(1)
            };
            let (r, left) = offered(&[raw], &codes, Some(offset), rx, &|_| None);
            (r.first().map(|r| (r.at_unix, r.stamped)), left)
        };
        assert_eq!(
            one("2026-12-24T00:01:00Z", 60, rx),
            (Some((at("2026-12-23T23:01:00Z"), true)), Vec::new())
        );
        // West of Greenwich, over a year's end.
        let rx = at("2027-01-01T03:29:00Z");
        assert_eq!(
            one("2026-12-31T23:59:00Z", -210, rx).0,
            Some((at("2027-01-01T03:29:00Z"), true))
        );
        // The offset of the other half of the year withholds, never mistimes.
        assert_eq!(
            one("2026-12-31T23:59:00Z", -150, rx),
            (None, alloc::vec![(Left::Clock, 1)])
        );
    }

    /// Systolic, diastolic and mean of one report.
    fn cuff(first: u64, report: u64, v: [&str; 3]) -> Vec<Raw> {
        [18949, 18950, 18951]
            .into_iter()
            .zip(v)
            .zip(first..)
            .map(|((code, v), number)| Raw {
                report,
                code,
                unit: 3872,
                value: v.into(),
                ..spo2(number)
            })
            .collect()
    }

    fn stamped(mut raw: Vec<Raw>, unix: u64) -> Vec<Raw> {
        for r in &mut raw {
            r.time = Some(stamp(unix));
        }
        raw
    }

    #[test]
    fn pressure_is_one_reading() {
        let codes = codes_parse(CODES_JSON).unwrap();
        let mut raw = cuff(1, 7, ["120", "80", "93"]);
        // The store lists newest first; the parts still come out in order.
        raw.reverse();
        let (r, left) = offered(&raw, &codes, None, NOW, &|_| None);
        assert!(left.is_empty());
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].panel.as_deref(), Some("85354-9"));
        assert_eq!(r[0].numbers, [1, 2, 3]);
        let parts: Vec<_> = r[0]
            .parts
            .iter()
            .map(|p| (p.loinc.as_str(), p.value.as_str(), p.ucum.as_str()))
            .collect();
        assert_eq!(
            parts,
            [
                ("8480-6", "120", "mm[Hg]"),
                ("8462-4", "80", "mm[Hg]"),
                ("8478-0", "93", "mm[Hg]")
            ]
        );
        // Two reports, or two objects, are not one measurement.
        for split in [0, 1] {
            let mut raw = cuff(1, 7, ["120", "80", "93"]);
            if split == 0 {
                raw[1].report = 8;
            } else {
                raw[1].handle = 2;
            }
            assert_eq!(
                run(&raw, None),
                (Vec::new(), alloc::vec![(Left::HalfPressure, 3)])
            );
        }
        // A cuff that gives no mean still gives a pressure.
        let mut raw = cuff(1, 7, ["120", "80", "NaN"]);
        raw[2].finite = false;
        assert_eq!(
            run(&raw, None),
            (alloc::vec![1, 2], alloc::vec![(Left::NotANumber, 1)])
        );
        // Without its systolic value the rest is half a pressure.
        let mut raw = cuff(1, 7, ["NaN", "80", "93"]);
        raw[0].finite = false;
        assert_eq!(
            run(&raw, None).1,
            [(Left::NotANumber, 1), (Left::HalfPressure, 2)]
        );
        // Already sent: the whole pressure, not the part that was looked up.
        assert_eq!(
            run_used(&cuff(1, 7, ["120", "80", "93"]), None, &|n| n == 2),
            (Vec::new(), alloc::vec![(Left::Unsure, 3)])
        );
    }

    /// One report may hold several measurements of one object.
    #[test]
    fn two_measurements_of_one_report_are_never_mixed() {
        let a = |v| cuff(1, 7, v);
        let b = |v| cuff(4, 7, v);
        // Their stamps tell them apart.
        let raw = [
            stamped(a(["120", "80", "93"]), NOW),
            stamped(b(["150", "95", "113"]), NOW - 60),
        ]
        .concat();
        let codes = codes_parse(CODES_JSON).unwrap();
        let (r, left) = offered(&raw, &codes, Some(0), NOW, &|_| None);
        assert!(left.is_empty());
        let numbers: Vec<_> = r.iter().map(|r| r.numbers.clone()).collect();
        assert_eq!(numbers, [[1, 2, 3], [4, 5, 6]]);
        // Nothing does here.
        let raw = [a(["120", "80", "93"]), b(["150", "95", "113"])].concat();
        assert_eq!(
            run(&raw, None),
            (Vec::new(), alloc::vec![(Left::HalfPressure, 6)])
        );
        // 120/NaN and NaN/80 must not become 120/80.
        let mut raw = [a(["120", "NaN", "93"]), b(["NaN", "80", "93"])].concat();
        raw[1].finite = false;
        raw[3].finite = false;
        assert_eq!(
            run(&raw, None),
            (
                Vec::new(),
                alloc::vec![(Left::NotANumber, 2), (Left::HalfPressure, 4)]
            )
        );
    }

    #[test]
    fn repeats_count_once_only_when_stamped() {
        let two = [spo2(1), spo2(2)];
        assert_eq!(run(&two, Some(0)), (alloc::vec![1, 2], Vec::new()));
        let two = stamped(two.to_vec(), NOW);
        assert_eq!(
            run(&two, Some(0)),
            (alloc::vec![1], alloc::vec![(Left::Repeat, 1)])
        );
        // Another value, object or stamp is another reading.
        for i in 0..3 {
            let mut other = two.clone();
            match i {
                0 => other[1].value = "96".into(),
                1 => other[1].handle = 9,
                _ => other[1].time = Some(stamp(NOW - 1)),
            }
            assert_eq!(run(&other, Some(0)), (alloc::vec![1, 2], Vec::new()), "{i}");
        }
        // A whole pressure uploaded again, once in a report of its own and
        // once inside the same report.
        for report in [7, 8] {
            let raw = [
                cuff(1, 7, ["120", "80", "93"]),
                cuff(4, report, ["120", "80", "93"]),
            ]
            .concat();
            assert_eq!(
                run(&stamped(raw, NOW), Some(0)),
                (alloc::vec![1, 2, 3], alloc::vec![(Left::Repeat, 3)]),
                "{report}"
            );
        }
        // Same stamp and systolic, another diastolic: not a repeat.
        let raw = [
            cuff(1, 7, ["120", "80", "93"]),
            cuff(4, 8, ["120", "85", "97"]),
        ]
        .concat();
        assert_eq!(run(&stamped(raw, NOW), Some(0)).0.len(), 6);
    }

    /// A device that uploads a reading again after it was sent must not get
    /// it filed twice, even when the first copy is past its 15 minutes.
    #[test]
    fn a_new_copy_of_a_sent_reading_is_not_offered() {
        let t = NOW - 700;
        let first = Raw {
            time: Some(stamp(t)),
            rx_unix: t - 290,
            ..spo2(1)
        };
        let again = Raw {
            time: Some(stamp(t)),
            rx_unix: t + 290,
            ..spo2(2)
        };
        assert_eq!(
            run_used(&[again, first], Some(0), &|n| n == 1),
            (Vec::new(), alloc::vec![(Left::Old, 1), (Left::Used, 1)])
        );
        let raw = [
            cuff(4, 8, ["120", "80", "93"]),
            cuff(1, 7, ["120", "80", "93"]),
        ]
        .concat();
        assert_eq!(
            run_used(&stamped(raw, NOW), Some(0), &|n| n <= 3),
            (Vec::new(), alloc::vec![(Left::Used, 6)])
        );
    }

    /// "Already sent" lets the agent send the rest without a person, so it is
    /// said only of a stamped reading the server accepted.
    #[test]
    fn already_sent_is_said_only_when_certain() {
        use Before::{Accepted, Unsure};
        let of = |raw: &[Raw], b: fn(u64) -> Option<Before>| run_before(raw, Some(0), &b).1;
        let one = |n, rx| Raw {
            time: Some(stamp(NOW - 700)),
            rx_unix: rx,
            ..spo2(n)
        };
        let new = one(1, NOW - 600);
        assert_eq!(of(&[new.clone()], |_| Some(Accepted)), [(Left::Used, 1)]);
        assert_eq!(of(&[new.clone()], |_| Some(Unsure)), [(Left::Unsure, 1)]);
        // Another patient or server: not sent as far as this set goes.
        let away = |_| Some(Before::Elsewhere);
        assert_eq!(of(&[new.clone()], away), [(Left::Unsure, 1)]);
        assert_eq!(of(&[one(1, NOW - 901)], away), [(Left::Old, 1)]);
        let copies = [one(1, NOW - 600), one(2, NOW - 500)];
        let first = |n| (n == 1).then_some(Before::Elsewhere);
        assert_eq!(of(&copies, first), [(Left::Unsure, 2)], "still blocked");
        // Without a stamp it may be another reading with the same digits.
        assert_eq!(of(&[spo2(1)], |_| Some(Accepted)), [(Left::Unsure, 1)]);
        // Too old: only a send without an answer still matters, and it does
        // under a new number too.
        let old = one(1, NOW - 901);
        assert_eq!(of(&[old.clone()], |_| None), [(Left::Old, 1)]);
        assert_eq!(of(&[old.clone()], |_| Some(Accepted)), [(Left::Old, 1)]);
        assert_eq!(of(&[old.clone()], |_| Some(Unsure)), [(Left::Unsure, 1)]);
        let first = |n| (n == 1).then_some(Unsure);
        let copies = [old, one(2, NOW - 901), one(3, NOW - 600)];
        assert_eq!(of(&copies, first), [(Left::Unsure, 3)]);
        // A pressure is certain only as a whole.
        let bp = stamped(cuff(1, 7, ["120", "80", "93"]), NOW);
        assert_eq!(of(&bp, |_| Some(Accepted)), [(Left::Used, 3)]);
        assert_eq!(
            of(&bp, |n| (n < 3).then_some(Accepted)),
            [(Left::Unsure, 3)]
        );
        let mixed = |n| Some(if n == 2 { Unsure } else { Accepted });
        assert_eq!(of(&bp, mixed), [(Left::Unsure, 3)]);
        // Uploaded again, now with a mean that was never sent.
        let short = cuff(1, 7, ["120", "80", "93"])[..2].to_vec();
        let again = [short, cuff(4, 8, ["120", "80", "93"])].concat();
        let known = |n| (n < 3).then_some(Accepted);
        assert_eq!(
            of(&stamped(again, NOW), known),
            [(Left::Used, 2), (Left::Unsure, 3)]
        );
        // Every other reason stays what it is.
        let nan = Raw {
            finite: false,
            ..new
        };
        assert_eq!(of(&[nan], |_| Some(Accepted)), [(Left::NotANumber, 1)]);
    }
}
