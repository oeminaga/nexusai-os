//! OTA / firmware update state machine.
//!
//! # Atomic-switch contract (power-cut protection)
//!
//! The two-phase commit (`stage_candidate` → `mark_pending_boot`
//! → `confirm_boot_success`) MUST be paired with persistent storage of the
//! state blob exported by [`export_persistent_state`]:
//!
//! 1. **Before** every transition that flips the active slot or bumps a
//!    monotonic version counter, the caller MUST write the persistent state
//!    blob to non-volatile storage and wait for that write to complete.
//! 2. The bootloader MUST consult the same persistent blob on next boot to
//!    decide whether to honour the new active slot or roll back.
//! 3. A "tries-remaining" counter (see [`tries_remaining`] /
//!    [`decrement_tries_remaining`]) is exposed so the bootloader can roll
//!    back automatically if a freshly committed slot fails to call
//!    [`confirm_boot_success`] within a bounded number of boots.
//! 4. `MIN_ACCEPTED_MANIFEST_VERSION` and `LAST_CONFIRMED_MANIFEST_VERSION`
//!    are bumped EXCLUSIVELY by [`confirm_boot_success`], and only AFTER
//!    [`export_persistent_state`] has been written to non-volatile storage
//!    by the doorbell layer (`ota_doorbell.rs`) — with one monotonic
//!    exception since OTA-4b: [`raise_floor`] lifts
//!    `MIN_ACCEPTED_MANIFEST_VERSION` (never lowers it) when boot
//!    reconcile adopts a BCB-confirmed version this module's persisted
//!    state lost, and the caller persists that too.
//!
//! Boot-time complement (OTA-4b/5b, 2026-10-10): the RK3588 first-stage
//! skeleton reads the boot-control block (boot/rk3588-skeleton/src/bootctl.rs,
//! shared with the kernel as `boot_control`), decrements tries for a slot on
//! probation and rolls back when they run out. The kernel reads the SAME
//! BCB (both mirrored copies, via `block_dev::boot_medium()` — C-BLK,
//! OTA-1 — and the shared `ota_bcb_io` helper) in `main.rs`'s boot
//! sequence, reconciles it against its own `/ota/state.bin` view and the
//! measured-boot handoff through the pure
//! `ota_boot_reconcile::reconcile_on_medium()` (OTA-4a), and applies the
//! resulting `BootVerdict` here via [`adopt_boot_verdict`]. The BCB — not
//! this module — is the authoritative owner of the pending-slot
//! tries-remaining counter: `TRIES_REMAINING` below is a vestigial
//! kernel-side mirror that `mark_pending_boot`/`trigger_rollback` still
//! update for backward-compatible bookkeeping, but nothing outside this
//! file reads it (`tries_remaining()`/`decrement_tries_remaining()` are
//! `#[allow(dead_code)]` with no callers) — kept rather than removed
//! because deleting a reachable state field is a larger diff than this
//! needs, and the mirror is genuinely harmless; points 2–3 of the contract
//! above describe that original bootloader-reads-the-blob design, which
//! the BCB superseded. Confirmation is health-gated (OTA-5b): on a
//! `Probation` verdict `ota_probation` evaluates the build's required
//! criteria (`ota_health`/`ota_required_mask`) over a stable window and a
//! deadline and only then calls [`confirm_boot_success`] through
//! `ota_doorbell::confirm_pending_boot()`; every other verdict blocks
//! confirm, and the ones that can never reach a confirm cancel a stale
//! `PendingBoot` ([`cancel_pending_boot`]) — see
//! `docs/superpowers/plans/2026-09-29-gap-ota-real-media.md` (§D2/§D3).

use crate::{arch, kernel::security};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, AtomicUsize, Ordering};
use sha2::{Digest, Sha256};

#[repr(u8)]
#[derive(Copy, Clone)]
pub enum Slot {
    A = 0,
    B = 1,
}

#[repr(u8)]
#[derive(Copy, Clone)]
pub enum OtaStage {
    Idle = 0,
    Downloading = 1,
    Verifying = 2,
    Staged = 3,
    PendingBoot = 4,
    Confirmed = 5,
    RolledBack = 6,
    Failed = 7,
}

#[repr(u8)]
#[derive(Copy, Clone)]
#[allow(dead_code)]
pub enum SignatureAlgorithm {
    HmacSha256 = 0,
    Ed25519 = 1,
    EcdsaP256 = 2,
    /// PQC-4a (2026-10-11): NXOTAMF2 — Ed25519 AND ML-DSA-65 over the same
    /// manifest hash; both must verify.
    HybridEd25519MlDsa65 = 3,
}

#[repr(u8)]
#[derive(Copy, Clone)]
pub enum OtaError {
    None = 0,
    UntrustedKey = 1,
    UnsupportedAlgorithm = 2,
    RollbackRejected = 3,
    DigestMismatch = 4,
    SignatureMismatch = 5,
    InvalidStage = 6,
    CryptoBackendUnavailable = 7,
    ImageHashMismatch = 8,
    ManifestTooLarge = 9,
}

/// Error returned by [`register_ed25519_verifier`] / [`register_ecdsa_p256_verifier`]
/// when a backend slot has already been provisioned for this boot or after the
/// OTA subsystem has been latched via [`lock_ota`].
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum BackendRegistrationError {
    AlreadyRegistered,
    OtaLocked,
}

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum PersistenceImportError {
    None = 0,
    InvalidLength = 1,
    HintedKeyRevoked = 2,
    NoUsableKey = 3,
    TagMismatch = 4,
    BadMagic = 5,
    BadMetadata = 6,
    ReplayDetected = 7,
}

#[allow(dead_code)]
pub struct OtaSnapshot {
    pub active_slot: Slot,
    pub candidate_slot: Slot,
    pub stage: OtaStage,
    pub rollback_pending: bool,
    pub artifact_verified: bool,
    pub min_accepted_manifest_version: u32,
    pub last_confirmed_manifest_version: u32,
    pub last_error: OtaError,
    /// Manifest version the currently-staged candidate carries, valid only
    /// when `stage == PendingBoot` (or `Staged`, just before
    /// `mark_pending_boot`). OTA-4b: feeds
    /// `ota_boot_reconcile::KernelView::pending_version` so `reconcile()`
    /// can detect the power-cut window between persisting `PendingBoot` and
    /// writing the BCB.
    pub pending_manifest_version: u32,
}

pub struct SignedArtifact<'a> {
    pub key_id: u32,
    pub payload: &'a [u8],
    pub manifest_version: u32,
    pub algorithm: SignatureAlgorithm,
    pub manifest_hash: [u8; 32],
    pub signature: [u8; 64],
    /// PQC-4a: ML-DSA-65 anchor slot (0 for MF1) and signature (None for MF1).
    pub pq_key_id: u32,
    pub pq_signature: Option<&'a [u8]>,
    /// SHA-256 of the firmware image bytes that this manifest authorises.
    /// Bound to the manifest by inclusion in the signed `payload`, and re-checked
    /// in [`verify_artifact`] against the actual image bytes the caller passes
    /// to [`stage_candidate`].  Defends against a TOCTOU between manifest
    /// verification and partition write.
    pub image_sha256: [u8; 32],
}

/// Maximum permitted manifest payload size.  Manifests larger than this are
/// rejected outright to bound the streaming hash computation and to mirror
/// real-world OTA descriptor sizing (a few KiB at most).
pub const MAX_MANIFEST_PAYLOAD: usize = 64 * 1024;

/// Maximum tries the bootloader will give a freshly committed slot before
/// rolling back.  Decremented on each boot until [`confirm_boot_success`].
pub const DEFAULT_TRIES_REMAINING: u8 = 3;

type Ed25519Verifier = fn(public_key: &[u8; 32], message: &[u8; 32], signature: &[u8; 64]) -> bool;
type EcdsaP256Verifier =
    fn(public_key: &[u8; 32], message: &[u8; 32], signature: &[u8; 64]) -> bool;

static ED25519_VERIFIER_PTR: AtomicUsize = AtomicUsize::new(0);
static ECDSA_P256_VERIFIER_PTR: AtomicUsize = AtomicUsize::new(0);

/// PQC-4a (2026-10-11): FIPS 204 ML-DSA-65 signature size.
pub const MLDSA65_SIG_BYTES: usize = 3309;
/// PQC-4a: ML-DSA-65 verifier — the message is the 32-byte manifest hash.
type MlDsa65Verifier = fn(
    public_key: &[u8; security::MLDSA65_PUBKEY_BYTES],
    message: &[u8],
    signature: &[u8; MLDSA65_SIG_BYTES],
) -> bool;
static MLDSA65_VERIFIER_PTR: AtomicUsize = AtomicUsize::new(0);

/// One-shot latches preventing post-boot replacement of the verifier function
/// pointers.  Once `compare_exchange(false → true)` succeeds, subsequent
/// registration attempts return [`BackendRegistrationError::AlreadyRegistered`].
static ED25519_BACKEND_REGISTERED: AtomicBool = AtomicBool::new(false);
static ECDSA_P256_BACKEND_REGISTERED: AtomicBool = AtomicBool::new(false);
static MLDSA65_BACKEND_REGISTERED: AtomicBool = AtomicBool::new(false);

/// When latched true via [`lock_ota`], all further `register_*_verifier`
/// calls are rejected, even if no backend has yet been registered.  Intended
/// to be flipped at the end of boot (or before entering user mode) so that
/// nothing reachable from compromised post-boot code can install a hostile
/// verifier.
static OTA_LOCKED: AtomicBool = AtomicBool::new(false);

/// Number of boots remaining for a pending-boot slot before the bootloader
/// must roll back.  Set to [`DEFAULT_TRIES_REMAINING`] by
/// [`mark_pending_boot`], decremented by the bootloader on each boot, and
/// reset to zero by [`confirm_boot_success`] when the new image proves
/// healthy.
static TRIES_REMAINING: AtomicU8 = AtomicU8::new(0);

/// The image SHA-256 captured during the most recent successful
/// [`verify_artifact`] call.  Used by [`stage_candidate`] to re-bind the
/// image bytes presented for partition write against what was actually
/// authenticated, closing the TOCTOU between verify and stage.  Cleared on
/// any failure path that resets `ARTIFACT_VERIFIED`.
struct VerifiedImageHash {
    bytes: [AtomicU8; 32],
}

impl VerifiedImageHash {
    const fn new() -> Self {
        // `AtomicU8::new(0)` is `const fn`, so we can build a fixed-size array
        // of zeroed atomics for static initialisation.
        Self {
            bytes: [
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
                AtomicU8::new(0),
            ],
        }
    }

    fn store_hash(&self, value: &[u8; 32]) {
        for (i, b) in value.iter().enumerate() {
            self.bytes[i].store(*b, Ordering::Release);
        }
    }

    fn load_hash(&self) -> [u8; 32] {
        let mut out = [0u8; 32];
        for (i, slot) in self.bytes.iter().enumerate() {
            out[i] = slot.load(Ordering::Acquire);
        }
        out
    }
}

static VERIFIED_IMAGE_HASH: VerifiedImageHash = VerifiedImageHash::new();

static ACTIVE_SLOT: AtomicU8 = AtomicU8::new(Slot::A as u8);
static CANDIDATE_SLOT: AtomicU8 = AtomicU8::new(Slot::B as u8);
static STAGE: AtomicU8 = AtomicU8::new(OtaStage::Idle as u8);
static ROLLBACK_PENDING: AtomicBool = AtomicBool::new(false);
static ARTIFACT_VERIFIED: AtomicBool = AtomicBool::new(false);
static MIN_ACCEPTED_MANIFEST_VERSION: AtomicU32 = AtomicU32::new(1);
static LAST_CONFIRMED_MANIFEST_VERSION: AtomicU32 = AtomicU32::new(0);
static PENDING_MANIFEST_VERSION: AtomicU32 = AtomicU32::new(0);
static LAST_ERROR: AtomicU8 = AtomicU8::new(OtaError::None as u8);

const OTA_STATE_MAGIC: [u8; 4] = *b"OTA1";
const OTA_STATE_PAYLOAD_BYTES: usize = 40;
pub const PERSISTENT_STATE_BYTES: usize = OTA_STATE_PAYLOAD_BYTES + 32;
const OTA_PERSISTENCE_ACTIVE_KEY_ID: u32 = 0xA501;
const OTA_PERSISTENCE_LEGACY_KEY_IDS: [u32; 2] = [0xB502, 0xC503];
static PERSISTENCE_NONCE_COUNTER: AtomicU32 = AtomicU32::new(1);
static PERSISTENCE_SEQUENCE_COUNTER: AtomicU32 = AtomicU32::new(1);
static LAST_IMPORTED_PERSISTENCE_KEY_ID: AtomicU32 = AtomicU32::new(0);
static PERSISTENCE_MIGRATION_REQUIRED: AtomicBool = AtomicBool::new(false);
static LAST_PERSISTENCE_IMPORT_ERROR: AtomicU8 = AtomicU8::new(PersistenceImportError::None as u8);
static LAST_ACCEPTED_PERSISTENCE_SEQUENCE: AtomicU32 = AtomicU32::new(0);

fn next_persistence_sequence() -> u32 {
    let floor = arch::monotonic::load_counter();
    let raw = u64::from(PERSISTENCE_SEQUENCE_COUNTER.fetch_add(1, Ordering::AcqRel));

    if raw > floor {
        return core::cmp::min(raw, u64::from(u32::MAX)) as u32;
    }

    // Counter is behind the monotonic clock — advance it past the floor with a
    // CAS loop to prevent the TOCTOU race where two concurrent callers both see
    // raw <= floor and then both store different capped values.
    let desired = core::cmp::min(floor.saturating_add(1), u64::from(u32::MAX)) as u32;
    let mut current = PERSISTENCE_SEQUENCE_COUNTER.load(Ordering::Acquire);
    loop {
        if current > desired as u32 {
            // Another core already advanced the counter further.
            return desired;
        }
        match PERSISTENCE_SEQUENCE_COUNTER.compare_exchange(
            current,
            desired,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return desired,
            Err(actual) => current = actual,
        }
    }
}

fn slot_from_u8(value: u8) -> Slot {
    if value == Slot::B as u8 {
        Slot::B
    } else {
        Slot::A
    }
}

fn stage_from_u8(value: u8) -> OtaStage {
    match value {
        1 => OtaStage::Downloading,
        2 => OtaStage::Verifying,
        3 => OtaStage::Staged,
        4 => OtaStage::PendingBoot,
        5 => OtaStage::Confirmed,
        6 => OtaStage::RolledBack,
        7 => OtaStage::Failed,
        _ => OtaStage::Idle,
    }
}

fn error_from_u8(value: u8) -> OtaError {
    match value {
        1 => OtaError::UntrustedKey,
        2 => OtaError::UnsupportedAlgorithm,
        3 => OtaError::RollbackRejected,
        4 => OtaError::DigestMismatch,
        5 => OtaError::SignatureMismatch,
        6 => OtaError::InvalidStage,
        7 => OtaError::CryptoBackendUnavailable,
        8 => OtaError::ImageHashMismatch,
        9 => OtaError::ManifestTooLarge,
        _ => OtaError::None,
    }
}

fn set_error(error: OtaError) {
    LAST_ERROR.store(error as u8, Ordering::Release);
}

fn set_persistence_import_error(error: PersistenceImportError) {
    LAST_PERSISTENCE_IMPORT_ERROR.store(error as u8, Ordering::Release);
}

fn persistence_import_error_from_u8(value: u8) -> PersistenceImportError {
    match value {
        1 => PersistenceImportError::InvalidLength,
        2 => PersistenceImportError::HintedKeyRevoked,
        3 => PersistenceImportError::NoUsableKey,
        4 => PersistenceImportError::TagMismatch,
        5 => PersistenceImportError::BadMagic,
        6 => PersistenceImportError::BadMetadata,
        7 => PersistenceImportError::ReplayDetected,
        _ => PersistenceImportError::None,
    }
}

fn derive_persistence_nonce() -> u64 {
    let seq = PERSISTENCE_NONCE_COUNTER.fetch_add(1, Ordering::AcqRel);
    let min_version = MIN_ACCEPTED_MANIFEST_VERSION.load(Ordering::Acquire);
    let pending = PENDING_MANIFEST_VERSION.load(Ordering::Acquire);

    let mut buf = [0u8; 16];
    buf[..4].copy_from_slice(&seq.to_be_bytes());
    buf[4..8].copy_from_slice(&min_version.to_be_bytes());
    buf[8..12].copy_from_slice(&pending.to_be_bytes());
    buf[12] = ACTIVE_SLOT.load(Ordering::Acquire);
    buf[13] = CANDIDATE_SLOT.load(Ordering::Acquire);
    buf[14] = STAGE.load(Ordering::Acquire);
    buf[15] = LAST_ERROR.load(Ordering::Acquire);
    let digest = sha256(&buf);
    u64::from_be_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ])
}

fn stream_block(key: &[u8; 32], nonce: u64, counter: u32) -> [u8; 32] {
    let mut input = [0u8; 44];
    input[..32].copy_from_slice(key);
    input[32..40].copy_from_slice(&nonce.to_be_bytes());
    input[40..44].copy_from_slice(&counter.to_be_bytes());
    sha256(&input)
}

fn crypt_payload_section(key: &[u8; 32], nonce: u64, payload: &mut [u8]) {
    let mut offset = 0usize;
    let mut counter = 0u32;
    while offset < payload.len() {
        let block = stream_block(key, nonce, counter);
        let take = core::cmp::min(32, payload.len() - offset);
        for index in 0..take {
            payload[offset + index] ^= block[index];
        }
        offset += take;
        counter = counter.wrapping_add(1);
    }
}

fn valid_slot(value: u8) -> bool {
    value == Slot::A as u8 || value == Slot::B as u8
}

fn valid_stage(value: u8) -> bool {
    value <= OtaStage::Failed as u8
}

fn valid_error(value: u8) -> bool {
    value <= OtaError::ManifestTooLarge as u8
}

fn persistence_hmac_key_for_id(key_id: u32) -> Option<security::TrustedKey> {
    // KEYS-6: only OtaStateHmac slots (0xA501 + legacy 0xB502/0xC503).
    security::find_key_for_role(
        security::KeyRole::OtaStateHmac,
        key_id,
        security::KeyAlgorithm::HmacSha256,
    )
}

fn persistence_key_id_hint(input: &[u8]) -> Option<u32> {
    if input.len() < 16 {
        return None;
    }
    Some(u32::from_be_bytes([
        input[12], input[13], input[14], input[15],
    ]))
}

fn verify_persistence_tag_with_key(input: &[u8], key_id: u32) -> bool {
    let Some(key) = persistence_hmac_key_for_id(key_id) else {
        return false;
    };
    let expected_tag = hmac_sha256(&key.material, &input[..OTA_STATE_PAYLOAD_BYTES]);
    let mut found_tag = [0u8; 32];
    found_tag.copy_from_slice(&input[OTA_STATE_PAYLOAD_BYTES..PERSISTENT_STATE_BYTES]);
    constant_time_eq_32(&expected_tag, &found_tag)
}

fn select_persistence_key_for_import(input: &[u8]) -> Result<u32, PersistenceImportError> {
    let hint = persistence_key_id_hint(input);
    if let Some(hinted_key_id) = hint {
        if security::is_key_revoked(hinted_key_id, security::KeyAlgorithm::HmacSha256) {
            return Err(PersistenceImportError::HintedKeyRevoked);
        }
        if verify_persistence_tag_with_key(input, hinted_key_id) {
            return Ok(hinted_key_id);
        }
    }

    if verify_persistence_tag_with_key(input, OTA_PERSISTENCE_ACTIVE_KEY_ID) {
        return Ok(OTA_PERSISTENCE_ACTIVE_KEY_ID);
    }

    for legacy_key_id in OTA_PERSISTENCE_LEGACY_KEY_IDS {
        if Some(legacy_key_id) == hint {
            continue;
        }
        if verify_persistence_tag_with_key(input, legacy_key_id) {
            return Ok(legacy_key_id);
        }
    }

    if hint.is_some() {
        Err(PersistenceImportError::TagMismatch)
    } else {
        Err(PersistenceImportError::NoUsableKey)
    }
}

pub fn init_boot(active: Slot) {
    ACTIVE_SLOT.store(active as u8, Ordering::Release);
    CANDIDATE_SLOT.store(
        if matches!(active, Slot::A) {
            Slot::B as u8
        } else {
            Slot::A as u8
        },
        Ordering::Release,
    );
    STAGE.store(OtaStage::Idle as u8, Ordering::Release);
    ROLLBACK_PENDING.store(false, Ordering::Release);
    ARTIFACT_VERIFIED.store(false, Ordering::Release);
    PENDING_MANIFEST_VERSION.store(0, Ordering::Release);
    TRIES_REMAINING.store(0, Ordering::Release);
    PERSISTENCE_MIGRATION_REQUIRED.store(false, Ordering::Release);
    LAST_IMPORTED_PERSISTENCE_KEY_ID.store(0, Ordering::Release);
    let accepted = arch::monotonic::load_counter();
    let accepted_u32 = core::cmp::min(accepted, u64::from(u32::MAX)) as u32;
    LAST_ACCEPTED_PERSISTENCE_SEQUENCE.store(accepted_u32, Ordering::Release);
    let next_seed = accepted_u32.saturating_add(1);
    PERSISTENCE_SEQUENCE_COUNTER.store(next_seed, Ordering::Release);
    set_persistence_import_error(PersistenceImportError::None);
    set_error(OtaError::None);
}

pub fn begin_update() {
    STAGE.store(OtaStage::Downloading as u8, Ordering::Release);
    ARTIFACT_VERIFIED.store(false, Ordering::Release);
    PENDING_MANIFEST_VERSION.store(0, Ordering::Release);
    set_error(OtaError::None);
}

fn sha256(input: &[u8]) -> [u8; 32] {
    // Delegate to cpufeatures which auto-selects ARM SHA2 NEON extension
    // when available, falling back to software.
    crate::kernel::cpufeatures::sha256(input)
}

fn hmac_sha256(key: &[u8; 32], payload: &[u8]) -> [u8; 32] {
    crate::kernel::cpufeatures::hmac_sha256(key, payload)
}

fn constant_time_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn algorithm_supported(algorithm: SignatureAlgorithm, allow_classical: bool) -> bool {
    // HmacSha256 is intentionally excluded from image-verification algorithms:
    // a verifier in possession of the symmetric key can also forge signatures,
    // turning every fielded device into a signing oracle.  The variant is
    // retained on `SignatureAlgorithm` for the symmetric persistence-tag use
    // case (see `hmac_sha256` calls in import/export_persistent_state) but
    // MUST NOT be accepted for OTA artifact signatures.
    match algorithm {
        SignatureAlgorithm::HybridEd25519MlDsa65 => true,
        SignatureAlgorithm::Ed25519 | SignatureAlgorithm::EcdsaP256 => allow_classical,
        SignatureAlgorithm::HmacSha256 => false,
    }
}

fn to_key_algorithm(algorithm: SignatureAlgorithm) -> security::KeyAlgorithm {
    match algorithm {
        SignatureAlgorithm::HmacSha256 => security::KeyAlgorithm::HmacSha256,
        SignatureAlgorithm::Ed25519 | SignatureAlgorithm::HybridEd25519MlDsa65 => {
            security::KeyAlgorithm::Ed25519
        }
        SignatureAlgorithm::EcdsaP256 => security::KeyAlgorithm::EcdsaP256,
        // PQC-4a: the classical half of the hybrid is looked up like Ed25519;
        // the ML-DSA half goes through the anchor store (verify_pq_half).
    }
}

/// Compute the manifest digest over `manifest_version || payload.len() (BE u64)
/// || payload` using a streaming SHA-256.
///
/// The previous fixed-size 2048-byte buffer silently truncated payloads larger
/// than 2044 bytes, allowing an attacker to append arbitrary trailing bytes to
/// a real manifest without breaking the signed digest.  The length prefix and
/// streaming hash close that hole; manifests above [`MAX_MANIFEST_PAYLOAD`]
/// are rejected by callers before reaching this function.
fn compute_manifest_hash(payload: &[u8], manifest_version: u32) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(manifest_version.to_be_bytes());
    hasher.update((payload.len() as u64).to_be_bytes());
    hasher.update(payload);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Streaming SHA-256 of a complete firmware image.  Used to bind the image
/// bytes to the signed manifest via `image_sha256`.
fn compute_image_hash(image: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(image);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

// `demo_sign_hmac_sha256` was removed.  The previous `pub fn` accepted any
// HMAC key id reachable in the trusted-key registry and produced a valid OTA
// signature, turning every device into a signing oracle for any caller that
// could reach the OTA module.  Production OTA artifacts are signed offline
// with the asymmetric Ed25519/ECDSA-P256 device root keys and must arrive
// pre-signed; there is no on-device signing path.

/// Install the Ed25519 verifier function pointer.
///
/// # Safety
///
/// This function mutates a function-pointer slot consulted by signature
/// verification.  It MUST only be called from boot-time, single-threaded
/// initialisation code (e.g. `crypto_backend::init_crypto_backends`) BEFORE
/// any non-init code is reachable.  Subsequent calls return
/// [`BackendRegistrationError::AlreadyRegistered`] and the slot is
/// permanently latched once [`lock_ota`] is invoked at end of boot.
///
/// Calling this from post-boot code (or after [`lock_ota`]) is rejected at
/// runtime, but the `unsafe` annotation also forces every call site to be
/// audited.
#[allow(dead_code)]
pub unsafe fn register_ed25519_verifier(
    verifier: Ed25519Verifier,
) -> Result<(), BackendRegistrationError> {
    if OTA_LOCKED.load(Ordering::Acquire) {
        return Err(BackendRegistrationError::OtaLocked);
    }
    ED25519_BACKEND_REGISTERED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|_| BackendRegistrationError::AlreadyRegistered)?;
    ED25519_VERIFIER_PTR.store(verifier as usize, Ordering::Release);
    Ok(())
}

/// Install the ECDSA P-256 verifier function pointer.  See
/// [`register_ed25519_verifier`] for the safety contract.
#[allow(dead_code)]
pub unsafe fn register_ecdsa_p256_verifier(
    verifier: EcdsaP256Verifier,
) -> Result<(), BackendRegistrationError> {
    if OTA_LOCKED.load(Ordering::Acquire) {
        return Err(BackendRegistrationError::OtaLocked);
    }
    ECDSA_P256_BACKEND_REGISTERED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|_| BackendRegistrationError::AlreadyRegistered)?;
    ECDSA_P256_VERIFIER_PTR.store(verifier as usize, Ordering::Release);
    Ok(())
}

/// PQC-4a: install the ML-DSA-65 verifier.  Same contract as
/// [`register_ed25519_verifier`].
#[allow(dead_code)]
pub unsafe fn register_mldsa65_verifier(
    verifier: MlDsa65Verifier,
) -> Result<(), BackendRegistrationError> {
    if OTA_LOCKED.load(Ordering::Acquire) {
        return Err(BackendRegistrationError::OtaLocked);
    }
    MLDSA65_BACKEND_REGISTERED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|_| BackendRegistrationError::AlreadyRegistered)?;
    MLDSA65_VERIFIER_PTR.store(verifier as usize, Ordering::Release);
    Ok(())
}

/// Permanently latch the OTA subsystem against further verifier registration.
///
/// Call once near the end of boot, after all backends are installed.
/// Subsequent calls to `register_*_verifier` return
/// [`BackendRegistrationError::OtaLocked`].  This protects against memory
/// corruption (or misuse) installing a hostile verifier post-boot.
pub fn lock_ota() {
    OTA_LOCKED.store(true, Ordering::Release);
}

/// Reports whether [`lock_ota`] has been called.  Exposed for diagnostics.
#[allow(dead_code)]
pub fn ota_locked() -> bool {
    OTA_LOCKED.load(Ordering::Acquire)
}

#[cfg(test)]
pub fn __test_reset_backend_latches() {
    // Test-only helper: reset the registration latches so successive tests
    // can re-register stub verifiers.  Never compiled into the kernel image.
    ED25519_BACKEND_REGISTERED.store(false, Ordering::Release);
    ECDSA_P256_BACKEND_REGISTERED.store(false, Ordering::Release);
    MLDSA65_BACKEND_REGISTERED.store(false, Ordering::Release);
    MLDSA65_VERIFIER_PTR.store(0, Ordering::Release);
    OTA_LOCKED.store(false, Ordering::Release);
    ED25519_VERIFIER_PTR.store(0, Ordering::Release);
    ECDSA_P256_VERIFIER_PTR.store(0, Ordering::Release);
}

/// Test-only helper (OTA-2, 2026-10-10): reset the anti-rollback version
/// floors that `init_boot` deliberately leaves untouched.
///
/// `MIN_ACCEPTED_MANIFEST_VERSION` / `LAST_CONFIRMED_MANIFEST_VERSION` are
/// bumped EXCLUSIVELY by [`confirm_boot_success`] and are supposed to
/// survive a real reboot (they are reloaded from the persisted state blob
/// via [`import_persistent_state`], never reset by [`init_boot`]) — that is
/// the entire point of the anti-rollback floor.  Host tests sharing this
/// process, however, need every scenario to start from the same floor;
/// without this, whichever test happens to confirm the highest version
/// first permanently raises the floor for every test that runs after it in
/// the same binary.  Never compiled into the kernel image.
#[cfg(test)]
pub fn __test_reset_version_floors() {
    MIN_ACCEPTED_MANIFEST_VERSION.store(1, Ordering::Release);
    LAST_CONFIRMED_MANIFEST_VERSION.store(0, Ordering::Release);
}

enum SignatureVerifyResult {
    Match,
    Mismatch,
    BackendUnavailable,
}

fn verify_signature(
    algorithm: SignatureAlgorithm,
    key: &security::TrustedKey,
    manifest_hash: &[u8; 32],
    signature: &[u8; 64],
) -> SignatureVerifyResult {
    match algorithm {
        // Defense in depth: even if `algorithm_supported` is bypassed,
        // refuse symmetric verification of OTA signatures here.
        SignatureAlgorithm::HmacSha256 => SignatureVerifyResult::Mismatch,
        SignatureAlgorithm::Ed25519 | SignatureAlgorithm::HybridEd25519MlDsa65 => {
            let ptr = ED25519_VERIFIER_PTR.load(Ordering::Acquire);
            if ptr == 0 {
                return SignatureVerifyResult::BackendUnavailable;
            }
            let verifier: Ed25519Verifier = unsafe { core::mem::transmute(ptr) };
            if verifier(&key.material, manifest_hash, signature) {
                SignatureVerifyResult::Match
            } else {
                SignatureVerifyResult::Mismatch
            }
        }
        SignatureAlgorithm::EcdsaP256 => {
            let ptr = ECDSA_P256_VERIFIER_PTR.load(Ordering::Acquire);
            if ptr == 0 {
                return SignatureVerifyResult::BackendUnavailable;
            }
            let verifier: EcdsaP256Verifier = unsafe { core::mem::transmute(ptr) };
            if verifier(&key.material, manifest_hash, signature) {
                SignatureVerifyResult::Match
            } else {
                SignatureVerifyResult::Mismatch
            }
        }
    }
}

/// PQC-4a (2026-10-11): the ML-DSA-65 half of a hybrid artifact.  The anchor
/// is looked up role-scoped in the post-quantum store without copying the
/// 1952 bytes; `None` from the store (unprovisioned / revoked / wrong role)
/// is `UntrustedKey`, a missing verifier is `CryptoBackendUnavailable`, and
/// a failed check is `SignatureMismatch` — the same vocabulary as the
/// classical half so the persisted `OtaError` byte needs no new variant.
fn verify_pq_half(artifact: &SignedArtifact<'_>) -> Result<(), OtaError> {
    let Some(sig_bytes) = artifact.pq_signature else {
        return Err(OtaError::SignatureMismatch);
    };
    let Ok(sig) = <&[u8; MLDSA65_SIG_BYTES]>::try_from(sig_bytes) else {
        return Err(OtaError::SignatureMismatch);
    };
    let ptr = MLDSA65_VERIFIER_PTR.load(Ordering::Acquire);
    let verified = security::with_pq_anchor(
        security::KeyRole::OtaVerify,
        artifact.pq_key_id,
        security::KeyAlgorithm::MlDsa65,
        |pk| {
            if ptr == 0 {
                return None;
            }
            let verifier: MlDsa65Verifier = unsafe { core::mem::transmute(ptr) };
            Some(verifier(pk, &artifact.manifest_hash, sig))
        },
    );
    match verified {
        None => Err(OtaError::UntrustedKey),
        Some(None) => Err(OtaError::CryptoBackendUnavailable),
        Some(Some(true)) => Ok(()),
        Some(Some(false)) => Err(OtaError::SignatureMismatch),
    }
}

/// Verify a signed manifest against the actual firmware image bytes.
///
/// Since 2026-12-03 only hybrid Ed25519 + ML-DSA-65 artifacts are accepted by
/// default. `NEXUSAI_OTA_ALLOW_CLASSICAL=1` is an explicit build-time migration
/// override for N-1 deployments; MF1 and MF2 share a non-domain-separated
/// digest, so accepting MF1 would let an attacker strip the ML-DSA half.
///
/// # Image binding (CRITICAL — closes a TOCTOU)
///
/// The manifest carries `image_sha256`; this function recomputes SHA-256 over
/// the supplied `image` and constant-time-compares against it before
/// declaring the artifact verified.  Callers MUST pass the same `image`
/// slice they intend to write to the candidate partition; if the bytes
/// differ between this call and partition write, [`stage_candidate`] will
/// reject the staging request because it re-binds the same image bytes.
///
/// # Manifest payload bound
///
/// Payloads larger than [`MAX_MANIFEST_PAYLOAD`] are rejected outright
/// (`OtaError::ManifestTooLarge`).
// 2026-10-29 (IEC 62304 §5.5.2): `SignedArtifact` is a borrowed-view struct
// over caller-owned image bytes; passing the view by value keeps the
// verification API ownership-explicit.
#[allow(clippy::needless_pass_by_value)]
pub fn verify_artifact(artifact: SignedArtifact<'_>, image: &[u8]) -> bool {
    let allow_classical = matches!(option_env!("NEXUSAI_OTA_ALLOW_CLASSICAL"), Some("1"));
    verify_artifact_with_policy(artifact, image, allow_classical)
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn verify_artifact_with_policy(
    artifact: SignedArtifact<'_>,
    image: &[u8],
    allow_classical: bool,
) -> bool {
    STAGE.store(OtaStage::Verifying as u8, Ordering::Release);

    if artifact.payload.len() > MAX_MANIFEST_PAYLOAD {
        ARTIFACT_VERIFIED.store(false, Ordering::Release);
        STAGE.store(OtaStage::Failed as u8, Ordering::Release);
        set_error(OtaError::ManifestTooLarge);
        return false;
    }

    if !algorithm_supported(artifact.algorithm, allow_classical) {
        ARTIFACT_VERIFIED.store(false, Ordering::Release);
        STAGE.store(OtaStage::Failed as u8, Ordering::Release);
        set_error(OtaError::UnsupportedAlgorithm);
        return false;
    }

    let min_version = MIN_ACCEPTED_MANIFEST_VERSION.load(Ordering::Acquire);
    if artifact.manifest_version < min_version {
        ARTIFACT_VERIFIED.store(false, Ordering::Release);
        STAGE.store(OtaStage::Failed as u8, Ordering::Release);
        set_error(OtaError::RollbackRejected);
        return false;
    }

    let digest = compute_manifest_hash(artifact.payload, artifact.manifest_version);
    if !constant_time_eq_32(&digest, &artifact.manifest_hash) {
        ARTIFACT_VERIFIED.store(false, Ordering::Release);
        STAGE.store(OtaStage::Failed as u8, Ordering::Release);
        set_error(OtaError::DigestMismatch);
        return false;
    }

    let Some(key) =
        // KEYS-6 (2026-09-29, [security-crypto-trust-02]): the artifact names
        // its key_id, so the lookup MUST be role-scoped — otherwise any other
        // Ed25519 slot (pin-manifest, SSH admin, config) could verify an OTA
        // image.
        security::find_key_for_role(
            security::KeyRole::OtaVerify,
            artifact.key_id,
            to_key_algorithm(artifact.algorithm),
        )
    else {
        ARTIFACT_VERIFIED.store(false, Ordering::Release);
        STAGE.store(OtaStage::Failed as u8, Ordering::Release);
        set_error(OtaError::UntrustedKey);
        return false;
    };

    match verify_signature(
        artifact.algorithm,
        &key,
        &artifact.manifest_hash,
        &artifact.signature,
    ) {
        SignatureVerifyResult::Match => {}
        SignatureVerifyResult::Mismatch => {
            ARTIFACT_VERIFIED.store(false, Ordering::Release);
            STAGE.store(OtaStage::Failed as u8, Ordering::Release);
            set_error(OtaError::SignatureMismatch);
            return false;
        }
        SignatureVerifyResult::BackendUnavailable => {
            ARTIFACT_VERIFIED.store(false, Ordering::Release);
            STAGE.store(OtaStage::Failed as u8, Ordering::Release);
            set_error(OtaError::CryptoBackendUnavailable);
            return false;
        }
    }

    // PQC-4a: the hybrid needs BOTH halves — the ML-DSA-65 signature is
    // checked against the anchor store after the classical half passed.
    if matches!(artifact.algorithm, SignatureAlgorithm::HybridEd25519MlDsa65) {
        if let Err(e) = verify_pq_half(&artifact) {
            ARTIFACT_VERIFIED.store(false, Ordering::Release);
            STAGE.store(OtaStage::Failed as u8, Ordering::Release);
            set_error(e);
            return false;
        }
    }

    // The manifest is now provably authentic.  Bind the firmware image bytes
    // to it: recompute SHA-256 over `image` and constant-time-compare against
    // the manifest's `image_sha256`.  Without this step, a verifier that
    // accepts the manifest would happily flash whatever the caller hands to
    // `stage_candidate`, ignoring whether the bytes match what was signed.
    let image_digest = compute_image_hash(image);
    if !constant_time_eq_32(&image_digest, &artifact.image_sha256) {
        ARTIFACT_VERIFIED.store(false, Ordering::Release);
        STAGE.store(OtaStage::Failed as u8, Ordering::Release);
        set_error(OtaError::ImageHashMismatch);
        return false;
    }

    ARTIFACT_VERIFIED.store(true, Ordering::Release);
    PENDING_MANIFEST_VERSION.store(artifact.manifest_version, Ordering::Release);
    // Stash the bound image hash so `stage_candidate` can re-confirm the same
    // bytes on the partition-write path.
    VERIFIED_IMAGE_HASH.store_hash(&artifact.image_sha256);
    set_error(OtaError::None);
    true
}

/// Stage a verified candidate image to the inactive partition.
///
/// Callers MUST pass the same `image` slice they passed to
/// [`verify_artifact`].  This function recomputes the image hash and
/// rejects any mismatch (`OtaError::ImageHashMismatch`), closing the TOCTOU
/// window between manifest verification and partition write.
///
/// The actual partition-write transport is provided by the platform layer
/// (a separate flash-driver doorbell) — this function gates its invocation
/// on a successful image-bytes re-binding and on the verified flag set by
/// [`verify_artifact`].
pub fn stage_candidate(image: &[u8]) -> bool {
    if !ARTIFACT_VERIFIED.load(Ordering::Acquire) {
        STAGE.store(OtaStage::Failed as u8, Ordering::Release);
        set_error(OtaError::InvalidStage);
        return false;
    }
    // Re-bind the image bytes against the hash captured at verification.
    let stored = VERIFIED_IMAGE_HASH.load_hash();
    let image_digest = compute_image_hash(image);
    if !constant_time_eq_32(&image_digest, &stored) {
        // Tampering between verify and stage — fail closed.
        ARTIFACT_VERIFIED.store(false, Ordering::Release);
        STAGE.store(OtaStage::Failed as u8, Ordering::Release);
        set_error(OtaError::ImageHashMismatch);
        return false;
    }
    STAGE.store(OtaStage::Staged as u8, Ordering::Release);
    set_error(OtaError::None);
    true
}

/// Mark the staged candidate as the pending-boot slot.
///
/// # Atomic-switch contract
///
/// Before this call returns, the caller (or the platform glue) MUST persist
/// the result of [`export_persistent_state`] to non-volatile storage and
/// flush it.  A power cut between this call and the next boot must leave the
/// device with `STAGE = PendingBoot` and `tries_remaining > 0` so the
/// bootloader can either honour the new slot or, if it never gets to
/// [`confirm_boot_success`], decrement the counter and roll back.
pub fn mark_pending_boot() -> bool {
    if !matches!(
        stage_from_u8(STAGE.load(Ordering::Acquire)),
        OtaStage::Staged
    ) {
        set_error(OtaError::InvalidStage);
        return false;
    }
    // Arm the bootloader-side rollback counter BEFORE flipping the stage so
    // a power cut here can't leave us pending-boot with no retry budget.
    TRIES_REMAINING.store(DEFAULT_TRIES_REMAINING, Ordering::Release);
    STAGE.store(OtaStage::PendingBoot as u8, Ordering::Release);
    ROLLBACK_PENDING.store(true, Ordering::Release);
    set_error(OtaError::None);
    // Caller MUST persist after this returns.  We expose the blob via
    // `export_persistent_state`; the platform glue is responsible for
    // writing it to flash before allowing the next reboot.
    true
}

/// Confirm the pending-boot slot is healthy.  ONLY this function bumps
/// `MIN_ACCEPTED_MANIFEST_VERSION` and `LAST_CONFIRMED_MANIFEST_VERSION`,
/// and only AFTER the active-slot flip has been ordered with a release.
///
/// # Atomic-switch contract
///
/// The caller MUST persist [`export_persistent_state`] before returning
/// control to a context that could reboot.  The function itself orders all
/// stores so that a partial observer either sees the previous active slot
/// (and stale version counters) or the new active slot together with the
/// new version counters — never the new slot with stale floors.
pub fn confirm_boot_success() -> bool {
    if !matches!(
        stage_from_u8(STAGE.load(Ordering::Acquire)),
        OtaStage::PendingBoot
    ) {
        set_error(OtaError::InvalidStage);
        return false;
    }
    let pending = PENDING_MANIFEST_VERSION.load(Ordering::Acquire);

    // Bump the version floors FIRST.  If we crash between here and the slot
    // flip, the next boot still rolls back to the old slot but enforces the
    // new minimum version on subsequent updates — strictly safer than the
    // reverse order, which could leave the new slot active with stale
    // anti-rollback floors.
    if pending > 0 {
        LAST_CONFIRMED_MANIFEST_VERSION.store(pending, Ordering::Release);
        MIN_ACCEPTED_MANIFEST_VERSION.store(pending, Ordering::Release);
    }

    // Now flip the active slot.  Use a release fence pairing so any reader
    // that observes the new ACTIVE_SLOT also observes the version bumps.
    let candidate = CANDIDATE_SLOT.load(Ordering::Acquire);
    ACTIVE_SLOT.store(candidate, Ordering::Release);
    let new_candidate = if candidate == Slot::A as u8 {
        Slot::B
    } else {
        Slot::A
    };
    CANDIDATE_SLOT.store(new_candidate as u8, Ordering::Release);
    STAGE.store(OtaStage::Confirmed as u8, Ordering::Release);
    ROLLBACK_PENDING.store(false, Ordering::Release);
    ARTIFACT_VERIFIED.store(false, Ordering::Release);
    TRIES_REMAINING.store(0, Ordering::Release);
    PENDING_MANIFEST_VERSION.store(0, Ordering::Release);
    set_error(OtaError::None);
    // Caller MUST persist after this returns; otherwise a power cut leaves
    // the new active slot in RAM but the persistent blob still showing the
    // old slot, and the bootloader will roll back on next boot.
    true
}

/// Reports the bootloader-side rollback retry budget for the pending-boot
/// slot.  Reset to [`DEFAULT_TRIES_REMAINING`] by [`mark_pending_boot`] and
/// cleared by [`confirm_boot_success`].  The bootloader is expected to call
/// [`decrement_tries_remaining`] on each boot until either the kernel calls
/// [`confirm_boot_success`] or the counter underflows, at which point the
/// bootloader MUST roll back to the previous active slot.
#[allow(dead_code)]
pub fn tries_remaining() -> u8 {
    TRIES_REMAINING.load(Ordering::Acquire)
}

/// Decrement the boot-attempt counter.  Returns the new value.  Saturates
/// at zero — once it reaches zero the bootloader is responsible for rolling
/// back the active slot.  Intended to be called by the boot path before
/// jumping into the new image.
#[allow(dead_code)]
pub fn decrement_tries_remaining() -> u8 {
    let mut current = TRIES_REMAINING.load(Ordering::Acquire);
    loop {
        if current == 0 {
            return 0;
        }
        match TRIES_REMAINING.compare_exchange(
            current,
            current - 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return current - 1,
            Err(actual) => current = actual,
        }
    }
}

#[allow(dead_code)]
pub fn trigger_rollback() {
    settle_pending_into(OtaStage::RolledBack);
}

/// Leave `PendingBoot`-related bookkeeping in the "nothing armed" state
/// and set `stage`. Shared by [`trigger_rollback`], [`cancel_pending_boot`]
/// and [`adopt_boot_verdict`]'s `Adopted` arm so the three exits from
/// "a candidate is pending" can't drift apart field by field. Never touches
/// the slots or the anti-rollback floors. Callers own those.
fn settle_pending_into(stage: OtaStage) {
    STAGE.store(stage as u8, Ordering::Release);
    ROLLBACK_PENDING.store(false, Ordering::Release);
    ARTIFACT_VERIFIED.store(false, Ordering::Release);
    PENDING_MANIFEST_VERSION.store(0, Ordering::Release);
    TRIES_REMAINING.store(0, Ordering::Release);
    set_error(OtaError::None);
}

/// Cancel a `PendingBoot` that can never be confirmed, without confirming
/// or rolling back anything, and without touching the floor. The stage
/// becomes `Failed` (the last update attempt did not take effect). Returns
/// `true` when there was a pending boot to cancel (the caller must then
/// persist), `false` (no-op) otherwise.
///
/// C2 (final whole-branch review, 2026-10-10): before this existed,
/// `StagedNotArmed` (a power cut between persisting `PendingBoot` and the
/// BCB stage write, or a `DeliverError::BcbWriteFailed`) and a `NotChosen`
/// that never clears (plain QEMU with no first stage, or a pre-OTA-3
/// skeleton that cannot decode a v2 BCB) were report-only. `STAGE`
/// stayed `PendingBoot` in `/ota/state.bin` forever, and `/ota/state.bin`
/// survives a full reflash. Every boot reached the same verdict, and every
/// `ota install` / `ota fetch` was refused by `deliver()`'s
/// one-unconfirmed-candidate gate (`ota_doorbell_gate::check_agreement`).
/// The only way out was `format fs CONFIRM`. Design D2 always specified
/// "Effect: cancel" for `StagedNotArmed`. This is that cancel.
pub fn cancel_pending_boot() -> bool {
    if !matches!(
        stage_from_u8(STAGE.load(Ordering::Acquire)),
        OtaStage::PendingBoot
    ) {
        return false;
    }
    settle_pending_into(OtaStage::Failed);
    true
}

/// Set the active slot to `active` and the candidate slot to the OTHER one,
/// exactly as [`init_boot`] does. The two must never be equal:
/// `deliver()` stages into `CANDIDATE_SLOT`, and the BCB's `try_stage`
/// refuses a candidate equal to the active slot. That refusal is permanent
/// if the kernel state that produced it is persisted (C2).
fn set_active_slot(active: u8) {
    let active = slot_from_u8(active);
    ACTIVE_SLOT.store(active as u8, Ordering::Release);
    let candidate = if matches!(active, Slot::A) {
        Slot::B
    } else {
        Slot::A
    };
    CANDIDATE_SLOT.store(candidate as u8, Ordering::Release);
}

/// Monotonically raise the anti-rollback floor to at least `new_floor`,
/// never lowering it. Used by [`adopt_boot_verdict`]'s `Adopted` arm when
/// the BCB reports a confirmed version the kernel's own (lost, replayed, or
/// stale) persisted floor hasn't caught up to yet. CAS-loop idiom matches
/// [`decrement_tries_remaining`].
pub fn raise_floor(new_floor: u32) {
    let mut current = MIN_ACCEPTED_MANIFEST_VERSION.load(Ordering::Acquire);
    loop {
        if new_floor <= current {
            return;
        }
        match MIN_ACCEPTED_MANIFEST_VERSION.compare_exchange(
            current,
            new_floor,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return,
            Err(actual) => current = actual,
        }
    }
}

/// Whether the boot sequence may run a confirm path this boot after
/// consulting a `BootVerdict` (OTA-4a/4b, OTA-5b).
///
/// `ConfirmAsBefore` covers exactly two verdicts. `Probation`: the BCB
/// independently agrees a probationary boot of this exact candidate is
/// under way, so `main.rs` starts the health gate
/// (`ota_probation::start`), which confirms only once the required
/// criteria hold for the stable window. `NoMedium`: no BCB exists to
/// disagree with (legacy disk-less QEMU), so `main.rs` confirms
/// immediately through `ota_doorbell::confirm_pending_boot()`, as it always
/// has. Every other verdict means the kernel's belief that it is
/// mid-probation is unconfirmed or contradicted by the BCB, so confirming
/// would at best be a no-op race and at worst promote a candidate the BCB
/// never armed (`BlockConfirm`).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum AdoptAction {
    /// `Probation` (health-gated confirm) or `NoMedium` (immediate
    /// confirm).
    ConfirmAsBefore,
    /// No confirm path runs this boot.
    BlockConfirm,
}

/// What [`adopt_boot_verdict`] did.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct AdoptOutcome {
    pub action: AdoptAction,
    /// True when this module's state was mutated. The caller must then
    /// persist [`export_persistent_state`] before anything that can reboot.
    /// The same atomic-switch contract applies as for every other
    /// transition.
    pub state_changed: bool,
}

/// Apply a `BootVerdict`'s (OTA-4a) effects to this module's state and
/// report whether the boot sequence may run a confirm path this boot.
///
/// - `RolledBack`: the staged candidate did not survive (tries exhausted,
///   a handoff fallback, or the BCB already cleared pending). Mirrors that
///   into this state machine via [`trigger_rollback`]. The floor is never
///   raised on this path, so the abandoned candidate's version stays
///   rejectable on a retry.
/// - `Adopted`: the kernel's own view (missing, replayed or stale)
///   disagreed with the BCB, which is the source of truth for slot
///   identity (`ota_boot_reconcile` module header). Adopts the BCB: raises
///   the floor monotonically via [`raise_floor`] and sets active = the
///   BCB's active slot and candidate = the other slot (C2, final
///   whole-branch review, 2026-10-10). Before that fix this arm set only
///   `ACTIVE_SLOT`. Take a kernel-only fast-flash after a confirmed OTA to
///   slot B: the BCB is reset to slot A, but the kernel state still says
///   active=B, candidate=A. The kernel was left active=A, candidate=A.
///   `deliver()` then staged into A, the BCB's `try_stage` refused it
///   (candidate == active), and that state was persisted. Every later
///   `ota install`/`ota fetch` failed with `StateDiverged`.
///   `reconcile()` yields `Adopted` only when the BCB has nothing pending,
///   so a stale kernel `PendingBoot` is settled here too. It settles to
///   `Confirmed` when the BCB promoted exactly the kernel's candidate (a
///   confirm whose kernel-side record was lost), otherwise to `Idle`.
/// - `StagedNotArmed`, `NotChosen`, `BcbInvalid`: [`cancel_pending_boot`]
///   (C2). None of these can ever reach a confirm. Before the fix they were
///   report-only and left `PendingBoot` persisted forever.
///   `StagedNotArmed` is design D2's "power cut between persist and BCB
///   write: cancel". A `NotChosen` that persists across boots means no
///   first stage will ever run `choose()` on this BCB (plain QEMU, or a
///   pre-OTA-3 skeleton). The one transient `NotChosen`, an OTA-4a+
///   skeleton whose own BCB writeback failed this boot, also cancels. The
///   candidate then runs unconfirmed (`PendingUnknownToKernel`) until the
///   skeleton rolls it back. That is a safe loss of one update, against a
///   permanently wedged OTA path. `BcbInvalid` (both BCB copies
///   unreadable) cannot reach a confirm either. The next `deliver()`
///   rebuilds the BCB from `BootControlBlock::initial()`, the same slot-A
///   fallback the skeleton boots with an unreadable BCB.
/// - `Probation`, `NoMedium`: no mutation. `ConfirmAsBefore`, see
///   [`AdoptAction`].
/// - `Normal`, `PendingUnknownToKernel`: no mutation, and the kernel is
///   not `PendingBoot` on either by construction of `reconcile()`.
// 2026-10-29 (IEC 62304 §5.5.2): `verdict` stays a shared borrow — the
// `adopt_boot_verdict` signature is part of the load-bearing OTA-4b
// reconciliation contract documented above; the 8-byte by-value micro-win
// is not worth drifting the contract.
#[allow(clippy::trivially_copy_pass_by_ref)]
pub fn adopt_boot_verdict(
    verdict: &crate::kernel::ota_boot_reconcile::BootVerdict,
) -> AdoptOutcome {
    use crate::kernel::ota_boot_reconcile::BootVerdict;
    match verdict {
        BootVerdict::RolledBack { .. } => {
            trigger_rollback();
            AdoptOutcome {
                action: AdoptAction::BlockConfirm,
                state_changed: true,
            }
        }
        BootVerdict::Adopted { active, floor } => {
            raise_floor(*floor);
            let was_pending = matches!(
                stage_from_u8(STAGE.load(Ordering::Acquire)),
                OtaStage::PendingBoot
            );
            let promoted_candidate =
                was_pending && CANDIDATE_SLOT.load(Ordering::Acquire) == *active;
            set_active_slot(*active);
            if was_pending {
                settle_pending_into(if promoted_candidate {
                    OtaStage::Confirmed
                } else {
                    OtaStage::Idle
                });
            }
            AdoptOutcome {
                action: AdoptAction::BlockConfirm,
                state_changed: true,
            }
        }
        BootVerdict::StagedNotArmed | BootVerdict::NotChosen | BootVerdict::BcbInvalid => {
            AdoptOutcome {
                action: AdoptAction::BlockConfirm,
                state_changed: cancel_pending_boot(),
            }
        }
        BootVerdict::Probation { .. } | BootVerdict::NoMedium => AdoptOutcome {
            action: AdoptAction::ConfirmAsBefore,
            state_changed: false,
        },
        BootVerdict::Normal | BootVerdict::PendingUnknownToKernel => AdoptOutcome {
            action: AdoptAction::BlockConfirm,
            state_changed: false,
        },
    }
}

#[allow(dead_code)]
pub fn mark_failed() {
    STAGE.store(OtaStage::Failed as u8, Ordering::Release);
    ARTIFACT_VERIFIED.store(false, Ordering::Release);
    PENDING_MANIFEST_VERSION.store(0, Ordering::Release);
    TRIES_REMAINING.store(0, Ordering::Release);
    set_error(OtaError::InvalidStage);
}

pub fn snapshot() -> OtaSnapshot {
    OtaSnapshot {
        active_slot: slot_from_u8(ACTIVE_SLOT.load(Ordering::Acquire)),
        candidate_slot: slot_from_u8(CANDIDATE_SLOT.load(Ordering::Acquire)),
        stage: stage_from_u8(STAGE.load(Ordering::Acquire)),
        rollback_pending: ROLLBACK_PENDING.load(Ordering::Acquire),
        artifact_verified: ARTIFACT_VERIFIED.load(Ordering::Acquire),
        min_accepted_manifest_version: MIN_ACCEPTED_MANIFEST_VERSION.load(Ordering::Acquire),
        last_confirmed_manifest_version: LAST_CONFIRMED_MANIFEST_VERSION.load(Ordering::Acquire),
        last_error: error_from_u8(LAST_ERROR.load(Ordering::Acquire)),
        pending_manifest_version: PENDING_MANIFEST_VERSION.load(Ordering::Acquire),
    }
}

pub fn export_persistent_state() -> [u8; PERSISTENT_STATE_BYTES] {
    let mut out = [0u8; PERSISTENT_STATE_BYTES];
    out[..4].copy_from_slice(&OTA_STATE_MAGIC);
    let nonce = derive_persistence_nonce();
    out[4..12].copy_from_slice(&nonce.to_be_bytes());
    out[12..16].copy_from_slice(&OTA_PERSISTENCE_ACTIVE_KEY_ID.to_be_bytes());

    out[16] = ACTIVE_SLOT.load(Ordering::Acquire);
    out[17] = CANDIDATE_SLOT.load(Ordering::Acquire);
    out[18] = STAGE.load(Ordering::Acquire);
    out[19] = LAST_ERROR.load(Ordering::Acquire);
    out[20] = u8::from(ROLLBACK_PENDING.load(Ordering::Acquire));
    out[21] = u8::from(ARTIFACT_VERIFIED.load(Ordering::Acquire));
    out[22..26].copy_from_slice(
        &MIN_ACCEPTED_MANIFEST_VERSION
            .load(Ordering::Acquire)
            .to_be_bytes(),
    );
    out[26..30].copy_from_slice(
        &LAST_CONFIRMED_MANIFEST_VERSION
            .load(Ordering::Acquire)
            .to_be_bytes(),
    );
    out[30..34].copy_from_slice(
        &PENDING_MANIFEST_VERSION
            .load(Ordering::Acquire)
            .to_be_bytes(),
    );
    let persistence_sequence = next_persistence_sequence();
    out[34..38].copy_from_slice(&persistence_sequence.to_be_bytes());
    out[38..40].copy_from_slice(&3u16.to_be_bytes());

    if let Some(key) = persistence_hmac_key_for_id(OTA_PERSISTENCE_ACTIVE_KEY_ID) {
        crypt_payload_section(&key.material, nonce, &mut out[16..OTA_STATE_PAYLOAD_BYTES]);
        let tag = hmac_sha256(&key.material, &out[..OTA_STATE_PAYLOAD_BYTES]);
        out[OTA_STATE_PAYLOAD_BYTES..PERSISTENT_STATE_BYTES].copy_from_slice(&tag);
    }
    PERSISTENCE_MIGRATION_REQUIRED.store(false, Ordering::Release);
    LAST_IMPORTED_PERSISTENCE_KEY_ID.store(OTA_PERSISTENCE_ACTIVE_KEY_ID, Ordering::Release);
    LAST_ACCEPTED_PERSISTENCE_SEQUENCE.store(persistence_sequence, Ordering::Release);
    let _ = arch::monotonic::ensure_at_least(u64::from(persistence_sequence));
    set_persistence_import_error(PersistenceImportError::None);
    out
}

pub fn import_persistent_state(input: &[u8]) -> bool {
    if input.len() < PERSISTENT_STATE_BYTES {
        set_persistence_import_error(PersistenceImportError::InvalidLength);
        return false;
    }
    let import_key_id = match select_persistence_key_for_import(input) {
        Ok(key_id) => key_id,
        Err(error) => {
            set_persistence_import_error(error);
            return false;
        }
    };
    let Some(key) = persistence_hmac_key_for_id(import_key_id) else {
        set_persistence_import_error(PersistenceImportError::NoUsableKey);
        return false;
    };

    if input[..4] != OTA_STATE_MAGIC {
        set_persistence_import_error(PersistenceImportError::BadMagic);
        return false;
    }

    let nonce = u64::from_be_bytes([
        input[4], input[5], input[6], input[7], input[8], input[9], input[10], input[11],
    ]);
    let mut decrypted = [0u8; OTA_STATE_PAYLOAD_BYTES - 16];
    decrypted.copy_from_slice(&input[16..OTA_STATE_PAYLOAD_BYTES]);
    crypt_payload_section(&key.material, nonce, &mut decrypted);

    let active = decrypted[0];
    let candidate = decrypted[1];
    let stage = decrypted[2];
    let last_error = decrypted[3];
    let rollback_pending = decrypted[4];
    let artifact_verified = decrypted[5];

    if !valid_slot(active)
        || !valid_slot(candidate)
        || !valid_stage(stage)
        || !valid_error(last_error)
    {
        set_persistence_import_error(PersistenceImportError::BadMetadata);
        return false;
    }
    if rollback_pending > 1 || artifact_verified > 1 {
        set_persistence_import_error(PersistenceImportError::BadMetadata);
        return false;
    }

    let min_version = u32::from_be_bytes([decrypted[6], decrypted[7], decrypted[8], decrypted[9]]);
    let last_confirmed =
        u32::from_be_bytes([decrypted[10], decrypted[11], decrypted[12], decrypted[13]]);
    let pending = u32::from_be_bytes([decrypted[14], decrypted[15], decrypted[16], decrypted[17]]);
    let persistence_sequence =
        u32::from_be_bytes([decrypted[18], decrypted[19], decrypted[20], decrypted[21]]);
    let format_version = u16::from_be_bytes([decrypted[22], decrypted[23]]);
    // OTA-13 (2026-10-10): this is a hard equality check with no migration
    // path today — any format_version other than exactly 3, including a
    // future 4, is rejected and the importing kernel falls back to
    // compiled-in defaults. Registered gap, not a design choice to copy:
    // see docs/architecture/persisted-formats.md (entry #1) for the full
    // registry and the N-1 compatibility rule this codebase commits to for
    // the next bump of this blob: whenever format_version is next
    // incremented (3 -> 4), this reader must still accept format_version
    // == 3 under its pre-bump field layout (defaulting whatever new v4
    // field(s) are introduced), or the change must document here and in
    // the registry a specific reason N-1 cannot be read and what graceful
    // degradation is substituted instead of outright rejection. The write
    // side of any such migration belongs in `ota_probation::on_confirmed`
    // — never here, and never during probation, because a rollback
    // mid-probation must still find a blob the OLD kernel can read. The
    // BCB (`boot/rk3588-skeleton/src/bootctl.rs::decode`) and the
    // measured-boot handoff (`boot/rk3588-skeleton/src/measurement.rs::decode`)
    // already implement this discipline for their own formats and are the
    // model to follow when this blob's v4 is actually built.
    if format_version != 3 {
        set_persistence_import_error(PersistenceImportError::BadMetadata);
        return false;
    }

    let last_seq = LAST_ACCEPTED_PERSISTENCE_SEQUENCE.load(Ordering::Acquire);
    if persistence_sequence < last_seq {
        set_persistence_import_error(PersistenceImportError::ReplayDetected);
        return false;
    }
    let hardware_last = arch::monotonic::load_counter();
    if u64::from(persistence_sequence) < hardware_last {
        set_persistence_import_error(PersistenceImportError::ReplayDetected);
        return false;
    }

    ACTIVE_SLOT.store(active, Ordering::Release);
    CANDIDATE_SLOT.store(candidate, Ordering::Release);
    STAGE.store(stage, Ordering::Release);
    LAST_ERROR.store(last_error, Ordering::Release);
    ROLLBACK_PENDING.store(rollback_pending != 0, Ordering::Release);
    ARTIFACT_VERIFIED.store(artifact_verified != 0, Ordering::Release);
    MIN_ACCEPTED_MANIFEST_VERSION.store(min_version, Ordering::Release);
    LAST_CONFIRMED_MANIFEST_VERSION.store(last_confirmed, Ordering::Release);
    PENDING_MANIFEST_VERSION.store(pending, Ordering::Release);
    let _ = arch::monotonic::ensure_at_least(u64::from(persistence_sequence));
    LAST_ACCEPTED_PERSISTENCE_SEQUENCE.store(persistence_sequence, Ordering::Release);
    PERSISTENCE_SEQUENCE_COUNTER.store(persistence_sequence.wrapping_add(1), Ordering::Release);
    LAST_IMPORTED_PERSISTENCE_KEY_ID.store(import_key_id, Ordering::Release);
    PERSISTENCE_MIGRATION_REQUIRED.store(
        import_key_id != OTA_PERSISTENCE_ACTIVE_KEY_ID,
        Ordering::Release,
    );
    set_persistence_import_error(PersistenceImportError::None);
    true
}

pub fn persistence_migration_required() -> bool {
    PERSISTENCE_MIGRATION_REQUIRED.load(Ordering::Acquire)
}

#[allow(dead_code)]
pub fn last_imported_persistence_key_id() -> u32 {
    LAST_IMPORTED_PERSISTENCE_KEY_ID.load(Ordering::Acquire)
}

pub fn last_persistence_import_error() -> PersistenceImportError {
    persistence_import_error_from_u8(LAST_PERSISTENCE_IMPORT_ERROR.load(Ordering::Acquire))
}

pub fn last_accepted_persistence_sequence() -> u32 {
    LAST_ACCEPTED_PERSISTENCE_SEQUENCE.load(Ordering::Acquire)
}
