//! One connection to a hospital's server (2026-12-23): keys, trust, TLS, MLLP,
//! HTTPS and the SMART sign-in.
//!
//! Moved out of `med_remote_svc` so that reading (`medical remote`) and sending
//! results share one implementation.  Who may connect where, the switches and
//! the audit rows stay with the callers: nothing here asks who is calling.
//! Every caller keeps its own keys in its own file.
//!
//! Classical TLS 1.3 certificates and key exchange are accepted for servers an
//! Admin entered in `medical remote` or `medical send`, each with its
//! certificate's or its CA's SHA-256, and for no other (owner decision
//! 2026-12-23).  There is one `tls_client::PeerPolicy` path for both, on
//! purpose without a switch between them: X25519MLKEM768 is offered first,
//! nothing here is permissive, and the build-wide `ALLOW_CLASSICAL` is not
//! touched.

use super::https_client::{self as https, CloudClientError, CloudRequest, ConnectOptions};
use super::identity_material::IdentityKey;
pub use super::med_remote::LinkFail;
use super::med_remote::{self as rules, Refused, Stored, Trust, Url};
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

const KEY_MAGIC: &[u8; 8] = b"NXRMKEY1";
/// One request from the operator's view, sign-in included.
const BUDGET_MS: u64 = 45_000;
const RESPONSE_CAP: usize = 1024 * 1024;
const CERT_DAYS: u64 = 5 * 365;
/// How long `handshake` waits for a refusal of the device's certificate.
const REFUSAL_WAIT_MS: u64 = 2_000;

/// One exchange at a time: the client loops pump the console and the
/// services, and `https_client`'s abort flag is one for the whole device.
static BUSY: AtomicBool = AtomicBool::new(false);

/// Shared by reading and sending (2026-12-23): one guard for the device, held
/// only during a network exchange.
pub struct Running(());

impl Running {
    pub fn start() -> Result<Self, LinkFail> {
        if BUSY.swap(true, Ordering::Acquire) {
            return Err(LinkFail::Busy);
        }
        Ok(Self(()))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

// ── Keys ────────────────────────────────────────────────────────────────────

/// P-384 signs the SMART assertion, P-256 is the TLS client key, `cert` its
/// self-signed certificate.
#[derive(Clone)]
pub struct Keys {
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

pub(crate) fn make_dirs() {
    for d in ["/etc", "/etc/agentic", "/etc/agentic/medical"] {
        let _ = super::fs::create_dir_path(d);
    }
}

/// `med_remote::stored` for the file at `path`, as read at boot.
pub(crate) fn at_boot<T>(path: &str, file: Result<Option<T>, ()>) -> (Stored, Option<T>) {
    use super::fs;
    // The volume that did not mount was replaced by an empty one in RAM.
    let mounted = fs::persistence_degraded().is_none()
        && !matches!(fs::stat_path("/"), Err(fs::FsError::NotInitialized));
    // A power cut inside a checkpoint: older files may be missing.
    let whole = fs::mount_outcome() != fs::MountOutcome::MountedIncompleteCheckpoint;
    let missing = matches!(file, Ok(None));
    let got = rules::stored(mounted, whole, file);
    if missing && got.0 == Stored::Unreadable {
        make_dirs();
        // Creates only: it refuses a name that is there.
        let _ = fs::create_file_path(path, rules::LOST.as_bytes());
    }
    got
}

/// `Ok(None)` = there is no such file; any other trouble is an error.
pub(crate) fn read_stored(path: &str, cap: usize) -> Result<Option<Vec<u8>>, ()> {
    let mut buf = alloc::vec![0u8; cap];
    match super::fs::read_file_path(path, &mut buf) {
        Ok(n) => {
            buf.truncate(n);
            Ok(Some(buf))
        }
        Err(super::fs::FsError::NotFound) => Ok(None),
        Err(_) => Err(()),
    }
}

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

/// A line on the local console, in no log.
pub fn tell(line: &str) {
    let mut uart = crate::drivers::uart::Uart::new();
    uart.write_echo(line.as_bytes());
    uart.write_echo(b"\r\n");
}

/// A new pair of keys with its certificate; needs the clock.
pub fn make_keys() -> Result<Keys, LinkFail> {
    let now = wallclock::now_unix_secs().ok_or(LinkFail::NoClock)?;
    let smart =
        scalar::<48>(|k| smart_auth::Es384Public::of(k).is_ok()).ok_or(LinkFail::Internal)?;
    let tls = scalar::<32>(|k| p256::ecdsa::SigningKey::from_slice(k).is_ok())
        .ok_or(LinkFail::Internal)?;
    let mut serial = [0u8; 16];
    serial.copy_from_slice(&super::crypto::random_bytes(16));
    // A day back: the server's clock may be behind this one.
    let cert = rules::client_cert(
        &tls,
        &serial,
        now.saturating_sub(86_400),
        now + CERT_DAYS * 86_400,
    )
    .ok_or(LinkFail::Internal)?;
    Ok(Keys { smart, tls, cert })
}

/// `Ok(None)` = no such file, an error = one that does not read whole.
pub(crate) fn stored_keys(path: &str) -> Result<Option<Keys>, ()> {
    let Some(mut b) = read_stored(path, 4096)? else {
        return Ok(None);
    };
    let k = keys_from(&b);
    b.zeroize();
    k.ok_or(()).map(Some)
}

/// TEST ONLY (`fault inject med-key-save-fail|ok`): the key file does not write.
#[cfg(feature = "fault-injection")]
pub static FAIL_KEY_SAVE: AtomicBool = AtomicBool::new(false);

/// `path` must be a kernel-only file (`fs_write_policy::KERNEL_ONLY_PATHS`):
/// it holds the private halves.
pub fn save_keys(path: &str, k: &Keys) -> bool {
    #[cfg(feature = "fault-injection")]
    if FAIL_KEY_SAVE.load(Ordering::Relaxed) {
        return false;
    }
    let mut b = Vec::with_capacity(90 + k.cert.len());
    b.extend_from_slice(KEY_MAGIC);
    b.extend_from_slice(&k.smart);
    b.extend_from_slice(&k.tls);
    b.extend_from_slice(&u16::try_from(k.cert.len()).unwrap_or(0).to_be_bytes());
    b.extend_from_slice(&k.cert);
    make_dirs();
    let saved = super::fs::upsert_file_path(path, &b).is_ok();
    b.zeroize();
    saved
}

impl Keys {
    /// The public half of the sign-in key, as the hospital registers it.
    pub fn jwks(&self) -> Result<String, LinkFail> {
        Ok(smart_auth::Es384Public::of(&self.smart)
            .map_err(|_| LinkFail::Internal)?
            .jwks())
    }

    #[must_use]
    pub fn cert_der(&self) -> &[u8] {
        &self.cert
    }
}

// ── One connection ──────────────────────────────────────────────────────────

/// One request (or a sign-in and a request) to one server.
pub struct Link {
    keys: Keys,
    trust: Trust,
    deadline_ms: u64,
    /// The server's certificate in the running call, from inside the
    /// handshake: not seen yet, accepted, or refused and why.  One value, so
    /// a refused certificate can never also count as accepted.
    verdict: Arc<Mutex<Verdict>>,
    cancelled: bool,
    arrived: bool,
    granted: Option<String>,
}

type Verdict = Option<Result<(), &'static str>>;

impl Link {
    /// The time for everything done over this link starts here.
    #[must_use]
    pub fn new(keys: Keys, trust: Trust) -> Self {
        Self {
            keys,
            trust,
            deadline_ms: wallclock::monotonic_ms() + BUDGET_MS,
            verdict: Arc::new(Mutex::new(None)),
            cancelled: false,
            arrived: false,
            granted: None,
        }
    }

    /// The scopes the last `sign_in` was granted; `None` when the server named
    /// none.
    #[must_use]
    pub fn granted(&self) -> Option<&str> {
        self.granted.as_deref()
    }

    /// Whether the last `http` or `mllp` call may have reached the server.
    /// `false` is a promise, `true` is not: a result reported as "not sent"
    /// although it arrived would be sent, and filed, twice.
    ///
    /// Ask directly after the call that carried the result: every later one
    /// overwrites it, and `sign_in` makes calls of its own.  After a failed
    /// `sign_in` do not ask at all: the result was not sent, whatever this
    /// says about the sign-in.
    #[must_use]
    pub fn may_have_arrived(&self) -> bool {
        self.arrived
    }

    fn policy(&self, http: bool) -> PeerPolicy {
        let trust = match self.trust {
            Trust::Ca(f) => PeerTrust::Ca(f),
            Trust::Leaf(f) => PeerTrust::Leaf(f),
        };
        let verdict = self.verdict.clone();
        PeerPolicy {
            authenticate: Box::new(move |host, chain| {
                let d = server_pin::verify_peer(host, chain, trust, wallclock::now_unix_secs());
                *verdict.lock() = Some(match d {
                    PinDecision::Allow | PinDecision::AllowChain => Ok(()),
                    PinDecision::DenyChain(why) => Err(why),
                    PinDecision::DenyRevoked => Err("on the revocation list"),
                    _ => Err("not the certificate entered"),
                });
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
    fn why(&self, else_: LinkFail) -> LinkFail {
        if self.cancelled {
            return LinkFail::Cancelled;
        }
        if let Some(Err(w)) = *self.verdict.lock() {
            return LinkFail::Cert(w);
        }
        if wallclock::monotonic_ms() >= self.deadline_ms {
            return LinkFail::TimedOut;
        }
        else_
    }

    fn address(host: &str) -> Result<[u8; 4], LinkFail> {
        if !net::is_up() || net::ipv4_config().addr == [0; 4] {
            return Err(LinkFail::NoNetwork);
        }
        host.parse::<core::net::Ipv4Addr>()
            .map(|a| a.octets())
            .ok()
            .or_else(|| super::dns::resolve_vouched(host))
            .ok_or(LinkFail::Dns)
    }

    /// One HTTPS request.  `Err(Http(status))` for anything but 2xx.
    pub fn http(
        &mut self,
        to: &Url,
        path: &str,
        method: &[u8],
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<String, LinkFail> {
        // First, so that a call that ends before its handshake is not judged
        // by the certificate of the call before it.
        *self.verdict.lock() = None;
        self.arrived = false;
        let got = self.http_once(to, path, method, headers, body);
        keep_events();
        let accepted = matches!(*self.verdict.lock(), Some(Ok(())));
        self.arrived = match &got {
            Ok(_) => true,
            Err(f) => rules::http_arrived(*f, accepted),
        };
        got
    }

    fn http_once(
        &mut self,
        to: &Url,
        path: &str,
        method: &[u8],
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<String, LinkFail> {
        let ip = Self::address(&to.host)?;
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
            Ok(r) => String::from_utf8(r.body).map_err(|_| LinkFail::Answer),
            Err(CloudClientError::HttpError(s)) => Err(LinkFail::Http(s)),
            Err(e) => Err(self.why(match e {
                CloudClientError::NoNetwork => LinkFail::NoNetwork,
                CloudClientError::TcpConnect
                | CloudClientError::ProxyConnect
                | CloudClientError::PolicyDenied => LinkFail::Connect,
                CloudClientError::TlsRequired | CloudClientError::EchRejected => LinkFail::Tls,
                CloudClientError::BufferOverflow => LinkFail::TooLarge,
                CloudClientError::ParseError | CloudClientError::Truncated => LinkFail::Closed,
                CloudClientError::Aborted => LinkFail::TimedOut,
                CloudClientError::Oom => LinkFail::NoMemory,
                _ => LinkFail::Internal,
            })),
        }
    }

    /// SMART Backend Services: where to sign in, then the signed proof.
    pub fn sign_in(
        &mut self,
        base: &Url,
        client: &str,
        scope: &str,
        at: Option<&Url>,
    ) -> Result<(String, u64), LinkFail> {
        self.granted = None;
        let at = match at {
            Some(u) => u.clone(),
            None => {
                let path = rules::discovery_path(base);
                let body = self
                    .http(base, &path, b"GET", &[("Accept", "application/json")], &[])
                    .map_err(|e| match e {
                        LinkFail::Http(_) => LinkFail::Discovery,
                        e => e,
                    })?;
                rules::token_url(&body, base).map_err(sign_in_refused)?
            }
        };
        let now = wallclock::now_unix_secs().ok_or(LinkFail::NoClock)?;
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
        let mut jwt = smart_auth::build_jwt_es384(&claims, &self.keys.smart)
            .map_err(|_| LinkFail::Internal)?;
        let mut body =
            smart_auth::build_token_request_body(&jwt, &smart_auth::SmartTokenRequest { scope });
        let headers = [
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("Accept", "application/json"),
        ];
        let got = self.http(&at, &at.path, b"POST", &headers, &body);
        // Good for a token until it expires, so it goes before any return: a
        // sign-in that failed may leave it unused (2026-12-23).
        jwt.zeroize();
        body.zeroize();
        let mut answer = got.map_err(|e| match e {
            LinkFail::Http(s) => LinkFail::SignIn(s),
            e => e,
        })?;
        let token = rules::parse_token(&answer);
        self.granted = rules::token_scopes(&answer);
        answer.zeroize();
        token.map_err(sign_in_refused)
    }

    /// One MLLP message out, one back, over TLS 1.3 with both certificates.
    pub fn mllp(&mut self, host: &str, port: u16, message: &[u8]) -> Result<Vec<u8>, LinkFail> {
        *self.verdict.lock() = None;
        self.arrived = false;
        let ip = Self::address(host)?;
        let frame = super::mllp::mllp_wrap(message).map_err(|_| LinkFail::Internal)?;
        let slot = net::tcp_connect_vouched(ip, port, || self.give_up())
            .ok_or_else(|| self.why(LinkFail::Connect))?;
        let got = self.mllp_on(slot, host, &frame);
        net::client_close(slot);
        keep_events();
        got
    }

    fn mllp_on(&mut self, slot: usize, host: &str, frame: &[u8]) -> Result<Vec<u8>, LinkFail> {
        let mut tls = self.mllp_session(host);
        let mut decoder = MllpDecoder::new();
        let mut sent = false;
        loop {
            let out = tls.drain_tx();
            if !out.is_empty() {
                net::client_send_all(slot, &out, net::CLIENT_SEND_TIMEOUT_MS)
                    .map_err(|_| self.why(LinkFail::Closed))?;
            }
            match tls.state {
                TlsClientState::Established if !sent => {
                    sent = true;
                    // Before the bytes move: from here no error can say that
                    // the server has nothing.
                    self.arrived = true;
                    tls.send_app_data(frame);
                    continue;
                }
                TlsClientState::Established
                | TlsClientState::WaitServerHello
                | TlsClientState::WaitEncryptedHandshake => {}
                _ => {
                    return Err(self.why(if sent {
                        LinkFail::Closed
                    } else {
                        LinkFail::Tls
                    }))
                }
            }
            if self.give_up() {
                return Err(self.why(LinkFail::TimedOut));
            }
            net::poll_clients();
            super::svc::service_pump(super::svc::PumpOrigin::ClientWait);
            // Before the drain: bytes that came with the close still count.
            let open = net::client_is_established(slot);
            let incoming = net::client_drain(slot);
            if incoming.is_empty() {
                if !open {
                    return Err(self.why(if sent {
                        LinkFail::Closed
                    } else {
                        LinkFail::Tls
                    }));
                }
                core::hint::spin_loop();
                continue;
            }
            tls.feed(&incoming);
            if !tls.rx_buf.is_empty() {
                // Nothing may arrive before the question went out.
                if !sent {
                    return Err(LinkFail::Answer);
                }
                decoder.feed(&tls.rx_buf).map_err(|_| LinkFail::TooLarge)?;
                tls.rx_buf.clear();
                if let Some(m) = decoder.take_message() {
                    return Ok(m);
                }
                if decoder.take_too_large().is_some() {
                    return Err(LinkFail::TooLarge);
                }
            }
        }
    }

    fn mllp_session(&self, host: &str) -> TlsClientSession {
        let mut tls = TlsClientSession::new();
        tls.set_server_name(host.as_bytes());
        tls.set_client_auth(true);
        tls.set_peer_policy(self.policy(false));
        tls.start_handshake();
        tls
    }

    /// The MLLP handshake with both certificates and no message: a test of an
    /// entry whose server would file whatever it is sent (2026-12-23).
    pub fn handshake(&mut self, host: &str, port: u16) -> Result<(), LinkFail> {
        *self.verdict.lock() = None;
        let ip = Self::address(host)?;
        let slot = net::tcp_connect_vouched(ip, port, || self.give_up())
            .ok_or_else(|| self.why(LinkFail::Connect))?;
        let got = self.handshake_on(slot, host);
        net::client_close(slot);
        keep_events();
        got
    }

    /// A TLS 1.3 client is established before the server has looked at the
    /// client certificate, so a refusal comes as an alert (or a close) after
    /// it: only `REFUSAL_WAIT_MS` of silence is success.
    fn handshake_on(&mut self, slot: usize, host: &str) -> Result<(), LinkFail> {
        let mut tls = self.mllp_session(host);
        let mut quiet_until = None;
        loop {
            let out = tls.drain_tx();
            if !out.is_empty() {
                net::client_send_all(slot, &out, net::CLIENT_SEND_TIMEOUT_MS)
                    .map_err(|_| self.why(LinkFail::Tls))?;
            }
            match tls.state {
                TlsClientState::Established => {
                    quiet_until.get_or_insert_with(|| wallclock::monotonic_ms() + REFUSAL_WAIT_MS);
                }
                TlsClientState::WaitServerHello | TlsClientState::WaitEncryptedHandshake => {}
                _ => return Err(self.why(LinkFail::Tls)),
            }
            if self.give_up() {
                return Err(self.why(LinkFail::TimedOut));
            }
            net::poll_clients();
            super::svc::service_pump(super::svc::PumpOrigin::ClientWait);
            // Before the drain: an alert that came with the close still counts.
            let open = net::client_is_established(slot);
            let incoming = net::client_drain(slot);
            if incoming.is_empty() {
                if !open {
                    return Err(self.why(LinkFail::Tls));
                }
                if quiet_until.is_some_and(|t| wallclock::monotonic_ms() >= t) {
                    return Ok(());
                }
                core::hint::spin_loop();
                continue;
            }
            tls.feed(&incoming);
            // As in `mllp_on`: nothing may arrive before a message went out.
            if !tls.rx_buf.is_empty() {
                return Err(LinkFail::Answer);
            }
        }
    }
}

/// A connection adds about 18 events and the queue holds 64: one send lost up
/// to 12 while an app ran (QEMU run, 2026-12-24).  As `med_send_svc::keep_rows`,
/// every caller runs in the console dispatcher, where file writes are legal.
fn keep_events() {
    super::logging::flush_if_pressured();
}

/// `token_url` and `parse_token` give these three; `Answer` cannot come.
fn sign_in_refused(r: Refused) -> LinkFail {
    match r {
        Refused::Discovery => LinkFail::Discovery,
        Refused::TokenElsewhere => LinkFail::TokenElsewhere,
        Refused::Token => LinkFail::Token,
        _ => LinkFail::Answer,
    }
}
