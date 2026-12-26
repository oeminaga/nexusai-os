// IEEE11073D — TLS-only ISO/IEEE 11073-20601 manager (responder) listener
// (port 11073).
//
// ═══════════════════════════════════════════════════════════════════════════════
// COMPLIANCE
// ═══════════════════════════════════════════════════════════════════════════════
//
// HIPAA §164.312
//   (e)(1)   – Transmission security.  Plaintext PHD association traffic is
//              ARCHITECTURALLY IMPOSSIBLE on this listener: the socket only
//              ever speaks TLS 1.3 records — there is no code path that
//              accepts or emits cleartext APDUs.  Port 11073 has NO IANA
//              assignment; the 20601-over-TLS/TCP binding is a NexusAI
//              binding (see TRANSPORT DECISION below).
//   (a)(1)   – Access control (mTLS client certificate required; no
//              unauthenticated application data is ever processed).  The
//              AARQ's self-asserted system-id/dev-config-id are NOT an
//              access-control layer — identity is the verified mTLS client
//              certificate (plus revocation sweep); any 20601 agent identity
//              is accepted once the certificate pins.
//   (b)      – Audit controls (association accept/reject/release/abort,
//              event-report receipt).  Measurement values ARE clinical data
//              (PHI): only protocol METADATA — event-type, observation
//              count, object handle — enters logs/audit, never values.
//
// IEC 62443-4-2
//   CR 1.1   – Identification and authentication (mTLS, cert-revocation sweep)
//   CR 3.1   – Communication integrity (TLS 1.3 + AEAD)
//   CR 4.1   – Information confidentiality (ChaCha20-Poly1305)
//   CR 7.1   – DoS protection (per-IP conn cap, 64 KiB+4 B reassembly cap
//              == one maximal APDU, idle timeout)
//
// FDA Pre-Market Cybersecurity Guidance (2023) §V.B.4 / §V.B.8.
//
// ═══════════════════════════════════════════════════════════════════════════════
// TRANSPORT DECISION
// ═══════════════════════════════════════════════════════════════════════════════
//
// ISO/IEEE 11073-20601 defines its optimised exchange protocol (OEP) on top
// of Bluetooth HDP/L2CAP and USB PHDC.  NEITHER transport exists in this
// repo (no HDP data path, no PHDC gadget driver).  The 20601 APDU layer is,
// however, self-delimiting — every APDU is `choice-tag (2) || length (2) ||
// payload` — so it carries verbatim over a reliable byte stream.  NexusAI
// therefore binds 20601 to TCP under TLS 1.3:
//
//   Application    →  20601 APDUs (ieee11073.rs): AARQ/AARE/RLRQ/RLRE/ABRT/PRST
//   Transport      →  TLS 1.3 (tls.rs) — mandatory, mutual
//   Network        →  TCP/IP (net.rs), port 11073 (mnemonic, unassigned)
//
// ═══════════════════════════════════════════════════════════════════════════════
// ASSOCIATION POLICY (documented per UCF AC-014 / SOC2 CC7.2 — keep in sync
// with the compliance cross-walk when changed)
// ═══════════════════════════════════════════════════════════════════════════════
//
//   (Rewritten 2026-12-12 with the wire-format correction in
//   ieee11073.rs: the result codes 3/4/8, the DataApdu choices 0x0100/0x0101
//   and the configuration-report answer below replace invented values.)
//
//   - AARQ parseable, assoc-version 1, data-proto-list offers
//     DATA_PROTO_ID_20601 with MDER:
//       dev-config-id is one the manager knows (the five standard
//       configurations in ieee11073_obs, or the NexusAI compact one)
//         → AARE accepted (result=0);
//       any other dev-config-id → AARE accepted-unknown-config (result=3):
//         the agent sends its configuration report.
//   - Configuration report (MDC_NOTI_CONFIG, confirmed) → RORS carrying a
//     ConfigReportRsp: accepted-config (0) when the reported id is a known
//     configuration, or (2026-12-13) an EXTENDED one (0x4000..=0x7FFF)
//     whose object list `ieee11073_obs::parse_config_report` can decode
//     whole; that layout is kept for the association and its fixed-format
//     reports are then decoded.  Anything else is unsupported-config (1)
//     (the manager never claims a configuration it could not decode
//     fixed-format reports for); the association stays up and
//     variable-format reports, which are self-describing, are still kept.
//   - AARQ without a 20601 data-proto entry → AARE
//     rejected-no-common-protocol (result=4); unknown assoc-version →
//     rejected-unsupported-assoc-version (result=8); no MDER →
//     rejected-no-common-parameter (result=5); each + close + audit.
//   - AARQ structurally invalid → AARE rejected-permanent (result=1) +
//     close + audit.
//   - PRST event report on an established association:
//       unconfirmed (0x0100) → NO application-level ack — 20601 defines none
//         for unconfirmed event reports (receipt is audited, counters bump).
//       confirmed   (0x0101) → RORS (rors-cmip-confirmed-event-report,
//         0x0201) echoing invoke-id/obj-handle/event-time/event-type with an
//         empty event-reply-info — 20601 §8.7.4 requires the response so the
//         agent's invoke completes.
//     Unparseable PRST → ABRT (undefined) + close + audit.
//   - RLRQ → RLRE + graceful close (close_after_flush: the RLRE is flushed
//     through TLS+TCP before the socket drops).  RLRE → close.  ABRT →
//     close + audit.
//   - Any APDU other than AARQ before association, duplicate AARQ on a live
//     association, or AARE (a manager-side APDU) inbound → ABRT (undefined)
//     + close + audit.
//
// ═══════════════════════════════════════════════════════════════════════════════
// SCOPE LIMITS (deliberate — Phase 4)
// ═══════════════════════════════════════════════════════════════════════════════
//
//   - Degraded final review I-2 (2026-11-27): no storage gate needed — this
//     manager persists nothing, so storage OFF cannot turn an ack into a loss.
//   - RECEIVE + AUDIT ONLY: event reports are counted and audited; the
//     decoded measurements are NOT persisted to EFS2 and NOT forwarded into
//     FHIR/HL7 pipelines yet.  parse_prst_event_report deliberately refuses
//     to decode measurement values (PHI minimisation until a storage policy
//     lands).
//     2026-12-12: the scan-report forms `ieee11073_obs` decodes are now KEPT
//     IN RAM (8 agents x 32 observations, 24 h, gone at reboot; operator
//     verb `medical ieee11073 measurements`).  Still nothing on EFS2 (this
//     poll runs from every pump origin and EFS2 has no lock) and nothing
//     forwarded; values still never reach logs, audit rows or error text.
//   - NO manager-initiated operations: no GET/SET of agent attributes, no
//     MDS dynamic-config negotiation beyond answering AARE accept.
//   - NO Bluetooth HDP or USB PHDC binding (see TRANSPORT DECISION).

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG};
use crate::kernel::crypto::crc32;
use crate::kernel::ieee11073_obs as obs;
use crate::kernel::{ieee11073, logging, metrics, net, session, tls};
use crate::kernel::{med_chan, med_chan_svc};
use alloc::vec::Vec;

// ── Configuration ───────────────────────────────────────────────────────────

/// TCP port for the NexusAI 20601-over-TLS binding.  NOT IANA-assigned —
/// mnemonic match with the standard number; document in deployment notes.
pub const IEEE11073_PORT: u16 = 11073;

/// Maximum concurrent PHD associations (matches the TCP layer's conn table).
const MAX_IEEE11073_CONNS: usize = net::MAX_TCP_CONNS;

/// Maximum connections from a single source IP.  With MAX_IEEE11073_CONNS=4
/// a single misbehaving PHD/gateway cannot exhaust all slots.
const MAX_CONNS_PER_SOURCE_IP: usize = 2;

/// Idle timeout in poll cycles (~60 s at the ~50 Hz service poll rate).
/// Matches mllpd/dicom_scp: PHDs hold associations open between episodic
/// measurement bursts, and aggressive reaping would churn mTLS handshakes.
/// The RX-buffer cap, not this timer, is the slow-loris memory bound.
const IDLE_TIMEOUT_POLLS: u32 = 3000;

/// Hard cap on the per-conn TCP→APDU reassembly buffer: one maximal APDU.
/// The 20601 length field is u16, so 4 + 65535 bytes is the largest legal
/// frame, plus one read chunk (2026-12-22): a chunk can hold the end of a
/// maximal APDU and the start of the next, and without that room a
/// conformant agent was aborted.  A peer that fills the cap without
/// completing an APDU is a protocol violation / slow-loris and gets ABRT.
const RX_BUF_CAP: usize = 4 + u16::MAX as usize + APP_READ_CHUNK;

/// Plaintext bytes taken from the TLS session per read.
const APP_READ_CHUNK: usize = 1024;

/// Unread decrypted bytes above which TCP data is left in its ring
/// (2026-12-22).  One more read plus one full record still fits under
/// `tls::RX_HARD_CAP`; over that cap TLS ends the session with an alert, so
/// a client that sent quickly lost its connection.
const RX_FEED_LIMIT: usize = tls::RX_HARD_CAP - 16_384 - 512;

// ── Per-Connection State ────────────────────────────────────────────────────

struct Ieee11073Conn {
    active: bool,
    /// `net::TcpConn::accepted` of the connection this session is for.
    tcp_serial: u32,
    conn_idx: usize,
    tls: tls::TlsSession,
    session: session::SessionBinding,
    idle_polls: u32,
    /// IPv4 source address of the remote peer (per-IP limit enforcement).
    src_ip: [u8; 4],
    /// TCP→APDU streaming reassembly buffer (RX_BUF_CAP).
    rx_buf: Vec<u8>,
    /// AARE-accepted sent; PRST/RLRQ are expected from here on.
    associated: bool,
    /// A terminal APDU (AARE-reject / ABRT / RLRE) is queued; close as soon
    /// as the TLS + TCP queues drain so the peer actually receives it.
    close_after_flush: bool,
    /// Slot generation (2026-12-06, message channels): bumped on every
    /// reset so a script's `ConnId` never addresses the next peer here.
    gen: u32,
    /// Script-originated APDU draining into TLS across polls.
    out: med_chan::OutBuf,
    /// Self-asserted system-id / dev-config-id from the AARQ (2026-12-12):
    /// a LABEL for the kept measurements and the key to the standard
    /// configuration's layout, never an access decision.
    ident: obs::AgentIdent,
    /// The extended configuration this agent reported on THIS association
    /// (2026-12-13); `ExtConfig::NONE` until an accepted report.
    ext: obs::ExtConfig,
}

impl Ieee11073Conn {
    const fn new() -> Self {
        Self {
            active: false,
            conn_idx: 0,
            tcp_serial: 0,
            tls: tls::TlsSession::empty(),
            session: session::SessionBinding::new(),
            idle_polls: 0,
            src_ip: [0; 4],
            rx_buf: Vec::new(),
            associated: false,
            close_after_flush: false,
            gen: 0,
            out: med_chan::OutBuf::new(),
            ident: obs::AgentIdent {
                sys_id: [0; 8],
                dev_config_id: 0,
            },
            ext: obs::ExtConfig::NONE,
        }
    }

    fn reset(&mut self) {
        self.active = false;
        self.tls.reset();
        self.session.reset();
        self.idle_polls = 0;
        self.src_ip = [0; 4];
        self.rx_buf = Vec::new();
        self.associated = false;
        self.close_after_flush = false;
        self.gen = self.gen.wrapping_add(1);
        self.out.reset();
        self.ident = obs::AgentIdent::default();
        self.ext = obs::ExtConfig::NONE;
    }
}

// ── Global Server State ─────────────────────────────────────────────────────

struct Ieee11073ServerState {
    running: bool,
    port: u16,
    server: net::TcpServer,
    conns: [Ieee11073Conn; MAX_IEEE11073_CONNS],
    /// Cumulative counters (operator-visible via `medical ieee11073 status`;
    /// wrap-around at u64 is a non-event).
    associations_accepted: u64,
    associations_rejected: u64,
    /// Event reports received on established associations.
    event_reports: u64,
    /// Sum of decoded observation counts (metadata only — never values).
    observations_total: u64,
    aborts_sent: u64,
    /// Recent measurements (2026-12-12; RAM only, bounded - see
    /// `ieee11073_obs::Store`).
    store: obs::Store,
    /// Event reports whose values were not kept (form not decoded, unknown
    /// configuration, or inconsistent lengths inside the event-info).
    reports_not_kept: u64,
}

impl Ieee11073ServerState {
    const fn new() -> Self {
        Self {
            running: false,
            port: IEEE11073_PORT,
            server: net::TcpServer::new(IEEE11073_PORT),
            conns: [
                Ieee11073Conn::new(),
                Ieee11073Conn::new(),
                Ieee11073Conn::new(),
                Ieee11073Conn::new(),
            ],
            associations_accepted: 0,
            associations_rejected: 0,
            event_reports: 0,
            observations_total: 0,
            aborts_sent: 0,
            store: obs::Store::new(),
            reports_not_kept: 0,
        }
    }
}

static mut IEEE11073_SERVER: Ieee11073ServerState = Ieee11073ServerState::new();

unsafe fn ieee11073_server() -> &'static mut Ieee11073ServerState {
    &mut IEEE11073_SERVER
}

// ── Public API ──────────────────────────────────────────────────────────────

/// Initialize the 11073 manager listener on port 11073.  Returns false when
/// the network stack is unavailable.
///
/// TLS-only by construction — the only socket this listener registers speaks
/// TLS 1.3 records with a mandatory verified client certificate
/// (HIPAA §164.312(e)(1) / (a)(1)).
pub fn init() -> bool {
    if !net::is_up() {
        return false;
    }

    unsafe {
        let s = ieee11073_server();
        s.port = IEEE11073_PORT;
        s.server.listen_port = IEEE11073_PORT;
        net::register_server(&mut s.server);
        s.running = true;
    }

    logging::log_network(
        metrics::uptime_ticks(),
        "ieee11073d",
        "service-init",
        "0.0.0.0:11073",
        logging::LogOutcome::Success,
        "tls13-mtls-required",
    );

    true
}

/// Stop the manager listener and tear down live associations.
pub fn stop() {
    unsafe {
        let s = ieee11073_server();
        s.running = false;
        for i in 0..MAX_IEEE11073_CONNS {
            if s.conns[i].active {
                net::tcp_close(&mut s.server, s.conns[i].conn_idx);
                s.conns[i].reset();
            }
        }
    }
}

/// True when the listener is registered and accepting (for CLI status).
pub fn is_running() -> bool {
    unsafe { ieee11073_server().running }
}

/// TCP port the listener is bound to (for CLI status).
pub fn port() -> u16 {
    unsafe { ieee11073_server().port }
}

/// Number of currently active (accepted, not-yet-closed) connections.
pub fn active_conn_count() -> usize {
    unsafe { ieee11073_server().conns.iter().filter(|c| c.active).count() }
}

/// Number of connections with an established 20601 association.
pub fn association_count() -> usize {
    unsafe {
        ieee11073_server()
            .conns
            .iter()
            .filter(|c| c.active && c.associated)
            .count()
    }
}

/// Cumulative accepted associations since boot (for CLI status).
pub fn total_associations() -> u64 {
    unsafe { ieee11073_server().associations_accepted }
}

/// Cumulative event reports received since boot (for CLI status).
pub fn total_event_reports() -> u64 {
    unsafe { ieee11073_server().event_reports }
}

/// Cumulative decoded observation count since boot (metadata only).
/// Event reports received whose values were not kept.
pub fn total_reports_not_kept() -> u64 {
    unsafe { ieee11073_server().reports_not_kept }
}

/// Read (or clear) the kept measurements.  `f` gets the store after the
/// 24 h expiry ran, and the current uptime in ms for ages.  Console verb
/// only: the caller owns the PHI rule (untee'd output, local operator).
pub fn with_measurements<R>(f: impl FnOnce(&mut obs::Store, u64) -> R) -> R {
    let now = crate::kernel::wallclock::monotonic_ms();
    unsafe {
        let s = ieee11073_server();
        s.store.expire(now);
        f(&mut s.store, now)
    }
}

pub fn total_observations() -> u64 {
    unsafe { ieee11073_server().observations_total }
}

/// Poll the manager listener (call periodically from the service task).
pub fn poll() {
    unsafe {
        let s = ieee11073_server();
        if !s.running {
            return;
        }

        // ── Accept new connections ──────────────────────────────────────
        for tcp_idx in 0..net::MAX_TCP_CONNS {
            let conn = &s.server.conns[tcp_idx];
            if conn.state != net::TcpState::Established {
                continue;
            }

            // Already assigned to a manager slot?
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
                    "ieee11073d",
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
                    "ieee11073d",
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
                "ieee11073d",
                "connection-accepted",
                "tcp-session",
                logging::LogOutcome::Success,
                "tls-handshake-pending",
            );
        }

        // ── Service active connections ──────────────────────────────────
        for ci in 0..MAX_IEEE11073_CONNS {
            if !s.conns[ci].active {
                continue;
            }
            service_conn(s, ci);
        }
    }
}

// ── Per-connection service ──────────────────────────────────────────────────

unsafe fn service_conn(s: &mut Ieee11073ServerState, ci: usize) {
    let tcp_idx = s.conns[ci].conn_idx;

    // TCP session gone (FIN/RST or layer-3 teardown)?
    if !s.server.conns[tcp_idx].is_live(s.conns[ci].tcp_serial) {
        s.conns[ci].reset();
        return;
    }

    // ── RX pump: TCP → TLS record processor (feed_data reassembles records
    // across pops; see tls.rs note of 2026-09-13). ────────────────────────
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

    // ── Deferred close: a terminal APDU (AARE-reject/ABRT/RLRE) was queued ─
    //
    // Close only once the TLS queue AND the TCP queue have drained so the
    // peer receives the verdict; a peer that stops reading is reaped by the
    // idle timeout below.
    if s.conns[ci].close_after_flush
        && s.conns[ci].tls.tx_len == 0
        && s.server.conns[tcp_idx].tx_pending() == 0
    {
        net::tcp_close(&mut s.server, tcp_idx);
        s.conns[ci].reset();
        return;
    }

    // ── Revocation sweep: terminate live sessions whose mTLS identity is
    //    now revoked (same sweep as mllpd.rs / dicom_scp.rs). ─────────────
    if s.conns[ci].tls.state == tls::TlsState::Established && s.conns[ci].tls.client_cert_verified {
        // 2026-12-01: legacy revoke table + trust-bundle client policy.
        if tls::session_is_revoked(&s.conns[ci].tls) {
            net::tcp_close(&mut s.server, tcp_idx);
            s.conns[ci].reset();
            logging::log_security(
                metrics::uptime_ticks(),
                "ieee11073d",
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
    // PHI-bearing PHD traffic there is no anonymous mode — an established
    // session without a verified client certificate is denied and closed
    // before any application data is touched (HIPAA §164.312(a)(1) / (d)).
    if s.conns[ci].tls.state == tls::TlsState::Established && !s.conns[ci].tls.client_cert_verified
    {
        net::tcp_close(&mut s.server, tcp_idx);
        s.conns[ci].reset();
        logging::log_auth(
            metrics::uptime_ticks(),
            "ieee11073d",
            "access-denied",
            "ieee11073-tls:11073",
            logging::LogOutcome::Denied,
            "client-cert-required",
        );
        audit_phd_event(
            AuditAction::AuthFailure,
            "phd_association",
            AuditResult::Denied,
        );
        return;
    }

    // ── Zero-trust session binding for the verified mTLS identity ───────
    //
    // Bind once at handshake completion and fail closed if the identity
    // drifts mid-session.  As with dicom_scp there is no RBAC dispatch
    // behind this listener (the only operations are AARE/RORS/RLRE/ABRT
    // responses), so no auth::session token is minted — the binding exists
    // purely to pin the connection to the handshake identity.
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
                        "ieee11073d",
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
                    "ieee11073d",
                    "session-invalidated",
                    "mtls-identity",
                    logging::LogOutcome::Denied,
                    "session-identity-mismatch",
                );
                return;
            }
        }
    }

    // ── Application data: TLS plaintext → APDU reassembly → dispatch ────
    //
    // Only serviced for fully established + verified sessions; the mTLS
    // gate above closes everything else first (defense in depth).  Once a
    // terminal APDU is queued (close_after_flush) no further input is
    // consumed — the connection only waits for the TX drain.
    if s.conns[ci].tls.state == tls::TlsState::Established
        && s.conns[ci].tls.client_cert_verified
        && !s.conns[ci].close_after_flush
    {
        // Message channel (2026-12-06): one chunk of a script-originated
        // APDU per poll, always leaving room for a kernel reply (an
        // overflowing record fails the TLS session closed).
        {
            let c = &mut s.conns[ci];
            let space = c.tls.tx_space().saturating_sub(CHAN_TX_RESERVE);
            if let Some(chunk) = c.out.next_chunk(space) {
                let n = chunk.len();
                c.tls.send_app_data(chunk);
                c.out.advance(n);
            }
        }
    }

    // STREAM INTEGRITY (security review 2026-12-06): while a script APDU is
    // still draining (`!out.is_idle()`), no inbound APDU is DISPATCHED on
    // this connection, so the kernel queues no RORS / RLRE / ABRT of its own
    // inside the script's APDU.  Input is still READ into the reassembly
    // buffer (final review I-2, 2026-12-06: the 4 KiB TLS receive buffer
    // drops overflow silently, so leaving input there for a multi-poll drain
    // lost bytes mid-stream and shifted the APDU framing); it is dispatched
    // on the first poll after the drain.  `chan_ready` refuses a new script
    // APDU once a terminal APDU is queued (close_after_flush).
    if s.conns[ci].tls.state == tls::TlsState::Established
        && s.conns[ci].tls.client_cert_verified
        && !s.conns[ci].close_after_flush
    {
        let mut app_buf = [0u8; APP_READ_CHUNK];
        // One dispatch pass even with nothing new: APDUs buffered during a
        // drain are waiting.
        let mut first = true;
        loop {
            let draining = !s.conns[ci].out.is_idle();
            // Every reply is a TLS record in a fixed transmit buffer, and one
            // that does not fit fails the session closed (2026-12-22: a long
            // burst of small confirmed reports did).  Wait for the peer to
            // take what is queued; the rest is served on a later poll.
            if !draining && s.conns[ci].tls.tx_space() < CHAN_TX_RESERVE {
                break;
            }
            // Buffered APDUs go first: the buffer may be full to its cap
            // after a drain, and reading on top of it would be an overflow.
            let pending_pass = first && !draining && !s.conns[ci].rx_buf.is_empty();
            first = false;
            let want = if pending_pass {
                0
            } else {
                med_chan::phd_rx_take(
                    s.conns[ci].rx_buf.len(),
                    RX_BUF_CAP,
                    app_buf.len(),
                    draining,
                )
            };
            let n = if want == 0 {
                0
            } else {
                s.conns[ci].tls.read_app_data(&mut app_buf[..want])
            };
            if n == 0 && !pending_pass {
                break;
            }
            if n > 0 {
                s.conns[ci].idle_polls = 0;
            }

            // Append to the APDU reassembly buffer (streaming; APDUs arrive
            // in 4096 B TLS plaintext chunks).
            if s.conns[ci].rx_buf.len() + n > RX_BUF_CAP {
                // Peer exceeded the maximal-APDU ceiling without completing
                // an APDU — protocol violation / slow-loris.
                abort_conn(s, ci, ieee11073::ABRT_REASON_BUFFER_OVERFLOW);
                audit_phd_event(AuditAction::NetDeny, "phd_apdu", AuditResult::Denied);
                break;
            }
            if s.conns[ci].rx_buf.try_reserve(n).is_err() {
                if oom_close(s, ci, "rx-buf") {
                    return;
                }
                break;
            }
            s.conns[ci].rx_buf.extend_from_slice(&app_buf[..n]);
            if draining {
                // Buffered only; dispatch waits for the drain to end.
                continue;
            }

            // Extract and dispatch every complete APDU (self-delimiting
            // tag+length framing — several APDUs may share one TLS record).
            loop {
                if s.conns[ci].tls.tx_space() < CHAN_TX_RESERVE {
                    break;
                }
                // `map` to an owned (choice, consumed) so the rx_buf borrow
                // ends before the drain below.
                let frame = ieee11073::decode_apdu(&s.conns[ci].rx_buf)
                    .map(|d| (d.choice, 4 + d.payload.len()));
                match frame {
                    Ok((choice, consumed)) => {
                        let mut payload: Vec<u8> = Vec::new();
                        if payload.try_reserve_exact(consumed - 4).is_err() {
                            if oom_close(s, ci, "apdu-copy") {
                                return;
                            }
                            break;
                        }
                        payload.extend_from_slice(&s.conns[ci].rx_buf[4..consumed]);
                        s.conns[ci].rx_buf.drain(..consumed);
                        if !handle_apdu(s, ci, choice, &payload) {
                            // Hard-closed inside (OOM) — slot already reset.
                            return;
                        }
                        if s.conns[ci].close_after_flush {
                            // Terminal APDU queued; ignore any trailing bytes.
                            s.conns[ci].rx_buf.clear();
                            break;
                        }
                    }
                    // Header incomplete (TooShort) or body incomplete
                    // (LengthMismatch): wait for more TLS plaintext on the
                    // next read.
                    Err(ieee11073::Ieee11073Error::TooShort)
                    | Err(ieee11073::Ieee11073Error::LengthMismatch) => break,
                    // Unknown choice tag — not a 20601 APDU.
                    Err(_) => {
                        abort_conn(s, ci, ieee11073::ABRT_REASON_UNDEFINED);
                        audit_phd_event(AuditAction::NetDeny, "phd_apdu", AuditResult::Denied);
                        break;
                    }
                }
            }
            if s.conns[ci].close_after_flush {
                break;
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
            "ieee11073d",
            "connection-timeout",
            "idle",
            logging::LogOutcome::Info,
            "session-timeout",
        );
    }
}

// ── APDU dispatch ───────────────────────────────────────────────────────────

/// Handle one complete APDU.  Returns false only when the connection was
/// hard-closed internally (peer RLRE/ABRT or heap pressure) and the caller
/// must stop touching the slot; graceful closes are deferred via
/// `close_after_flush`.
unsafe fn handle_apdu(
    s: &mut Ieee11073ServerState,
    ci: usize,
    choice: ieee11073::ApduChoice,
    payload: &[u8],
) -> bool {
    let tick = metrics::uptime_ticks();

    // ── Sequencing gate: AARQ is the only legal first APDU ─────────────
    if !s.conns[ci].associated && choice != ieee11073::ApduChoice::Aarq {
        if choice == ieee11073::ApduChoice::Abrt {
            // Peer abort before association: nothing to acknowledge.
            let tcp_idx = s.conns[ci].conn_idx;
            net::tcp_close(&mut s.server, tcp_idx);
            s.conns[ci].reset();
            audit_phd_event(
                AuditAction::SessionRevoked,
                "phd_association",
                AuditResult::Success,
            );
            return false;
        }
        abort_conn(s, ci, ieee11073::ABRT_REASON_UNDEFINED);
        logging::log_security(
            tick,
            "ieee11073d",
            "protocol-violation",
            "apdu-before-association",
            logging::LogOutcome::Denied,
            "abort-sent",
        );
        audit_phd_event(AuditAction::NetDeny, "phd_apdu", AuditResult::Denied);
        return true;
    }

    match choice {
        ieee11073::ApduChoice::Aarq => {
            if s.conns[ci].associated {
                // Duplicate AARQ on a live association.
                abort_conn(s, ci, ieee11073::ABRT_REASON_UNDEFINED);
                audit_phd_event(AuditAction::NetDeny, "phd_apdu", AuditResult::Denied);
                return true;
            }
            handle_aarq(s, ci, payload)
        }
        ieee11073::ApduChoice::Prst => match ieee11073::parse_prst_event_report(payload) {
            Ok(info) => {
                if info.confirmed {
                    // 20601 §8.7.4: confirmed event reports REQUIRE the RORS
                    // response or the agent's invoke stays outstanding.
                    let rors = match info.config_report_id {
                        // 2026-12-12: a configuration report is answered
                        // with a ConfigReportRsp.  Accepted: a
                        // configuration whose layout the manager already
                        // holds, or (2026-12-13) an extended one whose
                        // object list `parse_config_report` can decode
                        // whole - kept for this association only.
                        Some(id) => {
                            let accepted = if obs::is_known_config(id) {
                                true
                            } else if let Ok(cfg) =
                                obs::parse_config_report(obs::event_info(payload))
                            {
                                s.conns[ci].ext = cfg;
                                s.conns[ci].ident.dev_config_id = cfg.id;
                                true
                            } else {
                                false
                            };
                            ieee11073::build_rors_config_report(
                                info.invoke_id,
                                info.obj_handle,
                                info.event_time,
                                id,
                                if accepted {
                                    ieee11073::CONFIG_ACCEPTED
                                } else {
                                    ieee11073::CONFIG_UNSUPPORTED
                                },
                            )
                        }
                        None => ieee11073::build_rors_confirmed_event_report(
                            info.invoke_id,
                            info.obj_handle,
                            info.event_time,
                            info.event_type,
                        ),
                    };
                    s.conns[ci].tls.send_app_data(&rors);
                }
                s.event_reports += 1;
                if let Some(n) = info.measurement_count {
                    s.observations_total += u64::from(n);
                }
                // Keep the values (2026-12-12).  A report this leaf cannot
                // decode is still acknowledged and counted exactly as
                // before - keeping is best effort, never a reason to abort.
                let kept = match obs::decode_event_info_ext(
                    info.event_type,
                    obs::event_info(payload),
                    s.conns[ci].ident.dev_config_id,
                    &s.conns[ci].ext,
                ) {
                    Ok(rep) => {
                        if info.measurement_count.is_none() {
                            s.observations_total += rep.obs().len() as u64;
                        }
                        let peer = chan_conn_peer(s, ci);
                        let ident = s.conns[ci].ident;
                        s.store.record(
                            &peer,
                            ident,
                            rep.obs(),
                            crate::kernel::wallclock::monotonic_ms(),
                        );
                        #[cfg(all(feature = "fhir-r4", feature = "mllp"))]
                        offer_fhir_notice(s, ci, &peer, &ident.sys_id, rep.obs().len());
                        Some(rep.form.label())
                    }
                    // A configuration report carries no measurement.
                    Err(_) if info.config_report_id.is_some() => Some("config-report"),
                    Err(_) => {
                        s.reports_not_kept += 1;
                        None
                    }
                };
                // PHI-safe: event-type CLASS and observation COUNT only —
                // measurement values never enter logs (HIPAA §164.312(b)).
                logging::log_network(
                    tick,
                    "ieee11073d",
                    "event-report",
                    kept.unwrap_or("event-report-other"),
                    logging::LogOutcome::Success,
                    if info.confirmed {
                        "rors-sent"
                    } else {
                        "received"
                    },
                );
                audit_phd_event(
                    AuditAction::DataRead,
                    "phd_event_report",
                    AuditResult::Success,
                );
                // Message channel (2026-12-06): a COPY for an attached
                // reader.  The kernel's own handling above (incl. the RORS)
                // is unchanged; a full queue drops the copy and counts it.
                offer_prst(s, ci, payload);
                true
            }
            // Message channel (2026-12-06): with a reader attached, a PRST
            // the event-report parser does not recognise is the agent's
            // answer to a script-originated invoke (the script owns its
            // invoke-ids) — delivered, not aborted.  With no reader the
            // strict reaction below is unchanged.
            Err(_) if med_chan_svc::wants(med_chan_svc::Kind::Ieee11073) => {
                offer_prst(s, ci, payload);
                logging::log_network(
                    tick,
                    "ieee11073d",
                    "prst-to-reader",
                    "not-an-event-report",
                    logging::LogOutcome::Info,
                    "delivered",
                );
                true
            }
            Err(e) => {
                abort_conn(s, ci, ieee11073::ABRT_REASON_UNDEFINED);
                logging::log_security(
                    tick,
                    "ieee11073d",
                    "protocol-violation",
                    parse_err_reason(e),
                    logging::LogOutcome::Denied,
                    "abort-sent",
                );
                audit_phd_event(
                    AuditAction::NetDeny,
                    "phd_event_report",
                    AuditResult::Denied,
                );
                true
            }
        },
        ieee11073::ApduChoice::Rlrq => {
            // Graceful release (20601 §8.5): RLRE, then close once flushed.
            let rlre = ieee11073::build_rlre(0);
            s.conns[ci].tls.send_app_data(&rlre);
            s.conns[ci].close_after_flush = true;
            logging::log_network(
                tick,
                "ieee11073d",
                "association-released",
                "rlrq",
                logging::LogOutcome::Success,
                "rlre-sent",
            );
            audit_phd_event(
                AuditAction::SessionExpired,
                "phd_association",
                AuditResult::Success,
            );
            true
        }
        ieee11073::ApduChoice::Rlre => {
            // Release response (to a release we did not initiate — benign):
            // close immediately.
            let tcp_idx = s.conns[ci].conn_idx;
            net::tcp_close(&mut s.server, tcp_idx);
            s.conns[ci].reset();
            logging::log_network(
                tick,
                "ieee11073d",
                "association-released",
                "rlre",
                logging::LogOutcome::Success,
                "connection-closed",
            );
            audit_phd_event(
                AuditAction::SessionExpired,
                "phd_association",
                AuditResult::Success,
            );
            false
        }
        ieee11073::ApduChoice::Abrt => {
            // Peer-initiated abort: nothing to acknowledge, close now.
            let tcp_idx = s.conns[ci].conn_idx;
            net::tcp_close(&mut s.server, tcp_idx);
            s.conns[ci].reset();
            logging::log_security(
                tick,
                "ieee11073d",
                "association-aborted",
                "peer-abrt",
                logging::LogOutcome::Info,
                "connection-closed",
            );
            audit_phd_event(
                AuditAction::SessionRevoked,
                "phd_association",
                AuditResult::Success,
            );
            false
        }
        ieee11073::ApduChoice::Aare => {
            // AARE is a manager-side APDU; receiving one inbound is role
            // confusion — the peer is not a 20601 agent.
            abort_conn(s, ci, ieee11073::ABRT_REASON_UNDEFINED);
            logging::log_security(
                tick,
                "ieee11073d",
                "protocol-violation",
                "unexpected-aare",
                logging::LogOutcome::Denied,
                "abort-sent",
            );
            audit_phd_event(AuditAction::NetDeny, "phd_apdu", AuditResult::Denied);
            true
        }
    }
}

/// Handle an inbound AARQ: parse → AARE accepted, or AARE-rejected with the
/// AssociationResult matching the failure class (policy in module header).
unsafe fn handle_aarq(s: &mut Ieee11073ServerState, ci: usize, payload: &[u8]) -> bool {
    let tick = metrics::uptime_ticks();

    match ieee11073::parse_aarq(payload) {
        Ok(info) => {
            // 2026-12-12: "accepted" only for a configuration the manager
            // knows; any other agent is asked for its configuration report.
            let known = obs::is_known_config(info.dev_config_id);
            let aare = ieee11073::build_aare(
                if known {
                    ieee11073::AARE_ACCEPTED
                } else {
                    ieee11073::AARE_ACCEPTED_UNKNOWN_CONFIG
                },
                &manager_system_id(),
            );
            s.conns[ci].tls.send_app_data(&aare);
            s.conns[ci].associated = true;
            s.conns[ci].ident = obs::AgentIdent {
                sys_id: info.system_id,
                dev_config_id: info.dev_config_id,
            };
            s.associations_accepted += 1;
            logging::log_network(
                tick,
                "ieee11073d",
                "association-established",
                "phd-20601-agent",
                logging::LogOutcome::Success,
                if known {
                    "aare-accepted"
                } else {
                    "aare-accepted-unknown-config"
                },
            );
            audit_phd_event(
                AuditAction::SessionCreated,
                "phd_association",
                AuditResult::Success,
            );
        }
        Err(e) => {
            let result = match e {
                ieee11073::Ieee11073Error::UnsupportedVersion => {
                    ieee11073::AARE_REJECTED_UNSUPPORTED_ASSOC_VERSION
                }
                ieee11073::Ieee11073Error::UnsupportedProtocol => {
                    ieee11073::AARE_REJECTED_NO_COMMON_PROTOCOL
                }
                ieee11073::Ieee11073Error::UnsupportedEncoding => {
                    ieee11073::AARE_REJECTED_NO_COMMON_PARAMETER
                }
                _ => ieee11073::AARE_REJECTED_PERMANENT,
            };
            let aare = ieee11073::build_aare_rejected(result);
            s.conns[ci].tls.send_app_data(&aare);
            s.conns[ci].close_after_flush = true;
            s.associations_rejected += 1;
            logging::log_security(
                tick,
                "ieee11073d",
                "association-rejected",
                parse_err_reason(e),
                logging::LogOutcome::Denied,
                "aare-rejected",
            );
            audit_phd_event(
                AuditAction::AuthFailure,
                "phd_association",
                AuditResult::Denied,
            );
        }
    }
    true
}

// ── Small helpers ───────────────────────────────────────────────────────────

/// The manager's system-id for the AARE (2026-12-12): an EUI-64 made from
/// the interface MAC (EUI-48 with FF FE in the middle).
fn manager_system_id() -> [u8; 8] {
    let m = net::our_mac();
    [m[0], m[1], m[2], 0xFF, 0xFE, m[3], m[4], m[5]]
}

/// Queue an ABRT and close once flushed.
unsafe fn abort_conn(s: &mut Ieee11073ServerState, ci: usize, reason: u16) {
    let ab = ieee11073::build_abrt(reason);
    s.conns[ci].tls.send_app_data(&ab);
    s.conns[ci].close_after_flush = true;
    s.aborts_sent += 1;
}

/// Heap-pressure close (dicom_scp.rs pattern): a network-controlled input
/// drove an allocation failure; keeping the socket would let a slow-loris
/// peer hold buffers per connection.  Hard close + security audit; always
/// returns false so callers can `return oom_close(...)`.
unsafe fn oom_close(s: &mut Ieee11073ServerState, ci: usize, what: &'static str) -> bool {
    let tcp_idx = s.conns[ci].conn_idx;
    net::tcp_abort(&mut s.server, tcp_idx);
    s.conns[ci].reset();
    logging::log_security(
        metrics::uptime_ticks(),
        "ieee11073d",
        "alloc-oom",
        what,
        logging::LogOutcome::Denied,
        "connection-closed-heap-pressure",
    );
    audit_phd_event(AuditAction::NetDeny, "phd_apdu", AuditResult::Denied);
    false
}

/// Map an Ieee11073Error to a static, content-free audit/log reason.
/// Variants carry no payload bytes by construction.
fn parse_err_reason(e: ieee11073::Ieee11073Error) -> &'static str {
    match e {
        ieee11073::Ieee11073Error::TooShort => "too-short",
        ieee11073::Ieee11073Error::UnknownApdu => "unknown-apdu",
        ieee11073::Ieee11073Error::LengthMismatch => "length-mismatch",
        ieee11073::Ieee11073Error::ValueOutOfRange => "value-out-of-range",
        ieee11073::Ieee11073Error::UnsupportedVersion => "unsupported-version",
        ieee11073::Ieee11073Error::UnsupportedProtocol => "unsupported-protocol",
        ieee11073::Ieee11073Error::Malformed => "malformed",
        ieee11073::Ieee11073Error::NotEventReport => "not-event-report",
        ieee11073::Ieee11073Error::UnsupportedEncoding => "unsupported-encoding",
    }
}

/// Append to the tamper-evident audit chain (dicom_scp.rs pattern).  The
/// fixed resource label is all that is hashed — event-type class and
/// observation counts stay in the cumulative counters and never carry
/// measurement values (PHI) into the chain.
fn audit_phd_event(action: AuditAction, resource: &'static str, result: AuditResult) {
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

// ── Message channel (2026-12-06; med_chan / med_chan_svc) ───────────────────

/// TLS transmit-buffer bytes the outbound drain always leaves free for the
/// kernel's own replies (RORS, RLRE, ABRT are tens of bytes).
const CHAN_TX_RESERVE: usize = 1024;

unsafe fn chan_conn_id(s: &Ieee11073ServerState, ci: usize) -> med_chan::ConnId {
    med_chan::ConnId {
        slot: ci as u8,
        gen: s.conns[ci].gen,
    }
}

unsafe fn chan_conn_peer(s: &Ieee11073ServerState, ci: usize) -> [u8; med_chan::PEER_LEN] {
    let mut p = [0u8; med_chan::PEER_LEN];
    let t = &s.conns[ci].tls;
    if t.client_identity_len >= med_chan::PEER_LEN {
        p.copy_from_slice(&t.client_identity[..med_chan::PEER_LEN]);
    }
    p
}

/// Tell an app with `fhir.open()` which Observations a kept report added.
#[cfg(all(feature = "fhir-r4", feature = "mllp"))]
unsafe fn offer_fhir_notice(
    s: &Ieee11073ServerState,
    ci: usize,
    peer: &[u8; med_chan::PEER_LEN],
    sys_id: &[u8; 8],
    added: usize,
) {
    use crate::kernel::fhir_uscore;
    if !med_chan_svc::wants_notices(med_chan_svc::Kind::Ieee11073) {
        return;
    }
    let Some(a) = s
        .store
        .agents()
        .find(|a| a.peer == *peer && a.sys_id == *sys_id)
    else {
        return;
    };
    // More than the ring holds: the older ones are gone already.
    let count = u32::try_from(added.min(a.len())).unwrap_or(0);
    let agent = fhir_uscore::fnv64(&[peer, sys_id]);
    if let Some(data) = fhir_uscore::device_changes(agent, a.total, count) {
        let _ = med_chan_svc::offer(
            med_chan_svc::Kind::Fhir,
            med_chan::Msg {
                conn: chan_conn_id(s, ci),
                peer: *peer,
                data,
            },
        );
    }
}

/// Offer one PRST APDU (re-framed: choice tag + length + payload) to an
/// attached reader.  No reader → no copy is made.
unsafe fn offer_prst(s: &Ieee11073ServerState, ci: usize, payload: &[u8]) {
    if !med_chan_svc::wants(med_chan_svc::Kind::Ieee11073) {
        return;
    }
    let mut data: Vec<u8> = Vec::new();
    if data.try_reserve_exact(payload.len() + 4).is_err() {
        return;
    }
    data.extend_from_slice(&(ieee11073::ApduChoice::Prst as u16).to_be_bytes());
    data.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    data.extend_from_slice(payload);
    let _ = med_chan_svc::offer(
        med_chan_svc::Kind::Ieee11073,
        med_chan::Msg {
            conn: chan_conn_id(s, ci),
            peer: chan_conn_peer(s, ci),
            data,
        },
    );
}

/// A connection a script may address: live slot, same generation, TLS
/// established, client certificate verified, identity bound, associated,
/// and not already closing.
unsafe fn chan_ready(
    s: &Ieee11073ServerState,
    conn: med_chan::ConnId,
) -> Result<usize, med_chan::ChanErr> {
    let ci = conn.slot as usize;
    if ci >= s.conns.len() || !s.conns[ci].active || s.conns[ci].gen != conn.gen {
        return Err(med_chan::ChanErr::NoConn);
    }
    let c = &s.conns[ci];
    if c.tls.state != tls::TlsState::Established
        || !c.tls.client_cert_verified
        || !c.session.is_bound()
        || !c.associated
        || c.close_after_flush
    {
        return Err(med_chan::ChanErr::NotReady);
    }
    Ok(ci)
}

/// Queue one script-originated APDU.  Presentation data only: association,
/// release and abort stay with the kernel (`med_chan::phd_script_may_send`).
pub(crate) fn chan_send(conn: med_chan::ConnId, apdu: &[u8]) -> Result<(), med_chan::ChanErr> {
    unsafe {
        let s = ieee11073_server();
        let ci = chan_ready(s, conn)?;
        if apdu.len() > med_chan::PHD_SEND_MAX {
            return Err(med_chan::ChanErr::TooLarge);
        }
        // Exactly one well-formed APDU: tag + length + that many bytes.
        if apdu.len() < 4 {
            return Err(med_chan::ChanErr::Invalid);
        }
        let tag = u16::from_be_bytes([apdu[0], apdu[1]]);
        let len = u16::from_be_bytes([apdu[2], apdu[3]]) as usize;
        if len + 4 != apdu.len() {
            return Err(med_chan::ChanErr::Invalid);
        }
        if !med_chan::phd_script_may_send(tag) {
            return Err(med_chan::ChanErr::Refused);
        }
        if !s.conns[ci].out.load(apdu.to_vec()) {
            return Err(med_chan::ChanErr::Again);
        }
        Ok(())
    }
}

/// Associated connections a script could address right now.
pub(crate) fn chan_peers(out: &mut Vec<(med_chan::ConnId, [u8; med_chan::PEER_LEN])>) {
    unsafe {
        let s = ieee11073_server();
        for ci in 0..s.conns.len() {
            let id = chan_conn_id(s, ci);
            if chan_ready(s, id).is_ok() {
                out.push((id, chan_conn_peer(s, ci)));
            }
        }
    }
}
