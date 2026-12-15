//! HPACK variable-length integer decoding (RFC 7541 §5.1).
//!
//! Leaf module (no kernel imports) so the decode can be exercised by
//! host tests.  Both the HTTP/2 server (`kernel::http2`) and the gRPC
//! client (`kernel::grpc_client`) decode HPACK integers off the wire;
//! the gRPC client previously carried its own copy whose continuation
//! loop had no shift bound, so a hostile peer could drive the shift past
//! the integer width and trip an overflow panic (`panic = "abort"` →
//! kernel halt).  This module is the single, bounded implementation.

#![allow(dead_code)]

/// Maximum continuation-shift we tolerate before declaring the encoded
/// integer malformed.  RFC 7541 places no hard cap, but any value whose
/// continuation bytes push the shift past 56 already exceeds every length
/// this kernel will accept downstream (header-list and frame caps are far
/// smaller), so rejecting here costs nothing and removes the shift-overflow
/// hazard entirely.  Matches `http2::decode_prefix_int`.
pub const HPACK_INT_MAX_SHIFT: usize = 56;

/// Decode an HPACK integer with an `prefix_bits`-bit prefix from the start
/// of `data`.  Returns `(value, bytes_consumed)` on success, or `None` when
/// the encoding is truncated, malformed, or would overflow.
///
/// `prefix_bits` must be in `1..=8`.  The first byte's low `prefix_bits`
/// bits hold the prefix; an all-ones prefix means the value continues in
/// subsequent 7-bit groups with the high bit as the continuation flag.
pub fn decode_hpack_int(data: &[u8], prefix_bits: u32) -> Option<(usize, usize)> {
    if data.is_empty() || !(1..=8).contains(&prefix_bits) {
        return None;
    }
    let mask = ((1u16 << prefix_bits) - 1) as u8;
    let mut value = (data[0] & mask) as usize;
    if value < mask as usize {
        return Some((value, 1));
    }

    let mut shift = 0usize;
    let mut idx = 1usize;
    loop {
        if idx >= data.len() {
            return None;
        }
        // Reject before the shift can exceed the integer width.  Without
        // this bound a hostile peer's long continuation run drives `shift`
        // past `usize::BITS`, which panics (overflow-checks) / aborts the
        // kernel.  Mirrors the guard in `http2::decode_prefix_int`.
        if shift > HPACK_INT_MAX_SHIFT {
            return None;
        }
        let byte = data[idx];
        let chunk = ((byte & 0x7f) as usize).checked_shl(shift as u32)?;
        value = value.saturating_add(chunk);
        idx += 1;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    Some((value, idx))
}
