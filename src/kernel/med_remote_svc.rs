//! Reading from a hospital's FHIR or HL7 server (2026-12-23): requests,
//! switch and audit.  The connection and the key format are in `med_link`.
//! What may be asked and what an answer must look like is in the pure leaf
//! `med_remote`; the console verb is `med_remote_cli`.
//!
//! * OFF until an Admin switches it on.  Every server is entered by an Admin
//!   together with its certificate's or its CA's SHA-256.
//! * Never for the agent.  A script needs `Capability::MedStream` and the
//!   switch, like any other reader of received patient data.
//! * Classical TLS 1.3 is accepted only on `med_link` connections, those of
//!   `medical remote` and `medical send` (owner decision 2026-12-23;
//!   `tls_client::PeerPolicy`), hybrid key exchange first.
//! * The keys shown to these servers are their own, made here; the board
//!   identity is never used, so a hospital cannot link or replay it.
//! * Answers stay in RAM with the caller, never in the listeners' stores.
//! * One audit row names the server (a hash) when a connection starts and one
//!   holds the outcome and the count; never a search value.

use super::audit::{audit_log, AuditAction, AuditResult};
use super::hl7_msg;
use super::med_link::{self, Keys, Link, LinkFail, Running};
use super::med_remote::{self as rules, Asked, Page, Peer, Refused, Rt, Server, Url};
use super::wallclock;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use spin::Mutex;
use zeroize::Zeroize;

const CONF_PATH: &str = "/etc/agentic/medical/remote.conf";
const KEY_PATH: &str = "/etc/agentic/medical/remote_key.bin";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    Off,
    NoServer,
    WrongKind,
    Busy,
    NoClock,
    NoKey,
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
    NoMore,
    Refused(Refused),
    /// The HL7 answer is a refusal, another query's, or malformed.
    Hl7Answer,
    Internal,
}

impl Fail {
    #[must_use]
    pub fn message(self) -> String {
        String::from(match self {
            Self::Off => "switched off (medical remote on --by ...)",
            Self::NoServer => "no such server (medical remote list)",
            Self::WrongKind => "that server speaks the other protocol",
            Self::Busy => "another remote read is running",
            Self::NoClock => "device clock not set (time sync)",
            Self::NoKey => "no key yet (medical remote key --by ...)",
            Self::NoNetwork => "no network",
            Self::Dns => "server name not found",
            Self::Connect => "no connection to the server",
            Self::Tls => {
                "secure connection failed (TLS 1.3 needed, or the server refused this device's certificate)"
            },
            Self::Cert(why) => {
                return alloc::format!("server certificate refused ({why}); nothing was sent")
            }
            Self::Http(s) => return alloc::format!("the server answered HTTP {s}"),
            Self::SignIn(s) => {
                return alloc::format!("the server refused the device's sign-in (HTTP {s})")
            }
            Self::Closed => "the connection ended before the answer was complete",
            Self::TooLarge => "the answer is over 1 MiB; narrow the search",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "no answer in time",
            Self::NoMore => "no further page",
            Self::Refused(r) => r.as_str(),
            Self::Hl7Answer => "the server refused the query or its answer does not match it",
            Self::Internal => "internal error",
        })
    }
}

impl From<Refused> for Fail {
    fn from(r: Refused) -> Self {
        Self::Refused(r)
    }
}

impl From<LinkFail> for Fail {
    fn from(f: LinkFail) -> Self {
        match f {
            LinkFail::Busy => Self::Busy,
            LinkFail::NoClock => Self::NoClock,
            LinkFail::NoNetwork => Self::NoNetwork,
            LinkFail::Dns => Self::Dns,
            LinkFail::Connect => Self::Connect,
            LinkFail::Tls => Self::Tls,
            LinkFail::Cert(why) => Self::Cert(why),
            LinkFail::Http(s) => Self::Http(s),
            LinkFail::SignIn(s) => Self::SignIn(s),
            LinkFail::Closed => Self::Closed,
            LinkFail::TooLarge => Self::TooLarge,
            LinkFail::Cancelled => Self::Cancelled,
            LinkFail::TimedOut => Self::TimedOut,
            LinkFail::Discovery => Self::Refused(Refused::Discovery),
            LinkFail::TokenElsewhere => Self::Refused(Refused::TokenElsewhere),
            LinkFail::Token => Self::Refused(Refused::Token),
            LinkFail::Answer => Self::Refused(Refused::Answer),
            LinkFail::Internal => Self::Internal,
        }
    }
}

// ── State ───────────────────────────────────────────────────────────────────

struct Token {
    server: String,
    value: String,
    good_until_ms: u64,
}

struct Next {
    server: String,
    /// The person (or a script) whose search it is: nobody continues
    /// another's.
    who: Who,
    path: String,
    asked: Asked,
}

struct State {
    on: bool,
    servers: Vec<Server>,
    keys: Option<Keys>,
    tokens: Vec<Token>,
    next: Vec<Next>,
}

impl State {
    fn forget(&mut self, server: &str) {
        self.tokens.retain(|t| t.server != server);
        self.next.retain(|n| n.server != server);
    }
}

static STATE: Mutex<State> = Mutex::new(State {
    on: false,
    servers: Vec::new(),
    keys: None,
    tokens: Vec::new(),
    next: Vec::new(),
});

#[must_use]
pub fn is_on() -> bool {
    STATE.lock().on
}

#[must_use]
pub fn servers() -> Vec<Server> {
    STATE.lock().servers.clone()
}

const NOT_SAVED: &str = "could not save (it holds until reboot)";

fn save_conf() -> Result<(), &'static str> {
    let text = {
        let s = STATE.lock();
        rules::conf_render(s.on, &s.servers)
    };
    med_link::make_dirs();
    super::fs::upsert_file_path(CONF_PATH, text.as_bytes())
        .map(|_| ())
        .map_err(|_| NOT_SAVED)
}

pub fn set_on(on: bool) -> Result<(), &'static str> {
    {
        let mut s = STATE.lock();
        s.on = on;
        if !on {
            s.tokens.clear();
            s.next.clear();
        }
    }
    save_conf()
}

pub fn add(server: Server) -> Result<(), &'static str> {
    {
        let mut s = STATE.lock();
        if s.servers.iter().any(|o| o.name == server.name) {
            return Err("that name is taken (remove it first)");
        }
        if s.servers.len() >= rules::MAX_SERVERS {
            return Err(Refused::TooMany.as_str());
        }
        s.servers.push(server);
        if rules::conf_render(s.on, &s.servers).len() > rules::CONF_MAX {
            s.servers.pop();
            return Err(Refused::TooMany.as_str());
        }
    }
    save_conf()
}

/// `Ok(false)` = no such server.
pub fn remove(name: &str) -> Result<bool, &'static str> {
    {
        let mut s = STATE.lock();
        let before = s.servers.len();
        s.servers.retain(|o| o.name != name);
        if s.servers.len() == before {
            return Ok(false);
        }
        s.forget(name);
    }
    save_conf().map(|()| true)
}

/// Boot: servers, switch, keys.  A list that does not read is an empty one
/// and OFF, with a note.
pub fn boot_restore() -> Option<&'static str> {
    let raw = med_link::read_file(CONF_PATH, rules::CONF_MAX)?;
    let parsed = core::str::from_utf8(&raw)
        .map_err(|_| Refused::Conf)
        .and_then(rules::conf_parse);
    let Ok((on, servers)) = parsed else {
        return Some("medical remote: saved servers unreadable; switched off");
    };
    let keys = med_link::load_keys(KEY_PATH);
    let mut s = STATE.lock();
    s.on = on;
    s.servers = servers;
    s.keys = keys;
    None
}

// ── Keys ────────────────────────────────────────────────────────────────────

/// What the hospital registers: never the private halves.
pub struct PublicKeys {
    pub jwks: String,
    pub cert: Vec<u8>,
    /// Made by this call.
    pub fresh: bool,
    pub saved: bool,
}

/// The device's public keys; made on the first call, or again with `renew`.
pub fn public_keys(renew: bool) -> Result<PublicKeys, Fail> {
    let have = STATE.lock().keys.clone();
    let (keys, fresh) = match have {
        Some(k) if !renew => (k, false),
        _ => (med_link::make_keys()?, true),
    };
    let jwks = keys.jwks()?;
    let cert = keys.cert_der().to_vec();
    let mut saved = true;
    if fresh {
        saved = med_link::save_keys(KEY_PATH, &keys);
        let mut s = STATE.lock();
        s.tokens.clear();
        s.keys = Some(keys);
    }
    Ok(PublicKeys {
        jwks,
        cert,
        fresh,
        saved,
    })
}

// ── Requests ────────────────────────────────────────────────────────────────

fn row(what: &'static str, result: AuditResult, n: u32) {
    let user = CALLER.load(Ordering::Relaxed);
    audit_log(user, AuditAction::MedStream, what, result, n);
}

/// Device user of the running request; 0 = a script.
static CALLER: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Who asks: a signed-in person at the console, or a script the gate let in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Person(u32),
    Script,
}

fn begin(name: &str) -> Result<(Running, Server, Keys), Fail> {
    let running = Running::start()?;
    let s = STATE.lock();
    if !s.on {
        return Err(Fail::Off);
    }
    let server = s
        .servers
        .iter()
        .find(|o| o.name == name)
        .cloned()
        .ok_or(Fail::NoServer)?;
    let keys = s.keys.clone().ok_or(Fail::NoKey)?;
    drop(s);
    if wallclock::now_unix_secs().is_none() {
        return Err(Fail::NoClock);
    }
    Ok((running, server, keys))
}

/// Run one request with its two rows: the server (a hash of its name) before
/// the first packet, the outcome with the number of records after it.
fn recorded<T>(
    name: &str,
    who: Who,
    what: &'static str,
    run: impl FnOnce(&Server, Link) -> Result<(T, usize), Fail>,
) -> Result<T, Fail> {
    let (running, server, keys) = begin(name)?;
    CALLER.store(
        match who {
            Who::Person(id) => id,
            Who::Script => 0,
        },
        Ordering::Relaxed,
    );
    row(
        "remote/connect",
        AuditResult::Success,
        super::crypto::crc32(name.as_bytes()),
    );
    let link = Link::new(keys, server.trust);
    let got = run(&server, link);
    match &got {
        Ok((_, n)) => row(
            what,
            AuditResult::Success,
            u32::try_from(*n).unwrap_or(u32::MAX),
        ),
        Err(Fail::Cert(_)) => row("remote/certificate", AuditResult::Denied, 0),
        Err(_) => row(what, AuditResult::Failure, 0),
    }
    drop(running);
    got.map(|(v, _)| v)
}

pub enum Want<'a> {
    Read(Rt, &'a str),
    Search(Rt, &'a [(&'a str, &'a str)]),
    Next,
}

pub struct Answer {
    /// The server's JSON, already checked against the question.
    pub body: String,
    pub page: Page,
}

pub fn fhir(name: &str, want: &Want<'_>, who: Who) -> Result<Answer, Fail> {
    // Before anything can fail: `next` after a refused or failed search for
    // one patient must never go on with the patient asked for before.
    if !matches!(want, Want::Next) {
        STATE
            .lock()
            .next
            .retain(|n| n.server != name || n.who != who);
    }
    recorded(name, who, "remote/fhir", |server, mut link| {
        let Peer::Fhir {
            base,
            client,
            scope,
            token,
        } = &server.peer
        else {
            return Err(Fail::WrongKind);
        };
        let (path, asked) = match *want {
            Want::Read(rt, id) => rules::read_path(base, rt, id)?,
            Want::Search(rt, params) => rules::search_path(base, rt, params)?,
            Want::Next => STATE
                .lock()
                .next
                .iter()
                .find(|n| n.server == server.name && n.who == who)
                .map(|n| (n.path.clone(), n.asked.clone()))
                .ok_or(Fail::NoMore)?,
        };
        let mut first = true;
        let body = loop {
            let mut bearer = String::from("Bearer ");
            bearer.push_str(&bearer_token(
                &mut link,
                server,
                base,
                client,
                scope,
                token.as_ref(),
            )?);
            let headers = [
                ("Authorization", bearer.as_str()),
                ("Accept", "application/fhir+json"),
                // An unknown parameter must be an error, never a wider answer.
                ("Prefer", "handling=strict"),
            ];
            let got = link.http(base, &path, b"GET", &headers, &[]);
            bearer.zeroize();
            match got {
                // The server ended the token early: sign in again, once.
                Err(LinkFail::Http(401)) if first => {
                    first = false;
                    STATE.lock().tokens.retain(|t| t.server != server.name);
                }
                got => break got?,
            }
        };
        let page = rules::check_answer(&body, &asked, base)?;
        let mut s = STATE.lock();
        s.next.retain(|n| n.server != server.name || n.who != who);
        if let Some(path) = &page.next {
            s.next.push(Next {
                server: server.name.clone(),
                who,
                path: path.clone(),
                asked,
            });
        }
        drop(s);
        let n = page.lines.len();
        Ok((Answer { body, page }, n))
    })
}

fn bearer_token(
    link: &mut Link,
    server: &Server,
    base: &Url,
    client: &str,
    scope: &str,
    at: Option<&Url>,
) -> Result<String, Fail> {
    let now = wallclock::monotonic_ms();
    let kept = STATE
        .lock()
        .tokens
        .iter()
        .find(|t| t.server == server.name && t.good_until_ms > now)
        .map(|t| t.value.clone());
    if let Some(t) = kept {
        return Ok(t);
    }
    let (value, secs) = link.sign_in(base, client, scope, at)?;
    let mut s = STATE.lock();
    s.tokens.retain(|t| t.server != server.name);
    s.tokens.push(Token {
        server: server.name.clone(),
        value: value.clone(),
        good_until_ms: now + secs.saturating_sub(30) * 1000,
    });
    Ok(value)
}

/// IHE PDQ: patients by id, name, birth date or sex.
pub fn patients(name: &str, params: &[(&str, &str)], who: Who) -> Result<hl7_msg::Found, Fail> {
    recorded(name, who, "remote/hl7", |server, mut link| {
        let Peer::Hl7 {
            host,
            port,
            app,
            facility,
        } = &server.peer
        else {
            return Err(Fail::WrongKind);
        };
        // MSH-10 holds 20 characters.
        let control = alloc::format!("NX{}", rules::hex(&super::crypto::random_bytes(8)));
        let dtm = wallclock::hl7_dtm_now().ok_or(Fail::NoClock)?;
        let dtm = core::str::from_utf8(&dtm).map_err(|_| Fail::Internal)?;
        let query = rules::pdq_query(app, facility, params, &control, dtm)?;
        let answer = link
            .mllp(host, *port, query.as_bytes())
            .map_err(|e| match e {
                // It spoke before the question went out.
                LinkFail::Answer => Fail::Hl7Answer,
                e => e.into(),
            })?;
        let found = hl7_msg::parse_rsp_k22(&answer, control.as_bytes(), params)
            .map_err(|_| Fail::Hl7Answer)?;
        let n = found.patients.len();
        Ok((found, n))
    })
}

/// Reach the server and sign in, reading no record.  HL7: the handshake with
/// both certificates and a query for an id nobody has.
pub fn test(name: &str, who: Who) -> Result<&'static str, Fail> {
    let kind = servers()
        .iter()
        .find(|s| s.name == name)
        .map(Server::kind)
        .ok_or(Fail::NoServer)?;
    if kind == "hl7" {
        patients(name, &[("id", "NEXUSAI-CONNECTION-TEST")], who)?;
        return Ok("connected; the server answers patient queries");
    }
    recorded(name, who, "remote/test", |server, mut link| {
        let Peer::Fhir {
            base,
            client,
            scope,
            token,
        } = &server.peer
        else {
            return Err(Fail::WrongKind);
        };
        STATE.lock().tokens.retain(|t| t.server != server.name);
        let mut t = bearer_token(&mut link, server, base, client, scope, token.as_ref())?;
        t.zeroize();
        Ok(("connected; the server accepts the device's sign-in", 0))
    })
}

// ── Scripts ─────────────────────────────────────────────────────────────────

/// `med_chan_svc::kept_read_allowed` for this door: never the agent, the
/// `MedStream` capability, the operator's switch.
pub fn script_allowed() -> Result<(), i32> {
    let refuse = |why| {
        audit_log(0, AuditAction::MedStream, why, AuditResult::Denied, 0);
        Err(super::med_chan_svc::EPERM)
    };
    if super::python::script_origin_is_agent() {
        return refuse("remote/refused-agent");
    }
    if !super::sandbox::check_or_audit(super::sandbox::Capability::MedStream, "remote/script") {
        return refuse("remote/refused-capability");
    }
    if !is_on() {
        return refuse("remote/refused-off");
    }
    Ok(())
}
