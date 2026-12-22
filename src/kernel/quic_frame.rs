//! QUIC v1 frames and transport parameters (RFC 9000 §12.4, §18, §19).
//!
//! Leaf module (`alloc` + `quic_packet` varints only), host-mounted by
//! `tests/quic_tests.rs`.  Parsing is total: any truncation, unknown frame
//! type or out-of-range value returns `Err(FRAME_ENCODING_ERROR)` (or the
//! specific transport error code), never a panic.

use alloc::vec::Vec;

use super::quic_packet::{put_varint, Reader, MAX_CID_LEN};

// ── Transport error codes (RFC 9000 §20.1) ────────────────────────────────

pub const NO_ERROR: u64 = 0x00;
pub const INTERNAL_ERROR: u64 = 0x01;
pub const FLOW_CONTROL_ERROR: u64 = 0x03;
pub const STREAM_LIMIT_ERROR: u64 = 0x04;
pub const STREAM_STATE_ERROR: u64 = 0x05;
pub const FINAL_SIZE_ERROR: u64 = 0x06;
pub const FRAME_ENCODING_ERROR: u64 = 0x07;
pub const TRANSPORT_PARAMETER_ERROR: u64 = 0x08;
pub const PROTOCOL_VIOLATION: u64 = 0x0a;
pub const CRYPTO_BUFFER_EXCEEDED: u64 = 0x0d;
/// TLS alerts map to 0x0100 + alert (RFC 9001 §4.8).
pub const CRYPTO_ERROR_BASE: u64 = 0x0100;

// ── Frames ────────────────────────────────────────────────────────────────

/// One acknowledged range, inclusive on both ends.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AckRange {
    pub lo: u64,
    pub hi: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame<'a> {
    Padding,
    Ping,
    /// `ranges` are disjoint and in DESCENDING order (largest first).
    Ack {
        delay: u64,
        ranges: Vec<AckRange>,
    },
    ResetStream {
        id: u64,
        code: u64,
        final_size: u64,
    },
    StopSending {
        id: u64,
        code: u64,
    },
    Crypto {
        offset: u64,
        data: &'a [u8],
    },
    NewToken {
        token: &'a [u8],
    },
    Stream {
        id: u64,
        offset: u64,
        fin: bool,
        data: &'a [u8],
    },
    MaxData(u64),
    MaxStreamData {
        id: u64,
        max: u64,
    },
    MaxStreams {
        bidi: bool,
        max: u64,
    },
    DataBlocked(u64),
    StreamDataBlocked {
        id: u64,
        limit: u64,
    },
    StreamsBlocked {
        bidi: bool,
        limit: u64,
    },
    NewConnectionId {
        seq: u64,
        retire_prior_to: u64,
        cid: &'a [u8],
        reset_token: [u8; 16],
    },
    RetireConnectionId(u64),
    PathChallenge([u8; 8]),
    PathResponse([u8; 8]),
    ConnectionClose {
        /// true for the application variant (0x1d).
        app: bool,
        code: u64,
        frame_type: u64,
        reason: &'a [u8],
    },
    HandshakeDone,
}

impl Frame<'_> {
    /// Frames that make a packet "ack-eliciting" (RFC 9002 §2).
    pub const fn ack_eliciting(&self) -> bool {
        !matches!(
            self,
            Self::Padding | Self::Ack { .. } | Self::ConnectionClose { .. }
        )
    }

    /// Frames permitted in Initial/Handshake packets (RFC 9000 Table 3).
    pub const fn allowed_in_handshake_space(&self) -> bool {
        matches!(
            self,
            Self::Padding
                | Self::Ping
                | Self::Ack { .. }
                | Self::Crypto { .. }
                | Self::ConnectionClose { app: false, .. }
        )
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Self::Padding => out.push(0x00),
            Self::Ping => out.push(0x01),
            Self::Ack { delay, ranges } => encode_ack(out, *delay, ranges),
            Self::ResetStream {
                id,
                code,
                final_size,
            } => {
                out.push(0x04);
                put_varint(out, *id);
                put_varint(out, *code);
                put_varint(out, *final_size);
            }
            Self::StopSending { id, code } => {
                out.push(0x05);
                put_varint(out, *id);
                put_varint(out, *code);
            }
            Self::Crypto { offset, data } => {
                out.push(0x06);
                put_varint(out, *offset);
                put_varint(out, data.len() as u64);
                out.extend_from_slice(data);
            }
            Self::NewToken { token } => {
                out.push(0x07);
                put_varint(out, token.len() as u64);
                out.extend_from_slice(token);
            }
            Self::Stream {
                id,
                offset,
                fin,
                data,
            } => {
                // Always carry OFF and LEN so frames can be coalesced.
                let mut ty = 0x08 | 0x02;
                if *offset != 0 {
                    ty |= 0x04;
                }
                if *fin {
                    ty |= 0x01;
                }
                out.push(ty);
                put_varint(out, *id);
                if *offset != 0 {
                    put_varint(out, *offset);
                }
                put_varint(out, data.len() as u64);
                out.extend_from_slice(data);
            }
            Self::MaxData(v) => {
                out.push(0x10);
                put_varint(out, *v);
            }
            Self::MaxStreamData { id, max } => {
                out.push(0x11);
                put_varint(out, *id);
                put_varint(out, *max);
            }
            Self::MaxStreams { bidi, max } => {
                out.push(if *bidi { 0x12 } else { 0x13 });
                put_varint(out, *max);
            }
            Self::DataBlocked(v) => {
                out.push(0x14);
                put_varint(out, *v);
            }
            Self::StreamDataBlocked { id, limit } => {
                out.push(0x15);
                put_varint(out, *id);
                put_varint(out, *limit);
            }
            Self::StreamsBlocked { bidi, limit } => {
                out.push(if *bidi { 0x16 } else { 0x17 });
                put_varint(out, *limit);
            }
            Self::NewConnectionId {
                seq,
                retire_prior_to,
                cid,
                reset_token,
            } => {
                out.push(0x18);
                put_varint(out, *seq);
                put_varint(out, *retire_prior_to);
                out.push(cid.len() as u8);
                out.extend_from_slice(cid);
                out.extend_from_slice(reset_token);
            }
            Self::RetireConnectionId(seq) => {
                out.push(0x19);
                put_varint(out, *seq);
            }
            Self::PathChallenge(d) => {
                out.push(0x1a);
                out.extend_from_slice(d);
            }
            Self::PathResponse(d) => {
                out.push(0x1b);
                out.extend_from_slice(d);
            }
            Self::ConnectionClose {
                app,
                code,
                frame_type,
                reason,
            } => {
                out.push(if *app { 0x1d } else { 0x1c });
                put_varint(out, *code);
                if !*app {
                    put_varint(out, *frame_type);
                }
                put_varint(out, reason.len() as u64);
                out.extend_from_slice(reason);
            }
            Self::HandshakeDone => out.push(0x1e),
        }
    }
}

fn encode_ack(out: &mut Vec<u8>, delay: u64, ranges: &[AckRange]) {
    let Some(first) = ranges.first() else {
        return;
    };
    out.push(0x02);
    put_varint(out, first.hi);
    put_varint(out, delay);
    put_varint(out, (ranges.len() - 1) as u64);
    put_varint(out, first.hi - first.lo);
    let mut prev_lo = first.lo;
    for r in &ranges[1..] {
        // Gap = number of unacknowledged packets between ranges, minus one.
        put_varint(out, prev_lo - r.hi - 2);
        put_varint(out, r.hi - r.lo);
        prev_lo = r.lo;
    }
}

/// Cap on ACK ranges accepted from the peer.  Bounds the work and the
/// allocation one hostile ACK frame can cause.
pub const MAX_ACK_RANGES: usize = 64;

fn parse_ack(r: &mut Reader<'_>, ecn: bool) -> Option<Frame<'static>> {
    let largest = r.varint()?;
    let delay = r.varint()?;
    let count = r.varint()?;
    let first = r.varint()?;
    if first > largest || count as usize > MAX_ACK_RANGES {
        return None;
    }
    let mut ranges = Vec::with_capacity(count as usize + 1);
    let mut lo = largest - first;
    ranges.push(AckRange { lo, hi: largest });
    for _ in 0..count {
        let gap = r.varint()?;
        let len = r.varint()?;
        let hi = lo.checked_sub(gap.checked_add(2)?)?;
        lo = hi.checked_sub(len)?;
        ranges.push(AckRange { lo, hi });
    }
    if ecn {
        for _ in 0..3 {
            r.varint()?;
        }
    }
    Some(Frame::Ack { delay, ranges })
}

fn parse_one<'a>(r: &mut Reader<'a>) -> Option<Frame<'a>> {
    let ty = r.varint()?;
    Some(match ty {
        0x00 => Frame::Padding,
        0x01 => Frame::Ping,
        0x02 | 0x03 => parse_ack(r, ty == 0x03)?,
        0x04 => Frame::ResetStream {
            id: r.varint()?,
            code: r.varint()?,
            final_size: r.varint()?,
        },
        0x05 => Frame::StopSending {
            id: r.varint()?,
            code: r.varint()?,
        },
        0x06 => {
            let offset = r.varint()?;
            let data = r.vbytes()?;
            if offset.checked_add(data.len() as u64)? > (1 << 62) - 1 {
                return None;
            }
            Frame::Crypto { offset, data }
        }
        0x07 => {
            let token = r.vbytes()?;
            if token.is_empty() {
                return None;
            }
            Frame::NewToken { token }
        }
        0x08..=0x0f => {
            let id = r.varint()?;
            let offset = if ty & 0x04 != 0 { r.varint()? } else { 0 };
            let data = if ty & 0x02 != 0 {
                r.vbytes()?
            } else {
                r.rest()
            };
            if offset.checked_add(data.len() as u64)? > (1 << 62) - 1 {
                return None;
            }
            Frame::Stream {
                id,
                offset,
                fin: ty & 0x01 != 0,
                data,
            }
        }
        0x10 => Frame::MaxData(r.varint()?),
        0x11 => Frame::MaxStreamData {
            id: r.varint()?,
            max: r.varint()?,
        },
        0x12 | 0x13 => {
            let max = r.varint()?;
            if max > 1 << 60 {
                return None;
            }
            Frame::MaxStreams {
                bidi: ty == 0x12,
                max,
            }
        }
        0x14 => Frame::DataBlocked(r.varint()?),
        0x15 => Frame::StreamDataBlocked {
            id: r.varint()?,
            limit: r.varint()?,
        },
        0x16 | 0x17 => Frame::StreamsBlocked {
            bidi: ty == 0x16,
            limit: r.varint()?,
        },
        0x18 => {
            let seq = r.varint()?;
            let retire_prior_to = r.varint()?;
            let len = r.u8()? as usize;
            if len == 0 || len > MAX_CID_LEN || retire_prior_to > seq {
                return None;
            }
            let cid = r.bytes(len)?;
            let mut reset_token = [0u8; 16];
            reset_token.copy_from_slice(r.bytes(16)?);
            Frame::NewConnectionId {
                seq,
                retire_prior_to,
                cid,
                reset_token,
            }
        }
        0x19 => Frame::RetireConnectionId(r.varint()?),
        0x1a | 0x1b => {
            let mut d = [0u8; 8];
            d.copy_from_slice(r.bytes(8)?);
            if ty == 0x1a {
                Frame::PathChallenge(d)
            } else {
                Frame::PathResponse(d)
            }
        }
        0x1c | 0x1d => {
            let code = r.varint()?;
            let frame_type = if ty == 0x1c { r.varint()? } else { 0 };
            let reason = r.vbytes()?;
            Frame::ConnectionClose {
                app: ty == 0x1d,
                code,
                frame_type,
                reason,
            }
        }
        0x1e => Frame::HandshakeDone,
        _ => return None,
    })
}

/// Parse every frame in a decrypted packet payload.  A packet with no
/// frames is a `PROTOCOL_VIOLATION` (RFC 9000 §12.4); any malformed frame is
/// a `FRAME_ENCODING_ERROR`.
pub fn parse_frames(payload: &[u8]) -> Result<Vec<Frame<'_>>, u64> {
    let mut r = Reader::new(payload);
    let mut frames = Vec::new();
    while !r.is_empty() {
        match parse_one(&mut r) {
            // Runs of PADDING are common (Initial packets); collapse them.
            Some(Frame::Padding) if matches!(frames.last(), Some(Frame::Padding)) => {}
            Some(f) => frames.push(f),
            None => return Err(FRAME_ENCODING_ERROR),
        }
    }
    if frames.is_empty() {
        return Err(PROTOCOL_VIOLATION);
    }
    Ok(frames)
}

// ── Transport parameters (RFC 9000 §18) ───────────────────────────────────

mod tp {
    pub const ORIGINAL_DCID: u64 = 0x00;
    pub const MAX_IDLE_TIMEOUT: u64 = 0x01;
    pub const STATELESS_RESET_TOKEN: u64 = 0x02;
    pub const MAX_UDP_PAYLOAD_SIZE: u64 = 0x03;
    pub const INITIAL_MAX_DATA: u64 = 0x04;
    pub const INITIAL_MAX_STREAM_DATA_BIDI_LOCAL: u64 = 0x05;
    pub const INITIAL_MAX_STREAM_DATA_BIDI_REMOTE: u64 = 0x06;
    pub const INITIAL_MAX_STREAM_DATA_UNI: u64 = 0x07;
    pub const INITIAL_MAX_STREAMS_BIDI: u64 = 0x08;
    pub const INITIAL_MAX_STREAMS_UNI: u64 = 0x09;
    pub const ACK_DELAY_EXPONENT: u64 = 0x0a;
    pub const MAX_ACK_DELAY: u64 = 0x0b;
    pub const DISABLE_ACTIVE_MIGRATION: u64 = 0x0c;
    pub const PREFERRED_ADDRESS: u64 = 0x0d;
    pub const ACTIVE_CONNECTION_ID_LIMIT: u64 = 0x0e;
    pub const INITIAL_SCID: u64 = 0x0f;
    pub const RETRY_SCID: u64 = 0x10;
}

/// A connection ID carried by value (transport parameters outlive the
/// packet they arrived in).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub struct Cid {
    pub len: u8,
    pub bytes: [u8; MAX_CID_LEN],
}

impl Cid {
    pub fn from_slice(s: &[u8]) -> Option<Self> {
        if s.len() > MAX_CID_LEN {
            return None;
        }
        let mut c = Self {
            len: s.len() as u8,
            bytes: [0; MAX_CID_LEN],
        };
        c.bytes[..s.len()].copy_from_slice(s);
        Some(c)
    }
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransportParams {
    pub original_dcid: Option<Cid>,
    pub initial_scid: Option<Cid>,
    pub retry_scid: Option<Cid>,
    pub stateless_reset_token: Option<[u8; 16]>,
    /// Milliseconds; 0 = no idle timeout.
    pub max_idle_timeout: u64,
    pub max_udp_payload_size: u64,
    pub initial_max_data: u64,
    pub initial_max_stream_data_bidi_local: u64,
    pub initial_max_stream_data_bidi_remote: u64,
    pub initial_max_stream_data_uni: u64,
    pub initial_max_streams_bidi: u64,
    pub initial_max_streams_uni: u64,
    pub ack_delay_exponent: u64,
    /// Milliseconds.
    pub max_ack_delay: u64,
    pub disable_active_migration: bool,
    pub active_connection_id_limit: u64,
}

impl Default for TransportParams {
    /// RFC 9000 §18.2 defaults (what an absent parameter means).
    fn default() -> Self {
        Self {
            original_dcid: None,
            initial_scid: None,
            retry_scid: None,
            stateless_reset_token: None,
            max_idle_timeout: 0,
            max_udp_payload_size: 65527,
            initial_max_data: 0,
            initial_max_stream_data_bidi_local: 0,
            initial_max_stream_data_bidi_remote: 0,
            initial_max_stream_data_uni: 0,
            initial_max_streams_bidi: 0,
            initial_max_streams_uni: 0,
            ack_delay_exponent: 3,
            max_ack_delay: 25,
            disable_active_migration: false,
            active_connection_id_limit: 2,
        }
    }
}

fn put_tp_int(out: &mut Vec<u8>, id: u64, v: u64) {
    put_varint(out, id);
    let mut val = Vec::new();
    put_varint(&mut val, v);
    put_varint(out, val.len() as u64);
    out.extend_from_slice(&val);
}

fn put_tp_bytes(out: &mut Vec<u8>, id: u64, v: &[u8]) {
    put_varint(out, id);
    put_varint(out, v.len() as u64);
    out.extend_from_slice(v);
}

impl TransportParams {
    /// Encode the parameters a CLIENT sends (servers-only parameters are
    /// never emitted: RFC 9000 §18.2 forbids it).
    pub fn encode_client(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if let Some(c) = &self.initial_scid {
            put_tp_bytes(&mut out, tp::INITIAL_SCID, c.as_slice());
        }
        put_tp_int(&mut out, tp::MAX_IDLE_TIMEOUT, self.max_idle_timeout);
        put_tp_int(
            &mut out,
            tp::MAX_UDP_PAYLOAD_SIZE,
            self.max_udp_payload_size,
        );
        put_tp_int(&mut out, tp::INITIAL_MAX_DATA, self.initial_max_data);
        put_tp_int(
            &mut out,
            tp::INITIAL_MAX_STREAM_DATA_BIDI_LOCAL,
            self.initial_max_stream_data_bidi_local,
        );
        put_tp_int(
            &mut out,
            tp::INITIAL_MAX_STREAM_DATA_BIDI_REMOTE,
            self.initial_max_stream_data_bidi_remote,
        );
        put_tp_int(
            &mut out,
            tp::INITIAL_MAX_STREAM_DATA_UNI,
            self.initial_max_stream_data_uni,
        );
        put_tp_int(
            &mut out,
            tp::INITIAL_MAX_STREAMS_BIDI,
            self.initial_max_streams_bidi,
        );
        put_tp_int(
            &mut out,
            tp::INITIAL_MAX_STREAMS_UNI,
            self.initial_max_streams_uni,
        );
        put_tp_int(
            &mut out,
            tp::ACTIVE_CONNECTION_ID_LIMIT,
            self.active_connection_id_limit,
        );
        if self.disable_active_migration {
            put_tp_bytes(&mut out, tp::DISABLE_ACTIVE_MIGRATION, &[]);
        }
        out
    }

    /// Decode the SERVER's parameters.  Returns `Err(TRANSPORT_PARAMETER_ERROR)`
    /// on duplicates, malformed values, or out-of-range values.
    pub fn decode_server(buf: &[u8]) -> Result<Self, u64> {
        const E: u64 = TRANSPORT_PARAMETER_ERROR;
        let mut p = Self::default();
        let mut seen: Vec<u64> = Vec::new();
        let mut r = Reader::new(buf);
        while !r.is_empty() {
            let id = r.varint().ok_or(E)?;
            let val = r.vbytes().ok_or(E)?;
            // Reserved/GREASE ids (31*N + 27) and unknown ids are ignored,
            // but known ids may appear only once.
            if id <= tp::RETRY_SCID {
                if seen.contains(&id) {
                    return Err(E);
                }
                seen.push(id);
            }
            let int = || -> Result<u64, u64> {
                let mut vr = Reader::new(val);
                let v = vr.varint().ok_or(E)?;
                if vr.is_empty() {
                    Ok(v)
                } else {
                    Err(E)
                }
            };
            let cid = || Cid::from_slice(val).ok_or(E);
            match id {
                tp::ORIGINAL_DCID => p.original_dcid = Some(cid()?),
                tp::MAX_IDLE_TIMEOUT => p.max_idle_timeout = int()?,
                tp::STATELESS_RESET_TOKEN => {
                    let t: [u8; 16] = val.try_into().map_err(|_| E)?;
                    p.stateless_reset_token = Some(t);
                }
                tp::MAX_UDP_PAYLOAD_SIZE => {
                    p.max_udp_payload_size = int()?;
                    if p.max_udp_payload_size < 1200 {
                        return Err(E);
                    }
                }
                tp::INITIAL_MAX_DATA => p.initial_max_data = int()?,
                tp::INITIAL_MAX_STREAM_DATA_BIDI_LOCAL => {
                    p.initial_max_stream_data_bidi_local = int()?;
                }
                tp::INITIAL_MAX_STREAM_DATA_BIDI_REMOTE => {
                    p.initial_max_stream_data_bidi_remote = int()?;
                }
                tp::INITIAL_MAX_STREAM_DATA_UNI => p.initial_max_stream_data_uni = int()?,
                tp::INITIAL_MAX_STREAMS_BIDI => {
                    p.initial_max_streams_bidi = int()?;
                    if p.initial_max_streams_bidi > 1 << 60 {
                        return Err(E);
                    }
                }
                tp::INITIAL_MAX_STREAMS_UNI => {
                    p.initial_max_streams_uni = int()?;
                    if p.initial_max_streams_uni > 1 << 60 {
                        return Err(E);
                    }
                }
                tp::ACK_DELAY_EXPONENT => {
                    p.ack_delay_exponent = int()?;
                    if p.ack_delay_exponent > 20 {
                        return Err(E);
                    }
                }
                tp::MAX_ACK_DELAY => {
                    p.max_ack_delay = int()?;
                    if p.max_ack_delay >= 1 << 14 {
                        return Err(E);
                    }
                }
                tp::DISABLE_ACTIVE_MIGRATION => {
                    if !val.is_empty() {
                        return Err(E);
                    }
                    p.disable_active_migration = true;
                }
                // The client never migrates, so a preferred address is
                // accepted (it must be well-formed in size) and ignored.
                tp::PREFERRED_ADDRESS if val.len() < 41 => return Err(E),
                tp::PREFERRED_ADDRESS => {}
                tp::ACTIVE_CONNECTION_ID_LIMIT => {
                    p.active_connection_id_limit = int()?;
                    if p.active_connection_id_limit < 2 {
                        return Err(E);
                    }
                }
                tp::INITIAL_SCID => p.initial_scid = Some(cid()?),
                tp::RETRY_SCID => p.retry_scid = Some(cid()?),
                _ => {}
            }
        }
        Ok(p)
    }
}
