//! ML-DSA-65 (FIPS 204) signing and verification, pure mode with an empty
//! context. Shared by hybrid offline artifacts and the standardized ML-DSA
//! TLS, SSH and JOSE authentication paths.
//!
//! Pure leaf (the `ml-dsa` crate only) so `tests/kernel_unit_tests.rs`
//! mounts it and checks cross-implementation vectors plus sign/verify
//! round-trips. Deterministic signing avoids an RNG dependency in early boot;
//! hedged signing can be added behind the same seam after a backend review.
//!
//! Controls: NIST IR 8547 (2035 disallowance of classical signatures),
//! CNSA 2.0, CRYPTO_MODULE_STATEMENT.md §8 phase 4, UCF CR-007, risk R-035.

#![allow(dead_code)]

use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, Keypair, MlDsa65, Signature, Signer, SigningKey,
    VerifyingKey,
};

/// FIPS 204 Table 2: ML-DSA-65 public key, private seed and signature sizes.
pub const MLDSA65_PUBKEY_BYTES: usize = 1952;
pub const MLDSA65_SEED_BYTES: usize = 32;
pub const MLDSA65_SIG_BYTES: usize = 3309;

/// Derive the public key for a 32-byte ML-DSA-65 private seed.
pub fn public_mldsa65(seed: &[u8; MLDSA65_SEED_BYTES]) -> [u8; MLDSA65_PUBKEY_BYTES] {
    let sk = SigningKey::<MlDsa65>::from_seed(seed.into());
    let encoded = sk.verifying_key().encode();
    let mut out = [0u8; MLDSA65_PUBKEY_BYTES];
    out.copy_from_slice(encoded.as_slice());
    out
}

/// Sign `msg` with a 32-byte ML-DSA-65 private seed (pure mode, empty context).
pub fn sign_mldsa65(seed: &[u8; MLDSA65_SEED_BYTES], msg: &[u8]) -> [u8; MLDSA65_SIG_BYTES] {
    let sk = SigningKey::<MlDsa65>::from_seed(seed.into());
    let signature = sk.sign(msg).encode();
    let mut out = [0u8; MLDSA65_SIG_BYTES];
    out.copy_from_slice(signature.as_slice());
    out
}

/// `true` iff `sig` is a valid ML-DSA-65 signature by `pk` over `msg`
/// (pure mode, empty context).  Any decode failure is `false`.
pub fn verify_mldsa65(
    pk: &[u8; MLDSA65_PUBKEY_BYTES],
    msg: &[u8],
    sig: &[u8; MLDSA65_SIG_BYTES],
) -> bool {
    let Ok(enc_pk) = <&EncodedVerifyingKey<MlDsa65>>::try_from(&pk[..]) else {
        return false;
    };
    let Ok(enc_sig) = <&EncodedSignature<MlDsa65>>::try_from(&sig[..]) else {
        return false;
    };
    let vk = VerifyingKey::<MlDsa65>::decode(enc_pk);
    let Some(signature) = Signature::<MlDsa65>::decode(enc_sig) else {
        return false;
    };
    vk.verify_with_context(msg, &[], &signature)
}
