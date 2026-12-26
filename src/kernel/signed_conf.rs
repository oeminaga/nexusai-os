//! Kernel loader for signed configuration files — contract C-SIGNEDCONF.
//!
//! `load_verified(path, role)` returns the body of `path` only when
//! `<path>.sig` is a valid NXSC v2 record (`signed_conf_format.rs`) for that
//! path, signed by Ed25519 and ML-DSA-65 keys scoped to `role`
//! (`PinManifestVerify` 0xD605 or `ConfigVerify` 0xD607, KEYS-6).
//! Anti-rollback floors live in RAM for this boot only; persisting them needs
//! the hardware monotonic counter (ROT workstream) — until then an attacker
//! who can write the filesystem can replay an OLDER validly-signed file
//! across a reboot, but can never forge or transplant one.
//! KEYS-9, 2026-09-29 gap review [security-crypto-trust-v04].

use alloc::string::String;
use alloc::vec::Vec;

use crate::kernel::security::{self, KeyAlgorithm, KeyRole};
use crate::kernel::signed_conf_format::{self as fmt, SignedConfError};

/// Upper bound on a signed config body (pin files, scope tables, agent.conf).
pub const MAX_BODY_BYTES: usize = 64 * 1024;
const SIG_SUFFIX: &str = ".sig";
const FLOOR_SLOTS: usize = 16;

#[derive(Copy, Clone)]
struct Floor {
    used: bool,
    path_hash: [u8; 32],
    counter: u64,
    body_hash: [u8; 32],
}

impl Floor {
    const EMPTY: Floor = Floor {
        used: false,
        path_hash: [0; 32],
        counter: 0,
        body_hash: [0; 32],
    };
}

static FLOORS: spin::Mutex<[Floor; FLOOR_SLOTS]> = spin::Mutex::new([Floor::EMPTY; FLOOR_SLOTS]);

fn floor_for(path_hash: &[u8; 32]) -> Option<(u64, [u8; 32])> {
    FLOORS
        .lock()
        .iter()
        .find(|f| f.used && f.path_hash == *path_hash)
        .map(|f| (f.counter, f.body_hash))
}

fn record_floor(path_hash: [u8; 32], accepted: fmt::Accepted) {
    let mut floors = FLOORS.lock();
    if let Some(f) = floors
        .iter_mut()
        .find(|f| f.used && f.path_hash == path_hash)
    {
        f.counter = accepted.counter;
        f.body_hash = accepted.body_hash;
        return;
    }
    if let Some(f) = floors.iter_mut().find(|f| !f.used) {
        *f = Floor {
            used: true,
            path_hash,
            counter: accepted.counter,
            body_hash: accepted.body_hash,
        };
    }
    // Table full (more than 16 distinct signed files): the floor is simply
    // not tracked for this path — verification itself still happened.
}

fn read_whole(path: &str, cap: usize) -> Result<Vec<u8>, SignedConfError> {
    let size = match crate::kernel::fs::stat_path(path) {
        Ok((_, size)) => size as usize,
        Err(crate::kernel::fs::FsError::NotFound) => return Err(SignedConfError::Missing),
        Err(_) => return Err(SignedConfError::Io),
    };
    if size > cap {
        return Err(SignedConfError::TooLarge);
    }
    let mut buf = alloc::vec![0u8; size];
    let n = crate::kernel::fs::read_file_path(path, &mut buf).map_err(|_| SignedConfError::Io)?;
    buf.truncate(n);
    Ok(buf)
}

/// Body of `path`, verified against `<path>.sig` and `role`'s key.
pub fn load_verified(path: &str, role: KeyRole) -> Result<Vec<u8>, SignedConfError> {
    load_verified_with_cap(path, role, MAX_BODY_BYTES)
}

/// Bounded variant for larger signed artifacts such as inference-only sklearn
/// pipelines. The same path, role, body and counter are authenticated; only the
/// resource cap differs from the small configuration-file default.
pub fn load_verified_with_cap(
    path: &str,
    role: KeyRole,
    cap: usize,
) -> Result<Vec<u8>, SignedConfError> {
    load_verified_with_cap_policy(
        path,
        role,
        cap,
        crate::kernel::crypto_policy::ALLOW_CLASSICAL,
    )
}

pub(crate) fn load_verified_with_cap_policy(
    path: &str,
    role: KeyRole,
    cap: usize,
    allow_classical: bool,
) -> Result<Vec<u8>, SignedConfError> {
    if !role.signs_config_files() {
        return Err(SignedConfError::RoleNotAllowed);
    }
    let body = read_whole(path, cap)?;
    let mut sig_path = String::from(path);
    sig_path.push_str(SIG_SUFFIX);
    let sig = match read_whole(&sig_path, fmt::SIG_RECORD_BYTES_HYBRID + 1) {
        Ok(sig) => sig,
        Err(SignedConfError::Missing) => return Err(SignedConfError::SigMissing),
        Err(e) => return Err(e),
    };
    let path_hash = fmt::sha256(path.as_bytes());
    // The next key only when the current one does not verify the file, and
    // always a whole pair: never Ed25519 of one and ML-DSA-65 of the other.
    let accepted = match (
        verify_with_role(&body, &sig, path, &path_hash, role, allow_classical),
        role.successor(),
    ) {
        (Err(first), Some(next)) => {
            verify_with_role(&body, &sig, path, &path_hash, next, allow_classical)
                .map_err(|_| first)?
        }
        (verdict, _) => verdict?,
    };
    record_floor(path_hash, accepted);
    Ok(body)
}

/// One signature record against the key pair of exactly one role.
fn verify_with_role(
    body: &[u8],
    sig: &[u8],
    path: &str,
    path_hash: &[u8; 32],
    role: KeyRole,
    allow_classical: bool,
) -> Result<fmt::Accepted, SignedConfError> {
    let key = security::find_role_key(role, KeyAlgorithm::Ed25519)
        .ok_or(SignedConfError::KeyUnprovisioned)?;
    let vk = ed25519_dalek::VerifyingKey::from_bytes(&key.material)
        .map_err(|_| SignedConfError::KeyUnprovisioned)?;
    let tag = role.signature_tag();
    match sig.get(4) {
        Some(&fmt::SIG_VERSION_HYBRID) => security::with_role_pq_anchor(role, |pq_pk| {
            fmt::verify_detached_hybrid(body, sig, path, tag, floor_for(path_hash), &vk, pq_pk)
        })
        .ok_or(SignedConfError::KeyUnprovisioned)?,
        Some(&fmt::SIG_VERSION) if allow_classical => {
            fmt::verify_detached(body, sig, path, tag, floor_for(path_hash), &vk)
        }
        _ => Err(SignedConfError::UnsupportedVersion),
    }
}

/// DEV/BENCH builds only (feature `dev-config-overrides`): read a policy file
/// that has no signature.  Callers audit the use.
#[cfg(feature = "dev-config-overrides")]
pub fn load_unverified_dev(path: &str) -> Result<Vec<u8>, SignedConfError> {
    read_whole(path, MAX_BODY_BYTES)
}
