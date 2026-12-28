//! Reading from a hospital's FHIR or HL7 server (2026-12-23): requests,
//! switch and audit.  The connection and the key format are in `med_link`.
//! What may be asked and what an answer must look like is in the pure leaf
//! `med_remote`; the console verb is `med_remote_cli`.
//!
//! * OFF until an Admin switches it on.  Every server is entered by an Admin
//!   together with its certificate's or its CA's SHA-256.
//! * The agent only as [`Who::Agent`]: its own switch, off until an Admin
//!   turns it on, inside a clinician's session (`med_agent_svc`).  No script:
//!   a signed app an Admin approved for the server is [`Who::App`] (its
//!   questions) or [`Who::Search`] (raw records).  Both take a call that went
//!   through `med_app_svc::gate` and `count` (2026-12-24).
//! * Classical TLS 1.3 is accepted only on `med_link` connections, those of
//!   `medical remote` and `medical send` (owner decision 2026-12-23;
//!   `tls_client::PeerPolicy`), hybrid key exchange first.
//! * The keys shown to these servers are their own, made here; the board
//!   identity is never used, so a hospital cannot link or replay it.
//! * Answers stay in RAM with the caller, never in the listeners' stores.
//! * A settings or key file that does not read is never written over: an
//!   Admin's `reset` or `key renew` is the only way past it.
//! * One audit row names the server (a hash) when a connection starts and one
//!   holds the outcome and the count; never a search value.

use super::audit::{audit_log, AuditAction, AuditResult};
use super::hl7_msg;
use super::med_app::{No, Right};
use super::med_app_svc::{self, Caller, Counted};
use super::med_link::{self, Keys, Link, LinkFail, Running};
use super::med_remote::{
    self as rules, Asked, Page, Peer, Refused, Rt, Server, Stored, Unread, Url,
};
use super::{fs, wallclock};
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use spin::Mutex;
use zeroize::Zeroize;

const CONF_PATH: &str = "/etc/agentic/medical/remote.conf";
const KEY_PATH: &str = "/etc/agentic/medical/remote_key.bin";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    /// The device does not know what an Admin entered.
    Unread(Unread),
    Off,
    /// The agent's own switch.
    AgentOff,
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
    /// An app's raw look-up: not (any more) allowed.
    App(No),
    NoMemory,
    Internal,
}

impl Fail {
    #[must_use]
    pub fn message(self) -> String {
        String::from(match self {
            Self::Unread(u) => unread_text(u),
            Self::Off => "switched off (medical remote on --by ...)",
            Self::AgentOff => "agent look-ups are off (medical remote agent on --by <admin> ...)",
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
            Self::App(no) => return no.message("", Right::Search, ""),
            Self::NoMemory => {
                "not enough free memory on this device; close an app or unload the AI model (llm unload all), then try again"
            }
            Self::Internal => "internal error",
        })
    }
}

/// Why saved settings or keys are not in use, and what to do.
#[must_use]
pub fn unread_text(u: Unread) -> &'static str {
    match u {
        Unread::Settings => {
            "the saved settings could not be read; restart the device, or start over without them: medical remote reset --by ..."
        }
        Unread::Keys => {
            "the saved keys could not be read; restart the device, or make new ones for the hospital to register: medical remote key renew --by ..."
        }
        Unread::Unmounted => {
            "the file system did not mount, so the saved settings and keys are not known; restart the device (fs check says more)"
        }
    }
}

impl Fail {
    /// The server gave no answer to the question itself, now; trying again
    /// or a person's hand may help.  `false`: it answered, and the answer was
    /// no, or not one to show.
    #[must_use]
    pub fn is_outage(self) -> bool {
        !matches!(
            self,
            Self::Refused(_)
                | Self::Hl7Answer
                | Self::App(_)
                | Self::NoMore
                | Self::Http(400..=499)
        )
    }
}

impl From<No> for Fail {
    fn from(no: No) -> Self {
        Self::App(no)
    }
}

impl From<Unread> for Fail {
    fn from(u: Unread) -> Self {
        Self::Unread(u)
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
            LinkFail::NoMemory => Self::NoMemory,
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
    /// The person or app whose search it is: nobody continues another's.
    who: Who,
    path: String,
    asked: Asked,
}

struct State {
    on: bool,
    /// The agent may look up inside a clinician's session.
    agent: bool,
    servers: Vec<Server>,
    keys: Option<Keys>,
    /// Whether the two files read at boot.
    settings: Stored,
    key_file: Stored,
    /// The keys in use are not in the file: a restart loses them.
    keys_unsaved: bool,
    tokens: Vec<Token>,
    next: Vec<Next>,
    /// Patients the running app has identified, by server and id: only their
    /// records may be read raw.
    opened: Vec<(String, String)>,
}

impl State {
    fn forget(&mut self, server: &str) {
        self.tokens.retain(|t| t.server != server);
        self.next.retain(|n| n.server != server);
        self.opened.retain(|(s, _)| s != server);
    }
}

static STATE: Mutex<State> = Mutex::new(State {
    on: false,
    agent: false,
    servers: Vec::new(),
    keys: None,
    settings: Stored::Good,
    key_file: Stored::Good,
    keys_unsaved: false,
    tokens: Vec::new(),
    next: Vec::new(),
    opened: Vec::new(),
});

#[must_use]
pub fn is_on() -> bool {
    STATE.lock().on
}

#[must_use]
pub fn agent_on() -> bool {
    STATE.lock().agent
}

#[must_use]
pub fn servers() -> Vec<Server> {
    STATE.lock().servers.clone()
}

/// Whether the saved settings and the keys could be read.
#[must_use]
pub fn stored() -> (Stored, Stored) {
    let s = STATE.lock();
    (s.settings, s.key_file)
}

/// The keys in use are not in the file.
#[must_use]
pub fn keys_unsaved() -> bool {
    STATE.lock().keys_unsaved
}

const NOT_SAVED: &str = "could not save (it holds until reboot)";

fn save_conf() -> Result<(), &'static str> {
    let text = {
        let s = STATE.lock();
        rules::conf_render(s.on, s.agent, &s.servers)
    };
    med_link::make_dirs();
    fs::upsert_file_path(CONF_PATH, text.as_bytes())
        .map(|_| ())
        .map_err(|_| NOT_SAVED)
}

pub fn set_on(on: bool) -> Result<(), &'static str> {
    {
        let mut s = STATE.lock();
        rules::may_change(s.settings).map_err(unread_text)?;
        s.on = on;
        if !on {
            s.tokens.clear();
            s.next.clear();
        }
    }
    save_conf()
}

/// Agent look-ups in a clinician's session; reading itself has its own switch.
pub fn set_agent(on: bool) -> Result<(), &'static str> {
    {
        let mut s = STATE.lock();
        rules::may_change(s.settings).map_err(unread_text)?;
        s.agent = on;
    }
    save_conf()
}

/// The session, or an app's call, is over: nobody goes on with its searches.
pub fn forget_searches(who: Who) {
    STATE.lock().next.retain(|n| n.who != who);
}

/// No app goes on with a search of its own: it has ended, or it asked for
/// something else, whatever became of that call.
pub fn forget_app_searches() {
    STATE
        .lock()
        .next
        .retain(|n| !matches!(n.who, Who::Search(_)));
}

/// The app has ended: the next one has identified nobody.
pub fn forget_app_patients() {
    STATE.lock().opened.clear();
}

pub fn add(server: Server) -> Result<(), &'static str> {
    {
        let mut s = STATE.lock();
        rules::may_change(s.settings).map_err(unread_text)?;
        if s.servers.iter().any(|o| o.name == server.name) {
            return Err("that name is taken (remove it first)");
        }
        if s.servers.len() >= rules::MAX_SERVERS {
            return Err(Refused::TooMany.as_str());
        }
        s.servers.push(server);
        // The longest form: a switch turned on later must still fit.
        if rules::conf_render(s.on, true, &s.servers).len() > rules::CONF_MAX {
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
        rules::may_change(s.settings).map_err(unread_text)?;
        let before = s.servers.len();
        s.servers.retain(|o| o.name != name);
        if s.servers.len() == before {
            return Ok(false);
        }
        s.forget(name);
    }
    save_conf().map(|()| true)
}

/// Boot: servers, switch, keys.  A file that does not read is OFF, with a
/// note, and is not written over: it holds what an Admin entered.
pub fn boot_restore() -> Option<&'static str> {
    let conf = med_link::read_stored(CONF_PATH, rules::CONF_MAX).and_then(|raw| {
        raw.map(|b| {
            let text = core::str::from_utf8(&b).map_err(|_| ())?;
            rules::conf_parse(text).map_err(|_| ())
        })
        .transpose()
    });
    let (settings, conf) = med_link::at_boot(CONF_PATH, conf);
    let (key_file, keys) = med_link::at_boot(KEY_PATH, med_link::stored_keys(KEY_PATH));
    let mut s = STATE.lock();
    s.settings = settings;
    s.key_file = key_file;
    s.keys = keys;
    if let Some((on, agent, servers)) = conf {
        s.on = on;
        s.agent = agent;
        s.servers = servers;
    }
    match (settings, key_file) {
        (Stored::Good, Stored::Good) => None,
        (Stored::Good, _) => Some("medical remote: saved keys unreadable; nothing can be read"),
        (Stored::Unmounted, _) => {
            Some("medical remote: the file system did not mount; nothing can be read")
        }
        _ => Some("medical remote: saved settings unreadable; switched off"),
    }
}

/// `medical remote reset`: the only way past settings that do not read.
pub fn reset() -> Result<(), &'static str> {
    match stored().0 {
        Stored::Good => return Err("the saved settings can be read; nothing was reset"),
        Stored::Unmounted => return Err(unread_text(Unread::Unmounted)),
        Stored::Unreadable => {}
    }
    match fs::delete_path(CONF_PATH) {
        Ok(()) | Err(fs::FsError::NotFound) => {}
        Err(_) => return Err("the settings file could not be removed; nothing changed"),
    }
    STATE.lock().settings = Stored::Good;
    Ok(())
}

// ── Keys ────────────────────────────────────────────────────────────────────

/// What the hospital registers: never the private halves.
pub struct PublicKeys {
    pub jwks: String,
    pub cert: Vec<u8>,
    /// Made by this call.
    pub fresh: bool,
    /// This call wrote, or tried to write, the key file.
    pub written: bool,
    /// The keys are in the file; otherwise a restart loses them.
    pub saved: bool,
}

/// The device's public keys; made on the first call, or again with `renew`,
/// which is also the way past keys that do not read.
pub fn public_keys(renew: bool) -> Result<PublicKeys, Fail> {
    let (have, unsaved) = {
        let s = STATE.lock();
        rules::may_make_keys(s.key_file, renew)?;
        (s.keys.clone(), s.keys_unsaved)
    };
    let (keys, fresh) = match have {
        Some(k) if !renew => (k, false),
        _ => (med_link::make_keys()?, true),
    };
    let jwks = keys.jwks()?;
    let cert = keys.cert_der().to_vec();
    // Keys that did not reach the file are written again at every `key`.
    let written = fresh || unsaved;
    let saved = !written || med_link::save_keys(KEY_PATH, &keys);
    let mut s = STATE.lock();
    s.keys_unsaved = !saved;
    if fresh {
        s.tokens.clear();
        s.keys = Some(keys);
        s.key_file = Stored::Good;
    }
    Ok(PublicKeys {
        jwks,
        cert,
        fresh,
        written,
        saved,
    })
}

// ── Requests ────────────────────────────────────────────────────────────────

fn row(what: &'static str, result: AuditResult, n: u32) {
    let user = CALLER.load(Ordering::Relaxed);
    audit_log(user, AuditAction::MedStream, what, result, n);
    // Written out at once, before the link is used and before the answer is
    // given: a power cut must not lose who read what.  Events only under
    // pressure (a request has about 18, the queue holds 64).  As in
    // `med_send_svc::keep_rows`: every caller runs in the console dispatcher,
    // also below a running script, where file writes are legal (2026-12-24).
    super::audit::flush_pending(super::audit::PENDING_CAP);
    super::logging::flush_if_pressured();
}

/// Audit user of the running request (`Who`).
static CALLER: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Who asks: a signed-in person at the console, the agent in that
/// clinician's session, or an app (also the agent itself) an Admin approved for
/// this server (2026-12-24).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Person(u32),
    Agent(u32),
    /// The device's look-ups for a question (`records.ask`, the agent).
    App(Caller),
    /// An app's own raw search.  Apart from [`Who::App`]: a question between
    /// two pages would end the search, and `None` for the next page would pass
    /// for "that was all".
    Search(Caller),
}

fn begin(name: &str, who: Who) -> Result<(Running, Server, Keys), Fail> {
    let running = Running::start()?;
    let s = STATE.lock();
    rules::files(s.settings, s.key_file, s.on)?;
    if !s.on {
        return Err(Fail::Off);
    }
    if matches!(who, Who::Agent(_)) && !s.agent {
        return Err(Fail::AgentOff);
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
    let (running, server, keys) = begin(name, who)?;
    CALLER.store(
        match who {
            Who::Person(id) | Who::Agent(id) => id,
            Who::App(caller) | Who::Search(caller) => caller.user(),
        },
        Ordering::Relaxed,
    );
    let (connect, what) = match (who, what) {
        (Who::Agent(_), "remote/hl7") => ("remote/agent-connect", "remote/agent-hl7"),
        (Who::Agent(_), _) => ("remote/agent-connect", "remote/agent-fhir"),
        (Who::App(_) | Who::Search(_), "remote/hl7") => ("remote/app-connect", "remote/app-hl7"),
        (Who::App(_) | Who::Search(_), _) => ("remote/app-connect", "remote/app-fhir"),
        _ => ("remote/connect", what),
    };
    row(
        connect,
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

/// Everybody but an app that wants raw records: that is [`app_fhir`].
pub fn fhir(name: &str, want: &Want<'_>, who: Who) -> Result<Answer, Fail> {
    if matches!(who, Who::Search(_)) {
        return Err(Fail::Internal);
    }
    fetch(name, want, who)
}

/// An app's raw look-up (owner decision, 2026-12-27): it finds one patient, then
/// reads that patient's records.  It gets no list of patients: a search that
/// fits several gives nothing, a record of anybody else is refused, and the Admin
/// set how many different patients there may be in one hour.
pub fn app_fhir(call: &Counted, want: &Want<'_>) -> Result<Answer, Fail> {
    let who = Who::Search(call.caller());
    let mut two;
    let mut want = match *want {
        Want::Read(rt, id) => Want::Read(rt, id),
        Want::Search(rt, params) => Want::Search(rt, params),
        Want::Next => Want::Next,
    };
    let finds = matches!(
        want,
        Want::Read(Rt::Patient, _) | Want::Search(Rt::Patient, _)
    );
    let mut named = false;
    let mut family = None;
    if let Want::Search(rt, params) = want {
        if rt == Rt::Patient {
            rules::identifies(params)?;
            family = params.iter().find(|&&(k, _)| k == "family").map(|p| p.1);
            // Two are enough to know that it is not one.
            two = params.to_vec();
            two.retain(|&(k, _)| k != "_count");
            two.push(("_count", "2"));
            want = Want::Search(rt, &two);
        } else if let Some(&(_, id)) = params.iter().find(|&&(k, _)| k == "patient") {
            // Before the request: a guessed id does not reach the server.
            let id = id.strip_prefix("Patient/").unwrap_or(id);
            is_open(call.server(), id)?;
            med_app_svc::patient(call, id.as_bytes())?;
            named = true;
        }
    }
    let mut answer = fetch(call.server(), &want, who)?;
    // `named`: `check_answer` held every record against that patient.
    let checked = if finds {
        let fits = family.is_none_or(|f| rules::all_named(&answer.body, f));
        found_one(call, &answer.page, fits)
    } else if named {
        Ok(())
    } else {
        all_open(call, &answer.page)
    };
    if finds || checked.is_err() {
        forget_searches(who);
    }
    if let Err(e) = checked {
        answer.body.zeroize();
        return Err(e);
    }
    Ok(answer)
}

fn is_open(server: &str, id: &str) -> Result<(), Fail> {
    let s = STATE.lock();
    if s.opened.iter().any(|(o, p)| o == server && p == id) {
        Ok(())
    } else {
        Err(Refused::NotOpened.into())
    }
}

/// A patient search or read: nobody, or one patient who is open from now on.
/// One with another family name is counted all the same: the refusal tells the
/// app that somebody was found.
fn found_one(call: &Counted, page: &Page, fits: bool) -> Result<(), Fail> {
    let id = match page.whose.as_slice() {
        [] if page.next.is_none() => return Ok(()),
        [Some(id)] if page.next.is_none() => id,
        _ => return Err(Refused::NotUnique.into()),
    };
    med_app_svc::patient(call, id.as_bytes())?;
    if !fits {
        return Err(Refused::OtherName.into());
    }
    if is_open(call.server(), id).is_err() {
        let open = (call.server().into(), id.clone());
        STATE.lock().opened.push(open);
    }
    Ok(())
}

/// Records asked for by their own id, and further pages: whose they are is only
/// known from the answer.  All are looked at before one is counted.
fn all_open(call: &Counted, page: &Page) -> Result<(), Fail> {
    let mut ids: Vec<&str> = Vec::new();
    for id in &page.whose {
        let id = id.as_deref().ok_or(Refused::NotOpened)?;
        is_open(call.server(), id)?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    for id in ids {
        med_app_svc::patient(call, id.as_bytes())?;
    }
    Ok(())
}

fn fetch(name: &str, want: &Want<'_>, who: Who) -> Result<Answer, Fail> {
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
        let page = match rules::check_answer(&body, &asked, base) {
            Ok(p) => p,
            Err(e) => {
                // It may be another patient's record: nobody gets it.
                let mut body = body;
                body.zeroize();
                return Err(e.into());
            }
        };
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

/// An app's raw patient query: nobody or one patient, as in [`app_fhir`].
pub fn app_patients(call: &Counted, params: &[(&str, &str)]) -> Result<hl7_msg::Found, Fail> {
    rules::identifies_hl7(params)?;
    let found = query(call.server(), params, Who::Search(call.caller()))?;
    match found.patients.as_slice() {
        [] if !found.more => {}
        [p] if !found.more => {
            // The name of today or the one before a marriage.
            let fits = |f: &str| {
                [&p.family, &p.old_family]
                    .iter()
                    .any(|n| n.as_str().is_some_and(|n| rules::same_family(f, n)))
            };
            let [first, ..] = &p.ids;
            let mut id = first.id.as_bytes().to_vec();
            id.push(b'^');
            id.extend_from_slice(first.authority.as_bytes());
            // Counted first: the refusal tells the app that somebody was found.
            med_app_svc::patient(call, &id)?;
            if params.iter().any(|&(k, v)| k == "family" && !fits(v)) {
                return Err(Refused::OtherName.into());
            }
        }
        _ => return Err(Refused::NotUnique.into()),
    }
    Ok(found)
}

/// IHE PDQ: patients by id, name, birth date or sex.  Not for an app's raw
/// query: that is [`app_patients`].
pub fn patients(name: &str, params: &[(&str, &str)], who: Who) -> Result<hl7_msg::Found, Fail> {
    if matches!(who, Who::Search(_)) {
        return Err(Fail::Internal);
    }
    query(name, params, who)
}

fn query(name: &str, params: &[(&str, &str)], who: Who) -> Result<hl7_msg::Found, Fail> {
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
    // Before "no such server": the list may only be unreadable.
    rules::may_change(stored().0)?;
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
