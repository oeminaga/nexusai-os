// src/kernel/crypto_backend.rs — Concrete asymmetric crypto backends
//
// Implements the Ed25519 and ECDSA-P256 verifier function pointers
// that ota.rs expects to be registered at startup.
//
// Design:
//   • ed25519_verify  – uses ed25519-dalek v2 (verify_strict; non-malleable).
//   • ecdsa_p256_verify – uses the p256 crate with prehash verification.
//     The 32-byte public key material stored in TrustedKey is treated as the
//     x-coordinate of a P-256 compressed SEC1 point (even Y, prefix 0x02).
//   • Both functions match the fn-pointer types in ota.rs:
//       fn(public_key: &[u8; 32], message: &[u8; 32], signature: &[u8; 64]) -> bool
//
// Hardware acceleration: SHA256-HMAC and Ed25519/ECDSA operations use NEON
// SIMD intrinsics on AArch64 (via ed25519-dalek and p256 cpufeatures detection).

/// Register the concrete Ed25519 and ECDSA-P256 verifiers with the OTA module.
///
/// Call once during kernel startup, after `security::set_secure_boot` and
/// before any OTA artifact verification is attempted. The underlying
/// register-functions are `unsafe` because they mutate the global verifier
/// pointer; this wrapper performs the registration as part of the documented
/// boot sequence (single-call invariant guarded by `BACKEND_REGISTERED`).
pub fn init_crypto_backends() {
    // SAFETY: called exactly once during boot, before any OTA verification can
    // run. Repeat calls return Err(AlreadyRegistered) from the OTA module and
    // are silently ignored here.
    unsafe {
        let _ = crate::kernel::ota::register_ed25519_verifier(ed25519_verify);
        let _ = crate::kernel::ota::register_ecdsa_p256_verifier(ecdsa_p256_verify);
        // PQC-4a (2026-10-11): the ML-DSA-65 verifier for hybrid NXOTAMF2
        // artifacts; without the `ota-pqc` feature nothing is registered and
        // MF2 fails closed with CryptoBackendUnavailable (MF1 unaffected).
        #[cfg(feature = "ota-pqc")]
        let _ = crate::kernel::ota::register_mldsa65_verifier(mldsa65_verify);
    }
}

// ── Ed25519 ───────────────────────────────────────────────────────────────────

/// Verify an Ed25519 signature.
///
/// * `public_key` – 32-byte Ed25519 verifying key (compressed Edwards25519 point).
/// * `message`    – 32-byte payload (e.g. SHA-256 OTA manifest hash).
/// * `signature`  – 64-byte Ed25519 signature (R ‖ S, RFC 8032 encoding).
///
/// Uses `verify_strict` (non-malleable form) to reject subtly invalid signatures
/// that older implementations accepted.
pub fn ed25519_verify(public_key: &[u8; 32], message: &[u8; 32], signature: &[u8; 64]) -> bool {
    use ed25519_dalek::{Signature, VerifyingKey};

    let Ok(vk) = VerifyingKey::from_bytes(public_key) else {
        return false;
    };
    let sig = Signature::from_bytes(signature);
    vk.verify_strict(message, &sig).is_ok()
}

// ── ECDSA P-256 ───────────────────────────────────────────────────────────────

/// Verify an ECDSA P-256 signature over a pre-hashed message.
///
/// * `public_key` – 32-byte x-coordinate of the P-256 public key point.
///   The Y-coordinate parity is not stored; both compressed forms (0x02 and
///   0x03 prefix) are tried so that keys with either even or odd Y are
///   accepted.  Only one of the two candidate public keys can produce a valid
///   ECDSA signature for a given message, so trying both is safe.
/// * `message`    – 32-byte SHA-256 digest (prehash; not hashed again here).
/// * `signature`  – 64-byte ECDSA signature in raw (r ‖ s) format, each
///   component zero-padded to 32 bytes big-endian.
pub fn ecdsa_p256_verify(public_key: &[u8; 32], message: &[u8; 32], signature: &[u8; 64]) -> bool {
    use p256::ecdsa::signature::hazmat::PrehashVerifier as _;
    use p256::ecdsa::{Signature, VerifyingKey};

    let Ok(sig) = Signature::try_from(signature.as_slice()) else {
        return false;
    };

    // Try both Y-parity prefixes (even = 0x02, odd = 0x03).  The stored key
    // material only carries the 32-byte x-coordinate; ~50 % of valid P-256
    // keys have odd Y so hardcoding 0x02 would silently reject half of all
    // legitimate keys.  A valid signature can only verify against the correct
    // public key, so accepting either parity is secure.
    for prefix in [0x02u8, 0x03u8] {
        let mut sec1 = [0u8; 33];
        sec1[0] = prefix;
        sec1[1..].copy_from_slice(public_key);
        if let Ok(vk) = VerifyingKey::from_sec1_bytes(&sec1) {
            if vk.verify_prehash(message, &sig).is_ok() {
                return true;
            }
        }
    }
    false
}

// ── Ed25519 signing (SSH host key) ────────────────────────────────────────────

/// Sign `message` with an Ed25519 signing key.
///
/// `private_key_seed` is the 32-byte seed (as stored in a `.pem` or similar).
/// Returns the 64-byte signature, or `None` if the seed is invalid.
///
/// This is used by the SSH daemon to sign the server's DH exchange hash.
// 2026-10-29 (IEC 62304 §5.5.2): `Option` retained deliberately: it is part
// of the documented signer contract shared with fallible backends, and
// callers already handle the `None` arm.
#[allow(clippy::unnecessary_wraps)]
pub fn ed25519_sign(private_key_seed: &[u8; 32], message: &[u8]) -> Option<[u8; 64]> {
    use ed25519_dalek::{Signer as _, SigningKey};

    let sk = SigningKey::from_bytes(private_key_seed);
    let sig = sk.sign(message);
    Some(sig.to_bytes())
}

/// PQC-4a (2026-10-11): ML-DSA-65 (FIPS 204) verifier for the post-quantum
/// half of hybrid OTA artifacts — a thin wrapper over the pure
/// `pqc_sig::verify_mldsa65` so `ota.rs` keeps its function-pointer contract.
#[cfg(feature = "ota-pqc")]
pub fn mldsa65_verify(
    public_key: &[u8; crate::kernel::security::MLDSA65_PUBKEY_BYTES],
    message: &[u8],
    signature: &[u8; crate::kernel::ota::MLDSA65_SIG_BYTES],
) -> bool {
    crate::kernel::pqc_sig::verify_mldsa65(public_key, message, signature)
}
