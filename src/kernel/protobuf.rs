// Protocol Buffers Wire Format (Proto3)
//
// Minimal protobuf encoding/decoding for gRPC messages.
// Supports: varint, length-delimited, fixed32, fixed64.
//
// Reference: https://protobuf.dev/programming-guides/encoding/

use alloc::vec::Vec;

// ── Wire Types ──────────────────────────────────────────────────────────────

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum WireType {
    Varint = 0,
    Fixed64 = 1,
    LengthDelimited = 2,
    Fixed32 = 5,
}

// ── Errors ──────────────────────────────────────────────────────────────────

/// Maximum nested-message decode depth.  Crafted protobuf messages can chain
/// `LengthDelimited` payloads arbitrarily deep; without a bound a recursive
/// handler can blow the kernel stack.  32 levels matches `protoc`'s default.
pub const MAX_DECODE_DEPTH: u8 = 32;

/// Maximum permitted protobuf field number.  Wire-format tags are 32 bits
/// after the wire-type strip, but the spec caps field numbers at 2^29 - 1
/// (= `0x1FFF_FFFF`).  Anything larger is malformed.
pub const MAX_FIELD_NUMBER: u64 = 0x1FFF_FFFF;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ProtobufError {
    /// Tag/length/payload truncated.
    Truncated,
    /// Unsupported / reserved wire type bits.
    InvalidWireType,
    /// Field number is 0 or exceeds `MAX_FIELD_NUMBER`.
    InvalidField,
    /// Nesting exceeded `MAX_DECODE_DEPTH`.
    DepthExceeded,
}

// ── Varint Encoding/Decoding ────────────────────────────────────────────────

/// Encode a u64 as a protobuf varint. Returns number of bytes written.
pub fn encode_varint(value: u64, out: &mut [u8]) -> usize {
    let mut v = value;
    let mut i = 0;
    loop {
        if i >= out.len() {
            break;
        }
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            out[i] = byte | 0x80;
        } else {
            out[i] = byte;
            i += 1;
            break;
        }
        i += 1;
    }
    i
}

/// Encode a u64 varint and append to a Vec.
pub fn encode_varint_vec(value: u64, out: &mut Vec<u8>) {
    let mut v = value;
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            out.push(byte | 0x80);
        } else {
            out.push(byte);
            break;
        }
    }
}

/// Decode a varint from a byte slice. Returns (value, `bytes_consumed`).
pub fn decode_varint(data: &[u8]) -> Option<(u64, usize)> {
    let mut value: u64 = 0;
    for (i, &byte) in data.iter().enumerate() {
        let payload = u64::from(byte & 0x7F);
        let shift = (i as u32) * 7;
        if i == 9 {
            if byte & 0x80 != 0 || payload > 1 {
                return None;
            }
            value |= payload << 63;
            return Some((value, i + 1));
        }
        value |= payload << shift;
        if byte & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None // incomplete varint
}

fn checked_len_delimited(data: &[u8]) -> Option<(usize, usize)> {
    let (len, hdr) = decode_varint(data)?;
    if len > usize::MAX as u64 {
        return None;
    }
    let len = len as usize;
    let total = hdr.checked_add(len)?;
    if data.len() < total {
        None
    } else {
        Some((len, total))
    }
}

/// Encode a signed i64 as a ZigZag-encoded varint.
pub fn encode_sint64(value: i64, out: &mut Vec<u8>) {
    let zigzag = ((value << 1) ^ (value >> 63)) as u64;
    encode_varint_vec(zigzag, out);
}

/// Decode a ZigZag-encoded signed integer.
pub fn decode_sint64(zigzag: u64) -> i64 {
    ((zigzag >> 1) as i64) ^ (-((zigzag & 1) as i64))
}

// ── Field Tag ───────────────────────────────────────────────────────────────

/// Encode a field tag (`field_number` << 3 | `wire_type`).
pub fn encode_tag(field_number: u32, wire_type: WireType, out: &mut Vec<u8>) {
    let tag = (u64::from(field_number) << 3) | (wire_type as u64);
    encode_varint_vec(tag, out);
}

/// Decode a field tag. Returns (`field_number`, `wire_type`, `bytes_consumed`).
///
/// Validates that the field number is in the valid spec range
/// `1..=0x1FFF_FFFF`; tags with field number 0 or above the cap are rejected
/// (the high-bit truncation when casting to `u32` would otherwise silently
/// alias a malformed tag to a legitimate-looking field number).
pub fn decode_tag(data: &[u8]) -> Option<(u32, WireType, usize)> {
    let (tag, consumed) = decode_varint(data)?;
    let wire = match tag & 0x07 {
        0 => WireType::Varint,
        1 => WireType::Fixed64,
        2 => WireType::LengthDelimited,
        5 => WireType::Fixed32,
        _ => return None, // unsupported wire type
    };
    let field_no = tag >> 3;
    if field_no == 0 || field_no > MAX_FIELD_NUMBER {
        return None;
    }
    Some((field_no as u32, wire, consumed))
}

// ── Field Encoding Helpers ──────────────────────────────────────────────────

/// Encode a uint64 field.
pub fn encode_uint64_field(field_number: u32, value: u64, out: &mut Vec<u8>) {
    if value == 0 {
        return;
    } // proto3: default values not serialised
    encode_tag(field_number, WireType::Varint, out);
    encode_varint_vec(value, out);
}

/// Encode a uint32 field.
pub fn encode_uint32_field(field_number: u32, value: u32, out: &mut Vec<u8>) {
    encode_uint64_field(field_number, u64::from(value), out);
}

/// Encode a bool field.
pub fn encode_bool_field(field_number: u32, value: bool, out: &mut Vec<u8>) {
    if !value {
        return;
    }
    encode_tag(field_number, WireType::Varint, out);
    out.push(1);
}

/// Encode a bytes/string field.
pub fn encode_bytes_field(field_number: u32, value: &[u8], out: &mut Vec<u8>) {
    if value.is_empty() {
        return;
    }
    encode_tag(field_number, WireType::LengthDelimited, out);
    encode_varint_vec(value.len() as u64, out);
    out.extend_from_slice(value);
}

/// Encode a nested message field.
pub fn encode_message_field(field_number: u32, msg: &[u8], out: &mut Vec<u8>) {
    encode_tag(field_number, WireType::LengthDelimited, out);
    encode_varint_vec(msg.len() as u64, out);
    out.extend_from_slice(msg);
}

/// Encode an enum field (as varint).
pub fn encode_enum_field(field_number: u32, value: i32, out: &mut Vec<u8>) {
    if value == 0 {
        return;
    }
    encode_tag(field_number, WireType::Varint, out);
    encode_varint_vec(value as u64, out);
}

// ── Field Decoding Helpers ──────────────────────────────────────────────────

/// Skip a field based on its wire type. Returns bytes consumed.
pub fn skip_field(wire_type: WireType, data: &[u8]) -> Option<usize> {
    match wire_type {
        WireType::Varint => {
            let (_, consumed) = decode_varint(data)?;
            Some(consumed)
        }
        WireType::Fixed64 => {
            if data.len() < 8 {
                None
            } else {
                Some(8)
            }
        }
        WireType::Fixed32 => {
            if data.len() < 4 {
                None
            } else {
                Some(4)
            }
        }
        WireType::LengthDelimited => {
            let (_, total) = checked_len_delimited(data)?;
            Some(total)
        }
    }
}

/// Decode a varint field value from payload at position.
pub fn decode_varint_field(data: &[u8]) -> Option<(u64, usize)> {
    decode_varint(data)
}

/// Decode a length-delimited field. Returns (bytes, consumed).
pub fn decode_bytes_field(data: &[u8]) -> Option<(&[u8], usize)> {
    let (len, total) = checked_len_delimited(data)?;
    let hdr = total - len;
    Some((&data[hdr..total], total))
}

// ── gRPC Length-Prefixed Message Framing ────────────────────────────────────
//
// gRPC uses a 5-byte prefix: [compressed(1)] [length(4, big-endian)]
// followed by the protobuf-encoded message.

/// Encode a gRPC length-prefixed message frame.
pub fn encode_grpc_message(msg: &[u8], out: &mut Vec<u8>) {
    out.push(0); // no compression
    let len = msg.len() as u32;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(msg);
}

/// Decode a gRPC length-prefixed message. Returns (compressed, message, consumed).
pub fn decode_grpc_message(data: &[u8]) -> Option<(bool, &[u8], usize)> {
    if data.len() < 5 {
        return None;
    }
    let compressed = data[0] != 0;
    let len = u32::from_be_bytes([data[1], data[2], data[3], data[4]]) as usize;
    let total = 5usize.checked_add(len)?;
    if data.len() < total {
        return None;
    }
    Some((compressed, &data[5..total], total))
}

// ── Message Iterator ────────────────────────────────────────────────────────

/// Iterate over fields in a protobuf message. Calls `handler` for each field.
///
/// Backwards-compatible wrapper around [`iter_fields_with_depth`] that starts
/// at `depth = 0`.  Returns `false` on any decoding error or if the
/// recursion-depth bound is hit.  Handlers that recurse into nested
/// `LengthDelimited` payloads MUST use [`iter_fields_with_depth`] directly.
pub fn iter_fields<F>(data: &[u8], mut handler: F) -> bool
where
    F: FnMut(u32, WireType, &[u8]) -> bool,
{
    iter_fields_with_depth(data, 0, |fnum, wt, payload, _depth| {
        if handler(fnum, wt, payload) {
            Ok(true)
        } else {
            Ok(false)
        }
    })
    .is_ok()
}

/// Iterate over protobuf fields while tracking nesting depth.
///
/// `depth` is the *current* nesting level (0 at the outermost call).  The
/// handler is invoked with the depth at which each field appears so that a
/// handler recursing into a nested submessage can pass `depth + 1` back to
/// `iter_fields_with_depth`.
///
/// Returns `Err(ProtobufError::DepthExceeded)` immediately if `depth`
/// already exceeds [`MAX_DECODE_DEPTH`].  Handlers may stop iteration early
/// by returning `Ok(false)`; returning `Err(_)` aborts iteration with that
/// error.
pub fn iter_fields_with_depth<F>(
    data: &[u8],
    depth: u8,
    mut handler: F,
) -> Result<(), ProtobufError>
where
    F: FnMut(u32, WireType, &[u8], u8) -> Result<bool, ProtobufError>,
{
    if depth > MAX_DECODE_DEPTH {
        return Err(ProtobufError::DepthExceeded);
    }

    let mut pos = 0;
    while pos < data.len() {
        let (field_num, wire_type, tag_len) =
            decode_tag(&data[pos..]).ok_or(ProtobufError::InvalidField)?;
        pos += tag_len;

        let field_data = &data[pos..];
        let consumed = match wire_type {
            WireType::Varint => {
                let (_, c) = decode_varint(field_data).ok_or(ProtobufError::Truncated)?;
                if !handler(field_num, wire_type, &field_data[..c], depth)? {
                    return Ok(());
                }
                c
            }
            WireType::Fixed64 => {
                if field_data.len() < 8 {
                    return Err(ProtobufError::Truncated);
                }
                if !handler(field_num, wire_type, &field_data[..8], depth)? {
                    return Ok(());
                }
                8
            }
            WireType::Fixed32 => {
                if field_data.len() < 4 {
                    return Err(ProtobufError::Truncated);
                }
                if !handler(field_num, wire_type, &field_data[..4], depth)? {
                    return Ok(());
                }
                4
            }
            WireType::LengthDelimited => {
                let (len, total) =
                    checked_len_delimited(field_data).ok_or(ProtobufError::Truncated)?;
                let hdr = total - len;
                if !handler(field_num, wire_type, &field_data[hdr..total], depth)? {
                    return Ok(());
                }
                total
            }
        };
        pos += consumed;
    }
    Ok(())
}
