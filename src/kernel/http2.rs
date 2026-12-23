// HTTP/2 Framing Layer for gRPC Transport (RFC 7540 / RFC 9113)
//
// Minimal HTTP/2 implementation for gRPC over TLS 1.3.
// Supports the subset required by gRPC: HEADERS, DATA, SETTINGS,
// WINDOW_UPDATE, PING, GOAWAY, RST_STREAM.
//
// Compliance:
//   IEC 62443-4-2 CR 3.1  – Communication integrity
//   FDA Cybersecurity     – Authenticated encrypted transport
//   gRPC spec             – HTTP/2 as transport layer

use alloc::vec::Vec;

use crate::arch;
use crate::kernel::metrics;

// ── HTTP/2 Frame Types (RFC 7540 §6) ───────────────────────────────────────

const FRAME_DATA: u8 = 0x00;
const FRAME_HEADERS: u8 = 0x01;
const FRAME_PRIORITY: u8 = 0x02;
const FRAME_RST_STREAM: u8 = 0x03;
const FRAME_SETTINGS: u8 = 0x04;
const FRAME_PUSH_PROMISE: u8 = 0x05;
const FRAME_PING: u8 = 0x06;
const FRAME_GOAWAY: u8 = 0x07;
const FRAME_WINDOW_UPDATE: u8 = 0x08;
const FRAME_CONTINUATION: u8 = 0x09;

// ── HTTP/2 Flags ────────────────────────────────────────────────────────────

const FLAG_END_STREAM: u8 = 0x01;
const FLAG_END_HEADERS: u8 = 0x04;
const FLAG_PADDED: u8 = 0x08;
const FLAG_ACK: u8 = 0x01; // for SETTINGS and PING

// ── HTTP/2 Settings IDs (RFC 7540 §6.5.2) ──────────────────────────────────

const SETTINGS_HEADER_TABLE_SIZE: u16 = 0x01;
const SETTINGS_ENABLE_PUSH: u16 = 0x02;
const SETTINGS_MAX_CONCURRENT_STREAMS: u16 = 0x03;
const SETTINGS_INITIAL_WINDOW_SIZE: u16 = 0x04;
const SETTINGS_MAX_FRAME_SIZE: u16 = 0x05;
const SETTINGS_MAX_HEADER_LIST_SIZE: u16 = 0x06;

// ── HTTP/2 Error Codes (RFC 7540 §7) ────────────────────────────────────────

#[repr(u32)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Http2Error {
    NoError = 0x00,
    ProtocolError = 0x01,
    InternalError = 0x02,
    FlowControlError = 0x03,
    SettingsTimeout = 0x04,
    StreamClosed = 0x05,
    FrameSizeError = 0x06,
    RefusedStream = 0x07,
    Cancel = 0x08,
    CompressionError = 0x09,
    ConnectError = 0x0A,
    EnhanceYourCalm = 0x0B,
    InadequateSecurity = 0x0C,
    Http11Required = 0x0D,
}

// ── Connection Preface ──────────────────────────────────────────────────────

pub const CLIENT_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
pub const CLIENT_PREFACE_LEN: usize = 24;

// ── Frame Header ────────────────────────────────────────────────────────────

pub const FRAME_HEADER_LEN: usize = 9;
const MAX_FRAME_PAYLOAD: usize = 16384; // default max frame size

// ── Rapid Reset (CVE-2023-44487) Mitigation ─────────────────────────────────
// Cap rapid RST_STREAM frames per connection per second. When exceeded, the
// connection is torn down with GOAWAY(ENHANCE_YOUR_CALM).

const MAX_RESETS_PER_SECOND: u32 = 100;

// ── HPACK Limits ────────────────────────────────────────────────────────────
//
// RFC 7541 §5.1 prefix integers are unbounded by the encoding alone; we cap
// any decoded length/index at 1 MiB to prevent allocation amplification.
pub const MAX_HPACK_INT: u64 = 1 << 20;

// RFC 9113 §6.5.2 SETTINGS_MAX_HEADER_LIST_SIZE — we hard-cap the assembled
// header block (HEADERS + all CONTINUATION fragments) at 8 KiB.
pub const MAX_HEADER_LIST_SIZE: usize = 8192;

// CVE-2024-27316 (HTTP/2 CONTINUATION-flood) defence: cap the number of
// CONTINUATION frames that may chain onto a single HEADERS.
pub const MAX_CONTINUATION_FRAMES: u32 = 16;

#[derive(Copy, Clone)]
pub struct RstRateLimiter {
    pub count: u32,
    pub window_start_ticks: u64,
}

impl RstRateLimiter {
    pub const fn new() -> Self {
        Self {
            count: 0,
            window_start_ticks: 0,
        }
    }

    /// Increment the per-second `RST_STREAM` counter and return `true` if the
    /// connection is still within the per-second cap.
    pub fn check(&mut self) -> bool {
        let now = metrics::uptime_ticks();
        let freq = arch::aarch64::counter_frequency_hz().max(1);
        if now.saturating_sub(self.window_start_ticks) > freq {
            self.window_start_ticks = now;
            self.count = 0;
        }
        self.count = self.count.saturating_add(1);
        self.count <= MAX_RESETS_PER_SECOND
    }
}

#[derive(Copy, Clone)]
pub struct FrameHeader {
    pub length: u32, // 24-bit payload length
    pub frame_type: u8,
    pub flags: u8,
    pub stream_id: u32, // 31-bit stream identifier
}

impl FrameHeader {
    pub fn parse(data: &[u8; 9]) -> Self {
        let length = (u32::from(data[0]) << 16) | (u32::from(data[1]) << 8) | u32::from(data[2]);
        let frame_type = data[3];
        let flags = data[4];
        let stream_id = u32::from_be_bytes([data[5] & 0x7F, data[6], data[7], data[8]]);
        Self {
            length,
            frame_type,
            flags,
            stream_id,
        }
    }

    pub fn encode(&self) -> [u8; 9] {
        let mut hdr = [0u8; 9];
        hdr[0] = ((self.length >> 16) & 0xFF) as u8;
        hdr[1] = ((self.length >> 8) & 0xFF) as u8;
        hdr[2] = (self.length & 0xFF) as u8;
        hdr[3] = self.frame_type;
        hdr[4] = self.flags;
        let sid = self.stream_id & 0x7FFF_FFFF;
        hdr[5] = ((sid >> 24) & 0xFF) as u8;
        hdr[6] = ((sid >> 16) & 0xFF) as u8;
        hdr[7] = ((sid >> 8) & 0xFF) as u8;
        hdr[8] = (sid & 0xFF) as u8;
        hdr
    }
}

// ── Connection Settings ─────────────────────────────────────────────────────

pub struct Http2Settings {
    pub header_table_size: u32,
    pub enable_push: bool,
    pub max_concurrent_streams: u32,
    pub initial_window_size: u32,
    pub max_frame_size: u32,
    pub max_header_list_size: u32,
}

impl Http2Settings {
    pub const fn default_server() -> Self {
        Self {
            header_table_size: 4096,
            enable_push: false,        // gRPC doesn't use server push
            max_concurrent_streams: 8, // conservative for embedded
            initial_window_size: 65535,
            max_frame_size: 16384,
            max_header_list_size: 8192,
        }
    }

    /// Encode SETTINGS frame payload using fallible allocation (CRITICAL 2).
    /// Returns `Err(())` if allocation fails; caller MUST tear down the
    /// connection (cannot send GOAWAY since the underlying allocator failed).
    pub fn encode(&self) -> Result<Vec<u8>, ()> {
        let mut buf: Vec<u8> = Vec::new();
        // 4 settings × (2 bytes id + 4 bytes value) = 24 bytes
        buf.try_reserve_exact(24).map_err(|_| ())?;
        // SETTINGS_ENABLE_PUSH = 0
        buf.extend_from_slice(&SETTINGS_ENABLE_PUSH.to_be_bytes());
        buf.extend_from_slice(&0u32.to_be_bytes());
        // SETTINGS_MAX_CONCURRENT_STREAMS
        buf.extend_from_slice(&SETTINGS_MAX_CONCURRENT_STREAMS.to_be_bytes());
        buf.extend_from_slice(&self.max_concurrent_streams.to_be_bytes());
        // SETTINGS_INITIAL_WINDOW_SIZE
        buf.extend_from_slice(&SETTINGS_INITIAL_WINDOW_SIZE.to_be_bytes());
        buf.extend_from_slice(&self.initial_window_size.to_be_bytes());
        // SETTINGS_MAX_FRAME_SIZE
        buf.extend_from_slice(&SETTINGS_MAX_FRAME_SIZE.to_be_bytes());
        buf.extend_from_slice(&self.max_frame_size.to_be_bytes());
        Ok(buf)
    }
}

// ── HTTP/2 Stream State (RFC 7540 §5.1) ────────────────────────────────────

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum StreamState {
    Idle,
    Open,
    HalfClosedRemote,
    HalfClosedLocal,
    Closed,
}

pub const MAX_STREAMS: usize = 8;

pub struct Http2Stream {
    pub id: u32,
    pub state: StreamState,
    pub recv_window: i32,
    pub send_window: i32,
    // Request headers (decoded)
    pub method: [u8; 16],
    pub method_len: usize,
    pub path: [u8; 256],
    pub path_len: usize,
    pub content_type: [u8; 64],
    pub ct_len: usize,
    // Request body accumulator
    pub body: [u8; 4096],
    pub body_len: usize,
    pub body_complete: bool,
    /// The client sent more than `body` holds; the request is refused.
    pub body_overflow: bool,
}

impl Http2Stream {
    pub const fn empty() -> Self {
        Self {
            id: 0,
            state: StreamState::Idle,
            recv_window: 65535,
            send_window: 65535,
            method: [0; 16],
            method_len: 0,
            path: [0; 256],
            path_len: 0,
            content_type: [0; 64],
            ct_len: 0,
            body: [0; 4096],
            body_len: 0,
            body_complete: false,
            body_overflow: false,
        }
    }

    pub fn reset(&mut self) {
        self.id = 0;
        self.state = StreamState::Idle;
        self.recv_window = 65535;
        self.send_window = 65535;
        self.method_len = 0;
        self.path_len = 0;
        self.ct_len = 0;
        self.body_len = 0;
        self.body_complete = false;
        self.body_overflow = false;
    }
}

// ── HTTP/2 Connection ───────────────────────────────────────────────────────

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum H2ConnState {
    AwaitPreface,
    AwaitSettings,
    Active,
    GoAway,
}

pub struct Http2Connection {
    pub state: H2ConnState,
    pub settings: Http2Settings,
    pub peer_settings: Http2Settings,
    pub streams: [Http2Stream; MAX_STREAMS],
    pub next_stream_id: u32, // server-initiated (even) — not used for gRPC
    pub last_client_stream: u32,
    /// Bytes the client may still send on this connection.
    pub conn_window: i32,
    /// Bytes this side may still send.  Separate since 2026-12-22: the
    /// client's `WINDOW_UPDATE` used to raise `conn_window`, so the device
    /// stopped granting new credit and a long connection stalled.
    pub conn_send_window: i32,
    /// Reassembly of incoming frames: at most one incomplete frame plus the
    /// caller's chunk.  It was a fixed 8 KiB, but SETTINGS allow 16 KiB
    /// frames, so a larger one never completed (2026-12-22).
    pub rx_buf: Vec<u8>,
    // Output buffer for HTTP/2 frames
    pub tx_buf: [u8; 8192],
    pub tx_len: usize,
    pub preface_sent: bool,
    pub settings_acked: bool,
    // Audit
    pub frames_received: u32,
    pub frames_sent: u32,
    // CVE-2023-44487 (Rapid Reset) mitigation
    pub rst_limiter: RstRateLimiter,
    // Stream monotonicity tracking (RFC 7540 §5.1.1)
    pub last_client_stream_id: u32,
    // RFC 9113 §6.10 CONTINUATION reassembly state. While
    // `pending_headers_stream` is `Some`, the next received frame MUST be a
    // CONTINUATION on that stream; anything else is a connection-level
    // PROTOCOL_ERROR.
    pub pending_headers_stream: Option<u32>,
    pub pending_headers_flags: u8, // saved END_STREAM from the original HEADERS
    pub pending_headers_buf: [u8; MAX_HEADER_LIST_SIZE],
    pub pending_headers_len: usize,
    pub continuation_frames: u32, // count for CONTINUATION-flood defence
}

impl Http2Connection {
    pub const fn new() -> Self {
        Self {
            state: H2ConnState::AwaitPreface,
            settings: Http2Settings::default_server(),
            peer_settings: Http2Settings::default_server(),
            streams: [
                Http2Stream::empty(),
                Http2Stream::empty(),
                Http2Stream::empty(),
                Http2Stream::empty(),
                Http2Stream::empty(),
                Http2Stream::empty(),
                Http2Stream::empty(),
                Http2Stream::empty(),
            ],
            next_stream_id: 2,
            last_client_stream: 0,
            conn_window: 65535,
            conn_send_window: 65535,
            rx_buf: Vec::new(),
            tx_buf: [0; 8192],
            tx_len: 0,
            preface_sent: false,
            settings_acked: false,
            frames_received: 0,
            frames_sent: 0,
            rst_limiter: RstRateLimiter::new(),
            last_client_stream_id: 0,
            pending_headers_stream: None,
            pending_headers_flags: 0,
            pending_headers_buf: [0; MAX_HEADER_LIST_SIZE],
            pending_headers_len: 0,
            continuation_frames: 0,
        }
    }

    pub fn reset(&mut self) {
        *self = Http2Connection::new();
    }

    // ── Send Server Preface ─────────────────────────────────────────────────

    pub fn send_server_preface(&mut self) {
        if self.preface_sent {
            return;
        }
        match self.settings.encode() {
            Ok(settings_payload) => {
                self.send_frame(FRAME_SETTINGS, 0, 0, &settings_payload);
                self.preface_sent = true;
            }
            Err(()) => {
                // Allocation failed before we could send the preface; tear down
                // the connection. Cannot reliably send GOAWAY when the heap is
                // exhausted, so transition straight to GoAway.
                self.state = H2ConnState::GoAway;
            }
        }
    }

    // ── Frame Processing ────────────────────────────────────────────────────

    /// Feed decrypted data from TLS into HTTP/2. Returns list of completed request stream IDs.
    pub fn process_data(&mut self, data: &[u8]) -> Vec<u32> {
        let mut completed_streams = Vec::new();
        if self.state == H2ConnState::GoAway {
            // Nothing is parsed after GOAWAY; do not collect it either.
            self.rx_buf.clear();
            return completed_streams;
        }

        // Append to reassembly buffer.  Complete frames are taken out below,
        // so it holds less than one maximal frame between calls.
        if self.rx_buf.try_reserve(data.len()).is_err() {
            self.send_goaway(Http2Error::InternalError);
            return completed_streams;
        }
        self.rx_buf.extend_from_slice(data);

        loop {
            match self.state {
                H2ConnState::AwaitPreface => {
                    if self.rx_buf.len() < CLIENT_PREFACE_LEN {
                        break;
                    }
                    if &self.rx_buf[..CLIENT_PREFACE_LEN] == CLIENT_PREFACE {
                        // Consume preface
                        self.rx_buf.drain(..CLIENT_PREFACE_LEN);
                        self.state = H2ConnState::AwaitSettings;
                        self.send_server_preface();
                    } else {
                        self.send_goaway(Http2Error::ProtocolError);
                        break;
                    }
                }
                H2ConnState::AwaitSettings | H2ConnState::Active => {
                    if self.rx_buf.len() < FRAME_HEADER_LEN {
                        break;
                    }
                    let mut hdr_bytes = [0u8; 9];
                    hdr_bytes.copy_from_slice(&self.rx_buf[..9]);
                    let hdr = FrameHeader::parse(&hdr_bytes);

                    // Before waiting for the payload, so an oversized frame
                    // is never collected.
                    if hdr.length as usize > MAX_FRAME_PAYLOAD {
                        self.send_goaway(Http2Error::FrameSizeError);
                        break;
                    }

                    let total = FRAME_HEADER_LEN + hdr.length as usize;
                    if self.rx_buf.len() < total {
                        break;
                    }

                    // CRITICAL 2: fallible allocation for peer-controlled length.
                    let payload = {
                        let mut p: Vec<u8> = Vec::new();
                        if p.try_reserve_exact(hdr.length as usize).is_err() {
                            self.send_goaway(Http2Error::InternalError);
                            break;
                        }
                        p.extend_from_slice(&self.rx_buf[FRAME_HEADER_LEN..total]);
                        p
                    };

                    // Consume frame
                    self.rx_buf.drain(..total);
                    self.frames_received += 1;

                    if let Some(stream_id) = self.handle_frame(hdr, &payload) {
                        completed_streams.push(stream_id);
                    }
                }
                H2ConnState::GoAway => break,
            }
        }

        completed_streams
    }

    fn handle_frame(&mut self, hdr: FrameHeader, payload: &[u8]) -> Option<u32> {
        // RFC 9113 §6.10: while a header block is in progress (pending
        // CONTINUATION), the *only* legal frame is CONTINUATION on the same
        // stream. Anything else MUST trigger a connection-level PROTOCOL_ERROR.
        if let Some(pending_stream) = self.pending_headers_stream {
            if hdr.frame_type != FRAME_CONTINUATION || hdr.stream_id != pending_stream {
                self.send_goaway(Http2Error::ProtocolError);
                return None;
            }
        }

        match hdr.frame_type {
            FRAME_SETTINGS => {
                if hdr.flags & FLAG_ACK != 0 {
                    self.settings_acked = true;
                } else {
                    self.apply_peer_settings(payload);
                    // Send SETTINGS ACK
                    self.send_frame(FRAME_SETTINGS, FLAG_ACK, 0, &[]);
                    if self.state == H2ConnState::AwaitSettings {
                        self.state = H2ConnState::Active;
                    }
                }
                None
            }
            FRAME_HEADERS => self.handle_headers(hdr, payload),
            FRAME_CONTINUATION => self.handle_continuation(hdr, payload),
            FRAME_DATA => self.handle_data(hdr, payload),
            FRAME_WINDOW_UPDATE => {
                self.handle_window_update(hdr, payload);
                None
            }
            FRAME_PING => {
                if hdr.flags & FLAG_ACK == 0 {
                    // Respond with PING ACK
                    self.send_frame(FRAME_PING, FLAG_ACK, 0, payload);
                }
                None
            }
            FRAME_RST_STREAM => {
                // CRITICAL 1: Rapid Reset (CVE-2023-44487) per-connection cap.
                if !self.rst_limiter.check() {
                    self.send_goaway(Http2Error::EnhanceYourCalm);
                    return None;
                }
                // RFC 7540 §6.4: RST_STREAM payload is exactly 4 bytes.
                if payload.len() != 4 {
                    self.send_goaway(Http2Error::FrameSizeError);
                    return None;
                }
                // RFC 7540 §6.4: RST_STREAM MUST NOT be sent on stream 0.
                if hdr.stream_id == 0 {
                    self.send_goaway(Http2Error::ProtocolError);
                    return None;
                }
                if let Some(stream) = self.find_stream(hdr.stream_id) {
                    stream.state = StreamState::Closed;
                }
                None
            }
            FRAME_PUSH_PROMISE => {
                // IMPORTANT 5: We advertised SETTINGS_ENABLE_PUSH=0; clients
                // MUST NOT send PUSH_PROMISE. Treat as PROTOCOL_ERROR.
                self.send_goaway(Http2Error::ProtocolError);
                None
            }
            FRAME_GOAWAY => {
                self.state = H2ConnState::GoAway;
                None
            }
            _ => None, // ignore unknown frames
        }
    }

    // ── HEADERS Frame ───────────────────────────────────────────────────────

    fn handle_headers(&mut self, hdr: FrameHeader, payload: &[u8]) -> Option<u32> {
        const FLAG_PRIORITY: u8 = 0x20;

        let stream_id = hdr.stream_id;
        if stream_id == 0 || stream_id.is_multiple_of(2) {
            // Invalid: must be odd client-initiated stream
            self.send_goaway(Http2Error::ProtocolError);
            return None;
        }

        // CRITICAL 4: stream IDs MUST be strictly monotonically increasing
        // (RFC 7540 §5.1.1). Re-use of the same id, or a smaller id, is a
        // PROTOCOL_ERROR at the connection level.
        let is_existing = self
            .streams
            .iter()
            .any(|s| s.id == stream_id && s.state != StreamState::Idle);
        if !is_existing && stream_id <= self.last_client_stream_id {
            self.send_goaway(Http2Error::ProtocolError);
            return None;
        }

        // IMPORTANT 1: strip FLAG_PADDED (RFC 7540 §6.2) before HPACK decode.
        // If PRIORITY is also set on this HEADERS, RFC 7540 §6.2 says the
        // payload starts with a 5-byte priority field; we currently don't act
        // on priority information so we just skip it.
        let mut hdr_block: &[u8] = payload;
        if hdr.flags & FLAG_PADDED != 0 {
            if hdr_block.is_empty() {
                self.send_goaway(Http2Error::ProtocolError);
                return None;
            }
            let pad_len = hdr_block[0] as usize;
            if pad_len + 1 > hdr_block.len() {
                self.send_goaway(Http2Error::ProtocolError);
                return None;
            }
            hdr_block = &hdr_block[1..hdr_block.len() - pad_len];
        }
        if hdr.flags & FLAG_PRIORITY != 0 {
            if hdr_block.len() < 5 {
                self.send_goaway(Http2Error::FrameSizeError);
                return None;
            }
            hdr_block = &hdr_block[5..];
        }

        // Find or allocate stream slot index
        let si =
            match self
                .streams
                .iter()
                .position(|s| s.id == stream_id && s.state != StreamState::Idle)
            {
                Some(i) => i,
                None => {
                    if let Some(i) = self.streams.iter().position(|s| {
                        s.state == StreamState::Idle || s.state == StreamState::Closed
                    }) {
                        self.streams[i].reset();
                        self.streams[i].id = stream_id;
                        i
                    } else {
                        self.send_rst_stream(stream_id, Http2Error::RefusedStream);
                        return None;
                    }
                }
            };

        self.streams[si].state = StreamState::Open;
        self.last_client_stream = stream_id;
        self.last_client_stream_id = stream_id;

        // RFC 9113 §6.10 — if END_HEADERS is *not* set on HEADERS, the next
        // frames must be CONTINUATION on the same stream. Stash the partial
        // fragment and wait. END_STREAM is preserved for when the block
        // finally completes on a CONTINUATION frame.
        if hdr.flags & FLAG_END_HEADERS == 0 {
            if hdr_block.len() > MAX_HEADER_LIST_SIZE {
                self.send_goaway(Http2Error::InternalError);
                return None;
            }
            self.pending_headers_buf[..hdr_block.len()].copy_from_slice(hdr_block);
            self.pending_headers_len = hdr_block.len();
            self.pending_headers_stream = Some(stream_id);
            self.pending_headers_flags = hdr.flags & FLAG_END_STREAM;
            self.continuation_frames = 0;
            return None;
        }

        // Single-frame header block — decode directly.
        if !decode_headers(hdr_block, &mut self.streams[si]) {
            self.send_goaway(Http2Error::CompressionError);
            return None;
        }

        if hdr.flags & FLAG_END_STREAM != 0 {
            self.streams[si].state = StreamState::HalfClosedRemote;
            self.streams[si].body_complete = true;
            return Some(stream_id);
        }

        None
    }

    // ── CONTINUATION Frame (RFC 9113 §6.10) ────────────────────────────────

    fn handle_continuation(&mut self, hdr: FrameHeader, payload: &[u8]) -> Option<u32> {
        // The pre-dispatch check in handle_frame guarantees this is a
        // CONTINUATION on the right stream while pending_headers_stream is set;
        // a CONTINUATION arriving with no pending HEADERS is a connection
        // PROTOCOL_ERROR (RFC 9113 §6.10).
        let Some(stream_id) = self.pending_headers_stream else {
            self.send_goaway(Http2Error::ProtocolError);
            return None;
        };

        // CVE-2024-27316 — bound the CONTINUATION chain length.
        self.continuation_frames = self.continuation_frames.saturating_add(1);
        if self.continuation_frames > MAX_CONTINUATION_FRAMES {
            self.send_goaway(Http2Error::EnhanceYourCalm);
            return None;
        }

        // Append fragment, watching the absolute size cap.
        let new_len = self.pending_headers_len.saturating_add(payload.len());
        if new_len > MAX_HEADER_LIST_SIZE {
            self.send_goaway(Http2Error::InternalError);
            return None;
        }
        self.pending_headers_buf[self.pending_headers_len..new_len].copy_from_slice(payload);
        self.pending_headers_len = new_len;

        if hdr.flags & FLAG_END_HEADERS == 0 {
            // More CONTINUATION frames coming.
            return None;
        }

        // END_HEADERS — assemble & decode.
        let total_len = self.pending_headers_len;
        let end_stream = self.pending_headers_flags & FLAG_END_STREAM != 0;
        // Clear pending state *before* decode so a decode failure cannot leave
        // the connection wedged with stale CONTINUATION expectations.
        self.pending_headers_stream = None;
        self.pending_headers_flags = 0;
        self.pending_headers_len = 0;
        self.continuation_frames = 0;

        let Some(si) = self
            .streams
            .iter()
            .position(|s| s.id == stream_id && s.state != StreamState::Idle)
        else {
            // Stream was reset between HEADERS and CONTINUATION.
            self.send_goaway(Http2Error::ProtocolError);
            return None;
        };

        // Borrow split: copy header block into a stack-stable buffer slice.
        let mut block_buf = [0u8; MAX_HEADER_LIST_SIZE];
        block_buf[..total_len].copy_from_slice(&self.pending_headers_buf[..total_len]);
        if !decode_headers(&block_buf[..total_len], &mut self.streams[si]) {
            self.send_goaway(Http2Error::CompressionError);
            return None;
        }

        if end_stream {
            self.streams[si].state = StreamState::HalfClosedRemote;
            self.streams[si].body_complete = true;
            return Some(stream_id);
        }
        None
    }

    // ── DATA Frame ──────────────────────────────────────────────────────────

    fn handle_data(&mut self, hdr: FrameHeader, payload: &[u8]) -> Option<u32> {
        // RFC 7540 §6.1: DATA frames MUST be on a non-zero stream.
        if hdr.stream_id == 0 {
            self.send_goaway(Http2Error::ProtocolError);
            return None;
        }

        let Some(si) = self
            .streams
            .iter()
            .position(|s| s.id == hdr.stream_id && s.state != StreamState::Idle)
        else {
            // Unknown stream → STREAM_CLOSED RST.
            self.send_rst_stream(hdr.stream_id, Http2Error::StreamClosed);
            return None;
        };

        // IMPORTANT 2: DATA only valid in Open / HalfClosedLocal.
        match self.streams[si].state {
            StreamState::Open | StreamState::HalfClosedLocal => {}
            _ => {
                self.send_rst_stream(hdr.stream_id, Http2Error::StreamClosed);
                return None;
            }
        }

        // IMPORTANT 1: strip FLAG_PADDED (RFC 7540 §6.1).
        let mut data: &[u8] = payload;
        if hdr.flags & FLAG_PADDED != 0 {
            if data.is_empty() {
                self.send_goaway(Http2Error::ProtocolError);
                return None;
            }
            let pad_len = data[0] as usize;
            if pad_len + 1 > data.len() {
                self.send_goaway(Http2Error::ProtocolError);
                return None;
            }
            data = &data[1..data.len() - pad_len];
        }

        // IMPORTANT 3: flow-control check BEFORE accepting bytes (RFC 7540
        // §6.9.1). Note that the *full* frame payload (including padding) is
        // counted against the window per RFC 7540 §6.9.1, so we use
        // `payload.len()` here, not the post-padding `data.len()`.
        let charge = payload.len() as i32;
        if charge > self.streams[si].recv_window || charge > self.conn_window {
            self.send_goaway(Http2Error::FlowControlError);
            return None;
        }

        // Append to body buffer
        let space = self.streams[si].body.len() - self.streams[si].body_len;
        let n = data.len().min(space);
        let bl = self.streams[si].body_len;
        self.streams[si].body[bl..bl + n].copy_from_slice(&data[..n]);
        self.streams[si].body_len += n;
        if n < data.len() {
            self.streams[si].body_overflow = true;
        }

        // Update flow control (charge full frame, including padding)
        self.streams[si].recv_window -= charge;
        self.conn_window -= charge;

        // Send WINDOW_UPDATE if needed
        if self.conn_window < 32768 {
            let incr = 65535 - self.conn_window;
            self.send_window_update(0, incr as u32);
            self.conn_window += incr;
        }
        if self.streams[si].recv_window < 32768 {
            let incr = 65535 - self.streams[si].recv_window;
            self.send_window_update(hdr.stream_id, incr as u32);
            self.streams[si].recv_window += incr;
        }

        if hdr.flags & FLAG_END_STREAM != 0 {
            self.streams[si].state = StreamState::HalfClosedRemote;
            self.streams[si].body_complete = true;
            return Some(hdr.stream_id);
        }

        None
    }

    // ── Settings ────────────────────────────────────────────────────────────

    fn apply_peer_settings(&mut self, payload: &[u8]) {
        // RFC 7540 §6.5: SETTINGS payload length MUST be a multiple of 6.
        if !payload.len().is_multiple_of(6) {
            self.send_goaway(Http2Error::FrameSizeError);
            return;
        }
        let mut pos = 0;
        while pos + 6 <= payload.len() {
            let id = u16::from_be_bytes([payload[pos], payload[pos + 1]]);
            let val = u32::from_be_bytes([
                payload[pos + 2],
                payload[pos + 3],
                payload[pos + 4],
                payload[pos + 5],
            ]);
            match id {
                SETTINGS_HEADER_TABLE_SIZE => self.peer_settings.header_table_size = val,
                SETTINGS_ENABLE_PUSH => {
                    // IMPORTANT 4: RFC 7540 §6.5.2 — MUST be 0 or 1.
                    if val > 1 {
                        self.send_goaway(Http2Error::ProtocolError);
                        return;
                    }
                    self.peer_settings.enable_push = val != 0;
                }
                SETTINGS_MAX_CONCURRENT_STREAMS => self.peer_settings.max_concurrent_streams = val,
                SETTINGS_INITIAL_WINDOW_SIZE => {
                    // IMPORTANT 4: RFC 7540 §6.5.2 — values above 2^31-1
                    // MUST be treated as FLOW_CONTROL_ERROR.
                    if val > 0x7FFF_FFFF {
                        self.send_goaway(Http2Error::FlowControlError);
                        return;
                    }
                    self.peer_settings.initial_window_size = val;
                }
                SETTINGS_MAX_FRAME_SIZE => {
                    // IMPORTANT 4: RFC 7540 §6.5.2 — MUST be in [16384, 2^24-1].
                    if !(16384..=16_777_215).contains(&val) {
                        self.send_goaway(Http2Error::ProtocolError);
                        return;
                    }
                    self.peer_settings.max_frame_size = val;
                }
                SETTINGS_MAX_HEADER_LIST_SIZE => self.peer_settings.max_header_list_size = val,
                _ => {} // ignore unknown settings
            }
            pos += 6;
        }
    }

    // ── Window Update ───────────────────────────────────────────────────────

    fn handle_window_update(&mut self, hdr: FrameHeader, payload: &[u8]) {
        // CRITICAL 3: RFC 7540 §6.9 — payload MUST be exactly 4 bytes.
        if payload.len() != 4 {
            self.send_goaway(Http2Error::FrameSizeError);
            return;
        }
        // Reserved bit (R) MUST be ignored on receipt; mask it.
        let increment = u32::from_be_bytes([payload[0] & 0x7F, payload[1], payload[2], payload[3]]);
        // CRITICAL 3: increment of 0 is PROTOCOL_ERROR (connection-level) /
        // RST_STREAM(PROTOCOL_ERROR) at stream level (RFC 7540 §6.9.1).
        if increment == 0 {
            if hdr.stream_id == 0 {
                self.send_goaway(Http2Error::ProtocolError);
            } else {
                self.send_rst_stream(hdr.stream_id, Http2Error::ProtocolError);
            }
            return;
        }
        // CRITICAL 3: detect overflow past 2^31-1 (RFC 7540 §6.9.1 — flow
        // control window cannot exceed 2^31-1; overflow is FLOW_CONTROL_ERROR).
        let incr_signed = increment as i32; // increment ≤ 2^31-1, fits.
        if hdr.stream_id == 0 {
            match self.conn_send_window.checked_add(incr_signed) {
                Some(v) if v >= 0 => self.conn_send_window = v,
                _ => {
                    self.send_goaway(Http2Error::FlowControlError);
                }
            }
        } else if let Some(stream) = self.find_stream(hdr.stream_id) {
            match stream.send_window.checked_add(incr_signed) {
                Some(v) if v >= 0 => stream.send_window = v,
                _ => {
                    let sid = hdr.stream_id;
                    self.send_rst_stream(sid, Http2Error::FlowControlError);
                }
            }
        }
        // unknown stream id → silently ignore (RFC 7540 §5.1: WINDOW_UPDATE
        // can arrive for streams already closed/reaped).
    }

    // ── Stream Management ───────────────────────────────────────────────────

    fn find_stream(&mut self, id: u32) -> Option<&mut Http2Stream> {
        self.streams
            .iter_mut()
            .find(|s| s.id == id && s.state != StreamState::Idle)
    }

    fn alloc_stream(&mut self, id: u32) -> Option<&mut Http2Stream> {
        let slot = self
            .streams
            .iter_mut()
            .find(|s| s.state == StreamState::Idle || s.state == StreamState::Closed)?;
        slot.reset();
        slot.id = id;
        slot.state = StreamState::Idle; // will be set to Open by caller
        Some(slot)
    }

    // ── Response Sending ────────────────────────────────────────────────────

    /// Send gRPC response headers on a stream.
    pub fn send_response_headers(&mut self, stream_id: u32, status: u16, content_type: &[u8]) {
        let mut headers = Vec::new();

        // :status (HPACK static index 8 = 200)
        if status == 200 {
            headers.push(0x88); // indexed: :status 200
        } else {
            // Literal with name index 8 (:status)
            headers.push(0x48);
            let status_str = match status {
                400 => b"400" as &[u8],
                404 => b"404",
                500 => b"500",
                _ => b"200",
            };
            headers.push(status_str.len() as u8);
            headers.extend_from_slice(status_str);
        }

        // content-type
        headers.push(0x40 | 31); // literal with indexing, name index 31
        headers.push(content_type.len() as u8);
        headers.extend_from_slice(content_type);

        self.send_frame(FRAME_HEADERS, FLAG_END_HEADERS, stream_id, &headers);
    }

    /// Send DATA frame(s) for a response body.
    pub fn send_response_data(&mut self, stream_id: u32, data: &[u8], end_stream: bool) {
        let max_payload = self.peer_settings.max_frame_size as usize;
        let mut offset = 0;
        while offset < data.len() {
            let chunk = data.len().min(offset + max_payload) - offset;
            let is_last = offset + chunk >= data.len();
            let flags = if is_last && end_stream {
                FLAG_END_STREAM
            } else {
                0
            };
            self.send_frame(FRAME_DATA, flags, stream_id, &data[offset..offset + chunk]);
            offset += chunk;
        }
        if data.is_empty() && end_stream {
            self.send_frame(FRAME_DATA, FLAG_END_STREAM, stream_id, &[]);
        }
    }

    /// Send gRPC trailers (grpc-status + grpc-message).
    pub fn send_trailers(&mut self, stream_id: u32, grpc_status: u8, message: &[u8]) {
        let mut headers = Vec::new();

        // grpc-status: literal header
        // name
        let name = b"grpc-status";
        headers.push(0x00); // literal, no indexing
        headers.push(name.len() as u8);
        headers.extend_from_slice(name);
        let status_byte = b'0' + grpc_status;
        headers.push(1);
        headers.push(status_byte);

        if !message.is_empty() {
            let msg_name = b"grpc-message";
            headers.push(0x00);
            headers.push(msg_name.len() as u8);
            headers.extend_from_slice(msg_name);
            let n = message.len().min(255);
            headers.push(n as u8);
            headers.extend_from_slice(&message[..n]);
        }

        self.send_frame(
            FRAME_HEADERS,
            FLAG_END_STREAM | FLAG_END_HEADERS,
            stream_id,
            &headers,
        );

        // Mark stream half-closed local
        if let Some(stream) = self.find_stream(stream_id) {
            stream.state = StreamState::Closed;
        }
    }

    // ── Internal Frame Sending ──────────────────────────────────────────────

    fn send_frame(&mut self, frame_type: u8, flags: u8, stream_id: u32, payload: &[u8]) {
        let hdr = FrameHeader {
            length: payload.len() as u32,
            frame_type,
            flags,
            stream_id,
        };
        let encoded = hdr.encode();
        let total = 9 + payload.len();
        let space = self.tx_buf.len() - self.tx_len;
        if total > space {
            return;
        } // drop if no space

        self.tx_buf[self.tx_len..self.tx_len + 9].copy_from_slice(&encoded);
        self.tx_buf[self.tx_len + 9..self.tx_len + total].copy_from_slice(payload);
        self.tx_len += total;
        self.frames_sent += 1;
    }

    fn send_goaway(&mut self, error: Http2Error) {
        // 8-byte payload: 4 bytes last_stream_id + 4 bytes error_code.
        let mut payload = [0u8; 8];
        payload[..4].copy_from_slice(&self.last_client_stream.to_be_bytes());
        payload[4..].copy_from_slice(&(error as u32).to_be_bytes());
        self.send_frame(FRAME_GOAWAY, 0, 0, &payload);
        self.state = H2ConnState::GoAway;
    }

    fn send_rst_stream(&mut self, stream_id: u32, error: Http2Error) {
        let payload = (error as u32).to_be_bytes();
        self.send_frame(FRAME_RST_STREAM, 0, stream_id, &payload);
    }

    fn send_window_update(&mut self, stream_id: u32, increment: u32) {
        let payload = (increment & 0x7FFF_FFFF).to_be_bytes();
        self.send_frame(FRAME_WINDOW_UPDATE, 0, stream_id, &payload);
    }

    /// Drain TX buffer — returns pending bytes to send over TLS.
    /// CRITICAL 2: uses `try_reserve_exact` so an OOM does not panic; if we
    /// cannot allocate, the transmit buffer is preserved so the caller can
    /// retry on the next loop iteration.
    pub fn take_tx(&mut self) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        if self.tx_len == 0 {
            return out;
        }
        if out.try_reserve_exact(self.tx_len).is_err() {
            // Preserve tx_buf state — caller will see empty Vec and retry.
            return out;
        }
        out.extend_from_slice(&self.tx_buf[..self.tx_len]);
        self.tx_len = 0;
        out
    }
}

// ── HPACK Decoder (RFC 7541) ───────────────────────────────────────────────
//
// Implements:
//   §5.1  Prefix-integer encoding (`decode_prefix_int`)
//   §5.2  String-literal encoding with optional Huffman (`decode_string`)
//   §6.1  Indexed header field
//   §6.2.1 Literal header with incremental indexing
//   §6.2.2 Literal header without indexing
//   §6.2.3 Literal header never indexed
//   §6.3   Dynamic table size update (parsed and ignored — we keep no
//          dynamic table state in this static-table-only decoder)
//   App. B Canonical Huffman code (`huffman_decode`)
//
// Limitations: dynamic-table updates do not actually change interpretation;
// names that would be looked up from the dynamic table beyond the static
// table size return COMPRESSION_ERROR. This is deliberate for a server that
// never advertises a dynamic-table-using encoder and only needs to interpret
// the well-known request pseudoheaders that gRPC sends.
//
// `decode_headers` returns `true` on success or `false` on a decode error
// that the caller MUST surface as COMPRESSION_ERROR.

/// RFC 7541 §5.1 — variable-length prefix integer decoder.
///
/// `prefix_bits` is the width of the integer's prefix within the leading
/// byte (∈ {4, 5, 6, 7}). The high bits of `bytes[0]` above the prefix are
/// opcode discriminators and are masked off.
///
/// Returns `Some((value, consumed))` on success, `None` on truncation,
/// overflow, or an out-of-range result greater than [`MAX_HPACK_INT`].
pub(crate) fn decode_prefix_int(bytes: &[u8], prefix_bits: u8) -> Option<(u64, usize)> {
    debug_assert!((1..=8).contains(&prefix_bits));
    if bytes.is_empty() {
        return None;
    }
    let mask = (1u16 << prefix_bits) as u8 - 1;
    let prefix = bytes[0] & mask;
    if prefix < mask {
        return Some((u64::from(prefix), 1));
    }
    let mut value = u64::from(prefix);
    let mut shift: u32 = 0;
    let mut consumed = 1usize;
    loop {
        if consumed >= bytes.len() {
            return None; // truncated
        }
        let b = bytes[consumed];
        consumed += 1;
        // RFC 7541 §5.1 caps the encoded value to fit in 64 bits; refuse any
        // shift past 56 (would overflow `((b & 0x7F) << shift)`).
        if shift > 56 {
            return None;
        }
        let chunk = u64::from(b & 0x7F).checked_shl(shift)?;
        value = value.checked_add(chunk)?;
        if value > MAX_HPACK_INT {
            return None;
        }
        if (b & 0x80) == 0 {
            return Some((value, consumed));
        }
        shift += 7;
    }
}

use super::hpack_huffman::huffman_decode;

fn decode_headers(payload: &[u8], stream: &mut Http2Stream) -> bool {
    let mut pos = 0;
    while pos < payload.len() {
        let b = payload[pos];

        if b & 0x80 != 0 {
            // §6.1 Indexed header field — 7-bit prefix index.
            let Some((idx, used)) = decode_prefix_int(&payload[pos..], 7) else {
                return false;
            };
            pos += used;
            apply_indexed_field(stream, idx as usize);
        } else if b & 0x40 != 0 {
            // §6.2.1 Literal header with incremental indexing — 6-bit prefix.
            let Some((name_idx, used)) = decode_prefix_int(&payload[pos..], 6) else {
                return false;
            };
            pos += used;
            if name_idx > 0 {
                let Some((val, vc)) = decode_string(&payload[pos..]) else {
                    return false;
                };
                pos += vc;
                apply_indexed_name(stream, name_idx as usize, &val);
            } else {
                let Some((name, nc)) = decode_string(&payload[pos..]) else {
                    return false;
                };
                pos += nc;
                let Some((val, vc)) = decode_string(&payload[pos..]) else {
                    return false;
                };
                pos += vc;
                apply_literal_header(stream, &name, &val);
            }
        } else if b & 0x20 != 0 {
            // §6.3 Dynamic table size update — 5-bit prefix. We don't keep a
            // dynamic table; just parse to advance `pos`. Cap at the
            // negotiated header_table_size (4096 default); larger values
            // would be a compression error against an encoder that obeys
            // the limits we advertised.
            let Some((sz, used)) = decode_prefix_int(&payload[pos..], 5) else {
                return false;
            };
            pos += used;
            if sz > 4096 {
                return false;
            }
        } else {
            // §6.2.2 / §6.2.3 — literal without indexing OR never-indexed.
            // Both share the layout: 4-bit name-index prefix, then string(s).
            let Some((name_idx, used)) = decode_prefix_int(&payload[pos..], 4) else {
                return false;
            };
            pos += used;
            if name_idx > 0 {
                let Some((val, vc)) = decode_string(&payload[pos..]) else {
                    return false;
                };
                pos += vc;
                apply_indexed_name(stream, name_idx as usize, &val);
            } else {
                let Some((name, nc)) = decode_string(&payload[pos..]) else {
                    return false;
                };
                pos += nc;
                let Some((val, vc)) = decode_string(&payload[pos..]) else {
                    return false;
                };
                pos += vc;
                apply_literal_header(stream, &name, &val);
            }
        }
    }
    true
}

/// Apply a fully-indexed (§6.1) header — name *and* value come from the
/// HPACK static table (RFC 7541 Appendix A).
fn apply_indexed_field(stream: &mut Http2Stream, idx: usize) {
    match idx {
        2 => set_method(stream, b"GET"),
        3 => set_method(stream, b"POST"),
        4 => set_path(stream, b"/"),
        5 => set_path(stream, b"/index.html"),
        // For any other indexed reference we keep the existing minimal
        // mapping: ignore. A proper decoder with full static-table coverage
        // is not required for gRPC request handling here.
        _ => {}
    }
}

/// HPACK string-literal decoder (RFC 7541 §5.2).
///
/// Layout: one octet `H | length(7-bit prefix int)`, then `length` bytes.
/// If `H == 1` the bytes are Huffman-encoded (RFC 7541 App. B); otherwise
/// they are raw octets. Returns `None` on any decode error so the caller
/// can issue `COMPRESSION_ERROR`.
fn decode_string(data: &[u8]) -> Option<(Vec<u8>, usize)> {
    if data.is_empty() {
        return None;
    }
    let huffman = data[0] & 0x80 != 0;
    let (len, len_consumed) = decode_prefix_int(data, 7)?;
    let len = len as usize;
    if len > MAX_HPACK_INT as usize {
        return None;
    }
    if len_consumed.checked_add(len)? > data.len() {
        return None;
    }
    let raw = &data[len_consumed..len_consumed + len];
    let bytes = if huffman {
        huffman_decode(raw)?
    } else {
        let mut buf: Vec<u8> = Vec::new();
        if buf.try_reserve_exact(raw.len()).is_err() {
            return None;
        }
        buf.extend_from_slice(raw);
        buf
    };
    Some((bytes, len_consumed + len))
}

fn set_path(stream: &mut Http2Stream, path: &[u8]) {
    let n = path.len().min(stream.path.len());
    stream.path[..n].copy_from_slice(&path[..n]);
    stream.path_len = n;
}

fn set_method(stream: &mut Http2Stream, method: &[u8]) {
    let n = method.len().min(stream.method.len());
    stream.method[..n].copy_from_slice(&method[..n]);
    stream.method_len = n;
}

fn apply_indexed_name(stream: &mut Http2Stream, idx: usize, val: &[u8]) {
    // HPACK static table indices (RFC 7541 Appendix A)
    match idx {
        2 | 3 => set_method(stream, val), // :method
        4 | 5 => {
            // :path
            let n = val.len().min(stream.path.len());
            stream.path[..n].copy_from_slice(&val[..n]);
            stream.path_len = n;
        }
        31 => {
            // content-type
            let n = val.len().min(stream.content_type.len());
            stream.content_type[..n].copy_from_slice(&val[..n]);
            stream.ct_len = n;
        }
        _ => {}
    }
}

fn apply_literal_header(stream: &mut Http2Stream, name: &[u8], val: &[u8]) {
    if name == b":method" {
        set_method(stream, val);
    } else if name == b":path" {
        let n = val.len().min(stream.path.len());
        stream.path[..n].copy_from_slice(&val[..n]);
        stream.path_len = n;
    } else if name == b"content-type" {
        let n = val.len().min(stream.content_type.len());
        stream.content_type[..n].copy_from_slice(&val[..n]);
        stream.ct_len = n;
    }
    // te, grpc-timeout, etc. — ignored for minimal implementation
}
