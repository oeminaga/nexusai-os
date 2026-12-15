//! Link authentication: session key derivation and the per-frame tag.
//!
//! What the tag is for (spec section 5.3): it stops insertion and masquerade
//! by anything else on the bus, and binds every frame to the session both
//! ends agreed on.  It does NOT stop a compromised host, which holds the
//! host-side key.  That case is covered by giving host messages no authority
//! (see `msg`: no pause, acknowledge or confirm message exists).
//!
//! The crate carries no crypto of its own: each side supplies HMAC-SHA-256
//! through [`Platform`] (the kernel its accelerated implementation, the MCU
//! its qualified one), and HKDF (RFC 5869) is built on top of that here so
//! both ends derive the key with the same code.

/// What a processor must supply.  `hmac_sha256` is HMAC-SHA-256 over the
/// concatenation of `parts`; `nonce` returns 16 fresh random bytes on every
/// call (a repeated nonce would let an old session's frames be replayed).
pub trait Platform {
    fn hmac_sha256(&self, key: &[u8], parts: &[&[u8]]) -> [u8; 32];
    fn nonce(&mut self) -> [u8; 16];
}

/// HKDF `info`: versioned, so a later protocol revision derives other keys.
pub const KDF_INFO: &[u8] = b"nxsafe-link v1 session";

/// HKDF-SHA-256 with `salt = mcu_nonce || host_nonce`, `ikm = device_key`,
/// `info = KDF_INFO || hello`, 32 bytes (one expand block).
///
/// `hello` is the payload of the `Hello` frame exactly as sent and as
/// received.  `Hello` cannot be tagged (no key exists yet), so binding it
/// here is what authenticates its fields: if anything in it was altered in
/// flight the two ends derive different keys and the `HelloAck` tag fails.
pub fn session_key<P: Platform>(
    p: &P,
    device_key: &[u8; 32],
    mcu_nonce: &[u8; 16],
    host_nonce: &[u8; 16],
    hello: &[u8],
) -> [u8; 32] {
    // Extract: PRK = HMAC(salt, ikm).  The salt is the HMAC key, passed in
    // two parts so no temporary buffer is needed.
    let mut salt = [0u8; 32];
    for (dst, src) in salt.iter_mut().zip(mcu_nonce.iter().chain(host_nonce)) {
        *dst = *src;
    }
    let prk = p.hmac_sha256(&salt, &[device_key]);
    // Expand: T(1) = HMAC(PRK, info || 0x01).
    p.hmac_sha256(&prk, &[KDF_INFO, hello, &[1]])
}

/// The frame tag: HMAC-SHA-256 over the signed bytes, truncated to 16 bytes.
pub fn tag<P: Platform>(p: &P, key: &[u8; 32], signed: &[u8]) -> [u8; 16] {
    let full = p.hmac_sha256(key, &[signed]);
    let mut out = [0u8; 16];
    for (dst, src) in out.iter_mut().zip(full.iter()) {
        *dst = *src;
    }
    out
}

/// Equality without an early exit, so the time taken does not reveal how
/// many leading tag bytes an attacker guessed.  Different lengths are simply
/// unequal (lengths are public).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// The 32-bit session id carried in every frame: the first four nonce bytes.
pub fn session_id(nonce: &[u8; 16]) -> u32 {
    let [a, b, c, d, ..] = *nonce;
    u32::from_le_bytes([a, b, c, d])
}
