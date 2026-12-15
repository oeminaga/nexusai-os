//! Per-session audit manifests for the agent execution path.
//!
//! Tier 2 of the agent-execution audit model (see
//! `docs/superpowers/specs/2026-05-30-agent-execution-audit-design.md`).
//!
//! Every `handle_console_chat` invocation that crosses into the agent's
//! decision / execute path produces one **manifest** here, recording:
//!
//!   * the operator prompt (hash + length, never content)
//!   * the agent's evaluation (conduct, reason, complexity scores)
//!   * the synthesis source (deterministic template / remote LLM / local LLM)
//!     and its inputs / outputs (hashes only)
//!   * the review verdict and per-check passes
//!   * every action executed (kind, target-hash, rc, stderr-class, output-hash)
//!   * the recovery outcome (tier, attempts, resolved)
//!   * a chain anchor (`prev_audit_entry_hash`) into `kernel::audit::AUDIT_LOG`
//!     so an auditor can verify the manifest's tier-1 trail
//!
//! Storage: `/var/log/agent-sessions/<session-id>.manifest` — AES-256-GCM
//! encrypted with a vault-derived subkey (HKDF info
//! `"agent-session-manifest-v1"`).  Same shape as `kernel::prompts`:
//! rotating the vault master key invalidates every manifest atomically
//! (intentional — operator must export before rotation).
//!
//! **Critical constraint**: this module never stores raw operator text,
//! LLM prompts, command output, file contents, or PHI.  All content
//! fields in the manifest are CRC32 hashes (matching the existing
//! `AuditEntry::data_hash` convention).  Full-text capture is the
//! separate Tier-3 transcript path (Phase D in the design spec).
//!
//! The pure-data types + JSON serializer live in
//! `kernel::agent_audit_format` so host tests can mount them; this
//! module re-exports them so external callers keep importing from
//! `kernel::agent_audit`.

#![allow(dead_code)]

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use spin::Mutex;

use crate::kernel::agent_audit_format::{
    self, serialize_manifest_json, CHAIN_HASH_BYTES, MANIFEST_MAX_BYTES, MANIFEST_SCHEMA_VERSION,
};
use crate::kernel::crypto::{self, AesKey};
use crate::kernel::fs;
use crate::kernel::security_config;
use crate::kernel::ssh_crypto;

// Re-export the leaf-module types so callers continue to import them
// from `kernel::agent_audit`.
pub use crate::kernel::agent_audit_format::{
    ActionKind, ActionRecord, ActionResult, AutonomyMode, EvaluationRecord, PromptRecord,
    RecoveryRecord, RecoveryTier, ReviewCheck, ReviewRecord, SessionManifest, SessionOutcome,
    StderrClass, SynthesisRecord, SynthesisSource,
};

/// Filesystem directory where encrypted session manifests live.
/// Auto-created on first write.
const SESSION_DIR: &str = "/var/log/agent-sessions";

/// Manifest filename suffix.  Kept distinct from the future
/// `.transcript-*.bin` suffixes so a directory listing makes the
/// tier visually obvious.
const MANIFEST_SUFFIX: &str = ".manifest";

/// HKDF info string — versioned so a future schema change can be
/// introduced without misreading legacy records.  Bump the suffix
/// on any incompatible change.
const SUBKEY_INFO: &[u8] = b"agent-session-manifest-v1";

// ── Vault subkey + encrypt/decrypt ─────────────────────────────────────────

fn derive_subkey() -> Option<AesKey> {
    if !security_config::vault_initialized() {
        return None;
    }
    let master = security_config::CONFIG_MANAGER.vault().get_master_key()?;
    let prk = ssh_crypto::hkdf_extract(&[], master);
    let okm = ssh_crypto::hkdf_expand(&prk, SUBKEY_INFO, 32).ok()?;
    AesKey::new(&okm).ok()
}

fn session_path(session_id: &str) -> String {
    format!("{SESSION_DIR}/{session_id}{MANIFEST_SUFFIX}")
}

/// Encrypt + write a manifest.  AAD is the `session_id` ASCII bytes so
/// an attacker can't shuffle a ciphertext from session A into session
/// B's slot.  Errors:
///   * `"vault-uninit"` — encryption key unavailable
///   * `"manifest-too-large"` — serialized size > `MANIFEST_MAX_BYTES`
///   * `"encrypt-failed"` — AES-GCM rejected the plaintext
///   * `"fs-write-failed"` — filesystem refused the write
pub fn write_manifest(manifest: &SessionManifest) -> Result<(), &'static str> {
    let key = derive_subkey().ok_or("vault-uninit")?;
    let json = serialize_manifest_json(manifest);
    if json.len() > MANIFEST_MAX_BYTES {
        return Err("manifest-too-large");
    }
    let aad = manifest.session_id.as_bytes();
    let blob =
        crypto::encrypt_aes256_gcm(&key, json.as_bytes(), aad).map_err(|_| "encrypt-failed")?;
    let _ = fs::create_dir_path(SESSION_DIR);
    let path = session_path(&manifest.session_id);
    fs::upsert_file_path(&path, &blob).map_err(|_| "fs-write-failed")?;
    Ok(())
}

/// Read + decrypt a manifest.  Returns `Some(plaintext_json)` on
/// success; `None` when the file doesn't exist, is empty, fails the
/// AEAD tag check, or isn't valid UTF-8.  The structured parser is
/// Phase A.3 — for now callers print the raw decrypted JSON.
pub fn read_manifest_raw(session_id: &str) -> Option<String> {
    const READ_CAP: usize = MANIFEST_MAX_BYTES + 12 + 16;

    let key = derive_subkey()?;
    let path = session_path(session_id);
    let mut buf = [0u8; READ_CAP];
    let n = fs::read_file_path(&path, &mut buf).ok()?;
    if n == 0 {
        return None;
    }
    let plaintext = crypto::decrypt_aes256_gcm(&key, &buf[..n], session_id.as_bytes()).ok()?;
    String::from_utf8(plaintext).ok()
}

/// Structured read: decrypts and parses the canonical JSON.  Returns
/// `None` when the file is missing, fails the AEAD tag check, or deviates
/// from the serializer's canonical form.
pub fn read_manifest(session_id: &str) -> Option<SessionManifest> {
    let raw = read_manifest_raw(session_id)?;
    agent_audit_format::parse_manifest_json(&raw)
}

/// True when a manifest file exists on disk for `session_id`.
pub fn has_manifest(session_id: &str) -> bool {
    let path = session_path(session_id);
    matches!(fs::stat_path(&path), Ok((_, size)) if size > 0)
}

// ── In-memory session builder ──────────────────────────────────────────────

const MAX_LIVE_SESSIONS: usize = 4;

static LIVE_SESSIONS: Mutex<[Option<SessionManifest>; MAX_LIVE_SESSIONS]> =
    Mutex::new([const { None }; MAX_LIVE_SESSIONS]);

#[derive(Copy, Clone, Debug)]
pub struct SessionHandle(usize);

pub fn session_begin(
    session_id: String,
    started_ns: u64,
    user_id: u32,
    role_hash: u32,
    autonomy_mode: AutonomyMode,
    prompt: PromptRecord,
) -> Option<SessionHandle> {
    let mut slots = LIVE_SESSIONS.lock();
    for (idx, slot) in slots.iter_mut().enumerate() {
        if slot.is_none() {
            *slot = Some(SessionManifest {
                schema_version: MANIFEST_SCHEMA_VERSION,
                session_id,
                started_ns,
                completed_ns: 0,
                user_id,
                role_hash,
                autonomy_mode,
                prompt,
                evaluation: None,
                synthesis: None,
                review: None,
                actions: Vec::new(),
                recovery: RecoveryRecord {
                    entered: false,
                    tier: None,
                    attempts: 0,
                    resolved: false,
                },
                outcome: SessionOutcome::Success,
                audit_chain_anchor: [0u8; CHAIN_HASH_BYTES],
            });
            return Some(SessionHandle(idx));
        }
    }
    None
}

fn with_session<R>(handle: SessionHandle, f: impl FnOnce(&mut SessionManifest) -> R) -> Option<R> {
    let mut slots = LIVE_SESSIONS.lock();
    slots
        .get_mut(handle.0)
        .and_then(|slot| slot.as_mut())
        .map(f)
}

pub fn session_record_evaluation(handle: SessionHandle, eval: EvaluationRecord) {
    let _ = with_session(handle, |m| m.evaluation = Some(eval));
}

pub fn session_record_synthesis(handle: SessionHandle, synth: SynthesisRecord) {
    let _ = with_session(handle, |m| m.synthesis = Some(synth));
}

pub fn session_record_review(handle: SessionHandle, review: ReviewRecord) {
    let _ = with_session(handle, |m| m.review = Some(review));
}

pub fn session_record_action(handle: SessionHandle, action: ActionRecord) {
    let _ = with_session(handle, |m| m.actions.push(action));
}

pub fn session_record_recovery(handle: SessionHandle, recovery: RecoveryRecord) {
    let _ = with_session(handle, |m| m.recovery = recovery);
}

pub fn session_set_anchor(handle: SessionHandle, anchor: [u8; CHAIN_HASH_BYTES]) {
    let _ = with_session(handle, |m| m.audit_chain_anchor = anchor);
}

/// Finalise + persist a session.  Consumes the slot.
pub fn session_end(
    handle: SessionHandle,
    completed_ns: u64,
    outcome: SessionOutcome,
) -> Result<(), &'static str> {
    let mut slots = LIVE_SESSIONS.lock();
    let slot = slots.get_mut(handle.0).ok_or("invalid-handle")?;
    let mut manifest = slot.take().ok_or("invalid-handle")?;
    drop(slots);
    manifest.completed_ns = completed_ns;
    manifest.outcome = outcome;
    write_manifest(&manifest)
}

/// List session IDs present on disk.  Used by `agent audit list`.
pub fn list_sessions(out: &mut Vec<String>) {
    out.clear();
    let Ok(Some(dir)) = fs::resolve_path(SESSION_DIR) else {
        return;
    };
    let mut entries = [fs::DirListEntry::empty(); 64];
    let Ok(n) = fs::list_dir(dir, &mut entries) else {
        return;
    };
    for entry in entries.iter().take(n) {
        let name_bytes = &entry.name[..entry.name_len as usize];
        let Ok(name) = core::str::from_utf8(name_bytes) else {
            continue;
        };
        if let Some(stem) = name.strip_suffix(MANIFEST_SUFFIX) {
            out.push(stem.to_string());
        }
    }
}
