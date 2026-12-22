//! PQC-3 (2026-10-10): RFC 10024 hybrid key agreement `X25519MLKEM768` for
//! the in-kernel TLS 1.3 server (`tls.rs`) and client (`tls_client.rs`).
//!
//! Pure leaf: `alloc`, `ml-kem`, `x25519-dalek`, `zeroize` only, so both
//! host test crates mount it and every byte of randomness is supplied by
//! the caller (the kernel passes `rng::getrandom` output; tests pass fixed
//! coins).  The `ml-kem` crate's randomized API draws `d`, `z`, `m` from its
//! RNG and then calls the same deterministic routines used here, so the
//! security argument is unchanged (FIPS 203 Alg. 19/20 with DRBG coins).
//!
//! Wire layout (RFC 10024 §3.1, normative, ML-KEM part FIRST):
//!   client share = ek (1184) ‖ X25519 pk (32)      = 1216 bytes
//!   server share = ct (1088) ‖ X25519 pk (32)      = 1120 bytes
//!   shared secret = ML-KEM ss (32) ‖ X25519 ss (32) =   64 bytes (HKDF IKM)
//!
//! Controls: NIST IR 8547 (hybrid exempt from the 2035 disallowance),
//! CNSA 2.0, CRYPTO_MODULE_STATEMENT.md §8 phase 3, UCF CR-007, risk R-035.

#![allow(dead_code)]

use core::fmt;
use ml_kem::array::Array;
use ml_kem::kem::{Decapsulate, DecapsulationKey, EncapsulationKey};
use ml_kem::{EncapsulateDeterministic, EncodedSizeUser, KemCore, MlKem768, MlKem768Params, B32};
use zeroize::{Zeroize, Zeroizing};

/// RFC 10024 `NamedGroup` value for X25519MLKEM768.
pub const NAMED_GROUP_X25519MLKEM768: u16 = 0x11EC;
/// ML-KEM-768 encapsulation key (FIPS 203 Table 3).
pub const EK_LEN: usize = 1184;
/// ML-KEM-768 ciphertext.
pub const CT_LEN: usize = 1088;
pub const X25519_LEN: usize = 32;
pub const CLIENT_SHARE_LEN: usize = EK_LEN + X25519_LEN;
pub const SERVER_SHARE_LEN: usize = CT_LEN + X25519_LEN;
pub const SECRET_LEN: usize = 64;

/// TLS alert descriptions (RFC 8446 §6.2) the errors map to.
pub const ALERT_ILLEGAL_PARAMETER: u8 = 47;
pub const ALERT_INTERNAL_ERROR: u8 = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PqcError {
    /// A share is not exactly the length RFC 10024 fixes for the group.
    BadLength,
    /// FIPS 203 §7.2 encapsulation key check failed (coefficient ≥ q).
    InvalidEncapsulationKey,
    /// RFC 8446 §7.4.2 / RFC 10024 §3.1: X25519 produced the all-zero output.
    NonContributory,
    /// ML-KEM decapsulation reported an error.
    DecapsulationFailed,
}

impl PqcError {
    /// RFC 10024 §3.1: length/validation failures are `illegal_parameter`;
    /// any other decapsulation failure is `internal_error`.
    pub fn alert(&self) -> u8 {
        match self {
            PqcError::BadLength | PqcError::InvalidEncapsulationKey | PqcError::NonContributory => {
                ALERT_ILLEGAL_PARAMETER
            }
            PqcError::DecapsulationFailed => ALERT_INTERNAL_ERROR,
        }
    }
}

impl fmt::Display for PqcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PqcError::BadLength => "bad-share-length",
            PqcError::InvalidEncapsulationKey => "invalid-encapsulation-key",
            PqcError::NonContributory => "x25519-non-contributory",
            PqcError::DecapsulationFailed => "decapsulation-failed",
        })
    }
}

type Ek = EncapsulationKey<MlKem768Params>;
type Dk = DecapsulationKey<MlKem768Params>;

/// FIPS 203 §7.2 "encapsulation key check": `ByteEncode12(ByteDecode12(ek)) == ek`
/// on the t̂ part (the ρ seed is unconstrained).  `ml-kem` 0.2.3's
/// `from_bytes` cannot fail and reduces every coefficient mod q, so a
/// re-encode-and-compare is exactly the standard's test.
pub fn ek_check(ek: &[u8; EK_LEN]) -> bool {
    let parsed = Ek::from_bytes(&Array::from(*ek));
    let reencoded = parsed.as_bytes();
    reencoded.as_slice() == &ek[..]
}

/// X25519 public key for a 32-byte secret (`x25519-dalek` clamps).
pub fn x25519_public(secret: &[u8; 32]) -> [u8; 32] {
    let sk = x25519_dalek::StaticSecret::from(*secret);
    *x25519_dalek::PublicKey::from(&sk).as_bytes()
}

/// X25519 with the RFC 8446 §7.4.2 all-zero check (RFC 10024 §3.1 makes it
/// mandatory for the hybrid group).
fn x25519_contributory(secret: &[u8; 32], peer: &[u8; 32]) -> Result<[u8; 32], PqcError> {
    let sk = x25519_dalek::StaticSecret::from(*secret);
    let pk = x25519_dalek::PublicKey::from(*peer);
    let ss = sk.diffie_hellman(&pk);
    if !ss.was_contributory() {
        return Err(PqcError::NonContributory);
    }
    Ok(*ss.as_bytes())
}

/// Client `key_exchange` value: ek ‖ X25519 pk.
pub fn client_share(ek: &[u8; EK_LEN], x_pub: &[u8; 32]) -> [u8; CLIENT_SHARE_LEN] {
    let mut out = [0u8; CLIENT_SHARE_LEN];
    out[..EK_LEN].copy_from_slice(ek);
    out[EK_LEN..].copy_from_slice(x_pub);
    out
}

/// Encapsulate to an ML-KEM-768 public key with deterministic coins `m`.
/// Used by HPKE: the recipient public key is 1184 bytes, ciphertext 1088,
/// shared secret 32. The FIPS 203 §7.2 key check runs before encapsulation.
pub fn encapsulate_mlkem768(ek: &[u8; EK_LEN], m: &[u8; 32]) -> Option<([u8; CT_LEN], [u8; 32])> {
    if !ek_check(ek) {
        return None;
    }
    let parsed = Ek::from_bytes(&Array::from(*ek));
    let (ct, ss) = parsed.encapsulate_deterministic(&B32::from(*m)).ok()?;
    let mut ciphertext = [0u8; CT_LEN];
    ciphertext.copy_from_slice(ct.as_slice());
    let mut shared = [0u8; 32];
    shared.copy_from_slice(ss.as_slice());
    Some((ciphertext, shared))
}

/// Server side of one handshake.
pub struct ServerResponse {
    /// ct ‖ X25519 pk — the `ServerHello` `key_exchange` value.
    pub share: [u8; SERVER_SHARE_LEN],
    /// ML-KEM ss ‖ X25519 ss — the HKDF-Extract IKM.
    pub secret: Zeroizing<[u8; SECRET_LEN]>,
}

impl fmt::Debug for ServerResponse {
    /// Redacting: never prints the secret (tests call `unwrap_err` on the
    /// Result, which needs Debug on the Ok type).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerResponse")
            .field("share_len", &self.share.len())
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// Validate the client's share (length, FIPS 203 §7.2), encapsulate with
/// coins `m`, run X25519 with the server's ephemeral `x_secret`, and build
/// the `ServerHello` share plus the 64-byte secret.  Nothing is written to a
/// transcript here; the caller decides on failure before any `ServerHello`
/// byte exists.
pub fn server_respond(
    client_share: &[u8],
    m: &[u8; 32],
    x_secret: &[u8; 32],
) -> Result<ServerResponse, PqcError> {
    if client_share.len() != CLIENT_SHARE_LEN {
        return Err(PqcError::BadLength);
    }
    let mut ek = [0u8; EK_LEN];
    ek.copy_from_slice(&client_share[..EK_LEN]);
    let mut peer_x = [0u8; X25519_LEN];
    peer_x.copy_from_slice(&client_share[EK_LEN..]);
    if !ek_check(&ek) {
        return Err(PqcError::InvalidEncapsulationKey);
    }
    let parsed = Ek::from_bytes(&Array::from(ek));
    let (ct, ss_pq) = parsed
        .encapsulate_deterministic(&B32::from(*m))
        .map_err(|_| PqcError::DecapsulationFailed)?;
    let ss_x = x25519_contributory(x_secret, &peer_x)?;

    let mut share = [0u8; SERVER_SHARE_LEN];
    share[..CT_LEN].copy_from_slice(ct.as_slice());
    share[CT_LEN..].copy_from_slice(&x25519_public(x_secret));
    let mut secret = Zeroizing::new([0u8; SECRET_LEN]);
    secret[..32].copy_from_slice(ss_pq.as_slice());
    secret[32..].copy_from_slice(&ss_x);
    Ok(ServerResponse { share, secret })
}

/// Client side of one handshake: holds the ML-KEM decapsulation key between
/// `ClientHello` and `ServerHello`.  The X25519 secret stays in the caller
/// (`tls_client.rs` already owns it) and is passed to `finish`.
pub struct ClientKem {
    dk: Dk,
    ek: [u8; EK_LEN],
}

impl ClientKem {
    /// FIPS 203 Alg. 19 with caller-supplied coins `d`, `z` (32 bytes each,
    /// from the kernel DRBG; fixed in tests).
    pub fn generate(d: &[u8; 32], z: &[u8; 32]) -> Self {
        let (dk, ek) = MlKem768::generate_deterministic(&B32::from(*d), &B32::from(*z));
        let mut ek_bytes = [0u8; EK_LEN];
        ek_bytes.copy_from_slice(ek.as_bytes().as_slice());
        Self { dk, ek: ek_bytes }
    }

    pub fn ek_bytes(&self) -> &[u8; EK_LEN] {
        &self.ek
    }

    /// Validate the server share length (RFC 10024 §3.1 → `illegal_parameter`),
    /// decapsulate, X25519 with the all-zero check, return ML-KEM ss ‖ X25519 ss.
    pub fn finish(
        self,
        server_share: &[u8],
        x_secret: &[u8; 32],
    ) -> Result<Zeroizing<[u8; SECRET_LEN]>, PqcError> {
        if server_share.len() != SERVER_SHARE_LEN {
            return Err(PqcError::BadLength);
        }
        let ct: &ml_kem::Ciphertext<MlKem768> = server_share[..CT_LEN]
            .try_into()
            .map_err(|_| PqcError::BadLength)?;
        let ss_pq = self
            .dk
            .decapsulate(ct)
            .map_err(|_| PqcError::DecapsulationFailed)?;
        let mut peer_x = [0u8; X25519_LEN];
        peer_x.copy_from_slice(&server_share[CT_LEN..]);
        let ss_x = x25519_contributory(x_secret, &peer_x)?;
        let mut secret = Zeroizing::new([0u8; SECRET_LEN]);
        secret[..32].copy_from_slice(ss_pq.as_slice());
        secret[32..].copy_from_slice(&ss_x);
        Ok(secret)
    }
}

impl Drop for ClientKem {
    fn drop(&mut self) {
        // `dk` zeroizes itself (ml-kem `zeroize` feature); the encapsulation
        // key is public but clear it anyway so a reused stack slot carries
        // nothing identifying.
        self.ek.zeroize();
    }
}
