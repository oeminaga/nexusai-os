// Minimal WebSocket server support (RFC 6455).
// Provides only what's needed for receiving binary frames from a single
// client — handshake, frame parsing, and unmasking.

extern crate alloc;
use alloc::string::String;
use alloc::vec::Vec;

/// WebSocket GUID for Sec-WebSocket-Accept (RFC 6455 §4.2.2)
const WS_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-5AB9F681B5E3";

const SHA1_DIGEST: usize = 20;
const SHA1_BLOCK: usize = 64;

/// WebSocket opcodes
pub const OP_CONTINUATION: u8 = 0x00;
pub const OP_TEXT: u8 = 0x01;
pub const OP_BINARY: u8 = 0x02;
pub const OP_CLOSE: u8 = 0x08;
pub const OP_PING: u8 = 0x09;
pub const OP_PONG: u8 = 0x0A;

/// Hard cap on a single frame's payload (RFC 6455 §5.2).  Any frame whose
/// declared payload exceeds this fails parsing and the connection MUST be
/// dropped — without it the 7/16/64-bit length encodings can request up to
/// `usize::MAX` bytes and starve the kernel heap.
pub const WS_MAX_FRAME_PAYLOAD: usize = 1024 * 1024; // 1 MiB

/// Identifies which side of the WebSocket connection is parsing.  RFC 6455
/// §5.1 mandates that every client→server frame is masked and every
/// server→client frame is unmasked; mismatches are protocol errors and the
/// connection MUST be failed.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WsRole {
    Server,
    Client,
}

// ── SHA-1 (FIPS 180-4) ──────────────────────────────────────────────────

/// Compute SHA-1 digest of `data`.
fn sha1(data: &[u8]) -> [u8; SHA1_DIGEST] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];

    let bit_len = (data.len() as u64) * 8;
    let pad_zeros = (SHA1_BLOCK - ((data.len() + 9) % SHA1_BLOCK)) % SHA1_BLOCK;
    let total = data.len() + 1 + pad_zeros + 8;

    let mut buf = alloc::vec![0u8; total];
    buf[..data.len()].copy_from_slice(data);
    buf[data.len()] = 0x80;
    let lo = total - 8;
    buf[lo..lo + 8].copy_from_slice(&bit_len.to_be_bytes());

    for block in buf.chunks_exact(SHA1_BLOCK) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, item) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*item);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; SHA1_DIGEST];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

// ── Handshake helpers ────────────────────────────────────────────────────

/// Compute Sec-WebSocket-Accept from client key.
pub fn compute_accept_key(client_key: &[u8]) -> String {
    let mut input = Vec::with_capacity(client_key.len() + WS_GUID.len());
    input.extend_from_slice(client_key);
    input.extend_from_slice(WS_GUID);
    let hash = sha1(&input);
    crate::kernel::https_client::base64_encode(&hash)
}

/// Extract Sec-WebSocket-Key value from an HTTP upgrade request.
pub fn extract_ws_key(request: &[u8]) -> Option<&[u8]> {
    let needle = b"Sec-WebSocket-Key: ";
    let len = request.len();
    if len < needle.len() {
        return None;
    }
    for i in 0..=len - needle.len() {
        if starts_with_ignore_ascii_case(&request[i..], needle) {
            let start = i + needle.len();
            let mut end = start;
            while end < len && request[end] != b'\r' && request[end] != b'\n' {
                end += 1;
            }
            // trim spaces
            let mut s = start;
            let mut e = end;
            while s < e && request[s] == b' ' {
                s += 1;
            }
            while e > s && request[e - 1] == b' ' {
                e -= 1;
            }
            return Some(&request[s..e]);
        }
    }
    None
}

fn starts_with_ignore_ascii_case(data: &[u8], prefix: &[u8]) -> bool {
    data.len() >= prefix.len()
        && data[..prefix.len()]
            .iter()
            .zip(prefix.iter())
            .all(|(&a, &b)| a.eq_ignore_ascii_case(&b))
}

/// Build the HTTP 101 Switching Protocols response.
pub fn build_upgrade_response(accept_key: &str) -> String {
    let mut r = String::with_capacity(256);
    r.push_str("HTTP/1.1 101 Switching Protocols\r\n");
    r.push_str("Upgrade: websocket\r\n");
    r.push_str("Connection: Upgrade\r\n");
    r.push_str("Sec-WebSocket-Accept: ");
    r.push_str(accept_key);
    r.push_str("\r\n\r\n");
    r
}

// ── Frame parsing ────────────────────────────────────────────────────────

/// Result of parsing one WebSocket frame from a byte buffer.
#[derive(Copy, Clone)]
pub struct WsFrame {
    /// Total bytes consumed (header + mask + payload).
    pub total_len: usize,
    /// Offset of payload within the source buffer.
    pub payload_offset: usize,
    /// Length of payload.
    pub payload_len: usize,
    /// Opcode (`OP_BINARY`, `OP_PING`, …).
    pub opcode: u8,
    /// Masking key (valid only if `masked`).
    pub mask_key: [u8; 4],
    /// Whether the frame was masked (client→server must be).
    pub masked: bool,
    /// Final-fragment bit (`FIN` in RFC 6455 §5.2).
    pub fin: bool,
    /// Reserved bits (`RSV1..3`).  Must be zero unless an extension was
    /// negotiated; this implementation negotiates none, so non-zero rejects.
    pub rsv: u8,
}

/// Try to parse a complete WebSocket frame from `data`.
/// Returns `None` if more bytes are needed **or** if the frame violates
/// RFC 6455 (oversize payload, unknown opcode, bad mask state, RSV non-zero,
/// non-minimal length encoding, or oversized control frame).  Callers MUST
/// treat the latter as a fatal protocol error and drop the connection.
pub fn parse_frame(data: &[u8], role: WsRole) -> Option<WsFrame> {
    if data.len() < 2 {
        return None;
    }
    let fin = (data[0] & 0x80) != 0;
    let rsv = data[0] & 0x70;
    let opcode = data[0] & 0x0F;

    // No extensions negotiated → any RSV bit set is a protocol error.
    if rsv != 0 {
        return None;
    }

    // Reject reserved opcodes.  RFC 6455 §5.2: 0x3..=0x7 (data) and
    // 0xB..=0xF (control) are reserved and MUST fail the connection.
    match opcode {
        OP_CONTINUATION | OP_TEXT | OP_BINARY | OP_CLOSE | OP_PING | OP_PONG => {}
        _ => return None,
    }

    let masked = (data[1] & 0x80) != 0;
    match role {
        WsRole::Server => {
            // Every client→server frame MUST be masked (RFC 6455 §5.1).
            if !masked {
                return None;
            }
        }
        WsRole::Client => {
            // Every server→client frame MUST NOT be masked.
            if masked {
                return None;
            }
        }
    }

    let len7 = (data[1] & 0x7F) as usize;

    // 2026-10-29 (IEC 62304 §5.5.2): keep the if-chain — it mirrors the
    // RFC 6455 §5.2 length-encoding tiers (<126 / 126 / 127) literally.
    #[allow(clippy::comparison_chain)]
    let (payload_len, hdr_end) = if len7 < 126 {
        (len7, 2usize)
    } else if len7 == 126 {
        if data.len() < 4 {
            return None;
        }
        let len16 = u16::from_be_bytes([data[2], data[3]]) as usize;
        // RFC 6455 §5.2: 16-bit length must encode ≥ 126 (minimal encoding).
        if len16 < 126 {
            return None;
        }
        (len16, 4usize)
    } else {
        if data.len() < 10 {
            return None;
        }
        let plen64 = u64::from_be_bytes([
            data[2], data[3], data[4], data[5], data[6], data[7], data[8], data[9],
        ]);
        // High bit must be zero.
        if plen64 & (1 << 63) != 0 {
            return None;
        }
        // Minimal-encoding rule: 64-bit length must be ≥ 65536.
        if plen64 < 65_536 {
            return None;
        }
        if plen64 > WS_MAX_FRAME_PAYLOAD as u64 {
            return None;
        }
        (plen64 as usize, 10usize)
    };

    if payload_len > WS_MAX_FRAME_PAYLOAD {
        return None;
    }

    // Control frames (opcode ≥ 0x8) MUST have FIN=1 and payload ≤ 125 bytes.
    let is_control = opcode >= 0x8;
    if is_control {
        if !fin {
            return None;
        }
        if payload_len > 125 {
            return None;
        }
    }

    let mask_len = if masked { 4 } else { 0 };
    let payload_offset = hdr_end.checked_add(mask_len)?;
    let total = payload_offset.checked_add(payload_len)?;
    if data.len() < total {
        return None;
    }

    let mut mask_key = [0u8; 4];
    if masked {
        mask_key.copy_from_slice(&data[hdr_end..hdr_end + 4]);
    }

    Some(WsFrame {
        total_len: total,
        payload_offset,
        payload_len,
        opcode,
        mask_key,
        masked,
        fin,
        rsv,
    })
}

/// Unmask payload data in-place using XOR with the 4-byte mask key.
pub fn unmask(data: &mut [u8], mask: [u8; 4]) {
    if mask == [0, 0, 0, 0] {
        return;
    }
    let mut chunks = data.chunks_exact_mut(4);
    for chunk in &mut chunks {
        chunk[0] ^= mask[0];
        chunk[1] ^= mask[1];
        chunk[2] ^= mask[2];
        chunk[3] ^= mask[3];
    }
    for (i, byte) in chunks.into_remainder().iter_mut().enumerate() {
        *byte ^= mask[i];
    }
}

/// Encode a server→client frame header (no masking).
pub fn encode_header(opcode: u8, payload_len: usize) -> Vec<u8> {
    let mut hdr = Vec::with_capacity(10);
    hdr.push(0x80 | opcode); // FIN + opcode
    if payload_len < 126 {
        hdr.push(payload_len as u8);
    } else if payload_len < 65536 {
        hdr.push(126);
        hdr.extend_from_slice(&(payload_len as u16).to_be_bytes());
    } else {
        hdr.push(127);
        hdr.extend_from_slice(&(payload_len as u64).to_be_bytes());
    }
    hdr
}
