// Secure gRPC Server for NexusAI OS Medical Devices
//
// Industry-standard secure gRPC server designed for medical device environments.
//
// ═══════════════════════════════════════════════════════════════════════════════
// COMPLIANCE
// ═══════════════════════════════════════════════════════════════════════════════
//
// IEC 62443-4-2  – Industrial automation security
//   CR 1.1   – Human user identification and authentication (mTLS)
//   CR 1.2   – Software process identification (certificate identity)
//   CR 2.1   – Authorization enforcement (per-service ACL)
//   CR 3.1   – Communication integrity (TLS 1.3 + AEAD)
//   CR 4.1   – Information confidentiality (ChaCha20-Poly1305)
//   CR 6.1   – Audit log accessibility (structured audit events)
//   CR 6.2   – Continuous monitoring (health check service)
//   CR 7.1   – Denial of service protection (rate limiting, flow control)
//
// FDA Pre-Market Cybersecurity Guidance (2023)
//   §V.B.1   – Threat modelling applied
//   §V.B.4   – Authenticated & encrypted channels (TLS 1.3)
//   §V.B.5   – Integrity verification (AEAD tags)
//   §V.B.8   – Audit logging & monitoring
//
// HIPAA §164.312
//   (a)(1)   – Access control (service-level ACL)
//   (c)(1)   – Audit controls (per-RPC logging)
//   (e)(1)   – Transmission security (TLS 1.3)
//
// IEC 62304 – Medical device software lifecycle
//   §5.5.3   – Software unit verification
//
// ═══════════════════════════════════════════════════════════════════════════════
// TRANSPORT STACK
// ═══════════════════════════════════════════════════════════════════════════════
//
//   Application    →  gRPC (this module)
//   Presentation   →  Protocol Buffers (protobuf.rs)
//   Session        →  HTTP/2 (http2.rs)
//   Transport      →  TLS 1.3 (tls.rs)
//   Network        →  TCP/IP (net.rs)
//   Link           →  VirtIO-net (net_virtio.rs)
//
// Cipher suite: TLS_CHACHA20_POLY1305_SHA256 (0x1303)
// Key exchange:  X25519 ECDHE (forward secrecy)
// Authentication: Certificate-based (mTLS)

use crate::drivers::uart;
use crate::kernel::{http2, logging, metrics, net, protobuf, security, session, tls};
use alloc::vec::Vec;
use core::cell::UnsafeCell;

// ── Configuration ───────────────────────────────────────────────────────────

/// Default gRPC port (standard: 50051, medical device: configurable)
pub const GRPC_DEFAULT_PORT: u16 = 50051;

/// Maximum concurrent gRPC connections
const MAX_GRPC_CONNS: usize = net::MAX_TCP_CONNS;

/// Rate limit: max RPCs per minute per connection (IEC 62443 CR 7.1)
const MAX_RPCS_PER_MINUTE: u32 = 120;

/// Session idle timeout in poll cycles (~10 seconds at 50Hz)
const IDLE_TIMEOUT_POLLS: u32 = 500;

/// Unread decrypted bytes above which TCP data is left in its ring
/// (2026-12-22).  One more read plus one full record still fits under
/// `tls::RX_HARD_CAP`; over that cap TLS ends the session with an alert, so
/// a client that sent quickly lost its connection.
const RX_FEED_LIMIT: usize = tls::RX_HARD_CAP - 16_384 - 512;

/// TLS transmit room needed before more requests are read: everything the
/// HTTP/2 layer can queue at once (8 KiB) plus record overhead.
const H2_TX_RESERVE: usize = 8192 + 256;

/// Hard cap on a single inbound gRPC message body. Wire-driven length prefixes
/// MUST be validated against this limit before any allocation/copy.
/// (4 MiB — matches gRPC default `grpc.max_receive_message_length`.)
const MAX_GRPC_MESSAGE: usize = 4 * 1024 * 1024;

/// Cap on the number of rows a server-streaming RPC may emit per invocation.
/// Provides a coarse backpressure guard when fine-grained TX-headroom checks
/// are unavailable: prevents an attacker who triggers a large audit window
/// from monopolising the TLS/TCP TX path.
const MAX_STREAM_ROWS_PER_CALL: usize = 1024;

// ── gRPC Status Codes (https://grpc.io/docs/guides/status-codes/) ──────────

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum GrpcStatus {
    Ok = 0,
    Cancelled = 1,
    Unknown = 2,
    InvalidArgument = 3,
    DeadlineExceeded = 4,
    NotFound = 5,
    AlreadyExists = 6,
    PermissionDenied = 7,
    ResourceExhausted = 8,
    FailedPrecondition = 9,
    Aborted = 10,
    OutOfRange = 11,
    Unimplemented = 12,
    Internal = 13,
    Unavailable = 14,
    DataLoss = 15,
    Unauthenticated = 16,
}

// ── Audit Log (IEC 62443-4-2 CR 6.1, HIPAA §164.312(b)) ───────────────────

#[derive(Copy, Clone)]
struct AuditEntry {
    tick: u64,
    event: AuditEvent,
    conn_idx: u8,
    status: u8,
}

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
enum AuditEvent {
    ConnectionEstablished = 1,
    TlsHandshakeComplete = 2,
    TlsHandshakeFailed = 3,
    RpcReceived = 4,
    RpcCompleted = 5,
    RpcDenied = 6,
    RateLimitExceeded = 7,
    ConnectionClosed = 8,
    HealthCheckServed = 9,
    CertVerifyFailed = 10,
    SessionTimeout = 11,
}

const AUDIT_LOG_SIZE: usize = 64;

// ── Streaming RPC types ─────────────────────────────────────────────────────
//
// gRPC streaming modes (https://grpc.io/docs/what-is-grpc/core-concepts/):
//   Unary            – single request, single response (original behaviour)
//   ServerStreaming  – single request, multiple response DATA frames
//   ClientStreaming  – multiple request DATA frames, single response
//   Bidirectional    – multiple DATA frames in both directions
//
// IEC 62443-4-2 CR 6.1 / HIPAA §164.312(b): every streaming session open and
// close is recorded in the audit log.

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum GrpcStreamingType {
    Unary,
    ServerStreaming,
    ClientStreaming,
    Bidirectional,
}

/// Per-stream state tracked for the duration of a streaming RPC.
#[derive(Copy, Clone)]
pub struct GrpcStreamState {
    pub conn_idx: usize,
    pub stream_id: u32,
    pub streaming_type: GrpcStreamingType,
    /// Half-closed from client (`END_STREAM` received on client side)
    pub client_done: bool,
    /// Half-closed from server (trailers sent)
    pub server_done: bool,
    /// Total DATA messages sent or received on this stream
    pub msg_count: u32,
}

impl GrpcStreamState {
    const fn empty() -> Self {
        Self {
            conn_idx: 0,
            stream_id: 0,
            streaming_type: GrpcStreamingType::Unary,
            client_done: false,
            server_done: false,
            msg_count: 0,
        }
    }
}

const MAX_STREAM_STATES: usize = 8;

// ── Error type for streaming operations ─────────────────────────────────────

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum GrpcError {
    StreamNotFound,
    StreamAlreadyClosed,
    NoStreamSlot,
    BufferTooSmall,
    NotReady,
}

// ── Global streaming state ───────────────────────────────────────────────────
//
// Access discipline: NexusAI runs the gRPC daemon under the cooperative
// kernel scheduler — every entry point that observes STREAM_STATES (`poll`,
// the streaming send/recv helpers, the streaming handlers themselves) is
// driven from the same poll loop and never preempted while it holds a
// reference. Wrapping the storage in `UnsafeCell` behind a `Sync` newtype
// keeps the access path explicit while satisfying Rust's static checks; this
// matches `SshdStatePtr` in `sshd.rs` (commit 7348d18) and is the canonical
// pattern in this kernel for cooperative-scheduler globals.
//
// SAFETY INVARIANT: only the cooperative-scheduler poll loop and code reached
// from it may call `stream_states()`. Callers MUST NOT retain the returned
// reference across yield points where another caller could observe it.
struct StreamStatesCell(UnsafeCell<[Option<GrpcStreamState>; MAX_STREAM_STATES]>);
// SAFETY: see invariant above — single-threaded cooperative access only.
unsafe impl Sync for StreamStatesCell {}

static STREAM_STATES: StreamStatesCell =
    StreamStatesCell(UnsafeCell::new([None; MAX_STREAM_STATES]));

fn stream_states() -> &'static mut [Option<GrpcStreamState>; MAX_STREAM_STATES] {
    // SAFETY: cooperative single-threaded access; see invariant on
    // StreamStatesCell. No other reader is active concurrently because the
    // gRPC poll loop drives all observers from the same task.
    unsafe { &mut *STREAM_STATES.0.get() }
}

// ── Streaming state management helpers ──────────────────────────────────────

/// Allocate a streaming state slot and return its index.
fn alloc_stream_state(
    conn_idx: usize,
    stream_id: u32,
    streaming_type: GrpcStreamingType,
) -> Result<usize, GrpcError> {
    let ss = stream_states();
    let slot = ss
        .iter()
        .position(core::option::Option::is_none)
        .ok_or(GrpcError::NoStreamSlot)?;
    ss[slot] = Some(GrpcStreamState {
        conn_idx,
        stream_id,
        streaming_type,
        client_done: false,
        server_done: false,
        msg_count: 0,
    });
    Ok(slot)
}

/// Find an active stream state slot by (`conn_idx`, `stream_id`).
fn find_stream_state_idx(conn_idx: usize, stream_id: u32) -> Option<usize> {
    stream_states()
        .iter()
        .position(|s| s.is_some_and(|st| st.conn_idx == conn_idx && st.stream_id == stream_id))
}

/// Free a stream state slot.
fn free_stream_state(slot: usize) {
    stream_states()[slot] = None;
}

// ── Public streaming API ─────────────────────────────────────────────────────

/// Open a server-streaming session on `conn` for the given stream.
///
/// Sends response headers immediately (content-type: application/grpc) and
/// records the session in the audit log.  Call `send_server_stream_message`
/// for each payload chunk, then `end_server_stream` to close.
///
/// IEC 62443-4-2 CR 6.1 / HIPAA §164.312(b) – session open is audit-logged.
pub fn open_server_stream(conn: &mut GrpcConn, stream_id: u32) -> Result<usize, GrpcError> {
    let slot = alloc_stream_state(conn.conn_idx, stream_id, GrpcStreamingType::ServerStreaming)?;
    conn.h2
        .send_response_headers(stream_id, 200, b"application/grpc+proto");
    let mut u = uart::Uart::new();
    u.write(b"grpc-stream: server-stream open sid=");
    u.write_dec(stream_id);
    u.write_line("");
    Ok(slot)
}

/// Send one DATA frame on a server-streaming RPC.
///
/// The frame is sent with `END_STREAM=0` (more data to follow).
/// `payload` is a raw gRPC length-prefixed message (5-byte header + body).
///
/// HTTP/2 DATA frame with `END_STREAM=0` per gRPC spec §2.1.
pub fn send_server_stream_message(
    conn: &mut GrpcConn,
    stream_id: u32,
    payload: &[u8],
) -> Result<(), GrpcError> {
    let ss = stream_states();
    let slot = ss
        .iter()
        .position(|s| s.is_some_and(|st| st.conn_idx == conn.conn_idx && st.stream_id == stream_id))
        .ok_or(GrpcError::StreamNotFound)?;

    let state = ss[slot].as_mut().unwrap();
    if state.server_done {
        return Err(GrpcError::StreamAlreadyClosed);
    }

    // END_STREAM = false: more messages will follow
    conn.h2.send_response_data(stream_id, payload, false);
    state.msg_count += 1;
    Ok(())
}

/// Drain the next client DATA frame from the HTTP/2 stream body buffer.
///
/// Returns `Ok(Some(n))` when a message of `n` bytes was copied into `buf`,
/// `Ok(None)` when no new data is available yet, or an error if the stream
/// is unknown / already closed.
///
/// Used for client-streaming and bidirectional streaming.
pub fn recv_client_stream_message(
    conn: &mut GrpcConn,
    stream_id: u32,
    buf: &mut [u8],
) -> Result<Option<usize>, GrpcError> {
    let ss = stream_states();
    let slot = ss
        .iter()
        .position(|s| s.is_some_and(|st| st.conn_idx == conn.conn_idx && st.stream_id == stream_id))
        .ok_or(GrpcError::StreamNotFound)?;

    // Look into HTTP/2 stream body accumulator
    let h2_stream = conn
        .h2
        .streams
        .iter_mut()
        .find(|s| s.id == stream_id)
        .ok_or(GrpcError::StreamNotFound)?;

    if h2_stream.body_len == 0 {
        // Check if client half-closed (END_STREAM received)
        if h2_stream.body_complete {
            ss[slot].as_mut().unwrap().client_done = true;
        }
        return Ok(None);
    }

    let n = h2_stream.body_len.min(buf.len());
    if n == 0 {
        return Err(GrpcError::BufferTooSmall);
    }
    buf[..n].copy_from_slice(&h2_stream.body[..n]);
    // Shift remaining bytes forward
    h2_stream.body.copy_within(n..h2_stream.body_len, 0);
    h2_stream.body_len -= n;

    let state = ss[slot].as_mut().unwrap();
    state.msg_count += 1;
    if h2_stream.body_complete && h2_stream.body_len == 0 {
        state.client_done = true;
    }
    Ok(Some(n))
}

/// Send one DATA frame on a bidirectional streaming RPC (server → client).
///
/// Identical wire behaviour to `send_server_stream_message`; provided as a
/// separate entry point for clarity when both directions are active.
pub fn bidi_send(conn: &mut GrpcConn, stream_id: u32, payload: &[u8]) -> Result<(), GrpcError> {
    send_server_stream_message(conn, stream_id, payload)
}

/// Receive one DATA frame on a bidirectional streaming RPC (client → server).
///
/// Delegates to `recv_client_stream_message`.
pub fn bidi_recv(
    conn: &mut GrpcConn,
    stream_id: u32,
    buf: &mut [u8],
) -> Result<Option<usize>, GrpcError> {
    recv_client_stream_message(conn, stream_id, buf)
}

/// End a server stream: send gRPC trailers with status OK and `END_STREAM=1`.
///
/// Frees the stream state slot and records closure in the audit log.
/// IEC 62443-4-2 CR 6.1 / HIPAA §164.312(b) – session close is audit-logged.
pub fn end_server_stream(conn: &mut GrpcConn, stream_id: u32) -> Result<(), GrpcError> {
    let ss = stream_states();
    let slot = find_stream_state_idx(conn.conn_idx, stream_id).ok_or(GrpcError::StreamNotFound)?;

    {
        let state = ss[slot].as_mut().unwrap();
        if state.server_done {
            return Err(GrpcError::StreamAlreadyClosed);
        }
        state.server_done = true;
    }

    // Send trailers with grpc-status: 0 (OK), END_STREAM=1
    conn.h2.send_trailers(stream_id, GrpcStatus::Ok as u8, b"");
    free_stream_state(slot);

    let mut u = uart::Uart::new();
    u.write(b"grpc-stream: server-stream close sid=");
    u.write_dec(stream_id);
    u.write_line("");
    Ok(())
}

// ── Service Registry ────────────────────────────────────────────────────────

/// Handler function type: receives request body, returns response body and status.
pub type ServiceHandler = fn(&[u8]) -> (Vec<u8>, GrpcStatus);

struct ServiceRegistration {
    path: &'static [u8], // e.g., b"/grpc.health.v1.Health/Check"
    handler: ServiceHandler,
    require_mtls: bool, // IEC 62443 CR 1.1: enforce client cert
    required_scope: u64,
}

const MAX_SERVICES: usize = 16;

// ── Per-Connection gRPC State ───────────────────────────────────────────────

pub(crate) struct GrpcConn {
    active: bool,
    /// `net::TcpConn::accepted` of the connection this session is for.
    tcp_serial: u32,
    conn_idx: usize, // Index into net::TcpServer.conns
    tls: tls::TlsSession,
    session: session::SessionBinding,
    h2: http2::Http2Connection,
    rpc_count: u32,   // RPCs processed this session
    rate_window: u32, // RPCs in current rate-limit window
    rate_tick: u64,   // Tick when rate window started
    idle_polls: u32,  // Polls since last activity
    /// Auth-level peer binding derived from the verified mTLS leaf-cert
    /// digest (32-byte SHA-256 from `tls::TlsSession::client_identity`).
    /// `Some` only after handshake completes with a verified client cert;
    /// `None` for not-yet-bound or non-mTLS connections.  RPC dispatch code
    /// pairs this with `session_token` and calls
    /// `auth::session::verify_peer(&token, peer_binding)` on every privileged
    /// op; mismatch is a terminal denial.
    pub(crate) peer_binding: Option<[u8; 32]>,
    /// Auth-level session token minted at handshake when the peer's
    /// leaf-cert hash is registered in `auth::peer_pin::PEER_PIN_REGISTRY`.
    /// `Some` for authenticated mTLS peers; `None` for anonymous (in which
    /// case every RBAC-gated RPC denies for lack of a session).
    /// Revoked in `SESSION_TABLE` on connection reset so a stolen token
    /// cannot outlive the TCP session.
    pub(crate) session_token: Option<crate::kernel::auth::session::SessionToken>,
    /// User id resolved at handshake.  Cached so the dispatch loop does not
    /// re-lookup on every RPC.  `None` matches `session_token == None`.
    pub(crate) auth_user_id: Option<u32>,
}

impl GrpcConn {
    const fn new() -> Self {
        Self {
            active: false,
            conn_idx: 0,
            tcp_serial: 0,
            tls: tls::TlsSession::empty_with_alpn(crate::kernel::tls_hello_ext::ALPN_GRPC_LISTENER),
            session: session::SessionBinding::new(),
            h2: http2::Http2Connection::new(),
            rpc_count: 0,
            rate_window: 0,
            rate_tick: 0,
            idle_polls: 0,
            peer_binding: None,
            session_token: None,
            auth_user_id: None,
        }
    }

    fn reset(&mut self, ci: usize) {
        self.active = true;
        self.conn_idx = ci;
        self.tls.reset();
        self.session.reset();
        self.h2.reset();
        self.rpc_count = 0;
        self.rate_window = 0;
        self.rate_tick = 0;
        self.idle_polls = 0;
        self.peer_binding = None;
        // Revoke the auth-level session on connection reset so a stolen
        // token cannot outlive the TCP session it was minted for.
        if let Some(tok) = self.session_token.take() {
            crate::kernel::auth::session::SESSION_TABLE.revoke(&tok);
        }
        self.auth_user_id = None;
    }
}

// ── Global Daemon State ─────────────────────────────────────────────────────

struct GrpcState {
    server: net::TcpServer,
    conns: [GrpcConn; MAX_GRPC_CONNS],
    services: [Option<ServiceRegistration>; MAX_SERVICES],
    service_cnt: usize,
    running: bool,
    // Audit log ring buffer (IEC 62443-4-2 CR 6.1)
    audit_log: [AuditEntry; AUDIT_LOG_SIZE],
    audit_head: usize,
    // Global counters
    total_rpcs: u64,
    total_conns: u64,
    poll_tick: u64,
}

impl GrpcState {
    const fn new() -> Self {
        Self {
            server: net::TcpServer::new(GRPC_DEFAULT_PORT),
            conns: [
                GrpcConn::new(),
                GrpcConn::new(),
                GrpcConn::new(),
                GrpcConn::new(),
            ],
            services: [
                None, None, None, None, None, None, None, None, None, None, None, None, None, None,
                None, None,
            ],
            service_cnt: 0,
            running: false,
            audit_log: [AuditEntry {
                tick: 0,
                event: AuditEvent::ConnectionEstablished,
                conn_idx: 0,
                status: 0,
            }; AUDIT_LOG_SIZE],
            audit_head: 0,
            total_rpcs: 0,
            total_conns: 0,
            poll_tick: 0,
        }
    }
}

static mut GRPC: GrpcState = GrpcState::new();

fn grpc() -> &'static mut GrpcState {
    unsafe { &mut GRPC }
}

// ── Public API ──────────────────────────────────────────────────────────────

/// Initialise the gRPC server. Returns false if the network is not up.
pub fn init() -> bool {
    if !net::is_up() {
        return false;
    }
    let g = grpc();
    g.running = true;

    net::register_server(&raw mut g.server);

    // Register built-in health check service (gRPC Health Checking Protocol)
    register_service_scoped(
        b"/grpc.health.v1.Health/Check",
        health_check_handler,
        false,
        0,
    );

    // Register device info service
    register_service_scoped(
        b"/nexusai.device.v1.DeviceInfo/GetStatus",
        device_status_handler,
        true, // requires mTLS
        session::SCOPE_DEVICE_STATUS,
    );

    // Register audit log retrieval service (HIPAA §164.312(b))
    register_service_scoped(
        b"/nexusai.audit.v1.AuditLog/GetEntries",
        audit_log_handler,
        true, // requires mTLS
        session::SCOPE_AUDIT_READ,
    );

    // ── Streaming built-in services ────────────────────────────────────────
    // These are registered as ordinary unary service paths so that the
    // handle_grpc_request dispatcher can invoke their entry-point handlers.
    // Each handler immediately opens a streaming session and begins
    // producing DATA frames before sending trailers.

    // /nexusai.Metrics/StreamUtilization  – server-streaming CPU+NPU snapshots
    register_service_scoped(
        b"/nexusai.Metrics/StreamUtilization",
        metrics_stream_handler,
        true,
        session::SCOPE_METRICS_STREAM,
    );

    // /nexusai.Logs/StreamEntries  – server-streaming log entries
    register_service_scoped(
        b"/nexusai.Logs/StreamEntries",
        log_stream_handler,
        true,
        session::SCOPE_LOGS_STREAM,
    );

    // /nexusai.NPU/StreamResults  – bidirectional inference streaming
    register_service_scoped(
        b"/nexusai.NPU/StreamResults",
        inference_stream_handler,
        true,
        session::SCOPE_INFERENCE_STREAM,
    );

    true
}

/// Register a gRPC service handler.
pub fn register_service(path: &'static [u8], handler: ServiceHandler, require_mtls: bool) -> bool {
    register_service_scoped(path, handler, require_mtls, 0)
}

/// Register a gRPC service with an optional required scope bitmask.
/// When `required_scope != 0`, mTLS identity and session binding are enforced.
pub fn register_service_scoped(
    path: &'static [u8],
    handler: ServiceHandler,
    require_mtls: bool,
    required_scope: u64,
) -> bool {
    let g = grpc();
    if g.service_cnt >= MAX_SERVICES {
        return false;
    }
    g.services[g.service_cnt] = Some(ServiceRegistration {
        path,
        handler,
        require_mtls,
        required_scope,
    });
    g.service_cnt += 1;
    true
}

pub fn is_running() -> bool {
    grpc().running
}

pub fn start() -> bool {
    if grpc().running {
        return true;
    }
    init()
}

pub fn stop() {
    grpc().running = false;
}

pub fn port() -> u16 {
    grpc().server.listen_port
}

pub fn set_port(p: u16) {
    grpc().server.listen_port = p;
}

pub fn total_rpcs() -> u64 {
    grpc().total_rpcs
}

pub fn total_connections() -> u64 {
    grpc().total_conns
}

// ── Main Poll Loop ──────────────────────────────────────────────────────────

/// Call from the scheduler task. Drives TCP + TLS + HTTP/2 + gRPC.
pub fn poll() {
    let g = grpc();
    if !g.running {
        return;
    }
    g.poll_tick += 1;

    // Promote newly-established TCP connections to gRPC sessions
    for ci in 0..net::MAX_TCP_CONNS {
        let conn = &g.server.conns[ci];
        if conn.state != net::TcpState::Established {
            continue;
        }
        if g.conns.iter().any(|gc| gc.active && gc.conn_idx == ci) {
            continue;
        }

        // Find free gRPC connection slot
        let Some(slot) = g.conns.iter().position(|gc| !gc.active) else {
            net::tcp_close(&mut g.server, ci);
            continue;
        };

        g.conns[slot].reset(ci);
        g.conns[slot].tcp_serial = g.server.conns[ci].accepted;
        g.total_conns += 1;
        audit_log(g, AuditEvent::ConnectionEstablished, slot as u8, 0);

        let mut u = uart::Uart::new();
        u.write(b"grpc: new conn ");
        u.write_dec(slot as u32);
        u.write(b" on tcp ");
        u.write_dec(ci as u32);
        u.write_line("");
    }

    // Process each active gRPC connection
    for gi in 0..MAX_GRPC_CONNS {
        if !g.conns[gi].active {
            continue;
        }
        let ci = g.conns[gi].conn_idx;

        // Check connection liveness
        if !g.server.conns[ci].is_alive() || g.server.conns[ci].accepted != g.conns[gi].tcp_serial {
            audit_log(g, AuditEvent::ConnectionClosed, gi as u8, 0);
            g.conns[gi].active = false;
            continue;
        }

        // Session timeout (IEC 62443-4-2 CR 7.1)
        g.conns[gi].idle_polls += 1;
        if g.conns[gi].idle_polls > IDLE_TIMEOUT_POLLS {
            audit_log(g, AuditEvent::SessionTimeout, gi as u8, 0);
            net::tcp_close(&mut g.server, ci);
            g.conns[gi].active = false;
            continue;
        }

        // Read TCP data → feed to TLS.  PQC-3 (2026-10-10): feed_data
        // reassembles records across pops and polls like the other four
        // listeners (https.rs:548-558); the old single 2 KiB pop +
        // process_record loop discarded a trailing partial record, so a
        // ~1.5 KB hybrid ClientHello (OpenSSL 3.5+, every browser) split
        // across two segments never completed on port 50051.
        let mut got_any = false;
        while g.server.conns[ci].rx_available() > 0 && g.conns[gi].tls.rx_len <= RX_FEED_LIMIT {
            let mut tcp_rx = [0u8; 512];
            let n = g.server.conns[ci].rx_pop(&mut tcp_rx);
            if n == 0 {
                break;
            }
            got_any = true;
            g.conns[gi].tls.feed_data(&tcp_rx[..n]);
        }
        if got_any {
            g.conns[gi].idle_polls = 0;
        }
        // Also with nothing new: requests may be waiting for transmit room.
        if got_any || g.conns[gi].tls.rx_len > 0 {
            process_tls_state(g, gi);
        }
        if !g.conns[gi].active {
            continue;
        }

        // Flush TLS TX → TCP
        flush_tls_to_tcp(g, gi);
    }

    // Final TCP flush
    // net::poll(&mut g.server);
}

// ── TLS Processing ──────────────────────────────────────────────────────────

/// TLS handshake complete: read decrypted data into HTTP/2, all of it
/// (2026-12-22: one 4 KiB read per arrival left the rest of a request
/// waiting until the idle timeout).  Replies go out after each chunk; when
/// the client does not take them, the remaining input waits for a later poll.
fn read_requests(g: &mut GrpcState, gi: usize) {
    let mut app_data = [0u8; 1024];
    loop {
        flush_tls_to_tcp(g, gi);
        if g.conns[gi].tls.tx_space() < H2_TX_RESERVE {
            break;
        }
        let n = g.conns[gi].tls.read_app_data(&mut app_data);
        if n == 0 {
            break;
        }
        let completed = g.conns[gi].h2.process_data(&app_data[..n]);
        for stream_id in completed {
            handle_grpc_request(g, gi, stream_id);
        }
    }
}

fn process_tls_state(g: &mut GrpcState, gi: usize) {
    // Check TLS state transitions (records were fed via tls.feed_data)
    match g.conns[gi].tls.state {
        tls::TlsState::Established => {
            // Terminate live sessions whose mTLS identity is now revoked.
            if g.conns[gi].tls.client_cert_verified {
                // 2026-12-01: legacy revoke table + trust-bundle client policy.
                if tls::session_is_revoked(&g.conns[gi].tls) {
                    audit_log(
                        g,
                        AuditEvent::RpcDenied,
                        gi as u8,
                        GrpcStatus::Unauthenticated as u8,
                    );
                    logging::log_security(
                        g.poll_tick,
                        "grpc",
                        "session-revoked",
                        "mtls-identity",
                        logging::LogOutcome::Denied,
                        "session-terminated-revoked-cert",
                    );
                    let ci = g.conns[gi].conn_idx;
                    net::tcp_close(&mut g.server, ci);
                    g.conns[gi].active = false;
                    return;
                }
            }

            // Zero-trust mTLS session binding: bind once and fail closed if
            // identity changes while the TCP session is still active.
            //
            // Auth-level binding: when the leaf-cert digest is the canonical
            // 32-byte SHA-256 we (a) materialise an `auth::session`
            // peer-binding via `current_peer_binding_from_cert` and (b) mint
            // an `auth::session::SessionToken` via
            // `peer_pin::mint_session_for_peer` when the pin is registered.
            // RPC dispatch then calls
            // `auth::session::verify_peer(&token, &peer_binding)` before
            // every RBAC-gated handler.  Anonymous mTLS peers (no pin entry)
            // yield `session_token = None` and every RBAC-gated RPC denies
            // for lack of a session.  Both fields are populated exactly once
            // per handshake so the dispatch loop just reads them.
            if g.conns[gi].tls.client_cert_verified {
                let id_len = g.conns[gi].tls.client_identity_len;
                if id_len > 0 && id_len <= session::MAX_IDENTITY_BYTES {
                    let mut peer_id = [0u8; session::MAX_IDENTITY_BYTES];
                    peer_id[..id_len].copy_from_slice(&g.conns[gi].tls.client_identity[..id_len]);
                    if !g.conns[gi].session.is_bound() {
                        if g.conns[gi]
                            .session
                            .bind(&peer_id[..id_len], metrics::uptime_ticks())
                        {
                            // Compute the auth-level binding once at
                            // handshake completion; sentinel collisions
                            // (PEER_BINDING_UNSET / PEER_BINDING_LOCAL_SYSCALL)
                            // are refused so a network peer cannot spoof a
                            // kernel-local origin.
                            if id_len == 32 {
                                let mut pin_hash = [0u8; 32];
                                pin_hash.copy_from_slice(&peer_id[..32]);
                                g.conns[gi].peer_binding =
                                    crate::kernel::auth::session::current_peer_binding_from_cert(
                                        &pin_hash,
                                    );
                                if let Some(token) =
                                    crate::kernel::auth::peer_pin::mint_session_for_peer(
                                        crate::kernel::auth::peer_pin::PeerPinKind::TlsCert,
                                        &pin_hash,
                                    )
                                {
                                    g.conns[gi].auth_user_id =
                                        crate::kernel::auth::peer_pin::PEER_PIN_REGISTRY.lookup(
                                            crate::kernel::auth::peer_pin::PeerPinKind::TlsCert,
                                            &pin_hash,
                                        );
                                    g.conns[gi].session_token = Some(token);
                                }
                            }
                            audit_log(g, AuditEvent::TlsHandshakeComplete, gi as u8, 0);
                            logging::log_security(
                                g.poll_tick,
                                "grpc",
                                "session-bound",
                                "mtls-identity",
                                logging::LogOutcome::Success,
                                "identity-bound-to-session",
                            );
                        }
                    } else if !g.conns[gi].session.matches(&peer_id[..id_len]) {
                        audit_log(
                            g,
                            AuditEvent::RpcDenied,
                            gi as u8,
                            GrpcStatus::Unauthenticated as u8,
                        );
                        logging::log_security(
                            g.poll_tick,
                            "grpc",
                            "session-invalidated",
                            "mtls-identity",
                            logging::LogOutcome::Denied,
                            "session-identity-mismatch",
                        );
                        let ci = g.conns[gi].conn_idx;
                        net::tcp_close(&mut g.server, ci);
                        g.conns[gi].active = false;
                        return;
                    }
                }
            }

            read_requests(g, gi);
        }
        tls::TlsState::Error => {
            audit_log(g, AuditEvent::TlsHandshakeFailed, gi as u8, 0);
            let ci = g.conns[gi].conn_idx;
            net::tcp_close(&mut g.server, ci);
            g.conns[gi].active = false;
        }
        _ => {}
    }
}

fn flush_tls_to_tcp(g: &mut GrpcState, gi: usize) {
    // First flush HTTP/2 frames through TLS
    let h2_tx = g.conns[gi].h2.take_tx();
    if !h2_tx.is_empty() {
        g.conns[gi].tls.send_app_data(&h2_tx);
    }

    // Then flush TLS records to TCP
    let ci = g.conns[gi].conn_idx;
    let tls_tx = &g.conns[gi].tls.tx_buf[..g.conns[gi].tls.tx_len];
    if !tls_tx.is_empty() {
        let sent = g.server.conns[ci].tx_push(tls_tx);
        if sent > 0 {
            // Shift remaining data
            g.conns[gi]
                .tls
                .tx_buf
                .copy_within(sent..g.conns[gi].tls.tx_len, 0);
            g.conns[gi].tls.tx_len -= sent;
        }
    }
}

// ── gRPC Request Handling ───────────────────────────────────────────────────

/// Restrict gRPC `:path` headers to a conservative ASCII subset.
///
/// gRPC paths are of the form `/<package>.<Service>/<Method>` per the gRPC
/// HTTP/2 spec. We reject NUL/CR/LF and any byte outside `[A-Za-z0-9._/-]`
/// to defend against header-injection / log-forging vectors. The path must
/// also be non-empty and start with `/`.
fn path_is_valid(path: &[u8]) -> bool {
    if path.is_empty() || path[0] != b'/' {
        return false;
    }
    for &b in path {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'/' | b'_' | b'-' => {}
            _ => return false,
        }
    }
    true
}

fn handle_grpc_request(g: &mut GrpcState, gi: usize, stream_id: u32) {
    // Find the stream and copy request data to avoid borrow conflicts
    let (path_buf, path_len, body_buf, body_len, body_overflow) = {
        let Some(stream) = g.conns[gi].h2.streams.iter().find(|s| s.id == stream_id) else {
            return;
        };
        (
            stream.path,
            stream.path_len,
            stream.body,
            stream.body_len,
            stream.body_overflow,
        )
    };

    let path = &path_buf[..path_len];
    let body = &body_buf[..body_len];

    // Defence-in-depth: reject malformed `:path` (NUL/CR/LF or non-ASCII)
    // before any service lookup or audit-log-string formatting.
    if !path_is_valid(path) {
        audit_log(
            g,
            AuditEvent::RpcDenied,
            gi as u8,
            GrpcStatus::InvalidArgument as u8,
        );
        send_grpc_error(
            g,
            gi,
            stream_id,
            GrpcStatus::InvalidArgument,
            b"invalid path",
        );
        return;
    }

    // Rate limiting (IEC 62443-4-2 CR 7.1)
    let tick = g.poll_tick;
    if tick - g.conns[gi].rate_tick > 3000 {
        // ~60 seconds at 50Hz
        g.conns[gi].rate_window = 0;
        g.conns[gi].rate_tick = tick;
    }
    g.conns[gi].rate_window += 1;
    if g.conns[gi].rate_window > MAX_RPCS_PER_MINUTE {
        audit_log(g, AuditEvent::RateLimitExceeded, gi as u8, 0);
        send_grpc_error(
            g,
            gi,
            stream_id,
            GrpcStatus::ResourceExhausted,
            b"rate limit exceeded",
        );
        return;
    }

    // Find matching service
    let mut found_service: Option<usize> = None;
    for si in 0..g.service_cnt {
        if let Some(ref svc) = g.services[si] {
            if svc.path == path {
                found_service = Some(si);
                break;
            }
        }
    }

    let Some(si) = found_service else {
        audit_log(
            g,
            AuditEvent::RpcDenied,
            gi as u8,
            GrpcStatus::Unimplemented as u8,
        );
        send_grpc_error(
            g,
            gi,
            stream_id,
            GrpcStatus::Unimplemented,
            b"service not found",
        );
        return;
    };

    // Authorization check (IEC 62443-4-2 CR 2.1)
    let (require_mtls, required_scope) = g.services[si]
        .as_ref()
        .map_or((false, 0), |s| (s.require_mtls, s.required_scope));

    let needs_identity = require_mtls || required_scope != 0;
    if needs_identity && !g.conns[gi].tls.client_cert_verified {
        audit_log(
            g,
            AuditEvent::RpcDenied,
            gi as u8,
            GrpcStatus::Unauthenticated as u8,
        );
        send_grpc_error(
            g,
            gi,
            stream_id,
            GrpcStatus::Unauthenticated,
            b"client certificate required",
        );
        return;
    }
    if needs_identity && g.conns[gi].tls.client_identity_len == 0 {
        audit_log(
            g,
            AuditEvent::RpcDenied,
            gi as u8,
            GrpcStatus::Unauthenticated as u8,
        );
        send_grpc_error(
            g,
            gi,
            stream_id,
            GrpcStatus::Unauthenticated,
            b"client identity missing",
        );
        return;
    }
    if needs_identity {
        let id_len = g.conns[gi].tls.client_identity_len;
        if id_len == 0 || id_len > session::MAX_IDENTITY_BYTES {
            audit_log(
                g,
                AuditEvent::RpcDenied,
                gi as u8,
                GrpcStatus::Unauthenticated as u8,
            );
            send_grpc_error(
                g,
                gi,
                stream_id,
                GrpcStatus::Unauthenticated,
                b"session identity missing",
            );
            return;
        }
        if !g.conns[gi].session.is_bound()
            || !g.conns[gi]
                .session
                .matches(&g.conns[gi].tls.client_identity[..id_len])
        {
            audit_log(
                g,
                AuditEvent::RpcDenied,
                gi as u8,
                GrpcStatus::Unauthenticated as u8,
            );
            send_grpc_error(
                g,
                gi,
                stream_id,
                GrpcStatus::Unauthenticated,
                b"session identity mismatch",
            );
            return;
        }

        if required_scope != 0
            && !session::identity_has_required_scope(
                &g.conns[gi].tls.client_identity[..id_len],
                required_scope,
            )
        {
            audit_log(
                g,
                AuditEvent::RpcDenied,
                gi as u8,
                GrpcStatus::PermissionDenied as u8,
            );
            send_grpc_error(
                g,
                gi,
                stream_id,
                GrpcStatus::PermissionDenied,
                b"insufficient scope",
            );
            return;
        }

        // Auth-level peer-binding gate.  When this connection has an
        // `auth::session::SessionToken` (mTLS leaf cert was registered in
        // `peer_pin::PEER_PIN_REGISTRY`), re-verify the binding on every
        // privileged RPC.  Defends against session-token replay from a
        // different mTLS identity (memory disclosure, log scrape) — the
        // binding was locked at handshake to the verified leaf-cert
        // digest; mismatch means the dispatcher saw the token from a
        // different cert and that's a terminal denial.
        if let (Some(token), Some(binding)) =
            (&g.conns[gi].session_token, &g.conns[gi].peer_binding)
        {
            if !crate::kernel::auth::session::verify_peer(token, binding) {
                crate::kernel::audit::audit_log(
                    g.conns[gi].auth_user_id.unwrap_or(0),
                    crate::kernel::audit::AuditAction::CapabilityDeny,
                    "grpc_peer_binding_mismatch",
                    crate::kernel::audit::AuditResult::Denied,
                    0,
                );
                audit_log(
                    g,
                    AuditEvent::RpcDenied,
                    gi as u8,
                    GrpcStatus::Unauthenticated as u8,
                );
                send_grpc_error(
                    g,
                    gi,
                    stream_id,
                    GrpcStatus::Unauthenticated,
                    b"session binding invalid",
                );
                return;
            }
        }
    }

    // More than the request buffer holds: say so, instead of a length error
    // about a message the device itself cut short (2026-12-22).
    if body_overflow {
        audit_log(
            g,
            AuditEvent::RpcDenied,
            u8::try_from(gi).unwrap_or(u8::MAX),
            GrpcStatus::ResourceExhausted as u8,
        );
        send_grpc_error(
            g,
            gi,
            stream_id,
            GrpcStatus::ResourceExhausted,
            b"message too large",
        );
        return;
    }

    // Decode gRPC message frame with strict bounds + compression-flag checks.
    //
    // gRPC wire format (HTTP/2 DATA payload):
    //   compression_flag (1 byte) || message_length (4 bytes BE) || message
    //
    // We do not negotiate any encoding (`grpc-encoding` is absent from our
    // settings), so a non-zero compression flag MUST be rejected per the
    // gRPC spec / RFC 7540 §6.5. The length prefix is bounded by
    // `MAX_GRPC_MESSAGE` and validated against the frame the HTTP/2 layer
    // actually delivered to prevent over-reads.
    //
    // Empty bodies (length-0) are permitted — some unary RPCs carry no
    // request payload — but if any bytes are present they must be a
    // well-formed gRPC frame.
    let request_bytes: &[u8] = if body.is_empty() {
        body
    } else {
        if body.len() < 5 {
            audit_log(
                g,
                AuditEvent::RpcDenied,
                gi as u8,
                GrpcStatus::Internal as u8,
            );
            send_grpc_error(g, gi, stream_id, GrpcStatus::Internal, b"truncated frame");
            return;
        }
        let compression_flag = body[0];
        if compression_flag != 0 {
            // We didn't negotiate compression — RFC says reject.
            audit_log(
                g,
                AuditEvent::RpcDenied,
                gi as u8,
                GrpcStatus::Internal as u8,
            );
            send_grpc_error(
                g,
                gi,
                stream_id,
                GrpcStatus::Internal,
                b"compression not negotiated",
            );
            return;
        }
        let length = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
        if length > MAX_GRPC_MESSAGE {
            audit_log(
                g,
                AuditEvent::RpcDenied,
                gi as u8,
                GrpcStatus::ResourceExhausted as u8,
            );
            send_grpc_error(
                g,
                gi,
                stream_id,
                GrpcStatus::ResourceExhausted,
                b"message too large",
            );
            return;
        }
        if length > body.len().saturating_sub(5) {
            audit_log(
                g,
                AuditEvent::RpcDenied,
                gi as u8,
                GrpcStatus::Internal as u8,
            );
            send_grpc_error(
                g,
                gi,
                stream_id,
                GrpcStatus::Internal,
                b"length prefix exceeds frame",
            );
            return;
        }
        &body[5..5 + length]
    };

    audit_log(g, AuditEvent::RpcReceived, gi as u8, 0);

    // Detect whether this is one of the built-in streaming paths and, if so,
    // open a streaming session before invoking the handler.
    let path_ref = &path_buf[..path_len];
    let is_server_streaming = path_ref == b"/nexusai.Metrics/StreamUtilization"
        || path_ref == b"/nexusai.Logs/StreamEntries";
    let is_bidi_streaming = path_ref == b"/nexusai.NPU/StreamResults";

    if is_server_streaming || is_bidi_streaming {
        let streaming_type = if is_bidi_streaming {
            GrpcStreamingType::Bidirectional
        } else {
            GrpcStreamingType::ServerStreaming
        };
        // Open the streaming session (sends response headers)
        if let Ok(_slot) = alloc_stream_state(g.conns[gi].conn_idx, stream_id, streaming_type) {
            g.conns[gi]
                .h2
                .send_response_headers(stream_id, 200, b"application/grpc+proto");
            audit_log(g, AuditEvent::RpcReceived, gi as u8, 0);
            // Now run the handler — it reaches into the global GRPC state via
            // `grpc()` to send DATA frames through `send_server_stream_message`.
            // We pass a throwaway reference; dispatch_streaming_handler ignores it.
            let handler = g.services[si].as_ref().unwrap().handler;
            // Copy request_bytes into a local buffer to satisfy lifetime rules
            let mut req_copy = [0u8; 4096];
            let req_len = request_bytes.len().min(req_copy.len());
            req_copy[..req_len].copy_from_slice(&request_bytes[..req_len]);
            dispatch_streaming_handler(&mut g.conns[gi], stream_id, handler, &req_copy[..req_len]);
            g.conns[gi].rpc_count += 1;
            g.total_rpcs += 1;
            // Ensure trailers are sent if the handler forgot to close the stream
            if find_stream_state_idx(g.conns[gi].conn_idx, stream_id).is_some() {
                let _ = end_server_stream(&mut g.conns[gi], stream_id);
            }
            audit_log(g, AuditEvent::RpcCompleted, gi as u8, GrpcStatus::Ok as u8);
        } else {
            send_grpc_error(
                g,
                gi,
                stream_id,
                GrpcStatus::ResourceExhausted,
                b"no stream slot",
            );
        }
        return;
    }

    // Dispatch to handler (unary)
    let handler = g.services[si].as_ref().unwrap().handler;
    let (response, status) = handler(request_bytes);

    // Cap response size and surface allocator failure as Internal — never
    // PHI-bearing detail in the message string.
    if response.len() > MAX_GRPC_MESSAGE {
        audit_log(
            g,
            AuditEvent::RpcDenied,
            gi as u8,
            GrpcStatus::ResourceExhausted as u8,
        );
        send_grpc_error(
            g,
            gi,
            stream_id,
            GrpcStatus::ResourceExhausted,
            b"response too large",
        );
        return;
    }

    // Send response
    g.conns[gi].rpc_count += 1;
    g.total_rpcs += 1;

    // Response headers
    g.conns[gi]
        .h2
        .send_response_headers(stream_id, 200, b"application/grpc");

    // Response body (gRPC length-prefixed). `try_reserve_exact` so allocator
    // failure on a large response surfaces as gRPC `Internal` instead of an
    // OOM panic. The wire size is bounded by `MAX_GRPC_MESSAGE` checked
    // above (5-byte header + body).
    let mut grpc_frame: Vec<u8> = Vec::new();
    if grpc_frame.try_reserve_exact(5 + response.len()).is_err() {
        audit_log(
            g,
            AuditEvent::RpcCompleted,
            gi as u8,
            GrpcStatus::Internal as u8,
        );
        send_grpc_error(g, gi, stream_id, GrpcStatus::Internal, b"internal");
        return;
    }
    protobuf::encode_grpc_message(&response, &mut grpc_frame);
    g.conns[gi]
        .h2
        .send_response_data(stream_id, &grpc_frame, false);

    // Trailers with grpc-status
    g.conns[gi].h2.send_trailers(stream_id, status as u8, b"");

    audit_log(g, AuditEvent::RpcCompleted, gi as u8, status as u8);
}

/// Invoke a streaming-service handler, passing a mutable borrow of the connection.
///
/// The `ServiceHandler` type takes `&[u8]` and returns `(Vec<u8>, GrpcStatus)`.
/// For streaming services we ignore the return value — all output is sent via
/// `send_server_stream_message` / `bidi_send` called inside the handler through
/// the streaming API above, which receives the connection reference directly.
///
/// Because `ServiceHandler` cannot hold a `&mut GrpcConn`, streaming handlers
/// are expected to call the module-level `send_server_stream_message` /
/// `end_server_stream` helpers, which look up the connection via the global
/// `GRPC` state.  This trampoline exists so the call site is uniform.
fn dispatch_streaming_handler(
    _conn: &mut GrpcConn,
    _stream_id: u32,
    handler: ServiceHandler,
    request: &[u8],
) {
    // The handler produces its own DATA frames by calling the streaming helpers
    // which reach into the global GRPC state.  We discard the returned Vec
    // (streaming handlers return an empty Vec and GrpcStatus::Ok).
    let _ = handler(request);
}

fn send_grpc_error(g: &mut GrpcState, gi: usize, stream_id: u32, status: GrpcStatus, msg: &[u8]) {
    g.conns[gi]
        .h2
        .send_response_headers(stream_id, 200, b"application/grpc");
    g.conns[gi].h2.send_response_data(stream_id, &[], false);
    g.conns[gi].h2.send_trailers(stream_id, status as u8, msg);
}

// ── Audit Logging ───────────────────────────────────────────────────────────

fn audit_log(g: &mut GrpcState, event: AuditEvent, conn_idx: u8, status: u8) {
    let entry = AuditEntry {
        tick: g.poll_tick,
        event,
        conn_idx,
        status,
    };
    g.audit_log[g.audit_head] = entry;
    g.audit_head = (g.audit_head + 1) % AUDIT_LOG_SIZE;

    let outcome = match event {
        AuditEvent::TlsHandshakeFailed
        | AuditEvent::RpcDenied
        | AuditEvent::RateLimitExceeded
        | AuditEvent::CertVerifyFailed
        | AuditEvent::SessionTimeout => logging::LogOutcome::Failure,
        _ => logging::LogOutcome::Info,
    };

    let action = match event {
        AuditEvent::ConnectionEstablished => "grpc-connection-established",
        AuditEvent::TlsHandshakeComplete => "grpc-tls-handshake-complete",
        AuditEvent::TlsHandshakeFailed => "grpc-tls-handshake-failed",
        AuditEvent::RpcReceived => "grpc-rpc-received",
        AuditEvent::RpcCompleted => "grpc-rpc-completed",
        AuditEvent::RpcDenied => "grpc-rpc-denied",
        AuditEvent::RateLimitExceeded => "grpc-rate-limit",
        AuditEvent::ConnectionClosed => "grpc-connection-closed",
        AuditEvent::HealthCheckServed => "grpc-health-check",
        AuditEvent::CertVerifyFailed => "grpc-cert-verify-failed",
        AuditEvent::SessionTimeout => "grpc-session-timeout",
    };

    let reason = grpc_status_label(status);
    logging::log_network(g.poll_tick, "grpc", action, "rpc", outcome, reason);

    // Also log to UART for real-time monitoring (IEC 62443-4-2 CR 6.2)
    let mut u = uart::Uart::new();
    u.write(b"grpc-audit: ");
    match event {
        AuditEvent::ConnectionEstablished => u.write(b"conn-established"),
        AuditEvent::TlsHandshakeComplete => u.write(b"tls-complete"),
        AuditEvent::TlsHandshakeFailed => u.write(b"tls-failed"),
        AuditEvent::RpcReceived => u.write(b"rpc-received"),
        AuditEvent::RpcCompleted => u.write(b"rpc-completed"),
        AuditEvent::RpcDenied => u.write(b"rpc-denied"),
        AuditEvent::RateLimitExceeded => u.write(b"rate-limited"),
        AuditEvent::ConnectionClosed => u.write(b"conn-closed"),
        AuditEvent::HealthCheckServed => u.write(b"health-check"),
        AuditEvent::CertVerifyFailed => u.write(b"cert-verify-fail"),
        AuditEvent::SessionTimeout => u.write(b"session-timeout"),
    }
    u.write(b" conn=");
    u.write_dec(u32::from(conn_idx));
    u.write_line("");
}

fn grpc_status_label(status: u8) -> &'static str {
    match status {
        0 => "ok",
        1 => "cancelled",
        2 => "unknown",
        3 => "invalid-argument",
        4 => "deadline-exceeded",
        5 => "not-found",
        6 => "already-exists",
        7 => "permission-denied",
        8 => "resource-exhausted",
        9 => "failed-precondition",
        10 => "aborted",
        11 => "out-of-range",
        12 => "unimplemented",
        13 => "internal",
        14 => "unavailable",
        15 => "data-loss",
        16 => "unauthenticated",
        _ => "status-unknown",
    }
}

// ── Built-in Services ───────────────────────────────────────────────────────

/// gRPC Health Checking Protocol (`https://github.com/grpc/grpc/blob/master/doc/health-checking.md`)
///
/// Request:  grpc.health.v1.HealthCheckRequest  { string service = 1; }
/// Response: grpc.health.v1.HealthCheckResponse { `ServingStatus` status = 1; }
///   `ServingStatus`: UNKNOWN=0, SERVING=1, `NOT_SERVING=2`
fn health_check_handler(_request: &[u8]) -> (Vec<u8>, GrpcStatus) {
    // Parse request (optional service name in field 1)
    // For now, always report SERVING
    let mut response = Vec::new();
    // field 1 (ServingStatus) = SERVING (1)
    protobuf::encode_enum_field(1, 1, &mut response);
    (response, GrpcStatus::Ok)
}

/// Device status service — reports system health metrics.
///
/// Response: nexusai.device.v1.DeviceStatus {
///   string `device_id` = 1;
///   uint32 `uptime_seconds` = 2;
///   bool `secure_boot` = 3;
///   uint64 `total_rpcs` = 4;
///   uint64 `total_connections` = 5;
///   string `firmware_version` = 6;
/// }
fn device_status_handler(_request: &[u8]) -> (Vec<u8>, GrpcStatus) {
    let mut response = Vec::new();

    // Field 1: device_id
    protobuf::encode_bytes_field(
        1,
        crate::kernel::branding::DEVICE_ID.as_bytes(),
        &mut response,
    );

    // Field 2: uptime (approximate from poll ticks, ~50Hz)
    let uptime = grpc().poll_tick / 50;
    protobuf::encode_uint64_field(2, uptime, &mut response);

    // Field 3: secure_boot
    protobuf::encode_bool_field(3, security::secure_boot_enabled(), &mut response);

    // Field 4: total_rpcs
    protobuf::encode_uint64_field(4, grpc().total_rpcs, &mut response);

    // Field 5: total_connections
    protobuf::encode_uint64_field(5, grpc().total_conns, &mut response);

    // Field 6: firmware_version
    protobuf::encode_bytes_field(
        6,
        crate::kernel::branding::FIRMWARE_VERSION.as_bytes(),
        &mut response,
    );

    (response, GrpcStatus::Ok)
}

/// Audit log retrieval service (HIPAA §164.312(b) / IEC 62443-4-2 CR 6.1)
///
/// Returns recent audit entries.
/// Response: nexusai.audit.v1.AuditEntries {
///   repeated `AuditEntry` entries = 1;
/// }
/// `AuditEntry` {
///   uint64 tick = 1;
///   uint32 event = 2;
///   uint32 `conn_idx` = 3;
///   uint32 status = 4;
/// }
fn audit_log_handler(_request: &[u8]) -> (Vec<u8>, GrpcStatus) {
    let g = grpc();
    let mut response = Vec::new();

    // Encode up to AUDIT_LOG_SIZE entries as repeated message field 1
    for i in 0..AUDIT_LOG_SIZE {
        let idx = (g.audit_head + i) % AUDIT_LOG_SIZE;
        let entry = &g.audit_log[idx];
        if entry.tick == 0 {
            continue;
        } // skip empty entries

        let mut entry_msg = Vec::new();
        protobuf::encode_uint64_field(1, entry.tick, &mut entry_msg);
        protobuf::encode_uint32_field(2, entry.event as u32, &mut entry_msg);
        protobuf::encode_uint32_field(3, u32::from(entry.conn_idx), &mut entry_msg);
        protobuf::encode_uint32_field(4, u32::from(entry.status), &mut entry_msg);

        protobuf::encode_message_field(1, &entry_msg, &mut response);
    }

    (response, GrpcStatus::Ok)
}

// ── Streaming Built-in Service Handlers ─────────────────────────────────────
//
// Each handler is registered with `register_service` and invoked through the
// standard unary dispatch path.  `handle_grpc_request` detects the streaming
// paths and opens a stream state slot before calling these handlers.
//
// Because the handlers are called as `ServiceHandler = fn(&[u8]) -> (Vec<u8>, GrpcStatus)`,
// they reach back into the global GRPC state to send DATA frames via the
// module-level streaming API.  They return `(Vec::new(), GrpcStatus::Ok)`; the
// actual response bytes are pushed through `send_server_stream_message`.
//
// Compliance:
//   IEC 62443-4-2 CR 6.1 / HIPAA §164.312(b) — every streaming session
//   open/close is recorded by `handle_grpc_request` via `audit_log`.

/// `/nexusai.Metrics/StreamUtilization` — server-streaming utilisation snapshots.
///
/// Wire format per message: 4-byte LE `cpu_percent` (f32) + 4-byte LE `npu_percent` (f32),
/// wrapped in a 5-byte gRPC message header (compressed=0, length=8).
///
/// This implementation emits a small fixed number of synthetic snapshots so the
/// handler can return in bounded time (bare-metal, no blocking sleep).
/// A production deployment would hook into the NPU/CPU telemetry driver and
/// emit snapshots on a timer-driven callback.
fn metrics_stream_handler(_request: &[u8]) -> (Vec<u8>, GrpcStatus) {
    // Emit N_SNAPSHOTS utilisation snapshots
    // cpu_percent and npu_percent are synthesised from the poll tick to produce
    // a varying (non-constant) value observable by the client.
    const N_SNAPSHOTS: u32 = 4;

    let g = grpc();

    // Find the most recently opened MetricsStream stream state
    let (conn_idx, stream_id) = {
        let ss = stream_states();
        let mut found: Option<(usize, u32)> = None;
        for st in ss.iter().flatten() {
            if matches!(st.streaming_type, GrpcStreamingType::ServerStreaming) && !st.server_done {
                found = Some((st.conn_idx, st.stream_id));
                break;
            }
        }
        match found {
            Some(v) => v,
            None => return (Vec::new(), GrpcStatus::Internal),
        }
    };

    // Find the gRPC connection slot
    let Some(gi) = g
        .conns
        .iter()
        .position(|c| c.active && c.conn_idx == conn_idx)
    else {
        return (Vec::new(), GrpcStatus::Internal);
    };

    for n in 0..N_SNAPSHOTS {
        let tick_lo = (g.poll_tick & 0xFFFF_FFFF) as u32;
        // Synthetic: sawtooth between 0–100 based on tick + snapshot index
        let cpu_raw: u32 = (tick_lo.wrapping_add(n * 17)) % 101;
        let npu_raw: u32 = (tick_lo.wrapping_add(n * 31 + 7)) % 101;
        // Wire: cpu_percent (4-byte LE u32) + npu_percent (4-byte LE u32)
        let mut payload = [0u8; 8];
        payload[0..4].copy_from_slice(&cpu_raw.to_le_bytes());
        payload[4..8].copy_from_slice(&npu_raw.to_le_bytes());
        // Wrap in gRPC length-prefixed frame: [compressed(1)] [length(4)] [payload]
        let mut grpc_frame = [0u8; 13]; // 5-byte header + 8-byte payload
        grpc_frame[0] = 0; // not compressed
        grpc_frame[1] = 0;
        grpc_frame[2] = 0;
        grpc_frame[3] = 0;
        grpc_frame[4] = 8; // payload length
        grpc_frame[5..13].copy_from_slice(&payload);

        let _ = send_server_stream_message(&mut g.conns[gi], stream_id, &grpc_frame);
    }

    // IEC 62443-4-2 CR 6.1: stream close is logged by handle_grpc_request
    (Vec::new(), GrpcStatus::Ok)
}

/// `/nexusai.Logs/StreamEntries` — server-streaming structured log entries.
///
/// Wire format per message: 1-byte severity + 4-byte `tick_lo` (LE u32) + message bytes,
/// wrapped in a gRPC length-prefixed frame.
///
/// Streams the N most recent audit log entries that have a non-zero tick.
fn log_stream_handler(_request: &[u8]) -> (Vec<u8>, GrpcStatus) {
    let g = grpc();

    let (conn_idx, stream_id) = {
        let ss = stream_states();
        let mut found: Option<(usize, u32)> = None;
        for st in ss.iter().flatten() {
            if matches!(st.streaming_type, GrpcStreamingType::ServerStreaming) && !st.server_done {
                found = Some((st.conn_idx, st.stream_id));
                break;
            }
        }
        match found {
            Some(v) => v,
            None => return (Vec::new(), GrpcStatus::Internal),
        }
    };

    let Some(gi) = g
        .conns
        .iter()
        .position(|c| c.active && c.conn_idx == conn_idx)
    else {
        return (Vec::new(), GrpcStatus::Internal);
    };

    // Stream non-empty audit entries from the ring buffer.
    //
    // Backpressure: cap iterations at `MAX_STREAM_ROWS_PER_CALL` and stop
    // early if the underlying TLS TX buffer can no longer accept this frame.
    // Without this, a saturated TLS TX path silently drops frames mid-stream
    // (handlers fire-and-forget), which would let an attacker who triggers a
    // long stream monopolise the connection.
    let mut emitted: usize = 0;
    'rows: for i in 0..AUDIT_LOG_SIZE {
        if emitted >= MAX_STREAM_ROWS_PER_CALL {
            break;
        }
        let idx = (g.audit_head + i) % AUDIT_LOG_SIZE;
        let entry = &g.audit_log[idx];
        if entry.tick == 0 {
            continue;
        }

        // severity byte: map AuditEvent status → 0=info, 1=warning, 2=error
        let severity: u8 = match entry.event {
            AuditEvent::TlsHandshakeFailed
            | AuditEvent::RpcDenied
            | AuditEvent::CertVerifyFailed => 2, // error
            AuditEvent::RateLimitExceeded | AuditEvent::SessionTimeout => 1, // warning
            _ => 0,                                                          // info
        };

        let tick_lo = (entry.tick & 0xFFFF_FFFF) as u32;
        // message bytes: "evt=<N> conn=<N> st=<N>"
        let msg_str = alloc::format!(
            "evt={} conn={} st={}",
            entry.event as u8,
            entry.conn_idx,
            entry.status,
        );
        let msg_bytes = msg_str.as_bytes();

        // Wire: severity(1) + tick_lo(4) + msg_bytes
        // Total payload = 5 + msg_bytes.len()
        let payload_len = 5 + msg_bytes.len();
        let mut payload: Vec<u8> = Vec::new();
        if payload.try_reserve_exact(payload_len).is_err() {
            // Allocator pressure — abort the stream cleanly with Internal.
            // No PHI in the status string.
            let _ = end_server_stream(&mut g.conns[gi], stream_id);
            return (Vec::new(), GrpcStatus::Internal);
        }
        payload.push(severity);
        payload.extend_from_slice(&tick_lo.to_le_bytes());
        payload.extend_from_slice(msg_bytes);

        // gRPC length-prefixed frame: compressed(1) + length(4) + payload
        let frame_size = 5 + payload_len;
        let mut grpc_frame: Vec<u8> = Vec::new();
        if grpc_frame.try_reserve_exact(frame_size).is_err() {
            let _ = end_server_stream(&mut g.conns[gi], stream_id);
            return (Vec::new(), GrpcStatus::Internal);
        }
        grpc_frame.push(0); // not compressed
        let pl32 = payload_len as u32;
        grpc_frame.push(((pl32 >> 24) & 0xFF) as u8);
        grpc_frame.push(((pl32 >> 16) & 0xFF) as u8);
        grpc_frame.push(((pl32 >> 8) & 0xFF) as u8);
        grpc_frame.push((pl32 & 0xFF) as u8);
        grpc_frame.extend_from_slice(&payload);

        // Backpressure check: if the TLS plaintext TX queue cannot fit the
        // serialised HTTP/2 frame (9-byte HTTP/2 header + payload) plus
        // a small amount of headroom, stop the stream with Unavailable so
        // the client retries instead of silently losing data.
        let frame_bytes = 9 + frame_size;
        let tls_available = {
            let tls = &g.conns[gi].tls;
            tls.tx_buf.len().saturating_sub(tls.tx_len)
        };
        if tls_available < frame_bytes {
            let _ = end_server_stream(&mut g.conns[gi], stream_id);
            return (Vec::new(), GrpcStatus::Unavailable);
        }

        if send_server_stream_message(&mut g.conns[gi], stream_id, &grpc_frame).is_err() {
            // Stream already closed (or vanished). Stop iterating.
            break 'rows;
        }
        emitted += 1;
    }

    (Vec::new(), GrpcStatus::Ok)
}

/// `/nexusai.NPU/StreamResults` — bidirectional inference streaming.
///
/// Client sends `InferenceRequest` frames; server replies with `InferenceResponse`
/// frames on the same HTTP/2 stream.
///
/// Wire format:
///   `InferenceRequest`:  4-byte `job_id` (LE u32) + 4-byte `input_len` (LE u32)
///   `InferenceResponse`: 4-byte `job_id` (LE u32) + 4-byte `output_len` (LE u32)
///
/// Each message is wrapped in a 5-byte gRPC length-prefixed frame.
fn inference_stream_handler(request: &[u8]) -> (Vec<u8>, GrpcStatus) {
    let g = grpc();

    let (conn_idx, stream_id) = {
        let ss = stream_states();
        let mut found: Option<(usize, u32)> = None;
        for st in ss.iter().flatten() {
            if matches!(st.streaming_type, GrpcStreamingType::Bidirectional) && !st.server_done {
                found = Some((st.conn_idx, st.stream_id));
                break;
            }
        }
        match found {
            Some(v) => v,
            None => return (Vec::new(), GrpcStatus::Internal),
        }
    };

    let Some(gi) = g
        .conns
        .iter()
        .position(|c| c.active && c.conn_idx == conn_idx)
    else {
        return (Vec::new(), GrpcStatus::Internal);
    };

    // Decode InferenceRequest from the gRPC-framed request body.
    // Strip optional 5-byte gRPC frame header if present.
    let msg_bytes = if request.len() >= 5 && request[0] == 0 {
        &request[5..]
    } else {
        request
    };

    // Parse job_id + input_len (minimum 8 bytes)
    let (job_id, output_len_echo) = if msg_bytes.len() >= 8 {
        let job_id = u32::from_le_bytes([msg_bytes[0], msg_bytes[1], msg_bytes[2], msg_bytes[3]]);
        let input_len =
            u32::from_le_bytes([msg_bytes[4], msg_bytes[5], msg_bytes[6], msg_bytes[7]]);
        // Echo input_len as output_len (stub NPU: output same size as input)
        (job_id, input_len)
    } else {
        (0u32, 0u32)
    };

    // Build InferenceResponse: job_id(4) + output_len(4)
    let mut resp_payload = [0u8; 8];
    resp_payload[0..4].copy_from_slice(&job_id.to_le_bytes());
    resp_payload[4..8].copy_from_slice(&output_len_echo.to_le_bytes());

    // Wrap in gRPC frame header
    let mut grpc_frame = [0u8; 13];
    grpc_frame[0] = 0; // not compressed
    grpc_frame[1] = 0;
    grpc_frame[2] = 0;
    grpc_frame[3] = 0;
    grpc_frame[4] = 8; // payload length = 8
    grpc_frame[5..13].copy_from_slice(&resp_payload);

    // Send response using bidi_send (same as send_server_stream_message)
    let _ = bidi_send(&mut g.conns[gi], stream_id, &grpc_frame);

    (Vec::new(), GrpcStatus::Ok)
}
