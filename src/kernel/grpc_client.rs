use alloc::string::{String, ToString};
use alloc::vec::Vec;
use zeroize::Zeroize;

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG};
use crate::kernel::tls_client::{TlsClientSession, TlsClientState};
use crate::kernel::{logging, net, protobuf};

const FRAME_DATA: u8 = 0x00;
const FRAME_HEADERS: u8 = 0x01;
const FRAME_SETTINGS: u8 = 0x04;
const FRAME_PING: u8 = 0x06;
const FRAME_GOAWAY: u8 = 0x07;
const FRAME_WINDOW_UPDATE: u8 = 0x08;

const FLAG_END_STREAM: u8 = 0x01;
const FLAG_END_HEADERS: u8 = 0x04;
const FLAG_ACK: u8 = 0x01;

const CLIENT_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const DEFAULT_GRPC_PORT: u16 = 443;
const MAX_POLLS: usize = 5000;

/// Hard cap on accumulated gRPC response bytes (16 MiB).
/// Mirrors `https_client::HTTPS_RESPONSE_MAX`.  Prevents a hostile or runaway
/// server from streaming gigabytes into the kernel heap before any deadline
/// fires.  Applies to BOTH the raw HTTP/2 frame buffer and the per-call gRPC
/// payload buffer (response body + accumulated streaming buffer).
const GRPC_RESPONSE_MAX: usize = 16 * 1024 * 1024;

/// Wall-clock TLS handshake deadline.  Belt-and-suspenders alongside
/// `MAX_POLLS`: poll counts can stretch arbitrarily under load, so we also
/// enforce a real-time cutoff using the architectural counter.
const GRPC_HANDSHAKE_TIMEOUT_MS: u64 = 10_000;
/// Wall-clock gRPC response deadline.  Same rationale as above.
const GRPC_RESPONSE_TIMEOUT_MS: u64 = 30_000;

/// Compute a deadline `now + ms` in counter ticks, or 0 if the architectural
/// counter is unavailable (in which case the caller falls back to the
/// poll-count cap exclusively).
fn deadline_ticks(now: u64, freq: u64, ms: u64) -> u64 {
    if freq == 0 {
        return 0;
    }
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

/// RFC 1035 / RFC 5891 conservative hostname validation for the gRPC layer.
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

/// Bounded extend: refuses to grow `buf` past `GRPC_RESPONSE_MAX` and surfaces
/// allocator failure as `Oom` rather than panicking inside `extend_from_slice`.
fn bounded_extend(buf: &mut Vec<u8>, src: &[u8]) -> Result<(), GrpcClientError> {
    if buf.len().saturating_add(src.len()) > GRPC_RESPONSE_MAX {
        return Err(GrpcClientError::BufferOverflow);
    }
    buf.try_reserve_exact(src.len())
        .map_err(|_| GrpcClientError::Oom)?;
    buf.extend_from_slice(src);
    Ok(())
}

/// Emit a HIPAA audit entry for a gRPC call lifecycle event.  The hash is
/// computed over the RPC path bytes (never the request body — payloads may
/// carry PHI which must not be hashed into the immutable audit chain).
fn audit_grpc(resource: &'static str, path: &str, result: AuditResult) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action: AuditAction::DataExport,
        resource,
        result,
        data_hash: crate::kernel::crypto::crc32(path.as_bytes()),
        prev_entry_hash: [0u8; 32],
    });
}

/// Emit a HIPAA audit entry for an outbound gRPC connection that was
/// rejected by `net_policy::NET_POLICY` (host or post-DNS IP).  Hash is
/// computed over the rejected authority bytes — these are not PHI and the
/// hash chain needs a stable per-event fingerprint.
fn audit_grpc_denied(authority: &str) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action: AuditAction::NetDeny,
        resource: "grpc_host_denied",
        result: AuditResult::Denied,
        data_hash: crate::kernel::crypto::crc32(authority.as_bytes()),
        prev_entry_hash: [0u8; 32],
    });
}

/// Queue every byte or fail the call: a partial `client_send` used to
/// truncate TLS records on the wire without error (gap review networking-25).
fn send_or_fail(
    slot: usize,
    bytes: &[u8],
    op: &'static str,
    path: &str,
) -> Result<(), GrpcClientError> {
    if net::client_send_all(slot, bytes, net::CLIENT_SEND_TIMEOUT_MS).is_ok() {
        return Ok(());
    }
    net::client_close(slot);
    audit_grpc(op, path, AuditResult::Failure);
    Err(GrpcClientError::TcpConnect)
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum GrpcClientError {
    NoNetwork,
    InvalidTarget,
    TcpConnect,
    TlsRequired,
    Protocol,
    RemoteStatus(u8),
    BufferOverflow,
    /// Outbound destination blocked by `net_policy::NET_POLICY` (UCF NET-001).
    PolicyDenied,
    /// HIPAA mode is on but TLS is disabled in `SecurityConfig` — refuse to
    /// emit any plaintext gRPC traffic regardless of what the call site
    /// configured the transport to do.
    HipaaPlaintextBlocked,
    /// Out-of-memory while growing a wire-driven buffer.
    Oom,
}

pub struct GrpcUnaryResponse {
    pub http_status: u16,
    pub grpc_status: u8,
    pub body: Vec<u8>,
}

struct ResponseState {
    http_status: Option<u16>,
    grpc_status: Option<u8>,
    grpc_message: Option<String>,
    body: Vec<u8>,
    end_stream: bool,
}

impl ResponseState {
    fn new() -> Self {
        Self {
            http_status: None,
            grpc_status: None,
            grpc_message: None,
            body: Vec::new(),
            end_stream: false,
        }
    }
}

impl Drop for ResponseState {
    fn drop(&mut self) {
        // Server-supplied `grpc-message` strings can echo PHI fragments back
        // (validation messages, request id stack traces).  Zero the heap
        // backing before deallocation so the release pool cannot leak them
        // to a later allocation.
        if let Some(msg) = self.grpc_message.as_mut() {
            // SAFETY: zeroize::Zeroize for String overwrites the underlying
            // buffer in place; the now-empty String is dropped normally.
            msg.zeroize();
        }
        // Body may carry application data; clear it on drop too.
        self.body.zeroize();
    }
}

pub fn unary_unary(
    target: &str,
    path: &str,
    request: &[u8],
) -> Result<GrpcUnaryResponse, GrpcClientError> {
    if !net::is_up() {
        return Err(GrpcClientError::NoNetwork);
    }

    // HIPAA gate: refuse plaintext transport even before parsing the target.
    let cfg = crate::kernel::security_config::CONFIG_MANAGER.config();
    if cfg.hipaa_mode && !cfg.tls_enabled {
        audit_grpc("grpc_unary", path, AuditResult::Denied);
        return Err(GrpcClientError::HipaaPlaintextBlocked);
    }

    let (dst_ip, dst_port, authority) = parse_target(target)?;

    // Hostname must be syntactically well-formed before it ever reaches TLS
    // SNI or the structured logger.
    if !validate_host(authority) {
        return Err(GrpcClientError::InvalidTarget);
    }

    // NET-001: every outbound gRPC connect is gated on both the hostname
    // allow-list and the resolved IPv4 (post-DNS, anti-rebinding).
    if !crate::kernel::net_policy::NET_POLICY.is_allowed(authority) {
        audit_grpc_denied(authority);
        return Err(GrpcClientError::PolicyDenied);
    }
    if !crate::kernel::net_policy::NET_POLICY.is_ip_allowed(dst_ip) {
        audit_grpc_denied(authority);
        return Err(GrpcClientError::PolicyDenied);
    }

    logging::log_network(
        0,
        "grpc-client",
        "dial",
        authority,
        logging::LogOutcome::Info,
        path,
    );

    let counter_freq = crate::arch::aarch64::counter_frequency_hz();
    let now_ticks = crate::kernel::metrics::uptime_ticks();
    let handshake_deadline = deadline_ticks(now_ticks, counter_freq, GRPC_HANDSHAKE_TIMEOUT_MS);

    let Some(slot) = net::tcp_connect_blocking(dst_ip, dst_port) else {
        audit_grpc("grpc_unary", path, AuditResult::Failure);
        return Err(GrpcClientError::TcpConnect);
    };

    let mut tls = TlsClientSession::new();
    tls.set_server_name(authority.as_bytes());
    tls.start_handshake();

    let hello = tls.drain_tx();
    if !hello.is_empty() {
        send_or_fail(slot, &hello, "grpc_unary", path)?;
    }

    let mut handshake_polls = 0usize;
    while matches!(
        tls.state,
        TlsClientState::WaitServerHello | TlsClientState::WaitEncryptedHandshake
    ) {
        handshake_polls += 1;
        if handshake_polls > MAX_POLLS || deadline_expired(handshake_deadline) {
            net::client_close(slot);
            audit_grpc("grpc_unary", path, AuditResult::Failure);
            return Err(GrpcClientError::TlsRequired);
        }
        // Pump, don't drain (2026-09-29, SVC / core-kernel-v02): net::poll is the single RX owner; the pump also services the listeners (rate-limited) and is a no-op off core 0.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        let incoming = net::client_drain(slot);
        if !incoming.is_empty() {
            tls.feed(&incoming);
        }
        let out = tls.drain_tx();
        if !out.is_empty() {
            send_or_fail(slot, &out, "grpc_unary", path)?;
        }
    }

    if tls.state != TlsClientState::Established {
        net::client_close(slot);
        audit_grpc("grpc_unary", path, AuditResult::Failure);
        return Err(GrpcClientError::TlsRequired);
    }

    let mut h2 = Vec::new();
    h2.extend_from_slice(CLIENT_PREFACE);
    encode_frame(FRAME_SETTINGS, 0, 0, &[], &mut h2);

    let mut headers = Vec::new();
    encode_request_headers(authority, path, &mut headers);
    encode_frame(FRAME_HEADERS, FLAG_END_HEADERS, 1, &headers, &mut h2);

    let mut grpc_body = Vec::new();
    protobuf::encode_grpc_message(request, &mut grpc_body);
    encode_frame(FRAME_DATA, FLAG_END_STREAM, 1, &grpc_body, &mut h2);

    // HIPAA audit: about to ship request bytes onto the TLS pipe.
    audit_grpc("grpc_unary", path, AuditResult::Success);

    tls.send_app_data(&h2);
    let out = tls.drain_tx();
    if !out.is_empty() {
        send_or_fail(slot, &out, "grpc_unary", path)?;
    }

    let response_deadline = deadline_ticks(
        crate::kernel::metrics::uptime_ticks(),
        counter_freq,
        GRPC_RESPONSE_TIMEOUT_MS,
    );

    let mut frame_buf: Vec<u8> = Vec::new();
    let mut resp = ResponseState::new();
    let mut polls = 0usize;
    while !resp.end_stream {
        polls += 1;
        if polls > MAX_POLLS || deadline_expired(response_deadline) {
            net::client_close(slot);
            audit_grpc("grpc_unary", path, AuditResult::Failure);
            return Err(GrpcClientError::Protocol);
        }

        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        let incoming = net::client_drain(slot);
        if !incoming.is_empty() {
            tls.feed(&incoming);
        }

        if !tls.rx_buf.is_empty() {
            // Bounded extend: fail closed on hostile streams.
            if let Err(e) = bounded_extend(&mut frame_buf, &tls.rx_buf) {
                tls.rx_buf.clear();
                net::client_close(slot);
                audit_grpc("grpc_unary", path, AuditResult::Failure);
                return Err(e);
            }
            tls.rx_buf.clear();
        }

        let mut pending_tx = Vec::new();
        loop {
            let consumed = match handle_one_frame(&frame_buf, &mut resp, &mut pending_tx) {
                Ok(Some(n)) => n,
                Ok(None) => break,
                Err(e) => {
                    net::client_close(slot);
                    audit_grpc("grpc_unary", path, AuditResult::Failure);
                    return Err(e);
                }
            };
            frame_buf.drain(..consumed);
        }

        if !pending_tx.is_empty() {
            tls.send_app_data(&pending_tx);
        }
        let out = tls.drain_tx();
        if !out.is_empty() {
            send_or_fail(slot, &out, "grpc_unary", path)?;
        }

        if matches!(tls.state, TlsClientState::Closing | TlsClientState::Error) && !resp.end_stream
        {
            net::client_close(slot);
            audit_grpc("grpc_unary", path, AuditResult::Failure);
            return Err(GrpcClientError::Protocol);
        }
    }

    net::client_close(slot);

    let decoded_body = if resp.body.is_empty() {
        Vec::new()
    } else if let Some((_, msg, _)) = protobuf::decode_grpc_message(&resp.body) {
        msg.to_vec()
    } else {
        audit_grpc("grpc_unary", path, AuditResult::Failure);
        return Err(GrpcClientError::Protocol);
    };

    let http_status = resp.http_status.unwrap_or(0);
    let grpc_status = resp.grpc_status.unwrap_or(2);
    let outcome = if http_status == 200 && grpc_status == 0 {
        logging::LogOutcome::Success
    } else {
        logging::LogOutcome::Failure
    };
    // Server-supplied grpc-message text is redacted in HIPAA mode — it can
    // echo PHI fragments (validation messages, structured-output mirrors,
    // request id stack traces).  Out of HIPAA we keep the existing field.
    let server_msg = resp.grpc_message.as_deref().unwrap_or(path);
    let logged_msg = if cfg.hipaa_mode {
        "redacted"
    } else {
        server_msg
    };
    logging::log_network(0, "grpc-client", "unary", authority, outcome, logged_msg);

    let final_result = if http_status == 200 && grpc_status == 0 {
        AuditResult::Success
    } else {
        AuditResult::Failure
    };
    audit_grpc("grpc_unary", path, final_result);

    if http_status != 200 {
        return Err(GrpcClientError::Protocol);
    }
    if grpc_status != 0 {
        return Err(GrpcClientError::RemoteStatus(grpc_status));
    }

    Ok(GrpcUnaryResponse {
        http_status,
        grpc_status,
        body: decoded_body,
    })
}

/// Call a server-streaming gRPC method.
///
/// Sends `request` to `target/path` and invokes `on_message` once per
/// complete proto message received from the server.  Returns the final
/// gRPC status code (0 = OK) on success or a `GrpcClientError` if the
/// transport or protocol fails.
///
/// # Example
/// ```no_run
/// grpc_client::server_streaming(
///     "192.168.1.2:443",
///     "/pkg.Svc/Watch",
///     &encoded_request,
///     |msg| { /* handle each message */ },
/// ).unwrap();
/// ```
pub fn server_streaming<F>(
    target: &str,
    path: &str,
    request: &[u8],
    mut on_message: F,
) -> Result<u8, GrpcClientError>
where
    F: FnMut(&[u8]),
{
    if !net::is_up() {
        return Err(GrpcClientError::NoNetwork);
    }

    let cfg = crate::kernel::security_config::CONFIG_MANAGER.config();
    if cfg.hipaa_mode && !cfg.tls_enabled {
        audit_grpc("grpc_server_streaming", path, AuditResult::Denied);
        return Err(GrpcClientError::HipaaPlaintextBlocked);
    }

    let (dst_ip, dst_port, authority) = parse_target(target)?;

    if !validate_host(authority) {
        return Err(GrpcClientError::InvalidTarget);
    }

    if !crate::kernel::net_policy::NET_POLICY.is_allowed(authority) {
        audit_grpc_denied(authority);
        return Err(GrpcClientError::PolicyDenied);
    }
    if !crate::kernel::net_policy::NET_POLICY.is_ip_allowed(dst_ip) {
        audit_grpc_denied(authority);
        return Err(GrpcClientError::PolicyDenied);
    }

    logging::log_network(
        0,
        "grpc-client",
        "dial",
        authority,
        logging::LogOutcome::Info,
        path,
    );

    let counter_freq = crate::arch::aarch64::counter_frequency_hz();
    let now_ticks = crate::kernel::metrics::uptime_ticks();
    let handshake_deadline = deadline_ticks(now_ticks, counter_freq, GRPC_HANDSHAKE_TIMEOUT_MS);

    let Some(slot) = net::tcp_connect_blocking(dst_ip, dst_port) else {
        audit_grpc("grpc_server_streaming", path, AuditResult::Failure);
        return Err(GrpcClientError::TcpConnect);
    };

    let mut tls = TlsClientSession::new();
    tls.set_server_name(authority.as_bytes());
    tls.start_handshake();

    let hello = tls.drain_tx();
    if !hello.is_empty() {
        send_or_fail(slot, &hello, "grpc_server_streaming", path)?;
    }

    let mut handshake_polls = 0usize;
    while matches!(
        tls.state,
        TlsClientState::WaitServerHello | TlsClientState::WaitEncryptedHandshake
    ) {
        handshake_polls += 1;
        if handshake_polls > MAX_POLLS || deadline_expired(handshake_deadline) {
            net::client_close(slot);
            audit_grpc("grpc_server_streaming", path, AuditResult::Failure);
            return Err(GrpcClientError::TlsRequired);
        }
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        let incoming = net::client_drain(slot);
        if !incoming.is_empty() {
            tls.feed(&incoming);
        }
        let out = tls.drain_tx();
        if !out.is_empty() {
            send_or_fail(slot, &out, "grpc_server_streaming", path)?;
        }
    }

    if tls.state != TlsClientState::Established {
        net::client_close(slot);
        audit_grpc("grpc_server_streaming", path, AuditResult::Failure);
        return Err(GrpcClientError::TlsRequired);
    }

    let mut h2 = Vec::new();
    h2.extend_from_slice(CLIENT_PREFACE);
    encode_frame(FRAME_SETTINGS, 0, 0, &[], &mut h2);

    let mut headers = Vec::new();
    encode_request_headers(authority, path, &mut headers);
    encode_frame(FRAME_HEADERS, FLAG_END_HEADERS, 1, &headers, &mut h2);

    let mut grpc_body = Vec::new();
    protobuf::encode_grpc_message(request, &mut grpc_body);
    encode_frame(FRAME_DATA, FLAG_END_STREAM, 1, &grpc_body, &mut h2);

    // HIPAA audit: request bytes about to leave the device.
    audit_grpc("grpc_server_streaming", path, AuditResult::Success);

    tls.send_app_data(&h2);
    let out = tls.drain_tx();
    if !out.is_empty() {
        send_or_fail(slot, &out, "grpc_server_streaming", path)?;
    }

    let response_deadline = deadline_ticks(
        crate::kernel::metrics::uptime_ticks(),
        counter_freq,
        GRPC_RESPONSE_TIMEOUT_MS,
    );

    // Raw bytes accumulated from DATA frames; may contain partial gRPC messages.
    let mut grpc_buf: Vec<u8> = Vec::new();
    let mut frame_buf: Vec<u8> = Vec::new();
    let mut resp = ResponseState::new();
    let mut polls = 0usize;

    while !resp.end_stream {
        polls += 1;
        if polls > MAX_POLLS || deadline_expired(response_deadline) {
            net::client_close(slot);
            audit_grpc("grpc_server_streaming", path, AuditResult::Failure);
            return Err(GrpcClientError::Protocol);
        }

        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        let incoming = net::client_drain(slot);
        if !incoming.is_empty() {
            tls.feed(&incoming);
        }

        if !tls.rx_buf.is_empty() {
            if let Err(e) = bounded_extend(&mut frame_buf, &tls.rx_buf) {
                tls.rx_buf.clear();
                net::client_close(slot);
                audit_grpc("grpc_server_streaming", path, AuditResult::Failure);
                return Err(e);
            }
            tls.rx_buf.clear();
        }

        let mut pending_tx = Vec::new();
        loop {
            let consumed = match handle_one_frame_streaming(
                &frame_buf,
                &mut resp,
                &mut pending_tx,
                &mut grpc_buf,
            ) {
                Ok(Some(n)) => n,
                Ok(None) => break,
                Err(e) => {
                    net::client_close(slot);
                    audit_grpc("grpc_server_streaming", path, AuditResult::Failure);
                    return Err(e);
                }
            };
            frame_buf.drain(..consumed);
        }

        // Dispatch complete gRPC messages from grpc_buf.
        loop {
            // Each gRPC-over-HTTP/2 message: 1 byte flags + 4 bytes length.
            if grpc_buf.len() < 5 {
                break;
            }
            let msg_len =
                u32::from_be_bytes([grpc_buf[1], grpc_buf[2], grpc_buf[3], grpc_buf[4]]) as usize;
            let total = 5 + msg_len;
            if grpc_buf.len() < total {
                break;
            }
            let payload = &grpc_buf[5..total];
            on_message(payload);
            grpc_buf.drain(..total);
        }

        if !pending_tx.is_empty() {
            tls.send_app_data(&pending_tx);
        }
        let out = tls.drain_tx();
        if !out.is_empty() {
            send_or_fail(slot, &out, "grpc_server_streaming", path)?;
        }

        if matches!(tls.state, TlsClientState::Closing | TlsClientState::Error) && !resp.end_stream
        {
            net::client_close(slot);
            audit_grpc("grpc_server_streaming", path, AuditResult::Failure);
            return Err(GrpcClientError::Protocol);
        }
    }

    net::client_close(slot);

    let http_status = resp.http_status.unwrap_or(0);
    let grpc_status = resp.grpc_status.unwrap_or(2);

    let outcome = if http_status == 200 && grpc_status == 0 {
        logging::LogOutcome::Success
    } else {
        logging::LogOutcome::Failure
    };
    let server_msg = resp.grpc_message.as_deref().unwrap_or(path);
    let logged_msg = if cfg.hipaa_mode {
        "redacted"
    } else {
        server_msg
    };
    logging::log_network(
        0,
        "grpc-client",
        "server-streaming",
        authority,
        outcome,
        logged_msg,
    );

    let final_result = if http_status == 200 && grpc_status == 0 {
        AuditResult::Success
    } else {
        AuditResult::Failure
    };
    audit_grpc("grpc_server_streaming", path, final_result);

    if http_status != 200 {
        return Err(GrpcClientError::Protocol);
    }

    Ok(grpc_status)
}

/// Like `handle_one_frame` but appends DATA payload to `grpc_buf` rather than
/// `resp.body`, allowing streaming delivery to the caller.
fn handle_one_frame_streaming(
    data: &[u8],
    resp: &mut ResponseState,
    pending_tx: &mut Vec<u8>,
    grpc_buf: &mut Vec<u8>,
) -> Result<Option<usize>, GrpcClientError> {
    if data.len() < 9 {
        return Ok(None);
    }

    let len = ((data[0] as usize) << 16) | ((data[1] as usize) << 8) | data[2] as usize;
    let total = 9 + len;
    if data.len() < total {
        return Ok(None);
    }

    let frame_type = data[3];
    let flags = data[4];
    let stream_id = u32::from_be_bytes([data[5] & 0x7f, data[6], data[7], data[8]]);
    let payload = &data[9..total];

    match frame_type {
        FRAME_SETTINGS if flags & FLAG_ACK == 0 => {
            encode_frame(FRAME_SETTINGS, FLAG_ACK, 0, &[], pending_tx);
        }
        FRAME_HEADERS if stream_id != 0 => {
            decode_response_headers(payload, resp)?;
            if flags & FLAG_END_STREAM != 0 {
                resp.end_stream = true;
            }
        }
        FRAME_DATA if stream_id != 0 => {
            // Append raw gRPC-framed bytes; the caller will extract messages.
            bounded_extend(grpc_buf, payload)?;
            if flags & FLAG_END_STREAM != 0 {
                resp.end_stream = true;
            }
        }
        FRAME_PING if flags & FLAG_ACK == 0 => {
            encode_frame(FRAME_PING, FLAG_ACK, 0, payload, pending_tx);
        }
        FRAME_GOAWAY => return Err(GrpcClientError::Protocol),
        _ => {}
    }

    Ok(Some(total))
}

fn parse_target(target: &str) -> Result<([u8; 4], u16, &str), GrpcClientError> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(GrpcClientError::InvalidTarget);
    }

    let (authority, endpoint) = match trimmed.split_once('@') {
        Some((auth, endp)) if !auth.is_empty() && !endp.is_empty() => (auth, endp),
        Some(_) => return Err(GrpcClientError::InvalidTarget),
        None => ("", trimmed),
    };

    let (host, port_str) = match endpoint.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && !p.is_empty() => (h, p),
        None => (endpoint, ""),
        _ => return Err(GrpcClientError::InvalidTarget),
    };

    let port = if port_str.is_empty() {
        DEFAULT_GRPC_PORT
    } else {
        parse_port(port_str)?
    };
    // Accept both IPv4 literals and hostnames; resolve hostnames via DNS.
    let ip = parse_ipv4(host)
        .or_else(|_| crate::kernel::dns::resolve(host).ok_or(GrpcClientError::InvalidTarget))?;
    let final_authority = if authority.is_empty() {
        host
    } else {
        authority
    };
    // Reject syntactically invalid hosts before they ever reach TLS SNI or
    // the structured logger — same conservative grammar as `validate_host`.
    if !validate_host(final_authority) {
        return Err(GrpcClientError::InvalidTarget);
    }
    Ok((ip, port, final_authority))
}

fn parse_port(input: &str) -> Result<u16, GrpcClientError> {
    let mut port: u32 = 0;
    for ch in input.as_bytes() {
        if !ch.is_ascii_digit() {
            return Err(GrpcClientError::InvalidTarget);
        }
        port = port.saturating_mul(10).saturating_add(u32::from(ch - b'0'));
        if port > u32::from(u16::MAX) {
            return Err(GrpcClientError::InvalidTarget);
        }
    }
    if port == 0 {
        return Err(GrpcClientError::InvalidTarget);
    }
    Ok(port as u16)
}

fn parse_ipv4(input: &str) -> Result<[u8; 4], GrpcClientError> {
    let mut out = [0u8; 4];
    let mut count = 0usize;
    for part in input.split('.') {
        if count >= 4 || part.is_empty() {
            return Err(GrpcClientError::InvalidTarget);
        }
        let mut value: u32 = 0;
        for ch in part.as_bytes() {
            if !ch.is_ascii_digit() {
                return Err(GrpcClientError::InvalidTarget);
            }
            value = value
                .saturating_mul(10)
                .saturating_add(u32::from(ch - b'0'));
            if value > 255 {
                return Err(GrpcClientError::InvalidTarget);
            }
        }
        out[count] = value as u8;
        count += 1;
    }
    if count != 4 {
        return Err(GrpcClientError::InvalidTarget);
    }
    Ok(out)
}

fn encode_frame(frame_type: u8, flags: u8, stream_id: u32, payload: &[u8], out: &mut Vec<u8>) {
    let len = payload.len() as u32;
    out.push(((len >> 16) & 0xff) as u8);
    out.push(((len >> 8) & 0xff) as u8);
    out.push((len & 0xff) as u8);
    out.push(frame_type);
    out.push(flags);
    let sid = stream_id & 0x7fff_ffff;
    out.push(((sid >> 24) & 0x7f) as u8);
    out.push(((sid >> 16) & 0xff) as u8);
    out.push(((sid >> 8) & 0xff) as u8);
    out.push((sid & 0xff) as u8);
    out.extend_from_slice(payload);
}

fn encode_request_headers(authority: &str, path: &str, out: &mut Vec<u8>) {
    out.push(0x83);
    out.push(0x87);
    push_indexed_name_header(1, authority.as_bytes(), out);
    push_indexed_name_header(4, path.as_bytes(), out);
    push_indexed_name_header(31, b"application/grpc", out);
    push_literal_header(b"te", b"trailers", out);
    push_literal_header(b"user-agent", b"nexusai-grpc/1", out);
}

fn push_indexed_name_header(index: usize, value: &[u8], out: &mut Vec<u8>) {
    push_hpack_int(index, 6, 0x40, out);
    push_hpack_string(value, out);
}

fn push_literal_header(name: &[u8], value: &[u8], out: &mut Vec<u8>) {
    out.push(0x00);
    push_hpack_string(name, out);
    push_hpack_string(value, out);
}

fn push_hpack_string(value: &[u8], out: &mut Vec<u8>) {
    push_hpack_int(value.len(), 7, 0x00, out);
    out.extend_from_slice(value);
}

fn push_hpack_int(mut value: usize, prefix_bits: u8, prefix_mask: u8, out: &mut Vec<u8>) {
    let max_prefix = (1usize << prefix_bits) - 1;
    if value < max_prefix {
        out.push(prefix_mask | value as u8);
        return;
    }

    out.push(prefix_mask | max_prefix as u8);
    value -= max_prefix;
    while value >= 128 {
        out.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn handle_one_frame(
    data: &[u8],
    resp: &mut ResponseState,
    pending_tx: &mut Vec<u8>,
) -> Result<Option<usize>, GrpcClientError> {
    if data.len() < 9 {
        return Ok(None);
    }

    let len = ((data[0] as usize) << 16) | ((data[1] as usize) << 8) | data[2] as usize;
    let total = 9 + len;
    if data.len() < total {
        return Ok(None);
    }

    let frame_type = data[3];
    let flags = data[4];
    let stream_id = u32::from_be_bytes([data[5] & 0x7f, data[6], data[7], data[8]]);
    let payload = &data[9..total];

    match frame_type {
        FRAME_SETTINGS if flags & FLAG_ACK == 0 => {
            encode_frame(FRAME_SETTINGS, FLAG_ACK, 0, &[], pending_tx);
        }
        FRAME_HEADERS if stream_id != 0 => {
            decode_response_headers(payload, resp)?;
            if flags & FLAG_END_STREAM != 0 {
                resp.end_stream = true;
            }
        }
        FRAME_DATA if stream_id != 0 => {
            bounded_extend(&mut resp.body, payload)?;
            if flags & FLAG_END_STREAM != 0 {
                resp.end_stream = true;
            }
        }
        FRAME_PING if flags & FLAG_ACK == 0 => {
            encode_frame(FRAME_PING, FLAG_ACK, 0, payload, pending_tx);
        }
        FRAME_GOAWAY => return Err(GrpcClientError::Protocol),
        _ => {}
    }

    Ok(Some(total))
}

fn decode_response_headers(
    payload: &[u8],
    resp: &mut ResponseState,
) -> Result<(), GrpcClientError> {
    let mut pos = 0usize;
    while pos < payload.len() {
        let b = payload[pos];
        if b & 0x80 != 0 {
            let (index, consumed) = decode_hpack_int(&payload[pos..], 7)?;
            pos += consumed;
            match index {
                8 => resp.http_status = Some(200),
                12 => resp.http_status = Some(400),
                13 => resp.http_status = Some(404),
                14 => resp.http_status = Some(500),
                _ => {}
            }
        } else if b & 0x40 != 0 {
            let (name_idx, consumed) = decode_hpack_int(&payload[pos..], 6)?;
            pos += consumed;
            if name_idx > 0 {
                let (val, taken) = decode_hpack_string(&payload[pos..])?;
                pos += taken;
                apply_indexed_name(name_idx, &val, resp);
            } else {
                let (name, nc) = decode_hpack_string(&payload[pos..])?;
                pos += nc;
                let (val, vc) = decode_hpack_string(&payload[pos..])?;
                pos += vc;
                apply_literal_header(&name, &val, resp);
            }
        } else if b & 0xf0 == 0 {
            let (name_idx, consumed) = decode_hpack_int(&payload[pos..], 4)?;
            pos += consumed;
            if name_idx > 0 {
                let (val, taken) = decode_hpack_string(&payload[pos..])?;
                pos += taken;
                apply_indexed_name(name_idx, &val, resp);
            } else {
                let (name, nc) = decode_hpack_string(&payload[pos..])?;
                pos += nc;
                let (val, vc) = decode_hpack_string(&payload[pos..])?;
                pos += vc;
                apply_literal_header(&name, &val, resp);
            }
        } else {
            pos += 1;
        }
    }

    Ok(())
}

fn decode_hpack_int(data: &[u8], prefix_bits: u8) -> Result<(usize, usize), GrpcClientError> {
    // Delegate to the bounded, host-tested leaf decoder.  The previous
    // in-line copy had no shift cap, so a hostile/MITM gRPC server could send
    // a long HPACK continuation run and drive the shift past the integer
    // width → overflow panic → kernel abort.  `kernel::hpack_int` rejects
    // such encodings instead (returns None → Protocol error here).
    crate::kernel::hpack_int::decode_hpack_int(data, u32::from(prefix_bits))
        .ok_or(GrpcClientError::Protocol)
}

fn decode_hpack_string(data: &[u8]) -> Result<(Vec<u8>, usize), GrpcClientError> {
    if data.is_empty() {
        return Err(GrpcClientError::Protocol);
    }
    let (len, used) = decode_hpack_int(data, 7)?;
    let end = used + len;
    if end > data.len() {
        return Err(GrpcClientError::Protocol);
    }
    // Bounded copy: hostile servers can claim an absurd HPACK string length;
    // even though the slice bound check above prevents OOB read, we still
    // must avoid `to_vec()` panicking on allocator failure, and we must not
    // accumulate beyond `GRPC_RESPONSE_MAX` worth of HPACK literal bytes.
    if len > GRPC_RESPONSE_MAX {
        return Err(GrpcClientError::BufferOverflow);
    }
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(len)
        .map_err(|_| GrpcClientError::Oom)?;
    out.extend_from_slice(&data[used..end]);
    Ok((out, end))
}

fn apply_indexed_name(idx: usize, value: &[u8], resp: &mut ResponseState) {
    if idx == 8 {
        resp.http_status = parse_ascii_u16(value);
    }
}

fn apply_literal_header(name: &[u8], value: &[u8], resp: &mut ResponseState) {
    if name == b":status" {
        resp.http_status = parse_ascii_u16(value);
    } else if name == b"grpc-status" {
        resp.grpc_status = parse_ascii_u8(value);
    } else if name == b"grpc-message" {
        resp.grpc_message = Some(core::str::from_utf8(value).unwrap_or("").to_string());
    }
}

fn parse_ascii_u16(value: &[u8]) -> Option<u16> {
    let mut out: u32 = 0;
    for ch in value {
        if !ch.is_ascii_digit() {
            return None;
        }
        out = out.saturating_mul(10).saturating_add(u32::from(ch - b'0'));
        if out > u32::from(u16::MAX) {
            return None;
        }
    }
    Some(out as u16)
}

fn parse_ascii_u8(value: &[u8]) -> Option<u8> {
    let mut out: u16 = 0;
    for ch in value {
        if !ch.is_ascii_digit() {
            return None;
        }
        out = out.saturating_mul(10).saturating_add(u16::from(ch - b'0'));
        if out > u16::from(u8::MAX) {
            return None;
        }
    }
    Some(out as u8)
}
