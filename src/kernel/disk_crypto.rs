//! Authenticated full-disk-encryption block layer (UCF DP-001).
//!
//! Frameworks: SOC2 CC6.1, ISO 27001 A.8.24, HIPAA §164.312(a)(2)(iv) +
//!             §164.312(e)(2)(ii), IEC 81001-5-1 §5.4.5,
//!             NIST SP 800-38D (GCM), FIPS 140-3 storage requirements.
//!
//! ## Design
//!
//! Every persistent sector flows through `encrypt_sector` on write and
//! `decrypt_sector` on read.  Encryption is AES-256-GCM with a FRESH random
//! 96-bit nonce per write, drawn from the kernel CSPRNG and stored at the
//! front of the ciphertext sector.  AAD includes the full 64-bit `sector_lba`
//! to bind ciphertexts to their address — moving a ciphertext to another
//! sector fails authentication.
//!
//! ### Why not a deterministic nonce
//!
//! An earlier design derived the nonce deterministically from
//! `(volume_id, lba_low32)`.  That is catastrophic for AES-GCM: rewriting a
//! sector in place (the common case) reuses the identical (key, nonce) with
//! different plaintext, leaking `P1 XOR P2` of the two contents and enabling
//! GCM tag forgery (the "forbidden attack").  It also truncated the LBA to 32
//! bits, so sectors `k` and `k + 2^32` collided on volumes ≥ 16 TiB.  A fresh
//! random nonce per write makes every (key, nonce) pair unique, so an
//! in-place overwrite — even with identical plaintext — is safe.
//!
//! Per NIST SP 800-38D, the master key MUST be rotated before ~2^32 sector
//! writes so the 96-bit random-nonce collision probability stays below 2^-32
//! (enforced by the provisioning / key-rotation lifecycle, out of scope here).
//!
//! ## Master key lifecycle
//!
//! The FDE master key (32 bytes) is generated at provisioning, wrapped via
//! `keystore::wrap(purpose=PURPOSE_FDE_MASTER, ...)`, and persisted in a
//! plaintext-safe header.  At boot the kernel calls `unseal_master_key()`
//! to unwrap it (the keystore backend may require a hardware root of
//! trust on production builds).  The unwrapped key lives behind
//! `MASTER_KEY` and is `Zeroize`d on `seal_for_shutdown()` or panic.
//!
//! ## Software stand-in disclaimer
//!
//! On the bare-metal target this module's correctness depends on the
//! keystore backend.  With the default `keystore::SoftwareBackend` the
//! KEK is software-derived from `key_hierarchy` — i.e. an attacker with
//! kernel code execution can extract the KEK and decrypt every sector.
//! Real cold-boot resistance requires a hardware-rooted KEK (TF-M / SE /
//! TPM 2.0); the operator swaps in `keystore::register_backend()` at
//! boot.
//!
//! ## Sector format
//!
//! ```text
//!   plaintext sector size:  SECTOR_BYTES = 4096
//!   ciphertext sector size: 12 (nonce) + 4096 (ciphertext) + 16 (GCM tag)
//!                           = CIPHERTEXT_BYTES = 4124
//! ```
//!
//! The random nonce is stored as the leading 12 bytes of each ciphertext
//! sector and read back at decrypt time.  `volume_id` must still never be
//! reused with a different master key (it is mixed into the AAD), but the
//! nonce no longer depends on the LBA, so neither in-place overwrites nor a
//! wrapping LBA can cause nonce reuse.

use core::sync::atomic::{AtomicBool, Ordering};

use zeroize::{Zeroize, Zeroizing};

use crate::kernel::crypto::{decrypt_aes256_gcm, encrypt_aes256_gcm, AesKey};

/// Plain sector width — matches typical SSD physical sector and the FAT/ext4
/// page size on the kernel's `fs.rs`.
pub const SECTOR_BYTES: usize = 4096;

/// Width of the GCM authentication tag stored alongside each sector.
pub const TAG_BYTES: usize = 16;

/// Width of the fresh per-write random GCM nonce stored at the front of each
/// ciphertext sector.  Storing it (12 bytes) is what lets every write use a
/// unique (key, nonce) pair — see the module docs for why the previous
/// deterministic nonce was unsafe.
pub const NONCE_BYTES: usize = 12;

/// Total ciphertext-sector width: `nonce (12) || ciphertext (4096) || tag (16)`.
pub const CIPHERTEXT_BYTES: usize = SECTOR_BYTES + NONCE_BYTES + TAG_BYTES;

/// Keystore purpose tag for the FDE master key.
pub const PURPOSE_FDE_MASTER: u32 = 0xFDE0_0001;

/// Errors produced by the disk-crypto layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskCryptoError {
    /// FDE master key has not been unsealed yet.
    NotInitialised,
    /// Caller-supplied buffer is the wrong size.
    BadBufferSize,
    /// AEAD authentication failed — sector tampered, moved, or wrong key.
    AuthFailed,
    /// Internal AES-GCM error.
    CryptoError,
    /// Wrapped-master-key blob did not unwrap.
    UnsealFailed,
    /// The entropy policy refused a new master key (`rng::require_healthy`).
    EntropyUnavailable,
}

// ---------------------------------------------------------------------------
// In-memory master-key holder
// ---------------------------------------------------------------------------

struct MasterKey {
    key: [u8; 32],
    volume_id: u64,
    initialised: AtomicBool,
}

impl MasterKey {
    const fn new() -> Self {
        Self {
            key: [0u8; 32],
            volume_id: 0,
            initialised: AtomicBool::new(false),
        }
    }
}

impl Zeroize for MasterKey {
    fn zeroize(&mut self) {
        self.key.zeroize();
        self.volume_id = 0;
        self.initialised.store(false, Ordering::Release);
    }
}

static LOCK: AtomicBool = AtomicBool::new(false);
static mut MASTER: MasterKey = MasterKey::new();

fn with_master<R>(f: impl FnOnce(&mut MasterKey) -> R) -> R {
    while LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    // SAFETY: spinlock held — exclusive access.
    let r = f(unsafe { &mut *core::ptr::addr_of_mut!(MASTER) });
    LOCK.store(false, Ordering::Release);
    r
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Unseal the FDE master key from a wrapped blob.  Called once at boot
/// after the keystore backend has been registered.  Idempotent — re-calls
/// with the same wrapped blob simply re-unwrap (useful for unit tests and
/// failure recovery).
pub fn unseal_master_key(wrapped_master: &[u8], volume_id: u64) -> Result<(), DiskCryptoError> {
    let plain = crate::kernel::keystore::unwrap(PURPOSE_FDE_MASTER, wrapped_master)
        .map_err(|_| DiskCryptoError::UnsealFailed)?;
    if plain.len() != 32 {
        return Err(DiskCryptoError::UnsealFailed);
    }
    with_master(|m| {
        m.key.copy_from_slice(&plain);
        m.volume_id = volume_id;
        m.initialised.store(true, Ordering::Release);
    });
    // Drop the heap copy of the plaintext key.
    let mut plain = plain;
    plain.zeroize();
    Ok(())
}

/// Generate a fresh FDE master key from the kernel CSPRNG, wrap it via
/// the keystore, and return the wrapped blob for persistence.  The
/// in-memory MASTER is also populated so the device can immediately
/// read/write encrypted sectors.
pub fn provision_master_key(volume_id: u64) -> Result<alloc::vec::Vec<u8>, DiskCryptoError> {
    let mut key = [0u8; 32];
    if crate::kernel::rng::try_getrandom(&mut key).is_err() {
        return Err(DiskCryptoError::EntropyUnavailable);
    }
    let wrapped = crate::kernel::keystore::wrap(PURPOSE_FDE_MASTER, &key)
        .map_err(|_| DiskCryptoError::UnsealFailed)?;
    with_master(|m| {
        m.key.copy_from_slice(&key);
        m.volume_id = volume_id;
        m.initialised.store(true, Ordering::Release);
    });
    key.zeroize();
    Ok(wrapped)
}

/// Encrypt a single 4 KiB plaintext sector at `lba` into `cipher_out`
/// (exactly `CIPHERTEXT_BYTES` long).
pub fn encrypt_sector(
    lba: u64,
    plaintext: &[u8; SECTOR_BYTES],
    cipher_out: &mut [u8; CIPHERTEXT_BYTES],
) -> Result<(), DiskCryptoError> {
    // The master key is copied out of the lock window so we can release
    // the spinlock before doing the AES-GCM call (which can allocate).
    // Wrap the copy in `Zeroizing` so its memory is scrubbed at every
    // exit path, including unwinds, panics and the early-return `?`
    // operator below — the prior `(m.key, m.volume_id)` plain tuple
    // lived on the stack until the function returned, leaving a 32-byte
    // window where a cold-boot attacker could lift the FDE master.
    let (key_bytes, volume_id): (Zeroizing<[u8; 32]>, u64) = with_master(|m| {
        if !m.initialised.load(Ordering::Acquire) {
            return None;
        }
        Some((Zeroizing::new(m.key), m.volume_id))
    })
    .ok_or(DiskCryptoError::NotInitialised)?;

    let aes_key = AesKey::new(&key_bytes[..]).map_err(|_| DiskCryptoError::CryptoError)?;

    // Fresh CSPRNG nonce per write (prepended to the blob by
    // `encrypt_aes256_gcm`), so re-encrypting a sector — even the same LBA
    // with different plaintext — never reuses a (key, nonce) pair.  The AAD
    // binds the full 64-bit LBA so a ciphertext moved to a different LBA fails
    // authentication.
    let aad = sector_aad(volume_id, lba);
    let blob = encrypt_aes256_gcm(&aes_key, &plaintext[..], &aad)
        .map_err(|_| DiskCryptoError::CryptoError)?;
    if blob.len() != CIPHERTEXT_BYTES {
        return Err(DiskCryptoError::CryptoError);
    }
    cipher_out.copy_from_slice(&blob);
    Ok(())
}

/// Decrypt a single ciphertext sector at `lba` into `plain_out`.
pub fn decrypt_sector(
    lba: u64,
    cipher: &[u8; CIPHERTEXT_BYTES],
    plain_out: &mut [u8; SECTOR_BYTES],
) -> Result<(), DiskCryptoError> {
    // See `encrypt_sector` for the rationale on `Zeroizing<[u8; 32]>`.
    let (key_bytes, volume_id): (Zeroizing<[u8; 32]>, u64) = with_master(|m| {
        if !m.initialised.load(Ordering::Acquire) {
            return None;
        }
        Some((Zeroizing::new(m.key), m.volume_id))
    })
    .ok_or(DiskCryptoError::NotInitialised)?;

    let aes_key = AesKey::new(&key_bytes[..]).map_err(|_| DiskCryptoError::CryptoError)?;
    let aad = sector_aad(volume_id, lba);

    // The 12-byte nonce is read back from the leading bytes of the blob by
    // `decrypt_aes256_gcm`; the AAD still binds (volume_id, full lba) so a
    // sector moved to a different LBA fails authentication.
    let plain =
        decrypt_aes256_gcm(&aes_key, &cipher[..], &aad).map_err(|_| DiskCryptoError::AuthFailed)?;
    if plain.len() != SECTOR_BYTES {
        return Err(DiskCryptoError::CryptoError);
    }
    plain_out.copy_from_slice(&plain);
    Ok(())
}

/// Zero the in-memory master key — call before deliberate shutdown so a
/// post-shutdown cold-boot attacker cannot lift the key from RAM.
pub fn seal_for_shutdown() {
    with_master(zeroize::Zeroize::zeroize);
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

#[inline]
fn sector_aad(volume_id: u64, lba: u64) -> [u8; 16] {
    let mut a = [0u8; 16];
    a[..8].copy_from_slice(&volume_id.to_le_bytes());
    a[8..16].copy_from_slice(&lba.to_le_bytes());
    a
}

#[cfg(test)]
pub fn reset_for_tests() {
    with_master(|m| m.zeroize());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() {
        reset_for_tests();
        crate::kernel::keystore::reset_for_tests();
        crate::kernel::keystore::register_default_software_backend();
    }

    #[test]
    fn provision_then_round_trip_sector() {
        setup();
        let _wrapped = provision_master_key(0xABCD_EF01).unwrap();
        let plain: [u8; SECTOR_BYTES] = {
            let mut p = [0u8; SECTOR_BYTES];
            for (i, b) in p.iter_mut().enumerate() {
                *b = (i & 0xFF) as u8;
            }
            p
        };
        let mut cipher = [0u8; CIPHERTEXT_BYTES];
        encrypt_sector(42, &plain, &mut cipher).unwrap();
        let mut out = [0u8; SECTOR_BYTES];
        decrypt_sector(42, &cipher, &mut out).unwrap();
        assert_eq!(out, plain);
    }

    #[test]
    fn unseal_after_provision_round_trips() {
        setup();
        let wrapped = provision_master_key(0xCAFE_BABE).unwrap();
        let plain = [0xA5u8; SECTOR_BYTES];
        let mut cipher = [0u8; CIPHERTEXT_BYTES];
        encrypt_sector(7, &plain, &mut cipher).unwrap();

        // Wipe in-memory state and re-unseal from the wrapped blob.
        seal_for_shutdown();
        unseal_master_key(&wrapped, 0xCAFE_BABE).unwrap();

        let mut out = [0u8; SECTOR_BYTES];
        decrypt_sector(7, &cipher, &mut out).unwrap();
        assert_eq!(out, plain);
    }

    #[test]
    fn ciphertext_moved_to_wrong_lba_fails_auth() {
        setup();
        provision_master_key(0xDEAD_BEEF).unwrap();
        let plain = [0u8; SECTOR_BYTES];
        let mut cipher = [0u8; CIPHERTEXT_BYTES];
        encrypt_sector(100, &plain, &mut cipher).unwrap();
        let mut out = [0u8; SECTOR_BYTES];
        // Same key+volume, different LBA — the AAD bound to LBA changes,
        // so the GCM tag fails to verify.
        assert_eq!(
            decrypt_sector(101, &cipher, &mut out),
            Err(DiskCryptoError::AuthFailed)
        );
    }

    #[test]
    fn encrypt_without_init_fails() {
        reset_for_tests();
        let plain = [0u8; SECTOR_BYTES];
        let mut cipher = [0u8; CIPHERTEXT_BYTES];
        assert_eq!(
            encrypt_sector(0, &plain, &mut cipher),
            Err(DiskCryptoError::NotInitialised)
        );
    }

    #[test]
    fn tampered_ciphertext_fails_auth() {
        setup();
        provision_master_key(0x1111_2222).unwrap();
        let plain = [0xC3u8; SECTOR_BYTES];
        let mut cipher = [0u8; CIPHERTEXT_BYTES];
        encrypt_sector(33, &plain, &mut cipher).unwrap();
        cipher[1024] ^= 0x01;
        let mut out = [0u8; SECTOR_BYTES];
        assert_eq!(
            decrypt_sector(33, &cipher, &mut out),
            Err(DiskCryptoError::AuthFailed)
        );
    }

    #[test]
    fn rewriting_a_sector_uses_a_fresh_nonce() {
        setup();
        provision_master_key(0x5555_6666).unwrap();
        // Two writes to the SAME LBA with DIFFERENT plaintext — the exact case
        // the old deterministic nonce broke (keystream reuse → P1^P2 leak).
        let plain_a = [0x11u8; SECTOR_BYTES];
        let plain_b = [0x22u8; SECTOR_BYTES];
        let mut c1 = [0u8; CIPHERTEXT_BYTES];
        let mut c2 = [0u8; CIPHERTEXT_BYTES];
        encrypt_sector(50, &plain_a, &mut c1).unwrap();
        encrypt_sector(50, &plain_b, &mut c2).unwrap();
        // The leading 12-byte nonce MUST differ between the two writes.
        assert_ne!(c1[..NONCE_BYTES], c2[..NONCE_BYTES]);
        // And the second write still decrypts back to its plaintext.
        let mut out = [0u8; SECTOR_BYTES];
        decrypt_sector(50, &c2, &mut out).unwrap();
        assert_eq!(out, plain_b);
    }

    #[test]
    fn same_plaintext_same_lba_twice_yields_distinct_ciphertext() {
        setup();
        provision_master_key(0x7777_8888).unwrap();
        // Even IDENTICAL plaintext at the same LBA must produce different
        // ciphertext — proof the nonce is fresh-random, not deterministic.
        let plain = [0x33u8; SECTOR_BYTES];
        let mut c1 = [0u8; CIPHERTEXT_BYTES];
        let mut c2 = [0u8; CIPHERTEXT_BYTES];
        encrypt_sector(9, &plain, &mut c1).unwrap();
        encrypt_sector(9, &plain, &mut c2).unwrap();
        assert_ne!(c1, c2);
    }
}
