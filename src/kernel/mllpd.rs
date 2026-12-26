// MLLPD — TLS-only MLLP listener for inbound HL7 v2.x messages.
//
// ═══════════════════════════════════════════════════════════════════════════════
// COMPLIANCE
// ═══════════════════════════════════════════════════════════════════════════════
//
// HIPAA §164.312
//   (e)(1)   – Transmission security.  Plaintext MLLP is ARCHITECTURALLY
//              IMPOSSIBLE on this listener: the socket only ever speaks TLS
//              1.3 records — there is no code path that accepts or emits
//              cleartext HL7.  The `mllp::require_tls_in_hipaa()` plaintext
//              gate can therefore never be violated here; see init() for how
//              that gate is consumed.
//   (a)(1)   – Access control (mTLS client certificate required; no
//              unauthenticated application data is ever processed).
//   (b)      – Audit controls (accept/deny/close, message-received and
//              ACK-sent events; message metadata only, never payload).
//
// IEC 62443-4-2
//   CR 1.1   – Identification and authentication (mTLS, cert-revocation sweep)
//   CR 3.1   – Communication integrity (TLS 1.3 + AEAD)
//   CR 4.1   – Information confidentiality (ChaCha20-Poly1305)
//   CR 7.1   – DoS protection (per-IP conn cap, decoder 4 MiB frame cap,
//              idle timeout — inherited from mllp.rs / this module)
//
// FDA Pre-Market Cybersecurity Guidance (2023) §V.B.4 / §V.B.8.
//
// ═══════════════════════════════════════════════════════════════════════════════
// TRANSPORT STACK
// ═══════════════════════════════════════════════════════════════════════════════
//
//   Application    →  HL7 v2.x MSH parse + ACK (hl7.rs / mllp.rs)
//   Framing        →  MLLP SB/EB/CR (mllp.rs MllpDecoder)
//   Transport      →  TLS 1.3 (tls.rs) — mandatory, mutual
//   Network        →  TCP/IP (net.rs), port 2575 (IANA-assigned for HL7 MLLP)
//
// ═══════════════════════════════════════════════════════════════════════════════
// ACK POLICY (documented per UCF AC-014 / SOC2 CC7.2 — keep in sync with the
// compliance cross-walk when changed)
// ═══════════════════════════════════════════════════════════════════════════════
//
//   - parse_msh OK          → MSA-1 AA, MSA-3 = fixed "Message accepted".
//   - parse_msh Err(_)      → MSA-1 AE, MSA-3 = fixed "Message parse error".
//     MSA-3 is NEVER populated from parser detail or payload bytes — the
//     mllp::AckParams PHI warning applies: anything derived from the inbound
//     message could echo PHI into the ACK channel.  The content-free error
//     class (msh-missing, truncated, …) goes to the LOCAL audit log only.
//     On AE the ACK's MSH-5/MSH-6/MSA-2 are empty: without a parsed MSH we
//     cannot swap sender/receiver, and guessing would mis-route the NACK.
//   - MllpDecoder::feed Err(Oom) → close connection + security audit.  Oom
//     means heap exhaustion; keeping the socket would let a slow-loris peer
//     hold 4 MiB of decoder buffer per connection.  (feed() currently has no
//     other error variant — bytes preceding the next SB and oversized frames
//     are dropped inside the decoder by design; there is nothing to NACK
//     until a full SB..EB+CR frame exists.)
//   - mllp_wrap Err(Oom) while framing an ACK → close connection + security
//     audit, same heap-pressure reasoning.  Oversize is unreachable (the ACK
//     is ~200 bytes) and treated as Oom defensively.
//   - MESSAGE CHANNEL (2026-12-06, `mllp.open()` from device Python; pure
//     decision table `med_chan::mllp_plan`).  With NO reader attached every
//     rule above is unchanged, byte for byte.  With a reader attached and
//     parse_msh OK:
//       · the ACK is HELD; MSA-1 AA / "Message accepted" is sent when the
//         script takes the message (`recv`), so AA then means "a script has
//         it" — never "queued".
//       · not taken within med_chan::ACK_HOLD_MS (5 s), or the reader closes
//         or the script ends first → MSA-1 AE, MSA-3 = fixed "Receiver busy";
//         the held message is zeroed.  Original-mode senders retry.
//       · larger than med_chan::MLLP_RECV_MAX (4 MiB) → MSA-1 AR, MSA-3 =
//         fixed "Message too large" (permanent; the sender must not retry).
//       · MSH-9 message code ACK (the peer answering a script-originated
//         message) → delivered to the script, NOTHING is sent back (an ACK
//         for an ACK would loop between two such endpoints).
//     Both held ACKs are built at arrival, so the clock-unset and heap-
//     pressure close-without-ACK branches run exactly as before.  The two
//     new MSA-3 texts are fixed literals under the same PHI rule as the
//     existing two.  While a message is held no further frame is taken from
//     that connection's decoder.
//   - TYPED PROCESSING (2026-12-12; pure leaves `hl7_msg` + `hl7_store`).
//     Applies only when parse_msh is OK and NO reader is attached, and only
//     to the MSH-9 types `hl7_msg::Kind` names (ADT^A01/A02/A03/A04/A06/A07/
//     A08/A11/A12/A13, ORM^O01, OML^O21, OMG^O19, OMI^O23, ORU^R01/R30/R31/
//     R32).  Every other message type: AA with MSA-3 = fixed "Message type
//     not processed", nothing kept, counted (`not_processed=`).  With a
//     reader attached the script owns the message and the channel rules
//     above run byte for byte as before — nothing is typed, nothing is kept.
//       · typed parse OK → the record goes into the in-RAM census / order /
//         result store and the answer is MSA-1 AA "Message accepted".  The
//         record is stored only once the ACK is built, so the clock-unset
//         and heap-pressure close-without-ACK branches keep nothing (the
//         sender retries; a kept copy would then be a duplicate).
//       · a processed message whose MSH-3 + MSH-4 + MSH-10 equal one of the
//         last `hl7_store::SEEN_MAX` (32) stored messages is a sender retry:
//         AA "Message accepted" again, nothing stored again, counted
//         (`duplicates=` in `medical hl7 status`).  An empty MSH-10 is
//         never treated as a repeat.
//       · malformed for its type → MSA-1 AE with one of the fixed texts
//         "Invalid encoding characters", "Required segment missing",
//         "Required field missing", "Invalid field value", "Receiver busy"
//         (heap).
//       · over a documented cap → MSA-1 AR "Message exceeds limits"
//         (permanent: the same bytes will never fit).
//     The texts are literals in `hl7_msg::Hl7MsgError::ack`, under the same
//     PHI rule as the four above; MSH-5/MSH-6/MSA-2 are filled as for AA
//     (the MSH parsed).  The refusal class goes to the LOCAL log only.
//     Nothing of PID/PV1/OBR/OBX reaches a log, the audit chain or the
//     interaction log: the records live in `RECORDS` (RAM) and are shown
//     only by `medical hl7 census|orders|results` on the local console.
//   - MLLP is lock-step per the HL7 MLLP spec (one outstanding message per
//     connection), but senders exist that do not wait.  Every message is
//     answered, in order (2026-12-22): one is taken only while its ACK fits
//     the TLS tx queue, and nothing more is read from a connection while a
//     complete message waits, so the sender is held by its TCP window.

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG};
use crate::kernel::crypto::crc32;
use crate::kernel::{
    hl7, hl7_msg, hl7_store, logging, med_chan, metrics, mllp, net, session, tls, wallclock,
};
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

// ── Configuration ───────────────────────────────────────────────────────────

/// IANA-assigned TCP port for HL7 MLLP.
pub const MLLP_PORT: u16 = 2575;

/// Maximum concurrent MLLP connections (matches the TCP layer's conn table).
const MAX_MLLP_CONNS: usize = net::MAX_TCP_CONNS;

/// Maximum connections from a single source IP.  With MAX_MLLP_CONNS=4 a
/// single misbehaving interface engine cannot exhaust all slots.
const MAX_CONNS_PER_SOURCE_IP: usize = 2;

/// Idle timeout in poll cycles (~60 s at the ~50 Hz service poll rate).
/// Longer than https.rs's 10 s: hospital interface engines hold MLLP
/// connections open between messages for minutes at a time, and aggressive
/// reaping would churn mTLS handshakes.  The decoder's 4 MiB cap, not this
/// timer, is the slow-loris memory bound.
const IDLE_TIMEOUT_POLLS: u32 = 3000;

/// MSH-3/MSH-4 identity this listener stamps onto ACKs.
const MLLPD_SENDING_APP: &str = "NEXUSAI-MLLPD";
const MLLPD_SENDING_FACILITY: &str = "NEXUSAI";

/// Fixed, audit-approved MSA-3 texts.  NEVER replace with parser detail or
/// payload-derived strings (see mllp::AckParams PHI warning).
const ACK_TEXT_ACCEPT: &str = "Message accepted";
/// AA for a message type the device does not process: the sender learns that
/// nothing was kept (2026-12-23; it read "Message accepted" before).
const ACK_TEXT_NOT_PROCESSED: &str = "Message type not processed";
const ACK_TEXT_PARSE_ERROR: &str = "Message parse error";
/// 2026-12-06 (message channels): a reader is attached but did not take the
/// message within `med_chan::ACK_HOLD_MS`, or closed first.  Sent with AE so
/// an original-mode sender retries.
const ACK_TEXT_BUSY: &str = "Receiver busy";
/// 2026-12-06: a reader is attached and the message exceeds
/// `med_chan::MLLP_RECV_MAX`; since 2026-12-22 also any message over
/// `mllp::MLLP_MAX_MESSAGE_BYTES`.  Sent with AR (permanent) so the sender does
/// not retry forever.
const ACK_TEXT_TOO_LARGE: &str = "Message too large";

// One size limit for senders, whether or not a script is attached (2026-12-25).
const _: () = assert!(med_chan::MLLP_RECV_MAX == mllp::MLLP_MAX_MESSAGE_BYTES);

/// TLS transmit-buffer bytes the outbound drain always leaves free, so a
/// kernel ACK (~200 bytes + record overhead) can never overflow `tx_buf`
/// behind a script's large send — `tls::queue_record_bytes` fails the
/// session closed on overflow.
const ACK_TX_RESERVE: usize = 1024;

/// Unread plaintext above which no more ciphertext is fed to TLS.  One
/// 512-byte feed completes at most one full record plus records that lie
/// wholly inside it.
const RX_FEED_LIMIT: usize = tls::RX_HARD_CAP - 16_384 - 512;

/// A script holds the MLLP channel open (`med_chan_svc::open`).  While
/// false this listener behaves byte-for-byte as it did before channels
/// existed.  Written from the FFI path, read from the pump — same
/// cooperative thread; atomic only so no `static mut` is added.
static READER: AtomicBool = AtomicBool::new(false);

/// What the device keeps of typed messages (2026-12-12): census, recent
/// orders, recent results.  RAM only — never EFS2, never a log.  Touched
/// from the pump (`handle_mllp_frame`) and the console verb, both on the
/// cooperative main thread; `try_lock` anyway so neither can ever wait on
/// the other.
static RECORDS: spin::Mutex<hl7_store::Store> = spin::Mutex::new(hl7_store::Store::new());

// ── Per-Connection State ────────────────────────────────────────────────────

struct MllpConn {
    active: bool,
    /// `net::TcpConn::accepted` of the connection this session is for.
    tcp_serial: u32,
    conn_idx: usize,
    tls: tls::TlsSession,
    session: session::SessionBinding,
    /// Streaming SB/EB/CR framing decoder (4 MiB cap; Oom → close).
    decoder: mllp::MllpDecoder,
    idle_polls: u32,
    /// IPv4 source address of the remote peer (per-IP limit enforcement).
    src_ip: [u8; 4],
    /// Slot generation (2026-12-06): bumped on every reset so a script's
    /// `ConnId` for a peer that left never addresses the next peer here.
    gen: u32,
    /// Message whose ACK is held until a script takes it.
    hold: med_chan::HoldSlot,
    /// Script-originated message draining into TLS across polls.
    out: med_chan::OutBuf,
    /// Lock-step for script-originated messages.
    gate: med_chan::SendGate,
}

impl MllpConn {
    const fn new() -> Self {
        Self {
            active: false,
            conn_idx: 0,
            tcp_serial: 0,
            tls: tls::TlsSession::empty(),
            session: session::SessionBinding::new(),
            decoder: mllp::MllpDecoder::new(),
            idle_polls: 0,
            src_ip: [0; 4],
            gen: 0,
            hold: med_chan::HoldSlot::new(),
            out: med_chan::OutBuf::new(),
            gate: med_chan::SendGate::new(),
        }
    }

    fn reset(&mut self) {
        self.active = false;
        self.tls.reset();
        self.session.reset();
        self.decoder.reset();
        self.idle_polls = 0;
        self.src_ip = [0; 4];
        self.gen = self.gen.wrapping_add(1);
        self.hold.reset();
        self.out.reset();
        self.gate.reset();
    }
}

// ── Global Server State ─────────────────────────────────────────────────────

struct MllpdServerState {
    running: bool,
    port: u16,
    server: net::TcpServer,
    conns: [MllpConn; MAX_MLLP_CONNS],
}

impl MllpdServerState {
    const fn new() -> Self {
        Self {
            running: false,
            port: MLLP_PORT,
            server: net::TcpServer::new(MLLP_PORT),
            conns: [
                MllpConn::new(),
                MllpConn::new(),
                MllpConn::new(),
                MllpConn::new(),
            ],
        }
    }
}

static mut MLLPD_SERVER: MllpdServerState = MllpdServerState::new();

unsafe fn mllpd_server() -> &'static mut MllpdServerState {
    &mut MLLPD_SERVER
}

// ── Public API ──────────────────────────────────────────────────────────────

/// Initialize the MLLP listener on port 2575.  Returns false when the network
/// stack is unavailable.
///
/// HIPAA gate handling: `mllp::require_tls_in_hipaa()` is the PLAINTEXT
/// prohibition — it returns `Err(HipaaPlaintextBlocked)` whenever HIPAA
/// strict mode is on, regardless of transport (verified mllp.rs:451-463,
/// 2026-09-12).  This listener is TLS-only by construction, so HIPAA-on is
/// the *compliant* case and must not block startup (refusing to start there
/// would self-DoS the default deployment posture).  We therefore consume
/// the gate as a mode probe: `Err(HipaaPlaintextBlocked)` → strict mode
/// active → TLS mandatory → satisfied here, logged for the audit trail.
pub fn init() -> bool {
    if !net::is_up() {
        return false;
    }

    match mllp::require_tls_in_hipaa() {
        Ok(()) => {
            logging::log_network(
                metrics::uptime_ticks(),
                "mllpd",
                "hipaa-mode",
                "plaintext-gate",
                logging::LogOutcome::Info,
                "hipaa-off-tls-still-enforced",
            );
        }
        Err(mllp::MllpError::HipaaPlaintextBlocked) => {
            // Strict HIPAA mode confirmed: TLS is mandatory — and is the only
            // transport this listener implements.  Proceed.
            logging::log_network(
                metrics::uptime_ticks(),
                "mllpd",
                "hipaa-mode",
                "plaintext-gate",
                logging::LogOutcome::Info,
                "hipaa-strict-tls-mandatory",
            );
        }
        Err(_) => {
            // Future gate failure modes default to closed (fail-safe).
            logging::log_network(
                metrics::uptime_ticks(),
                "mllpd",
                "service-init",
                "0.0.0.0:2575",
                logging::LogOutcome::Failure,
                "hipaa-gate-error",
            );
            return false;
        }
    }

    unsafe {
        let s = mllpd_server();
        s.port = MLLP_PORT;
        s.server.listen_port = MLLP_PORT;
        net::register_server(&mut s.server);
        s.running = true;
    }

    logging::log_network(
        metrics::uptime_ticks(),
        "mllpd",
        "service-init",
        "0.0.0.0:2575",
        logging::LogOutcome::Success,
        "tls13-mtls-required",
    );

    true
}

/// Stop the MLLP listener and tear down live connections.
pub fn stop() {
    unsafe {
        let s = mllpd_server();
        s.running = false;
        for i in 0..MAX_MLLP_CONNS {
            if s.conns[i].active {
                net::tcp_close(&mut s.server, s.conns[i].conn_idx);
                s.conns[i].reset();
            }
        }
    }
}

/// True when the listener is registered and accepting (for CLI status).
pub fn is_running() -> bool {
    unsafe { mllpd_server().running }
}

/// Number of currently active (accepted, not-yet-closed) connections.
pub fn active_conn_count() -> usize {
    unsafe { mllpd_server().conns.iter().filter(|c| c.active).count() }
}

/// TCP port the listener is bound to (for CLI status).
pub fn port() -> u16 {
    unsafe { mllpd_server().port }
}

/// Poll the MLLP listener (call periodically from the service task).
pub fn poll() {
    unsafe {
        let s = mllpd_server();
        if !s.running {
            return;
        }

        // ── Accept new connections ──────────────────────────────────────
        for tcp_idx in 0..net::MAX_TCP_CONNS {
            let conn = &s.server.conns[tcp_idx];
            if conn.state != net::TcpState::Established {
                continue;
            }

            // Already assigned to an MLLP slot?
            if s.conns.iter().any(|c| c.active && c.conn_idx == tcp_idx) {
                continue;
            }

            let peer_ip = s.server.conns[tcp_idx].remote_ip;

            // Per-IP connection limit.
            let ip_count = s
                .conns
                .iter()
                .filter(|c| c.active && c.src_ip == peer_ip)
                .count();
            if ip_count >= MAX_CONNS_PER_SOURCE_IP {
                net::tcp_close(&mut s.server, tcp_idx);
                logging::log_network(
                    metrics::uptime_ticks(),
                    "mllpd",
                    "connection-rejected",
                    "per-ip-limit",
                    logging::LogOutcome::Denied,
                    "too-many-connections-from-ip",
                );
                continue;
            }

            let Some(slot) = s.conns.iter().position(|c| !c.active) else {
                net::tcp_close(&mut s.server, tcp_idx);
                logging::log_network(
                    metrics::uptime_ticks(),
                    "mllpd",
                    "connection-rejected",
                    "capacity",
                    logging::LogOutcome::Denied,
                    "max-connections-reached",
                );
                continue;
            };

            s.conns[slot].active = true;
            s.conns[slot].conn_idx = tcp_idx;
            s.conns[slot].tcp_serial = s.server.conns[tcp_idx].accepted;
            s.conns[slot].src_ip = peer_ip;
            s.conns[slot].tls.reset();

            logging::log_network(
                metrics::uptime_ticks(),
                "mllpd",
                "connection-accepted",
                "tcp-session",
                logging::LogOutcome::Success,
                "tls-handshake-pending",
            );
        }

        // ── Service active connections ──────────────────────────────────
        for ci in 0..MAX_MLLP_CONNS {
            if !s.conns[ci].active {
                continue;
            }
            service_conn(s, ci);
        }
    }
}

// ── Per-connection service ──────────────────────────────────────────────────

unsafe fn service_conn(s: &mut MllpdServerState, ci: usize) {
    let tcp_idx = s.conns[ci].conn_idx;

    // TCP session gone (FIN/RST or layer-3 teardown)?
    if !s.server.conns[tcp_idx].is_live(s.conns[ci].tcp_serial) {
        s.conns[ci].reset();
        return;
    }

    // ── RX pump: TCP → TLS record processor (feed_data reassembles records
    // across pops; see tls.rs note of 2026-09-13). ────────────────────────
    // Stop while one more feed could still pass RX_HARD_CAP: the TCP ring
    // holds 512 KiB, and a fast sender's backlog ended the session with a
    // fatal internal_error (QEMU, 2026-12-22).  The rest waits in the ring for
    // the next poll, after the plaintext below has been read.
    while s.server.conns[tcp_idx].rx_available() > 0 && s.conns[ci].tls.rx_len <= RX_FEED_LIMIT {
        let mut buf = [0u8; 512];
        let n = s.server.conns[tcp_idx].rx_pop(&mut buf);
        if n > 0 {
            s.conns[ci].tls.feed_data(&buf[..n]);
            s.conns[ci].idle_polls = 0;
        } else {
            break;
        }
    }

    // ── TX flush: TLS ciphertext → TCP ──────────────────────────────────
    if s.conns[ci].tls.tx_len > 0 {
        let n = s.server.conns[tcp_idx].tx_push(&s.conns[ci].tls.tx_buf[..s.conns[ci].tls.tx_len]);
        if n > 0 {
            let tls_session = &mut s.conns[ci].tls;
            let remaining = tls_session.tx_len - n;
            if remaining > 0 {
                tls_session.tx_buf.copy_within(n..tls_session.tx_len, 0);
            }
            tls_session.tx_len = remaining;
        }
    }

    // ── Revocation sweep: terminate live sessions whose mTLS identity is
    //    now revoked (same sweep as https.rs / grpc.rs). ─────────────────
    if s.conns[ci].tls.state == tls::TlsState::Established && s.conns[ci].tls.client_cert_verified {
        // 2026-12-01: legacy revoke table + trust-bundle client policy.
        if tls::session_is_revoked(&s.conns[ci].tls) {
            net::tcp_close(&mut s.server, tcp_idx);
            s.conns[ci].reset();
            logging::log_security(
                metrics::uptime_ticks(),
                "mllpd",
                "session-revoked",
                "mtls-identity",
                logging::LogOutcome::Denied,
                "session-terminated-revoked-cert",
            );
            return;
        }
    }

    // ── mTLS mandatory gate ─────────────────────────────────────────────
    //
    // The TLS handshake does NOT reject absent/unpinned client certificates
    // (documented in tls.rs); the application layer must refuse them.  For
    // PHI-bearing MLLP there is no anonymous mode — an established session
    // without a verified client certificate is denied and closed before any
    // application data is touched (HIPAA §164.312(a)(1) / (d)).
    if s.conns[ci].tls.state == tls::TlsState::Established && !s.conns[ci].tls.client_cert_verified
    {
        net::tcp_close(&mut s.server, tcp_idx);
        s.conns[ci].reset();
        logging::log_auth(
            metrics::uptime_ticks(),
            "mllpd",
            "access-denied",
            "mllp:2575",
            logging::LogOutcome::Denied,
            "client-cert-required",
        );
        audit_mllp_event(
            AuditAction::AuthFailure,
            "mllp_connection",
            AuditResult::Denied,
        );
        return;
    }

    // ── Zero-trust session binding for the verified mTLS identity ───────
    //
    // Bind once at handshake completion and fail closed if the identity
    // drifts mid-session.  Unlike https.rs there is no RBAC dispatch behind
    // this listener (the only operation is "receive message, send ACK"), so
    // no auth::session token is minted — the binding exists purely to pin
    // the connection to the handshake identity.
    if s.conns[ci].tls.state == tls::TlsState::Established && s.conns[ci].tls.client_cert_verified {
        let id_len = s.conns[ci].tls.client_identity_len;
        if id_len > 0 && id_len <= session::MAX_IDENTITY_BYTES {
            let mut peer_id = [0u8; session::MAX_IDENTITY_BYTES];
            peer_id[..id_len].copy_from_slice(&s.conns[ci].tls.client_identity[..id_len]);
            if !s.conns[ci].session.is_bound() {
                if s.conns[ci]
                    .session
                    .bind(&peer_id[..id_len], metrics::uptime_ticks())
                {
                    logging::log_security(
                        metrics::uptime_ticks(),
                        "mllpd",
                        "session-bound",
                        "mtls-identity",
                        logging::LogOutcome::Success,
                        "identity-bound-to-session",
                    );
                }
            } else if !s.conns[ci].session.matches(&peer_id[..id_len]) {
                net::tcp_close(&mut s.server, tcp_idx);
                s.conns[ci].reset();
                logging::log_security(
                    metrics::uptime_ticks(),
                    "mllpd",
                    "session-invalidated",
                    "mtls-identity",
                    logging::LogOutcome::Denied,
                    "session-identity-mismatch",
                );
                return;
            }
        }
    }

    // ── Application data: TLS plaintext → MLLP decoder → ACK ────────────
    //
    // Only serviced for fully established + verified sessions; the mTLS
    // gate above closes everything else first (defense in depth).
    if s.conns[ci].tls.state == tls::TlsState::Established && s.conns[ci].tls.client_cert_verified {
        // ── Message channel (2026-12-06) ────────────────────────────────
        // A held message nobody took in time: the sender gets AE "Receiver
        // busy" and retries; the message is zeroed inside `expire`.
        //
        // STREAM INTEGRITY (security review 2026-12-06): a script message is
        // fed to TLS in chunks across polls.  Until its last chunk is queued
        // (`out.is_idle()`), the kernel puts NOTHING of its own on this
        // connection — no expiry ACK here, no AA in `chan_recv`, and no new
        // frame is taken (which would be ACKed) — or a kernel ACK would land
        // inside the script's MLLP frame.
        if s.conns[ci].out.is_idle() {
            if let med_chan::HoldEvent::SendAck(ack) =
                s.conns[ci].hold.expire(wallclock::monotonic_ms())
            {
                send_held_ack(s, ci, &ack, "AE", "receiver-busy-timeout");
            }
        }
        // One chunk of a script-originated message per poll (the TX flush
        // above empties `tx_buf` between polls).
        {
            let c = &mut s.conns[ci];
            let space = c.tls.tx_space().saturating_sub(ACK_TX_RESERVE);
            if let Some(chunk) = c.out.next_chunk(space) {
                let n = chunk.len();
                c.tls.send_app_data(chunk);
                c.out.advance(n);
            }
        }
        // Frames that waited in the decoder behind a hold.
        if !drain_frames(s, ci) {
            return;
        }

        let mut app_buf = [0u8; 1024];
        loop {
            // A message `drain_frames` could not take yet: read no further.
            if s.conns[ci].decoder.has_message() {
                break;
            }
            let n = s.conns[ci].tls.read_app_data(&mut app_buf);
            if n == 0 {
                break;
            }
            s.conns[ci].idle_polls = 0;
            if s.conns[ci].decoder.feed(&app_buf[..n]).is_err() {
                // MllpError::Oom — the decoder already soft-reset itself.
                // Heap exhaustion under a network-controlled input is a
                // security event; close the offending connection.  A reset,
                // not a FIN: the sender is still in the middle of the message
                // and must learn at once that it will not be answered.
                net::tcp_abort(&mut s.server, tcp_idx);
                s.conns[ci].reset();
                logging::log_security(
                    metrics::uptime_ticks(),
                    "mllpd",
                    "decoder-oom",
                    "mllp-decoder",
                    logging::LogOutcome::Denied,
                    "connection-closed-heap-pressure",
                );
                audit_mllp_event(AuditAction::NetDeny, "mllp_decoder", AuditResult::Denied);
                return;
            }

            // Drain every complete frame assembled by this feed.
            if !drain_frames(s, ci) {
                // ACK framing hit OOM — connection already closed inside.
                return;
            }
        }
    }

    // ── Idle timeout ────────────────────────────────────────────────────
    s.conns[ci].idle_polls += 1;
    if s.conns[ci].idle_polls > IDLE_TIMEOUT_POLLS {
        net::tcp_close(&mut s.server, tcp_idx);
        s.conns[ci].reset();
        logging::log_network(
            metrics::uptime_ticks(),
            "mllpd",
            "connection-timeout",
            "idle",
            logging::LogOutcome::Info,
            "session-timeout",
        );
    }
}

// ── MLLP frame handling ─────────────────────────────────────────────────────

/// Process one complete HL7 message: parse MSH, audit, build + queue ACK.
///
/// Returns false only when the connection was torn down internally (ACK
/// framing OOM) and the caller must stop touching the slot.
///
/// `too_large`: over the decoder's 4 MiB limit, `frame` is only its first
/// bytes (the MSH segment); refused with AR whoever is listening.
///
/// `frame` is owned and MOVES into the held message: a copy would be a second
/// allocation of up to 4 MiB that cannot fail softly, so a client could panic
/// the kernel under heap pressure (security review 2026-12-25).  Growth in the
/// decoder is fallible and closes the connection.
unsafe fn handle_mllp_frame(
    s: &mut MllpdServerState,
    ci: usize,
    frame: Vec<u8>,
    too_large: bool,
) -> bool {
    let tick = metrics::uptime_ticks();

    // `parsed` must outlive the &str borrows taken from its fields below —
    // match on a reference so the ParsedMsh is not dropped at the arm end.
    let parsed = hl7::parse_msh(&frame);
    let parse_ok = parsed.is_ok();
    if let Err(e) = &parsed {
        // Content-free error class to the LOCAL audit log only —
        // never into the ACK (PHI echo channel).
        logging::log_security(
            tick,
            "mllpd",
            "message-parse-denied",
            parse_err_reason(*e),
            logging::LogOutcome::Denied,
            "nack-ae",
        );
    }
    let (ack_code, ack_text, ctrl_id, recv_app, recv_fac) = match &parsed {
        Ok(msh) => (
            mllp::AckCode::ApplicationAccept,
            ACK_TEXT_ACCEPT,
            // Non-UTF-8 sender fields are echoed as empty rather than
            // lossy-decoded (see hl7::MshField::as_str contract).
            msh.control_id.as_str().unwrap_or(""),
            msh.sending_app.as_str().unwrap_or(""),
            msh.sending_facility.as_str().unwrap_or(""),
        ),
        Err(_) => (
            mllp::AckCode::ApplicationError,
            ACK_TEXT_PARSE_ERROR,
            "",
            "",
            "",
        ),
    };

    // Audit: message received.  The control id is message METADATA (a
    // correlation handle assigned by the sender), not PHI payload — it is
    // the one field operators need to reconcile ACKs against sender logs.
    {
        let target: String = if ctrl_id.is_empty() {
            alloc::string::String::from("ctrl=<none>")
        } else {
            alloc::format!("ctrl={}", ctrl_id)
        };
        logging::log_network(
            tick,
            "mllpd",
            "message-received",
            &target,
            if parse_ok {
                logging::LogOutcome::Success
            } else {
                logging::LogOutcome::Denied
            },
            if parse_ok {
                "msh-parsed"
            } else {
                "msh-parse-failed"
            },
        );
        audit_mllp_event(
            AuditAction::DataRead,
            "mllp_message",
            if parse_ok {
                AuditResult::Success
            } else {
                AuditResult::Denied
            },
        );
    }

    // ── What to do with it (2026-12-06, message channels) ───────────────
    // No reader attached → AckNow → the path below is the pre-channel
    // behaviour, unchanged.
    let reader = READER.load(Ordering::Acquire);
    let is_ack = matches!(
        &parsed,
        Ok(m) if med_chan::msh9_is_ack(m.message_type.as_str().unwrap_or(""))
    );
    let plan = med_chan::mllp_plan(
        parse_ok,
        reader,
        frame.len(),
        is_ack,
        !s.conns[ci].gate.may_send(),
        med_chan::MLLP_RECV_MAX,
    );

    let plan = if too_large {
        med_chan::MllpPlan::RefuseTooLarge
    } else {
        plan
    };

    match plan {
        med_chan::MllpPlan::AckNow => {
            // ── Typed processing (2026-12-12) ───────────────────────────
            // Only without a reader: with one attached this arm is reached
            // for parse failures alone, and the script owns good messages.
            let mut ack_code = ack_code;
            let mut ack_text = ack_text;
            let mut ack_label = if parse_ok { "AA" } else { "AE" };
            let mut typed: Option<hl7_msg::Typed> = None;
            if parse_ok && !reader {
                match hl7_msg::parse(&frame) {
                    Ok(Some(t)) => typed = Some(t),
                    Ok(None) => {
                        // Still AA: AR can make an interface engine stop
                        // the whole queue.  The text and the count say it.
                        ack_text = ACK_TEXT_NOT_PROCESSED;
                        if let Some(mut r) = RECORDS.try_lock() {
                            r.note_not_processed();
                        }
                    }
                    Err(e) => {
                        let (class, text) = e.ack();
                        ack_text = text;
                        (ack_code, ack_label) = match class {
                            hl7_msg::Refusal::Error => (mllp::AckCode::ApplicationError, "AE"),
                            hl7_msg::Refusal::Reject => (mllp::AckCode::ApplicationReject, "AR"),
                        };
                        // Content-free class, LOCAL log only (never MSA-3).
                        logging::log_security(
                            tick,
                            "mllpd",
                            "message-refused",
                            e.reason(),
                            logging::LogOutcome::Denied,
                            if class == hl7_msg::Refusal::Reject {
                                "nack-ar"
                            } else {
                                "nack-ae"
                            },
                        );
                        audit_mllp_event(
                            AuditAction::DataRead,
                            "mllp_message_refused",
                            AuditResult::Denied,
                        );
                    }
                }
            }
            let Some(framed) =
                framed_ack(s, ci, tick, recv_app, recv_fac, ctrl_id, ack_code, ack_text)
            else {
                return false;
            };
            // Keep the record only now that its ACK exists (see ACK POLICY).
            if let Some(t) = typed {
                let label = t.label();
                // A sender that lost our ACK repeats the message under the
                // same MSH-3/MSH-4/MSH-10: answered AA again, stored once
                // (`hl7_store::MsgKey`; never logged).  The key starts with
                // this connection's verified certificate, so only the SAME
                // client can repeat a message.
                let peer = conn_peer(s, ci);
                let key = match &parsed {
                    Ok(m) => hl7_store::MsgKey::new(
                        &peer,
                        m.sending_app.as_bytes(),
                        m.sending_facility.as_bytes(),
                        m.control_id.as_bytes(),
                    ),
                    Err(_) => None,
                };
                let from = hl7_msg::source(&frame, wallclock::now_unix_secs());
                // An app that asked for FHIR notices learns which resources
                // this message changed (`fhir.open()`, 2026-12-23).
                #[cfg(feature = "fhir-r4")]
                let mut notice = None;
                let kept = match RECORDS.try_lock() {
                    Some(mut r) => {
                        #[cfg(feature = "fhir-r4")]
                        let was =
                            super::med_chan_svc::wants_notices(super::med_chan_svc::Kind::Mllp)
                                .then(|| super::fhir_uscore::before(&r));
                        let new = r
                            .apply_once(t, key, wallclock::monotonic_ms(), from)
                            .is_some();
                        #[cfg(feature = "fhir-r4")]
                        if let Some(was) = was {
                            notice = super::fhir_uscore::changes_since(&was, &r);
                        }
                        Some(new)
                    }
                    // Unreachable on the cooperative thread; the record is
                    // dropped (zeroed), the message is still acknowledged
                    // as before this store existed.
                    None => None,
                };
                #[cfg(feature = "fhir-r4")]
                if let Some(data) = notice {
                    let _ = super::med_chan_svc::offer(
                        super::med_chan_svc::Kind::Fhir,
                        med_chan::Msg {
                            conn: conn_id(s, ci),
                            peer,
                            data,
                        },
                    );
                }
                logging::log_network(
                    tick,
                    "mllpd",
                    "message-processed",
                    label,
                    logging::LogOutcome::Info,
                    match kept {
                        Some(true) => "kept-in-ram",
                        Some(false) => "duplicate-not-kept-again",
                        None => "store-busy-not-kept",
                    },
                );
            }
            // Degraded final review I-2 (2026-11-27): no storage gate needed — MLLP
            // never stores the message; with no reader attached AA has always
            // meant "parsed", not "kept".
            s.conns[ci].tls.send_app_data(&framed);
            logging::log_network(
                tick,
                "mllpd",
                "ack-sent",
                ack_label,
                logging::LogOutcome::Success,
                match ack_code {
                    mllp::AckCode::ApplicationAccept => "application-accept",
                    mllp::AckCode::ApplicationError => "application-error",
                    mllp::AckCode::ApplicationReject => "application-reject",
                },
            );
            true
        }
        med_chan::MllpPlan::RefuseTooLarge => {
            let Some(framed) = framed_ack(
                s,
                ci,
                tick,
                recv_app,
                recv_fac,
                ctrl_id,
                mllp::AckCode::ApplicationReject,
                ACK_TEXT_TOO_LARGE,
            ) else {
                return false;
            };
            s.conns[ci].tls.send_app_data(&framed);
            logging::log_network(
                tick,
                "mllpd",
                "ack-sent",
                "AR",
                logging::LogOutcome::Denied,
                "application-reject-too-large",
            );
            true
        }
        med_chan::MllpPlan::Hold => {
            // Build BOTH ACKs now: the clock-unset / heap-pressure branches
            // in `framed_ack` close the connection without acknowledging,
            // exactly as they always did, before anything is held.
            let Some(ack_ok) = framed_ack(
                s,
                ci,
                tick,
                recv_app,
                recv_fac,
                ctrl_id,
                mllp::AckCode::ApplicationAccept,
                ACK_TEXT_ACCEPT,
            ) else {
                return false;
            };
            let Some(ack_busy) = framed_ack(
                s,
                ci,
                tick,
                recv_app,
                recv_fac,
                ctrl_id,
                mllp::AckCode::ApplicationError,
                ACK_TEXT_BUSY,
            ) else {
                return false;
            };
            let msg = med_chan::Msg {
                conn: conn_id(s, ci),
                peer: conn_peer(s, ci),
                data: frame,
            };
            s.conns[ci].hold.arm(med_chan::Hold {
                msg,
                ack_ok,
                ack_busy,
                deadline_ms: wallclock::monotonic_ms().saturating_add(med_chan::ACK_HOLD_MS),
            });
            logging::log_network(
                tick,
                "mllpd",
                "message-held",
                "reader-attached",
                logging::LogOutcome::Info,
                "ack-pending-reader",
            );
            true
        }
        med_chan::MllpPlan::DropAck => {
            // Final review I-1 (2026-12-06): the peer's ACK for a message a
            // script sent before it left.  The next script may send again;
            // nothing goes back (no ACK for an ACK) and nobody is there to
            // read it.  Only reachable after a script-originated send, so a
            // connection no script ever sent on is unchanged.
            s.conns[ci].gate.ack_seen();
            logging::log_network(
                tick,
                "mllpd",
                "peer-ack-dropped",
                "no-reader",
                logging::LogOutcome::Info,
                "send-gate-cleared",
            );
            true
        }
        med_chan::MllpPlan::DeliverNoAck => {
            // The peer's ACK for a script-originated message: the script's
            // next send is allowed, the frame is delivered like any other,
            // and nothing is sent back (no ACK for an ACK).
            s.conns[ci].gate.ack_seen();
            let msg = med_chan::Msg {
                conn: conn_id(s, ci),
                peer: conn_peer(s, ci),
                data: frame,
            };
            s.conns[ci].hold.arm(med_chan::Hold {
                msg,
                ack_ok: Vec::new(),
                ack_busy: Vec::new(),
                deadline_ms: wallclock::monotonic_ms().saturating_add(med_chan::ACK_HOLD_MS),
            });
            true
        }
    }
}

/// Build and MLLP-frame one ACK.  `None` means the connection was closed
/// inside (wall clock unset, or heap pressure) and the caller must stop
/// touching the slot.  Factored out of `handle_mllp_frame` 2026-12-06 so the
/// held-ACK path builds its two ACKs through the SAME branches.
#[allow(clippy::too_many_arguments)]
unsafe fn framed_ack(
    s: &mut MllpdServerState,
    ci: usize,
    tick: u64,
    recv_app: &str,
    recv_fac: &str,
    ctrl_id: &str,
    ack_code: mllp::AckCode,
    ack_text: &'static str,
) -> Option<Vec<u8>> {
    // ACK control id: tick-derived, unique per ACK, ≤ 20 chars (HL7 MSH-10
    // length guidance).  Contains no message-derived content.
    let ack_id: String = alloc::format!("MLLPD-{:08X}", tick as u32);
    let ack = match mllp::build_ack(&mllp::AckParams {
        sending_app: MLLPD_SENDING_APP,
        sending_facility: MLLPD_SENDING_FACILITY,
        receiving_app: recv_app,
        recv_facility: recv_fac,
        msg_control_id: &ack_id,
        orig_control_id: ctrl_id,
        ack_code,
        text: Some(ack_text),
    }) {
        Ok(a) => a,
        Err(_) => {
            // Wall clock unset (UCF TIME-001): an ACK must carry a real MSH-7.
            // Close WITHOUT acknowledging — HL7 original-mode senders retry an
            // unacknowledged message, so nothing is lost and nothing is falsely
            // timestamped (medical-protocols-compliance-01).  MED's
            // journal-before-AA redesign must keep this branch.
            let tcp_idx = s.conns[ci].conn_idx;
            net::tcp_close(&mut s.server, tcp_idx);
            s.conns[ci].reset();
            logging::log_security(
                tick,
                "mllpd",
                "ack-clock-unset",
                "mllp",
                logging::LogOutcome::Denied,
                "connection-closed-no-ack",
            );
            return None;
        }
    };

    match mllp::mllp_wrap(&ack) {
        Ok(f) => Some(f),
        Err(_) => {
            // Heap pressure while framing the ACK (Oversize is unreachable
            // for a ~200-byte ACK).  Same close-the-connection policy as
            // decoder OOM.
            let tcp_idx = s.conns[ci].conn_idx;
            net::tcp_close(&mut s.server, tcp_idx);
            s.conns[ci].reset();
            logging::log_security(
                tick,
                "mllpd",
                "ack-frame-oom",
                "mllp-wrap",
                logging::LogOutcome::Denied,
                "connection-closed-heap-pressure",
            );
            None
        }
    }
}

/// Take every complete frame the decoder holds — but none while a message
/// is held for a reader (2026-12-06), and none whose ACK would not fit the
/// TLS tx queue (overflow ends the session).  A sender that does not wait
/// for its ACK finds its next message neither delivered early nor lost.
/// Returns false when the connection was closed inside.
unsafe fn drain_frames(s: &mut MllpdServerState, ci: usize) -> bool {
    // `out.is_idle()`: see STREAM INTEGRITY in `service_conn`.
    while !s.conns[ci].hold.is_pending()
        && s.conns[ci].out.is_idle()
        && s.conns[ci].tls.tx_space() >= ACK_TX_RESERVE
    {
        let decoder = &mut s.conns[ci].decoder;
        let (frame, too_large) = if let Some(m) = decoder.take_message() {
            (m, false)
        } else if let Some(head) = decoder.take_too_large() {
            (head, true)
        } else {
            break;
        };
        if !handle_mllp_frame(s, ci, frame, too_large) {
            return false;
        }
    }
    true
}

/// Queue an ACK that was built when its message arrived.  Empty = the held
/// frame was itself an ACK (`MllpPlan::DeliverNoAck`): nothing is sent.
unsafe fn send_held_ack(
    s: &mut MllpdServerState,
    ci: usize,
    ack: &[u8],
    code: &'static str,
    detail: &'static str,
) {
    if ack.is_empty() {
        return;
    }
    s.conns[ci].tls.send_app_data(ack);
    logging::log_network(
        metrics::uptime_ticks(),
        "mllpd",
        "ack-sent",
        code,
        logging::LogOutcome::Success,
        detail,
    );
}

unsafe fn conn_id(s: &MllpdServerState, ci: usize) -> med_chan::ConnId {
    med_chan::ConnId {
        slot: ci as u8,
        gen: s.conns[ci].gen,
    }
}

/// SHA-256 of the verified client certificate (zeros when the session holds
/// a shorter identity — never the case behind the mTLS gate).
unsafe fn conn_peer(s: &MllpdServerState, ci: usize) -> [u8; med_chan::PEER_LEN] {
    let mut p = [0u8; med_chan::PEER_LEN];
    let t = &s.conns[ci].tls;
    if t.client_identity_len >= med_chan::PEER_LEN {
        p.copy_from_slice(&t.client_identity[..med_chan::PEER_LEN]);
    }
    p
}

/// A connection a script may address: live slot, same generation, TLS
/// established, client certificate verified, identity bound.
unsafe fn chan_ready(
    s: &MllpdServerState,
    conn: med_chan::ConnId,
) -> Result<usize, med_chan::ChanErr> {
    let ci = conn.slot as usize;
    if ci >= MAX_MLLP_CONNS || !s.conns[ci].active || s.conns[ci].gen != conn.gen {
        return Err(med_chan::ChanErr::NoConn);
    }
    let c = &s.conns[ci];
    if c.tls.state != tls::TlsState::Established
        || !c.tls.client_cert_verified
        || !c.session.is_bound()
    {
        return Err(med_chan::ChanErr::NotReady);
    }
    Ok(ci)
}

// ── Message channel entry points (called by med_chan_svc from the Python
//    FFI path — the same cooperative thread as `poll`, never inside it) ────

/// A reader attached or detached.  Detaching answers every held message
/// with AE "Receiver busy" so no sender waits out the hold for nobody.
pub(crate) fn chan_set_reader(on: bool) {
    READER.store(on, Ordering::Release);
    if !on {
        unsafe {
            let s = mllpd_server();
            for ci in 0..MAX_MLLP_CONNS {
                if !s.conns[ci].active {
                    continue;
                }
                // Mid-send (STREAM INTEGRITY): leave the hold; `expire`
                // answers it once the script's message has drained.
                if !s.conns[ci].out.is_idle() {
                    continue;
                }
                if let med_chan::HoldEvent::SendAck(ack) = s.conns[ci].hold.abandon() {
                    send_held_ack(s, ci, &ack, "AE", "receiver-busy-reader-closed");
                }
            }
        }
    }
}

/// The connection whose held message `chan_recv` would hand over next.
unsafe fn chan_oldest(s: &MllpdServerState) -> Option<usize> {
    {
        if !s.running {
            return None;
        }
        let mut best: Option<(usize, u64)> = None;
        for ci in 0..MAX_MLLP_CONNS {
            if !s.conns[ci].active {
                continue;
            }
            let Some(d) = s.conns[ci].hold.deadline_ms() else {
                continue;
            };
            // The AA must fit the transmit buffer NOW (overflow fails the
            // session closed); otherwise leave it for the next call.
            if s.conns[ci].tls.tx_space() < ACK_TX_RESERVE || !s.conns[ci].out.is_idle() {
                continue;
            }
            if best.map_or(true, |(_, bd)| d < bd) {
                best = Some((ci, d));
            }
        }
        best.map(|(ci, _)| ci)
    }
}

/// Length of the message `chan_recv` would return — the FFI allocates the
/// script's buffer first, so an allocation failure happens BEFORE the
/// message is taken and its AA sent (security review 2026-12-06).
pub(crate) fn chan_peek_len() -> Option<usize> {
    unsafe {
        let s = mllpd_server();
        let ci = chan_oldest(s)?;
        s.conns[ci].hold.data_len()
    }
}

/// Hand the oldest held message to the reader and queue its AA.
pub(crate) fn chan_recv() -> Option<med_chan::Msg> {
    unsafe {
        let s = mllpd_server();
        let ci = chan_oldest(s)?;
        let (msg, ack) = s.conns[ci].hold.take()?;
        send_held_ack(s, ci, &ack, "AA", "application-accept-reader-took");
        Some(msg)
    }
}

/// Queue a script-originated HL7 message on a connected peer's session.
pub(crate) fn chan_send(conn: med_chan::ConnId, data: &[u8]) -> Result<(), med_chan::ChanErr> {
    unsafe {
        let s = mllpd_server();
        let ci = chan_ready(s, conn)?;
        if data.is_empty() || data.len() > med_chan::MLLP_SEND_MAX {
            return Err(med_chan::ChanErr::TooLarge);
        }
        if !s.conns[ci].gate.may_send() || !s.conns[ci].out.is_idle() {
            return Err(med_chan::ChanErr::Again);
        }
        let framed = mllp::mllp_wrap(data).map_err(|_| med_chan::ChanErr::TooLarge)?;
        if !s.conns[ci].out.load(framed) {
            return Err(med_chan::ChanErr::Again);
        }
        s.conns[ci].gate.sent();
        Ok(())
    }
}

/// Connections a script could address right now.
pub(crate) fn chan_peers(out: &mut Vec<(med_chan::ConnId, [u8; med_chan::PEER_LEN])>) {
    unsafe {
        let s = mllpd_server();
        for ci in 0..MAX_MLLP_CONNS {
            let id = conn_id(s, ci);
            if chan_ready(s, id).is_ok() {
                out.push((id, conn_peer(s, ci)));
            }
        }
    }
}

/// Messages currently held for a reader.
pub(crate) fn chan_pending() -> u32 {
    unsafe {
        mllpd_server()
            .conns
            .iter()
            .filter(|c| c.active && c.hold.is_pending())
            .count() as u32
    }
}

// ── Kept records (2026-12-12): console access ───────────────────────────────

/// Which list `records_lines` renders.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RecordView {
    Census,
    Orders,
    Results,
}

/// The kept records for the FHIR patient-data routes (`fhir_uscore_svc`),
/// which have already checked the client's scope.  `None` when the store is
/// busy; the caller answers 503 rather than an empty (and wrong) result.
/// Also read by the DICOM worklist (`dicom_scp`, 2026-12-13), which checks
/// the query grant and the same operator switch first.
/// `medical send` (2026-12-23) checks a patient's identity against it.
#[cfg(any(feature = "fhir-r4", feature = "dicom", feature = "medical-send"))]
pub fn with_records<R>(f: impl FnOnce(&hl7_store::Store) -> R) -> Option<R> {
    RECORDS.try_lock().map(|r| f(&r))
}

/// For a modality's exam reports (`dicom_mpps`), which go next to the orders.
#[cfg(feature = "dicom")]
pub fn with_records_mut<R>(f: impl FnOnce(&mut hl7_store::Store) -> R) -> Option<R> {
    RECORDS.try_lock().map(|mut r| f(&mut r))
}

/// Messages answered from the built-in records since boot, by count; `None`
/// while the records are in use.  A message a script took is not in it.
pub fn received_count() -> Option<u64> {
    let c = RECORDS.try_lock()?.counters();
    Some(
        [
            c.adt,
            c.order_msgs,
            c.result_msgs,
            c.duplicates,
            c.not_processed,
        ]
        .iter()
        .map(|&n| u64::from(n))
        .sum(),
    )
}

/// Counts only — no patient data; safe for `status` and the console log.
pub fn received_status_line() -> String {
    match RECORDS.try_lock() {
        Some(r) => r.received_line(),
        None => String::from("busy"),
    }
}

/// Lists kept and what was dropped, counts only.
pub fn records_status_line() -> String {
    match RECORDS.try_lock() {
        Some(r) => r.status_line(),
        None => String::from("busy"),
    }
}

/// The newest `max` rows of one list, newest last.  PATIENT DATA: the
/// caller prints these on the local wire with the untee'd `write_echo` and
/// nowhere else.
pub fn records_lines(view: RecordView, max: usize) -> Vec<String> {
    let now = wallclock::monotonic_ms();
    let mut out = Vec::new();
    let Some(r) = RECORDS.try_lock() else {
        return out;
    };
    match view {
        RecordView::Census => {
            let mut beds: Vec<&hl7_store::Bed> = r.census().iter().collect();
            beds.sort_by_key(|b| b.updated_ms);
            let skip = beds.len().saturating_sub(max);
            for b in beds.into_iter().skip(skip) {
                out.push(hl7_store::census_line(b, now));
            }
        }
        RecordView::Orders => {
            let skip = r.sizes().1.saturating_sub(max);
            for o in r.orders().skip(skip) {
                out.push(r.order_line(o, now));
            }
            let skip = r.loose_exams().count().saturating_sub(max);
            for e in r.loose_exams().skip(skip) {
                out.push(e.line(now));
            }
        }
        RecordView::Results => {
            let skip = r.sizes().2.saturating_sub(max);
            for x in r.results().skip(skip) {
                out.push(hl7_store::result_line(x, now));
            }
        }
    }
    out
}

/// One kept record handed to `med_py` for a script, with its age in seconds.
pub enum ScriptRow<'a> {
    Bed(&'a hl7_store::Bed, i64),
    /// With what the modality said last about the exam, if anything.
    Order(&'a hl7_store::OrderRow, i64, &'static str),
    Result(&'a hl7_store::ResultRow, i64),
}

/// Every kept record of one view (0 census, 1 orders, 2 results), oldest
/// first, written by `emit` into the reply.  Returns the reply and the row
/// count.  The caller (`med_py::call`) has already checked the script may
/// read them (`med_chan_svc::kept_read_allowed`).
pub fn records_for_script(
    view: u8,
    mut emit: impl FnMut(&mut Vec<u8>, ScriptRow<'_>),
) -> (Vec<u8>, usize) {
    let now = wallclock::monotonic_ms();
    let age = |ms: u64| i64::try_from(now.saturating_sub(ms) / 1000).unwrap_or(i64::MAX);
    let mut out = Vec::new();
    let mut rows = 0usize;
    let Some(r) = RECORDS.try_lock() else {
        return (out, 0);
    };
    match view {
        0 => {
            let mut beds: Vec<&hl7_store::Bed> = r.census().iter().collect();
            beds.sort_by_key(|b| b.updated_ms);
            for b in beds {
                emit(&mut out, ScriptRow::Bed(b, age(b.updated_ms)));
                rows += 1;
            }
        }
        1 => {
            for o in r.orders() {
                let exam = r.exam_of(o).map_or("", |(_, word, _)| word);
                emit(&mut out, ScriptRow::Order(o, age(o.received_ms), exam));
                rows += 1;
            }
        }
        _ => {
            for x in r.results() {
                emit(&mut out, ScriptRow::Result(x, age(x.received_ms)));
                rows += 1;
            }
        }
    }
    (out, rows)
}

/// Forget every kept record (zeroed on drop).  Returns how many went.
pub fn records_clear() -> usize {
    RECORDS.try_lock().map_or(0, |mut r| r.clear())
}

/// Map a parse error to a static, content-free audit reason.  The variant
/// carries no payload bytes by construction (see hl7::Hl7ParseError).
fn parse_err_reason(e: hl7::Hl7ParseError) -> &'static str {
    match e {
        hl7::Hl7ParseError::NotMsh => "msh-missing",
        hl7::Hl7ParseError::BadFieldSeparator => "bad-field-separator",
        hl7::Hl7ParseError::Truncated => "msh-truncated",
        hl7::Hl7ParseError::FieldTooLong => "msh-field-too-long",
        hl7::Hl7ParseError::UnsupportedVersion => "unsupported-version",
    }
}

/// Append to the tamper-evident audit chain.  `data_hash` is a CRC of the
/// fixed resource label only (https.rs pattern) — never of message bytes.
fn audit_mllp_event(action: AuditAction, resource: &'static str, result: AuditResult) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id: 0,
        action,
        resource,
        result,
        data_hash: crc32(resource.as_bytes()),
        prev_entry_hash: [0u8; 32],
    });
}
