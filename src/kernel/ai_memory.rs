//! Persistent encrypted KV memory store for the on-device AI runtime.
//!
//! Lets the LLM and userspace Python apps remember facts across
//! sessions: user preferences, prior context, structured notes about
//! patients (PHI-flagged), tool-call histories, etc.  Both the OS-side
//! Rust API (this module) and the `MicroPython` `_memory` binding sit on
//! top of the same store, so a fact written by a CLI command is
//! readable by a Python script and vice-versa.
//!
//! Design:
//!
//! * **Per-user namespacing.**  Every entry carries the `user_id` of
//!   the writer.  `get` / `list` / `forget` return only entries owned
//!   by the calling user; the kernel role 0 ("system") sees everything
//!   (used by the LLM prompt hook to pull memories for the active
//!   session's user without leaking other users' state).
//!
//! * **HIPAA gating.**  Writes flagged `phi = true` require
//!   `validate_hipaa()` to pass (BAA signed + encryption enabled +
//!   audit on).  Reads of PHI entries log a `DataRead` audit event
//!   with `data_hash = crc32(value)` so the chain proves *which* PHI
//!   was accessed without storing the value itself.
//!
//! * **Encryption at rest.**  The whole store serialises to a single
//!   AES-256-GCM blob.  The encryption key is derived from the
//!   security config's secure-vault seed via HKDF-SHA256 with the
//!   info string `"ai-memory-v1::aes256gcm"` — separate from the
//!   FS-wide encryption key so a compromise of either layer alone
//!   does not yield AI-memory plaintext.
//!
//! * **Persistence.**  `commit()` writes the encrypted blob through
//!   the kernel FS to `/var/ai-memory.enc`; `init()` loads it back
//!   at boot (or returns Ok on first boot when no file yet exists).
//!   The in-RAM mutex protects all reads / writes; persistence is
//!   write-through-on-mutate at V1, with a future option to batch.
//!
//! Wire format on disk:
//!
//! ```text
//! [nonce 12B] | [ciphertext (variable) | tag 16B]
//! ```
//!
//! Ciphertext plaintext layout:
//!
//! ```text
//! magic     u32   "AIMEM" (0x4D454D41 LE)
//! version   u32   1
//! count     u32   entry count
//! per entry:
//!   user_id        u32
//!   created_tick   u32
//!   updated_tick   u32
//!   phi            u8
//!   key_len        u16   (≤ 128)
//!   key bytes
//!   value_len      u32   (≤ 64 KiB)
//!   value bytes
//! ```

#![allow(dead_code)]

use crate::kernel::ai_memory_format::{
    self as fmt, deserialize_plaintext, serialize_plaintext, Entry, MAX_ENTRIES_PER_USER,
    MAX_ENTRIES_TOTAL, MAX_KEY_BYTES, MAX_VALUE_BYTES,
};
use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::crypto::{self, decrypt_aes256_gcm, encrypt_aes256_gcm, AesKey, CryptoError};
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

/// Re-export the shared error enum so callers continue to refer to
/// `ai_memory::AiMemoryError` without knowing about the leaf split.
pub use crate::kernel::ai_memory_format::AiMemoryError;

// ────────────────────────────────────────────────────────────────────────
// Persistence path + audit tag
// ────────────────────────────────────────────────────────────────────────
//
// The actual on-disk wire format (constants, enum, Entry struct,
// serialise / deserialise) lives in `ai_memory_format.rs` as a leaf
// module so host tests can pin the byte layout without dragging the
// whole kernel in.  See the use-statements at the top of this file.

/// FS path the encrypted blob is mirrored to.  Read at `init()`, written
/// after every mutation that succeeds.
pub const STORE_PATH: &str = "/var/ai-memory.enc";

/// Audit resource string (`&'static str`, ≤ 64 bytes — fits the audit
/// chain's resource buffer).
const AUDIT_RESOURCE: &str = "ai_memory";

struct Store {
    entries: Vec<Entry>,
    /// Best-effort dirty bit: any successful mutation since the last
    /// successful `commit()`.  `commit()` clears it on success.
    dirty: bool,
}

impl Store {
    const fn new_empty() -> Self {
        Self {
            entries: Vec::new(),
            dirty: false,
        }
    }
}

/// Global store guarded by a `spin::Mutex` to keep the kernel `no_std`.
/// The mutex is held across every operation — including the AES-GCM
/// encrypt/decrypt in `commit()` — so a Python script that writes ten
/// memories in a row serialises ten flushes.  Acceptable for V1: writes
/// are infrequent and small.  Callers that want batching should hold
/// their changes and call `commit()` themselves once.
static STORE: Mutex<Store> = Mutex::new(Store::new_empty());

/// Tracks whether `init()` ran successfully.  Operations that depend on
/// the disk blob being loaded (currently none — V1 tolerates a fresh
/// boot) check this flag for diagnostics rather than as a gate.
static INITIALISED: AtomicBool = AtomicBool::new(false);

// ────────────────────────────────────────────────────────────────────────
// Key derivation
// ────────────────────────────────────────────────────────────────────────

/// Derive the AES-256 key used to seal the on-disk blob.
///
/// Routes through `security_config::derive_vault_key_32` which already
/// does HKDF-SHA256 over the device-root vault seed with an explicit
/// per-purpose label — the cleaner API surface for cross-module key
/// derivation than re-rolling HKDF here.  The label is unique to this
/// module so the derived key is cryptographically independent from
/// the FS-wide encryption key, the `disk_crypto` master key, and every
/// other vault-derived secret that shares the same root.
fn derive_store_key() -> Result<AesKey, AiMemoryError> {
    let bytes = crate::kernel::security_config::derive_vault_key_32(b"ai-memory-v1::aes256gcm")
        .map_err(|_| AiMemoryError::CryptoFailed)?;
    AesKey::new(&bytes).map_err(|_| AiMemoryError::CryptoFailed)
}

// Serialise / deserialise live in `ai_memory_format.rs` (leaf module);
// imported above as `serialize_plaintext` / `deserialize_plaintext`.

// ────────────────────────────────────────────────────────────────────────
// Persistence helpers (FS-backed)
// ────────────────────────────────────────────────────────────────────────

/// Read the encrypted blob from disk, decrypt, and replace the in-RAM
/// store.  Called once at boot.  Returns `Ok(())` (and leaves the store
/// empty) when the file doesn't exist yet — that's a normal first-boot
/// state, not an error.
pub fn init() -> Result<(), AiMemoryError> {
    // Probe the file via stat_path — `read_file_path` requires a
    // pre-sized buffer, so we need the size up front.  NotFound on
    // first boot is the expected path; treat it as "empty store" and
    // mark the module initialised.
    let blob = if let Ok((_, size)) = crate::kernel::fs::stat_path(STORE_PATH) {
        let mut buf = alloc::vec![0u8; size as usize];
        match crate::kernel::fs::read_file_path(STORE_PATH, &mut buf) {
            Ok(n) => {
                buf.truncate(n);
                buf
            }
            Err(_) => return Err(AiMemoryError::PersistenceFailed),
        }
    } else {
        // First boot or FS not yet up — empty store is fine.
        INITIALISED.store(true, Ordering::Release);
        return Ok(());
    };
    if blob.is_empty() {
        INITIALISED.store(true, Ordering::Release);
        return Ok(());
    }
    let key = derive_store_key()?;
    let Ok(plain) = decrypt_aes256_gcm(&key, &blob, b"ai-memory-v1") else {
        return Err(AiMemoryError::CryptoFailed);
    };
    let entries = deserialize_plaintext(&plain)?;
    {
        let mut s = STORE.lock();
        s.entries = entries;
        s.dirty = false;
    }
    INITIALISED.store(true, Ordering::Release);
    Ok(())
}

/// Encrypt the current in-RAM store and write it to the FS.  Called
/// automatically after every successful mutation; also safe to call
/// from an idle loop to flush after a batch.  Returns
/// `PersistenceFailed` when the FS write fails (in-RAM state is
/// preserved; `dirty` stays set so the next attempt re-tries).
pub fn commit() -> Result<(), AiMemoryError> {
    let plaintext = {
        let s = STORE.lock();
        if !s.dirty {
            return Ok(());
        }
        serialize_plaintext(&s.entries)
    };
    let key = derive_store_key()?;
    let blob = encrypt_aes256_gcm(&key, &plaintext, b"ai-memory-v1")
        .map_err(|_| AiMemoryError::CryptoFailed)?;
    crate::kernel::fs::upsert_file_path(STORE_PATH, &blob)
        .map_err(|_| AiMemoryError::PersistenceFailed)?;
    {
        let mut s = STORE.lock();
        s.dirty = false;
    }
    Ok(())
}

// ────────────────────────────────────────────────────────────────────────
// Public API
// ────────────────────────────────────────────────────────────────────────

/// Write a value into the store under `key` for `user_id`.
///
/// Overwrites the existing entry if `(user_id, key)` already exists.
/// `phi = true` is only honoured when the global HIPAA config validates
/// (BAA + encryption + audit); otherwise returns `HipaaNotReady` and
/// the write is rejected (security-by-default — never silently
/// downgrade a PHI flag).  Every write logs a `DataWrite` audit entry
/// with `data_hash = crc32(value)`.
fn set_impl(
    user_id: u32,
    key: &str,
    value: &[u8],
    phi: bool,
    persist_immediately: bool,
) -> Result<(), AiMemoryError> {
    if key.is_empty() || key.len() > MAX_KEY_BYTES {
        return Err(AiMemoryError::KeyTooLarge);
    }
    if value.len() > MAX_VALUE_BYTES {
        return Err(AiMemoryError::ValueTooLarge);
    }
    // Nothing with a Wi-Fi password is remembered: this store outlives a
    // restart and feeds later prompts, a remote model's too (owner,
    // 2026-12-30: no password for a remote model).
    if crate::kernel::console_predicates::wifi_line_with_password(value)
        || crate::kernel::wifi_svc::password_in(&[value])
    {
        return Err(AiMemoryError::PermissionDenied);
    }
    if phi && !crate::kernel::security_config::is_hipaa_compliant() {
        // Refuse PHI write — fail loudly, don't silently downgrade.
        audit_log(
            user_id,
            AuditAction::DataWrite,
            AUDIT_RESOURCE,
            AuditResult::Denied,
            crypto::crc32(value),
        );
        return Err(AiMemoryError::HipaaNotReady);
    }

    let tick = crate::kernel::audit::current_tick();
    {
        let mut s = STORE.lock();
        // Update in place if the (user, key) pair already exists.
        let mut found = None;
        for (i, e) in s.entries.iter().enumerate() {
            if e.user_id == user_id && e.key == key {
                found = Some(i);
                break;
            }
        }
        if let Some(i) = found {
            s.entries[i].value = value.to_vec();
            s.entries[i].phi = phi;
            s.entries[i].updated_tick = tick;
        } else {
            // Enforce caps.
            if s.entries.len() >= MAX_ENTRIES_TOTAL {
                drop(s);
                audit_log(
                    user_id,
                    AuditAction::DataWrite,
                    AUDIT_RESOURCE,
                    AuditResult::Failure,
                    crypto::crc32(value),
                );
                return Err(AiMemoryError::StoreFull);
            }
            let per_user = s.entries.iter().filter(|e| e.user_id == user_id).count();
            if per_user >= MAX_ENTRIES_PER_USER {
                drop(s);
                audit_log(
                    user_id,
                    AuditAction::DataWrite,
                    AUDIT_RESOURCE,
                    AuditResult::Failure,
                    crypto::crc32(value),
                );
                return Err(AiMemoryError::StoreFull);
            }
            s.entries.push(Entry {
                user_id,
                key: String::from(key),
                value: value.to_vec(),
                phi,
                created_tick: tick,
                updated_tick: tick,
            });
        }
        s.dirty = true;
    }

    audit_log(
        user_id,
        AuditAction::DataWrite,
        AUDIT_RESOURCE,
        AuditResult::Success,
        crypto::crc32(value),
    );

    // Write-through to disk.  Failure here is non-fatal for the caller
    // — the in-RAM state is already updated and `dirty` stays set so
    // the next `commit()` will retry; but we surface a typed error so
    // tests / CLI can distinguish RAM-only from persisted writes.
    if persist_immediately {
        // Don't roll back the in-RAM mutation — the audit log already
        // recorded a successful write and the next commit() will pick
        // it up.  Return the underlying error so callers can decide.
        commit()?;
    }
    Ok(())
}

pub fn set(user_id: u32, key: &str, value: &[u8], phi: bool) -> Result<(), AiMemoryError> {
    set_impl(user_id, key, value, phi, true)
}

/// Update the in-RAM store without forcing an immediate encrypted FS commit.
/// The dirty bit remains set so a later `commit()` can flush the change.
pub fn set_deferred(user_id: u32, key: &str, value: &[u8], phi: bool) -> Result<(), AiMemoryError> {
    set_impl(user_id, key, value, phi, false)
}

/// Fetch a value by `user_id, key`.  Returns `None` when the entry
/// doesn't exist OR exists but belongs to another non-system user
/// (so the caller cannot tell whether they were denied vs. not found
/// — same as POSIX `ENOENT` for stat'ing a hidden path).  PHI reads
/// log a `DataRead` audit event with `crc32(value)`.
pub fn get(user_id: u32, key: &str) -> Result<Option<Vec<u8>>, AiMemoryError> {
    if key.is_empty() || key.len() > MAX_KEY_BYTES {
        return Err(AiMemoryError::KeyTooLarge);
    }
    let s = STORE.lock();
    for e in &s.entries {
        if e.key == key && (e.user_id == user_id || user_id == 0) {
            let val = e.value.clone();
            let phi = e.phi;
            drop(s);
            if phi {
                audit_log(
                    user_id,
                    AuditAction::DataRead,
                    AUDIT_RESOURCE,
                    AuditResult::Success,
                    crypto::crc32(&val),
                );
            }
            return Ok(Some(val));
        }
    }
    Ok(None)
}

/// List keys owned by `user_id`.  System (`user_id` 0) lists every key
/// across all users, used by the LLM prompt hook.  PHI-flagged keys
/// are included in the list; the caller should treat the list itself
/// as Public (key names are not PHI by convention, only values may be).
pub fn list(user_id: u32) -> Vec<String> {
    let s = STORE.lock();
    s.entries
        .iter()
        .filter(|e| e.user_id == user_id || user_id == 0)
        .map(|e| e.key.clone())
        .collect()
}

/// Delete an entry.  Returns `Ok(true)` if a matching entry was
/// removed, `Ok(false)` if no such entry existed (the caller can
/// distinguish from "wrong owner" only when `user_id == 0`).  Logs
/// `DataDelete`.
fn forget_impl(user_id: u32, key: &str, persist_immediately: bool) -> Result<bool, AiMemoryError> {
    if key.is_empty() || key.len() > MAX_KEY_BYTES {
        return Err(AiMemoryError::KeyTooLarge);
    }
    let removed_hash = {
        let mut s = STORE.lock();
        let before = s.entries.len();
        let mut hash: u32 = 0;
        s.entries.retain(|e| {
            let kill = e.key == key && (e.user_id == user_id || user_id == 0);
            if kill {
                hash = crypto::crc32(&e.value);
            }
            !kill
        });
        if s.entries.len() < before {
            s.dirty = true;
            Some(hash)
        } else {
            None
        }
    };
    if let Some(h) = removed_hash {
        audit_log(
            user_id,
            AuditAction::DataDelete,
            AUDIT_RESOURCE,
            AuditResult::Success,
            h,
        );
        if persist_immediately {
            commit()?;
        }
        Ok(true)
    } else {
        Ok(false)
    }
}

pub fn forget(user_id: u32, key: &str) -> Result<bool, AiMemoryError> {
    forget_impl(user_id, key, true)
}

/// Remove an entry from the in-RAM store without forcing an immediate commit.
pub fn forget_deferred(user_id: u32, key: &str) -> Result<bool, AiMemoryError> {
    forget_impl(user_id, key, false)
}

/// Number of entries currently held in RAM (across all users).  For
/// diagnostics / CLI status output; safe to call concurrently with
/// mutations.
pub fn len() -> usize {
    STORE.lock().entries.len()
}

/// Convenience accessor for the LLM prompt builder: return the most
/// recently *updated* `max_entries` entries belonging to `user_id`,
/// formatted as `(key, value)` pairs.  PHI-flagged entries are filtered
/// out by default — the LLM prompt is treated as a `Public` sink
/// unless the caller's transport is explicitly PHI-aware.  Pass
/// `include_phi = true` only from a transport that has already passed
/// the PHI egress check.
pub fn recent_for_prompt(
    user_id: u32,
    max_entries: usize,
    include_phi: bool,
) -> Vec<(String, Vec<u8>)> {
    let s = STORE.lock();
    let mut filtered: Vec<&Entry> = s
        .entries
        .iter()
        .filter(|e| (e.user_id == user_id || user_id == 0) && (include_phi || !e.phi))
        .collect();
    filtered.sort_by_key(|e| core::cmp::Reverse(e.updated_tick));
    filtered
        .into_iter()
        .take(max_entries)
        .map(|e| (e.key.clone(), e.value.clone()))
        .collect()
}

// ────────────────────────────────────────────────────────────────────────
// MicroPython FFI surface
// ────────────────────────────────────────────────────────────────────────
//
// All `nexusai_memory_*` exports are called from the C wrappers in
// `micropython_port/edgeos_mp.c` which expose them as a `_memory`
// module to Python scripts.  Conventions:
//
// * The `user_id` ARGUMENT on these exports is IGNORED for access
//   control.  A sandboxed MicroPython script controls its own call
//   arguments, so trusting a caller-supplied id (or the `user_id == 0`
//   system-wide view) would let one script read, overwrite, or delete
//   another user's namespace.  Each FFI instead binds to the
//   authenticated sandbox session user via
//   `crate::kernel::python::sandbox_active_user_id()` and denies when
//   there is no live session (returns `MEMORY_E_PERM_DENIED`).  The
//   `user_id == 0` system-wide view remains reachable ONLY to in-kernel
//   callers that invoke the Rust `get`/`list`/`set` API directly (e.g.
//   the LLM prompt builder), never across this C ABI.  The argument is
//   kept in the signatures purely for C-ABI stability.
//
// * Byte buffers cross the boundary as `(ptr, len)` pairs.  The kernel
//   side copies bytes immediately and does not retain the pointers, so
//   the Python caller is free to release them after the call returns.
//
// * Return codes: `0 = success`, negative = error (see `MEMORY_E_*`
//   constants).  Output buffers receive their actual length via
//   `out_len` pointer; the caller pre-sizes the buffer and the FFI
//   refuses to truncate (returns `MEMORY_E_BUFFER_TOO_SMALL` instead).

/// FFI error codes (negative i32 returned to Python).  Documented in
/// `_memory` Python helpers so users see a typed exception not a raw
/// integer.
pub const MEMORY_E_INVALID_ARG: i32 = -1;
pub const MEMORY_E_PERM_DENIED: i32 = -2;
pub const MEMORY_E_HIPAA_NOT_READY: i32 = -3;
pub const MEMORY_E_KEY_TOO_LARGE: i32 = -4;
pub const MEMORY_E_VALUE_TOO_LARGE: i32 = -5;
pub const MEMORY_E_STORE_FULL: i32 = -6;
pub const MEMORY_E_CRYPTO_FAILED: i32 = -7;
pub const MEMORY_E_PERSISTENCE_FAILED: i32 = -8;
pub const MEMORY_E_STORE_CORRUPT: i32 = -9;
pub const MEMORY_E_BUFFER_TOO_SMALL: i32 = -10;
pub const MEMORY_E_NOT_FOUND: i32 = -11;

fn error_to_code(e: AiMemoryError) -> i32 {
    match e {
        AiMemoryError::PermissionDenied => MEMORY_E_PERM_DENIED,
        AiMemoryError::HipaaNotReady => MEMORY_E_HIPAA_NOT_READY,
        AiMemoryError::KeyTooLarge => MEMORY_E_KEY_TOO_LARGE,
        AiMemoryError::ValueTooLarge => MEMORY_E_VALUE_TOO_LARGE,
        AiMemoryError::StoreFull => MEMORY_E_STORE_FULL,
        AiMemoryError::CryptoFailed => MEMORY_E_CRYPTO_FAILED,
        AiMemoryError::PersistenceFailed => MEMORY_E_PERSISTENCE_FAILED,
        AiMemoryError::StoreCorrupt => MEMORY_E_STORE_CORRUPT,
    }
}

/// Resolve the acting user for a `_memory` FFI call.  Binds to the
/// authenticated sandbox session user and NEVER the caller-supplied
/// argument (see the module FFI header).  Returns `None` — which the
/// callers translate to `MEMORY_E_PERM_DENIED` — when there is no live
/// authenticated session (`u32::MAX`) or the session resolves to the
/// reserved system id `0` (the cross-user system view must not be
/// reachable across the C ABI).
fn ffi_acting_user() -> Option<u32> {
    let uid = crate::kernel::python::sandbox_active_user_id();
    if uid == u32::MAX || uid == 0 {
        return None;
    }
    Some(uid)
}

/// FFI: write `value_ptr[0..value_len]` to the store under
/// `key_ptr[0..key_len]` for `user_id`.  Returns 0 on success or one
/// of the `MEMORY_E_*` codes.  `phi_flag` of 1 enables the HIPAA gate;
/// any other non-zero value is treated as 1 (defensive — never silently
/// downgrade PHI).
///
/// # Safety
/// `key_ptr` must point to `key_len` valid bytes; `value_ptr` must
/// point to `value_len` valid bytes.  Both buffers are read only and
/// not retained after the call returns.
#[no_mangle]
pub unsafe extern "C" fn nexusai_memory_set(
    user_id: u32,
    key_ptr: *const u8,
    key_len: u32,
    value_ptr: *const u8,
    value_len: u32,
    phi_flag: u32,
) -> i32 {
    if key_ptr.is_null() || (value_len > 0 && value_ptr.is_null()) {
        return MEMORY_E_INVALID_ARG;
    }
    // Safety: fn-level # Safety contract — key_ptr/key_len name a valid
    // read-only buffer (null checked above).
    let key_bytes = unsafe { core::slice::from_raw_parts(key_ptr, key_len as usize) };
    let Ok(key) = core::str::from_utf8(key_bytes) else {
        return MEMORY_E_INVALID_ARG;
    };
    let value = if value_len == 0 {
        &[][..]
    } else {
        // Safety: fn-level contract — value_ptr/value_len name a valid
        // read-only buffer (non-null when value_len > 0, checked above).
        unsafe { core::slice::from_raw_parts(value_ptr, value_len as usize) }
    };
    let phi = phi_flag != 0;
    let _ = user_id; // caller-supplied id is ignored — bind to the session
    let Some(uid) = ffi_acting_user() else {
        return MEMORY_E_PERM_DENIED;
    };
    match set(uid, key, value, phi) {
        Ok(()) => 0,
        Err(e) => error_to_code(e),
    }
}

/// FFI: read the value for `(user_id, key)` into `out_ptr[0..out_cap]`.
/// On success returns 0 and writes the actual length to `*out_len`.
/// Returns `MEMORY_E_NOT_FOUND` if no matching entry exists,
/// `MEMORY_E_BUFFER_TOO_SMALL` if the caller's buffer is too small
/// (and `*out_len` is set to the required size so the caller can
/// retry with a larger buffer).
///
/// # Safety
/// `key_ptr` must point to `key_len` valid bytes; `out_ptr` must point
/// to `out_cap` writable bytes; `out_len` must point to a writable u32.
#[no_mangle]
pub unsafe extern "C" fn nexusai_memory_get(
    user_id: u32,
    key_ptr: *const u8,
    key_len: u32,
    out_ptr: *mut u8,
    out_cap: u32,
    out_len: *mut u32,
) -> i32 {
    if key_ptr.is_null() || out_ptr.is_null() || out_len.is_null() {
        return MEMORY_E_INVALID_ARG;
    }
    // Safety: fn-level contract — key_ptr/key_len name a valid read-only
    // buffer (null checked above).
    let key_bytes = unsafe { core::slice::from_raw_parts(key_ptr, key_len as usize) };
    let Ok(key) = core::str::from_utf8(key_bytes) else {
        return MEMORY_E_INVALID_ARG;
    };
    let _ = user_id; // caller-supplied id is ignored — bind to the session
    let Some(uid) = ffi_acting_user() else {
        // Safety: out_len is non-null (checked at entry) and writable per
        // the fn-level contract.
        unsafe { *out_len = 0 };
        return MEMORY_E_PERM_DENIED;
    };
    match get(uid, key) {
        Err(e) => error_to_code(e),
        Ok(None) => {
            // Safety: out_len contract as above.
            unsafe { *out_len = 0 };
            MEMORY_E_NOT_FOUND
        }
        Ok(Some(val)) => {
            // Safety: out_len/out_ptr contracts as above; val.len() <=
            // out_cap is checked before the copy.
            unsafe {
                *out_len = val.len() as u32;
                if val.len() > out_cap as usize {
                    return MEMORY_E_BUFFER_TOO_SMALL;
                }
                let dst = core::slice::from_raw_parts_mut(out_ptr, val.len());
                dst.copy_from_slice(&val);
            }
            0
        }
    }
}

/// FFI: delete the entry for `(user_id, key)`.  Returns 0 if an entry
/// was removed, `MEMORY_E_NOT_FOUND` if no matching entry existed.
///
/// # Safety
/// `key_ptr` must point to `key_len` valid bytes.
#[no_mangle]
pub unsafe extern "C" fn nexusai_memory_forget(
    user_id: u32,
    key_ptr: *const u8,
    key_len: u32,
) -> i32 {
    if key_ptr.is_null() {
        return MEMORY_E_INVALID_ARG;
    }
    // Safety: fn-level contract — key_ptr/key_len name a valid read-only
    // buffer (null checked above).
    let key_bytes = unsafe { core::slice::from_raw_parts(key_ptr, key_len as usize) };
    let Ok(key) = core::str::from_utf8(key_bytes) else {
        return MEMORY_E_INVALID_ARG;
    };
    let _ = user_id; // caller-supplied id is ignored — bind to the session
    let Some(uid) = ffi_acting_user() else {
        return MEMORY_E_PERM_DENIED;
    };
    match forget(uid, key) {
        Ok(true) => 0,
        Ok(false) => MEMORY_E_NOT_FOUND,
        Err(e) => error_to_code(e),
    }
}

/// FFI: serialise the list of keys owned by `user_id` (or all keys
/// when `user_id == 0`) as a newline-delimited UTF-8 byte stream into
/// `out_ptr[0..out_cap]`.  On success writes the actual byte length
/// to `*out_len` and returns 0.  `MEMORY_E_BUFFER_TOO_SMALL` if the
/// caller's buffer is undersized; `*out_len` is set to the required
/// size so the caller can retry.
///
/// Newline delimiter matches Python's `splitlines()` so callers can
/// reconstruct the `list[str]` without parsing length-prefixed bytes.
///
/// # Safety
/// `out_ptr` must point to `out_cap` writable bytes; `out_len` must
/// point to a writable u32.
#[no_mangle]
pub unsafe extern "C" fn nexusai_memory_list(
    user_id: u32,
    out_ptr: *mut u8,
    out_cap: u32,
    out_len: *mut u32,
) -> i32 {
    if out_ptr.is_null() || out_len.is_null() {
        return MEMORY_E_INVALID_ARG;
    }
    let _ = user_id; // caller-supplied id is ignored — bind to the session
    let Some(uid) = ffi_acting_user() else {
        // Safety: out_len is non-null (checked at entry) and writable per
        // the fn-level contract.
        unsafe { *out_len = 0 };
        return MEMORY_E_PERM_DENIED;
    };
    let keys = list(uid);
    let mut joined: Vec<u8> = Vec::with_capacity(keys.iter().map(|k| k.len() + 1).sum());
    for (i, k) in keys.iter().enumerate() {
        if i > 0 {
            joined.push(b'\n');
        }
        joined.extend_from_slice(k.as_bytes());
    }
    // Safety: out_len/out_ptr contracts (non-null checked at entry,
    // writable); joined.len() <= out_cap is checked before the copy.
    unsafe {
        *out_len = joined.len() as u32;
        if joined.len() > out_cap as usize {
            return MEMORY_E_BUFFER_TOO_SMALL;
        }
        let dst = core::slice::from_raw_parts_mut(out_ptr, joined.len());
        dst.copy_from_slice(&joined);
    }
    0
}

/// FFI: number of entries owned by `user_id` (or all entries when
/// `user_id == 0`).  Cheap, non-allocating — Python can call this to
/// size a `list()` buffer up front.
#[no_mangle]
pub unsafe extern "C" fn nexusai_memory_count(user_id: u32) -> u32 {
    let _ = user_id; // caller-supplied id is ignored — bind to the session
    let Some(uid) = ffi_acting_user() else {
        return 0;
    };
    let s = STORE.lock();
    s.entries.iter().filter(|e| e.user_id == uid).count() as u32
}

/// FFI: explicit commit-to-disk call.  Useful from Python after a
/// batch of writes when the caller wants to know definitively that
/// the data hit persistent storage (the per-write commit is best-
/// effort and silently retries).
#[no_mangle]
pub unsafe extern "C" fn nexusai_memory_commit() -> i32 {
    match commit() {
        Ok(()) => 0,
        Err(e) => error_to_code(e),
    }
}

// ────────────────────────────────────────────────────────────────────────
// Tests
// ────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh_store() {
        let mut s = STORE.lock();
        s.entries.clear();
        s.dirty = false;
    }

    #[test]
    fn set_then_get_roundtrips_within_user() {
        fresh_store();
        let val = b"hello world".to_vec();
        // PHI=false avoids the HIPAA gate in unit tests where the
        // security_config may not be initialised.
        let _ = set(7, "ns::greeting", &val, false);
        let got = get(7, "ns::greeting").expect("get");
        assert_eq!(got, Some(val));
    }

    #[test]
    fn get_for_other_user_returns_none() {
        fresh_store();
        let _ = set(7, "ns::secret", b"42", false);
        let got = get(8, "ns::secret").expect("get");
        assert_eq!(got, None);
    }

    #[test]
    fn system_user_sees_all() {
        fresh_store();
        let _ = set(7, "ns::a", b"x", false);
        let _ = set(8, "ns::b", b"y", false);
        let keys = list(0);
        assert!(keys.iter().any(|k| k == "ns::a"));
        assert!(keys.iter().any(|k| k == "ns::b"));
    }

    #[test]
    fn forget_removes_one_entry() {
        fresh_store();
        let _ = set(7, "ns::drop", b"go", false);
        let removed = forget(7, "ns::drop").expect("forget");
        assert!(removed);
        let got = get(7, "ns::drop").expect("get");
        assert_eq!(got, None);
    }

    #[test]
    fn empty_key_rejected() {
        fresh_store();
        let r = set(7, "", b"v", false);
        assert_eq!(r, Err(AiMemoryError::KeyTooLarge));
    }

    #[test]
    fn oversized_value_rejected() {
        fresh_store();
        let big = alloc::vec![0u8; MAX_VALUE_BYTES + 1];
        let r = set(7, "ns::big", &big, false);
        assert_eq!(r, Err(AiMemoryError::ValueTooLarge));
    }

    #[test]
    fn serialize_roundtrip() {
        let entries = alloc::vec![
            Entry {
                user_id: 7,
                key: String::from("ns::a"),
                value: alloc::vec![1, 2, 3],
                phi: false,
                created_tick: 100,
                updated_tick: 101,
            },
            Entry {
                user_id: 8,
                key: String::from("ns::b"),
                value: alloc::vec![],
                phi: true,
                created_tick: 200,
                updated_tick: 250,
            },
        ];
        let raw = serialize_plaintext(&entries);
        let back = deserialize_plaintext(&raw).expect("deserialize");
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].user_id, 7);
        assert_eq!(back[0].key, "ns::a");
        assert_eq!(back[0].value, alloc::vec![1, 2, 3]);
        assert_eq!(back[0].phi, false);
        assert_eq!(back[1].phi, true);
    }

    #[test]
    fn recent_for_prompt_filters_phi_by_default() {
        fresh_store();
        let _ = set(7, "ns::pub", b"public-fact", false);
        // We can't really write a PHI entry in unit tests (HIPAA gate
        // not initialised) so manually inject one.
        {
            let mut s = STORE.lock();
            s.entries.push(Entry {
                user_id: 7,
                key: String::from("ns::phi"),
                value: b"sensitive".to_vec(),
                phi: true,
                created_tick: 100,
                updated_tick: 100,
            });
        }
        let recent = recent_for_prompt(7, 10, /* include_phi */ false);
        assert!(recent.iter().any(|(k, _)| k == "ns::pub"));
        assert!(!recent.iter().any(|(k, _)| k == "ns::phi"));
        let with_phi = recent_for_prompt(7, 10, /* include_phi */ true);
        assert!(with_phi.iter().any(|(k, _)| k == "ns::phi"));
    }
}
