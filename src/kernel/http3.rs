//! HTTP/3 client (RFC 9114) over `quic_conn::Connection`, with QPACK
//! (RFC 9204) restricted to the static table.
//!
//! Sans-IO like the transport: the caller pumps datagrams through the
//! connection and calls `pump()`; this layer turns stream bytes into
//! requests and responses.  Leaf module, host-tested by
//! `tests/quic_tests.rs` (QPACK) and `tests/quic_interop.rs` (quic-go).
//!
//! Choices (HTTP/3 client, 2026-11-16):
//!   - QPACK dynamic table capacity 0 and no blocked streams: the server
//!     can only use static references and literals, so a response can
//!     never wait on the encoder stream.  We send static references and
//!     raw (non-Huffman) literals; responses may use Huffman.
//!   - No server push (we never send `MAX_PUSH_ID`), no extended CONNECT,
//!     no datagrams.
//!   - Only our control stream is opened; QPACK encoder/decoder streams are
//!     optional with a zero-capacity table (RFC 9204 §4.2).

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use super::hpack_huffman::huffman_decode;
use super::quic_conn::{Connection, Handshake};
use super::quic_packet::{get_varint, put_varint, Reader};

/// RFC 9204 Appendix A static table (99 entries), generated from
/// quic-go/qpack v0.5.1 `static_table.go` — an independent source.
pub const STATIC_TABLE: [(&str, &str); 99] = [
    (":authority", ""),
    (":path", "/"),
    ("age", "0"),
    ("content-disposition", ""),
    ("content-length", "0"),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("referer", ""),
    ("set-cookie", ""),
    (":method", "CONNECT"),
    (":method", "DELETE"),
    (":method", "GET"),
    (":method", "HEAD"),
    (":method", "OPTIONS"),
    (":method", "POST"),
    (":method", "PUT"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "103"),
    (":status", "200"),
    (":status", "304"),
    (":status", "404"),
    (":status", "503"),
    ("accept", "*/*"),
    ("accept", "application/dns-message"),
    ("accept-encoding", "gzip, deflate, br"),
    ("accept-ranges", "bytes"),
    ("access-control-allow-headers", "cache-control"),
    ("access-control-allow-headers", "content-type"),
    ("access-control-allow-origin", "*"),
    ("cache-control", "max-age=0"),
    ("cache-control", "max-age=2592000"),
    ("cache-control", "max-age=604800"),
    ("cache-control", "no-cache"),
    ("cache-control", "no-store"),
    ("cache-control", "public, max-age=31536000"),
    ("content-encoding", "br"),
    ("content-encoding", "gzip"),
    ("content-type", "application/dns-message"),
    ("content-type", "application/javascript"),
    ("content-type", "application/json"),
    ("content-type", "application/x-www-form-urlencoded"),
    ("content-type", "image/gif"),
    ("content-type", "image/jpeg"),
    ("content-type", "image/png"),
    ("content-type", "text/css"),
    ("content-type", "text/html; charset=utf-8"),
    ("content-type", "text/plain"),
    ("content-type", "text/plain;charset=utf-8"),
    ("range", "bytes=0-"),
    ("strict-transport-security", "max-age=31536000"),
    (
        "strict-transport-security",
        "max-age=31536000; includesubdomains",
    ),
    (
        "strict-transport-security",
        "max-age=31536000; includesubdomains; preload",
    ),
    ("vary", "accept-encoding"),
    ("vary", "origin"),
    ("x-content-type-options", "nosniff"),
    ("x-xss-protection", "1; mode=block"),
    (":status", "100"),
    (":status", "204"),
    (":status", "206"),
    (":status", "302"),
    (":status", "400"),
    (":status", "403"),
    (":status", "421"),
    (":status", "425"),
    (":status", "500"),
    ("accept-language", ""),
    ("access-control-allow-credentials", "FALSE"),
    ("access-control-allow-credentials", "TRUE"),
    ("access-control-allow-headers", "*"),
    ("access-control-allow-methods", "get"),
    ("access-control-allow-methods", "get, post, options"),
    ("access-control-allow-methods", "options"),
    ("access-control-expose-headers", "content-length"),
    ("access-control-request-headers", "content-type"),
    ("access-control-request-method", "get"),
    ("access-control-request-method", "post"),
    ("alt-svc", "clear"),
    ("authorization", ""),
    (
        "content-security-policy",
        "script-src 'none'; object-src 'none'; base-uri 'none'",
    ),
    ("early-data", "1"),
    ("expect-ct", ""),
    ("forwarded", ""),
    ("if-range", ""),
    ("origin", ""),
    ("purpose", "prefetch"),
    ("server", ""),
    ("timing-allow-origin", "*"),
    ("upgrade-insecure-requests", "1"),
    ("user-agent", ""),
    ("x-forwarded-for", ""),
    ("x-frame-options", "deny"),
    ("x-frame-options", "sameorigin"),
];

// ── Error codes (RFC 9114 §8.1, RFC 9204 §6) ──────────────────────────────

pub const H3_NO_ERROR: u64 = 0x100;
pub const H3_GENERAL_PROTOCOL_ERROR: u64 = 0x101;
pub const H3_INTERNAL_ERROR: u64 = 0x102;
pub const H3_STREAM_CREATION_ERROR: u64 = 0x103;
pub const H3_CLOSED_CRITICAL_STREAM: u64 = 0x104;
pub const H3_FRAME_UNEXPECTED: u64 = 0x105;
pub const H3_FRAME_ERROR: u64 = 0x106;
pub const H3_EXCESSIVE_LOAD: u64 = 0x107;
pub const H3_ID_ERROR: u64 = 0x108;
pub const H3_SETTINGS_ERROR: u64 = 0x109;
pub const H3_MISSING_SETTINGS: u64 = 0x10a;
pub const H3_REQUEST_CANCELLED: u64 = 0x10c;
pub const H3_MESSAGE_ERROR: u64 = 0x10e;
pub const QPACK_DECOMPRESSION_FAILED: u64 = 0x200;

// ── QPACK (RFC 9204), static table only ───────────────────────────────────

/// Append an N-bit-prefix integer (RFC 7541 §5.1, used by QPACK §4.1.1);
/// `first` carries the flag bits above the prefix.
fn put_prefix_int(out: &mut Vec<u8>, first: u8, n: u32, v: u64) {
    let max = (1u64 << n) - 1;
    if v < max {
        out.push(first | v as u8);
        return;
    }
    out.push(first | max as u8);
    let mut rest = v - max;
    while rest >= 0x80 {
        out.push((rest as u8 & 0x7f) | 0x80);
        rest >>= 7;
    }
    out.push(rest as u8);
}

/// Decode an N-bit-prefix integer at the front of `buf`: (value, used).
fn get_prefix_int(buf: &[u8], n: u32) -> Option<(u64, usize)> {
    let max = (1u64 << n) - 1;
    let mut v = u64::from(*buf.first()?) & max;
    if v < max {
        return Some((v, 1));
    }
    let mut shift = 0u32;
    for (i, &b) in buf.iter().enumerate().skip(1) {
        if shift > 56 {
            return None;
        }
        v = v.checked_add(u64::from(b & 0x7f) << shift)?;
        if b & 0x80 == 0 {
            return Some((v, i + 1));
        }
        shift += 7;
    }
    None
}

/// Literal string with an N-bit length prefix; bit N of the first byte is
/// the Huffman flag.  We always send raw (H=0) strings.
fn put_string(out: &mut Vec<u8>, first: u8, n: u32, s: &[u8]) {
    put_prefix_int(out, first, n, s.len() as u64);
    out.extend_from_slice(s);
}

/// Cap on one decoded header name or value.
const MAX_FIELD_LEN: usize = 16 * 1024;

fn get_string(buf: &[u8], n: u32) -> Option<(Vec<u8>, usize)> {
    let huff = *buf.first()? & (1 << n) != 0;
    let (len, used) = get_prefix_int(buf, n)?;
    let len = usize::try_from(len).ok()?;
    if len > MAX_FIELD_LEN {
        return None;
    }
    let raw = buf.get(used..used.checked_add(len)?)?;
    let s = if huff {
        huffman_decode(raw)?
    } else {
        raw.to_vec()
    };
    Some((s, used + len))
}

fn static_find(name: &[u8], value: &[u8]) -> (Option<usize>, Option<usize>) {
    let mut name_only = None;
    for (i, (n, v)) in STATIC_TABLE.iter().enumerate() {
        if n.as_bytes() == name {
            if v.as_bytes() == value {
                return (Some(i), Some(i));
            }
            name_only.get_or_insert(i);
        }
    }
    (None, name_only)
}

/// Encode a field section with static references and raw literals only.
/// Required Insert Count and Base are both zero (no dynamic table).
pub fn encode_field_section(fields: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut out = alloc::vec![0x00, 0x00];
    for &(name, value) in fields {
        match static_find(name, value) {
            // Indexed field line, static (§4.5.2): 1 T=1 index(6).
            (Some(i), _) => put_prefix_int(&mut out, 0xc0, 6, i as u64),
            // Literal with static name reference (§4.5.4): 01 N=0 T=1 index(4).
            (None, Some(i)) => {
                put_prefix_int(&mut out, 0x50, 4, i as u64);
                put_string(&mut out, 0x00, 7, value);
            }
            // Literal with literal name (§4.5.6): 001 N=0 H=0 len(3).
            (None, None) => {
                put_string(&mut out, 0x20, 3, name);
                put_string(&mut out, 0x00, 7, value);
            }
        }
    }
    out
}

/// Cap on fields in one decoded section.
const MAX_FIELDS: usize = 128;

pub type Fields = Vec<(Vec<u8>, Vec<u8>)>;

/// Decode a field section.  Any dynamic-table reference is
/// `QPACK_DECOMPRESSION_FAILED`: we advertise a zero-capacity table, so a
/// conforming encoder never emits one.
pub fn decode_field_section(buf: &[u8]) -> Result<Fields, u64> {
    const E: u64 = QPACK_DECOMPRESSION_FAILED;
    let (ric, a) = get_prefix_int(buf, 8).ok_or(E)?;
    if ric != 0 {
        return Err(E);
    }
    let (_base, b) = get_prefix_int(buf.get(a..).ok_or(E)?, 7).ok_or(E)?;
    let mut pos = a + b;
    let mut fields: Fields = Vec::new();
    let stat = |i: u64| STATIC_TABLE.get(usize::try_from(i).ok()?).copied();
    while pos < buf.len() {
        if fields.len() >= MAX_FIELDS {
            return Err(H3_EXCESSIVE_LOAD);
        }
        let rest = &buf[pos..];
        let first = rest[0];
        if first & 0x80 != 0 {
            if first & 0x40 == 0 {
                return Err(E); // dynamic indexed
            }
            let (i, used) = get_prefix_int(rest, 6).ok_or(E)?;
            let (n, v) = stat(i).ok_or(E)?;
            fields.push((n.as_bytes().to_vec(), v.as_bytes().to_vec()));
            pos += used;
        } else if first & 0x40 != 0 {
            if first & 0x10 == 0 {
                return Err(E); // dynamic name reference
            }
            let (i, used) = get_prefix_int(rest, 4).ok_or(E)?;
            let (n, _) = stat(i).ok_or(E)?;
            let (v, vu) = get_string(&rest[used..], 7).ok_or(E)?;
            fields.push((n.as_bytes().to_vec(), v));
            pos += used + vu;
        } else if first & 0x20 != 0 {
            let (n, nu) = get_string(rest, 3).ok_or(E)?;
            let (v, vu) = get_string(&rest[nu..], 7).ok_or(E)?;
            fields.push((n, v));
            pos += nu + vu;
        } else {
            return Err(E); // post-base forms reference the dynamic table
        }
    }
    Ok(fields)
}

// ── HTTP/3 frames (RFC 9114 §7) ───────────────────────────────────────────

const FRAME_DATA: u64 = 0x00;
const FRAME_HEADERS: u64 = 0x01;
const FRAME_CANCEL_PUSH: u64 = 0x03;
const FRAME_SETTINGS: u64 = 0x04;
const FRAME_PUSH_PROMISE: u64 = 0x05;
const FRAME_GOAWAY: u64 = 0x07;
const FRAME_MAX_PUSH_ID: u64 = 0x0d;

const STREAM_CONTROL: u64 = 0x00;
const STREAM_PUSH: u64 = 0x01;

/// `SETTINGS_MAX_FIELD_SECTION_SIZE` (RFC 9114 §7.2.4.1).
const SETTING_MAX_FIELD_SECTION: u64 = 0x06;
/// Our limit on a response field section.
const MAX_FIELD_SECTION: u64 = 64 * 1024;
/// Largest non-DATA frame payload we buffer.
const MAX_CONTROL_FRAME: u64 = 64 * 1024;

fn put_frame(out: &mut Vec<u8>, ty: u64, payload: &[u8]) {
    put_varint(out, ty);
    put_varint(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

/// Frame header at the front of `buf`: (type, length, header bytes).
fn frame_header(buf: &[u8]) -> Option<(u64, u64, usize)> {
    let mut r = Reader::new(buf);
    let ty = r.varint()?;
    let len = r.varint()?;
    Some((ty, len, r.pos()))
}

// ── Client ────────────────────────────────────────────────────────────────

/// One request.  Header names must be lowercase (RFC 9114 §4.2); names
/// that are connection-specific in HTTP/1.1 are dropped.
pub struct Request<'a> {
    pub method: &'a str,
    pub authority: &'a str,
    pub path: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    pub body: &'a [u8],
}

#[derive(Clone, Debug, Default)]
pub struct ResponseHead {
    pub status: u16,
    pub headers: Vec<(alloc::string::String, alloc::string::String)>,
}

impl ResponseHead {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Default)]
struct ReqState {
    buf: Vec<u8>,
    /// Bytes left in the DATA frame being read.
    data_left: u64,
    /// Bytes left in an unknown frame being skipped.
    skip_left: u64,
    head: Option<ResponseHead>,
    trailers_seen: bool,
    body: Vec<u8>,
    fin: bool,
    error: Option<u64>,
}

enum UniKind {
    Unknown,
    Control {
        settings: bool,
    },
    /// QPACK encoder/decoder or a type we do not use: read and discard.
    Discard,
}

struct UniState {
    kind: UniKind,
    buf: Vec<u8>,
}

pub struct H3Client<H: Handshake> {
    pub conn: Connection<H>,
    control_open: bool,
    uni: BTreeMap<u64, UniState>,
    reqs: BTreeMap<u64, ReqState>,
    goaway: Option<u64>,
    error: Option<u64>,
    peer_max_field_section: u64,
}

impl<H: Handshake> H3Client<H> {
    pub fn new(conn: Connection<H>) -> Self {
        Self {
            conn,
            control_open: false,
            uni: BTreeMap::new(),
            reqs: BTreeMap::new(),
            goaway: None,
            error: None,
            peer_max_field_section: u64::MAX,
        }
    }

    /// Connection-level HTTP/3 error code, once the connection failed.
    pub fn error(&self) -> Option<u64> {
        self.error
    }

    /// True once the server sent GOAWAY: no new requests on this connection.
    pub fn going_away(&self) -> bool {
        self.goaway.is_some()
    }

    fn fail(&mut self, code: u64) {
        if self.error.is_none() {
            self.error = Some(code);
            self.conn.close(code);
        }
    }

    /// Process everything QUIC delivered.  Call after each received
    /// datagram and before polling for transmit.
    pub fn pump(&mut self) {
        if self.error.is_some() || !self.conn.is_established() {
            return;
        }
        if !self.control_open {
            self.open_control();
        }
        for id in self.conn.take_new_peer_streams() {
            self.uni.insert(
                id,
                UniState {
                    kind: UniKind::Unknown,
                    buf: Vec::new(),
                },
            );
        }
        let ids: Vec<u64> = self.uni.keys().copied().collect();
        for id in ids {
            self.pump_uni(id);
            if self.error.is_some() {
                return;
            }
        }
        let ids: Vec<u64> = self.reqs.keys().copied().collect();
        for id in ids {
            self.pump_request(id);
            if self.error.is_some() {
                return;
            }
        }
    }

    fn open_control(&mut self) {
        let Some(id) = self.conn.open_uni() else {
            self.fail(H3_STREAM_CREATION_ERROR);
            return;
        };
        let mut settings = Vec::new();
        put_varint(&mut settings, SETTING_MAX_FIELD_SECTION);
        put_varint(&mut settings, MAX_FIELD_SECTION);
        // QPACK_MAX_TABLE_CAPACITY and QPACK_BLOCKED_STREAMS default to 0,
        // which is what we want: no dynamic table, no blocked streams.
        let mut out = Vec::new();
        put_varint(&mut out, STREAM_CONTROL);
        put_frame(&mut out, FRAME_SETTINGS, &settings);
        // The control stream stays open for the connection's life.
        self.conn.stream_send(id, &out, false);
        self.control_open = true;
    }

    fn pump_uni(&mut self, id: u64) {
        let data = match self.conn.stream_recv(id) {
            Ok((d, fin)) => {
                if fin
                    && matches!(
                        self.uni.get(&id).map(|u| &u.kind),
                        Some(UniKind::Control { .. })
                    )
                {
                    self.fail(H3_CLOSED_CRITICAL_STREAM);
                    return;
                }
                d
            }
            Err(_) => {
                if matches!(
                    self.uni.get(&id).map(|u| &u.kind),
                    Some(UniKind::Control { .. })
                ) {
                    self.fail(H3_CLOSED_CRITICAL_STREAM);
                }
                return;
            }
        };
        let Some(u) = self.uni.get_mut(&id) else {
            return;
        };
        if matches!(u.kind, UniKind::Discard) {
            return;
        }
        u.buf.extend_from_slice(&data);
        if matches!(u.kind, UniKind::Unknown) {
            let Some((ty, n)) = get_varint(&u.buf) else {
                return;
            };
            u.buf.drain(..n);
            u.kind = match ty {
                STREAM_CONTROL => UniKind::Control { settings: false },
                STREAM_PUSH => {
                    // We never send MAX_PUSH_ID, so no push is allowed.
                    self.fail(H3_ID_ERROR);
                    return;
                }
                _ => UniKind::Discard,
            };
            if matches!(u.kind, UniKind::Discard) {
                u.buf.clear();
                return;
            }
        }
        loop {
            let Some(u) = self.uni.get_mut(&id) else {
                return;
            };
            let Some((ty, len, hl)) = frame_header(&u.buf) else {
                return;
            };
            if len > MAX_CONTROL_FRAME {
                self.fail(H3_EXCESSIVE_LOAD);
                return;
            }
            let total = hl + len as usize;
            if u.buf.len() < total {
                return;
            }
            let payload: Vec<u8> = u.buf[hl..total].to_vec();
            u.buf.drain(..total);
            let UniKind::Control { settings } = &mut u.kind else {
                return;
            };
            let first = !*settings;
            match ty {
                FRAME_SETTINGS if first => {
                    *settings = true;
                    if let Err(code) = self.apply_settings(&payload) {
                        self.fail(code);
                        return;
                    }
                }
                _ if first => {
                    self.fail(H3_MISSING_SETTINGS);
                    return;
                }
                FRAME_SETTINGS | FRAME_DATA | FRAME_HEADERS | FRAME_PUSH_PROMISE => {
                    self.fail(H3_FRAME_UNEXPECTED);
                    return;
                }
                FRAME_GOAWAY => {
                    let Some((v, _)) = get_varint(&payload) else {
                        self.fail(H3_FRAME_ERROR);
                        return;
                    };
                    // A GOAWAY id may only shrink (RFC 9114 §5.2).
                    if self.goaway.is_some_and(|g| v > g) {
                        self.fail(H3_ID_ERROR);
                        return;
                    }
                    self.goaway = Some(v);
                }
                // CANCEL_PUSH, MAX_PUSH_ID (server must not send it) and
                // unknown/reserved types are ignored.
                _ => {}
            }
        }
    }

    fn apply_settings(&mut self, payload: &[u8]) -> Result<(), u64> {
        let mut r = Reader::new(payload);
        let mut seen: Vec<u64> = Vec::new();
        while !r.is_empty() {
            let id = r.varint().ok_or(H3_FRAME_ERROR)?;
            let v = r.varint().ok_or(H3_FRAME_ERROR)?;
            if seen.contains(&id) {
                return Err(H3_SETTINGS_ERROR);
            }
            seen.push(id);
            match id {
                // HTTP/2 settings reserved in HTTP/3 (RFC 9114 §7.2.4.1).
                0x02..=0x05 => return Err(H3_SETTINGS_ERROR),
                SETTING_MAX_FIELD_SECTION => self.peer_max_field_section = v,
                _ => {}
            }
        }
        Ok(())
    }

    /// Start a request.  The body (if any) is sent in one DATA frame and
    /// the stream is finished.
    pub fn send_request(&mut self, req: &Request<'_>) -> Result<u64, u64> {
        if let Some(e) = self.error {
            return Err(e);
        }
        if self.goaway.is_some() {
            return Err(H3_REQUEST_CANCELLED);
        }
        let id = self.conn.open_bidi().ok_or(H3_STREAM_CREATION_ERROR)?;
        let mut fields: Vec<(&[u8], &[u8])> = alloc::vec![
            (b":method", req.method.as_bytes()),
            (b":scheme", b"https"),
            (b":authority", req.authority.as_bytes()),
            (b":path", req.path.as_bytes()),
        ];
        for (n, v) in req.headers {
            const DROP: [&str; 6] = [
                "connection",
                "keep-alive",
                "proxy-connection",
                "transfer-encoding",
                "upgrade",
                "host",
            ];
            if DROP.iter().any(|d| n.eq_ignore_ascii_case(d)) || n.starts_with(':') {
                continue;
            }
            if n.bytes().any(|b| b.is_ascii_uppercase()) {
                return Err(H3_MESSAGE_ERROR);
            }
            fields.push((n.as_bytes(), v.as_bytes()));
        }
        let section = encode_field_section(&fields);
        if section.len() as u64 > self.peer_max_field_section {
            return Err(H3_MESSAGE_ERROR);
        }
        let mut out = Vec::new();
        put_frame(&mut out, FRAME_HEADERS, &section);
        if !req.body.is_empty() {
            put_frame(&mut out, FRAME_DATA, req.body);
        }
        if !self.conn.stream_send(id, &out, true) {
            return Err(H3_INTERNAL_ERROR);
        }
        self.reqs.insert(id, ReqState::default());
        Ok(id)
    }

    fn pump_request(&mut self, id: u64) {
        let (data, fin) = match self.conn.stream_recv(id) {
            Ok(x) => x,
            Err(code) => {
                if let Some(r) = self.reqs.get_mut(&id) {
                    r.error.get_or_insert(code);
                }
                return;
            }
        };
        let Some(r) = self.reqs.get_mut(&id) else {
            return;
        };
        if r.fin || r.error.is_some() {
            return;
        }
        r.buf.extend_from_slice(&data);
        loop {
            if r.data_left > 0 || r.skip_left > 0 {
                let take = (r.data_left.max(r.skip_left) as usize).min(r.buf.len());
                if take == 0 {
                    break;
                }
                if r.data_left > 0 {
                    r.body.extend_from_slice(&r.buf[..take]);
                    r.data_left -= take as u64;
                } else {
                    r.skip_left -= take as u64;
                }
                r.buf.drain(..take);
                continue;
            }
            let Some((ty, len, hl)) = frame_header(&r.buf) else {
                break;
            };
            match ty {
                FRAME_DATA => {
                    if r.head.is_none() || r.trailers_seen {
                        r.error = Some(H3_FRAME_UNEXPECTED);
                        break;
                    }
                    r.buf.drain(..hl);
                    r.data_left = len;
                }
                FRAME_HEADERS => {
                    if len > MAX_FIELD_SECTION {
                        r.error = Some(H3_EXCESSIVE_LOAD);
                        break;
                    }
                    let total = hl + len as usize;
                    if r.buf.len() < total {
                        break;
                    }
                    let section: Vec<u8> = r.buf[hl..total].to_vec();
                    r.buf.drain(..total);
                    let fields = match decode_field_section(&section) {
                        Ok(f) => f,
                        Err(code) => {
                            r.error = Some(code);
                            break;
                        }
                    };
                    if r.head.is_some() {
                        // Trailers: accepted and ignored; nothing may follow.
                        r.trailers_seen = true;
                        continue;
                    }
                    match parse_head(fields) {
                        Ok(Some(h)) => r.head = Some(h),
                        Ok(None) => {} // 1xx interim response
                        Err(code) => {
                            r.error = Some(code);
                            break;
                        }
                    }
                }
                FRAME_CANCEL_PUSH | FRAME_SETTINGS | FRAME_GOAWAY | FRAME_MAX_PUSH_ID => {
                    r.error = Some(H3_FRAME_UNEXPECTED);
                    break;
                }
                FRAME_PUSH_PROMISE => {
                    r.error = Some(H3_ID_ERROR);
                    break;
                }
                _ => {
                    r.buf.drain(..hl);
                    r.skip_left = len;
                }
            }
        }
        if let Some(code) = r.error {
            // A malformed message fails only this request (RFC 9114 §4.1.2);
            // frame-sequence and QPACK errors fail the connection.
            if code != H3_MESSAGE_ERROR {
                self.fail(code);
            }
            return;
        }
        if fin {
            if r.head.is_none() || r.data_left > 0 || r.skip_left > 0 || !r.buf.is_empty() {
                r.error = Some(H3_MESSAGE_ERROR);
                return;
            }
            r.fin = true;
        }
    }

    /// The final response head, once received.
    pub fn response(&self, id: u64) -> Option<&ResponseHead> {
        self.reqs.get(&id)?.head.as_ref()
    }

    /// Take the body bytes received so far.
    pub fn take_body(&mut self, id: u64) -> Vec<u8> {
        self.reqs
            .get_mut(&id)
            .map(|r| core::mem::take(&mut r.body))
            .unwrap_or_default()
    }

    /// True when the whole response (head + body) arrived.
    pub fn is_complete(&self, id: u64) -> bool {
        self.reqs.get(&id).is_some_and(|r| r.fin)
    }

    /// Stream-level failure (peer reset, or malformed response).
    pub fn request_error(&self, id: u64) -> Option<u64> {
        self.reqs.get(&id)?.error
    }

    /// Forget a finished request.
    pub fn finish(&mut self, id: u64) {
        self.reqs.remove(&id);
    }

    /// Graceful close (`H3_NO_ERROR`).
    pub fn close(&mut self) {
        self.conn.close(H3_NO_ERROR);
    }
}

/// Turn a decoded response field section into a head.  `Ok(None)` for an
/// interim 1xx response.  Pseudo-headers other than `:status`, or
/// pseudo-headers after regular ones, are a malformed message.
fn parse_head(fields: Fields) -> Result<Option<ResponseHead>, u64> {
    let mut status: Option<u16> = None;
    let mut headers = Vec::new();
    let mut regular = false;
    for (n, v) in fields {
        if n.first() == Some(&b':') {
            if regular || n != b":status" || status.is_some() {
                return Err(H3_MESSAGE_ERROR);
            }
            let s = core::str::from_utf8(&v)
                .ok()
                .and_then(|s| s.parse::<u16>().ok());
            match s {
                Some(code @ 100..=599) => status = Some(code),
                _ => return Err(H3_MESSAGE_ERROR),
            }
            continue;
        }
        regular = true;
        if n.iter().any(u8::is_ascii_uppercase) {
            return Err(H3_MESSAGE_ERROR);
        }
        let name = alloc::string::String::from_utf8(n).map_err(|_| H3_MESSAGE_ERROR)?;
        let value = alloc::string::String::from_utf8_lossy(&v).into_owned();
        headers.push((name, value));
    }
    let status = status.ok_or(H3_MESSAGE_ERROR)?;
    if (100..200).contains(&status) {
        return Ok(None);
    }
    Ok(Some(ResponseHead { status, headers }))
}

// ── Alt-Svc (RFC 7838) ────────────────────────────────────────────────────

/// What an `Alt-Svc` response header says about HTTP/3 on the same host.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AltSvc {
    /// `h3` on this host, port 443, valid for this many seconds.
    H3 { max_age_secs: u64 },
    /// `clear`: forget any alternative.
    Clear,
    /// No usable `h3` alternative.
    None,
}

/// Longest advertisement we honour (one week), whatever `ma` says.
pub const ALT_SVC_MAX_AGE_CAP: u64 = 7 * 24 * 3600;

/// Parse an `Alt-Svc` value.  Only `h3` with an empty host and port 443 is
/// used: a different host or port would need its own policy decision (the
/// egress allow-list and certificate pin are per host), so it is ignored.
pub fn parse_alt_svc(value: &str) -> AltSvc {
    let v = value.trim();
    if v.eq_ignore_ascii_case("clear") {
        return AltSvc::Clear;
    }
    for alt in v.split(',') {
        let mut parts = alt.split(';').map(str::trim);
        let Some(first) = parts.next() else { continue };
        let Some((proto, authority)) = first.split_once('=') else {
            continue;
        };
        if proto.trim() != "h3" || authority.trim().trim_matches('"') != ":443" {
            continue;
        }
        let mut ma = 86_400u64; // RFC 7838 §3.1 default: 24 hours
        for p in parts {
            if let Some((k, val)) = p.split_once('=') {
                if k.trim().eq_ignore_ascii_case("ma") {
                    match val.trim().trim_matches('"').parse::<u64>() {
                        Ok(n) => ma = n,
                        Err(_) => return AltSvc::None,
                    }
                }
            }
        }
        if ma == 0 {
            return AltSvc::None;
        }
        return AltSvc::H3 {
            max_age_secs: ma.min(ALT_SVC_MAX_AGE_CAP),
        };
    }
    AltSvc::None
}
