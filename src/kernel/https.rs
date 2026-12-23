// Secure HTTPS Server for NexusAI OS Medical Devices
//
// Industry-standard HTTPS/1.1 server with full TLS 1.3 encryption.
//
// ═══════════════════════════════════════════════════════════════════════════════
// COMPLIANCE
// ═══════════════════════════════════════════════════════════════════════════════
//
// IEC 62443-4-2  – Industrial automation security
//   CR 1.1   – Human user identification and authentication (mTLS)
//   CR 3.1   – Communication integrity (TLS 1.3 + AEAD)
//   CR 4.1   – Information confidentiality (ChaCha20-Poly1305)
//   CR 6.1   – Audit log accessibility (structured audit events)
//   CR 7.1   – Denial of service protection (rate limiting)
//
// FDA Pre-Market Cybersecurity Guidance (2023)
//   §V.B.4   – Authenticated & encrypted channels (TLS 1.3)
//   §V.B.8   – Audit logging & monitoring
//
// HIPAA §164.312
//   (e)(1)   – Transmission security (TLS 1.3)
//
// ═══════════════════════════════════════════════════════════════════════════════
// TRANSPORT STACK
// ═══════════════════════════════════════════════════════════════════════════════
//
//   Application    →  HTTPS (this module)
//   Presentation   →  HTTP/1.1 parser
//   Transport      →  TLS 1.3 (tls.rs)
//   Network        →  TCP/IP (net.rs)
//   Link           →  VirtIO-net (net_virtio.rs)
//
// Cipher suite: TLS_CHACHA20_POLY1305_SHA256 (0x1303)

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG};
use crate::kernel::crypto::crc32;
use crate::kernel::{logging, metrics, net, req_buf, session, tls};
use alloc::string::String;
use alloc::vec::Vec;

// ── Configuration ───────────────────────────────────────────────────────────

/// Default HTTPS port
pub const HTTPS_DEFAULT_PORT: u16 = 8443;

/// Maximum concurrent HTTPS connections
const MAX_HTTPS_CONNS: usize = net::MAX_TCP_CONNS;

/// Maximum request size (16 KB)
const MAX_REQUEST_SIZE: usize = 16384;

/// Rate limit: max requests per minute per connection
const MAX_REQUESTS_PER_MINUTE: u32 = 300;

/// Session idle timeout in poll cycles (~10 seconds at 50Hz)
const IDLE_TIMEOUT_POLLS: u32 = 500;

/// Maximum connections allowed from a single source IP address.
/// With `MAX_HTTPS_CONNS=4`, allowing 2 per IP means a single attacker
/// cannot exhaust all slots.
const MAX_CONNS_PER_SOURCE_IP: usize = 2;

/// Slowloris defense: maximum poll cycles allowed for a connection to
/// deliver a complete HTTP request header block (\r\n\r\n).
/// At 50 Hz this is ~4 seconds.  Legitimate clients complete headers in <1s.
const HEADER_DEADLINE_POLLS: u32 = 200;

/// After a 400 / 413 the connection closes once the client has been quiet
/// for this many polls (~0.5 s).  Closing while it still sends can reset the
/// connection before the client has read the reply.
const CLOSE_QUIET_POLLS: u32 = 25;

/// Unread decrypted bytes above which TCP data is left in its ring
/// (2026-12-22).  One more read plus one full record still fits under
/// `tls::RX_HARD_CAP`; over that cap TLS ends the session with an alert, so
/// a client that sent quickly lost its connection.
const RX_FEED_LIMIT: usize = tls::RX_HARD_CAP - 16_384 - 512;

// ── HTTP Status Codes ───────────────────────────────────────────────────────

#[repr(u16)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum HttpStatus {
    Ok = 200,
    Created = 201,
    NoContent = 204,
    BadRequest = 400,
    Unauthorized = 401,
    Forbidden = 403,
    NotFound = 404,
    MethodNotAllowed = 405,
    RequestTooLarge = 413,
    TooManyRequests = 429,
    InternalServerError = 500,
    NotImplemented = 501,
    ServiceUnavailable = 503,
}

impl HttpStatus {
    fn reason_phrase(self) -> &'static str {
        match self {
            HttpStatus::Ok => "OK",
            HttpStatus::Created => "Created",
            HttpStatus::NoContent => "No Content",
            HttpStatus::BadRequest => "Bad Request",
            HttpStatus::Unauthorized => "Unauthorized",
            HttpStatus::Forbidden => "Forbidden",
            HttpStatus::NotFound => "Not Found",
            HttpStatus::MethodNotAllowed => "Method Not Allowed",
            HttpStatus::RequestTooLarge => "Request Entity Too Large",
            HttpStatus::TooManyRequests => "Too Many Requests",
            HttpStatus::InternalServerError => "Internal Server Error",
            HttpStatus::NotImplemented => "Not Implemented",
            HttpStatus::ServiceUnavailable => "Service Unavailable",
        }
    }
}

// ── HTTP Request/Response ───────────────────────────────────────────────────

#[derive(Clone)]
pub struct HttpRequest<'a> {
    pub method: &'a [u8],
    pub path: &'a [u8],
    pub headers: Vec<(&'a [u8], &'a [u8])>,
    pub body: &'a [u8],
    /// SHA-256 of the client certificate (the value `x5t#S256` uses).
    /// Set by the dispatcher, and only after it verified the certificate
    /// and the session binding for this route; never by the parser.
    pub client_fp: Option<[u8; 32]>,
}

pub struct HttpResponse {
    pub status: HttpStatus,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn new(status: HttpStatus) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn with_body(mut self, body: Vec<u8>) -> Self {
        self.body = body;
        self
    }

    pub fn with_header(mut self, name: &'static str, value: String) -> Self {
        self.headers.push((name, value));
        self
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut response = Vec::new();

        // Status line
        response.extend_from_slice(b"HTTP/1.1 ");
        let status_str = alloc::format!("{}", self.status as u16);
        response.extend_from_slice(status_str.as_bytes());
        response.extend_from_slice(b" ");
        response.extend_from_slice(self.status.reason_phrase().as_bytes());
        response.extend_from_slice(b"\r\n");

        // Headers (sanitize defensively against response-splitting injection:
        // any CR / LF / NUL byte coming from a caller-derived value would let
        // an attacker forge headers or terminate the response prematurely.
        // RFC 7230 §3.2 disallows these bytes in field-content; we replace
        // each with `_` and emit a security log so operators see the misuse.)
        for (name, value) in &self.headers {
            let name_bytes = name.as_bytes();
            let value_bytes = value.as_bytes();
            let dirty = value_bytes
                .iter()
                .any(|&b| b == b'\r' || b == b'\n' || b == 0)
                || name_bytes
                    .iter()
                    .any(|&b| b == b'\r' || b == b'\n' || b == 0 || b == b':');
            response.extend_from_slice(name_bytes);
            response.extend_from_slice(b": ");
            if dirty {
                logging::log_security(
                    0,
                    "https",
                    "header-sanitized",
                    name,
                    logging::LogOutcome::Denied,
                    "crlf-or-nul-in-header",
                );
                for &b in value_bytes {
                    if b == b'\r' || b == b'\n' || b == 0 {
                        response.push(b'_');
                    } else {
                        response.push(b);
                    }
                }
            } else {
                response.extend_from_slice(value_bytes);
            }
            response.extend_from_slice(b"\r\n");
        }

        // Content-Length (if body present)
        if !self.body.is_empty() {
            response.extend_from_slice(b"Content-Length: ");
            let len_str = alloc::format!("{}", self.body.len());
            response.extend_from_slice(len_str.as_bytes());
            response.extend_from_slice(b"\r\n");
        }

        // Server header
        response.extend_from_slice(b"Server: ");
        response.extend_from_slice(super::branding::HTTP_SERVER_ID.as_bytes());
        response.extend_from_slice(b"\r\n");

        // Mandatory security headers for browser/admin surfaces.
        response.extend_from_slice(
            b"Strict-Transport-Security: max-age=31536000; includeSubDomains\r\n",
        );
        response.extend_from_slice(b"X-Frame-Options: DENY\r\n");
        response.extend_from_slice(b"X-Content-Type-Options: nosniff\r\n");
        response.extend_from_slice(b"Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; form-action 'self'\r\n");
        response.extend_from_slice(b"Referrer-Policy: strict-origin-when-cross-origin\r\n");
        response.extend_from_slice(
            b"Permissions-Policy: geolocation=(), microphone=(), camera=(), payment=()\r\n",
        );
        response.extend_from_slice(b"Cache-Control: no-store, no-cache, must-revalidate\r\n");
        response.extend_from_slice(b"Pragma: no-cache\r\n");

        // End of headers
        response.extend_from_slice(b"\r\n");

        // Body
        if !self.body.is_empty() {
            response.extend_from_slice(&self.body);
        }

        response
    }
}

// ── Route Handler ───────────────────────────────────────────────────────────

/// Handler function type: receives request, returns response.
pub type RouteHandler = fn(&HttpRequest) -> HttpResponse;

struct RouteRegistration {
    method: &'static [u8], // b"GET", b"POST", etc.
    path: &'static [u8],   // b"/api/health", etc.
    handler: RouteHandler,
    require_mtls: bool,
    required_scope: u64,
    /// The route also takes every request under `path`: `path` followed by
    /// `/...` or `?...` (2026-12-12, FHIR instance reads and searches).
    /// Every other route matches the request target byte for byte.
    prefix: bool,
}

/// Does `target` (the request target as sent) fall under the prefix route
/// `path`?  The byte after the prefix must end the path segment, so
/// `/fhir/Patient` never takes `/fhir/PatientX`.
fn prefix_matches(path: &[u8], target: &[u8]) -> bool {
    match target.strip_prefix(path) {
        Some(rest) => matches!(rest.first(), None | Some(b'/' | b'?')),
        None => false,
    }
}

// 32 until 2026-12-12, 48 until 2026-12-22 (nine FHIR patient-data types).
const MAX_ROUTES: usize = 64;

// ── Per-Connection HTTPS State ──────────────────────────────────────────────

struct HttpsConn {
    active: bool,
    /// `net::TcpConn::accepted` of the connection this session is for.
    tcp_serial: u32,
    conn_idx: usize,
    tls: tls::TlsSession,
    session: session::SessionBinding,
    request_buf: [u8; MAX_REQUEST_SIZE],
    request_len: usize,
    request_count: u32,
    rate_window: u32,
    rate_tick: u64,
    idle_polls: u32,
    /// IPv4 source address of the remote peer (used for per-IP limit enforcement).
    src_ip: [u8; 4],
    /// Counts poll cycles elapsed since TLS was established but a complete
    /// HTTP header block has not yet been received (Slowloris guard).
    header_polls: u32,
    /// Auth-level peer binding derived from the verified mTLS leaf-cert
    /// digest (32-byte SHA-256 produced by `tls::TlsSession::client_identity`).
    /// `Some` only after the TLS handshake completes with a verified client
    /// certificate; `None` for not-yet-bound or non-mTLS connections.
    /// Callers that mint an `auth::session::SessionToken` for this peer
    /// MUST invoke `auth::session::bind_peer(&token, *peer_binding)` once
    /// and `auth::session::verify_peer(&token, peer_binding)` on every
    /// privileged operation; mismatch is a terminal denial.
    peer_binding: Option<[u8; 32]>,
    /// Auth-level session token minted at handshake completion when the
    /// peer's mTLS leaf-cert hash is registered in `auth::peer_pin::PEER_PIN_REGISTRY`.
    /// `Some` for authenticated mTLS peers; `None` for anonymous or
    /// not-yet-handshaked connections.  Privileged request handlers retrieve
    /// this and call `auth::session::verify_peer(token, peer_binding)` before
    /// any RBAC-gated operation; mismatch or `None` denies.
    ///
    /// On `reset()` the token is `revoke`d in `SESSION_TABLE` so a stolen
    /// token cannot outlive the TCP connection it was minted for.
    session_token: Option<crate::kernel::auth::session::SessionToken>,
    /// User id resolved from the peer-pin registry at handshake.  Cached
    /// alongside `session_token` so dispatch sites don't have to re-lookup
    /// on every request.  `None` when `session_token` is `None`.
    auth_user_id: Option<u32>,
    /// `request_buf` holds the start of another request, so it is looked at
    /// again without waiting for new data.
    more_buffered: bool,
    /// The request could not be framed (400 / 413 was queued): where the next
    /// one starts is unknown, so input is discarded and the connection closed.
    closing: bool,
    closing_polls: u32,
}

impl HttpsConn {
    const fn new() -> Self {
        Self {
            active: false,
            conn_idx: 0,
            tcp_serial: 0,
            tls: tls::TlsSession::empty_with_alpn(
                crate::kernel::tls_hello_ext::ALPN_HTTPS_LISTENER,
            ),
            session: session::SessionBinding::new(),
            request_buf: [0; MAX_REQUEST_SIZE],
            request_len: 0,
            request_count: 0,
            rate_window: 0,
            rate_tick: 0,
            idle_polls: 0,
            src_ip: [0; 4],
            header_polls: 0,
            peer_binding: None,
            session_token: None,
            auth_user_id: None,
            more_buffered: false,
            closing: false,
            closing_polls: 0,
        }
    }

    fn reset(&mut self) {
        self.active = false;
        self.tls.reset();
        self.session.reset();
        self.request_buf = [0; MAX_REQUEST_SIZE];
        self.request_len = 0;
        self.request_count = 0;
        self.rate_window = 0;
        self.rate_tick = 0;
        self.idle_polls = 0;
        self.src_ip = [0; 4];
        self.header_polls = 0;
        self.peer_binding = None;
        // Revoke the auth-level session token on connection teardown so a
        // session token that somehow leaked cannot outlive the TCP session
        // it was minted for.  `revoke` is a no-op if the token is already
        // gone (e.g. expired by the timeout sweep).
        if let Some(tok) = self.session_token.take() {
            crate::kernel::auth::session::SESSION_TABLE.revoke(&tok);
        }
        self.auth_user_id = None;
        self.more_buffered = false;
        self.closing = false;
        self.closing_polls = 0;
    }

    /// Release the first `n` bytes of the request buffer, keep the rest.
    /// The released bytes are wiped (an access token may be among them).
    fn consume_request(&mut self, n: usize) {
        self.request_len = req_buf::release_front(&mut self.request_buf, self.request_len, n);
        self.more_buffered = self.request_len > 0;
    }
}

// ── Global Server State ─────────────────────────────────────────────────────

struct HttpsServerState {
    running: bool,
    port: u16,
    server: net::TcpServer,
    conns: [HttpsConn; MAX_HTTPS_CONNS],
    routes: [Option<RouteRegistration>; MAX_ROUTES],
    route_count: usize,
}

impl HttpsServerState {
    const fn new() -> Self {
        Self {
            running: false,
            port: HTTPS_DEFAULT_PORT,
            server: net::TcpServer::new(HTTPS_DEFAULT_PORT),
            conns: [
                HttpsConn::new(),
                HttpsConn::new(),
                HttpsConn::new(),
                HttpsConn::new(),
            ],
            routes: [const { None }; MAX_ROUTES],
            route_count: 0,
        }
    }
}

static mut HTTPS_SERVER: HttpsServerState = HttpsServerState::new();

unsafe fn https_server() -> &'static mut HttpsServerState {
    // Safety: single-threaded cooperative network stack — the HTTPS server
    // state is only touched from the net poll loop on the primary core.
    unsafe { &mut HTTPS_SERVER }
}

// ── Public API ──────────────────────────────────────────────────────────────

/// Initialize the HTTPS server on the default port (8443).
/// Returns true if successful, false if network is unavailable.
pub fn init() -> bool {
    init_with_port(HTTPS_DEFAULT_PORT)
}

/// Initialize the HTTPS server on a custom port.
pub fn init_with_port(port: u16) -> bool {
    if !net::is_up() {
        return false;
    }

    // Safety: https_server()'s contract — single-threaded net poll/CLI path owns the server state.
    unsafe {
        let s = https_server();
        s.port = port;
        s.server.listen_port = port;
        net::register_server(&raw mut s.server);
        s.running = true;

        // Register default health check route
        let _ = register_route(b"GET", b"/health", handle_health_check, false);
        let _ = register_route(b"GET", b"/", handle_root, false);
    }

    logging::log_network(
        0,
        "https",
        "service-init",
        &alloc::format!("0.0.0.0:{port}"),
        logging::LogOutcome::Success,
        "tls13-enabled",
    );

    true
}

/// Register a route handler.
pub fn register_route(
    method: &'static [u8],
    path: &'static [u8],
    handler: RouteHandler,
    require_mtls: bool,
) -> Result<(), &'static str> {
    register_route_scoped(method, path, handler, require_mtls, 0)
}

/// Register a route handler with an optional required scope bitmask.
/// When `required_scope != 0`, mTLS identity and session binding are enforced.
pub fn register_route_scoped(
    method: &'static [u8],
    path: &'static [u8],
    handler: RouteHandler,
    require_mtls: bool,
    required_scope: u64,
) -> Result<(), &'static str> {
    register_route_inner(method, path, handler, require_mtls, required_scope, false)
}

/// As [`register_route_scoped`], for a route that also takes everything
/// under `path` (`path/...` and `path?...`); the handler reads the rest of
/// the request target itself.  Exact routes registered EARLIER win, so
/// register a fixed sub-path (such as `<path>/$validate`) before its prefix.
pub fn register_route_prefix_scoped(
    method: &'static [u8],
    path: &'static [u8],
    handler: RouteHandler,
    require_mtls: bool,
    required_scope: u64,
) -> Result<(), &'static str> {
    register_route_inner(method, path, handler, require_mtls, required_scope, true)
}

fn register_route_inner(
    method: &'static [u8],
    path: &'static [u8],
    handler: RouteHandler,
    require_mtls: bool,
    required_scope: u64,
    prefix: bool,
) -> Result<(), &'static str> {
    // Safety: https_server()'s contract — single-threaded net poll/CLI path owns the server state.
    unsafe {
        let s = https_server();
        if s.route_count >= MAX_ROUTES {
            return Err("route table full");
        }

        s.routes[s.route_count] = Some(RouteRegistration {
            method,
            path,
            handler,
            require_mtls,
            required_scope,
            prefix,
        });
        s.route_count += 1;
        Ok(())
    }
}

/// Stop the HTTPS server.
pub fn stop() {
    // Safety: https_server()'s contract — single-threaded net poll/CLI path owns the server state.
    unsafe {
        let s = https_server();
        s.running = false;
        for i in 0..MAX_HTTPS_CONNS {
            if s.conns[i].active {
                net::tcp_close(&mut s.server, s.conns[i].conn_idx);
                s.conns[i].reset();
            }
        }
    }
}

/// Poll the HTTPS server (call periodically from scheduler).
pub fn poll() {
    // Safety: https_server()'s contract — single-threaded net poll/CLI path owns the server state.
    unsafe {
        let s = https_server();
        if !s.running {
            return;
        }

        // Accept new connections
        for tcp_idx in 0..net::MAX_TCP_CONNS {
            let conn = &s.server.conns[tcp_idx];
            if conn.state != net::TcpState::Established {
                continue;
            }

            // Check if already assigned
            if s.conns.iter().any(|hc| hc.active && hc.conn_idx == tcp_idx) {
                continue;
            }

            // Find free HTTPS slot
            let peer_ip = s.server.conns[tcp_idx].remote_ip;

            // Per-IP connection limit: count active HTTPS slots for this IP.
            let ip_count = s
                .conns
                .iter()
                .filter(|hc| hc.active && hc.src_ip == peer_ip)
                .count();
            if ip_count >= MAX_CONNS_PER_SOURCE_IP {
                net::tcp_close(&mut s.server, tcp_idx);
                logging::log_network(
                    0,
                    "https",
                    "connection-rejected",
                    "per-ip-limit",
                    logging::LogOutcome::Denied,
                    "too-many-connections-from-ip",
                );
                continue;
            }

            let Some(https_idx) = s.conns.iter().position(|hc| !hc.active) else {
                net::tcp_close(&mut s.server, tcp_idx);
                logging::log_network(
                    0,
                    "https",
                    "connection-rejected",
                    "capacity",
                    logging::LogOutcome::Denied,
                    "max-connections-reached",
                );
                continue;
            };

            s.conns[https_idx].active = true;
            s.conns[https_idx].conn_idx = tcp_idx;
            s.conns[https_idx].tcp_serial = s.server.conns[tcp_idx].accepted;
            s.conns[https_idx].src_ip = peer_ip;
            s.conns[https_idx].tls.reset();

            logging::log_network(
                0,
                "https",
                "connection-accepted",
                "tcp-session",
                logging::LogOutcome::Success,
                "tls-handshake-pending",
            );
        }

        // Process active HTTPS connections
        for https_idx in 0..MAX_HTTPS_CONNS {
            if !s.conns[https_idx].active {
                continue;
            }

            let tcp_idx = s.conns[https_idx].conn_idx;
            let tcp_conn = &mut s.server.conns[tcp_idx];

            if !tcp_conn.is_live(s.conns[https_idx].tcp_serial) {
                s.conns[https_idx].reset();
                continue;
            }

            // Read TCP data and feed to TLS (feed_data reassembles records
            // across pops; see tls.rs note of 2026-09-13).
            while tcp_conn.rx_available() > 0 && s.conns[https_idx].tls.rx_len <= RX_FEED_LIMIT {
                let mut buf = [0u8; 512];
                let n = tcp_conn.rx_pop(&mut buf);
                if n > 0 {
                    s.conns[https_idx].tls.feed_data(&buf[..n]);
                    s.conns[https_idx].idle_polls = 0;
                } else {
                    break;
                }
            }

            // Send TLS output to TCP
            let tls_session = &mut s.conns[https_idx].tls;
            if tls_session.tx_len > 0 {
                let n = tcp_conn.tx_push(&tls_session.tx_buf[..tls_session.tx_len]);
                if n > 0 {
                    // Shift remaining bytes
                    let remaining = tls_session.tx_len - n;
                    if remaining > 0 {
                        tls_session.tx_buf.copy_within(n..tls_session.tx_len, 0);
                    }
                    tls_session.tx_len = remaining;
                }
            }

            // Terminate live sessions whose mTLS identity is now revoked.
            if s.conns[https_idx].active
                && tls_session.state == tls::TlsState::Established
                && tls_session.client_cert_verified
            {
                // 2026-12-01: legacy revoke table + trust-bundle client policy.
                if tls::session_is_revoked(tls_session) {
                    net::tcp_close(&mut s.server, tcp_idx);
                    s.conns[https_idx].reset();
                    logging::log_security(
                        0,
                        "https",
                        "session-revoked",
                        "mtls-identity",
                        logging::LogOutcome::Denied,
                        "session-terminated-revoked-cert",
                    );
                    continue;
                }
            }

            // NOTE: application data is processed AFTER the mTLS session
            // binding below — see the moved block there (2026-09-12).

            // Zero-trust session binding for mTLS identities:
            // bind once after certificate verification, and fail closed if
            // identity drifts mid-session.
            //
            // Auth-level binding: when the leaf-cert digest is the canonical
            // 32-byte SHA-256 (`client_identity_len == 32`) we materialise an
            // `auth::session` peer-binding via `current_peer_binding_from_cert`
            // AND mint an `auth::session::SessionToken` via
            // `peer_pin::mint_session_for_peer`, stashing both on the
            // connection for downstream RBAC dispatch.  Privileged request
            // handlers MUST then call
            // `auth::session::verify_peer(&token, &peer_binding)` before any
            // RBAC-gated op; mismatch is a terminal denial.  Anonymous
            // mTLS peers (no pin entry) yield `session_token = None` and
            // every RBAC-gated op denies for lack of a session.
            if s.conns[https_idx].active
                && tls_session.state == tls::TlsState::Established
                && tls_session.client_cert_verified
            {
                let id_len = tls_session.client_identity_len;
                if id_len > 0 && id_len <= session::MAX_IDENTITY_BYTES {
                    let peer_id = &tls_session.client_identity[..id_len];
                    if !s.conns[https_idx].session.is_bound() {
                        if s.conns[https_idx]
                            .session
                            .bind(peer_id, metrics::uptime_ticks())
                        {
                            // Compute the auth-level binding once at
                            // handshake completion.  `from_cert` returns
                            // None for sentinel collisions (PEER_BINDING_UNSET
                            // / PEER_BINDING_LOCAL_SYSCALL) — those are
                            // refused so a network peer cannot spoof a
                            // kernel-local origin.
                            if id_len == 32 {
                                let mut pin_hash = [0u8; 32];
                                pin_hash.copy_from_slice(peer_id);
                                s.conns[https_idx].peer_binding =
                                    crate::kernel::auth::session::current_peer_binding_from_cert(
                                        &pin_hash,
                                    );
                                // Mint the auth-level session if the
                                // operator has registered a pin → user_id
                                // mapping for this leaf cert.  `None`
                                // here means anonymous mTLS — the
                                // connection still proceeds (read-only
                                // routes may not need a session) but
                                // every RBAC-gated handler will deny.
                                if let Some(token) =
                                    crate::kernel::auth::peer_pin::mint_session_for_peer(
                                        crate::kernel::auth::peer_pin::PeerPinKind::TlsCert,
                                        &pin_hash,
                                    )
                                {
                                    s.conns[https_idx].auth_user_id =
                                        crate::kernel::auth::peer_pin::PEER_PIN_REGISTRY.lookup(
                                            crate::kernel::auth::peer_pin::PeerPinKind::TlsCert,
                                            &pin_hash,
                                        );
                                    s.conns[https_idx].session_token = Some(token);
                                }
                            }
                            logging::log_security(
                                0,
                                "https",
                                "session-bound",
                                "mtls-identity",
                                logging::LogOutcome::Success,
                                "identity-bound-to-session",
                            );
                        }
                    } else if !s.conns[https_idx].session.matches(peer_id) {
                        net::tcp_close(&mut s.server, tcp_idx);
                        s.conns[https_idx].reset();
                        logging::log_security(
                            0,
                            "https",
                            "session-invalidated",
                            "mtls-identity",
                            logging::LogOutcome::Denied,
                            "session-identity-mismatch",
                        );
                        continue;
                    }
                }
            }

            // Process decrypted application data.  This MUST run after the
            // session-binding block above: a fast client (OpenSSL) sends its
            // Finished and the first request back-to-back, so both land in
            // the same poll cycle — dispatching before the bind made every
            // mTLS route deny with "Session identity mismatch" (found via the
            // medical e2e harness, 2026-09-12).
            //
            // One request per poll, and only once the previous reply has left
            // the TLS buffer: a second reply that does not fit there fails
            // the session closed.
            if s.conns[https_idx].closing {
                s.conns[https_idx].tls.rx_len = 0;
                s.conns[https_idx].request_len = 0;
                s.conns[https_idx].closing_polls += 1;
                let quiet = s.conns[https_idx].idle_polls >= CLOSE_QUIET_POLLS;
                let sent =
                    s.conns[https_idx].tls.tx_len == 0 && s.server.conns[tcp_idx].tx_pending() == 0;
                if (quiet && sent) || s.conns[https_idx].closing_polls > IDLE_TIMEOUT_POLLS {
                    net::tcp_close(&mut s.server, tcp_idx);
                    s.conns[https_idx].reset();
                    continue;
                }
            } else if s.conns[https_idx].tls.state == tls::TlsState::Established
                && s.conns[https_idx].tls.tx_len == 0
                && (s.conns[https_idx].tls.rx_len > 0 || s.conns[https_idx].more_buffered)
            {
                process_http_request(https_idx);
            }

            // Idle timeout
            s.conns[https_idx].idle_polls += 1;
            if s.conns[https_idx].idle_polls > IDLE_TIMEOUT_POLLS {
                net::tcp_close(&mut s.server, tcp_idx);
                s.conns[https_idx].reset();
                logging::log_network(
                    0,
                    "https",
                    "connection-timeout",
                    "idle",
                    logging::LogOutcome::Info,
                    "session-timeout",
                );
            }

            // Slowloris defense: kill connections that are TLS-established but
            // have not yet delivered a complete \r\n\r\n header block within
            // HEADER_DEADLINE_POLLS cycles.  Legitimate browsers send headers
            // in a single TLS record; a compliant keep-alive reuse also sends
            // headers promptly.
            if s.conns[https_idx].active {
                let tls_ok = s.conns[https_idx].tls.state == tls::TlsState::Established;
                let headers_incomplete = s.conns[https_idx].request_len > 0
                    && find_subsequence(
                        &s.conns[https_idx].request_buf[..s.conns[https_idx].request_len],
                        b"\r\n\r\n",
                    )
                    .is_none();
                if tls_ok && headers_incomplete {
                    s.conns[https_idx].header_polls += 1;
                    if s.conns[https_idx].header_polls > HEADER_DEADLINE_POLLS {
                        net::tcp_close(&mut s.server, tcp_idx);
                        s.conns[https_idx].reset();
                        logging::log_network(
                            0,
                            "https",
                            "connection-aborted",
                            "slowloris",
                            logging::LogOutcome::Denied,
                            "header-deadline-exceeded",
                        );
                    }
                } else if tls_ok {
                    // Headers complete (or not yet started) — reset the deadline.
                    s.conns[https_idx].header_polls = 0;
                }
            }
        }
    }
}

// ── HTTP Request Processing ─────────────────────────────────────────────────

unsafe fn process_http_request(https_idx: usize) {
    // Safety: https_server()'s static-mut contract (single-threaded poll
    // loop on the primary core).
    let s = unsafe { https_server() };
    let https_conn = &mut s.conns[https_idx];
    let tls_session = &mut https_conn.tls;

    // Accumulate request data.  What does not fit stays in the TLS session
    // (2026-12-22: it was dropped, and the stream lost its place).
    https_conn.request_len +=
        tls_session.read_app_data(&mut https_conn.request_buf[https_conn.request_len..]);
    https_conn.more_buffered = false;

    // Empty lines before a request line are ignored (RFC 9112 §2.2).
    let mut blank = 0;
    while https_conn.request_buf[blank..https_conn.request_len].starts_with(b"\r\n") {
        blank += 2;
    }
    if blank > 0 {
        https_conn.request_len =
            req_buf::release_front(&mut https_conn.request_buf, https_conn.request_len, blank);
    }

    // Check for complete request (look for \r\n\r\n)
    let req_bytes = &https_conn.request_buf[..https_conn.request_len];
    let Some(header_end) = find_subsequence(req_bytes, b"\r\n\r\n") else {
        // Incomplete request, wait for more data
        if https_conn.request_len >= MAX_REQUEST_SIZE {
            https_conn.closing = true;
            // Safety: forwards the poll-loop static-mut contract.
            unsafe { send_error_response(https_idx, HttpStatus::RequestTooLarge) };
        }
        return;
    };

    // Parse HTTP request
    let Some(request) = parse_http_request(req_bytes, header_end) else {
        https_conn.closing = true;
        // Safety: forwards the poll-loop static-mut contract.
        unsafe { send_error_response(https_idx, HttpStatus::BadRequest) };
        return;
    };

    // RFC 7230 §3.3.3 framing: enforce Content-Length against the buffer.
    //
    // The body region starts immediately after the `\r\n\r\n` separator.
    // We require the full declared body to be present before dispatching,
    // and we cap the declared length against MAX_REQUEST_SIZE so an
    // attacker can't claim a huge body that would never fit.
    let body_start = header_end + 4;
    let body_available = https_conn.request_len.saturating_sub(body_start);
    let max_body_capacity = MAX_REQUEST_SIZE.saturating_sub(body_start);
    let declared_len = find_content_length(&request);

    match declared_len {
        Some(n) if n > max_body_capacity => {
            // Declared length cannot fit even if we kept reading.
            https_conn.closing = true;
            // Safety: forwards the poll-loop static-mut contract.
            unsafe { send_error_response(https_idx, HttpStatus::RequestTooLarge) };
            return;
        }
        Some(n) if n > body_available => {
            // Not yet fully buffered.  If our buffer is already full, we
            // cannot fit the rest — reject.  Otherwise wait for more data.
            if https_conn.request_len >= MAX_REQUEST_SIZE {
                https_conn.closing = true;
                // Safety: forwards the poll-loop static-mut contract.
                unsafe { send_error_response(https_idx, HttpStatus::RequestTooLarge) };
            }
            return;
        }
        None if method_requires_body(request.method) => {
            // POST/PUT/PATCH without an explicit Content-Length is rejected
            // (Transfer-Encoding is already disallowed in parse_http_request).
            https_conn.closing = true;
            // Safety: forwards the poll-loop static-mut contract.
            unsafe { send_error_response(https_idx, HttpStatus::BadRequest) };
            return;
        }
        _ => {}
    }

    // Bytes of this request.  Anything after them is the start of the next
    // one and is kept (2026-12-22: a second request sent without waiting for
    // the first reply was dropped unanswered).
    let consumed = body_start + declared_len.unwrap_or(0);

    // Re-borrow `request` with the body trimmed to the declared length so
    // handlers see exactly the bytes the client framed.
    let mut request = if let Some(n) = declared_len {
        HttpRequest {
            method: request.method,
            path: request.path,
            headers: request.headers,
            body: &https_conn.request_buf[body_start..body_start + n],
            client_fp: None,
        }
    } else {
        HttpRequest {
            body: &[],
            ..request
        }
    };

    // Rate limiting
    // The window restarts each minute (2026-12-22: it never did, so a long
    // connection was refused for good after 300 requests).
    let now = crate::kernel::wallclock::monotonic_ms();
    if now.saturating_sub(https_conn.rate_tick) >= 60_000 {
        https_conn.rate_tick = now;
        https_conn.rate_window = 0;
    }
    https_conn.request_count += 1;
    https_conn.rate_window += 1;
    if https_conn.rate_window > MAX_REQUESTS_PER_MINUTE {
        // Safety: forwards the poll-loop static-mut contract.
        unsafe { send_error_response(https_idx, HttpStatus::TooManyRequests) };
        https_conn.consume_request(consumed);
        logging::log_network(
            0,
            "https",
            "rate-limit-exceeded",
            "request-throttle",
            logging::LogOutcome::Denied,
            "too-many-requests",
        );
        return;
    }

    // Find matching route
    let mut response: Option<HttpResponse> = None;
    // What the log names is the ROUTE, never the request target: a FHIR
    // search carries names, birth dates and record numbers in its query
    // (security review 2026-12-22).
    let mut logged_path: &'static [u8] = b"(no route)";
    for i in 0..s.route_count {
        if let Some(route) = &s.routes[i] {
            let path_hit = if route.prefix {
                prefix_matches(route.path, request.path)
            } else {
                route.path == request.path
            };
            if route.method == request.method && path_hit {
                logged_path = route.path;
                // Check mTLS/scope requirement.
                let needs_identity = route.require_mtls || route.required_scope != 0;
                if needs_identity && !tls_session.client_cert_verified {
                    // SOC2 CC6.2 / CC7.2: log every auth denial.
                    logging::log_auth(
                        metrics::uptime_ticks(),
                        "anon",
                        "access-denied",
                        core::str::from_utf8(route.path).unwrap_or("<path>"),
                        logging::LogOutcome::Denied,
                        "client-cert-required",
                    );
                    response = Some(
                        HttpResponse::new(HttpStatus::Unauthorized)
                            .with_body(b"Client certificate required".to_vec()),
                    );
                    break;
                }

                // Zero-trust route gate: for mTLS protected routes, require
                // a live session binding to the currently verified identity.
                if needs_identity {
                    let id_len = tls_session.client_identity_len;
                    if id_len == 0 || id_len > session::MAX_IDENTITY_BYTES {
                        logging::log_auth(
                            metrics::uptime_ticks(),
                            "mtls:no-identity",
                            "access-denied",
                            core::str::from_utf8(route.path).unwrap_or("<path>"),
                            logging::LogOutcome::Denied,
                            "session-identity-missing",
                        );
                        response = Some(
                            HttpResponse::new(HttpStatus::Unauthorized)
                                .with_body(b"Session identity missing".to_vec()),
                        );
                        break;
                    }
                    let peer_id = &tls_session.client_identity[..id_len];
                    if !https_conn.session.is_bound() || !https_conn.session.matches(peer_id) {
                        logging::log_auth(
                            metrics::uptime_ticks(),
                            "mtls:session-mismatch",
                            "access-denied",
                            core::str::from_utf8(route.path).unwrap_or("<path>"),
                            logging::LogOutcome::Denied,
                            "session-identity-mismatch",
                        );
                        response = Some(
                            HttpResponse::new(HttpStatus::Unauthorized)
                                .with_body(b"Session identity mismatch".to_vec()),
                        );
                        break;
                    }

                    if route.required_scope != 0
                        && !session::identity_has_required_scope(peer_id, route.required_scope)
                    {
                        logging::log_auth(
                            metrics::uptime_ticks(),
                            "mtls:insufficient-scope",
                            "access-denied",
                            core::str::from_utf8(route.path).unwrap_or("<path>"),
                            logging::LogOutcome::Denied,
                            "scope-bit-missing",
                        );
                        response = Some(
                            HttpResponse::new(HttpStatus::Forbidden)
                                .with_body(b"Insufficient scope".to_vec()),
                        );
                        break;
                    }

                    // Auth-level peer-binding gate.  When this connection has
                    // an `auth::session::SessionToken` (i.e. the peer's leaf
                    // cert was registered in `peer_pin::PEER_PIN_REGISTRY`),
                    // re-verify the binding on every privileged request.
                    // This catches the class of attacks where an attacker
                    // somehow obtains a session token (memory disclosure,
                    // log scrape) and tries to replay it from a different
                    // mTLS identity — `verify_peer` recomputes the cert
                    // hash and refuses if it doesn't match what was bound
                    // at handshake.
                    if let (Some(token), Some(binding)) =
                        (&https_conn.session_token, &https_conn.peer_binding)
                    {
                        if !crate::kernel::auth::session::verify_peer(token, binding) {
                            crate::kernel::audit::audit_log(
                                https_conn.auth_user_id.unwrap_or(0),
                                crate::kernel::audit::AuditAction::CapabilityDeny,
                                "https_peer_binding_mismatch",
                                crate::kernel::audit::AuditResult::Denied,
                                0,
                            );
                            logging::log_auth(
                                metrics::uptime_ticks(),
                                "mtls:peer-binding-mismatch",
                                "access-denied",
                                core::str::from_utf8(route.path).unwrap_or("<path>"),
                                logging::LogOutcome::Denied,
                                "session-cross-origin-replay",
                            );
                            response = Some(
                                HttpResponse::new(HttpStatus::Unauthorized)
                                    .with_body(b"Session binding invalid".to_vec()),
                            );
                            break;
                        }
                    }
                    // Every identity check above passed for this request.
                    request.client_fp = peer_id.try_into().ok();
                }

                response = Some((route.handler)(&request));
                break;
            }
        }
    }

    // Send response
    let resp = response.unwrap_or_else(|| {
        HttpResponse::new(HttpStatus::NotFound).with_body(b"Not Found".to_vec())
    });
    let status_code = resp.status as u16;

    // Safety: forwards the poll-loop static-mut contract.
    unsafe { send_http_response(https_idx, &resp) };

    logging::log_network(
        0,
        "https",
        "request-processed",
        core::str::from_utf8(logged_path).unwrap_or("<path>"),
        logging::LogOutcome::Success,
        core::str::from_utf8(request.method).unwrap_or("?"),
    );

    // SOC 2 CC6.2 audit trail: every dispatched request lands a tamper-evident
    // entry in the chained audit log.  We never put request body or path bytes
    // into `data_hash`; instead we anchor it on a constant fingerprint so PHI
    // cannot leak via the audit stream.
    let user_id = if tls_session.client_cert_verified
        && tls_session.client_identity_len > 0
        && tls_session.client_identity_len <= session::MAX_IDENTITY_BYTES
    {
        // Derive a stable u32 from the verified identity bytes (CRC32 is
        // non-cryptographic but we only need a stable lookup token here; the
        // real identity stays in the TLS session).
        crc32(&tls_session.client_identity[..tls_session.client_identity_len])
    } else {
        u32::MAX
    };
    let result = if (200..300).contains(&status_code) {
        AuditResult::Success
    } else {
        AuditResult::Failure
    };
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id,
        action: AuditAction::DataRead,
        resource: "https_request",
        result,
        data_hash: crc32(b"https_request"),
        prev_entry_hash: [0u8; 32],
    });

    // `request` borrows the buffer, so it is released only here.
    https_conn.consume_request(consumed);
}

unsafe fn send_http_response(https_idx: usize, response: &HttpResponse) {
    // Safety: https_server()'s static-mut contract (single-threaded poll
    // loop on the primary core).
    let s = unsafe { https_server() };
    let https_conn = &mut s.conns[https_idx];
    let tls_session = &mut https_conn.tls;

    let response_bytes = response.to_bytes();

    // Encrypt and queue for transmission
    if tls_session.state == tls::TlsState::Established {
        tls_session.send_app_data(&response_bytes);
    }
}

unsafe fn send_error_response(https_idx: usize, status: HttpStatus) {
    let body = status.reason_phrase().as_bytes().to_vec();
    let mut response = HttpResponse::new(status).with_body(body);
    // Safety: https_server()'s static-mut contract (single-threaded poll
    // loop on the primary core).
    if unsafe { https_server() }.conns[https_idx].closing {
        response = response.with_header("Connection", String::from("close"));
    }
    // Safety: forwards the poll-loop static-mut contract.
    unsafe { send_http_response(https_idx, &response) };
}

// ── HTTP Parser ─────────────────────────────────────────────────────────────

/// Strict HTTP/1.1 request parser.
///
/// Hardening against header smuggling and request-splitting:
///
/// * Lines must be separated by the exact 2-byte sequence `\r\n` (RFC 7230
///   §3.5).  A lone CR or lone LF is rejected.
/// * Method bytes must be uppercase ASCII letters only.
/// * Path bytes must be printable ASCII (0x21..=0x7E); `\0`, control bytes,
///   and whitespace are rejected.
/// * Header names and values must not contain `\0`, `\r`, or `\n`.
/// * `Transfer-Encoding` headers are rejected outright (RFC 7230 §3.3.3 —
///   we don't speak chunked).
/// * `Content-Length` must appear at most once and contain only ASCII
///   digits.
fn parse_http_request(data: &[u8], header_end: usize) -> Option<HttpRequest<'_>> {
    let header_section = &data[..header_end];
    let body_start = header_end + 4; // skip \r\n\r\n
    let body = if body_start < data.len() {
        &data[body_start..]
    } else {
        &[]
    };

    // Iterate header_section by exact \r\n boundaries.
    let mut line_iter = SplitCrlf::new(header_section);
    let request_line = line_iter.next()?;

    // Request-line: METHOD SP request-target SP HTTP-version
    let mut parts = request_line.split(|&b| b == b' ');
    let method = parts.next()?;
    let path = parts.next()?;
    let version = parts.next()?;
    if parts.next().is_some() {
        return None; // extra tokens on request line
    }

    // Method: 1..=16 uppercase ASCII letters.
    if method.is_empty() || method.len() > 16 {
        return None;
    }
    if !method.iter().all(|&b| b.is_ascii_uppercase()) {
        return None;
    }

    // Path: printable ASCII, no NUL/CR/LF/whitespace, length capped.
    if path.is_empty() || path.len() > 2048 {
        return None;
    }
    if !path.iter().all(|&b| (0x21..=0x7E).contains(&b)) {
        return None;
    }

    // HTTP-version sanity (HTTP/1.x only, no version smuggling).
    if !(version == b"HTTP/1.1" || version == b"HTTP/1.0") {
        return None;
    }

    // Parse headers and apply RFC 7230 §3.3.3 framing rules.
    let mut headers: Vec<(&[u8], &[u8])> = Vec::new();
    let mut content_length_seen: u32 = 0;
    for line in line_iter {
        if line.is_empty() {
            // Empty line inside the header section is invalid (the trailing
            // \r\n\r\n was already excluded by the slice boundary).
            return None;
        }
        let colon_pos = line.iter().position(|&b| b == b':')?;
        if colon_pos == 0 {
            return None; // missing field-name
        }
        let name = &line[..colon_pos];
        let raw_value = &line[colon_pos + 1..];

        // Field names: token = 1*tchar (subset enforced — disallow control
        // bytes, whitespace, NUL, CR, LF, and `:`).
        if !name
            .iter()
            .all(|&b| b > 0x20 && b < 0x7F && b != b':' && b != b'\r' && b != b'\n')
        {
            return None;
        }

        // Field values: no NUL/CR/LF after stripping leading OWS.
        if raw_value
            .iter()
            .any(|&b| b == 0 || b == b'\r' || b == b'\n')
        {
            return None;
        }
        let value = trim_ows(raw_value);

        // Reject Transfer-Encoding outright (no chunked support; we cap
        // bodies at MAX_REQUEST_SIZE — see process_http_request).
        if header_eq_ignore_ascii_case(name, b"transfer-encoding") {
            return None;
        }

        // Content-Length: appear at most once, ASCII digits only.
        if header_eq_ignore_ascii_case(name, b"content-length") {
            content_length_seen = content_length_seen.saturating_add(1);
            if content_length_seen > 1 {
                return None;
            }
            if value.is_empty() || !value.iter().all(|&b| b.is_ascii_digit()) {
                return None;
            }
        }

        headers.push((name, value));
    }

    Some(HttpRequest {
        method,
        path,
        headers,
        body,
        client_fp: None,
    })
}

/// Iterator that yields slices of `buf` separated by the exact two-byte
/// sequence `\r\n`.  A lone `\r` or lone `\n` is treated as a regular byte
/// (i.e. the line containing it will not split there); the caller already
/// rejects bytes inside header values, so any stray CR/LF inside the header
/// section will end up violating the per-header byte rules.
struct SplitCrlf<'a> {
    buf: &'a [u8],
    done: bool,
}

impl<'a> SplitCrlf<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, done: false }
    }
}

impl<'a> Iterator for SplitCrlf<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let mut i = 0;
        while i + 1 < self.buf.len() {
            if self.buf[i] == b'\r' && self.buf[i + 1] == b'\n' {
                let line = &self.buf[..i];
                self.buf = &self.buf[i + 2..];
                return Some(line);
            }
            i += 1;
        }
        // No more \r\n — return whatever remains as the final line.
        self.done = true;
        if self.buf.is_empty() {
            None
        } else {
            let last = self.buf;
            self.buf = &[];
            Some(last)
        }
    }
}

#[inline]
fn trim_ows(value: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = value.len();
    while start < end && (value[start] == b' ' || value[start] == b'\t') {
        start += 1;
    }
    while end > start && (value[end - 1] == b' ' || value[end - 1] == b'\t') {
        end -= 1;
    }
    &value[start..end]
}

#[inline]
fn header_eq_ignore_ascii_case(name: &[u8], expected_lower: &[u8]) -> bool {
    if name.len() != expected_lower.len() {
        return false;
    }
    for (a, b) in name.iter().zip(expected_lower.iter()) {
        if a.to_ascii_lowercase() != *b {
            return false;
        }
    }
    true
}

/// Parse a `Content-Length` header value already validated to be ASCII
/// digits.  Returns `None` if it's missing.
fn find_content_length(req: &HttpRequest<'_>) -> Option<usize> {
    for (name, value) in &req.headers {
        if header_eq_ignore_ascii_case(name, b"content-length") {
            let mut n: usize = 0;
            for &b in *value {
                let d = (b - b'0') as usize;
                n = n.checked_mul(10)?.checked_add(d)?;
            }
            return Some(n);
        }
    }
    None
}

#[inline]
fn method_requires_body(method: &[u8]) -> bool {
    method == b"POST" || method == b"PUT" || method == b"PATCH"
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

// ── Default Route Handlers ──────────────────────────────────────────────────

fn handle_health_check(_req: &HttpRequest) -> HttpResponse {
    HttpResponse::new(HttpStatus::Ok)
        .with_header("Content-Type", String::from("application/json"))
        .with_body(b"{\"status\":\"healthy\",\"service\":\"nexusai-https\"}".to_vec())
}

fn handle_root(_req: &HttpRequest) -> HttpResponse {
    use alloc::format;
    let html = format!(
        "<!DOCTYPE html>\n\
         <html>\n\
         <head><title>{name} HTTPS Server</title></head>\n\
         <body>\n\
         <h1>{display}</h1>\n\
         <p>Secure HTTPS/1.1 with TLS 1.3 (ChaCha20-Poly1305)</p>\n\
         <ul>\n\
         <li><a href=\"/health\">Health Check</a></li>\n\
         </ul>\n\
         </body>\n\
         </html>",
        name = super::branding::DEVICE_NAME,
        display = super::branding::DISPLAY_NAME,
    );

    HttpResponse::new(HttpStatus::Ok)
        .with_header("Content-Type", String::from("text/html; charset=utf-8"))
        .with_body(html.into_bytes())
}

// ── Status Query ────────────────────────────────────────────────────────────

pub struct HttpsStatus {
    pub running: bool,
    pub port: u16,
    pub active_count: usize,
}

pub fn status() -> HttpsStatus {
    unsafe {
        let s = https_server();
        HttpsStatus {
            running: s.running,
            port: s.port,
            active_count: s.conns.iter().filter(|c| c.active).count(),
        }
    }
}
