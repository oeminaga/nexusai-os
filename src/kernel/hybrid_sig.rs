//! Shared Ed25519 + ML-DSA-65 hybrid signature block for versioned offline
//! formats. Both signatures cover the caller's domain-separated message; a
//! valid result always requires both, never either half alone.

#![allow(dead_code)]

use crate::kernel::pqc_sig::{
    public_mldsa65, sign_mldsa65, verify_mldsa65, MLDSA65_PUBKEY_BYTES, MLDSA65_SEED_BYTES,
    MLDSA65_SIG_BYTES,
};

pub const ED25519_SIG_BYTES: usize = 64;
pub const HYBRID_SIG_BYTES: usize = ED25519_SIG_BYTES + MLDSA65_SIG_BYTES;

/// Sign `msg` with independent Ed25519 and ML-DSA-65 seeds.
pub fn sign_hybrid(
    ed_seed: &[u8; 32],
    pq_seed: &[u8; MLDSA65_SEED_BYTES],
    msg: &[u8],
) -> [u8; HYBRID_SIG_BYTES] {
    use ed25519_dalek::{Signer, SigningKey};
    let ed_sig = SigningKey::from_bytes(ed_seed).sign(msg).to_bytes();
    let pq_sig = sign_mldsa65(pq_seed, msg);
    let mut out = [0u8; HYBRID_SIG_BYTES];
    out[..ED25519_SIG_BYTES].copy_from_slice(&ed_sig);
    out[ED25519_SIG_BYTES..].copy_from_slice(&pq_sig);
    out
}

/// Verify both halves of a hybrid signature block.
pub fn verify_hybrid(
    ed_pk: &[u8; 32],
    pq_pk: &[u8; MLDSA65_PUBKEY_BYTES],
    msg: &[u8],
    sig: &[u8; HYBRID_SIG_BYTES],
) -> bool {
    use ed25519_dalek::{Signature, VerifyingKey};
    let Ok(vk) = VerifyingKey::from_bytes(ed_pk) else {
        return false;
    };
    let mut ed_sig = [0u8; ED25519_SIG_BYTES];
    ed_sig.copy_from_slice(&sig[..ED25519_SIG_BYTES]);
    if vk
        .verify_strict(msg, &Signature::from_bytes(&ed_sig))
        .is_err()
    {
        return false;
    }
    let mut pq_sig = [0u8; MLDSA65_SIG_BYTES];
    pq_sig.copy_from_slice(&sig[ED25519_SIG_BYTES..]);
    verify_mldsa65(pq_pk, msg, &pq_sig)
}

/// Public halves derived from the private seeds, for signers and test fixtures.
pub fn public_hybrid(
    ed_seed: &[u8; 32],
    pq_seed: &[u8; MLDSA65_SEED_BYTES],
) -> ([u8; 32], [u8; MLDSA65_PUBKEY_BYTES]) {
    (
        ed25519_dalek::SigningKey::from_bytes(ed_seed)
            .verifying_key()
            .to_bytes(),
        public_mldsa65(pq_seed),
    )
}
