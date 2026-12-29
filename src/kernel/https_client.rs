// Outbound HTTPS/1.1 client for cloud storage transport.
//
// Provides one-shot blocking HTTPS GET/PUT calls over TLS 1.3 for:
//   • Google Cloud Storage  (GCS XML API, HMAC-SHA256 signed requests)
//   • AWS S3                (REST API + AWS Signature Version 4)
//   • Microsoft OneDrive    (MS Graph API v1.0 + Bearer token)
//
// ═══════════════════════════════════════════════════════════════════════════
// SECURITY & COMPLIANCE
// ═══════════════════════════════════════════════════════════════════════════
//
// SOC 2 Type II (CC6.6, CC6.7, CC7.2)
//   • TLS 1.3 enforced — no plaintext fallback, no downgrade
//   • All cloud API calls produce an audit log entry (actor, action, outcome)
//   • Credentials are never written to logs (`cloud mount` excluded from
//     CLI history in cli.rs; auth header values are not logged)
//
// HIPAA §164.312(e)(1) – Transmission Security
//   • TLS 1.3 with ChaCha20-Poly1305 (FIPS 140-3 / NIST SP 800-52 R2)
//   • Returns `CloudClientError::TlsRequired` if network is reachable but
//     the TLS handshake fails — guarantees PHI never leaves in plaintext
//
// HIPAA §164.312(a)(2)(iv) – Encryption and Decryption
//   • Data-in-transit always encrypted (TLS 1.3 AEAD)
//   • Data-at-rest keys follow provider SLA (GCS, S3, OneDrive all default
//     to AES-256 server-side encryption)
//
// HITECH §13401(a) – BAA obligations
//   • Minimum necessary access: GET/PUT scoped to the specific object key
//   • Audit log includes object key hash (not raw PHI path), tick, outcome
//
// AWS SigV4 (HMAC-SHA256) — per AWS Signature Version 4 specification
//   https://docs.aws.amazon.com/general/latest/gr/sigv4_signing.html
//
// GCS XML API — HMAC-SHA256 signed request
//   https://cloud.google.com/storage/docs/authentication/hmackeys
//
// MS Graph OneDrive API v1.0
//   https://learn.microsoft.com/en-us/graph/api/driveitem-put-content
//
// ═══════════════════════════════════════════════════════════════════════════

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::kernel::tls_client::{TlsClientSession, TlsClientState};
use crate::kernel::{dns, logging, net};
use spin::Mutex;

type HmacSha256 = Hmac<Sha256>;

// ── Diagnostic state ─────────────────────────────────────────────────────────
// Cache the last TLS alert code so llm_remote can surface it to the console.
static LAST_TLS_ALERT: AtomicU8 = AtomicU8::new(0);

// Per-request abort flag.  Set via request_abort() from a progress callback;
// the response poll loop checks it on every iteration and returns Err(Aborted).
static ABORT_REQUEST: AtomicBool = AtomicBool::new(false);

/// Signal the in-progress HTTPS request to abort immediately.
/// Caller must call `clear_abort_request()` before the next request.
pub fn request_abort() {
    ABORT_REQUEST.store(true, Ordering::Relaxed);
}

/// Clear the abort flag before starting a new request.
pub fn clear_abort_request() {
    ABORT_REQUEST.store(false, Ordering::Relaxed);
}

/// True once `request_abort` was called (read by the HTTP/3 transport).
pub(crate) fn abort_requested() -> bool {
    ABORT_REQUEST.load(Ordering::Relaxed)
}

// ── Error types ─────────────────────────────────────────────────────────────

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum CloudClientError {
    /// Network stack not initialised or unreachable
    NoNetwork,
    /// Could not open TCP connection to the cloud endpoint
    TcpConnect,
    /// The configured CONNECT proxy refused or mangled the tunnel
    ProxyConnect,
    /// The server did not confirm ECH acceptance (RFC 9849 §6.1.4) — the
    /// handshake was aborted closed rather than leak the inner SNI.
    EchRejected,
    /// TLS 1.3 handshake failed (plaintext fallback rejected per HIPAA policy)
    TlsRequired,
    /// HTTP response status was not 2xx
    HttpError(u16),
    /// Response body too large for the supplied output buffer
    BufferOverflow,
    /// Malformed HTTP response
    ParseError,
    /// Internal error
    Internal,
    /// Request aborted by caller (e.g. per-attempt wall-clock timeout)
    Aborted,
    /// Outbound destination blocked by `net_policy::NET_POLICY` (UCF NET-001).
    PolicyDenied,
    /// Out-of-memory while growing the response buffer.
    Oom,
    /// A 2xx response whose body ended before its framing said it would:
    /// short `Content-Length`, chunked without the zero chunk, or a
    /// close-delimited body without an authenticated `close_notify`
    /// (2026-11-26, cert-sync review I-C).  Never returned as success.
    Truncated,
}

// ── CONNECT proxy (2026-09-11) ────────────────────────────────────────────────
//
// Optional operator-configured plaintext HTTP CONNECT proxy for outbound
// HTTPS ("hide the agent": the destination endpoint sees the PROXY's IP, not
// the device's).  Scope and limits, documented for the operator:
//   * End-to-end TLS 1.3 + leaf-cert pinning is UNAFFECTED — SNI, cert pin,
//     and the HTTP request all still target `req.host`; the proxy shuttles
//     ciphertext and cannot read content.
//   * The destination HOSTNAME remains visible on the local network (the
//     CONNECT request line and the TLS SNI are both plaintext) — this hides
//     the device IP from the endpoint, it is not anonymity against the LAN.
//   * The proxy becomes a metadata trust point (it logs destinations).
// The proxy host is validated like any endpoint host and auto-registered
// with the NetPolicy allow-list on `set_proxy`; its resolved IP gets a /32
// CIDR allow entry (operator-directed, same bootstrap rationale as
// `llm_remote`'s host auto-allow) so LAN proxies pass the anti-rebinding
// guard.  Everything else stays default-deny.

#[derive(Clone)]
struct ProxyConfig {
    host: String,
    port: u16,
}

static PROXY_CONFIG: Mutex<Option<ProxyConfig>> = Mutex::new(None);

/// RFC 9849 `ECHConfig` for outbound connections (2026-09-11).  Single global
/// like the proxy: v1 scope is the web-search endpoint only, so one config
/// suffices; `web-search ech-config` drives it.  Cleared with `clear_ech_config`.
static ECH_CONFIG: Mutex<Option<crate::kernel::ech::EchConfig>> = Mutex::new(None);

/// Install (or replace) the `ECHConfig` used by subsequent HTTPS requests.
pub fn set_ech_config(cfg: crate::kernel::ech::EchConfig) {
    *ECH_CONFIG.lock() = Some(cfg);
    logging::log_system(
        0,
        "https-client",
        logging::LogOutcome::Success,
        "ech-config-set",
    );
}

/// Disable ECH (plaintext SNI, GREASE-ECH fingerprint only).
pub fn clear_ech_config() {
    *ECH_CONFIG.lock() = None;
}

/// Current ECH `public_name` for status display, or None.
pub fn ech_status() -> Option<String> {
    ECH_CONFIG.lock().as_ref().map(|c| c.public_name.clone())
}

/// Set (or replace) the outbound CONNECT proxy.  `host` is a hostname or
/// IPv4 literal, `port` the proxy's TCP port.  Returns Err on invalid input.
pub fn set_proxy(host: &str, port: u16) -> Result<(), &'static str> {
    if !validate_host(host) || port == 0 {
        return Err("invalid-proxy");
    }
    // Same usability bootstrap as the endpoint auto-allow: an explicitly
    // operator-configured proxy host joins the hostname allow-list.
    let _ = crate::kernel::net_policy::NET_POLICY.add_allow_host(host);
    *PROXY_CONFIG.lock() = Some(ProxyConfig {
        host: String::from(host),
        port,
    });
    logging::log_system(0, "https-client", logging::LogOutcome::Success, "proxy-set");
    Ok(())
}

/// Disable the outbound proxy (direct connections again).
pub fn clear_proxy() {
    *PROXY_CONFIG.lock() = None;
}

/// Current proxy as `host:port` for status display, or None.
pub fn proxy_status() -> Option<String> {
    PROXY_CONFIG
        .lock()
        .as_ref()
        .map(|p| alloc::format!("{}:{}", p.host, p.port))
}

/// Parse an IPv4 literal `a.b.c.d`.  DNS is skipped for literals (a DNS
/// query for a dotted quad would just NXDOMAIN).
fn parse_ipv4_literal(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut parts = 0usize;
    for part in s.split('.') {
        if parts >= 4 || part.is_empty() || part.len() > 3 {
            return None;
        }
        let mut v: u32 = 0;
        for &b in part.as_bytes() {
            if !b.is_ascii_digit() {
                return None;
            }
            v = v * 10 + u32::from(b - b'0');
        }
        if v > 255 {
            return None;
        }
        out[parts] = v as u8;
        parts += 1;
    }
    if parts == 4 {
        Some(out)
    } else {
        None
    }
}

/// Run the CONNECT handshake on an open proxy connection: send
/// `CONNECT host:port`, require a `200` status before the tunnel is usable.
/// Response is bounded (proxies answer in a few hundred bytes).
///
/// Bounded by its OWN 15 s wall-clock deadline, not a poll count: a proxy
/// that dials the upstream before answering (all of them) can take seconds,
/// while 2M idle spins burn out in milliseconds under HVF — a poll cap here
/// false-failed every real proxy (board-diagnosed 2026-09-11).
fn connect_tunnel(slot: usize, host: &str, port: u16) -> bool {
    let connect_req =
        alloc::format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n");
    let freq = crate::arch::aarch64::counter_frequency_hz();
    let deadline = deadline_ticks(crate::kernel::metrics::uptime_ticks(), freq, 15_000);
    if send_all(slot, connect_req.as_bytes(), deadline).is_err() {
        return false;
    }
    let mut buf: Vec<u8> = Vec::with_capacity(512);
    loop {
        if deadline_expired(deadline) || buf.len() > 4096 {
            return false;
        }
        crate::kernel::cli::poll();
        // Pump, don't drain (2026-09-29, SVC / core-kernel-v02): net::poll is the single RX owner; the pump also services the listeners (rate-limited) and is a no-op off core 0.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        let incoming = net::client_drain(slot);
        if incoming.is_empty() {
            core::hint::spin_loop();
            continue;
        }
        buf.extend_from_slice(&incoming);
        // Headers complete?
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            // Status line "HTTP/1.1 200 ..." — code at bytes 9..12.
            return buf.len() >= 12 && &buf[9..12] == b"200";
        }
    }
}

// ── HTTP/1.1 request / response ─────────────────────────────────────────────

pub struct CloudRequest<'a> {
    pub method: &'a [u8], // b"GET", b"PUT", b"DELETE"
    pub host: &'a str,    // e.g. "storage.googleapis.com"
    pub path: &'a str,    // URL path + query string
    pub headers: &'a [(&'a str, &'a str)],
    pub body: &'a [u8],
}

pub struct CloudResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Per-request connection options (Plan D Task 1, 2026-11-26): the TCP port
/// and whether this connection presents the device identity when the server
/// sends a TLS 1.3 `CertificateRequest`
/// (`TlsClientSession::set_client_auth`).  Kept OUT of `CloudRequest` on
/// purpose: that struct is built by struct literal at many call sites, and
/// none of them may change behaviour — they all go through `DEFAULT`
/// (port 443, no client auth) via the unchanged entry points.  Only the
/// cert-sync check-in (`cert_bundle_svc`) uses `mtls`.
///
/// A non-default connection never tries HTTP/3 (QUIC offers no client auth
/// and `http3_client` dials 443) and never records an `Alt-Svc` for its host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectOptions {
    pub port: u16,
    pub client_auth: bool,
    /// Cap on the RAW response (status line + headers + body) buffered for
    /// this request; the connection is closed with `BufferOverflow` the
    /// moment more would arrive (Plan D Task 2, 2026-11-26).  The cert-sync
    /// check-in bounds it near `nxcert_bundle::MAX_FILE` so a hostile or
    /// broken service cannot make the board buffer 16 MiB first.
    pub max_response: usize,
    /// Hand an answer other than 2xx to the caller, body included, and log no
    /// byte of it (2026-12-29).  A sign-in server says "not yet" with a 400.
    pub any_status: bool,
}

impl ConnectOptions {
    /// What every pre-existing caller gets: port 443, identity never sent.
    pub const DEFAULT: Self = Self {
        port: HTTPS_PORT,
        client_auth: false,
        max_response: HTTPS_RESPONSE_MAX,
        any_status: false,
    };

    /// Mutual TLS to `port`: the device certificate is presented if the
    /// server asks and the identity is Ready (else an empty list).
    pub const fn mtls(port: u16) -> Self {
        Self {
            port,
            client_auth: true,
            max_response: HTTPS_RESPONSE_MAX,
            any_status: false,
        }
    }

    /// Same options with a smaller response cap (never raised above the
    /// global `HTTPS_RESPONSE_MAX`).
    pub const fn with_max_response(self, max_response: usize) -> Self {
        Self {
            max_response: if max_response < HTTPS_RESPONSE_MAX {
                max_response
            } else {
                HTTPS_RESPONSE_MAX
            },
            ..self
        }
    }

    // A custom cap is non-default too: the HTTP/3 path does not honour it.
    const fn is_default(self) -> bool {
        self.port == HTTPS_PORT && !self.client_auth && self.max_response == HTTPS_RESPONSE_MAX
    }
}

// ── Public API: HTTPS dispatch ───────────────────────────────────────────────

const HTTPS_PORT: u16 = 443;
const DEFAULT_HANDSHAKE_MAX_POLLS: usize = 2000;
const DEFAULT_RESPONSE_IDLE_MAX_POLLS: usize = 5000;

/// Hard cap on accumulated HTTPS response body bytes (16 MiB).
/// Prevents a hostile / runaway server from streaming gigabytes into the
/// kernel heap before the idle-poll deadline fires.
const HTTPS_RESPONSE_MAX: usize = 16 * 1024 * 1024;

/// Wall-clock TLS handshake deadline.  Belt-and-suspenders alongside
/// `handshake_max_polls`: poll counts can stretch arbitrarily under load,
/// so we also enforce a real-time cutoff using the architectural counter.
const HTTPS_HANDSHAKE_TIMEOUT_MS: u64 = 10_000;
/// Wall-clock HTTP response (idle) deadline.  Same rationale as above.
const HTTPS_RESPONSE_TIMEOUT_MS: u64 = 30_000;

/// Compute a deadline `now + ms` in counter ticks, or 0 if the architectural
/// counter is unavailable (in which case the caller falls back to the
/// poll-count cap exclusively).
fn deadline_ticks(now: u64, freq: u64, ms: u64) -> u64 {
    if freq == 0 {
        return 0;
    }
    // ticks = ms * freq / 1000, saturating
    let extra = ms.saturating_mul(freq) / 1_000;
    now.saturating_add(extra)
}

/// Returns true once the architectural counter has passed `deadline`.
/// A `deadline` of 0 means "no wall-clock deadline configured" → never fires.
#[inline]
fn deadline_expired(deadline: u64) -> bool {
    if deadline == 0 {
        return false;
    }
    crate::kernel::metrics::uptime_ticks() >= deadline
}

/// Push `data` into the TCP slot's TX buffer, retrying as the buffer
/// drains until either every byte is queued or `deadline` (architectural
/// counter ticks; 0 = no deadline) expires.
///
/// **Why this exists:** `net::client_send` is documented (net.rs:1633) to
/// return *fewer* bytes than `data.len()` whenever the per-connection
/// TX cap (`TCP_TX_CAP` = 4096) is full.  The HTTPS request bodies that
/// `llm_remote` generates routinely exceed 4 KB once the system
/// instruction + tool catalog + capabilities + JSON wrapping + TLS
/// record overhead stack up.  Every prior call site here passed the
/// large encrypted record to `client_send` and dropped the return
/// value — so the request was silently truncated on the wire, Azure
/// timed out without responding, `resp_raw` came back empty, and the
/// operator saw `https-parse-error` even though the local kernel
/// genuinely thought it had transmitted the request.
///
/// The retry loop drives `net::poll()` between attempts so the TX
/// buffer drains via the netif's send pump, and returns:
/// * `Ok(())` once all bytes are queued,
/// * `Err(TcpConnect)` if the connection drops mid-send,
/// * `Err(Aborted)` if the global abort flag is set,
/// * `Err(TlsRequired)` on deadline expiry (treated as a hard handshake/
///   response failure so the caller surfaces a clear error stage).
fn send_all(slot: usize, mut data: &[u8], deadline: u64) -> Result<(), CloudClientError> {
    while !data.is_empty() {
        if ABORT_REQUEST.load(Ordering::Relaxed) {
            return Err(CloudClientError::Aborted);
        }
        if !net::client_is_established(slot) {
            return Err(CloudClientError::TcpConnect);
        }
        if deadline != 0 && deadline_expired(deadline) {
            return Err(CloudClientError::TlsRequired);
        }
        let n = net::client_send(slot, data);
        if n > 0 {
            data = &data[n..];
            continue;
        }
        // TX buffer full — drive the netif's send pump so accepted bytes
        // get out on the wire, freeing room for the residual.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        core::hint::spin_loop();
    }
    Ok(())
}

/// RFC 1035 / RFC 5891 conservative hostname validation for the HTTPS layer.
/// Rejects empty, oversize, leading/trailing dot or hyphen, double-dots, and
/// any byte outside `[A-Za-z0-9._-]`.  This stops CR/LF/NUL injection into
/// log lines and feeds only well-formed labels to the TLS SNI extension.
fn validate_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    for &b in host.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' => {}
            _ => return false,
        }
    }
    if host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    if host.starts_with('-') || host.ends_with('-') {
        return false;
    }
    if host.contains("..") {
        return false;
    }
    true
}

/// Locate a header value (case-insensitive) inside the response header block,
/// returning a trimmed slice up to the line terminator.  Returns `b""` when
/// the header is absent.  Used for HIPAA-strict error logging which redacts
/// the response body but still surfaces Content-Type for diagnostics.
fn http_header_value<'a>(raw: &'a [u8], name: &[u8]) -> &'a [u8] {
    let Some(headers_end) = find_headers_end(raw) else {
        return b"";
    };
    let block = &raw[..headers_end];
    // Look for "\r\n<name>:" or a header on the very first line (rare for
    // Content-Type, but we still scan with a leading marker for safety).
    // We rely on case-insensitive byte compare per RFC 7230 §3.2.
    let mut i = 0;
    while i + name.len() < block.len() {
        // A header starts after \r\n, except possibly position 0 (status line).
        let line_start = if i == 0 {
            // Skip the status line entirely.
            match block.windows(2).position(|w| w == b"\r\n") {
                Some(p) => p + 2,
                None => return b"",
            }
        } else {
            i
        };
        if line_start + name.len() + 1 > block.len() {
            return b"";
        }
        if block[line_start..line_start + name.len()].eq_ignore_ascii_case(name)
            && block[line_start + name.len()] == b':'
        {
            let after = &block[line_start + name.len() + 1..];
            // Find end-of-line.
            let eol = after
                .windows(2)
                .position(|w| w == b"\r\n")
                .unwrap_or(after.len());
            let value = &after[..eol];
            // Trim leading/trailing whitespace.
            let mut start = 0;
            while start < value.len() && (value[start] == b' ' || value[start] == b'\t') {
                start += 1;
            }
            let mut end = value.len();
            while end > start && (value[end - 1] == b' ' || value[end - 1] == b'\t') {
                end -= 1;
            }
            return &value[start..end];
        }
        // Advance to next CRLF.
        match block[i..].windows(2).position(|w| w == b"\r\n") {
            Some(p) => i = i + p + 2,
            None => return b"",
        }
    }
    b""
}

/// Execute one HTTPS request over TLS 1.3.
///
/// `dst_ip` is the pre-resolved IPv4 address of the cloud endpoint.
/// Callers resolve the host with `dns::resolve` (resolvers from the
/// interface's `Ipv4Config`) and re-check it with `NET_POLICY.is_ip_allowed`.
pub fn https_request(
    dst_ip: [u8; 4],
    req: &CloudRequest<'_>,
) -> Result<CloudResponse, CloudClientError> {
    https_request_with_limits(
        dst_ip,
        req,
        DEFAULT_HANDSHAKE_MAX_POLLS,
        DEFAULT_RESPONSE_IDLE_MAX_POLLS,
    )
}

/// Execute one HTTPS request with explicit poll limits.
///
/// `handshake_max_polls` bounds TLS handshake wait.
/// `response_idle_max_polls` bounds HTTP response idle polling.
pub fn https_request_with_limits(
    dst_ip: [u8; 4],
    req: &CloudRequest<'_>,
    handshake_max_polls: usize,
    response_idle_max_polls: usize,
) -> Result<CloudResponse, CloudClientError> {
    https_request_with_limits_and_progress(
        dst_ip,
        req,
        handshake_max_polls,
        response_idle_max_polls,
        || {},
    )
}

/// One HTTPS request with explicit [`ConnectOptions`] (port, client auth)
/// and poll limits.  Same gates as [`https_request`] — host syntax, the
/// `net_policy` host + IP allow-lists, the leaf pin, heap pressure — plus a
/// refusal of port 0.  `ConnectOptions::DEFAULT` makes it identical to
/// [`https_request_with_limits`].
pub fn https_request_with_options(
    dst_ip: [u8; 4],
    req: &CloudRequest<'_>,
    opts: ConnectOptions,
    handshake_max_polls: usize,
    response_idle_max_polls: usize,
) -> Result<CloudResponse, CloudClientError> {
    https_request_impl(
        dst_ip,
        req,
        opts,
        None,
        handshake_max_polls,
        response_idle_max_polls,
        || {},
        None,
    )
}

/// [`https_request_with_options`] plus a progress callback (called on every
/// poll iteration, the place to `request_abort()` on a wall-clock budget —
/// the cert-sync check-in uses it, Plan D Task 2).
pub fn https_request_with_options_and_progress<F>(
    dst_ip: [u8; 4],
    req: &CloudRequest<'_>,
    opts: ConnectOptions,
    handshake_max_polls: usize,
    response_idle_max_polls: usize,
    progress: F,
) -> Result<CloudResponse, CloudClientError>
where
    F: FnMut(),
{
    https_request_impl(
        dst_ip,
        req,
        opts,
        None,
        handshake_max_polls,
        response_idle_max_polls,
        progress,
        None,
    )
}

/// One request to a remote medical server an Admin entered (2026-12-23).
/// `peer` decides who the server is and which key the device shows
/// (`tls_client::PeerPolicy`), so the outbound allow-list, the pin registry
/// and the operator's ECH setting - all about other hosts - do not apply.
/// Never HTTP/3, and an error body is never logged: it can name a patient.
pub fn https_request_to_peer<F: FnMut()>(
    dst_ip: [u8; 4],
    req: &CloudRequest<'_>,
    opts: ConnectOptions,
    peer: crate::kernel::tls_client::PeerPolicy,
    progress: F,
) -> Result<CloudResponse, CloudClientError> {
    https_request_impl(
        dst_ip,
        req,
        opts,
        Some(peer),
        // The wall-clock deadlines end these waits, not a poll count.
        usize::MAX,
        usize::MAX,
        progress,
        None,
    )
}

/// Streaming body-chunk callback used by the Cloudflare/AWS streaming paths.
type BodyChunkSink<'a> = &'a mut dyn FnMut(&[u8]);

pub fn https_request_with_limits_and_progress<F>(
    dst_ip: [u8; 4],
    req: &CloudRequest<'_>,
    handshake_max_polls: usize,
    response_idle_max_polls: usize,
    progress: F,
) -> Result<CloudResponse, CloudClientError>
where
    F: FnMut(),
{
    let mut sink: Option<BodyChunkSink<'_>> = None;
    https_request_impl(
        dst_ip,
        req,
        ConnectOptions::DEFAULT,
        None,
        handshake_max_polls,
        response_idle_max_polls,
        progress,
        sink,
    )
}

/// Streaming variant of [`https_request_with_limits_and_progress`].  The
/// `on_body_chunk` callback fires once per completed chunk in a chunked
/// (`Transfer-Encoding: chunked`) response — the typical wire format for
/// OpenAI-style `text/event-stream` deliveries.  Callers parse SSE event
/// boundaries inside their own callback (this layer has no SSE knowledge).
///
/// The aggregated response body is still returned in `CloudResponse`
/// after the connection closes, so callers can fall back to whole-
/// response handling on parse failure.  When the response uses
/// `Content-Length` (non-chunked), `on_body_chunk` simply never fires
/// and the function behaves exactly like the non-streaming variant.
pub fn https_request_streaming_with_progress<F, G>(
    dst_ip: [u8; 4],
    req: &CloudRequest<'_>,
    handshake_max_polls: usize,
    response_idle_max_polls: usize,
    progress: F,
    mut on_body_chunk: G,
) -> Result<CloudResponse, CloudClientError>
where
    F: FnMut(),
    G: FnMut(&[u8]),
{
    https_request_impl(
        dst_ip,
        req,
        ConnectOptions::DEFAULT,
        None,
        handshake_max_polls,
        response_idle_max_polls,
        progress,
        Some(&mut on_body_chunk),
    )
}

#[allow(clippy::too_many_arguments)]
fn https_request_impl<F>(
    dst_ip: [u8; 4],
    req: &CloudRequest<'_>,
    opts: ConnectOptions,
    peer: Option<crate::kernel::tls_client::PeerPolicy>,
    handshake_max_polls: usize,
    response_idle_max_polls: usize,
    mut progress: F,
    mut on_body_chunk: Option<BodyChunkSink<'_>>,
) -> Result<CloudResponse, CloudClientError>
where
    F: FnMut(),
{
    // Poll until Established (max ~500 polls ≈ handshake timeout)
    const COOP_INPUT_POLL_INTERVAL: usize = 8;

    const DIAG_POLL_INTERVAL: usize = 1_000_000;

    // A fresh request starts un-aborted (2026-11-26, cert-sync review Q5).
    // Only some callers cleared the flag before their own request; `weather`,
    // `web_search`, `webhook` and `cloud_storage` never did, so an abort left
    // set by a cancelled `llm remote` or CLI HTTPS command killed the next,
    // unrelated request at its connect.  Clearing HERE, before the first poll,
    // keeps every abort that arrives DURING this request — a Ctrl-C seen by
    // the caller's progress callback, a wall-clock budget, the SSE `[DONE]`
    // early exit — because all of those are set after this line.  (A Ctrl-C
    // typed before a command reaches this point is the busy-cancel latch's
    // job in `cli`, not this flag's.)
    clear_abort_request();
    // An Admin entered this server by hand (`https_request_to_peer`).
    let vouched = peer.is_some();
    // Search terms, a webhook, a cloud upload of a line that names a patient
    // (2026-12-24).  A hospital's server is one an Admin entered.
    if !vouched && crate::kernel::private_line::refuse() {
        return Err(CloudClientError::PolicyDenied);
    }

    if !net::is_up() {
        return Err(CloudClientError::NoNetwork);
    }

    // Hostname must be syntactically well-formed before it ever reaches TLS
    // SNI or the structured logger.  Without this, CR/LF/NUL bytes in
    // `req.host` could splice forged lines into the security log, and
    // oversize labels would be silently truncated by the TLS layer.
    if !validate_host(req.host) || opts.port == 0 {
        return Err(CloudClientError::PolicyDenied);
    }

    // NET-001 backstop: every outbound HTTPS connect is gated on both the
    // hostname allow-list and the resolved IPv4 (post-DNS, anti-rebinding).
    // Callers that resolve via `dns::resolve()` separately should still hit
    // the same checks at their own layer; this is the kernel-side last line
    // of defence so a forgotten upstream gate cannot leak traffic.
    if !vouched && !crate::kernel::net_policy::NET_POLICY.is_allowed(req.host) {
        return Err(CloudClientError::PolicyDenied);
    }
    // With a CONNECT proxy active, NO direct connection to dst_ip is made
    // (the TCP endpoint is the proxy, checked below) — the dst_ip backstop
    // is meaningless and would block legitimate proxied traffic when local
    // DNS is unavailable.  The endpoint's SSRF backstop in that mode is the
    // hostname allow-list above plus the TLS leaf pin.
    if !vouched
        && proxy_status().is_none()
        && !crate::kernel::net_policy::NET_POLICY.is_ip_allowed(dst_ip)
    {
        return Err(CloudClientError::PolicyDenied);
    }

    // The allocator warning immediately precedes the current widget-session
    // trap reports. Refuse to start a fresh TLS handshake once the heap is
    // above the high-water threshold AND has no large block left, and let
    // callers degrade or retry (`allocator::https_room_low`, 2026-12-28).
    if crate::kernel::allocator::https_heap_low(opts.max_response) {
        logging::log_system(
            0,
            "https-client",
            logging::LogOutcome::Failure,
            "heap-pressure-high",
        );
        return Err(CloudClientError::Oom);
    }

    // HTTP/3 first when the operator enabled it (`net http3 auto|on`,
    // 2026-11-16).  Same host/IP allow-list as above; `None` means "not
    // tried, or failed safely before the request went out" and we continue
    // on TCP — UDP/443 is often blocked on hospital networks.
    let proxied_or_ech = PROXY_CONFIG.lock().is_some() || ECH_CONFIG.lock().is_some();
    // Non-default port / client auth: TCP only (see ConnectOptions).
    if opts.is_default() && !vouched {
        if let Some(result) = crate::kernel::http3_client::try_request(
            dst_ip,
            req,
            proxied_or_ech,
            &mut progress,
            on_body_chunk.as_deref_mut(),
        ) {
            return result;
        }
    }

    // Wall-clock deadlines.  Computed once at entry; checked inside the
    // handshake and response loops alongside the existing poll-count caps.
    let counter_freq = crate::arch::aarch64::counter_frequency_hz();
    let now_ticks = crate::kernel::metrics::uptime_ticks();
    let handshake_deadline = deadline_ticks(now_ticks, counter_freq, HTTPS_HANDSHAKE_TIMEOUT_MS);

    // Audit log: we are about to make an outbound cloud API call
    logging::log_network(
        0,
        "https-client",
        req.method
            .iter()
            .map(|&b| b as char)
            .collect::<String>()
            .as_str(),
        req.host,
        logging::LogOutcome::Info,
        "tls13-outbound-attempt",
    );

    // Open TCP connection (blocking, poll-loop).  With a CONNECT proxy
    // configured, the TCP endpoint is the PROXY; TLS still terminates
    // end-to-end at `req.host` below (SNI + leaf pin unchanged).
    let proxy = PROXY_CONFIG.lock().clone();
    let (connect_ip, connect_port) = match proxy.as_ref() {
        Some(p) => {
            if !crate::kernel::net_policy::NET_POLICY.is_allowed(&p.host) {
                return Err(CloudClientError::PolicyDenied);
            }
            let ip = match parse_ipv4_literal(&p.host) {
                Some(ip) => ip,
                None => dns::resolve(&p.host).ok_or(CloudClientError::TcpConnect)?,
            };
            // Operator explicitly configured this proxy: give its resolved IP
            // a /32 allow entry so LAN proxies pass the anti-rebinding guard.
            let cidr = alloc::format!("{}.{}.{}.{}/32", ip[0], ip[1], ip[2], ip[3]);
            let _ = crate::kernel::net_policy::NET_POLICY.add_allow_cidr(&cidr);
            if !crate::kernel::net_policy::NET_POLICY.is_ip_allowed(ip) {
                return Err(CloudClientError::PolicyDenied);
            }
            (ip, p.port)
        }
        None => (dst_ip, opts.port),
    };
    // Fix round 2 (2026-11-26, review N-2): the connect wait runs the
    // caller's progress callback and honours the abort flag, so a cancel key
    // or a wall-clock budget reaches a black-holed host before the 10 s
    // connect timeout.  The callback is throttled (the wait is a tight
    // poll loop) to the same cadence as the cooperative input polls below.
    let mut connect_polls = 0usize;
    let give_up = || {
        connect_polls += 1;
        if connect_polls.is_multiple_of(COOP_INPUT_POLL_INTERVAL) {
            progress();
            crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        }
        ABORT_REQUEST.load(Ordering::Relaxed)
    };
    // A proxy's address was checked above like any other.
    let slot = if vouched && proxy.is_none() {
        net::tcp_connect_vouched(connect_ip, connect_port, give_up)
    } else {
        net::tcp_connect_blocking_with(connect_ip, connect_port, give_up)
    };
    let Some(slot) = slot else {
        return Err(if ABORT_REQUEST.load(Ordering::Relaxed) {
            CloudClientError::Aborted
        } else {
            CloudClientError::TcpConnect
        });
    };
    logging::log_system(
        0,
        "https-client",
        logging::LogOutcome::Info,
        "tcp-connected",
    );

    // CONNECT tunnel establishment (only when proxied).  A non-200 proxy
    // answer is a hard failure — never fall back to a direct connection
    // silently: the operator asked for the proxy, so bypassing it would
    // leak the device IP they intended to hide.
    if proxy.is_some() && !connect_tunnel(slot, req.host, opts.port) {
        net::client_close(slot);
        logging::log_system(
            0,
            "https-client",
            logging::LogOutcome::Failure,
            "proxy-connect-refused",
        );
        return Err(CloudClientError::ProxyConnect);
    }

    // TLS 1.3 client handshake
    let mut tls = TlsClientSession::new();
    tls.set_server_name(req.host.as_bytes());
    // Opt-in client authentication (Plan D Task 1, 2026-11-26): DEFAULT
    // callers leave it off, so a CertificateRequest from their server is
    // answered with an EMPTY certificate list — never the board identity.
    tls.set_client_auth(opts.client_auth);
    // RFC 9849: install the ECHConfig when one is configured — the session
    // then emits the inner/outer ClientHello pair (see tls_client.rs).
    if let Some(policy) = peer {
        tls.set_peer_policy(policy);
    } else if let Some(cfg) = ECH_CONFIG.lock().clone() {
        tls.set_ech_config(cfg);
    }
    tls.start_handshake();

    // Send ClientHello over TCP
    let to_send = tls.drain_tx();
    let len = to_send.len();
    logging::log_system(
        0,
        "https-client",
        logging::LogOutcome::Info,
        alloc::format!("clienthello-size={len}").as_str(),
    );
    // Diagnostic ClientHello byte fingerprint — gated behind a build-time
    // feature flag.  In production we never emit handshake byte previews:
    // they leak fingerprints useful for traffic analysis and regress the
    // SOC2 minimal-disclosure posture.
    #[cfg(feature = "debug_tls_trace")]
    if len > 0 {
        let b0 = to_send[0];
        let b1 = if len > 1 { to_send[1] } else { 0 };
        let b2 = if len > 2 { to_send[2] } else { 0 };
        let b3 = if len > 3 { to_send[3] } else { 0 };
        let b4 = if len > 4 { to_send[4] } else { 0 };
        logging::log_system(
            0,
            "https-client",
            logging::LogOutcome::Info,
            alloc::format!(
                "clienthello-prefix={:02x} {:02x} {:02x} {:02x} {:02x}",
                b0,
                b1,
                b2,
                b3,
                b4
            )
            .as_str(),
        );
    }
    // Use the retrying sender — TCP_TX_CAP (4096) may not hold the entire
    // ClientHello after a fragmented heap; truncation here silently kills
    // the handshake.
    if let Err(e) = send_all(slot, &to_send, handshake_deadline) {
        net::client_close(slot);
        return Err(e);
    }

    // Debug: print initial TLS state
    let state_str = match tls.state {
        TlsClientState::WaitServerHello => "WaitServerHello",
        TlsClientState::WaitEncryptedHandshake => "WaitEncryptedHandshake",
        TlsClientState::Established => "Established",
        TlsClientState::Closing => "Closing",
        TlsClientState::Error => "Error",
    };
    logging::log_system(
        0,
        "https-client",
        logging::LogOutcome::Info,
        alloc::format!("tls-state-after-clienthello={state_str}").as_str(),
    );

    let mut polls = 0;
    let mut prev_diagnostic_polls = 0;
    while tls.state == TlsClientState::WaitServerHello
        || tls.state == TlsClientState::WaitEncryptedHandshake
    {
        progress();
        // Review m-2 (fix round 2, 2026-11-26): the handshake loop ignored
        // the abort flag, so Ctrl-C (or a caller's wall-clock budget) during
        // the handshake waited for the 10 s handshake deadline.  Same check
        // as the response loop; applies to every caller.
        if ABORT_REQUEST.load(Ordering::Relaxed) {
            net::client_close(slot);
            return Err(CloudClientError::Aborted);
        }
        polls += 1;
        if polls - prev_diagnostic_polls >= DIAG_POLL_INTERVAL {
            prev_diagnostic_polls = polls;
            // Check if TCP connection is still ok
            if !net::client_is_established(slot) {
                logging::log_system(
                    0,
                    "https-client",
                    logging::LogOutcome::Failure,
                    "tcp-not-established-during-handshake",
                );
            }
            logging::log_system(
                0,
                "https-client",
                logging::LogOutcome::Info,
                alloc::format!("tls-polling-loops={}m", polls / 1_000_000).as_str(),
            );
        }
        if polls > handshake_max_polls || deadline_expired(handshake_deadline) {
            net::client_close(slot);
            logging::log_security(
                0,
                "https-client",
                "handshake-timeout",
                req.host,
                logging::LogOutcome::Failure,
                "tls-handshake-did-not-complete",
            );
            return Err(CloudClientError::TlsRequired);
        }
        if polls % COOP_INPUT_POLL_INTERVAL == 0 {
            crate::kernel::cli::poll();
            crate::drivers::virtio_input::poll();
            crate::kernel::cli::poll();
        }
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        let incoming = net::client_drain(slot);
        if incoming.is_empty() && polls % 8 == 0 {
            // Use spin_loop() (YIELD hint) instead of WFE. Under QEMU TCG
            // thread=multi, each vCPU and the I/O thread are separate host OS
            // threads; spin_loop() is sufficient to let the host scheduler run
            // the I/O thread. WFE sleeps for a full timer tick (~5 ms) which
            // delays UART echo and makes typing appear frozen.
            core::hint::spin_loop();
        }
        if !incoming.is_empty() {
            logging::log_system(
                0,
                "https-client",
                logging::LogOutcome::Info,
                alloc::format!("tls-feed-bytes={}", incoming.len()).as_str(),
            );
            // Diagnostic fingerprint of incoming handshake bytes — production
            // builds never emit this.  Behind the same feature flag as the
            // ClientHello prefix log above.
            #[cfg(feature = "debug_tls_trace")]
            {
                let preview_len = incoming.len().min(8);
                let mut preview = alloc::string::String::new();
                for (idx, byte) in incoming[..preview_len].iter().enumerate() {
                    if idx > 0 {
                        preview.push(' ');
                    }
                    let _ = core::fmt::Write::write_fmt(&mut preview, format_args!("{:02x}", byte));
                }
                logging::log_system(
                    0,
                    "https-client",
                    logging::LogOutcome::Info,
                    alloc::format!("tls-feed-prefix-{}={}", preview_len, preview).as_str(),
                );
            }
            tls.feed(&incoming);
            let new_state_str = match tls.state {
                TlsClientState::WaitServerHello => "WaitServerHello",
                TlsClientState::WaitEncryptedHandshake => "WaitEncryptedHandshake",
                TlsClientState::Established => "Established",
                TlsClientState::Closing => "Closing",
                TlsClientState::Error => "Error",
            };
            logging::log_system(
                0,
                "https-client",
                logging::LogOutcome::Info,
                alloc::format!("tls-state-after-feed={new_state_str}").as_str(),
            );
        }
        // Send anything queued (e.g. ClientFinished).  Use send_all so
        // a TX-buffer-full window doesn't truncate the encrypted record.
        let out = tls.drain_tx();
        if !out.is_empty() {
            if let Err(e) = send_all(slot, &out, handshake_deadline) {
                net::client_close(slot);
                return Err(e);
            }
        }
    }

    if tls.state == TlsClientState::Established {
        logging::log_system(
            0,
            "https-client",
            logging::LogOutcome::Success,
            "tls-established",
        );
    }
    if tls.state != TlsClientState::Established {
        net::client_close(slot);
        if tls.ech_rejected {
            logging::log_system(
                0,
                "https-client",
                logging::LogOutcome::Failure,
                "ech-rejected-by-server",
            );
            return Err(CloudClientError::EchRejected);
        }
        let state_str = match tls.state {
            TlsClientState::WaitServerHello => "WaitServerHello",
            TlsClientState::WaitEncryptedHandshake => "WaitEncryptedHandshake",
            TlsClientState::Established => "Established",
            TlsClientState::Closing => "Closing",
            TlsClientState::Error => "Error",
        };
        logging::log_system(
            0,
            "https-client",
            logging::LogOutcome::Failure,
            alloc::format!("handshake-failed-state={state_str}").as_str(),
        );
        // Log the reason for diagnostic: if Error state and we have an alert code, log it
        if tls.state == TlsClientState::Error && tls.last_alert_code != 0 {
            LAST_TLS_ALERT.store(tls.last_alert_code, Ordering::Relaxed);
            let alert_desc = match tls.last_alert_code {
                10 => "unexpected_message",
                20 => "bad_record_mac",
                21 => "decryption_failed",
                22 => "record_overflow",
                30 => "decompression_failure",
                40 => "handshake_failure",
                41 => "no_certificate",
                42 => "bad_certificate",
                43 => "unsupported_certificate",
                44 => "certificate_revoked",
                45 => "certificate_expired",
                46 => "certificate_unknown",
                47 => "illegal_parameter",
                48 => "unknown_ca",
                49 => "access_denied",
                50 => "decode_error",
                51 => "decrypt_error",
                60 => "export_restriction",
                70 => "protocol_version",
                71 => "insufficient_security",
                80 => "internal_error",
                86 => "inappropriate_fallback",
                100 => "no_application_protocol",
                _ => "unknown_alert",
            };
            logging::log_security(
                0,
                "https-client",
                alloc::format!("handshake-alert-{alert_desc}").as_str(),
                req.host,
                logging::LogOutcome::Failure,
                alloc::format!("alert-code={}", tls.last_alert_code).as_str(),
            );
        }
        return Err(CloudClientError::TlsRequired);
    }

    // Build and send the HTTP/1.1 request.
    //
    // The encrypted record `enc` for a typical chat-completion request is
    // 4-8 KB — larger than `TCP_TX_CAP` (4096).  Using bare `client_send`
    // here returned a short count and the residual was silently dropped
    // on the floor, so Azure only ever saw a truncated request, timed
    // out without responding, and the operator saw `https-parse-error`.
    // `send_all` retries through `net::poll()` until every byte is
    // queued.
    let http_req = build_http11(req, opts.port);
    tls.send_app_data(&http_req);
    let enc = tls.drain_tx();

    // Wall-clock deadline for the response phase, computed after handshake
    // finishes so a slow handshake doesn't eat into response time.
    let response_deadline = deadline_ticks(
        crate::kernel::metrics::uptime_ticks(),
        counter_freq,
        HTTPS_RESPONSE_TIMEOUT_MS,
    );
    if let Err(e) = send_all(slot, &enc, response_deadline) {
        net::client_close(slot);
        return Err(e);
    }

    // Collect HTTP response (blocking)
    // Pre-allocate 16 KB — avoids repeated heap reallocations as the Azure
    // response grows (typical size 4–16 KB for an OpenAI chat completion).
    let mut resp_raw: Vec<u8> = Vec::with_capacity(16384);
    let mut idle = 0usize;
    let mut resp_spin_count = 0usize;
    // Cached header parse results — computed once when headers are first seen
    // and reused on every subsequent iteration to avoid O(N²) rescanning.
    let mut headers_end_cache: Option<usize> = None;
    let mut content_len_cache: Option<usize> = None;
    let mut is_chunked_cache = false;
    // Interim (1xx) response bytes drained so far (review A9-2).
    let mut interim_skipped = 0usize;
    // Incremental chunked-body cursor: each byte visited at most once total.
    let mut chunk_cursor = ChunkCursor::new();
    loop {
        progress();
        if ABORT_REQUEST.load(Ordering::Relaxed) {
            net::client_close(slot);
            return Err(CloudClientError::Aborted);
        }
        if idle.is_multiple_of(COOP_INPUT_POLL_INTERVAL) {
            crate::kernel::cli::poll();
            crate::drivers::virtio_input::poll();
            crate::kernel::cli::poll();
        }
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        let incoming = net::client_drain(slot);
        let got_tcp_data = !incoming.is_empty();
        if got_tcp_data {
            idle = 0;
            // Reset spin counter so we never WFE right after receiving data
            // (avoids spurious 10 ms stalls during burst delivery).
            resp_spin_count = 0;
            tls.feed(&incoming);
        } else {
            resp_spin_count += 1;
            // Use spin_loop() (YIELD hint) instead of WFE. Under QEMU TCG
            // thread=multi, the I/O thread is a separate host OS thread and
            // does not need the vCPU to sleep to run. WFE stalls Core 0 for a
            // full timer tick, delaying UART echo on every empty poll iteration.
            if resp_spin_count.is_multiple_of(8) {
                core::hint::spin_loop();
            }
        }
        let out = tls.drain_tx();
        if !out.is_empty() {
            // Same retry rationale as the request-body send above: the TX
            // buffer may not hold an entire encrypted ACK / close_notify
            // record in one shot, and truncating it desyncs the peer.
            if let Err(e) = send_all(slot, &out, response_deadline) {
                net::client_close(slot);
                return Err(e);
            }
        }
        let got_app_data = !tls.rx_buf.is_empty();
        if got_app_data {
            // Hard cap: refuse to grow the response buffer past the global
            // limit.  A hostile or runaway server otherwise streams gigabytes
            // into the kernel heap before the idle-poll deadline fires.
            // Drained interim (1xx) bytes count against the cap too (review
            // A9-2, 2026-11-26).
            if crate::kernel::http_status_line::over_response_cap(
                resp_raw.len(),
                interim_skipped,
                tls.rx_buf.len(),
                opts.max_response,
            ) {
                net::client_close(slot);
                return Err(CloudClientError::BufferOverflow);
            }
            // Pre-reserve to surface allocator failure as Oom rather than
            // panicking inside `extend_from_slice`.
            resp_raw
                .try_reserve_exact(tls.rx_buf.len())
                .map_err(|_| CloudClientError::Oom)?;
            resp_raw.extend_from_slice(&tls.rx_buf);
            tls.rx_buf.clear();
            // Lazily populate header cache once we have a complete header block.
            if headers_end_cache.is_none() {
                // An interim 1xx response (103 Early Hints, 100 Continue) is
                // skipped: the final response follows it (2026-11-26, Plan D
                // fix3 review m-1 — it used to end the read at its headers).
                let n = crate::kernel::http_status_line::interim_prefix_len(&resp_raw);
                resp_raw.drain(..n);
                interim_skipped = interim_skipped.saturating_add(n);
                if let Some(he) = find_headers_end(&resp_raw) {
                    headers_end_cache = Some(he);
                    // F-9 (2026-11-26): a body-less status / HEAD is never
                    // refused over its framing headers.
                    let status =
                        crate::kernel::http_status_line::parse_status(&resp_raw).unwrap_or(0);
                    let Ok(framing) = crate::kernel::http_status_line::framing_headers_for(
                        req.method,
                        status,
                        &resp_raw[..he],
                    ) else {
                        net::client_close(slot);
                        return Err(CloudClientError::ParseError);
                    };
                    content_len_cache = framing.content_length;
                    is_chunked_cache = framing.chunked;
                }
            }
        }
        // Check if we have a complete HTTP response (headers + body).
        // Completion checks are O(1) for Content-Length and only invoked
        // when new data arrived for chunked (avoids O(N²) chunk scanning).
        let conn_closed = !net::client_is_established(slot);
        if let Some(he) = headers_end_cache {
            // A status/method that never carries a body is complete once
            // its header block is in (2026-11-26, review I-C) — a 204
            // without Content-Length used to wait for the TCP close.
            let no_body =
                crate::kernel::http_status_line::parse_status(&resp_raw).is_some_and(|status| {
                    crate::kernel::http_status_line::body_framing(
                        req.method, status, None, false, false,
                    ) == crate::kernel::http_status_line::BodyFraming::None
                });
            if no_body {
                break;
            }
            // Chunked first: Transfer-Encoding overrides Content-Length
            // (RFC 9112 §6.3; `framing_headers` already drops the length
            // then — fix3 review m-1, both headers gave `Truncated`).
            if is_chunked_cache {
                // Advance the incremental cursor only when new app data arrived —
                // each byte is visited at most once total (O(N) across all iterations).
                // When a streaming callback is registered, route each completed
                // chunk's payload through it so the caller can parse SSE events
                // as soon as they arrive (rather than waiting for the full body
                // to aggregate, which defeats the purpose of streaming).
                if got_app_data {
                    let body_slice = &resp_raw[he..];
                    match on_body_chunk.as_deref_mut() {
                        Some(cb) => chunk_cursor.advance_with_payload(body_slice, |payload| {
                            cb(payload);
                        }),
                        None => chunk_cursor.advance(body_slice),
                    }
                }
                if chunk_cursor.complete || conn_closed {
                    break;
                }
            } else if let Some(clen) = content_len_cache {
                if resp_raw.len() >= he.saturating_add(clen) || conn_closed {
                    break;
                }
            } else if conn_closed {
                break;
            }
        }
        if tls.state == TlsClientState::Closing || tls.state == TlsClientState::Error {
            break;
        }
        idle += 1;
        if idle > response_idle_max_polls || deadline_expired(response_deadline) {
            break;
        }
    }

    // How the transport ended, read BEFORE our own close below (review I-C).
    let stream_end = if tls.state == TlsClientState::Closing {
        crate::kernel::http_status_line::StreamEnd::CloseNotify
    } else if !net::client_is_established(slot) {
        crate::kernel::http_status_line::StreamEnd::TcpClosed
    } else {
        crate::kernel::http_status_line::StreamEnd::Open
    };
    net::client_close(slot);

    // Capture any TLS alert the response phase observed.  Without this,
    // a server-sent alert mid-response (e.g. `internal_error`,
    // `bad_record_mac`, `decode_error`) reaches us as an empty / partial
    // `resp_raw` that subsequently fails `parse_http_status_only` with a
    // bare `ParseError`, surfacing to the operator as `https-parse-error`
    // — the actual TLS alert code is lost.  Mirror it into the global
    // so `map_cloud_error` can attach the alert reason to whatever
    // terminal error the caller ultimately sees.  Handshake-path alerts
    // are captured at lines 591–592; this is the response-path twin.
    if tls.last_alert_code != 0 {
        LAST_TLS_ALERT.store(tls.last_alert_code, Ordering::Relaxed);
    }

    // Promote a TLS Error state during response into a `TlsRequired`
    // error so the caller's `map_cloud_error` returns a meaningful
    // stage (e.g. `https-tls-internal-error`) instead of a parse error
    // on whatever bytes happened to land in `resp_raw` before the
    // alert.  TlsClientState::Closing is an AUTHENTICATED close_notify
    // since 2026-11-26 (review I-C: an unprotected one after the handshake
    // is `Error` in `tls_client`) and is judged with the framing below.
    if tls.state == TlsClientState::Error {
        return Err(CloudClientError::TlsRequired);
    }

    // Completeness (2026-11-26, review I-C).  The loop above ends on the
    // framing, a TCP close, a close_notify, an idle limit or a deadline; only
    // the framing (or, for a close-delimited body, an authenticated
    // close_notify) may say the body is whole.  A 2xx with a short body is
    // `Truncated`, never a success — a TCP FIN or an idle stall mid-body used
    // to return the partial body as `Ok`.  A non-2xx keeps its status error:
    // its body is diagnostics only, and the caller's status handling (401,
    // 403, 429 ...) matters more than the cut.  A streaming caller's SSE
    // `[DONE]` sets the abort flag inside its chunk callback and may see the
    // TCP close in the same iteration: that stays `Aborted`, the result
    // `llm_remote` treats as the successful end of a stream.
    if let Some(he) = headers_end_cache {
        use crate::kernel::http_status_line as hsl;
        if let Some(status) = hsl::parse_status(&resp_raw) {
            let end = stream_end;
            let framing = hsl::body_framing(
                req.method,
                status,
                content_len_cache,
                is_chunked_cache,
                chunk_cursor.complete,
            );
            if status / 100 == 2
                && !hsl::body_complete(framing, resp_raw.len().saturating_sub(he), end)
            {
                logging::log_network(
                    0,
                    "https-client",
                    "response",
                    req.host,
                    logging::LogOutcome::Failure,
                    alloc::format!(
                        "body-truncated framing={framing:?} end={end:?} got={}",
                        resp_raw.len().saturating_sub(he)
                    )
                    .as_str(),
                );
                return Err(if ABORT_REQUEST.load(Ordering::Relaxed) {
                    CloudClientError::Aborted
                } else {
                    CloudClientError::Truncated
                });
            }
        }
    }

    // Parse HTTP response.
    //
    // In streaming mode (on_body_chunk was supplied), the body was
    // already delivered to the caller chunk-by-chunk during the
    // receive loop.  We only need the status code now — the body
    // re-parse via decode_http_chunked_body would fail with
    // ParseError whenever the server closed mid-chunk (extremely
    // common with SSE: server writes `data: [DONE]\n\n` then closes
    // before the terminal zero-chunk lands in our buffer), surfacing
    // as "https-parse-error" even though the streamed bytes ARE the
    // answer.  Bypass body decoding in that case.
    let resp = if on_body_chunk.is_some() {
        parse_http_status_only(&resp_raw)?
    } else {
        parse_http_response(&resp_raw)?
    };

    // RFC 7838: remember an `h3` advertisement for `net http3 auto`.
    let alt_svc = http_header_value(&resp_raw, b"Alt-Svc");
    if !alt_svc.is_empty() && opts.is_default() && !vouched {
        if let Ok(v) = core::str::from_utf8(alt_svc) {
            crate::kernel::http3_client::note_alt_svc(req.host, v);
        }
    }

    // Audit outcome
    let outcome = if resp.status / 100 == 2 {
        logging::LogOutcome::Success
    } else {
        logging::LogOutcome::Failure
    };
    logging::log_network(
        0,
        "https-client",
        req.method
            .iter()
            .map(|&b| b as char)
            .collect::<String>()
            .as_str(),
        req.host,
        outcome,
        alloc::format!("status={}", resp.status).as_str(),
    );

    if resp.status / 100 != 2 && !opts.any_status {
        logging::log_system(
            0,
            "https-client",
            logging::LogOutcome::Failure,
            alloc::format!("http-status={}", resp.status).as_str(),
        );
        // HIPAA-strict mode: cloud LLM and webhook responses can echo PHI
        // fragments back inside the error body (validation messages,
        // structured-output mirrors, request id stack traces).  Redact the
        // body preview entirely and surface only structural metadata.
        // Out of strict mode we keep the diagnostic preview so operators can
        // still see the exact API error message.
        let cfg = crate::kernel::security_config::CONFIG_MANAGER.config();
        if cfg.hipaa_mode || vouched {
            let ct = http_header_value(&resp_raw, b"Content-Type");
            let ct_str = core::str::from_utf8(ct).unwrap_or("<non-utf8>");
            logging::log_system(
                0,
                "https-client",
                logging::LogOutcome::Failure,
                alloc::format!(
                    "https_response status={} content_type={} len={}",
                    resp.status,
                    ct_str,
                    resp.body.len()
                )
                .as_str(),
            );
        } else {
            // Print up to 512 bytes of the error body so the operator can see
            // the exact API error message (e.g. bad deployment name, api-version).
            let preview_len = resp.body.len().min(512);
            if preview_len > 0 {
                // body may contain non-UTF-8 in edge cases; use lossy conversion
                let body_str =
                    core::str::from_utf8(&resp.body[..preview_len]).unwrap_or("<non-utf8 body>");
                logging::log_system(
                    0,
                    "https-client",
                    logging::LogOutcome::Failure,
                    alloc::format!("http-error-body={body_str}").as_str(),
                );
            }
        }
        return Err(CloudClientError::HttpError(resp.status));
    }
    Ok(resp)
}

/// Get the last TLS alert code encountered and clear it.
/// Useful for diagnostic display after a handshake failure.
pub fn get_and_clear_last_tls_alert() -> u8 {
    LAST_TLS_ALERT.swap(0, Ordering::Relaxed)
}

// ── AWS Signature Version 4 (SigV4) ─────────────────────────────────────────
//
// Reference: https://docs.aws.amazon.com/general/latest/gr/sigv4_signing.html
// HMAC-SHA256 per step; constant-time MAC comparison not needed (signing only).

/// Compute AWS `SigV4` Authorization header value for an S3 request.
///
/// `date_str`   = "YYYYMMDD"  (8 bytes)
/// `datetime_str` = "`YYYYMMDDTHHmmssZ`" (16 bytes)
pub fn s3_sigv4_auth_header(
    access_key: &[u8],
    secret_key: &[u8],
    region: &[u8],
    _bucket: &[u8],
    method: &[u8],
    path: &[u8],
    query: &[u8],
    date_str: &[u8],     // YYYYMMDD
    datetime_str: &[u8], // YYYYMMDDTHHmmssZ
    payload_hash: &[u8; 32],
    host_header: &[u8],
) -> String {
    // Step 1: Canonical request
    let canonical_headers = alloc::format!(
        "host:{}\nx-amz-content-sha256:{}\nx-amz-date:{}\n",
        core::str::from_utf8(host_header).unwrap_or(""),
        hex_encode(payload_hash),
        core::str::from_utf8(datetime_str).unwrap_or(""),
    );
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";

    let canonical_request = alloc::format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        core::str::from_utf8(method).unwrap_or("GET"),
        core::str::from_utf8(path).unwrap_or("/"),
        core::str::from_utf8(query).unwrap_or(""),
        canonical_headers,
        signed_headers,
        hex_encode(payload_hash),
    );

    // Step 2: String to sign
    let cr_hash = sha256_bytes(canonical_request.as_bytes());
    let scope = alloc::format!(
        "{}/{}/s3/aws4_request",
        core::str::from_utf8(date_str).unwrap_or(""),
        core::str::from_utf8(region).unwrap_or(""),
    );
    let string_to_sign = alloc::format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        core::str::from_utf8(datetime_str).unwrap_or(""),
        scope,
        hex_encode(&cr_hash),
    );

    // Step 3: Signing key
    let date_key = hmac_sha256_or_zero(&[b"AWS4", secret_key].concat(), date_str);
    let region_key = hmac_sha256_or_zero(&date_key, region);
    let service_key = hmac_sha256_or_zero(&region_key, b"s3");
    let signing_key = hmac_sha256_or_zero(&service_key, b"aws4_request");

    // Step 4: Signature
    let signature = hmac_sha256_or_zero(&signing_key, string_to_sign.as_bytes());

    alloc::format!(
        "AWS4-HMAC-SHA256 Credential={}/{},SignedHeaders={},Signature={}",
        core::str::from_utf8(access_key).unwrap_or(""),
        scope,
        signed_headers,
        hex_encode(&signature),
    )
}

/// Build the GCS XML API Authorization header (HMAC-SHA256 signed request).
pub fn gcs_auth_header(
    access_key: &[u8],
    secret_key: &[u8],
    method: &[u8],
    bucket: &[u8],
    object: &[u8],
    datetime_str: &[u8],
    content_type: &[u8],
) -> String {
    // GCS HMAC-SHA256 signing string:
    //   {METHOD}\n\n{ContentType}\n{Date}\n/{bucket}/{object}
    let signing_string = alloc::format!(
        "{}\n\n{}\n{}\n/{}/{}",
        core::str::from_utf8(method).unwrap_or("GET"),
        core::str::from_utf8(content_type).unwrap_or(""),
        core::str::from_utf8(datetime_str).unwrap_or(""),
        core::str::from_utf8(bucket).unwrap_or(""),
        core::str::from_utf8(object).unwrap_or(""),
    );
    let sig = hmac_sha256_or_zero(secret_key, signing_string.as_bytes());
    // GCS uses base64 encoding of the raw HMAC
    let sig_b64 = base64_encode(&sig);
    alloc::format!(
        "GOOG1 {}:{}",
        core::str::from_utf8(access_key).unwrap_or(""),
        sig_b64,
    )
}

/// Build the Microsoft Graph API Bearer token Authorization header.
pub fn onedrive_auth_header(token: &[u8]) -> String {
    alloc::format!("Bearer {}", core::str::from_utf8(token).unwrap_or(""))
}

// ── HTTP/1.1 helpers ─────────────────────────────────────────────────────────

fn build_http11(req: &CloudRequest<'_>, port: u16) -> Vec<u8> {
    let mut r = Vec::new();
    r.extend_from_slice(req.method);
    r.extend_from_slice(b" ");
    r.extend_from_slice(req.path.as_bytes());
    r.extend_from_slice(b" HTTP/1.1\r\n");
    r.extend_from_slice(b"Host: ");
    r.extend_from_slice(req.host.as_bytes());
    // RFC 9110 §7.2: Host carries the port when it is not the scheme default
    // (2026-11-26, ConnectOptions); 443 stays byte-identical to before.
    if port != HTTPS_PORT {
        r.extend_from_slice(alloc::format!(":{port}").as_bytes());
    }
    r.extend_from_slice(b"\r\n");
    r.extend_from_slice(b"Connection: close\r\n");
    // Security headers (SOC2/HIPAA best practice)
    r.extend_from_slice(b"X-Content-Type-Options: nosniff\r\n");
    r.extend_from_slice(b"Cache-Control: no-store\r\n");
    for (name, value) in req.headers {
        r.extend_from_slice(name.as_bytes());
        r.extend_from_slice(b": ");
        r.extend_from_slice(value.as_bytes());
        r.extend_from_slice(b"\r\n");
    }
    if !req.body.is_empty() {
        let len = alloc::format!("{}", req.body.len());
        r.extend_from_slice(b"Content-Length: ");
        r.extend_from_slice(len.as_bytes());
        r.extend_from_slice(b"\r\n");
    }
    r.extend_from_slice(b"\r\n");
    r.extend_from_slice(req.body);
    r
}

/// Parse JUST the HTTP status line — used by the streaming receive
/// path where the body has already been delivered to the caller via
/// `on_body_chunk`.  Sidesteps `decode_http_chunked_body`'s strict
/// terminal-zero-chunk requirement, which fails whenever an SSE
/// server closes the connection immediately after `data: [DONE]`
/// without sending the trailing `0\r\n\r\n`.
fn parse_http_status_only(raw: &[u8]) -> Result<CloudResponse, CloudClientError> {
    if raw.len() < 12 || !raw.starts_with(b"HTTP/1.") {
        return Err(CloudClientError::ParseError);
    }
    let status =
        crate::kernel::http_status_line::parse_status(raw).ok_or(CloudClientError::ParseError)?;
    Ok(CloudResponse {
        status,
        body: Vec::new(),
    })
}

fn parse_http_response(raw: &[u8]) -> Result<CloudResponse, CloudClientError> {
    // Find end of headers
    let sep = find_headers_end(raw).ok_or(CloudClientError::ParseError)?;

    // Parse status line: "HTTP/1.1 200 ..." — digits validated (review M7:
    // a non-digit byte used to underflow and abort the kernel).
    let status =
        crate::kernel::http_status_line::parse_status(raw).ok_or(CloudClientError::ParseError)?;

    let body = if http_transfer_chunked(raw) {
        decode_http_chunked_body(&raw[sep..])?
    } else {
        let payload = &raw[sep..];
        if payload.len() > HTTPS_RESPONSE_MAX {
            return Err(CloudClientError::BufferOverflow);
        }
        let mut out: Vec<u8> = Vec::new();
        out.try_reserve_exact(payload.len())
            .map_err(|_| CloudClientError::Oom)?;
        out.extend_from_slice(payload);
        out
    };
    Ok(CloudResponse { status, body })
}

fn find_headers_end(raw: &[u8]) -> Option<usize> {
    raw.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

/// Header-name lookup at line start, chunked over Content-Length
/// (`http_status_line::framing_headers`, fix3 review m-1, 2026-11-26).
fn http_transfer_chunked(raw: &[u8]) -> bool {
    let Some(headers) = find_headers_end(raw) else {
        return false;
    };
    crate::kernel::http_status_line::framing_headers(&raw[..headers])
        .is_ok_and(|framing| framing.chunked)
}

fn parse_chunk_size_line(body: &[u8], mut idx: usize) -> Option<(usize, usize)> {
    let mut size = 0usize;
    let mut saw_digit = false;
    while idx < body.len() {
        let b = body[idx];
        if b == b';' {
            // Skip chunk extensions until CRLF.
            while idx + 1 < body.len() {
                if body[idx] == b'\r' && body[idx + 1] == b'\n' {
                    return Some((size, idx + 2));
                }
                idx += 1;
            }
            return None;
        }
        if b == b'\r' {
            if idx + 1 < body.len() && body[idx + 1] == b'\n' {
                return if saw_digit {
                    Some((size, idx + 2))
                } else {
                    None
                };
            }
            return None;
        }
        let v = match b {
            b'0'..=b'9' => (b - b'0') as usize,
            b'a'..=b'f' => (b - b'a' + 10) as usize,
            b'A'..=b'F' => (b - b'A' + 10) as usize,
            _ => return None,
        };
        saw_digit = true;
        size = size.checked_mul(16)?.checked_add(v)?;
        idx += 1;
    }
    None
}

/// Incremental chunked-encoding parser.  Each byte in the body is visited
/// at most once across all calls — O(N) total work regardless of how many
/// times `advance` is invoked as new data arrives.
struct ChunkCursor {
    /// Offset into the body slice (i.e. `resp_raw`[`headers_end`..]) up to which
    /// all complete chunks have already been consumed.
    cursor: usize,
    /// Set once the terminal zero-length chunk + trailer are seen.
    complete: bool,
}

impl ChunkCursor {
    const fn new() -> Self {
        Self {
            cursor: 0,
            complete: false,
        }
    }

    /// Advance the cursor over as many complete chunks as are now available
    /// in `body`.  After this call, `self.complete` is true if the full
    /// chunked body (including terminal zero-chunk) has been received.
    fn advance(&mut self, body: &[u8]) {
        self.advance_with_payload(body, |_| {});
    }

    /// Variant of [`advance`] that invokes `on_payload` with the data
    /// bytes of each chunk as it completes.  Used by the SSE-aware
    /// streaming HTTPS path so each chunk's text reaches the SSE event
    /// parser as soon as it arrives over TLS, rather than waiting for
    /// the full response to be aggregated.
    ///
    /// The payload range excludes the chunk size line and the chunk's
    /// trailing CRLF — callers receive raw chunk content only.
    fn advance_with_payload<F: FnMut(&[u8])>(&mut self, body: &[u8], mut on_payload: F) {
        if self.complete {
            return;
        }
        let mut idx = self.cursor;
        loop {
            let Some((chunk_size, next)) = parse_chunk_size_line(body, idx) else {
                return; // Incomplete size line — wait for more data.
            };
            if chunk_size == 0 {
                // Terminal chunk: require at least the minimal trailer "\r\n".
                let trailer = &body[next..];
                if trailer.windows(4).any(|w| w == b"\r\n\r\n") || trailer == b"\r\n" {
                    self.complete = true;
                }
                // Don't advance cursor — re-check if trailer arrives later.
                return;
            }
            // Need chunk_size data bytes + trailing CRLF.
            let Some(end_of_data) = next.checked_add(chunk_size) else {
                return;
            };
            if end_of_data + 1 >= body.len() {
                return; // Data or CRLF not yet received.
            }
            if body[end_of_data] != b'\r' || body[end_of_data + 1] != b'\n' {
                return; // Malformed chunk boundary.
            }
            // Chunk fully received — emit payload, then step past.
            on_payload(&body[next..end_of_data]);
            idx = end_of_data + 2;
            self.cursor = idx;
        }
    }
}

fn http_chunked_is_complete(body: &[u8]) -> bool {
    let mut idx = 0usize;
    loop {
        let Some((chunk_size, next)) = parse_chunk_size_line(body, idx) else {
            return false;
        };
        idx = next;
        if chunk_size == 0 {
            // Final chunk. Require full trailer terminator (CRLFCRLF).
            if idx + 1 >= body.len() {
                return false;
            }
            let trailer = &body[idx..];
            return trailer.windows(4).any(|w| w == b"\r\n\r\n") || trailer == b"\r\n";
        }
        let Some(end_of_chunk) = idx.checked_add(chunk_size) else {
            return false;
        };
        if end_of_chunk + 1 >= body.len() {
            return false;
        }
        if body[end_of_chunk] != b'\r' || body[end_of_chunk + 1] != b'\n' {
            return false;
        }
        idx = end_of_chunk + 2;
    }
}

fn decode_http_chunked_body(body: &[u8]) -> Result<Vec<u8>, CloudClientError> {
    let mut out = Vec::new();
    let mut idx = 0usize;
    loop {
        let Some((chunk_size, next)) = parse_chunk_size_line(body, idx) else {
            return Err(CloudClientError::ParseError);
        };
        idx = next;
        if chunk_size == 0 {
            return Ok(out);
        }
        let end_of_chunk = idx
            .checked_add(chunk_size)
            .ok_or(CloudClientError::ParseError)?;
        if end_of_chunk + 1 >= body.len() {
            return Err(CloudClientError::ParseError);
        }
        // Cap accumulated decoded body to the same global limit as raw
        // response — chunked encoding otherwise lets a server bypass the
        // streaming cap by spreading bytes across many small chunks.
        if out.len().saturating_add(chunk_size) > HTTPS_RESPONSE_MAX {
            return Err(CloudClientError::BufferOverflow);
        }
        out.try_reserve_exact(chunk_size)
            .map_err(|_| CloudClientError::Oom)?;
        out.extend_from_slice(&body[idx..end_of_chunk]);
        if body[end_of_chunk] != b'\r' || body[end_of_chunk + 1] != b'\n' {
            return Err(CloudClientError::ParseError);
        }
        idx = end_of_chunk + 2;
    }
}

// ── Cryptographic helpers ───────────────────────────────────────────────────

/// HMAC-SHA256.  HMAC accepts any key length per RFC 2104, so
/// `new_from_slice` is structurally infallible for `Hmac<Sha256>`.  We still
/// avoid `.expect(...)` to keep the kernel panic-free under any future
/// dependency drift; a construction failure surfaces as `CloudClientError::Internal`
/// instead of a kernel panic.
fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<[u8; 32], CloudClientError> {
    let mut mac = HmacSha256::new_from_slice(key).map_err(|_| CloudClientError::Internal)?;
    mac.update(data);
    let result = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    Ok(out)
}

/// Infallible HMAC-SHA256 wrapper for the public `SigV4` / GCS auth-header
/// helpers, which return `String` and cannot bubble a `Result` without
/// changing their public API.  HMAC-SHA256 cannot actually fail in
/// `Hmac<Sha256>::new_from_slice` (any key length is accepted), so the
/// fallback path is unreachable in practice; we keep it as a defensive
/// no-panic guarantee.  A zero MAC produces an obviously-invalid signature
/// that the server will reject with HTTP 403, which is strictly safer than
/// emitting a forged Authorization line.
fn hmac_sha256_or_zero(key: &[u8], data: &[u8]) -> [u8; 32] {
    hmac_sha256(key, data).unwrap_or([0u8; 32])
}

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    let r = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&r);
    out
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xF) as usize] as char);
    }
    s
}

/// Minimal base64 encoding (RFC 4648, standard alphabet).
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len().saturating_add(2) / 3).saturating_mul(4));
    let mut i = 0;
    while i + 2 < bytes.len() {
        let n =
            (u32::from(bytes[i]) << 16) | (u32::from(bytes[i + 1]) << 8) | u32::from(bytes[i + 2]);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
        i += 3;
    }
    if i < bytes.len() {
        let b0 = u32::from(bytes[i]);
        let b1 = if i + 1 < bytes.len() {
            u32::from(bytes[i + 1])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if i + 1 < bytes.len() {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        out.push('=');
    }
    out
}

// ── Wall-clock time ───────────────────────────────────────────────────────────
// Calendar time comes from the kernel wall clock (kernel::wallclock, UCF
// TIME-001).  The former hard-coded 2026-01-01 base epoch is gone (gap review
// 2026-09-29, platform-boot-time-power-v02): it signed S3/GCS requests with a
// date wrong by days-to-years, and after an NTP sync it double-counted uptime
// (base = sync time, plus *total* uptime).  Signing with a fabricated date is
// worse than refusing to sign.

/// (date "YYYYMMDD", datetime "`YYYYMMDDTHHmmssZ`") for SigV4/GCS signing, or
/// `None` while the wall clock is unset.
pub fn utc_datetime() -> Option<([u8; 8], [u8; 16])> {
    crate::kernel::wallclock::now_unix_secs().map(crate::kernel::time_civil::sigv4_datetime)
}
