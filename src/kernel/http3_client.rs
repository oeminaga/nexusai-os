//! HTTP/3 transport for `https_client` (opt-in, falls back to TCP).
//!
//! Operator setting `net http3 off|auto|on`, persisted in `/etc/http3.conf`
//! and audited (`AuditAction::ConfigChange`, `net_http3_mode`; SOC 2 CC8.1,
//! ISO 27001 A.8.9):
//!   off  (default) never use HTTP/3;
//!   auto           use HTTP/3 for a host after one of its TCP responses
//!                  advertised `Alt-Svc: h3=":443"` (RFC 7838), until the
//!                  advertisement expires — what browsers do;
//!   on             try HTTP/3 first for every HTTPS request.
//! Every attempt falls back to TCP when QUIC cannot complete its handshake
//! (hospital networks often block UDP/443) or fails before the request was
//! sent; a failed host is then skipped for `BROKEN_SECS`.  A request that is
//! not idempotent (POST) is never replayed over TCP once HTTP/3 sent it.
//!
//! Security posture is unchanged from the TCP path: the same TLS 1.3 client
//! (pinning, `CertificateVerify`, X25519MLKEM768), the same NET-001 hostname
//! and IP allow-list (checked by the caller before we run), and HTTP/3 is
//! skipped whenever a CONNECT proxy or ECH is configured, because neither
//! is implemented over QUIC and silently dropping them would break the
//! operator's privacy setting.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU8, Ordering};

use spin::Mutex;

use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::http3::{parse_alt_svc, AltSvc, H3Client, Request};
use crate::kernel::https_client::{CloudClientError, CloudRequest, CloudResponse};
use crate::kernel::logging::{self, LogOutcome};
use crate::kernel::quic_conn::{Config, ConnError, Connection};
use crate::kernel::quic_tls::QuicTls;
use crate::kernel::{fs, net, rng};

pub const HTTP3_CONF_PATH: &str = "/etc/http3.conf";

/// QUIC handshake budget before falling back to TCP.  Shorter than the TCP
/// handshake deadline: a blocked UDP path must not double the latency.
const H3_HANDSHAKE_TIMEOUT_MS: u64 = 3_000;
/// Response idle deadline (same as the TCP path).
const H3_RESPONSE_IDLE_MS: u64 = 30_000;
/// A host whose HTTP/3 attempt failed is not retried for this long.
const BROKEN_SECS: u64 = 300;
/// Hard cap on a buffered response body (same as the TCP path).
const H3_RESPONSE_MAX: usize = 16 * 1024 * 1024;
/// Hosts remembered for `auto`.
const ALT_SVC_CAP: usize = 32;
/// Datagrams queued between `net::poll` and the request loop.
const RX_QUEUE_CAP: usize = 128;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Mode {
    Off = 0,
    Auto = 1,
    On = 2,
}

impl Mode {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::On => "on",
        }
    }
    pub fn parse(s: &[u8]) -> Option<Self> {
        match s {
            b"off" => Some(Self::Off),
            b"auto" => Some(Self::Auto),
            b"on" => Some(Self::On),
            _ => None,
        }
    }
}

static MODE: AtomicU8 = AtomicU8::new(Mode::Off as u8);
static MODE_LOADED: AtomicBool = AtomicBool::new(false);

// Counters for `net http3` (status).
static ATTEMPTS: AtomicU32 = AtomicU32::new(0);
static SUCCESSES: AtomicU32 = AtomicU32::new(0);
static FAILURES: AtomicU32 = AtomicU32::new(0);
static RX_DROPPED: AtomicU32 = AtomicU32::new(0);
static LAST_ERROR: Mutex<Option<&'static str>> = Mutex::new(None);

struct HostEntry {
    host: String,
    /// Uptime second the `h3` advertisement expires (0 = none).
    alt_until: u64,
    /// Uptime second until which HTTP/3 is skipped after a failure.
    broken_until: u64,
}

static HOSTS: Mutex<Vec<HostEntry>> = Mutex::new(Vec::new());

/// One QUIC connection at a time: the receive queue and listener port are
/// global.  A second concurrent request just uses TCP.
static BUSY: AtomicBool = AtomicBool::new(false);
static RX_PORT: AtomicU16 = AtomicU16::new(0);
static RX_SRC: AtomicU32 = AtomicU32::new(0);
static RX_QUEUE: Mutex<VecDeque<Vec<u8>>> = Mutex::new(VecDeque::new());

fn uptime_secs() -> u64 {
    let f = crate::arch::aarch64::counter_frequency_hz();
    if f == 0 {
        return 0;
    }
    crate::kernel::metrics::uptime_ticks() / f
}

fn now_us() -> u64 {
    let f = crate::arch::aarch64::counter_frequency_hz();
    if f == 0 {
        return 0;
    }
    let t = crate::kernel::metrics::uptime_ticks();
    // ticks * 1e6 / f without overflowing for long uptimes.
    (t / f) * 1_000_000 + (t % f) * 1_000_000 / f
}

// ── Mode ──────────────────────────────────────────────────────────────────

fn ensure_loaded() {
    if MODE_LOADED.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut buf = [0u8; 64];
    let Ok(n) = fs::read_file_path(HTTP3_CONF_PATH, &mut buf) else {
        return;
    };
    let text = &buf[..n];
    let value = text
        .split(|&b| b == b'\n')
        .find_map(|l| l.strip_prefix(b"mode="))
        .map(|v| v.trim_ascii());
    match value.and_then(Mode::parse) {
        Some(m) => MODE.store(m as u8, Ordering::Release),
        None => logging::log_security(
            0,
            "http3",
            "config-load",
            HTTP3_CONF_PATH,
            LogOutcome::Failure,
            "decode-rejected-using-off",
        ),
    }
}

pub fn mode() -> Mode {
    ensure_loaded();
    match MODE.load(Ordering::Acquire) {
        1 => Mode::Auto,
        2 => Mode::On,
        _ => Mode::Off,
    }
}

/// Apply and persist a new mode (operator command).  The live mode changes
/// even when the write fails; both outcomes are audited.
pub fn set_mode(m: Mode) -> Result<(), &'static str> {
    ensure_loaded();
    MODE.store(m as u8, Ordering::Release);
    let text = alloc::format!("mode={}\n", m.name());
    let hash = crate::kernel::crypto::crc32(text.as_bytes());
    let _ = fs::create_dir_path("/etc");
    if fs::upsert_file_path(HTTP3_CONF_PATH, text.as_bytes()).is_err() {
        audit_log(
            0,
            AuditAction::ConfigChange,
            "net_http3_mode_unsaved",
            AuditResult::Failure,
            hash,
        );
        return Err("applied but not saved: cannot write /etc/http3.conf");
    }
    audit_log(
        0,
        AuditAction::ConfigChange,
        "net_http3_mode",
        AuditResult::Success,
        hash,
    );
    logging::log_security(
        0,
        "http3",
        "set-mode",
        m.name(),
        LogOutcome::Success,
        "operator",
    );
    Ok(())
}

// ── Host memory (Alt-Svc + broken marks) ───────────────────────────────────

fn with_host<R>(host: &str, f: impl FnOnce(&mut HostEntry) -> R) -> R {
    let mut hosts = HOSTS.lock();
    if let Some(i) = hosts.iter().position(|h| h.host.eq_ignore_ascii_case(host)) {
        return f(&mut hosts[i]);
    }
    if hosts.len() >= ALT_SVC_CAP {
        hosts.remove(0);
    }
    hosts.push(HostEntry {
        host: String::from(host),
        alt_until: 0,
        broken_until: 0,
    });
    let last = hosts.len() - 1;
    f(&mut hosts[last])
}

/// Called by the TCP path with a response's `Alt-Svc` value.
pub fn note_alt_svc(host: &str, value: &str) {
    if mode() != Mode::Auto {
        return;
    }
    match parse_alt_svc(value) {
        AltSvc::H3 { max_age_secs } => {
            let until = uptime_secs() + max_age_secs;
            with_host(host, |h| h.alt_until = until);
        }
        AltSvc::Clear => with_host(host, |h| h.alt_until = 0),
        AltSvc::None => {}
    }
}

fn should_try(host: &str) -> bool {
    let m = mode();
    if m == Mode::Off {
        return false;
    }
    let now = uptime_secs();
    let hosts = HOSTS.lock();
    let entry = hosts.iter().find(|h| h.host.eq_ignore_ascii_case(host));
    if entry.is_some_and(|h| h.broken_until > now) {
        return false;
    }
    m == Mode::On || entry.is_some_and(|h| h.alt_until > now)
}

fn mark_broken(host: &str, why: &'static str) {
    let until = uptime_secs() + BROKEN_SECS;
    with_host(host, |h| h.broken_until = until);
    FAILURES.fetch_add(1, Ordering::Relaxed);
    *LAST_ERROR.lock() = Some(why);
    logging::log_network(
        0,
        "https-client",
        "h3-fallback",
        host,
        LogOutcome::Failure,
        why,
    );
}

/// `net http3` status lines.
pub fn status_lines() -> Vec<String> {
    let m = mode();
    let mut out = alloc::vec![alloc::format!(
        "net http3: mode={} attempts={} ok={} failures={} rx_dropped={} last_error={}",
        m.name(),
        ATTEMPTS.load(Ordering::Relaxed),
        SUCCESSES.load(Ordering::Relaxed),
        FAILURES.load(Ordering::Relaxed),
        RX_DROPPED.load(Ordering::Relaxed),
        LAST_ERROR.lock().unwrap_or("none"),
    )];
    let now = uptime_secs();
    for h in HOSTS.lock().iter() {
        let alt = h.alt_until.saturating_sub(now);
        let broken = h.broken_until.saturating_sub(now);
        if alt == 0 && broken == 0 {
            continue;
        }
        out.push(alloc::format!(
            "net http3 host: {} alt-svc={}s skip={}s",
            h.host,
            alt,
            broken
        ));
    }
    out
}

// ── UDP receive path ──────────────────────────────────────────────────────

/// `net::poll` hands every datagram for our port here (core 0).
fn on_udp(port: u16, src_ip: [u8; 4], payload: &[u8]) {
    if port != RX_PORT.load(Ordering::Acquire)
        || u32::from_be_bytes(src_ip) != RX_SRC.load(Ordering::Acquire)
    {
        return;
    }
    let mut q = RX_QUEUE.lock();
    if q.len() >= RX_QUEUE_CAP {
        RX_DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    q.push_back(payload.to_vec());
}

struct Listener {
    port: u16,
}

impl Listener {
    fn open(dst_ip: [u8; 4]) -> Self {
        let mut r = [0u8; 2];
        rng::getrandom(&mut r);
        let port = 49152 + (u16::from_be_bytes(r) % 16384);
        RX_QUEUE.lock().clear();
        RX_SRC.store(u32::from_be_bytes(dst_ip), Ordering::Release);
        RX_PORT.store(port, Ordering::Release);
        net::register_udp_listener(port, on_udp);
        Self { port }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        net::unregister_udp_listener(self.port);
        RX_PORT.store(0, Ordering::Release);
        RX_QUEUE.lock().clear();
    }
}

struct BusyGuard;
impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

// ── Request ───────────────────────────────────────────────────────────────

/// `None` = not attempted, or failed before the request went out (safe to
/// retry over TCP); `Some(result)` = the final answer.
type H3Outcome = Option<Result<CloudResponse, CloudClientError>>;

/// Streaming body callback (the TCP path's `on_body_chunk`).
type BodySink<'a, 's> = Option<&'a mut (dyn FnMut(&[u8]) + 's)>;

fn idempotent(method: &[u8]) -> bool {
    matches!(method, b"GET" | b"HEAD" | b"PUT" | b"DELETE" | b"OPTIONS")
}

fn conn_error_name(e: Option<&ConnError>) -> &'static str {
    match e {
        Some(ConnError::Tls(_)) => "tls-alert",
        Some(ConnError::PeerClosed { .. }) => "peer-closed",
        Some(ConnError::IdleTimeout) => "idle-timeout",
        Some(ConnError::VersionNegotiation) => "version-negotiation",
        Some(ConnError::StatelessReset) => "stateless-reset",
        Some(ConnError::Transport { reason, .. }) => reason,
        Some(ConnError::LocalClose) | None => "closed",
    }
}

/// Try `req` over HTTP/3.  `None` = not attempted or failed in a way that
/// is safe to retry over TCP (the caller then continues on TCP);
/// `Some(result)` = the final answer for this request.
pub fn try_request<'s>(
    dst_ip: [u8; 4],
    req: &CloudRequest<'_>,
    proxied_or_ech: bool,
    progress: &mut dyn FnMut(),
    on_body_chunk: BodySink<'_, 's>,
) -> H3Outcome {
    if proxied_or_ech || !should_try(req.host) {
        return None;
    }
    run(dst_ip, 443, req, progress, on_body_chunk)
}

fn run<'s>(
    dst_ip: [u8; 4],
    dst_port: u16,
    req: &CloudRequest<'_>,
    progress: &mut dyn FnMut(),
    mut on_body_chunk: BodySink<'_, 's>,
) -> H3Outcome {
    if BUSY.swap(true, Ordering::AcqRel) {
        return None;
    }
    let _busy = BusyGuard;
    ATTEMPTS.fetch_add(1, Ordering::Relaxed);
    logging::log_network(
        0,
        "https-client",
        "h3-attempt",
        req.host,
        LogOutcome::Info,
        "quic-v1",
    );

    let listener = Listener::open(dst_ip);
    let mut random = [0u8; 16];
    rng::getrandom(&mut random);
    let cfg = Config::default();
    let params = Connection::<QuicTls>::local_params(&cfg, &random).encode_client();
    let conn = Connection::new(QuicTls::new(req.host.as_bytes(), params), cfg, random);
    let mut h3 = H3Client::new(conn);

    // Header names must be lowercase in HTTP/3 (RFC 9114 §4.2).
    let lower: Vec<(String, &str)> = req
        .headers
        .iter()
        .map(|(n, v)| (n.to_ascii_lowercase(), *v))
        .collect();
    let headers: Vec<(&str, &str)> = lower.iter().map(|(n, v)| (n.as_str(), *v)).collect();
    let method = core::str::from_utf8(req.method).unwrap_or("GET");

    let start = now_us();
    let mut last_rx = start;
    let mut stream: Option<u64> = None;
    let mut got_head = false;
    let mut body: Vec<u8> = Vec::new();
    let result: Option<Result<CloudResponse, CloudClientError>> = loop {
        if crate::kernel::https_client::abort_requested() {
            break Some(Err(CloudClientError::Aborted));
        }
        let now = now_us();
        while let Some(d) = h3.conn.poll_transmit(now) {
            let _ = net::udp_send(listener.port, dst_ip, dst_port, &d);
        }
        if !h3.conn.is_established() && now.saturating_sub(start) > H3_HANDSHAKE_TIMEOUT_MS * 1000 {
            mark_broken(req.host, "handshake-timeout");
            break None;
        }
        if now.saturating_sub(last_rx) > H3_RESPONSE_IDLE_MS * 1000 {
            if stream.is_some() && !idempotent(req.method) {
                break Some(Err(CloudClientError::TlsRequired));
            }
            mark_broken(req.host, "response-idle-timeout");
            break None;
        }
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        progress();
        let batch: Vec<Vec<u8>> = RX_QUEUE.lock().drain(..).collect();
        let now = now_us();
        if batch.is_empty() {
            if h3.conn.next_timeout().is_some_and(|t| t <= now) {
                h3.conn.on_timeout(now);
            }
        } else {
            last_rx = now;
            for d in &batch {
                h3.conn.recv_datagram(now, d);
            }
        }
        h3.pump();
        if h3.conn.is_closed() || h3.error().is_some() {
            let why = conn_error_name(h3.conn.error());
            if got_head || (stream.is_some() && !idempotent(req.method)) {
                *LAST_ERROR.lock() = Some(why);
                break Some(Err(CloudClientError::TlsRequired));
            }
            mark_broken(req.host, why);
            break None;
        }
        if stream.is_none() && h3.conn.is_established() {
            let r = Request {
                method,
                authority: req.host,
                path: req.path,
                headers: &headers,
                body: req.body,
            };
            match h3.send_request(&r) {
                Ok(id) => stream = Some(id),
                Err(_) => {
                    mark_broken(req.host, "send-request");
                    break None;
                }
            }
        }
        let Some(id) = stream else { continue };
        if h3.response(id).is_some() {
            got_head = true;
        }
        let chunk = h3.take_body(id);
        if !chunk.is_empty() {
            if let Some(sink) = on_body_chunk.as_deref_mut() {
                sink(&chunk);
            } else if body.len() + chunk.len() > H3_RESPONSE_MAX {
                break Some(Err(CloudClientError::BufferOverflow));
            } else {
                body.extend_from_slice(&chunk);
            }
        }
        if h3.request_error(id).is_some() {
            if !got_head && idempotent(req.method) {
                mark_broken(req.host, "request-error");
                break None;
            }
            break Some(Err(CloudClientError::ParseError));
        }
        if h3.is_complete(id) {
            let status = h3.response(id).map_or(0, |h| h.status);
            break Some(Ok(CloudResponse {
                status,
                body: core::mem::take(&mut body),
            }));
        }
    };

    // Graceful close: one CONNECTION_CLOSE datagram, best effort.
    h3.close();
    if let Some(d) = h3.conn.poll_transmit(now_us()) {
        let _ = net::udp_send(listener.port, dst_ip, dst_port, &d);
    }
    drop(listener);

    match result {
        Some(Ok(resp)) => {
            SUCCESSES.fetch_add(1, Ordering::Relaxed);
            // A completed exchange proves UDP reaches this host: lift any
            // earlier skip so `on`/`auto` use HTTP/3 again at once.
            with_host(req.host, |h| h.broken_until = 0);
            let detail = alloc::format!("h3 status={}", resp.status);
            let outcome = if resp.status / 100 == 2 {
                LogOutcome::Success
            } else {
                LogOutcome::Failure
            };
            logging::log_network(0, "https-client", method, req.host, outcome, &detail);
            if resp.status / 100 != 2 {
                return Some(Err(CloudClientError::HttpError(resp.status)));
            }
            Some(Ok(resp))
        }
        other => other,
    }
}

// ── Probe (`net http3 probe <host> [path]`) ───────────────────────────────

/// One GET over HTTP/3 only — no TCP fallback — for operators checking
/// whether a destination (and the network path) supports it.  The host is
/// operator-named, so like `web-search configure` and `llm remote` it is
/// added to the `NetPolicy` allow-list (host + resolved /32); the TLS leaf
/// pin still applies, so `server-pin strict on` needs `server-pin add`.
pub fn probe(target: &str, path: &str) -> Result<String, &'static str> {
    if !net::is_up() {
        return Err("network is down");
    }
    let (host, port) = match target.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| "bad port")?),
        None => (target, 443),
    };
    let np = &crate::kernel::net_policy::NET_POLICY;
    let ip = if let Some(ip) = parse_ipv4(host) {
        ip
    } else {
        np.add_allow_host(host)
            .map_err(|_| "host rejected by NetPolicy")?;
        crate::kernel::dns::resolve(host).ok_or("DNS resolve failed")?
    };
    let _ = np.add_allow_host(host);
    let cidr = alloc::format!("{}.{}.{}.{}/32", ip[0], ip[1], ip[2], ip[3]);
    let _ = np.add_allow_cidr(&cidr);
    if !np.is_allowed(host) || !np.is_ip_allowed(ip) {
        return Err("destination denied by NetPolicy");
    }
    let req = CloudRequest {
        method: b"GET",
        host,
        path,
        headers: &[("user-agent", "nexusai-http3-probe")],
        body: &[],
    };
    let t0 = now_us();
    match run(ip, port, &req, &mut || {}, None) {
        Some(Ok(resp)) => Ok(alloc::format!(
            "net http3 probe: ok status={} bytes={} ms={}",
            resp.status,
            resp.body.len(),
            (now_us() - t0) / 1000
        )),
        Some(Err(CloudClientError::HttpError(s))) => Ok(alloc::format!(
            "net http3 probe: ok status={s} ms={} (non-2xx)",
            (now_us() - t0) / 1000
        )),
        Some(Err(_)) => Err("request failed after the handshake"),
        None => Err(LAST_ERROR.lock().unwrap_or("no HTTP/3 (busy or failed)")),
    }
}

fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut n = 0;
    for part in s.split('.') {
        if n >= 4 {
            return None;
        }
        out[n] = part.parse::<u8>().ok()?;
        n += 1;
    }
    (n == 4).then_some(out)
}
