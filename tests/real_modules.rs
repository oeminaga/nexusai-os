//! Host tests that mount the REAL kernel security modules — no replicas.
//!
//! CI gap plan Task 8 (docs/superpowers/plans/2026-09-29-gap-ci-truth.md),
//! 2026-09-29.  Why a crate separate from tests/kernel_unit_tests.rs: that
//! crate's hand-written `mod kernel` shim tree (a stub `kernel::audit` whose
//! `audit_log` takes `_tick: u64` where the kernel takes `user_id: u32`, a
//! replica `kernel::crypto`) is depended on by ~100 mounted modules, so the
//! real crypto.rs/audit.rs cannot be mounted beside it.  Here the shims are
//! the minimum the real files import, audit is the REAL audit.rs behind the
//! C-AUDITSHIM recorder, and a security path that stops emitting its audit
//! row fails a test (testing-ci-release-01/-02/-06, security-crypto-trust-13,
//! audit-logging-observability-11; UCF LOG-001, HIPAA §164.312(b),
//! IEC 62304 §5.5.5).
//!
//! Adding a module: mount the real file at top level with #[path], re-export
//! it under `mod kernel` at its production path, add only the shims its
//! `crate::…` imports need, and delete its line from
//! tools/ci/dead_inline_tests_allowlist.txt.
#![cfg(not(target_os = "none"))]
// Mirrors src/main.rs:1 — the mounted kernel files take references to `static mut`s.
#![allow(static_mut_refs)]
#![allow(dead_code)]

extern crate alloc;

// ── Real kernel sources (and the two C-AUDITSHIM support files) ────────────
#[path = "../src/kernel/allocator.rs"]
mod kernel_allocator;
#[path = "support/audit_shim.rs"]
mod kernel_audit;
#[path = "../src/kernel/auth/mod.rs"]
mod kernel_auth;
#[path = "../src/kernel/compliance/mod.rs"]
mod kernel_compliance;
#[path = "../src/kernel/frame_allocator.rs"]
mod kernel_frame_allocator;
#[path = "../src/kernel/ssh_crypto.rs"]
mod kernel_ssh_crypto;
#[path = "../src/kernel/tls.rs"]
mod kernel_tls;
#[path = "../src/kernel/tls_cv_verify.rs"]
mod kernel_tls_cv_verify;
#[path = "../src/kernel/tls_pinfile.rs"]
mod kernel_tls_pinfile;
#[path = "../src/kernel/x509_spki.rs"]
mod kernel_x509_spki;
// Agentic seed bundle (Task 7, 2026-10-11): pure reader + closure-based
// installer, plus the FS-backed install_all path exercised against
// support/fs_mem.rs below.
#[path = "../src/kernel/agentic_seed.rs"]
mod kernel_agentic_seed;
// Agent registry (Task 8, 2026-10-11) with its pure siblings, mounted as one
// nested tree because the registry and the manifest parser import each
// other through `super::` exactly as they sit in src/kernel/. Its FS
// wrappers (`load_from_fs`, `write_*`, `remove_*`, `set_config`) run against
// support/fs_mem.rs below; the pure parts are covered in kernel_unit_tests.
#[path = "."]
mod kernel_agent_host {
    #[path = "../src/kernel/agent_channel.rs"]
    pub mod agent_channel;
    #[path = "../src/kernel/agent_manifest.rs"]
    pub mod agent_manifest;
    // The registry splices skill plans through `agent_plan::merge_clause_plans`
    // (router-first plans, 2026-11-20).
    #[allow(dead_code)]
    #[path = "../src/kernel/agent_plan.rs"]
    pub mod agent_plan;
    #[path = "../src/kernel/agent_policy.rs"]
    pub mod agent_policy;
    #[path = "../src/kernel/agent_registry.rs"]
    pub mod agent_registry;
    #[path = "../src/kernel/agent_router.rs"]
    pub mod agent_router;
    #[path = "../src/kernel/doc_line.rs"]
    pub mod doc_line;
    #[path = "../src/kernel/frontmatter.rs"]
    pub mod frontmatter;
    #[path = "../src/kernel/graph.rs"]
    pub mod graph;
    #[path = "../src/kernel/json_lite.rs"]
    pub mod json_lite;
    #[path = "../src/kernel/package_file.rs"]
    pub mod package_file;
    #[path = "../src/kernel/pdf_url.rs"]
    pub mod pdf_url;
    #[path = "../src/kernel/plan_template.rs"]
    pub mod plan_template;
    #[path = "../src/kernel/taskgraph.rs"]
    pub mod taskgraph;
    #[path = "../src/kernel/workflow_file.rs"]
    pub mod workflow_file;
    /// Agent world model glue (2026-12-02) reads live device state; on the
    /// host the planner prompt's `{{world}}` block is empty (`(none)`).
    pub mod world_state {
        pub fn prompt_block<'a, R>(_reg: &R, _tools: impl Iterator<Item = &'a str>) -> String {
            String::new()
        }
    }
}

/// Host stand-ins for the two DAIF helpers the allocators call around their
/// spin-locks (src/arch/aarch64.rs:96-138 is EL1 asm).
mod arch {
    pub mod aarch64 {
        pub fn save_and_disable_interrupts() -> u64 {
            0
        }
        pub fn restore_daif(_prior: u64) {}
        /// Host tests are single-threaded userspace: one owner slot.
        pub fn current_cpu_idx() -> usize {
            0
        }
    }
}
// KEYS: ClientHello extension parsing (pure).
#[path = "../src/kernel/crypto.rs"]
mod kernel_crypto;
#[path = "../src/kernel/key_hierarchy.rs"]
mod kernel_key_hierarchy;
#[path = "../src/kernel/keystore.rs"]
mod kernel_keystore;
#[path = "../src/kernel/rng/health.rs"]
mod kernel_rng_health;
#[path = "../src/kernel/security.rs"]
mod kernel_security;
#[allow(dead_code)]
#[path = "../src/kernel/tls_hello_ext.rs"]
mod kernel_tls_hello_ext;
// PQC-3 (2026-10-10): hybrid X25519MLKEM768 KEM core (pure).
#[path = "../src/kernel/tls_pqc.rs"]
mod kernel_tls_pqc;
#[path = "../src/kernel/vision_preprocess.rs"]
mod kernel_vision_preprocess;
// Whose link, camera and theme a reset may touch (2026-12-24, pure).
#[path = "../src/kernel/script_marks.rs"]
mod kernel_script_marks;
// The webhook table an interpreter reset empties (2026-12-24, pure).
#[path = "../src/kernel/webhook_registry.rs"]
mod kernel_webhook_registry;
#[path = "support/fs_mem.rs"]
mod support_fs_mem;
// TIME (UCF TIME-001): audit.rs chain v2 encodes through audit_record.rs
// (pure) and stamps entries from the wall clock.
#[allow(dead_code)]
#[path = "../src/kernel/audit_record.rs"]
mod kernel_audit_record;
// ENT: RngError lives in the pure policy module.
#[path = "../build_support/pure.rs"]
mod build_support_pure;
#[cfg(feature = "cert-bundle")]
#[path = "../src/kernel/cert_bundle_svc.rs"]
mod kernel_cert_bundle_svc;
// Plan D Task 4 e2e (2026-11-26): Ctrl-C / Ctrl-X latch for busy work (pure).
#[path = "../src/kernel/busy_cancel_latch.rs"]
mod kernel_busy_cancel_latch;
// Task 2 review M7 (2026-11-26): HTTP status-line parser (pure).
#[path = "../src/kernel/http_status_line.rs"]
mod kernel_http_status_line;
// Plan D Task 2 (2026-11-26): online check-in policy leaf (pure).
#[cfg(feature = "cert-bundle")]
#[path = "../src/kernel/cert_sync_policy.rs"]
mod kernel_cert_sync_policy;
#[cfg(feature = "cert-bundle")]
use kernel_x509_spki as x509_spki;
#[path = "../src/kernel/fs_acl.rs"]
mod kernel_fs_acl;
// Its audit rows ask it for the hash of a path.
#[allow(dead_code)]
#[path = "../src/kernel/audit_path.rs"]
mod kernel_audit_path;
// fs_acl asks it "is this the DICOM store" (pure leaf).
#[allow(dead_code)]
#[path = "../src/kernel/med_chan.rs"]
mod kernel_med_chan;
// degraded-review I-2/I-4 (2026-11-27): persistence-OFF policy leaf.
#[path = "../src/kernel/fs_write_policy.rs"]
mod kernel_fs_write_policy;
#[path = "../src/kernel/persistence_policy.rs"]
mod kernel_persistence_policy;
#[allow(dead_code)]
#[path = "../src/kernel/rng/policy.rs"]
mod kernel_rng_policy;
#[cfg(feature = "cert-bundle")]
#[path = "../src/kernel/usb_export_cert.rs"]
mod usb_export_cert;
#[path = "../src/kernel/usb_export_rules.rs"]
mod usb_export_rules;
#[cfg(feature = "cert-bundle")]
#[path = "../src/kernel/x509_cert_info.rs"]
mod x509_cert_info;
// 2026-12-01: trust-bundle client policy (pure leaf + kernel layer); tls.rs
// consults the layer at the handshake and on live sessions.
#[cfg(feature = "cert-bundle")]
#[path = "../src/kernel/zt_bundle.rs"]
mod kernel_zt_bundle;
#[allow(dead_code)]
#[path = "../src/kernel/zt_policy.rs"]
mod kernel_zt_policy;
// Plan D Task 3 (2026-11-26): the REAL device identity (renewed-certificate
// overlay) + identity_material.  tls.rs keeps the fixed-identity stub at
// `kernel::device_identity` below; only the renewal API is re-exported from
// the real module, so cert_bundle_svc drives the real adoption path.
#[path = "../src/kernel/crypto_policy.rs"]
pub mod kernel_crypto_policy;
#[cfg(feature = "cert-bundle")]
#[path = "../src/kernel/device_identity.rs"]
mod kernel_device_identity;
#[path = "../src/kernel/hybrid_sig.rs"]
pub mod kernel_hybrid_sig;
#[cfg(feature = "cert-bundle")]
#[path = "../src/kernel/identity_material.rs"]
mod kernel_identity_material;
#[path = "../src/kernel/pqc_sig.rs"]
pub mod kernel_pqc_sig;
// Signed configuration files and their key roles (2026-12-25).
#[path = "../src/kernel/signed_conf.rs"]
mod kernel_signed_conf;
#[path = "../src/kernel/signed_conf_format.rs"]
pub mod kernel_signed_conf_format;
// Signed capability manifests (UCF SBX-001), 2026-12-24: the inline tests had
// never run.  Mounted beside the real capability registry they install into.
#[path = "."]
mod kernel_sandbox_host {
    #[path = "../src/kernel/sandbox/capability.rs"]
    pub mod capability;
    #[path = "../src/kernel/sandbox/manifest.rs"]
    pub mod manifest;
}

// ── Production import paths (`crate::kernel::…`) ────────────────────────────
mod kernel {
    pub use super::{
        kernel_crypto_policy as crypto_policy, kernel_hybrid_sig as hybrid_sig,
        kernel_pqc_sig as pqc_sig, kernel_signed_conf_format as signed_conf_format,
    };
    pub mod audit {
        pub use super::super::kernel_audit::*;
    }
    pub mod sandbox {
        pub use super::super::kernel_sandbox_host::capability;
    }
    /// The one primitive `sandbox/manifest.rs` needs, for classical (v1)
    /// manifests; `crypto_backend.rs` itself pulls in the hardware backends.
    pub mod crypto_backend {
        pub fn ed25519_verify(pk: &[u8; 32], msg: &[u8; 32], sig: &[u8; 64]) -> bool {
            use ed25519_dalek::{Signature, VerifyingKey};
            VerifyingKey::from_bytes(pk)
                .is_ok_and(|vk| vk.verify_strict(msg, &Signature::from_bytes(sig)).is_ok())
        }
    }
    pub mod crypto {
        pub use super::super::kernel_crypto::*;
    }
    pub mod security {
        pub use super::super::kernel_security::*;
    }
    pub mod fs {
        pub use super::super::support_fs_mem::*;
    }
    pub mod fs_write_policy {
        pub use super::super::kernel_fs_write_policy::*;
    }
    pub mod fs_acl {
        pub use super::super::kernel_fs_acl::*;
    }
    pub mod audit_path {
        pub use super::super::kernel_audit_path::*;
    }
    /// No line of the console is worked on here.
    pub mod private_line {
        pub fn active() -> bool {
            false
        }
    }
    pub mod med_chan {
        pub use super::super::kernel_med_chan::*;
    }
    /// The one thing fs_acl needs from `python.rs` (which cannot build on
    /// a host): who the running code acts for.  A test sets it.
    pub mod python {
        use core::sync::atomic::{AtomicBool, Ordering};
        static AGENT: AtomicBool = AtomicBool::new(false);
        pub fn script_origin_is_agent() -> bool {
            AGENT.load(Ordering::Acquire)
        }
        pub fn sandbox_set_script_origin(agent: bool) {
            AGENT.store(agent, Ordering::Release);
        }
    }
    pub mod persistence_policy {
        pub use super::super::kernel_persistence_policy::*;
    }
    #[cfg(feature = "cert-bundle")]
    pub mod cert_bundle_svc {
        pub use super::super::kernel_cert_bundle_svc::*;
    }
    #[cfg(feature = "cert-bundle")]
    pub mod cert_sync_policy {
        pub use super::super::kernel_cert_sync_policy::*;
    }
    pub mod keystore {
        pub use super::super::kernel_keystore::*;
    }
    pub mod key_hierarchy {
        pub use super::super::kernel_key_hierarchy::*;
    }
    pub mod auth {
        pub use super::super::kernel_auth::*;
    }
    /// Provisioned-seed branding (the production `provisioned-hmac` posture):
    /// key_hierarchy then derives a stable root key exactly as a provisioned
    /// image does.  Values are CI-only.
    pub mod branding {
        pub const FS_KEY_PROVISIONING_SEED: Option<&[u8]> = Some(&[0x5A; 32]);
        pub const FS_KEY_PERSISTENCE_STRATEGY: &str = "provisioned-hmac";
        pub const DEVICE_ID: &str = "ci-host-device";
        pub const SERIAL_NUMBER: &str = "CI-0001";
        pub const MANUFACTURER: &str = "NexusAI CI";
        pub const MODEL: &str = "host-test";
        pub const CERT_ROOT_ED25519_PUBKEY: Option<&[u8]> = Some(&[0x11; 32]);
        pub const CERT_ROOT_MLDSA65_PUBKEY: Option<&[u8]> = Some(&[0x22; 1952]);
        pub const CERT_TENANT: Option<&str> = Some("11111111111111111111111111111111");
        pub const CERT_ROOT_LAB_MARKER: Option<&str> = None;
        pub const CERT_GROUP: Option<&str> = Some("22222222222222222222222222222222");
        // No check-in destination baked in: `sync_now` must report
        // NotConfigured; tests drive the check-in through `sync_via`.
        pub const CERT_SYNC_HOST: Option<&str> = None;
        pub const CERT_SYNC_PORT: u16 = 443;
        pub const CERT_SYNC_PIN_SHA256: Option<[u8; 32]> = None;
        // Renewed-identity adoption (Plan D Task 3): this board's enrolled
        // serial.  No PEM identity: tests load one via `init_for_test`.
        pub const CERT_BOARD_SERIAL: Option<&str> = Some("NXTEST-BOARD-0001");
        pub const TLS_KEY_PEM: Option<&[u8]> = None;
        pub const TLS_CERT_PEM: Option<&[u8]> = None;
    }
    #[cfg(feature = "cert-bundle")]
    pub mod identity_material {
        pub use super::super::kernel_identity_material::*;
    }
    #[cfg(feature = "cert-bundle")]
    pub mod x509_cert_info {
        pub use super::super::x509_cert_info::*;
    }
    pub mod zt_policy {
        pub use super::super::kernel_zt_policy::*;
    }
    #[cfg(feature = "cert-bundle")]
    pub mod zt_bundle {
        pub use super::super::kernel_zt_bundle::*;
    }
    pub mod tls {
        pub use super::super::kernel_tls::*;
    }
    pub mod ssh_crypto {
        pub use super::super::kernel_ssh_crypto::*;
    }
    pub mod tls_pinfile {
        pub use super::super::kernel_tls_pinfile::*;
    }
    pub mod tls_cv_verify {
        pub use super::super::kernel_tls_cv_verify::*;
    }
    pub mod x509_spki {
        pub use super::super::kernel_x509_spki::*;
    }
    /// miot device-certificate channel stand-in: no rotated certificate, so
    /// tls.rs uses its fallback path (signatures from src/kernel/miot.rs:618-682).
    pub mod tls_hello_ext {
        pub use super::super::kernel_tls_hello_ext::*;
    }
    pub mod tls_pqc {
        pub use super::super::kernel_tls_pqc::*;
    }
    /// Logging stand-in for audit.rs `log_boot_chain_verdict` (2026-10-23):
    /// records the last verdict line so host tests can assert the boot-time
    /// persisted-chain check emits the right outcome.
    pub mod logging {
        #[derive(Copy, Clone, PartialEq, Eq, Debug)]
        pub enum LogOutcome {
            Info,
            Success,
            Failure,
            Denied,
        }
        pub static LAST_ACTION: std::sync::Mutex<Option<(std::string::String, LogOutcome)>> =
            std::sync::Mutex::new(None);
        pub fn log_security(
            _tick: u64,
            _actor: &str,
            action: &str,
            _target: &str,
            outcome: LogOutcome,
            _reason: &str,
        ) {
            *LAST_ACTION.lock().unwrap() = Some((action.to_string(), outcome));
        }
    }
    /// KEYS device identity stand-in: a FIXED Ed25519 identity so tls.rs
    /// gets past its fail-closed identity check (tls.rs KEYS-5) and the
    /// server handshake can be driven on the host (PQC-3, 2026-10-10).  The
    /// served certificate is opaque bytes of a test-settable length — the
    /// server only embeds it; the overflow test uses a 3.8 KB one.
    pub mod device_identity {
        use ed25519_dalek::{Signer, SigningKey};
        use std::sync::atomic::{AtomicUsize, Ordering};
        pub const SEED: [u8; 32] = [0x77; 32];
        pub static SERVED_CERT_LEN: AtomicUsize = AtomicUsize::new(254);
        pub fn scheme() -> Option<[u8; 2]> {
            Some([0x08, 0x07])
        }
        pub fn with_served_cert<R>(f: impl FnOnce(&[u8]) -> R) -> Option<R> {
            let cert = alloc::vec![0x30u8; SERVED_CERT_LEN.load(Ordering::Relaxed)];
            Some(f(&cert))
        }
        pub fn sign_cert_verify(transcript: &[u8; 32]) -> Option<([u8; 2], alloc::vec::Vec<u8>)> {
            let sig = SigningKey::from_bytes(&SEED).sign(transcript);
            Some(([0x08, 0x07], sig.to_bytes().to_vec()))
        }
        /// Renewal API: the REAL module (Plan D Task 3).
        #[cfg(feature = "cert-bundle")]
        pub use super::super::kernel_device_identity::{
            adopt_renewed, adopt_renewed_from_boot_bundle, restore_renewed, served_identity,
            status, AdoptOutcome, RestoreOutcome,
        };
    }
    pub mod miot {
        pub fn get_active_cert_pem() -> Option<&'static [u8]> {
            None
        }
        pub fn pem_to_der(_pem: &[u8]) -> Option<alloc::vec::Vec<u8>> {
            None
        }
        pub fn clear_cert_reload_flag() {}
    }
    pub mod allocator {
        pub use super::super::kernel_allocator::*;
    }
    pub mod frame_allocator {
        pub use super::super::kernel_frame_allocator::*;
    }
    /// Memory-map stand-in: only the items allocator.rs / frame_allocator.rs import.
    pub mod memory {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Mutex, MutexGuard};
        pub const PAGE_SIZE_4K: usize = 4096;
        #[derive(Copy, Clone, Debug)]
        pub struct MemoryRange {
            pub start: usize,
            pub end: usize,
        }
        static FRAME_START: AtomicUsize = AtomicUsize::new(0);
        static FRAME_END: AtomicUsize = AtomicUsize::new(0);
        static SERIAL: Mutex<()> = Mutex::new(());
        /// Only `LinkedListAllocator::init()` reads this; tests use init_with_range.
        pub fn heap_range() -> MemoryRange {
            MemoryRange { start: 0, end: 0 }
        }
        pub fn frame_allocator_range() -> MemoryRange {
            MemoryRange {
                start: FRAME_START.load(Ordering::Acquire),
                end: FRAME_END.load(Ordering::Acquire),
            }
        }
        pub fn set_frame_range(start: usize, end: usize) {
            FRAME_START.store(start, Ordering::Release);
            FRAME_END.store(end, Ordering::Release);
        }
        pub fn serial() -> MutexGuard<'static, ()> {
            SERIAL.lock().unwrap_or_else(|e| e.into_inner())
        }
    }
    pub mod audit_record {
        pub use super::super::kernel_audit_record::*;
    }
    /// Interaction-log stub (2026-12-09, UCF LOG-007): `AuditLog::log` hands
    /// every row to the mirror; the stub records the calls so a test can
    /// assert the hook fires with the row's own fields.  The mirror's rules
    /// are host-tested in tests/interaction_log_tests.rs.
    pub mod interaction_svc {
        use std::sync::Mutex;
        pub static MIRRORED: Mutex<Vec<(u8, u32, String, u8, u32)>> = Mutex::new(Vec::new());
        pub fn mirror_audit(action: u8, user_id: u32, resource: &str, result: u8, data_hash: u32) {
            MIRRORED.lock().unwrap().push((
                action,
                user_id,
                resource.to_string(),
                result,
                data_hash,
            ));
        }
    }
    /// Wall clock stub: unset (stamp 0) — the chain tests compare bytes the
    /// kernel produced, so any stamp works as long as it is consistent.
    pub mod wallclock {
        pub fn audit_stamp() -> u64 {
            0
        }
        pub fn monotonic_ms() -> u64 {
            monotonic_secs() * 1_000
        }
        /// Host monotonic seconds (TIME's C-TIME monotonic source).
        pub fn monotonic_secs() -> u64 {
            use std::sync::OnceLock;
            static START: OnceLock<std::time::Instant> = OnceLock::new();
            START
                .get_or_init(std::time::Instant::now)
                .elapsed()
                .as_secs()
        }
        /// Host wall clock (TOTP step-up needs Unix time).
        pub fn now_unix_secs() -> Option<u64> {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs())
        }
        pub fn raise_floor(_unix_secs: u64) {}
        pub fn iso8601_utc(_secs: u64) -> [u8; 20] {
            *b"1970-01-01T00:00:00Z"
        }
    }
    /// Minimal stand-in for rbac's user registry (peer_pin.rs only asks
    /// whether a user id holds any clinical/log permission).
    pub mod rbac {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Permission {
            ReadPatientData,
            ViewSystemLogs,
            ViewAuditLog,
        }
        pub struct UserRegistry;
        impl UserRegistry {
            pub fn has_permission(&self, _user_id: u32, _perm: Permission) -> bool {
                true
            }
        }
        pub fn with_user_registry<R>(f: impl FnOnce(&UserRegistry) -> R) -> R {
            f(&UserRegistry)
        }
    }
    /// Deterministic stand-in for `kernel::rng::getrandom` (FEAT_RNG and the
    /// ChaCha20 DRBG live in rng/mod.rs, which has inline asm; ENT owns it).
    /// Tests need a stable non-zero stream, not entropy.
    pub mod rng {
        pub use super::super::kernel_rng_policy::RngError;
        use std::sync::atomic::{AtomicU64, Ordering};
        /// C-ENTROPY fallible draw (ENT); the host stream never fails.
        pub fn try_getrandom(buf: &mut [u8]) -> Result<(), RngError> {
            getrandom(buf);
            Ok(())
        }
        pub fn getrandom(buf: &mut [u8]) {
            static STATE: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);
            for chunk in buf.chunks_mut(8) {
                let mut x = STATE.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
                x ^= x >> 12;
                x ^= x << 25;
                x ^= x >> 27;
                let v = x.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes();
                chunk.copy_from_slice(&v[..chunk.len()]);
            }
        }
        pub mod health {
            pub use super::super::super::kernel_rng_health::*;
        }
    }
    pub mod agentic_seed {
        pub use super::super::kernel_agentic_seed::*;
    }
    pub mod agent_manifest {
        pub use super::super::kernel_agent_host::agent_manifest::*;
    }
    pub mod agent_registry {
        pub use super::super::kernel_agent_host::agent_registry::*;
    }
    pub mod agent_policy {
        pub use super::super::kernel_agent_host::agent_policy::*;
    }
}

mod drivers {
    /// Host UART: records text instead of touching MMIO.
    pub mod uart {
        pub struct Uart;
        impl Uart {
            pub fn new() -> Self {
                Uart
            }
            pub fn write_line(&mut self, msg: &str) {
                super::super::uart_capture::push(msg);
                super::super::uart_capture::push("\n");
            }
        }
        impl core::fmt::Write for Uart {
            fn write_str(&mut self, s: &str) -> core::fmt::Result {
                super::super::uart_capture::push(s);
                Ok(())
            }
        }
    }
}

/// Everything the mounted modules printed to the host UART.
mod uart_capture {
    use std::sync::Mutex;
    static TEXT: Mutex<String> = Mutex::new(String::new());
    pub fn push(s: &str) {
        TEXT.lock().unwrap_or_else(|e| e.into_inner()).push_str(s);
    }
    pub fn contains(needle: &str) -> bool {
        TEXT.lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(needle)
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

mod audit_shim_contract_tests {
    use crate::kernel::audit::{self, AuditAction, AuditResult};

    #[test]
    fn audit_log_signature_matches_kernel() {
        // The kernel_unit_tests.rs stub took `_tick: u64` first; the kernel
        // takes `user_id: u32`.  This line stops compiling if they diverge.
        let _f: fn(u32, AuditAction, &'static str, AuditResult, u32) = audit::audit_log;
    }

    #[test]
    fn recorder_sees_rows_in_order() {
        let since = audit::mark();
        audit::audit_log(
            42,
            AuditAction::DataRead,
            "ci_shim_probe_a",
            AuditResult::Success,
            7,
        );
        audit::audit_log(
            42,
            AuditAction::ConfigChange,
            "ci_shim_probe_b",
            AuditResult::Denied,
            8,
        );
        let a = audit::assert_logged(since, "DATA_READ", "ci_shim_probe_a", "SUCCESS");
        assert_eq!((a.user_id, a.data_hash), (42, 7));
        audit::assert_logged(since, "CONFIG_CHANGE", "ci_shim_probe_b", "DENIED");
        audit::assert_not_logged(since, "ci_shim_probe_never");
        let ours: Vec<_> = audit::records_since(since)
            .into_iter()
            .filter(|r| r.resource.starts_with("ci_shim_probe_"))
            .collect();
        assert_eq!(ours[0].resource, "ci_shim_probe_a");
        assert_eq!(ours[1].resource, "ci_shim_probe_b");
    }

    /// Wasm app sandbox (2026-11-04): each `app run` writes a start and an end
    /// row under its own action.  32 IommuFault is taken, so 33 — never moves.
    #[test]
    fn audit_app_run_value_and_name() {
        assert_eq!(AuditAction::AppRun as u8, 33);
        assert_eq!(AuditAction::AppRun.as_str(), "APP_RUN");
        let since = audit::mark();
        audit::audit_log(
            0,
            AuditAction::AppRun,
            "app_run_end",
            AuditResult::Success,
            0x0100_0007,
        );
        let r = audit::assert_logged(since, "APP_RUN", "app_run_end", "SUCCESS");
        assert_eq!(r.data_hash, 0x0100_0007);
        assert!(audit::AUDIT_LOG.verify_chain().is_ok());
    }

    /// IOMMU isolation (2026-11-01): an NPU DMA fault is its own audit action.
    /// 29 TimeSet / 30 SystemReset / 31 ConsoleCommand are taken, so the next
    /// free discriminant is 32 — chain records are append-only across boots,
    /// so the value must never move.  The row must also survive the recorder
    /// (the real `audit_log` → chain path) under its wire name.
    #[test]
    fn audit_iommu_fault_value_and_name() {
        assert_eq!(AuditAction::IommuFault as u8, 32);
        assert_eq!(AuditAction::IommuFault.as_str(), "IOMMU_FAULT");
        let since = audit::mark();
        audit::audit_log(
            0,
            AuditAction::IommuFault,
            "ci_iommu_fault_probe",
            AuditResult::Denied,
            0x1000_0000,
        );
        let r = audit::assert_logged(since, "IOMMU_FAULT", "ci_iommu_fault_probe", "DENIED");
        assert_eq!(r.data_hash, 0x1000_0000);
        assert!(audit::AUDIT_LOG.verify_chain().is_ok());
    }

    /// I2C/SPI app access (2026-11-04): one HW_BUS_ACCESS row per app bus
    /// open.  34, not 33: main took 33 for `AppRun` (f27ee30e, Wasm apps) the
    /// same day, and chain records are append-only, so the value must never
    /// move once shipped.
    #[test]
    fn audit_hw_bus_access_value_and_name() {
        assert_eq!(AuditAction::HwBusAccess as u8, 34);
        assert_eq!(AuditAction::HwBusAccess.as_str(), "HW_BUS_ACCESS");
        let since = audit::mark();
        audit::audit_log(
            7,
            AuditAction::HwBusAccess,
            "hw_bus/open",
            AuditResult::Success,
            0x1234,
        );
        let r = audit::assert_logged(since, "HW_BUS_ACCESS", "hw_bus/open", "SUCCESS");
        assert_eq!(r.data_hash, 0x1234);
    }

    /// Interaction log anchor (2026-12-09): 38 is append-only once shipped,
    /// and every audit row reaches the interaction-log mirror hook.
    #[test]
    fn audit_interaction_value_name_and_mirror_hook() {
        assert_eq!(AuditAction::Interaction as u8, 38);
        assert_eq!(AuditAction::Interaction.as_str(), "INTERACTION");
        let since = audit::mark();
        audit::audit_log(
            9,
            AuditAction::Interaction,
            "io/llm-local",
            AuditResult::Failure,
            0xA1B2_C3D4,
        );
        let r = audit::assert_logged(since, "INTERACTION", "io/llm-local", "FAILURE");
        assert_eq!(r.data_hash, 0xA1B2_C3D4);
        let mirrored = crate::kernel::interaction_svc::MIRRORED.lock().unwrap();
        assert!(mirrored.contains(&(38, 9, "io/llm-local".to_string(), 1, 0xA1B2_C3D4)));
    }

    /// Redundancy group (2026-12-09): 39 is append-only once shipped.
    #[test]
    fn audit_redundancy_value_and_name() {
        assert_eq!(AuditAction::Redundancy as u8, 39);
        assert_eq!(AuditAction::Redundancy.as_str(), "REDUNDANCY");
        let since = audit::mark();
        audit::audit_log(
            0,
            AuditAction::Redundancy,
            "group/leader",
            AuditResult::Success,
            7,
        );
        let r = audit::assert_logged(since, "REDUNDANCY", "group/leader", "SUCCESS");
        assert_eq!(r.data_hash, 7);
    }

    /// Real-time detection (2026-12-09): 40 is append-only once shipped.
    #[test]
    fn audit_detect_value_and_name() {
        assert_eq!(AuditAction::Detect as u8, 40);
        assert_eq!(AuditAction::Detect.as_str(), "DETECT");
        let since = audit::mark();
        audit::audit_log(0, AuditAction::Detect, "detect/on", AuditResult::Success, 9);
        let r = audit::assert_logged(since, "DETECT", "detect/on", "SUCCESS");
        assert_eq!(r.data_hash, 9);
    }

    /// Medical message channels (2026-12-06): 37 is append-only once shipped.
    #[test]
    fn audit_med_stream_value_and_name() {
        assert_eq!(AuditAction::MedStream as u8, 37);
        assert_eq!(AuditAction::MedStream.as_str(), "MED_STREAM");
        let since = audit::mark();
        audit::audit_log(
            0,
            AuditAction::MedStream,
            "medstream/mllp/refused",
            AuditResult::Denied,
            3,
        );
        let r = audit::assert_logged(since, "MED_STREAM", "medstream/mllp/refused", "DENIED");
        assert_eq!(r.data_hash, 3);
    }

    /// Safety link (2026-11-21): 36 is append-only once shipped.
    #[test]
    fn audit_safety_link_value_and_name() {
        assert_eq!(AuditAction::SafetyLink as u8, 36);
        assert_eq!(AuditAction::SafetyLink.as_str(), "SAFETY_LINK");
        let since = audit::mark();
        audit::audit_log(
            0,
            AuditAction::SafetyLink,
            "safety_link/alarm",
            AuditResult::Success,
            0x0300_0007,
        );
        let r = audit::assert_logged(since, "SAFETY_LINK", "safety_link/alarm", "SUCCESS");
        assert_eq!(r.data_hash, 0x0300_0007);
    }

    /// USB recording export (2026-11-16): one USB_EXPORT row per export
    /// event; 35 is append-only once shipped.
    #[test]
    fn audit_usb_export_value_and_name() {
        assert_eq!(AuditAction::UsbExport as u8, 35);
        assert_eq!(AuditAction::UsbExport.as_str(), "USB_EXPORT");
        let since = audit::mark();
        audit::audit_log(
            3,
            AuditAction::UsbExport,
            "usb_export/object_read",
            AuditResult::Success,
            0xBEEF,
        );
        let r = audit::assert_logged(since, "USB_EXPORT", "usb_export/object_read", "SUCCESS");
        assert_eq!(r.data_hash, 0xBEEF);
    }

    #[test]
    fn global_chain_verifies() {
        audit::audit_log(
            0,
            AuditAction::DataRead,
            "ci_chain_probe",
            AuditResult::Success,
            0,
        );
        assert!(audit::AUDIT_LOG.verify_chain().is_ok());
    }
}

mod crypto_real_tests {
    use crate::kernel::crypto::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn sha256_abc_known_answer() {
        // FIPS 180-4 Appendix B.1.
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn hmac_sha256_rfc4231_case2() {
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn crc32_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn aes256_gcm_round_trip_rejects_tamper_and_wrong_aad() {
        let key = AesKey::new(&[0x11; AES_KEY_SIZE]).unwrap();
        let blob = encrypt_aes256_gcm(&key, b"MRN-0042 glucose 5.4", b"hdr").unwrap();
        assert_eq!(blob.len(), GCM_IV_SIZE + 20 + GCM_TAG_SIZE);
        assert_eq!(
            decrypt_aes256_gcm(&key, &blob, b"hdr").unwrap(),
            b"MRN-0042 glucose 5.4"
        );
        let mut bad = blob.clone();
        bad[GCM_IV_SIZE] ^= 1;
        assert_eq!(
            decrypt_aes256_gcm(&key, &bad, b"hdr"),
            Err(CryptoError::AuthenticationTagMismatch)
        );
        assert_eq!(
            decrypt_aes256_gcm(&key, &blob, b"other"),
            Err(CryptoError::AuthenticationTagMismatch)
        );
        let again = encrypt_aes256_gcm(&key, b"MRN-0042 glucose 5.4", b"hdr").unwrap();
        assert_ne!(
            &blob[..GCM_IV_SIZE],
            &again[..GCM_IV_SIZE],
            "GCM nonce reused"
        );
    }
}

mod audit_persist_real_tests {
    use crate::kernel::audit::{self, AuditAction, AuditResult};
    use crate::kernel::fs;

    fn records(chain: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut off = 0;
        while off + 2 <= chain.len() {
            let len = u16::from_le_bytes([chain[off], chain[off + 1]]) as usize;
            out.push(chain[off + 2..off + 2 + len].to_vec());
            off += 2 + len;
        }
        out
    }

    fn probe(n: u32) -> audit::AuditEntry {
        audit::AuditEntry {
            timestamp: n + 1,
            user_id: 0,
            action: AuditAction::ConfigChange,
            resource: "ci_relink_probe",
            result: AuditResult::Success,
            data_hash: n,
            prev_entry_hash: [0u8; 32],
        }
    }

    /// 2026-11-04 (second-boot BROKEN/MISMATCH): rows logged before
    /// `init_persist` adopts the persisted seed (the RNG health row at boot)
    /// linked to an all-zero genesis, so from the second boot on the first
    /// in-memory entry failed `verify_chain` and the persisted chain broke at
    /// the boot boundary.  Re-linking those never-persisted rows to the
    /// adopted seed must leave a chain that verifies against it.
    #[test]
    fn relink_from_ties_pre_seed_rows_to_the_adopted_genesis() {
        let log = audit::AuditLog::new();
        for n in 0..3 {
            log.log(probe(n));
        }
        let seed = [0x5Au8; 32];
        assert_eq!(
            log.verify_chain_from(seed),
            Err(audit::ChainError::BrokenAt(0))
        );
        log.relink_from(seed);
        assert_eq!(log.verify_chain_from(seed), Ok(()));
        assert_eq!(
            log.get(2).map(|e| e.prev_entry_hash),
            Some(seed),
            "oldest entry links to the seed"
        );
    }

    /// 2026-11-04 (second-boot persisted MISMATCH, part 2): the seed sidecar
    /// is written BEFORE each flush batch, so after the last flush of a boot
    /// it lags the file's real tail.  The next boot must link to the hash of
    /// the last record actually in audit.chain, not to the lagging sidecar.
    #[test]
    fn boot_adopts_the_chain_files_tail_not_the_lagging_sidecar() {
        let _fs = fs::serial();
        fs::reset();
        audit::init_persist();
        for n in 0..3 {
            audit::audit_log(
                0,
                AuditAction::ConfigChange,
                "ci_tail_probe",
                AuditResult::Success,
                n,
            );
        }
        audit::flush_pending(64);
        let chain = fs::get("/var/log/audit.chain").expect("chain file written");
        let last = records(&chain).last().cloned().expect("a record");
        let tail: [u8; 32] =
            sha2::Digest::finalize(<sha2::Sha256 as sha2::Digest>::new_with_prefix(&last)).into();
        assert_eq!(audit::chain_tail_hash(), Some(tail));
        let sidecar = fs::get("/var/log/audit.seed").unwrap_or_default();
        assert_ne!(
            sidecar.as_slice(),
            tail.as_slice(),
            "precondition: the sidecar lags one batch"
        );
        audit::init_persist(); // the next boot's adoption step
        assert_eq!(audit::adopted_seed(), Some(tail));
        // 2026-11-17: a real second boot starts with an empty RAM ring.  This
        // process keeps the rows every earlier test logged, still linked to
        // the genesis in force before the adoption above, and a repeat
        // `init_persist` (correctly) never relinks.  Left like that, the
        // global seed and the global ring disagree and every later
        // `AUDIT_LOG.verify_chain()` in this binary fails (three tests in
        // `audit_shim_contract_tests`, in whatever order libtest runs them).
        // Put the ring back on the adopted seed, as an empty-ring boot would
        // find it.
        audit::AUDIT_LOG.relink_from(tail);
        assert!(audit::AUDIT_LOG.verify_chain().is_ok());
    }

    /// The pressure rule: drain regardless of idle/typing gates once a
    /// few rows wait, so a power cut loses little and a burst cannot overflow it.
    #[test]
    fn persist_pressure_starts_long_before_the_queue_is_full() {
        assert!(!audit::persist_pressure(audit::FLUSH_AT - 1));
        assert!(audit::persist_pressure(audit::FLUSH_AT));
        const { assert!(audit::FLUSH_AT * 8 < audit::PENDING_CAP) };
    }

    #[test]
    fn flush_pending_appends_the_serialised_entry() {
        let _fs = fs::serial();
        fs::reset();
        audit::init_persist();
        // Other tests log concurrently; retry, one flush writes 64 rows only.
        for _attempt in 0..5 {
            audit::flush_pending(64);
            audit::audit_log(
                9,
                AuditAction::DataWrite,
                "ci_persist_probe",
                AuditResult::Success,
                0xABCD,
            );
            let entry = (0..64)
                .filter_map(|i| audit::AUDIT_LOG.get(i))
                .find(|e| e.resource == "ci_persist_probe")
                .expect("probe entry in the in-memory ring");
            let mut expect = [0u8; audit::MAX_AUDIT_ENTRY_BYTES];
            let n = entry.serialize_for_chain(crate::kernel::wallclock::audit_stamp(), &mut expect);
            audit::flush_pending(64);
            let chain = fs::get("/var/log/audit.chain").expect("chain file written");
            // All but the link: this process begins a chain file per test, the
            // ring goes on.
            let same =
                |r: &[u8]| r.len() == n && r[..14] == expect[..14] && r[46..] == expect[46..n];
            if records(&chain).iter().any(|r| same(r)) {
                return;
            }
        }
        panic!("ci_persist_probe never reached /var/log/audit.chain");
    }

    /// A refused write loses nothing: the row waits and is written later
    /// (2026-12-24; it was dropped and broke the saved chain before).
    #[test]
    fn a_row_waits_while_the_file_cannot_be_written() {
        let _fs = fs::serial();
        fs::reset();
        audit::init_persist();
        audit::flush_pending(audit::PENDING_CAP);
        let before = audit::persist_dropped_count();
        fs::set_append_failure(true);
        audit::audit_log(
            9,
            AuditAction::DataWrite,
            "ci_persist_gap_probe",
            AuditResult::Success,
            1,
        );
        audit::flush_pending(64);
        assert!(audit::pending_rows() > 0, "still waiting, and visible");
        fs::set_append_failure(false);
        audit::flush_pending(audit::PENDING_CAP);
        assert_eq!(audit::persist_dropped_count(), before);
        let chain = fs::get("/var/log/audit.chain").expect("chain file written");
        let name = b"ci_persist_gap_probe";
        assert!(chain.windows(name.len()).any(|w| w == name));
        assert!(audit::verify_persisted().chain_ok);
    }

    // LOG-003 (2026-10-23): the on-device persisted-chain verifier used by
    // `audit verify` and the per-boot verdict.
    #[test]
    fn verify_persisted_clean_chain_is_ok() {
        let _fs = fs::serial();
        // The audit statics and fs shim are global and other tests
        // concurrently write/tamper the chain file (the pre-existing
        // flush_pending test retries for the same reason): retry until a
        // clean window is observed.
        for _attempt in 0..10 {
            fs::reset();
            audit::init_persist();
            audit::flush_pending(64);
            audit::audit_log(
                0,
                AuditAction::ConsoleCommand,
                "console",
                AuditResult::Success,
                0x1234,
            );
            audit::flush_pending(64);
            audit::flush_pending(64); // second pass writes the seed sidecar
            let v = audit::verify_persisted();
            if v.present
                && v.records > 0
                && v.chain_ok
                && (v.seed_matches_tail || v.seed_found)
                && v.is_ok()
            {
                return;
            }
        }
        panic!("never observed a clean persisted chain window");
    }

    /// Degraded final review m-1 (2026-11-27): after `format fs CONFIRM`
    /// resolved a degraded boot, the new chain's first rows and a sidecar
    /// naming the last of them are on the volume at once — a stale sidecar
    /// (the degraded session's last hash, in no file) used to make a power
    /// cut before the next idle flush read as MISMATCH at the next boot.
    #[test]
    fn operator_format_restart_anchors_the_new_chain_at_once() {
        let _fs = fs::serial();
        for _attempt in 0..10 {
            fs::reset();
            audit::init_persist();
            audit::audit_log(
                0,
                AuditAction::ConsoleCommand,
                "console",
                AuditResult::Success,
                1,
            );
            audit::flush_pending(64);
            audit::flush_pending(64); // the degraded session's sidecar
            fs::reset(); // the operator format: a new, empty volume
            let _ = audit::restart_persist_after_volume_format();
            audit::audit_log(
                0,
                AuditAction::DataDelete,
                "fs/fmt",
                AuditResult::Success,
                2,
            );
            audit::audit_log(
                0,
                AuditAction::ConfigChange,
                "fs/end",
                AuditResult::Failure,
                3,
            );
            audit::flush_and_anchor_after_volume_format(4);
            // No further flush: the power is cut here.
            let v = audit::verify_persisted();
            if v.present && v.records == 2 && v.chain_ok && v.seed_matches_tail && v.is_ok() {
                return;
            }
        }
        panic!("the new chain was never anchored by its own sidecar");
    }

    #[test]
    fn verify_persisted_detects_tamper() {
        let _fs = fs::serial();
        fs::reset();
        audit::init_persist();
        // Two entries: with a single record there is no in-file link to
        // break — the chain check compares each record's prev against the
        // recomputed hash of its predecessor.
        audit::audit_log(
            0,
            AuditAction::ConsoleCommand,
            "console",
            AuditResult::Success,
            1,
        );
        audit::audit_log(
            0,
            AuditAction::ConsoleCommand,
            "console",
            AuditResult::Success,
            2,
        );
        audit::flush_pending(64);
        let chain_len = fs::get("/var/log/audit.chain").expect("chain file").len();
        let mut chain = fs::get("/var/log/audit.chain").expect("chain file");
        assert!(chain_len > 10, "expected at least two records");
        // Flip a payload byte inside the first record (past its length
        // prefix): the next record's prev_entry_hash no longer matches.
        chain[5] ^= 0xFF;
        fs::put("/var/log/audit.chain", &chain);
        let v = audit::verify_persisted();
        assert!(!v.chain_ok, "tampered record must break the chain: {v:?}");
        assert!(!v.is_ok());
    }

    #[test]
    fn boot_verdict_logs_success_for_clean_chain() {
        let _fs = fs::serial();
        // Same global-state isolation retry as verify_persisted_clean_chain.
        for _attempt in 0..10 {
            fs::reset();
            audit::init_persist();
            audit::audit_log(
                0,
                AuditAction::ConsoleCommand,
                "console",
                AuditResult::Success,
                7,
            );
            audit::flush_pending(64);
            audit::flush_pending(64);
            audit::log_boot_chain_verdict();
            let last = crate::kernel::logging::LAST_ACTION.lock().unwrap().clone();
            if last
                == Some((
                    "persisted-chain-verify".to_string(),
                    crate::kernel::logging::LogOutcome::Success,
                ))
            {
                return;
            }
        }
        panic!("clean chain never logged a Success verdict");
    }
}

mod keystore_audit_tests {
    use crate::kernel::{audit, keystore};

    #[test]
    fn keystore_wrap_unwrap_emit_audit_rows() {
        let _s = keystore::test_serial();
        keystore::reset_for_tests();
        keystore::register_default_software_backend();
        let since = audit::mark();
        let blob = keystore::wrap(0x00C1_0001, &[0x42u8; 32]).expect("wrap");
        let plain = keystore::unwrap(0x00C1_0001, &blob).expect("unwrap");
        assert_eq!(plain.as_slice(), &[0x42u8; 32][..]);
        let w = audit::assert_logged(since, "CONFIG_CHANGE", "keystore_wrap", "SUCCESS");
        assert_eq!(w.data_hash, 0x00C1_0001);
        let u = audit::assert_logged(since, "DATA_READ", "keystore_unwrap", "SUCCESS");
        assert_eq!(u.data_hash, 0x00C1_0001);
    }
}

mod rng_health_audit_tests {
    use crate::kernel::audit;
    use crate::kernel::rng::health::{HealthMonitor, HealthState};

    #[test]
    fn rct_trip_emits_failure_row_with_tripped_code() {
        let m = HealthMonitor::new();
        let since = audit::mark();
        for _ in 0..50 {
            m.feed(0xEE);
        }
        assert_eq!(m.state(), HealthState::Tripped);
        let row = audit::assert_logged(since, "CONFIG_CHANGE", "rng_health", "FAILURE");
        assert_eq!(
            row.data_hash, 2,
            "data_hash carries HealthState::Tripped (2)"
        );
    }
}

mod management_key_tests {
    use crate::kernel::security::{self, KeyAlgorithm, KeyRole};
    use crate::kernel::{fs, hybrid_sig, pqc_sig, signed_conf_format as fmt};
    use crate::kernel_signed_conf::load_verified_with_cap_policy;

    const PATH: &str = "/var/nxmdm/incoming/profile.conf";
    const CURRENT: [u8; 32] = [0x51; 32];
    const NEXT: [u8; 32] = [0x52; 32];
    const CONFIG: [u8; 32] = [0x53; 32];

    fn provision(role: KeyRole, ed_slot: u32, pq_slot: u32, seed: &[u8; 32]) {
        let ed = ed25519_dalek::SigningKey::from_bytes(seed).verifying_key();
        security::provision_trusted_key(role, ed_slot, KeyAlgorithm::Ed25519, &ed.to_bytes())
            .unwrap();
        security::provision_pq_anchor(
            role,
            pq_slot,
            KeyAlgorithm::MlDsa65,
            &pqc_sig::public_mldsa65(seed),
        )
        .unwrap();
    }

    fn load(role: KeyRole, tag: u8, n: u64, ed: &[u8; 32], pq: &[u8; 32]) -> bool {
        let body = b"nxmdm 2";
        let prefix = fmt::build_signed_prefix_hybrid(body, PATH, tag, n);
        let mut sig = prefix.to_vec();
        sig.extend_from_slice(&hybrid_sig::sign_hybrid(ed, pq, &prefix));
        fs::put(PATH, body);
        fs::put(&format!("{PATH}.sig"), &sig);
        load_verified_with_cap_policy(PATH, role, 4096, false).is_ok()
    }

    /// A site's current key, or its next one, and nothing in between.
    #[test]
    fn a_profile_needs_one_whole_management_key_pair() {
        let _fs = fs::serial();
        // The sandbox tests keep their key in the same registry.
        let _keys = crate::kernel_sandbox_host::manifest::reset_for_tests();
        fs::reset();
        security::__test_reset_registry();
        let role = KeyRole::ManagementVerify;
        let tag = role as u8;
        assert_eq!(KeyRole::ManagementVerifyNext.signature_tag(), tag);
        provision(
            KeyRole::ConfigVerify,
            security::SLOT_CONFIG_VERIFY,
            security::SLOT_CONFIG_VERIFY_MLDSA65,
            &CONFIG,
        );
        assert!(!load(role, tag, 1, &CONFIG, &CONFIG), "no key provisioned");
        provision(
            role,
            security::SLOT_MANAGEMENT_VERIFY,
            security::SLOT_MANAGEMENT_VERIFY_MLDSA65,
            &CURRENT,
        );
        assert!(load(role, tag, 1, &CURRENT, &CURRENT));
        assert!(!load(role, tag, 2, &NEXT, &NEXT), "no next key provisioned");
        provision(
            KeyRole::ManagementVerifyNext,
            security::SLOT_MANAGEMENT_VERIFY_NEXT,
            security::SLOT_MANAGEMENT_VERIFY_NEXT_MLDSA65,
            &NEXT,
        );
        assert!(load(role, tag, 2, &NEXT, &NEXT));
        assert!(load(role, tag, 3, &CURRENT, &CURRENT));
        assert!(!load(role, tag, 4, &CURRENT, &NEXT), "a mix of two pairs");
        assert!(!load(role, tag, 4, &NEXT, &CURRENT), "a mix of two pairs");
        // The floor holds across both pairs.
        assert!(!load(role, tag, 2, &NEXT, &NEXT), "an older counter");
        // Neither key does the other's work.
        let config = KeyRole::ConfigVerify;
        assert!(load(config, config as u8, 4, &CONFIG, &CONFIG));
        assert!(!load(role, tag, 5, &CONFIG, &CONFIG));
        assert!(!load(role, config as u8, 5, &CONFIG, &CONFIG));
        assert!(!load(config, config as u8, 5, &CURRENT, &CURRENT));
        assert!(!load(role, config as u8, 5, &CURRENT, &CURRENT));
        security::__test_reset_registry();
        fs::reset();
    }
}

mod tls_pin_real_tests {
    use crate::kernel::{audit, fs, hybrid_sig, pqc_sig, security, tls, tls_pinfile};
    use ed25519_dalek::SigningKey;
    use std::sync::atomic::Ordering;

    const SEED: [u8; 32] = [0x37; 32];

    /// Signed ZTPN/ZTRV envelope per src/kernel/tls_pinfile.rs wire format.
    fn signed_pin_file(magic: &[u8; 4], counter: u64, entries: &[[u8; 32]]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(magic);
        body.push(2); // hybrid format_version
        body.extend_from_slice(&[0, 0, 0]);
        body.extend_from_slice(&counter.to_le_bytes());
        body.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for e in entries {
            body.extend_from_slice(e);
        }
        let sig = hybrid_sig::sign_hybrid(&SEED, &SEED, &body);
        body.extend_from_slice(&sig);
        body
    }

    #[test]
    fn client_pin_manifest_paths_are_fail_closed_and_audited() {
        let _fs = fs::serial();
        fs::reset();
        // KEYS: role-scoped slot (0xD605 PinManifestVerify) holding the
        // signer's PUBLIC key; provisioning returns Result.
        let pubkey = SigningKey::from_bytes(&SEED).verifying_key().to_bytes();
        let _ = security::provision_trusted_key(
            security::KeyRole::PinManifestVerify,
            tls_pinfile::PIN_VERIFY_KEY_ID,
            security::KeyAlgorithm::Ed25519,
            &pubkey,
        );
        let _ = security::provision_pq_anchor(
            security::KeyRole::PinManifestVerify,
            security::SLOT_PIN_MANIFEST_VERIFY_MLDSA65,
            security::KeyAlgorithm::MlDsa65,
            &pqc_sig::public_mldsa65(&SEED),
        );

        // 1. Missing manifest: fail closed (strict, empty) + DENIED row, code 1.
        let since = audit::mark();
        assert_eq!(
            tls::load_client_cert_pins_from_fs(),
            Err("pin manifest missing")
        );
        assert_eq!(tls::client_cert_pinning_status(), (true, 0));
        let row = audit::assert_logged(since, "CONFIG_CHANGE", "client_pin_manifest", "DENIED");
        assert_eq!(row.data_hash, 1);

        // 2. FS I/O error: fail closed + DENIED, code 2.
        fs::set_read_error(Some(fs::FsError::Corrupted));
        let since = audit::mark();
        assert_eq!(
            tls::load_client_cert_pins_from_fs(),
            Err("pin manifest io error")
        );
        assert_eq!(
            audit::assert_logged(since, "CONFIG_CHANGE", "client_pin_manifest", "DENIED").data_hash,
            2
        );
        fs::set_read_error(None);

        // 3. A maximum-size valid hybrid manifest must fit the read buffer.
        let counter = tls_pinfile::LAST_PIN_COUNTER.load(Ordering::Acquire) + 1;
        let entries = [[0xAB; 32]; tls_pinfile::MAX_ENTRIES];
        fs::put(
            tls::CLIENT_CERT_PIN_PATH,
            &signed_pin_file(b"ZTPN", counter, &entries),
        );
        let since = audit::mark();
        assert_eq!(
            tls::load_client_cert_pins_from_fs(),
            Ok(tls_pinfile::MAX_ENTRIES)
        );
        assert_eq!(
            tls::client_cert_pinning_status(),
            (true, tls_pinfile::MAX_ENTRIES)
        );
        let row = audit::assert_logged(since, "CONFIG_CHANGE", "client_pin_manifest", "SUCCESS");
        assert_eq!(
            row.data_hash,
            ((counter as u32) & 0xFFFF) | ((tls_pinfile::MAX_ENTRIES as u32) << 16)
        );

        // 4. Replaying the same manifest is a rollback: fail closed + DENIED.
        let since = audit::mark();
        assert_eq!(
            tls::load_client_cert_pins_from_fs(),
            Err("pin manifest rollback")
        );
        assert_eq!(tls::client_cert_pinning_status(), (true, 0));
        audit::assert_logged(since, "CONFIG_CHANGE", "client_pin_manifest", "DENIED");
    }
}

mod allocator_real_tests {
    use crate::kernel::allocator::LinkedListAllocator;
    use crate::kernel::audit;
    use core::alloc::{GlobalAlloc, Layout};

    fn heap(bytes: usize) -> LinkedListAllocator {
        let arena: &'static mut [u8] = Box::leak(vec![0u8; bytes + 64].into_boxed_slice());
        let start = (arena.as_ptr() as usize + 63) & !63;
        let a = LinkedListAllocator::new();
        a.init_with_range(start, start + bytes);
        a
    }
    unsafe fn ga_alloc(a: &LinkedListAllocator, size: usize) -> *mut u8 {
        unsafe {
            <LinkedListAllocator as GlobalAlloc>::alloc(
                a,
                Layout::from_size_align(size, 16).unwrap(),
            )
        }
    }
    unsafe fn ga_free(a: &LinkedListAllocator, p: *mut u8, size: usize) {
        unsafe {
            <LinkedListAllocator as GlobalAlloc>::dealloc(
                a,
                p,
                Layout::from_size_align(size, 16).unwrap(),
            )
        }
    }

    // 2026-12-31 (`mem pages`): the heap's end moves up when the page pool
    // hands memory over; blocks stay, the new room is usable and freeable.
    #[test]
    fn a_heap_whose_end_moved_up_allocates_and_frees_in_the_new_room() {
        const HALF: usize = 64 * 1024;
        let arena: &'static mut [u8] = Box::leak(vec![0u8; 2 * HALF + 64].into_boxed_slice());
        let start = (arena.as_ptr() as usize + 63) & !63;
        let a = LinkedListAllocator::new();
        a.init_with_range(start, start + HALF);
        unsafe {
            let p1 = ga_alloc(&a, 40 * 1024);
            assert!(!p1.is_null());
            assert!(ga_alloc(&a, 40 * 1024).is_null(), "no room before the move");
            assert!(!a.grow_end(start + HALF), "the same end is no growth");
            assert!(a.grow_end(start + 2 * HALF));
            assert_eq!(a.stats().heap_end, start + 2 * HALF);
            let p2 = ga_alloc(&a, 40 * 1024);
            let p3 = ga_alloc(&a, 30 * 1024);
            assert!(!p2.is_null() && !p3.is_null());
            assert!(a.contains(p3 as usize + 30 * 1024 - 1));
            core::ptr::write_bytes(p3, 0x5A, 30 * 1024);
            ga_free(&a, p2, 40 * 1024);
            ga_free(&a, p3, 30 * 1024);
            ga_free(&a, p1, 40 * 1024);
        }
        assert_eq!(a.bytes_in_use(), 0);
        assert_eq!(a.stats().bad_free_count, 0);
        // The three freed blocks merged across the old end: one block larger
        // than the heap was before the move fits.
        unsafe {
            let big = ga_alloc(&a, 100 * 1024);
            assert!(!big.is_null());
            ga_free(&a, big, 100 * 1024);
        }
    }

    #[test]
    fn freeing_everything_returns_bytes_in_use_to_zero() {
        // p1 is freed AFTER its physical successor p2 → successor-merge path.
        let a = heap(64 * 1024);
        unsafe {
            let p1 = ga_alloc(&a, 64);
            let p2 = ga_alloc(&a, 64);
            assert_eq!(
                p2 as usize,
                p1 as usize + 64 + 16,
                "bump blocks are adjacent"
            );
            ga_free(&a, p2, 64);
            ga_free(&a, p1, 64);
        }
        let st = a.stats();
        assert_eq!(
            st.bytes_freed, st.bytes_allocated,
            "successor merge must not double-count freed bytes"
        );
        assert_eq!(a.bytes_in_use(), 0);
    }

    /// 2026-11-13 model-switch admission: the what-if survey must predict
    /// exactly what a real free produces (board layout: freed hole, parked
    /// planner, freed hole, small bump tail).
    #[test]
    fn largest_if_freed_predicts_the_real_coalesced_block() {
        let a = heap(64 * 1024);
        unsafe {
            let dense = ga_alloc(&a, 8 * 1024);
            let planner = ga_alloc(&a, 2 * 1024);
            let planner_kv = ga_alloc(&a, 1024);
            let moe = ga_alloc(&a, 40 * 1024);
            let pin = ga_alloc(&a, 512); // unrelated live block after the hole
            ga_free(&a, dense, 8 * 1024);
            ga_free(&a, moe, 40 * 1024);
            // Two holes split by the planner: the bigger one wins today.
            assert_eq!(a.largest_allocatable(), 40 * 1024);
            // Nothing hypothetical -> identical to the plain survey.
            assert_eq!(a.largest_allocatable_if_freed(&[]), 40 * 1024);
            // Pointers outside this heap are ignored.
            assert_eq!(
                a.largest_allocatable_if_freed(&[0x10, usize::MAX]),
                40 * 1024
            );
            // Freeing only the planner pack joins it to the first hole.
            assert_eq!(
                a.largest_allocatable_if_freed(&[planner as usize]),
                40 * 1024
            );
            // Freeing pack + KV bridges both holes (sorted, per contract;
            // a duplicate is skipped).
            let predicted = a.largest_allocatable_if_freed(&[
                planner as usize,
                planner as usize,
                planner_kv as usize,
            ]);
            assert_eq!(predicted, (8 + 2 + 1 + 40) * 1024 + 3 * 16);
            // The survey freed nothing...
            assert_eq!(a.largest_allocatable(), 40 * 1024);
            // ...and the real frees produce exactly the predicted block.
            ga_free(&a, planner, 2 * 1024);
            ga_free(&a, planner_kv, 1024);
            assert_eq!(a.largest_allocatable(), predicted);
            let big = ga_alloc(&a, predicted);
            assert!(!big.is_null(), "the predicted block must be allocatable");
            ga_free(&a, big, predicted);
            ga_free(&a, pin, 512);
        }
        assert_eq!(a.bytes_in_use(), 0);
    }

    /// 2026-11-14: with tail reclamation a freed top block retreats the
    /// bump, so a request bigger than any single hole OR the old tail fits
    /// without a reboot (board: 2.86 GiB pack refused in a 4 GiB window).
    #[test]
    fn reclaim_tail_returns_freed_top_blocks_to_the_bump_tail() {
        let a = heap(64 * 1024);
        a.set_reclaim_tail(true);
        unsafe {
            let keep = ga_alloc(&a, 4 * 1024); // stays live at the bottom
            let x = ga_alloc(&a, 20 * 1024);
            let y = ga_alloc(&a, 30 * 1024);
            let tail_before = a.alloc_survey().1;
            assert!(tail_before < 12 * 1024);
            // What-if agrees with reality before anything is freed.
            let predicted = a.largest_allocatable_if_freed(&[x as usize, y as usize]);
            // Free the LOWER block first: it cannot reach the bump yet.
            ga_free(&a, x, 20 * 1024);
            assert_eq!(a.alloc_survey().1, tail_before);
            // Freeing the top block merges with x and retreats the bump.
            ga_free(&a, y, 30 * 1024);
            let (largest, tail, free_block, nodes) = a.alloc_survey();
            assert_eq!(nodes, 0, "merged run must leave the free list");
            assert_eq!(free_block, 0);
            assert_eq!(tail, largest);
            assert_eq!(tail, tail_before + (20 + 30) * 1024 + 2 * 16);
            assert_eq!(predicted, tail - 16, "what-if must match the real tail");
            // One block bigger than x, y, or the old tail now fits.
            let big = ga_alloc(&a, 58 * 1024);
            assert!(!big.is_null());
            assert_eq!(big as usize, x as usize, "reuses the reclaimed region");
            ga_free(&a, big, 58 * 1024);
            ga_free(&a, keep, 4 * 1024);
        }
        assert_eq!(a.bytes_in_use(), 0);
    }

    /// Freeing the last live block resets the heap to pristine even when
    /// alignment padding left gaps that coalescing cannot bridge.
    #[test]
    fn reclaim_tail_resets_an_empty_heap_across_alignment_gaps() {
        let a = heap(64 * 1024);
        a.set_reclaim_tail(true);
        let lay = |size, align| Layout::from_size_align(size, align).unwrap();
        unsafe {
            let p1 = <LinkedListAllocator as GlobalAlloc>::alloc(&a, lay(1000, 8));
            // 4096-aligned payload: padding gap between p1's end and p2's header.
            let p2 = <LinkedListAllocator as GlobalAlloc>::alloc(&a, lay(8 * 1024, 4096));
            let p3 = <LinkedListAllocator as GlobalAlloc>::alloc(&a, lay(1000, 8));
            assert!(!p1.is_null() && !p2.is_null() && !p3.is_null());
            let pristine = a.stats().heap_end - a.stats().heap_start;
            // Free bottom-up so nothing reaches the bump until the end.
            <LinkedListAllocator as GlobalAlloc>::dealloc(&a, p1, lay(1000, 8));
            <LinkedListAllocator as GlobalAlloc>::dealloc(&a, p2, lay(8 * 1024, 4096));
            assert!(a.largest_allocatable() < pristine - 16);
            <LinkedListAllocator as GlobalAlloc>::dealloc(&a, p3, lay(1000, 8));
            let (largest, tail, _, nodes) = a.alloc_survey();
            assert_eq!((largest, tail, nodes), (pristine, pristine, 0));
            // The whole window is one allocation again.
            let all = <LinkedListAllocator as GlobalAlloc>::alloc(&a, lay(pristine - 16, 8));
            assert!(!all.is_null());
            <LinkedListAllocator as GlobalAlloc>::dealloc(&a, all, lay(pristine - 16, 8));
        }
        assert_eq!(a.bytes_in_use(), 0);
    }

    /// Board 2026-11-14 layout: the outgoing model's hole at the bottom,
    /// then the planner pack, its KV and its restored snapshots as the
    /// ONLY live blocks.  Listing all of them predicts the pristine window;
    /// missing one (the original bug) predicts only the tail.
    #[test]
    fn what_if_sees_the_whole_window_when_the_listed_blocks_are_all_that_is_live() {
        let a = heap(64 * 1024);
        a.set_reclaim_tail(true);
        unsafe {
            let dense = ga_alloc(&a, 16 * 1024);
            let planner = ga_alloc(&a, 6 * 1024);
            let kv = ga_alloc(&a, 1024);
            let snap = ga_alloc(&a, 2 * 1024);
            ga_free(&a, dense, 16 * 1024);
            let window = a.stats().heap_end - a.stats().heap_start;
            let tail = a.alloc_survey().1;
            // Incomplete list: the snapshot still pins everything below it.
            assert_eq!(
                a.largest_allocatable_if_freed(&[planner as usize, kv as usize]),
                tail.max(16 * 1024 + 6 * 1024 + 1024 + 2 * 16)
            );
            // Complete list: the heap would be empty -> pristine window.
            let all = [planner as usize, kv as usize, snap as usize];
            assert_eq!(a.largest_allocatable_if_freed(&all), window);
            ga_free(&a, planner, 6 * 1024);
            ga_free(&a, kv, 1024);
            ga_free(&a, snap, 2 * 1024);
            assert_eq!(a.largest_allocatable(), window, "prediction must hold");
        }
    }

    fn lay(size: usize) -> Layout {
        Layout::from_size_align(size, 16).unwrap()
    }
    unsafe fn ga_realloc(a: &LinkedListAllocator, p: *mut u8, old: usize, new: usize) -> *mut u8 {
        unsafe { <LinkedListAllocator as GlobalAlloc>::realloc(a, p, lay(old), new) }
    }

    /// 2026-12-29: a growing buffer must not need old + new at once.
    #[test]
    fn realloc_grows_into_the_tail_and_the_next_free_block() {
        let _bucket = UNATTRIBUTED_BUCKET
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let a = heap(64 * 1024);
        unsafe {
            // 40 KiB grown to 60 KiB in a 64 KiB heap: impossible with a copy.
            let p = ga_alloc(&a, 40 * 1024);
            core::ptr::write_bytes(p, 0x5A, 40 * 1024);
            assert_eq!(ga_realloc(&a, p, 40 * 1024, 60 * 1024), p);
            assert!((0..40 * 1024).all(|i| *p.add(i) == 0x5A));
            assert_eq!(a.bytes_in_use(), 60 * 1024);
            ga_free(&a, p, 60 * 1024);
            assert_eq!(a.bytes_in_use(), 0);

            let x = ga_alloc(&a, 8 * 1024);
            let hole = ga_alloc(&a, 16 * 1024);
            let pin = ga_alloc(&a, 64);
            ga_free(&a, hole, 16 * 1024);
            assert_eq!(ga_realloc(&a, x, 8 * 1024, 12 * 1024), x);
            // The rest of the hole is still one usable free block.
            let rest = ga_alloc(&a, 12 * 1024);
            assert_eq!(rest as usize, x as usize + 12 * 1024 + 16);
            // Blocked by a live neighbour: moved, contents kept.
            *x = 7;
            let moved = ga_realloc(&a, x, 12 * 1024, 14 * 1024);
            assert!(!moved.is_null() && moved != x && *moved == 7);
            ga_free(&a, moved, 14 * 1024);
            ga_free(&a, rest, 12 * 1024);
            ga_free(&a, pin, 64);
        }
        assert_eq!(a.bytes_in_use(), 0);
        assert_eq!(a.stats().bad_free_count, 0);
    }

    #[test]
    fn realloc_shrink_returns_the_end_of_the_block() {
        let _bucket = UNATTRIBUTED_BUCKET
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for reclaim in [false, true] {
            let a = heap(64 * 1024);
            a.set_reclaim_tail(reclaim);
            unsafe {
                let p = ga_alloc(&a, 50 * 1024);
                assert_eq!(ga_realloc(&a, p, 50 * 1024, 4 * 1024), p);
                assert_eq!(a.bytes_in_use(), 4 * 1024);
                let q = ga_alloc(&a, 40 * 1024);
                assert!(!q.is_null(), "the cut-off end is allocatable");
                ga_free(&a, q, 40 * 1024);
                ga_free(&a, p, 4 * 1024);
            }
            assert_eq!(a.bytes_in_use(), 0);
        }
    }

    /// 2026-12-29: a double free linked the block to itself and hung the
    /// next allocation with interrupts masked.
    #[test]
    fn bad_frees_are_refused_and_counted() {
        let _bucket = UNATTRIBUTED_BUCKET
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let a = heap(64 * 1024);
        unsafe {
            let x = ga_alloc(&a, 1024);
            let y = ga_alloc(&a, 1024);
            let z = ga_alloc(&a, 1024);
            ga_free(&a, x, 1024);
            ga_free(&a, x, 1024); // on the list
            ga_free(&a, y, 1024);
            ga_free(&a, y, 1024); // swallowed by the merge with x
            assert_eq!(a.stats().bad_free_count, 2);
            assert_eq!(a.bytes_in_use(), 1024);
            let mut foreign = [0usize; 8];
            ga_free(&a, foreign.as_mut_ptr().add(4).cast(), 16);
            // A damaged size must not put live memory on the free list.
            *(z as *mut usize).sub(2) = 1 << 40;
            ga_free(&a, z, 1024);
            assert_eq!(a.stats().bad_free_count, 4);
            // The heap still works.
            let again = ga_alloc(&a, 2 * 1024);
            assert_eq!(again, x);
        }
    }

    /// Random alloc / realloc / free against a byte-pattern model.
    #[test]
    fn realloc_stress_keeps_contents_and_accounting() {
        let _bucket = UNATTRIBUTED_BUCKET
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for reclaim in [false, true] {
            let a = heap(1 << 20);
            a.set_reclaim_tail(reclaim);
            let mut live: Vec<(usize, usize, u8)> = Vec::new();
            let mut rng = 0x1234_5678_9ABC_DEF1u64;
            let mut next = |n: usize| {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                (rng % n as u64) as usize
            };
            let check = |p: usize, n: usize, tag: u8| unsafe {
                assert!((0..n).all(|i| *((p + i) as *const u8) == tag));
            };
            for step in 0..20_000usize {
                match next(3) {
                    0 => {
                        let n = 1 + next(20_000);
                        let p = unsafe { ga_alloc(&a, n) };
                        if !p.is_null() {
                            let tag = step as u8;
                            unsafe { core::ptr::write_bytes(p, tag, n) };
                            live.push((p as usize, n, tag));
                        }
                    }
                    1 if !live.is_empty() => {
                        let i = next(live.len());
                        let (p, n, tag) = live[i];
                        let m = 1 + next(40_000);
                        let q = unsafe { ga_realloc(&a, p as *mut u8, n, m) };
                        if !q.is_null() {
                            assert_eq!(q as usize % 16, 0);
                            check(q as usize, n.min(m), tag);
                            unsafe { core::ptr::write_bytes(q, tag, m) };
                            live[i] = (q as usize, m, tag);
                        }
                    }
                    _ if !live.is_empty() => {
                        let i = next(live.len());
                        let (p, n, tag) = live.swap_remove(i);
                        check(p, n, tag);
                        unsafe { ga_free(&a, p as *mut u8, n) };
                    }
                    _ => {}
                }
            }
            for (p, n, tag) in live {
                check(p, n, tag);
                unsafe { ga_free(&a, p as *mut u8, n) };
            }
            assert_eq!(a.bytes_in_use(), 0);
            assert_eq!(a.stats().bad_free_count, 0);
            assert_eq!(a.stats().alloc_count, a.stats().free_count);
            let window = a.stats().heap_end - a.stats().heap_start;
            let (big, tail, free, nodes) = a.alloc_survey();
            assert!(
                nodes <= 1 && big.max(tail) >= window / 2 - 64,
                "reclaim={reclaim} window={window} big={big} tail={tail} free={free} nodes={nodes}"
            );
        }
    }

    /// Default heaps (the low heap) keep the historical behaviour.
    #[test]
    fn tail_is_not_reclaimed_unless_enabled() {
        let a = heap(64 * 1024);
        unsafe {
            let x = ga_alloc(&a, 20 * 1024);
            let tail = a.alloc_survey().1;
            ga_free(&a, x, 20 * 1024);
            assert_eq!(a.alloc_survey().1, tail);
            assert_eq!(a.alloc_survey().2, 20 * 1024);
        }
    }

    #[test]
    fn exact_fit_reuses_the_freed_block() {
        let a = heap(64 * 1024);
        unsafe {
            let x = ga_alloc(&a, 128);
            ga_free(&a, x, 128);
            assert_eq!(ga_alloc(&a, 128), x);
        }
    }

    #[test]
    fn large_free_block_is_split_and_its_tail_reused() {
        let a = heap(64 * 1024);
        unsafe {
            let big = ga_alloc(&a, 1024);
            let _pin = ga_alloc(&a, 16);
            ga_free(&a, big, 1024);
            let s1 = ga_alloc(&a, 64);
            assert_eq!(s1, big, "best fit takes the freed block");
            let s2 = ga_alloc(&a, 64);
            assert_eq!(
                s2 as usize,
                big as usize + 64 + 16,
                "remainder became a free block after its header"
            );
        }
    }

    #[test]
    fn owner_tagging_attributes_alloc_and_free_to_the_original_owner() {
        use crate::kernel::allocator::{owner_in_use_bytes, set_current_owner, OWNER_UNATTRIBUTED};
        let a = heap(64 * 1024);
        // Buckets 0..7 move ONLY while some test has set a non-default owner
        // (parallel tests otherwise stamp the unattributed bucket), so keep
        // the tagged windows atomic-tight and the assertions
        // interference-tolerant (>=, never exact equality against another
        // thread's traffic).
        let owner = 3u8; // OtaManager bucket
        let freer = 5u8; // AgentControl bucket — must NOT be charged
                         // The current owner is process-wide, so an allocation made by another
                         // test thread inside the tagged window is charged to `owner` too and
                         // can hide the debit (CI coverage job, 2026-12-15).  The property is
                         // shown by one undisturbed attempt, so the measurement is repeated.
        let mut last = (0u64, 0u64);
        let mut shown = false;
        for _ in 0..200 {
            let (owner_after_alloc, owner_after_free) = unsafe {
                set_current_owner(owner);
                let p = ga_alloc(&a, 4096);
                let after_alloc = owner_in_use_bytes(owner as usize);
                // From here parallel allocs stamp `freer`/unattributed, never 3.
                set_current_owner(freer);
                ga_free(&a, p, 4096);
                let after_free = owner_in_use_bytes(owner as usize);
                set_current_owner(OWNER_UNATTRIBUTED);
                (after_alloc, after_free)
            };
            last = (owner_after_alloc, owner_after_free);
            if owner_after_alloc >= 4096 && owner_after_free + 4096 <= owner_after_alloc {
                shown = true;
                break;
            }
            std::thread::yield_now();
        }
        assert!(
            shown,
            "alloc must credit the owner bucket and a free by a different owner \
             must still debit the ORIGINAL owner: alloc={} after_free={}",
            last.0, last.1
        );
    }

    #[test]
    fn unattributed_allocs_land_in_the_catch_all_bucket() {
        let _bucket = UNATTRIBUTED_BUCKET
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        use crate::kernel::allocator::{owner_in_use_bytes, set_current_owner, OWNER_UNATTRIBUTED};
        let a = heap(64 * 1024);
        set_current_owner(OWNER_UNATTRIBUTED);
        let before = owner_in_use_bytes(OWNER_UNATTRIBUTED as usize);
        unsafe {
            let p = ga_alloc(&a, 1024);
            assert!(owner_in_use_bytes(OWNER_UNATTRIBUTED as usize) >= before + 1024);
            ga_free(&a, p, 1024);
        }
    }

    /// Board 2026-12-28: every HTTPS request was refused at 85 % of a
    /// 2880 MiB heap with 414 MiB free.
    #[test]
    fn https_is_refused_only_without_a_large_free_block() {
        use crate::kernel_allocator::{https_room, https_room_low};
        const MIB: usize = 1024 * 1024;
        assert_eq!(https_room(16 * MIB), 64 * MIB);
        assert!(!https_room_low(85, 414 * MIB, 16 * MIB));
        assert!(!https_room_low(99, 64 * MIB, 16 * MIB));
        assert!(https_room_low(80, 64 * MIB - 1, 16 * MIB));
        assert!(https_room_low(100, 0, MIB));
        // A web search caps its answer at 1 MiB and needs far less.
        assert!(!https_room_low(99, 4 * MIB, MIB));
        // A small heap under the threshold was never refused, and is not now.
        assert!(!https_room_low(79, 0, 16 * MIB));
    }

    /// The console warning (2026-12-14): once at the level, quiet while
    /// use stays high, armed again only ten points below it.
    #[test]
    fn heap_warning_fires_once_per_episode() {
        use crate::kernel_allocator::warn_step;
        assert_eq!(warn_step(80, 85, false), (false, false));
        assert_eq!(warn_step(84, 85, false), (false, false));
        assert_eq!(warn_step(85, 85, false), (true, true));
        assert_eq!(warn_step(99, 85, true), (false, true));
        assert_eq!(warn_step(80, 85, true), (false, true));
        assert_eq!(warn_step(75, 85, true), (false, true));
        assert_eq!(warn_step(74, 85, true), (false, false));
        assert_eq!(warn_step(60, 60, false), (true, true));
    }

    #[test]
    fn heap_warning_level_is_bounded_and_shown_at_login() {
        use crate::kernel_allocator::{
            login_line, pressure_warn_pct, set_pressure_warn_pct, PRESSURE_WARN_DEFAULT_PCT,
        };
        assert_eq!(pressure_warn_pct(), PRESSURE_WARN_DEFAULT_PCT);
        assert!(!set_pressure_warn_pct(49));
        assert!(!set_pressure_warn_pct(100));
        assert_eq!(pressure_warn_pct(), PRESSURE_WARN_DEFAULT_PCT);
        assert!(set_pressure_warn_pct(90));
        assert_eq!(pressure_warn_pct(), 90);
        assert!(set_pressure_warn_pct(PRESSURE_WARN_DEFAULT_PCT));

        let mut line = String::new();
        login_line(80, 85, &mut line);
        assert_eq!(line, "memory: heap 80% used");
        line.clear();
        login_line(91, 85, &mut line);
        assert_eq!(
            line,
            "memory: heap 91% used - above the warning level (85%)"
        );
    }

    #[test]
    fn oom_returns_null_and_is_audited_once_per_allocator() {
        let a = heap(4096);
        let since = audit::mark();
        let size = 0x0013_3370usize; // unique → unique audit data_hash
        unsafe {
            assert!(ga_alloc(&a, size).is_null());
            assert!(ga_alloc(&a, size).is_null());
        }
        assert_eq!(a.stats().oom_count, 2);
        let rows: Vec<_> = audit::records_since(since)
            .into_iter()
            .filter(|r| r.resource == "memory_oom" && r.data_hash == size as u32)
            .collect();
        assert_eq!(rows.len(), 1, "OOM is audited exactly once: {rows:?}");
        assert_eq!(rows[0].result, "FAILURE");
        assert!(crate::uart_capture::contains(
            "nexusai-allocator: OOM! size=1258352"
        ));
    }

    #[test]
    fn quiet_model_heap_oom_is_counted_but_not_audited() {
        let a = heap(4096);
        a.set_quiet_oom(true);
        let since = audit::mark();
        unsafe {
            assert!(ga_alloc(&a, 0x0013_3378).is_null());
        }
        assert_eq!(a.stats().oom_count, 1);
        assert!(audit::records_since(since)
            .iter()
            .all(|r| !(r.resource == "memory_oom" && r.data_hash == 0x0013_3378)));
    }

    #[test]
    fn largest_allocatable_tracks_bump_tail_and_freed_blocks() {
        // Fresh heap: everything is bump tail.
        let a = heap(256 * 1024);
        let full = a.largest_allocatable();
        assert_eq!(full, 256 * 1024);

        // p1 + p2 leave a ~32 KiB bump tail; freeing p1 (64 KiB) makes the
        // free list the winner; freeing p2 merges the adjacent free runs.
        unsafe {
            let p1 = ga_alloc(&a, 64 * 1024);
            let p2 = ga_alloc(&a, 160 * 1024);
            let after_two = a.largest_allocatable();
            assert!(after_two < 64 * 1024, "bump tail nearly consumed");
            ga_free(&a, p1, 64 * 1024);
            assert_eq!(a.largest_allocatable(), 64 * 1024);
            ga_free(&a, p2, 160 * 1024);
            // Adjacent frees merge back toward the whole heap.
            assert!(a.largest_allocatable() >= 224 * 1024);
        }

        // Uninitialized heap: zero, never a walk.
        let fresh = LinkedListAllocator::new();
        assert_eq!(fresh.largest_allocatable(), 0);
    }

    /// The owner-accounting counters are process-global: tests that churn
    /// the unattributed bucket must not interleave with the one asserting on it.
    static UNATTRIBUTED_BUCKET: std::sync::Mutex<()> = std::sync::Mutex::new(());

    unsafe fn al(a: &LinkedListAllocator, size: usize, align: usize) -> *mut u8 {
        unsafe {
            <LinkedListAllocator as GlobalAlloc>::alloc(
                a,
                Layout::from_size_align(size, align).unwrap(),
            )
        }
    }
    unsafe fn fr(a: &LinkedListAllocator, p: *mut u8, size: usize, align: usize) {
        unsafe {
            <LinkedListAllocator as GlobalAlloc>::dealloc(
                a,
                p,
                Layout::from_size_align(size, align).unwrap(),
            )
        }
    }

    /// Board 2026-11-14: switching dense -> MoE -> dense -> planner -> dense
    /// ran the NPU weight-staging heap dry ("weight-staging OOM - NPU matvec
    /// latched to CPU fallback"), earlier on every switch, although each
    /// model's staging was freed before the next one staged.  Each "model"
    /// here stages page-aligned buffers of ITS size interleaved with small
    /// per-entry vectors, then frees everything; either model alone uses
    /// well under half the heap, so every cycle must fit.
    #[test]
    fn page_aligned_staging_survives_repeated_model_switches() {
        let _bucket = UNATTRIBUTED_BUCKET
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        const HEAP: usize = 8 * 1024 * 1024;
        let a = heap(HEAP);
        // (buffer bytes, buffer count) per model; ~3 MiB each.
        let models: [(usize, usize); 3] = [(256 * 1024, 12), (96 * 1024, 30), (1024 * 1024, 3)];
        for cycle in 0..24 {
            let (bytes, count) = models[cycle % models.len()];
            let mut held: Vec<(*mut u8, usize, usize)> = Vec::new();
            for i in 0..count {
                let small = 1000 + 8 * ((cycle + i) % 7);
                unsafe {
                    let s = al(&a, small, 8);
                    assert!(!s.is_null(), "cycle {cycle}: small alloc {i} failed");
                    held.push((s, small, 8));
                    let b = al(&a, bytes, 4096);
                    assert!(
                        !b.is_null(),
                        "cycle {cycle}: page-aligned {bytes}-byte buffer {i}/{count} failed \
                         (largest allocatable {})",
                        a.largest_allocatable()
                    );
                    assert_eq!(b as usize % 4096, 0);
                    held.push((b, bytes, 4096));
                }
            }
            for (p, size, align) in held {
                unsafe { fr(&a, p, size, align) };
            }
        }
        // Everything is free again: it must have merged into one region.
        let (_, tail, largest_free, nodes) = a.alloc_survey();
        assert_eq!(
            nodes, 1,
            "freed staging did not coalesce ({nodes} free blocks)"
        );
        assert_eq!(largest_free + tail + 16, HEAP);
    }

    /// Randomized alloc/free over mixed sizes and alignments: live blocks
    /// never overlap, honour their alignment, keep their contents, and the
    /// heap coalesces to a single free region once everything is freed.
    #[test]
    fn mixed_alignment_stress_keeps_blocks_intact_and_coalesces() {
        let _bucket = UNATTRIBUTED_BUCKET
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        mixed_alignment_stress(false);
    }

    /// Same run on a heap with bump-tail reclamation (the MODEL_HEAP
    /// configuration): the alignment-gap free blocks must not confuse it.
    #[test]
    fn mixed_alignment_stress_with_tail_reclaim() {
        let _bucket = UNATTRIBUTED_BUCKET
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        mixed_alignment_stress(true);
    }

    fn mixed_alignment_stress(reclaim_tail: bool) {
        const HEAP: usize = 4 * 1024 * 1024;
        let a = heap(HEAP);
        a.set_reclaim_tail(reclaim_tail);
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let aligns = [8usize, 8, 8, 64, 4096];
        let mut live: Vec<(usize, usize, usize, u8)> = Vec::new(); // addr, size, align, tag
        for step in 0..20_000u32 {
            let do_alloc = live.len() < 8 || (live.len() < 160 && rnd() % 3 != 0);
            if do_alloc {
                let align = aligns[(rnd() % aligns.len() as u64) as usize];
                let size = match rnd() % 4 {
                    0 => 1 + (rnd() % 64) as usize,
                    1 => 64 + (rnd() % 2048) as usize,
                    2 => 4096 + (rnd() % 16384) as usize,
                    _ => 8192 * (1 + (rnd() % 6) as usize),
                };
                let p = unsafe { al(&a, size, align) };
                if p.is_null() {
                    continue; // genuinely full is allowed mid-run
                }
                let addr = p as usize;
                assert_eq!(addr % align, 0, "step {step}: misaligned");
                for &(o, os, _, _) in &live {
                    assert!(addr + size <= o || o + os <= addr, "step {step}: overlap");
                }
                let tag = (step % 251) as u8;
                unsafe { core::ptr::write_bytes(p, tag, size) };
                live.push((addr, size, align, tag));
            } else {
                let i = (rnd() % live.len() as u64) as usize;
                let (addr, size, align, tag) = live.swap_remove(i);
                let bytes = unsafe { core::slice::from_raw_parts(addr as *const u8, size) };
                assert!(
                    bytes.iter().all(|b| *b == tag),
                    "step {step}: contents clobbered"
                );
                unsafe { fr(&a, addr as *mut u8, size, align) };
            }
        }
        for (addr, size, align, tag) in live.drain(..) {
            let bytes = unsafe { core::slice::from_raw_parts(addr as *const u8, size) };
            assert!(bytes.iter().all(|b| *b == tag), "final: contents clobbered");
            unsafe { fr(&a, addr as *mut u8, size, align) };
        }
        if reclaim_tail {
            assert_eq!(a.largest_allocatable(), HEAP, "empty heap not pristine");
            return;
        }
        let (_, tail, largest_free, nodes) = a.alloc_survey();
        assert_eq!(nodes, 1, "heap did not coalesce ({nodes} free blocks)");
        assert_eq!(largest_free + tail + 16, HEAP);
    }
}

mod frame_allocator_real_tests {
    use crate::kernel::audit;
    use crate::kernel::frame_allocator::FrameAllocator;
    use crate::kernel::memory;

    fn frames(n: usize) -> FrameAllocator {
        let _g = memory::serial();
        let arena: &'static mut [u8] = Box::leak(vec![0xEEu8; (n + 1) * 4096].into_boxed_slice());
        let start = (arena.as_ptr() as usize + 4095) & !4095;
        memory::set_frame_range(start, start + n * 4096);
        let fa = FrameAllocator::new();
        fa.init();
        fa
    }

    fn frames_top_down(n: usize) -> (FrameAllocator, usize) {
        let arena: &'static mut [u8] = Box::leak(vec![0xEEu8; (n + 1) * 4096].into_boxed_slice());
        let start = (arena.as_ptr() as usize + 4095) & !4095;
        let fa = FrameAllocator::new();
        fa.init_range(start, start + n * 4096, true);
        (fa, start)
    }

    // 2026-12-31 (`page-pool-resize`): pages come from the top, the part
    // next to the heap stays untouched and only that part can be given away.
    #[test]
    fn top_down_pool_fills_from_the_top_and_gives_only_its_untouched_low_part() {
        let (fa, start) = frames_top_down(16);
        let end = start + 16 * 4096;
        assert_eq!(fa.alloc_frame(), Some(end - 4096));
        assert_eq!(fa.alloc_frames(3), Some(end - 4 * 4096));
        assert_eq!(fa.untouched_low(), 12 * 4096);
        // Not a whole page, more than is untouched, or reaching a used page.
        assert_eq!(fa.give_low(100), None);
        assert_eq!(fa.give_low(13 * 4096), None);
        assert_eq!(fa.give_low(8 * 4096), Some(start + 8 * 4096));
        assert_eq!(fa.stats().region_start, start + 8 * 4096);
        // The four pages left are handed out, none from the part given away.
        for _ in 0..4 {
            let f = fa.alloc_frame().expect("frame");
            assert!(f >= start + 8 * 4096 && f < end);
        }
        assert_eq!(fa.alloc_frame(), None);
        assert_eq!(fa.give_low(4096), None);
        // A freed page comes back; a page of the part given away is not taken.
        unsafe {
            fa.free_frame(end - 4096);
            fa.free_frame(start);
        }
        assert_eq!(fa.alloc_frame(), Some(end - 4096));
        assert_eq!(fa.alloc_frame(), None);
    }

    #[test]
    fn bottom_up_pool_gives_nothing_away() {
        let fa = frames(8);
        assert_eq!(fa.untouched_low(), 0);
        assert_eq!(fa.give_low(4096), None);
    }

    #[test]
    fn recycled_frame_is_first_out_aligned_and_zeroed() {
        let fa = frames(8);
        let f = fa.alloc_frame().expect("frame");
        assert_eq!(f % 4096, 0);
        unsafe {
            core::ptr::write_bytes(f as *mut u8, 0xAB, 4096);
            fa.free_frame(f);
        }
        let g = fa.alloc_frame().expect("recycled frame");
        assert_eq!(g, f, "free list hands the freed frame back first");
        let bytes = unsafe { core::slice::from_raw_parts(g as *const u8, 4096) };
        assert!(
            bytes.iter().all(|&b| b == 0),
            "recycled frame must be zeroed (cross-process leak)"
        );
    }

    /// Run free (2026-12-09): one splice keeps the list sorted, counts every
    /// frame, and a run overlapping a frame already freed falls back to the
    /// per-frame path (duplicate dropped, not double-listed).
    #[test]
    fn free_frames_run_splice_sorted_and_reusable() {
        let fa = frames(16);
        let a = fa.alloc_frames(4).expect("run a");
        let b = fa.alloc_frames(4).expect("run b");
        let one = fa.alloc_frame().expect("one");
        unsafe {
            fa.free_frame(one);
            fa.free_frames(b, 4);
            fa.free_frames(a, 4);
        }
        assert_eq!(fa.stats().free_list_len, 9);
        assert_eq!(fa.stats().frames_freed, 9);
        // Sorted: a contiguous 8-frame run a..b is found again.
        assert_eq!(fa.alloc_frames(8), Some(a));
        unsafe {
            fa.free_frames(a, 8);
            fa.free_frames(a + 4096, 2); // overlaps: per-frame duplicate guard
        }
        assert_eq!(fa.stats().free_list_len, 9, "no duplicate nodes");
    }

    /// A run that starts inside the region and runs past its end is not
    /// spliced: the per-frame path frees the in-region frames and ignores
    /// the rest (2026-12-09 review round 4).
    #[test]
    fn free_frames_partly_out_of_region_falls_back() {
        let fa = frames(4);
        let a = fa.alloc_frames(4).expect("whole region");
        unsafe { fa.free_frames(a + 2 * 4096, 4) };
        assert_eq!(fa.stats().free_list_len, 2, "only the two in-region frames");
        assert_eq!(fa.stats().frames_freed, 2);
    }

    #[test]
    fn exhaustion_returns_none_and_audits_once() {
        let fa = frames(2);
        let since = audit::mark();
        assert!(fa.alloc_frame().is_some());
        assert!(fa.alloc_frame().is_some());
        assert!(fa.alloc_frame().is_none());
        assert!(fa.alloc_frame().is_none());
        let n = audit::records_since(since)
            .iter()
            .filter(|r| r.resource == "frame_oom" && r.data_hash == 1)
            .count();
        assert_eq!(n, 1, "frame OOM is audited once per allocator");
    }
}

// ── TLS server handshake on the host (PQC-3, 2026-10-10) ───────────────────
mod tls_server_handshake_tests {
    use super::kernel::device_identity::SERVED_CERT_LEN;
    use super::kernel::ssh_crypto::hkdf_extract;
    use super::kernel::tls::{TlsSession, TlsState};
    use super::kernel::tls_hello_ext::hkdf_expand_label;
    use super::kernel::tls_pqc::{client_share, x25519_public, ClientKem, SERVER_SHARE_LEN};
    use sha2::{Digest, Sha256};
    use std::sync::atomic::Ordering;
    use std::sync::Mutex;
    use std::vec::Vec;

    /// SERVED_CERT_LEN is process-global: handshake tests run one at a time.
    static HS_LOCK: Mutex<()> = Mutex::new(());

    /// Minimal TLS 1.3 ClientHello handshake message (no record header):
    /// one cipher suite (0x1303), supported_versions {0x0304},
    /// signature_algorithms `sig_algs`, key_share `shares` (group, key).
    pub fn client_hello(shares: &[(u16, &[u8])], sig_algs: &[u8]) -> Vec<u8> {
        let mut exts = Vec::new();
        let mut push_ext = |t: u16, data: &[u8]| {
            exts.extend_from_slice(&t.to_be_bytes());
            exts.extend_from_slice(&(data.len() as u16).to_be_bytes());
            exts.extend_from_slice(data);
        };
        push_ext(0x002B, &[0x02, 0x03, 0x04]);
        let mut sa = (sig_algs.len() as u16).to_be_bytes().to_vec();
        sa.extend_from_slice(sig_algs);
        push_ext(0x000D, &sa);
        let mut list = Vec::new();
        for (g, k) in shares {
            list.extend_from_slice(&g.to_be_bytes());
            list.extend_from_slice(&(k.len() as u16).to_be_bytes());
            list.extend_from_slice(k);
        }
        let mut ks = (list.len() as u16).to_be_bytes().to_vec();
        ks.extend_from_slice(&list);
        push_ext(0x0033, &ks);

        let mut body = Vec::new();
        body.extend_from_slice(&[0x03, 0x03]);
        body.extend_from_slice(&[0x42; 32]); // client random
        body.push(0); // no session id
        body.extend_from_slice(&[0x00, 0x02, 0x13, 0x03]);
        body.extend_from_slice(&[0x01, 0x00]);
        body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
        body.extend_from_slice(&exts);
        let mut hs = vec![
            0x01,
            (body.len() >> 16) as u8,
            (body.len() >> 8) as u8,
            body.len() as u8,
        ];
        hs.extend_from_slice(&body);
        hs
    }

    pub fn record(content_type: u8, payload: &[u8]) -> Vec<u8> {
        let mut r = vec![content_type, 0x03, 0x03];
        r.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        r.extend_from_slice(payload);
        r
    }

    /// Split the session's queued output into (content_type, payload) records.
    pub fn parse_records(tx: &[u8]) -> Vec<(u8, Vec<u8>)> {
        let mut out = Vec::new();
        let mut p = 0;
        while p + 5 <= tx.len() {
            let len = u16::from_be_bytes([tx[p + 3], tx[p + 4]]) as usize;
            assert!(p + 5 + len <= tx.len(), "truncated record in tx_buf");
            out.push((tx[p], tx[p + 5..p + 5 + len].to_vec()));
            p += 5 + len;
        }
        assert_eq!(p, tx.len(), "tx_buf must contain whole records only");
        out
    }

    #[test]
    fn flight_that_overflows_tx_buf_fails_closed() {
        let _g = HS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // The PQ flight buffer is 16 KiB. A certificate large enough to exceed
        // it must still produce one fatal alert, never a truncated flight or a
        // classical retry.
        SERVED_CERT_LEN.store(15000, Ordering::Relaxed);
        let client_x = [0x09; 32];
        let kem = ClientKem::generate(&[0x11; 32], &[0x22; 32]);
        let hybrid = client_share(kem.ek_bytes(), &x25519_public(&client_x));
        let hello = client_hello(&[(0x11EC, &hybrid)], &[0x08, 0x07]);
        let mut s = TlsSession::empty();
        s.feed_data(&record(0x16, &hello));
        SERVED_CERT_LEN.store(254, Ordering::Relaxed);
        assert_eq!(s.state, TlsState::Error);
        // Capacity preflight refuses before ServerHello: no partial flight and
        // no classical retry, exactly one plaintext fatal handshake_failure.
        let recs = parse_records(&s.tx_buf[..s.tx_len]);
        assert_eq!(
            recs.len(),
            1,
            "only the alert is queued: {:?}",
            recs.iter().map(|r| (r.0, r.1.len())).collect::<Vec<_>>()
        );
        assert_eq!(recs[0].0, 0x15, "alert record");
        assert_eq!(recs[0].1, vec![2, 40], "fatal handshake_failure");
    }

    /// Internal pre-audit 2026-12-12, finding 1: decrypted application data
    /// is never truncated; past the hard cap the session fails closed.
    #[test]
    fn app_data_is_never_truncated() {
        let (key, iv) = ([7u8; 32], [9u8; 12]);
        let mut peer = TlsSession::empty();
        peer.test_set_keys(TlsState::Established, key, iv);
        let mut s = TlsSession::empty();
        s.test_set_keys(TlsState::Established, key, iv);
        // Three 10 KiB records in one feed: far over the old 4 KiB buffer.
        let mut wire = Vec::new();
        let mut sent = Vec::new();
        for r in 0..3u8 {
            let chunk: Vec<u8> = (0..10_240).map(|i| (i as u8) ^ r).collect();
            wire.extend(peer.test_encrypt(0x17, &chunk));
            sent.extend(chunk);
        }
        s.feed_data(&wire[..wire.len() / 2]);
        s.feed_data(&wire[wire.len() / 2..]);
        assert_eq!(s.state, TlsState::Established);
        let mut got = vec![0u8; sent.len() + 10];
        let n = s.read_app_data(&mut got);
        assert_eq!(&got[..n], &sent[..]);
        // An application that never reads: fatal alert, not silent loss.
        for _ in 0..8 {
            let rec = peer.test_encrypt(0x17, &[1u8; 16_000]);
            s.feed_data(&rec);
        }
        assert_eq!(s.state, TlsState::Error);
        assert!(s.rx_len <= super::kernel::tls::RX_HARD_CAP);
    }

    fn keyed(state: TlsState) -> (TlsSession, TlsSession) {
        let (key, iv) = ([5u8; 32], [6u8; 12]);
        let mut peer = TlsSession::empty();
        peer.test_set_keys(state, key, iv);
        let mut s = TlsSession::empty();
        s.test_set_keys(state, key, iv);
        (peer, s)
    }

    /// Findings 8 and 10: padded records are read, an all-zero plaintext,
    /// a ChangeCipherSpec after the handshake and a fatal close_notify fail.
    #[test]
    fn record_padding_and_alert_rules() {
        let (mut peer, mut s) = keyed(TlsState::Established);
        let rec = peer.test_encrypt(0x17, b"hello");
        s.feed_data(&rec);
        let mut out = [0u8; 16];
        let n = s.read_app_data(&mut out);
        assert_eq!(&out[..n], b"hello");
        // Padding: test_encrypt appends the type byte it is given (0 here),
        // so the inner plaintext is "hi", 0x17, then four zeros.
        let rec = peer.test_encrypt(0x00, &[b'h', b'i', 0x17, 0, 0, 0]);
        s.feed_data(&rec);
        assert_eq!(s.state, TlsState::Established);
        let n = s.read_app_data(&mut out);
        assert_eq!(&out[..n], b"hi");
        // All-zero plaintext: unexpected_message.
        let rec = peer.test_encrypt(0x00, &[0, 0, 0]);
        s.feed_data(&rec);
        assert_eq!(s.state, TlsState::Error);

        let (_, mut s) = keyed(TlsState::Established);
        s.feed_data(&record(0x14, &[1]));
        assert_eq!(s.state, TlsState::Error);

        let (mut peer, mut s) = keyed(TlsState::Established);
        let rec = peer.test_encrypt(0x15, &[2, 0]);
        s.feed_data(&rec);
        assert_eq!(s.state, TlsState::Error);
        let (mut peer, mut s) = keyed(TlsState::Established);
        let rec = peer.test_encrypt(0x15, &[1, 0]);
        s.feed_data(&rec);
        assert_eq!(s.state, TlsState::Closing);
    }

    /// Finding 3: the client flight must be Certificate, [CertificateVerify],
    /// Finished; anything else, or bytes after the Finished, fails.
    #[test]
    fn client_flight_order_is_enforced() {
        // Finished before Certificate.
        let (mut peer, mut s) = keyed(TlsState::WaitFinished);
        let mut f = vec![0x14, 0, 0, 32];
        f.extend(s.test_client_finished_after(&[]));
        let rec = peer.test_encrypt(0x16, &f);
        s.feed_data(&rec);
        assert_eq!(s.state, TlsState::Error);
        // Unknown handshake type.
        let (mut peer, mut s) = keyed(TlsState::WaitFinished);
        let rec = peer.test_encrypt(0x16, &[0x18, 0, 0, 1, 0]);
        s.feed_data(&rec);
        assert_eq!(s.state, TlsState::Error);
        // Empty Certificate, valid Finished, then trailing bytes.
        let (mut peer, mut s) = keyed(TlsState::WaitFinished);
        let cert = [0x0b, 0, 0, 4, 0, 0, 0, 0];
        let mut flight = cert.to_vec();
        flight.extend([0x14, 0, 0, 32]);
        flight.extend(s.test_client_finished_after(&cert));
        let mut trailing = flight.clone();
        trailing.extend([0x18, 0, 0, 0]);
        let rec = peer.test_encrypt(0x16, &trailing);
        s.feed_data(&rec);
        assert_eq!(s.state, TlsState::Error);
        // The same flight without the trailing bytes establishes.
        let (mut peer, mut s) = keyed(TlsState::WaitFinished);
        let rec = peer.test_encrypt(0x16, &flight);
        s.feed_data(&rec);
        assert_eq!(s.state, TlsState::Established);
    }

    /// Finding 9: a ClientHello split over two records is accepted, one
    /// with trailing bytes after its declared length is refused.
    #[test]
    fn client_hello_length_is_honoured() {
        let _g = HS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let kem = ClientKem::generate(&[0x11; 32], &[0x22; 32]);
        let hybrid = client_share(kem.ek_bytes(), &x25519_public(&[0x0D; 32]));
        let hello = client_hello(&[(0x11EC, &hybrid)], &[0x08, 0x07]);
        let mut s = TlsSession::empty();
        let cut = hello.len() / 2;
        s.feed_data(&record(0x16, &hello[..cut]));
        assert_eq!(s.state, TlsState::WaitClientHello);
        s.feed_data(&record(0x16, &hello[cut..]));
        assert_eq!(s.state, TlsState::WaitFinished);

        let mut extra = hello.clone();
        extra.extend([0x01, 0, 0, 0]);
        let mut s = TlsSession::empty();
        s.feed_data(&record(0x16, &extra));
        assert_eq!(s.state, TlsState::Error);
    }

    /// Internal pre-audit 2026-12-12, finding 2: a fatal alert earlier in a
    /// record ends the flight; a following Finished cannot establish it.
    #[test]
    fn finished_after_fatal_alert_does_not_establish() {
        let (key, iv) = ([3u8; 32], [4u8; 12]);
        let mut peer = TlsSession::empty();
        peer.test_set_keys(TlsState::WaitFinished, key, iv);
        let mut s = TlsSession::empty();
        s.test_set_keys(TlsState::WaitFinished, key, iv);
        // Malformed Certificate (length runs past its body) then Finished.
        // The Finished is VALID for the transcript (it would establish
        // the session on its own), so only the alert can stop it.
        let cert = [0x0b, 0, 0, 3, 0, 0xff, 0xff];
        let mut flight = cert.to_vec();
        flight.extend([0x14, 0, 0, 32]);
        flight.extend(s.test_client_finished_after(&cert));
        let rec = peer.test_encrypt(0x16, &flight);
        s.feed_data(&rec);
        assert_ne!(s.state, TlsState::Established);
    }

    #[test]
    fn large_certificate_never_causes_classical_downgrade() {
        let _g = HS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // A certificate larger than the old 4 KiB classical flight fits the
        // 16 KiB PQ flight. Offering X25519 as a second share must not downgrade
        // the negotiated group in a default build.
        SERVED_CERT_LEN.store(2700, Ordering::Relaxed);
        let client_x = [0x0D; 32];
        let kem = ClientKem::generate(&[0x11; 32], &[0x22; 32]);
        let hybrid = client_share(kem.ek_bytes(), &x25519_public(&client_x));
        let hello = client_hello(
            &[(0x11EC, &hybrid), (0x001D, &x25519_public(&client_x))],
            &[0x08, 0x07],
        );
        let mut s = TlsSession::empty();
        s.feed_data(&record(0x16, &hello));
        SERVED_CERT_LEN.store(254, Ordering::Relaxed);
        assert_eq!(s.state, TlsState::WaitFinished);
        assert_eq!(s.negotiated_group(), Some(0x11EC));
        let (group, share, _) = server_hello_key_share(&s.tx_buf[..s.tx_len]);
        assert_eq!((group, share.len()), (0x11EC, SERVER_SHARE_LEN));
    }

    /// Parse the server's first plaintext record (ServerHello) → (group, key, hs_msg).
    fn server_hello_key_share(tx: &[u8]) -> (u16, Vec<u8>, Vec<u8>) {
        let recs = parse_records(tx);
        let (ct, sh) = &recs[0];
        assert_eq!(*ct, 0x16, "first record is handshake");
        assert_eq!(sh[0], 0x02, "ServerHello");
        // 4 hdr + 2 ver + 32 random + 1 sid_len + sid + 2 suite + 1 comp + 2 ext_len
        let sid_len = sh[4 + 2 + 32] as usize;
        let mut p = 4 + 2 + 32 + 1 + sid_len + 2 + 1;
        let ext_len = u16::from_be_bytes([sh[p], sh[p + 1]]) as usize;
        p += 2;
        let end = p + ext_len;
        while p < end {
            let t = u16::from_be_bytes([sh[p], sh[p + 1]]);
            let l = u16::from_be_bytes([sh[p + 2], sh[p + 3]]) as usize;
            if t == 0x0033 {
                let g = u16::from_be_bytes([sh[p + 4], sh[p + 5]]);
                let kl = u16::from_be_bytes([sh[p + 6], sh[p + 7]]) as usize;
                assert_eq!(kl, l - 4);
                return (g, sh[p + 8..p + 8 + kl].to_vec(), sh.clone());
            }
            p += 4 + l;
        }
        panic!("no key_share in ServerHello");
    }

    fn fixed32(v: &[u8]) -> [u8; 32] {
        let mut out = [0u8; 32];
        out.copy_from_slice(&v[..32]);
        out
    }

    /// HKDF-Expand-Label (RFC 8446 §7.1) through the real tls_hello_ext helper.
    fn expand(secret: &[u8; 32], label: &[u8], context: &[u8]) -> [u8; 32] {
        let mut out = [0u8; 32];
        assert!(hkdf_expand_label(secret, label, context, &mut out));
        out
    }

    /// RFC 8446 §7.1 server handshake traffic KEY from the IKM and transcript.
    fn expected_server_hs_key(ikm: &[u8], client_hello: &[u8], server_hello: &[u8]) -> [u8; 32] {
        let early = hkdf_extract(&[], &[0u8; 32]);
        let empty_hash = Sha256::digest([]);
        let derived = expand(&early, b"derived", &empty_hash);
        let hs = hkdf_extract(&derived, ikm);
        let th = Sha256::digest([client_hello, server_hello].concat());
        let s_hs = expand(&hs, b"s hs traffic", &th);
        expand(&s_hs, b"key", &[])
    }

    #[test]
    fn hybrid_share_is_selected_and_keys_derive_from_the_64_byte_secret() {
        let _g = HS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let client_x = [0x0A; 32];
        let kem = ClientKem::generate(&[0x11; 32], &[0x22; 32]);
        let hybrid = client_share(kem.ek_bytes(), &x25519_public(&client_x));
        // X25519 first in the list: preference must still pick the hybrid.
        let hello = client_hello(
            &[(0x001D, &x25519_public(&client_x)), (0x11EC, &hybrid)],
            &[0x08, 0x07],
        );
        let mut s = TlsSession::empty();
        s.feed_data(&record(0x16, &hello));
        assert_eq!(s.state, TlsState::WaitFinished);
        assert_eq!(s.negotiated_group(), Some(0x11EC));
        let (group, share, sh_msg) = server_hello_key_share(&s.tx_buf[..s.tx_len]);
        assert_eq!(group, 0x11EC);
        assert_eq!(share.len(), SERVER_SHARE_LEN);
        let secret = kem
            .finish(&share, &client_x)
            .expect("server share decapsulates");
        let (server_write_key, _) = s.test_handshake_traffic_keys();
        assert_eq!(
            server_write_key,
            expected_server_hs_key(&secret[..], &hello, &sh_msg)
        );
    }

    #[test]
    fn x25519_only_client_is_refused_by_default() {
        let _g = HS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let client_x = [0x0B; 32];
        let hello = client_hello(&[(0x001D, &x25519_public(&client_x))], &[0x08, 0x07]);
        let mut s = TlsSession::empty();
        s.feed_data(&record(0x16, &hello));
        assert_eq!(s.state, TlsState::Error);
        assert_eq!(s.negotiated_group(), None);
        let recs = parse_records(&s.tx_buf[..s.tx_len]);
        assert_eq!(recs.len(), 1, "exactly one record: the alert");
        assert_eq!(recs[0].0, 0x15, "alert record");
        assert_eq!(recs[0].1, vec![2, 40], "fatal handshake_failure");
    }

    #[test]
    fn invalid_encapsulation_key_is_illegal_parameter_before_server_hello() {
        let _g = HS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut bad = [0u8; 1216];
        bad[..1184].copy_from_slice(&[0xFF; 1184]);
        bad[1184..].copy_from_slice(&x25519_public(&[0x0C; 32]));
        let hello = client_hello(
            &[(0x11EC, &bad), (0x001D, &x25519_public(&[0x0C; 32]))],
            &[0x08, 0x07],
        );
        let mut s = TlsSession::empty();
        s.feed_data(&record(0x16, &hello));
        assert_eq!(s.state, TlsState::Error);
        let recs = parse_records(&s.tx_buf[..s.tx_len]);
        assert_eq!(recs.len(), 1, "exactly one record: the alert");
        assert_eq!(recs[0].0, 0x15, "alert record");
        assert_eq!(recs[0].1, vec![2, 47], "fatal illegal_parameter");
    }

    #[test]
    fn all_zero_x25519_share_is_illegal_parameter() {
        let _g = HS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let kem = ClientKem::generate(&[0x11; 32], &[0x22; 32]);
        let hybrid = client_share(kem.ek_bytes(), &[0u8; 32]);
        let hello = client_hello(&[(0x11EC, &hybrid)], &[0x08, 0x07]);
        let mut s = TlsSession::empty();
        s.feed_data(&record(0x16, &hello));
        assert_eq!(s.state, TlsState::Error);
        let recs = parse_records(&s.tx_buf[..s.tx_len]);
        assert_eq!(recs[0].1, vec![2, 47]);
    }

    #[test]
    fn wrong_length_hybrid_share_is_illegal_parameter() {
        let _g = HS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let hello = client_hello(&[(0x11EC, &[0x01; 1215])], &[0x08, 0x07]);
        let mut s = TlsSession::empty();
        s.feed_data(&record(0x16, &hello));
        assert_eq!(s.state, TlsState::Error);
        let recs = parse_records(&s.tx_buf[..s.tx_len]);
        assert_eq!(recs[0].1, vec![2, 47]);
    }
}

mod agentic_seed_install_all_tests {
    use crate::kernel::agentic_seed::{self, InstallOutcome};
    use crate::kernel::fs;

    const MARKERS: &str = "/etc/agentic/.seed-shas";

    /// Maps the real `kernel::fs` read error surface onto `install_entry`'s
    /// `Result<Option<usize>, ()>` read contract: `BufferTooSmall` (and any
    /// other error on a path that actually resolves) is "exists but
    /// unreadable", never "absent" — only a clean `resolve_path` miss is.
    fn read_adapter(p: &str, out: &mut [u8]) -> Result<Option<usize>, ()> {
        match fs::read_file_path(p, out) {
            Ok(n) => Ok(Some(n)),
            Err(_) => match fs::resolve_path(p) {
                Ok(None) => Ok(None),
                _ => Err(()),
            },
        }
    }

    fn markers() -> agentic_seed::Markers {
        agentic_seed::parse_markers(
            core::str::from_utf8(&fs::get(MARKERS).expect("marker file written")).unwrap(),
        )
    }

    #[test]
    fn install_all_writes_every_seed_entry_once() {
        let _fs = fs::serial();
        fs::reset();
        let (written, refreshed, kept, failed) = agentic_seed::install_all("/etc/agentic");
        assert!(written > 0, "first install writes every entry");
        assert_eq!(refreshed, 0);
        assert_eq!(kept, 0);
        assert_eq!(failed, 0);
        let router = fs::get("/etc/agentic/router.json").expect("router.json installed");
        // ONE marker file, one line per entry, naming the installed bytes —
        // no per-file sidecars (EFS2's 32-byte name cap rules them out).
        let m = markers();
        assert_eq!(m.len(), written);
        assert_eq!(m["router.json"], agentic_seed::sha_hex(&router));
        assert!(fs::get("/etc/agentic/router.json.seed-sha").is_none());
        let raw = fs::get(MARKERS).unwrap();
        let text = core::str::from_utf8(&raw).unwrap();
        let paths: Vec<&str> = text.lines().map(|l| l.split_once(' ').unwrap().1).collect();
        let mut sorted = paths.clone();
        sorted.sort_unstable();
        assert_eq!(paths, sorted, "marker lines sorted by path");
    }

    #[test]
    fn install_all_is_idempotent_on_a_clean_reinstall() {
        let _fs = fs::serial();
        fs::reset();
        let (first_written, _, _, _) = agentic_seed::install_all("/etc/agentic");
        assert!(first_written > 0);
        let before = fs::get(MARKERS).unwrap();
        let (written, refreshed, kept, failed) = agentic_seed::install_all("/etc/agentic");
        assert_eq!(written, 0, "nothing left to write on an unmodified reseed");
        assert_eq!(refreshed, 0);
        assert_eq!(kept, 0);
        assert_eq!(failed, 0);
        assert_eq!(fs::get(MARKERS).unwrap(), before, "marker file unchanged");
    }

    #[test]
    fn install_all_keeps_an_operator_edit_through_a_reseed() {
        let _fs = fs::serial();
        fs::reset();
        agentic_seed::install_all("/etc/agentic");
        let old_marker = markers()["router.json"].clone();
        // Operator hand-edits router.json; the marker still names the
        // original seed hash, so a reseed must not clobber the edit.
        fs::put("/etc/agentic/router.json", b"{\"operator\":\"edit\"}");
        let (written, refreshed, kept, failed) = agentic_seed::install_all("/etc/agentic");
        assert_eq!(written, 0);
        assert_eq!(
            refreshed, 0,
            "every other unmodified entry is unchanged, not refreshed"
        );
        assert_eq!(kept, 1, "only the hand-edited router.json is kept");
        assert_eq!(failed, 0);
        assert_eq!(
            fs::get("/etc/agentic/router.json").unwrap(),
            b"{\"operator\":\"edit\"}"
        );
        assert_eq!(
            markers()["router.json"],
            old_marker,
            "a kept edit keeps its marker"
        );
    }

    /// `agent_registry`'s write paths call `forget_marker` before touching
    /// a file: from then on the file is operator-owned and every reseed
    /// keeps it, even when its bytes still equal the seed.
    #[test]
    fn forget_marker_makes_a_file_operator_owned() {
        let _fs = fs::serial();
        fs::reset();
        agentic_seed::install_all("/etc/agentic");
        assert!(markers().contains_key("router.json"));
        agentic_seed::forget_marker("/etc/agentic", "router.json").unwrap();
        let m = markers();
        assert!(!m.contains_key("router.json"));
        assert!(!m.is_empty(), "only that one line is dropped");
        // Forgetting an unknown path is a no-op.
        agentic_seed::forget_marker("/etc/agentic", "tools/nope.json").unwrap();
        assert_eq!(markers(), m);
        // The registry writes operator content right after forgetting: a
        // differing file with no marker is kept on every reseed.
        fs::put("/etc/agentic/router.json", b"{\"operator\":1}");
        let (written, refreshed, kept, failed) = agentic_seed::install_all("/etc/agentic");
        assert_eq!((written, refreshed, kept, failed), (0, 0, 1, 0));
        assert_eq!(
            fs::get("/etc/agentic/router.json").unwrap(),
            b"{\"operator\":1}"
        );
        assert!(!markers().contains_key("router.json"));
        // No marker file at all → nothing to forget.
        fs::reset();
        agentic_seed::forget_marker("/etc/agentic", "router.json").unwrap();
        assert!(fs::get(MARKERS).is_none());
    }

    /// Controller ruling (Task 7 review, fix 1): a real oversized operator
    /// file — bigger than the seed entry's read buffer, so
    /// `read_file_path` returns `BufferTooSmall` rather than `NotFound` —
    /// must be kept, not silently overwritten as if it were absent.
    #[test]
    fn install_all_fails_closed_on_an_oversized_operator_file() {
        use crate::kernel::agentic_seed::Entry;
        let _fs = fs::serial();
        fs::reset();
        // router.json's seed entry is a handful of bytes; an operator file
        // far larger than that (but still well under the 64 KiB floor
        // `install_entry` sizes its read buffer to) exercises the same
        // BufferTooSmall path a >64 KiB file would hit in production.
        let huge = vec![b'x'; 70_000];
        fs::put("/etc/agentic/router.json", &huge);
        let (written, refreshed, kept, failed) = agentic_seed::install_all("/etc/agentic");
        assert_eq!(
            kept, 1,
            "the oversized router.json must be kept, not written over"
        );
        // Every other seed entry is absent (fs::reset() wiped the FS), so
        // they still get written; only router.json itself is protected.
        assert!(written > 0);
        assert_eq!(refreshed, 0);
        assert_eq!(failed, 0);
        assert_eq!(fs::get("/etc/agentic/router.json").unwrap(), huge);
        assert!(
            !markers().contains_key("router.json"),
            "kept file gets no marker"
        );

        // Confirmed directly against install_entry too: Err(()) -> KeptOperatorEdit.
        let read_err = |_p: &str, _out: &mut [u8]| -> Result<Option<usize>, ()> { Err(()) };
        let write = |p: &str, b: &[u8]| -> bool { fs::upsert_file_path(p, b).is_ok() };
        let e = Entry {
            path: "router.json",
            bytes: b"{\"k\":8}",
        };
        let (o, m) = agentic_seed::install_entry("/etc/agentic", &e, None, &write, &read_err);
        assert!(matches!(o, InstallOutcome::KeptOperatorEdit));
        assert!(m.is_none());
    }

    /// The marker file itself follows the never-overwrite-what-you-cannot-
    /// read rule: unreadable → every existing file is treated as unmarked
    /// (kept), the marker file is left untouched, and the run reports one
    /// failure so the boot line shows it.
    #[test]
    fn install_all_fails_closed_on_an_unreadable_marker_file() {
        let _fs = fs::serial();
        fs::reset();
        agentic_seed::install_all("/etc/agentic");
        fs::put("/etc/agentic/router.json", b"{\"operator\":1}");
        let huge = vec![b'x'; 70_000];
        fs::put(MARKERS, &huge);
        let (written, refreshed, kept, failed) = agentic_seed::install_all("/etc/agentic");
        assert_eq!(written, 0);
        assert_eq!(refreshed, 0);
        // Seed-identical files read as unmodified copies (nothing to do);
        // the one that differs has no readable marker, so it is kept.
        assert_eq!(kept, 1, "the edited file is kept without a readable marker");
        assert_eq!(failed, 1, "the unreadable marker file is reported");
        assert_eq!(fs::get(MARKERS).unwrap(), huge, "and never overwritten");
        assert_eq!(
            fs::get("/etc/agentic/router.json").unwrap(),
            b"{\"operator\":1}"
        );
    }

    /// Task 8 review fix 4 (crash window): data files are written before
    /// the single `.seed-shas` write. A power loss in between leaves
    /// seed-identical files with no marker; the next boot must recognise
    /// them as seed copies — rewrite nothing, keep nothing, and record the
    /// missing markers — so later seed updates refresh them as usual.
    #[test]
    fn install_all_heals_a_marker_file_lost_in_a_crash() {
        let _fs = fs::serial();
        fs::reset();
        let (first_written, _, _, _) = agentic_seed::install_all("/etc/agentic");
        let healthy = fs::get(MARKERS).unwrap();
        let router_before = fs::get("/etc/agentic/router.json").unwrap();
        fs::delete_path(MARKERS).unwrap();
        let (written, refreshed, kept, failed) = agentic_seed::install_all("/etc/agentic");
        assert_eq!((written, refreshed, kept, failed), (0, 0, 0, 0));
        assert_eq!(
            fs::get(MARKERS).unwrap(),
            healthy,
            "every marker re-recorded"
        );
        assert_eq!(markers().len(), first_written);
        assert_eq!(fs::get("/etc/agentic/router.json").unwrap(), router_before);
    }

    /// Task 8 review fix 6: a seed archive that fails its integrity checks
    /// installs nothing and reports one failure (boot line `failed=1`).
    #[test]
    fn install_seed_reports_a_corrupt_archive_as_one_failure() {
        let _fs = fs::serial();
        fs::reset();
        let mut bad = agentic_seed::SEED.to_vec();
        let n = bad.len();
        bad[n - 1] ^= 1;
        assert_eq!(
            agentic_seed::install_seed("/etc/agentic", &bad),
            (0, 0, 0, 1)
        );
        assert_eq!(
            agentic_seed::install_seed("/etc/agentic", b"NOPE"),
            (0, 0, 0, 1)
        );
        assert!(fs::get("/etc/agentic/router.json").is_none());
        assert!(fs::get(MARKERS).is_none());
    }

    #[test]
    fn install_entry_four_outcomes_against_the_real_fs_backend() {
        use crate::kernel::agentic_seed::Entry;
        let _fs = fs::serial();
        fs::reset();
        let write = |p: &str, b: &[u8]| -> bool { fs::upsert_file_path(p, b).is_ok() };
        let e = Entry {
            path: "router.json",
            bytes: b"{\"k\":8}",
        };
        let (o, m8) = agentic_seed::install_entry("/etc/agentic", &e, None, &write, &read_adapter);
        assert!(matches!(o, InstallOutcome::Written));
        let m8 = m8.unwrap();
        let (o, m) =
            agentic_seed::install_entry("/etc/agentic", &e, Some(&m8), &write, &read_adapter);
        assert!(matches!(o, InstallOutcome::Unchanged));
        assert!(m.is_none());
        fs::put("/etc/agentic/router.json", b"{\"k\":4}");
        let newer = Entry {
            path: "router.json",
            bytes: b"{\"k\":9}",
        };
        let (o, m) =
            agentic_seed::install_entry("/etc/agentic", &newer, Some(&m8), &write, &read_adapter);
        assert!(matches!(o, InstallOutcome::KeptOperatorEdit));
        assert!(m.is_none());
        fs::put("/etc/agentic/router.json", b"{\"k\":8}");
        let (o, m) =
            agentic_seed::install_entry("/etc/agentic", &newer, Some(&m8), &write, &read_adapter);
        assert!(matches!(o, InstallOutcome::Refreshed));
        assert_eq!(m, Some(agentic_seed::sha_hex(newer.bytes)));
        assert_eq!(fs::get("/etc/agentic/router.json").unwrap(), b"{\"k\":9}");
    }

    /// Controller ruling (Task 7 review, fix 2): a failing write must
    /// surface as `WriteFailed`, and no marker may be recorded for it.
    #[test]
    fn install_entry_reports_write_failure_against_the_real_fs_backend() {
        use crate::kernel::agentic_seed::Entry;
        let _fs = fs::serial();
        fs::reset();
        let write = |_p: &str, _b: &[u8]| -> bool { false };
        let e = Entry {
            path: "router.json",
            bytes: b"{\"k\":8}",
        };
        let (o, m) = agentic_seed::install_entry("/etc/agentic", &e, None, &write, &read_adapter);
        assert!(matches!(o, InstallOutcome::WriteFailed));
        assert!(m.is_none());
        assert!(fs::get("/etc/agentic/router.json").is_none());
        assert!(fs::get(MARKERS).is_none());
    }
}

/// The agent registry's FS wrappers — the code `main.rs` boot and the
/// `agent tool|skill` console verbs actually run — against the in-memory
/// FS (Task 8 review fix 5). Every test reseeds `/etc/agentic` from the
/// compiled-in archive and reloads the global registry under `fs::serial()`,
/// so the shared registry never leaks state between tests.
mod agent_registry_fs_tests {
    use crate::kernel::agent_manifest::parse_tool;
    use crate::kernel::agent_registry::{self as reg, WriteMode};
    use crate::kernel::{agentic_seed, fs};

    const ROOT: &str = "/etc/agentic";

    fn boot() {
        fs::reset();
        let (written, _, _, failed) = agentic_seed::install_all(ROOT);
        assert!(written > 0);
        assert_eq!(failed, 0);
        assert_eq!(
            reg::load_from_fs(ROOT),
            Ok((101, 60)),
            "{:?}",
            reg::last_load_error()
        );
    }

    fn markers() -> agentic_seed::Markers {
        agentic_seed::parse_markers(
            core::str::from_utf8(&fs::get("/etc/agentic/.seed-shas").unwrap()).unwrap(),
        )
    }

    const HEAP: &str = r#"{"name":"heap","description":"Kernel heap usage","cli_template":"free","tier":"advisory","examples":["how much heap is free"]}"#;
    const SKILL: &str = "---\nname: disk-check\ndescription: Check storage then the SD controller\ncost_tokens: 80\n---\n```json\n{\"name\":\"disk-check\",\"steps\":[{\"id\":\"s\",\"cmd\":\"storage_status\"},{\"id\":\"d\",\"cmd\":\"dwmmc_info\",\"needs\":[\"s\"]}]}\n```\n";

    #[test]
    fn load_from_fs_reads_the_seeded_tree_and_skips_non_registry_files() {
        let _fs = fs::serial();
        boot();
        assert_eq!(reg::find_tool("google").unwrap().name, "web_search");
        assert!(reg::skill_dag("net-check").unwrap().contains("wifi_status"));
        // Legacy records and text skills share the tree but are not data.
        fs::put("/etc/agentic/tools/heap.tool", b"{\"name\":\"heap\"}");
        fs::put("/etc/agentic/skills/notes.txt", b"hello");
        fs::create_dir_path("/etc/agentic/skills/empty-dir").unwrap();
        assert_eq!(reg::load_from_fs(ROOT), Ok((101, 60)));
        // A bad manifest fails the load loudly, names the file, and leaves
        // the previously loaded registry serving.
        let gen = reg::generation();
        fs::put("/etc/agentic/tools/bad.json", b"{\"name\":\"bad\"}");
        assert_eq!(reg::load_from_fs(ROOT), Err("bad tool manifest"));
        assert!(reg::last_load_error().unwrap().contains("tools/bad.json"));
        assert_eq!(reg::generation(), gen, "failed load replaced nothing");
        assert!(reg::find_tool("fw_status").is_some());
        // A missing router.json is an error, not an empty config.
        fs::delete_path("/etc/agentic/tools/bad.json").unwrap();
        fs::delete_path("/etc/agentic/router.json").unwrap();
        assert_eq!(reg::load_from_fs(ROOT), Err("router.json missing"));
    }

    #[test]
    fn write_tool_persists_forgets_the_marker_and_registers() {
        let _fs = fs::serial();
        boot();
        let gen = reg::generation();
        reg::write_tool(parse_tool(HEAP).unwrap(), WriteMode::Create).unwrap();
        assert!(reg::generation() > gen);
        assert_eq!(reg::find_tool("heap").unwrap().cli_template, "free");
        assert!(reg::tool_names(true).iter().any(|n| n == "heap"));
        let on_disk = fs::get("/etc/agentic/tools/heap.json").expect("tools/heap.json written");
        assert_eq!(
            parse_tool(core::str::from_utf8(&on_disk).unwrap()).unwrap(),
            parse_tool(HEAP).unwrap(),
            "canonical form round-trips"
        );
        // Routable immediately (index rebuilt on the write).
        let rs = reg::route("how much heap is free", None).unwrap();
        let routed = reg::with(|r| {
            rs.tools
                .iter()
                .map(|&i| r.tools[i as usize].name.clone())
                .collect::<Vec<_>>()
        })
        .unwrap();
        assert!(routed.iter().any(|n| n == "heap"), "{routed:?}");
        // Survives a reboot (reseed + reload): no marker, not in the seed.
        assert_eq!(agentic_seed::install_all(ROOT).3, 0);
        assert_eq!(reg::load_from_fs(ROOT), Ok((102, 60)));
        assert!(reg::find_tool("heap").is_some());
    }

    #[test]
    fn editing_a_seeded_tool_makes_it_operator_owned() {
        let _fs = fs::serial();
        boot();
        assert!(markers().contains_key("tools/fw_status.json"));
        let mut fw = reg::find_tool("fw_status").unwrap();
        fw.description = "Operator-edited firewall summary".into();
        reg::write_tool(fw, WriteMode::Replace).unwrap();
        assert!(
            !markers().contains_key("tools/fw_status.json"),
            "marker line forgotten"
        );
        assert_eq!(
            reg::find_tool("firewall_status").unwrap().description,
            "Operator-edited firewall summary"
        );
        // The next boot keeps the edit instead of restoring the seed copy.
        let (_, refreshed, kept, failed) = agentic_seed::install_all(ROOT);
        assert_eq!((refreshed, kept, failed), (0, 1, 0));
        assert_eq!(reg::load_from_fs(ROOT), Ok((101, 60)));
        assert_eq!(
            reg::find_tool("fw_status").unwrap().description,
            "Operator-edited firewall summary"
        );
    }

    /// `agent tool|skill add` refuses an existing name, `edit` requires
    /// one, `save` takes either (WriteMode, checked under the lock).
    #[test]
    fn write_modes_implement_add_edit_save() {
        let _fs = fs::serial();
        boot();
        let heap = parse_tool(HEAP).unwrap();
        assert_eq!(
            reg::write_tool(heap.clone(), WriteMode::Replace),
            Err("not found")
        );
        assert!(
            fs::get("/etc/agentic/tools/heap.json").is_none(),
            "refused before any write"
        );
        reg::write_tool(heap.clone(), WriteMode::Create).unwrap();
        assert_eq!(
            reg::write_tool(heap.clone(), WriteMode::Create),
            Err("exists")
        );
        reg::write_tool(heap.clone(), WriteMode::Replace).unwrap();
        reg::write_tool(heap, WriteMode::Upsert).unwrap();
        // An alias is not "this tool": adding a tool named like another
        // tool's alias is a collision, not an edit.
        let clash = parse_tool(&HEAP.replace("\"heap\"", "\"firewall_status\"")).unwrap();
        assert_eq!(
            reg::write_tool(clash, WriteMode::Create),
            Err("name collision")
        );
        // Skills follow the same rule.
        assert_eq!(
            reg::write_skill("disk-check", SKILL, WriteMode::Replace),
            Err("not found")
        );
        reg::write_skill("disk-check", SKILL, WriteMode::Create).unwrap();
        assert_eq!(
            reg::write_skill("disk-check", SKILL, WriteMode::Create),
            Err("exists")
        );
        reg::write_skill("disk-check", SKILL, WriteMode::Upsert).unwrap();
        assert_eq!(
            reg::write_skill("net-check", SKILL, WriteMode::Upsert),
            Err("invalid SKILL.md"),
            "name must match"
        );
    }

    #[test]
    fn remove_tool_deletes_the_file_and_its_marker() {
        let _fs = fs::serial();
        boot();
        reg::upsert_tool(parse_tool(HEAP).unwrap()).unwrap();
        reg::remove_tool("heap").unwrap();
        assert!(fs::get("/etc/agentic/tools/heap.json").is_none());
        assert!(reg::find_tool("heap").is_none());
        // A seeded tool: the file goes and its marker line becomes a
        // tombstone, so the seed does not bring it back (final review
        // 2026-10-11; see `removed_seeded_tool_stays_removed_across_reseed`).
        reg::remove_tool("fw_status").unwrap();
        assert!(fs::get("/etc/agentic/tools/fw_status.json").is_none());
        assert_eq!(
            markers().get("tools/fw_status.json").map(String::as_str),
            Some(agentic_seed::TOMBSTONE)
        );
        assert!(
            reg::find_tool("firewall_status").is_none(),
            "aliases go with it"
        );
        assert_eq!(reg::remove_tool("fw_status"), Err("not found"));
        assert_eq!(
            reg::remove_tool("google"),
            Err("not found"),
            "an alias names no file"
        );
        assert_eq!(reg::remove_tool("../router"), Err("bad name"));
    }

    /// Final review 2026-10-11 (a): `agent tool rm` of a seeded tool used to
    /// be undone at the next boot (the seed re-installs any absent file). A
    /// tombstone keeps it removed; `agent tool add` of the same name clears
    /// the tombstone and the tool is operator-owned from then on.
    #[test]
    fn removed_seeded_tool_stays_removed_across_reseed() {
        let _fs = fs::serial();
        boot();
        reg::remove_tool("fw_status").unwrap();
        // Reboot: reseed, then reload.
        let (_, _, kept, failed) = agentic_seed::install_all(ROOT);
        assert_eq!(failed, 0);
        assert!(kept >= 1, "the tombstoned entry counts as kept");
        assert!(
            fs::get("/etc/agentic/tools/fw_status.json").is_none(),
            "tombstoned seed file not re-installed"
        );
        assert_eq!(reg::load_from_fs(ROOT), Ok((100, 60)));
        assert!(reg::find_tool("fw_status").is_none());
        // Re-adding the name clears the tombstone; the file is then an
        // operator file (no marker) the next reseed keeps.
        let fw = r#"{"name":"fw_status","description":"Firewall audit","cli_template":"fw status","tier":"advisory"}"#;
        reg::write_tool(parse_tool(fw).unwrap(), WriteMode::Create).unwrap();
        assert!(!markers().contains_key("tools/fw_status.json"));
        assert_eq!(agentic_seed::install_all(ROOT).3, 0);
        let on_disk = fs::get("/etc/agentic/tools/fw_status.json").unwrap();
        assert_eq!(
            parse_tool(core::str::from_utf8(&on_disk).unwrap()).unwrap(),
            parse_tool(fw).unwrap(),
            "the re-added operator manifest is kept, not replaced by the seed"
        );
    }

    // 2026-12-06 (workflow file, spec 2026-12-06-workflow-file-design.md):
    // a deployed nxworkflow/1 file through the real FS wrappers.
    fn workflow_json(cmd: &str) -> String {
        format!(
            r#"{{"format":"nxworkflow/1","name":"ward-check","version":"1.0.0","publisher":"acme-medical","description":"Morning device check","examples":["run the ward check"],"steps":[{{"id":"os","cmd":"status"}},{{"id":"st","cmd":"{cmd}","needs":["os"]}}]}}"#
        )
    }

    #[test]
    fn install_workflow_persists_survives_reload_upgrades_and_removes() {
        let _fs = fs::serial();
        boot();
        let out = reg::install_workflow(&workflow_json("storage_status")).unwrap();
        assert_eq!(
            (
                out.name.as_str(),
                out.version.as_str(),
                out.steps,
                out.upgraded
            ),
            ("ward-check", "1.0.0", 2, false)
        );
        assert_eq!(out.publisher, "acme-medical");
        let stored = fs::get("/etc/agentic/skills/ward-check/SKILL.md").unwrap();
        assert!(core::str::from_utf8(&stored)
            .unwrap()
            .contains("origin: workflow"));
        // Routable and runnable through the ordinary skill path.
        assert!(reg::skill_dag("ward-check")
            .unwrap()
            .contains("storage_status"));
        let mut lines = String::new();
        assert_eq!(reg::workflow_lines(&mut lines), 1);
        assert_eq!(
            lines,
            "ward-check 1.0.0 publisher=acme-medical (unverified) steps=2\n"
        );
        let show = reg::workflow_show("ward-check").unwrap();
        assert!(show.contains("  st: storage_status needs=os\n"), "{show}");
        assert!(reg::workflow_show("net-check").is_none());
        // "Boot 2": the stored skill reloads with the rest of the tree.
        assert_eq!(reg::load_from_fs(ROOT), Ok((101, 61)));
        assert_eq!(
            reg::skill_origin("ward-check"),
            Some(crate::kernel::agent_manifest::SkillOrigin::Workflow)
        );
        // Same name again = upgrade, never a duplicate.
        let again = reg::install_workflow(&workflow_json("net_status")).unwrap();
        assert!(again.upgraded);
        assert!(reg::skill_dag("ward-check").unwrap().contains("net_status"));
        assert_eq!(reg::load_from_fs(ROOT), Ok((101, 61)));
        reg::remove_workflow("ward-check").unwrap();
        assert!(fs::get("/etc/agentic/skills/ward-check/SKILL.md").is_none());
        assert_eq!(reg::remove_workflow("ward-check"), Err("not found"));
        assert_eq!(reg::load_from_fs(ROOT), Ok((101, 60)));
    }

    /// Final review 2026-12-06: a later image's seed may add a tool whose
    /// name an installed workflow already uses.  That must cost the one
    /// workflow, never the whole catalog, and the operator must be able to
    /// see and remove it.
    #[test]
    fn a_workflow_whose_name_a_newer_seed_takes_is_skipped_not_fatal() {
        let _fs = fs::serial();
        boot();
        reg::install_workflow(&workflow_json("storage_status")).unwrap();
        let md = String::from_utf8(fs::get("/etc/agentic/skills/ward-check/SKILL.md").unwrap())
            .unwrap()
            .replace("name: ward-check", "name: storage-status");
        fs::put("/etc/agentic/skills/storage-status/SKILL.md", md.as_bytes());
        assert_eq!(
            reg::load_from_fs(ROOT),
            Ok((101, 61)),
            "{:?}",
            reg::last_load_error()
        );
        assert_eq!(reg::skill_origin("storage-status"), None);
        let mut out = String::new();
        assert_eq!(reg::workflow_lines(&mut out), 2);
        assert!(
            out.contains("storage-status NOT LOADED (name taken)"),
            "{out}"
        );
        assert_eq!(reg::remove_workflow("storage-status"), Ok(()));
        assert!(fs::get("/etc/agentic/skills/storage-status/SKILL.md").is_none());
        let mut out = String::new();
        assert_eq!(reg::workflow_lines(&mut out), 1);
        // A hand-written skill that collides still fails the load, as before.
        let local = md.replace("origin: workflow\n", "");
        fs::put(
            "/etc/agentic/skills/storage-status/SKILL.md",
            local.as_bytes(),
        );
        assert!(reg::load_from_fs(ROOT).is_err());
    }

    /// Review minors 2026-12-06: a file that could only fail at run time is
    /// refused at install; a replacement says what happened to the version;
    /// `show` prints all of the file; a removal leaves no marker behind.
    #[test]
    fn install_checks_each_step_as_the_run_will_and_reports_replacements() {
        use crate::kernel::agent_registry::InstallError;
        let _fs = fs::serial();
        boot();
        for (cmd, why) in [
            (
                "storage_status now",
                "a step gives an argument to a tool that takes none",
            ),
            (
                "handbook_search",
                "a step calls a tool without the argument it needs",
            ),
            (
                "dag_status",
                "a step names a tool that cannot be a workflow step",
            ),
        ] {
            assert_eq!(
                reg::install_workflow(&workflow_json(cmd)),
                Err(InstallError::Refused(why)),
                "{cmd}"
            );
        }
        let first = reg::install_workflow(&workflow_json("storage_status")).unwrap();
        assert_eq!((first.verb(), first.previous.clone()), ("installed", None));
        let same = reg::install_workflow(&workflow_json("storage_status")).unwrap();
        assert_eq!(same.verb(), "reinstalled");
        assert_eq!(
            same.previous,
            Some((String::from("1.0.0"), String::from("acme-medical")))
        );
        let newer = workflow_json("storage_status").replace("1.0.0", "1.10.0");
        assert_eq!(reg::install_workflow(&newer).unwrap().verb(), "upgraded");
        let older = workflow_json("storage_status").replace("1.0.0", "1.9.0");
        assert_eq!(reg::install_workflow(&older).unwrap().verb(), "downgraded");
        let show = reg::workflow_show("ward-check").unwrap();
        assert!(show.contains("  example run the ward check\n"), "{show}");
        assert!(show.contains("  inject on-match\n"), "{show}");
        reg::remove_workflow("ward-check").unwrap();
        let markers = fs::get("/etc/agentic/.seed-shas").unwrap_or_default();
        assert!(
            !String::from_utf8_lossy(&markers).contains("ward-check"),
            "a removed workflow leaves no line in .seed-shas"
        );
    }

    // 2026-12-06 (agent packages, spec 2026-12-06-agent-package-design.md):
    // an nxpackage/1 manifest through the real registry and FS wrappers.
    fn package_json(name: &str) -> String {
        std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/package/accept")
                .join(name),
        )
        .unwrap()
    }

    #[test]
    fn a_package_installs_as_one_unit_survives_reload_and_is_removed_as_one() {
        use crate::kernel::agent_registry::PackageInstallError::Refused;
        let _fs = fs::serial();
        boot();
        let full = package_json("full.json");
        // Adds tools, a prompt, a policy and an agent: never without a signature.
        assert!(matches!(
            reg::install_package(&full, false),
            Err(Refused(_))
        ));
        assert!(fs::get("/etc/agentic/packages/unsigned/acme-ward-kit.json").is_none());
        let out = reg::install_package(&full, true).unwrap();
        assert_eq!(
            (
                out.name.as_str(),
                out.signed,
                out.previous.clone(),
                out.counts
            ),
            ("acme-ward-kit", true, None, [2, 2, 1, 1, 1, 1, 1])
        );
        assert!(fs::get("/etc/agentic/packages/signed/acme-ward-kit.json").is_some());
        // Its items are ordinary catalog entries ...
        assert!(reg::find_tool("acme_bed_status").is_some());
        assert!(reg::find_tool("acme_clock").is_some(), "alias");
        assert!(reg::skill_dag("ward-morning-check")
            .unwrap()
            .contains("acme_time"));
        // ... that only the package verbs may change.
        let owned = Err("installed by a package: use agent package install|remove");
        assert_eq!(reg::remove_tool("acme_time"), owned);
        assert_eq!(reg::remove_workflow("ward-morning-check"), owned);
        assert_eq!(reg::remove_skill("acme-bed-review"), owned);
        let mut lines = String::new();
        assert_eq!(reg::package_lines(&mut lines), 1);
        assert_eq!(
            lines,
            "acme-ward-kit 1.0.0 publisher=acme-medical (unverified) signed tools=2 skills=2 prompts=1 policies=1 agents=1\n"
        );
        assert!(reg::package_show("acme-ward-kit")
            .unwrap()
            .contains("  tool acme_bed_status [advisory] -> monitor status bed={arg}\n"));
        // "Boot 2": tools 70 + 2, skills 53 + 2, from the one stored file.
        assert_eq!(
            reg::load_from_fs(ROOT),
            Ok((103, 62)),
            "{:?}",
            reg::last_load_error()
        );
        assert_eq!(reg::package_lines(&mut String::new()), 1);
        // Same name again replaces; nothing is duplicated.
        let v2 = full.replace("\"version\": \"1.0.0\"", "\"version\": \"1.1.0\"");
        let again = reg::install_package(&v2, true).unwrap();
        assert_eq!(again.previous.as_deref(), Some("1.0.0"));
        assert_eq!(reg::load_from_fs(ROOT), Ok((103, 62)));
        reg::remove_package("acme-ward-kit").unwrap();
        assert!(reg::find_tool("acme_bed_status").is_none());
        assert!(reg::skill_dag("ward-morning-check").is_none());
        assert!(fs::get("/etc/agentic/packages/signed/acme-ward-kit.json").is_none());
        assert_eq!(reg::remove_package("acme-ward-kit"), Err("not found"));
        assert_eq!(reg::load_from_fs(ROOT), Ok((101, 60)));
        // A signed package is never replaced by an unsigned manifest of the
        // same name (that would take its tools and policy away unsigned).
        reg::install_package(&full, true).unwrap();
        let unsigned_same_name =
            package_json("skills-only.json").replace("os-looks", "acme-ward-kit");
        assert_eq!(
            reg::install_package(&unsigned_same_name, false),
            Err(Refused("a signed package is replaced only by a signed one"))
        );
        assert!(reg::find_tool("acme_bed_status").is_some());
        assert!(reg::package_is_signed("acme-ward-kit"));
        reg::remove_package("acme-ward-kit").unwrap();
        // Skills and workflows alone need no signature.
        let only = reg::install_package(&package_json("skills-only.json"), false).unwrap();
        assert!(!only.signed);
        assert!(fs::get("/etc/agentic/packages/unsigned/os-looks.json").is_some());
    }

    #[test]
    fn package_refusals_change_nothing_and_a_stale_package_never_costs_the_catalog() {
        use crate::kernel::agent_registry::PackageInstallError::{File, Refused};
        let _fs = fs::serial();
        boot();
        let gen = reg::generation();
        let full = package_json("full.json");
        for (from, to, why) in [
            (
                "\"cmd\": \"storage_status\"",
                "\"cmd\": \"no_such_tool\"",
                "unknown tool",
            ),
            (
                "\"name\": \"acme_time\"",
                "\"name\": \"fw_status\"",
                "name taken",
            ),
            (
                "\"name\": \"ward-morning-check\"",
                "\"name\": \"net-check\"",
                "name taken",
            ),
            (
                "\"cmd\": \"acme_time\"",
                "\"cmd\": \"acme_time now\"",
                "a step gives an argument to a tool that takes none",
            ),
        ] {
            assert!(full.contains(from), "{from}");
            let mut bad = full.replacen(from, to, 1);
            if to.contains("net-check") {
                bad = bad
                    .replace(
                        "\"workflows\": [\n    \"ward-morning-check\"",
                        "\"workflows\": [\n    \"net-check\"",
                    )
                    .replace("\"do\": \"ward-morning-check\"", "\"do\": \"net-check\"");
            }
            if to.contains("fw_status") {
                bad = bad.replace("\"acme_time\"", "\"fw_status\"");
            }
            assert_eq!(reg::install_package(&bad, true), Err(Refused(why)), "{to}");
        }
        assert!(matches!(
            reg::install_package(&full[..60], true),
            Err(File(e)) if e.code == "PK01"
        ));
        assert_eq!(reg::generation(), gen, "a refusal registers nothing");
        // A stored package whose tool name a later image takes is left out
        // and listed; the device keeps its whole catalog.
        reg::install_package(&full, true).unwrap();
        let stored = fs::get("/etc/agentic/packages/signed/acme-ward-kit.json").unwrap();
        let clash = String::from_utf8(stored)
            .unwrap()
            .replace("acme_time", "fw_status");
        fs::put(
            "/etc/agentic/packages/signed/acme-ward-kit.json",
            clash.as_bytes(),
        );
        assert_eq!(
            reg::load_from_fs(ROOT),
            Ok((101, 60)),
            "{:?}",
            reg::last_load_error()
        );
        let mut lines = String::new();
        assert_eq!(reg::package_lines(&mut lines), 1);
        assert!(lines.contains("acme-ward-kit NOT LOADED"), "{lines}");
        // Left out, it is still a SIGNED package: the Admin sign-in for its
        // removal and the signed-only replacement hold.
        assert!(reg::package_is_signed("acme-ward-kit"));
        let unsigned_same_name =
            package_json("skills-only.json").replace("os-looks", "acme-ward-kit");
        assert_eq!(
            reg::install_package(&unsigned_same_name, false),
            Err(Refused("a signed package is replaced only by a signed one"))
        );
        reg::remove_package("acme-ward-kit").unwrap();
        assert!(!reg::package_is_signed("acme-ward-kit"));
        assert!(fs::get("/etc/agentic/packages/signed/acme-ward-kit.json").is_none());
        // A package that needs a signature is never loaded from the unsigned store.
        fs::put(
            "/etc/agentic/packages/unsigned/acme-ward-kit.json",
            full.as_bytes(),
        );
        assert_eq!(reg::load_from_fs(ROOT), Ok((101, 60)));
        assert!(reg::find_tool("acme_bed_status").is_none());
    }

    /// Final review 2026-12-06: the package policy also holds when the
    /// planner splices a package skill into a plan, approvals do not outlive
    /// what they were given under, and nothing a package names can be taken
    /// away under it.
    #[test]
    fn package_policy_holds_in_plans_and_approvals_do_not_linger() {
        let _fs = fs::serial();
        boot();
        reg::install_package(&package_json("full.json"), true).unwrap();
        // Every step allowed by the package policy: may be spliced.
        assert_eq!(reg::skill_splice_refusal("ward-morning-check"), None);
        // A step under require_approval: never spliced, even with an
        // approval waiting - it is run by name, where each call is checked.
        reg::approve("agent_journal").unwrap();
        let why = reg::skill_splice_refusal("acme-bed-review").unwrap();
        assert!(
            why.contains("agent_journal needs approval under acme-ward-rules")
                && why.ends_with("(agent skill run acme-bed-review)"),
            "{why}"
        );
        assert_eq!(reg::approvals_waiting(), ["agent_journal"]);
        // A seed skill has no package policy.
        assert_eq!(reg::skill_splice_refusal("net-check"), None);

        // A look-ahead does not spend the approval; the call does.
        {
            let _scope = reg::package_run_scope("acme-bed-review");
            {
                let _peek = reg::approval_peek_scope();
                assert_eq!(reg::policy_check("agent_journal"), Ok(()));
                assert_eq!(reg::policy_check("agent_journal"), Ok(()));
            }
            assert_eq!(reg::policy_check("agent_journal"), Ok(()));
            assert!(reg::policy_check("agent_journal").is_err());
        }
        // Selecting an agent, or changing packages, withdraws what waits.
        reg::approve("agent_journal").unwrap();
        reg::use_agent(Some("acme-ward-agent")).unwrap();
        assert!(reg::approvals_waiting().is_empty());
        reg::approve("status").unwrap();
        reg::use_agent(None).unwrap();
        assert!(reg::approvals_waiting().is_empty());
        reg::approve("status").unwrap();
        assert_eq!(reg::clear_approvals(), 1);

        // A tool the package only NAMES (policy allow-list) cannot be
        // removed under it: the package would be skipped at the next boot.
        assert_eq!(
            reg::with(|r| r
                .package_naming("agent_journal", false, None)
                .map(String::from)),
            Some(Some("acme-ward-kit".into()))
        );
        assert_eq!(
            reg::remove_tool("agent_journal"),
            Err("tool is named by an installed package")
        );
        reg::approve("status").unwrap();
        reg::remove_package("acme-ward-kit").unwrap();
        assert!(reg::approvals_waiting().is_empty());
    }

    #[test]
    fn a_selected_agent_and_a_package_policy_only_narrow_what_may_run() {
        use crate::kernel::agent_policy::Refusal;
        let _fs = fs::serial();
        boot();
        reg::install_package(&package_json("full.json"), true).unwrap();
        // No agent, no package skill running: nothing is refused.
        assert!(!reg::policy_in_force());
        assert_eq!(reg::policy_check("fw_status"), Ok(()));
        assert_eq!(
            reg::agent_model("acme-ward-agent").as_deref(),
            Some("primary")
        );
        assert_eq!(reg::use_agent(Some("nobody")), Err("no such agent"));
        reg::use_agent(Some("acme-ward-agent")).unwrap();
        assert!(reg::policy_in_force());
        assert_eq!(
            reg::active_agent(),
            Some((
                "acme-ward-agent".into(),
                "acme-ward-kit".into(),
                "primary".into(),
                6
            ))
        );
        // The prompt, then the playbook (2026-12-17), the play this
        // request fits marked.
        let rules = reg::active_instructions("bed 4 alarms").unwrap();
        assert!(
            rules.starts_with(
                "Report storage before network.\nNever include patient names.\nPlaybook (follow the first play that fits):\n1. When "
            ),
            "{rules}"
        );
        assert!(rules.contains("use acme-bed-review. This request fits this play."));
        // Its named playbook follows its own plays.
        assert!(
            rules.ends_with("4. When a ward round is asked for: use acme-bed-review."),
            "{rules}"
        );
        // A trigger phrase pins its play's item to the front of the route,
        // added when BM25 did not rank it; plays keep playbook order.
        let rs = reg::route("before clinic, check bed 4", None).unwrap();
        let first_skills: Vec<String> = reg::with(|r| {
            rs.skills
                .iter()
                .take(2)
                .map(|&i| r.skills[usize::from(i)].name.clone())
                .collect()
        })
        .unwrap();
        assert_eq!(first_skills, ["ward-morning-check", "acme-bed-review"]);
        let rs = reg::route("what is the clock", None).unwrap();
        assert!(reg::with(|r| rs
            .skills
            .first()
            .map_or(true, |&i| r.skills[usize::from(i)].name
                != "ward-morning-check"))
        .unwrap());
        assert_eq!(reg::policy_check("status"), Ok(()));
        // Not in the agent's tool list.
        assert_eq!(
            reg::policy_check("fw_status"),
            Err(("agent acme-ward-agent".into(), Refusal::NotAllowed))
        );
        assert_eq!(
            reg::take_policy_refusal().as_deref(),
            Some("policy: fw_status refused by agent acme-ward-agent (tool-not-allowed)")
        );
        // In the policy's list but not in the agent's: still refused.
        assert!(reg::policy_check("agent_journal").is_err());
        // The planner is shown only the agent's catalog.
        let rs = reg::route("show the firewall status and the storage status", None).unwrap();
        let shown: Vec<String> = reg::with(|r| {
            rs.tools
                .iter()
                .map(|&i| r.tools[usize::from(i)].name.clone())
                .collect()
        })
        .unwrap();
        assert!(
            !shown.is_empty() && shown.iter().all(|n| n != "fw_status"),
            "{shown:?}"
        );
        reg::use_agent(None).unwrap();
        assert_eq!(reg::policy_check("fw_status"), Ok(()));
        // A package skill runs under the package's own policy ...
        {
            let _scope = reg::package_run_scope("ward-morning-check");
            assert_eq!(
                reg::policy_check("fw_status"),
                Err(("acme-ward-rules".into(), Refusal::NotAllowed))
            );
            // ... and a tool it lists under require_approval needs a person, once.
            assert_eq!(
                reg::policy_check("agent_journal"),
                Err(("acme-ward-rules".into(), Refusal::NeedsApproval))
            );
            assert!(reg::take_policy_refusal()
                .unwrap()
                .ends_with("agent approve agent_journal"));
            assert_eq!(reg::approve("no_such_tool"), Err("no such tool"));
            reg::approve("agent_journal").unwrap();
            assert_eq!(reg::policy_check("agent_journal"), Ok(()));
            assert!(reg::policy_check("agent_journal").is_err(), "one use");
        }
        assert!(!reg::policy_in_force(), "the scope ended");
        let _other = reg::package_run_scope("net-check");
        assert!(!reg::policy_in_force(), "a seed skill brings no policy");
        // Removing the package deselects its agent.
        reg::use_agent(Some("acme-ward-agent")).unwrap();
        reg::remove_package("acme-ward-kit").unwrap();
        assert_eq!(reg::active_agent(), None);
    }

    fn example_json(name: &str) -> String {
        std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("examples/nxpackages")
                .join(name)
                .join(format!("{name}.nxpackage.json")),
        )
        .unwrap()
    }

    /// Playbook libraries (2026-12-17): the ops-desk agent follows the
    /// ops-playbooks library's playbooks.  Needs the library first, holds
    /// it against removal and narrowing upgrades, and loads at boot even
    /// though its file sorts before the library's.
    #[test]
    fn an_agent_follows_a_playbook_library() {
        use crate::kernel::agent_registry::PackageInstallError::Refused;
        let _fs = fs::serial();
        boot();
        let lib = example_json("ops-playbooks");
        let desk = example_json("ops-desk");
        assert_eq!(
            reg::install_package(&desk, true),
            Err(Refused("unknown playbook"))
        );
        assert_eq!(
            reg::install_package(&lib, false).map(|_| ()),
            Err(Refused(
                "this package adds tools, prompts, policies, agents, playbooks or channels: it must be signed"
            ))
        );
        let out = reg::install_package(&lib, true).unwrap();
        assert_eq!(out.counts, [0, 0, 0, 0, 0, 2, 0]);
        reg::install_package(&desk, true).unwrap();
        let mut lines = String::new();
        assert_eq!(reg::playbook_lines(&mut lines), 2);
        assert!(
            lines.contains("device-triage package=ops-playbooks plays=3"),
            "{lines}"
        );
        let shown = reg::playbook_show("ops-agent").unwrap();
        assert!(
            shown.starts_with("agent ops-agent package=ops-desk +device-triage +security-triage\n"),
            "{shown}"
        );
        assert!(shown.contains("play 6 -> incident-collect when"), "{shown}");

        reg::use_agent(Some("ops-agent")).unwrap();
        let rules = reg::active_instructions("the disk is full").unwrap();
        assert!(
            rules.contains(
                "3. When storage is full or failing: use storage-health. This request fits"
            ),
            "{rules}"
        );
        let rs = reg::route("the disk is full", None).unwrap();
        assert_eq!(
            reg::with(|r| r.skills[usize::from(rs.skills[0])].name.clone()).unwrap(),
            "storage-health"
        );
        reg::use_agent(None).unwrap();

        // The library cannot go, or drop a play's item the agent needs.
        assert_eq!(
            reg::remove_package("ops-playbooks"),
            Err("another package depends on this one")
        );
        let narrowed = lib.replace("\"do\": \"net-check\"", "\"do\": \"triage\"");
        assert_eq!(
            reg::install_package(&narrowed, true).map(|_| ()),
            Err(Refused(
                "a playbook this version changes or removes is still used"
            ))
        );
        // A second library may not take a playbook name.
        let clash = lib.replace("\"name\": \"ops-playbooks\"", "\"name\": \"ops-two\"");
        assert_eq!(
            reg::install_package(&clash, true).map(|_| ()),
            Err(Refused("playbook name taken"))
        );

        // Boot: ops-desk sorts before ops-playbooks and still loads.
        assert_eq!(reg::load_from_fs(ROOT), Ok((101, 60)));
        assert!(reg::playbook_show("ops-agent").is_some());
        let mut listed = String::new();
        reg::package_lines(&mut listed);
        assert!(!listed.contains("NOT LOADED"), "{listed}");

        reg::remove_package("ops-desk").unwrap();
        reg::remove_package("ops-playbooks").unwrap();
        assert!(reg::playbook_show("device-triage").is_none());
    }

    /// Agent channels (2026-12-17): who may send and read is the package's
    /// declaration, the sender is the agent selected now, a channel naming
    /// another package's agent needs that package first and holds it, and
    /// the audit row never carries the text.
    #[test]
    fn agents_talk_on_declared_channels_only() {
        use crate::kernel::agent_registry::PackageInstallError::Refused;
        use crate::kernel_audit;
        let _fs = fs::serial();
        boot();
        let night = |pkg: &str, agent: &str, channel: &str| {
            format!(
                r#"{{"format": "nxpackage/1", "name": "{pkg}", "version": "1.0.0",
                "publisher": "acme-medical", "description": "Night desk",
                "agents": [{{"name": "{agent}", "description": "Night shift"}}],
                "channels": [{{"name": "{channel}", "description": "Night notes",
                  "send": ["{agent}", "acme-ward-agent"], "receive": ["{agent}"]}}]}}"#
            )
        };
        let desk = night("night-desk", "night-agent", "night-notes");
        assert_eq!(
            reg::install_package(&desk, true).map(|_| ()),
            Err(Refused("a channel names an agent that is not installed"))
        );
        let full = package_json("full.json");
        reg::install_package(&full, true).unwrap();
        reg::install_package(&desk, true).unwrap();
        assert_eq!(
            reg::install_package(&night("night-two", "night-agent", "two-notes"), true).map(|_| ()),
            Err(Refused("agent name taken"))
        );
        assert_eq!(
            reg::install_package(&night("night-two", "night-two", "night-notes"), true).map(|_| ()),
            Err(Refused("channel name taken"))
        );
        assert_eq!(
            reg::remove_package("acme-ward-kit"),
            Err("another package depends on this one")
        );
        let renamed = full.replace("acme-ward-agent", "acme-ward-bot");
        assert_eq!(
            reg::install_package(&renamed, true).map(|_| ()),
            Err(Refused(
                "an agent this version removes is named by a channel"
            ))
        );

        // No agent selected: the device's own agent speaks.
        let since = kernel_audit::mark();
        assert_eq!(
            reg::channel_send("ward-handoff", "bed 4 checked", true, 7),
            Ok((String::from("default"), 1))
        );
        let row =
            kernel_audit::assert_logged(since, "CONFIG_CHANGE", "agentic/channels", "SUCCESS");
        let d = crate::kernel::crypto::sha256(
            b"send ward-handoff from=default origin=operator bytes=13 seq=1",
        );
        assert_eq!(
            row.data_hash,
            u32::from_be_bytes([d[0], d[1], d[2], d[3]]),
            "channel, sender, origin and size - never the text"
        );
        assert_eq!(
            reg::channel_send("night-notes", "x", true, 7),
            Err(reg::CH_NOT_SENDER)
        );
        assert_eq!(
            reg::channel_read("night-notes").map(|_| ()),
            Err(reg::CH_NOT_RECEIVER)
        );
        assert_eq!(
            reg::channel_send("no-such", "x", true, 7),
            Err(reg::CH_UNKNOWN)
        );
        assert!(reg::channel_read("ward-handoff")
            .unwrap()
            .1
            .messages
            .is_empty());
        let mut lines = String::new();
        assert_eq!(reg::channel_lines(&mut lines), 2);
        assert!(
            lines.contains(
                "ward-handoff package=acme-ward-kit send=acme-ward-agent,default receive=acme-ward-agent,default held=1 unread(default)=0"
            ),
            "{lines}"
        );

        // The ward agent reads it and answers on both channels.
        reg::use_agent(Some("acme-ward-agent")).unwrap();
        let (who, got) = reg::channel_read("ward-handoff").unwrap();
        assert_eq!(who, "acme-ward-agent");
        assert_eq!(
            (
                got.messages.len(),
                got.messages[0].from.as_str(),
                got.messages[0].by_operator
            ),
            (1, "default", true)
        );
        reg::channel_send("ward-handoff", "bed 4 ok", false, 9).unwrap();
        reg::channel_send("night-notes", "watch bed 4", false, 9).unwrap();
        reg::use_agent(Some("night-agent")).unwrap();
        assert_eq!(
            reg::unread_for_speaker(),
            [(String::from("night-notes"), 1)]
        );
        reg::use_agent(None).unwrap();
        assert_eq!(
            reg::unread_for_speaker(),
            [(String::from("ward-handoff"), 1)]
        );
        assert_eq!(reg::channel_peek("ward-handoff").unwrap().len(), 2);

        // Messages are RAM only and go with the package that declared them.
        reg::remove_package("night-desk").unwrap();
        assert!(reg::channel_peek("night-notes").is_none());
        reg::remove_package("acme-ward-kit").unwrap();
        assert!(reg::channel_peek("ward-handoff").is_none());
    }

    /// 2026-12-17: a playbook the model drafted and a person saved.  The
    /// default agent follows it (prompt text + route pin); a packaged
    /// agent does not; a play whose item disappears leaves it out at boot.
    #[test]
    fn a_saved_local_playbook_steers_the_default_agent_only() {
        use crate::kernel_agent_host::package_file::parse_authored_playbook;
        let _fs = fs::serial();
        boot();
        let draft = parse_authored_playbook(
            "disk-trouble",
            r#"{"description": "Disk trouble first", "plays": [{"when": "the disk is full", "match": ["disk full"], "do": "storage-health"}]}"#,
        )
        .unwrap();
        assert_eq!(reg::active_instructions("the disk full again"), None);
        reg::save_local_playbook(&draft).unwrap();
        assert!(fs::get("/etc/agentic/playbooks/disk-trouble.json").is_some());
        let rules = reg::active_instructions("the disk full again").unwrap();
        assert!(
            rules.contains("1. When the disk is full: use storage-health. This request fits"),
            "{rules}"
        );
        let rs = reg::route("the disk full again", None).unwrap();
        assert_eq!(
            reg::with(|r| r.skills[usize::from(rs.skills[0])].name.clone()).unwrap(),
            "storage-health"
        );
        let mut lines = String::new();
        reg::playbook_lines(&mut lines);
        assert!(lines.contains("disk-trouble local plays=1"), "{lines}");
        // An item the device lacks is refused before anything is written.
        let ghost = parse_authored_playbook(
            "ghost",
            r#"{"description": "d", "plays": [{"when": "w", "do": "no_such_tool"}]}"#,
        )
        .unwrap();
        assert_eq!(
            reg::save_local_playbook(&ghost),
            Err("a play names a tool or skill this device does not have")
        );
        assert!(fs::get("/etc/agentic/playbooks/ghost.json").is_none());
        // A packaged agent follows its own playbooks, never the local ones.
        reg::install_package(&package_json("full.json"), true).unwrap();
        reg::use_agent(Some("acme-ward-agent")).unwrap();
        assert!(!reg::active_instructions("the disk full again")
            .unwrap()
            .contains("storage-health"));
        reg::use_agent(None).unwrap();
        reg::remove_package("acme-ward-kit").unwrap();
        // Reboot: kept.  Then its item goes: left out and listed, not fatal.
        assert_eq!(reg::load_from_fs(ROOT), Ok((101, 60)));
        assert!(reg::playbook_show("disk-trouble").is_some());
        let stored =
            String::from_utf8(fs::get("/etc/agentic/playbooks/disk-trouble.json").unwrap())
                .unwrap();
        fs::put(
            "/etc/agentic/playbooks/disk-trouble.json",
            stored.replace("storage-health", "gone-skill").as_bytes(),
        );
        assert_eq!(reg::load_from_fs(ROOT), Ok((101, 60)));
        let mut lines = String::new();
        reg::playbook_lines(&mut lines);
        assert!(lines.contains("disk-trouble NOT LOADED"), "{lines}");
        reg::remove_local_playbook("disk-trouble").unwrap();
        assert!(fs::get("/etc/agentic/playbooks/disk-trouble.json").is_none());
        assert_eq!(
            reg::remove_local_playbook("disk-trouble"),
            Err("no such local playbook")
        );
    }

    #[test]
    fn install_workflow_refusals_change_nothing() {
        use crate::kernel::agent_registry::InstallError;
        let _fs = fs::serial();
        boot();
        let gen = reg::generation();
        assert_eq!(
            reg::install_workflow(&workflow_json("no_such_tool")),
            Err(InstallError::Refused("unknown tool"))
        );
        let seed_name = workflow_json("storage_status").replace("ward-check", "net-check");
        assert_eq!(
            reg::install_workflow(&seed_name),
            Err(InstallError::Refused("name taken"))
        );
        let folded = workflow_json("storage_status").replace("ward-check", "net_check");
        assert_eq!(
            reg::install_workflow(&folded),
            Err(InstallError::Refused("name taken"))
        );
        let truncated = &workflow_json("storage_status")[..40];
        assert!(matches!(
            reg::install_workflow(truncated),
            Err(InstallError::File(e)) if e.code() == "WF01"
        ));
        assert_eq!(reg::generation(), gen, "a refusal registers nothing");
        assert!(fs::get("/etc/agentic/skills/ward-check/SKILL.md").is_none());
        // A seed skill is not removable through the workflow verb.
        assert_eq!(reg::remove_workflow("net-check"), Err("not a workflow"));
    }

    #[test]
    fn skill_and_tool_verbs_respect_an_installed_workflow() {
        let _fs = fs::serial();
        boot();
        reg::install_workflow(&workflow_json("storage_status")).unwrap();
        let owned = Err("installed workflow: use agent workflow install|remove");
        assert_eq!(reg::remove_skill("ward-check"), owned);
        let plain = SKILL.replace("disk-check", "ward-check");
        assert_eq!(
            reg::write_skill("ward-check", &plain, WriteMode::Upsert),
            owned
        );
        assert_eq!(
            reg::write_skill("ward-check", &plain, WriteMode::Replace),
            owned
        );
        // The label cannot be forged through the skill verb.
        let forged = SKILL.replacen(
            "name: disk-check\n",
            "name: disk-check\norigin: workflow\n",
            1,
        );
        assert_eq!(
            reg::write_skill("disk-check", &forged, WriteMode::Create),
            Err("origin is set by agent workflow install")
        );
        // A tool the workflow depends on stays until the workflow is gone.
        assert_eq!(
            reg::remove_tool("storage_status"),
            Err("tool is used by an installed workflow")
        );
        assert!(reg::find_tool("storage_status").is_some());
        reg::remove_workflow("ward-check").unwrap();
        reg::remove_tool("storage_status").unwrap();
    }

    #[test]
    fn upsert_and_remove_skill_manage_the_skill_directory() {
        let _fs = fs::serial();
        boot();
        reg::upsert_skill("disk-check", SKILL).unwrap();
        assert_eq!(
            fs::get("/etc/agentic/skills/disk-check/SKILL.md").unwrap(),
            SKILL.as_bytes()
        );
        assert_eq!(reg::skill_markdown("disk-check").as_deref(), Some(SKILL));
        assert!(reg::skill_dag("disk-check").unwrap().contains("dwmmc_info"));
        reg::remove_skill("disk-check").unwrap();
        assert!(fs::get("/etc/agentic/skills/disk-check/SKILL.md").is_none());
        assert_eq!(
            fs::resolve_path("/etc/agentic/skills/disk-check"),
            Ok(None),
            "the emptied skill directory is deleted"
        );
        assert!(reg::skill_dag("disk-check").is_none());
        assert_eq!(reg::remove_skill("disk-check"), Err("not found"));
        // A seeded skill: its marker line is tombstoned with the file.
        reg::remove_skill("net-check").unwrap();
        assert_eq!(
            markers()
                .get("skills/net-check/SKILL.md")
                .map(String::as_str),
            Some(agentic_seed::TOMBSTONE)
        );
        assert_eq!(reg::load_from_fs(ROOT), Ok((101, 59)));
    }

    #[test]
    fn set_config_persists_and_reindexes() {
        let _fs = fs::serial();
        boot();
        let raw = fs::get("/etc/agentic/router.json").unwrap();
        let json = core::str::from_utf8(&raw)
            .unwrap()
            .replace("\"k\": 8", "\"k\": 3");
        assert!(json.contains("\"k\": 3"), "router.json layout changed");
        reg::set_config(&json).unwrap();
        assert_eq!(reg::with(|r| r.config.k), Some(3));
        assert!(!markers().contains_key("router.json"));
        assert_eq!(reg::set_config("{}"), Err("invalid router.json"));
        let big = format!("{{\"pad\":\"{}\"}}", "x".repeat(5000));
        assert_eq!(reg::set_config(&big), Err("router.json too large"));
        assert_eq!(
            reg::with(|r| r.config.k),
            Some(3),
            "failed writes change nothing"
        );
    }

    /// Changing what the planner may call is a configuration change (spec
    /// §8; UCF change-management, SOC 2 CC8.1): every successful
    /// tool/skill/router write or removal leaves one CONFIG_CHANGE/SUCCESS
    /// row (user 0 = console) whose `data_hash` is the first four bytes of
    /// SHA-256 over the bytes persisted — or over the name for a removal —
    /// so the row identifies the exact content. A refused write changes
    /// nothing and leaves no success row.
    #[test]
    fn agent_registry_writes_are_audited() {
        use crate::kernel_audit;
        let _fs = fs::serial();
        boot();
        let h = |b: &[u8]| {
            let d = crate::kernel::crypto::sha256(b);
            u32::from_be_bytes([d[0], d[1], d[2], d[3]])
        };

        let since = kernel_audit::mark();
        let t =
            parse_tool(r#"{"name":"t1","description":"d","cli_template":"echo","tier":"full"}"#)
                .unwrap();
        reg::upsert_tool(t).unwrap();
        let row = kernel_audit::assert_logged(since, "CONFIG_CHANGE", "agentic/tools", "SUCCESS");
        assert_eq!(row.user_id, 0);
        assert_eq!(
            row.data_hash,
            h(&fs::get("/etc/agentic/tools/t1.json").unwrap()),
            "hash of the canonical manifest actually written"
        );
        let since = kernel_audit::mark();
        reg::remove_tool("t1").unwrap();
        let row = kernel_audit::assert_logged(since, "CONFIG_CHANGE", "agentic/tools", "SUCCESS");
        assert_eq!(row.data_hash, h(b"t1"), "a removal hashes the name");

        let since = kernel_audit::mark();
        reg::write_skill("disk-check", SKILL, WriteMode::Create).unwrap();
        let row = kernel_audit::assert_logged(since, "CONFIG_CHANGE", "agentic/skills", "SUCCESS");
        assert_eq!(row.data_hash, h(SKILL.as_bytes()));
        let since = kernel_audit::mark();
        reg::remove_skill("disk-check").unwrap();
        let row = kernel_audit::assert_logged(since, "CONFIG_CHANGE", "agentic/skills", "SUCCESS");
        assert_eq!(row.data_hash, h(b"disk-check"));

        let raw = fs::get("/etc/agentic/router.json").unwrap();
        let json = core::str::from_utf8(&raw)
            .unwrap()
            .replace("\"k\": 8", "\"k\": 5");
        let since = kernel_audit::mark();
        reg::set_config(&json).unwrap();
        let row = kernel_audit::assert_logged(since, "CONFIG_CHANGE", "agentic/router", "SUCCESS");
        assert_eq!(row.data_hash, h(json.as_bytes()));

        // Refused writes persist nothing, so they log no change.
        let since = kernel_audit::mark();
        assert_eq!(reg::set_config("{}"), Err("invalid router.json"));
        assert_eq!(reg::remove_tool("t1"), Err("not found"));
        assert_eq!(
            reg::write_skill("net-check", SKILL, WriteMode::Upsert),
            Err("invalid SKILL.md")
        );
        kernel_audit::assert_not_logged(since, "agentic/router");
        kernel_audit::assert_not_logged(since, "agentic/tools");
        kernel_audit::assert_not_logged(since, "agentic/skills");
    }

    #[test]
    fn list_lines_renders_name_description_tier() {
        let _fs = fs::serial();
        boot();
        let mut out = String::new();
        assert!(reg::list_lines(&mut out));
        assert_eq!(out.lines().count(), 101);
        let fw = reg::find_tool("fw_status").unwrap();
        assert!(out.contains(&format!("fw_status — {} [advisory]\n", fw.description)));
        let dag = reg::find_tool("dag_status").unwrap();
        assert!(out.contains(&format!(
            "dag_status — {} [{}, not a plan step]\n",
            dag.description,
            dag.tier.label()
        )));
    }
}

#[cfg(feature = "cert-bundle")]
mod cert_bundle_pure_tests {
    use crate::kernel_cert_bundle_svc::{
        decode_state, decode_state_full, encode_state, next_floor, FLAG_EVER_ACTIVE, STATE_BYTES,
    };
    use nxcert_bundle::{State, Version};

    #[test]
    fn next_floor_raises_when_clock_unset() {
        assert_eq!(next_floor(1_700_000_000, None), Some(1_700_000_000));
    }

    #[test]
    fn next_floor_raises_within_a_day() {
        let now = 1_700_000_000;
        assert_eq!(next_floor(now - 1, Some(now)), Some(now - 1));
        assert_eq!(next_floor(now + 86_400, Some(now)), Some(now + 86_400));
    }

    #[test]
    fn next_floor_ignores_more_than_a_day_ahead() {
        let now = 1_700_000_000;
        assert_eq!(next_floor(now + 86_401, Some(now)), None);
    }

    #[test]
    fn state_codec_roundtrip_and_short_file_is_none() {
        let state = State {
            seq: 0x0102_0304_0506_0708,
            revokes_below: 0x0910_1112,
            min_version: Version::V1,
        };
        let encoded = encode_state(state, false);
        assert_eq!(encoded.len(), STATE_BYTES);
        assert_eq!(&encoded[..8], &state.seq.to_le_bytes());
        assert_eq!(&encoded[8..12], &state.revokes_below.to_le_bytes());
        assert_eq!(encoded[12], 1);
        assert_eq!(encoded[13], 0);
        assert_eq!(decode_state(&encoded), Some(state));
        for len in (0..STATE_BYTES).filter(|len| *len != 12 && *len != 13) {
            assert_eq!(decode_state(&encoded[..len]), None);
        }
        let mut trailing = encoded.to_vec();
        trailing.push(0);
        assert_eq!(decode_state(&trailing), None);
    }

    #[test]
    fn state_roundtrip_14_bytes_and_latch() {
        assert_eq!(STATE_BYTES, 14);
        let state = State {
            seq: 9,
            revokes_below: 4,
            min_version: Version::V2,
        };
        let encoded = encode_state(state, false);
        assert_eq!(encoded[12], 2);
        assert_eq!(decode_state(&encoded), Some(state));
        assert_eq!(decode_state_full(&encoded), Some((state, false)));
        for bad in [0u8, 3, 255] {
            let mut tampered = encoded;
            tampered[12] = bad;
            assert_eq!(decode_state(&tampered), None);
        }
        // Final review I1: the ever-active latch round-trips; unknown flag
        // bits are malformed, never silently dropped.
        let latched = encode_state(state, true);
        assert_eq!(latched[13], FLAG_EVER_ACTIVE);
        assert_eq!(decode_state_full(&latched), Some((state, true)));
        for bad in [2u8, 3, 0x80, 255] {
            let mut tampered = latched;
            tampered[13] = bad;
            assert_eq!(decode_state_full(&tampered), None);
        }
    }

    #[test]
    fn decode_state_legacy_13_bytes_is_unlatched() {
        let state = State {
            seq: 7,
            revokes_below: 1,
            min_version: Version::V2,
        };
        let encoded = encode_state(state, true);
        assert_eq!(decode_state_full(&encoded[..13]), Some((state, false)));
    }

    #[test]
    fn decode_state_legacy_12_bytes() {
        let mut legacy = [0u8; 12];
        legacy[..8].copy_from_slice(&5u64.to_le_bytes());
        legacy[8..].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(
            decode_state(&legacy),
            Some(State {
                seq: 5,
                revokes_below: 2,
                min_version: Version::V1,
            })
        );
    }
}

mod cert_bundle_policy_tests {
    use crate::kernel_fs_write_policy::{
        console_write_allowed, default_entries, operator_read_allowed, operator_write_allowed,
        parse_acl_line, AclEntry,
    };

    fn rw_agentic() -> Vec<AclEntry> {
        let mut entries = default_entries();
        entries.push(parse_acl_line("rw /etc/agentic/").unwrap());
        entries.push(parse_acl_line("rw /").unwrap());
        entries
    }

    #[test]
    fn group_key_is_never_operator_readable() {
        let entries = rw_agentic();
        for path in ["/etc/agentic/group/key.bin", "/etc//agentic/group//key.bin"] {
            assert!(!operator_read_allowed(&entries, path), "read: {path}");
            assert!(!operator_write_allowed(&entries, path), "write: {path}");
        }
    }

    /// Interaction-log settings (2026-12-09 security review): the level and
    /// channels decide whether content is captured, so only the Admin
    /// verb `log io config` may change them.  Reading stays open.
    #[test]
    fn iolog_settings_are_kernel_write_only() {
        let entries = rw_agentic();
        for path in ["/etc/agentic/iolog.conf", "/etc//agentic//iolog.conf"] {
            assert!(!operator_write_allowed(&entries, path), "write: {path}");
            assert!(!console_write_allowed(&entries, path), "console: {path}");
            assert!(operator_read_allowed(&entries, path), "read: {path}");
        }
    }

    #[test]
    fn cert_bundle_files_deny_every_operator_mutation_role() {
        let entries = rw_agentic();
        for path in [
            "/etc/agentic/cert_bundle.bin",
            "/etc/agentic/cert_bundle.state",
            "/etc//agentic//cert_bundle.bin",
            "/etc//agentic//cert_bundle.state",
        ] {
            // Console write/append/writehex/rm, SFTP mutations and the
            // MicroPython FS FFI all reach one of these two shared gates.
            assert!(
                !operator_write_allowed(&entries, path),
                "write/append/writehex/delete allowed for {path}"
            );
            assert!(
                !console_write_allowed(&entries, path),
                "console mutation allowed for {path}"
            );
            assert!(!operator_read_allowed(&entries, path), "read: {path}");

            let saved = "/var/certtest/saved.nxcb";
            assert!(
                !(operator_write_allowed(&entries, path)
                    && operator_write_allowed(&entries, saved)),
                "rename source allowed for {path}"
            );
            assert!(
                !(operator_write_allowed(&entries, saved)
                    && operator_write_allowed(&entries, path)),
                "rename destination allowed for {path}"
            );
        }
        assert!(operator_write_allowed(
            &entries,
            "/etc/agentic/cert_bundle.bin.backup"
        ));
    }

    /// Installed packages are kernel-written: `signed/` is where a package's
    /// trust is recorded, so no operator write, rename or delete reaches the
    /// directory, its parents-as-targets or anything below it.
    #[test]
    fn installed_packages_dir_is_kernel_only() {
        let entries = rw_agentic();
        for path in [
            "/etc/agentic/packages",
            "/etc/agentic/packages/",
            "/etc/agentic/packages/signed",
            "/etc/agentic/packages/signed/evil.json",
            "/etc//agentic//packages/unsigned/x.json",
            // Renaming or removing a parent would move the directory.
            "/etc/agentic",
            "/etc",
        ] {
            assert!(!operator_write_allowed(&entries, path), "write: {path}");
            assert!(!console_write_allowed(&entries, path), "console: {path}");
        }
        // A sibling name is not the directory.
        assert!(operator_write_allowed(&entries, "/etc/agentic/packages2/x"));
    }

    /// Plan D Task 3 follow-up: the renewed TLS identity certificate is
    /// kernel-written like the bundle files, and the policy table spells
    /// the SAME path `device_identity` persists to.
    #[cfg(feature = "cert-bundle")]
    #[test]
    fn tls_identity_overlay_is_kernel_only() {
        use crate::kernel_fs_write_policy::TLS_IDENTITY_CERT_PATH;
        assert_eq!(
            crate::kernel_device_identity::RENEWED_CERT_PATH,
            TLS_IDENTITY_CERT_PATH
        );
        let entries = rw_agentic();
        for path in [
            TLS_IDENTITY_CERT_PATH,
            "/etc//agentic//tls_identity_cert.der",
            "/etc/agentic/tls_identity_cert.der/",
        ] {
            // Console write/append/writehex/rm/touch, SFTP mutations and the
            // MicroPython FS FFI (write_text/open/remove/rename) share these
            // two gates; an `rw` ACL entry does not open them.
            assert!(!operator_write_allowed(&entries, path), "write: {path}");
            assert!(!console_write_allowed(&entries, path), "console: {path}");
            // Read side matches the bundle files: operator reads refused.
            assert!(!operator_read_allowed(&entries, path), "read: {path}");
            let other = "/var/certtest/planted.der";
            assert!(
                !(operator_write_allowed(&entries, other)
                    && operator_write_allowed(&entries, path)),
                "mv onto {path}"
            );
            assert!(
                !(operator_write_allowed(&entries, path)
                    && operator_write_allowed(&entries, other)),
                "mv away {path}"
            );
        }
        for ancestor in ["/etc/agentic", "/etc/agentic/", "/etc", "/"] {
            assert!(
                !operator_write_allowed(&entries, ancestor),
                "rm -r / rmdir / mv {ancestor}"
            );
        }
    }

    #[test]
    fn cert_bundle_ancestor_rename_and_delete_are_denied() {
        let entries = rw_agentic();
        for ancestor in ["/etc/agentic", "/etc/agentic/", "/etc", "/"] {
            assert!(
                !operator_write_allowed(&entries, ancestor),
                "delete/rmdir allowed for {ancestor}"
            );
            assert!(
                !(operator_write_allowed(&entries, ancestor)
                    && operator_write_allowed(&entries, "/var/old-agentic")),
                "ancestor rename source allowed for {ancestor}"
            );
            assert!(
                !(operator_write_allowed(&entries, "/var/old-agentic")
                    && operator_write_allowed(&entries, ancestor)),
                "ancestor rename destination allowed for {ancestor}"
            );
        }
        assert!(operator_write_allowed(
            &entries,
            "/etc/agentic/public/note.txt"
        ));
    }
}

#[cfg(feature = "cert-bundle")]
mod cert_bundle_load_tests {
    use crate::kernel_cert_bundle_svc::{load_file, LoadError};
    use crate::support_fs_mem as fs;
    use nxcert_bundle::{
        assemble, encode_body, encode_signer, BodyFields, Kind, RecipientIn, SignerFields,
    };

    const STATE_PATH: &str = "/etc/agentic/cert_bundle.state";
    const CERT: &[u8] = &[0x30, 0x03, 0x02, 0x01, 0x01];

    fn structural_bundle(seq: u64) -> Vec<u8> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let signer = SignerFields {
            key_id: 7,
            not_before: now - 1_000,
            not_after: now + 100_000,
            revokes_below: 0,
            ed25519_pk: [0x11; 32],
            mldsa65_pk: [0x22; 1952],
        };
        let signer = encode_signer(&signer, &[0; 64], &[0; 3309]);
        let recipients = [RecipientIn {
            kind: Kind::Recovery,
            name: "recovery",
            der: CERT,
        }];
        let body = encode_body(&BodyFields {
            version: nxcert_bundle::Version::V1,
            tenant: [0x11; 16],
            group: [0x22; 16],
            seq,
            issued_at: now,
            not_after: now + 100_000,
            ca: &[],
            recipients: &recipients,
            revoked: &[],
            identities: &[],
            clients: &[],
            revoked_fp: &[],
        })
        .unwrap();
        assemble(
            nxcert_bundle::Version::V1,
            &signer,
            &body,
            &[0; 64],
            &[0; 3309],
        )
    }

    #[test]
    fn cert_load_canonicalizes_repeated_slashes_and_allows_normal_path() {
        let _serial = fs::serial();
        fs::reset();
        fs::put("/etc/agentic/fs_acl.conf", b"deny /var/private/\n");
        let bundle = structural_bundle(1);
        fs::put("/var/private/bundle.nxcb", &bundle);

        assert_eq!(
            load_file("//var/private/bundle.nxcb"),
            Err(LoadError::Read),
            "the canonical /var/private path is deny-listed"
        );
        assert!(fs::get(STATE_PATH).is_none(), "denied load wrote state");

        fs::put("/var/public/bundle.nxcb", &bundle);
        let loaded = load_file("/var/public/bundle.nxcb").unwrap();
        assert_eq!(loaded.seq, 1);
        assert_eq!(loaded.recipients, 1);
        assert!(fs::get(STATE_PATH).is_some());
    }
}

#[cfg(feature = "cert-bundle")]
/// Owner decision 3 (2026-11-26) + review fixes: trust-bundle expiry
/// warning — real `cert_sync_policy` leaf.
mod cert_expiry_policy_tests {
    use crate::kernel_cert_sync_policy::{
        checkin_cannot_happen, console_clean, expiry_audit_label, expiry_level, expiry_line,
        expiry_warn_threshold_secs, expiry_window_notice, hold_reason, DeferReason, ExpiryLevel,
        ExpiryWatch, HoldReason, LiveContent, EXPIRY_NOTE_PERIOD_SECS, EXPIRY_STALE_PERIODS,
        EXPIRY_UNCONDITIONAL_SECS, EXPIRY_UNCONDITIONAL_SLACK_SECS, EXPIRY_URGENT_SECS,
        EXPIRY_WARN_MIN_SECS, PERIOD_SECS,
    };
    const DAY: u64 = 86_400;

    #[test]
    fn threshold_quarter_lifetime_seven_day_floor_half_lifetime_cap() {
        // certsvc default 90 days -> 22.5 days.
        assert_eq!(expiry_warn_threshold_secs(0, 90 * DAY), 90 * DAY / 4);
        // 20-day bundle: 5 days < floor -> 7 days (under half the lifetime).
        assert_eq!(
            expiry_warn_threshold_secs(0, 20 * DAY),
            EXPIRY_WARN_MIN_SECS
        );
        // Review M-4: a 10-day bundle warns its last 5 days, not its whole
        // life; a 1-day bundle its last 12 h.
        assert_eq!(expiry_warn_threshold_secs(0, 10 * DAY), 5 * DAY);
        assert_eq!(expiry_warn_threshold_secs(0, DAY), DAY / 2);
        // Degenerate (issued after not_after): zero window.
        assert_eq!(expiry_warn_threshold_secs(5 * DAY, DAY), 0);
        let t = expiry_warn_threshold_secs(0, u64::MAX);
        assert!(t <= u64::MAX / 4 && u64::MAX / 4 - t < 4, "{t}");
    }

    #[test]
    fn level_tiers_refresh_window_always_threshold_only_when_cut_off() {
        // Re-review N-1 (2026-11-27): inside the server's refresh window
        // (7 days) always; out to the 25 % threshold only when a check-in
        // cannot happen.
        let (i, na) = (0, 90 * DAY);
        let warn_at = na - 90 * DAY / 4;
        assert_eq!(expiry_level(warn_at - 1, i, na, true), ExpiryLevel::Fine);
        assert_eq!(expiry_level(warn_at, i, na, true), ExpiryLevel::Warn);
        assert_eq!(expiry_level(warn_at, i, na, false), ExpiryLevel::Fine);
        // Item 7 (2026-11-27): a HEALTHY board is quiet at exactly the
        // server's refresh boundary (the server rebuilds now) and for one
        // check-in period plus the slack after it; the unconditional tier
        // starts there.
        let server_refresh_at = na - EXPIRY_WARN_MIN_SECS;
        assert_eq!(
            expiry_level(server_refresh_at, i, na, false),
            ExpiryLevel::Fine
        );
        assert_eq!(
            expiry_level(server_refresh_at + PERIOD_SECS, i, na, false),
            ExpiryLevel::Fine
        );
        assert_eq!(
            EXPIRY_UNCONDITIONAL_SECS,
            EXPIRY_WARN_MIN_SECS - PERIOD_SECS - EXPIRY_UNCONDITIONAL_SLACK_SECS
        );
        let refresh_at = na - EXPIRY_UNCONDITIONAL_SECS;
        assert_eq!(
            expiry_level(refresh_at - 1, i, na, false),
            ExpiryLevel::Fine
        );
        assert_eq!(expiry_level(refresh_at, i, na, false), ExpiryLevel::Warn);
        // A board that cannot check in still warns at the server boundary.
        assert_eq!(
            expiry_level(server_refresh_at, i, na, true),
            ExpiryLevel::Warn
        );
        assert_eq!(
            expiry_level(na - EXPIRY_URGENT_SECS, i, na, false),
            ExpiryLevel::Warn
        );
        assert_eq!(
            expiry_level(na - EXPIRY_URGENT_SECS + 1, i, na, false),
            ExpiryLevel::Urgent
        );
        assert_eq!(expiry_level(na, i, na, false), ExpiryLevel::Expired);
        // A 10-day bundle: threshold 5 days = its refresh tier, both ways.
        assert_eq!(
            expiry_level(10 * DAY - 5 * DAY, 0, 10 * DAY, false),
            ExpiryLevel::Warn
        );
    }

    /// Re-review N-1 (2026-11-27): the four board situations the review
    /// named, through the real `checkin_cannot_happen` + `expiry_level`.
    #[test]
    fn healthy_board_is_quiet_until_the_refresh_window() {
        let (i, na) = (0, 90 * DAY);
        let level = |left: u64, hold, last_ok, any, up| {
            let cannot = checkin_cannot_happen(hold, last_ok, any, up);
            expiry_level(na - left, i, na, cannot)
        };
        let up = 3 * DAY; // uptime
                          // Healthy: checked in successfully an hour ago, 20 days left.
        assert_eq!(
            level(20 * DAY, None, Some(up - 3600), true, up),
            ExpiryLevel::Fine
        );
        // Same board with a hold (live content defers its check-ins).
        let held = Some(HoldReason::Deferred(DeferReason::Live(
            LiveContent::Medical,
        )));
        assert_eq!(
            level(20 * DAY, held, Some(up - 3600), true, up),
            ExpiryLevel::Warn
        );
        // Healthy but only 6 days left: the server should have renewed.
        assert_eq!(
            level(6 * DAY, None, Some(up - 3600), true, up),
            ExpiryLevel::Warn
        );
        // Just booted, no result yet: unknown, not a hold.
        assert_eq!(level(20 * DAY, None, None, false, 60), ExpiryLevel::Fine);
        // The first due check-in resolved without success -> counts.
        assert_eq!(level(20 * DAY, None, None, true, 600), ExpiryLevel::Warn);
        // A board that never gets a result: unknown for one period only.
        assert!(!checkin_cannot_happen(None, None, false, PERIOD_SECS - 1));
        assert!(checkin_cannot_happen(None, None, false, PERIOD_SECS));
        // A stale success: EXPIRY_STALE_PERIODS periods with nothing new.
        let stale = EXPIRY_STALE_PERIODS * PERIOD_SECS;
        assert!(!checkin_cannot_happen(
            None,
            Some(100),
            true,
            100 + stale - 1
        ));
        assert!(checkin_cannot_happen(None, Some(100), true, 100 + stale));
    }

    #[test]
    fn hold_reason_names_the_most_fundamental_cause() {
        let live = Some(DeferReason::Live(LiveContent::Medical));
        assert_eq!(
            hold_reason(false, true, live, true, false),
            Some(HoldReason::NoServer)
        );
        assert_eq!(
            hold_reason(true, false, live, true, false),
            Some(HoldReason::NoIdentity)
        );
        assert_eq!(
            hold_reason(true, true, live, true, false),
            Some(HoldReason::Deferred(DeferReason::Live(
                LiveContent::Medical
            )))
        );
        assert_eq!(
            hold_reason(true, true, None, true, false),
            Some(HoldReason::LastFailed)
        );
        assert_eq!(
            hold_reason(true, true, None, false, false),
            Some(HoldReason::NoNetwork)
        );
        assert_eq!(hold_reason(true, true, None, false, true), None);
        assert_eq!(
            HoldReason::Deferred(DeferReason::Live(LiveContent::Video)).text(),
            "check-ins held by live content"
        );
        assert_eq!(HoldReason::NoServer.text(), "no check-in server configured");
    }

    #[test]
    fn audits_once_per_bundle_and_level_across_flaps_and_clock_jumps() {
        let mut w = ExpiryWatch::new();
        assert_eq!(w.step(ExpiryLevel::Fine, 7, 0), Default::default());
        let a = w.step(ExpiryLevel::Warn, 7, 10);
        assert!(a.note && a.audit);
        assert!(!w.loud_pending(), "Warn is not loud");
        // Review I-2: Warn -> Fine -> Warn (a check-in answering "up to
        // date", the network toggling) does not re-audit the same bundle.
        assert_eq!(w.step(ExpiryLevel::Fine, 7, 70), Default::default());
        let a = w.step(ExpiryLevel::Warn, 7, 130);
        assert!(!a.audit, "same bundle, same level: audited once");
        let a = w.step(ExpiryLevel::Warn, 7, 190);
        assert!(!a.note && !a.audit, "minute later: nothing");
        let a = w.step(ExpiryLevel::Warn, 7, 130 + EXPIRY_NOTE_PERIOD_SECS);
        assert!(a.note && !a.audit, "one note per day");
        // Clock jumps forward past not_after, then back.
        let a = w.step(ExpiryLevel::Expired, 7, 200 + EXPIRY_NOTE_PERIOD_SECS);
        assert!(a.audit && a.note && w.loud_pending());
        let a = w.step(ExpiryLevel::Warn, 7, 260 + EXPIRY_NOTE_PERIOD_SECS);
        assert!(!a.audit && !a.note, "jump back: nothing new");
        let a = w.step(ExpiryLevel::Urgent, 7, 320 + EXPIRY_NOTE_PERIOD_SECS);
        assert!(!a.audit, "Urgent is below the audited Expired");
        // A NEW bundle starts afresh.
        let a = w.step(ExpiryLevel::Warn, 8, 400 + EXPIRY_NOTE_PERIOD_SECS);
        assert!(a.audit && a.note);
        assert!(!w.loud_pending(), "a new bundle drops the old loud line");
        // Reboot: RAM state is new, so the first evaluation audits once
        // more (documented; the cert state file keeps its format).
        let mut rebooted = ExpiryWatch::new();
        assert!(rebooted.step(ExpiryLevel::Warn, 8, 5).audit);
        assert!(!rebooted.step(ExpiryLevel::Warn, 8, 65).audit);
    }

    #[test]
    fn loud_line_once_per_level_and_only_at_a_clean_console() {
        let mut w = ExpiryWatch::new();
        w.step(ExpiryLevel::Urgent, 1, 0);
        // Review I-5: a half-typed line / pending input / intercept waits.
        assert!(!w.take_loud(console_clean(true, false, false)));
        assert!(!w.take_loud(console_clean(false, true, false)));
        assert!(!w.take_loud(console_clean(false, false, true)));
        assert!(w.take_loud(console_clean(false, false, false)));
        assert!(!w.take_loud(true), "once");
        w.step(ExpiryLevel::Urgent, 1, 60);
        assert!(!w.take_loud(true), "same level: no second line");
        // Review I-4: EXPIRED is at least as loud as URGENT.
        w.step(ExpiryLevel::Expired, 1, 120);
        assert!(w.take_loud(true));
        // Re-review N-4 (2026-11-27): a queued line whose level went back
        // (clock jump back) is kept, not consumed silently, and written
        // when the level returns.
        let mut w = ExpiryWatch::new();
        w.step(ExpiryLevel::Urgent, 2, 0);
        w.step(ExpiryLevel::Fine, 2, 60);
        assert!(!w.take_loud(true), "nothing to print at Fine");
        assert!(w.loud_pending(), "kept, not dropped");
        w.step(ExpiryLevel::Urgent, 2, 120);
        assert!(w.take_loud(true), "written once the level is back");
    }

    #[test]
    fn texts_name_days_reason_and_remedy_and_fit_the_window() {
        let na = 90 * DAY;
        let now = na - 5 * DAY - 3 * 3600;
        let hold = Some(HoldReason::Deferred(DeferReason::Live(
            LiveContent::Medical,
        )));
        let l = expiry_line(ExpiryLevel::Warn, now, na, hold).unwrap();
        assert!(
            l.contains("5 days 3 h") && l.contains("held by live content"),
            "{l}"
        );
        assert!(l.contains("cert sync") && l.contains("cert load"), "{l}");
        let l = expiry_line(ExpiryLevel::Warn, now, na, None).unwrap();
        assert!(!l.contains('('), "no reason, no parenthesis: {l}");
        let u = expiry_line(
            ExpiryLevel::Urgent,
            na - 5 * 3600,
            na,
            Some(HoldReason::NoNetwork),
        )
        .unwrap();
        assert!(
            u.contains("URGENT") && u.contains("5 h") && u.contains("no network"),
            "{u}"
        );
        let e = expiry_line(ExpiryLevel::Expired, na + 1, na, None).unwrap();
        assert!(
            e.contains("EXPIRED") && e.contains("USB certificate mode is off"),
            "{e}"
        );
        assert!(expiry_line(ExpiryLevel::Fine, now, na, None).is_none());
        // Review M-1: no `held:` without a reason.
        assert_eq!(
            expiry_audit_label(ExpiryLevel::Expired, None).as_deref(),
            Some("bundle-expired")
        );
        assert_eq!(
            expiry_audit_label(ExpiryLevel::Warn, Some(HoldReason::LastFailed)).as_deref(),
            Some("bundle-expiry-warning:held:last-check-in-failed")
        );
        for level in [ExpiryLevel::Warn, ExpiryLevel::Urgent, ExpiryLevel::Expired] {
            let n = expiry_window_notice(level, na - 22 * DAY, na).unwrap();
            assert!(n.len() <= 64, "NXUI label cap: {n:?}");
        }
        assert!(expiry_window_notice(ExpiryLevel::Fine, 0, na).is_none());
    }
}

// Review I-3 (2026-11-26): this gate had slid onto the expiry module above;
// the sync-policy tests use a module mounted only under `cert-bundle`.
#[cfg(feature = "cert-bundle")]
mod cert_sync_policy_tests {
    use crate::kernel_cert_sync_policy::{
        classify, request_path, should_audit, Outcome, Schedule, SyncState, BACKOFF_CAP_SECS,
        BACKOFF_START_SECS, PERIOD_SECS,
    };

    /// Final review m-2: the check-in host's pin set changes only at the
    /// local console, outside agent origin; other hosts are unaffected.
    #[test]
    fn sync_host_pin_changes_need_the_local_console() {
        use crate::kernel_cert_sync_policy::sync_pin_change_allowed as allowed;
        let sync = Some("certsvc.hospital.example");
        for host in [
            "certsvc.hospital.example",
            "CertSvc.Hospital.Example",
            "certsvc.hospital.example.",
        ] {
            assert!(allowed(host, sync, true, false), "{host}");
            assert!(!allowed(host, sync, false, false), "{host}: SSH / script");
            assert!(!allowed(host, sync, true, true), "{host}: agent origin");
            assert!(!allowed(host, sync, false, true), "{host}");
        }
        for host in ["other.example", "certsvc.hospital.example.evil", "10.0.2.2"] {
            assert!(
                allowed(host, sync, false, true),
                "{host}: not the check-in host"
            );
        }
        assert!(
            allowed("10.0.2.2", None, false, true),
            "no check-in configured"
        );
        assert!(!allowed("10.0.2.2", Some("10.0.2.2"), false, false));
        // Review B8-1 (2026-11-26): a configured host baked with a trailing
        // dot still matches, with or without the dot, in any case.
        let dotted = Some("CertSvc.Hospital.Example.");
        for host in [
            "certsvc.hospital.example",
            "certsvc.hospital.example.",
            "CERTSVC.HOSPITAL.EXAMPLE",
        ] {
            assert!(!allowed(host, dotted, false, false), "{host}");
            assert!(allowed(host, dotted, true, false), "{host}");
        }
        assert!(allowed("other.example", dotted, false, true));
    }

    #[test]
    fn path_encodes_after() {
        assert_eq!(request_path(0), "/v1/boards/self/bundle?after=0");
        assert_eq!(request_path(42), "/v1/boards/self/bundle?after=42");
        assert_eq!(
            request_path(u64::MAX),
            "/v1/boards/self/bundle?after=18446744073709551615"
        );
    }

    #[test]
    fn classify_matrix() {
        assert_eq!(classify(200, 1), Outcome::Bundle);
        assert_eq!(classify(200, 0), Outcome::Unexpected, "200 without a body");
        assert_eq!(classify(204, 0), Outcome::UpToDate);
        assert_eq!(classify(204, 3), Outcome::Unexpected, "204 with a body");
        assert_eq!(classify(404, 0), Outcome::NotYet);
        assert_eq!(classify(403, 0), Outcome::Refused);
        assert_eq!(classify(400, 0), Outcome::BadRequest);
        for status in [500, 502, 503, 599] {
            assert_eq!(classify(status, 0), Outcome::Unavailable);
        }
        // Redirects are never followed; anything unlisted is unexpected.
        for status in [201, 301, 302, 307, 308, 401, 409, 429, 600, 0] {
            assert_eq!(classify(status, 10), Outcome::Unexpected, "{status}");
        }
        for (outcome, failure) in [
            (Outcome::Bundle, false),
            (Outcome::UpToDate, false),
            (Outcome::NotYet, false),
            (Outcome::Refused, true),
            (Outcome::BadRequest, true),
            (Outcome::Unavailable, true),
            (Outcome::Unexpected, true),
        ] {
            assert_eq!(outcome.is_failure(), failure, "{outcome:?}");
        }
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let mut schedule = Schedule::new();
        let mut now = 1_000;
        let mut expected = BACKOFF_START_SECS;
        let mut seen = Vec::new();
        for _ in 0..16 {
            schedule.on_failure(now);
            let next = schedule.next_due().unwrap();
            assert_eq!(next - now, expected);
            assert!(!schedule.is_due(next - 1, true), "never early");
            assert!(schedule.is_due(next, true));
            seen.push(next - now);
            now = next;
            expected = (expected * 2).min(BACKOFF_CAP_SECS);
        }
        assert_eq!(&seen[..4], &[60, 120, 240, 480]);
        assert_eq!(*seen.last().unwrap(), BACKOFF_CAP_SECS);
        assert_eq!(BACKOFF_CAP_SECS, 6 * 3600);
    }

    #[test]
    fn success_resets_to_six_hours() {
        let mut schedule = Schedule::new();
        for t in 0..5 {
            schedule.on_failure(t * 10);
        }
        schedule.on_success(10_000);
        assert_eq!(schedule.next_due(), Some(10_000 + PERIOD_SECS));
        assert_eq!(PERIOD_SECS, 21_600);
        // Back-off starts over after a success.
        schedule.on_failure(20_000);
        assert_eq!(schedule.next_due(), Some(20_000 + BACKOFF_START_SECS));
    }

    #[test]
    fn boot_attempt_waits_for_address() {
        let mut schedule = Schedule::new();
        assert_eq!(schedule.next_due(), None, "boot attempt pending");
        assert!(!schedule.is_due(0, false));
        assert!(!schedule.is_due(1_000_000, false), "no address, never due");
        assert!(
            schedule.is_due(5, true),
            "first attempt as soon as there is an address"
        );
        schedule.on_failure(5);
        // An overdue retry still waits for the address to come back.
        assert!(!schedule.is_due(10_000, false));
        assert!(schedule.is_due(10_000, true));
    }

    #[test]
    fn cancel_retries_after_one_interval_without_doubling() {
        let mut schedule = Schedule::new();
        // A cancel on a healthy schedule: one normal retry interval.
        schedule.on_cancel(100);
        assert_eq!(schedule.next_due(), Some(100 + BACKOFF_START_SECS));
        schedule.on_cancel(200);
        assert_eq!(
            schedule.next_due(),
            Some(200 + BACKOFF_START_SECS),
            "cancels never escalate"
        );
        // Inside a failure streak: wait the CURRENT step, do not double it.
        schedule.on_failure(1_000); // next 1_060, step -> 120
        schedule.on_cancel(1_060);
        assert_eq!(schedule.next_due(), Some(1_060 + 120));
        schedule.on_failure(1_180);
        assert_eq!(schedule.next_due(), Some(1_180 + 120), "streak resumes");
    }

    #[test]
    fn scheduled_start_needs_quiet_console() {
        use crate::kernel_cert_sync_policy::{blocking_reason, ConsoleGates, DeferReason, Site};
        let quiet = ConsoleGates {
            input_idle_secs: u64::MAX,
            ..ConsoleGates::default()
        };
        assert_eq!(blocking_reason(Site::MainLoop, quiet, false), None);
        for (gates, want) in [
            (
                ConsoleGates {
                    command_running: true,
                    ..quiet
                },
                DeferReason::Command,
            ),
            (
                ConsoleGates {
                    python_busy: true,
                    ..quiet
                },
                DeferReason::ForegroundApp,
            ),
            (
                ConsoleGates {
                    line_in_progress: true,
                    ..quiet
                },
                DeferReason::Typing,
            ),
            (
                ConsoleGates {
                    input_pending: true,
                    ..quiet
                },
                DeferReason::InputPending,
            ),
            (
                ConsoleGates {
                    sync_running: true,
                    ..quiet
                },
                DeferReason::SyncRunning,
            ),
            (
                ConsoleGates {
                    safety_display_active: true,
                    ..quiet
                },
                DeferReason::SafetyDisplay,
            ),
        ] {
            assert_eq!(
                blocking_reason(Site::MainLoop, gates, false),
                Some(want),
                "{gates:?}"
            );
        }
        // A focused window only needs input idleness (review N-2).
        let wm = ConsoleGates {
            wm_window_focused: true,
            ..quiet
        };
        assert_eq!(blocking_reason(Site::MainLoop, wm, false), None);
        assert_eq!(
            blocking_reason(
                Site::MainLoop,
                ConsoleGates {
                    input_idle_secs: 59,
                    ..wm
                },
                false
            ),
            Some(DeferReason::WindowActive)
        );
    }

    #[test]
    fn poll_ceilings_leave_the_wall_clock_in_charge() {
        // Plan D Task 4 e2e: 2000 / 5000 polls ended a check-in after ~3 s
        // of spinning (QEMU measured), before the 10 s / 30 s deadlines.
        // The ceilings must be the llm_remote order of magnitude.
        use crate::kernel_cert_sync_policy::{HANDSHAKE_MAX_POLLS, RESPONSE_IDLE_MAX_POLLS};
        assert!(HANDSHAKE_MAX_POLLS >= 10_000_000);
        assert!(RESPONSE_IDLE_MAX_POLLS >= 2 * HANDSHAKE_MAX_POLLS);
    }

    /// The gates exactly as `cert_bundle_svc::gui_idle_tick` builds them at
    /// `nexusai_gui_idle_wait` inside a foreground `python run` NXUI app:
    /// the app IS the running command, Python is in its interpreter, a GUI
    /// session is live (review N-1: the old test overrode these states at
    /// the MAIN LOOP, where they never occur).
    fn gui_app_gates(idle: u64) -> crate::kernel_cert_sync_policy::ConsoleGates {
        crate::kernel_cert_sync_policy::ConsoleGates {
            command_running: true,
            python_busy: true,
            python_gui: true,
            input_idle_secs: idle,
            ..Default::default()
        }
    }

    #[test]
    fn deferral_is_bounded_by_the_cap() {
        // Task 3 review I-1 / fix round 2 N-1, N-2: a kiosk app checks in
        // from its idle doze once input has been idle, and a due check-in
        // held past the cap is audited once.
        use crate::kernel_cert_sync_policy::{
            ConsoleGates, DeferReason, Deferral, InputOwner, Site, StartDecision,
            DEFERRAL_CAP_SECS, GUI_IDLE_AFTER_CAP_SECS, GUI_IDLE_SECS,
        };
        let gui = Site::GuiIdle {
            stack: crate::kernel_cert_sync_policy::GuiStack::Ok,
        };
        let mut d = Deferral::new();
        assert_eq!(
            d.decide(false, gui, gui_app_gates(0), 10),
            StartDecision::NotDue
        );
        assert_eq!(d.deferred_since(), None);
        // Due while the operator uses the app: deferred, time recorded.
        assert_eq!(
            d.decide(true, gui, gui_app_gates(GUI_IDLE_SECS - 1), 100),
            StartDecision::Defer {
                reason: DeferReason::WindowActive,
                audit_cap: false
            }
        );
        assert_eq!(d.deferred_since(), Some(100));
        assert_eq!(d.reason(), Some(DeferReason::WindowActive));
        // Idle long enough: starts, the window keeps its keys.
        assert_eq!(
            d.decide(true, gui, gui_app_gates(GUI_IDLE_SECS), 130),
            StartDecision::Start {
                owner: InputOwner::Window,
                deferred_secs: 30
            }
        );
        assert_eq!(d.deferred_since(), None, "the attempt started");
        // Busy for the whole hour: the cap crossing is audited ONCE.
        assert!(matches!(
            d.decide(true, gui, gui_app_gates(0), 1_000),
            StartDecision::Defer {
                audit_cap: false,
                ..
            }
        ));
        assert_eq!(
            d.decide(true, gui, gui_app_gates(0), 1_000 + DEFERRAL_CAP_SECS),
            StartDecision::Defer {
                reason: DeferReason::WindowActive,
                audit_cap: true
            }
        );
        assert_eq!(
            d.decide(true, gui, gui_app_gates(0), 2_000 + DEFERRAL_CAP_SECS),
            StartDecision::Defer {
                reason: DeferReason::WindowActive,
                audit_cap: false
            }
        );
        // Past the cap a short pause is enough.
        assert_eq!(
            d.decide(
                true,
                gui,
                gui_app_gates(GUI_IDLE_AFTER_CAP_SECS),
                2_001 + DEFERRAL_CAP_SECS
            ),
            StartDecision::Start {
                owner: InputOwner::Window,
                deferred_secs: 1_001 + DEFERRAL_CAP_SECS
            }
        );
        // A new streak audits again.
        let _ = d.decide(true, gui, gui_app_gates(0), 50_000);
        assert!(matches!(
            d.decide(true, gui, gui_app_gates(0), 50_000 + DEFERRAL_CAP_SECS),
            StartDecision::Defer {
                audit_cap: true,
                ..
            }
        ));
        // Not due any more: forgotten.
        assert_eq!(
            d.decide(false, gui, gui_app_gates(0), 60_000),
            StartDecision::NotDue
        );
        assert_eq!(d.deferred_since(), None);
        // A focused WM window at the main loop: same idleness rule, the
        // window owns the keys.
        let wm = ConsoleGates {
            wm_window_focused: true,
            input_idle_secs: GUI_IDLE_SECS,
            ..ConsoleGates::default()
        };
        assert_eq!(
            Deferral::new().decide(true, Site::MainLoop, wm, 5),
            StartDecision::Start {
                owner: InputOwner::Window,
                deferred_secs: 0
            }
        );
        // The console prompt: the console owns the keys (they are replayed).
        assert_eq!(
            Deferral::new().decide(true, Site::MainLoop, ConsoleGates::default(), 5),
            StartDecision::Start {
                owner: InputOwner::Console,
                deferred_secs: 0
            }
        );
    }

    #[test]
    fn nested_sites_only_record_and_stack_gates_the_gui_site() {
        use crate::kernel_cert_sync_policy::{
            gui_stack_need, gui_stack_verdict, stack_peak_unsafe, DeferReason, Deferral, GuiStack,
            Site, StartDecision, DEFERRAL_CAP_SECS, GUI_SITE_PRECEDENCE_SECS,
            GUI_STACK_FLOOR_BYTES,
        };
        // Any other nested pump (script mid-bytecode, inference, client
        // wait): never starts, recorded, audited once past the cap.
        let mut d = Deferral::new();
        assert_eq!(
            d.decide(true, Site::Nested, gui_app_gates(u64::MAX), 0),
            StartDecision::Defer {
                reason: DeferReason::ForegroundApp,
                audit_cap: false
            }
        );
        assert_eq!(d.deferred_since(), Some(0));
        assert_eq!(
            d.decide(
                true,
                Site::Nested,
                gui_app_gates(u64::MAX),
                DEFERRAL_CAP_SECS
            ),
            StartDecision::Defer {
                reason: DeferReason::ForegroundApp,
                audit_cap: true
            }
        );
        // The GUI site without the measured stack budget: suspended; latched
        // off: suspended with its own reason.
        for (stack, reason) in [
            (GuiStack::Short, DeferReason::StackHeadroom),
            (GuiStack::Latched, DeferReason::StackLatched),
        ] {
            assert_eq!(
                Deferral::new().decide(true, Site::GuiIdle { stack }, gui_app_gates(u64::MAX), 0),
                StartDecision::Defer {
                    reason,
                    audit_cap: false
                }
            );
        }
        // Review I-B: the need is the floor AND twice the deepest measured
        // peak; before any measurement, the floor alone.
        assert_eq!(gui_stack_need(0), GUI_STACK_FLOOR_BYTES);
        assert_eq!(gui_stack_need(100 * 1024), GUI_STACK_FLOOR_BYTES);
        assert_eq!(gui_stack_need(1000 * 1024), 2000 * 1024);
        assert_eq!(
            gui_stack_verdict(GUI_STACK_FLOOR_BYTES, 0, false),
            GuiStack::Ok
        );
        assert_eq!(
            gui_stack_verdict(GUI_STACK_FLOOR_BYTES - 1, 0, false),
            GuiStack::Short
        );
        assert_eq!(
            gui_stack_verdict(1999 * 1024, 1000 * 1024, false),
            GuiStack::Short
        );
        assert_eq!(gui_stack_verdict(4096 * 1024, 0, true), GuiStack::Latched);
        assert!(
            GUI_STACK_FLOOR_BYTES < 4 * 1024 * 1024,
            "the core-0 stack is 4 MiB"
        );
        // The floor keeps >= 3x the QEMU-measured install peak (436 KiB after
        // the sshd prologue fix) for what was not measured (release/LTO, a
        // board build).
        assert!(
            GUI_STACK_FLOOR_BYTES
                >= 3 * crate::kernel_cert_sync_policy::MEASURED_INSTALL_PEAK_KIB * 1024
        );
        // A run past 75 % of its headroom latches the site off.
        assert!(!stack_peak_unsafe(3 * 1024, 4 * 1024));
        assert!(stack_peak_unsafe(3 * 1024 + 1, 4 * 1024));
        assert!(stack_peak_unsafe(usize::MAX, usize::MAX / 2));
        // Review m-A: the GUI loop's own pump (`note_nested`) right after the
        // GUI site keeps the GUI site's reason and never takes the audit.
        let live = crate::kernel_cert_sync_policy::ConsoleGates {
            live: Some(crate::kernel_cert_sync_policy::LiveContent::Medical),
            ..gui_app_gates(u64::MAX)
        };
        let gui = Site::GuiIdle {
            stack: GuiStack::Ok,
        };
        let mut d = Deferral::new();
        let held = StartDecision::Defer {
            reason: DeferReason::Live(crate::kernel_cert_sync_policy::LiveContent::Medical),
            audit_cap: false,
        };
        assert_eq!(d.decide(true, gui, live, 10), held);
        assert_eq!(d.decide(true, Site::Nested, gui_app_gates(0), 10), held);
        assert_eq!(d.reason().map(DeferReason::label), Some("live-medical"));
        // Past the cap the audit row carries the GUI site's reason.
        assert_eq!(
            d.decide(true, gui, live, 10 + DEFERRAL_CAP_SECS),
            StartDecision::Defer {
                reason: DeferReason::Live(crate::kernel_cert_sync_policy::LiveContent::Medical),
                audit_cap: true
            }
        );
        assert_eq!(
            d.decide(true, Site::Nested, gui_app_gates(0), 11 + DEFERRAL_CAP_SECS),
            StartDecision::Defer {
                reason: DeferReason::Live(crate::kernel_cert_sync_policy::LiveContent::Medical),
                audit_cap: false
            }
        );
        // Once the GUI site is quiet for a while, a nested pump decides again.
        assert_eq!(
            d.decide(
                true,
                Site::Nested,
                gui_app_gates(0),
                10 + DEFERRAL_CAP_SECS + GUI_SITE_PRECEDENCE_SECS
            ),
            StartDecision::Defer {
                reason: DeferReason::ForegroundApp,
                audit_cap: false
            }
        );
    }

    #[test]
    fn live_content_is_never_interrupted() {
        // Fix round 3, review I-A: a watched screen is idle by design; live
        // content holds a due check-in at every site, past the cap too, with
        // its own reason.
        use crate::kernel_cert_sync_policy::{
            ConsoleGates, DeferReason, Deferral, GuiStack, LiveContent, Site, StartDecision,
            DEFERRAL_CAP_SECS,
        };
        let days = 100 * 24 * 3600;
        for (kind, label) in [
            (LiveContent::Medical, "live-medical"),
            (LiveContent::Video, "live-video"),
            (LiveContent::Recording, "recording"),
            (LiveContent::UsbShare, "usb-share-window"),
            (LiveContent::DoNotInterrupt, "app-do-not-interrupt"),
        ] {
            for (site, base) in [
                (
                    Site::GuiIdle {
                        stack: GuiStack::Ok,
                    },
                    gui_app_gates(u64::MAX),
                ),
                (
                    Site::MainLoop,
                    ConsoleGates {
                        input_idle_secs: u64::MAX,
                        ..ConsoleGates::default()
                    },
                ),
            ] {
                let gates = ConsoleGates {
                    live: Some(kind),
                    ..base
                };
                let mut d = Deferral::new();
                assert_eq!(
                    d.decide(true, site, gates, 0),
                    StartDecision::Defer {
                        reason: DeferReason::Live(kind),
                        audit_cap: false
                    }
                );
                assert_eq!(DeferReason::Live(kind).label(), label);
                // Audited once past the cap, never started.
                assert_eq!(
                    d.decide(true, site, gates, DEFERRAL_CAP_SECS),
                    StartDecision::Defer {
                        reason: DeferReason::Live(kind),
                        audit_cap: true
                    }
                );
                assert!(matches!(
                    d.decide(true, site, gates, days),
                    StartDecision::Defer {
                        audit_cap: false,
                        ..
                    }
                ));
                // The same screen without live content starts.
                assert!(matches!(
                    d.decide(true, site, base, days + 1),
                    StartDecision::Start { .. }
                ));
            }
        }
    }

    #[test]
    fn overflowed_type_ahead_drops_the_unfinished_line_whole() {
        // Review m-C: never leave the head of a cut line for the next Enter.
        use crate::kernel_busy_cancel_latch::unfinished_tail;
        assert_eq!(unfinished_tail(b"ls\rwriteh"), (6, true));
        assert_eq!(unfinished_tail(b"ls\r"), (0, true));
        assert_eq!(unfinished_tail(b"a\nb\r\ncd"), (2, true));
        // No terminator: everything kept is part of the cut line (and so is
        // a line typed before the job).
        assert_eq!(unfinished_tail(b"writehex /var/x 0011"), (20, false));
        assert_eq!(unfinished_tail(b""), (0, false));
    }

    #[test]
    fn deferral_never_overrides_a_running_command_or_a_safety_display() {
        use crate::kernel_cert_sync_policy::{
            ConsoleGates, Deferral, Site, StartDecision, STALE_LINE_IDLE_SECS,
        };
        let quiet = ConsoleGates {
            input_idle_secs: u64::MAX,
            ..ConsoleGates::default()
        };
        let days = 100 * 24 * 3600;
        for (site, gates) in [
            (
                Site::MainLoop,
                ConsoleGates {
                    input_pending: true,
                    ..quiet
                },
            ),
            (
                Site::MainLoop,
                ConsoleGates {
                    command_running: true,
                    ..quiet
                },
            ),
            (
                Site::MainLoop,
                ConsoleGates {
                    sync_running: true,
                    ..quiet
                },
            ),
            (
                Site::MainLoop,
                ConsoleGates {
                    safety_display_active: true,
                    ..quiet
                },
            ),
            (
                Site::GuiIdle {
                    stack: crate::kernel_cert_sync_policy::GuiStack::Ok,
                },
                ConsoleGates {
                    safety_display_active: true,
                    ..gui_app_gates(u64::MAX)
                },
            ),
        ] {
            let mut d = Deferral::new();
            assert!(matches!(
                d.decide(true, site, gates, 0),
                StartDecision::Defer { .. }
            ));
            assert!(
                matches!(
                    d.decide(true, site, gates, days),
                    StartDecision::Defer { .. }
                ),
                "{site:?} {gates:?} must never be overridden"
            );
        }
        // Review N-3: a half-typed line holds the check-in while it is
        // fresh, and before the cap however idle it is ...
        let typed = |idle| ConsoleGates {
            line_in_progress: true,
            input_idle_secs: idle,
            ..ConsoleGates::default()
        };
        let mut d = Deferral::new();
        assert!(matches!(
            d.decide(true, Site::MainLoop, typed(u64::MAX), 0),
            StartDecision::Defer { .. }
        ));
        // ... past the cap, a line someone is still at holds it ...
        assert!(matches!(
            d.decide(true, Site::MainLoop, typed(STALE_LINE_IDLE_SECS - 1), days),
            StartDecision::Defer {
                audit_cap: true,
                ..
            }
        ));
        // ... and one left alone for STALE_LINE_IDLE_SECS is abandoned.
        assert!(matches!(
            d.decide(true, Site::MainLoop, typed(STALE_LINE_IDLE_SECS), days + 1),
            StartDecision::Start { .. }
        ));
    }

    #[test]
    fn audit_only_on_state_change() {
        use SyncState::*;
        assert!(should_audit(None, UpToDate), "first result");
        assert!(!should_audit(Some(UpToDate), UpToDate), "repeated 204");
        assert!(
            should_audit(Some(UpToDate), Failed("tcp-connect")),
            "first failure"
        );
        assert!(
            !should_audit(Some(Failed("tcp-connect")), Failed("tcp-connect")),
            "streak"
        );
        assert!(should_audit(
            Some(Failed("tcp-connect")),
            Failed("tls-handshake")
        ));
        assert!(
            should_audit(Some(Failed("tls-handshake")), UpToDate),
            "recovery"
        );
        assert!(
            should_audit(Some(Installed(3)), Installed(3)),
            "every install"
        );
        assert!(should_audit(Some(UpToDate), Installed(4)));
        assert!(!should_audit(Some(NotYet), NotYet));
        assert!(should_audit(
            Some(Refused("rollback")),
            Refused("bundle-sig")
        ));
        assert!(!should_audit(
            Some(Refused("rollback")),
            Refused("rollback")
        ));
    }
}

#[cfg(feature = "cert-bundle")]
mod cert_sync_service_tests {
    use crate::kernel_audit as audit;
    use crate::kernel_cert_bundle_svc::{
        hold_acceptance_for_test, load_file, next_sync_due_for_test, recipients,
        reset_sync_for_test, run_sync_for_test, sync_now, sync_via, FetchError, HttpReply,
        LoadError, SyncError, SyncResult, SyncTarget, Trigger, SYNC_RESPONSE_CAP,
    };
    use crate::kernel_crypto::crc32;
    use crate::support_fs_mem as fs;
    use nxcert_bundle::{
        assemble, encode_body, encode_signer, BodyFields, Kind, RecipientIn, Refusal, SignerFields,
        MAX_FILE,
    };

    const STATE_PATH: &str = "/etc/agentic/cert_bundle.state";
    const BUNDLE_PATH: &str = "/etc/agentic/cert_bundle.bin";
    const CERT: &[u8] = &[0x30, 0x03, 0x02, 0x01, 0x01];
    const TARGET: SyncTarget = SyncTarget {
        host: "10.0.2.2",
        port: 58453,
        pin: [0xA5; 32],
    };

    fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    struct Spec {
        seq: u64,
        tenant: [u8; 16],
        not_after_delta: i64,
        bad_sig: bool,
        recipient: &'static str,
    }

    const GOOD: Spec = Spec {
        seq: 1,
        tenant: [0x11; 16],
        not_after_delta: 100_000,
        bad_sig: false,
        recipient: "recovery",
    };

    fn bundle(spec: Spec) -> Vec<u8> {
        let now = now();
        let signer = SignerFields {
            key_id: 7,
            not_before: now - 1_000,
            not_after: now + 100_000,
            revokes_below: 0,
            ed25519_pk: [0x11; 32],
            mldsa65_pk: [0x22; 1952],
        };
        let signer = encode_signer(&signer, &[0; 64], &[0; 3309]);
        let recipients = [RecipientIn {
            kind: Kind::Recovery,
            name: spec.recipient,
            der: CERT,
        }];
        let body = encode_body(&BodyFields {
            version: nxcert_bundle::Version::V1,
            tenant: spec.tenant,
            group: [0x22; 16],
            seq: spec.seq,
            issued_at: now - 500,
            not_after: now.saturating_add_signed(spec.not_after_delta),
            ca: &[],
            recipients: &recipients,
            revoked: &[],
            identities: &[],
            clients: &[],
            revoked_fp: &[],
        })
        .unwrap();
        let ed = if spec.bad_sig { [0xBD; 64] } else { [0; 64] };
        assemble(nxcert_bundle::Version::V1, &signer, &body, &ed, &[0; 3309])
    }

    /// Fresh FS with bundle seq 1 loaded through the OFFLINE path.
    fn seeded() {
        fs::reset();
        fs::put("/var/certtest/seq1.nxcb", &bundle(GOOD));
        assert_eq!(load_file("/var/certtest/seq1.nxcb").unwrap().seq, 1);
        let _ = fs::take_upserts();
    }

    fn reply(status: u16, body: Vec<u8>) -> Result<HttpReply, FetchError> {
        Ok(HttpReply { status, body })
    }

    fn stored() -> (Option<Vec<u8>>, Option<Vec<u8>>) {
        (fs::get(STATE_PATH), fs::get(BUNDLE_PATH))
    }

    /// Re-review N-3 (2026-11-27): the expiry times cache and the expiry
    /// watch were keyed on the seq alone.  A different bundle with the SAME
    /// seq (here: the stored file replaced, then the boot restore) must not
    /// reuse the first bundle's `not_after`.
    #[test]
    fn expiry_times_follow_a_new_bundle_with_the_same_seq() {
        use crate::kernel_cert_bundle_svc::expiry_window_notice;
        const DAY: i64 = 86_400;
        let _fs = fs::serial();
        fs::reset();
        let far = bundle(Spec {
            not_after_delta: 40 * DAY,
            ..GOOD
        });
        fs::put("/var/certtest/far.nxcb", &far);
        assert_eq!(load_file("/var/certtest/far.nxcb").unwrap().seq, 1);
        assert_eq!(expiry_window_notice(), Ok(None), "40 days left: quiet");
        // Same seq, 12 h left (URGENT: a bundle this fresh can only be
        // inside its window when it is that short).
        let near = bundle(Spec {
            not_after_delta: DAY / 2,
            ..GOOD
        });
        fs::put(BUNDLE_PATH, &near);
        crate::kernel_cert_bundle_svc::boot_restore(&mut crate::drivers::uart::Uart::new());
        let notice = expiry_window_notice().expect("locks free");
        assert!(
            notice.as_deref().is_some_and(|n| n.contains("expire in")),
            "stale cached times: {notice:?}"
        );
    }

    #[test]
    fn sync_accepts_newer_bundle_same_as_load() {
        let _fs = fs::serial();
        seeded();
        let seq2 = bundle(Spec {
            seq: 2,
            recipient: "recovery-2",
            ..GOOD
        });
        let mut paths = Vec::new();
        let served = seq2.clone();
        let result = sync_via(Some(&TARGET), true, &mut |target, path| {
            assert_eq!(target, &TARGET);
            paths.push(path.to_string());
            reply(200, served.clone())
        });
        let Ok(SyncResult::Installed(summary)) = result else {
            panic!("{result:?}");
        };
        assert_eq!((summary.seq, summary.recipients), (2, 1));
        assert_eq!(paths, vec!["/v1/boards/self/bundle?after=1".to_string()]);
        let synced = stored();
        assert_eq!(synced.1.as_deref(), Some(seq2.as_slice()));
        assert_eq!(
            recipients()[0].name,
            "recovery-2",
            "installed for USB cert mode"
        );

        // The same bytes through `cert load` leave byte-identical state.
        seeded();
        fs::put("/var/certtest/seq2.nxcb", &seq2);
        assert_eq!(load_file("/var/certtest/seq2.nxcb").unwrap().seq, 2);
        assert_eq!(
            stored(),
            synced,
            "load and sync persist the same state + bundle"
        );
    }

    #[test]
    fn sync_204_changes_nothing() {
        let _fs = fs::serial();
        seeded();
        let before = stored();
        let result = sync_via(Some(&TARGET), true, &mut |_, path| {
            assert_eq!(path, "/v1/boards/self/bundle?after=1");
            reply(204, Vec::new())
        });
        assert_eq!(result, Ok(SyncResult::UpToDate));
        assert_eq!(stored(), before);
        assert!(fs::take_upserts().is_empty(), "no write at all");
        // 404 is "nothing yet": also not a write.
        let result = sync_via(Some(&TARGET), true, &mut |_, _| reply(404, Vec::new()));
        assert_eq!(result, Ok(SyncResult::NotYet));
        assert!(fs::take_upserts().is_empty());
        // Non-bundle statuses fail without touching anything.
        for status in [400, 403, 503, 302] {
            let result = sync_via(Some(&TARGET), true, &mut |_, _| reply(status, Vec::new()));
            assert!(
                matches!(result, Err(SyncError::Status(_))),
                "{status}: {result:?}"
            );
        }
        assert_eq!(stored(), before);
        assert!(fs::take_upserts().is_empty());
    }

    #[test]
    fn sync_refusal_keeps_stored_bundle() {
        let _fs = fs::serial();
        seeded();
        // Stored is seq 2, so a seq-1 bundle is a rollback.
        fs::put("/var/certtest/seq2.nxcb", &bundle(Spec { seq: 2, ..GOOD }));
        load_file("/var/certtest/seq2.nxcb").unwrap();
        let _ = fs::take_upserts();
        let before = stored();
        for (spec, refusal) in [
            (
                Spec {
                    seq: 3,
                    tenant: [0x33; 16],
                    ..GOOD
                },
                Refusal::WrongTenant,
            ),
            (Spec { seq: 1, ..GOOD }, Refusal::Rollback),
            (
                Spec {
                    seq: 3,
                    bad_sig: true,
                    ..GOOD
                },
                Refusal::BundleSig,
            ),
            (
                Spec {
                    seq: 3,
                    not_after_delta: -10,
                    ..GOOD
                },
                Refusal::Expired,
            ),
        ] {
            let body = bundle(spec);
            let result = sync_via(Some(&TARGET), true, &mut |_, _| reply(200, body.clone()));
            assert_eq!(
                result,
                Err(SyncError::Refused(LoadError::Refused(refusal))),
                "{refusal:?}"
            );
            assert_eq!(stored(), before, "{refusal:?} changed the stored bundle");
            assert!(fs::take_upserts().is_empty(), "{refusal:?} wrote");
        }
        assert_eq!(recipients().len(), 1, "installed bundle still serves");
    }

    #[test]
    fn sync_oversize_body_refused() {
        let _fs = fs::serial();
        seeded();
        let before = stored();
        assert!(SYNC_RESPONSE_CAP > MAX_FILE && SYNC_RESPONSE_CAP <= MAX_FILE + 16 * 1024);
        let result = sync_via(Some(&TARGET), true, &mut |_, _| {
            reply(200, vec![0u8; MAX_FILE + 1])
        });
        assert_eq!(result, Err(SyncError::Fetch(FetchError::Oversize)));
        // The transport's own cut-off arrives as the same class.
        let result = sync_via(Some(&TARGET), true, &mut |_, _| Err(FetchError::Oversize));
        assert_eq!(result, Err(SyncError::Fetch(FetchError::Oversize)));
        assert_eq!(stored(), before);
        assert!(fs::take_upserts().is_empty());
    }

    #[test]
    fn sync_not_configured() {
        let _fs = fs::serial();
        let _audit = audit::serial();
        seeded();
        reset_sync_for_test();
        let mark = audit::mark();
        // The test branding bakes no CERT_SYNC_HOST.
        assert_eq!(sync_now(), Err(SyncError::NotConfigured));
        let row = audit::assert_logged(mark, "CONFIG_CHANGE", "cert_bundle", "FAILURE");
        assert_eq!(row.data_hash, crc32(b"sync-failed:not-configured"));
        let mut called = false;
        assert_eq!(
            sync_via(None, true, &mut |_, _| {
                called = true;
                reply(204, Vec::new())
            }),
            Err(SyncError::NotConfigured)
        );
        assert!(!called, "no connection attempt");
    }

    #[test]
    fn sync_requires_ready_identity() {
        let _fs = fs::serial();
        let _audit = audit::serial();
        seeded();
        reset_sync_for_test();
        let mut calls = 0;
        let mut fetch = |_: &SyncTarget, _: &str| {
            calls += 1;
            reply(204, Vec::new())
        };
        assert_eq!(
            sync_via(Some(&TARGET), false, &mut fetch),
            Err(SyncError::IdentityNotReady)
        );
        // Scheduled attempts: the failure is audited once, not per attempt.
        let mark = audit::mark();
        for _ in 0..3 {
            assert_eq!(
                run_sync_for_test(Trigger::Scheduled, Some(&TARGET), false, &mut fetch),
                Err(SyncError::IdentityNotReady)
            );
        }
        let rows: Vec<_> = audit::records_since(mark)
            .into_iter()
            .filter(|row| row.resource == "cert_bundle")
            .collect();
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert_eq!(rows[0].data_hash, crc32(b"sync-failed:identity-not-ready"));
        assert_eq!(rows[0].result, "FAILURE");
        // Recovery is a state change (audited); a repeat 204 is not.
        let mark = audit::mark();
        for _ in 0..2 {
            assert_eq!(
                run_sync_for_test(Trigger::Scheduled, Some(&TARGET), true, &mut fetch),
                Ok(SyncResult::UpToDate)
            );
        }
        let rows: Vec<_> = audit::records_since(mark)
            .into_iter()
            .filter(|row| row.resource == "cert_bundle")
            .collect();
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert_eq!(rows[0].data_hash, crc32(b"sync-up-to-date"));
        assert_eq!(calls, 2, "no connection while the identity was not ready");
    }

    #[test]
    fn sync_cancel_audited_and_not_doubled() {
        use crate::kernel_cert_sync_policy::BACKOFF_START_SECS;
        let _fs = fs::serial();
        let _audit = audit::serial();
        seeded();
        reset_sync_for_test();
        let before = stored();
        let mark = audit::mark();
        let mut cancel = |_: &SyncTarget, _: &str| Err(FetchError::Cancelled);
        for _ in 0..2 {
            assert_eq!(
                run_sync_for_test(Trigger::Scheduled, Some(&TARGET), true, &mut cancel),
                Err(SyncError::Fetch(FetchError::Cancelled))
            );
            let due = next_sync_due_for_test().unwrap();
            let now = crate::kernel::wallclock::monotonic_secs();
            assert!(
                due <= now + BACKOFF_START_SECS,
                "a cancel costs one normal retry interval, never more"
            );
        }
        let rows: Vec<_> = audit::records_since(mark)
            .into_iter()
            .filter(|row| row.resource == "cert_bundle")
            .collect();
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert_eq!(rows[0].data_hash, crc32(b"sync-failed:cancelled"));
        assert_eq!(stored(), before);
    }

    #[test]
    fn sync_reply_says_refused_for_service_refusals() {
        // Plan D Task 4 e2e: a 403 printed "sync failed (...)" while the
        // audit row said sync-refused.
        use crate::kernel_cert_bundle_svc::{sync_reply_line, LoadError};
        use crate::kernel_cert_sync_policy::Outcome;
        assert_eq!(
            sync_reply_line(&Err(SyncError::Status(Outcome::Refused))),
            "cert: sync refused (server-refused-403), stored bundle kept"
        );
        assert_eq!(
            sync_reply_line(&Err(SyncError::Status(Outcome::BadRequest))),
            "cert: sync refused (bad-request-400), stored bundle kept"
        );
        assert_eq!(
            sync_reply_line(&Err(SyncError::Refused(LoadError::Busy))),
            "cert: sync refused (busy), stored bundle kept"
        );
        assert_eq!(
            sync_reply_line(&Err(SyncError::Status(Outcome::Unavailable))),
            "cert: sync failed (unavailable-5xx), stored bundle kept"
        );
        assert_eq!(
            sync_reply_line(&Err(SyncError::Fetch(FetchError::Closed))),
            "cert: sync failed (closed-no-response), stored bundle kept"
        );
        assert_eq!(
            sync_reply_line(&Ok(SyncResult::UpToDate)),
            "cert: sync up to date"
        );
    }

    #[test]
    fn cancel_during_handshake_is_labelled_cancelled() {
        // Task 3 review m3: the handshake loop ignores the abort flag, so a
        // Ctrl-C there surfaces as a TLS/deadline error.  It must still be
        // `cancelled` (on_cancel: no back-off doubling), never `tls`.
        use crate::kernel_cert_bundle_svc::cancelled_fetch_error;
        for transport in [
            FetchError::Tls,
            FetchError::Tcp,
            FetchError::Closed,
            FetchError::Aborted,
            FetchError::Internal,
        ] {
            assert_eq!(
                cancelled_fetch_error(transport, true),
                FetchError::Cancelled
            );
            assert_eq!(cancelled_fetch_error(transport, false), transport);
        }
    }

    #[test]
    fn sync_busy_acceptance_is_not_recorded() {
        let _fs = fs::serial();
        let _audit = audit::serial();
        seeded();
        reset_sync_for_test();
        let body = bundle(Spec { seq: 2, ..GOOD });
        let mark = audit::mark();
        let result = {
            // A `cert load` holds the acceptance path right now.
            let _held = hold_acceptance_for_test().unwrap();
            run_sync_for_test(Trigger::Scheduled, Some(&TARGET), true, &mut |_, _| {
                reply(200, body.clone())
            })
        };
        assert_eq!(result, Err(SyncError::Refused(LoadError::Busy)));
        assert_eq!(
            next_sync_due_for_test(),
            None,
            "no back-off step: retry next tick"
        );
        assert!(
            audit::records_since(mark)
                .iter()
                .all(|row| row.resource != "cert_bundle"),
            "a busy acceptance is not a refusal"
        );
    }

    #[test]
    fn load_and_sync_share_state_order() {
        let _fs = fs::serial();
        // Offline path.
        seeded();
        fs::put("/var/certtest/seq2.nxcb", &bundle(Spec { seq: 2, ..GOOD }));
        let _ = fs::take_upserts();
        load_file("/var/certtest/seq2.nxcb").unwrap();
        let load_order = fs::take_upserts();
        // Online path, same starting point.
        seeded();
        let body = bundle(Spec { seq: 2, ..GOOD });
        sync_via(Some(&TARGET), true, &mut |_, _| reply(200, body.clone())).unwrap();
        let sync_order = fs::take_upserts();
        assert_eq!(
            load_order,
            vec![STATE_PATH.to_string(), BUNDLE_PATH.to_string()],
            "state first (power-cut rollback rule)"
        );
        assert_eq!(sync_order, load_order, "one acceptance path, one order");
    }

    fn rows_with(mark: usize, label: &str) -> usize {
        audit::records_since(mark)
            .iter()
            .filter(|row| row.resource == "cert_bundle" && row.data_hash == crc32(label.as_bytes()))
            .count()
    }

    /// N-1 (2026-11-26, I-1 remainder).  A full data area: the 12-byte
    /// inline state write lands, the ~15 KiB bundle write fails on EVERY
    /// retry.  RAM used to keep seq 1, so USB certificate-mode exports kept
    /// wrapping keys to a recipient seq 2 dropped for as long as the volume
    /// stayed full.  Now seq 2 is the active bundle at once, `cert status`
    /// says it is not persisted, one audit row per streak, a reboot fails
    /// closed, and the next check-in (or `cert load`) after it restores seq
    /// 2 again; once space is free the file is written.
    #[test]
    fn full_volume_enforces_new_bundle_in_ram() {
        use crate::uart_capture;
        let _fs = fs::serial();
        seeded();
        let seq2 = bundle(Spec {
            seq: 2,
            recipient: "recovery-2",
            ..GOOD
        });
        let served = seq2.clone();
        let mark = audit::mark();
        fs::set_full_above(Some(64));
        let result = sync_via(Some(&TARGET), true, &mut |_, _| reply(200, served.clone()));
        assert!(
            matches!(result, Ok(SyncResult::Installed(ref s)) if s.seq == 2 && !s.persisted),
            "{result:?}"
        );
        assert_eq!(fs::get(STATE_PATH).unwrap()[..8], 2u64.to_le_bytes());
        assert_ne!(fs::get(BUNDLE_PATH).as_deref(), Some(seq2.as_slice()));
        let names: Vec<String> = recipients().into_iter().map(|r| r.name).collect();
        assert_eq!(
            names,
            vec!["recovery-2".to_string()],
            "seq 1's recipient is gone"
        );
        crate::kernel_cert_bundle_svc::handle_cli(
            b"status",
            &mut crate::drivers::uart::Uart::new(),
            true,
        );
        assert!(uart_capture::contains(
            "cert: active bundle seq 2 is NOT persisted"
        ));
        // Still full: RAM is at the stored seq, so the check-in is the
        // ordinary `after=2`; the file retry fails again, no second row.
        let result = sync_via(Some(&TARGET), true, &mut |_, path| {
            assert_eq!(path, "/v1/boards/self/bundle?after=2");
            reply(204, Vec::new())
        });
        assert_eq!(result, Ok(SyncResult::UpToDate));
        assert_eq!(rows_with(mark, "installed-not-persisted:2"), 1);

        // Reboot while still full: boot refuses the seq-1 file against
        // state 2 (fails closed) ...
        crate::kernel_cert_bundle_svc::boot_restore(&mut crate::drivers::uart::Uart::new());
        assert!(recipients().is_empty(), "reboot fails closed");
        // ... and an older bundle is still a rollback.
        let result = sync_via(Some(&TARGET), true, &mut |_, _| reply(200, bundle(GOOD)));
        assert_eq!(
            result,
            Err(SyncError::Refused(LoadError::Refused(Refusal::Rollback)))
        );
        // The check-in restores seq 2 in RAM (`after=1`, torn recovery).
        let result = sync_via(Some(&TARGET), true, &mut |_, path| {
            assert_eq!(path, "/v1/boards/self/bundle?after=1");
            reply(200, served.clone())
        });
        assert!(matches!(result, Ok(SyncResult::Installed(ref s)) if s.seq == 2 && !s.persisted));
        assert_eq!(recipients()[0].name, "recovery-2");

        // Space again: the next check-in writes the file first.
        fs::set_full_above(None);
        let result = sync_via(Some(&TARGET), true, &mut |_, path| {
            assert_eq!(path, "/v1/boards/self/bundle?after=2");
            reply(204, Vec::new())
        });
        assert_eq!(result, Ok(SyncResult::UpToDate));
        assert_eq!(fs::get(BUNDLE_PATH).as_deref(), Some(seq2.as_slice()));
        assert_eq!(rows_with(mark, "persisted:2"), 1);
        crate::kernel_cert_bundle_svc::boot_restore(&mut crate::drivers::uart::Uart::new());
        assert_eq!(recipients()[0].name, "recovery-2", "seq 2 restored at boot");
    }

    /// N-1, offline variant: after a fail-closed reboot on a full volume,
    /// `cert load` of seq 2 makes it active (not persisted) as well.
    #[test]
    fn full_volume_reboot_recovers_by_cert_load() {
        let _fs = fs::serial();
        seeded();
        let seq2 = bundle(Spec {
            seq: 2,
            recipient: "recovery-2",
            ..GOOD
        });
        fs::put("/var/certtest/seq2.nxcb", &seq2);
        fs::set_full_above(Some(64));
        let loaded = load_file("/var/certtest/seq2.nxcb").unwrap();
        assert!(loaded.seq == 2 && !loaded.persisted);
        crate::kernel_cert_bundle_svc::boot_restore(&mut crate::drivers::uart::Uart::new());
        assert!(recipients().is_empty(), "reboot fails closed");
        let loaded = load_file("/var/certtest/seq2.nxcb").unwrap();
        assert!(loaded.seq == 2 && !loaded.persisted);
        assert_eq!(recipients()[0].name, "recovery-2");
        fs::set_full_above(None);
    }

    /// Review B7-1 (2026-11-26): a BUSY ACTIVE lock is not a torn pair —
    /// the check-in asks `after=<stored seq>`, not `after=<seq - 1>` (which
    /// re-accepted the current bundle and wrote a duplicate audit row).
    #[test]
    fn busy_active_lock_is_not_torn() {
        use crate::kernel_cert_bundle_svc::hold_active_for_test;
        let _fs = fs::serial();
        seeded();
        let held = hold_active_for_test();
        assert!(held.is_some());
        let result = sync_via(Some(&TARGET), true, &mut |_, path| {
            assert_eq!(path, "/v1/boards/self/bundle?after=1");
            reply(204, Vec::new())
        });
        drop(held);
        assert_eq!(result, Ok(SyncResult::UpToDate));
    }

    /// I-1, power-cut variant: the bundle write never happened and the
    /// board rebooted — boot refuses the seq-1 file against state 2 (no
    /// active bundle).  Online: `after=1` re-fetches seq 2.  Offline:
    /// `cert load` of the seq-2 file is accepted (it was a rollback before).
    #[test]
    fn torn_write_power_cut_recovers_online_and_offline() {
        use crate::kernel_cert_bundle_svc::boot_restore;
        let _fs = fs::serial();
        let seq2 = bundle(Spec { seq: 2, ..GOOD });
        for offline in [false, true] {
            seeded();
            fs::fail_upsert_after(1, fs::FsError::Corrupted);
            let served = seq2.clone();
            let _ = sync_via(Some(&TARGET), true, &mut |_, _| reply(200, served.clone()));
            boot_restore(&mut crate::drivers::uart::Uart::new());
            assert!(recipients().is_empty(), "boot refused the torn pair");
            // An older bundle is never accepted in the torn state.
            let result = sync_via(Some(&TARGET), true, &mut |_, path| {
                assert_eq!(path, "/v1/boards/self/bundle?after=1");
                reply(200, bundle(GOOD))
            });
            assert_eq!(
                result,
                Err(SyncError::Refused(LoadError::Refused(Refusal::Rollback)))
            );
            if offline {
                fs::put("/var/certtest/seq2.nxcb", &seq2);
                assert_eq!(load_file("/var/certtest/seq2.nxcb").unwrap().seq, 2);
            } else {
                let result = sync_via(Some(&TARGET), true, &mut |_, path| {
                    assert_eq!(path, "/v1/boards/self/bundle?after=1");
                    reply(200, served.clone())
                });
                assert!(matches!(result, Ok(SyncResult::Installed(ref s)) if s.seq == 2));
            }
            assert_eq!(fs::get(BUNDLE_PATH).as_deref(), Some(seq2.as_slice()));
            // And the pair survives the next boot.
            boot_restore(&mut crate::drivers::uart::Uart::new());
            assert_eq!(recipients().len(), 1, "seq 2 restored at boot");
        }
    }

    /// Final review m-1 / N-1 (2026-11-26): `install` cannot take the
    /// ACTIVE lock after both files were written.  The verified bundle is
    /// parked and becomes active at the next access — no torn state, no
    /// wait for a check-in.
    #[test]
    fn install_lock_failure_after_both_writes_recovers() {
        use crate::kernel_cert_bundle_svc::hold_active_for_test;
        let _fs = fs::serial();
        seeded();
        let seq2 = bundle(Spec {
            seq: 2,
            recipient: "recovery-2",
            ..GOOD
        });
        let served = seq2.clone();
        let held = hold_active_for_test();
        let result = sync_via(Some(&TARGET), true, &mut |_, _| reply(200, served.clone()));
        drop(held);
        assert!(
            matches!(result, Ok(SyncResult::Installed(ref s)) if s.seq == 2 && s.persisted),
            "{result:?}"
        );
        assert_eq!(fs::get(BUNDLE_PATH).as_deref(), Some(seq2.as_slice()));
        assert_eq!(
            recipients()[0].name,
            "recovery-2",
            "promoted at next access"
        );
        let result = sync_via(Some(&TARGET), true, &mut |_, path| {
            assert_eq!(path, "/v1/boards/self/bundle?after=2");
            reply(204, Vec::new())
        });
        assert_eq!(result, Ok(SyncResult::UpToDate));
    }

    /// efs2-followup-review F-8 (2026-11-26): a bundle parked in PENDING
    /// that a later, newer install could not clear is never promoted over
    /// the newer ACTIVE one (it used to roll ACTIVE back to it).
    #[test]
    fn stale_parked_bundle_never_replaces_a_newer_active_one() {
        use crate::kernel_cert_bundle_svc::{hold_active_for_test, hold_pending_for_test};
        let _fs = fs::serial();
        seeded();
        let seq2 = bundle(Spec {
            seq: 2,
            recipient: "recovery-2",
            ..GOOD
        });
        let seq3 = bundle(Spec {
            seq: 3,
            recipient: "recovery-3",
            ..GOOD
        });
        // seq 2 parks (ACTIVE busy).
        let held = hold_active_for_test();
        let s2 = seq2.clone();
        let _ = sync_via(Some(&TARGET), true, &mut |_, _| reply(200, s2.clone()));
        drop(held);
        // seq 3 installs while PENDING is busy, so seq 2 stays parked.
        let held = hold_pending_for_test();
        let s3 = seq3.clone();
        let result = sync_via(Some(&TARGET), true, &mut |_, _| reply(200, s3.clone()));
        drop(held);
        assert!(
            matches!(result, Ok(SyncResult::Installed(ref s)) if s.seq == 3),
            "{result:?}"
        );
        assert_eq!(recipients()[0].name, "recovery-3", "no rollback to seq 2");
        assert_eq!(
            recipients()[0].name,
            "recovery-3",
            "and not on a later access"
        );
    }
}

mod cert_provisioning_build_tests {
    use crate::build_support_pure::{
        cert_id_is_32_ascii_hex, cert_key_len_matches, cert_sync_host_valid, cert_sync_pin,
        cert_sync_port,
    };

    #[test]
    fn cert_sync_build_env_validation() {
        for host in [
            "10.0.2.2",
            "certsvc.hospital.example",
            "a",
            "board_api.local",
        ] {
            assert!(cert_sync_host_valid(host), "{host}");
        }
        for host in [
            "",
            ".a",
            "a.",
            "-a",
            "a-",
            "a..b",
            "a b",
            "a:443",
            "a/b",
            "h\r\n",
            "ü.example",
        ] {
            assert!(!cert_sync_host_valid(host), "{host:?}");
        }
        assert!(!cert_sync_host_valid(&"a".repeat(254)));
        assert_eq!(cert_sync_port(""), Some(443));
        assert_eq!(cert_sync_port("58453"), Some(58453));
        assert_eq!(cert_sync_port("65535"), Some(65535));
        for bad in ["0", "65536", "-1", "+1", " 1", "0x10", "443a", "123456"] {
            assert_eq!(cert_sync_port(bad), None, "{bad:?}");
        }
        let hex = "00112233445566778899aabbccddeeff00112233445566778899AABBCCDDEEFF";
        let pin = cert_sync_pin(hex).unwrap();
        assert_eq!(pin[0], 0x00);
        assert_eq!(pin[15], 0xff);
        assert_eq!(pin[31], 0xff);
        for bad in [
            &hex[..63],
            "zz".repeat(32).as_str(),
            &"0".repeat(64),
            &"f".repeat(64),
        ] {
            assert_eq!(cert_sync_pin(bad), None, "{bad:?}");
        }
        assert_eq!(cert_sync_pin(&format!("{hex}0")), None);
    }

    #[test]
    fn cert_provisioning_validation_rejects_malformed_ids_and_key_sizes() {
        assert!(cert_id_is_32_ascii_hex("00112233445566778899aAbBcCdDeEfF"));
        for invalid in [
            "not-32-hex",
            "00112233445566778899aabbccddeef",
            "00112233445566778899aabbccddeeff00",
            "00112233445566778899aabbccddee fg",
            " 00112233445566778899aabbccddeeff ",
            "１１１１１１１１１１１１１１１１１１１１１１１１１１１１１１１１",
        ] {
            assert!(!cert_id_is_32_ascii_hex(invalid), "accepted {invalid:?}");
        }
        assert!(!cert_key_len_matches(&[0; 5], 32));
        assert!(!cert_key_len_matches(&[0; 31], 32));
        assert!(cert_key_len_matches(&[0; 32], 32));
        assert!(!cert_key_len_matches(&[0; 33], 32));
        assert!(!cert_key_len_matches(&[0; 1951], 1952));
        assert!(cert_key_len_matches(&[0; 1952], 1952));
        assert!(!cert_key_len_matches(&[0; 1953], 1952));
    }
}

#[cfg(feature = "cert-bundle")]
mod usb_cert_tests {
    use crate::kernel_cert_bundle_svc::Recipient;
    use crate::usb_export_cert::{
        recipient_refusal, state_refusal, usable_recipients, CertModeError, SkipReason,
    };
    use crate::usb_export_rules::{
        decode_settings, encode_settings, scope_allowed, ExportMode, Scope, Settings, Transport,
        SETTINGS_MAGIC_V2,
    };
    use hmac::{Hmac, Mac};
    use nxcert_bundle::Kind;
    use sha2::Sha256;

    const NOW: u64 = 1_700_000_000;
    const KEY: [u8; 32] = [0x5a; 32];

    fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        if content.len() < 128 {
            out.push(content.len() as u8);
        } else {
            let bytes = content.len().to_be_bytes();
            let first = bytes.iter().position(|&byte| byte != 0).unwrap();
            out.push(0x80 | (bytes.len() - first) as u8);
            out.extend_from_slice(&bytes[first..]);
        }
        out.extend_from_slice(content);
        out
    }

    fn certificate(serial: u8, not_before: &str, not_after: &str, usage: Option<u8>) -> Vec<u8> {
        let version = tlv(0xa0, &tlv(0x02, &[2]));
        let signature = tlv(0x30, &[]);
        let name = tlv(0x30, &[]);
        let validity = tlv(
            0x30,
            &[
                tlv(0x17, not_before.as_bytes()),
                tlv(0x17, not_after.as_bytes()),
            ]
            .concat(),
        );
        let mut modulus = vec![0x11; 256];
        modulus[0] = 0x80;
        let mut modulus_integer = vec![0];
        modulus_integer.extend_from_slice(&modulus);
        let public_key = tlv(
            0x30,
            &[tlv(0x02, &modulus_integer), tlv(0x02, &[1, 0, 1])].concat(),
        );
        let algorithm = tlv(
            0x30,
            &[
                tlv(
                    0x06,
                    &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01],
                ),
                tlv(0x05, &[]),
            ]
            .concat(),
        );
        let mut public_key_bits = vec![0];
        public_key_bits.extend_from_slice(&public_key);
        let spki = tlv(0x30, &[algorithm, tlv(0x03, &public_key_bits)].concat());
        let extensions = usage.map(|usage| {
            let unused = usage.trailing_zeros() as u8;
            let bit_string = tlv(0x03, &[unused, usage]);
            let extension = tlv(
                0x30,
                &[tlv(0x06, &[0x55, 0x1d, 0x0f]), tlv(0x04, &bit_string)].concat(),
            );
            tlv(0xa3, &tlv(0x30, &extension))
        });
        let tbs = tlv(
            0x30,
            &[
                version,
                tlv(0x02, &[serial]),
                signature.clone(),
                name.clone(),
                validity,
                name,
                spki,
                extensions.unwrap_or_default(),
            ]
            .concat(),
        );
        tlv(0x30, &[tbs, signature, tlv(0x03, &[0])].concat())
    }

    fn valid(name: &str, kind: Kind, serial: u8) -> Recipient {
        Recipient {
            name: name.into(),
            kind,
            cert_der: certificate(serial, "700101000000Z", "491231235959Z", Some(0x20)),
        }
    }

    #[test]
    fn usable_recipients_skips_expired_revoked_bad_usage() {
        let expired = Recipient {
            name: "expired".into(),
            kind: Kind::Workstation,
            cert_der: certificate(3, "700101000000Z", "220101000000Z", Some(0x20)),
        };
        let future = Recipient {
            name: "future".into(),
            kind: Kind::Workstation,
            cert_der: certificate(4, "490101000000Z", "491231235959Z", Some(0x20)),
        };
        let bad_usage = Recipient {
            name: "bad-usage".into(),
            kind: Kind::Workstation,
            cert_der: certificate(6, "700101000000Z", "491231235959Z", Some(0x80)),
        };
        let unsupported = Recipient {
            name: "unsupported".into(),
            kind: Kind::Workstation,
            cert_der: vec![0x30, 0x80],
        };
        let all = vec![
            valid("workstation", Kind::Workstation, 1),
            valid("recovery", Kind::Recovery, 2),
            expired,
            future,
            valid("revoked", Kind::Workstation, 5),
            bad_usage,
            unsupported,
        ];
        let expected_fingerprint = crate::x509_cert_info::parse(&all[0].cert_der)
            .expect("test certificate")
            .fingerprint;
        let (usable, skipped) = usable_recipients(&all, &[vec![5]], NOW);
        assert_eq!(usable.len(), 2);
        assert_eq!(usable[0].name, "workstation");
        assert_eq!(usable[0].fingerprint, expected_fingerprint);
        assert_eq!(usable[0].info.fingerprint, expected_fingerprint);
        assert_eq!(usable[1].kind, Kind::Recovery);
        assert_eq!(skipped.len(), 5);
        for (name, reason) in [
            ("expired", SkipReason::Expired),
            ("future", SkipReason::NotYetValid),
            ("revoked", SkipReason::Revoked),
            ("bad-usage", SkipReason::KeyUsage),
            ("unsupported", SkipReason::Unsupported),
        ] {
            assert!(
                skipped
                    .iter()
                    .any(|note| note.name == name && note.reason == reason),
                "missing {name} / {reason:?}: {skipped:?}"
            );
        }
    }

    #[test]
    fn usable_recipients_requires_one_recovery_and_one_workstation() {
        for (all, expected) in [
            (
                vec![valid("recovery", Kind::Recovery, 1)],
                CertModeError::NoWorkstation,
            ),
            (
                vec![valid("workstation", Kind::Workstation, 1)],
                CertModeError::NoRecovery,
            ),
            (Vec::new(), CertModeError::NoWorkstation),
        ] {
            let (usable, skipped) = usable_recipients(&all, &[], NOW);
            assert!(skipped.is_empty());
            assert_eq!(recipient_refusal(&usable), Some(expected));
        }

        let valid_set = [
            valid("workstation", Kind::Workstation, 1),
            valid("recovery", Kind::Recovery, 2),
        ];
        let (usable, _) = usable_recipients(&valid_set, &[], NOW);
        assert_eq!(recipient_refusal(&usable), None);
        let two_recovery = [
            valid("workstation", Kind::Workstation, 1),
            valid("recovery-a", Kind::Recovery, 2),
            valid("recovery-b", Kind::Recovery, 3),
        ];
        let (usable, _) = usable_recipients(&two_recovery, &[], NOW);
        assert_eq!(recipient_refusal(&usable), Some(CertModeError::NoRecovery));
    }

    #[test]
    fn bundle_expired_refusal_text() {
        assert_eq!(
            state_refusal(None, false, false),
            Some(CertModeError::NeedsClock)
        );
        assert_eq!(
            state_refusal(Some(NOW), false, false),
            Some(CertModeError::NoBundle)
        );
        assert_eq!(
            state_refusal(Some(NOW), true, false),
            Some(CertModeError::BundleExpired)
        );
        assert_eq!(state_refusal(Some(NOW), true, true), None);
        assert_eq!(
            CertModeError::BundleExpired.message(),
            "trust bundle expired — run `cert sync` at the console, or `cert load` a new bundle offline"
        );
    }

    #[test]
    fn settings_codec_roundtrip_with_cert_mode() {
        assert_eq!(ExportMode::Encrypted.label(), "encrypted");
        assert_eq!(ExportMode::Plain.label(), "plain");
        assert_eq!(ExportMode::Cert.label(), "cert");
        let cert = Settings {
            enabled: true,
            mode: ExportMode::Cert,
            scope: Scope::Released,
            transport: Transport::Msc,
        };
        let encoded = encode_settings(&cert, &KEY);
        assert_eq!(&encoded[..8], SETTINGS_MAGIC_V2);
        assert_eq!(encoded[9], 2);
        assert_eq!(decode_settings(&encoded, &KEY), Some(cert));
        assert!(scope_allowed(Scope::Released, ExportMode::Cert));
        assert!(!scope_allowed(Scope::Home, ExportMode::Cert));

        for (wire_mode, mode) in [(0, ExportMode::Encrypted), (1, ExportMode::Plain)] {
            let mut legacy = SETTINGS_MAGIC_V2.to_vec();
            legacy.extend_from_slice(&[1, wire_mode, 0, 0]);
            let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&KEY).unwrap();
            mac.update(&legacy);
            legacy.extend_from_slice(&mac.finalize().into_bytes());
            assert_eq!(
                decode_settings(&legacy, &KEY),
                Some(Settings {
                    enabled: true,
                    mode,
                    scope: Scope::Released,
                    transport: Transport::Msc,
                }),
                "legacy NXUSBX02 mode {wire_mode} no longer loads"
            );
        }
    }

    #[test]
    fn neutral_names_are_sequential_and_stable() {
        use crate::usb_export_cert::neutral_name;

        for (index, expected) in [
            (0, "NX-0001.p7m"),
            (1, "NX-0002.p7m"),
            (8, "NX-0009.p7m"),
            (9, "NX-0010.p7m"),
            (255, "NX-0256.p7m"),
        ] {
            assert_eq!(neutral_name(index), expected);
            assert_eq!(neutral_name(index), neutral_name(index));
        }
    }

    #[test]
    fn index_csv_escapes_commas_quotes_newlines() {
        use crate::usb_export_cert::{index_csv, IndexEntry};

        let entries = [IndexEntry {
            file: "NX-0001.p7m".into(),
            recording: "comma,name\n\"quoted\"\r\nnext".into(),
            size: 4109,
            sha256: "0123456789abcdef".into(),
            released_by: "clinician, \"one\"".into(),
            released_at: 1_700_000_000,
        }];
        assert_eq!(
            index_csv(&entries),
            concat!(
                "file,recording,size,sha256,released_by,released_at\r\n",
                "NX-0001.p7m,\"comma,name\n\"\"quoted\"\"\r\nnext\",4109,",
                "0123456789abcdef,\"clinician, \"\"one\"\"\",1700000000\r\n"
            )
        );
        assert_eq!(
            index_csv(&[]),
            "file,recording,size,sha256,released_by,released_at\r\n"
        );
    }

    #[test]
    fn cert_mode_auto_session_needs_no_user() {
        use crate::usb_export_cert::{automatic_cert_session, CERT_AUTO_STATUS};

        assert!(automatic_cert_session(ExportMode::Cert, Transport::Msc));
        assert_eq!(
            CERT_AUTO_STATUS,
            "Sharing encrypted files (certificate mode)"
        );
    }

    #[test]
    fn other_modes_still_require_sign_in() {
        use crate::usb_export_cert::automatic_cert_session;

        for mode in [ExportMode::Encrypted, ExportMode::Plain, ExportMode::Cert] {
            for transport in [Transport::Msc, Transport::Mtp] {
                let expected = mode == ExportMode::Cert && transport == Transport::Msc;
                assert_eq!(
                    automatic_cert_session(mode, transport),
                    expected,
                    "{mode:?} / {transport:?}"
                );
            }
        }
        assert!(!automatic_cert_session(ExportMode::Cert, Transport::Mtp));
    }

    // Full-service read/stat/wrap/GHASH and exFAT failure exits (no session or
    // medium, note + Denied, and refresh returning Err) need FS fault injection:
    // Task 5's QEMU scenario owns those assertions; this is the real volume
    // readiness predicate, not a service replica.
    #[test]
    fn failed_recording_prevents_any_volume() {
        use crate::usb_export_cert::cert_volume_complete;

        assert!(cert_volume_complete(&[], true));
        assert!(cert_volume_complete(&[true, true], true));
        assert!(!cert_volume_complete(&[true, false], true));
        assert!(!cert_volume_complete(&[true, true], false));
    }

    #[test]
    fn index_entry_zeroize_clears_transient_plaintext() {
        use crate::usb_export_cert::IndexEntry;
        use zeroize::Zeroize;

        let mut entry = IndexEntry {
            file: "NX-0001.p7m".into(),
            recording: "patient-name".into(),
            size: 4109,
            sha256: "0123456789abcdef".into(),
            released_by: "clinician".into(),
            released_at: 1_700_000_000,
        };
        entry.zeroize();
        assert!(entry.file.is_empty());
        assert!(entry.recording.is_empty());
        assert_eq!(entry.size, 0);
        assert!(entry.sha256.is_empty());
        assert!(entry.released_by.is_empty());
        assert_eq!(entry.released_at, 0);
    }
}

#[cfg(feature = "cert-bundle")]
mod identity_renewal_tests {
    //! Plan D Task 3 (2026-11-26): a renewed identity certificate from a
    //! VERIFIED bundle is adopted for the board's own key and serial only,
    //! persisted, restored at boot, and a corrupt/foreign overlay falls back
    //! to the build-embedded certificate.  Real cert_bundle_svc + real
    //! device_identity + real identity_material/x509_cert_info.
    use crate::kernel_audit as audit;
    use crate::kernel_cert_bundle_svc::{accept_bytes, boot_restore, Origin};
    use crate::kernel_crypto::crc32;
    use crate::kernel_device_identity::{
        self as identity, prefer_renewed, renewal_decision, AdoptOutcome, CertSource,
        RenewalDecision, RENEWED_CERT_PATH,
    };
    use crate::kernel_identity_material::IdentityKey;
    use crate::support_fs_mem as fs;
    use nxcert_bundle::{
        assemble, encode_body, encode_signer, BodyFields, Kind, RecipientIn, SignerFields,
    };

    const SERIAL: &str = "NXTEST-BOARD-0001";
    /// tests/fixtures/identity_renewal/gen_fixtures.py KEY_A_SEED.
    const KEY_A_SEED: [u8; 32] = {
        let mut s = [0u8; 32];
        let mut i = 0;
        while i < 32 {
            s[i] = 0x41 + i as u8;
            i += 1;
        }
        s
    };
    const PROVISIONED: &[u8] = include_bytes!("fixtures/identity_renewal/a_provisioned.der");
    const RENEWED: &[u8] = include_bytes!("fixtures/identity_renewal/a_renewed.der");
    const RENEWED_2040: &[u8] = include_bytes!("fixtures/identity_renewal/a_renewed_2040.der");
    const OLDER: &[u8] = include_bytes!("fixtures/identity_renewal/a_older.der");
    const OTHER_KEY: &[u8] = include_bytes!("fixtures/identity_renewal/b_renewed.der");
    const CERT: &[u8] = &[0x30, 0x03, 0x02, 0x01, 0x01];
    const T2030: u64 = 1_893_456_000;
    const T2035: u64 = 2_051_222_400;

    fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    fn bundle(seq: u64, identities: &[(&str, &[u8])]) -> Vec<u8> {
        let now = now();
        let signer = SignerFields {
            key_id: 7,
            not_before: now - 1_000,
            not_after: now + 100_000,
            revokes_below: 0,
            ed25519_pk: [0x11; 32],
            mldsa65_pk: [0x22; 1952],
        };
        let signer = encode_signer(&signer, &[0; 64], &[0; 3309]);
        let recipients = [RecipientIn {
            kind: Kind::Recovery,
            name: "recovery",
            der: CERT,
        }];
        let body = encode_body(&BodyFields {
            version: nxcert_bundle::Version::V1,
            tenant: [0x11; 16],
            group: [0x22; 16],
            seq,
            issued_at: now - 500,
            not_after: now + 100_000,
            ca: &[],
            recipients: &recipients,
            revoked: &[],
            identities,
            clients: &[],
            revoked_fp: &[],
        })
        .unwrap();
        assemble(
            nxcert_bundle::Version::V1,
            &signer,
            &body,
            &[0; 64],
            &[0; 3309],
        )
    }

    /// Fresh disk + RAM overlay ("reboot") with the provisioned identity.
    fn fresh() {
        fs::reset();
        identity::reset_renewal_for_test();
        assert_eq!(
            identity::init_for_test(IdentityKey::Ed25519 { seed: KEY_A_SEED }, PROVISIONED),
            identity::TlsIdentityStatus::Ready
        );
    }

    fn served() -> Vec<u8> {
        identity::with_served_cert(<[u8]>::to_vec).unwrap()
    }

    fn identity_rows(mark: usize) -> Vec<(&'static str, u32)> {
        audit::records_since(mark)
            .into_iter()
            .filter(|row| row.resource == "tls_identity")
            .map(|row| (row.result, row.data_hash))
            .collect()
    }

    fn row(result: &'static str, label: &str) -> (&'static str, u32) {
        (result, crc32(label.as_bytes()))
    }

    #[test]
    fn adopts_renewal_for_same_key() {
        let _fs = fs::serial();
        fresh();
        assert_eq!(served(), PROVISIONED);
        assert_eq!(
            identity::served_identity(),
            Some((CertSource::Provisioned, Some(T2030)))
        );
        accept_bytes(bundle(1, &[(SERIAL, RENEWED)]), Origin::Sync).unwrap();
        assert_eq!(served(), RENEWED, "new handshakes present the renewal");
        assert_eq!(fs::get(RENEWED_CERT_PATH).as_deref(), Some(RENEWED));
        assert_eq!(
            identity::served_identity(),
            Some((CertSource::Renewed, Some(T2035)))
        );
        // The offline path adopts the same way.
        accept_bytes(bundle(2, &[(SERIAL, RENEWED_2040)]), Origin::File).unwrap();
        assert_eq!(served(), RENEWED_2040);
    }

    #[test]
    fn refuses_other_key() {
        let _fs = fs::serial();
        fresh();
        let mark = audit::mark();
        accept_bytes(bundle(1, &[(SERIAL, OTHER_KEY)]), Origin::Sync).unwrap();
        assert_eq!(served(), PROVISIONED);
        assert!(
            fs::get(RENEWED_CERT_PATH).is_none(),
            "foreign cert persisted"
        );
        assert_eq!(
            identity_rows(mark),
            vec![row("DENIED", "identity-renewal-refused:other-key")]
        );
        assert_eq!(
            identity::adopt_renewed(b"not a certificate"),
            AdoptOutcome::Refused("malformed")
        );
        assert_eq!(served(), PROVISIONED);
    }

    #[test]
    fn refuses_other_serial() {
        let _fs = fs::serial();
        fresh();
        let mark = audit::mark();
        accept_bytes(bundle(1, &[("OTHER-BOARD-0002", RENEWED)]), Origin::Sync).unwrap();
        assert_eq!(served(), PROVISIONED);
        assert!(fs::get(RENEWED_CERT_PATH).is_none());
        assert!(identity_rows(mark).is_empty(), "not ours: nothing to audit");
    }

    #[test]
    fn refuses_older_certificate() {
        let _fs = fs::serial();
        fresh();
        let mark = audit::mark();
        accept_bytes(bundle(1, &[(SERIAL, OLDER)]), Origin::Sync).unwrap();
        assert_eq!(served(), PROVISIONED);
        accept_bytes(bundle(2, &[(SERIAL, PROVISIONED)]), Origin::Sync).unwrap();
        assert_eq!(served(), PROVISIONED, "equal notAfter is not newer");
        assert!(fs::get(RENEWED_CERT_PATH).is_none());
        assert!(identity_rows(mark).is_empty(), "older/equal is silent");
        // After adoption the signed bundle is the authority (review m2b,
        // same rule as boot): a DIFFERING entry replaces the overlay even
        // when it is older (e.g. a CA-rotation re-issue), audited as such.
        accept_bytes(bundle(3, &[(SERIAL, RENEWED_2040)]), Origin::Sync).unwrap();
        let mark = audit::mark();
        accept_bytes(bundle(4, &[(SERIAL, RENEWED)]), Origin::Sync).unwrap();
        assert_eq!(served(), RENEWED);
        assert_eq!(fs::get(RENEWED_CERT_PATH).as_deref(), Some(RENEWED));
        assert_eq!(
            identity_rows(mark),
            vec![row("SUCCESS", "identity-overlay-replaced-by-bundle")]
        );
        // The same entry again is silent.
        let mark = audit::mark();
        accept_bytes(bundle(5, &[(SERIAL, RENEWED)]), Origin::Sync).unwrap();
        assert!(identity_rows(mark).is_empty());
    }

    #[test]
    fn up_to_date_check_in_re_offers_the_active_entry() {
        // Review m2 follow-through: a 204 check-in offers the ACTIVE bundle's
        // entry again (a not-yet-valid renewal becomes adoptable with time
        // without a new bundle).  Simulated here by losing the overlay.
        use crate::kernel_cert_bundle_svc::{sync_via, HttpReply, SyncResult, SyncTarget};
        let _fs = fs::serial();
        fresh();
        accept_bytes(bundle(1, &[(SERIAL, RENEWED)]), Origin::Sync).unwrap();
        identity::reset_renewal_for_test();
        fs::delete_path(RENEWED_CERT_PATH).unwrap();
        assert_eq!(served(), PROVISIONED);
        let target = SyncTarget {
            host: "10.0.2.2",
            port: 58453,
            pin: [0xA5; 32],
        };
        let mut fetch = |_: &SyncTarget, _: &str| {
            Ok(HttpReply {
                status: 204,
                body: Vec::new(),
            })
        };
        assert!(matches!(
            sync_via(Some(&target), true, &mut fetch),
            Ok(SyncResult::UpToDate)
        ));
        assert_eq!(served(), RENEWED);
    }

    const FUTURE: &[u8] = include_bytes!("fixtures/identity_renewal/a_future.der");

    #[test]
    fn renewal_not_yet_valid_is_not_adopted() {
        // Review m2: notBefore 2034 with the (set) host clock earlier: peers
        // would refuse it, so it is not served; audited once.
        let _fs = fs::serial();
        fresh();
        let mark = audit::mark();
        accept_bytes(bundle(1, &[(SERIAL, FUTURE)]), Origin::Sync).unwrap();
        accept_bytes(bundle(2, &[(SERIAL, FUTURE)]), Origin::File).unwrap();
        assert_eq!(served(), PROVISIONED);
        assert!(fs::get(RENEWED_CERT_PATH).is_none());
        assert_eq!(
            identity_rows(mark),
            vec![row("DENIED", "identity-renewal-refused:not-yet-valid")]
        );
        // A planted not-yet-valid overlay is not served from the file either.
        fresh();
        fs::put(RENEWED_CERT_PATH, FUTURE);
        boot_restore(&mut crate::drivers::uart::Uart::new());
        assert_eq!(served(), PROVISIONED);
    }

    #[test]
    fn renewal_rules_expiry_and_precedence() {
        // Strictly later than served, and not already expired by the clock.
        assert_eq!(
            renewal_decision(0, 10, Some(5), Some(7)),
            RenewalDecision::Adopt
        );
        assert_eq!(
            renewal_decision(0, 5, Some(5), Some(1)),
            RenewalDecision::NotNewer
        );
        assert_eq!(
            renewal_decision(0, 4, Some(5), None),
            RenewalDecision::NotNewer
        );
        assert_eq!(
            renewal_decision(0, 10, Some(5), Some(10)),
            RenewalDecision::Expired
        );
        assert_eq!(
            renewal_decision(0, 10, Some(5), Some(11)),
            RenewalDecision::Expired
        );
        // Clock unset (fix round 2, review N-4): never judged, never
        // adopted — re-offered once the clock is set.
        assert_eq!(
            renewal_decision(0, 10, Some(5), None),
            RenewalDecision::ClockUnset,
            "clock unset"
        );
        assert_eq!(
            renewal_decision(0, 10, None, None),
            RenewalDecision::ClockUnset,
            "clock unset, replacing an overlay"
        );
        assert_eq!(
            renewal_decision(0, 10, None, Some(1)),
            RenewalDecision::Adopt
        );
        // notBefore (review m2): in the future by a set clock -> not yet;
        // clock unset -> not judged (N-4); exactly now -> valid.
        assert_eq!(
            renewal_decision(8, 10, Some(5), Some(7)),
            RenewalDecision::NotYetValid
        );
        assert_eq!(
            renewal_decision(7, 10, Some(5), Some(7)),
            RenewalDecision::Adopt
        );
        assert_eq!(
            renewal_decision(8, 10, Some(5), None),
            RenewalDecision::ClockUnset
        );
        // MIoT / provisioned base vs renewal: strictly later wins, ties keep base.
        assert!(prefer_renewed(10, Some(9)));
        assert!(!prefer_renewed(10, Some(10)));
        assert!(!prefer_renewed(10, Some(11)));
        assert!(prefer_renewed(10, None));
    }

    #[test]
    fn corrupt_overlay_falls_back() {
        let _fs = fs::serial();
        for (bytes, label) in [
            (&b"\x30\x82garbage"[..], "identity-overlay-ignored:corrupt"),
            (OTHER_KEY, "identity-overlay-ignored:other-key"),
        ] {
            fresh();
            fs::put(RENEWED_CERT_PATH, bytes);
            let mark = audit::mark();
            boot_restore(&mut crate::drivers::uart::Uart::new());
            assert_eq!(served(), PROVISIONED, "{label}");
            assert_eq!(identity_rows(mark), vec![row("DENIED", label)]);
        }
    }

    #[test]
    fn overlay_restored_at_boot() {
        let _fs = fs::serial();
        fresh();
        accept_bytes(bundle(1, &[(SERIAL, RENEWED)]), Origin::Sync).unwrap();
        // Reboot: RAM overlay gone; drop the bundle too, so only the
        // persisted overlay can bring the renewal back.
        identity::reset_renewal_for_test();
        fs::delete_path("/etc/agentic/cert_bundle.bin").unwrap();
        fs::delete_path("/etc/agentic/cert_bundle.state").unwrap();
        assert_eq!(served(), PROVISIONED);
        boot_restore(&mut crate::drivers::uart::Uart::new());
        assert_eq!(served(), RENEWED, "restored before listeners start");
        // `format fs`: no overlay, no bundle -> build-embedded certificate.
        fresh();
        boot_restore(&mut crate::drivers::uart::Uart::new());
        assert_eq!(served(), PROVISIONED);
    }

    #[test]
    fn adoption_audited_once() {
        let _fs = fs::serial();
        fresh();
        let mark = audit::mark();
        accept_bytes(bundle(1, &[(SERIAL, RENEWED)]), Origin::Sync).unwrap();
        accept_bytes(bundle(2, &[(SERIAL, RENEWED)]), Origin::Sync).unwrap();
        identity::reset_renewal_for_test();
        boot_restore(&mut crate::drivers::uart::Uart::new());
        accept_bytes(bundle(3, &[(SERIAL, RENEWED)]), Origin::File).unwrap();
        assert_eq!(
            identity_rows(mark),
            vec![row("SUCCESS", "identity-renewed")]
        );
        // A refused candidate: once per distinct certificate.
        let mark = audit::mark();
        accept_bytes(bundle(4, &[(SERIAL, OTHER_KEY)]), Origin::Sync).unwrap();
        accept_bytes(bundle(5, &[(SERIAL, OTHER_KEY)]), Origin::Sync).unwrap();
        assert_eq!(
            identity_rows(mark),
            vec![row("DENIED", "identity-renewal-refused:other-key")]
        );
        assert_eq!(served(), RENEWED);
    }

    const EXPIRED: &[u8] = include_bytes!("fixtures/identity_renewal/a_expired.der");

    #[test]
    fn expired_overlay_ignored_at_boot() {
        let _fs = fs::serial();
        fresh();
        // Key-matching, but already past notAfter by the (set) host clock.
        fs::put(RENEWED_CERT_PATH, EXPIRED);
        let mark = audit::mark();
        boot_restore(&mut crate::drivers::uart::Uart::new());
        assert_eq!(served(), PROVISIONED);
        assert_eq!(
            identity_rows(mark),
            vec![row("DENIED", "identity-overlay-ignored:expired")]
        );
    }

    #[test]
    fn bundle_entry_beats_tampered_overlay() {
        let _fs = fs::serial();
        fresh();
        accept_bytes(bundle(1, &[(SERIAL, RENEWED)]), Origin::Sync).unwrap();
        // Raw write: a LATER key-matching certificate the signed bundle
        // never carried.  At boot the bundle's entry wins (signed vs not).
        fs::put(RENEWED_CERT_PATH, RENEWED_2040);
        identity::reset_renewal_for_test();
        let mark = audit::mark();
        boot_restore(&mut crate::drivers::uart::Uart::new());
        assert_eq!(served(), RENEWED, "the bundle's entry is served");
        assert_eq!(fs::get(RENEWED_CERT_PATH).as_deref(), Some(RENEWED));
        assert_eq!(
            identity_rows(mark),
            vec![row("SUCCESS", "identity-overlay-replaced-by-bundle")]
        );
        // Untampered: the next boot is silent.
        identity::reset_renewal_for_test();
        let mark = audit::mark();
        boot_restore(&mut crate::drivers::uart::Uart::new());
        assert_eq!(served(), RENEWED);
        assert!(identity_rows(mark).is_empty());
    }

    #[test]
    fn raw_overlay_write_is_bounded_to_same_key_valid_certs() {
        // What a raw writer of the overlay file can still achieve when the
        // active bundle has NO entry for this board: serve a non-expired
        // certificate for the SAME key (e.g. an earlier issued one).  A
        // foreign key, an expired or a malformed certificate is refused.
        let _fs = fs::serial();
        fresh();
        fs::put(RENEWED_CERT_PATH, RENEWED);
        boot_restore(&mut crate::drivers::uart::Uart::new());
        assert_eq!(served(), RENEWED, "same key, valid: served");
        for planted in [OTHER_KEY, EXPIRED, &b"junk"[..]] {
            fresh();
            fs::put(RENEWED_CERT_PATH, planted);
            boot_restore(&mut crate::drivers::uart::Uart::new());
            assert_eq!(served(), PROVISIONED);
        }
    }

    /// I-1 for the identity overlay: a full volume when the renewal is
    /// written still switches for this boot; the next boot re-adopts it from
    /// the stored (verified) bundle and persists it.  A power cut before the
    /// overlay write is the same reboot.
    #[test]
    fn overlay_write_failure_recovers_at_next_boot() {
        let _fs = fs::serial();
        fresh();
        // state + bundle written, the overlay write finds the volume full.
        fs::fail_upsert_after(2, fs::FsError::NoBlockSpace);
        let mark = audit::mark();
        accept_bytes(bundle(1, &[(SERIAL, RENEWED)]), Origin::Sync).unwrap();
        assert_eq!(served(), RENEWED, "switched for this boot");
        assert!(fs::get(RENEWED_CERT_PATH).is_none());
        assert_eq!(
            identity_rows(mark),
            vec![row("FAILURE", "identity-renewed-not-persisted")]
        );
        identity::reset_renewal_for_test(); // reboot
        assert_eq!(served(), PROVISIONED);
        boot_restore(&mut crate::drivers::uart::Uart::new());
        assert_eq!(served(), RENEWED, "re-adopted from the stored bundle");
        assert_eq!(fs::get(RENEWED_CERT_PATH).as_deref(), Some(RENEWED));
    }

    /// Final review m-8: an image without NEXUSAI_CERT_BOARD_SERIAL never
    /// adopts AND never restores an overlay left on the card.
    #[test]
    fn no_board_serial_never_restores_an_overlay() {
        use crate::kernel_device_identity::RestoreOutcome;
        let _fs = fs::serial();
        fresh();
        fs::put(RENEWED_CERT_PATH, RENEWED);
        let mark = audit::mark();
        assert_eq!(
            identity::restore_renewed(None),
            RestoreOutcome::Ignored("no-board-serial")
        );
        assert_eq!(served(), PROVISIONED);
        assert_eq!(
            identity_rows(mark),
            vec![row("DENIED", "identity-overlay-ignored:no-board-serial")]
        );
        // Nothing on the card: silent either way.
        fresh();
        assert_eq!(identity::restore_renewed(None), RestoreOutcome::Absent);
        // With the serial the same file is restored (control).
        fs::put(RENEWED_CERT_PATH, RENEWED);
        assert!(matches!(
            identity::restore_renewed(Some(SERIAL)),
            RestoreOutcome::Restored { .. }
        ));
        assert_eq!(served(), RENEWED);
    }

    #[test]
    fn board_serial_build_env_validation() {
        use crate::build_support_pure::cert_board_serial_valid;
        for ok in ["NXTEST-BOARD-0001", "a", "board 7", &"x".repeat(32), "~!"] {
            assert!(cert_board_serial_valid(ok), "{ok:?}");
        }
        for bad in ["", &"x".repeat(33)[..], "tab\t", "nl\n", "ü", "\x7f"] {
            assert!(!cert_board_serial_valid(bad), "{bad:?}");
        }
    }
}

mod http_status_line_tests {
    use crate::kernel_http_status_line::parse_status;

    /// efs2-followup-review F-9 (2026-11-26): legitimate responses the A9-1
    /// rule refused — `identity`, an empty list element, a body-less status
    /// with a non-chunked coding — are accepted; real smuggling shapes are
    /// still refused.
    #[test]
    fn framing_headers_accepts_identity_empty_elements_and_bodyless() {
        use crate::kernel_http_status_line::{
            framing_headers, framing_headers_for, FramingHeaders,
        };
        let plain = |cl| {
            Ok(FramingHeaders {
                content_length: cl,
                chunked: false,
            })
        };
        assert_eq!(
            framing_headers(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: identity\r\nContent-Length: 3\r\n\r\n"
            ),
            plain(Some(3))
        );
        assert_eq!(
            framing_headers(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: Identity\r\nConnection: close\r\n\r\n"
            ),
            plain(None)
        );
        assert!(
            framing_headers(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked,\r\n\r\n")
                .unwrap()
                .chunked
        );
        assert!(
            framing_headers(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: , gzip ,, chunked , \r\n\r\n")
                .unwrap()
                .chunked
        );
        assert!(
            framing_headers(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked, identity\r\n\r\n")
                .unwrap()
                .chunked
        );
        // Still refused: a final non-chunked coding, an element-less header.
        assert_eq!(
            framing_headers(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, identity\r\nContent-Length: 3\r\n\r\n"),
            Err(())
        );
        assert_eq!(
            framing_headers(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: ,\r\n\r\n"),
            Err(())
        );
        // Body-less: never refused over framing.
        let odd = b"HTTP/1.1 204 No Content\r\nTransfer-Encoding: gzip\r\n\r\n";
        assert_eq!(framing_headers_for(b"GET", 204, odd), plain(None));
        assert_eq!(framing_headers_for(b"GET", 304, odd), plain(None));
        assert_eq!(framing_headers_for(b"HEAD", 200, odd), plain(None));
        assert_eq!(framing_headers_for(b"GET", 200, odd), Err(()));
    }

    /// Plan D fix3 review m-1 (2026-11-26): framing headers by NAME at line
    /// start; chunked beats Content-Length; differing duplicate lengths are
    /// malformed; an interim 1xx is skipped, not taken as the response.
    #[test]
    fn framing_headers_by_name_chunked_wins_interim_skipped() {
        use crate::kernel_http_status_line::{
            framing_headers, header_value, interim_response_len, FramingHeaders,
        };
        let fh = |block: &[u8]| framing_headers(block);
        // Both headers (a non-conforming proxy): chunked wins, the length
        // is dropped, so the receive loop runs the chunked cursor.
        assert_eq!(
            fh(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n"),
            Ok(FramingHeaders {
                content_length: None,
                chunked: true
            })
        );
        // A look-alike header name is not Content-Length, and "chunked" on a
        // LATER line is not the transfer coding.
        assert_eq!(
            fh(b"HTTP/1.1 200 OK\r\nX-Original-Content-Length: 99\r\nContent-Length: 7\r\n\r\n"),
            Ok(FramingHeaders {
                content_length: Some(7),
                chunked: false
            })
        );
        // Review A9-1 (2026-11-26): a Transfer-Encoding without a final
        // `chunked` is malformed — never framed by the Content-Length.
        assert_eq!(
            fh(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\nX-Note: chunked\r\nContent-Length: 3\r\n\r\n"),
            Err(())
        );
        assert_eq!(
            fh(b"HTTP/1.1 200 OK\r\nX-Transfer-Encoding: chunked\r\n\r\n"),
            Ok(FramingHeaders {
                content_length: None,
                chunked: false
            })
        );
        // Final coding decides; case-insensitive names and values.
        assert!(
            fh(b"HTTP/1.1 200 OK\r\ntransfer-encoding: gzip, Chunked \r\n\r\n")
                .unwrap()
                .chunked
        );
        assert_eq!(
            fh(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked, gzip\r\n\r\n"),
            Err(())
        );
        assert_eq!(
            fh(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\n"),
            Err(())
        );
        assert_eq!(
            fh(b"HTTP/1.1 200 OK\r\nTransfer-Encoding:\r\nContent-Length: 2\r\n\r\n"),
            Err(())
        );
        // Several lines are one list: the last line's last coding decides.
        assert_eq!(
            fh(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: gzip\r\n\r\n"),
            Err(())
        );
        assert!(
            fh(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\nTransfer-Encoding: chunked\r\n\r\n")
                .unwrap()
                .chunked
        );
        // Duplicates: equal is fine, differing or junk is malformed.
        assert_eq!(
            fh(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\ncontent-length: 4\r\n\r\n"),
            Ok(FramingHeaders {
                content_length: Some(4),
                chunked: false
            })
        );
        assert_eq!(
            fh(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Length: 5\r\n\r\n"),
            Err(())
        );
        assert_eq!(
            fh(b"HTTP/1.1 200 OK\r\nContent-Length: 4x\r\n\r\n"),
            Err(())
        );
        assert_eq!(
            fh(b"HTTP/1.1 200 OK\r\nContent-Length: 99999999999999999999999\r\n\r\n"),
            Err(())
        );
        // The status line is never a header; the block ends at the blank line.
        assert_eq!(
            header_value(b"Content-Length: 1\r\nA: b\r\n\r\n", b"Content-Length"),
            None
        );
        assert_eq!(
            header_value(
                b"HTTP/1.1 200 OK\r\n\r\nContent-Length: 1\r\n",
                b"Content-Length"
            ),
            None
        );
        assert_eq!(
            header_value(b"HTTP/1.1 200 OK\r\nA:\t v \r\n\r\n", b"A"),
            Some(&b"v"[..])
        );
        // Interim responses.
        let early =
            b"HTTP/1.1 103 Early Hints\r\nLink: </a>; rel=preload\r\n\r\nHTTP/1.1 200 OK\r\n";
        assert_eq!(
            interim_response_len(early),
            Some(early.len() - b"HTTP/1.1 200 OK\r\n".len())
        );
        assert_eq!(
            interim_response_len(b"HTTP/1.1 100 Continue\r\n\r\n"),
            Some(25)
        );
        assert_eq!(
            interim_response_len(b"HTTP/1.1 101 Switching\r\n\r\n"),
            None,
            "101 is final"
        );
        assert_eq!(interim_response_len(b"HTTP/1.1 200 OK\r\n\r\n"), None);
        assert_eq!(
            interim_response_len(b"HTTP/1.1 103 Early"),
            None,
            "incomplete"
        );
    }

    /// Review A9-2 (2026-11-26): back-to-back interim responses are drained
    /// as one prefix, and the drained bytes count against the response cap.
    #[test]
    fn interim_bytes_count_against_the_response_cap() {
        use crate::kernel_http_status_line::{interim_prefix_len, over_response_cap};
        let two = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early\r\nLink: x\r\n\r\nHTTP/1.1 200 OK\r\n";
        assert_eq!(
            interim_prefix_len(two),
            two.len() - b"HTTP/1.1 200 OK\r\n".len()
        );
        assert_eq!(interim_prefix_len(b"HTTP/1.1 200 OK\r\n\r\n"), 0);
        assert_eq!(interim_prefix_len(b"HTTP/1.1 100 Cont"), 0, "incomplete");
        // An endless 1xx stream: the kept buffer stays tiny, the skipped
        // total trips the cap.
        let cap = 1000;
        let mut skipped = 0usize;
        let mut tripped = false;
        for _ in 0..100 {
            let incoming = 25; // one "HTTP/1.1 100 Continue\r\n\r\n"
            if over_response_cap(0, skipped, incoming, cap) {
                tripped = true;
                break;
            }
            skipped += incoming;
        }
        assert!(tripped && skipped <= cap);
        assert!(!over_response_cap(500, 0, 500, cap));
        assert!(over_response_cap(500, 1, 500, cap));
        assert!(
            over_response_cap(usize::MAX, usize::MAX, 1, cap),
            "saturates"
        );
    }

    #[test]
    fn status_line_digits_validated() {
        assert_eq!(parse_status(b"HTTP/1.1 200 OK\r\n"), Some(200));
        assert_eq!(parse_status(b"HTTP/1.0 204 No Content\r\n"), Some(204));
        assert_eq!(parse_status(b"HTTP/1.1 599 x\r\n"), Some(599));
        // A hostile (pinned) server: non-digit status bytes used to
        // underflow `b - b'0'` (panic = abort under overflow checks).
        for raw in [
            &b"HTTP/1.1 2\x00\x00 OK\r\n"[..],
            b"HTTP/1.1 !!! OK\r\n",
            b"HTTP/1.1 20  OK\r\n",
            b"HTTP/1.1 /00 OK\r\n",
            b"HTTP/1.1 2a0 OK\r\n",
            b"HTTP/2 200 OK\r\n",
            b"HTTP/1.1 20",
            b"",
        ] {
            assert_eq!(parse_status(raw), None, "{raw:?}");
        }
    }

    #[test]
    fn content_length_overflow_is_malformed_not_a_panic() {
        // Task 3 review m7: `n * 10 + d` overflowed on > 20 digits.
        use crate::kernel_http_status_line::{parse_content_length, ContentLength};
        assert_eq!(
            parse_content_length(b" 1234\r\n"),
            ContentLength::Value(1234)
        );
        assert_eq!(parse_content_length(b"\t0\r\n"), ContentLength::Value(0));
        assert_eq!(parse_content_length(b"  \r\n"), ContentLength::Absent);
        assert_eq!(parse_content_length(b" x12\r\n"), ContentLength::Absent);
        let max = alloc_fmt_usize_max();
        assert_eq!(
            parse_content_length(max.as_bytes()),
            ContentLength::Value(usize::MAX)
        );
        let one_more = format!(" {}0\r\n", usize::MAX);
        assert_eq!(
            parse_content_length(one_more.as_bytes()),
            ContentLength::Overflow
        );
        assert_eq!(
            parse_content_length(b" 99999999999999999999999999999999\r\n"),
            ContentLength::Overflow
        );
    }

    fn alloc_fmt_usize_max() -> String {
        format!(" {}\r\n", usize::MAX)
    }

    // Review I-C (2026-11-26): `https_client` returned a short body as
    // success whenever the connection ended early.
    use crate::kernel_http_status_line::{body_complete, body_framing, BodyFraming, StreamEnd};
    const ENDS: [StreamEnd; 3] = [
        StreamEnd::Open,
        StreamEnd::TcpClosed,
        StreamEnd::CloseNotify,
    ];

    #[test]
    fn truncated_content_length_body_is_incomplete_whatever_the_end() {
        let f = body_framing(b"GET", 200, Some(9), false, false);
        assert_eq!(f, BodyFraming::ContentLength(9));
        for end in ENDS {
            assert!(!body_complete(f, 4, end), "{end:?}");
            assert!(!body_complete(f, 8, end), "{end:?}");
            // A complete body stays accepted when the server closes TCP
            // without close_notify (many servers do).
            assert!(body_complete(f, 9, end), "{end:?}");
        }
    }

    #[test]
    fn truncated_chunked_body_is_incomplete_whatever_the_end() {
        let cut = body_framing(b"POST", 200, None, true, false);
        let whole = body_framing(b"POST", 200, None, true, true);
        for end in ENDS {
            assert!(!body_complete(cut, 1_000, end), "{end:?}");
            assert!(body_complete(whole, 1_000, end), "{end:?}");
        }
        // Transfer-Encoding overrides Content-Length (RFC 9112 §6.3).
        assert_eq!(
            body_framing(b"GET", 200, Some(3), true, false),
            BodyFraming::Chunked { complete: false }
        );
    }

    #[test]
    fn close_delimited_body_needs_an_authenticated_close_notify() {
        let f = body_framing(b"GET", 200, None, false, false);
        assert_eq!(f, BodyFraming::UntilClose);
        assert!(!body_complete(f, 500, StreamEnd::TcpClosed));
        assert!(!body_complete(f, 500, StreamEnd::Open));
        assert!(body_complete(f, 500, StreamEnd::CloseNotify));
    }

    #[test]
    fn bodiless_statuses_and_head_are_complete_with_no_bytes() {
        for (method, status) in [
            (&b"GET"[..], 204u16),
            (b"GET", 304),
            (b"GET", 100),
            (b"head", 200),
        ] {
            let f = body_framing(method, status, None, false, false);
            assert_eq!(f, BodyFraming::None, "{status}");
            for end in ENDS {
                assert!(body_complete(f, 0, end));
            }
        }
        // A 204 that (wrongly) announces a length still has no body.
        assert_eq!(
            body_framing(b"GET", 204, Some(5), false, false),
            BodyFraming::None
        );
    }
}

mod busy_cancel_latch_tests {
    //! Plan D Task 4 e2e: the busy-console drain ate the Ctrl-C meant for a
    //! running `cert sync`; the drain now latches it for the cancel check.
    use crate::kernel_busy_cancel_latch::BusyCancelLatch;

    #[test]
    fn drained_cancel_keys_are_latched_once() {
        let latch = BusyCancelLatch::new();
        for byte in [b'a', b'\r', 0x1B, 0x15] {
            latch.note_drained_byte(byte);
        }
        assert!(!latch.take(), "only Ctrl-C / Ctrl-X latch");
        latch.note_drained_byte(0x03);
        assert!(latch.take(), "Ctrl-C drained while busy still cancels");
        assert!(!latch.take(), "one press, one cancel");
        latch.note_drained_byte(0x18);
        assert!(latch.take(), "Ctrl-X too");
    }

    #[test]
    fn a_new_busy_scope_forgets_stale_presses() {
        let latch = BusyCancelLatch::new();
        latch.note_drained_byte(0x03);
        latch.clear();
        assert!(!latch.take());
    }
}

/// degraded-review I-2 / I-4 (2026-11-27): the REAL persistence-OFF policy
/// leaf — refuse vs warn per operation, fail-closed posture, the indicator
/// texts (and that gui.py shows exactly those), and the REAL `fs_acl` write
/// gate consulting it.
mod persistence_policy_tests {
    use crate::kernel_persistence_policy::{
        clinical_path, decide, force_most_restrictive_autonomy, indicator, refused, session_notice,
        Decision, PersistOp, PersistState,
    };
    use crate::support_fs_mem as fs;

    #[test]
    fn degraded_refuses_what_promises_kept_data_and_warns_for_scratch() {
        let d = PersistState::Degraded;
        for op in [
            PersistOp::Recording,
            PersistOp::Export,
            PersistOp::AgentMutation,
            PersistOp::FirstUserBootstrap,
            PersistOp::Write("/rec/case-1.bin"),
            PersistOp::Write("/var/forms/visitors.json"),
            PersistOp::Write("/videos/clip.mp4"),
            PersistOp::Write("/var"),
        ] {
            assert!(refused(op, d), "{op:?}");
        }
        for path in [
            "/sandbox/app/x",
            "/agent-chat.py",
            "/opt/nxapps/a.wasm",
            "/variant",
        ] {
            assert!(
                matches!(decide(PersistOp::Write(path), d), Decision::Warn(_)),
                "{path}"
            );
        }
        assert!(force_most_restrictive_autonomy(d));
        // Persistent and volatile-by-design: nothing changes.
        for s in [PersistState::Persistent, PersistState::Volatile] {
            for op in [
                PersistOp::Recording,
                PersistOp::Export,
                PersistOp::FirstUserBootstrap,
                PersistOp::Write("/rec/x"),
            ] {
                assert_eq!(decide(op, s), Decision::Allow);
            }
            assert!(indicator(s).is_none() && session_notice(s).is_none());
            assert!(!force_most_restrictive_autonomy(s));
        }
        // After the operator's format: persistent again, bootstrap closed
        // until the reboot.
        let r = PersistState::RebootRequired;
        assert!(refused(PersistOp::FirstUserBootstrap, r));
        assert!(!refused(PersistOp::Write("/rec/x"), r));
        assert!(clinical_path("/rec") && !clinical_path("/record"));
    }

    /// Security review of the fail-closed change (2026-11-27): no writer can
    /// raise autonomy while degraded — the clamp, exhaustively, and every
    /// store to `AUTONOMY_MODE` in the real agent_control.rs goes through
    /// `store_autonomy` (the one helper that applies it).  Same "one gate,
    /// all entry points" check for the other fail-closed gates: the
    /// bootstrap decision (user_store.rs, the only `bootstrap_allowed`
    /// caller), USB export/sharing (`ready()` in every export / session
    /// start) and agent tools (the one renderer `map_tool_name_to_command`).
    #[test]
    fn no_writer_raises_autonomy_while_degraded_and_gates_have_one_entry() {
        use crate::kernel_persistence_policy::clamp_autonomy_level;
        for level in 0u8..=3 {
            assert_eq!(
                clamp_autonomy_level(level, PersistState::Degraded),
                level.min(1)
            );
            for s in [
                PersistState::Persistent,
                PersistState::Volatile,
                PersistState::RebootRequired,
            ] {
                assert_eq!(clamp_autonomy_level(level, s), level);
            }
        }
        let agent = include_str!("../src/kernel/agent_control.rs");
        assert_eq!(
            agent.matches("AUTONOMY_MODE.store(").count(),
            1,
            "only store_autonomy may store the mode"
        );
        let helper = agent.split("fn store_autonomy(").nth(1).unwrap();
        let body = &helper[..helper.find("\n}").unwrap()];
        assert!(body.contains("clamp_autonomy_level") && body.contains("AUTONOMY_MODE.store("));
        let users = include_str!("../src/kernel/user_store.rs");
        assert_eq!(users.matches("codec::bootstrap_allowed(").count(), 1);
        let gate = users.find("PersistOp::FirstUserBootstrap").unwrap();
        assert!(
            gate < users.find("codec::bootstrap_allowed(").unwrap(),
            "gate before bootstrap"
        );
        let usb = include_str!("../src/kernel/usb_export.rs");
        let ready = usb.split("fn ready(").nth(1).unwrap();
        assert!(ready[..ready.find("\n}").unwrap()].contains("PersistOp::Export"));
        for entry in ["pub fn export(", "fn start_session_inner("] {
            let f = usb.split(entry).nth(1).unwrap();
            assert!(f[..f.find("\n}").unwrap()].contains("ready(s)?"), "{entry}");
        }
        let cli = include_str!("../src/kernel/cli.rs");
        // Two renderers since 2026-12-17: the gated one above, and the agent
        // loop's read-only look (`loop_rendered_step`), which only compares a
        // plan step with its records and reads its tier - it runs nothing,
        // the executor's own gate (map_tool_name_to_command) still judges
        // every step.
        assert_eq!(
            cli.matches("kernel::agent_tools::render_command(").count(),
            2
        );
        let look = cli.split("fn loop_rendered_step(").nth(1).unwrap();
        assert!(look[..look.find("\n}").unwrap()].contains("agent_tools::render_command("));
        // Its callers are pinned too (2026-12-18, final review item 14): the
        // loop round (compare with records / read the tier) and the held-plan
        // resume (the commands the operator confirmed).  The step-mode drop
        // before the step cap went away on 2026-12-21.  Third (2026-12-22):
        // `console_try_device_question` reads the tier of a typed question's
        // tool, then hands tool NAMES to the gated executor.  Fourth
        // (2026-12-24): `step_as_run`, for the hold that prints what will run
        // and for `private_plan`, which only judges it.  Fifth (2026-12-29):
        // `console_try_document_request` reads the tier, then the gated
        // renderer or the executor runs the tool.  Sixth (same day): the
        // answer's look-up of a clause's own step.  None runs what it
        // renders; a NEW caller must be reviewed for that and counted here.
        assert_eq!(
            cli.matches("loop_rendered_step(").count()
                - cli.matches("fn loop_rendered_step(").count(),
            6,
            "loop_rendered_step has a new caller"
        );
        let f = cli.split("fn map_tool_name_to_command(").nth(1).unwrap();
        assert!(f[..f.find("\n}").unwrap()].contains("PersistOp::AgentMutation"));
    }

    /// Degraded final review I-2 / I-4 / item 5 (2026-11-27): the new
    /// decisions — a DICOM C-STORE (InboundStore) is refused while degraded
    /// (the SCP answers 0xA700 so the modality keeps its copy), OTA delivery
    /// also until the reboot after the operator's format, a clinical setting
    /// applies for the session and says NOT SAVED, the monitor names its
    /// default limits, and the short indicator fits the narrow chrome.
    #[test]
    fn inbound_store_ota_settings_and_alarm_label_decisions() {
        use crate::kernel_persistence_policy::{
            alarm_limits_label, indicator_short, refusal_text, setting_save, SettingSave,
        };
        let d = PersistState::Degraded;
        let r = PersistState::RebootRequired;
        assert_eq!(
            decide(PersistOp::InboundStore, d),
            Decision::Refuse(refusal_text())
        );
        assert_eq!(
            decide(PersistOp::Write("/rec/x"), d),
            Decision::Refuse(refusal_text())
        );
        assert!(refused(PersistOp::OtaDelivery, d));
        assert!(
            refused(PersistOp::OtaDelivery, r),
            "OTA waits for the reboot"
        );
        assert!(
            !refused(PersistOp::InboundStore, r),
            "the new volume keeps it"
        );
        for s in [PersistState::Persistent, PersistState::Volatile] {
            assert_eq!(decide(PersistOp::InboundStore, s), Decision::Allow);
            assert_eq!(decide(PersistOp::OtaDelivery, s), Decision::Allow);
            assert_eq!(setting_save(s), SettingSave::Saved);
            assert_eq!(alarm_limits_label(s, true), None);
            assert_eq!(indicator_short(s), None);
        }
        assert_eq!(setting_save(r), SettingSave::Saved);
        match setting_save(d) {
            SettingSave::SessionOnly(t) => {
                assert!(t.starts_with("NOT SAVED") && t.contains("until power-off"));
            }
            SettingSave::Saved => panic!("a degraded save must not claim success"),
        }
        assert_eq!(alarm_limits_label(d, false), Some("ALARM LIMITS: DEFAULTS"));
        assert_eq!(alarm_limits_label(d, true), Some("ALARM LIMITS: NOT SAVED"));
        assert_eq!(alarm_limits_label(r, false), None);
        for s in [d, r] {
            let short = indicator_short(s).unwrap();
            assert!(short.len() <= 12 && short.len() < indicator(s).unwrap().len());
        }
    }

    #[test]
    fn indicator_texts_fit_the_chrome_and_gui_py_uses_them() {
        let gui = include_str!("../micropython_port/gui.py");
        for s in [PersistState::Degraded, PersistState::RebootRequired] {
            let i = indicator(s).unwrap();
            assert!(i.len() <= 24, "{i}");
            assert!(gui.contains(&format!("\"{i}\"")), "gui.py lacks {i}");
            let n = session_notice(s).unwrap();
            assert!(n.len() <= 64, "{n}");
            assert!(gui.contains(&format!("\"{n}\"")), "gui.py lacks {n}");
        }
    }

    /// Security review 2026-12-12: acting for the agent, the gate refuses
    /// the DICOM store (read and write) and a write of the directories
    /// above it; the operator keeps both.
    #[test]
    fn fs_acl_refuses_the_dicom_store_to_the_agent() {
        use crate::kernel::python::sandbox_set_script_origin as origin;
        use crate::kernel_fs_acl::{read_allowed, write_allowed};
        let _serial = fs::serial();
        fs::reset();
        assert!(read_allowed("/rec/dicom/1.dcm") && write_allowed("/rec/dicom/1.dcm"));
        assert!(write_allowed("/rec/dicom"));
        origin(true);
        let refused = [
            !read_allowed("/rec/dicom/1.dcm"),
            !read_allowed("/rec//dicom"),
            !write_allowed("/rec/dicom/1.dcm"),
            !write_allowed("/rec/dicom"),
        ];
        let kept = [
            read_allowed("/rec/a.png"),
            write_allowed("/rec/a.png"),
            read_allowed("/rec"),
            write_allowed("/var/x"),
        ];
        origin(false);
        assert_eq!(refused, [true; 4]);
        assert_eq!(kept, [true; 4]);
    }

    /// 0 for a job of a line that names a patient.  (The path itself is judged
    /// only with `medical-remote`, which no host test is built with:
    /// `med_ask::a_path_named_after_a_patient_is_about_one` has the rule.)
    #[test]
    fn a_private_line_leaves_no_hash_of_a_path() {
        use crate::kernel_audit_path::{path_hash, path_hash_if};
        let crc = crate::kernel_crypto::crc32(b"/rec/a.png");
        assert_eq!(path_hash_if(true, "/rec/a.png"), 0);
        assert_eq!(path_hash_if(false, "/rec/a.png"), crc);
        assert_eq!(path_hash("/rec/a.png"), crc);
    }

    #[test]
    fn fs_acl_write_gate_refuses_clinical_paths_while_degraded() {
        let _serial = fs::serial();
        fs::reset();
        assert!(crate::kernel_fs_acl::write_allowed("/rec/a"));
        fs::set_persist_state(PersistState::Degraded);
        assert!(!crate::kernel_fs_acl::write_allowed("/rec/a"));
        assert!(!crate::kernel_fs_acl::write_allowed("/var/log/x"));
        assert!(crate::kernel_fs_acl::persistence_refusal("/rec/a").is_some());
        assert!(crate::kernel_fs_acl::write_allowed("/sandbox/a"));
        assert!(
            crate::kernel_fs_acl::read_allowed("/rec/a"),
            "reads stay free"
        );
        fs::reset();
        assert!(crate::kernel_fs_acl::write_allowed("/rec/a"));
        // m-11: /lost+found is denied by default (read and write).
        assert!(!crate::kernel_fs_acl::read_allowed("/lost+found/x.12"));
        assert!(!crate::kernel_fs_acl::write_allowed("/lost+found/x.12"));
        // Opened and closed again: closed after a restart too (2026-12-25).
        use crate::kernel_fs_acl::{read_allowed, reload, set, write_allowed};
        use crate::kernel_fs_write_policy::Access;
        for (access, read, write) in [
            (Access::Rw, true, true),
            (Access::Deny, false, false),
            (Access::Ro, true, false),
            (Access::Deny, false, false),
        ] {
            set(access, "/lost+found/").unwrap();
            for _ in 0..2 {
                assert_eq!(read_allowed("/lost+found/x.12"), read, "{access:?}");
                assert_eq!(write_allowed("/lost+found/x.12"), write, "{access:?}");
                reload();
            }
        }
        fs::reset();
        reload();
    }
}

// ── zt_bundle: trust-bundle client policy layer (2026-12-01, Task 4) ────────
#[cfg(feature = "cert-bundle")]
mod zt_bundle_tests {
    use crate::kernel_zt_bundle as zt;
    use crate::kernel_zt_policy::{Decision, DenyReason, Presented};
    use crate::support_fs_mem as fs;
    use nxcert_bundle::{assemble, encode_body, encode_signer, BodyFields, ClientIn, SignerFields};

    const CA: &[u8] = &[0x30, 0x03, 0x02, 0x01, 0x07];
    const RESTRICT_PATH: &str = "/etc/agentic/zt_restrict.conf";

    #[test]
    fn grace_warning_is_hourly() {
        assert!(zt::grace_warn_due(u64::MAX, 0));
        assert!(!zt::grace_warn_due(1_000, 1_000 + 3_599));
        assert!(zt::grace_warn_due(1_000, 1_000 + 3_600));
        // Clock stepped backwards: re-arm.
        assert!(zt::grace_warn_due(1_000, 999));
        assert_eq!(zt::grace_hours(1), 1);
        assert_eq!(zt::grace_hours(3_600), 1);
        assert_eq!(zt::grace_hours(3_601), 2);
    }

    fn v2_bundle(not_after: u64) -> Vec<u8> {
        let signer = encode_signer(
            &SignerFields {
                key_id: 7,
                not_before: 1,
                not_after: u64::MAX / 2,
                revokes_below: 0,
                ed25519_pk: [0x11; 32],
                mldsa65_pk: [0x22; 1952],
            },
            &[0; 64],
            &[0; 3309],
        );
        let clients = [
            ClientIn {
                fp: [0xB0; 32],
                scope_mask: 0b0110,
                client_id: 2,
            },
            ClientIn {
                fp: [0xA0; 32],
                scope_mask: 0b0011,
                client_id: 1,
            },
        ];
        let body = encode_body(&BodyFields {
            version: nxcert_bundle::Version::V2,
            tenant: [0x11; 16],
            group: [0x22; 16],
            seq: 1,
            issued_at: 10,
            not_after,
            ca: &[CA],
            recipients: &[],
            revoked: &[&[0x01, 0x02]],
            identities: &[],
            clients: &clients,
            revoked_fp: &[[0xC0; 32]],
        })
        .unwrap();
        assemble(
            nxcert_bundle::Version::V2,
            &signer,
            &body,
            &[0; 64],
            &[0; 3309],
        )
    }

    #[test]
    fn policy_from_verified_bundle() {
        let file = v2_bundle(5_000);
        let parsed = nxcert_bundle::parse(&file).unwrap();
        let p = zt::policy_from_parsed(&parsed, |der| (der == CA).then_some([0x77; 32]));
        let fps: Vec<_> = p
            .clients()
            .iter()
            .map(|c| (c.fp[0], c.scope_mask, c.client_id))
            .collect();
        assert_eq!(fps, vec![(0xA0, 0b0011, 1), (0xB0, 0b0110, 2)]);
        assert_eq!(p.revoked_fp(), &[[0xC0; 32]]);
        assert_eq!(p.revoked_serials(), &[vec![0x01, 0x02]]);
        assert_eq!(p.ca_issuer_hashes(), &[[0x77; 32]]);
        assert_eq!(p.not_after(), 5_000);
        // A CA whose subject cannot be read contributes no issuer hash.
        let p = zt::policy_from_parsed(&parsed, |_| None);
        assert!(p.ca_issuer_hashes().is_empty());
    }

    #[test]
    fn install_check_restrict_and_reload() {
        let _serial = fs::serial();
        fs::reset();
        zt::clear();
        let none = Presented {
            fp: &[0xA0; 32],
            serial: &[9],
            issuer_hash: &[0; 32],
            validity: None,
        };
        assert!(!zt::active());
        assert_eq!(zt::check(&none), None, "no bundle: legacy path decides");

        let file = v2_bundle(u64::MAX / 2);
        let parsed = nxcert_bundle::parse(&file).unwrap();
        zt::install(zt::policy_from_parsed(&parsed, |der| {
            (der == CA).then_some([0x77; 32])
        }));
        assert!(zt::active());
        assert_eq!(
            zt::check(&none),
            Some(Decision::Allow {
                scope: 0b0011,
                client_id: 1
            })
        );
        assert_eq!(zt::scope_for_fp(&[0xA0; 32]), Some(Some(0b0011)));
        assert_eq!(zt::scope_for_fp(&[0xEE; 32]), Some(None));
        let serial_hit = Presented {
            fp: &[0xB0; 32],
            serial: &[0, 1, 2],
            issuer_hash: &[0x77; 32],
            validity: None,
        };
        assert_eq!(
            zt::check(&serial_hit),
            Some(Decision::Deny(DenyReason::SerialRevoked))
        );

        zt::restrictions_mut(|r| r.revoke([0xA0; 32])).unwrap();
        assert!(fs::get(RESTRICT_PATH).is_some(), "restriction persisted");
        assert_eq!(
            zt::check(&none),
            Some(Decision::Deny(DenyReason::LocallyRevoked))
        );

        // "Reboot": RAM copy gone, boot load restores the narrowing.
        zt::reset_restrictions_for_test();
        assert!(matches!(zt::check(&none), Some(Decision::Allow { .. })));
        zt::load_restrictions().unwrap();
        assert_eq!(
            zt::check(&none),
            Some(Decision::Deny(DenyReason::LocallyRevoked))
        );

        // A corrupt, cut-short or oversized file poisons: every identity
        // denied, edits refused (they would overwrite the recoverable file),
        // reset clears.
        let big = vec![b'#'; zt::max_restrict_bytes() + 1];
        for bad in [&b"garbage line\n"[..], &b"rev "[..], &big[..]] {
            fs::put(RESTRICT_PATH, bad);
            assert!(zt::load_restrictions().is_err());
            let unread = Some(Decision::Deny(DenyReason::RestrictionsUnreadable));
            assert_eq!(zt::check(&none), unread);
            assert_eq!(zt::check(&serial_hit), unread);
            let other = Presented {
                fp: &[0xB0; 32],
                serial: &[5],
                issuer_hash: &[0; 32],
                validity: None,
            };
            assert_eq!(zt::check(&other), unread);
            assert_eq!(zt::scope_for_fp(&[0xB0; 32]), Some(None));
            assert!(zt::restrictions_mut(|r| r.revoke([0xD0; 32])).is_err());
            assert_eq!(
                fs::get(RESTRICT_PATH).as_deref(),
                Some(bad),
                "file left for repair"
            );
        }
        zt::reset_restrictions().unwrap();
        assert!(!zt::restrictions_poisoned());
        assert!(matches!(zt::check(&none), Some(Decision::Allow { .. })));
        zt::load_restrictions().unwrap();
        // An edit whose rendered file would exceed the cap is refused.
        let fill = zt::max_restrict_bytes() / 69 + 1;
        let r = zt::restrictions_mut(|r| {
            for i in 0..fill as u32 {
                let mut fp = [0u8; 32];
                fp[..4].copy_from_slice(&i.to_be_bytes());
                r.revoke(fp);
            }
        });
        assert!(r.is_err(), "oversized edit refused");
        assert!(
            matches!(zt::check(&none), Some(Decision::Allow { .. })),
            "RAM unchanged"
        );
        // Missing file = empty, not poisoned.
        fs::reset();
        zt::load_restrictions().unwrap();
        assert!(!zt::restrictions_poisoned());

        zt::clear();
        assert!(!zt::active());
    }

    /// Final review I2: the ever-active latch (not min_version) + a refused
    /// bundle at boot = deny-all, never the legacy pins; a V2 state that never
    /// enforced a client policy keeps the legacy fallback.
    #[test]
    fn latched_state_with_failed_restore_denies_all() {
        use crate::kernel_cert_bundle_svc::{boot_restore, encode_state};
        let _serial = fs::serial();
        let any = Presented {
            fp: &[0xA0; 32],
            serial: &[1],
            issuer_hash: &[0; 32],
            validity: None,
        };
        for (version, latch, denied) in [
            (nxcert_bundle::Version::V2, true, true),
            (nxcert_bundle::Version::V2, false, false),
            (nxcert_bundle::Version::V1, false, false),
        ] {
            fs::reset();
            zt::clear();
            let state = nxcert_bundle::State {
                seq: 3,
                revokes_below: 0,
                min_version: version,
            };
            fs::put(
                "/etc/agentic/cert_bundle.state",
                &encode_state(state, latch),
            );
            fs::put("/etc/agentic/cert_bundle.bin", b"not a bundle");
            boot_restore(&mut crate::drivers::uart::Uart::new());
            if denied {
                assert!(zt::active());
                assert_eq!(
                    zt::check(&any),
                    Some(Decision::Deny(DenyReason::NoValidBundle))
                );
            } else {
                assert_eq!(zt::check(&any), None, "unlatched: legacy tables decide");
            }
        }
        zt::clear();
    }

    /// A signable v2 bundle (seq 1) granting client 0xA0, for boot / accept tests.
    fn live_v2_bundle(now: u64, not_after: u64) -> Vec<u8> {
        use nxcert_bundle::{Kind, RecipientIn};
        let signer = encode_signer(
            &SignerFields {
                key_id: 7,
                not_before: now - 30 * 86_400,
                not_after: now + 100_000,
                revokes_below: 0,
                ed25519_pk: [0x11; 32],
                mldsa65_pk: [0x22; 1952],
            },
            &[0; 64],
            &[0; 3309],
        );
        let recipients = [RecipientIn {
            kind: Kind::Recovery,
            name: "recovery",
            der: CA,
        }];
        let clients = [ClientIn {
            fp: [0xA0; 32],
            scope_mask: 0b0011,
            client_id: 1,
        }];
        let body = encode_body(&BodyFields {
            version: nxcert_bundle::Version::V2,
            tenant: [0x11; 16],
            group: [0x22; 16],
            seq: 1,
            issued_at: not_after - 86_400,
            not_after,
            ca: &[],
            recipients: &recipients,
            revoked: &[],
            identities: &[],
            clients: &clients,
            revoked_fp: &[],
        })
        .unwrap();
        assemble(
            nxcert_bundle::Version::V2,
            &signer,
            &body,
            &[0; 64],
            &[0; 3309],
        )
    }

    /// Security review (2026-12-01): accepting the first active policy
    /// persists the latch IN the seq-N state write (one state upsert).
    #[test]
    fn accept_persists_latch_in_the_state_write() {
        use crate::kernel_cert_bundle_svc::load_file;
        let _serial = fs::serial();
        fs::reset();
        zt::clear();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        fs::put("/var/zt/b1.nxcb", &live_v2_bundle(now, now + 100_000));
        let _ = fs::take_upserts();
        assert_eq!(load_file("/var/zt/b1.nxcb").unwrap().seq, 1);
        let writes = fs::take_upserts();
        let state_writes = writes
            .iter()
            .filter(|p| p.as_str() == "/etc/agentic/cert_bundle.state")
            .count();
        assert_eq!(
            state_writes, 1,
            "latch not in the same state write: {writes:?}"
        );
        let state = fs::get("/etc/agentic/cert_bundle.state").unwrap();
        assert_eq!(state.len(), 14);
        assert_eq!(state[13], 1, "latch not persisted");
        assert!(zt::ever_active());
        zt::clear();
    }

    /// Security review: stored_latch fails closed on an existing but
    /// unreadable / malformed state file; only an absent file is unlatched.
    #[test]
    fn stored_latch_fails_closed() {
        use crate::kernel_cert_bundle_svc::{encode_state, stored_latch};
        let _serial = fs::serial();
        fs::reset();
        assert!(!stored_latch(), "absent file = unlatched");
        let state = nxcert_bundle::State {
            seq: 2,
            revokes_below: 0,
            min_version: nxcert_bundle::Version::V2,
        };
        fs::put(
            "/etc/agentic/cert_bundle.state",
            &encode_state(state, false),
        );
        assert!(!stored_latch());
        fs::put("/etc/agentic/cert_bundle.state", b"short");
        assert!(stored_latch(), "malformed = latched");
        fs::put(
            "/etc/agentic/cert_bundle.state",
            &encode_state(state, false),
        );
        fs::set_read_error(Some(fs::FsError::Corrupted));
        let latched = stored_latch();
        fs::set_read_error(None);
        assert!(latched, "unreadable = latched");
        fs::reset();
    }

    /// Final review I2: a stored bundle past not_after (but inside the 7-day
    /// grace) at boot keeps its client policy under the grace instead of
    /// falling to deny-all; past the grace the client is refused GraceOver.
    #[test]
    fn expired_bundle_at_boot_keeps_policy_in_grace() {
        use crate::kernel_cert_bundle_svc::{boot_restore, encode_state};
        use nxcert_bundle::{Kind, RecipientIn};
        let _serial = fs::serial();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let bundle = |not_after: u64| live_v2_bundle(now, not_after);
        let a0 = Presented {
            fp: &[0xA0; 32],
            serial: &[1],
            issuer_hash: &[0; 32],
            validity: None,
        };
        let state = nxcert_bundle::State {
            seq: 1,
            revokes_below: 0,
            min_version: nxcert_bundle::Version::V2,
        };
        for (late, expect) in [
            (
                3_600,
                Decision::Allow {
                    scope: 0b0011,
                    client_id: 1,
                },
            ),
            (8 * 86_400, Decision::Deny(DenyReason::GraceOver)),
        ] {
            fs::reset();
            zt::clear();
            fs::put("/etc/agentic/cert_bundle.state", &encode_state(state, true));
            fs::put("/etc/agentic/cert_bundle.bin", &bundle(now - late));
            boot_restore(&mut crate::drivers::uart::Uart::new());
            assert!(zt::active());
            assert_eq!(zt::check(&a0), Some(expect), "late={late}");
        }
        zt::clear();
    }

    /// Final review I1: once latched, an installed policy with zero clients
    /// and zero revoked fps is an empty allowlist, not a legacy hand-back.
    #[test]
    fn latched_empty_policy_refuses_every_client() {
        let _serial = fs::serial();
        fs::reset();
        zt::clear();
        let empty = || {
            crate::kernel_zt_policy::policy_from(
                core::iter::empty(),
                core::iter::empty(),
                core::iter::empty(),
                core::iter::empty(),
                u64::MAX,
            )
        };
        let any = Presented {
            fp: &[0xA0; 32],
            serial: &[1],
            issuer_hash: &[0; 32],
            validity: None,
        };
        zt::install(empty());
        assert!(!zt::active());
        assert_eq!(zt::check(&any), None, "never latched: legacy decides");
        zt::set_ever_active(true);
        zt::install(empty());
        assert!(zt::active());
        assert_eq!(
            zt::check(&any),
            Some(Decision::Deny(DenyReason::NotGranted))
        );
        zt::clear();
    }
}
