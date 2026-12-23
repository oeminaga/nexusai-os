//! Reading from a hospital's FHIR or HL7 server (2026-12-23): network, keys,
//! switch and audit.  What may be asked and what an answer must look like is
//! in the pure leaf `med_remote`; the console verb is `med_remote_cli`.
//!
//! * OFF until an Admin switches it on.  Every server is entered by an Admin
//!   together with its certificate's or its CA's SHA-256.
//! * Never for the agent.  A script needs `Capability::MedStream` and the
//!   switch, like any other reader of received patient data.
//! * Classical TLS 1.3 is accepted on THESE connections only (owner decision
//!   2026-12-23; `tls_client::PeerPolicy`), hybrid key exchange first.
//! * The keys shown to these servers are their own, made here; the board
//!   identity is never used, so a hospital cannot link or replay it.
//! * Answers stay in RAM with the caller, never in the listeners' stores.
//! * One audit row names the server (a hash) when a connection starts and one
//!   holds the outcome and the count; never a search value.

use super::audit::{audit_log, AuditAction, AuditResult};
use super::hl7_msg;
use super::https_client::{self as https, CloudClientError, CloudRequest, ConnectOptions};
use super::identity_material::IdentityKey;
use super::med_remote::{self as rules, Asked, Page, Peer, Refused, Rt, Server, Trust, Url};
use super::mllp::MllpDecoder;
use super::server_pin::{self, PeerTrust, PinDecision};
use super::tls_client::{PeerPolicy, TlsClientSession, TlsClientState};
use super::{net, smart_auth, wallclock};
use crate::drivers::uart::Uart;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;
use zeroize::Zeroize;

const CONF_PATH: &str = "/etc/agentic/medical/remote.conf";
const KEY_PATH: &str = "/etc/agentic/medical/remote_key.bin";
const KEY_MAGIC: &[u8; 8] = b"NXRMKEY1";
/// One request from the operator's view, sign-in included.
const BUDGET_MS: u64 = 45_000;
const RESPONSE_CAP: usize = 1024 * 1024;
const CERT_DAYS: u64 = 5 * 365;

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
            Self::Tls => "secure connection failed (TLS 1.3 needed)",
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

// ── State ───────────────────────────────────────────────────────────────────

/// P-384 signs the SMART assertion, P-256 is the TLS client key, `cert` its
/// self-signed certificate.
#[derive(Clone)]
struct Keys {
    smart: [u8; 48],
    tls: [u8; 32],
    cert: Vec<u8>,
}

impl Drop for Keys {
    fn drop(&mut self) {
        self.smart.zeroize();
        self.tls.zeroize();
    }
}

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

/// One exchange at a time: the client loops pump the console and the
/// services, and `https_client`'s abort flag is one for the whole device.
static BUSY: AtomicBool = AtomicBool::new(false);

struct Running;

impl Running {
    fn start() -> Result<Self, Fail> {
        if BUSY.swap(true, Ordering::Acquire) {
            return Err(Fail::Busy);
        }
        Ok(Self)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

#[must_use]
pub fn is_on() -> bool {
    STATE.lock().on
}

#[must_use]
pub fn servers() -> Vec<Server> {
    STATE.lock().servers.clone()
}

fn make_dirs() {
    for d in ["/etc", "/etc/agentic", "/etc/agentic/medical"] {
        let _ = super::fs::create_dir_path(d);
    }
}

const NOT_SAVED: &str = "could not save (it holds until reboot)";

fn save_conf() -> Result<(), &'static str> {
    let text = {
        let s = STATE.lock();
        rules::conf_render(s.on, &s.servers)
    };
    make_dirs();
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

fn read_file(path: &str, cap: usize) -> Option<Vec<u8>> {
    let mut buf = alloc::vec![0u8; cap];
    let n = super::fs::read_file_path(path, &mut buf).ok()?;
    buf.truncate(n);
    Some(buf)
}

/// Boot: servers, switch, keys.  A list that does not read is an empty one
/// and OFF, with a note.
pub fn boot_restore() -> Option<&'static str> {
    let raw = read_file(CONF_PATH, rules::CONF_MAX)?;
    let parsed = core::str::from_utf8(&raw)
        .map_err(|_| Refused::Conf)
        .and_then(rules::conf_parse);
    let Ok((on, servers)) = parsed else {
        return Some("medical remote: saved servers unreadable; switched off");
    };
    let keys = read_file(KEY_PATH, 4096).and_then(|mut b| {
        let k = keys_from(&b);
        b.zeroize();
        k
    });
    let mut s = STATE.lock();
    s.on = on;
    s.servers = servers;
    s.keys = keys;
    None
}

// ── Keys ────────────────────────────────────────────────────────────────────

fn keys_from(b: &[u8]) -> Option<Keys> {
    let b = b.strip_prefix(KEY_MAGIC)?;
    let smart: [u8; 48] = b.get(..48)?.try_into().ok()?;
    let tls: [u8; 32] = b.get(48..80)?.try_into().ok()?;
    let len = usize::from(u16::from_be_bytes(b.get(80..82)?.try_into().ok()?));
    let cert = b.get(82..)?;
    if cert.len() != len || len == 0 {
        return None;
    }
    smart_auth::Es384Public::of(&smart).ok()?;
    p256::ecdsa::SigningKey::from_slice(&tls).ok()?;
    Some(Keys {
        smart,
        tls,
        cert: cert.to_vec(),
    })
}

fn scalar<const N: usize>(ok: impl Fn(&[u8; N]) -> bool) -> Option<[u8; N]> {
    for _ in 0..8 {
        let mut raw = super::crypto::random_bytes(N);
        let mut out = [0u8; N];
        out.copy_from_slice(&raw);
        raw.zeroize();
        if ok(&out) {
            return Some(out);
        }
    }
    None
}

fn make_keys() -> Result<Keys, Fail> {
    let now = wallclock::now_unix_secs().ok_or(Fail::NoClock)?;
    let smart = scalar::<48>(|k| smart_auth::Es384Public::of(k).is_ok()).ok_or(Fail::Internal)?;
    let tls =
        scalar::<32>(|k| p256::ecdsa::SigningKey::from_slice(k).is_ok()).ok_or(Fail::Internal)?;
    let mut serial = [0u8; 16];
    serial.copy_from_slice(&super::crypto::random_bytes(16));
    // A day back: the server's clock may be behind this one.
    let cert = rules::client_cert(
        &tls,
        &serial,
        now.saturating_sub(86_400),
        now + CERT_DAYS * 86_400,
    )
    .ok_or(Fail::Internal)?;
    Ok(Keys { smart, tls, cert })
}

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
        _ => (make_keys()?, true),
    };
    let jwks = smart_auth::Es384Public::of(&keys.smart)
        .map_err(|_| Fail::Internal)?
        .jwks();
    let cert = keys.cert.clone();
    let mut saved = true;
    if fresh {
        let mut b = Vec::with_capacity(90 + cert.len());
        b.extend_from_slice(KEY_MAGIC);
        b.extend_from_slice(&keys.smart);
        b.extend_from_slice(&keys.tls);
        b.extend_from_slice(&u16::try_from(cert.len()).unwrap_or(0).to_be_bytes());
        b.extend_from_slice(&cert);
        make_dirs();
        saved = super::fs::upsert_file_path(KEY_PATH, &b).is_ok();
        b.zeroize();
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

// ── One connection ──────────────────────────────────────────────────────────

struct Link {
    keys: Keys,
    trust: Trust,
    deadline_ms: u64,
    /// Why the certificate was refused, from inside the handshake.
    refused: Arc<Mutex<Option<&'static str>>>,
    cancelled: bool,
}

impl Link {
    fn policy(&self, http: bool) -> PeerPolicy {
        let trust = match self.trust {
            Trust::Ca(f) => PeerTrust::Ca(f),
            Trust::Leaf(f) => PeerTrust::Leaf(f),
        };
        let refused = self.refused.clone();
        PeerPolicy {
            authenticate: Box::new(move |host, chain| {
                let d = server_pin::verify_peer(host, chain, trust, wallclock::now_unix_secs());
                *refused.lock() = match d {
                    PinDecision::Allow | PinDecision::AllowChain => None,
                    PinDecision::DenyChain(why) => Some(why),
                    PinDecision::DenyRevoked => Some("on the revocation list"),
                    _ => Some("not the certificate entered"),
                };
                d
            }),
            identity: Some((
                IdentityKey::P256 {
                    scalar: self.keys.tls,
                },
                self.keys.cert.clone(),
            )),
            alpn_http: http,
        }
    }

    fn give_up(&mut self) -> bool {
        if !self.cancelled && super::cli::cooperative_busy_check_cancel(&mut Uart::new()) {
            self.cancelled = true;
        }
        self.cancelled || wallclock::monotonic_ms() >= self.deadline_ms
    }

    /// The reason a connection ended, most telling first.
    fn why(&self, else_: Fail) -> Fail {
        if self.cancelled {
            return Fail::Cancelled;
        }
        if let Some(w) = *self.refused.lock() {
            return Fail::Cert(w);
        }
        if wallclock::monotonic_ms() >= self.deadline_ms {
            return Fail::TimedOut;
        }
        else_
    }

    fn address(host: &str) -> Result<[u8; 4], Fail> {
        if !net::is_up() || net::ipv4_config().addr == [0; 4] {
            return Err(Fail::NoNetwork);
        }
        host.parse::<core::net::Ipv4Addr>()
            .map(|a| a.octets())
            .ok()
            .or_else(|| super::dns::resolve_vouched(host))
            .ok_or(Fail::Dns)
    }

    /// One HTTPS request.  `Err(Http(status))` for anything but 2xx.
    fn http(
        &mut self,
        to: &Url,
        path: &str,
        method: &[u8],
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<String, Fail> {
        let ip = Self::address(&to.host)?;
        *self.refused.lock() = None;
        let req = CloudRequest {
            method,
            host: &to.host,
            path,
            headers,
            body,
        };
        let opts = ConnectOptions::mtls(to.port).with_max_response(RESPONSE_CAP);
        let policy = self.policy(true);
        https::clear_abort_request();
        let got = https::https_request_to_peer(ip, &req, opts, policy, || {
            if self.give_up() {
                https::request_abort();
            }
        });
        https::clear_abort_request();
        match got {
            Ok(r) => String::from_utf8(r.body).map_err(|_| Refused::Answer.into()),
            Err(CloudClientError::HttpError(s)) => Err(Fail::Http(s)),
            Err(e) => Err(self.why(match e {
                CloudClientError::NoNetwork => Fail::NoNetwork,
                CloudClientError::TcpConnect
                | CloudClientError::ProxyConnect
                | CloudClientError::PolicyDenied => Fail::Connect,
                CloudClientError::TlsRequired | CloudClientError::EchRejected => Fail::Tls,
                CloudClientError::BufferOverflow => Fail::TooLarge,
                CloudClientError::ParseError | CloudClientError::Truncated => Fail::Closed,
                CloudClientError::Aborted => Fail::TimedOut,
                _ => Fail::Internal,
            })),
        }
    }

    /// SMART Backend Services: where to sign in, then the signed proof.
    fn sign_in(
        &mut self,
        base: &Url,
        client: &str,
        scope: &str,
        at: Option<&Url>,
    ) -> Result<(String, u64), Fail> {
        let at = match at {
            Some(u) => u.clone(),
            None => {
                let path = rules::discovery_path(base);
                let body = self
                    .http(base, &path, b"GET", &[("Accept", "application/json")], &[])
                    .map_err(|e| match e {
                        Fail::Http(_) => Refused::Discovery.into(),
                        e => e,
                    })?;
                rules::token_url(&body, base)?
            }
        };
        let now = wallclock::now_unix_secs().ok_or(Fail::NoClock)?;
        let aud = rules::show_url(&at);
        let jti = rules::hex(&super::crypto::random_bytes(16));
        let claims = smart_auth::SmartJwtClaims {
            iss: client,
            sub: client,
            aud: &aud,
            jti: &jti,
            // SMART allows five minutes at most; clocks differ.
            exp: now + 240,
        };
        let jwt =
            smart_auth::build_jwt_es384(&claims, &self.keys.smart).map_err(|_| Fail::Internal)?;
        let body =
            smart_auth::build_token_request_body(&jwt, &smart_auth::SmartTokenRequest { scope });
        let headers = [
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("Accept", "application/json"),
        ];
        let mut answer =
            self.http(&at, &at.path, b"POST", &headers, &body)
                .map_err(|e| match e {
                    Fail::Http(s) => Fail::SignIn(s),
                    e => e,
                })?;
        let token = rules::parse_token(&answer);
        answer.zeroize();
        Ok(token?)
    }

    /// One MLLP message out, one back, over TLS 1.3 with both certificates.
    fn mllp(&mut self, host: &str, port: u16, message: &[u8]) -> Result<Vec<u8>, Fail> {
        let ip = Self::address(host)?;
        *self.refused.lock() = None;
        let frame = super::mllp::mllp_wrap(message).map_err(|_| Fail::Internal)?;
        let slot = net::tcp_connect_vouched(ip, port, || self.give_up())
            .ok_or_else(|| self.why(Fail::Connect))?;
        let got = self.mllp_on(slot, host, &frame);
        net::client_close(slot);
        got
    }

    fn mllp_on(&mut self, slot: usize, host: &str, frame: &[u8]) -> Result<Vec<u8>, Fail> {
        let mut tls = TlsClientSession::new();
        tls.set_server_name(host.as_bytes());
        tls.set_client_auth(true);
        tls.set_peer_policy(self.policy(false));
        tls.start_handshake();
        let mut decoder = MllpDecoder::new();
        let mut sent = false;
        loop {
            let out = tls.drain_tx();
            if !out.is_empty() {
                net::client_send_all(slot, &out, net::CLIENT_SEND_TIMEOUT_MS)
                    .map_err(|_| self.why(Fail::Closed))?;
            }
            match tls.state {
                TlsClientState::Established if !sent => {
                    sent = true;
                    tls.send_app_data(frame);
                    continue;
                }
                TlsClientState::Established
                | TlsClientState::WaitServerHello
                | TlsClientState::WaitEncryptedHandshake => {}
                _ => return Err(self.why(if sent { Fail::Closed } else { Fail::Tls })),
            }
            if self.give_up() {
                return Err(self.why(Fail::TimedOut));
            }
            net::poll_clients();
            super::svc::service_pump(super::svc::PumpOrigin::ClientWait);
            // Before the drain: bytes that came with the close still count.
            let open = net::client_is_established(slot);
            let incoming = net::client_drain(slot);
            if incoming.is_empty() {
                if !open {
                    return Err(self.why(if sent { Fail::Closed } else { Fail::Tls }));
                }
                core::hint::spin_loop();
                continue;
            }
            tls.feed(&incoming);
            if !tls.rx_buf.is_empty() {
                // Nothing may arrive before the question went out.
                if !sent {
                    return Err(Fail::Hl7Answer);
                }
                decoder.feed(&tls.rx_buf).map_err(|_| Fail::TooLarge)?;
                tls.rx_buf.clear();
                if let Some(m) = decoder.take_message() {
                    return Ok(m);
                }
                if decoder.take_too_large().is_some() {
                    return Err(Fail::TooLarge);
                }
            }
        }
    }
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
    let link = Link {
        keys,
        trust: server.trust,
        deadline_ms: wallclock::monotonic_ms() + BUDGET_MS,
        refused: Arc::new(Mutex::new(None)),
        cancelled: false,
    };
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
                Err(Fail::Http(401)) if first => {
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
        let answer = link.mllp(host, *port, query.as_bytes())?;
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
