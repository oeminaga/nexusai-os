//! MSCHAPv2 (RFC 2759) and its key derivation (RFC 3079), the inner method
//! of PEAP on WPA2/3-Enterprise networks (2026-12-17, owner decision).
//!
//! Pure leaf, host-tested against the RFC 2759 §9.2 and RFC 3079 §3.5.3
//! vectors (`tests/wifi_eap_tests.rs`).
//!
//! The algorithms are the protocol's, not a choice: the NT password hash
//! is MD4 over the UTF-16LE password and the response is the 8-octet
//! challenge DES-encrypted under three 7-octet slices of that hash.  The
//! RADIUS server computes the same values to compare, so nothing stronger
//! can be substituted.  An observer of one exchange can recover the
//! password hash with 2^56 DES work, which is why `wifi_eap` runs MSCHAPv2
//! only inside a TLS tunnel whose server certificate validated against the
//! operator's CA and server name.  No value derived here is logged.

#![allow(dead_code)]

use des::cipher::{BlockEncrypt, KeyInit};
use md4::{Digest as _, Md4};
use sha1::Sha1;

pub const CHALLENGE_LEN: usize = 16;
pub const NT_RESPONSE_LEN: usize = 24;
pub const AUTH_RESPONSE_LEN: usize = 20;
/// Longest password accepted (RFC 2759 §8.1: 256 Unicode characters).
pub const MAX_PASSWORD_CHARS: usize = 256;

/// `"DOMAIN\user"` -> `"user"`: the domain is not part of the challenge
/// hash (RFC 2759 §8.2; Windows peers strip it the same way).
pub fn remove_domain(user: &[u8]) -> &[u8] {
    match user.iter().position(|&b| b == b'\\') {
        Some(i) => &user[i + 1..],
        None => user,
    }
}

/// NtPasswordHash (RFC 2759 §8.3): MD4 of the password in UTF-16LE.
/// `None` for a password that is not UTF-8 or longer than 256 characters.
pub fn nt_password_hash(password: &[u8]) -> Option<[u8; 16]> {
    let s = core::str::from_utf8(password).ok()?;
    if s.chars().count() > MAX_PASSWORD_CHARS {
        return None;
    }
    let mut h = Md4::new();
    for u in s.encode_utf16() {
        h.update(u.to_le_bytes());
    }
    Some(h.finalize().into())
}

/// HashNtPasswordHash (RFC 2759 §8.4).
pub fn hash_nt_password_hash(hash: &[u8; 16]) -> [u8; 16] {
    Md4::digest(hash).into()
}

/// ChallengeHash (RFC 2759 §8.2): SHA-1(peer || authenticator || user)[..8].
pub fn challenge_hash(
    peer: &[u8; CHALLENGE_LEN],
    auth: &[u8; CHALLENGE_LEN],
    user: &[u8],
) -> [u8; 8] {
    let mut h = Sha1::new();
    h.update(peer);
    h.update(auth);
    h.update(remove_domain(user));
    let d = h.finalize();
    let mut o = [0u8; 8];
    o.copy_from_slice(&d[..8]);
    o
}

/// 7 key octets -> the 8-octet DES key (parity bits set, as every
/// implementation does; DES ignores them).
fn des_key(k7: &[u8]) -> [u8; 8] {
    let mut out = [0u8; 8];
    let mut next = 0u8;
    for i in 0..7 {
        let t = k7[i];
        out[i] = (t >> i) | next | 1;
        next = t << (7 - i);
    }
    out[7] = next | 1;
    out
}

fn des_encrypt(k7: &[u8], block: &[u8; 8]) -> [u8; 8] {
    let c = des::Des::new_from_slice(&des_key(k7)).expect("8-octet DES key");
    let mut b = des::cipher::generic_array::GenericArray::clone_from_slice(block);
    c.encrypt_block(&mut b);
    let mut o = [0u8; 8];
    o.copy_from_slice(&b);
    o
}

/// ChallengeResponse (RFC 2759 §8.5).
pub fn challenge_response(challenge: &[u8; 8], pw_hash: &[u8; 16]) -> [u8; NT_RESPONSE_LEN] {
    let mut z = [0u8; 21];
    z[..16].copy_from_slice(pw_hash);
    let mut o = [0u8; NT_RESPONSE_LEN];
    for i in 0..3 {
        o[i * 8..i * 8 + 8].copy_from_slice(&des_encrypt(&z[i * 7..i * 7 + 7], challenge));
    }
    o
}

const MAGIC1: &[u8; 39] = b"Magic server to client signing constant";
const MAGIC2: &[u8; 41] = b"Pad to make it do more than one iteration";

/// GenerateAuthenticatorResponse (RFC 2759 §8.7), the 20 octets the
/// server's `S=` carries in hex.
pub fn authenticator_response(
    pw_hash: &[u8; 16],
    nt_response: &[u8; NT_RESPONSE_LEN],
    peer: &[u8; CHALLENGE_LEN],
    auth: &[u8; CHALLENGE_LEN],
    user: &[u8],
) -> [u8; AUTH_RESPONSE_LEN] {
    let hh = hash_nt_password_hash(pw_hash);
    let mut h = Sha1::new();
    h.update(hh);
    h.update(nt_response);
    h.update(MAGIC1);
    let digest = h.finalize();
    let ch = challenge_hash(peer, auth, user);
    let mut h = Sha1::new();
    h.update(digest);
    h.update(ch);
    h.update(MAGIC2);
    h.finalize().into()
}

/// GetMasterKey (RFC 3079 §3.4).
pub fn master_key(pw_hash_hash: &[u8; 16], nt_response: &[u8; NT_RESPONSE_LEN]) -> [u8; 16] {
    const MAGIC: &[u8; 27] = b"This is the MPPE Master Key";
    let mut h = Sha1::new();
    h.update(pw_hash_hash);
    h.update(nt_response);
    h.update(MAGIC);
    let d = h.finalize();
    let mut o = [0u8; 16];
    o.copy_from_slice(&d[..16]);
    o
}

/// GetAsymmetricStartKey (RFC 3079 §3.4), 128-bit keys.
pub fn asymmetric_start_key(master: &[u8; 16], is_send: bool, is_server: bool) -> [u8; 16] {
    const MAGIC2: &[u8; 84] =
        b"On the client side, this is the send key; on the server side, it is the receive key.";
    const MAGIC3: &[u8; 84] =
        b"On the client side, this is the receive key; on the server side, it is the send key.";
    let magic = if is_send == is_server { MAGIC3 } else { MAGIC2 };
    let mut h = Sha1::new();
    h.update(master);
    h.update([0u8; 40]);
    h.update(magic);
    h.update([0xF2u8; 40]);
    let d = h.finalize();
    let mut o = [0u8; 16];
    o.copy_from_slice(&d[..16]);
    o
}

/// What the peer computes for one challenge.
pub struct PeerResponse {
    pub nt_response: [u8; NT_RESPONSE_LEN],
    /// What the server's `S=` must equal.
    pub auth_response: [u8; AUTH_RESPONSE_LEN],
    /// The inner method's key (MS-CHAP §3.1.5.1 on a peer: MasterSendKey
    /// || MasterReceiveKey), PEAP's ISK.
    pub isk: [u8; 32],
}

impl Drop for PeerResponse {
    fn drop(&mut self) {
        self.isk.fill(0);
    }
}

/// The peer's whole computation for one challenge.  `None` for an
/// unusable password.
pub fn peer_response(
    user: &[u8],
    password: &[u8],
    auth: &[u8; CHALLENGE_LEN],
    peer: &[u8; CHALLENGE_LEN],
) -> Option<PeerResponse> {
    let mut pw = nt_password_hash(password)?;
    let ch = challenge_hash(peer, auth, user);
    let nt = challenge_response(&ch, &pw);
    let ar = authenticator_response(&pw, &nt, peer, auth, user);
    let mut hh = hash_nt_password_hash(&pw);
    pw.fill(0);
    let mut mk = master_key(&hh, &nt);
    hh.fill(0);
    let mut isk = [0u8; 32];
    isk[..16].copy_from_slice(&asymmetric_start_key(&mk, true, false));
    isk[16..].copy_from_slice(&asymmetric_start_key(&mk, false, false));
    mk.fill(0);
    Some(PeerResponse {
        nt_response: nt,
        auth_response: ar,
        isk,
    })
}

/// The server's `S=<40 hex digits>` (case-insensitive hex) equals `want`,
/// compared in constant time.
pub fn verify_success_message(want: &[u8; AUTH_RESPONSE_LEN], msg: &[u8]) -> bool {
    if msg.len() < 2 + 2 * AUTH_RESPONSE_LEN || &msg[..2] != b"S=" {
        return false;
    }
    let hex = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let mut diff = 0u8;
    for i in 0..AUTH_RESPONSE_LEN {
        let (Some(h), Some(l)) = (hex(msg[2 + 2 * i]), hex(msg[3 + 2 * i])) else {
            return false;
        };
        diff |= ((h << 4) | l) ^ want[i];
    }
    diff == 0
}
