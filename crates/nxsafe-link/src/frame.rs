//! Frame layout (all multi-byte fields little-endian):
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 2 | magic `4E 58` |
//! | 2 | 1 | protocol version (1) |
//! | 3 | 1 | message type |
//! | 4 | 1 | source address (1 MCU, 2 host) |
//! | 5 | 1 | destination address |
//! | 6 | 2 | payload length N (0..=600) |
//! | 8 | 4 | sender's session id |
//! | 12 | 4 | receiver's session id as the sender knows it (0 in `Hello`) |
//! | 16 | 4 | sequence number (0 in handshake frames) |
//! | 20 | 8 | MCU time in ms (host frames echo the last MCU time seen) |
//! | 28 | N | payload |
//! | 28+N | 16 | tag: HMAC-SHA-256 over bytes `0..28+N`, truncated |
//! | 44+N | 4 | CRC-32C over bytes `0..44+N` |
//!
//! This module only frames bytes.  Addresses, sessions, sequence and the tag
//! are judged by `endpoint`.

use crate::crc::crc32c;
use crate::LinkError;

pub const MAGIC: [u8; 2] = [0x4E, 0x58];
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 28;
pub const TAG_LEN: usize = 16;
pub const CRC_LEN: usize = 4;
/// 600 bytes of payload keeps the whole frame within the CRC's HD=6 range.
pub const MAX_PAYLOAD: usize = 600;
pub const MAX_FRAME: usize = HEADER_LEN + MAX_PAYLOAD + TAG_LEN + CRC_LEN;
pub const ADDR_MCU: u8 = 1;
pub const ADDR_HOST: u8 = 2;

const MIN_FRAME: usize = HEADER_LEN + TAG_LEN + CRC_LEN;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub msg_type: u8,
    pub src: u8,
    pub dst: u8,
    pub tx_session: u32,
    pub rx_session: u32,
    pub seq: u32,
    pub mcu_time_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawFrame<'a> {
    pub header: Header,
    pub payload: &'a [u8],
    pub tag: [u8; TAG_LEN],
    /// Bytes `0..28+N`: exactly what the tag covers.
    pub signed: &'a [u8],
}

fn put(out: &mut [u8], at: usize, src: &[u8]) -> Result<(), LinkError> {
    let end = at.checked_add(src.len()).ok_or(LinkError::BufferTooSmall)?;
    out.get_mut(at..end)
        .ok_or(LinkError::BufferTooSmall)?
        .copy_from_slice(src);
    Ok(())
}

fn array<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N], LinkError> {
    let end = at.checked_add(N).ok_or(LinkError::TooShort)?;
    let slice = bytes.get(at..end).ok_or(LinkError::TooShort)?;
    <[u8; N]>::try_from(slice).map_err(|_| LinkError::TooShort)
}

/// Header and payload only (no tag, no CRC); returns `28 + payload.len()`.
/// The caller tags these bytes and then calls [`encode`].
pub fn encode_unsigned(h: &Header, payload: &[u8], out: &mut [u8]) -> Result<usize, LinkError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(LinkError::PayloadTooLarge);
    }
    let len = u16::try_from(payload.len()).map_err(|_| LinkError::PayloadTooLarge)?;
    put(out, 0, &MAGIC)?;
    put(out, 2, &[VERSION, h.msg_type, h.src, h.dst])?;
    put(out, 6, &len.to_le_bytes())?;
    put(out, 8, &h.tx_session.to_le_bytes())?;
    put(out, 12, &h.rx_session.to_le_bytes())?;
    put(out, 16, &h.seq.to_le_bytes())?;
    put(out, 20, &h.mcu_time_ms.to_le_bytes())?;
    put(out, HEADER_LEN, payload)?;
    Ok(HEADER_LEN + payload.len())
}

/// A complete frame; returns its length.
pub fn encode(
    h: &Header,
    payload: &[u8],
    tag: &[u8; TAG_LEN],
    out: &mut [u8],
) -> Result<usize, LinkError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(LinkError::PayloadTooLarge);
    }
    let total = HEADER_LEN + payload.len() + TAG_LEN + CRC_LEN;
    if out.len() < total {
        return Err(LinkError::BufferTooSmall);
    }
    let signed_len = encode_unsigned(h, payload, out)?;
    put(out, signed_len, tag)?;
    let crc_at = signed_len + TAG_LEN;
    let crc = crc32c(&[out.get(..crc_at).ok_or(LinkError::BufferTooSmall)?]);
    put(out, crc_at, &crc.to_le_bytes())?;
    Ok(total)
}

/// Checks, in order: length (short, long), magic, version, CRC, length field.
pub fn decode(bytes: &[u8]) -> Result<RawFrame<'_>, LinkError> {
    if bytes.len() < MIN_FRAME {
        return Err(LinkError::TooShort);
    }
    if bytes.len() > MAX_FRAME {
        return Err(LinkError::TooLong);
    }
    if array::<2>(bytes, 0)? != MAGIC {
        return Err(LinkError::BadMagic);
    }
    let [version, msg_type, src, dst] = array::<4>(bytes, 2)?;
    if version != VERSION {
        return Err(LinkError::BadVersion);
    }
    let crc_at = bytes.len() - CRC_LEN;
    let body = bytes.get(..crc_at).ok_or(LinkError::TooShort)?;
    if crc32c(&[body]) != u32::from_le_bytes(array::<4>(bytes, crc_at)?) {
        return Err(LinkError::BadCrc);
    }
    let payload_len = usize::from(u16::from_le_bytes(array::<2>(bytes, 6)?));
    if payload_len + MIN_FRAME != bytes.len() {
        return Err(LinkError::BadLength);
    }
    let signed_len = HEADER_LEN + payload_len;
    Ok(RawFrame {
        header: Header {
            msg_type,
            src,
            dst,
            tx_session: u32::from_le_bytes(array::<4>(bytes, 8)?),
            rx_session: u32::from_le_bytes(array::<4>(bytes, 12)?),
            seq: u32::from_le_bytes(array::<4>(bytes, 16)?),
            mcu_time_ms: u64::from_le_bytes(array::<8>(bytes, 20)?),
        },
        payload: bytes
            .get(HEADER_LEN..signed_len)
            .ok_or(LinkError::BadLength)?,
        tag: array::<TAG_LEN>(bytes, signed_len)?,
        signed: bytes.get(..signed_len).ok_or(LinkError::BadLength)?,
    })
}
