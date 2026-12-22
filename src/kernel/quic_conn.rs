//! QUIC v1 client connection (RFC 9000, loss recovery per RFC 9002).
//!
//! Sans-IO: the caller feeds received UDP datagrams (`recv_datagram`), asks
//! for datagrams to send (`poll_transmit`), and drives timers
//! (`next_timeout` / `on_timeout`).  Time is a monotonically increasing
//! microsecond count supplied by the caller.  No sockets, clocks or kernel
//! services are touched here, so `tests/quic_tests.rs` can run the real
//! state machine on the host against an independent QUIC server.
//!
//! Scope (HTTP/3 client, 2026-11-16) — deliberately a CLIENT for short-lived
//! request/response traffic:
//!   - one path, no migration, no 0-RTT, no session resumption;
//!   - we never initiate key updates, but follow a peer-initiated one;
//!   - datagrams never exceed 1200 bytes, so no path MTU discovery;
//!   - `NewReno` congestion control, RFC 9002 loss detection and PTO;
//!   - the server's extra connection IDs are accepted and not used.
//!
//! Anything outside that scope closes the connection with an error, and the
//! HTTP layer falls back to TCP.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;

use super::quic_frame::{
    AckRange, Cid, Frame, TransportParams, CRYPTO_BUFFER_EXCEEDED, CRYPTO_ERROR_BASE,
    FINAL_SIZE_ERROR, FLOW_CONTROL_ERROR, PROTOCOL_VIOLATION, STREAM_LIMIT_ERROR,
    STREAM_STATE_ERROR, TRANSPORT_PARAMETER_ERROR,
};
use super::quic_packet::{
    next_secret, open_packet, parse_header, reserved_bits_set, retry_tag_valid, seal_long,
    seal_short, Header, LongType, PacketKeys, SpaceKeys, Suite, MIN_INITIAL_DATAGRAM, QUIC_V1,
    TAG_LEN,
};

/// Largest datagram this client sends.
pub const MAX_DATAGRAM: usize = 1200;
/// Length of the connection IDs this client issues.
pub const LOCAL_CID_LEN: usize = 8;

const APPLICATION_ERROR: u64 = 0x0c;

// ── The TLS side ──────────────────────────────────────────────────────────

/// Encryption level of a CRYPTO byte stream (RFC 9001 §4).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Level {
    Initial,
    Handshake,
    OneRtt,
}

/// What the connection needs from a TLS 1.3 client running in QUIC mode.
/// The kernel implements it for `tls_client::TlsClientSession`.
pub trait Handshake {
    /// Write the `ClientHello` into the Initial output.
    fn start(&mut self);
    /// In-order CRYPTO bytes received at `level`.
    fn feed(&mut self, level: Level, data: &[u8]);
    /// Handshake bytes to send at `level`.
    fn take_output(&mut self, level: Level) -> Vec<u8>;
    /// (suite, client secret, server secret) once handshake keys exist.
    fn take_handshake_secrets(&mut self) -> Option<(Suite, [u8; 32], [u8; 32])>;
    /// (suite, client secret, server secret) once application keys exist.
    fn take_app_secrets(&mut self) -> Option<(Suite, [u8; 32], [u8; 32])>;
    /// The server's transport parameters (after `EncryptedExtensions`).
    fn peer_params(&self) -> Option<Vec<u8>>;
    /// TLS finished and the server was authenticated.
    fn is_complete(&self) -> bool;
    /// The TLS alert that failed the handshake, if it failed.
    fn alert(&self) -> Option<u8>;
}

// ── Errors and settings ───────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnError {
    /// We closed the connection with this transport error code.
    Transport { code: u64, reason: &'static str },
    /// TLS failed with this alert (sent as `CRYPTO_ERROR` 0x0100 + alert).
    Tls(u8),
    /// The peer closed the connection.
    PeerClosed { app: bool, code: u64 },
    /// No packet from the peer within the idle timeout.
    IdleTimeout,
    /// The server does not speak QUIC v1.
    VersionNegotiation,
    /// The server sent a stateless reset.
    StatelessReset,
    /// We closed the connection at the application's request.
    LocalClose,
}

#[derive(Clone, Debug)]
pub struct Config {
    /// Idle timeout we advertise (ms).
    pub idle_timeout_ms: u64,
    /// Connection-level receive window (bytes).
    pub conn_window: u64,
    /// Per-stream receive window for our bidirectional streams.
    pub stream_window: u64,
    /// Per-stream receive window for peer unidirectional streams.
    pub uni_window: u64,
    /// Peer-initiated unidirectional streams we allow (HTTP/3 needs 3).
    pub max_peer_uni: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            idle_timeout_ms: 30_000,
            conn_window: 4 << 20,
            stream_window: 1 << 20,
            uni_window: 64 << 10,
            max_peer_uni: 16,
        }
    }
}

// ── Byte streams ──────────────────────────────────────────────────────────

/// Out-of-order receive buffer: segments are merged into `ready` once
/// contiguous with what was already delivered.
#[derive(Default)]
struct RecvBuf {
    segs: BTreeMap<u64, Vec<u8>>,
    /// Bytes moved into `ready` so far (the next expected offset).
    delivered: u64,
    ready: Vec<u8>,
    /// Bytes the application has taken out of `ready`.
    consumed: u64,
    /// Highest offset + 1 seen (for flow control).
    highest: u64,
    final_size: Option<u64>,
    reset: Option<u64>,
}

impl RecvBuf {
    fn insert(&mut self, mut off: u64, mut data: &[u8]) {
        let end = off + data.len() as u64;
        self.highest = self.highest.max(end);
        if end <= self.delivered {
            return;
        }
        if off < self.delivered {
            data = &data[(self.delivered - off) as usize..];
            off = self.delivered;
        }
        if data.is_empty() {
            return;
        }
        // Keep the longer segment when two start at the same offset.
        let keep = self
            .segs
            .get(&off)
            .is_none_or(|existing| existing.len() < data.len());
        if keep {
            self.segs.insert(off, data.to_vec());
        }
        while let Some((&o, _)) = self.segs.first_key_value() {
            if o > self.delivered {
                break;
            }
            let (o, seg) = self.segs.pop_first().unwrap_or_default();
            let skip = (self.delivered - o) as usize;
            if skip < seg.len() {
                self.ready.extend_from_slice(&seg[skip..]);
                self.delivered = o + seg.len() as u64;
            }
        }
    }

    fn take(&mut self) -> Vec<u8> {
        let v = core::mem::take(&mut self.ready);
        self.consumed += v.len() as u64;
        v
    }

    fn finished(&self) -> bool {
        self.ready.is_empty() && self.final_size == Some(self.delivered)
    }
}

/// Send buffer: all data is kept until the stream is dropped (requests are
/// small), lost ranges are queued for retransmission.
#[derive(Default)]
struct SendBuf {
    data: Vec<u8>,
    /// Next never-sent offset.
    sent: u64,
    fin: bool,
    fin_sent: bool,
    retx: VecDeque<(u64, u64)>,
}

impl SendBuf {
    fn has_pending(&self) -> bool {
        !self.retx.is_empty() || self.sent < self.data.len() as u64 || (self.fin && !self.fin_sent)
    }
    fn on_lost(&mut self, off: u64, len: u64, fin: bool) {
        if len > 0 {
            self.retx.push_back((off, len));
        }
        if fin {
            self.fin_sent = false;
        }
    }
}

// ── Recovery state ────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
enum SentFrame {
    Crypto {
        off: u64,
        len: u64,
    },
    Stream {
        id: u64,
        off: u64,
        len: u64,
        fin: bool,
    },
    MaxData,
    MaxStreamData {
        id: u64,
    },
    ResetStream {
        id: u64,
        code: u64,
        final_size: u64,
    },
    Ping,
}

struct SentPacket {
    time: u64,
    size: usize,
    ack_eliciting: bool,
    frames: Vec<SentFrame>,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum Space {
    Initial = 0,
    Handshake = 1,
    App = 2,
}

const SPACES: [Space; 3] = [Space::Initial, Space::Handshake, Space::App];

impl Space {
    const fn level(self) -> Level {
        match self {
            Self::Initial => Level::Initial,
            Self::Handshake => Level::Handshake,
            Self::App => Level::OneRtt,
        }
    }
}

const MAX_RX_RANGES: usize = 32;

#[derive(Default)]
struct PnSpace {
    next_pn: u64,
    largest_acked: Option<u64>,
    largest_rx: Option<u64>,
    largest_rx_time: u64,
    /// Received packet numbers, disjoint, DESCENDING.
    rx_ranges: Vec<AckRange>,
    ack_pending: bool,
    crypto_rx: RecvBuf,
    crypto_tx: SendBuf,
    sent: BTreeMap<u64, SentPacket>,
    loss_time: Option<u64>,
    last_ack_eliciting_sent: Option<u64>,
    /// Probe packets owed after a PTO.
    probes: u8,
}

impl PnSpace {
    /// Record `pn` as received; false when it is a duplicate.
    fn record_rx(&mut self, pn: u64) -> bool {
        for r in &self.rx_ranges {
            if pn >= r.lo && pn <= r.hi {
                return false;
            }
        }
        if self.rx_ranges.len() >= MAX_RX_RANGES {
            // Ranges are trimmed from the low end; anything below what is
            // still tracked is treated as a duplicate.
            if let Some(last) = self.rx_ranges.last() {
                if pn < last.lo {
                    return false;
                }
            }
        }
        let mut i = 0;
        while i < self.rx_ranges.len() && self.rx_ranges[i].lo > pn {
            i += 1;
        }
        self.rx_ranges.insert(i, AckRange { lo: pn, hi: pn });
        // Merge with neighbours.
        if i > 0 && self.rx_ranges[i - 1].lo == pn + 1 {
            self.rx_ranges[i - 1].lo = pn;
            self.rx_ranges.remove(i);
            i -= 1;
        }
        if i + 1 < self.rx_ranges.len() && self.rx_ranges[i + 1].hi + 1 == self.rx_ranges[i].lo {
            self.rx_ranges[i].lo = self.rx_ranges[i + 1].lo;
            self.rx_ranges.remove(i + 1);
        }
        self.rx_ranges.truncate(MAX_RX_RANGES);
        true
    }
}

struct Rtt {
    latest: u64,
    smoothed: u64,
    var: u64,
    min: u64,
    has_sample: bool,
}

const INITIAL_RTT_US: u64 = 333_000;
const GRANULARITY_US: u64 = 1_000;
const PACKET_THRESHOLD: u64 = 3;

impl Rtt {
    const fn new() -> Self {
        Self {
            latest: 0,
            smoothed: INITIAL_RTT_US,
            var: INITIAL_RTT_US / 2,
            min: 0,
            has_sample: false,
        }
    }
    /// RFC 9002 §5.3.
    fn update(&mut self, latest: u64, mut ack_delay: u64) {
        self.latest = latest;
        if !self.has_sample {
            self.has_sample = true;
            self.min = latest;
            self.smoothed = latest;
            self.var = latest / 2;
            return;
        }
        self.min = self.min.min(latest);
        if latest < self.min + ack_delay {
            ack_delay = 0;
        }
        let adjusted = latest - ack_delay;
        let diff = self.smoothed.abs_diff(adjusted);
        self.var = (3 * self.var + diff) / 4;
        self.smoothed = (7 * self.smoothed + adjusted) / 8;
    }
    fn pto_base(&self) -> u64 {
        self.smoothed + (4 * self.var).max(GRANULARITY_US)
    }
}

/// `NewReno` (RFC 9002 §7, Appendix B).
struct Cc {
    window: u64,
    ssthresh: u64,
    in_flight: u64,
    recovery_start: Option<u64>,
}

const MIN_WINDOW: u64 = 2 * MAX_DATAGRAM as u64;

impl Cc {
    const fn new() -> Self {
        Self {
            window: 10 * MAX_DATAGRAM as u64,
            ssthresh: u64::MAX,
            in_flight: 0,
            recovery_start: None,
        }
    }
    fn on_acked(&mut self, size: u64, sent_time: u64) {
        self.in_flight = self.in_flight.saturating_sub(size);
        if self.recovery_start.is_some_and(|t| sent_time <= t) {
            return;
        }
        if self.window < self.ssthresh {
            self.window += size;
        } else {
            self.window += (MAX_DATAGRAM as u64 * size) / self.window.max(1);
        }
    }
    fn on_congestion(&mut self, sent_time: u64, now: u64) {
        if self.recovery_start.is_some_and(|t| sent_time <= t) {
            return;
        }
        self.recovery_start = Some(now);
        self.window = (self.window / 2).max(MIN_WINDOW);
        self.ssthresh = self.window;
    }
}

// ── Streams ───────────────────────────────────────────────────────────────

struct Stream {
    recv: RecvBuf,
    send: SendBuf,
    /// Peer's limit on what we may send on this stream.
    send_max: u64,
    /// Our advertised limit for this stream.
    recv_max: u64,
    recv_window: u64,
    max_data_pending: bool,
    reset_pending: Option<u64>,
    stopped: Option<u64>,
}

impl Stream {
    fn new(send_max: u64, recv_window: u64) -> Self {
        Self {
            recv: RecvBuf::default(),
            send: SendBuf::default(),
            send_max,
            recv_max: recv_window,
            recv_window,
            max_data_pending: false,
            reset_pending: None,
            stopped: None,
        }
    }
}

const fn is_uni(id: u64) -> bool {
    id & 0x02 != 0
}
const fn is_server_initiated(id: u64) -> bool {
    id & 0x01 != 0
}

// ── The connection ────────────────────────────────────────────────────────

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum State {
    Handshaking,
    Established,
    Closed,
}

struct PendingClose {
    app: bool,
    code: u64,
}

pub struct Connection<H: Handshake> {
    tls: H,
    cfg: Config,
    state: State,
    error: Option<ConnError>,
    close: Option<PendingClose>,

    odcid: Cid,
    dcid: Cid,
    scid: Cid,
    peer_cid_set: bool,
    retry_token: Vec<u8>,
    retry_scid: Option<Cid>,
    received_any: bool,

    spaces: [PnSpace; 3],
    tx_keys: [Option<PacketKeys>; 3],
    rx_keys: [Option<PacketKeys>; 3],
    /// 1-RTT secrets kept for key updates.
    app_secrets: Option<(Suite, [u8; 32], [u8; 32])>,
    key_phase: bool,
    prev_rx: Option<PacketKeys>,
    initial_discarded: bool,
    handshake_discarded: bool,
    handshake_confirmed: bool,

    peer: Option<TransportParams>,
    rtt: Rtt,
    cc: Cc,
    pto_count: u32,
    last_rx_time: u64,
    /// False until the first `poll_transmit`/`on_timeout` stamps
    /// `last_rx_time` with the caller's clock.  The clock is the caller's
    /// (device uptime), not connection-relative: starting the idle timer
    /// at 0 closed every connection opened more than `idle_timeout` after
    /// boot before the server's first reply (board 2026-11-21 — QEMU and
    /// the interop driver only ever connected within 30 s of their epoch).
    idle_armed: bool,
    idle_timeout_us: u64,

    streams: BTreeMap<u64, Stream>,
    next_bidi: u64,
    next_uni: u64,
    peer_max_bidi: u64,
    peer_max_uni: u64,
    peer_uni_opened: Vec<u64>,
    peer_uni_count: u64,
    /// Peer's connection-level send limit, and new bytes we have sent.
    send_max_data: u64,
    sent_data: u64,
    /// Our connection-level receive limit, and the highest offsets seen.
    recv_max_data: u64,
    recv_data_highest: u64,
    max_data_pending: bool,
    path_responses: Vec<[u8; 8]>,
    stateless_reset_token: Option<[u8; 16]>,
}

impl<H: Handshake> Connection<H> {
    /// Start a connection.  `random` supplies 16 bytes of CSPRNG output for
    /// the original destination and source connection IDs.
    pub fn new(mut tls: H, cfg: Config, random: [u8; 16]) -> Self {
        let odcid = Cid::from_slice(&random[..8]).unwrap_or_default();
        let scid = Cid::from_slice(&random[8..16]).unwrap_or_default();
        tls.start();
        let mut c = Self {
            tls,
            idle_timeout_us: cfg.idle_timeout_ms * 1000,
            recv_max_data: cfg.conn_window,
            cfg,
            state: State::Handshaking,
            error: None,
            close: None,
            odcid,
            dcid: odcid,
            scid,
            peer_cid_set: false,
            retry_token: Vec::new(),
            retry_scid: None,
            received_any: false,
            spaces: Default::default(),
            tx_keys: [None, None, None],
            rx_keys: [None, None, None],
            app_secrets: None,
            key_phase: false,
            prev_rx: None,
            initial_discarded: false,
            handshake_discarded: false,
            handshake_confirmed: false,
            peer: None,
            rtt: Rtt::new(),
            cc: Cc::new(),
            pto_count: 0,
            last_rx_time: 0,
            idle_armed: false,
            streams: BTreeMap::new(),
            next_bidi: 0,
            next_uni: 2,
            peer_max_bidi: 0,
            peer_max_uni: 0,
            peer_uni_opened: Vec::new(),
            peer_uni_count: 0,
            send_max_data: 0,
            sent_data: 0,
            recv_data_highest: 0,
            max_data_pending: false,
            path_responses: Vec::new(),
            stateless_reset_token: None,
        };
        c.install_initial_keys();
        c.pull_tls_output();
        c
    }

    /// The transport parameters a client built with `cfg` sends; the caller
    /// passes their encoding to TLS before `new` (the SCID must match the
    /// one `new` derives from the same `random`).
    pub fn local_params(cfg: &Config, random: &[u8; 16]) -> TransportParams {
        TransportParams {
            initial_scid: Cid::from_slice(&random[8..16]),
            max_idle_timeout: cfg.idle_timeout_ms,
            max_udp_payload_size: 1472,
            initial_max_data: cfg.conn_window,
            initial_max_stream_data_bidi_local: cfg.stream_window,
            initial_max_stream_data_bidi_remote: 0,
            initial_max_stream_data_uni: cfg.uni_window,
            initial_max_streams_bidi: 0,
            initial_max_streams_uni: cfg.max_peer_uni,
            disable_active_migration: true,
            active_connection_id_limit: 2,
            ..TransportParams::default()
        }
    }

    fn install_initial_keys(&mut self) {
        let k = SpaceKeys::client_initial(self.dcid.as_slice());
        let SpaceKeys { tx, rx } = k;
        self.tx_keys[0] = Some(tx);
        self.rx_keys[0] = Some(rx);
    }

    // ── Public state ──────────────────────────────────────────────────────

    pub fn is_established(&self) -> bool {
        self.state == State::Established
    }
    pub fn is_closed(&self) -> bool {
        self.state == State::Closed
    }
    pub fn error(&self) -> Option<&ConnError> {
        self.error.as_ref()
    }
    pub fn tls(&self) -> &H {
        &self.tls
    }
    pub fn rtt_us(&self) -> u64 {
        self.rtt.smoothed
    }

    // ── Errors / close ────────────────────────────────────────────────────

    fn fail(&mut self, code: u64, reason: &'static str) {
        if self.error.is_none() {
            self.error = Some(ConnError::Transport { code, reason });
            self.close = Some(PendingClose { app: false, code });
        }
    }

    /// Application close (HTTP/3 error code).
    pub fn close(&mut self, code: u64) {
        if self.state == State::Closed || self.close.is_some() {
            return;
        }
        self.error.get_or_insert(ConnError::LocalClose);
        self.close = Some(PendingClose { app: true, code });
    }

    // ── Receive ───────────────────────────────────────────────────────────

    /// Process one received UDP datagram.
    pub fn recv_datagram(&mut self, now: u64, dgram: &[u8]) {
        if self.state == State::Closed || self.close.is_some() {
            return;
        }
        let mut buf = dgram.to_vec();
        let mut off = 0;
        while off < buf.len() && self.state != State::Closed && self.close.is_none() {
            let Some(hdr) = parse_header(&buf[off..], LOCAL_CID_LEN) else {
                break;
            };
            match hdr {
                Header::VersionNegotiation { dcid, versions, .. } => {
                    // Only before any valid packet, and only if it does not
                    // list v1 (RFC 9000 §6.2); otherwise ignore it.
                    let lists_v1 = versions.chunks_exact(4).any(|v| v == QUIC_V1.to_be_bytes());
                    if !self.received_any && dcid == self.scid.as_slice() && !lists_v1 {
                        self.error = Some(ConnError::VersionNegotiation);
                        self.state = State::Closed;
                    }
                    return;
                }
                Header::Retry { scid, token, .. } => {
                    let (scid, token) = (scid.to_vec(), token.to_vec());
                    let whole = buf[off..].to_vec();
                    self.on_retry(&whole, &scid, &token);
                    return;
                }
                Header::Long {
                    ty,
                    version,
                    dcid,
                    scid,
                    pn_offset,
                    packet_len,
                    ..
                } => {
                    let space = match ty {
                        LongType::Initial => Space::Initial,
                        LongType::Handshake => Space::Handshake,
                        _ => {
                            off += packet_len;
                            continue;
                        }
                    };
                    if version != QUIC_V1 || dcid != self.scid.as_slice() {
                        off += packet_len;
                        continue;
                    }
                    let scid = scid.to_vec();
                    let end = off + packet_len;
                    self.recv_long(now, space, &mut buf[off..end], pn_offset, &scid);
                    off = end;
                }
                Header::Short { dcid, pn_offset } => {
                    if dcid != self.scid.as_slice() {
                        self.check_stateless_reset(&buf[off..]);
                        return;
                    }
                    let mut pkt = buf[off..].to_vec();
                    if !self.recv_short(now, &mut pkt, pn_offset) {
                        self.check_stateless_reset(&buf[off..]);
                    }
                    return;
                }
            }
        }
    }

    fn check_stateless_reset(&mut self, pkt: &[u8]) {
        let Some(token) = self.stateless_reset_token else {
            return;
        };
        if pkt.len() >= 21 && pkt[pkt.len() - 16..] == token {
            self.error = Some(ConnError::StatelessReset);
            self.state = State::Closed;
        }
    }

    fn on_retry(&mut self, pkt: &[u8], scid: &[u8], token: &[u8]) {
        // At most one Retry, only before any other server packet, with a
        // valid integrity tag and a non-empty token (RFC 9000 §17.2.5.2).
        if self.retry_scid.is_some()
            || self.received_any
            || token.is_empty()
            || !retry_tag_valid(pkt, self.odcid.as_slice())
        {
            return;
        }
        let Some(cid) = Cid::from_slice(scid) else {
            return;
        };
        self.retry_scid = Some(cid);
        self.dcid = cid;
        self.retry_token = token.to_vec();
        self.install_initial_keys();
        // Everything sent so far is resent under the new keys; it was not
        // lost to congestion, so the window is untouched.
        let sp = &mut self.spaces[0];
        for (_, p) in core::mem::take(&mut sp.sent) {
            self.cc.in_flight = self.cc.in_flight.saturating_sub(p.size as u64);
        }
        sp.crypto_tx.sent = 0;
        sp.crypto_tx.retx.clear();
        sp.last_ack_eliciting_sent = None;
        sp.loss_time = None;
    }

    fn recv_long(&mut self, now: u64, space: Space, pkt: &mut [u8], pn_offset: usize, scid: &[u8]) {
        let si = space as usize;
        let Some(keys) = self.rx_keys[si].as_ref() else {
            return;
        };
        let Some(opened) = open_packet(pkt, pn_offset, keys, self.spaces[si].largest_rx) else {
            return;
        };
        if reserved_bits_set(pkt[0]) {
            self.fail(PROTOCOL_VIOLATION, "reserved bits");
            return;
        }
        if space == Space::Initial && !self.peer_cid_set {
            // The server's first Initial fixes its connection ID.
            if let Some(c) = Cid::from_slice(scid) {
                self.dcid = c;
                self.peer_cid_set = true;
            }
        }
        self.on_packet(now, space, opened.pn, &opened.payload);
    }

    fn recv_short(&mut self, now: u64, pkt: &mut [u8], pn_offset: usize) -> bool {
        let Some(cur) = self.rx_keys[2].as_ref() else {
            return false;
        };
        // Header protection keys never change with key updates, so the
        // current keys can unmask any phase; try current, then next, then
        // the previous phase for reordered packets.
        let backup = pkt.to_vec();
        let largest = self.spaces[2].largest_rx;
        let phase_bit = {
            // Bounds-checked: a short header with fewer than 4 + 16 bytes
            // after the DCID is unauthenticated garbage, and an index panic
            // here would reset the device (panic = "abort").
            let sample_at = pn_offset + 4;
            let Some(mask) = pkt
                .get(sample_at..sample_at + 16)
                .and_then(|s| cur.hp_mask(s))
            else {
                return false;
            };
            (pkt[0] ^ (mask[0] & 0x1f)) & 0x04 != 0
        };
        let opened = if phase_bit == self.key_phase {
            open_packet(pkt, pn_offset, cur, largest)
        } else {
            // Peer key update, or a reordered packet from the old phase.
            let prev = self
                .prev_rx
                .as_ref()
                .and_then(|k| open_packet(pkt, pn_offset, k, largest));
            if prev.is_some() {
                prev
            } else {
                pkt.copy_from_slice(&backup);
                let next = self.next_rx_keys();
                match next
                    .as_ref()
                    .and_then(|k| open_packet(pkt, pn_offset, k, largest))
                {
                    Some(o) => {
                        self.rotate_keys();
                        Some(o)
                    }
                    None => None,
                }
            }
        };
        let Some(opened) = opened else {
            return false;
        };
        if reserved_bits_set(pkt[0]) {
            self.fail(PROTOCOL_VIOLATION, "reserved bits");
            return true;
        }
        self.on_packet(now, Space::App, opened.pn, &opened.payload);
        true
    }

    fn next_rx_keys(&self) -> Option<PacketKeys> {
        let (suite, _, s) = self.app_secrets.as_ref()?;
        let mut k = PacketKeys::from_secret(*suite, &next_secret(s));
        // Header protection keys are not updated (RFC 9001 §6).
        k.hp = self.rx_keys[2].as_ref()?.hp;
        Some(k)
    }

    /// Follow a peer-initiated key update (RFC 9001 §6.2).
    fn rotate_keys(&mut self) {
        let Some((suite, c, s)) = self.app_secrets.take() else {
            return;
        };
        let (c2, s2) = (next_secret(&c), next_secret(&s));
        let hp_tx = self.tx_keys[2].as_ref().map(|k| k.hp).unwrap_or_default();
        let hp_rx = self.rx_keys[2].as_ref().map(|k| k.hp).unwrap_or_default();
        let mut tx = PacketKeys::from_secret(suite, &c2);
        tx.hp = hp_tx;
        let mut rx = PacketKeys::from_secret(suite, &s2);
        rx.hp = hp_rx;
        self.prev_rx = self.rx_keys[2].replace(rx);
        self.tx_keys[2] = Some(tx);
        self.app_secrets = Some((suite, c2, s2));
        self.key_phase = !self.key_phase;
    }

    fn on_packet(&mut self, now: u64, space: Space, pn: u64, payload: &[u8]) {
        let frames = match super::quic_frame::parse_frames(payload) {
            Ok(f) => f,
            Err(code) => {
                self.fail(code, "frame decode");
                return;
            }
        };
        let si = space as usize;
        if !self.spaces[si].record_rx(pn) {
            return; // duplicate
        }
        self.received_any = true;
        self.last_rx_time = now;
        let sp = &mut self.spaces[si];
        if sp.largest_rx.is_none_or(|l| pn > l) {
            sp.largest_rx = Some(pn);
            sp.largest_rx_time = now;
        }
        if frames.iter().any(Frame::ack_eliciting) {
            sp.ack_pending = true;
        }
        for f in frames {
            if space != Space::App && !f.allowed_in_handshake_space() {
                self.fail(PROTOCOL_VIOLATION, "frame not allowed in space");
                return;
            }
            self.on_frame(now, space, f);
            if self.close.is_some() || self.state == State::Closed {
                return;
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn on_frame(&mut self, now: u64, space: Space, f: Frame<'_>) {
        match f {
            Frame::Padding | Frame::Ping | Frame::NewToken { .. } => {}
            Frame::Ack { delay, ranges } => self.on_ack(now, space, delay, &ranges),
            Frame::Crypto { offset, data } => {
                let sp = &mut self.spaces[space as usize];
                if offset + data.len() as u64 > sp.crypto_rx.delivered + 128 * 1024 {
                    self.fail(CRYPTO_BUFFER_EXCEEDED, "crypto buffer");
                    return;
                }
                sp.crypto_rx.insert(offset, data);
                let ready = sp.crypto_rx.take();
                if !ready.is_empty() {
                    self.tls.feed(space.level(), &ready);
                    self.after_tls();
                }
            }
            Frame::Stream {
                id,
                offset,
                fin,
                data,
            } => self.on_stream(id, offset, fin, data),
            Frame::ResetStream {
                id,
                final_size,
                code,
                ..
            } => {
                if let Some(s) = self.recv_stream(id) {
                    s.recv.reset = Some(code);
                    s.recv.final_size = Some(final_size);
                }
            }
            Frame::StopSending { id, code } => {
                if let Some(s) = self.streams.get_mut(&id) {
                    if s.stopped.is_none() {
                        s.stopped = Some(code);
                        s.reset_pending = Some(code);
                    }
                }
            }
            Frame::MaxData(v) => self.send_max_data = self.send_max_data.max(v),
            Frame::MaxStreamData { id, max } => {
                if let Some(s) = self.streams.get_mut(&id) {
                    s.send_max = s.send_max.max(max);
                }
            }
            Frame::MaxStreams { bidi, max } => {
                if bidi {
                    self.peer_max_bidi = self.peer_max_bidi.max(max);
                } else {
                    self.peer_max_uni = self.peer_max_uni.max(max);
                }
            }
            Frame::DataBlocked(_)
            | Frame::StreamDataBlocked { .. }
            | Frame::StreamsBlocked { .. }
            | Frame::NewConnectionId { .. }
            | Frame::RetireConnectionId(_)
            | Frame::PathResponse(_) => {}
            Frame::PathChallenge(d) => {
                if self.path_responses.len() < 4 {
                    self.path_responses.push(d);
                }
            }
            Frame::ConnectionClose { app, code, .. } => {
                self.error = Some(ConnError::PeerClosed { app, code });
                self.state = State::Closed;
            }
            Frame::HandshakeDone => {
                // Client-only frame; the server's confirmation (RFC 9001 §4.1.2).
                self.handshake_confirmed = true;
                self.discard_space(Space::Handshake);
            }
        }
    }

    fn recv_stream(&mut self, id: u64) -> Option<&mut Stream> {
        if !is_server_initiated(id) && is_uni(id) {
            self.fail(STREAM_STATE_ERROR, "data on our uni stream");
            return None;
        }
        if is_server_initiated(id) {
            if !is_uni(id) {
                self.fail(STREAM_LIMIT_ERROR, "server bidi stream");
                return None;
            }
            if !self.streams.contains_key(&id) {
                if id / 4 >= self.cfg.max_peer_uni {
                    self.fail(STREAM_LIMIT_ERROR, "uni stream limit");
                    return None;
                }
                // Streams of a type open in order: lower ids open implicitly.
                let mut n = self.peer_uni_count;
                while n <= id / 4 {
                    let sid = n * 4 + 3;
                    self.streams
                        .insert(sid, Stream::new(0, self.cfg.uni_window));
                    self.peer_uni_opened.push(sid);
                    n += 1;
                }
                self.peer_uni_count = n;
            }
        } else if !self.streams.contains_key(&id) {
            if id < self.next_bidi {
                return None; // already closed and forgotten
            }
            self.fail(STREAM_STATE_ERROR, "unopened stream");
            return None;
        }
        self.streams.get_mut(&id)
    }

    fn on_stream(&mut self, id: u64, offset: u64, fin: bool, data: &[u8]) {
        let end = offset + data.len() as u64;
        let recv_max_data = self.recv_max_data;
        let conn_highest = self.recv_data_highest;
        let Some(s) = self.recv_stream(id) else {
            return;
        };
        if end > s.recv_max {
            self.fail(FLOW_CONTROL_ERROR, "stream flow control");
            return;
        }
        if let Some(fs) = s.recv.final_size {
            if end > fs || (fin && end != fs) {
                self.fail(FINAL_SIZE_ERROR, "final size");
                return;
            }
        }
        if fin {
            if end < s.recv.highest {
                self.fail(FINAL_SIZE_ERROR, "final size");
                return;
            }
            s.recv.final_size = Some(end);
        }
        let grow = end.saturating_sub(s.recv.highest);
        if conn_highest + grow > recv_max_data {
            self.fail(FLOW_CONTROL_ERROR, "connection flow control");
            return;
        }
        s.recv.insert(offset, data);
        self.recv_data_highest += grow;
    }

    fn after_tls(&mut self) {
        if let Some(alert) = self.tls.alert() {
            self.error = Some(ConnError::Tls(alert));
            self.close = Some(PendingClose {
                app: false,
                code: CRYPTO_ERROR_BASE + u64::from(alert),
            });
            return;
        }
        if let Some((suite, c, s)) = self.tls.take_handshake_secrets() {
            self.tx_keys[1] = Some(PacketKeys::from_secret(suite, &c));
            self.rx_keys[1] = Some(PacketKeys::from_secret(suite, &s));
        }
        if self.peer.is_none() {
            if let Some(raw) = self.tls.peer_params() {
                match TransportParams::decode_server(&raw) {
                    Ok(p) => {
                        if !self.validate_peer_params(&p) {
                            return;
                        }
                        self.apply_peer_params(p);
                    }
                    Err(code) => {
                        self.fail(code, "transport parameters");
                        return;
                    }
                }
            }
        }
        if let Some((suite, c, s)) = self.tls.take_app_secrets() {
            self.tx_keys[2] = Some(PacketKeys::from_secret(suite, &c));
            self.rx_keys[2] = Some(PacketKeys::from_secret(suite, &s));
            self.app_secrets = Some((suite, c, s));
        }
        self.pull_tls_output();
        if self.state == State::Handshaking && self.tls.is_complete() && self.tx_keys[2].is_some() {
            self.state = State::Established;
        }
    }

    /// RFC 9000 §7.3: the server's connection-ID echoes authenticate the
    /// Initial/Retry exchange.
    fn validate_peer_params(&mut self, p: &TransportParams) -> bool {
        let ok_odcid = p.original_dcid == Some(self.odcid);
        let ok_iscid = p.initial_scid == Some(self.dcid);
        let ok_retry = p.retry_scid == self.retry_scid;
        if ok_odcid && ok_iscid && ok_retry {
            true
        } else {
            self.fail(TRANSPORT_PARAMETER_ERROR, "connection id mismatch");
            false
        }
    }

    fn apply_peer_params(&mut self, p: TransportParams) {
        self.send_max_data = p.initial_max_data;
        self.peer_max_bidi = p.initial_max_streams_bidi;
        self.peer_max_uni = p.initial_max_streams_uni;
        if p.max_idle_timeout != 0 {
            self.idle_timeout_us = self.idle_timeout_us.min(p.max_idle_timeout * 1000);
        }
        self.stateless_reset_token = p.stateless_reset_token;
        self.peer = Some(p);
    }

    fn pull_tls_output(&mut self) {
        for space in [Space::Initial, Space::Handshake] {
            let out = self.tls.take_output(space.level());
            if !out.is_empty() {
                self.spaces[space as usize]
                    .crypto_tx
                    .data
                    .extend_from_slice(&out);
            }
        }
    }

    // ── ACK processing and loss detection (RFC 9002 §6) ────────────────────

    fn on_ack(&mut self, now: u64, space: Space, delay: u64, ranges: &[AckRange]) {
        let si = space as usize;
        let Some(largest) = ranges.first().map(|r| r.hi) else {
            return;
        };
        if largest >= self.spaces[si].next_pn {
            self.fail(PROTOCOL_VIOLATION, "ack of unsent packet");
            return;
        }
        let sp = &mut self.spaces[si];
        let mut newly: Vec<(u64, SentPacket)> = Vec::new();
        for r in ranges {
            let pns: Vec<u64> = sp.sent.range(r.lo..=r.hi).map(|(&pn, _)| pn).collect();
            for pn in pns {
                if let Some(p) = sp.sent.remove(&pn) {
                    newly.push((pn, p));
                }
            }
        }
        if newly.is_empty() {
            return;
        }
        sp.largest_acked = Some(sp.largest_acked.map_or(largest, |l| l.max(largest)));
        // RTT sample when the largest acknowledged is newly acked and
        // ack-eliciting.
        if let Some((_, p)) = newly.iter().find(|(pn, _)| *pn == largest) {
            if p.ack_eliciting {
                let exp = self.peer.as_ref().map_or(3, |p| p.ack_delay_exponent);
                let mut ack_delay = delay << exp;
                if space != Space::App {
                    ack_delay = 0;
                } else if self.handshake_confirmed {
                    let max = self.peer.as_ref().map_or(25, |p| p.max_ack_delay) * 1000;
                    ack_delay = ack_delay.min(max);
                }
                self.rtt.update(now.saturating_sub(p.time), ack_delay);
            }
        }
        for (_, p) in &newly {
            self.cc.on_acked(p.size as u64, p.time);
        }
        self.detect_lost(now, space);
        self.pto_count = 0;
    }

    fn detect_lost(&mut self, now: u64, space: Space) {
        let si = space as usize;
        let Some(largest_acked) = self.spaces[si].largest_acked else {
            return;
        };
        let loss_delay = (9 * self.rtt.latest.max(self.rtt.smoothed) / 8).max(GRANULARITY_US);
        let sp = &mut self.spaces[si];
        sp.loss_time = None;
        let mut lost: Vec<u64> = Vec::new();
        for (&pn, p) in sp.sent.range(..largest_acked) {
            if pn + PACKET_THRESHOLD <= largest_acked || p.time + loss_delay <= now {
                lost.push(pn);
            } else {
                let t = p.time + loss_delay;
                sp.loss_time = Some(sp.loss_time.map_or(t, |l| l.min(t)));
            }
        }
        let mut newest_lost_time = None;
        for pn in lost {
            if let Some(p) = self.spaces[si].sent.remove(&pn) {
                self.cc.in_flight = self.cc.in_flight.saturating_sub(p.size as u64);
                newest_lost_time = Some(p.time);
                self.requeue(space, p.frames);
            }
        }
        if let Some(t) = newest_lost_time {
            self.cc.on_congestion(t, now);
        }
    }

    fn requeue(&mut self, space: Space, frames: Vec<SentFrame>) {
        for f in frames {
            match f {
                SentFrame::Crypto { off, len } => {
                    self.spaces[space as usize]
                        .crypto_tx
                        .on_lost(off, len, false);
                }
                SentFrame::Stream { id, off, len, fin } => {
                    if let Some(s) = self.streams.get_mut(&id) {
                        if s.stopped.is_none() {
                            s.send.on_lost(off, len, fin);
                        }
                    }
                }
                SentFrame::MaxData => self.max_data_pending = true,
                SentFrame::MaxStreamData { id } => {
                    if let Some(s) = self.streams.get_mut(&id) {
                        s.max_data_pending = true;
                    }
                }
                SentFrame::ResetStream { id, code, .. } => {
                    if let Some(s) = self.streams.get_mut(&id) {
                        s.reset_pending = Some(code);
                    }
                }
                SentFrame::Ping => {}
            }
        }
    }

    fn discard_space(&mut self, space: Space) {
        let si = space as usize;
        match space {
            Space::Initial if self.initial_discarded => return,
            Space::Handshake if self.handshake_discarded => return,
            Space::Initial => self.initial_discarded = true,
            Space::Handshake => self.handshake_discarded = true,
            Space::App => return,
        }
        self.tx_keys[si] = None;
        self.rx_keys[si] = None;
        let sp = &mut self.spaces[si];
        for (_, p) in core::mem::take(&mut sp.sent) {
            self.cc.in_flight = self.cc.in_flight.saturating_sub(p.size as u64);
        }
        sp.loss_time = None;
        sp.last_ack_eliciting_sent = None;
        sp.ack_pending = false;
        sp.probes = 0;
        self.pto_count = 0;
    }

    // ── Timers ────────────────────────────────────────────────────────────

    fn pto_duration(&self, space: Space) -> u64 {
        let mut d = self.rtt.pto_base();
        if space == Space::App {
            d += self.peer.as_ref().map_or(25, |p| p.max_ack_delay) * 1000;
        }
        d << self.pto_count.min(16)
    }

    /// (deadline, space) of the loss-detection timer (RFC 9002 A.8).
    fn loss_timer(&self) -> Option<(u64, Space)> {
        // Earliest time-threshold loss first.
        let mut best: Option<(u64, Space)> = None;
        for s in SPACES {
            if let Some(t) = self.spaces[s as usize].loss_time {
                if best.is_none_or(|(b, _)| t < b) {
                    best = Some((t, s));
                }
            }
        }
        if best.is_some() {
            return best;
        }
        let any_in_flight = SPACES.iter().any(|&s| {
            self.spaces[s as usize]
                .sent
                .values()
                .any(|p| p.ack_eliciting)
        });
        if !any_in_flight {
            // Anti-deadlock: until the handshake is confirmed, the client
            // keeps a PTO armed so a lost server flight is recovered.
            if self.handshake_confirmed || self.state == State::Closed {
                return None;
            }
            let space = if self.tx_keys[1].is_some() {
                Space::Handshake
            } else {
                Space::Initial
            };
            let base = self.spaces[space as usize]
                .last_ack_eliciting_sent
                .unwrap_or(self.last_rx_time);
            return Some((base + self.pto_duration(space), space));
        }
        for s in SPACES {
            // RFC 9002 §6.2.1 arms the 1-RTT PTO only once the handshake is
            // confirmed; arming it from Established instead costs at most an
            // early probe, and avoids a stall when request data is lost
            // before HANDSHAKE_DONE arrives with nothing else in flight.
            if s == Space::App && self.state != State::Established {
                continue;
            }
            let sp = &self.spaces[s as usize];
            if !sp.sent.values().any(|p| p.ack_eliciting) {
                continue;
            }
            if let Some(t) = sp.last_ack_eliciting_sent {
                let d = t + self.pto_duration(s);
                if best.is_none_or(|(b, _)| d < b) {
                    best = Some((d, s));
                }
            }
        }
        best
    }

    /// Earliest instant `on_timeout` must run.
    pub fn next_timeout(&self) -> Option<u64> {
        if self.state == State::Closed {
            return None;
        }
        let idle = (self.idle_timeout_us > 0).then(|| self.last_rx_time + self.idle_timeout_us);
        match (self.loss_timer().map(|(t, _)| t), idle) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Start the idle timer at the connection's first activity (RFC 9000
    /// §10.1: the timer runs from connection start, not from time zero).
    fn arm_idle(&mut self, now: u64) {
        if !self.idle_armed {
            self.idle_armed = true;
            self.last_rx_time = now;
        }
    }

    pub fn on_timeout(&mut self, now: u64) {
        if self.state == State::Closed {
            return;
        }
        self.arm_idle(now);
        if self.idle_timeout_us > 0 && now >= self.last_rx_time + self.idle_timeout_us {
            self.error.get_or_insert(ConnError::IdleTimeout);
            self.state = State::Closed;
            return;
        }
        let Some((deadline, space)) = self.loss_timer() else {
            return;
        };
        if now < deadline {
            return;
        }
        if self.spaces[space as usize].loss_time.is_some() {
            self.detect_lost(now, space);
            return;
        }
        // PTO: two probes, and resend unacknowledged handshake data.
        self.pto_count += 1;
        let sp = &mut self.spaces[space as usize];
        sp.probes = 2;
        if space != Space::App {
            let frames: Vec<SentFrame> = sp.sent.values().flat_map(|p| p.frames.clone()).collect();
            self.requeue(space, frames);
        }
    }

    // ── Transmit ──────────────────────────────────────────────────────────

    /// Build the next datagram to send, if any.
    pub fn poll_transmit(&mut self, now: u64) -> Option<Vec<u8>> {
        if self.state == State::Closed {
            return None;
        }
        self.arm_idle(now);
        if let Some(close) = self.close.take() {
            return self.send_close(close);
        }
        // Build Handshake and 1-RTT first, then the Initial padded to make
        // the datagram reach 1200 bytes (RFC 9000 §14.1) — packet order in
        // the datagram stays Initial, Handshake, 1-RTT.
        let mut tail: Vec<u8> = Vec::new();
        for space in [Space::Handshake, Space::App] {
            if let Some(p) = self.build_packet(now, space, MAX_DATAGRAM - 64 - tail.len(), 0) {
                tail.extend_from_slice(&p);
                if space == Space::Handshake {
                    // First Handshake packet sent: Initial keys go (RFC 9001 §4.9.1).
                    self.discard_space(Space::Initial);
                }
            }
        }
        let mut dgram = Vec::new();
        if !self.initial_discarded {
            let budget = MAX_DATAGRAM.saturating_sub(tail.len());
            let min = MIN_INITIAL_DATAGRAM.saturating_sub(tail.len());
            if budget > 64 {
                if let Some(p) = self.build_packet(now, Space::Initial, budget, min) {
                    dgram = p;
                }
            }
        }
        dgram.extend_from_slice(&tail);
        if dgram.is_empty() {
            None
        } else {
            Some(dgram)
        }
    }

    fn send_close(&mut self, close: PendingClose) -> Option<Vec<u8>> {
        // Highest space with keys; before 1-RTT an application close is
        // sent as transport APPLICATION_ERROR (RFC 9000 §10.2.3).
        let space = [Space::App, Space::Handshake, Space::Initial]
            .into_iter()
            .find(|&s| self.tx_keys[s as usize].is_some())?;
        let (app, code) = if space != Space::App && close.app {
            (false, APPLICATION_ERROR)
        } else {
            (close.app, close.code)
        };
        let mut payload = Vec::new();
        Frame::ConnectionClose {
            app,
            code,
            frame_type: 0,
            reason: &[],
        }
        .encode(&mut payload);
        let si = space as usize;
        let pn = self.spaces[si].next_pn;
        self.spaces[si].next_pn += 1;
        let keys = self.tx_keys[si].as_ref()?;
        let la = self.spaces[si].largest_acked;
        let pkt = match space {
            Space::App => seal_short(self.dcid.as_slice(), self.key_phase, pn, la, &payload, keys),
            _ => {
                let ty = if space == Space::Initial {
                    LongType::Initial
                } else {
                    LongType::Handshake
                };
                let min = if space == Space::Initial {
                    MIN_INITIAL_DATAGRAM
                } else {
                    0
                };
                seal_long(
                    ty,
                    self.dcid.as_slice(),
                    self.scid.as_slice(),
                    &self.retry_token,
                    pn,
                    la,
                    &payload,
                    keys,
                    min,
                )
            }
        };
        self.state = State::Closed;
        pkt
    }

    fn ack_frame(&self, now: u64, space: Space) -> Option<Vec<u8>> {
        let sp = &self.spaces[space as usize];
        if !sp.ack_pending || sp.rx_ranges.is_empty() {
            return None;
        }
        let delay_us = now.saturating_sub(sp.largest_rx_time);
        let mut out = Vec::new();
        Frame::Ack {
            delay: if space == Space::App {
                delay_us >> 3
            } else {
                0
            },
            ranges: sp.rx_ranges.clone(),
        }
        .encode(&mut out);
        Some(out)
    }

    /// Build one packet for `space` with at most `budget` bytes on the wire.
    /// `min_len` pads it (Initial only).
    #[allow(clippy::too_many_lines)]
    fn build_packet(
        &mut self,
        now: u64,
        space: Space,
        budget: usize,
        min_len: usize,
    ) -> Option<Vec<u8>> {
        let si = space as usize;
        self.tx_keys[si].as_ref()?;
        if space == Space::App && self.state != State::Established {
            return None;
        }
        let overhead = match space {
            Space::App => 1 + self.dcid.len as usize + 4 + TAG_LEN,
            _ => 1 + 4 + 2 + 2 * 20 + 2 + self.retry_token.len() + 2 + 4 + TAG_LEN,
        };
        let room = budget.checked_sub(overhead)?;
        let mut payload: Vec<u8> = Vec::new();
        let mut frames: Vec<SentFrame> = Vec::new();
        let mut ack_eliciting = false;

        if let Some(ack) = self.ack_frame(now, space) {
            if ack.len() <= room {
                payload.extend_from_slice(&ack);
            }
        }
        // Congestion control gates new ack-eliciting data, not ACKs/probes.
        let probing = self.spaces[si].probes > 0;
        let cwnd_room = self.cc.window.saturating_sub(self.cc.in_flight) as usize;
        let can_send = probing || cwnd_room >= MAX_DATAGRAM.min(budget);

        if can_send {
            // CRYPTO: retransmissions first, then new bytes.
            let sp = &mut self.spaces[si];
            loop {
                let left = room.saturating_sub(payload.len());
                if left < 16 {
                    break;
                }
                let max_data = left - 16;
                let (off, len) = if let Some((o, l)) = sp.crypto_tx.retx.pop_front() {
                    if l as usize > max_data {
                        sp.crypto_tx
                            .retx
                            .push_front((o + max_data as u64, l - max_data as u64));
                        (o, max_data as u64)
                    } else {
                        (o, l)
                    }
                } else if sp.crypto_tx.sent < sp.crypto_tx.data.len() as u64 {
                    let o = sp.crypto_tx.sent;
                    let l = (sp.crypto_tx.data.len() as u64 - o).min(max_data as u64);
                    sp.crypto_tx.sent += l;
                    (o, l)
                } else {
                    break;
                };
                let data = &sp.crypto_tx.data[off as usize..(off + len) as usize];
                Frame::Crypto { offset: off, data }.encode(&mut payload);
                frames.push(SentFrame::Crypto { off, len });
                ack_eliciting = true;
            }
            if space == Space::App {
                self.app_frames(room, &mut payload, &mut frames, &mut ack_eliciting);
            }
        }
        if probing && !ack_eliciting && payload.len() < room {
            Frame::Ping.encode(&mut payload);
            frames.push(SentFrame::Ping);
            ack_eliciting = true;
        }
        if payload.is_empty() {
            return None;
        }
        let sp = &mut self.spaces[si];
        if ack_eliciting && sp.probes > 0 {
            sp.probes -= 1;
        }
        sp.ack_pending = false;
        let pn = sp.next_pn;
        sp.next_pn += 1;
        let la = sp.largest_acked;
        let keys = self.tx_keys[si].as_ref()?;
        let pkt = match space {
            Space::App => seal_short(self.dcid.as_slice(), self.key_phase, pn, la, &payload, keys)?,
            _ => seal_long(
                if space == Space::Initial {
                    LongType::Initial
                } else {
                    LongType::Handshake
                },
                self.dcid.as_slice(),
                self.scid.as_slice(),
                &self.retry_token,
                pn,
                la,
                &payload,
                keys,
                min_len,
            )?,
        };
        let in_flight = ack_eliciting || min_len > 0;
        if in_flight {
            self.cc.in_flight += pkt.len() as u64;
            let sp = &mut self.spaces[si];
            if ack_eliciting {
                sp.last_ack_eliciting_sent = Some(now);
            }
            sp.sent.insert(
                pn,
                SentPacket {
                    time: now,
                    size: pkt.len(),
                    ack_eliciting,
                    frames,
                },
            );
        }
        Some(pkt)
    }

    /// 1-RTT-only frames: flow-control updates, resets, path responses,
    /// stream data.
    fn app_frames(
        &mut self,
        room: usize,
        payload: &mut Vec<u8>,
        frames: &mut Vec<SentFrame>,
        ack_eliciting: &mut bool,
    ) {
        for d in core::mem::take(&mut self.path_responses) {
            if payload.len() + 9 <= room {
                Frame::PathResponse(d).encode(payload);
                *ack_eliciting = true;
            }
        }
        if self.max_data_pending && payload.len() + 9 <= room {
            Frame::MaxData(self.recv_max_data).encode(payload);
            frames.push(SentFrame::MaxData);
            self.max_data_pending = false;
            *ack_eliciting = true;
        }
        let ids: Vec<u64> = self.streams.keys().copied().collect();
        for id in &ids {
            let Some(s) = self.streams.get_mut(id) else {
                continue;
            };
            if s.max_data_pending && payload.len() + 17 <= room {
                Frame::MaxStreamData {
                    id: *id,
                    max: s.recv_max,
                }
                .encode(payload);
                frames.push(SentFrame::MaxStreamData { id: *id });
                s.max_data_pending = false;
                *ack_eliciting = true;
            }
            if let Some(code) = s.reset_pending {
                if payload.len() + 25 <= room {
                    let final_size = s.send.sent;
                    Frame::ResetStream {
                        id: *id,
                        code,
                        final_size,
                    }
                    .encode(payload);
                    frames.push(SentFrame::ResetStream {
                        id: *id,
                        code,
                        final_size,
                    });
                    s.reset_pending = None;
                    s.send.retx.clear();
                    s.send.data.truncate(final_size as usize);
                    s.send.fin_sent = true;
                    *ack_eliciting = true;
                }
            }
        }
        for id in ids {
            loop {
                let left = room.saturating_sub(payload.len());
                if left < 24 {
                    return;
                }
                let max_data = left - 24;
                let conn_credit = self.send_max_data.saturating_sub(self.sent_data);
                let Some(s) = self.streams.get_mut(&id) else {
                    break;
                };
                if s.stopped.is_some() || !s.send.has_pending() {
                    break;
                }
                let (off, len, new) = if let Some((o, l)) = s.send.retx.pop_front() {
                    if l as usize > max_data {
                        s.send
                            .retx
                            .push_front((o + max_data as u64, l - max_data as u64));
                        (o, max_data as u64, false)
                    } else {
                        (o, l, false)
                    }
                } else {
                    let o = s.send.sent;
                    let avail = s.send.data.len() as u64 - o;
                    let credit = s.send_max.saturating_sub(o).min(conn_credit);
                    let l = avail.min(credit).min(max_data as u64);
                    if l == 0 && !(avail == 0 && s.send.fin && !s.send.fin_sent) {
                        break; // blocked by flow control
                    }
                    (o, l, true)
                };
                let end = off + len;
                let fin = s.send.fin && end == s.send.data.len() as u64;
                if new {
                    s.send.sent = end;
                    self.sent_data += len;
                }
                if fin {
                    s.send.fin_sent = true;
                }
                let data = &s.send.data[off as usize..end as usize];
                Frame::Stream {
                    id,
                    offset: off,
                    fin,
                    data,
                }
                .encode(payload);
                frames.push(SentFrame::Stream { id, off, len, fin });
                *ack_eliciting = true;
            }
        }
    }

    // ── Stream API (for HTTP/3) ───────────────────────────────────────────

    /// Open a bidirectional stream (a request).
    pub fn open_bidi(&mut self) -> Option<u64> {
        if self.state != State::Established || self.next_bidi / 4 >= self.peer_max_bidi {
            return None;
        }
        let id = self.next_bidi;
        self.next_bidi += 4;
        let send_max = self
            .peer
            .as_ref()
            .map_or(0, |p| p.initial_max_stream_data_bidi_remote);
        self.streams
            .insert(id, Stream::new(send_max, self.cfg.stream_window));
        Some(id)
    }

    /// Open a unidirectional stream (HTTP/3 control stream).
    pub fn open_uni(&mut self) -> Option<u64> {
        if self.state != State::Established || self.next_uni / 4 >= self.peer_max_uni {
            return None;
        }
        let id = self.next_uni;
        self.next_uni += 4;
        let send_max = self
            .peer
            .as_ref()
            .map_or(0, |p| p.initial_max_stream_data_uni);
        let mut s = Stream::new(send_max, 0);
        s.recv.final_size = Some(0);
        self.streams.insert(id, s);
        Some(id)
    }

    /// Queue `data` on a locally opened stream; `fin` ends it.
    pub fn stream_send(&mut self, id: u64, data: &[u8], fin: bool) -> bool {
        let Some(s) = self.streams.get_mut(&id) else {
            return false;
        };
        if s.send.fin || s.stopped.is_some() || is_server_initiated(id) {
            return false;
        }
        s.send.data.extend_from_slice(data);
        s.send.fin = fin;
        true
    }

    /// Take received bytes from a stream: (data, fin reached).  Returns
    /// `Err(code)` when the peer reset the stream.
    pub fn stream_recv(&mut self, id: u64) -> Result<(Vec<u8>, bool), u64> {
        let Some(s) = self.streams.get_mut(&id) else {
            return Ok((Vec::new(), false));
        };
        if let Some(code) = s.recv.reset {
            return Err(code);
        }
        let data = s.recv.take();
        let fin = s.recv.finished();
        // Extend credit once half the window has been consumed.
        if !fin && s.recv.consumed + s.recv_window / 2 > s.recv_max {
            s.recv_max = s.recv.consumed + s.recv_window;
            s.max_data_pending = true;
        }
        let n = data.len() as u64;
        self.recv_conn_consumed(n);
        Ok((data, fin))
    }

    fn recv_conn_consumed(&mut self, n: u64) {
        if n == 0 {
            return;
        }
        // Connection credit: approximate consumption by the highest offsets
        // seen; extend when less than half the window remains.
        let window = self.cfg.conn_window;
        if self.recv_data_highest + window / 2 > self.recv_max_data {
            self.recv_max_data = self.recv_data_highest + window;
            self.max_data_pending = true;
        }
    }

    /// Peer-opened unidirectional streams not yet reported.
    pub fn take_new_peer_streams(&mut self) -> Vec<u64> {
        core::mem::take(&mut self.peer_uni_opened)
    }

    /// Bytes queued on a stream that the peer has not acknowledged yet are
    /// not tracked; this reports whether everything was at least sent.
    pub fn stream_send_done(&self, id: u64) -> bool {
        self.streams.get(&id).is_none_or(|s| !s.send.has_pending())
    }
}
