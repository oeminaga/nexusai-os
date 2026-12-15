use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Maximum identity bytes copied from TLS peer identity.
pub const MAX_IDENTITY_BYTES: usize = 64;
pub const MAX_CERT_SCOPE_POLICIES: usize = 16;
pub const CERT_SCOPE_POLICY_PATH: &str = "/etc/zt_cert_scopes.bin";

const CERT_SCOPE_POLICY_RECORD_BYTES: usize = 40; // 32-byte fingerprint + 8-byte scope mask

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);
static CERT_SCOPE_POLICY_COUNT: AtomicUsize = AtomicUsize::new(0);

#[derive(Copy, Clone)]
struct CertScopePolicy {
    hash: [u8; 32],
    scope_mask: u64,
    used: bool,
}

impl CertScopePolicy {
    const fn empty() -> Self {
        Self {
            hash: [0; 32],
            scope_mask: 0,
            used: false,
        }
    }
}

static mut CERT_SCOPE_POLICIES: [CertScopePolicy; MAX_CERT_SCOPE_POLICIES] = [
    CertScopePolicy::empty(),
    CertScopePolicy::empty(),
    CertScopePolicy::empty(),
    CertScopePolicy::empty(),
    CertScopePolicy::empty(),
    CertScopePolicy::empty(),
    CertScopePolicy::empty(),
    CertScopePolicy::empty(),
    CertScopePolicy::empty(),
    CertScopePolicy::empty(),
    CertScopePolicy::empty(),
    CertScopePolicy::empty(),
    CertScopePolicy::empty(),
    CertScopePolicy::empty(),
    CertScopePolicy::empty(),
    CertScopePolicy::empty(),
];

/// Scope bitmask constants used by zero-trust route/service authorization.
pub const SCOPE_HEALTH: u64 = 1 << 0;
pub const SCOPE_DEVICE_STATUS: u64 = 1 << 1;
pub const SCOPE_AUDIT_READ: u64 = 1 << 2;
pub const SCOPE_METRICS_STREAM: u64 = 1 << 3;
pub const SCOPE_LOGS_STREAM: u64 = 1 << 4;
pub const SCOPE_INFERENCE_STREAM: u64 = 1 << 5;

/// Scopes added by the v0.6 management API surface
/// (`src/kernel/mgmt_api.rs` + `docs/api/openapi.yaml`).
pub const SCOPE_POLICY_WRITE: u64 = 1 << 6;
pub const SCOPE_OTA_WRITE: u64 = 1 << 7;
pub const SCOPE_DEVICE_ADMIN: u64 = 1 << 8;
/// DICOM Study Root C-FIND on the SCP listener (11112): reading back the
/// patient and study attributes of the stored objects.  C-ECHO and C-STORE
/// need no scope (any admitted client may send); querying what OTHER
/// clients stored is a read of patient data and is granted per certificate
/// like `SCOPE_FHIR_READ` (security review 2026-12-12).  Bit 19: 9..15 are
/// left for device scopes, 16..18 are the FHIR scopes in `fhir.rs`.
pub const SCOPE_DICOM_QUERY: u64 = 1 << 19;

/// Connection-local session binding for zero-trust checks.
///
/// A binding is considered valid when:
/// - `bound` is true
/// - incoming identity bytes match exactly the bound identity
pub struct SessionBinding {
    pub session_id: u64,
    pub established_tick: u64,
    bound: bool,
    identity: [u8; MAX_IDENTITY_BYTES],
    identity_len: usize,
}

impl SessionBinding {
    pub const fn new() -> Self {
        Self {
            session_id: 0,
            established_tick: 0,
            bound: false,
            identity: [0; MAX_IDENTITY_BYTES],
            identity_len: 0,
        }
    }

    pub fn reset(&mut self) {
        self.session_id = 0;
        self.established_tick = 0;
        self.bound = false;
        self.identity = [0; MAX_IDENTITY_BYTES];
        self.identity_len = 0;
    }

    pub fn is_bound(&self) -> bool {
        self.bound
    }

    /// Bind to peer identity and allocate a monotonic session id.
    /// Returns false when identity is empty or too large.
    pub fn bind(&mut self, identity: &[u8], tick: u64) -> bool {
        if identity.is_empty() || identity.len() > MAX_IDENTITY_BYTES {
            return false;
        }

        self.identity = [0; MAX_IDENTITY_BYTES];
        self.identity[..identity.len()].copy_from_slice(identity);
        self.identity_len = identity.len();
        self.established_tick = tick;
        self.session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
        self.bound = true;
        true
    }

    pub fn matches(&self, identity: &[u8]) -> bool {
        if !self.bound || identity.len() != self.identity_len {
            return false;
        }

        let mut diff = 0u8;
        for (a, b) in self.identity[..self.identity_len]
            .iter()
            .zip(identity.iter())
        {
            diff |= a ^ b;
        }
        diff == 0
    }
}

/// Configure or update a cert-fingerprint scope policy.
/// Returns Ok(true) when inserted, Ok(false) when updated.
pub fn set_cert_scope_policy(hash: [u8; 32], scope_mask: u64) -> Result<bool, &'static str> {
    if scope_mask == 0 {
        return Err("scope mask must be non-zero");
    }

    let count = CERT_SCOPE_POLICY_COUNT.load(Ordering::Acquire);
    // Safety: single-threaded cooperative kernel — the cert-scope policy table is only mutated from the admin TLS/CLI path (audited).
    unsafe {
        let table = &mut CERT_SCOPE_POLICIES;

        for slot in table.iter_mut().take(count) {
            if slot.used && slot.hash == hash {
                slot.scope_mask = scope_mask;
                return Ok(false);
            }
        }

        if count >= MAX_CERT_SCOPE_POLICIES {
            return Err("scope policy table full");
        }

        table[count] = CertScopePolicy {
            hash,
            scope_mask,
            used: true,
        };
    }

    CERT_SCOPE_POLICY_COUNT.store(count + 1, Ordering::Release);
    Ok(true)
}

/// Remove a cert-fingerprint scope policy.
pub fn remove_cert_scope_policy(hash: &[u8; 32]) -> bool {
    let count = CERT_SCOPE_POLICY_COUNT.load(Ordering::Acquire);
    if count == 0 {
        return false;
    }

    // Safety: single-threaded cooperative kernel — the cert-scope policy table is only mutated from the admin TLS/CLI path (audited).
    unsafe {
        let table = &mut CERT_SCOPE_POLICIES;
        let Some(idx) = table[..count]
            .iter()
            .position(|entry| entry.used && &entry.hash == hash)
        else {
            return false;
        };

        for i in idx..(count - 1) {
            table[i] = table[i + 1];
        }
        table[count - 1] = CertScopePolicy::empty();
    }

    CERT_SCOPE_POLICY_COUNT.store(count - 1, Ordering::Release);
    true
}

pub fn clear_cert_scope_policies() {
    // Safety: single-threaded cooperative kernel — the cert-scope policy table is only mutated from the admin TLS/CLI path (audited).
    unsafe {
        let table = &mut CERT_SCOPE_POLICIES;
        for slot in table.iter_mut() {
            *slot = CertScopePolicy::empty();
        }
    }
    CERT_SCOPE_POLICY_COUNT.store(0, Ordering::Release);
}

/// Returns number of copied policies.
pub fn export_cert_scope_policies(hashes: &mut [[u8; 32]], scopes: &mut [u64]) -> usize {
    let max = core::cmp::min(hashes.len(), scopes.len());
    let count = core::cmp::min(CERT_SCOPE_POLICY_COUNT.load(Ordering::Acquire), max);
    // Safety: single-threaded cooperative kernel — the cert-scope policy table is only mutated from the admin TLS/CLI path (audited).
    unsafe {
        for i in 0..count {
            hashes[i] = CERT_SCOPE_POLICIES[i].hash;
            scopes[i] = CERT_SCOPE_POLICIES[i].scope_mask;
        }
    }
    count
}

/// Returns true when the presented identity has all required scope bits.
/// Identity is expected to be a 32-byte certificate fingerprint.
pub fn identity_has_required_scope(identity: &[u8], required_scope: u64) -> bool {
    if required_scope == 0 {
        return true;
    }
    if identity.len() != 32 {
        return false;
    }
    // 2026-12-01 (zero-trust bundle policy): an ACTIVE trust-bundle client
    // policy owns scope (grant mask minus local drops); the legacy signed
    // scope table only decides when no bundle policy is active.
    #[cfg(feature = "cert-bundle")]
    {
        let mut fp = [0u8; 32];
        fp.copy_from_slice(identity);
        if let Some(scope) = crate::kernel::zt_bundle::scope_for_fp(&fp) {
            return scope.is_some_and(|s| (s & required_scope) == required_scope);
        }
    }

    let count = CERT_SCOPE_POLICY_COUNT.load(Ordering::Acquire);
    // Safety: single-threaded cooperative kernel — the cert-scope policy table is only mutated from the admin TLS/CLI path (audited).
    unsafe {
        for entry in &CERT_SCOPE_POLICIES[..count] {
            if entry.used && entry.hash.as_slice() == identity {
                return (entry.scope_mask & required_scope) == required_scope;
            }
        }
    }
    false
}

pub fn cert_scope_policy_status() -> usize {
    CERT_SCOPE_POLICY_COUNT.load(Ordering::Acquire)
}

/// Persisting the scope table on-device is disabled (KEYS-10, 2026-09-29):
/// `/etc/zt_cert_scopes.bin` grants FHIR scopes to pinned client certs, so it
/// must be signed offline like the pin manifest (`tools/sign_config.py`
/// --role pin-manifest).  Runtime `zt scope` edits stay ephemeral.
pub fn save_cert_scope_policies_to_fs() -> Result<(), &'static str> {
    Err("scope policy persistence requires offline signing (tools/sign_config.py --role pin-manifest)")
}

/// Load the cert scope table — only when `/etc/zt_cert_scopes.bin.sig`
/// verifies (C-SIGNEDCONF, KEYS-10).  Missing file ⇒ empty table.
pub fn load_cert_scope_policies_from_fs() -> Result<usize, &'static str> {
    use crate::kernel::signed_conf_format::SignedConfError;
    let body = match crate::kernel::signed_conf::load_verified(
        CERT_SCOPE_POLICY_PATH,
        crate::kernel::security::KeyRole::PinManifestVerify,
    ) {
        Ok(body) => body,
        Err(SignedConfError::Missing) => {
            clear_cert_scope_policies();
            return Ok(0);
        }
        #[cfg(feature = "dev-config-overrides")]
        Err(SignedConfError::SigMissing) => {
            match crate::kernel::signed_conf::load_unverified_dev(CERT_SCOPE_POLICY_PATH) {
                Ok(body) => body,
                Err(e) => {
                    clear_cert_scope_policies();
                    return Err(e.as_str());
                }
            }
        }
        Err(e) => {
            clear_cert_scope_policies();
            crate::kernel::audit::audit_log(
                0,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "cert_scope_policy_rejected",
                crate::kernel::audit::AuditResult::Denied,
                e as u32,
            );
            return Err(e.as_str());
        }
    };
    apply_cert_scope_records(&body)
}

fn apply_cert_scope_records(buf: &[u8]) -> Result<usize, &'static str> {
    if buf.is_empty() {
        clear_cert_scope_policies();
        return Ok(0);
    }
    if !buf.len().is_multiple_of(CERT_SCOPE_POLICY_RECORD_BYTES) {
        return Err("invalid scope policy file length");
    }
    let count = buf.len() / CERT_SCOPE_POLICY_RECORD_BYTES;
    if count > MAX_CERT_SCOPE_POLICIES {
        return Err("too many scope policy entries");
    }
    clear_cert_scope_policies();
    let mut loaded = 0usize;
    // Safety: single-threaded cooperative kernel — the cert-scope policy table is only mutated from the admin TLS/CLI path (audited).
    unsafe {
        for i in 0..count {
            let base = i * CERT_SCOPE_POLICY_RECORD_BYTES;
            let mut hash = [0u8; 32];
            hash.copy_from_slice(&buf[base..base + 32]);
            let mut mask_bytes = [0u8; 8];
            mask_bytes.copy_from_slice(&buf[base + 32..base + 40]);
            let scope_mask = u64::from_be_bytes(mask_bytes);
            if scope_mask == 0 {
                continue;
            }
            CERT_SCOPE_POLICIES[loaded] = CertScopePolicy {
                hash,
                scope_mask,
                used: true,
            };
            loaded += 1;
        }
    }
    CERT_SCOPE_POLICY_COUNT.store(loaded, Ordering::Release);
    Ok(loaded)
}
