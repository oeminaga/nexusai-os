// TLS 1.3 Transport Layer (RFC 8446)
//
// Implements a minimal TLS 1.3 server for medical-device gRPC transport.
//
// Compliance:
//   IEC 62443-4-2 CR 3.1  – Communication integrity
//   IEC 62443-4-2 CR 4.1  – Data confidentiality
//   FDA Pre-market Cybersecurity §V.B.4 – Authenticated & encrypted channels
//   HIPAA §164.312(e)(1) – Transmission security
//
// Cipher suite: TLS_CHACHA20_POLY1305_SHA256 (0x1303)
//   - ChaCha20-Poly1305 AEAD encryption (RFC 7539)
//   - X25519 ECDHE key exchange (RFC 7748)
//   - HKDF-SHA256 key derivation (RFC 5869)
//
// Security properties:
//   - Forward secrecy via ephemeral X25519 keys
//   - 0-RTT disabled (prevents replay)
//   - Certificate-based mutual authentication
//   - Constant-time AEAD tag verification

use alloc::vec::Vec;
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    ChaCha20Poly1305, Nonce,
};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::kernel::ssh_crypto::{hkdf_expand, hkdf_extract};
use zeroize::Zeroize;

type HmacSha256 = Hmac<Sha256>;

// ── TLS 1.3 Constants ──────────────────────────────────────────────────────

// Record types (RFC 8446 §5.1)
const TLS_CHANGE_CIPHER: u8 = 0x14;
const TLS_ALERT: u8 = 0x15;
const TLS_HANDSHAKE: u8 = 0x16;
const TLS_APPLICATION_DATA: u8 = 0x17;

// Handshake types (RFC 8446 §4)
const HS_CLIENT_HELLO: u8 = 0x01;
const HS_SERVER_HELLO: u8 = 0x02;
const HS_CERT_REQUEST: u8 = 0x0D;
const HS_CERTIFICATE: u8 = 0x0B;
const HS_CERT_VERIFY: u8 = 0x0F;
const HS_FINISHED: u8 = 0x14;

// Cipher suite: TLS_CHACHA20_POLY1305_SHA256
const CIPHER_SUITE: [u8; 2] = [0x13, 0x03];

// TLS 1.3 protocol version
const TLS_13_VERSION: [u8; 2] = [0x03, 0x03]; // record layer compat
const TLS_13_DRAFT: [u8; 2] = [0x03, 0x04]; // supported_versions ext

// X25519 named group (RFC 8446 §4.2.7)
const NAMED_GROUP_X25519: [u8; 2] = [0x00, 0x1D];

// Alert descriptions
/// Most decrypted application data held for the application before the
/// session is closed with a fatal alert (2026-12-12): four maximum records.
pub const RX_HARD_CAP: usize = 4 * 16_384;
const ALERT_CLOSE_NOTIFY: u8 = 0;
const ALERT_RECORD_OVERFLOW: u8 = 22;
/// Largest `ClientHello` collected across records (finding 9).
const MAX_CLIENT_HELLO: usize = 64 * 1024;
const ALERT_UNEXPECTED_MSG: u8 = 10;
const ALERT_BAD_RECORD_MAC: u8 = 20;
const ALERT_HANDSHAKE_FAILURE: u8 = 40;
const ALERT_DECODE_ERROR: u8 = 50;
const ALERT_PROTOCOL_VERSION: u8 = 70;
const ALERT_INTERNAL_ERROR: u8 = 80;
const ALERT_MISSING_EXTENSION: u8 = 109;
const ALERT_ILLEGAL_PARAMETER: u8 = 47;
const ALERT_NO_APPLICATION_PROTOCOL: u8 = 120;

// Maximum record size (RFC 8446 §5.1)
const MAX_RECORD_LEN: usize = 16384 + 256; // 2^14 + overhead

// Per-direction record-sequence hard cap (RFC 8446 §5.5: rekey before
// 2^24.5 records).  Since KEYS-12 (2026-09-29, [security-crypto-trust-12])
// the server sends KeyUpdate(update_requested) at KEY_UPDATE_THRESHOLD and
// honours client KeyUpdates, so this cap is only reached by a peer that
// refuses to re-key — then we still fail closed rather than reuse a nonce.
const TLS_SEQ_LIMIT: u64 = 1 << 24;
const KEY_UPDATE_THRESHOLD: u64 = 1 << 23;

/// File containing the SIGNED client cert pin manifest.
///
/// The on-disk format is the `b"ZTPN"` envelope defined in
/// [`crate::kernel::tls_pinfile`] — magic, monotonic counter, count,
/// 32-byte SHA-256 fingerprints, and a trailing Ed25519 + ML-DSA-65 hybrid
/// signature over the body. Files written by older builds that used raw
/// fingerprint concatenation or classical-only signatures are rejected and
/// the loader fails closed.
pub const CLIENT_CERT_PIN_PATH: &str = "/etc/zt_client_pins.bin";
/// File containing the SIGNED client cert revocation manifest (`b"ZTRV"`
/// envelope, otherwise identical to the pin file).
pub const CLIENT_CERT_REVOKE_PATH: &str = "/etc/zt_client_revoked.bin";
/// The error the pin loader returns when `/etc/zt_client_pins.bin` does not
/// exist (fail-closed: strict on, zero pins).  Named (2026-12-17, 5 Plus
/// first boot: the console said `pin table invalid` on a card nobody had
/// provisioned) so the boot path can tell "no manifest yet" — the normal
/// state of a freshly flashed device — from a manifest that exists and fails
/// to read, parse or verify.  The posture is the same either way; only the
/// wording differs.
pub const PIN_MANIFEST_MISSING: &str = "pin manifest missing";
/// Same as [`PIN_MANIFEST_MISSING`] for `/etc/zt_client_revoked.bin`.
pub const REVOKE_MANIFEST_MISSING: &str = "revoke manifest missing";
const MAX_PINNED_CLIENT_CERTS: usize = crate::kernel::tls_pinfile::MAX_ENTRIES;
const MAX_REVOKED_CLIENT_CERTS: usize = crate::kernel::tls_pinfile::MAX_ENTRIES;
/// A maximum-size manifest must not hit the read buffer before signature
/// verification: HEADER(20) + entries + the complete hybrid signature block.
const MAX_PIN_FILE_BYTES: usize =
    20 + 32 * crate::kernel::tls_pinfile::MAX_ENTRIES + crate::kernel::hybrid_sig::HYBRID_SIG_BYTES;

static PINNED_CLIENT_CERT_COUNT: AtomicUsize = AtomicUsize::new(0);
static STRICT_CLIENT_PINNING: AtomicBool = AtomicBool::new(false);
/// Spinlock serialising read/write access to `PINNED_CLIENT_CERT_HASHES` and
/// `REVOKED_CLIENT_CERT_HASHES`.
static TLS_CERT_LOCK: AtomicBool = AtomicBool::new(false);
static mut PINNED_CLIENT_CERT_HASHES: [[u8; 32]; MAX_PINNED_CLIENT_CERTS] =
    [[0u8; 32]; MAX_PINNED_CLIENT_CERTS];
static REVOKED_CLIENT_CERT_COUNT: AtomicUsize = AtomicUsize::new(0);
static mut REVOKED_CLIENT_CERT_HASHES: [[u8; 32]; MAX_REVOKED_CLIENT_CERTS] =
    [[0u8; 32]; MAX_REVOKED_CLIENT_CERTS];

/// Force strict pinning mode. In strict mode, certificates are accepted only
/// when their fingerprint appears in the pin table.
pub fn set_client_cert_pinning_strict(strict: bool) {
    STRICT_CLIENT_PINNING.store(strict, Ordering::Release);
}

/// Returns `(strict_mode, pin_count)`.
pub fn client_cert_pinning_status() -> (bool, usize) {
    (
        STRICT_CLIENT_PINNING.load(Ordering::Acquire),
        PINNED_CLIENT_CERT_COUNT.load(Ordering::Acquire),
    )
}

#[inline]
fn lock_cert_table() {
    while TLS_CERT_LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
}

#[inline]
fn unlock_cert_table() {
    TLS_CERT_LOCK.store(false, Ordering::Release);
}

/// Loads the SIGNED pin manifest from `/etc/zt_client_pins.bin` and
/// installs the contained fingerprints into the in-kernel pin table.
///
/// Fail-closed semantics:
///
/// * Missing file, malformed file, bad magic, count overflow, length
///   mismatch, rollback, or signature failure all clear the in-kernel
///   pin table and force `STRICT_CLIENT_PINNING = true`.  In strict
///   mode with zero pins, `client_cert_hash_allowed` rejects every
///   incoming client certificate — mTLS authentication is refused
///   until a valid signed manifest is available.
/// * The previous fail-OPEN behaviour (missing file ⇒ `Ok(0)`,
///   `STRICT = false`) was a pin-bypass vulnerability; an attacker
///   with FS write would simply delete the file and disable mTLS.
///
/// All non-`NotFound` errors are surfaced to the caller as a static
/// string for the boot path's audit logging.  `NotFound` is mapped
/// to `Err(PIN_MANIFEST_MISSING)` rather than `Ok(0)` to make the
/// fail-closed posture observable in the boot-time logs.
pub fn load_client_cert_pins_from_fs() -> Result<usize, &'static str> {
    use crate::kernel::tls_pinfile::{
        load_signed_pin_file, PinFileError, LAST_PIN_COUNTER, PIN_MAGIC,
    };

    // Fail-closed default: clear the table and engage strict mode BEFORE
    // we attempt any parsing.  If load_signed_pin_file returns Ok we
    // refill the table; otherwise the caller sees an empty + strict
    // table and rejects all client certs.
    fail_closed_pins();

    let mut buf = alloc::vec![0u8; MAX_PIN_FILE_BYTES]; // Heap, not the boot stack.
    let len = match crate::kernel::fs::read_file_path(CLIENT_CERT_PIN_PATH, &mut buf) {
        Ok(n) => n,
        Err(crate::kernel::fs::FsError::NotFound) => {
            audit_pin_failure("client_pin_manifest", 1);
            return Err(PIN_MANIFEST_MISSING);
        }
        Err(_) => {
            audit_pin_failure("client_pin_manifest", 2);
            return Err("pin manifest io error");
        }
    };

    let last = LAST_PIN_COUNTER.load(Ordering::Acquire);
    let (entries, new_counter) = match load_signed_pin_file(&buf[..len], PIN_MAGIC, last) {
        Ok(v) => v,
        Err(e) => {
            audit_pin_failure("client_pin_manifest", pin_err_code(e));
            return Err(pin_err_str(e));
        }
    };

    let count = entries.len();
    if count > MAX_PINNED_CLIENT_CERTS {
        // Defence in depth — load_signed_pin_file already enforces
        // MAX_ENTRIES, but our in-kernel table is independently sized.
        audit_pin_failure("client_pin_manifest", 3);
        return Err("too many pinned client cert hashes");
    }

    lock_cert_table();
    // Safety: the cert-table spinlock is held (lock_cert_table above); the pin/revocation hash tables are only touched under it.
    unsafe {
        let table = &mut PINNED_CLIENT_CERT_HASHES;
        for e in table.iter_mut() {
            *e = [0u8; 32];
        }
        for (i, fp) in entries.iter().enumerate() {
            table[i] = *fp;
        }
    }
    unlock_cert_table();

    PINNED_CLIENT_CERT_COUNT.store(count, Ordering::Release);
    // Always strict once a valid manifest has loaded; even if `count == 0`
    // (operator-issued empty allow-list), STRICT must stay true so the
    // policy that "no pinned certs ⇒ no mTLS clients accepted" holds.
    STRICT_CLIENT_PINNING.store(true, Ordering::Release);
    LAST_PIN_COUNTER.store(new_counter, Ordering::Release);

    audit_pin_success("client_pin_manifest", count as u32, new_counter);
    Ok(count)
}

#[inline]
fn fail_closed_pins() {
    lock_cert_table();
    // Safety: the cert-table spinlock is held (lock_cert_table above); the pin/revocation hash tables are only touched under it.
    unsafe {
        PINNED_CLIENT_CERT_HASHES.fill([0u8; 32]);
    }
    unlock_cert_table();
    PINNED_CLIENT_CERT_COUNT.store(0, Ordering::Release);
    STRICT_CLIENT_PINNING.store(true, Ordering::Release);
}

#[inline]
fn fail_closed_revoked() {
    lock_cert_table();
    // Safety: the cert-table spinlock is held (lock_cert_table above); the pin/revocation hash tables are only touched under it.
    unsafe {
        REVOKED_CLIENT_CERT_HASHES.fill([0u8; 32]);
    }
    unlock_cert_table();
    REVOKED_CLIENT_CERT_COUNT.store(0, Ordering::Release);
    // Pinning strict-mode is the gate that actually rejects all client
    // certs when the pin table is empty.  We engage it here too so that
    // a revoke-list integrity failure can't accidentally let an
    // un-revoked-but-not-pinned cert sneak through.
    STRICT_CLIENT_PINNING.store(true, Ordering::Release);
}

fn pin_err_code(e: crate::kernel::tls_pinfile::PinFileError) -> u32 {
    use crate::kernel::tls_pinfile::PinFileError as P;
    match e {
        P::Truncated => 10,
        P::BadMagic => 11,
        P::UnsupportedVersion => 12,
        P::TooManyEntries => 13,
        P::LengthMismatch => 14,
        P::Rollback => 15,
        P::InvalidSignature => 16,
        P::KeyUnprovisioned => 17,
    }
}

fn pin_err_str(e: crate::kernel::tls_pinfile::PinFileError) -> &'static str {
    use crate::kernel::tls_pinfile::PinFileError as P;
    match e {
        P::Truncated => "pin manifest truncated",
        P::BadMagic => "pin manifest bad magic",
        P::UnsupportedVersion => "pin manifest unsupported version",
        P::TooManyEntries => "pin manifest too many entries",
        P::LengthMismatch => "pin manifest length mismatch",
        P::Rollback => "pin manifest rollback",
        P::InvalidSignature => "pin manifest invalid signature",
        P::KeyUnprovisioned => "pin manifest key unprovisioned",
    }
}

// Audit is live under cfg(test) too (2026-09-29, CI gap plan Task 10): tests/real_modules.rs asserts these rows; the previous cfg(test) no-ops hid every pin-manifest audit regression (testing-ci-release-06).
fn audit_pin_failure(resource: &'static str, code: u32) {
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::ConfigChange,
        resource,
        crate::kernel::audit::AuditResult::Denied,
        code,
    );
}

fn audit_pin_success(resource: &'static str, count: u32, counter: u64) {
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::ConfigChange,
        resource,
        crate::kernel::audit::AuditResult::Success,
        // Encode (counter low 16 bits) | (count << 16) so the audit hash
        // field lets operators reason about which manifest generation a
        // given device is running, similar to `net_policy::manifest`.
        ((counter as u32) & 0xFFFF) | ((count & 0xFFFF) << 16),
    );
}

/// Export currently loaded client cert pins into `out`, returning count copied.
pub fn export_client_cert_pins(out: &mut [[u8; 32]]) -> usize {
    let count = PINNED_CLIENT_CERT_COUNT.load(Ordering::Acquire);
    let n = out.len().min(count);
    lock_cert_table();
    // Safety: the cert-table spinlock is held (lock_cert_table above); the pin/revocation hash tables are only touched under it.
    unsafe {
        out[..n].copy_from_slice(&PINNED_CLIENT_CERT_HASHES[..n]);
    }
    unlock_cert_table();
    n
}

/// Add a client cert fingerprint pin to the in-kernel runtime table.
///
/// **Ephemeral**: this operation does NOT persist to the filesystem.  Pin
/// updates that survive a reboot must come from a signed pin manifest
/// installed via `load_client_cert_pins_from_fs` (see the `b"ZTPN"`
/// envelope in [`crate::kernel::tls_pinfile`]).  This matches the
/// signed-manifest trust model used by `net_policy::manifest`: an
/// attacker with kernel code execution cannot mint persistent pins.
///
/// Returns `Ok(true)` when inserted, `Ok(false)` when already present.
pub fn add_client_cert_pin(hash: [u8; 32]) -> Result<bool, &'static str> {
    lock_cert_table();
    let count = PINNED_CLIENT_CERT_COUNT.load(Ordering::Acquire);
    if count >= MAX_PINNED_CLIENT_CERTS {
        unlock_cert_table();
        return Err("pin table full");
    }

    // Safety: the cert-table spinlock is held (lock_cert_table above); the pin/revocation hash tables are only touched under it.
    let result = unsafe {
        if PINNED_CLIENT_CERT_HASHES[..count].contains(&hash) {
            Ok(false)
        } else {
            PINNED_CLIENT_CERT_HASHES[count] = hash;
            Ok(true)
        }
    };
    unlock_cert_table();

    if let Ok(true) = result {
        PINNED_CLIENT_CERT_COUNT.store(count + 1, Ordering::Release);
        STRICT_CLIENT_PINNING.store(true, Ordering::Release);
    }
    result
}

/// Remove a client cert fingerprint pin.
/// Returns `true` when removed, `false` when not found.
pub fn remove_client_cert_pin(hash: &[u8; 32]) -> bool {
    lock_cert_table();
    let count = PINNED_CLIENT_CERT_COUNT.load(Ordering::Acquire);
    if count == 0 {
        unlock_cert_table();
        return false;
    }

    // Safety: the cert-table spinlock is held (lock_cert_table above); the pin/revocation hash tables are only touched under it.
    let removed = unsafe {
        let table = &mut PINNED_CLIENT_CERT_HASHES;
        if let Some(idx) = table[..count].iter().position(|h| h == hash) {
            for i in idx..(count - 1) {
                table[i] = table[i + 1];
            }
            table[count - 1] = [0u8; 32];
            true
        } else {
            false
        }
    };
    unlock_cert_table();

    if removed {
        let new_count = count - 1;
        PINNED_CLIENT_CERT_COUNT.store(new_count, Ordering::Release);
        if new_count == 0 {
            STRICT_CLIENT_PINNING.store(false, Ordering::Release);
        }
    }
    removed
}

/// Clear all loaded client certificate pins.
pub fn clear_client_cert_pins() {
    lock_cert_table();
    // Safety: the cert-table spinlock is held (lock_cert_table above); the pin/revocation hash tables are only touched under it.
    unsafe {
        PINNED_CLIENT_CERT_HASHES.fill([0u8; 32]);
    }
    unlock_cert_table();
    PINNED_CLIENT_CERT_COUNT.store(0, Ordering::Release);
    STRICT_CLIENT_PINNING.store(false, Ordering::Release);
}

/// Persist currently loaded pins to filesystem.
///
/// Disabled in production: the on-disk pin file is now a SIGNED manifest
/// (`b"ZTPN"` envelope) which the kernel cannot produce without the
/// operator's offline signing key.  Persisted pin updates must be
/// generated by the provisioning toolchain and installed via
/// `load_client_cert_pins_from_fs`.  This function is kept as a stable
/// symbol for callers that previously triggered persistence (CLI, mgmt
/// API) but always returns an error so the misuse is visible.
pub fn save_client_cert_pins_to_fs() -> Result<usize, &'static str> {
    Err("pin manifest persistence requires offline signing")
}

/// Returns number of revoked client cert fingerprints loaded.
pub fn client_cert_revocation_status() -> usize {
    REVOKED_CLIENT_CERT_COUNT.load(Ordering::Acquire)
}

/// Export currently loaded revoked fingerprints into `out`, returning count copied.
pub fn export_revoked_client_certs(out: &mut [[u8; 32]]) -> usize {
    let count = REVOKED_CLIENT_CERT_COUNT.load(Ordering::Acquire);
    let n = out.len().min(count);
    lock_cert_table();
    // Safety: the cert-table spinlock is held (lock_cert_table above); the pin/revocation hash tables are only touched under it.
    unsafe {
        out[..n].copy_from_slice(&REVOKED_CLIENT_CERT_HASHES[..n]);
    }
    unlock_cert_table();
    n
}

/// Loads the SIGNED revocation manifest from `/etc/zt_client_revoked.bin`
/// and installs the contained fingerprints into the in-kernel revocation
/// table.
///
/// Fail-closed semantics:
///
/// * Missing file, malformed file, bad magic, count overflow, length
///   mismatch, rollback, or signature failure all clear the in-kernel
///   revocation table AND engage `STRICT_CLIENT_PINNING = true` — so a
///   tampered revoke list cannot let a previously-revoked client back in
///   even if the pin list is also empty.
/// * Previous fail-OPEN behaviour ("missing file ⇒ Ok(0)") was a
///   revocation-bypass: an attacker could remove the file and any cert
///   that was both pinned and revoked would once again be accepted.
pub fn load_revoked_client_certs_from_fs() -> Result<usize, &'static str> {
    use crate::kernel::tls_pinfile::{load_signed_pin_file, LAST_REVOKE_COUNTER, REVOKE_MAGIC};

    fail_closed_revoked();

    let mut buf = alloc::vec![0u8; MAX_PIN_FILE_BYTES]; // Heap, not the boot stack.
    let len = match crate::kernel::fs::read_file_path(CLIENT_CERT_REVOKE_PATH, &mut buf) {
        Ok(n) => n,
        Err(crate::kernel::fs::FsError::NotFound) => {
            audit_pin_failure("client_revoke_manifest", 1);
            return Err(REVOKE_MANIFEST_MISSING);
        }
        Err(_) => {
            audit_pin_failure("client_revoke_manifest", 2);
            return Err("revoke manifest io error");
        }
    };

    let last = LAST_REVOKE_COUNTER.load(Ordering::Acquire);
    let (entries, new_counter) = match load_signed_pin_file(&buf[..len], REVOKE_MAGIC, last) {
        Ok(v) => v,
        Err(e) => {
            audit_pin_failure("client_revoke_manifest", pin_err_code(e));
            return Err(pin_err_str(e));
        }
    };

    let count = entries.len();
    if count > MAX_REVOKED_CLIENT_CERTS {
        audit_pin_failure("client_revoke_manifest", 3);
        return Err("too many revoked client cert hashes");
    }

    lock_cert_table();
    // Safety: the cert-table spinlock is held (lock_cert_table above); the pin/revocation hash tables are only touched under it.
    unsafe {
        let table = &mut REVOKED_CLIENT_CERT_HASHES;
        for e in table.iter_mut() {
            *e = [0u8; 32];
        }
        for (i, fp) in entries.iter().enumerate() {
            table[i] = *fp;
        }
    }
    unlock_cert_table();

    REVOKED_CLIENT_CERT_COUNT.store(count, Ordering::Release);
    LAST_REVOKE_COUNTER.store(new_counter, Ordering::Release);
    audit_pin_success("client_revoke_manifest", count as u32, new_counter);
    Ok(count)
}

/// Add a revoked client cert fingerprint to the in-kernel runtime table.
///
/// **Ephemeral**: this operation does NOT persist to the filesystem.
/// Persistent revocations must come from a signed revoke manifest
/// installed via `load_revoked_client_certs_from_fs` (`b"ZTRV"` envelope).
/// Returns `Ok(true)` when inserted, `Ok(false)` when already present.
pub fn add_revoked_client_cert(hash: [u8; 32]) -> Result<bool, &'static str> {
    lock_cert_table();
    let count = REVOKED_CLIENT_CERT_COUNT.load(Ordering::Acquire);
    if count >= MAX_REVOKED_CLIENT_CERTS {
        unlock_cert_table();
        return Err("revoked table full");
    }

    // Safety: the cert-table spinlock is held (lock_cert_table above); the pin/revocation hash tables are only touched under it.
    let result = unsafe {
        if REVOKED_CLIENT_CERT_HASHES[..count].contains(&hash) {
            Ok(false)
        } else {
            REVOKED_CLIENT_CERT_HASHES[count] = hash;
            Ok(true)
        }
    };
    unlock_cert_table();

    if let Ok(true) = result {
        REVOKED_CLIENT_CERT_COUNT.store(count + 1, Ordering::Release);
    }
    result
}

/// Remove a revoked client cert fingerprint.
/// Returns `true` when removed, `false` when not found.
pub fn remove_revoked_client_cert(hash: &[u8; 32]) -> bool {
    lock_cert_table();
    let count = REVOKED_CLIENT_CERT_COUNT.load(Ordering::Acquire);
    if count == 0 {
        unlock_cert_table();
        return false;
    }

    // Safety: the cert-table spinlock is held (lock_cert_table above); the pin/revocation hash tables are only touched under it.
    let removed = unsafe {
        let table = &mut REVOKED_CLIENT_CERT_HASHES;
        if let Some(idx) = table[..count].iter().position(|h| h == hash) {
            for i in idx..(count - 1) {
                table[i] = table[i + 1];
            }
            table[count - 1] = [0u8; 32];
            true
        } else {
            false
        }
    };
    unlock_cert_table();

    if removed {
        REVOKED_CLIENT_CERT_COUNT.store(count - 1, Ordering::Release);
    }
    removed
}

/// Clear all revoked client certificate fingerprints.
pub fn clear_revoked_client_certs() {
    lock_cert_table();
    // Safety: the cert-table spinlock is held (lock_cert_table above); the pin/revocation hash tables are only touched under it.
    unsafe {
        REVOKED_CLIENT_CERT_HASHES.fill([0u8; 32]);
    }
    unlock_cert_table();
    REVOKED_CLIENT_CERT_COUNT.store(0, Ordering::Release);
}

/// Persist currently loaded revoked hashes to filesystem.
///
/// Disabled in production: the on-disk revoke file is now a SIGNED
/// manifest (`b"ZTRV"` envelope) which the kernel cannot produce
/// without the operator's offline signing key.  Persistent revocation
/// updates must be generated by the provisioning toolchain and
/// installed via `load_revoked_client_certs_from_fs`.
pub fn save_revoked_client_certs_to_fs() -> Result<usize, &'static str> {
    Err("revoke manifest persistence requires offline signing")
}

/// Returns true when the provided peer identity is a revoked certificate
/// fingerprint. Identity must be exactly 32 bytes.
pub fn client_identity_is_revoked(identity: &[u8]) -> bool {
    if identity.len() != 32 {
        return false;
    }
    let mut fp = [0u8; 32];
    fp.copy_from_slice(identity);
    is_client_cert_revoked(&fp)
}

/// Live-session revocation sweep for every mTLS listener (2026-12-01,
/// zero-trust bundle policy): the legacy signed revoke table AND, when a
/// trust-bundle client policy is active, its verdict for the identity this
/// session presented (fp + serial + issuer captured at the handshake).  Any
/// bundle Deny closes the session: a bundle revocation, a local operator
/// revoke, a grant dropped from a newer bundle, or the grace window running
/// out.  Fail closed: a leaf `x509_cert_info` could not read while a policy
/// is active counts as revoked.
pub fn session_is_revoked(s: &TlsSession) -> bool {
    let id_len = s.client_identity_len;
    if id_len != 32 {
        return false;
    }
    if client_identity_is_revoked(&s.client_identity[..id_len]) {
        return true;
    }
    #[cfg(feature = "cert-bundle")]
    {
        if s.client_cert_seen && bundle_verdict(s) == Some(false) {
            return true;
        }
    }
    false
}

/// Bundle verdict for the presented leaf: `None` = no active policy (legacy
/// tables decide), `Some(allowed)` otherwise.
#[cfg(feature = "cert-bundle")]
fn bundle_verdict(s: &TlsSession) -> Option<bool> {
    use crate::kernel::zt_bundle;
    use crate::kernel::zt_policy::{Decision, Presented};
    if !zt_bundle::active() {
        return None;
    }
    if !s.client_info_ok {
        return Some(false);
    }
    let mut fp = [0u8; 32];
    fp.copy_from_slice(&s.client_identity[..32]);
    let presented = Presented {
        fp: &fp,
        serial: &s.client_serial[..s.client_serial_len],
        issuer_hash: &s.client_issuer_hash,
        validity: s.client_validity,
    };
    zt_bundle::check(&presented).map(|d| matches!(d, Decision::Allow { .. }))
}

// ── TLS State Machine ──────────────────────────────────────────────────────

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TlsState {
    WaitClientHello,
    WaitFinished,
    Established,
    Closing,
    Error,
}

// ── Traffic Keys ────────────────────────────────────────────────────────────

/// Room for `more` bytes in a buffer whose size the peer decides, or false.
/// An infallible growth here let any sender reset the device while memory was
/// short (QEMU, 2026-12-26: "memory allocation of 65536 bytes failed"); now
/// that one session ends with `internal_error`.
fn try_room(buf: &mut Vec<u8>, more: usize) -> bool {
    buf.try_reserve(more).is_ok() || buf.try_reserve_exact(more).is_ok()
}

struct TrafficKeys {
    write_key: [u8; 32],
    write_iv: [u8; 12],
    read_key: [u8; 32],
    read_iv: [u8; 12],
    write_seq: u64,
    read_seq: u64,
    // Handshake traffic SECRETS (c/s hs traffic), retained until the
    // application keys are derived: the Finished verify_data key is
    // HKDF-Expand-Label(<c|s>_hs_traffic, "finished", "", 32) — NOT the AEAD
    // key.  Deriving it from write_key/read_key (the bug fixed 2026-09-12 via
    // the medical mTLS e2e harness) produces a Finished that verifies only
    // against a peer making the identical mistake; OpenSSL answers with
    // decrypt_error (tls_process_finished: digest check failed).
    hs_write_secret: [u8; 32],
    hs_read_secret: [u8; 32],
    // Current application traffic secrets (RFC 8446 §7.2) — kept so
    // KeyUpdate can derive application_traffic_secret_N+1.  KEYS-12.
    ap_read_secret: [u8; 32],
    ap_write_secret: [u8; 32],
}

impl TrafficKeys {
    const fn new() -> Self {
        Self {
            write_key: [0; 32],
            write_iv: [0; 12],
            read_key: [0; 32],
            read_iv: [0; 12],
            write_seq: 0,
            read_seq: 0,
            hs_write_secret: [0; 32],
            hs_read_secret: [0; 32],
            ap_read_secret: [0; 32],
            ap_write_secret: [0; 32],
        }
    }

    fn nonce_for_seq(iv: &[u8; 12], seq: u64) -> [u8; 12] {
        let mut nonce = *iv;
        let seq_bytes = seq.to_be_bytes();
        // XOR sequence number into rightmost 8 bytes of IV (RFC 8446 §5.3)
        for i in 0..8 {
            nonce[4 + i] ^= seq_bytes[i];
        }
        nonce
    }
}

// ── Per-Connection TLS Session ──────────────────────────────────────────────

pub struct TlsSession {
    pub state: TlsState,
    keys: TrafficKeys,
    handshake_hash: [u8; 32], // Running SHA-256 of handshake messages
    hasher_state: TranscriptHasher,
    /// HKDF handshake secret (RFC 8446 §7.1). Cached during
    /// `derive_handshake_keys` so the application-traffic derivation can
    /// correctly chain "derived" off the handshake secret instead of the
    /// traffic key. Zeroized after use.
    hs_secret: [u8; 32],
    /// Transcript-Hash(CH ... server Finished), snapshotted in `send_finished`.
    /// RFC 8446 §7.1 derives the c/s application traffic secrets from exactly
    /// this prefix — the client's second flight (Certificate / `CertificateVerify`
    /// / Finished) is NOT part of it.  The running `hasher_state` already
    /// carries those client messages by the time `derive_application_keys`
    /// runs, so it cannot be used there (found via the medical mTLS e2e,
    /// 2026-09-12: every mTLS session derived mismatching application keys →
    /// instant `bad_record_mac` on the first app-data record).
    ap_transcript: [u8; 32],
    /// Decrypted application data, `rx_len` bytes valid; grows up to
    /// `RX_HARD_CAP` (never truncates, 2026-12-12).
    pub rx_buf: alloc::vec::Vec<u8>,
    pub rx_len: usize,
    pub tx_buf: [u8; 16384], // ML-DSA cert + CertificateVerify must fit one flight
    pub tx_len: usize,
    /// Record-layer reassembly buffer for ciphertext arriving from TCP.
    /// Fed via `feed_data()`; drained record-by-record by `process_record`.
    rec_pending: Vec<u8>,
    // Mutual authentication
    pub client_cert_verified: bool,
    pub client_identity: [u8; 64],
    pub client_identity_len: usize,
    /// 2026-12-01 (zero-trust bundle policy): the presented leaf's serial
    /// (canonical, leading zero octets stripped; RFC 5280 caps it at 20) and
    /// sha256 of its issuer Name DER, kept so live-session sweeps can
    /// re-evaluate serial revocation against a NEWER bundle.
    pub client_serial: [u8; 20],
    pub client_serial_len: usize,
    pub client_issuer_hash: [u8; 32],
    /// The leaf parsed (`x509_cert_info`) and its serial fit; when false and a
    /// bundle policy is active the identity is denied (fail closed).
    client_info_ok: bool,
    /// Leaf notBefore/notAfter for the bundle policy's `cert-expired` check.
    client_validity: Option<(u64, u64)>,
    client_cert_seen: bool,
    /// Client flight order after our `CertificateRequest` (internal pre-audit
    /// 2026-12-12, finding 3): 0 = Certificate next, 1 = `CertificateVerify`
    /// next (the Certificate carried a certificate), 2 = Finished next.
    flight_step: u8,
    /// `ClientHello` bytes collected across records (finding 9).
    hello_buf: Vec<u8>,
    client_cert_allowed: bool,
    /// Leaf public key of the presented client certificate, used to verify
    /// the client's `CertificateVerify` signature.  `None` when no usable cert
    /// was presented (empty cert, or an SPKI algorithm we don't support).
    client_cv_pubkey: Option<crate::kernel::tls_cv_verify::CvPubKey>,
    /// Set once the client's `CertificateVerify` signature has been verified
    /// against `client_cv_pubkey` — i.e. the peer proved possession of the
    /// certificate's private key (not just knowledge of its public bytes).
    client_cv_verified: bool,
    /// ALPN protocols this listener speaks, in preference order (KEYS-12).
    alpn_protocols: &'static [&'static [u8]],
    negotiated_alpn: Option<&'static [u8]>,
    /// `NamedGroup` selected in `ServerHello` (PQC-3, 2026-10-10): 0x11EC
    /// X25519MLKEM768 or 0x001D X25519; 0 before `ServerHello`.
    negotiated_group: u16,
    /// SNI `host_name` from the `ClientHello` (RFC 6066), for audit/logging.
    server_name: [u8; 255],
    server_name_len: usize,
    // Audit
    pub handshake_complete_tick: u64,
    pub bytes_received: u64,
    pub bytes_sent: u64,
    pub alert_count: u32,
}

// Streaming SHA-256 transcript hash. Cloning the inner state lets us snapshot
// the digest (Finished verification) without consuming it, so subsequent
// handshake messages can keep updating the running hash.
//
// The inner `Sha256` is wrapped in `Option` so `TlsSession::empty()` can stay
// `const fn` (Sha256::new() is not const). The hasher is materialised lazily
// on first update / finalize / reset.
struct TranscriptHasher {
    current: Option<Sha256>,
}

impl TranscriptHasher {
    const fn new() -> Self {
        Self { current: None }
    }

    fn update(&mut self, msg: &[u8]) {
        if self.current.is_none() {
            self.current = Some(Sha256::new());
        }
        if let Some(h) = self.current.as_mut() {
            h.update(msg);
        }
    }

    fn finalize_current(&self) -> [u8; 32] {
        let mut out = [0u8; 32];
        let snapshot = match self.current.as_ref() {
            Some(h) => h.clone(),
            None => Sha256::new(),
        };
        out.copy_from_slice(snapshot.finalize().as_slice());
        out
    }

    fn reset(&mut self) {
        self.current = Some(Sha256::new());
    }
}

impl TlsSession {
    pub const fn empty() -> Self {
        Self::empty_with_alpn(crate::kernel::tls_hello_ext::ALPN_NONE)
    }

    pub const fn empty_with_alpn(alpn_protocols: &'static [&'static [u8]]) -> Self {
        Self {
            alpn_protocols,
            negotiated_alpn: None,
            negotiated_group: 0,
            server_name: [0; 255],
            server_name_len: 0,
            state: TlsState::WaitClientHello,
            keys: TrafficKeys::new(),
            handshake_hash: [0; 32],
            hasher_state: TranscriptHasher::new(),
            hs_secret: [0; 32],
            ap_transcript: [0; 32],
            rx_buf: alloc::vec::Vec::new(),
            rx_len: 0,
            tx_buf: [0; 16384],
            tx_len: 0,
            rec_pending: Vec::new(),
            client_cert_verified: false,
            client_identity: [0; 64],
            client_identity_len: 0,
            client_serial: [0; 20],
            client_serial_len: 0,
            client_issuer_hash: [0; 32],
            client_info_ok: false,
            client_validity: None,
            client_cert_seen: false,
            flight_step: 0,
            hello_buf: Vec::new(),
            client_cert_allowed: false,
            client_cv_pubkey: None,
            client_cv_verified: false,
            handshake_complete_tick: 0,
            bytes_received: 0,
            bytes_sent: 0,
            alert_count: 0,
        }
    }

    pub fn reset(&mut self) {
        self.state = TlsState::WaitClientHello;
        self.keys = TrafficKeys::new();
        self.handshake_hash = [0; 32];
        self.hasher_state = TranscriptHasher::new();
        self.hs_secret = [0; 32];
        self.ap_transcript = [0; 32];
        self.rx_len = 0;
        self.tx_len = 0;
        self.rec_pending.clear();
        self.client_cert_verified = false;
        self.client_identity = [0; 64];
        self.client_identity_len = 0;
        self.clear_client_info();
        self.client_cert_seen = false;
        self.flight_step = 0;
        self.hello_buf.clear();
        self.client_cert_allowed = false;
        self.client_cv_pubkey = None;
        self.client_cv_verified = false;
        self.handshake_complete_tick = 0;
        self.bytes_received = 0;
        self.bytes_sent = 0;
        self.alert_count = 0;
        self.negotiated_alpn = None;
        self.negotiated_group = 0;
        self.server_name = [0; 255];
        self.server_name_len = 0;
    }

    // ── Record Layer ────────────────────────────────────────────────────────

    /// Process an incoming TLS record. Returns number of bytes consumed from input.
    pub fn process_record(&mut self, data: &[u8]) -> usize {
        if data.len() < 5 {
            return 0;
        }

        let content_type = data[0];
        let _ = [data[1], data[2]];
        let record_len = u16::from_be_bytes([data[3], data[4]]) as usize;

        if data.len() < 5 + record_len {
            return 0;
        } // incomplete record
        if record_len > MAX_RECORD_LEN {
            self.send_alert(2, ALERT_DECODE_ERROR);
            return 5 + record_len;
        }

        let fragment = &data[5..5 + record_len];

        match self.state {
            TlsState::WaitClientHello => {
                if content_type == TLS_HANDSHAKE {
                    self.collect_client_hello(fragment);
                } else if content_type == TLS_APPLICATION_DATA {
                    // No keys yet — application data here is unconditionally a
                    // protocol violation.
                    self.send_alert(2, ALERT_UNEXPECTED_MSG);
                } else if content_type == TLS_ALERT {
                    self.handle_alert(fragment);
                }
                // CCS is tolerated for middlebox compat even before keys are set.
            }
            TlsState::WaitFinished => {
                if content_type == TLS_APPLICATION_DATA {
                    // Encrypted handshake record — decrypt and check for Finished
                    self.handle_encrypted_handshake(fragment);
                } else if content_type == TLS_CHANGE_CIPHER {
                    // TLS 1.3 compatibility: ignore CCS (RFC 8446 §5)
                } else if content_type == TLS_HANDSHAKE {
                    // Plaintext handshake records are not allowed once we've
                    // sent ServerHello — everything must be encrypted.
                    self.send_alert(2, ALERT_UNEXPECTED_MSG);
                } else if content_type == TLS_ALERT {
                    self.handle_alert(fragment);
                }
            }
            TlsState::Established => {
                if content_type == TLS_APPLICATION_DATA {
                    self.decrypt_application_data(fragment);
                } else if content_type == TLS_ALERT {
                    self.handle_alert(fragment);
                } else if content_type == TLS_HANDSHAKE || content_type == TLS_CHANGE_CIPHER {
                    // Bare handshake records post-handshake are illegal in TLS
                    // 1.3 (any post-handshake messages must be encrypted), and
                    // so is a ChangeCipherSpec after the handshake (RFC 8446
                    // 5; finding 10).
                    self.send_alert(2, ALERT_UNEXPECTED_MSG);
                }
            }
            _ => {}
        }

        5 + record_len
    }

    /// Feed raw TCP bytes into the record layer, reassembling TLS records
    /// that span multiple TCP segments (RFC 8446 §5.1: the record layer
    /// carries no segment alignment).
    ///
    /// 2026-09-13 host-e2e finding (`tools/medical_test_env)`: the per-listener
    /// RX pumps (`https/mllpd/dicom_scp/ieee11073d`) popped TCP bytes through a
    /// 512-byte scratch buffer and parsed records within each pop window
    /// only — a record split across pops (or larger than the window) was
    /// never completed, and the leftover bytes were silently dropped on the
    /// next pop.  A stock OpenSSL `ClientHello` arrives as ONE ~1.4 KB record,
    /// so no TLS listener could ever finish a real mTLS handshake.  This is
    /// the single reassembly point; listener pumps now feed bytes in and let
    /// the record layer drain whatever is complete.
    pub fn feed_data(&mut self, data: &[u8]) {
        // Bounded: a valid ciphertext record is at most MAX_RECORD_LEN plus
        // the 5-byte header; refuse to buffer much beyond that so a peer
        // that never completes a record cannot grow the heap allocation
        // without bound (DoS guard, same spirit as MAX_RECORD_LEN itself).
        //
        // The input is taken in slices that fit the bound, draining complete
        // records after each (2026-12-12): checking the whole `data` against
        // the bound refused a single feed holding several complete records
        // plus a partial one, although nothing would have stayed buffered.
        const MAX_PENDING: usize = MAX_RECORD_LEN + 5 + 512;
        let mut rest = data;
        while !rest.is_empty() {
            let room = MAX_PENDING.saturating_sub(self.rec_pending.len());
            if room == 0 {
                // A pending record that can never complete within the bound.
                self.send_alert(2, ALERT_DECODE_ERROR);
                self.rec_pending.clear();
                return;
            }
            let take = room.min(rest.len());
            if !try_room(&mut self.rec_pending, take) {
                self.rec_pending = Vec::new();
                self.send_alert(2, ALERT_INTERNAL_ERROR);
                return;
            }
            self.rec_pending.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            self.drain_records();
            if matches!(self.state, TlsState::Error) {
                return;
            }
        }
    }

    /// Process every complete record in `rec_pending`; a partial trailing
    /// record stays for the next feed.
    fn drain_records(&mut self) {
        // Take the buffer out of self so process_record can keep &mut self
        // (alerts, key derivation, app-data staging) while we iterate over
        // the pending bytes; nothing in the process_record call tree touches
        // rec_pending.
        let mut pending = core::mem::take(&mut self.rec_pending);
        let mut consumed = 0;
        while consumed < pending.len() {
            let eaten = self.process_record(&pending[consumed..]);
            if eaten == 0 {
                break;
            }
            consumed += eaten;
        }
        drop(pending.drain(..consumed));
        self.rec_pending = pending;
    }

    // ── Client Hello Processing ─────────────────────────────────────────────

    /// Collect the `ClientHello` until its declared length is in hand, across
    /// records if need be (internal pre-audit 2026-12-12, finding 9: the
    /// declared length was ignored, so trailing bytes were hashed and parsed
    /// as part of the hello and a hello split across records was refused).
    fn collect_client_hello(&mut self, fragment: &[u8]) {
        if self.hello_buf.len() + fragment.len() > MAX_CLIENT_HELLO {
            self.send_alert(2, ALERT_DECODE_ERROR);
            self.hello_buf.clear();
            return;
        }
        self.hello_buf.extend_from_slice(fragment);
        if self.hello_buf.len() < 4 {
            return;
        }
        let declared = ((self.hello_buf[1] as usize) << 16)
            | ((self.hello_buf[2] as usize) << 8)
            | (self.hello_buf[3] as usize);
        let total = 4 + declared;
        if total > MAX_CLIENT_HELLO {
            self.send_alert(2, ALERT_DECODE_ERROR);
            self.hello_buf.clear();
            return;
        }
        if self.hello_buf.len() < total {
            return; // the rest comes in the next record
        }
        let hello = core::mem::take(&mut self.hello_buf);
        if hello.len() > total {
            // Anything after the ClientHello before our flight: refused.
            self.send_alert(2, ALERT_UNEXPECTED_MSG);
            return;
        }
        self.handle_client_hello(&hello);
    }

    /// Whether a Certificate body (RFC 8446 4.4.2) lists any certificate;
    /// a malformed body counts as "none" (its handler alerts).
    fn certificate_has_entries(body: &[u8]) -> bool {
        let Some(&ctx) = body.first() else {
            return false;
        };
        let at = 1 + ctx as usize;
        body.get(at..at + 3)
            .is_some_and(|l| (l[0] as usize) << 16 | (l[1] as usize) << 8 | l[2] as usize > 0)
    }

    /// Inner plaintext of a protected record (RFC 8446 5.4): strip the zero
    /// padding, then the last byte is the content type.  `Err(alert)` for
    /// an all-zero plaintext or one over 2^14 bytes of content (finding 8).
    fn split_inner(plaintext: &[u8]) -> Result<(u8, &[u8]), u8> {
        let Some(last) = plaintext.iter().rposition(|&b| b != 0) else {
            return Err(ALERT_UNEXPECTED_MSG);
        };
        let content = &plaintext[..last];
        if content.len() > 16_384 {
            return Err(ALERT_RECORD_OVERFLOW);
        }
        Ok((plaintext[last], content))
    }

    fn handle_client_hello(&mut self, fragment: &[u8]) {
        // Preflight the complete PQ flight before selecting a group. ML-DSA-65
        // CertificateVerify adds over 3 KiB beyond the KEM and record overhead;
        // a default build refuses an overlarge identity rather than silently
        // retrying with classical X25519 (PQC default-deny, 2026-12-03).
        const HYBRID_FLIGHT_BASE: usize = 5_000;

        if fragment.is_empty() || fragment[0] != HS_CLIENT_HELLO {
            self.send_alert(2, ALERT_UNEXPECTED_MSG);
            return;
        }

        // Record handshake message in transcript
        self.hasher_state.update(fragment);

        // Parse minimal ClientHello fields to extract client's X25519 public key
        // We need: random(32), session_id, cipher_suites, key_share extension
        if fragment.len() < 39 {
            self.send_alert(2, ALERT_DECODE_ERROR);
            return;
        } // min: type(1)+len(3)+version(2)+random(32)+sessid_len(1)

        let _ =
            ((fragment[1] as usize) << 16) | ((fragment[2] as usize) << 8) | (fragment[3] as usize);
        let _ = [fragment[4], fragment[5]];
        let _ = &fragment[6..38];

        let sess_id_len = fragment[38] as usize;
        let mut pos = 39 + sess_id_len;
        if pos + 2 > fragment.len() {
            self.send_alert(2, ALERT_DECODE_ERROR);
            return;
        }

        // cipher_suites length
        let cs_len = u16::from_be_bytes([fragment[pos], fragment[pos + 1]]) as usize;
        let cs_start = pos + 2;
        let cs_end = cs_start + cs_len;
        if !cs_len.is_multiple_of(2) || cs_end > fragment.len() {
            self.send_alert(2, ALERT_DECODE_ERROR);
            return;
        }
        // Require the ONE suite this server implements (0x1303).  Until
        // 2026-09-29 any TLS 1.3 suite passed here and ServerHello still
        // answered 0x1303 — a suite the client never offered (RFC 8446
        // §4.1.3 violation; found while verifying [security-crypto-trust-12]).
        let mut offers_tls13_suite = false;
        let mut i = cs_start;
        while i + 2 <= cs_end {
            let suite = [fragment[i], fragment[i + 1]];
            if suite == CIPHER_SUITE {
                offers_tls13_suite = true;
                break;
            }
            i += 2;
        }
        if !offers_tls13_suite {
            self.send_alert(2, ALERT_HANDSHAKE_FAILURE);
            return;
        }
        pos = cs_end;
        if pos + 1 > fragment.len() {
            self.send_alert(2, ALERT_DECODE_ERROR);
            return;
        }

        // compression_methods
        let comp_len = fragment[pos] as usize;
        pos += 1 + comp_len;
        if pos + 2 > fragment.len() {
            self.send_alert(2, ALERT_DECODE_ERROR);
            return;
        }

        // extensions total length
        let ext_total = u16::from_be_bytes([fragment[pos], fragment[pos + 1]]) as usize;
        pos += 2;
        let ext_end = (pos + ext_total).min(fragment.len());
        // KEYS-5 (2026-09-29, [security-crypto-trust-12]): parse the
        // extensions the server must honour (signature_algorithms, ALPN,
        // server_name) with the host-tested + fuzzed leaf parser.  Malformed
        // or duplicated extensions are a decode_error (RFC 8446 §4.2).
        let Ok(hello_exts) =
            crate::kernel::tls_hello_ext::parse_extensions(&fragment[pos..ext_end])
        else {
            self.send_alert(2, ALERT_DECODE_ERROR);
            return;
        };

        // Find key_share extension (type 0x0033) containing X25519 public key
        // and validate the supported_versions extension (type 0x002B) advertises
        // TLS 1.3 (0x0304).
        let mut selected_share: Option<crate::kernel::tls_hello_ext::KeyShareSel<'_>> = None;
        let mut saw_tls13_supported = false;
        let served_cert_len =
            crate::kernel::device_identity::with_served_cert(<[u8]>::len).unwrap_or(0);
        let hybrid_fits = HYBRID_FLIGHT_BASE + served_cert_len <= self.tx_buf.len();

        while pos + 4 <= ext_end {
            let ext_type = u16::from_be_bytes([fragment[pos], fragment[pos + 1]]);
            let ext_len = u16::from_be_bytes([fragment[pos + 2], fragment[pos + 3]]) as usize;
            pos += 4;
            if pos + ext_len > ext_end {
                self.send_alert(2, ALERT_DECODE_ERROR);
                return;
            }

            if ext_type == 0x0033 {
                // PQC-3 (2026-10-10): strict selection in tls_hello_ext —
                // prefers X25519MLKEM768 (RFC 10024) over X25519 whatever the
                // client's order (OpenSSL 3.5+ sends the hybrid first; the
                // 2026-09-12 fix that walked all shares is now the selector,
                // and a malformed vector is refused instead of clamped).
                match crate::kernel::tls_hello_ext::select_key_share(
                    &fragment[pos..pos + ext_len],
                    cfg!(feature = "tls-pqc") && hybrid_fits,
                ) {
                    Ok(Some(sel)) => selected_share = Some(sel),
                    Ok(None) => {}
                    Err(
                        crate::kernel::tls_hello_ext::HelloExtError::BadShareLength
                        | crate::kernel::tls_hello_ext::HelloExtError::DuplicateGroup,
                    ) => {
                        self.send_alert(2, ALERT_ILLEGAL_PARAMETER);
                        return;
                    }
                    Err(_) => {
                        self.send_alert(2, ALERT_DECODE_ERROR);
                        return;
                    }
                }
            } else if ext_type == 0x002B {
                // supported_versions on ClientHello side: len(1) || versions(2*N)
                if ext_len >= 1 {
                    let inner_len = fragment[pos] as usize;
                    if inner_len.is_multiple_of(2) && inner_len < ext_len {
                        let mut j = pos + 1;
                        let stop = pos + 1 + inner_len;
                        while j + 2 <= stop {
                            if fragment[j] == 0x03 && fragment[j + 1] == 0x04 {
                                saw_tls13_supported = true;
                                break;
                            }
                            j += 2;
                        }
                    }
                }
            }
            pos += ext_len;
        }

        if !saw_tls13_supported {
            // RFC 8446 §4.2.1: a 1.3-capable server reaches this code path
            // only via the supported_versions extension. Anything else is a
            // protocol-version mismatch.
            self.send_alert(2, ALERT_PROTOCOL_VERSION);
            return;
        }

        let Some(selected) = selected_share else {
            self.send_alert(2, ALERT_HANDSHAKE_FAILURE);
            return;
        };

        // KEYS-5 (2026-09-29, [security-crypto-trust-v01]): fail closed
        // BEFORE ServerHello when no provisioned identity exists, or when the
        // client cannot verify the scheme our key signs with (RFC 8446
        // §4.4.3: the CertificateVerify scheme MUST be one the client
        // offered; a certificate-authenticated handshake without
        // signature_algorithms is missing_extension, §9.2).
        let Some(identity_scheme) = crate::kernel::device_identity::scheme() else {
            self.send_alert(2, ALERT_HANDSHAKE_FAILURE);
            return;
        };
        match hello_exts.sig_algs {
            None => {
                self.send_alert(2, ALERT_MISSING_EXTENSION);
                return;
            }
            Some(list)
                if !crate::kernel::tls_hello_ext::offers_sig_scheme(list, identity_scheme) =>
            {
                self.send_alert(2, ALERT_HANDSHAKE_FAILURE);
                return;
            }
            Some(_) => {}
        }

        // KEYS-12: ALPN (RFC 7301 §3.2) — only listeners that configured
        // protocols negotiate; an offer with no overlap is refused.
        self.negotiated_alpn = match hello_exts.alpn {
            Some(list) => {
                if let Ok(selected) =
                    crate::kernel::tls_hello_ext::select_alpn(list, self.alpn_protocols)
                {
                    selected
                } else {
                    self.send_alert(2, ALERT_NO_APPLICATION_PROTOCOL);
                    return;
                }
            }
            None => None,
        };
        if let Some(name) = hello_exts.server_name {
            let n = name.len().min(self.server_name.len());
            self.server_name[..n].copy_from_slice(&name[..n]);
            self.server_name_len = n;
        }

        // Ephemeral server secrets from the FEAT_RNG-backed CSPRNG (forward
        // secrecy depends on this; never a PRNG).  PQC-3 (2026-10-10): for
        // X25519MLKEM768 the ML-KEM coins `m` come from the same DRBG and the
        // whole KEM runs in tls_pqc before any ServerHello byte exists, so a
        // bad share is refused with illegal_parameter and nothing leaks.
        let mut server_secret_bytes = [0u8; 32];
        crate::kernel::rng::getrandom(&mut server_secret_bytes);
        let mut ikm = zeroize::Zeroizing::new([0u8; 64]);
        let ikm_len: usize;
        let mut server_share: Vec<u8> = Vec::new();
        let group_bytes: [u8; 2];
        match selected.group {
            #[cfg(feature = "tls-pqc")]
            crate::kernel::tls_hello_ext::GROUP_X25519MLKEM768 => {
                let mut m = [0u8; 32];
                crate::kernel::rng::getrandom(&mut m);
                let resp =
                    crate::kernel::tls_pqc::server_respond(selected.key, &m, &server_secret_bytes);
                m.zeroize();
                server_secret_bytes.zeroize();
                match resp {
                    Ok(r) => {
                        server_share.extend_from_slice(&r.share);
                        ikm[..64].copy_from_slice(&r.secret[..]);
                        ikm_len = 64;
                        group_bytes =
                            crate::kernel::tls_hello_ext::GROUP_X25519MLKEM768.to_be_bytes();
                    }
                    Err(e) => {
                        self.send_alert(2, e.alert());
                        return;
                    }
                }
            }
            _ => {
                let server_secret = x25519_dalek::StaticSecret::from(server_secret_bytes);
                server_secret_bytes.zeroize();
                let server_public = x25519_dalek::PublicKey::from(&server_secret);
                let mut client_pub = [0u8; 32];
                client_pub.copy_from_slice(selected.key);
                let shared_secret =
                    server_secret.diffie_hellman(&x25519_dalek::PublicKey::from(client_pub));
                // RFC 8446 §7.4.2: abort on the all-zero X25519 output.
                if !shared_secret.was_contributory() {
                    self.send_alert(2, ALERT_ILLEGAL_PARAMETER);
                    return;
                }
                server_share.extend_from_slice(server_public.as_bytes());
                ikm[..32].copy_from_slice(shared_secret.as_bytes());
                ikm_len = 32;
                group_bytes = NAMED_GROUP_X25519;
            }
        }
        self.negotiated_group = u16::from_be_bytes(group_bytes);

        // Build ServerHello
        let mut server_hello = Vec::new();
        server_hello.push(HS_SERVER_HELLO);
        // length placeholder (3 bytes)
        let len_pos = server_hello.len();
        server_hello.extend_from_slice(&[0, 0, 0]);

        // server_version (legacy)
        server_hello.extend_from_slice(&TLS_13_VERSION);

        // server_random (32 bytes) — CSPRNG, never simple_prng.
        let mut server_random = [0u8; 32];
        crate::kernel::rng::getrandom(&mut server_random);
        server_hello.extend_from_slice(&server_random);

        // session_id (echo client's)
        server_hello.push(sess_id_len as u8);
        if sess_id_len > 0 && 39 + sess_id_len <= fragment.len() {
            server_hello.extend_from_slice(&fragment[39..39 + sess_id_len]);
        }

        // cipher_suite
        server_hello.extend_from_slice(&CIPHER_SUITE);

        // compression = null
        server_hello.push(0);

        // extensions
        let mut ext = Vec::new();

        // supported_versions extension (0x002B) — indicates TLS 1.3
        ext.extend_from_slice(&[0x00, 0x2B]); // type
        ext.extend_from_slice(&[0x00, 0x02]); // length
        ext.extend_from_slice(&TLS_13_DRAFT); // TLS 1.3

        // key_share extension (0x0033) — the selected group's server share
        // (PQC-3: 1120-byte ct‖pk for X25519MLKEM768, 32-byte pk for X25519).
        ext.extend_from_slice(&[0x00, 0x33]); // type
        let ks_len = (2 + 2 + server_share.len()) as u16; // group + key_len + key
        ext.extend_from_slice(&ks_len.to_be_bytes());
        ext.extend_from_slice(&group_bytes);
        ext.extend_from_slice(&(server_share.len() as u16).to_be_bytes());
        ext.extend_from_slice(&server_share);

        // extensions length
        let ext_len = ext.len() as u16;
        server_hello.extend_from_slice(&ext_len.to_be_bytes());
        server_hello.extend_from_slice(&ext);

        // Fix handshake length
        let body_len = server_hello.len() - 4; // exclude type + length bytes
        server_hello[len_pos] = ((body_len >> 16) & 0xFF) as u8;
        server_hello[len_pos + 1] = ((body_len >> 8) & 0xFF) as u8;
        server_hello[len_pos + 2] = (body_len & 0xFF) as u8;

        // Record in transcript
        self.hasher_state.update(&server_hello);

        // Send ServerHello as plaintext record
        self.send_record(TLS_HANDSHAKE, &server_hello);

        // Send ChangeCipherSpec for middlebox compatibility
        self.send_record(TLS_CHANGE_CIPHER, &[0x01]);

        // Derive handshake keys from shared secret (RFC 8446 §7.1)
        self.derive_handshake_keys(&ikm[..ikm_len]);

        // Send EncryptedExtensions (empty)
        let enc_ext = crate::kernel::tls_hello_ext::encrypted_extensions(self.negotiated_alpn);
        self.hasher_state.update(&enc_ext);
        self.send_encrypted_handshake(&enc_ext);

        // Ask client for certificate (mTLS capability). Non-mTLS callers can
        // still complete TLS, but protected routes will require verified cert.
        self.send_certificate_request();

        // Send server Certificate — the provisioned identity (KEYS-5).
        if !self.send_server_certificate() {
            self.send_alert(2, ALERT_INTERNAL_ERROR);
            return;
        }

        // Send CertificateVerify
        self.send_certificate_verify();
        if self.state == TlsState::Error {
            return;
        }

        // Send Finished
        self.send_finished();

        if self.state == TlsState::Error {
            // A queued-flight overflow (queue_record_bytes) already failed
            // the session; do not resurrect it into WaitFinished.
            return;
        }
        self.state = TlsState::WaitFinished;
    }

    fn send_certificate_request(&mut self) {
        // CertificateRequest (RFC 8446 §4.3.2):
        // context_len(1)=0, extensions_len(2), signature_algorithms extension.
        let mut msg = Vec::new();
        msg.push(HS_CERT_REQUEST);
        msg.extend_from_slice(&[0, 0, 0]); // handshake len placeholder
        msg.push(0x00); // certificate_request_context length

        // ML-DSA-65 is the default; classical client authentication exists
        // only in an explicit N-1 migration build.
        let mut schemes = Vec::new();
        schemes.extend_from_slice(&crate::kernel::tls_cv_verify::SIG_SCHEME_MLDSA65);
        if crate::kernel::crypto_policy::ALLOW_CLASSICAL {
            schemes.extend_from_slice(&crate::kernel::tls_cv_verify::SIG_SCHEME_ED25519);
            schemes.extend_from_slice(&crate::kernel::tls_cv_verify::SIG_SCHEME_ECDSA_P256_SHA256);
        }
        let mut ext_data = Vec::new();
        ext_data.extend_from_slice(&(schemes.len() as u16).to_be_bytes());
        ext_data.extend_from_slice(&schemes);
        let mut exts = Vec::new();
        exts.extend_from_slice(&[0x00, 0x0D]); // signature_algorithms
        exts.extend_from_slice(&(ext_data.len() as u16).to_be_bytes());
        exts.extend_from_slice(&ext_data);

        msg.extend_from_slice(&(exts.len() as u16).to_be_bytes());
        msg.extend_from_slice(&exts);

        let body_len = msg.len() - 4;
        msg[1] = ((body_len >> 16) & 0xFF) as u8;
        msg[2] = ((body_len >> 8) & 0xFF) as u8;
        msg[3] = (body_len & 0xFF) as u8;

        self.hasher_state.update(&msg);
        self.send_encrypted_handshake(&msg);
    }

    // ── Key Derivation (RFC 8446 §7.1) ──────────────────────────────────────

    fn derive_handshake_keys(&mut self, shared_secret: &[u8]) {
        // Early Secret = HKDF-Extract(salt=0, IKM=PSK or 0s)
        let zeros = [0u8; 32];
        let early_secret = hkdf_extract(&[], &zeros);

        // Derive-Secret(early_secret, "derived", "")
        let empty_hash = sha256_hash(&[]);
        let derived = self.derive_secret(&early_secret, b"derived", &empty_hash);

        // Handshake Secret = HKDF-Extract(derived, shared_secret)
        let hs_secret = hkdf_extract(&derived, shared_secret);
        // Cache for application-secret derivation (RFC 8446 §7.1).
        // Cleared in `derive_application_keys` once the master secret is built.
        self.hs_secret = hs_secret;

        // Derive client/server handshake traffic secrets
        let transcript = self.hasher_state.finalize_current();
        let c_hs_traffic = self.derive_secret(&hs_secret, b"c hs traffic", &transcript);
        let s_hs_traffic = self.derive_secret(&hs_secret, b"s hs traffic", &transcript);

        // Expand to keys and IVs; retain the traffic secrets for the
        // Finished-key derivation (see TrafficKeys).
        self.keys.read_key = expand_label(&c_hs_traffic, b"key", &[], 32);
        self.keys.read_iv = expand_label_12(&c_hs_traffic, b"iv", &[]);
        self.keys.write_key = expand_label(&s_hs_traffic, b"key", &[], 32);
        self.keys.write_iv = expand_label_12(&s_hs_traffic, b"iv", &[]);
        self.keys.hs_read_secret = c_hs_traffic;
        self.keys.hs_write_secret = s_hs_traffic;
        self.keys.read_seq = 0;
        self.keys.write_seq = 0;
    }

    // 2026-10-29 (IEC 62304 §5.5.2): HKDF helper kept on the session type for call-site symmetry; it is a pure function of its arguments.
    #[allow(clippy::unused_self)]
    fn derive_secret(
        &self,
        secret: &[u8; 32],
        label: &[u8],
        transcript_hash: &[u8; 32],
    ) -> [u8; 32] {
        expand_label(secret, label, transcript_hash, 32)
    }

    // ── Server Certificate ──────────────────────────────────────────────────

    /// Sends the provisioned identity certificate (KEYS-5, 2026-09-29).
    /// Returns false when no identity is loaded; the caller aborts.  There is
    /// deliberately no fallback: the synthetic "DER-like" certificate this
    /// replaced was not X.509 and carried the trusted-key slot 0xD604 bytes
    /// that also signed `CertificateVerify` [security-crypto-trust-v01].  A
    /// MIoT-rotated certificate is used only when its SPKI matches the
    /// identity key (`device_identity::with_served_cert`).
    fn send_server_certificate(&mut self) -> bool {
        crate::kernel::device_identity::with_served_cert(|der| {
            self.send_server_certificate_der(der);
        })
        .is_some()
    }

    /// Sends a TLS 1.3 Certificate message using a DER-encoded certificate
    /// supplied by the miot certificate rotation channel.
    fn send_server_certificate_der(&mut self, cert_der: &[u8]) {
        let cert_len = cert_der.len() as u32;
        let list_len = (3 + cert_der.len() + 2) as u32; // cert_len(3) + cert + exts(2)

        let mut msg = Vec::new();
        msg.push(HS_CERTIFICATE);
        msg.extend_from_slice(&[0, 0, 0]); // total length placeholder
        msg.push(0u8); // request_context (empty for server)
                       // certificate_list length (3 bytes)
        msg.push(((list_len >> 16) & 0xFF) as u8);
        msg.push(((list_len >> 8) & 0xFF) as u8);
        msg.push((list_len & 0xFF) as u8);
        // cert length (3 bytes)
        msg.push(((cert_len >> 16) & 0xFF) as u8);
        msg.push(((cert_len >> 8) & 0xFF) as u8);
        msg.push((cert_len & 0xFF) as u8);
        msg.extend_from_slice(cert_der);
        msg.extend_from_slice(&[0x00, 0x00]); // extensions (none)

        // Patch total handshake-body length
        let total_body = msg.len() - 4;
        msg[1] = ((total_body >> 16) & 0xFF) as u8;
        msg[2] = ((total_body >> 8) & 0xFF) as u8;
        msg[3] = (total_body & 0xFF) as u8;

        self.hasher_state.update(&msg);
        self.send_encrypted_handshake(&msg);
    }

    fn send_certificate_verify(&mut self) {
        // CertificateVerify per RFC 8446 §4.4.3, signed by the device identity
        // key (Ed25519 → 0x0807; P-256 → 0x0403, DER).  KEYS-5 (2026-09-29):
        // the key lives only in device_identity.rs — the trusted-key registry
        // (which used to hand slot 0xD604 to this function as a "seed") holds
        // public/HMAC material only.
        let transcript = self.hasher_state.finalize_current();
        let Some((scheme, signature)) =
            crate::kernel::device_identity::sign_cert_verify(&transcript)
        else {
            self.send_alert(2, ALERT_INTERNAL_ERROR);
            return;
        };

        let mut msg = Vec::with_capacity(8 + signature.len());
        msg.push(HS_CERT_VERIFY);
        msg.extend_from_slice(&[0, 0, 0]); // length placeholder
        msg.extend_from_slice(&scheme);
        msg.extend_from_slice(&(signature.len() as u16).to_be_bytes());
        msg.extend_from_slice(&signature);

        let body_len = msg.len() - 4;
        msg[1] = ((body_len >> 16) & 0xFF) as u8;
        msg[2] = ((body_len >> 8) & 0xFF) as u8;
        msg[3] = (body_len & 0xFF) as u8;

        self.hasher_state.update(&msg);
        self.send_encrypted_handshake(&msg);
    }

    fn send_finished(&mut self) {
        let transcript = self.hasher_state.finalize_current();

        // Finished key = HKDF-Expand-Label(server_hs_traffic_secret, "finished", "", 32)
        let finished_key = expand_label(&self.keys.hs_write_secret, b"finished", &[], 32);

        // verify_data = HMAC(finished_key, transcript_hash)
        let mut mac = <HmacSha256 as Mac>::new_from_slice(&finished_key).expect("HMAC init");
        mac.update(&transcript);
        let verify_data = mac.finalize().into_bytes();

        let mut msg = Vec::new();
        msg.push(HS_FINISHED);
        let vd_len = verify_data.len() as u32;
        msg.push(((vd_len >> 16) & 0xFF) as u8);
        msg.push(((vd_len >> 8) & 0xFF) as u8);
        msg.push((vd_len & 0xFF) as u8);
        msg.extend_from_slice(&verify_data);

        self.hasher_state.update(&msg);
        // Snapshot Transcript-Hash(CH ... server Finished) — this exact prefix
        // keys the application traffic secrets (see `ap_transcript`).
        self.ap_transcript = self.hasher_state.finalize_current();
        self.send_encrypted_handshake(&msg);
    }

    // ── Encrypted Handshake Processing ──────────────────────────────────────

    fn handle_encrypted_handshake(&mut self, ciphertext: &[u8]) {
        let Some(plaintext) = self.decrypt_record(ciphertext) else {
            self.send_alert(2, ALERT_BAD_RECORD_MAC);
            return;
        };

        // Inner content type after the zero padding (RFC 8446 5.4).
        let (inner_type, content) = match Self::split_inner(&plaintext) {
            Ok(v) => v,
            Err(alert) => {
                self.send_alert(2, alert);
                return;
            }
        };
        if inner_type == TLS_ALERT {
            self.handle_alert(content);
            return;
        }
        if inner_type != TLS_HANDSHAKE || content.is_empty() {
            // Only handshake messages (or an alert) are legal before the
            // client Finished (finding 3).
            self.send_alert(2, ALERT_UNEXPECTED_MSG);
            return;
        }

        {
            // A TLS 1.3 record may carry multiple handshake messages.
            let mut pos = 0usize;
            while pos + 4 <= content.len() {
                // A fatal alert from the previous message ends the flight
                // (internal pre-audit 2026-12-12, finding 2): before this, a
                // Finished later in the same record still derived the
                // application keys and moved an alerted session to
                // Established.
                if self.state != TlsState::WaitFinished {
                    return;
                }
                let msg_start = pos;
                let msg_type = content[pos];
                let msg_len = ((content[pos + 1] as usize) << 16)
                    | ((content[pos + 2] as usize) << 8)
                    | (content[pos + 3] as usize);
                pos += 4;
                if pos + msg_len > content.len() {
                    self.send_alert(2, ALERT_DECODE_ERROR);
                    return;
                }
                let msg_body = &content[pos..pos + msg_len];
                pos += msg_len;
                // Full handshake message (header + body), as it must be fed into
                // the transcript hash (RFC 8446 §4.4.1).
                let msg_full = &content[msg_start..pos];

                // Client flight order (finding 3): Certificate, then
                // CertificateVerify when it carried a certificate, then
                // Finished; nothing else and nothing after the Finished.
                let expected = match self.flight_step {
                    0 => HS_CERTIFICATE,
                    1 => HS_CERT_VERIFY,
                    _ => HS_FINISHED,
                };
                if msg_type != expected {
                    self.send_alert(2, ALERT_UNEXPECTED_MSG);
                    return;
                }
                match msg_type {
                    HS_CERTIFICATE => {
                        self.flight_step = if Self::certificate_has_entries(msg_body) {
                            1
                        } else {
                            2
                        };
                        self.handle_client_certificate(msg_body);
                        // The client's Certificate is part of the transcript its
                        // CertificateVerify and Finished sign over — fold it in.
                        self.hasher_state.update(msg_full);
                    }
                    HS_CERT_VERIFY => {
                        // Snapshot the transcript THROUGH the client Certificate
                        // (CertificateVerify itself is not yet hashed) and verify
                        // the signature proves possession of the cert private
                        // key.  Only then is the cert a real identity, not just a
                        // replayable public blob.
                        let transcript = self.hasher_state.finalize_current();
                        self.handle_client_certificate_verify(msg_body, &transcript);
                        self.hasher_state.update(msg_full);
                        self.flight_step = 2;
                    }
                    HS_FINISHED => {
                        // NOTE: the client Finished is deliberately NOT folded
                        // into the transcript — RFC 8446 §7.1 derives the
                        // application traffic secrets from CH ... *server*
                        // Finished; only "res master" (unused here) would need
                        // the client Finished in the hash.
                        // Keys change after the Finished: it must end the
                        // record (RFC 8446 5.1).
                        if pos != content.len() {
                            self.send_alert(2, ALERT_UNEXPECTED_MSG);
                            return;
                        }
                        self.handle_client_finished_body(msg_body);
                        return;
                    }
                    _ => {
                        self.send_alert(2, ALERT_UNEXPECTED_MSG);
                        return;
                    }
                }
            }
        }
    }

    fn handle_client_certificate(&mut self, body: &[u8]) {
        // Capture the leaf SubjectPublicKeyInfo so the CertificateVerify
        // signature can be checked against it.  The server's
        // CertificateRequest only offers ed25519 + ecdsa_secp256r1_sha256, so
        // those are the only SPKI types we accept; anything else leaves the
        // pubkey unset and CertificateVerify will fail closed.
        use crate::kernel::tls_cv_verify::CvPubKey;

        // TLS 1.3 Certificate body:
        // certificate_request_context<0..255>
        // certificate_list<0..2^24-1>
        if body.len() < 4 {
            self.send_alert(2, ALERT_DECODE_ERROR);
            return;
        }

        let ctx_len = body[0] as usize;
        if body.len() < 1 + ctx_len + 3 {
            self.send_alert(2, ALERT_DECODE_ERROR);
            return;
        }
        let mut pos = 1 + ctx_len;
        let list_len = ((body[pos] as usize) << 16)
            | ((body[pos + 1] as usize) << 8)
            | (body[pos + 2] as usize);
        pos += 3;

        if body.len() < pos + list_len || list_len == 0 {
            // Empty list is permitted by TLS, but not enough for mTLS routes.
            self.client_cert_seen = false;
            self.client_cert_allowed = false;
            self.client_identity = [0; 64];
            self.client_identity_len = 0;
            self.clear_client_info();
            self.client_cv_pubkey = None;
            self.client_cv_verified = false;
            return;
        }

        // Parse first certificate entry from certificate_list.
        if pos + 3 > body.len() {
            self.send_alert(2, ALERT_DECODE_ERROR);
            return;
        }
        let cert_len = ((body[pos] as usize) << 16)
            | ((body[pos + 1] as usize) << 8)
            | (body[pos + 2] as usize);
        pos += 3;
        if cert_len == 0 || pos + cert_len + 2 > body.len() {
            self.send_alert(2, ALERT_DECODE_ERROR);
            return;
        }

        let cert_der = &body[pos..pos + cert_len];
        let cert_hash = sha256_hash(cert_der);

        // Use certificate fingerprint as stable identity token for session binding.
        self.client_identity = [0; 64];
        self.client_identity[..32].copy_from_slice(&cert_hash);
        self.client_identity_len = 32;
        self.client_cert_seen = true;
        self.capture_client_info(cert_der);
        // 2026-12-01: an ACTIVE trust-bundle client policy replaces the legacy
        // pin manifest for this verdict (any Deny refuses); without one the
        // legacy tables decide exactly as before.
        #[cfg(feature = "cert-bundle")]
        let bundle = bundle_verdict(self);
        #[cfg(not(feature = "cert-bundle"))]
        let bundle: Option<bool> = None;
        self.client_cert_allowed = match bundle {
            Some(allowed) => allowed,
            None => client_cert_hash_allowed(&cert_hash),
        };

        let mut pubkey =
            crate::kernel::x509_spki::parse_mldsa65_spki(cert_der).map(CvPubKey::MlDsa65);
        if crate::kernel::crypto_policy::ALLOW_CLASSICAL {
            pubkey = pubkey
                .or_else(|| {
                    crate::kernel::x509_spki::parse_ed25519_spki(cert_der).map(CvPubKey::Ed25519)
                })
                .or_else(|| {
                    crate::kernel::x509_spki::parse_p256_spki(cert_der).map(CvPubKey::P256)
                });
        }
        self.client_cv_pubkey = pubkey;
        self.client_cv_verified = false;
    }

    fn clear_client_info(&mut self) {
        self.client_serial = [0; 20];
        self.client_serial_len = 0;
        self.client_issuer_hash = [0; 32];
        self.client_info_ok = false;
        self.client_validity = None;
    }

    /// Serial + issuer hash of the presented leaf for the bundle policy.
    /// Without the cert-bundle feature nothing consults them.
    fn capture_client_info(&mut self, cert_der: &[u8]) {
        self.clear_client_info();
        #[cfg(feature = "cert-bundle")]
        {
            let Some((serial, issuer)) = crate::kernel::x509_cert_info::serial_and_issuer(cert_der)
            else {
                return;
            };
            let lead = serial.iter().take_while(|b| **b == 0).count();
            let serial = &serial[lead..];
            if serial.len() > self.client_serial.len() {
                return;
            }
            self.client_serial[..serial.len()].copy_from_slice(serial);
            self.client_serial_len = serial.len();
            self.client_issuer_hash = sha256_hash(issuer);
            // No validity = unreadable leaf: fail closed like the serial.
            let Some(validity) = crate::kernel::x509_cert_info::validity(cert_der) else {
                return;
            };
            self.client_validity = Some(validity);
            self.client_info_ok = true;
        }
        #[cfg(not(feature = "cert-bundle"))]
        let _ = cert_der;
    }

    /// Verify the client's `CertificateVerify` (RFC 8446 §4.4.3).  `transcript`
    /// is the handshake-hash snapshot taken THROUGH the client Certificate
    /// (i.e. before this `CertificateVerify` message is folded in).  Sets
    /// `client_cv_verified` only when the signature verifies against the leaf
    /// public key captured in `handle_client_certificate` — this is the
    /// proof-of-possession that the pinned-hash check alone cannot provide.
    fn handle_client_certificate_verify(&mut self, body: &[u8], transcript: &[u8; 32]) {
        self.client_cv_verified = false;

        let Some(pubkey) = self.client_cv_pubkey else {
            // CertificateVerify without a usable Certificate, or an
            // unsupported SPKI algorithm — fail closed.
            self.send_alert(2, ALERT_DECODE_ERROR);
            return;
        };

        if body.len() < 4 {
            self.send_alert(2, ALERT_DECODE_ERROR);
            return;
        }
        let scheme = [body[0], body[1]];
        let sig_len = ((body[2] as usize) << 8) | (body[3] as usize);
        if body.len() < 4 + sig_len {
            self.send_alert(2, ALERT_DECODE_ERROR);
            return;
        }
        let signature = &body[4..4 + sig_len];

        if crate::kernel::tls_cv_verify::verify_cert_verify(
            &pubkey,
            scheme,
            signature,
            crate::kernel::tls_cv_verify::CONTEXT_CLIENT,
            transcript,
        ) {
            self.client_cv_verified = true;
        } else {
            // Signature did not verify — the peer has not proven possession of
            // the certificate's private key.
            self.send_alert(2, ALERT_HANDSHAKE_FAILURE);
        }
    }

    fn handle_client_finished_body(&mut self, msg: &[u8]) {
        if self.state != TlsState::WaitFinished {
            return;
        }
        if msg.len() != 32 {
            self.send_alert(2, ALERT_DECODE_ERROR);
            return;
        }
        let client_verify = msg;

        // Verify client's Finished message (keyed from c_hs_traffic per
        // RFC 8446 §4.4.4, not the AEAD read key — see TrafficKeys).
        let transcript = self.hasher_state.finalize_current();
        let finished_key = expand_label(&self.keys.hs_read_secret, b"finished", &[], 32);

        let mut mac = <HmacSha256 as Mac>::new_from_slice(&finished_key).expect("HMAC init");
        mac.update(&transcript);
        let expected = mac.finalize().into_bytes();

        // Constant-time comparison
        let mut diff = 0u8;
        for i in 0..32 {
            diff |= client_verify[i] ^ expected[i];
        }

        if diff != 0 {
            self.send_alert(2, ALERT_HANDSHAKE_FAILURE);
            return;
        }

        // mTLS becomes verified only if the client presented a cert that
        // (a) passed the local fingerprint policy check AND (b) proved
        // possession of its private key via a valid CertificateVerify
        // signature.  Without (b) a cert is just public bytes anyone holding
        // the certificate could replay, so the signature check is what makes
        // this authentication rather than a fingerprint assertion.
        self.client_cert_verified = self.client_cert_seen
            && self.client_cert_allowed
            && self.client_cv_verified
            && self.client_identity_len > 0;

        // Derive application traffic keys
        self.derive_application_keys();
        self.state = TlsState::Established;
    }

    fn derive_application_keys(&mut self) {
        // RFC 8446 §7.1: c/s ap traffic derive from Transcript-Hash(CH ...
        // server Finished), snapshotted in send_finished — NOT the running
        // hasher, which by now also carries the client's second flight.
        let transcript = self.ap_transcript;

        // Master Secret = HKDF-Extract(Derive-Secret(handshake_secret, "derived", ""), 0...)
        // (RFC 8446 §7.1). The previous implementation incorrectly fed the
        // server write traffic key into Derive-Secret; that broke the chain
        // and left the master secret derivable from public ciphertext.
        let zeros = [0u8; 32];
        let empty_hash = sha256_hash(&[]);
        let derived = expand_label(&self.hs_secret, b"derived", &empty_hash, 32);
        let master_secret = hkdf_extract(&derived, &zeros);

        let c_ap_traffic = expand_label(&master_secret, b"c ap traffic", &transcript, 32);
        let s_ap_traffic = expand_label(&master_secret, b"s ap traffic", &transcript, 32);

        self.keys.read_key = expand_label(&c_ap_traffic, b"key", &[], 32);
        self.keys.read_iv = expand_label_12(&c_ap_traffic, b"iv", &[]);
        self.keys.write_key = expand_label(&s_ap_traffic, b"key", &[], 32);
        self.keys.write_iv = expand_label_12(&s_ap_traffic, b"iv", &[]);
        self.keys.ap_read_secret = c_ap_traffic;
        self.keys.ap_write_secret = s_ap_traffic;
        self.keys.read_seq = 0;
        self.keys.write_seq = 0;

        // Zeroize cached handshake secret to limit the post-handshake exposure
        // window (the master secret has been derived from it).  The handshake
        // traffic secrets are dead too (the Finished exchange is complete).
        self.hs_secret.fill(0);
        self.keys.hs_write_secret.fill(0);
        self.keys.hs_read_secret.fill(0);
    }

    // ── Application Data ────────────────────────────────────────────────────

    fn decrypt_application_data(&mut self, ciphertext: &[u8]) {
        let Some(plaintext) = self.decrypt_record(ciphertext) else {
            self.send_alert(2, ALERT_BAD_RECORD_MAC);
            return;
        };

        let (inner_type, content) = match Self::split_inner(&plaintext) {
            Ok(v) => v,
            Err(alert) => {
                self.send_alert(2, alert);
                return;
            }
        };

        match inner_type {
            TLS_APPLICATION_DATA => {
                // Copy to application RX buffer
                // Never truncate (internal pre-audit 2026-12-12, finding 1):
                // the old fixed 4 KiB buffer kept min(len, space) bytes and
                // silently dropped the rest of a record while the session
                // stayed up, cutting bytes out of MLLP/DICOM/FHIR streams.
                // The buffer now grows to hold every decrypted byte; a peer
                // that outruns the application past RX_HARD_CAP gets a fatal
                // alert, never a silent loss.
                let end = self.rx_len + content.len();
                if end > RX_HARD_CAP {
                    self.send_alert(2, ALERT_INTERNAL_ERROR);
                    return;
                }
                if self.rx_buf.len() < end {
                    let more = end - self.rx_buf.len();
                    if !try_room(&mut self.rx_buf, more) {
                        self.send_alert(2, ALERT_INTERNAL_ERROR);
                        return;
                    }
                    self.rx_buf.resize(end, 0);
                }
                self.rx_buf[self.rx_len..end].copy_from_slice(content);
                self.rx_len = end;
                self.bytes_received += content.len() as u64;
            }
            TLS_ALERT => {
                self.handle_alert(content);
            }
            TLS_HANDSHAKE => {
                // KEYS-12: post-handshake messages (RFC 8446 §4.6).  This
                // server issues no tickets and no post-handshake auth, so
                // KeyUpdate is the only legal one.
                self.handle_post_handshake(content);
            }
            _ => self.send_alert(2, ALERT_UNEXPECTED_MSG),
        }
    }

    fn handle_alert(&mut self, data: &[u8]) {
        self.alert_count += 1;
        // A fatal level always wins (finding 10: a fatal alert carrying the
        // close_notify description used to end as an orderly Closing).
        if data.len() != 2 || data[0] == 2 {
            self.state = TlsState::Error;
        } else if data[1] == ALERT_CLOSE_NOTIFY {
            self.state = TlsState::Closing;
        }
    }

    fn handle_post_handshake(&mut self, content: &[u8]) {
        let mut pos = 0usize;
        while pos + 4 <= content.len() {
            let msg_type = content[pos];
            let len = ((content[pos + 1] as usize) << 16)
                | ((content[pos + 2] as usize) << 8)
                | content[pos + 3] as usize;
            let body_start = pos + 4;
            let body_end = body_start + len;
            if body_end > content.len() {
                self.send_alert(2, ALERT_DECODE_ERROR);
                return;
            }
            if msg_type != crate::kernel::tls_hello_ext::HS_KEY_UPDATE {
                self.send_alert(2, ALERT_UNEXPECTED_MSG);
                return;
            }
            let Some(update_requested) =
                crate::kernel::tls_hello_ext::parse_key_update(&content[body_start..body_end])
            else {
                self.send_alert(2, ALERT_ILLEGAL_PARAMETER);
                return;
            };
            // RFC 8446 §5.1: a key change must be at a record boundary.
            if body_end != content.len() {
                self.send_alert(2, ALERT_UNEXPECTED_MSG);
                return;
            }
            // This record was protected by the OLD read key (already
            // consumed); every following record uses the new one.
            self.rotate_read_keys();
            if update_requested {
                self.send_key_update(false);
            }
            pos = body_end;
        }
        if pos != content.len() {
            self.send_alert(2, ALERT_DECODE_ERROR);
        }
    }

    fn rotate_read_keys(&mut self) {
        let next = crate::kernel::tls_hello_ext::next_traffic_secret(&self.keys.ap_read_secret);
        self.keys.ap_read_secret = next;
        self.keys.read_key = expand_label(&next, b"key", &[], 32);
        self.keys.read_iv = expand_label_12(&next, b"iv", &[]);
        self.keys.read_seq = 0;
    }

    fn rotate_write_keys(&mut self) {
        let next = crate::kernel::tls_hello_ext::next_traffic_secret(&self.keys.ap_write_secret);
        self.keys.ap_write_secret = next;
        self.keys.write_key = expand_label(&next, b"key", &[], 32);
        self.keys.write_iv = expand_label_12(&next, b"iv", &[]);
        self.keys.write_seq = 0;
    }

    /// Send `KeyUpdate` under the CURRENT write key, then switch (RFC 8446 §4.6.3).
    fn send_key_update(&mut self, request_peer_update: bool) {
        let msg = crate::kernel::tls_hello_ext::key_update_msg(request_peer_update);
        self.send_encrypted_handshake(&msg);
        self.rotate_write_keys();
    }

    // ── Encryption / Decryption ─────────────────────────────────────────────

    fn decrypt_record(&mut self, ciphertext: &[u8]) -> Option<Vec<u8>> {
        if ciphertext.len() < 16 {
            return None;
        } // At least tag size

        // Enforce sequence-number cap before decryption — using a stale or
        // wrapped sequence number would silently re-use an AEAD nonce.
        if self.keys.read_seq >= TLS_SEQ_LIMIT {
            self.send_alert(2, ALERT_INTERNAL_ERROR);
            self.state = TlsState::Error;
            return None;
        }

        let nonce = TrafficKeys::nonce_for_seq(&self.keys.read_iv, self.keys.read_seq);
        let cipher = ChaCha20Poly1305::new_from_slice(&self.keys.read_key).ok()?;
        let nonce_obj = Nonce::from_slice(&nonce);

        // AAD = record header (content_type + legacy_version + length)
        let aad = [
            TLS_APPLICATION_DATA,
            0x03,
            0x03,
            ((ciphertext.len() >> 8) & 0xFF) as u8,
            (ciphertext.len() & 0xFF) as u8,
        ];

        let payload = Payload {
            msg: ciphertext,
            aad: &aad,
        };
        let plaintext = cipher.decrypt(nonce_obj, payload).ok()?;

        self.keys.read_seq += 1;
        if self.keys.read_seq >= TLS_SEQ_LIMIT {
            // Just hit the cap — refuse further reads on this key.
            self.send_alert(2, ALERT_INTERNAL_ERROR);
            self.state = TlsState::Error;
        }
        Some(plaintext)
    }

    fn encrypt_record(&mut self, content_type: u8, plaintext: &[u8]) -> Vec<u8> {
        // Refuse to emit records once we've crossed the sequence cap. A wrapped
        // sequence number would re-use an AEAD nonce and break confidentiality.
        if self.keys.write_seq >= TLS_SEQ_LIMIT {
            self.state = TlsState::Error;
            return Vec::new();
        }

        // Append inner content type (RFC 8446 §5.2)
        let mut inner = Vec::with_capacity(plaintext.len() + 1);
        inner.extend_from_slice(plaintext);
        inner.push(content_type);

        let nonce = TrafficKeys::nonce_for_seq(&self.keys.write_iv, self.keys.write_seq);
        let cipher = ChaCha20Poly1305::new_from_slice(&self.keys.write_key).expect("valid key");
        let nonce_obj = Nonce::from_slice(&nonce);

        // Outer record length = inner + tag(16)
        let outer_len = inner.len() + 16;
        let aad = [
            TLS_APPLICATION_DATA,
            0x03,
            0x03,
            ((outer_len >> 8) & 0xFF) as u8,
            (outer_len & 0xFF) as u8,
        ];

        let payload = Payload {
            msg: &inner,
            aad: &aad,
        };
        let ciphertext = cipher.encrypt(nonce_obj, payload).expect("encrypt");

        self.keys.write_seq += 1;
        self.bytes_sent += plaintext.len() as u64;

        // Build complete TLS record
        let mut record = Vec::with_capacity(5 + ciphertext.len());
        record.push(TLS_APPLICATION_DATA);
        record.extend_from_slice(&[0x03, 0x03]);
        record.extend_from_slice(&(ciphertext.len() as u16).to_be_bytes());
        record.extend_from_slice(&ciphertext);

        if self.keys.write_seq >= TLS_SEQ_LIMIT {
            // Hit cap; emit fatal alert on the *next* call by flagging state.
            // We can't recursively call send_alert here because we'd re-enter
            // encrypt_record. The connection will refuse to encrypt further
            // records and the peer will time out.
            self.state = TlsState::Error;
        }

        record
    }

    // ── Send Helpers ────────────────────────────────────────────────────────

    /// Queue one complete record or none.  PQC-3 (2026-10-10): the previous
    /// code dropped a plaintext record silently and TRUNCATED an encrypted
    /// one (after consuming a write sequence number), which put a partial
    /// ciphertext record on the wire.  A flight that does not fit the 4 KiB
    /// queue now fails the session closed; listeners tear `Error` down.
    fn queue_record_bytes(&mut self, record: &[u8]) -> bool {
        let space = self.tx_buf.len() - self.tx_len;
        if record.len() > space {
            self.fail_closed_on_overflow(self.tx_len + record.len());
            return false;
        }
        self.tx_buf[self.tx_len..self.tx_len + record.len()].copy_from_slice(record);
        self.tx_len += record.len();
        true
    }

    /// Review fix (2026-10-10, PQC-3 final review): a flight that does not
    /// fit is dropped WHOLE — `tx_len` is reset (nothing queued in this poll
    /// has been flushed yet: listeners drain after `feed_data`), exactly one
    /// fatal `internal_error` alert is queued (plaintext before the handshake
    /// keys exist, encrypted after) and an audit row records the attempted
    /// size, so the peer gets a clean failure instead of a hang on a
    /// half-flight that nothing logged.
    fn fail_closed_on_overflow(&mut self, wanted: usize) {
        let keyed = self.state == TlsState::Established || self.state == TlsState::WaitFinished;
        self.tx_len = 0;
        if keyed {
            let record = self.encrypt_record(TLS_ALERT, &[2, ALERT_INTERNAL_ERROR]);
            let n = record.len().min(self.tx_buf.len());
            self.tx_buf[..n].copy_from_slice(&record[..n]);
            self.tx_len = n;
        } else {
            let rec = [TLS_ALERT, 0x03, 0x03, 0x00, 0x02, 2, ALERT_INTERNAL_ERROR];
            self.tx_buf[..rec.len()].copy_from_slice(&rec);
            self.tx_len = rec.len();
        }
        self.alert_count += 1;
        self.state = TlsState::Error;
        crate::kernel::audit::audit_log(
            0,
            crate::kernel::audit::AuditAction::NetDeny,
            "tls_flight_overflow",
            crate::kernel::audit::AuditResult::Denied,
            wanted as u32,
        );
    }

    fn send_record(&mut self, content_type: u8, data: &[u8]) {
        let len = data.len() as u16;
        let space = self.tx_buf.len() - self.tx_len;
        let total = 5 + data.len();
        if total > space {
            // Fail closed (see fail_closed_on_overflow) instead of a silent drop.
            self.fail_closed_on_overflow(self.tx_len + total);
            return;
        }

        self.tx_buf[self.tx_len] = content_type;
        self.tx_buf[self.tx_len + 1] = 0x03;
        self.tx_buf[self.tx_len + 2] = 0x03;
        self.tx_buf[self.tx_len + 3] = (len >> 8) as u8;
        self.tx_buf[self.tx_len + 4] = (len & 0xFF) as u8;
        self.tx_buf[self.tx_len + 5..self.tx_len + 5 + data.len()].copy_from_slice(data);
        self.tx_len += total;
    }

    fn send_encrypted_handshake(&mut self, hs_msg: &[u8]) {
        if self.state == TlsState::Error {
            return;
        }
        let record = self.encrypt_record(TLS_HANDSHAKE, hs_msg);
        let _ = self.queue_record_bytes(&record);
    }

    fn send_alert(&mut self, level: u8, desc: u8) {
        self.alert_count += 1;
        if self.state == TlsState::Established || self.state == TlsState::WaitFinished {
            let record = self.encrypt_record(TLS_ALERT, &[level, desc]);
            let _ = self.queue_record_bytes(&record);
        } else {
            self.send_record(TLS_ALERT, &[level, desc]);
        }
        if level == 2 {
            self.state = TlsState::Error;
        }
    }

    // ── Public TX API ───────────────────────────────────────────────────────

    /// Free bytes in the transmit buffer (2026-12-06, medical message
    /// channels).  `queue_record_bytes` fails the session CLOSED when a
    /// record does not fit, so a caller that sends data of its own choosing
    /// (`med_chan::OutBuf` drains) must size each chunk from this first.
    #[must_use]
    pub fn tx_space(&self) -> usize {
        self.tx_buf.len() - self.tx_len
    }

    /// Queue encrypted application data for transmission.
    pub fn send_app_data(&mut self, data: &[u8]) {
        if self.state != TlsState::Established {
            return;
        }
        // KEYS-12: re-key well before TLS_SEQ_LIMIT instead of failing the
        // session closed; request the peer to update its sending keys too.
        if self.keys.write_seq >= KEY_UPDATE_THRESHOLD {
            self.send_key_update(true);
        }
        let record = self.encrypt_record(TLS_APPLICATION_DATA, data);
        let _ = self.queue_record_bytes(&record);
    }

    pub fn negotiated_alpn(&self) -> Option<&'static [u8]> {
        self.negotiated_alpn
    }

    /// `NamedGroup` selected in `ServerHello` (PQC-3): 0x11EC X25519MLKEM768 or
    /// 0x001D X25519; `None` before `ServerHello`.
    pub fn negotiated_group(&self) -> Option<u16> {
        (self.negotiated_group != 0).then_some(self.negotiated_group)
    }

    /// Host-test hook (tests/real_modules.rs, 2026-12-12): put the session
    /// in `state` with the same key/iv for both directions, so one session
    /// can encrypt records another one decrypts.
    #[doc(hidden)]
    pub fn test_set_keys(&mut self, state: TlsState, key: [u8; 32], iv: [u8; 12]) {
        self.state = state;
        self.keys.write_key = key;
        self.keys.write_iv = iv;
        self.keys.read_key = key;
        self.keys.read_iv = iv;
        self.keys.write_seq = 0;
        self.keys.read_seq = 0;
    }

    /// Host-test hook: the client Finished verify_data this session would
    /// accept after `folded` handshake bytes are added to its transcript.
    #[doc(hidden)]
    pub fn test_client_finished_after(&self, folded: &[u8]) -> [u8; 32] {
        let mut h = self
            .hasher_state
            .current
            .clone()
            .unwrap_or_else(Sha256::new);
        h.update(folded);
        let transcript = h.finalize();
        let finished_key = expand_label(&self.keys.hs_read_secret, b"finished", &[], 32);
        let mut mac = <HmacSha256 as Mac>::new_from_slice(&finished_key).expect("HMAC init");
        mac.update(&transcript);
        let mut out = [0u8; 32];
        out.copy_from_slice(&mac.finalize().into_bytes());
        out
    }

    /// Host-test hook: one encrypted record of `content_type` (header incl.).
    #[doc(hidden)]
    pub fn test_encrypt(&mut self, content_type: u8, plaintext: &[u8]) -> Vec<u8> {
        self.encrypt_record(content_type, plaintext)
    }

    /// Host-test hook (tests/real_modules.rs): (server write key, client write
    /// key) of the handshake traffic keys, to pin the key schedule to the
    /// RFC 10024 64-byte IKM.
    #[doc(hidden)]
    pub fn test_handshake_traffic_keys(&self) -> ([u8; 32], [u8; 32]) {
        (self.keys.write_key, self.keys.read_key)
    }

    pub fn server_name(&self) -> Option<&[u8]> {
        (self.server_name_len > 0).then(|| &self.server_name[..self.server_name_len])
    }

    /// Consume decrypted application data.
    pub fn read_app_data(&mut self, out: &mut [u8]) -> usize {
        let n = self.rx_len.min(out.len());
        out[..n].copy_from_slice(&self.rx_buf[..n]);
        if n < self.rx_len {
            self.rx_buf.copy_within(n..self.rx_len, 0);
        }
        self.rx_len -= n;
        n
    }
}

// ── HKDF-Expand-Label (RFC 8446 §7.1) ──────────────────────────────────────

fn expand_label(secret: &[u8; 32], label: &[u8], context: &[u8], length: usize) -> [u8; 32] {
    // HkdfLabel = length(2) + "tls13 " + label + context
    let mut hkdf_label = Vec::new();
    hkdf_label.extend_from_slice(&(length as u16).to_be_bytes());

    let full_label_len = 6 + label.len(); // "tls13 " prefix
    hkdf_label.push(full_label_len as u8);
    hkdf_label.extend_from_slice(b"tls13 ");
    hkdf_label.extend_from_slice(label);

    hkdf_label.push(context.len() as u8);
    hkdf_label.extend_from_slice(context);

    let expanded = hkdf_expand(secret, &hkdf_label, length).unwrap_or_default();
    let mut out = [0u8; 32];
    let n = expanded.len().min(32);
    out[..n].copy_from_slice(&expanded[..n]);
    out
}

fn expand_label_12(secret: &[u8; 32], label: &[u8], context: &[u8]) -> [u8; 12] {
    let full = expand_label(secret, label, context, 12);
    let mut out = [0u8; 12];
    out.copy_from_slice(&full[..12]);
    out
}

fn sha256_hash(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let result = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    out
}

fn client_cert_hash_allowed(cert_hash: &[u8; 32]) -> bool {
    if is_client_cert_revoked(cert_hash) {
        return false;
    }

    let count = PINNED_CLIENT_CERT_COUNT.load(Ordering::Acquire);
    if count == 0 {
        return !STRICT_CLIENT_PINNING.load(Ordering::Acquire);
    }
    lock_cert_table();
    // Safety: the cert-table spinlock is held (lock_cert_table above); the pin/revocation hash tables are only touched under it.
    let allowed = unsafe {
        PINNED_CLIENT_CERT_HASHES[..count]
            .iter()
            .any(|h| h == cert_hash)
    };
    unlock_cert_table();
    allowed
}

fn is_client_cert_revoked(cert_hash: &[u8; 32]) -> bool {
    let count = REVOKED_CLIENT_CERT_COUNT.load(Ordering::Acquire);
    if count == 0 {
        return false;
    }

    lock_cert_table();
    // Safety: the cert-table spinlock is held (lock_cert_table above); the pin/revocation hash tables are only touched under it.
    let revoked = unsafe {
        REVOKED_CLIENT_CERT_HASHES[..count]
            .iter()
            .any(|h| h == cert_hash)
    };
    unlock_cert_table();
    revoked
}
