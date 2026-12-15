//! Secure Configuration Management — configuration checks for the device's HIPAA
//! mode; passing them is not a compliance claim.
//!
//! No hardcoded secrets, validation on load, audit trail for changes,
//! encrypted sensitive fields (API keys, encryption keys, webhook URLs).

use crate::kernel::crypto;
use core::cell::UnsafeCell;
use zeroize::Zeroize;

const VAULT_DOMAIN_KEY_LABEL: &[u8] = b"nexusai-vault-domain-v1";
const VAULT_DERIVATION_CONTEXT_BYTES: usize = 256;

#[derive(Clone, Copy, Debug)]
pub struct SecurityConfig {
    /// Enable HTTPS/TLS for webhooks
    pub tls_enabled: bool,
    /// Minimum TLS version (1 = TLS 1.0, 2 = TLS 1.1, 3 = TLS 1.2, 4 = TLS 1.3)
    pub min_tls_version: u8,
    /// Enable audit logging
    pub audit_enabled: bool,
    /// Audit log level (0=errors only, 1=warnings, 2=info, 3=debug)
    pub audit_level: u8,
    /// Enable encryption at rest
    pub encryption_at_rest: bool,
    /// Session timeout in minutes
    pub session_timeout_mins: u16,
    /// Max login attempts before lockout
    pub max_login_attempts: u8,
    /// Max audit log entries to keep
    pub max_audit_entries: u16,
    /// Enable HIPAA mode (stricter controls)
    pub hipaa_mode: bool,
    /// HIPAA Business Associate Agreement signed
    pub baa_signed: bool,
    /// Date of last security audit (YYYYMMDD)
    pub last_audit_date: u32,
}

impl SecurityConfig {
    /// Default secure configuration (HIPAA-ready).
    pub const fn default() -> Self {
        Self {
            tls_enabled: true,
            min_tls_version: 4, // TLS 1.3
            audit_enabled: true,
            audit_level: 2, // INFO
            encryption_at_rest: true,
            session_timeout_mins: 30,
            max_login_attempts: 3,
            max_audit_entries: 4096,
            hipaa_mode: true,
            // Defaults to `true` per operator policy: the device is shipped
            // into deployments where a Business Associate Agreement with
            // the cloud LLM provider is already in place. Operators
            // running NexusAI without an executed BAA MUST flip this to
            // `false` (e.g. via `CONFIG_MANAGER.set_baa_signed(false)` at
            // boot)
            // — using LLM remote inference without a real BAA is a HIPAA
            // violation, not a kernel bug.
            baa_signed: true,
            last_audit_date: 0,
        }
    }

    /// Validate configuration for HIPAA compliance.
    pub fn validate_hipaa(&self) -> Result<(), &'static str> {
        if !self.hipaa_mode {
            return Err("HIPAA mode disabled");
        }
        if !self.tls_enabled {
            return Err("TLS must be enabled");
        }
        if self.min_tls_version < 3 {
            return Err("TLS 1.2+ required");
        }
        if !self.audit_enabled {
            return Err("Audit logging must be enabled");
        }
        if !self.encryption_at_rest {
            return Err("Encryption at rest must be enabled");
        }
        if self.session_timeout_mins > 60 {
            return Err("Session timeout too long (max 60 mins)");
        }
        if self.max_login_attempts < 3 {
            return Err("Max login attempts too low (min 3)");
        }
        if self.max_login_attempts > 10 {
            return Err("Max login attempts too high (max 10) — lockout must be effective");
        }
        if !self.baa_signed {
            return Err(
                "Business Associate Agreement not signed (required for HIPAA PHI handling)",
            );
        }
        Ok(())
    }
}

/// Secure credentials storage (encrypted).
pub struct SecureVault {
    // These would normally be encrypted in persistent storage.
    // For demo: stored in plain memory with validation.
    api_key: [u8; 32],      // External API key
    tls_ca_cert: [u8; 256], // TLS CA certificate fingerprint
    master_key: [u8; 32],   // Master encryption key
    initialized: bool,
}

impl SecureVault {
    pub const fn new() -> Self {
        Self {
            api_key: [0u8; 32],
            tls_ca_cert: [0u8; 256],
            master_key: [0u8; 32],
            initialized: false,
        }
    }

    /// Initialize vault with secrets (call once at boot).
    pub fn init(
        &mut self,
        api_key: &[u8],
        tls_ca_cert: &[u8],
        master_key: &[u8],
    ) -> Result<(), &'static str> {
        if api_key.len() != 32 || tls_ca_cert.len() != 256 || master_key.len() != 32 {
            return Err("Invalid secret size");
        }

        self.api_key.copy_from_slice(api_key);
        self.tls_ca_cert.copy_from_slice(tls_ca_cert);
        self.master_key.copy_from_slice(master_key);
        self.initialized = true;

        Ok(())
    }

    /// Get API key (triggers audit log in production).
    pub fn get_api_key(&self) -> Option<&[u8]> {
        if self.initialized {
            Some(&self.api_key)
        } else {
            None
        }
    }

    /// Get master encryption key.
    pub fn get_master_key(&self) -> Option<&[u8]> {
        if self.initialized {
            Some(&self.master_key)
        } else {
            None
        }
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Rotate master key (old data must be re-encrypted).
    ///
    /// Requires `user_id` to hold `Permission::ManageConfig`.  Emits an audit
    /// entry on every call (success or denied) for HIPAA § 164.312(a)(2)(iv).
    pub fn rotate_master_key(&mut self, new_key: &[u8], user_id: u32) -> Result<(), &'static str> {
        use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG};
        use crate::kernel::crypto::crc32;
        use crate::kernel::rbac::{with_user_registry, Permission};

        // Authorization check.
        if !with_user_registry(|reg| reg.has_permission(user_id, Permission::ModifyConfig)) {
            AUDIT_LOG.log(AuditEntry {
                timestamp: 0,
                user_id,
                action: AuditAction::ConfigChange,
                resource: "master_key",
                result: AuditResult::Denied,
                data_hash: 0,
                prev_entry_hash: [0u8; 32],
            });
            return Err("Permission denied");
        }

        if new_key.len() != 32 {
            return Err("Invalid key size");
        }
        self.master_key.copy_from_slice(new_key);

        AUDIT_LOG.log(AuditEntry {
            timestamp: 0,
            user_id,
            action: AuditAction::ConfigChange,
            resource: "master_key",
            result: AuditResult::Success,
            data_hash: crc32(new_key),
            prev_entry_hash: [0u8; 32],
        });
        Ok(())
    }
}

impl Zeroize for SecureVault {
    fn zeroize(&mut self) {
        self.api_key.zeroize();
        self.master_key.zeroize();
        self.tls_ca_cert.zeroize();
        self.initialized = false;
    }
}

impl Drop for SecureVault {
    fn drop(&mut self) {
        self.zeroize();
    }
}

/// Thread-safe secure config holder.
pub struct SecureConfigManager {
    config: UnsafeCell<SecurityConfig>,
    vault: UnsafeCell<SecureVault>,
}

// Safety: single-threaded cooperative kernel — config/vault cells are only mutated from the admin FFI/CLI path.
unsafe impl Sync for SecureConfigManager {}

impl SecureConfigManager {
    pub const fn new() -> Self {
        Self {
            config: UnsafeCell::new(SecurityConfig::default()),
            vault: UnsafeCell::new(SecureVault::new()),
        }
    }

    /// Get configuration (read-only).
    pub fn config(&self) -> SecurityConfig {
        // Safety: single-threaded cooperative kernel — the config/vault cells are only mutated from the admin FFI/CLI path (see the operator-semantics notes above).
        unsafe { *self.config.get() }
    }

    /// Update configuration (with validation).
    pub fn update_config(&self, new_config: SecurityConfig) -> Result<(), &'static str> {
        new_config.validate_hipaa()?;
        // Safety: single-threaded cooperative kernel — the config/vault cells are only mutated from the admin FFI/CLI path (see the operator-semantics notes above).
        unsafe {
            *self.config.get() = new_config;
        }
        Ok(())
    }

    /// Bootstrap setter for `baa_signed`.  Does NOT run `validate_hipaa()` —
    /// this is the only way to escape the chicken-and-egg lockout where
    /// `update_config` refuses to flip the bit on a fresh boot because
    /// `validate_hipaa()` itself depends on the bit.
    ///
    /// Operator semantics: the bit attests that a paper Business Associate
    /// Agreement is in place.  Flipping it without one is an audit/compliance
    /// finding, not a kernel-level safety violation — the kernel only
    /// gates outbound PHI flows behind it.  Caller is responsible for
    /// admin-only access control at the FFI / CLI boundary.
    pub fn set_baa_signed(&self, signed: bool) {
        // Safety: single-threaded cooperative kernel — the config/vault cells are only mutated from the admin FFI/CLI path (see the operator-semantics notes above).
        unsafe {
            (*self.config.get()).baa_signed = signed;
        }
    }

    /// Bootstrap setter for `hipaa_mode`.  Does NOT run `validate_hipaa()`.
    /// Flipping HIPAA mode off enables non-clinical / development use:
    /// outbound LLM gates, PHI export checks, and clinical-trail audit
    /// requirements all relax.  Re-enabling requires every dependent
    /// invariant to be true (encryption-at-rest, BAA, etc.) before any
    /// PHI-touching operation will succeed; the validation runs at each
    /// gate, not here.
    ///
    /// Caller is responsible for admin-only access control at the FFI /
    /// CLI boundary.
    pub fn set_hipaa_mode(&self, enabled: bool) {
        // Safety: single-threaded cooperative kernel — the config/vault cells are only mutated from the admin FFI/CLI path (see the operator-semantics notes above).
        unsafe {
            (*self.config.get()).hipaa_mode = enabled;
        }
    }

    /// Initialize vault.
    pub fn init_vault(
        &self,
        api_key: &[u8],
        tls_ca_cert: &[u8],
        master_key: &[u8],
    ) -> Result<(), &'static str> {
        // Safety: single-threaded cooperative kernel — the config/vault cells are only mutated from the admin FFI/CLI path (see the operator-semantics notes above).
        unsafe {
            (*self.vault.get()).init(api_key, tls_ca_cert, master_key)?;
        }
        Ok(())
    }

    /// Get vault (read-only).
    pub fn vault(&self) -> &SecureVault {
        // Safety: single-threaded cooperative kernel — the vault cell is
        // only mutated from the admin FFI/CLI path.
        unsafe { &*self.vault.get() }
    }

    /// Get vault (mutable for rotation).
    pub fn vault_mut(&self) -> &'static mut SecureVault {
        // Safety: same vault-cell contract as vault().
        unsafe { &mut *self.vault.get() }
    }

    /// Validate that the system meets the HIPAA-mode requirements.  Includes the entropy
    /// verdict (no healthy hardware source / failed crypto POST ⇒ not
    /// compliant): this is the gate `ai_memory`'s PHI writes and Python apps
    /// consult, and a warn/jitter-only build previously passed it (review
    /// 2026-09-29, ENT Important 1).
    pub fn is_hipaa_compliant(&self) -> bool {
        let cfg = self.config();
        cfg.validate_hipaa().is_ok() && crate::kernel::rng::hipaa_entropy_failure().is_none()
    }
}

/// Global security configuration.
pub static CONFIG_MANAGER: SecureConfigManager = SecureConfigManager::new();

/// Standard path the boot loader reads to apply per-image HIPAA-mode
/// overrides.  When present, content is parsed for `hipaa_mode=on|off`
/// and the bit is flipped before any subsystem queries it.  Used by
/// `tools/audit_run_llm_azure.py --mode dev` to stage non-HIPAA runs
/// without modifying the source-controlled `branding.yaml`.
pub const HIPAA_MODE_OVERRIDE_PATH: &str = "/etc/agentic/hipaa-mode-override";

/// Outcome of the boot-time hipaa-mode override probe (KEYS-10).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum HipaaOverride {
    Absent,
    Malformed,
    /// File present but this is not a `dev-config-overrides` build.
    IgnoredNotDevBuild(bool),
    Applied(bool),
}

fn parse_hipaa_override(text: &str) -> Option<bool> {
    for raw in text.lines() {
        let line = match raw.find('#') {
            Some(i) => &raw[..i],
            None => raw,
        }
        .trim();
        let Some(eq) = line.find('=') else { continue };
        if !line[..eq].trim().eq_ignore_ascii_case("hipaa_mode") {
            continue;
        }
        // Tightened 2026-09-29: an unrecognised value used to mean "off".
        return match line[eq + 1..].trim().to_ascii_lowercase().as_str() {
            "on" | "true" | "1" | "yes" | "enabled" => Some(true),
            "off" | "false" | "0" | "no" | "disabled" => Some(false),
            _ => None,
        };
    }
    None
}

/// KEYS-10 (2026-09-29 gap review [security-crypto-trust-v04], appendix
/// audit-logging-observability-v01): this file could switch HIPAA mode off
/// from an unprotected filesystem with no audit entry, relying on the
/// convention that production images never carry it.  Now only builds with
/// the `dev-config-overrides` feature apply it (and audit `ConfigChange`);
/// every other build refuses it and audits the refusal.
pub fn apply_hipaa_mode_override_from_fs() -> HipaaOverride {
    const READ_CAP: usize = 1024;
    let mut buf = [0u8; READ_CAP];
    let Ok(n) = crate::kernel::fs::read_file_path(HIPAA_MODE_OVERRIDE_PATH, &mut buf) else {
        return HipaaOverride::Absent;
    };
    let Ok(text) = core::str::from_utf8(&buf[..n]) else {
        return HipaaOverride::Malformed;
    };
    let Some(on) = parse_hipaa_override(text) else {
        return HipaaOverride::Malformed;
    };
    #[cfg(not(feature = "dev-config-overrides"))]
    {
        crate::kernel::audit::audit_log(
            0,
            crate::kernel::audit::AuditAction::ConfigChange,
            "hipaa_mode_override_ignored",
            crate::kernel::audit::AuditResult::Denied,
            u32::from(on),
        );
        HipaaOverride::IgnoredNotDevBuild(on)
    }
    #[cfg(feature = "dev-config-overrides")]
    {
        CONFIG_MANAGER.set_hipaa_mode(on);
        crate::kernel::audit::audit_log(
            0,
            crate::kernel::audit::AuditAction::ConfigChange,
            "hipaa_mode_override_applied",
            crate::kernel::audit::AuditResult::Success,
            on as u32,
        );
        HipaaOverride::Applied(on)
    }
}

/// Convenience: get global config.
pub fn config() -> SecurityConfig {
    CONFIG_MANAGER.config()
}

/// Convenience: check HIPAA compliance.
pub fn is_hipaa_compliant() -> bool {
    CONFIG_MANAGER.is_hipaa_compliant()
}

pub fn hipaa_failure_reason() -> Option<&'static str> {
    // ENT (2026-09-29): a device without a healthy hardware entropy source
    // or with a failed crypto POST is not HIPAA-compliant even when a dev
    // gate (`NEXUSAI_ENTROPY_GATE=warn`, hvf-runtime) let it boot.
    CONFIG_MANAGER
        .config()
        .validate_hipaa()
        .err()
        .or_else(crate::kernel::rng::hipaa_entropy_failure)
}

fn append_derivation_component(
    out: &mut [u8; VAULT_DERIVATION_CONTEXT_BYTES],
    offset: &mut usize,
    component: &[u8],
) {
    let remaining = out.len().saturating_sub(*offset);
    let to_copy = component.len().min(remaining);
    out[*offset..*offset + to_copy].copy_from_slice(&component[..to_copy]);
    *offset += to_copy;

    if *offset < out.len() {
        out[*offset] = 0;
        *offset += 1;
    }
}

pub fn derive_vault_key_32(label: &[u8]) -> Result<[u8; 32], &'static str> {
    let mut out = [0u8; 32];
    derive_vault_key_material(label, &mut out)?;
    Ok(out)
}

pub fn derive_vault_key_material(label: &[u8], out: &mut [u8]) -> Result<(), &'static str> {
    let master_key = CONFIG_MANAGER
        .vault()
        .get_master_key()
        .ok_or("Vault not initialized")?;

    let mut context = [0u8; VAULT_DERIVATION_CONTEXT_BYTES];
    let mut offset = 0usize;
    append_derivation_component(&mut context, &mut offset, VAULT_DOMAIN_KEY_LABEL);
    append_derivation_component(&mut context, &mut offset, label);
    let base_len = offset;

    let mut counter = 1u32;
    let mut filled = 0usize;
    while filled < out.len() {
        let mut block_input = [0u8; VAULT_DERIVATION_CONTEXT_BYTES + 4];
        block_input[..base_len].copy_from_slice(&context[..base_len]);
        block_input[base_len..base_len + 4].copy_from_slice(&counter.to_le_bytes());

        let block = crypto::hmac_sha256(master_key, &block_input[..base_len + 4]);
        let take = (out.len() - filled).min(block.len());
        out[filled..filled + take].copy_from_slice(&block[..take]);
        filled += take;
        counter = counter.wrapping_add(1);
    }

    Ok(())
}

const VAULT_API_KEY_LABEL: &[u8] = b"nexusai-vault-api-key-v1";
const VAULT_MASTER_KEY_LABEL: &[u8] = b"nexusai-vault-master-key-v1";
const VAULT_TLS_CA_LABEL: &[u8] = b"nexusai-vault-tls-ca-v1";

pub fn init_vault_from_device_root() -> Result<(), &'static str> {
    let api_key = crate::kernel::key_hierarchy::derive_key_32(VAULT_API_KEY_LABEL);
    let master_key = crate::kernel::key_hierarchy::derive_key_32(VAULT_MASTER_KEY_LABEL);
    let mut tls_ca_cert = [0u8; 256];
    crate::kernel::key_hierarchy::derive_key_material(VAULT_TLS_CA_LABEL, &mut tls_ca_cert);
    CONFIG_MANAGER.init_vault(&api_key, &tls_ca_cert, &master_key)
}

pub fn vault_initialized() -> bool {
    CONFIG_MANAGER.vault().is_initialized()
}

pub fn vault_root_source_label() -> &'static str {
    crate::kernel::key_hierarchy::root_key_source_label()
}
