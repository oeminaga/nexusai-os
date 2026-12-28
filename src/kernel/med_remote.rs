//! Reading from a hospital's FHIR or HL7 server (2026-12-23): the rules.
//!
//! Pure leaf: server entries, what may be asked, and what an answer must look
//! like before a person or a script sees it.  Network, keys, switches and
//! audit are in `med_remote_svc`.  Read-only by construction: this file can
//! build a GET, the token request's scope and one HL7 query, nothing else.
//!
//! The FHIR side follows SMART Backend Services (discovery, `system/` read
//! scopes) and FHIR R4 search; the HL7 side IHE PDQ (QBP^Q22 / RSP^K22).
//! Both are the project's reading of those texts: checked against this
//! repository's own test servers, never against a hospital system.

use super::json_lite::{self, Value};
use super::lab_ref;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

pub const MAX_SERVERS: usize = 8;
/// Saved file: at most this long.
pub const CONF_MAX: usize = 8 * 1024;
const NAME_MAX: usize = 24;
const TEXT_MAX: usize = 200;
/// Longest search value.
const VALUE_MAX: usize = 128;
/// `_count` when the caller names none.
const DEFAULT_COUNT: &str = "20";
/// Longest bearer token put into a header.
const TOKEN_MAX: usize = 4096;

// ── Saved files that do not read ────────────────────────────────────────────

/// What became of a saved file at boot (`medical remote` and `medical send`).
/// A file that is there and does not read is not a new device: its settings
/// and keys must not be overwritten.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stored {
    /// Read whole, or never written.
    Good,
    /// Damaged, or missing from a volume that may have lost files.
    Unreadable,
    /// No volume: whether there is a file is not known.
    Unmounted,
}

/// Written where a lost file was.  The volume tells of the loss at one start
/// only; this keeps the file unreadable until an Admin resets it.  It is
/// neither a settings nor a key file.
pub const LOST: &str = "lost\n";

/// The device does not know what an Admin entered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unread {
    Settings,
    Keys,
    Unmounted,
}

/// `whole`: the volume lost no files.  `file`: `Ok(None)` = no such file.
#[must_use]
pub fn stored<T>(mounted: bool, whole: bool, file: Result<Option<T>, ()>) -> (Stored, Option<T>) {
    match file {
        _ if !mounted => (Stored::Unmounted, None),
        Ok(None) if !whole => (Stored::Unreadable, None),
        Ok(f) => (Stored::Good, f),
        Err(()) => (Stored::Unreadable, None),
    }
}

/// The first check of every connection.
pub fn files(settings: Stored, keys: Stored, on: bool) -> Result<(), Unread> {
    may_change(settings)?;
    // "Switched off" says more than the keys do.
    match keys {
        Stored::Unreadable if on => Err(Unread::Keys),
        Stored::Unmounted if on => Err(Unread::Unmounted),
        _ => Ok(()),
    }
}

/// Before any change of the settings.
pub fn may_change(settings: Stored) -> Result<(), Unread> {
    match settings {
        Stored::Good => Ok(()),
        Stored::Unreadable => Err(Unread::Settings),
        Stored::Unmounted => Err(Unread::Unmounted),
    }
}

/// Before `key`.  `renew` is the Admin's word to replace what is there.
pub fn may_make_keys(keys: Stored, renew: bool) -> Result<(), Unread> {
    match keys {
        Stored::Unreadable if !renew => Err(Unread::Keys),
        Stored::Unmounted => Err(Unread::Unmounted),
        _ => Ok(()),
    }
}

// ── What may be read ────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rt {
    Patient,
    Encounter,
    Observation,
    ServiceRequest,
}

impl Rt {
    pub const ALL: [Self; 4] = [
        Self::Patient,
        Self::Encounter,
        Self::Observation,
        Self::ServiceRequest,
    ];

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Patient => "Patient",
            Self::Encounter => "Encounter",
            Self::Observation => "Observation",
            Self::ServiceRequest => "ServiceRequest",
        }
    }

    #[must_use]
    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.name() == s)
    }

    /// Search parameters taken.  Anything else is refused here, before a
    /// server could ignore it and answer with more than was asked for.
    pub fn params(self) -> &'static [&'static str] {
        match self {
            Self::Patient => &[
                "_id",
                "identifier",
                "family",
                "given",
                "name",
                "birthdate",
                "gender",
            ],
            Self::Encounter => &["patient", "_id", "status", "date", "class", "identifier"],
            Self::Observation => &[
                "patient", "category", "code", "date", "_id", "status", "_sort",
            ],
            Self::ServiceRequest => &[
                "patient", "_id", "status", "intent", "code", "authored", "category",
            ],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    Name,
    Url,
    Host,
    Port,
    Client,
    Trust,
    Scope,
    Option,
    TooMany,
    Conf,
    ResourceType,
    Id,
    Param,
    ParamValue,
    TooBroad,
    Token,
    Discovery,
    TokenElsewhere,
    Answer,
    WrongPatient,
    /// The same patient id, but at another server's address (2026-12-27).
    OtherServer,
    WrongResource,
    NextLink,
    /// An app's raw look-up (2026-12-27).
    NotIdentified,
    NotUnique,
    OtherName,
    NotOpened,
}

impl Refused {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Name => "server name: 1-24 letters, digits, - or _",
            Self::Url => "address must be https://host[:port]/path",
            Self::Host => "bad host name",
            Self::Port => "bad port",
            Self::Client => "client=<id> is required (printable, no spaces)",
            Self::Trust => "give ca=<sha256> or leaf=<sha256> (64 hex digits), exactly one",
            Self::Scope => "scope= takes system/<type> read scopes only (.read, .r, .s, .rs)",
            Self::Option => "unknown, repeated or empty option",
            Self::TooMany => "no room for another server (8)",
            Self::Conf => "saved servers unreadable",
            Self::ResourceType => "type must be Patient, Encounter, Observation or ServiceRequest",
            Self::Id => "bad id",
            Self::Param => "search parameter not supported for this type",
            Self::ParamValue => "bad search value",
            Self::TooBroad => "narrow the search: a patient detail, patient=<id> or _id=<id>",
            Self::Token => "the server's sign-in answer is not usable",
            Self::Discovery => "the server does not describe its SMART sign-in",
            Self::TokenElsewhere => {
                "the server's sign-in address is another machine; an Admin must give it with token="
            }
            Self::Answer => "the answer is not what was asked for (malformed)",
            Self::WrongPatient => "the answer holds another patient's record; nothing shown",
            Self::OtherServer => {
                "the record names a patient at another server address than the one entered; nothing shown"
            }
            Self::WrongResource => "the answer holds another record; nothing shown",
            Self::NotIdentified => {
                "an app looks up one patient: give the id or identifier, or family name and full birth date"
            }
            Self::NotUnique => "more than one patient fits; nothing was given to the app",
            Self::OtherName => "the patient found has another family name; give the whole name",
            Self::NotOpened => {
                "find the patient first (Patient by id, or by family name and birth date), then read the records"
            }
            Self::NextLink => "the server's next-page link leaves the server; not followed",
        }
    }
}

// ── Servers ─────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    pub host: String,
    pub port: u16,
    /// Starts with `/`, no query.  A FHIR base has no trailing `/` except for
    /// the root; a sign-in address keeps its own.
    pub path: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust {
    Ca([u8; 32]),
    Leaf([u8; 32]),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Peer {
    Fhir {
        base: Url,
        client: String,
        /// Space separated, as the token request sends it.
        scope: String,
        /// The Admin's own token address; without it the server is asked.
        token: Option<Url>,
    },
    Hl7 {
        host: String,
        port: u16,
        app: String,
        facility: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    pub name: String,
    pub trust: Trust,
    pub peer: Peer,
}

impl Server {
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self.peer {
            Peer::Fhir { .. } => "fhir",
            Peer::Hl7 { .. } => "hl7",
        }
    }

    #[must_use]
    pub fn endpoint(&self) -> (&str, u16) {
        match &self.peer {
            Peer::Fhir { base, .. } => (&base.host, base.port),
            Peer::Hl7 { host, port, .. } => (host, *port),
        }
    }
}

fn host_ok(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 128
        && h.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        && h.split('.')
            .all(|l| !l.is_empty() && !l.starts_with('-') && !l.ends_with('-'))
}

pub(crate) fn host_port(s: &str, default: Option<u16>) -> Result<(String, u16), Refused> {
    let (h, p) = match s.split_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| Refused::Port)?),
        None => (s, default.ok_or(Refused::Port)?),
    };
    if p == 0 {
        return Err(Refused::Port);
    }
    if !host_ok(h) {
        return Err(Refused::Host);
    }
    Ok((h.to_ascii_lowercase(), p))
}

/// Path bytes that need no thought in a request line or a saved token.
fn path_ok(p: &str) -> bool {
    p.len() <= TEXT_MAX
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-._~%:@!$'()*+,;=".contains(&b))
        // `a/../b` would make a prefix check on the base meaningless.
        && !p.split('/').any(|s| s == ".." || s == ".")
}

pub fn parse_url(s: &str) -> Result<Url, Refused> {
    let mut u = parse_exact_url(s)?;
    let cut = u.path.trim_end_matches('/').len().max(1);
    u.path.truncate(cut);
    Ok(u)
}

/// The path as given: a sign-in address with a `/` at its end is another
/// address without it.
pub(crate) fn parse_exact_url(s: &str) -> Result<Url, Refused> {
    let rest = s.strip_prefix("https://").ok_or(Refused::Url)?;
    let (auth, path) = match rest.find('/') {
        Some(i) => rest.split_at(i),
        None => (rest, "/"),
    };
    let (host, port) = host_port(auth, Some(443))?;
    if !path_ok(path) {
        return Err(Refused::Url);
    }
    Ok(Url {
        host,
        port,
        path: path.into(),
    })
}

/// Port 443 is left out: the server compares the sign-in address in the
/// device's proof (`aud`) with its own spelling.
#[must_use]
pub fn show_url(u: &Url) -> String {
    if u.port == 443 {
        alloc::format!("https://{}{}", u.host, u.path)
    } else {
        alloc::format!("https://{}:{}{}", u.host, u.port, u.path)
    }
}

pub(crate) fn parse_hex32(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (o, pair) in out.iter_mut().zip(b.chunks_exact(2)) {
        let hi = char::from(*pair.first()?).to_digit(16)?;
        let lo = char::from(*pair.get(1)?).to_digit(16)?;
        *o = u8::try_from(hi * 16 + lo).ok()?;
    }
    Some(out)
}

#[must_use]
pub fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        let _ = write!(s, "{x:02x}");
    }
    s
}

/// Only `system/<type>` read scopes for the four types; a `*`, a write or a
/// create letter never gets into a token request.
fn scope_ok(s: &str) -> bool {
    s.strip_prefix("system/")
        .and_then(|r| r.split_once('.'))
        .is_some_and(|(t, v)| Rt::from_name(t).is_some() && matches!(v, "read" | "r" | "s" | "rs"))
}

pub(crate) fn printable(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_graphic())
}

/// The words after `medical remote add`; also one saved line.
pub fn parse_server(words: &[&str]) -> Result<Server, Refused> {
    let [kind, name, addr, opts @ ..] = words else {
        return Err(Refused::Option);
    };
    if name.is_empty()
        || name.len() > NAME_MAX
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(Refused::Name);
    }
    let mut trust = None;
    let (mut client, mut scope, mut token, mut app, mut facility) = (None, None, None, None, None);
    for o in opts {
        let (k, v) = o.split_once('=').ok_or(Refused::Option)?;
        if v.is_empty() {
            return Err(Refused::Option);
        }
        let slot = match k {
            "ca" | "leaf" => {
                if trust.is_some() {
                    return Err(Refused::Trust);
                }
                let fp = parse_hex32(v).ok_or(Refused::Trust)?;
                trust = Some(if k == "ca" {
                    Trust::Ca(fp)
                } else {
                    Trust::Leaf(fp)
                });
                continue;
            }
            "client" if *kind == "fhir" => &mut client,
            "scope" if *kind == "fhir" => &mut scope,
            "token" if *kind == "fhir" => &mut token,
            "app" if *kind == "hl7" => &mut app,
            "facility" if *kind == "hl7" => &mut facility,
            _ => return Err(Refused::Option),
        };
        if slot.replace(v).is_some() {
            return Err(Refused::Option);
        }
    }
    let trust = trust.ok_or(Refused::Trust)?;
    let peer = match *kind {
        "fhir" => {
            let client = client.ok_or(Refused::Client)?;
            // Into a JSON string and a saved line: no quote, no backslash.
            if !printable(client, TEXT_MAX) || client.contains(['"', '\\']) {
                return Err(Refused::Client);
            }
            let mut out = String::new();
            let wanted: Vec<String> = match scope {
                Some(s) => s.split(',').map(String::from).collect(),
                None => Rt::ALL
                    .iter()
                    .map(|r| alloc::format!("system/{}.read", r.name()))
                    .collect(),
            };
            for s in wanted {
                if !scope_ok(&s) || out.len() > TEXT_MAX {
                    return Err(Refused::Scope);
                }
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(&s);
            }
            Peer::Fhir {
                base: parse_url(addr)?,
                client: client.into(),
                scope: out,
                token: token.map(parse_exact_url).transpose()?,
            }
        }
        "hl7" => {
            let (host, port) = host_port(addr, None)?;
            let named = |v: Option<&str>, or: &str| {
                let v = v.unwrap_or(or);
                if printable(v, 64) {
                    Ok(String::from(v))
                } else {
                    Err(Refused::Option)
                }
            };
            Peer::Hl7 {
                host,
                port,
                app: named(app, "PDQ")?,
                facility: named(facility, "HOSPITAL")?,
            }
        }
        _ => return Err(Refused::Option),
    };
    Ok(Server {
        name: (*name).into(),
        trust,
        peer,
    })
}

/// The words [`parse_server`] reads back.
#[must_use]
pub fn render_server(s: &Server) -> String {
    let trust = match s.trust {
        Trust::Ca(f) => alloc::format!("ca={}", hex(&f)),
        Trust::Leaf(f) => alloc::format!("leaf={}", hex(&f)),
    };
    match &s.peer {
        Peer::Fhir {
            base,
            client,
            scope,
            token,
        } => {
            let mut o = alloc::format!(
                "fhir {} {} {trust} client={client} scope={}",
                s.name,
                show_url(base),
                scope.replace(' ', ",")
            );
            if let Some(t) = token {
                let _ = write!(o, " token={}", show_url(t));
            }
            o
        }
        Peer::Hl7 {
            host,
            port,
            app,
            facility,
        } => alloc::format!(
            "hl7 {} {host}:{port} {trust} app={app} facility={facility}",
            s.name
        ),
    }
}

#[must_use]
pub fn conf_render(on: bool, agent: bool, servers: &[Server]) -> String {
    let mut o = alloc::format!("nxremote 1\non={}\n", u8::from(on));
    // Left out when off: an older kernel reads the file as before.
    if agent {
        o.push_str("agent=1\n");
    }
    for s in servers {
        o.push_str(&render_server(s));
        o.push('\n');
    }
    o.push_str("end\n");
    o
}

/// `(on, agent look-ups, servers)`.  A file cut short, or one line that does
/// not read, is no file at all.
pub fn conf_parse(text: &str) -> Result<(bool, bool, Vec<Server>), Refused> {
    let mut lines = text.lines();
    if lines.next() != Some("nxremote 1") {
        return Err(Refused::Conf);
    }
    let on = match lines.next() {
        Some("on=1") => true,
        Some("on=0") => false,
        _ => return Err(Refused::Conf),
    };
    let mut lines = lines.peekable();
    let agent = lines.next_if_eq(&"agent=1").is_some();
    let mut out: Vec<Server> = Vec::new();
    for l in lines {
        if l == "end" {
            return Ok((on, agent, out));
        }
        let words: Vec<&str> = l.split(' ').collect();
        let s = parse_server(&words).map_err(|_| Refused::Conf)?;
        if out.len() >= MAX_SERVERS || out.iter().any(|o| o.name == s.name) {
            return Err(Refused::Conf);
        }
        out.push(s);
    }
    Err(Refused::Conf)
}

// ── Sign-in ─────────────────────────────────────────────────────────────────

pub(crate) fn under(base: &Url, tail: &str) -> String {
    alloc::format!("{}/{tail}", base.path.trim_end_matches('/'))
}

#[must_use]
pub fn discovery_path(base: &Url) -> String {
    under(base, ".well-known/smart-configuration")
}

/// `token_endpoint` of the server's SMART configuration.  Only on the FHIR
/// server's own host and port: the answer must not send the device's signed
/// proof somewhere an Admin never named.
pub fn token_url(body: &str, base: &Url) -> Result<Url, Refused> {
    let v = parse_json(body).map_err(|_| Refused::Discovery)?;
    let u = v
        .get("token_endpoint")
        .and_then(Value::as_str)
        .and_then(|s| parse_exact_url(s).ok())
        .ok_or(Refused::Discovery)?;
    if u.host != base.host || u.port != base.port {
        return Err(Refused::TokenElsewhere);
    }
    Ok(u)
}

/// `(access token, seconds it is good for)`.  The token goes into a header
/// line, so only printable ASCII is taken.
pub fn parse_token(body: &str) -> Result<(String, u64), Refused> {
    let v = parse_json(body).map_err(|_| Refused::Token)?;
    let s = |k: &str| v.get(k).and_then(Value::as_str);
    let tok = s("access_token").ok_or(Refused::Token)?;
    if !printable(tok, TOKEN_MAX)
        || !s("token_type").is_some_and(|t| t.eq_ignore_ascii_case("bearer"))
    {
        return Err(Refused::Token);
    }
    let secs = s("expires_in")
        .and_then(|t| t.parse::<u64>().ok())
        .unwrap_or(300);
    Ok((tok.into(), secs.min(3600)))
}

/// The scopes a token answer says were granted; `None` when it names none.
#[must_use]
pub fn token_scopes(body: &str) -> Option<String> {
    let v = parse_json(body).ok()?;
    let s = v.get("scope").and_then(Value::as_str)?.trim();
    (!s.is_empty()).then(|| s.into())
}

// ── FHIR requests ───────────────────────────────────────────────────────────

#[must_use]
pub fn id_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        && s != "."
        && s != ".."
}

pub(crate) fn percent(out: &mut String, s: &str) {
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
}

/// What an answer has to match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub rt: Rt,
    /// `_id=` or a read's id.
    pub id: Option<String>,
    /// `patient=`.
    pub patient: Option<String>,
    /// Patient search terms one record can be held against.
    pub same: Vec<(&'static str, String)>,
    pub read: bool,
}

pub fn read_path(base: &Url, rt: Rt, id: &str) -> Result<(String, Asked), Refused> {
    if !id_ok(id) {
        return Err(Refused::Id);
    }
    Ok((
        under(base, &alloc::format!("{}/{id}", rt.name())),
        Asked {
            rt,
            id: Some(id.into()),
            patient: None,
            same: Vec::new(),
            read: true,
        },
    ))
}

/// A server may ignore a parameter in spite of `handling=strict` and answer
/// with other patients.  These three can be checked on the record itself; a
/// comma asks for one of several and `ge`, `lt`... for a range.
fn comparable(k: &str, v: &str) -> Option<(&'static str, String)> {
    if v.contains(',') {
        return None;
    }
    let (k, v) = match k {
        "birthdate" => {
            let day = v.strip_prefix("eq").unwrap_or(v);
            let whole = day.len() == 10 && day.starts_with(|c: char| c.is_ascii_digit());
            ("birthDate", whole.then_some(day)?)
        }
        "gender" => ("gender", v),
        // `system|value`, `|value` or the value alone.
        "identifier" => (
            "identifier",
            v.rsplit('|').next().filter(|v| !v.is_empty())?,
        ),
        _ => return None,
    };
    Some((k, v.into()))
}

/// May an app make this patient search (2026-12-27)?  Only one that is meant to
/// find one person: a name, a sex or a range of birth dates makes a list of
/// patients.  Whether it found one is looked at in the answer.
pub fn identifies(params: &[(&str, &str)]) -> Result<(), Refused> {
    let has = |want: &str| params.iter().any(|&(k, _)| k == want);
    let day = params
        .iter()
        .any(|&(k, v)| k == "birthdate" && comparable(k, v).is_some());
    // The values too: `system|` fits everybody and `1,2` or `A,B` are several.
    let identifier = params
        .iter()
        .any(|&(k, v)| k == "identifier" && comparable(k, v).is_some());
    let one_name = params
        .iter()
        .all(|&(k, v)| k != "family" || !v.contains([',', '\\']));
    if one_name && (has("_id") || identifier || (has("family") && day)) {
        Ok(())
    } else {
        Err(Refused::NotIdentified)
    }
}

/// The family name an app asked for is the patient's whole one: FHIR also finds
/// names that only begin like it, and an HL7 server may take a wildcard.
#[must_use]
pub fn same_family(want: &str, on_record: &str) -> bool {
    let low = |s: &str| s.trim().to_lowercase();
    !low(want).is_empty() && low(want) == low(on_record)
}

/// Does every patient in this answer have the family name `want`?
#[must_use]
pub fn all_named(body: &str, want: &str) -> bool {
    let Ok(v) = parse_json(body) else {
        return false;
    };
    v.get("entry")
        .and_then(Value::as_arr)
        .unwrap_or(&[])
        .iter()
        .filter_map(|e| e.get("resource"))
        .filter(|r| text(r, &["resourceType"]) == Some("Patient"))
        .all(|r| {
            r.get("name")
                .and_then(Value::as_arr)
                .unwrap_or(&[])
                .iter()
                .any(|n| text(n, &["family"]).is_some_and(|f| same_family(want, f)))
        })
}

/// [`identifies`] for an HL7 patient query; `birth` is a whole date there.
pub fn identifies_hl7(params: &[(&str, &str)]) -> Result<(), Refused> {
    // Some servers read `*`, `%` and `?` as "any text".
    let has = |want: &str| {
        params
            .iter()
            .any(|&(k, v)| k == want && !v.contains(['*', '%', '?']))
    };
    if has("id") || (has("family") && has("birth")) {
        Ok(())
    } else {
        Err(Refused::NotIdentified)
    }
}

pub fn search_path(
    base: &Url,
    rt: Rt,
    params: &[(&str, &str)],
) -> Result<(String, Asked), Refused> {
    let mut q = String::new();
    let mut asked = Asked {
        rt,
        id: None,
        patient: None,
        same: Vec::new(),
        read: false,
    };
    let mut count = None;
    for (i, &(k, v)) in params.iter().enumerate() {
        if v.is_empty() || v.len() > VALUE_MAX || v.chars().any(char::is_control) {
            return Err(Refused::ParamValue);
        }
        // Only a date may come twice (from, to).
        let dates = matches!(k, "date" | "authored" | "birthdate");
        let before = params
            .iter()
            .take(i)
            .filter(|&&(other, _)| other == k)
            .count();
        if before > usize::from(dates) {
            return Err(Refused::Param);
        }
        if k == "_count" {
            count = match v.parse::<u32>() {
                Ok(1..=100) => Some(v),
                _ => return Err(Refused::ParamValue),
            };
            continue;
        }
        if !rt.params().contains(&k) {
            return Err(Refused::Param);
        }
        if k == "_id" || k == "patient" {
            // `Patient/p1` is the same reference; a comma would ask for two.
            let id = v.strip_prefix("Patient/").unwrap_or(v);
            if !id_ok(id) || (k == "_id" && id != v) {
                return Err(Refused::ParamValue);
            }
            if k == "_id" {
                asked.id = Some(id.into());
            } else {
                asked.patient = Some(id.into());
            }
        }
        if let Some(s) = comparable(k, v) {
            asked.same.push(s);
        }
        if !q.is_empty() {
            q.push('&');
        }
        q.push_str(k);
        q.push('=');
        percent(&mut q, v);
    }
    let narrow = match rt {
        // A sex alone is half the hospital.
        Rt::Patient => params
            .iter()
            .any(|&(k, _)| !matches!(k, "_count" | "gender")),
        _ => asked.id.is_some() || asked.patient.is_some(),
    };
    if !narrow {
        return Err(Refused::TooBroad);
    }
    let _ = write!(q, "&_count={}", count.unwrap_or(DEFAULT_COUNT));
    Ok((under(base, &alloc::format!("{}?{q}", rt.name())), asked))
}

// ── FHIR answers ────────────────────────────────────────────────────────────

/// `json_lite` keeps numbers as `f32`, which would show a potassium of 4.10
/// as 4.1 and a long identifier rounded.  Every number becomes a string of
/// the characters the server sent.
///
/// A script gets the same text: device Python has 32-bit floats too.
#[must_use]
pub fn quote_numbers(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 8);
    let (mut in_str, mut esc, mut in_num) = (false, false, false);
    for c in s.chars() {
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        let num = if in_num {
            c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-')
        } else {
            c.is_ascii_digit() || c == '-'
        };
        if num != in_num {
            out.push('"');
            in_num = num;
        }
        if c == '"' {
            in_str = true;
        }
        out.push(c);
    }
    if in_num {
        out.push('"');
    }
    out
}

fn parse_json(s: &str) -> Result<Value, Refused> {
    json_lite::parse(&quote_numbers(s)).map_err(|_| Refused::Answer)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    /// One line per record, no control characters.
    pub lines: Vec<String>,
    /// The patient of each record; `None` = the record does not say.
    pub whose: Vec<Option<String>>,
    /// Path and query of the next page, on the same server.
    pub next: Option<String>,
}

fn text<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut v = v;
    for k in path {
        v = match v {
            Value::Arr(a) => a.first()?.get(k)?,
            _ => v.get(k)?,
        };
    }
    match v {
        Value::Str(s) => Some(s),
        Value::Arr(a) => a.first().and_then(Value::as_str),
        _ => None,
    }
}

/// Longest text shown for one element.
const SHOWN_MAX: usize = 400;

/// A text that does not fit says so: a finding may end in "cannot be
/// excluded".  Two spaces separate the fields of a record line: a run of
/// them in the server's text becomes one and none stays at an end, so that
/// "Note  value=9.9" cannot pass for a field.
fn clean(out: &mut String, s: &str) {
    let mut chars = s.chars();
    let (start, mut space) = (out.len(), false);
    for c in chars.by_ref().take(SHOWN_MAX) {
        if c.is_whitespace() && !c.is_control() {
            space = true;
            continue;
        }
        if space && out.len() > start {
            out.push(' ');
        }
        space = false;
        out.push(if c.is_control() { '?' } else { c });
    }
    if chars.next().is_some() {
        out.push_str(" [CUT]");
    }
}

fn put(out: &mut String, label: &str, v: Option<&str>) {
    if let Some(v) = v.filter(|v| !v.trim().is_empty()) {
        begin(out, label);
        clean(out, v);
    }
}

/// A text for the one-line HL7 patient record, where one space separates the
/// fields: a label inside it ("Miller birth=1950") loses its `=`.
#[must_use]
pub fn no_label(s: &str) -> String {
    let mut o = String::new();
    clean(&mut o, s);
    for l in ["id", "authority", "family", "given", "birth", "sex"] {
        o = o.replace(&alloc::format!(" {l}="), &alloc::format!(" {l}?"));
    }
    o
}

/// The name of a result or an order stands without a label, unless it could
/// be read as a labelled field itself ("value=9.9").
fn put_name(out: &mut String, v: Option<&str>) {
    let label = if v.is_some_and(|v| v.contains('=')) {
        "name"
    } else {
        ""
    };
    put(out, label, v);
}

/// A blank unit adds nothing: a space left at the end of a field would hide
/// the label of the next one.
fn put_unit(out: &mut String, unit: &str) {
    if !unit.trim().is_empty() {
        out.push(' ');
        clean(out, unit);
    }
}

fn begin(out: &mut String, label: &str) {
    out.truncate(out.trim_end_matches(' ').len());
    if !out.is_empty() {
        out.push_str("  ");
    }
    if !label.is_empty() {
        out.push_str(label);
        out.push('=');
    }
}

/// `observed` is clean already; cutting it again could take the unit.
fn put_value(out: &mut String, v: &Value) {
    if let Some(o) = observed(v) {
        begin(out, "value");
        out.push_str(&o);
    }
}

/// Ranges of one result shown at most; a server may list one per age group.
const RANGES_MAX: usize = 4;

/// The reference range of an Observation or of one component: the
/// laboratory's own, else the general one for the LOINC code (`lab_ref`).
fn put_range(out: &mut String, v: &Value) {
    let q = |k: &str| text(v, &["valueQuantity", k]);
    let own = v
        .get("referenceRange")
        .and_then(Value::as_arr)
        .unwrap_or(&[]);
    if own.is_empty() {
        let coding = v
            .get("code")
            .and_then(|c| c.get("coding"))
            .and_then(Value::as_arr)
            .unwrap_or(&[]);
        let general = coding
            .iter()
            .filter(|c| text(c, &["system"]) == Some("http://loinc.org"))
            .filter_map(|c| text(c, &["code"]))
            .find_map(|code| {
                ["unit", "code"]
                    .iter()
                    .find_map(|u| lab_ref::general(code, q(u)?))
            });
        if q("value").is_some() {
            put(out, lab_ref::GENERAL, general.as_deref());
        }
        return;
    }
    for r in own.iter().take(RANGES_MAX) {
        let limit = |k: &str| text(r, &[k, "value"]);
        let unit = |k: &str| text(r, &[k, "unit"]).or(text(r, &[k, "code"]));
        let (low, high) = (limit("low"), limit("high"));
        // The unit of a limit without a value is only text.
        let shown = low.and(unit("low")).or(high.and(unit("high")));
        let mut o = String::new();
        // "therapeutic", "critical": not a range of healthy people.
        let kind = concept(r, "type")
            .filter(|_| !matches!(text(r, &["type", "coding", "code"]), Some("normal" | "N")));
        if let Some(k) = kind {
            clean(&mut o, k);
            o.push(' ');
        }
        let written = text(r, &["text"]);
        if let Some(s) = lab_ref::span(low, high) {
            clean(&mut o, &s);
            if let Some(u) = shown {
                put_unit(&mut o, u);
            }
        } else {
            clean(&mut o, written.unwrap_or("(in another form)"));
        }
        // "Female" beside 12 to 16: a limit in words.  More than the numbers
        // and the unit again is shown, and then nothing is concluded.
        let words = written.filter(|w| {
            let bare = shown.map_or_else(|| String::from(*w), |u| w.replace(u, ""));
            (low.is_some() || high.is_some()) && bare.chars().any(char::is_alphabetic)
        });
        let mut limited = words.is_some();
        if let Some(w) = words {
            o.push_str(" (");
            clean(&mut o, w);
            o.push(')');
        }
        if let Some(who) = concept(r, "appliesTo") {
            limited = true;
            o.push_str(" (for ");
            clean(&mut o, who);
            o.push(')');
        }
        if let Some(age) = r.get("age") {
            limited = true;
            let end = |k: &str| text(age, &[k, "value"]);
            o.push_str(" (age ");
            clean(
                &mut o,
                &lab_ref::span(end("low"), end("high")).unwrap_or_else(|| "limited".into()),
            );
            if let Some(u) = text(age, &["low", "unit"]).or(text(age, &["high", "unit"])) {
                put_unit(&mut o, u);
            }
            o.push(')');
        }
        // Placed only when nothing about it is open: one range for everybody,
        // an exact value, the same unit at each limit.
        let same = |k: &str| {
            limit(k).is_none()
                || unit(k).is_some_and(|u| {
                    [q("unit"), q("code")]
                        .into_iter()
                        .flatten()
                        .any(|v| lab_ref::same_unit(u, v))
                })
        };
        let mut placed = false;
        let plain = own.len() == 1 && kind.is_none() && !limited && q("comparator").is_none();
        if plain && same("low") && same("high") {
            if let Some(at) = q("value").and_then(|n| lab_ref::place(n, low, high)) {
                o.push_str(": ");
                o.push_str(at);
                placed = true;
            }
        }
        // The server's own text may end like the device's finding.
        if !placed
            && [": below", ": within", ": above"]
                .iter()
                .any(|e| o.ends_with(e))
        {
            o.push_str(" (as written)");
        }
        begin(out, lab_ref::LAB);
        out.push_str(&o);
    }
    if own.len() > RANGES_MAX {
        out.push_str(" [MORE RANGES]");
    }
}

/// CodeableConcept: its text, else the first coding.
fn concept<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    text(v, &[key, "text"])
        .or_else(|| text(v, &[key, "coding", "display"]))
        .or_else(|| text(v, &[key, "coding", "code"]))
}

/// The value[x] of an Observation or of one component, unit included.
fn observed(v: &Value) -> Option<String> {
    let mut o = String::new();
    if let Some(n) = text(v, &["valueQuantity", "value"]) {
        // `<` and friends change the meaning: never drop the comparator.
        clean(
            &mut o,
            text(v, &["valueQuantity", "comparator"]).unwrap_or(""),
        );
        clean(&mut o, n);
        let unit = text(v, &["valueQuantity", "unit"]).or(text(v, &["valueQuantity", "code"]));
        if let Some(u) = unit {
            put_unit(&mut o, u);
        }
        return Some(o);
    }
    let plain = text(v, &["valueString"])
        .or_else(|| concept(v, "valueCodeableConcept"))
        .or_else(|| text(v, &["valueInteger"]))
        .or_else(|| text(v, &["valueDateTime"]))
        .or_else(|| text(v, &["valueTime"]));
    if let Some(p) = plain {
        clean(&mut o, p);
        return Some(o);
    }
    if let Some(b) = v.get("valueBoolean").and_then(Value::as_bool) {
        return Some(String::from(if b { "true" } else { "false" }));
    }
    if let Some(why) = concept(v, "dataAbsentReason") {
        put(&mut o, "absent", Some(why));
        return Some(o);
    }
    // Some other value type: say so instead of showing a record with none.
    v.as_obj()?
        .iter()
        .any(|(k, _)| k.starts_with("value"))
        .then(|| String::from("(value of another type)"))
}

fn summary(rt: Rt, r: &Value) -> String {
    let mut o = String::new();
    put(&mut o, "id", text(r, &["id"]));
    if rt != Rt::Patient {
        // A record asked for by its id says whose it is, or that it does not.
        let whose = text(r, &["subject", "reference"])
            .or_else(|| text(r, &["subject", "display"]))
            .filter(|s| !s.is_empty());
        put(&mut o, "patient", Some(whose.unwrap_or("NOT STATED")));
    }
    match rt {
        Rt::Patient => {
            put(&mut o, "family", text(r, &["name", "family"]));
            put(&mut o, "given", text(r, &["name", "given"]));
            if text(r, &["name", "family"]).is_none() {
                put(&mut o, "name", text(r, &["name", "text"]));
            }
            put(&mut o, "birth", text(r, &["birthDate"]));
            put(&mut o, "gender", text(r, &["gender"]));
            put(&mut o, "identifier", text(r, &["identifier", "value"]));
            if r.get("active").and_then(Value::as_bool) == Some(false) {
                o.push_str("  NOT ACTIVE");
            }
        }
        Rt::Encounter => {
            put(&mut o, "status", text(r, &["status"]));
            put(&mut o, "class", text(r, &["class", "code"]));
            put(&mut o, "from", text(r, &["period", "start"]));
            put(&mut o, "to", text(r, &["period", "end"]));
            put(
                &mut o,
                "location",
                text(r, &["location", "location", "display"]),
            );
            put(&mut o, "reason", concept(r, "reasonCode"));
        }
        Rt::Observation => {
            put(&mut o, "status", text(r, &["status"]));
            put_name(&mut o, concept(r, "code"));
            put_value(&mut o, r);
            put_range(&mut o, r);
            for c in r.get("component").and_then(Value::as_arr).unwrap_or(&[]) {
                put_name(&mut o, concept(c, "code"));
                put_value(&mut o, c);
                put_range(&mut o, c);
            }
            put(&mut o, "flag", concept(r, "interpretation"));
            let when = text(r, &["effectiveDateTime"])
                .or_else(|| text(r, &["effectiveInstant"]))
                .or_else(|| text(r, &["effectivePeriod", "start"]));
            put(&mut o, "time", when);
        }
        Rt::ServiceRequest => {
            put(&mut o, "status", text(r, &["status"]));
            put(&mut o, "intent", text(r, &["intent"]));
            if r.get("doNotPerform").and_then(Value::as_bool) == Some(true) {
                o.push_str("  DO NOT PERFORM");
            }
            put_name(&mut o, concept(r, "code"));
            put(&mut o, "priority", text(r, &["priority"]));
            put(&mut o, "authored", text(r, &["authoredOn"]));
        }
    }
    o
}

/// Does `reference` name patient `id` (`Patient/x`, absolute, versioned)?
fn names_patient(reference: &str, id: &str) -> bool {
    let r = reference.split("/_history/").next().unwrap_or(reference);
    r.strip_suffix(id)
        .and_then(|h| h.strip_suffix("Patient/"))
        .is_some_and(|h| h.is_empty() || h.ends_with('/'))
}

/// The patient a record is about, by the server's id.  `Patient/p1` of another server is somebody else.
fn whose(asked: &Asked, r: &Value, base: &Url) -> Option<String> {
    if asked.rt == Rt::Patient {
        return text(r, &["id"]).map(String::from);
    }
    let s = r.get("subject")?.get("reference")?.as_str()?;
    let s = s.split("/_history/").next()?;
    let (head, id) = s.rsplit_once('/')?;
    let here = head == "Patient"
        || head
            .strip_suffix("/Patient")
            .and_then(|b| parse_url(b).ok())
            .is_some_and(|u| u == *base);
    (here && id_ok(id)).then(|| id.into())
}

fn check_record(asked: &Asked, r: &Value, base: &Url) -> Result<(), Refused> {
    if text(r, &["resourceType"]) != Some(asked.rt.name()) {
        return Err(Refused::WrongResource);
    }
    let id = text(r, &["id"]).ok_or(Refused::Answer)?;
    if asked.id.as_deref().is_some_and(|want| want != id) {
        return Err(Refused::WrongResource);
    }
    if let Some(p) = &asked.patient {
        let ok = r
            .get("subject")
            .and_then(|s| s.get("reference"))
            .and_then(Value::as_str)
            .is_some_and(|s| names_patient(s, p));
        if !ok {
            return Err(Refused::WrongPatient);
        }
        // For everybody who asks, a clinician too (owner, 2026-12-27): `p1` of
        // another server is somebody else.  A server behind a proxy that writes
        // its inner address into its records is refused as well.
        if whose(asked, r, base).as_ref() != Some(p) {
            return Err(Refused::OtherServer);
        }
    }
    for (k, want) in &asked.same {
        let ok = if *k == "identifier" {
            r.get(k)
                .and_then(Value::as_arr)
                .unwrap_or(&[])
                .iter()
                .any(|i| text(i, &["value"]).is_some_and(|v| v.eq_ignore_ascii_case(want)))
        } else {
            // Not stated is not different.
            text(r, &[*k]).is_none_or(|v| v == want)
        };
        if !ok {
            return Err(Refused::WrongPatient);
        }
    }
    Ok(())
}

/// The next-page link when it stays under the server's own base address.
fn next_link(bundle: &Value, base: &Url) -> Result<Option<String>, Refused> {
    let Some(url) = bundle
        .get("link")
        .and_then(Value::as_arr)
        .unwrap_or(&[])
        .iter()
        .find(|l| text(l, &["relation"]) == Some("next"))
        .and_then(|l| text(l, &["url"]))
    else {
        return Ok(None);
    };
    let (addr, query) = url.split_once('?').unwrap_or((url, ""));
    let u = parse_url(addr).map_err(|_| Refused::NextLink)?;
    let root = base.path.trim_end_matches('/');
    let inside = u.path == base.path
        || u.path
            .strip_prefix(root)
            .is_some_and(|t| t.starts_with('/'));
    let query_ok = query.len() <= 2048
        && query
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b"\"<>\\^`{}#".contains(&b));
    if u.host != base.host || u.port != base.port || !inside || !query_ok {
        return Err(Refused::NextLink);
    }
    Ok(Some(if query.is_empty() {
        u.path
    } else {
        alloc::format!("{}?{query}", u.path)
    }))
}

/// Check one answer against what was asked.  One wrong record refuses the
/// whole page: a server that mixes patients is not to be shown in part.
pub fn check_answer(body: &str, asked: &Asked, base: &Url) -> Result<Page, Refused> {
    let v = parse_json(body)?;
    if asked.read {
        check_record(asked, &v, base)?;
        return Ok(Page {
            lines: alloc::vec![summary(asked.rt, &v)],
            whose: alloc::vec![whose(asked, &v, base)],
            next: None,
        });
    }
    if text(&v, &["resourceType"]) != Some("Bundle") || text(&v, &["type"]) != Some("searchset") {
        return Err(Refused::Answer);
    }
    let (mut lines, mut about) = (Vec::new(), Vec::new());
    for e in v.get("entry").and_then(Value::as_arr).unwrap_or(&[]) {
        let r = e.get("resource").ok_or(Refused::Answer)?;
        // A remark of the server, not a record.
        if text(r, &["resourceType"]) == Some("OperationOutcome") {
            continue;
        }
        check_record(asked, r, base)?;
        lines.push(summary(asked.rt, r));
        about.push(whose(asked, r, base));
    }
    Ok(Page {
        lines,
        whose: about,
        next: next_link(&v, base)?,
    })
}

// ── HL7 patient query (IHE PDQ, ITI-21) ─────────────────────────────────────

/// What a patient query may name: console word -> PID component.
const PDQ: [(&str, &str); 5] = [
    ("id", "@PID.3.1"),
    ("family", "@PID.5.1.1"),
    ("given", "@PID.5.2"),
    ("birth", "@PID.7"),
    ("sex", "@PID.8"),
];

/// HL7 escapes.  A control character (C0, DEL, C1) becomes a space
/// (2026-12-23): a CR in a value would start a new segment.  Also used by
/// `med_send_hl7`.
pub(crate) fn hl7_escape(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '|' => out.push_str("\\F\\"),
            '^' => out.push_str("\\S\\"),
            '&' => out.push_str("\\T\\"),
            '~' => out.push_str("\\R\\"),
            '\\' => out.push_str("\\E\\"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
}

/// `control` is MSH-10 and also the query tag; `dtm` is MSH-7.
pub fn pdq_query(
    app: &str,
    facility: &str,
    params: &[(&str, &str)],
    control: &str,
    dtm: &str,
) -> Result<String, Refused> {
    let mut q = String::new();
    for (i, &(k, v)) in params.iter().enumerate() {
        let field = PDQ.iter().find(|(n, _)| *n == k).ok_or(Refused::Param)?.1;
        if params.iter().take(i).any(|&(o, _)| o == k) {
            return Err(Refused::Param);
        }
        let ok = match k {
            "birth" => v.len() == 8 && v.bytes().all(|b| b.is_ascii_digit()),
            "sex" => matches!(v, "M" | "F" | "O" | "U"),
            _ => !v.is_empty() && v.len() <= VALUE_MAX && !v.chars().any(char::is_control),
        };
        if !ok {
            return Err(Refused::ParamValue);
        }
        if !q.is_empty() {
            q.push('~');
        }
        q.push_str(field);
        q.push('^');
        hl7_escape(&mut q, v);
    }
    if !params.iter().any(|(k, _)| matches!(*k, "id" | "family")) {
        return Err(Refused::TooBroad);
    }
    let (mut a, mut f) = (String::new(), String::new());
    hl7_escape(&mut a, app);
    hl7_escape(&mut f, facility);
    // MSH-18: the names are UTF-8.
    Ok(alloc::format!(
        "MSH|^~\\&|NEXUSAI|DEVICE|{a}|{f}|{dtm}||QBP^Q22^QBP_Q21|{control}|P|2.5||||||UNICODE UTF-8\r\
         QPD|IHE PDQ Query|{control}|{q}\rRCP|I|10^RD\r"
    ))
}

// ── The device's TLS client certificate ─────────────────────────────────────

fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let n: usize = parts.iter().map(|p| p.len()).sum();
    let mut o = alloc::vec![tag];
    // Nothing here reaches 64 KiB.
    let be = u16::try_from(n).unwrap_or(u16::MAX).to_be_bytes();
    match n {
        0..=127 => o.push(be[1]),
        128..=255 => o.extend_from_slice(&[0x81, be[1]]),
        _ => o.extend_from_slice(&[0x82, be[0], be[1]]),
    }
    for p in parts {
        o.extend_from_slice(p);
    }
    o
}

fn der_time(unix: u64) -> Vec<u8> {
    let c = crate::kernel::time_civil::civil_from_unix(unix);
    let rest = alloc::format!(
        "{:02}{:02}{:02}{:02}{:02}Z",
        c.month,
        c.day,
        c.hour,
        c.minute,
        c.second
    );
    // RFC 5280: UTCTime until 2049, GeneralizedTime from 2050.
    if c.year < 2050 {
        der(
            0x17,
            &[alloc::format!("{:02}{rest}", c.year % 100).as_bytes()],
        )
    } else {
        der(0x18, &[alloc::format!("{:04}{rest}", c.year).as_bytes()])
    }
}

/// Self-signed P-256 certificate for TLS client use only (EKU clientAuth).
/// The name says nothing about the device or its site: a hospital knows it
/// by the certificate it registered.  It ends in part of the random serial
/// number, because a server that trusts two self-signed certificates of one
/// name finds only the first (OpenSSL, QEMU run 2026-12-23).
#[must_use]
pub fn client_cert(
    scalar: &[u8; 32],
    serial: &[u8; 16],
    not_before: u64,
    not_after: u64,
) -> Option<Vec<u8>> {
    use p256::ecdsa::signature::Signer;
    const ECDSA_SHA256: &[u8] = &[0x06, 8, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 4, 3, 2];
    const EC_KEY: &[u8] = &[0x06, 7, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 2, 1];
    const P256: &[u8] = &[0x06, 8, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 3, 1, 7];
    const COMMON_NAME: &[u8] = &[0x06, 3, 0x55, 4, 3];
    const EKU: &[u8] = &[0x06, 3, 0x55, 0x1D, 0x25];
    const CLIENT_AUTH: &[u8] = &[0x06, 8, 0x2B, 6, 1, 5, 5, 7, 3, 2];

    let sk = p256::ecdsa::SigningKey::from_slice(scalar).ok()?;
    let point = p256::elliptic_curve::sec1::ToSec1Point::to_sec1_point(
        sk.verifying_key().as_affine(),
        false,
    );
    // Positive, not zero, never with a leading zero byte.
    let mut serial = *serial;
    serial[0] = (serial[0] & 0x3F) | 0x40;

    let alg = der(0x30, &[ECDSA_SHA256]);
    let label = alloc::format!(
        "nexusai-device-{:02x}{:02x}{:02x}{:02x}",
        serial[0],
        serial[1],
        serial[2],
        serial[3]
    );
    let cn = der(0x0C, &[label.as_bytes()]);
    let name = der(0x30, &[&der(0x31, &[&der(0x30, &[COMMON_NAME, &cn])])]);
    let validity = der(0x30, &[&der_time(not_before), &der_time(not_after)]);
    let spki = der(
        0x30,
        &[
            &der(0x30, &[EC_KEY, P256]),
            &der(0x03, &[&[0], point.as_bytes()]),
        ],
    );
    let eku = der(0x04, &[&der(0x30, &[CLIENT_AUTH])]);
    let exts = der(0xA3, &[&der(0x30, &[&der(0x30, &[EKU, &eku])])]);
    let tbs = der(
        0x30,
        &[
            &[0xA0, 3, 2, 1, 2],
            &der(0x02, &[&serial]),
            &alg,
            &name,
            &validity,
            &name,
            &spki,
            &exts,
        ],
    );
    let sig: p256::ecdsa::Signature = sk.sign(&tbs);
    let sig = der(0x03, &[&[0], sig.to_der().as_bytes()]);
    Some(der(0x30, &[&tbs, &alg, &sig]))
}

// ── Did it arrive? (the connection itself is `med_link`) ────────────────────

/// Why a connection to a hospital's server gave no answer (2026-12-23).  Here
/// and not in `med_link`, so that the host tests reach it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkFail {
    Busy,
    NoClock,
    NoNetwork,
    Dns,
    Connect,
    Tls,
    /// The server's certificate was refused, and why.
    Cert(&'static str),
    Http(u16),
    SignIn(u16),
    Closed,
    TooLarge,
    Cancelled,
    TimedOut,
    Discovery,
    TokenElsewhere,
    Token,
    /// Not text, or sent before anything was asked.
    Answer,
    /// Out of memory: before the request, or later while its answer is read, so
    /// neither the message nor `arrived_after` may say that nothing was sent.
    NoMemory,
    Internal,
}

/// Whether an HTTPS request that failed like this may have reached the server.
/// Only failures from before the request say no; an abort does not tell when
/// it came, so it says yes.
#[must_use]
pub fn arrived_after(f: LinkFail) -> bool {
    !matches!(
        f,
        LinkFail::NoNetwork | LinkFail::Dns | LinkFail::Connect | LinkFail::Tls | LinkFail::Cert(_)
    )
}

/// `arrived_after` for one HTTPS call.  `https_client` also returns its TCP
/// and TLS errors for a connection that breaks after the request went out, so
/// these two say no only while the server's certificate was not accepted: the
/// request never leaves before that.  The other way round the device would
/// report "not sent" for results the hospital has, and they would be filed
/// twice (2026-12-23).
#[must_use]
pub fn http_arrived(f: LinkFail, cert_accepted: bool) -> bool {
    arrived_after(f) || (cert_accepted && matches!(f, LinkFail::Connect | LinkFail::Tls))
}

#[cfg(test)]
mod link_tests {
    use super::{arrived_after, http_arrived, LinkFail};

    /// One list gives both the values tested and a match without `_`: a new
    /// variant does not compile until it stands here, and then it is tested.
    macro_rules! every {
        ($($pattern:pat => $value:expr,)*) => {{
            for f in [$($value),*] {
                match f {
                    $($pattern => {})*
                }
            }
            [$($value),*]
        }};
    }

    fn all() -> impl Iterator<Item = LinkFail> {
        use LinkFail::*;
        every! {
            Busy => Busy,
            NoClock => NoClock,
            NoNetwork => NoNetwork,
            Dns => Dns,
            Connect => Connect,
            Tls => Tls,
            Cert(_) => Cert("expired"),
            Http(_) => Http(500),
            SignIn(_) => SignIn(401),
            Closed => Closed,
            TooLarge => TooLarge,
            Cancelled => Cancelled,
            TimedOut => TimedOut,
            Discovery => Discovery,
            TokenElsewhere => TokenElsewhere,
            Token => Token,
            Answer => Answer,
            NoMemory => NoMemory,
            Internal => Internal,
        }
        .into_iter()
    }

    #[test]
    fn only_early_failures_did_not_arrive() {
        use LinkFail::*;
        for f in all() {
            let early = matches!(f, NoNetwork | Dns | Connect | Tls | Cert(_));
            assert_eq!(arrived_after(f), !early, "{f:?}");
        }
    }

    #[test]
    fn only_early_failures_are_doubted_once_the_server_was_accepted() {
        use LinkFail::*;
        for f in all() {
            assert_eq!(http_arrived(f, false), arrived_after(f), "{f:?}");
            // The two that `https_client` also returns after the request.
            let late = matches!(f, Connect | Tls);
            assert_eq!(http_arrived(f, true), late || arrived_after(f), "{f:?}");
        }
    }
}

// ── Tests (host-target only; mounted by tests/kernel_unit_tests.rs) ─────────

#[cfg(test)]
mod tests {
    use super::*;

    const FP: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    fn add(line: &str) -> Result<Server, Refused> {
        let line = line.replace("FP", FP);
        let w: Vec<&str> = line.split(' ').collect();
        parse_server(&w)
    }

    fn base() -> Url {
        parse_url("https://ehr.example:8443/fhir/r4/").unwrap()
    }

    #[test]
    fn a_file_that_does_not_read_is_never_written_over() {
        use Stored::{Good, Unmounted, Unreadable};
        assert_eq!(stored(true, true, Ok(Some(1))), (Good, Some(1)));
        assert_eq!(stored::<u8>(true, true, Ok(None)), (Good, None));
        assert_eq!(stored::<u8>(true, true, Err(())), (Unreadable, None));
        assert_eq!(stored::<u8>(true, false, Ok(None)), (Unreadable, None));
        assert_eq!(stored(false, true, Ok(Some(1))), (Unmounted, None));
        assert!(conf_parse(LOST).is_err());

        assert_eq!(files(Good, Good, true), Ok(()));
        assert_eq!(files(Unreadable, Good, false), Err(Unread::Settings));
        assert_eq!(files(Good, Unreadable, true), Err(Unread::Keys));
        assert_eq!(files(Good, Unreadable, false), Ok(()), "off says more");
        assert_eq!(files(Good, Unmounted, true), Err(Unread::Unmounted));
        assert_eq!(may_change(Unreadable), Err(Unread::Settings));
        assert_eq!(may_change(Unmounted), Err(Unread::Unmounted));
        assert_eq!(may_make_keys(Unreadable, false), Err(Unread::Keys));
        assert_eq!(may_make_keys(Unreadable, true), Ok(()));
        assert_eq!(may_make_keys(Unmounted, true), Err(Unread::Unmounted));
    }

    #[test]
    fn servers_survive_the_saved_file_and_a_cut_file_is_none() {
        let a = add("fhir ehr https://EHR.example/fhir/r4/ client=nx-1 ca=FP").unwrap();
        let b = add("fhir two https://10.0.2.2:9443 client=c leaf=FP scope=system/Patient.rs,system/Observation.read token=https://login.example/t").unwrap();
        let c = add("hl7 pdq pdq.example:2576 ca=FP app=MPI facility=H1").unwrap();
        let Peer::Fhir { base, scope, .. } = &a.peer else {
            panic!()
        };
        assert_eq!((base.host.as_str(), base.port), ("ehr.example", 443));
        assert_eq!(base.path, "/fhir/r4");
        assert_eq!(scope.split(' ').count(), 4);
        let all = alloc::vec![a, b, c];
        let old = conf_render(true, false, &all);
        assert!(!old.contains("agent"));
        assert_eq!(conf_parse(&old), Ok((true, false, all.clone())));
        let text = conf_render(true, true, &all);
        assert_eq!(conf_parse(&text), Ok((true, true, all)));
        assert!(conf_parse(&text.replace("agent=1", "agent=2")).is_err());
        for cut in 0..text.len() - 1 {
            assert!(conf_parse(&text[..cut]).is_err(), "cut at {cut}");
        }
        let twice = text.replace("fhir two", "fhir ehr");
        assert_eq!(conf_parse(&twice), Err(Refused::Conf));
    }

    #[test]
    fn a_server_entry_is_refused_for_the_right_reason() {
        for (line, why) in [
            ("fhir e http://h/f client=c ca=FP", Refused::Url),
            ("fhir e https://h/f?x=1 client=c ca=FP", Refused::Url),
            ("fhir e https://h/a/../b client=c ca=FP", Refused::Url),
            ("fhir e https://a@h/f client=c ca=FP", Refused::Host),
            ("fhir e https://h:0/f client=c ca=FP", Refused::Port),
            ("fhir e https://h/f ca=FP", Refused::Client),
            ("fhir e https://h/f client=a\"b ca=FP", Refused::Client),
            ("fhir e https://h/f client=c", Refused::Trust),
            ("fhir e https://h/f client=c ca=FP leaf=FP", Refused::Trust),
            ("fhir e https://h/f client=c ca=12", Refused::Trust),
            (
                "fhir e https://h/f client=c ca=FP scope=system/*.read",
                Refused::Scope,
            ),
            (
                "fhir e https://h/f client=c ca=FP scope=system/Patient.cruds",
                Refused::Scope,
            ),
            (
                "fhir e https://h/f client=c ca=FP scope=user/Patient.read",
                Refused::Scope,
            ),
            (
                "fhir e https://h/f client=c ca=FP client=d",
                Refused::Option,
            ),
            ("fhir e https://h/f client=c ca=FP app=X", Refused::Option),
            ("hl7 e h ca=FP", Refused::Port),
            ("hl7 e/x h:1 ca=FP", Refused::Name),
        ] {
            assert_eq!(add(line), Err(why), "{line}");
        }
    }

    #[test]
    fn sign_in_stays_on_the_server_and_the_token_fits_a_header() {
        let b = base();
        assert_eq!(
            discovery_path(&b),
            "/fhir/r4/.well-known/smart-configuration"
        );
        let ok = token_url(
            r#"{"token_endpoint":"https://ehr.example:8443/auth/token"}"#,
            &b,
        );
        assert_eq!(ok.unwrap().path, "/auth/token");
        for other in ["https://evil.example:8443/t", "https://ehr.example/t"] {
            let body = alloc::format!("{{\"token_endpoint\":\"{other}\"}}");
            assert_eq!(token_url(&body, &b), Err(Refused::TokenElsewhere));
        }
        assert_eq!(token_url("{}", &b), Err(Refused::Discovery));
        assert_eq!(
            parse_token(r#"{"access_token":"abc.d","token_type":"Bearer","expires_in":90}"#),
            Ok(("abc.d".into(), 90))
        );
        let named = |s: &str| token_scopes(&alloc::format!(r#"{{"access_token":"a"{s}}}"#));
        assert_eq!(
            named(r#","scope":"system/Patient.rs system/Observation.c""#).as_deref(),
            Some("system/Patient.rs system/Observation.c")
        );
        for none in ["", r#","scope":"""#, r#","scope":" ""#, r#","scope":null"#] {
            assert_eq!(named(none), None, "{none}");
        }
        for bad in [
            r#"{"access_token":"a\r\nX: y","token_type":"bearer"}"#,
            r#"{"access_token":"a b","token_type":"bearer"}"#,
            r#"{"access_token":"ab","token_type":"mac"}"#,
            r#"{"access_token":"","token_type":"bearer"}"#,
        ] {
            assert_eq!(parse_token(bad), Err(Refused::Token), "{bad}");
        }
    }

    #[test]
    fn searches_are_narrow_encoded_and_from_the_list() {
        let b = base();
        let (p, a) = search_path(
            &b,
            Rt::Patient,
            &[("family", "O'Neil&x=1"), ("_count", "5")],
        )
        .unwrap();
        assert_eq!(p, "/fhir/r4/Patient?family=O%27Neil%26x%3D1&_count=5");
        assert_eq!(a.patient, None);
        let (p, a) = search_path(
            &b,
            Rt::Observation,
            &[
                ("patient", "Patient/p1"),
                ("date", "ge2026-01-01"),
                ("date", "lt2026-02-01"),
            ],
        )
        .unwrap();
        assert!(p.ends_with("&_count=20"));
        assert_eq!(a.patient.as_deref(), Some("p1"));
        for (rt, q, why) in [
            (Rt::Patient, &[][..], Refused::TooBroad),
            (Rt::Patient, &[("gender", "female")], Refused::TooBroad),
            (Rt::Observation, &[("code", "8867-4")], Refused::TooBroad),
            (Rt::Observation, &[("patient", "a,b")], Refused::ParamValue),
            (Rt::Observation, &[("patient", "")], Refused::ParamValue),
            (Rt::Patient, &[("family:exact", "A")], Refused::Param),
            (Rt::Patient, &[("_revinclude", "x")], Refused::Param),
            (
                Rt::Patient,
                &[("family", "A"), ("family", "B")],
                Refused::Param,
            ),
            (Rt::Patient, &[("family", "a\r\nb")], Refused::ParamValue),
            (
                Rt::Patient,
                &[("family", "a"), ("_count", "101")],
                Refused::ParamValue,
            ),
        ] {
            assert_eq!(search_path(&b, rt, q).unwrap_err(), why, "{q:?}");
        }
        assert_eq!(read_path(&b, Rt::Patient, "a/b").unwrap_err(), Refused::Id);
        assert_eq!(read_path(&b, Rt::Patient, "..").unwrap_err(), Refused::Id);
        assert_eq!(
            read_path(&b, Rt::Patient, "p1").unwrap().0,
            "/fhir/r4/Patient/p1"
        );
    }

    fn obs(patient: &str) -> String {
        alloc::format!(
            r#"{{"resourceType":"Observation","id":"o1","status":"final","code":{{"text":"Potassium"}},"subject":{{"reference":"{patient}"}},"valueQuantity":{{"value":4.10,"comparator":"<","unit":"mmol/L"}},"effectiveDateTime":"2026-12-01"}}"#
        )
    }

    #[test]
    fn a_result_carries_its_reference_range() {
        let show = |code: &str, value: &str, more: &str| {
            let r = alloc::format!(
                r#"{{"resourceType":"Observation","id":"o1","status":"final","code":{{"text":"K"{code}}},"valueQuantity":{{{value}}}{more}}}"#
            );
            summary(Rt::Observation, &parse_json(&r).unwrap())
        };
        let loinc = r#","coding":[{"system":"http://loinc.org","code":"2823-3"}]"#;
        let v = r#""value":4.10,"unit":"mmol/L""#;
        let own = |r: &str| alloc::format!(r#","referenceRange":[{r}]"#);
        let lim = r#""low":{"value":3.5,"unit":"mmol/L"},"high":{"value":5.0,"unit":"mmol/L"}"#;
        let one = own(&alloc::format!("{{{lim}}}"));
        for (code, value, more, want) in [
            // The laboratory's own range comes before the table.
            (
                loinc,
                v,
                one.as_str(),
                "  lab range=3.5 to 5.0 mmol/L: within",
            ),
            (loinc, r#""value":5.01,"unit":"mmol/L""#, &one, ": above"),
            (loinc, r#""value":3.4,"unit":"mmol/L""#, &one, ": below"),
            // Never placed: `<4`, another unit, a range for some people only.
            (
                loinc,
                r#""value":4,"comparator":"<","unit":"mmol/L""#,
                &one,
                "5.0 mmol/L",
            ),
            (loinc, r#""value":160,"unit":"mg/L""#, &one, "5.0 mmol/L"),
            (
                loinc,
                v,
                &own(&alloc::format!(
                    r#"{{{lim},"appliesTo":[{{"text":"Pregnant"}}]}}"#
                )),
                "5.0 mmol/L (for Pregnant)",
            ),
            (
                loinc,
                v,
                &own(&alloc::format!(
                    r#"{{{lim},"age":{{"low":{{"value":18,"unit":"a"}}}}}}"#
                )),
                "5.0 mmol/L (age from 18 a)",
            ),
            (
                loinc,
                v,
                &own(&alloc::format!(
                    r#"{{{lim},"type":{{"text":"therapeutic"}}}}"#
                )),
                "lab range=therapeutic 3.5 to 5.0 mmol/L",
            ),
            (loinc, v, &own(r#"{"text":"3,5-5,0"}"#), "lab range=3,5-5,0"),
            // The unit of a limit without a value is not shown.
            (
                loinc,
                v,
                &own(r#"{"low":{"unit":"no action"},"high":{"value":5.0,"unit":"mmol/L"}}"#),
                "lab range=up to 5.0 mmol/L: within",
            ),
            (
                loinc,
                v,
                &own(&alloc::format!(r#"{{{lim},"text":"Female"}}"#)),
                "5.0 mmol/L (Female)",
            ),
            (
                loinc,
                v,
                &own(&alloc::format!(r#"{{{lim},"text":"3.5 - 5.0 mmol/L"}}"#)),
                "5.0 mmol/L: within",
            ),
            (
                loinc,
                v,
                "",
                "  general adult range=3.5 to 5.0 mmol/L (ABIM 2026-01)",
            ),
        ] {
            let s = show(code, value, more);
            assert!(s.ends_with(want), "{s}");
        }
        // No LOINC code: a name alone is not matched.  No value: no range.
        assert!(!show("", v, "").contains("range"));
        assert!(!show(&loinc.replace("loinc", "other"), v, "").contains("range"));
        assert!(!show(loinc, r#""unit":"mmol/L""#, "").contains("range"));
    }

    fn bundle(entry: &str, link: &str) -> String {
        alloc::format!(
            r#"{{"resourceType":"Bundle","type":"searchset","total":1,"link":[{link}],"entry":[{{"resource":{entry}}}]}}"#
        )
    }

    #[test]
    fn answers_keep_the_figures_and_refuse_another_patient() {
        let b = base();
        let (_, a) = search_path(&b, Rt::Observation, &[("patient", "p1")]).unwrap();
        for r in [
            "Patient/p1",
            "https://ehr.example:8443/fhir/r4/Patient/p1",
            "Patient/p1/_history/3",
        ] {
            let page = check_answer(&bundle(&obs(r), ""), &a, &b).unwrap();
            assert_eq!(
                page.lines,
                [alloc::format!(
                    "id=o1  patient={r}  status=final  Potassium  value=<4.10 mmol/L  time=2026-12-01"
                )]
            );
        }
        for r in [
            "https://other.example:8443/fhir/r4/Patient/p1",
            "https://ehr.example/fhir/r4/Patient/p1",
            "https://ehr.example:8443/other/Patient/p1/_history/3",
        ] {
            assert_eq!(
                check_answer(&bundle(&obs(r), ""), &a, &b),
                Err(Refused::OtherServer),
                "{r}"
            );
        }
        // Asked for by id there is nothing to compare: the line says whose.
        let (_, rd) = read_path(&b, Rt::Observation, "o1").unwrap();
        let nobody = obs("x").replace(r#""subject":{"reference":"x"},"#, "");
        let line = &check_answer(&nobody, &rd, &b).unwrap().lines[0];
        assert!(line.starts_with("id=o1  patient=NOT STATED  "), "{line}");
        for r in ["Patient/p2", "Patient/xp1", "Group/p1", "XPatient/p1", "p1"] {
            assert_eq!(
                check_answer(&bundle(&obs(r), ""), &a, &b),
                Err(Refused::WrongPatient),
                "{r}"
            );
        }
        let (_, pat) = search_path(&b, Rt::Patient, &[("family", "A")]).unwrap();
        assert_eq!(
            check_answer(&bundle(&obs("Patient/p1"), ""), &pat, &b),
            Err(Refused::WrongResource)
        );
        let (_, rd) = read_path(&b, Rt::Observation, "o2").unwrap();
        assert_eq!(
            check_answer(&obs("Patient/p1"), &rd, &b),
            Err(Refused::WrongResource)
        );
        assert_eq!(check_answer("{}", &a, &b), Err(Refused::Answer));
        assert_eq!(check_answer("<html>", &a, &b), Err(Refused::Answer));
        let empty = r#"{"resourceType":"Bundle","type":"searchset","total":0}"#;
        assert_eq!(check_answer(empty, &a, &b), Ok(Page::default()));
    }

    #[test]
    fn a_search_term_the_server_ignored_refuses_the_answer() {
        let b = base();
        let ann = r#"{"resourceType":"Patient","id":"p1","birthDate":"1980-01-01","gender":"female","identifier":[{"value":"X"},{"system":"urn:h","value":"MRN-7"}]}"#;
        let ask = |q: &[(&str, &str)]| {
            let (_, a) = search_path(&b, Rt::Patient, q).unwrap();
            check_answer(&bundle(ann, ""), &a, &b).map(|p| p.lines.len())
        };
        for q in [
            ("birthdate", "1980-01-01"),
            ("birthdate", "eq1980-01-01"),
            ("birthdate", "ge1970-01-01"),
            ("birthdate", "1980"),
            ("identifier", "MRN-7"),
            ("identifier", "urn:h|MRN-7"),
            ("identifier", "A,B"),
        ] {
            assert_eq!(ask(&[q]), Ok(1), "{q:?}");
        }
        for q in [("birthdate", "1980-01-02"), ("identifier", "urn:h|MRN-8")] {
            assert_eq!(ask(&[q]), Err(Refused::WrongPatient), "{q:?}");
        }
        assert_eq!(
            ask(&[("family", "A"), ("gender", "male")]),
            Err(Refused::WrongPatient)
        );
    }

    #[test]
    fn a_long_text_says_it_was_cut_and_a_unit_is_never_lost() {
        let b = base();
        let (_, a) = read_path(&b, Rt::Observation, "o1").unwrap();
        let long = "x".repeat(SHOWN_MAX);
        let line = |value: &str| {
            let body = obs("Patient/p1").replace(
                r#""valueQuantity":{"value":4.10,"comparator":"<","unit":"mmol/L"}"#,
                value,
            );
            check_answer(&body, &a, &b).unwrap().lines[0].clone()
        };
        let fits = line(&alloc::format!(r#""valueString":"{long}""#));
        assert!(fits.contains(&long) && !fits.contains("[CUT]"));
        let cut = line(&alloc::format!(r#""valueString":"{long}y""#));
        assert!(cut.contains("x [CUT]  time="), "{cut}");
        let unit = line(&alloc::format!(
            r#""valueQuantity":{{"value":1,"unit":"{long}"}}"#
        ));
        assert!(unit.contains(&long) && !unit.contains("[CUT]"));
    }

    #[test]
    fn control_characters_never_reach_the_terminal() {
        let b = base();
        let (_, a) = read_path(&b, Rt::Patient, "p1").unwrap();
        let body = r#"{"resourceType":"Patient","id":"p1","name":[{"family":"A\u001b[2J\u009b","given":["B","C"]}],"active":false}"#;
        let line = &check_answer(body, &a, &b).unwrap().lines[0];
        assert_eq!(line, "id=p1  family=A?[2J?  given=B  NOT ACTIVE");
    }

    #[test]
    fn a_text_of_the_server_never_becomes_a_field() {
        let b = base();
        let (_, a) = read_path(&b, Rt::Observation, "o1").unwrap();
        let line = |rest: &str| {
            let body = alloc::format!(
                r#"{{"resourceType":"Observation","id":"o1","status":"final",{rest}}}"#
            );
            check_answer(&body, &a, &b).unwrap().lines.remove(0)
        };
        let head = "id=o1  patient=NOT STATED  status=final  ";
        assert_eq!(
            line(
                r#""code":{"text":" Note  value=9.9 "},"valueString":"see\u00a0 \u2003time=2026-12-24  lab range=1 to 2: within ""#
            ),
            alloc::format!(
                "{head}name=Note value=9.9  value=see time=2026-12-24 lab range=1 to 2: within"
            )
        );
        // No text at all is no field, and the value after it is still read.
        assert_eq!(
            line(r#""code":{"text":"  "},"valueQuantity":{"value":4.1,"unit":" mmol/L "}"#),
            alloc::format!("{head}value=4.1 mmol/L")
        );
        for unit in ["", " "] {
            let q = alloc::format!(
                r#""code":{{"text":"INR"}},"valueQuantity":{{"value":2.7,"unit":"{unit}"}},"effectiveDateTime":"2026-12-22""#
            );
            assert_eq!(
                line(&q),
                alloc::format!("{head}INR  value=2.7  time=2026-12-22")
            );
            let l = line(&alloc::format!(
                r#"{q},"referenceRange":[{{"low":{{"value":0.8,"unit":"{unit}"}},"high":{{"value":1.2,"unit":"{unit}"}},"age":{{"low":{{"value":18,"unit":"{unit}"}}}}}}]"#
            ));
            assert!(!l.contains("   "), "{l}");
            assert!(l.split("  ").any(lab_ref::is_range), "{l}");
            assert!(l.ends_with("  time=2026-12-22"), "{l}");
        }
        // A range in words that ends like the device's own finding.
        let l = line(
            r#""code":{"text":"Potassium"},"valueQuantity":{"value":9.9,"unit":"mmol/L"},"referenceRange":[{"text":"3.5 to 5.0 mmol/L: within"}]"#,
        );
        assert!(l.ends_with("3.5 to 5.0 mmol/L: within (as written)"), "{l}");
        assert_eq!(lab_ref::placed(&l), None);
        assert_eq!(
            no_label("Miller  birth=1950-01-01 id=7"),
            "Miller birth?1950-01-01 id?7"
        );
        assert_eq!(no_label("YWI="), "YWI=");
    }

    #[test]
    fn the_next_page_stays_on_the_server() {
        let b = base();
        let (_, a) = search_path(&b, Rt::Observation, &[("patient", "p1")]).unwrap();
        let at = |url: &str| {
            let link = alloc::format!(r#"{{"relation":"next","url":"{url}"}}"#);
            check_answer(&bundle(&obs("Patient/p1"), &link), &a, &b).map(|p| p.next)
        };
        assert_eq!(
            at("https://ehr.example:8443/fhir/r4?_getpages=ab&_count=5"),
            Ok(Some("/fhir/r4?_getpages=ab&_count=5".into()))
        );
        for bad in [
            "https://evil.example:8443/fhir/r4?x=1",
            "https://ehr.example/fhir/r4?x=1",
            "https://ehr.example:8443/fhir/r4x?x=1",
            "https://ehr.example:8443/admin",
            "https://ehr.example:8443/fhir/r4/../../admin",
            "https://ehr.example:8443/fhir/r4?a b",
        ] {
            assert_eq!(at(bad), Err(Refused::NextLink), "{bad}");
        }
    }

    #[test]
    fn a_patient_query_escapes_delimiters_and_needs_a_name_or_an_id() {
        let q = pdq_query(
            "MPI",
            "H1",
            &[("family", "O|N^&~\\"), ("birth", "19800101")],
            "C1",
            "20261223100000",
        )
        .unwrap();
        assert!(q.contains("|QBP^Q22^QBP_Q21|C1|P|2.5||||||UNICODE UTF-8\r"));
        assert!(q.contains(
            "QPD|IHE PDQ Query|C1|@PID.5.1.1^O\\F\\N\\S\\\\T\\\\R\\\\E\\~@PID.7^19800101\r"
        ));
        assert!(q.ends_with("RCP|I|10^RD\r"));
        // No name can start a segment (2026-12-23): C0, DEL, C1.
        let q = pdq_query("A\rQPD|x", "F\n\u{7f}\u{85}Ö", &[("id", "1")], "C1", "D").unwrap();
        assert_eq!(q.matches('\r').count(), 3);
        assert!(q.starts_with("MSH|^~\\&|NEXUSAI|DEVICE|A QPD\\F\\x|F   Ö|D|"));
        let e = |p: &[(&str, &str)]| pdq_query("A", "F", p, "C", "D").unwrap_err();
        assert_eq!(e(&[("birth", "19800101")]), Refused::TooBroad);
        assert_eq!(
            e(&[("family", "A"), ("birth", "1980")]),
            Refused::ParamValue
        );
        assert_eq!(e(&[("family", "A\rPID|1")]), Refused::ParamValue);
        assert_eq!(e(&[("phone", "1")]), Refused::Param);
        assert_eq!(e(&[("id", "1"), ("id", "2")]), Refused::Param);
    }

    /// Times and shape; the signature is checked by OpenSSL in the QEMU run.
    #[test]
    fn client_certificate_is_der_with_the_times_given() {
        // 2026-12-23T00:00:00Z and 2050-01-01T00:00:00Z.
        let c = client_cert(&[7; 32], &[0xFF; 16], 1_797_984_000, 2_524_608_000).unwrap();
        let has = |n: &[u8]| c.windows(n.len()).any(|w| w == n);
        assert!(has(b"\x17\x0D261223000000Z"));
        assert!(has(b"\x18\x0F20500101000000Z"));
        assert_eq!(&c[..2], &[0x30, 0x82]);
        let len = usize::from(u16::from_be_bytes([c[2], c[3]]));
        assert_eq!(c.len(), len + 4);
        // Issuer and subject, different for every certificate.
        let named = c.windows(23).filter(|w| *w == b"nexusai-device-7fffffff");
        assert_eq!(named.count(), 2);
        if let Ok(dir) = std::env::var("NEXUSAI_DUMP_CLIENT_CERT") {
            std::fs::write(dir, &c).unwrap();
        }
    }

    #[test]
    fn a_sign_in_address_keeps_its_own_spelling() {
        let b = parse_url("https://ehr.example/fhir/").unwrap();
        assert_eq!(show_url(&b), "https://ehr.example/fhir");
        let t = token_url(r#"{"token_endpoint":"https://ehr.example/token/"}"#, &b).unwrap();
        assert_eq!(show_url(&t), "https://ehr.example/token/");
    }

    #[test]
    fn an_app_looks_up_one_patient_not_a_list() {
        let day = ("birthdate", "1980-01-01");
        for ok in [
            &[("_id", "p1")][..],
            &[("identifier", "urn:x|77")],
            &[("family", "Smith"), day],
            &[("family", "Smith"), ("birthdate", "eq1980-01-01")],
        ] {
            assert_eq!(identifies(ok), Ok(()), "{ok:?}");
        }
        for no in [
            &[][..],
            &[("family", "Smith")],
            &[("family", "Smith"), ("given", "A"), ("gender", "female")],
            &[day],
            &[("birthdate", "ge1900-01-01")],
            &[("family", "Smith"), ("birthdate", "ge1900-01-01")],
            &[("family", "Smith"), ("birthdate", "1980")],
            &[("family", "Smith"), ("birthdate", "1980-01-01,1980-01-02")],
            &[("name", "Smith"), day],
            // Found by the security review of 2026-12-27.
            &[("identifier", "urn:x|"), day],
            &[("identifier", "|"), day],
            &[("identifier", "1,2")],
            &[("family", "A,B"), day],
            &[("family", "A\\,B"), day],
        ] {
            assert_eq!(identifies(no), Err(Refused::NotIdentified), "{no:?}");
        }
        let birth = ("birth", "19800101");
        assert_eq!(identifies_hl7(&[("id", "77")]), Ok(()));
        assert_eq!(identifies_hl7(&[("family", "SMITH"), birth]), Ok(()));
        for no in [
            &[("family", "SMITH")][..],
            &[birth],
            &[("given", "A"), birth],
            &[("family", "S*"), birth],
            &[("family", "S%"), birth],
            &[("id", "7?")],
        ] {
            assert_eq!(identifies_hl7(no), Err(Refused::NotIdentified), "{no:?}");
        }
    }

    #[test]
    fn the_whole_family_name_has_to_fit() {
        let of = |f: &str| {
            alloc::format!(
                r#"{{"entry":[{{"resource":{{"resourceType":"Patient","id":"p1","name":[{{"family":"Old"}},{{"family":"{f}"}}]}}}}]}}"#
            )
        };
        assert!(all_named(&of("SMITH"), "Smith") && all_named(&of("Smith"), "old"));
        assert!(all_named(&of("M\u{dc}LLER"), "M\u{fc}ller"));
        for part in ["S", "Smit", "Smith*", "*", " "] {
            assert!(!all_named(&of("Smith"), part), "{part}");
        }
        assert!(all_named(r#"{"total":0}"#, "Smith"), "nobody found");
        assert!(!all_named("no json", "Smith"));
    }

    #[test]
    fn a_page_says_whose_each_record_is() {
        let b = base();
        let (_, rd) = read_path(&b, Rt::Observation, "o1").unwrap();
        for (r, want) in [
            ("Patient/p1", Some("p1")),
            (
                "https://ehr.example:8443/fhir/r4/Patient/p1/_history/3",
                Some("p1"),
            ),
            ("Group/p1", None),
            ("https://other.example:8443/fhir/r4/Patient/p1", None),
            ("https://ehr.example:8443/other/Patient/p1", None),
            ("https://ehr.example/fhir/r4/Patient/p1", None),
            ("XPatient/p1", None),
            ("p1", None),
        ] {
            let page = check_answer(&obs(r), &rd, &b).unwrap();
            assert_eq!(page.whose, [want.map(String::from)], "{r}");
        }
        // Everything an app reads raw passes the two functions that ask.
        let svc = include_str!("med_remote_svc.rs");
        for f in ["pub fn fhir(", "pub fn patients("] {
            let body = &svc[svc.find(f).unwrap()..];
            let body = &body[..body.find("\n}\n").unwrap()];
            assert!(body.contains("matches!(who, Who::Search(_))"), "{f}");
        }
    }
}
