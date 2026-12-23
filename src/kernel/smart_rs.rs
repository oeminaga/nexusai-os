//! Access tokens from a hospital's SMART authorization server: the rules
//! (2026-12-23).  Pure leaf: no clock, no I/O, no signature code (the
//! caller passes that in).  The glue is `smart_rs_svc`.
//!
//! The device is a resource server only.  The hospital's server signs
//! people in and issues tokens; this file says where that server is
//! (`discovery`), who must bring a token (`gate`) and whether a token is
//! good (`check_token`).  A token never widens what the client certificate
//! allows: `https.rs` has checked that before anything here runs.
//!
//! Design: `docs/superpowers/specs/2026-12-23-smart-app-launch-design.md`.
//! Standards read: RFC 7515, 7519, 8705, 9068; SMART App Launch 2.x.  Where
//! this file is stricter than they are, the reason is at the check.

use alloc::string::String;
use alloc::vec::Vec;

use super::smart_json::{self, Value};

// -- limits ----------------------------------------------------------------

pub const CONF_MAX: usize = 32 * 1024;
pub const TOKEN_MAX: usize = 8 * 1024;
/// Seconds the device's and the hospital's clocks may differ.
const CLOCK_TOLERANCE: i64 = 60;
const ADDRESS_MAX: usize = 256;
const KEYS_MAX: usize = 4;
const CLIENTS_MAX: usize = 16;
const CERTS_MAX: usize = 4;
const CLIENT_ID_MAX: usize = 64;
const KID_MAX: usize = 128;
const SEQ_MAX: i64 = 1 << 53;
const ML_DSA_65_PUB: usize = 1952;
/// Same floor as `x509_chain` (KEYS-1, 2026-09-29).
const RSA_BITS: core::ops::RangeInclusive<usize> = 2048..=4096;

/// What the file may promise.  Left out on purpose: `permission-patient` (a
/// read cannot be limited to one patient), every `context-*` (the launch
/// patient would have to be an id on THIS server), `sso-openid-connect` (it
/// needs a key address the file does not hold) and `client-public` (these
/// apps hold a certificate, so they can keep a secret).
const CAPABILITIES: [&str; 9] = [
    "launch-standalone",
    "launch-ehr",
    "authorize-post",
    "client-confidential-symmetric",
    "client-confidential-asymmetric",
    "permission-user",
    "permission-offline",
    "permission-v1",
    "permission-v2",
];
const GRANTS: [&str; 2] = ["authorization_code", "client_credentials"];

// -- the settings file -----------------------------------------------------

/// Signature algorithms accepted on a token, and nothing else.  The three
/// classical ones are a scoped exception to the post-quantum default (owner
/// decision 2026-12-23, `CRYPTO_MODULE_STATEMENT.md`): hospital servers sign
/// with them.  TLS and the client certificate stay post-quantum, so a forged
/// token alone opens nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alg {
    Rs256,
    Rs384,
    Es384,
    MlDsa65,
}

impl Alg {
    fn from_name(s: &str) -> Option<Alg> {
        Some(match s {
            "RS256" => Alg::Rs256,
            "RS384" => Alg::Rs384,
            "ES384" => Alg::Es384,
            "ML-DSA-65" => Alg::MlDsa65,
            _ => return None,
        })
    }
}

pub enum PubKey {
    Rsa { n: Vec<u8>, e: Vec<u8> },
    P384 { x: [u8; 48], y: [u8; 48] },
    MlDsa65(Vec<u8>),
}

pub struct Key {
    pub kid: String,
    pub alg: Alg,
    pub key: PubKey,
}

pub struct Client {
    pub id: String,
    /// SHA-256 of each client certificate, the value `x5t#S256` uses.
    pub certs: Vec<[u8; 32]>,
}

pub struct Conf {
    pub seq: u64,
    /// The audience a token must name.  Never the request's `Host` header.
    pub base_url: String,
    pub issuer: String,
    pub authorization_endpoint: Option<String>,
    pub token_endpoint: String,
    pub capabilities: Vec<String>,
    pub grants: Vec<String>,
    pub max_token_seconds: u32,
    pub keys: Vec<Key>,
    pub clients: Vec<Client>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfError {
    Json,
    Format,
    Field,
    Address,
    Capability,
    Number,
    SigningKey,
    Client,
    Certificate,
    Seq,
}

impl ConfError {
    pub fn code(&self) -> &'static str {
        match self {
            ConfError::Json => "SM01",
            ConfError::Format => "SM02",
            ConfError::Field => "SM03",
            ConfError::Address => "SM04",
            ConfError::Capability => "SM05",
            ConfError::Number => "SM06",
            ConfError::SigningKey => "SM07",
            ConfError::Client => "SM08",
            ConfError::Certificate => "SM09",
            ConfError::Seq => "SM10",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            ConfError::Json => "not one JSON object of at most 32 KiB, or a name is repeated",
            ConfError::Format => "\"format\" is not \"nxsmart/1\"",
            ConfError::Field => "an entry is missing or not known",
            ConfError::Address => {
                "an address is not https, has a character that is not allowed or is too long, or authorization_endpoint is missing"
            }
            ConfError::Capability => "a capability or grant is not supported, repeated or missing",
            // Not the entry's name: the logs withhold a line with "token" in it.
            ConfError::Number => "the longest lifetime is not a whole number of seconds from 60 to 3600",
            ConfError::SigningKey => {
                "1 to 4 signing keys are needed, each with its own kid: RS256 or RS384 (2048 to 4096 bits), ES384 or ML-DSA-65"
            }
            ConfError::Client => "1 to 16 clients are needed, each with its own id",
            ConfError::Certificate => {
                "each client needs 1 to 4 certificate fingerprints (SHA-256, hex) that no other client has"
            }
            ConfError::Seq => "\"seq\" is not a whole number up to 2^53, or is older than one installed before",
        }
    }
}

/// The members of `v` when it is an object holding only `names`.
fn only<'a>(v: &'a Value, names: &[&str]) -> Option<&'a Value> {
    let members = v.as_obj()?;
    members
        .iter()
        .all(|(k, _)| names.contains(&k.as_str()))
        .then_some(v)
}

fn address(v: &Value) -> Result<String, ConfError> {
    let s = v.as_str().ok_or(ConfError::Address)?;
    let rest = s.strip_prefix("https://").ok_or(ConfError::Address)?;
    let plain = rest
        .bytes()
        .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\' | b'?' | b'#'));
    if rest.is_empty() || rest.starts_with('/') || s.len() > ADDRESS_MAX || !plain {
        return Err(ConfError::Address);
    }
    Ok(s.into())
}

/// A list of distinct names from `allowed`.
fn names(v: &Value, allowed: &[&str]) -> Result<Vec<String>, ConfError> {
    let mut out: Vec<String> = Vec::new();
    for item in v.as_arr().ok_or(ConfError::Capability)? {
        let s = item.as_str().ok_or(ConfError::Capability)?;
        if !allowed.contains(&s) || out.iter().any(|o| o == s) {
            return Err(ConfError::Capability);
        }
        out.push(s.into());
    }
    Ok(out)
}

fn rsa_parts_ok(n: &[u8], e: &[u8]) -> bool {
    let (Some(&top), Some(&low)) = (n.first(), n.last()) else {
        return false;
    };
    let bits = (n.len() * 8).saturating_sub(top.leading_zeros() as usize);
    if top == 0 || low & 1 == 0 || !RSA_BITS.contains(&bits) {
        return false;
    }
    if e.is_empty() || e.len() > 4 || e.first() == Some(&0) {
        return false;
    }
    let exponent = e.iter().fold(0u32, |a, &b| (a << 8) | u32::from(b));
    exponent >= 3 && exponent & 1 == 1
}

fn signing_key(v: &Value) -> Option<Key> {
    let kid = v.get("kid")?.as_str()?;
    if kid.is_empty() || kid.len() > KID_MAX {
        return None;
    }
    let alg = Alg::from_name(v.get("alg")?.as_str()?)?;
    let bytes = |name: &str| base64url_decode(v.get(name)?.as_str()?.as_bytes());
    let key = match alg {
        Alg::Rs256 | Alg::Rs384 => {
            only(v, &["kid", "alg", "n", "e"])?;
            let (n, e) = (bytes("n")?, bytes("e")?);
            if !rsa_parts_ok(&n, &e) {
                return None;
            }
            PubKey::Rsa { n, e }
        }
        Alg::Es384 => {
            only(v, &["kid", "alg", "x", "y"])?;
            PubKey::P384 {
                x: bytes("x")?.try_into().ok()?,
                y: bytes("y")?.try_into().ok()?,
            }
        }
        Alg::MlDsa65 => {
            only(v, &["kid", "alg", "pub"])?;
            let p = bytes("pub")?;
            if p.len() != ML_DSA_65_PUB {
                return None;
            }
            PubKey::MlDsa65(p)
        }
    };
    Some(Key {
        kid: kid.into(),
        alg,
        key,
    })
}

fn fingerprint(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (o, pair) in out.iter_mut().zip(s.as_bytes().chunks_exact(2)) {
        *o = pair.iter().try_fold(0u8, |a, &c| {
            let digit = char::from(c).to_digit(16)?;
            Some((a << 4) | digit as u8)
        })?;
    }
    Some(out)
}

fn client_list(v: &Value) -> Result<Vec<Client>, ConfError> {
    let items = v.as_arr().ok_or(ConfError::Client)?;
    if items.is_empty() || items.len() > CLIENTS_MAX {
        return Err(ConfError::Client);
    }
    let mut out: Vec<Client> = Vec::new();
    for item in items {
        let item = only(item, &["id", "certs"]).ok_or(ConfError::Client)?;
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .ok_or(ConfError::Client)?;
        let certs = item.get("certs").ok_or(ConfError::Client)?;
        let id_ok = !id.is_empty()
            && id.len() <= CLIENT_ID_MAX
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if !id_ok || out.iter().any(|c| c.id == id) {
            return Err(ConfError::Client);
        }
        let list = certs.as_arr().ok_or(ConfError::Certificate)?;
        if list.is_empty() || list.len() > CERTS_MAX {
            return Err(ConfError::Certificate);
        }
        let mut client = Client {
            id: id.into(),
            certs: Vec::new(),
        };
        for c in list {
            let fp = c
                .as_str()
                .and_then(fingerprint)
                .ok_or(ConfError::Certificate)?;
            // One certificate, one client: a token is tied to its app
            // through this list.
            if client.certs.contains(&fp) || out.iter().any(|o| o.certs.contains(&fp)) {
                return Err(ConfError::Certificate);
            }
            client.certs.push(fp);
        }
        out.push(client);
    }
    Ok(out)
}

/// The highest `seq` ever installed, from the saved copies of that number
/// and the installed file's own.  `None` = something was saved and none of
/// it can be read, which must not count as "none yet": an old file, with a
/// key the hospital has withdrawn, could then come back.
pub fn highest_seq(copies: &[Result<Option<Vec<u8>>, ()>], installed: Option<u64>) -> Option<u64> {
    let read = |b: &Vec<u8>| core::str::from_utf8(b).ok()?.trim().parse().ok();
    let known = copies
        .iter()
        .filter_map(|c| c.as_ref().ok()?.as_ref().and_then(read))
        .chain(installed)
        .max();
    let nothing_saved = copies.iter().all(|c| matches!(c, Ok(None)));
    known.or(nothing_saved.then_some(0))
}

/// Read the settings file.  Anything not understood refuses all of it: a
/// file that half applies would be worse than none.
pub fn parse_conf(body: &[u8]) -> Result<Conf, ConfError> {
    if body.len() > CONF_MAX {
        return Err(ConfError::Json);
    }
    let v = smart_json::parse(body).map_err(|_| ConfError::Json)?;
    if v.as_obj().is_none() {
        return Err(ConfError::Json);
    }
    if v.get("format").and_then(Value::as_str) != Some("nxsmart/1") {
        return Err(ConfError::Format);
    }
    let v = only(
        &v,
        &[
            "format",
            "seq",
            "base_url",
            "issuer",
            "authorization_endpoint",
            "token_endpoint",
            "capabilities",
            "grants",
            "max_token_seconds",
            "keys",
            "clients",
        ],
    )
    .ok_or(ConfError::Field)?;
    let field = |name: &str| v.get(name).ok_or(ConfError::Field);

    let seq = field("seq")?
        .as_int()
        .filter(|n| (0..=SEQ_MAX).contains(n))
        .and_then(|n| u64::try_from(n).ok())
        .ok_or(ConfError::Seq)?;
    let base_url = address(field("base_url")?)?;
    // Only here: apps build `base_url + "/Patient"`.  Real issuers and
    // endpoints do end in a slash and must be kept as they are.
    if base_url.ends_with('/') {
        return Err(ConfError::Address);
    }
    let issuer = address(field("issuer")?)?;
    let token_endpoint = address(field("token_endpoint")?)?;
    let authorization_endpoint = v.get("authorization_endpoint").map(address).transpose()?;
    let capabilities = names(field("capabilities")?, &CAPABILITIES)?;
    let grants = names(field("grants")?, &GRANTS)?;
    let code_grant = grants.iter().any(|g| g == "authorization_code");
    let launches = capabilities.iter().any(|c| c.starts_with("launch-"));
    if grants.is_empty() || (launches && !code_grant) {
        return Err(ConfError::Capability);
    }
    if code_grant && authorization_endpoint.is_none() {
        return Err(ConfError::Address);
    }
    let max_token_seconds = field("max_token_seconds")?
        .as_int()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| (60..=3600).contains(n))
        .ok_or(ConfError::Number)?;

    let items = field("keys")?.as_arr().ok_or(ConfError::SigningKey)?;
    if items.is_empty() || items.len() > KEYS_MAX {
        return Err(ConfError::SigningKey);
    }
    let mut keys: Vec<Key> = Vec::new();
    for item in items {
        let key = signing_key(item).ok_or(ConfError::SigningKey)?;
        if keys.iter().any(|k| k.kid == key.kid) {
            return Err(ConfError::SigningKey);
        }
        keys.push(key);
    }
    let clients = client_list(field("clients")?)?;

    Ok(Conf {
        seq,
        base_url,
        issuer,
        authorization_endpoint,
        token_endpoint,
        capabilities,
        grants,
        max_token_seconds,
        keys,
        clients,
    })
}

impl Conf {
    /// The client this certificate belongs to.
    pub fn client_of(&self, cert: &[u8; 32]) -> Option<usize> {
        self.clients.iter().position(|c| c.certs.contains(cert))
    }
}

/// base64url without padding (RFC 7515 §2).  Strict: spare bits must be
/// zero, so one value has one spelling.
pub fn base64url_decode(s: &[u8]) -> Option<Vec<u8>> {
    if s.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 4 * 3 + 2);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in s {
        let six = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(six);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    (acc == 0).then_some(out)
}

// -- discovery -------------------------------------------------------------

/// `/.well-known/smart-configuration`.  Addresses and capability names
/// only: it is served without a client certificate.  Every string was
/// checked by `parse_conf` to need no JSON escape.
pub fn discovery(c: &Conf) -> Vec<u8> {
    fn list(out: &mut String, name: &str, items: &[String]) {
        out.push_str(",\"");
        out.push_str(name);
        out.push_str("\":[");
        for (i, item) in items.iter().enumerate() {
            out.push_str(if i == 0 { "\"" } else { ",\"" });
            out.push_str(item);
            out.push('"');
        }
        out.push(']');
    }
    let mut out = String::from("{\"token_endpoint\":\"");
    out.push_str(&c.token_endpoint);
    out.push('"');
    if let Some(a) = &c.authorization_endpoint {
        out.push_str(",\"authorization_endpoint\":\"");
        out.push_str(a);
        out.push('"');
    }
    list(&mut out, "grant_types_supported", &c.grants);
    list(&mut out, "capabilities", &c.capabilities);
    // SMART requires the member and forbids "plain".
    out.push_str(",\"code_challenge_methods_supported\":[\"S256\"]}");
    out.into_bytes()
}

// -- who needs a token -----------------------------------------------------

pub enum FileState<'a> {
    None,
    Valid(&'a Conf),
    /// The kernel's own copy is there and cannot be read.
    Damaged,
    /// The file system did not mount, so nobody can say whether a file is
    /// there and whom it names.
    Unknown,
}

pub enum Gate {
    /// The certificate alone decides, as before this feature.
    CertOnly,
    /// A token for this client (index into `Conf::clients`) is needed.
    Token(usize),
    Refuse(Reason),
}

/// The design's table "Who needs a token".  A client named in the file has
/// no way back to certificate-only access except an Admin removing the
/// file: switching SMART off refuses it.
pub fn gate(on: bool, only: bool, file: &FileState<'_>, cert: &[u8; 32]) -> Gate {
    let conf = match file {
        FileState::Damaged => return Gate::Refuse(Reason::Damaged),
        FileState::Unknown => return Gate::Refuse(Reason::Unknown),
        FileState::None if on => return Gate::Refuse(Reason::NoFile),
        FileState::None => return Gate::CertOnly,
        FileState::Valid(c) => c,
    };
    match (conf.client_of(cert), on) {
        (Some(_), false) => Gate::Refuse(Reason::Off),
        (Some(i), true) => Gate::Token(i),
        (None, true) if only => Gate::Refuse(Reason::NotListed),
        (None, _) => Gate::CertOnly,
    }
}

/// What the Admin reads after `medstream smart remove`.
pub fn removed_text(on: bool) -> &'static str {
    if on {
        "ok - SMART is on without a settings file: every remote patient read is refused until one is loaded or SMART is switched off"
    } else {
        "ok - the listed clients can read with only their certificate again"
    }
}

/// Why a request was refused.  The name goes to the audit row and the
/// console; the reply never carries it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Off,
    NotListed,
    NoFile,
    Damaged,
    Unknown,
    NoClock,
    NoToken,
    Malformed,
    Alg,
    Key,
    Signature,
    Issuer,
    Audience,
    Time,
    Client,
    Binding,
    Scope,
}

impl Reason {
    /// Audit resource; a fixed word, never anything from a request.
    pub fn resource(self) -> &'static str {
        match self {
            Reason::Off => "fhir/smart/off",
            Reason::NotListed => "fhir/smart/not-listed",
            Reason::NoFile => "fhir/smart/no-file",
            Reason::Damaged => "fhir/smart/damaged",
            Reason::Unknown => "fhir/smart/unknown",
            Reason::NoClock => "fhir/smart/no-clock",
            // Not "no-token": the logs withhold a line with that word in it.
            Reason::NoToken => "fhir/smart/missing",
            Reason::Malformed => "fhir/smart/malformed",
            Reason::Alg => "fhir/smart/alg",
            Reason::Key => "fhir/smart/key",
            Reason::Signature => "fhir/smart/signature",
            Reason::Issuer => "fhir/smart/issuer",
            Reason::Audience => "fhir/smart/audience",
            Reason::Time => "fhir/smart/time",
            Reason::Client => "fhir/smart/client",
            Reason::Binding => "fhir/smart/binding",
            Reason::Scope => "fhir/smart/scope",
        }
    }

    pub fn status(self) -> u16 {
        match self {
            Reason::Off | Reason::NotListed | Reason::Scope => 403,
            Reason::NoFile | Reason::Damaged | Reason::Unknown | Reason::NoClock => 503,
            _ => 401,
        }
    }

    /// `WWW-Authenticate` (RFC 6750 §3), when a token would have helped.
    pub fn challenge(self) -> Option<&'static str> {
        match self {
            Reason::NoToken => Some("Bearer"),
            Reason::Scope => Some("Bearer error=\"insufficient_scope\""),
            _ if self.status() == 401 => Some("Bearer error=\"invalid_token\""),
            _ => None,
        }
    }
}

// -- the token -------------------------------------------------------------

/// The token of the one `Authorization: Bearer` header.  Two such headers
/// refuse the request: a proxy and this device could pick different ones.
pub fn bearer<'a>(headers: &[(&'a [u8], &'a [u8])]) -> Result<&'a [u8], Reason> {
    let mut found = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case(b"authorization"));
    let value = found.next().ok_or(Reason::NoToken)?.1.trim_ascii();
    if found.next().is_some() || value.is_empty() {
        return Err(Reason::Malformed);
    }
    let end = value
        .iter()
        .position(u8::is_ascii_whitespace)
        .unwrap_or(value.len());
    let (scheme, token) = value.split_at(end);
    if !scheme.eq_ignore_ascii_case(b"bearer") {
        return Err(Reason::NoToken);
    }
    let token = token.trim_ascii();
    if token.is_empty() || token.len() > TOKEN_MAX || token.iter().any(u8::is_ascii_whitespace) {
        return Err(Reason::Malformed);
    }
    Ok(token)
}

/// The patient-data types of `fhir_uscore::Rt`, as `Rt::name` spells them.
const TYPES: [&str; 9] = [
    "Patient",
    "Encounter",
    "Observation",
    "ServiceRequest",
    "Practitioner",
    "Organization",
    "Location",
    "Specimen",
    "Provenance",
];

/// What a token's scopes allow: bit n = `TYPES[n]`.  Anything this parser
/// does not understand allows nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scopes {
    read: u16,
    search: u16,
    /// A `user/` scope was understood, so a person stands behind the token.
    person: bool,
}

impl Scopes {
    pub fn parse(s: &str) -> Scopes {
        let mut out = Scopes::default();
        for scope in s.split(' ') {
            // `patient/` is missing on purpose: the device cannot limit a
            // read to one patient, so granting it would grant too much.
            let (rest, person) = if let Some(r) = scope.strip_prefix("user/") {
                (r, true)
            } else if let Some(r) = scope.strip_prefix("system/") {
                (r, false)
            } else {
                continue;
            };
            let Some((rtype, rights)) = rest.split_once('.') else {
                continue;
            };
            let types = if rtype == "*" {
                (1 << TYPES.len()) - 1
            } else if let Some(n) = TYPES.iter().position(|t| *t == rtype) {
                1 << n
            } else {
                continue;
            };
            let Some((read, search)) = rights_of(rights) else {
                continue;
            };
            out.read |= if read { types } else { 0 };
            out.search |= if search { types } else { 0 };
            out.person |= person;
        }
        out
    }

    /// May a resource of this type be read by id, or searched for?
    pub fn allows(&self, rtype: &str, search: bool) -> bool {
        let bits = if search { self.search } else { self.read };
        TYPES
            .iter()
            .position(|t| *t == rtype)
            .is_some_and(|n| bits & (1 << n) != 0)
    }
}

/// (read by id, search).  SMART v1 `read` and `*`, or v2 letters in the
/// order `cruds`.  A v2 scope with a query (`rs?category=...`) is no letter
/// list and grants nothing: the limit could not be kept.
fn rights_of(s: &str) -> Option<(bool, bool)> {
    if s == "read" || s == "*" {
        return Some((true, true));
    }
    let mut order = "cruds".chars();
    if s.is_empty() || !s.chars().all(|c| order.any(|o| o == c)) {
        return None;
    }
    Some((s.contains('r'), s.contains('s')))
}

pub struct Grant {
    pub scopes: Scopes,
    /// Who the token speaks for; only for a `user/` scope.  Never logged as
    /// it is.
    pub sub: Option<String>,
}

/// Check one access token for `client`, whose certificate `cert` is on this
/// connection.  `verify(key, signed bytes, signature)` does the arithmetic.
/// No claim is looked at before `verify` said yes.
pub fn check_token(
    conf: &Conf,
    client: usize,
    cert: &[u8; 32],
    token: &[u8],
    now: Option<u64>,
    verify: &dyn Fn(&Key, &[u8], &[u8]) -> bool,
) -> Result<Grant, Reason> {
    let now = i64::try_from(now.ok_or(Reason::NoClock)?).map_err(|_| Reason::Time)?;
    let client = conf.clients.get(client).ok_or(Reason::Client)?;

    // Shape: header.claims.signature
    if token.len() > TOKEN_MAX {
        return Err(Reason::Malformed);
    }
    let mut parts = token.split(|&b| b == b'.');
    let mut part = || {
        parts
            .next()
            .filter(|p| !p.is_empty())
            .ok_or(Reason::Malformed)
    };
    let (head, body, sig) = (part()?, part()?, part()?);
    if parts.next().is_some() {
        return Err(Reason::Malformed);
    }
    let signed = token
        .get(..head.len() + 1 + body.len())
        .ok_or(Reason::Malformed)?;
    let object = |b: &[u8]| {
        base64url_decode(b)
            .and_then(|t| smart_json::parse(&t).ok())
            .filter(|v| v.as_obj().is_some())
            .ok_or(Reason::Malformed)
    };

    // Header.  `jku`, `jwk` and `x5u` offer a key of the sender's choice;
    // `crit` names an extension that must be understood, and none is.
    let h = object(head)?;
    if ["crit", "jku", "jwk", "x5u"]
        .iter()
        .any(|k| h.get(k).is_some())
    {
        return Err(Reason::Malformed);
    }
    if let Some(typ) = h.get("typ") {
        let typ = typ.as_str().ok_or(Reason::Malformed)?;
        if !["at+jwt", "application/at+jwt", "JWT"]
            .iter()
            .any(|t| t.eq_ignore_ascii_case(typ))
        {
            return Err(Reason::Malformed);
        }
    }
    let alg = h
        .get("alg")
        .and_then(Value::as_str)
        .and_then(Alg::from_name)
        .ok_or(Reason::Alg)?;
    let key = h
        .get("kid")
        .and_then(Value::as_str)
        .and_then(|kid| conf.keys.iter().find(|k| k.kid == kid))
        .ok_or(Reason::Key)?;
    // The pinned key decides the algorithm, never the token.
    if key.alg != alg {
        return Err(Reason::Alg);
    }
    let sig = base64url_decode(sig).ok_or(Reason::Malformed)?;
    if !verify(key, signed, &sig) {
        return Err(Reason::Signature);
    }

    // Claims.
    let c = object(body)?;
    if c.get("iss").and_then(Value::as_str) != Some(&conf.issuer) {
        return Err(Reason::Issuer);
    }
    let for_us = match c.get("aud") {
        Some(Value::Str(s)) => *s == conf.base_url,
        Some(Value::Arr(a)) => a.iter().any(|v| v.as_str() == Some(&conf.base_url)),
        _ => false,
    };
    if !for_us {
        return Err(Reason::Audience);
    }
    check_times(&c, now, i64::from(conf.max_token_seconds))?;
    check_client(&c, &client.id)?;
    check_binding(&c, cert)?;
    // An ID token has no `scope`: it is not an access token.
    let scopes = c
        .get("scope")
        .and_then(Value::as_str)
        .map(Scopes::parse)
        .ok_or(Reason::Malformed)?;
    let sub = c
        .get("sub")
        .and_then(Value::as_str)
        .filter(|_| scopes.person)
        .map(String::from);
    Ok(Grant { scopes, sub })
}

fn check_times(c: &Value, now: i64, longest: i64) -> Result<(), Reason> {
    let time = |name: &str| c.get(name).and_then(Value::as_int).ok_or(Reason::Time);
    let (iat, exp) = (time("iat")?, time("exp")?);
    let latest_start = now.saturating_add(CLOCK_TOLERANCE);
    let lifetime = exp.saturating_sub(iat);
    let mut good = exp.saturating_add(CLOCK_TOLERANCE) > now
        && iat <= latest_start
        && (0..=longest).contains(&lifetime);
    if c.get("nbf").is_some() {
        good &= time("nbf")? <= latest_start;
    }
    if good {
        Ok(())
    } else {
        Err(Reason::Time)
    }
}

/// `client_id` (RFC 9068), else `azp`.  Both present must agree.
fn check_client(c: &Value, id: &str) -> Result<(), Reason> {
    let mut named = false;
    for name in ["client_id", "azp"] {
        if let Some(v) = c.get(name) {
            if v.as_str() != Some(id) {
                return Err(Reason::Client);
            }
            named = true;
        }
    }
    if named {
        Ok(())
    } else {
        Err(Reason::Client)
    }
}

/// RFC 8705: a token bound to a certificate works with that one only.  A
/// token bound to some other kind of key (DPoP `jkt`) is refused, because
/// taking it as a plain bearer token would drop the binding.
fn check_binding(c: &Value, cert: &[u8; 32]) -> Result<(), Reason> {
    let Some(cnf) = c.get("cnf") else {
        return Ok(());
    };
    let bound = cnf
        .get("x5t#S256")
        .and_then(Value::as_str)
        .and_then(|s| base64url_decode(s.as_bytes()));
    if bound.as_deref() == Some(&cert[..]) {
        Ok(())
    } else {
        Err(Reason::Binding)
    }
}
