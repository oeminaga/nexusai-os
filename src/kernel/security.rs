//! Trusted-key registry with per-role slots — contract C-KEYROLES.
//!
//! KEYS-6 (2026-09-29 gap review [security-crypto-trust-02]): one 32-byte slot
//! (0xD604) used to be simultaneously the OTA Ed25519 PUBLIC verify key
//! (main.rs provisioned it from `NEXUSAI_OTA_TRUSTED_PUBKEY`, a committed test
//! fixture in `make test-ota-delivery`), the TLS server's PRIVATE
//! `CertificateVerify` seed (tls.rs), the pin-manifest verifier (`tls_pinfile.rs`
//! derived a verifying key from it as if it were a seed) and the SSH policy
//! HMAC key (ssh.rs) — and the TLS fallback certificate put those bytes on the
//! wire.  Every lookup now names a `KeyRole` and a slot answers only for its own
//! role, so a key provisioned for one purpose can never be consumed by
//! another.  Private signing keys are NOT stored here at all: the TLS server
//! identity lives in `device_identity.rs` (KEYS-5).
//!
//! Slots ship all-zero (fail closed) and are provisioned during boot, before
//! `lock_registry()`; afterwards nothing can install or replace a key (only
//! revoke).  Production material arrives via the RFC 0002 Phase 5 OTP
//! ceremony (`docs/compliance/KEY_CEREMONY.md`, ROT workstream); the build-env
//! path in main.rs is DEV/TEST only.  Slot map: `docs/security/KEY_ROLES.md`.
//! Controls: IEC 81001-5-1 §5.4.5, SOC 2 CC6.1, ISO 27001 A.8.24, UCF KEY-002.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
use sha2::{Digest, Sha256};

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum KeyAlgorithm {
    HmacSha256 = 0,
    Ed25519 = 1,
    EcdsaP256 = 2,
    /// PQC-4a (2026-10-11): FIPS 204 ML-DSA-65 — 1952-byte public keys live
    /// in the anchor store (`PqAnchor`), never in a 32-byte `TrustedKey` slot.
    MlDsa65 = 3,
}

impl KeyAlgorithm {
    pub const fn label(self) -> &'static str {
        match self {
            Self::HmacSha256 => "hmac-sha256",
            Self::Ed25519 => "ed25519",
            Self::EcdsaP256 => "ecdsa-p256",
            Self::MlDsa65 => "ml-dsa-65",
        }
    }
}

/// What a key is FOR.  The discriminant doubles as the role tag inside
/// signed-config records (`signed_conf_format.rs`) — never renumber.
#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum KeyRole {
    OtaVerify = 1,
    OtaStateHmac = 2,
    PinManifestVerify = 3,
    SshAdminPubkey = 4,
    SshPolicyHmac = 5,
    ConfigVerify = 6,
    MiotCaVerify = 7,
    /// Private key; held by `device_identity.rs`, never in this registry.
    TlsServerIdentity = 8,
    NetPolicyVerify = 9,
    SandboxManifestVerify = 10,
    /// The site's management profiles (`nxmdm 2`, 2026-12-25), nothing else.
    ManagementVerify = 11,
    /// The key the site changes to next.  A slot of its own, but a signature
    /// names it as [`Self::ManagementVerify`]: see `signature_tag`.
    ManagementVerifyNext = 12,
}

impl KeyRole {
    pub const fn label(self) -> &'static str {
        match self {
            Self::OtaVerify => "ota-verify",
            Self::OtaStateHmac => "ota-state-hmac",
            Self::PinManifestVerify => "pin-manifest-verify",
            Self::SshAdminPubkey => "ssh-admin-pubkey",
            Self::SshPolicyHmac => "ssh-policy-hmac",
            Self::ConfigVerify => "config-verify",
            Self::MiotCaVerify => "miot-ca-verify",
            Self::TlsServerIdentity => "tls-server-identity",
            Self::NetPolicyVerify => "net-policy-verify",
            Self::SandboxManifestVerify => "sandbox-manifest-verify",
            Self::ManagementVerify => "management-verify",
            Self::ManagementVerifyNext => "management-verify-next",
        }
    }

    /// Public verification material — safe to fingerprint on the console.
    pub const fn holds_public_material(self) -> bool {
        matches!(
            self,
            Self::OtaVerify
                | Self::PinManifestVerify
                | Self::SshAdminPubkey
                | Self::ConfigVerify
                | Self::MiotCaVerify
                | Self::NetPolicyVerify
                | Self::SandboxManifestVerify
                | Self::ManagementVerify
                | Self::ManagementVerifyNext
        )
    }

    /// Roles allowed to verify detached signed-config records (C-SIGNEDCONF).
    pub const fn signs_config_files(self) -> bool {
        matches!(
            self,
            Self::PinManifestVerify
                | Self::ConfigVerify
                | Self::ManagementVerify
                | Self::ManagementVerifyNext
        )
    }

    /// The role byte inside a detached signature.  A site signs with one role
    /// name, whichever of its two keys the image holds as current.
    pub const fn signature_tag(self) -> u8 {
        match self {
            Self::ManagementVerifyNext => Self::ManagementVerify as u8,
            role => role as u8,
        }
    }

    /// Where to look when this role's own key does not verify a file.
    pub const fn successor(self) -> Option<Self> {
        match self {
            Self::ManagementVerify => Some(Self::ManagementVerifyNext),
            _ => None,
        }
    }

    /// ML-DSA-65 anchor assigned to this role, when the role signs artifacts.
    pub const fn pq_anchor_slot(self) -> Option<u32> {
        match self {
            Self::OtaVerify => Some(SLOT_OTA_VERIFY_MLDSA65),
            Self::PinManifestVerify => Some(SLOT_PIN_MANIFEST_VERIFY_MLDSA65),
            Self::ConfigVerify => Some(SLOT_CONFIG_VERIFY_MLDSA65),
            Self::MiotCaVerify => Some(SLOT_MIOT_CA_VERIFY_MLDSA65),
            Self::NetPolicyVerify => Some(SLOT_NET_POLICY_VERIFY_MLDSA65),
            Self::SandboxManifestVerify => Some(SLOT_SANDBOX_MANIFEST_VERIFY_MLDSA65),
            Self::SshAdminPubkey => Some(SLOT_SSH_ADMIN_PUBKEY_MLDSA65),
            Self::ManagementVerify => Some(SLOT_MANAGEMENT_VERIFY_MLDSA65),
            Self::ManagementVerifyNext => Some(SLOT_MANAGEMENT_VERIFY_NEXT_MLDSA65),
            _ => None,
        }
    }
}

pub const SLOT_OTA_STATE_HMAC: u32 = 0xA501;
pub const SLOT_OTA_STATE_HMAC_LEGACY_B: u32 = 0xB502;
pub const SLOT_OTA_STATE_HMAC_LEGACY_C: u32 = 0xC503;
pub const SLOT_SSH_POLICY_HMAC: u32 = 0xA510;
pub const SLOT_OTA_VERIFY_ED25519: u32 = 0xD604;
pub const SLOT_PIN_MANIFEST_VERIFY: u32 = 0xD605;
pub const SLOT_SSH_ADMIN_PUBKEY: u32 = 0xD606;
pub const SLOT_CONFIG_VERIFY: u32 = 0xD607;
pub const SLOT_MIOT_CA_VERIFY: u32 = 0xD608;
pub const SLOT_MANAGEMENT_VERIFY: u32 = 0xD609;
pub const SLOT_MANAGEMENT_VERIFY_NEXT: u32 = 0xD60A;
pub const SLOT_OTA_VERIFY_P256: u32 = 0xE705;
pub const SLOT_COUNT: usize = 12;

/// FIPS 204 ML-DSA-65 public key size.
pub const MLDSA65_PUBKEY_BYTES: usize = 1952;
pub const SLOT_OTA_VERIFY_MLDSA65: u32 = 0xF706;
pub const SLOT_PIN_MANIFEST_VERIFY_MLDSA65: u32 = 0xF707;
pub const SLOT_CONFIG_VERIFY_MLDSA65: u32 = 0xF708;
pub const SLOT_MIOT_CA_VERIFY_MLDSA65: u32 = 0xF709;
pub const SLOT_NET_POLICY_VERIFY_MLDSA65: u32 = 0xF70A;
pub const SLOT_SANDBOX_MANIFEST_VERIFY_MLDSA65: u32 = 0xF70B;
pub const SLOT_SSH_ADMIN_PUBKEY_MLDSA65: u32 = 0xF70C;
pub const SLOT_MANAGEMENT_VERIFY_MLDSA65: u32 = 0xF70D;
pub const SLOT_MANAGEMENT_VERIFY_NEXT_MLDSA65: u32 = 0xF70E;
/// Large-key anchors (post-quantum public keys) beside the 32-byte slots.
pub const PQ_ANCHOR_COUNT: usize = 9;
/// `registry_status()` rows: the 32-byte slots followed by the anchors.
pub const REGISTRY_STATUS_COUNT: usize = SLOT_COUNT + PQ_ANCHOR_COUNT;

#[derive(Copy, Clone)]
pub struct TrustedKey {
    pub key_id: u32,
    pub algorithm: KeyAlgorithm,
    pub role: KeyRole,
    pub material: [u8; 32],
}

impl TrustedKey {
    const fn empty(key_id: u32, algorithm: KeyAlgorithm, role: KeyRole) -> Self {
        Self {
            key_id,
            algorithm,
            role,
            material: [0u8; 32],
        }
    }
}

/// PQC-4a (2026-10-11): a trust anchor too large for `TrustedKey`.  Shares
/// the registry lock, the boot-time `locked` latch and the revocation
/// bitmask (anchor `i` is bit `SLOT_COUNT + i`); lookups hand out a
/// reference inside the lock instead of copying 1952 bytes.
pub struct PqAnchor {
    pub key_id: u32,
    pub algorithm: KeyAlgorithm,
    pub role: KeyRole,
    material: [u8; MLDSA65_PUBKEY_BYTES],
}

impl PqAnchor {
    const fn empty(key_id: u32, algorithm: KeyAlgorithm, role: KeyRole) -> Self {
        Self {
            key_id,
            algorithm,
            role,
            material: [0u8; MLDSA65_PUBKEY_BYTES],
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ProvisionError {
    Locked,
    UnknownSlot,
    RoleMismatch,
    NotARegistryRole,
    BadLength,
    AllZero,
}

/// Console-safe view of one slot (never contains material).
#[derive(Copy, Clone, Debug)]
pub struct SlotStatus {
    pub key_id: u32,
    pub algorithm: KeyAlgorithm,
    pub role: KeyRole,
    pub provisioned: bool,
    pub revoked: bool,
    /// First 4 bytes of SHA-256(material), public roles only.
    pub public_fingerprint: Option<[u8; 4]>,
}

fn material_nonzero(m: &[u8]) -> bool {
    // fold, not any(): no early exit on the first non-zero byte.
    m.iter().fold(0u8, |acc, &b| acc | b) != 0
}

pub struct KeyRegistry {
    slots: [TrustedKey; SLOT_COUNT],
    /// PQC-4a: post-quantum anchors; revocation bits start at `SLOT_COUNT`.
    pq: [PqAnchor; PQ_ANCHOR_COUNT],
    revoked: u32,
    locked: bool,
}

impl KeyRegistry {
    // A table, built at compile time into the static below: not a stack array.
    #[allow(clippy::large_stack_arrays, clippy::too_many_lines)]
    pub const fn new() -> Self {
        Self {
            slots: [
                TrustedKey::empty(
                    SLOT_OTA_STATE_HMAC,
                    KeyAlgorithm::HmacSha256,
                    KeyRole::OtaStateHmac,
                ),
                TrustedKey::empty(
                    SLOT_OTA_STATE_HMAC_LEGACY_B,
                    KeyAlgorithm::HmacSha256,
                    KeyRole::OtaStateHmac,
                ),
                TrustedKey::empty(
                    SLOT_OTA_STATE_HMAC_LEGACY_C,
                    KeyAlgorithm::HmacSha256,
                    KeyRole::OtaStateHmac,
                ),
                TrustedKey::empty(
                    SLOT_SSH_POLICY_HMAC,
                    KeyAlgorithm::HmacSha256,
                    KeyRole::SshPolicyHmac,
                ),
                TrustedKey::empty(
                    SLOT_OTA_VERIFY_ED25519,
                    KeyAlgorithm::Ed25519,
                    KeyRole::OtaVerify,
                ),
                TrustedKey::empty(
                    SLOT_PIN_MANIFEST_VERIFY,
                    KeyAlgorithm::Ed25519,
                    KeyRole::PinManifestVerify,
                ),
                TrustedKey::empty(
                    SLOT_SSH_ADMIN_PUBKEY,
                    KeyAlgorithm::Ed25519,
                    KeyRole::SshAdminPubkey,
                ),
                TrustedKey::empty(
                    SLOT_CONFIG_VERIFY,
                    KeyAlgorithm::Ed25519,
                    KeyRole::ConfigVerify,
                ),
                TrustedKey::empty(
                    SLOT_MIOT_CA_VERIFY,
                    KeyAlgorithm::Ed25519,
                    KeyRole::MiotCaVerify,
                ),
                TrustedKey::empty(
                    SLOT_MANAGEMENT_VERIFY,
                    KeyAlgorithm::Ed25519,
                    KeyRole::ManagementVerify,
                ),
                TrustedKey::empty(
                    SLOT_MANAGEMENT_VERIFY_NEXT,
                    KeyAlgorithm::Ed25519,
                    KeyRole::ManagementVerifyNext,
                ),
                TrustedKey::empty(
                    SLOT_OTA_VERIFY_P256,
                    KeyAlgorithm::EcdsaP256,
                    KeyRole::OtaVerify,
                ),
            ],
            pq: [
                PqAnchor::empty(
                    SLOT_OTA_VERIFY_MLDSA65,
                    KeyAlgorithm::MlDsa65,
                    KeyRole::OtaVerify,
                ),
                PqAnchor::empty(
                    SLOT_PIN_MANIFEST_VERIFY_MLDSA65,
                    KeyAlgorithm::MlDsa65,
                    KeyRole::PinManifestVerify,
                ),
                PqAnchor::empty(
                    SLOT_CONFIG_VERIFY_MLDSA65,
                    KeyAlgorithm::MlDsa65,
                    KeyRole::ConfigVerify,
                ),
                PqAnchor::empty(
                    SLOT_MIOT_CA_VERIFY_MLDSA65,
                    KeyAlgorithm::MlDsa65,
                    KeyRole::MiotCaVerify,
                ),
                PqAnchor::empty(
                    SLOT_NET_POLICY_VERIFY_MLDSA65,
                    KeyAlgorithm::MlDsa65,
                    KeyRole::NetPolicyVerify,
                ),
                PqAnchor::empty(
                    SLOT_SANDBOX_MANIFEST_VERIFY_MLDSA65,
                    KeyAlgorithm::MlDsa65,
                    KeyRole::SandboxManifestVerify,
                ),
                PqAnchor::empty(
                    SLOT_SSH_ADMIN_PUBKEY_MLDSA65,
                    KeyAlgorithm::MlDsa65,
                    KeyRole::SshAdminPubkey,
                ),
                PqAnchor::empty(
                    SLOT_MANAGEMENT_VERIFY_MLDSA65,
                    KeyAlgorithm::MlDsa65,
                    KeyRole::ManagementVerify,
                ),
                PqAnchor::empty(
                    SLOT_MANAGEMENT_VERIFY_NEXT_MLDSA65,
                    KeyAlgorithm::MlDsa65,
                    KeyRole::ManagementVerifyNext,
                ),
            ],
            revoked: 0,
            locked: false,
        }
    }

    /// PQC-4a: provision one post-quantum anchor (boot only; refused after
    /// `lock`).  Length must be exactly the algorithm's public-key size.
    pub fn provision_pq_anchor(
        &mut self,
        role: KeyRole,
        key_id: u32,
        algorithm: KeyAlgorithm,
        material: &[u8],
    ) -> Result<(), ProvisionError> {
        if self.locked {
            return Err(ProvisionError::Locked);
        }
        if role == KeyRole::TlsServerIdentity {
            return Err(ProvisionError::NotARegistryRole);
        }
        if material.len() != MLDSA65_PUBKEY_BYTES {
            return Err(ProvisionError::BadLength);
        }
        if !material_nonzero(material) {
            return Err(ProvisionError::AllZero);
        }
        let Some(idx) = self
            .pq
            .iter()
            .position(|a| a.key_id == key_id && a.algorithm == algorithm)
        else {
            return Err(ProvisionError::UnknownSlot);
        };
        if self.pq[idx].role != role {
            return Err(ProvisionError::RoleMismatch);
        }
        self.pq[idx].material.copy_from_slice(material);
        Ok(())
    }

    fn pq_usable(&self, index: usize) -> bool {
        !self.revoked_at(SLOT_COUNT + index) && material_nonzero(&self.pq[index].material)
    }

    /// PQC-4a: role-scoped anchor access without copying the material.
    pub fn with_pq_anchor<R>(
        &self,
        role: KeyRole,
        key_id: u32,
        algorithm: KeyAlgorithm,
        f: impl FnOnce(&[u8; MLDSA65_PUBKEY_BYTES]) -> R,
    ) -> Option<R> {
        let (i, a) = self
            .pq
            .iter()
            .enumerate()
            .find(|(_, a)| a.key_id == key_id && a.algorithm == algorithm && a.role == role)?;
        self.pq_usable(i).then(|| f(&a.material))
    }

    pub fn provision(
        &mut self,
        role: KeyRole,
        key_id: u32,
        algorithm: KeyAlgorithm,
        material: &[u8],
    ) -> Result<(), ProvisionError> {
        if self.locked {
            return Err(ProvisionError::Locked);
        }
        if role == KeyRole::TlsServerIdentity {
            return Err(ProvisionError::NotARegistryRole);
        }
        if material.len() != 32 {
            return Err(ProvisionError::BadLength);
        }
        if !material_nonzero(material) {
            return Err(ProvisionError::AllZero);
        }
        let Some(idx) = self
            .slots
            .iter()
            .position(|s| s.key_id == key_id && s.algorithm == algorithm)
        else {
            return Err(ProvisionError::UnknownSlot);
        };
        if self.slots[idx].role != role {
            return Err(ProvisionError::RoleMismatch);
        }
        self.slots[idx].material.copy_from_slice(material);
        Ok(())
    }

    pub fn lock(&mut self) {
        self.locked = true;
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }

    fn revoked_at(&self, index: usize) -> bool {
        self.revoked & (1u32 << index) != 0
    }

    fn usable(&self, index: usize) -> bool {
        !self.revoked_at(index) && material_nonzero(&self.slots[index].material)
    }

    pub fn find(&self, role: KeyRole, key_id: u32, algorithm: KeyAlgorithm) -> Option<TrustedKey> {
        self.slots.iter().enumerate().find_map(|(i, s)| {
            (s.key_id == key_id && s.algorithm == algorithm && s.role == role && self.usable(i))
                .then_some(*s)
        })
    }

    pub fn find_role(&self, role: KeyRole, algorithm: KeyAlgorithm) -> Option<TrustedKey> {
        self.slots.iter().enumerate().find_map(|(i, s)| {
            (s.role == role && s.algorithm == algorithm && self.usable(i)).then_some(*s)
        })
    }

    pub fn revoke(&mut self, key_id: u32) {
        for (i, s) in self.slots.iter().enumerate() {
            if s.key_id == key_id {
                self.revoked |= 1u32 << i;
            }
        }
        for (i, a) in self.pq.iter().enumerate() {
            if a.key_id == key_id {
                self.revoked |= 1u32 << (SLOT_COUNT + i);
            }
        }
    }

    pub fn is_revoked(&self, key_id: u32, algorithm: KeyAlgorithm) -> bool {
        if let Some(i) = self
            .slots
            .iter()
            .position(|s| s.key_id == key_id && s.algorithm == algorithm)
        {
            return self.revoked_at(i);
        }
        self.pq
            .iter()
            .position(|a| a.key_id == key_id && a.algorithm == algorithm)
            .is_some_and(|i| self.revoked_at(SLOT_COUNT + i))
    }

    pub fn status(&self) -> [SlotStatus; REGISTRY_STATUS_COUNT] {
        let mut out = [SlotStatus {
            key_id: 0,
            algorithm: KeyAlgorithm::HmacSha256,
            role: KeyRole::OtaStateHmac,
            provisioned: false,
            revoked: false,
            public_fingerprint: None,
        }; REGISTRY_STATUS_COUNT];
        for (i, s) in self.slots.iter().enumerate() {
            let provisioned = material_nonzero(&s.material);
            let public_fingerprint = if provisioned && s.role.holds_public_material() {
                let d = Sha256::digest(s.material);
                Some([d[0], d[1], d[2], d[3]])
            } else {
                None
            };
            out[i] = SlotStatus {
                key_id: s.key_id,
                algorithm: s.algorithm,
                role: s.role,
                provisioned,
                revoked: self.revoked_at(i),
                public_fingerprint,
            };
        }
        for (i, a) in self.pq.iter().enumerate() {
            let provisioned = material_nonzero(&a.material);
            let public_fingerprint = if provisioned && a.role.holds_public_material() {
                let d = Sha256::digest(a.material);
                Some([d[0], d[1], d[2], d[3]])
            } else {
                None
            };
            out[SLOT_COUNT + i] = SlotStatus {
                key_id: a.key_id,
                algorithm: a.algorithm,
                role: a.role,
                provisioned,
                revoked: self.revoked_at(SLOT_COUNT + i),
                public_fingerprint,
            };
        }
        out
    }
}

struct GlobalRegistry {
    lock: AtomicBool,
    inner: UnsafeCell<KeyRegistry>,
}

// SAFETY: every access to `inner` goes through `with_registry`, which holds
// the `lock` spin flag for the duration of the closure.
unsafe impl Sync for GlobalRegistry {}

static REGISTRY: GlobalRegistry = GlobalRegistry {
    lock: AtomicBool::new(false),
    inner: UnsafeCell::new(KeyRegistry::new()),
};

fn with_registry<R>(f: impl FnOnce(&mut KeyRegistry) -> R) -> R {
    while REGISTRY
        .lock
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    // SAFETY: the spin flag above serialises every access.
    let result = f(unsafe { &mut *REGISTRY.inner.get() });
    REGISTRY.lock.store(false, Ordering::Release);
    result
}

/// Provision one role slot (boot only; refused after `lock_registry`).
pub fn provision_trusted_key(
    role: KeyRole,
    key_id: u32,
    algorithm: KeyAlgorithm,
    material: &[u8],
) -> Result<(), ProvisionError> {
    with_registry(|r| r.provision(role, key_id, algorithm, material))
}

/// Latch the registry: no key can be installed or replaced afterwards.
pub fn lock_registry() {
    with_registry(KeyRegistry::lock);
}

pub fn registry_locked() -> bool {
    with_registry(|r| r.is_locked())
}

/// The key in slot `key_id` if — and only if — that slot belongs to `role`.
pub fn find_key_for_role(
    role: KeyRole,
    key_id: u32,
    algorithm: KeyAlgorithm,
) -> Option<TrustedKey> {
    with_registry(|r| r.find(role, key_id, algorithm))
}

/// First usable slot of `role` (roles with a single slot).
pub fn find_role_key(role: KeyRole, algorithm: KeyAlgorithm) -> Option<TrustedKey> {
    with_registry(|r| r.find_role(role, algorithm))
}

pub fn is_key_revoked(key_id: u32, algorithm: KeyAlgorithm) -> bool {
    with_registry(|r| r.is_revoked(key_id, algorithm))
}

/// Field revocation primitive (RAM-only today; persisted revocation is the
/// ROT workstream — appendix security-crypto-trust-v05).
#[allow(dead_code)]
pub fn revoke_key(key_id: u32) {
    with_registry(|r| r.revoke(key_id));
}

pub fn registry_status() -> [SlotStatus; REGISTRY_STATUS_COUNT] {
    with_registry(|r| r.status())
}

/// PQC-4a: provision a post-quantum anchor (boot only; refused after `lock_registry`).
pub fn provision_pq_anchor(
    role: KeyRole,
    key_id: u32,
    algorithm: KeyAlgorithm,
    material: &[u8],
) -> Result<(), ProvisionError> {
    with_registry(|r| r.provision_pq_anchor(role, key_id, algorithm, material))
}

/// PQC-4a: role-scoped anchor access; `None` when unprovisioned, revoked or
/// the slot belongs to another role / algorithm.
pub fn with_pq_anchor<R>(
    role: KeyRole,
    key_id: u32,
    algorithm: KeyAlgorithm,
    f: impl FnOnce(&[u8; MLDSA65_PUBKEY_BYTES]) -> R,
) -> Option<R> {
    with_registry(|r| r.with_pq_anchor(role, key_id, algorithm, f))
}

/// Role-scoped ML-DSA-65 anchor access using the role's fixed slot assignment.
pub fn with_role_pq_anchor<R>(
    role: KeyRole,
    f: impl FnOnce(&[u8; MLDSA65_PUBKEY_BYTES]) -> R,
) -> Option<R> {
    let key_id = role.pq_anchor_slot()?;
    with_pq_anchor(role, key_id, KeyAlgorithm::MlDsa65, f)
}

/// Test-only reset of the GLOBAL registry to its fresh, all-zero,
/// unlocked, unrevoked state.
///
/// OTA-2 (2026-10-10): `ota.rs` calls the free functions above (which go
/// through the single process-wide `REGISTRY`, not an injectable
/// instance), so host tests that provision/revoke keys for one scenario
/// must clear that state before the next scenario runs — otherwise a
/// revoke in one test permanently poisons the slot for every later test
/// in the same binary.  Mirrors `ota.rs`'s own `__test_reset_backend_latches`
/// (ota.rs:622) in spirit: minimal, `#[cfg(test)]`-gated, never compiled
/// into the kernel image.
#[cfg(test)]
pub fn __test_reset_registry() {
    with_registry(|r| *r = KeyRegistry::new());
}

static SECURE_BOOT_ENABLED: AtomicBool = AtomicBool::new(false);

pub fn set_secure_boot(enabled: bool) {
    SECURE_BOOT_ENABLED.store(enabled, Ordering::Release);
}

pub fn secure_boot_enabled() -> bool {
    SECURE_BOOT_ENABLED.load(Ordering::Acquire)
}
