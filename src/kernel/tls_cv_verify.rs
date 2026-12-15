//! TLS 1.3 `CertificateVerify` signature verification (RFC 8446 §4.4.3).
//!
//! Leaf module (no kernel imports) so the signature check can be host-tested
//! against real Ed25519 / ECDSA-P256 key material.  Both the TLS client
//! (verifying the server's `CertificateVerify`) and the TLS server (verifying a
//! mutual-auth client's `CertificateVerify`) need the same primitive: rebuild
//! the signed-content blob and verify it against the peer leaf certificate's
//! public key.
//!
//! The server side previously skipped this entirely — it authenticated a
//! client purely by pinning `sha256(cert_der)`, which is public data, so an
//! attacker holding a pinned client's certificate could impersonate it
//! without the private key.  Verifying the signature here restores
//! proof-of-possession.

#![allow(dead_code)]

use alloc::vec::Vec;

/// `ed25519` `SignatureScheme` (RFC 8446 §4.2.3).
pub const SIG_SCHEME_ED25519: [u8; 2] = [0x08, 0x07];
/// `ecdsa_secp256r1_sha256` `SignatureScheme`.
pub const SIG_SCHEME_ECDSA_P256_SHA256: [u8; 2] = [0x04, 0x03];
/// `mldsa65` `SignatureScheme` (draft-ietf-tls-mldsa, pure FIPS 204).
pub const SIG_SCHEME_MLDSA65: [u8; 2] = [0x09, 0x05];

/// Context label for a CLIENT `CertificateVerify` (mutual-auth).
pub const CONTEXT_CLIENT: &[u8] = b"TLS 1.3, client CertificateVerify";
/// Context label for a SERVER `CertificateVerify`.
pub const CONTEXT_SERVER: &[u8] = b"TLS 1.3, server CertificateVerify";

/// Upper bound on a DER-encoded ECDSA-P256 signature.
pub const MAX_ECDSA_DER_SIG_LEN: usize = 72;

/// Peer leaf-certificate public key, as extracted from the `SubjectPublicKeyInfo`.
#[derive(Clone, Copy, Debug)]
pub enum CvPubKey {
    Ed25519([u8; 32]),
    P256([u8; 65]),
    MlDsa65([u8; crate::kernel::pqc_sig::MLDSA65_PUBKEY_BYTES]),
}

/// Build the RFC 8446 §4.4.3 signed-content blob:
/// `0x20 × 64 || context || 0x00 || transcript_hash`.
pub fn build_signed_content(context: &[u8], transcript_hash: &[u8; 32]) -> Vec<u8> {
    let mut signed = Vec::with_capacity(64 + context.len() + 1 + 32);
    signed.extend_from_slice(&[0x20u8; 64]);
    signed.extend_from_slice(context);
    signed.push(0x00);
    signed.extend_from_slice(transcript_hash);
    signed
}

/// Verify a `CertificateVerify` `signature` over the handshake `transcript_hash`
/// using the peer's leaf public key, for the given `context` label.
///
/// Returns `true` only when the signature scheme matches the public-key type
/// AND the signature verifies.  A scheme/key-type mismatch (e.g. an Ed25519
/// cert presenting an ECDSA signature) is rejected — that signals downgrade /
/// cipher confusion.
pub fn verify_cert_verify(
    pubkey: &CvPubKey,
    scheme: [u8; 2],
    signature: &[u8],
    context: &[u8],
    transcript_hash: &[u8; 32],
) -> bool {
    let signed = build_signed_content(context, transcript_hash);
    match (pubkey, scheme) {
        (CvPubKey::Ed25519(pk), s) if s == SIG_SCHEME_ED25519 => {
            if signature.len() != 64 {
                return false;
            }
            let Ok(vk) = ed25519_dalek::VerifyingKey::from_bytes(pk) else {
                return false;
            };
            let mut fixed = [0u8; 64];
            fixed.copy_from_slice(signature);
            let sig = ed25519_dalek::Signature::from_bytes(&fixed);
            // verify_strict rejects malleable / non-canonical signatures.
            vk.verify_strict(&signed, &sig).is_ok()
        }
        (CvPubKey::P256(pk), s) if s == SIG_SCHEME_ECDSA_P256_SHA256 => {
            use p256::ecdsa::{signature::Verifier, Signature, VerifyingKey};
            if signature.is_empty() || signature.len() > MAX_ECDSA_DER_SIG_LEN {
                return false;
            }
            let Ok(vk) = VerifyingKey::from_sec1_bytes(pk) else {
                return false;
            };
            let Ok(sig) = Signature::from_der(signature) else {
                return false;
            };
            // p256's Verifier impl hashes `signed` with SHA-256 internally —
            // exactly ecdsa_secp256r1_sha256 (RFC 8446 §4.2.3).
            vk.verify(&signed, &sig).is_ok()
        }
        (CvPubKey::MlDsa65(pk), s) if s == SIG_SCHEME_MLDSA65 => {
            if signature.len() != crate::kernel::pqc_sig::MLDSA65_SIG_BYTES {
                return false;
            }
            let mut fixed = [0u8; crate::kernel::pqc_sig::MLDSA65_SIG_BYTES];
            fixed.copy_from_slice(signature);
            crate::kernel::pqc_sig::verify_mldsa65(pk, &signed, &fixed)
        }
        // Scheme/key-type mismatch or unsupported scheme → reject.
        _ => false,
    }
}
