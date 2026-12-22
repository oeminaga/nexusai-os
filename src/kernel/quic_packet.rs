//! QUIC v1 packet layer: variable-length integers, packet-number coding,
//! long/short headers, and packet protection (RFC 9000 §16-17, RFC 9001 §5).
//!
//! WHY a leaf module: QUIC packet protection is pure byte arithmetic over
//! the AEAD/HKDF crates the TLS stack already ships, and every byte of it is
//! pinned by the RFC 9001 Appendix A vectors.  Keeping it free of kernel
//! dependencies lets `tests/quic_tests.rs` mount the real file and check
//! those vectors (plus an independent `cryptography` cross-check) on the host.
//!
//! Scope (HTTP/3 client, 2026-11-16): QUIC version 1 only.  Initial packets
//! always use AES-128-GCM (RFC 9001 §5.2); Handshake and 1-RTT packets use
//! whatever the TLS handshake negotiated, which for this client is
//! `TLS_AES_128_GCM_SHA256` or `TLS_CHACHA20_POLY1305_SHA256`.  Both hash with
//! SHA-256, so every secret here is 32 bytes.

use alloc::vec::Vec;

use aes::cipher::{generic_array::GenericArray, BlockEncrypt};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::Aes128Gcm;
use chacha20poly1305::ChaCha20Poly1305;
use hkdf::Hkdf;
use sha2::Sha256;

/// QUIC version 1 (RFC 9000).
pub const QUIC_V1: u32 = 0x0000_0001;

/// RFC 9001 §5.2 Initial salt for QUIC version 1.
pub const INITIAL_SALT_V1: [u8; 20] = [
    0x38, 0x76, 0x2c, 0xf7, 0xf5, 0x59, 0x34, 0xb3, 0x4d, 0x17, 0x9a, 0xe6, 0xa4, 0xc8, 0x0c, 0xad,
    0xcc, 0xbb, 0x7f, 0x0a,
];

/// AEAD tag length for both supported suites.
pub const TAG_LEN: usize = 16;
/// Header-protection sample length (RFC 9001 §5.4.2).
pub const SAMPLE_LEN: usize = 16;
/// Longest connection ID QUIC v1 allows (RFC 9000 §17.2).
pub const MAX_CID_LEN: usize = 20;
/// Smallest UDP payload a client may send in a datagram carrying an Initial
/// packet (RFC 9000 §14.1).
pub const MIN_INITIAL_DATAGRAM: usize = 1200;

// ── Variable-length integers (RFC 9000 §16) ────────────────────────────────

/// Largest value a QUIC varint can carry (2^62 - 1).
pub const VARINT_MAX: u64 = (1 << 62) - 1;

/// Encoded size of `v`, or `None` when it exceeds `VARINT_MAX`.
pub const fn varint_len(v: u64) -> Option<usize> {
    if v < (1 << 6) {
        Some(1)
    } else if v < (1 << 14) {
        Some(2)
    } else if v < (1 << 30) {
        Some(4)
    } else if v <= VARINT_MAX {
        Some(8)
    } else {
        None
    }
}

/// Append `v` in the shortest varint form.  Values above `VARINT_MAX` are a
/// caller bug (every QUIC quantity is bounded by it), so they saturate.
pub fn put_varint(out: &mut Vec<u8>, v: u64) {
    let v = v.min(VARINT_MAX);
    match varint_len(v) {
        Some(1) => out.push(v as u8),
        Some(2) => out.extend_from_slice(&((v as u16) | 0x4000).to_be_bytes()),
        Some(4) => out.extend_from_slice(&((v as u32) | 0x8000_0000).to_be_bytes()),
        _ => out.extend_from_slice(&(v | 0xC000_0000_0000_0000).to_be_bytes()),
    }
}

/// Append `v` as a varint of exactly `len` bytes (1, 2, 4 or 8).  Used for
/// the long-header Length field, which is written before its value is known.
pub fn put_varint_fixed(out: &mut Vec<u8>, v: u64, len: usize) {
    match len {
        1 => out.push((v & 0x3F) as u8),
        2 => out.extend_from_slice(&((v as u16 & 0x3FFF) | 0x4000).to_be_bytes()),
        4 => out.extend_from_slice(&((v as u32 & 0x3FFF_FFFF) | 0x8000_0000).to_be_bytes()),
        _ => out.extend_from_slice(&((v & VARINT_MAX) | 0xC000_0000_0000_0000).to_be_bytes()),
    }
}

/// Decode one varint from the front of `buf`: `(value, bytes_consumed)`.
pub fn get_varint(buf: &[u8]) -> Option<(u64, usize)> {
    let first = *buf.first()?;
    let len = 1usize << (first >> 6);
    if buf.len() < len {
        return None;
    }
    let mut v = u64::from(first & 0x3F);
    for &b in &buf[1..len] {
        v = (v << 8) | u64::from(b);
    }
    Some((v, len))
}

/// Cursor over a received buffer.  Every read is bounds-checked and returns
/// `None` on truncation, so wire parsing never panics.
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub const fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    pub const fn pos(&self) -> usize {
        self.pos
    }
    pub const fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }
    pub const fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }
    pub fn u8(&mut self) -> Option<u8> {
        let b = *self.buf.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }
    pub fn u32(&mut self) -> Option<u32> {
        let s = self.bytes(4)?;
        Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    pub fn varint(&mut self) -> Option<u64> {
        let (v, n) = get_varint(&self.buf[self.pos..])?;
        self.pos += n;
        Some(v)
    }
    pub fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let s = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(s)
    }
    /// Varint length prefix followed by that many bytes.
    pub fn vbytes(&mut self) -> Option<&'a [u8]> {
        let n = usize::try_from(self.varint()?).ok()?;
        self.bytes(n)
    }
    pub fn rest(&mut self) -> &'a [u8] {
        let s = &self.buf[self.pos..];
        self.pos = self.buf.len();
        s
    }
}

// ── Packet numbers (RFC 9000 §17.1, Appendix A.2/A.3) ─────────────────────

/// Bytes needed to send `pn` so the peer can recover it, given the largest
/// packet number the peer has acknowledged (RFC 9000 Appendix A.2).
pub fn pn_len(pn: u64, largest_acked: Option<u64>) -> usize {
    let unacked = match largest_acked {
        Some(la) => pn.saturating_sub(la),
        None => pn.saturating_add(1),
    };
    // Need more than twice the unacked range: bits = log2(unacked) + 1.
    let bits = 64 - unacked.leading_zeros() as usize + 1;
    bits.div_ceil(8).clamp(1, 4)
}

/// Recover a full packet number from its `pn_nbits`-bit truncation
/// (RFC 9000 Appendix A.3).
pub fn decode_pn(largest_pn: Option<u64>, truncated: u64, pn_nbits: u32) -> u64 {
    let expected = largest_pn.map_or(0, |l| l + 1);
    let win = 1u64 << pn_nbits;
    let hwin = win / 2;
    let mask = win - 1;
    let candidate = (expected & !mask) | truncated;
    if candidate + hwin <= expected && candidate < (1u64 << 62) - win {
        candidate + win
    } else if candidate > expected + hwin && candidate >= win {
        candidate - win
    } else {
        candidate
    }
}

// ── Key derivation (RFC 9001 §5.1-5.2) ─────────────────────────────────────

/// TLS 1.3 HKDF-Expand-Label with an empty context (RFC 8446 §7.1), which is
/// the only form QUIC packet protection uses.
pub fn expand_label(secret: &[u8; 32], label: &[u8], out: &mut [u8]) -> bool {
    let Ok(hk) = Hkdf::<Sha256>::from_prk(secret) else {
        return false;
    };
    let full = 6 + label.len();
    if full > 255 || out.len() > u16::MAX as usize {
        return false;
    }
    let mut info: Vec<u8> = Vec::with_capacity(4 + full);
    info.extend_from_slice(&(out.len() as u16).to_be_bytes());
    info.push(full as u8);
    info.extend_from_slice(b"tls13 ");
    info.extend_from_slice(label);
    info.push(0); // empty context
    hk.expand(&info, out).is_ok()
}

/// `client_initial_secret`, `server_initial_secret` for a client-chosen
/// Destination Connection ID (RFC 9001 §5.2).
pub fn initial_secrets(dcid: &[u8]) -> ([u8; 32], [u8; 32]) {
    let (prk, _) = Hkdf::<Sha256>::extract(Some(&INITIAL_SALT_V1), dcid);
    let mut initial = [0u8; 32];
    initial.copy_from_slice(&prk);
    let mut client = [0u8; 32];
    let mut server = [0u8; 32];
    let _ = expand_label(&initial, b"client in", &mut client);
    let _ = expand_label(&initial, b"server in", &mut server);
    initial.fill(0);
    (client, server)
}

/// The AEAD protecting a packet-number space.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Suite {
    /// `TLS_AES_128_GCM_SHA256` (always used for Initial packets).
    Aes128Gcm,
    /// `TLS_CHACHA20_POLY1305_SHA256`.
    ChaCha20Poly1305,
}

impl Suite {
    pub const fn key_len(self) -> usize {
        match self {
            Self::Aes128Gcm => 16,
            Self::ChaCha20Poly1305 => 32,
        }
    }
}

/// Packet-protection keys for one direction of one packet-number space.
#[derive(Clone)]
pub struct PacketKeys {
    pub suite: Suite,
    pub key: [u8; 32],
    pub iv: [u8; 12],
    pub hp: [u8; 32],
}

impl Drop for PacketKeys {
    fn drop(&mut self) {
        self.key.fill(0);
        self.iv.fill(0);
        self.hp.fill(0);
    }
}

impl PacketKeys {
    /// Derive "quic key" / "quic iv" / "quic hp" from a traffic secret.
    pub fn from_secret(suite: Suite, secret: &[u8; 32]) -> Self {
        let kl = suite.key_len();
        let mut k = Self {
            suite,
            key: [0; 32],
            iv: [0; 12],
            hp: [0; 32],
        };
        let _ = expand_label(secret, b"quic key", &mut k.key[..kl]);
        let _ = expand_label(secret, b"quic iv", &mut k.iv);
        let _ = expand_label(secret, b"quic hp", &mut k.hp[..kl]);
        k
    }

    fn nonce(&self, pn: u64) -> [u8; 12] {
        let mut n = self.iv;
        for (d, s) in n[4..].iter_mut().zip(pn.to_be_bytes()) {
            *d ^= s;
        }
        n
    }

    /// AEAD-seal `payload` with the unprotected `header` as AAD.
    /// Returns ciphertext ‖ tag.
    pub fn seal(&self, pn: u64, header: &[u8], payload: &[u8]) -> Option<Vec<u8>> {
        let nonce = self.nonce(pn);
        let p = Payload {
            msg: payload,
            aad: header,
        };
        match self.suite {
            Suite::Aes128Gcm => Aes128Gcm::new_from_slice(&self.key[..16])
                .ok()?
                .encrypt(GenericArray::from_slice(&nonce), p)
                .ok(),
            Suite::ChaCha20Poly1305 => ChaCha20Poly1305::new_from_slice(&self.key)
                .ok()?
                .encrypt(GenericArray::from_slice(&nonce), p)
                .ok(),
        }
    }

    /// AEAD-open `ciphertext` (‖ tag) with `header` as AAD.
    pub fn open(&self, pn: u64, header: &[u8], ciphertext: &[u8]) -> Option<Vec<u8>> {
        let nonce = self.nonce(pn);
        let p = Payload {
            msg: ciphertext,
            aad: header,
        };
        match self.suite {
            Suite::Aes128Gcm => Aes128Gcm::new_from_slice(&self.key[..16])
                .ok()?
                .decrypt(GenericArray::from_slice(&nonce), p)
                .ok(),
            Suite::ChaCha20Poly1305 => ChaCha20Poly1305::new_from_slice(&self.key)
                .ok()?
                .decrypt(GenericArray::from_slice(&nonce), p)
                .ok(),
        }
    }

    /// Five-byte header-protection mask for `sample` (RFC 9001 §5.4.3/5.4.4).
    pub fn hp_mask(&self, sample: &[u8]) -> Option<[u8; 5]> {
        let sample = sample.get(..SAMPLE_LEN)?;
        let mut mask = [0u8; 5];
        match self.suite {
            Suite::Aes128Gcm => {
                let c = aes::Aes128::new(GenericArray::from_slice(&self.hp[..16]));
                let mut block = GenericArray::clone_from_slice(sample);
                c.encrypt_block(&mut block);
                mask.copy_from_slice(&block[..5]);
            }
            Suite::ChaCha20Poly1305 => {
                use chacha20::cipher::{KeyIvInit, StreamCipher, StreamCipherSeek};
                let counter = u32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]);
                let mut c = chacha20::ChaCha20::new(
                    GenericArray::from_slice(&self.hp),
                    GenericArray::from_slice(&sample[4..16]),
                );
                c.seek(u64::from(counter) * 64);
                c.apply_keystream(&mut mask);
            }
        }
        Some(mask)
    }
}

/// Next-generation 1-RTT secret for a key update (RFC 9001 §6.1).
pub fn next_secret(secret: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let _ = expand_label(secret, b"quic ku", &mut out);
    out
}

/// Both directions of one packet-number space, from the client's view.
pub struct SpaceKeys {
    pub tx: PacketKeys,
    pub rx: PacketKeys,
}

impl SpaceKeys {
    /// Client-side Initial keys for the Destination Connection ID the client
    /// put in its first Initial (or the server's Retry SCID).
    pub fn client_initial(dcid: &[u8]) -> Self {
        let (mut c, mut s) = initial_secrets(dcid);
        let keys = Self {
            tx: PacketKeys::from_secret(Suite::Aes128Gcm, &c),
            rx: PacketKeys::from_secret(Suite::Aes128Gcm, &s),
        };
        c.fill(0);
        s.fill(0);
        keys
    }
}

// ── Headers (RFC 9000 §17) ────────────────────────────────────────────────

/// Long-header packet types (RFC 9000 Table 5).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LongType {
    Initial,
    ZeroRtt,
    Handshake,
    Retry,
}

impl LongType {
    const fn bits(self) -> u8 {
        match self {
            Self::Initial => 0,
            Self::ZeroRtt => 1,
            Self::Handshake => 2,
            Self::Retry => 3,
        }
    }
    const fn from_bits(b: u8) -> Self {
        match b & 3 {
            0 => Self::Initial,
            1 => Self::ZeroRtt,
            2 => Self::Handshake,
            _ => Self::Retry,
        }
    }
}

/// What a received packet's header says before header protection is
/// removed.  Offsets are relative to the start of THIS packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Header<'a> {
    Long {
        ty: LongType,
        version: u32,
        dcid: &'a [u8],
        scid: &'a [u8],
        /// Initial packets only (empty otherwise).
        token: &'a [u8],
        /// Offset of the (protected) packet number.
        pn_offset: usize,
        /// Total length of this packet inside the datagram.
        packet_len: usize,
    },
    /// Retry (RFC 9000 §17.2.5): no packet number, integrity tag at the end.
    Retry {
        version: u32,
        dcid: &'a [u8],
        scid: &'a [u8],
        token: &'a [u8],
    },
    /// Version Negotiation (RFC 9000 §17.2.1).
    VersionNegotiation {
        dcid: &'a [u8],
        scid: &'a [u8],
        versions: &'a [u8],
    },
    /// 1-RTT.  Runs to the end of the datagram.
    Short { dcid: &'a [u8], pn_offset: usize },
}

/// Parse the header of the packet at the front of `buf` (one datagram may
/// coalesce several).  `short_dcid_len` is the length of the connection IDs
/// this endpoint issued (short headers do not carry it).
pub fn parse_header(buf: &[u8], short_dcid_len: usize) -> Option<Header<'_>> {
    let mut r = Reader::new(buf);
    let first = r.u8()?;
    if first & 0x80 == 0 {
        // Short header: fixed bit must be set (RFC 9000 §17.3.1).
        if first & 0x40 == 0 {
            return None;
        }
        let dcid = r.bytes(short_dcid_len)?;
        return Some(Header::Short {
            dcid,
            pn_offset: r.pos(),
        });
    }
    let version = r.u32()?;
    let dcid_len = r.u8()? as usize;
    if dcid_len > MAX_CID_LEN {
        return None;
    }
    let dcid = r.bytes(dcid_len)?;
    let scid_len = r.u8()? as usize;
    if scid_len > MAX_CID_LEN {
        return None;
    }
    let scid = r.bytes(scid_len)?;
    if version == 0 {
        return Some(Header::VersionNegotiation {
            dcid,
            scid,
            versions: r.rest(),
        });
    }
    if first & 0x40 == 0 {
        return None;
    }
    let ty = LongType::from_bits(first >> 4);
    if ty == LongType::Retry {
        let rest = r.rest();
        if rest.len() < 16 {
            return None;
        }
        return Some(Header::Retry {
            version,
            dcid,
            scid,
            token: &rest[..rest.len() - 16],
        });
    }
    let token = if ty == LongType::Initial {
        r.vbytes()?
    } else {
        &[]
    };
    let length = usize::try_from(r.varint()?).ok()?;
    let pn_offset = r.pos();
    let packet_len = pn_offset.checked_add(length)?;
    // Length must cover the 4-byte sample offset plus the 16-byte sample.
    if packet_len > buf.len() || length < 4 + SAMPLE_LEN {
        return None;
    }
    Some(Header::Long {
        ty,
        version,
        dcid,
        scid,
        token,
        pn_offset,
        packet_len,
    })
}

/// A packet after header protection and AEAD are removed.
pub struct Opened {
    pub pn: u64,
    /// Short header key-phase bit (always false for long headers).
    pub key_phase: bool,
    pub payload: Vec<u8>,
}

/// Remove header protection from `pkt[..len]` (one packet, modified in
/// place) and decrypt it.  `largest_pn` is the largest packet number
/// received so far in this space.  Returns `None` on any failure, and the
/// caller MUST then drop the packet silently (RFC 9001 §5.5) — `pkt` is
/// left partially unmasked, so it must not be reused either.
pub fn open_packet(
    pkt: &mut [u8],
    pn_offset: usize,
    keys: &PacketKeys,
    largest_pn: Option<u64>,
) -> Option<Opened> {
    let sample_at = pn_offset.checked_add(4)?;
    let sample = pkt.get(sample_at..sample_at + SAMPLE_LEN)?;
    let mask = keys.hp_mask(sample)?;
    let long = pkt[0] & 0x80 != 0;
    pkt[0] ^= mask[0] & if long { 0x0F } else { 0x1F };
    let n = (pkt[0] & 0x03) as usize + 1;
    let mut truncated = 0u64;
    for i in 0..n {
        pkt[pn_offset + i] ^= mask[1 + i];
        truncated = (truncated << 8) | u64::from(pkt[pn_offset + i]);
    }
    // Reserved bits must be zero AFTER removing protection (RFC 9000
    // §17.2/§17.3.1); a violation is a PROTOCOL_VIOLATION, but only once the
    // packet authenticates — the caller learns of it via `reserved_bits_set`.
    let pn = decode_pn(largest_pn, truncated, (n * 8) as u32);
    let hdr_end = pn_offset + n;
    let payload = keys.open(pn, &pkt[..hdr_end], &pkt[hdr_end..])?;
    Some(Opened {
        pn,
        key_phase: !long && pkt[0] & 0x04 != 0,
        payload,
    })
}

/// True when the unprotected first byte has reserved bits set (RFC 9000:
/// long header bits 0x0C, short header bits 0x18).
pub const fn reserved_bits_set(first: u8) -> bool {
    if first & 0x80 != 0 {
        first & 0x0C != 0
    } else {
        first & 0x18 != 0
    }
}

/// Pad `payload` with PADDING frames so the header-protection sample exists
/// (RFC 9001 §5.4.2: `pn_len` + `payload_len` >= 4).
fn pad_for_sample(payload: &mut Vec<u8>, pnl: usize) {
    while payload.len() + pnl < 4 {
        payload.push(0x00);
    }
}

/// Apply header protection to a sealed packet in place.
fn protect_header(pkt: &mut [u8], pn_offset: usize, pnl: usize, keys: &PacketKeys) -> Option<()> {
    let sample_at = pn_offset + 4;
    let mask = keys.hp_mask(pkt.get(sample_at..sample_at + SAMPLE_LEN)?)?;
    let long = pkt[0] & 0x80 != 0;
    pkt[0] ^= mask[0] & if long { 0x0F } else { 0x1F };
    for i in 0..pnl {
        pkt[pn_offset + i] ^= mask[1 + i];
    }
    Some(())
}

/// Build, seal and header-protect one long-header packet.
///
/// `min_len`, when set, pads the payload with PADDING frames so the whole
/// packet is at least that long — the client uses it to reach the
/// 1200-byte Initial datagram floor.
#[allow(clippy::too_many_arguments)]
pub fn seal_long(
    ty: LongType,
    dcid: &[u8],
    scid: &[u8],
    token: &[u8],
    pn: u64,
    largest_acked: Option<u64>,
    payload: &[u8],
    keys: &PacketKeys,
    min_len: usize,
) -> Option<Vec<u8>> {
    let pnl = pn_len(pn, largest_acked);
    let mut body = payload.to_vec();
    pad_for_sample(&mut body, pnl);
    let mut hdr: Vec<u8> = Vec::with_capacity(64 + token.len());
    hdr.push(0xC0 | (ty.bits() << 4) | (pnl as u8 - 1));
    hdr.extend_from_slice(&QUIC_V1.to_be_bytes());
    hdr.push(dcid.len() as u8);
    hdr.extend_from_slice(dcid);
    hdr.push(scid.len() as u8);
    hdr.extend_from_slice(scid);
    if ty == LongType::Initial {
        put_varint(&mut hdr, token.len() as u64);
        hdr.extend_from_slice(token);
    }
    // Length is always written as a 2-byte varint (max 16383), which covers
    // any packet that fits a 1500-byte datagram.
    let fixed = hdr.len() + 2 + pnl + TAG_LEN;
    if fixed + body.len() < min_len {
        body.resize(min_len - fixed, 0x00);
    }
    let length = pnl + body.len() + TAG_LEN;
    if length > 0x3FFF {
        return None;
    }
    put_varint_fixed(&mut hdr, length as u64, 2);
    let pn_offset = hdr.len();
    hdr.extend_from_slice(&pn.to_be_bytes()[8 - pnl..]);
    let ct = keys.seal(pn, &hdr, &body)?;
    let mut pkt = hdr;
    pkt.extend_from_slice(&ct);
    protect_header(&mut pkt, pn_offset, pnl, keys)?;
    Some(pkt)
}

/// Build, seal and header-protect one 1-RTT (short-header) packet.
pub fn seal_short(
    dcid: &[u8],
    key_phase: bool,
    pn: u64,
    largest_acked: Option<u64>,
    payload: &[u8],
    keys: &PacketKeys,
) -> Option<Vec<u8>> {
    let pnl = pn_len(pn, largest_acked);
    let mut body = payload.to_vec();
    pad_for_sample(&mut body, pnl);
    let mut hdr: Vec<u8> = Vec::with_capacity(1 + dcid.len() + 4);
    hdr.push(0x40 | if key_phase { 0x04 } else { 0 } | (pnl as u8 - 1));
    hdr.extend_from_slice(dcid);
    let pn_offset = hdr.len();
    hdr.extend_from_slice(&pn.to_be_bytes()[8 - pnl..]);
    let ct = keys.seal(pn, &hdr, &body)?;
    let mut pkt = hdr;
    pkt.extend_from_slice(&ct);
    protect_header(&mut pkt, pn_offset, pnl, keys)?;
    Some(pkt)
}

// ── Retry integrity (RFC 9001 §5.8) ───────────────────────────────────────

const RETRY_KEY_V1: [u8; 16] = [
    0xbe, 0x0c, 0x69, 0x0b, 0x9f, 0x66, 0x57, 0x5a, 0x1d, 0x76, 0x6b, 0x54, 0xe3, 0x68, 0xc8, 0x4e,
];
const RETRY_NONCE_V1: [u8; 12] = [
    0x46, 0x15, 0x99, 0xd3, 0x5d, 0x63, 0x2b, 0xf2, 0x23, 0x98, 0x25, 0xbb,
];

/// Verify a Retry packet's integrity tag against the DCID the client sent
/// in its first Initial.  An unverifiable Retry MUST be discarded.
pub fn retry_tag_valid(retry: &[u8], original_dcid: &[u8]) -> bool {
    if retry.len() < 16 || original_dcid.len() > MAX_CID_LEN {
        return false;
    }
    let (body, tag) = retry.split_at(retry.len() - 16);
    let mut pseudo: Vec<u8> = Vec::with_capacity(1 + original_dcid.len() + body.len());
    pseudo.push(original_dcid.len() as u8);
    pseudo.extend_from_slice(original_dcid);
    pseudo.extend_from_slice(body);
    let Ok(c) = Aes128Gcm::new_from_slice(&RETRY_KEY_V1) else {
        return false;
    };
    let Ok(expected) = c.encrypt(
        GenericArray::from_slice(&RETRY_NONCE_V1),
        Payload {
            msg: &[],
            aad: &pseudo,
        },
    ) else {
        return false;
    };
    // Constant-time compare: the tag is an integrity check.
    expected.len() == 16 && expected.iter().zip(tag).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0
}
