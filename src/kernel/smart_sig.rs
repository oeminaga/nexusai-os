//! The signature on an access token from the hospital's SMART authorization
//! server (2026-12-23).  Pure leaf over a key pinned in the signed settings
//! file; `smart_rs::check_token` calls it before it reads any claim.
//!
//! RS256, RS384 and ES384 are classical.  They are accepted HERE ONLY, a
//! scoped exception to the post-quantum default (owner decision 2026-12-23,
//! `CRYPTO_MODULE_STATEMENT.md`): hospital servers sign with them, and the
//! mutual TLS connection a token arrives on stays post-quantum.  Do not
//! route anything else through this file.
//!
//! Not shared with `x509_chain`: that code takes keys and ECDSA signatures
//! in DER, and JOSE (RFC 7518 §3.4) uses bare numbers and `r || s`.

use super::pqc_sig;
use super::smart_rs::{Alg, Key, PubKey};
use sha2_11::Digest;

/// RSASSA-PKCS1-v1_5 (RFC 7518 §3.3).  A macro because the digest's OID
/// bound is a private name of the `rsa` crate without its `pkcs8` feature.
/// Sizes of the key were checked by `parse_conf`; the signature must be as
/// long as the modulus (RFC 8017 §8.2.2).
macro_rules! rsa_ok {
    ($digest:ty, $n:expr, $e:expr, $signed:expr, $sig:expr) => {{
        use rsa::signature::Verifier;
        match (rsa_key($n, $e), rsa::pkcs1v15::Signature::try_from($sig)) {
            (Some(key), Ok(sig)) if $sig.len() == $n.len() => {
                rsa::pkcs1v15::VerifyingKey::<$digest>::new(key)
                    .verify($signed, &sig)
                    .is_ok()
            }
            _ => false,
        }
    }};
}

/// `true` only when `sig` is `key`'s signature over `signed`, with the
/// algorithm the settings file pinned.  Any decode failure is `false`.
pub fn verify(key: &Key, signed: &[u8], sig: &[u8]) -> bool {
    match (&key.key, key.alg) {
        (PubKey::Rsa { n, e }, Alg::Rs256) => rsa_ok!(sha2_11::Sha256, n, e, signed, sig),
        (PubKey::Rsa { n, e }, Alg::Rs384) => rsa_ok!(sha2_11::Sha384, n, e, signed, sig),
        (PubKey::P384 { x, y }, Alg::Es384) => es384_ok(x, y, signed, sig),
        (PubKey::MlDsa65(pk), Alg::MlDsa65) => {
            let (Ok(pk), Ok(sig)) = (pk.as_slice().try_into(), sig.try_into()) else {
                return false;
            };
            pqc_sig::verify_mldsa65(pk, signed, sig)
        }
        _ => false,
    }
}

/// Can `key` be used at all?  Asked once, when a settings file is loaded:
/// `verify` would only ever answer `false` for a point off the curve or a
/// number that is no RSA modulus.
pub fn key_works(key: &Key) -> bool {
    match (&key.key, key.alg) {
        (PubKey::Rsa { n, e }, Alg::Rs256 | Alg::Rs384) => rsa_key(n, e).is_some(),
        (PubKey::P384 { x, y }, Alg::Es384) => p384_key(x, y).is_some(),
        // Every ML-DSA public key of the right length decodes.
        (PubKey::MlDsa65(pk), Alg::MlDsa65) => pk.len() == 1952,
        _ => false,
    }
}

fn rsa_key(n: &[u8], e: &[u8]) -> Option<rsa::PublicKey> {
    let uint = |b: &[u8]| rsa::BoxedUint::from_be_slice(b, u32::try_from(b.len() * 8).ok()?).ok();
    rsa::PublicKey::new(uint(n)?, uint(e)?).ok()
}

/// `from_sec1_bytes` refuses a point that is not on the curve.
fn p384_key(x: &[u8; 48], y: &[u8; 48]) -> Option<p384::ecdsa::VerifyingKey> {
    let mut point = [4u8; 97];
    point[1..49].copy_from_slice(x);
    point[49..].copy_from_slice(y);
    p384::ecdsa::VerifyingKey::from_sec1_bytes(&point).ok()
}

fn es384_ok(x: &[u8; 48], y: &[u8; 48], signed: &[u8], sig: &[u8]) -> bool {
    use p384::ecdsa::signature::hazmat::PrehashVerifier;
    let (Some(key), Ok(sig)) = (p384_key(x, y), p384::ecdsa::Signature::from_slice(sig)) else {
        return false;
    };
    key.verify_prehash(&sha2_11::Sha384::digest(signed), &sig)
        .is_ok()
}
