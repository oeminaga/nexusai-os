//! EFS2 — single whole-device filesystem: log-structured metadata + extents.
//!
//! EFS2 replaces both EFS1 (fixed 16 MiB region, whole-metadata rewrite per
//! mutation) and the short-lived bigfs side volume.  One volume covers the
//! whole device (virtio: from block 0; DWMMC microSD: from LBA `8_388_608` =
//! 4 GiB, above every blob the SD image builder places, to device end minus
//! a 4 MiB tail guard for the flash tool's tail wipe).
//!
//! # On-disk layout (superblock magic "EFS2", version 6; v5 read + migrated)
//!
//! ```text
//! region = [superblock: 4 KiB][append-only metadata log][extent data area]
//! ```
//!
//! - **Superblock** (4 KiB): magic, version, region sectors, log record
//!   count, generation, HMAC-SHA256.  Mount ADOPTS the on-disk geometry when
//!   it fits the device (a bigger device or card never forces a reformat —
//!   that is EFS1's actual behavior, and it lets the staging tool cap the
//!   region below the run-llm disk-blob pack at LBA 65535); an on-disk
//!   region that does NOT fit the device, or whose log geometry contradicts
//!   the sizing formula, is rejected → fresh format (fail-closed).
//! - **Metadata log**: append-only 4 KiB records (seq + generation + HMAC).
//!   Every metadata mutation is exactly one record.  A torn tail loses at
//!   most the last record — the mount scan stops at the first invalid slot.
//!   Log wrap bumps the generation; pre-wrap records are ignored.  Capacity
//!   ≤ 128 MiB (region/4 on smaller devices).
//! - **Data area**: 64 KiB extent units (128 sectors), first-fit with
//!   tail-adjacency preference + merge, so a sequentially written file stays
//!   a single extent in the common case.  The free list is rebuilt at mount
//!   from the log alone — extents orphaned by a crash (data written, record
//!   lost) are automatically free again.
//! - **Small files never touch the extent area**: ≤ 3989 bytes live inline
//!   in their log record.  /etc configs, agent tools, OTA state are pure
//!   metadata writes — one 4 KiB record per mutation, no data-area I/O.
//!
//! # Commit model (the crash-safety story)
//!
//! Data sectors are written FIRST, then ONE log record is the commit point.
//! A power cut loses either nothing (record landed) or the record (data
//! orphaned, reclaimed at next mount).  This replaces EFS1's 768-block
//! whole-metadata rewrite per mutation: strictly faster AND strictly safer.
//! Multi-record ops exist only where a single 4 KiB record physically
//! cannot carry the mutation (a create/rewrite whose fresh extent list
//! exceeds 499 entries — heavy fragmentation only): those emit a short
//! record chain, each record individually consistent, last record commits
//! the final size.  In-RAM state is applied only AFTER the record write
//! succeeds, so an I/O error never leaves RAM ahead of the disk.
//!
//! # Replay validation (tamper discipline, ported from `validate_loaded_state`)
//!
//! Every record field is validated before it is applied: name bytes
//! (control-byte/DEL/backslash/slash rejection, same rules as
//! `validate_component`), inode/dirent ids in range, parent-is-directory,
//! extents inside the data area and unit-aligned, inline length ≤
//! `INLINE_MAX`.  After the replay pass, cross-checks run: root is a
//! directory, dirent parents are live directories, no two dirents share
//! (parent, name), link counts are nonzero, and NO EXTENT IS CLAIMED TWICE
//! (sorted-overlap scan).  Any violation → the mount fails; since
//! 2026-11-26 an existing volume that fails is never formatted (degraded
//! boot).  The replay rule itself (slot binding, consecutive seqs, the
//! tail look-ahead) is written on `replay_log`.
//!
//! # Crypto
//!
//! Data area: the ChaCha20-XOR-per-512-byte-sector scheme of EFS1 under
//! nonce `EFS2Data` (in-place rewrite reuse documented, AEAD planned).
//! Metadata (superblock + log records — names can be PHI): since format v6
//! (2026-11-26) a per-write synthetic IV (`efs2_siv`); format v5 used one
//! `EFS2Meta` nonce with overlapping positional counters (P-1, a two-time pad
//! that exposed names and inline files offline) and is migrated in place
//! (`migrate_to_v6`).  Keys derive from the key hierarchy with NEW labels
//! (`nexusai-efs2-key-v1` / `nexusai-efs2-hmac-v1`), domain-separated from
//! every other consumer.  Under the provisioned-hmac strategy the volume
//! survives reboot; with an ephemeral root key the superblock HMAC fails on
//! next boot and the volume reformats — the same fail-soft story EFS1 had.
//! Encryption DISABLED (branding): no XOR, and the HMAC key degenerates to
//! the deterministic all-zero-key form (EFS1 parity), so unencrypted volumes
//! still mount across reboots.
//!
//! HIPAA §164.312(a)(2)(iv) – Encryption of ePHI at rest.
//! NIST SP 800-111 – Guide to Storage Encryption Technologies.

#![allow(dead_code)]

#[cfg(any(feature = "blk-tf-sdmmc", test))]
use crate::drivers::blk_dwmmc;
use crate::drivers::blk_virtio;
use crate::kernel::efs2_siv;
use alloc::vec::Vec;

// EFS2 salvage decisions (pure leaf, 2026-11-27, PRODUCTION_READINESS
// blocker 9).  A child of `fs` by `#[path]` (resolved next to this file in
// the kernel and in every host crate that mounts fs.rs) so the host crates
// that already mount the real fs.rs need no new shim.
#[path = "efs2_salvage.rs"]
pub mod salvage_rules;
// EFS2 scanner / correction decisions (pure leaf, 2026-12-18): `fs check`,
// `fs repair`.  Same `#[path]` arrangement as the salvage leaf.
#[path = "efs2_check.rs"]
pub mod check_rules;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

// ─── Block-level Filesystem Encryption (ChaCha20) ───────────────────────────
//
// Identical scheme to EFS1 (length-preserving XOR keystream per 512-byte
// sector, self-inverse) with new nonce domains and key labels.  RESIDUAL
// RISK unchanged from EFS1 (2026-08-05): data sectors carry no per-sector
// tag — a storage attacker can flip data bits with predictable plaintext
// effect (malleability).  The metadata plane (every log record + the
// superblock) is HMAC-SHA256 tagged, so the map to every file is covered —
// against corruption and against forgery or relocation within the volume by
// someone WITHOUT the key (2026-11-27: v6 records are bound to their slot and
// volume id), not against a key holder, and not against truncation of the
// newest records or a whole-image rollback.  On provisioned-hmac images the
// key can be derived from the card itself (seed in the kernel image; SECURITY.md).
//
// HIPAA §164.312(a)(2)(iv) – Encryption of ePHI at rest.
// ─────────────────────────────────────────────────────────────────────────────

/// Filesystem encryption key (256-bit, as eight u32 little-endian words).
struct FsEncryptionState {
    key: UnsafeCell<[u32; 8]>,
    enabled: AtomicBool,
}

// Safety: key is written once at init_encryption() before any I/O and only read afterwards; enabled is atomic.
unsafe impl Sync for FsEncryptionState {}

static FS_CRYPTO: FsEncryptionState = FsEncryptionState {
    key: UnsafeCell::new([0u32; 8]),
    enabled: AtomicBool::new(false),
};

/// HMAC key for superblock + log records.  Set once in `init()`.
struct FsHmacState {
    key: UnsafeCell<[u8; 32]>,
}

// Safety: key is written once at init_hmac_key() before any I/O and only read afterwards.
unsafe impl Sync for FsHmacState {}

static FS_HMAC: FsHmacState = FsHmacState {
    key: UnsafeCell::new([0u8; 32]),
};

/// Domain-separation nonce so the FS keystream is independent of any other
/// `ChaCha20` usage in the kernel.  ASCII "`EFS2Data`" / "`EFS2Meta`" — metadata
/// MUST NOT share the data keystream (two-time pad, same lesson as EFS1's
/// `FS_META` split).
const DATA_NONCE: u64 = 0x4546_5332_4461_7461;
// "EFS2Meta" (v5 metadata) lives in the derivation leaf since 2026-11-26:
// `efs2_siv::V5_META_NONCE`, reached only through `meta_crypt`.
const FS_KEY_DERIVATION_LABEL: &[u8] = b"nexusai-efs2-key-v1";
const FS_HMAC_DERIVATION_LABEL: &[u8] = b"nexusai-efs2-hmac-v1";

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
enum FsKeyPersistenceMode {
    Disabled = 0,
    EphemeralRandom = 1,
    ProvisionedHmac = 2,
    ProvisionedHmacMissingSeed = 3,
}

static FS_KEY_PERSISTENCE_MODE: AtomicU8 = AtomicU8::new(FsKeyPersistenceMode::Disabled as u8);

fn configured_key_persistence_mode() -> FsKeyPersistenceMode {
    // `device-seed` (2026-12-21) is provisioned-hmac with the seed read
    // from the card instead of the image (`key_hierarchy::load_device_seed`).
    if matches!(
        crate::kernel::branding::FS_KEY_PERSISTENCE_STRATEGY,
        "provisioned-hmac" | "device-seed"
    ) {
        FsKeyPersistenceMode::ProvisionedHmac
    } else {
        FsKeyPersistenceMode::EphemeralRandom
    }
}

/// Returns `true` if any byte in the 32-byte key material is non-zero.
///
/// Mirrors `security::material_nonzero`.  Used here to detect an
/// unseeded CSPRNG that would silently leave the FS encryption key at its
/// static-zero initial state — which is strictly worse than disabling
/// encryption, since the deterministic keystream would still be applied to
/// every block on disk.
fn key_bytes_nonzero(material: &[u8]) -> bool {
    // Constant-time fold so timing cannot be used to short-circuit.
    material.iter().fold(0u8, |acc, &b| acc | b) != 0
}

/// Initialize filesystem block encryption.
///
/// Generates a fresh 256-bit key from the kernel CSPRNG, or derives a stable
/// per-device key from a provisioned root secret.  Must be called *after*
/// `rng::init_entropy()` so the CSPRNG is seeded.
///
/// Fails closed: returns `Err` if the RNG returned an all-zero key (CSPRNG
/// not yet seeded) or if the configured `provisioned-hmac` strategy lacks
/// the required seed material.  Boot must abort rather than silently encrypt
/// every block with a deterministic keystream (HIPAA §164.312(a)(2)(iv)).
pub fn init_encryption() -> Result<(), &'static str> {
    // Safety: init-time single-threaded write of the FS key cell (before any block I/O can run).
    let key = unsafe { &mut *FS_CRYPTO.key.get() };
    // Safety: same init-time cell; the 32-byte u8 view covers exactly the eight u32 words.
    let key_bytes = unsafe { core::slice::from_raw_parts_mut(key.as_mut_ptr().cast::<u8>(), 32) };

    let active_mode = if configured_key_persistence_mode() == FsKeyPersistenceMode::ProvisionedHmac
    {
        // Strategy requires a provisioned root seed.  If absent, fail
        // closed rather than silently degrading to ephemeral random — a
        // misconfiguration must be visible at boot, not papered over.
        if crate::kernel::key_hierarchy::root_key_source()
            != crate::kernel::key_hierarchy::RootKeySource::ProvisionedSeed
        {
            return Err("fs: provisioned-hmac key persistence requires a provisioned seed");
        }
        let derived = crate::kernel::key_hierarchy::derive_key_32(FS_KEY_DERIVATION_LABEL);
        if !key_bytes_nonzero(&derived) {
            return Err("fs: derived key is all zero");
        }
        key_bytes.copy_from_slice(&derived);
        FsKeyPersistenceMode::ProvisionedHmac
    } else {
        // ENT (2026-09-29, security-crypto-trust-05): a per-boot volume
        // key is long-term material — refuse it unless the entropy
        // policy passes (POST, health, hardware source in HIPAA halt mode).
        if let Err(e) = crate::kernel::rng::try_getrandom(key_bytes) {
            for b in key_bytes.iter_mut() {
                *b = 0;
            }
            return Err(e.as_str());
        }
        // Detect an unseeded CSPRNG returning all zeros.  An all-zero key
        // would still pass `enabled = true` and produce a deterministic
        // keystream — strictly worse than disabling encryption.
        if !key_bytes_nonzero(key_bytes) {
            // Wipe the buffer to avoid leaving a known-zero key around.
            for b in key_bytes.iter_mut() {
                *b = 0;
            }
            return Err("fs: rng returned zero key (CSPRNG unseeded?)");
        }
        FsKeyPersistenceMode::EphemeralRandom
    };

    FS_KEY_PERSISTENCE_MODE.store(active_mode as u8, Ordering::Release);
    // Only enable AFTER the key has been validated as non-zero.
    FS_CRYPTO.enabled.store(true, Ordering::Release);
    Ok(())
}

/// Returns `true` if filesystem encryption is active.
pub fn is_encrypted() -> bool {
    FS_CRYPTO.enabled.load(Ordering::Acquire)
}

fn key_persistence_mode() -> FsKeyPersistenceMode {
    match FS_KEY_PERSISTENCE_MODE.load(Ordering::Acquire) {
        1 => FsKeyPersistenceMode::EphemeralRandom,
        2 => FsKeyPersistenceMode::ProvisionedHmac,
        3 => FsKeyPersistenceMode::ProvisionedHmacMissingSeed,
        _ => FsKeyPersistenceMode::Disabled,
    }
}

/// Will a file written now still open after a restart?  Needs the volume of
/// the medium (not the RAM stand-in, nor one that waits for a restart after
/// `format fs`) under a key that the next boot has too.
pub fn files_survive_restart() -> bool {
    key_persistence_mode() == FsKeyPersistenceMode::ProvisionedHmac
        && persist_state() == crate::kernel::persistence_policy::PersistState::Persistent
}

/// Files kept by an earlier boot may exist but cannot be seen: their volume
/// did not mount.  False under a key that changes at every boot, which never
/// kept any.
pub fn kept_files_out_of_reach() -> bool {
    matches!(
        key_persistence_mode(),
        FsKeyPersistenceMode::ProvisionedHmac | FsKeyPersistenceMode::ProvisionedHmacMissingSeed
    ) && persist_state() == crate::kernel::persistence_policy::PersistState::Degraded
}

pub fn key_persistence_mode_label() -> &'static str {
    match key_persistence_mode() {
        FsKeyPersistenceMode::ProvisionedHmac => "provisioned-hmac",
        FsKeyPersistenceMode::ProvisionedHmacMissingSeed => {
            "degraded-ephemeral-random-missing-seed"
        }
        FsKeyPersistenceMode::EphemeralRandom => "ephemeral-random",
        FsKeyPersistenceMode::Disabled => "disabled",
    }
}

pub fn key_persistence_boot_note() -> &'static str {
    match key_persistence_mode() {
        FsKeyPersistenceMode::ProvisionedHmac => "nexusai: fs key persistence provisioned-hmac",
        FsKeyPersistenceMode::ProvisionedHmacMissingSeed => {
            "nexusai: fs key persistence degraded to ephemeral-random (missing provisioning seed)"
        }
        FsKeyPersistenceMode::EphemeralRandom => "nexusai: fs key persistence ephemeral-random",
        FsKeyPersistenceMode::Disabled => "nexusai: fs key persistence disabled",
    }
}

/// Compute the HMAC key once at init.  Encryption on: derived from the key
/// hierarchy under the efs2 label (provisioned seed → stable across boots).
/// Encryption off: the EFS1-parity deterministic form (sha256 of label +
/// zero key) so unencrypted volumes keep mounting across reboots — the tag
/// then catches corruption/torn writes, not keyed forgery (documented
/// accepted risk; integrity without a key is impossible by definition).
fn init_hmac_key() {
    // Safety: init-time single-threaded write of the HMAC key cell (before any block I/O).
    let key = unsafe { &mut *FS_HMAC.key.get() };
    if is_encrypted() {
        *key = crate::kernel::key_hierarchy::derive_key_32(FS_HMAC_DERIVATION_LABEL);
    } else {
        let mut material = [0u8; 24 + 32];
        let label = FS_HMAC_DERIVATION_LABEL;
        material[..label.len()].copy_from_slice(label);
        *key = crate::kernel::crypto::sha256(&material[..24 + 32]);
    }
}

fn hmac_tag(data: &[u8]) -> [u8; 32] {
    // Safety: HMAC key cell is read-only after init_hmac_key(); block I/O is serialized through the FS singleton.
    let key = unsafe { &*FS_HMAC.key.get() };
    crate::kernel::crypto::hmac_sha256(key, data)
}

/// XOR `buf` (whole sectors) with the keystream for `nonce`-domain sector
/// index `first_index`.  Self-inverse.  No-op when encryption is disabled.
fn crypt_sectors(nonce: u64, first_index: u64, buf: &mut [u8]) {
    if !FS_CRYPTO.enabled.load(Ordering::Acquire) {
        return;
    }
    // Safety: FS key cell is read-only after init_encryption(); crypt_sectors runs inside the serialized FS singleton path.
    let key = unsafe { &*FS_CRYPTO.key.get() };

    // Enable DIT for constant-time crypto behaviour.
    crate::kernel::cpufeatures::enable_dit();

    let mut ks = [0u32; 16]; // 64 bytes
    for (sector_off, sector) in buf.chunks_exact_mut(SECTOR).enumerate() {
        let base_counter = (first_index + sector_off as u64).saturating_mul(8);
        for chunk in 0..8usize {
            crate::kernel::rng::chacha20_block(key, base_counter + chunk as u64, nonce, &mut ks);
            // Safety: ks is a live 64-byte stack buffer; the chacha20_block FFI writes exactly 64 bytes.
            let ks_bytes = unsafe { core::slice::from_raw_parts(ks.as_ptr().cast::<u8>(), 64) };
            let start = chunk * 64;
            for i in 0..64 {
                sector[start + i] ^= ks_bytes[i];
            }
        }
    }

    crate::kernel::cpufeatures::disable_dit();
}

/// One `ChaCha20` block of the FS key (`counter`, `nonce`), as bytes.
fn chacha_block_bytes(counter: u64, nonce: u64) -> [u8; 64] {
    // Safety: FS key cell is read-only after init_encryption(); runs inside the serialized FS singleton path.
    let key = unsafe { &*FS_CRYPTO.key.get() };
    let mut ks = [0u32; 16];
    crate::kernel::rng::chacha20_block(key, counter, nonce, &mut ks);
    let mut out = [0u8; 64];
    for (i, w) in ks.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

/// v6 metadata stream (`efs2_siv`): XOR `buf` with the SIV keystream of
/// `tag` in `domain`.  No-op when encryption is disabled, like
/// `crypt_sectors`.
fn siv_crypt(domain: u8, tag: &[u8; 32], buf: &mut [u8]) {
    meta_crypt(efs2_siv::MetaStream::V6 { domain, tag }, buf);
}

/// Every metadata en/decryption, either format (2026-11-26, R1): one code
/// path through the derivation leaf, the formula chosen by `stream`.  V5 is
/// byte-identical to the pre-v6 `crypt_sectors(META_NONCE, first_index, ..)`
/// and is used to read v5 and — only while the v6 migration is deferred by
/// OTA probation — to write it.  No-op when encryption is disabled.
fn meta_crypt(stream: efs2_siv::MetaStream<'_>, buf: &mut [u8]) {
    if !FS_CRYPTO.enabled.load(Ordering::Acquire) {
        return;
    }
    crate::kernel::cpufeatures::enable_dit();
    let ok = efs2_siv::xor_meta(stream, buf, chacha_block_bytes);
    crate::kernel::cpufeatures::disable_dit();
    debug_assert!(ok);
}

/// The v5 metadata stream at `first_index` (superblock 0, slot s -> 1 + s).
fn v5_crypt(first_index: u64, buf: &mut [u8]) {
    meta_crypt(efs2_siv::MetaStream::V5 { first_index }, buf);
}

/// The v5 keystream bytes 0..8 (`META_NONCE`, counter 0) that both formats
/// put over the superblock's magic + version (see the v6 layout note).
fn v5_prefix_keystream() -> [u8; 8] {
    let mut out = [0u8; 8];
    v5_crypt(0, &mut out);
    out
}

/// v6 SIV tag: `HMAC(hmac_key`, label || a || b).  The assembled input holds
/// plaintext metadata (names, inline file bytes): zeroized before it is
/// freed (crypto review M-6, 2026-11-27).
fn mac6(label: &[u8], a: &[u8], b: &[u8]) -> [u8; 32] {
    use zeroize::Zeroize;
    let mut m = Vec::with_capacity(label.len() + a.len() + b.len());
    m.extend_from_slice(label);
    m.extend_from_slice(a);
    m.extend_from_slice(b);
    let tag = hmac_tag(&m);
    m.zeroize();
    tag
}

/// The bound part of a v6 record's MAC input (crypto review I-2,
/// 2026-11-27): volume id || slot (u32 LE).  A record therefore verifies
/// only in the slot it was written to and only in the volume it was written
/// for — never moved, duplicated into another slot, or copied in from
/// another card under the same (fleet) key.
fn record_binding(volume_id: &[u8; VOLUME_ID_LEN], slot: u32) -> [u8; VOLUME_ID_LEN + 4] {
    let mut b = [0u8; VOLUME_ID_LEN + 4];
    b[..VOLUME_ID_LEN].copy_from_slice(volume_id);
    b[VOLUME_ID_LEN..].copy_from_slice(&slot.to_le_bytes());
    b
}

/// Constant-time 32-byte comparison for HMAC tags.  A data-dependent
/// early-out would leak the match prefix length to an attacker probing via
/// load timing.
fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

// ---------------------------------------------------------------------------
// Geometry constants
// ---------------------------------------------------------------------------

const SECTOR: usize = 512;
/// Superblock size: 4 KiB = 8 sectors at the region base.
const SB_SECTORS: u64 = 8;
const SUPERBLOCK_BYTES: usize = 4096;
/// One log record: 4 KiB = 8 sectors.
const RECORD_SECTORS: u64 = 8;
const RECORD_BYTES: usize = 4096;
/// Log reservation ceiling (128 MiB).  Smaller regions get region/4 so the
/// data area always keeps the majority.
const LOG_SECTORS_MAX: u64 = 262_144;
/// Smallest mountable region: superblock + 1024 records + 16 extent units
/// (~5 MiB).  Below this the volume is useless.
const MIN_REGION_SECTORS: u64 = SB_SECTORS + 1024 * RECORD_SECTORS + 16 * EXTENT_UNIT as u64;

/// Extent allocation unit: 64 KiB = 128 sectors.  64 KiB (not bigfs's
/// 1 MiB) so medium files (100 KiB configs, AI blobs) waste < 64 KiB while
/// sequential writes merge into single extents.
const EXTENT_UNIT: usize = 128;
const EXTENT_UNIT_U32: u32 = 128;

/// File/dir cap (inode table slots).  Raised from EFS1's 512: the log has
/// room for far more creates and whole-device media workflows accumulate
/// recordings.
const MAX_FILES: usize = 4096;
/// Dirent cap (hard links share inodes, so dirents > inodes).
const MAX_DIRENTS: usize = 8192;

/// Public so console path-completion buffers can size themselves off the
/// same limit the dirent array uses (cli.rs shell tab completion).
pub const MAX_NAME_LEN: usize = 32;
pub const MAX_PATH_LEN: usize = 192;

/// Region base on the RK3588 boot microSD (default 4 GiB) — above every blob
/// the image builder places (bootloaders 0..8 MiB, kernel A @8 MiB, B @40
/// MiB, LLM @128 MiB, TTS @1 GiB, planner @3 GiB).  Absorbs the old bigfs
/// region at 5 GiB.  MUST stay in sync with the Makefile blob-placement
/// guards.
///
/// Build-time override via `NEXUSAI_FS_SD_BASE_LBA` (2026-11-06, MoE): the
/// 4.33 GB OLMoE pack at the default LLM LBA (128 MiB) runs past the 4 GiB
/// default base, so `image-orangepi-5b-moe` raises the FS region to 5 GiB
/// (LBA 10485760).  Boards that never heard of the override keep 4 GiB.
#[cfg(any(feature = "blk-tf-sdmmc", test))]
pub(crate) const FS_SD_BASE_LBA: u64 = match option_env!("NEXUSAI_FS_SD_BASE_LBA") {
    Some(s) => match parse_lba_const(s) {
        Some(v) => v,
        None => 8_388_608,
    },
    None => 8_388_608,
};

/// Const-context decimal parse for the `NEXUSAI_FS_SD_BASE_LBA` override;
/// rejects empty/non-digit/overflowing input (→ default).
#[cfg(any(feature = "blk-tf-sdmmc", test))]
const fn parse_lba_const(s: &str) -> Option<u64> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 19 {
        return None;
    }
    let mut v: u64 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if !b.is_ascii_digit() {
            return None;
        }
        v = match v.checked_mul(10) {
            Some(x) => match x.checked_add((b - b'0') as u64) {
                Some(y) => y,
                None => return None,
            },
            None => return None,
        };
        i += 1;
    }
    Some(v)
}
/// The flash tool wipes the card tail; keep the FS region clear of it.
#[cfg(any(feature = "blk-tf-sdmmc", test))]
const SD_TAIL_GUARD_SECTORS: u64 = 8192; // 4 MiB

/// In-RAM device geometry for the Ram/PersistentStub backends (no-backend
/// boots keep a volatile volume, same as EFS1's 16 MiB RAM disk).
const RAM_SECTORS: usize = 32768; // 16 MiB

// ---------------------------------------------------------------------------
// Record format (4 KiB)
// ---------------------------------------------------------------------------

const SB_MAGIC: [u8; 4] = *b"EFS2";
const REC_MAGIC: [u8; 4] = *b"EFR2";
/// v5 (2026-08-31): EFS2 replaces EFS1 (v4, fixed-region whole-metadata
/// HMAC).  v5 magic mismatch → fresh format; no data migration.
/// v6 (2026-11-26, owner decision 1): metadata keystream unique per write
/// (SIV, `efs2_siv`) — fixes P-1, the v5 two-time pad over superblock and
/// log records.  A v5 volume mounts with the v5 formula and is migrated IN
/// PLACE (`migrate_to_v6`), never reformatted; this kernel never writes v5.
const FS_STATE_VERSION: u8 = 6;
/// The format this kernel can still READ (and migrates from).
const FS_STATE_VERSION_V5: u8 = 5;

const REC_CREATE_FILE: u8 = 1;
const REC_CREATE_DIR: u8 = 2;
const REC_WRITE_INLINE: u8 = 3;
const REC_EXTEND: u8 = 4;
const REC_TRUNCATE: u8 = 5;
const REC_CHMOD: u8 = 6;
const REC_RENAME: u8 = 7;
const REC_LINK: u8 = 8;
const REC_UNLINK: u8 = 9;

/// EXTEND flag: the payload extents REPLACE the file's list (fresh write /
/// rewrite).  Clear = append (growth checkpoints).
const EXT_FULL: u8 = 1;

// Record field offsets.  Header is 71 bytes; payload follows.
const R_VERSION: usize = 4;
const R_TYPE: usize = 5;
const R_FLAGS: usize = 6;
const R_SEQ: usize = 8;
const R_GENERATION: usize = 16;
const R_INODE: usize = 20;
const R_PARENT: usize = 22;
const R_NAME_LEN: usize = 24;
const R_NAME: usize = 25;
const R_SIZE: usize = 57;
const R_MODE: usize = 65;
const R_INLINE_LEN: usize = 67;
const R_EXT_COUNT: usize = 69;
const R_PAYLOAD: usize = 71;
/// RENAME payload: `new_parent` u16 @71, `new_name_len` u8 @73, `new_name`[32] @74.
const R_NEW_PARENT: usize = 71;
const R_NEW_NAME_LEN: usize = 73;
const R_NEW_NAME: usize = 74;

/// Inline content cap: files ≤ this live entirely in their log record and
/// never touch the extent area.
const INLINE_MAX: usize = RECORD_BYTES - R_PAYLOAD - 32;
/// Extents per record: (start u32 + len u32) = 8 bytes each.
const MAX_RECORD_EXTENTS: usize = INLINE_MAX / 8; // 499
/// Modification time (2026-12-22): Unix seconds, u32 LE, in the last four
/// bytes of a v6 record body; 0 = no date known.  Those bytes were always
/// zero padding under the record's MAC and no reader looked at them, so an
/// older v6 log reads as "no date" and an older v6 kernel (A/B fallback)
/// still replays a log written here.  No format version change.
const R_MTIME: usize = REC6_BODY_LEN - 4;
/// What this kernel WRITES into one record, so the date always has room.
/// The larger read limits above stay: older volumes hold such records, and
/// one of them carried through a checkpoint has no room for a date.
const INLINE_WRITE_MAX: usize = R_MTIME - R_PAYLOAD; // 3989
const RECORD_EXTENTS_WRITE_MAX: usize = INLINE_WRITE_MAX / 8; // 498

// ---------------------------------------------------------------------------
// Errors and public types (UNCHANGED from EFS1 — API compatibility)
// ---------------------------------------------------------------------------

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum NodeType {
    File = 0,
    Directory = 1,
}

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum FsError {
    NotInitialized = 0,
    InvalidInode = 1,
    NotDirectory = 2,
    AlreadyExists = 3,
    NameTooLong = 4,
    NoInodeSpace = 5,
    NoDirentSpace = 6,
    NoBlockSpace = 7,
    FileTooLarge = 8,
    NotFile = 9,
    BufferTooSmall = 10,
    Corrupted = 11,
    NotFound = 12,
    NotEmpty = 13,
    InvalidPath = 14,
    OutOfRange = 15,
    UnsupportedBackend = 16,
}

/// Stable short name for diagnostics (CLI prints this on fs failures).
pub fn fs_error_name(e: FsError) -> &'static str {
    match e {
        FsError::NotInitialized => "not-initialized",
        FsError::InvalidInode => "invalid-inode",
        FsError::NotDirectory => "not-directory",
        FsError::AlreadyExists => "already-exists",
        FsError::NameTooLong => "name-too-long",
        FsError::NoInodeSpace => "no-inode-space",
        FsError::NoDirentSpace => "no-dirent-space",
        FsError::NoBlockSpace => "no-block-space",
        FsError::FileTooLarge => "file-too-large",
        FsError::NotFile => "not-file",
        FsError::BufferTooSmall => "buffer-too-small",
        FsError::Corrupted => "corrupted",
        FsError::NotFound => "not-found",
        FsError::NotEmpty => "not-empty",
        FsError::InvalidPath => "invalid-path",
        FsError::OutOfRange => "out-of-range",
        FsError::UnsupportedBackend => "unsupported-backend",
    }
}

/// Where a mount of the persistent region failed (N-2, 2026-11-26).
/// `NoVolume` is the one benign stage: the superblock magic did not decrypt,
/// which is what a blank device AND a volume sealed under another key (the
/// default per-boot random FS key) both look like — the format that follows
/// destroys nothing readable.  Every other stage means a volume WAS there
/// (magic decrypted under this key) and the format that follows destroys it.
#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum MountStage {
    /// The superblock sector could not be read.
    SuperblockRead,
    /// No EFS2 superblock under this key (blank device or other key).
    NoVolume,
    /// Magic decrypted, but the stored geometry does not fit the device or
    /// contradicts the sizing formula.
    SuperblockGeometry,
    /// Magic decrypted, but the superblock HMAC does not verify.
    SuperblockTag,
    /// The superblock verified, the log replay or the replayed-state
    /// validation rejected the metadata.
    LogReplay,
    /// Magic decrypted, but the volume says it is a NEWER on-disk format
    /// than this kernel knows (2026-11-26, owner decision 2): an A/B
    /// fallback to an older kernel must never format a newer volume.
    NewerVersion,
    /// The volume mounted, but its in-place v5 -> v6 migration could not
    /// finish (I/O error, no free extent unit for the scratch copy): owner
    /// decision 1 — the volume is left readable, never reformatted.
    Migration,
    /// The superblock says format v5, but the log holds v6 records
    /// (crypto review M-1, 2026-11-27): an old v5 superblock replayed over a
    /// v6 volume (or a pre-c5acdf3f kernel's format of one).  Migrating or
    /// writing v5 would overwrite the v6 records, so the boot degrades.
    V5OverV6,
    /// A v6 superblock without a volume id: written by a kernel between
    /// b5955a1d and 2026-11-27, whose records are not slot/volume bound
    /// (crypto review I-2).  v6 never shipped; such a dev volume is left
    /// untouched and the boot degrades rather than mounting it empty.
    UnboundV6,
    /// degraded-review I-3 (2026-11-27): on a `provisioned-hmac` build (the
    /// key is stable by design) the region is NOT blank — superblock sectors
    /// not all zero and not all 0xFF — yet no EFS2 magic opens under this
    /// key: a volume under another build host's seed, a re-provisioned
    /// image, or a foreign filesystem.  It used to be formatted silently;
    /// now the boot degrades and nothing is written.
    ForeignOrRekeyed,
    /// degraded-review m-6 (2026-11-27): the boot medium itself failed (SD
    /// init, no CSD capacity, card too small): the boot runs on the RAM
    /// store exactly as when an existing volume did not mount — persistence
    /// OFF, OTA delivery refused — but there is no region to format.
    MediumUnavailable,
}

/// Stable short name for the mount stage (boot line, `fs`, audit event).
pub fn mount_stage_name(s: MountStage) -> &'static str {
    match s {
        MountStage::SuperblockRead => "superblock-read",
        MountStage::NoVolume => "no-volume",
        MountStage::SuperblockGeometry => "superblock-geometry",
        MountStage::SuperblockTag => "superblock-hmac",
        MountStage::LogReplay => "log-replay",
        MountStage::NewerVersion => "newer-version",
        MountStage::Migration => "migration",
        MountStage::V5OverV6 => "v5-superblock-over-v6",
        MountStage::UnboundV6 => "v6-pre-binding",
        MountStage::ForeignOrRekeyed => "foreign-or-rekeyed",
        MountStage::MediumUnavailable => "medium-unavailable",
    }
}

/// One failed mount attempt: the stage and the error it returned.
#[derive(Copy, Clone, PartialEq, Eq)]
pub struct MountFailure {
    pub stage: MountStage,
    pub err: FsError,
}

impl MountFailure {
    const fn at(stage: MountStage, err: FsError) -> Self {
        Self { stage, err }
    }

    /// True when the failure is evidence that an EFS2 volume for this key
    /// is on the device: the magic decrypted (efs2-review M-2, 2026-11-26:
    /// a superblock READ error is not such evidence — nothing is known
    /// about the contents, see `blocks_format`).
    pub fn existing_volume(self) -> bool {
        !matches!(
            self.stage,
            MountStage::NoVolume | MountStage::SuperblockRead
        )
    }

    /// Owner decision 2 (2026-11-26): may the kernel format the region
    /// after this failure?  Only when nothing readable under this key was
    /// there (`NoVolume`: a blank device, a foreign filesystem, or a volume
    /// sealed under another key — the per-boot random key makes every
    /// previous boot's volume look like this BY DESIGN).  An existing
    /// volume that fails to mount, and a device whose superblock cannot
    /// even be read (M-2), are never formatted: the boot degrades to the
    /// in-RAM store instead.  efs2-review M-1 stays open by construction: a
    /// volume whose four magic bytes are destroyed is indistinguishable
    /// from a blank device and is still formatted.
    pub fn blocks_format(self) -> bool {
        self.stage != MountStage::NoVolume
    }
}

/// What the last `select_storage_backend` did to the volume (N-2,
/// 2026-11-26).  A format that destroyed an existing volume used to print
/// nothing, so the audit chain, certificate state and monotonic counter
/// vanished without a trace.  Owner decision 2 (2026-11-26, "never destroy
/// what the user depends on to fix our own bug"): a failed mount of an
/// existing volume no longer formats at all — the boot DEGRADES to the
/// in-RAM store (`Degraded`) and the volume is left untouched until the
/// operator decides at the local console (`format fs CONFIRM`) or removes
/// the card for recovery.  main.rs reads this to print one unconditional
/// UART line and to write an audit row once the chain is up; the bare `fs`
/// verb, `svc status` and the console prompt show it for the whole boot.
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum MountOutcome {
    /// No persistent backend selected yet.
    NotAttempted,
    /// RAM / persistent-stub volume: formatted every boot by design.
    Volatile,
    /// An existing volume mounted.
    Mounted,
    /// An existing volume mounted, but its last log-wrap checkpoint never
    /// finished (power cut / kill inside it): files written before that
    /// wrap may be missing from the mounted tree.
    MountedIncompleteCheckpoint,
    /// The last log-wrap checkpoint was cut right after its opening
    /// superblock, before any record: the previous generation's log was
    /// still whole on disk and is what mounted (efs2-review I-3,
    /// 2026-11-26).  Only the operation that triggered the wrap is lost.
    RecoveredPreviousGeneration,
    /// Nothing readable was there (blank device or another key): formatted.
    FormattedBlank,
    /// The device holds an existing volume (or cannot be read) and it did
    /// NOT mount: persistence is OFF for this boot, the files live in the
    /// in-RAM store and are lost at power-off, and nothing writes to the
    /// volume's region until the operator resolves it (owner decision 2,
    /// 2026-11-26).
    Degraded(MountFailure),
    /// The operator resolved a degraded boot with `format fs CONFIRM` at
    /// the local console: the volume was formatted and is in use again.
    FormattedByOperator,
}

/// Where the degraded boot's volume is, so the operator's `format fs
/// CONFIRM` formats exactly the region a blank-device boot would have used
/// (owner decision 2, 2026-11-26).
#[derive(Copy, Clone)]
struct DegradedTarget {
    kind: StorageBackendKind,
    base: u64,
    sectors: u64,
    failure: MountFailure,
    /// The failed volume's unacknowledged report bits when its superblock
    /// was read (`SB_FLAG_REPORT_*`), for the operator-format audit row
    /// (degraded-review I-1, 2026-11-27).
    report_bits: u8,
}

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum StorageBackendKind {
    Ram = 0,
    PersistentStub = 1,
    VirtioBlk = 2,
    /// Persistent backend on the RK3588 boot microSD via the DWMMC
    /// controller (`blk_dwmmc`).  The EFS2 region starts at
    /// `FS_SD_BASE_LBA` (4 GiB) and runs to CSD capacity minus the 4 MiB
    /// tail guard.  Mount is REFUSED when the CSD is undecoded (capacity
    /// unknown) — never guess a region size that could overrun the card.
    #[cfg(any(feature = "blk-tf-sdmmc", test))]
    DwmmcSd = 3,
}

#[derive(Copy, Clone)]
pub struct DirListEntry {
    pub inode_id: u16,
    pub node_type: NodeType,
    pub name_len: u8,
    pub name: [u8; MAX_NAME_LEN],
    /// Unix permission bits (0o755 dirs / 0o644 files).
    pub mode: u16,
    /// File size in bytes (0 for directories).
    pub size: u64,
    /// Last content change, Unix seconds; 0 = no date known (written while
    /// the clock was not set, or by a kernel older than 2026-12-22).
    pub mtime_unix: u32,
}

pub struct AiChunkWrite<'a> {
    pub offset: usize,
    pub data: &'a [u8],
}

impl DirListEntry {
    pub const fn empty() -> Self {
        Self {
            inode_id: 0,
            node_type: NodeType::File,
            name_len: 0,
            name: [0; MAX_NAME_LEN],
            mode: 0,
            size: 0,
            mtime_unix: 0,
        }
    }
}

// ---------------------------------------------------------------------------
// Name / path validation (verbatim from EFS1 — security behavior unchanged)
// ---------------------------------------------------------------------------

fn validate_component(name: &str) -> Result<(), FsError> {
    // Reject control bytes (< 0x20), DEL (0x7F), and backslash (0x5C).  A
    // filename containing NUL or other control bytes can be silently truncated
    // when later treated as a C string (audit log, FFI, GUI), enabling log
    // spoofing and PHI confusion attacks.
    for &b in name.as_bytes() {
        if b < 0x20 || b == 0x7F || b == b'\\' {
            return Err(FsError::InvalidPath);
        }
    }
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(FsError::NameTooLong);
    }
    if name == "." || name == ".." || name.as_bytes().contains(&b'/') {
        return Err(FsError::InvalidPath);
    }
    Ok(())
}

fn normalize_path_internal(path: &str, out: &mut [u8; MAX_PATH_LEN]) -> Result<usize, FsError> {
    if !path.starts_with('/') {
        return Err(FsError::InvalidPath);
    }

    // Pre-scan: reject any control byte, DEL, or backslash anywhere in the
    // path before component splitting.  The forward-slash separator (0x2F) is
    // above the control-byte band, so it is unaffected.
    for &b in path.as_bytes() {
        if b < 0x20 || b == 0x7F || b == b'\\' {
            return Err(FsError::InvalidPath);
        }
    }

    let mut len = 1usize;
    out[0] = b'/';

    for component in path.split('/').filter(|part| !part.is_empty()) {
        validate_component(component)?;

        let comp = component.as_bytes();
        let required = if len == 1 { comp.len() } else { comp.len() + 1 };
        if len + required > out.len() {
            return Err(FsError::InvalidPath);
        }

        if len > 1 {
            out[len] = b'/';
            len += 1;
        }
        out[len..len + comp.len()].copy_from_slice(comp);
        len += comp.len();
    }

    Ok(len)
}

fn split_parent_name(path: &str) -> Result<(&str, &str), FsError> {
    if !path.starts_with('/') || path.len() < 2 || path.ends_with('/') {
        return Err(FsError::InvalidPath);
    }
    let Some(index) = path.rfind('/') else {
        return Err(FsError::InvalidPath);
    };

    let name = &path[index + 1..];
    validate_component(name)?;

    let parent = if index == 0 { "/" } else { &path[..index] };
    Ok((parent, name))
}

// ---------------------------------------------------------------------------
// In-RAM state
// ---------------------------------------------------------------------------

/// One contiguous run of the data area, in data-area-relative sectors.
/// u32 suffices: a 128 GiB card is 251M sectors < 2^32.
#[derive(Copy, Clone)]
struct Extent {
    start: u32,
    len: u32,
}

/// Wall time for a record written now; 0 while the clock is not set (the
/// kernel never invents a date, contract C-TIME).
fn record_time() -> u32 {
    #[cfg(not(test))]
    let now = crate::kernel::wallclock::now_unix_secs().unwrap_or(0);
    #[cfg(test)]
    let now = TEST_UNIX_SECS.load(core::sync::atomic::Ordering::Relaxed);
    u32::try_from(now).unwrap_or(0)
}

/// Host tests: the wall clock `record_time` sees (0 = not set).
#[cfg(test)]
pub(crate) static TEST_UNIX_SECS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

struct Inode {
    used: bool,
    node_type: NodeType,
    link_count: u8, // hard-link reference count (1 = normal, 0 = unallocated)
    mode: u16,      // Unix permission bits, e.g. 0o644 / 0o755
    size: u64,
    /// Last content change, Unix seconds, 0 = unknown (`R_MTIME`).  Rename,
    /// link and chmod leave it alone.  A directory keeps its creation date.
    mtime_unix: u32,
    /// Some = content lives inline in the log (≤ `INLINE_MAX` bytes); the file
    /// never touches the extent area.  None = extent-backed.
    inline_data: Option<Vec<u8>>,
    extents: Vec<Extent>,
    /// Extents covered by already-written EXTEND records (checkpoint
    /// accounting for the ADD path; replay sets it to `extents.len()`).
    logged_extents: usize,
}

impl Inode {
    fn empty() -> Self {
        Self {
            used: false,
            node_type: NodeType::File,
            link_count: 0,
            mode: 0,
            size: 0,
            mtime_unix: 0,
            inline_data: None,
            extents: Vec::new(),
            logged_extents: 0,
        }
    }
}

impl Clone for Inode {
    fn clone(&self) -> Self {
        Self {
            used: self.used,
            node_type: self.node_type,
            link_count: self.link_count,
            mode: self.mode,
            size: self.size,
            mtime_unix: self.mtime_unix,
            inline_data: self.inline_data.clone(),
            extents: self.extents.clone(),
            logged_extents: self.logged_extents,
        }
    }
}

#[derive(Clone)]
struct DirEntry {
    used: bool,
    parent_inode: u16,
    child_inode: u16,
    name_len: u8,
    name: [u8; MAX_NAME_LEN],
}

impl DirEntry {
    fn empty() -> Self {
        Self {
            used: false,
            parent_inode: 0,
            child_inode: 0,
            name_len: 0,
            name: [0; MAX_NAME_LEN],
        }
    }
}

/// In-RAM device for the Ram/PersistentStub backends — same 16 MiB sizing
/// EFS1's `RamBlockDevice` had.  Runs the full EFS2 logic (superblock, log,
/// extents) so the volatile path exercises exactly the persistent code.
struct RamDisk {
    inner: UnsafeCell<[u8; RAM_SECTORS * SECTOR]>,
}

// Safety: RAM_DISK is only reached through the FS singleton's serialized I/O path.
unsafe impl Sync for RamDisk {}

static RAM_DISK: RamDisk = RamDisk {
    inner: UnsafeCell::new([0; RAM_SECTORS * SECTOR]),
};

impl RamDisk {
    fn read(&self, lba: u64, out: &mut [u8]) -> Result<(), ()> {
        let start = usize::try_from(lba).map_err(|_| ())? * SECTOR;
        let end = start.checked_add(out.len()).ok_or(())?;
        if end > RAM_SECTORS * SECTOR {
            return Err(());
        }
        // Safety: FS-singleton serialization; end <= RAM_SECTORS*SECTOR bounds-checked above.
        let disk = unsafe { &*self.inner.get() };
        out.copy_from_slice(&disk[start..end]);
        Ok(())
    }

    fn write(&self, lba: u64, data: &[u8]) -> Result<(), ()> {
        let start = usize::try_from(lba).map_err(|_| ())? * SECTOR;
        let end = start.checked_add(data.len()).ok_or(())?;
        if end > RAM_SECTORS * SECTOR {
            return Err(());
        }
        // Safety: FS-singleton serialization; end <= RAM_SECTORS*SECTOR bounds-checked above.
        let disk = unsafe { &mut *self.inner.get() };
        disk[start..end].copy_from_slice(data);
        Ok(())
    }
}

struct FileSystem {
    backend_kind: StorageBackendKind,
    region_base: u64,
    region_sectors: u64,
    log_records: u32,
    /// Absolute LBA of the data area.
    data_base: u64,
    /// Data area size floored to whole extent units.
    data_sectors: u64,
    generation: u32,
    next_seq: u64,
    inodes: Vec<Inode>,
    dirents: Vec<DirEntry>,
    /// Free runs of the data area, sorted by start, merged.
    free: Vec<Extent>,
    /// Result of the last backend mount (N-2, 2026-11-26; see `MountOutcome`).
    mount_outcome: MountOutcome,
    /// The mounted superblock carried `SB_FLAG_CHECKPOINT_OPEN`.
    checkpoint_open: bool,
    /// Its `SB_CHECKPOINT_RECORDS`.
    checkpoint_records: u32,
    /// This mount fell back to the previous generation (I-3).
    recovered_previous: bool,
    /// Records the last successful replay applied.
    replayed_records: u32,
    /// The last replay found every log slot valid (a full, wrapped log).
    replay_wrapped: bool,
    /// The mount reported an incomplete checkpoint whose superblock flag
    /// is still set on disk; cleared by `acknowledge_mount_report` once the
    /// audit row about it is written (efs2-review M-3).
    flag_clear_pending: bool,
    /// Unacknowledged mount report persisted in the superblock flag byte
    /// (`SB_FLAG_REPORT_*`, efs2-followup-review F-2, 2026-11-26).  Every
    /// superblock write keeps it — the log-wrap checkpoint's included — so
    /// a reset before the audit row exists repeats the report.
    pending_report: u8,
    /// Smallest / largest seq the last replay applied (F-2: completeness of
    /// a cut checkpoint is "its LAST record is present", not a count).
    replay_min_seq: u64,
    replay_max_seq: u64,
    /// Directories found detached from the root at mount (a self-subtree
    /// rename an older kernel allowed) and re-attached under `/lost+found`,
    /// those that could not be, and the first few re-attached inode ids
    /// (F-1/F-4, 2026-11-26).  Ids, never names: names can be PHI and the
    /// boot line that reports them is tee'd to /var/log/console.log.
    reattached: u32,
    still_detached: u32,
    reattached_ids: Vec<u16>,
    /// Entries the last log-wrap checkpoint left out because no path from
    /// the root names them (F-4): reported, never silent.
    checkpoint_dropped: u32,
    /// Persistence is OFF: the device's volume did not mount and was left
    /// untouched; the files live on the RAM store (owner decision 2).
    degraded: Option<DegradedTarget>,
    /// On-disk format of the mounted volume (5 = read with the v5 formula
    /// until migrated; 6).  Owner decision 1, 2026-11-26.
    disk_version: u8,
    /// A v5 -> v6 migration is in progress (superblock flag): log slots
    /// are read under v6, then v5, then from the scratch copy.
    migrating: bool,
    /// Absolute LBA of the migration's one-record scratch copy (a free
    /// extent unit's first 8 sectors), 0 when none.
    scratch_lba: u64,
    /// The superblock's own `(generation, raw flags, checkpoint records)` as
    /// read — what the migration re-writes, unchanged, in v6.
    sb_disk: (u32, u8, u32),
    /// `Some(records)` once this mount migrated the volume to v6.
    migrated_records: Option<u32>,
    /// R1 (2026-11-26): this mount found a v5 volume and LEFT it v5 because
    /// the running image is not confirmed (OTA probation): every write
    /// stays v5 until a later mount on a confirmed boot migrates.
    migration_deferred: Option<V6MigrationGate>,
    /// `(unknown, probation)` deferred-boot counts of a v5 volume
    /// (`SB_DEFER_*`), written back with every v5 superblock.
    defer_counts: (u8, u8),
    /// This mount migrated because `DeferUnknown` reached its bound.
    unknown_bound_reached: bool,
    /// Random per-volume identifier (crypto review I-2, 2026-11-27): drawn
    /// at format, created by the v5 -> v6 migration, stored in the
    /// authenticated v6 superblock and bound into every v6 record's MAC, so a
    /// record from another volume under the same key never verifies here.
    volume_id: [u8; VOLUME_ID_LEN],
    /// The log scrub high-water mark (crypto review I-1, 2026-11-27): `Some(h)`
    /// when superblock sector 1 holds a valid scrub marker saying no log slot
    /// `>= h` was written since the log was last zeroed; `None` when there is
    /// none (the next format then zeroes the whole log).
    scrub_hw: Option<u32>,
    /// efs2 gate review M-3 (2026-11-27): which trial `defer_counts.1`
    /// counts (`SB_DEFER_TRIAL_TAG`; 0 = none).
    defer_trial_tag: u8,
    /// I-2 (2026-11-27): this mount added one to `defer_counts.0`, so
    /// post-mount knowledge of an OTA trial can take it back out.
    unknown_counted: bool,
    /// M-4 (2026-11-27): this mount's deferred-boot count did not land.
    count_write_failed: bool,
    /// M-8 (2026-11-27): the last superblock read on this device said
    /// format 6 or newer (authenticated or not).
    device_seen_v6: bool,
    /// Salvage instance (`fs salvage`, 2026-11-27): a READ-ONLY view of a
    /// volume whose mount failed.  `disk_write` refuses every write of such
    /// an instance (the single device-write choke point, so no path — log
    /// append, checkpoint, superblock flag, migration, scrub — can reach the
    /// damaged device), `replay_log` skips the rule-3 hole refusal (the
    /// committed prefix is what is wanted), and extent data reads refuse
    /// (`read_data_at`: no per-sector tag).  Such an instance lives only in
    /// `SALVAGE_VIEW`, never in `FS` (security review, 2026-11-27).
    salvage: bool,
}

// ---------------------------------------------------------------------------
// Little-endian (de)serialisation helpers — explicit offsets, no padding
// ---------------------------------------------------------------------------

fn put_u16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}
fn put_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}
fn put_u64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}
fn get_u16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}
fn get_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}
fn get_u64(buf: &[u8], off: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&buf[off..off + 8]);
    u64::from_le_bytes(b)
}

// ---------------------------------------------------------------------------
// Backend I/O dispatch
// ---------------------------------------------------------------------------

impl FileSystem {
    fn disk_read(&self, lba: u64, buf: &mut [u8]) -> Result<(), FsError> {
        debug_assert!(buf.len().is_multiple_of(SECTOR) && !buf.is_empty());
        match self.backend_kind {
            StorageBackendKind::Ram | StorageBackendKind::PersistentStub => RAM_DISK
                .read(lba, buf)
                .map_err(|()| FsError::UnsupportedBackend),
            StorageBackendKind::VirtioBlk => {
                let lba = usize::try_from(lba).map_err(|_| FsError::UnsupportedBackend)?;
                blk_virtio::read_blocks(lba, buf).map_err(|()| FsError::UnsupportedBackend)
            }
            #[cfg(any(feature = "blk-tf-sdmmc", test))]
            StorageBackendKind::DwmmcSd => {
                let lba = usize::try_from(lba).map_err(|_| FsError::UnsupportedBackend)?;
                blk_dwmmc::read_blocks(lba, buf).map_err(|()| FsError::UnsupportedBackend)
            }
        }
    }

    fn disk_write(&self, lba: u64, buf: &[u8]) -> Result<(), FsError> {
        debug_assert!(buf.len().is_multiple_of(SECTOR) && !buf.is_empty());
        // `fs salvage` (2026-11-27): a salvage instance never writes, to any
        // backend.  Every device write of EFS2 goes through here, so this one
        // check is the guarantee; the host test counts device writes across
        // status + mount + reads + off and requires zero.
        if self.salvage {
            return Err(FsError::UnsupportedBackend);
        }
        match self.backend_kind {
            StorageBackendKind::Ram | StorageBackendKind::PersistentStub => RAM_DISK
                .write(lba, buf)
                .map_err(|()| FsError::UnsupportedBackend),
            StorageBackendKind::VirtioBlk => {
                let lba = usize::try_from(lba).map_err(|_| FsError::UnsupportedBackend)?;
                blk_virtio::write_blocks(lba, buf).map_err(|()| FsError::UnsupportedBackend)
            }
            #[cfg(any(feature = "blk-tf-sdmmc", test))]
            StorageBackendKind::DwmmcSd => {
                let lba = usize::try_from(lba).map_err(|_| FsError::UnsupportedBackend)?;
                // [u8; 512] has alignment 1, so re-slicing a byte slice as
                // sector-array elements is sound without copying.
                let blocks = unsafe {
                    core::slice::from_raw_parts(
                        buf.as_ptr().cast::<[u8; SECTOR]>(),
                        buf.len() / SECTOR,
                    )
                };
                blk_dwmmc::write_blocks(lba, blocks).map_err(|()| FsError::UnsupportedBackend)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Superblock
// ---------------------------------------------------------------------------

const SB_VERSION: usize = 4;
const SB_REGION_SECTORS: usize = 8;
const SB_LOG_RECORDS: usize = 16;
const SB_GENERATION: usize = 20;
/// Superblock flag byte (N-2 item 4, 2026-11-26), inside the HMAC'd
/// header.  Pre-2026-11-26 kernels and the staging tool leave it zero and
/// ignore it, so the on-disk format version is unchanged.
const SB_FLAGS: usize = 24;
/// Set by the log-wrap checkpoint in the superblock that opens the new
/// generation, cleared by a second superblock write once every checkpoint
/// record is on disk.  A mount that finds it set knows the checkpoint was
/// cut short (power loss, kill) and that the tree it replays may be missing
/// files — it still mounts (policy unchanged) but reports it.
const SB_FLAG_CHECKPOINT_OPEN: u8 = 0x01;
/// efs2-followup-review F-2 (2026-11-26): a mount report that has not been
/// acknowledged yet (the audit row about it is not durable).  Written by the
/// mount itself, before any other boot write, and preserved by every later
/// superblock write until `acknowledge_mount_report` — so a reset anywhere
/// in between repeats the report instead of losing it (the log-wrap
/// checkpoint's closing write used to clear the only flag).  Older kernels
/// test bit 0 alone and ignore these.
const SB_FLAG_REPORT_INCOMPLETE: u8 = 0x02;
const SB_FLAG_REPORT_RECOVERED: u8 = 0x04;
const SB_FLAG_REPORT_MASK: u8 = SB_FLAG_REPORT_INCOMPLETE | SB_FLAG_REPORT_RECOVERED;
/// With `SB_FLAG_CHECKPOINT_OPEN`: how many records the checkpoint writes
/// (efs2-review M-6, 2026-11-26), so a mount that replays at least that
/// many knows the checkpoint finished and only the closing superblock write
/// was cut.  Zero (and ignored) otherwise; HMAC'd like the flag.
const SB_CHECKPOINT_RECORDS: usize = 28;
/// v5 superblock bytes 25 / 26 (R1 bound, 2026-11-26): boots this volume
/// stayed v5 because the boot state was UNKNOWN / because a trial boot was
/// in PROBATION.  Inside the HMAC'd header; every v5 reader from 88ef3c29 to
/// c5acdf3f leaves them alone (they parse magic, version, region, log,
/// generation, flags and the checkpoint count only) and an older kernel's own
/// superblock write zeroes them, which only restarts the count.
const SB_DEFER_UNKNOWN: usize = 25;
const SB_DEFER_PROBATION: usize = 26;
/// v5 superblock byte 27 (efs2 gate review M-3, 2026-11-27): the tag of the
/// trial `SB_DEFER_PROBATION` counts (`ota_boot_reconcile::fs_trial_tag`,
/// from the pending slot's manifest version; 0 = none).  A different trial
/// restarts the count, so a trial that ended on an older kernel (rollback:
/// that kernel never resets byte 26) leaves no false "not confirming"
/// warning to the next one.  Same compatibility as bytes 25/26: no v5
/// reader parses it, an older kernel's superblock write zeroes it.
const SB_DEFER_TRIAL_TAG: usize = 27;
const SB_HMAC: usize = 32;
/// R1 bound (2026-11-26, security review): an UNKNOWN boot state defers the
/// migration for at most this many boots, then it runs anyway — no device
/// class may be pinned to the leaky v5 format by a glitch (a missing handoff
/// flag, a BCB this kernel cannot read).  A real probation (positive
/// evidence) is never overridden; after this many deferred probation boots
/// each boot prints a loud line and writes an audit row instead.
pub const DEFER_BOUND_BOOTS: u8 = 3;
/// v6 superblock flag (2026-11-26): an in-place v5 -> v6 migration is in
/// progress; log slots may still hold v5 records and `SB6_SCRATCH` names the
/// copy of the one record in flight (`migrate_to_v6`).
const SB_FLAG_MIGRATING: u8 = 0x08;

// v6 superblock: SECTOR 0 ONLY (one atomic sector write; sectors 1-7 of the
// 4 KiB reservation are zero — they held v5 keystream-exposing padding).
//   [0..8)    prefix "EFS2", version, 0, 0, 0 XORed with the v5 keystream
//             bytes 0..8 (META_NONCE, counter 0).  Every kernel with this
//             key — v5 ones included — reads magic + version here, so a v5
//             kernel meets "version 6" and refuses (it cannot misread v6),
//             and a future version is recognised as NEWER (decision 2).
//             Those 8 keystream bytes only ever covered these constants.
//   [8..40)   SIV tag = HMAC(hmac_key, "EFS2-SB6" || prefix || body), clear
//   [40..512) body, SIV-encrypted (`efs2_siv`, DOMAIN_SUPERBLOCK)
const SB6_PREFIX_LEN: usize = 8;
const SB6_TAG: usize = 8;
const SB6_BODY: usize = 40;
const SB6_B_REGION: usize = 0;
const SB6_B_LOG: usize = 8;
const SB6_B_GEN: usize = 12;
const SB6_B_FLAGS: usize = 16;
const SB6_B_CKPT: usize = 20;
const SB6_B_SCRATCH: usize = 24;
/// Volume id (2026-11-27, crypto review I-2): 16 random bytes, inside the
/// SIV-encrypted and `MACed` body.  v6 had not shipped, so the layout changed
/// without a version bump; an all-zero id is a pre-binding dev volume
/// (`MountStage::UnboundV6`).
const SB6_B_VOLID: usize = 32;
const VOLUME_ID_LEN: usize = 16;

// Log scrub marker (crypto review I-1, 2026-11-27): superblock SECTOR 1, in
// CLEAR — it must be readable whatever key wrote the previous volume (the
// per-boot key makes every previous volume unreadable), and it holds no
// secret, only how far the log has been written:
//   [0..8)   "EFS2SCRB"
//   [8..12)  log records (u32)        geometry the mark is valid for
//   [12..20) region sectors (u64)
//   [20..24) high-water slot H (u32): no slot >= H written since the log
//            was last zeroed
//   [24..28) sha256([0..24))[0..4]   (catches garbage, not an attacker —
//            one who rewrites it can read the card anyway)
// A v5 superblock (4 KiB, sectors 0-7) and the migration's tail zeroing
// destroy it; then the next format zeroes the whole log.
const SCRUB_MAGIC: &[u8; 8] = b"EFS2SCRB";
/// The mark moves in steps of this many slots (one extra sector write per
/// 256 records, 1 MiB of log).
const SCRUB_STEP_SLOTS: u32 = 256;
/// Slots zeroed per scrub I/O (64 KiB) and per watchdog pet.
const SCRUB_CHUNK_SLOTS: u32 = 16;
/// Replay hole check (crypto review I-2): slots past the committed tail
/// inspected for a record of this volume and generation.
const TAIL_LOOKAHEAD_SLOTS: u32 = 64;

// v6 log record (4 KiB): [0..32) SIV tag = HMAC(hmac_key, "EFS2-RC6" ||
// volume_id[16] || slot u32 LE || body) in clear (the binding,
// `record_binding`, crypto review I-2 2026-11-27; comment brought up to date
// by the binding final review m-4), [32..4096) body = the v5 record layout without its
// trailing tag (same R_* offsets, version byte 6, zero padding), SIV-
// encrypted (DOMAIN_RECORD).  INLINE_MAX is unchanged: v5 already reserved
// 32 bytes for the tag.
const REC6_BODY: usize = 32;
const REC6_BODY_LEN: usize = RECORD_BYTES - REC6_BODY;

impl FileSystem {
    fn write_superblock(&self) -> Result<(), FsError> {
        self.write_superblock_flags(0, 0)
    }

    /// Every superblock write ORs the pending mount report in (F-2).
    fn report_flags(&self) -> u8 {
        self.pending_report & SB_FLAG_REPORT_MASK
    }

    fn write_superblock_flags(&self, flags: u8, checkpoint_records: u32) -> Result<(), FsError> {
        let mut flags = flags | self.report_flags();
        // R1 (2026-11-26): a v5 volume whose migration is deferred (OTA
        // probation) keeps a v5 superblock, byte for byte what c5acdf3f
        // and every older v5 kernel wrote and read.
        if self.write_version() == FS_STATE_VERSION_V5 {
            let sb = self.encode_sb5(self.generation, flags, checkpoint_records);
            return self.disk_write(self.region_base, &sb);
        }
        let mut scratch = 0;
        if self.migrating {
            flags |= SB_FLAG_MIGRATING;
            scratch = self.scratch_lba;
        }
        self.write_sb6(self.generation, flags, checkpoint_records, scratch)
    }

    /// Encode + write the v6 superblock (sector 0 only — atomic).
    fn write_sb6(
        &self,
        generation: u32,
        flags: u8,
        checkpoint_records: u32,
        scratch_lba: u64,
    ) -> Result<(), FsError> {
        let sec = self.encode_sb6(
            FS_STATE_VERSION,
            generation,
            flags,
            checkpoint_records,
            scratch_lba,
        );
        self.disk_write(self.region_base, &sec)
    }

    fn encode_sb6(
        &self,
        version: u8,
        generation: u32,
        flags: u8,
        checkpoint_records: u32,
        scratch_lba: u64,
    ) -> [u8; SECTOR] {
        let mut sec = [0u8; SECTOR];
        let mut prefix = [0u8; SB6_PREFIX_LEN];
        prefix[..4].copy_from_slice(&SB_MAGIC);
        prefix[4] = version;
        let mut body = [0u8; SECTOR - SB6_BODY];
        put_u64(&mut body, SB6_B_REGION, self.region_sectors);
        put_u32(&mut body, SB6_B_LOG, self.log_records);
        put_u32(&mut body, SB6_B_GEN, generation);
        body[SB6_B_FLAGS] = flags;
        put_u32(&mut body, SB6_B_CKPT, checkpoint_records);
        put_u64(&mut body, SB6_B_SCRATCH, scratch_lba);
        body[SB6_B_VOLID..SB6_B_VOLID + VOLUME_ID_LEN].copy_from_slice(&self.volume_id);
        let tag = mac6(efs2_siv::MAC_LABEL_SUPERBLOCK, &prefix, &body);
        let ks = v5_prefix_keystream();
        for i in 0..SB6_PREFIX_LEN {
            sec[i] = prefix[i] ^ ks[i];
        }
        sec[SB6_TAG..SB6_TAG + 32].copy_from_slice(&tag);
        siv_crypt(efs2_siv::DOMAIN_SUPERBLOCK, &tag, &mut body);
        sec[SB6_BODY..].copy_from_slice(&body);
        sec
    }

    /// The on-disk format the next metadata write uses: 5 only while a v5
    /// volume's migration is deferred (R1, 2026-11-26), else 6.  A volume
    /// whose migration is IN PROGRESS is finished by the mount before any
    /// write, so it never writes v5 again.
    fn write_version(&self) -> u8 {
        if self.disk_version == FS_STATE_VERSION_V5 && !self.migrating {
            FS_STATE_VERSION_V5
        } else {
            FS_STATE_VERSION
        }
    }

    /// The v5 superblock (4 KiB, all eight sectors under the v5 stream at
    /// index 0), exactly the pre-v6 layout: magic, version 5, region, log
    /// records, generation, flags, checkpoint records, HMAC over [0..32).
    fn encode_sb5(
        &self,
        generation: u32,
        flags: u8,
        checkpoint_records: u32,
    ) -> [u8; SUPERBLOCK_BYTES] {
        let mut buf = [0u8; SUPERBLOCK_BYTES];
        buf[..4].copy_from_slice(&SB_MAGIC);
        buf[SB_VERSION] = FS_STATE_VERSION_V5;
        put_u64(&mut buf, SB_REGION_SECTORS, self.region_sectors);
        put_u32(&mut buf, SB_LOG_RECORDS, self.log_records);
        put_u32(&mut buf, SB_GENERATION, generation);
        buf[SB_FLAGS] = flags;
        put_u32(&mut buf, SB_CHECKPOINT_RECORDS, checkpoint_records);
        buf[SB_DEFER_UNKNOWN] = self.defer_counts.0;
        buf[SB_DEFER_PROBATION] = self.defer_counts.1;
        buf[SB_DEFER_TRIAL_TAG] = self.defer_trial_tag;
        let tag = hmac_tag(&buf[..SB_HMAC]);
        buf[SB_HMAC..SB_HMAC + 32].copy_from_slice(&tag);
        v5_crypt(0, &mut buf);
        buf
    }

    fn is_device_backend(&self) -> bool {
        !matches!(
            self.backend_kind,
            StorageBackendKind::Ram | StorageBackendKind::PersistentStub
        )
    }

    /// Zero superblock sectors 1-7 (v5 wrote keystream-encrypted zero
    /// padding there — exposed keystream for log slots' first sectors).
    fn zero_superblock_tail(&self) -> Result<(), FsError> {
        let zero = [0u8; SUPERBLOCK_BYTES - SECTOR];
        self.disk_write(self.region_base + 1, &zero)
    }

    /// The clear scrub marker for high-water slot `hw` (see `SCRUB_MAGIC`).
    fn encode_scrub_marker(&self, hw: u32) -> [u8; SECTOR] {
        let mut m = [0u8; SECTOR];
        m[..8].copy_from_slice(SCRUB_MAGIC);
        put_u32(&mut m, 8, self.log_records);
        put_u64(&mut m, 12, self.region_sectors);
        put_u32(&mut m, 20, hw);
        let check = crate::kernel::crypto::sha256(&m[..24]);
        m[24..28].copy_from_slice(&check[..4]);
        m
    }

    /// The scrub marker in superblock sector 1, when valid for this
    /// geometry: `Some(high-water slot)`.  Any other content — a v5
    /// superblock's padding, zeros, another geometry's mark — is `None`.
    fn read_scrub_marker(&self) -> Option<u32> {
        let mut m = [0u8; SECTOR];
        self.disk_read(self.region_base + 1, &mut m).ok()?;
        let check = crate::kernel::crypto::sha256(&m[..24]);
        if m[..8] != SCRUB_MAGIC[..]
            || m[24..28] != check[..4]
            || get_u32(&m, 8) != self.log_records
            || get_u64(&m, 12) != self.region_sectors
        {
            return None;
        }
        Some(get_u32(&m, 20).min(self.log_records))
    }

    fn write_scrub_marker(&mut self, hw: u32) -> Result<(), FsError> {
        let m = self.encode_scrub_marker(hw);
        self.disk_write(self.region_base + 1, &m)?;
        self.scrub_hw = Some(hw);
        Ok(())
    }

    /// Crypto review I-1 (2026-11-27): before a record lands in `slot` of a
    /// DEVICE volume that keeps a scrub marker, move the mark past it (in
    /// `SCRUB_STEP_SLOTS` steps), so the next format knows how far to zero.
    /// Durable before the record (in-order persistence, as everywhere in
    /// EFS2).  A failed mark write fails the record write — nothing is half
    /// done.  Without a marker (v5 superblock, migrated volume) nothing is
    /// tracked: the next format zeroes the whole log.
    fn scrub_mark_before(&mut self, slot: u32) -> Result<(), FsError> {
        let Some(hw) = self.scrub_hw else {
            return Ok(());
        };
        if !self.is_device_backend() || slot < hw {
            return Ok(());
        }
        let next = (slot / SCRUB_STEP_SLOTS + 1)
            .saturating_mul(SCRUB_STEP_SLOTS)
            .min(self.log_records);
        self.write_scrub_marker(next)
    }

    /// Zero log slots `[from, to)`: read 64 KiB, write zeros only where a
    /// sector is not zero already (keeps sparse QEMU images sparse and skips
    /// the writes a blank card does not need).  Watchdog petted per chunk
    /// (the 5B no-BL31 chain never delivers the timer IRQ that otherwise
    /// pets it); bounded by `log_records`.
    ///
    /// `keep_own` (binding final review m-1, 2026-11-27): slots that VERIFY
    /// as v6 records of THIS volume id and ANOTHER generation are left in
    /// place (a record of the mounted generation past an empty log is
    /// zeroed as before: once the log grew back to the slot before it, the
    /// replay would take it as committed — a stale record resurrected) —
    /// after a checkpoint cut with slot 0 torn they can be the only copy of
    /// the files that checkpoint lost (a future salvage tool can read them;
    /// nothing mounts them).  Only meaningful for v6 (a v5 record has no
    /// volume identity: an old volume's records verify under the same key,
    /// so a v5 scrub keeps nothing).  Returns the slot past the highest kept
    /// record (0 when none) so the caller's scrub marker still covers them
    /// for the next format.
    fn scrub_log(&self, from: u32, to: u32, keep_own: bool) -> Result<u32, FsError> {
        use zeroize::Zeroize;
        let zero = [0u8; SCRUB_CHUNK_SLOTS as usize * RECORD_BYTES];
        let mut buf = alloc::vec![0u8; SCRUB_CHUNK_SLOTS as usize * RECORD_BYTES];
        let mut kept_end = 0u32;
        let mut slot = from;
        while slot < to {
            #[cfg(not(test))]
            crate::kernel::fault::pet_tick();
            let n = (to - slot).min(SCRUB_CHUNK_SLOTS);
            let len = n as usize * RECORD_BYTES;
            let lba = self.record_lba(slot);
            self.disk_read(lba, &mut buf[..len])?;
            if buf[..len].iter().any(|&b| b != 0) {
                if keep_own {
                    for i in 0..n {
                        let off = i as usize * RECORD_BYTES;
                        let raw: &[u8; RECORD_BYTES] =
                            buf[off..off + RECORD_BYTES].try_into().expect("record");
                        if raw.iter().all(|&b| b == 0) {
                            continue;
                        }
                        if let Some(mut body) = decode_record6(&self.volume_id, slot + i, raw) {
                            let other_gen = parse_record_body(&body)
                                .is_some_and(|(_, g, _)| g != self.generation);
                            body.zeroize();
                            if other_gen {
                                kept_end = slot + i + 1;
                                continue;
                            }
                        }
                        self.disk_write(self.record_lba(slot + i), &zero[..RECORD_BYTES])?;
                    }
                } else {
                    self.disk_write(lba, &zero[..len])?;
                }
            }
            slot += n;
        }
        Ok(kept_end)
    }

    /// A fresh random volume id (I-2).  Never all-zero (that marks a
    /// pre-binding dev volume).  `Err` when the RNG refuses (degraded
    /// review m-3: never fall back to something guessable on a device).
    fn fresh_volume_id(&self) -> Result<[u8; VOLUME_ID_LEN], FsError> {
        let mut id = [0u8; VOLUME_ID_LEN];
        if crate::kernel::rng::try_getrandom(&mut id).is_err() {
            if self.is_device_backend() {
                note_format_refusal(FormatRefusal::NoRandom);
                return Err(FsError::UnsupportedBackend);
            }
            // The RAM store lives for one power cycle and its whole log is
            // zeroed at every format, so no other volume can share its slots.
            id = [0x5A; VOLUME_ID_LEN];
            id[..4].copy_from_slice(&self.generation.to_le_bytes());
        }
        if id == [0u8; VOLUME_ID_LEN] {
            id[0] = 1;
        }
        Ok(id)
    }

    /// Adopt the on-disk geometry when it FITS this device; reject (→ caller
    /// reformats) when it overruns the device or the log geometry
    /// contradicts the sizing formula.  Adopting a smaller region is the
    /// EFS1-compatible behavior (a bigger device never forced a reformat)
    /// and lets staged images cap the region below the run-llm disk-blob
    /// pack LBA.
    ///
    /// The error names the stage (N-2, 2026-11-26) so the caller can tell a
    /// blank device (`NoVolume`) from an existing volume it is about to
    /// format.  Validation itself is unchanged.
    fn read_superblock(&mut self) -> Result<(), MountFailure> {
        let mut buf = [0u8; SUPERBLOCK_BYTES];
        self.disk_read(self.region_base, &mut buf)
            .map_err(|e| MountFailure::at(MountStage::SuperblockRead, e))?;
        // Both formats put magic + version in bytes 0..5 under the v5
        // keystream bytes 0..8 (see the v6 layout note): classify first.
        let ks = v5_prefix_keystream();
        let mut prefix = [0u8; SB6_PREFIX_LEN];
        for i in 0..SB6_PREFIX_LEN {
            prefix[i] = buf[i] ^ ks[i];
        }
        // M-8 (2026-11-27): a format later this boot must know whether the
        // device already carried v6 (or newer) — set from the prefix alone
        // (same magic + zero-bytes classification as below), so a v6
        // superblock that no longer authenticates still counts.
        self.device_seen_v6 =
            prefix[..4] == SB_MAGIC && prefix[5..8] == [0u8; 3] && prefix[4] >= FS_STATE_VERSION;
        // degraded-review m-7 (2026-11-27): bytes 5..8 are zero in both
        // formats; checking them makes a chance match under another key
        // 2^-56 per boot instead of 2^-32.
        if prefix[..4] != SB_MAGIC || prefix[5..8] != [0u8; 3] {
            // degraded-review I-3 (2026-11-27): "no volume" is only benign
            // when the key changes by design (per-boot key) or the region is
            // blank.  Under a provisioned key a non-blank region that does
            // not open is someone's data — never formatted.
            let blank = buf.iter().all(|&b| b == 0) || buf.iter().all(|&b| b == 0xFF);
            if !blank && key_persistence_mode() == FsKeyPersistenceMode::ProvisionedHmac {
                return Err(MountFailure::at(
                    MountStage::ForeignOrRekeyed,
                    FsError::Corrupted,
                ));
            }
            return Err(MountFailure::at(MountStage::NoVolume, FsError::Corrupted));
        }
        if prefix[4] == FS_STATE_VERSION {
            return self.read_sb6(&buf, &prefix);
        }
        if prefix[4] == FS_STATE_VERSION_V5 {
            self.disk_version = FS_STATE_VERSION_V5;
            self.migrating = false;
            self.scratch_lba = 0;
        }
        v5_crypt(0, &mut buf);
        let geometry = MountFailure::at(MountStage::SuperblockGeometry, FsError::Corrupted);
        // Owner decision 2 (2026-11-26): a NEWER format is recognised as
        // such — an A/B fallback to this kernel must not treat a volume a
        // newer kernel wrote as damage (it never formats it either way now,
        // but the boot line says what it is).
        if buf[SB_VERSION] > FS_STATE_VERSION {
            return Err(MountFailure::at(
                MountStage::NewerVersion,
                FsError::Corrupted,
            ));
        }
        if buf[SB_VERSION] != FS_STATE_VERSION_V5 {
            return Err(geometry);
        }
        let region_sectors = get_u64(&buf, SB_REGION_SECTORS);
        let log_records = get_u32(&buf, SB_LOG_RECORDS);
        let device_region = self.region_sectors;
        if region_sectors < MIN_REGION_SECTORS || region_sectors > device_region {
            return Err(geometry);
        }
        if u64::from(log_records) * RECORD_SECTORS != log_sectors_for(region_sectors) {
            return Err(geometry);
        }
        let tag = hmac_tag(&buf[..SB_HMAC]);
        if !ct_eq_32(&tag, buf[SB_HMAC..SB_HMAC + 32].try_into().unwrap()) {
            return Err(MountFailure::at(
                MountStage::SuperblockTag,
                FsError::Corrupted,
            ));
        }
        self.region_sectors = region_sectors;
        self.log_records = log_records;
        self.generation = get_u32(&buf, SB_GENERATION);
        self.checkpoint_open = buf[SB_FLAGS] & SB_FLAG_CHECKPOINT_OPEN != 0;
        self.pending_report = buf[SB_FLAGS] & SB_FLAG_REPORT_MASK;
        self.checkpoint_records = get_u32(&buf, SB_CHECKPOINT_RECORDS);
        self.sb_disk = (self.generation, buf[SB_FLAGS], self.checkpoint_records);
        self.defer_counts = (buf[SB_DEFER_UNKNOWN], buf[SB_DEFER_PROBATION]);
        self.defer_trial_tag = buf[SB_DEFER_TRIAL_TAG];
        let log_sectors = u64::from(log_records) * RECORD_SECTORS;
        self.data_base = self.region_base + SB_SECTORS + log_sectors;
        self.data_sectors =
            (region_sectors - SB_SECTORS - log_sectors) / EXTENT_UNIT as u64 * EXTENT_UNIT as u64;
        Ok(())
    }

    /// The v6 half of `read_superblock` (sector 0 only).
    fn read_sb6(&mut self, sec: &[u8], prefix: &[u8; SB6_PREFIX_LEN]) -> Result<(), MountFailure> {
        let geometry = MountFailure::at(MountStage::SuperblockGeometry, FsError::Corrupted);
        let mut tag = [0u8; 32];
        tag.copy_from_slice(&sec[SB6_TAG..SB6_TAG + 32]);
        let mut body = [0u8; SECTOR - SB6_BODY];
        body.copy_from_slice(&sec[SB6_BODY..SECTOR]);
        siv_crypt(efs2_siv::DOMAIN_SUPERBLOCK, &tag, &mut body);
        let want = mac6(efs2_siv::MAC_LABEL_SUPERBLOCK, prefix, &body);
        if !ct_eq_32(&want, &tag) {
            return Err(MountFailure::at(
                MountStage::SuperblockTag,
                FsError::Corrupted,
            ));
        }
        let region_sectors = get_u64(&body, SB6_B_REGION);
        let log_records = get_u32(&body, SB6_B_LOG);
        if region_sectors < MIN_REGION_SECTORS || region_sectors > self.region_sectors {
            return Err(geometry);
        }
        if u64::from(log_records) * RECORD_SECTORS != log_sectors_for(region_sectors) {
            return Err(geometry);
        }
        let mut volume_id = [0u8; VOLUME_ID_LEN];
        volume_id.copy_from_slice(&body[SB6_B_VOLID..SB6_B_VOLID + VOLUME_ID_LEN]);
        if volume_id == [0u8; VOLUME_ID_LEN] {
            return Err(MountFailure::at(MountStage::UnboundV6, FsError::Corrupted));
        }
        self.volume_id = volume_id;
        let flags = body[SB6_B_FLAGS];
        self.region_sectors = region_sectors;
        self.log_records = log_records;
        self.generation = get_u32(&body, SB6_B_GEN);
        self.checkpoint_open = flags & SB_FLAG_CHECKPOINT_OPEN != 0;
        self.pending_report = flags & SB_FLAG_REPORT_MASK;
        self.checkpoint_records = get_u32(&body, SB6_B_CKPT);
        self.sb_disk = (self.generation, flags, self.checkpoint_records);
        self.defer_counts = (0, 0);
        self.defer_trial_tag = 0;
        self.disk_version = FS_STATE_VERSION;
        self.migrating = flags & SB_FLAG_MIGRATING != 0;
        self.scratch_lba = if self.migrating {
            get_u64(&body, SB6_B_SCRATCH)
        } else {
            0
        };
        let log_sectors = u64::from(log_records) * RECORD_SECTORS;
        self.data_base = self.region_base + SB_SECTORS + log_sectors;
        self.data_sectors =
            (region_sectors - SB_SECTORS - log_sectors) / EXTENT_UNIT as u64 * EXTENT_UNIT as u64;
        // The scratch copy must lie inside the data area (it is a free
        // extent unit the migration chose); anything else is corrupt.
        if self.migrating
            && (self.scratch_lba < self.data_base
                || self.scratch_lba + RECORD_SECTORS > self.data_base + self.data_sectors)
        {
            return Err(geometry);
        }
        Ok(())
    }
}

/// Log size for a region (in sectors): 1/4 of the region, capped at
/// 128 MiB, whole records.  The superblock stores the resulting record
/// count; mount requires exact agreement so a tampered geometry fails
/// closed.
pub(crate) fn log_sectors_for(region_sectors: u64) -> u64 {
    // Host-test hook: shrink the log to force a generation wrap with a
    // handful of records (kernel builds never take this branch).
    #[cfg(test)]
    {
        let o = TEST_LOG_SECTORS_OVERRIDE.load(Ordering::Relaxed);
        if o != 0 {
            return o & !(RECORD_SECTORS - 1);
        }
    }
    ((region_sectors - SB_SECTORS) / 4).min(LOG_SECTORS_MAX) & !(RECORD_SECTORS - 1)
}

/// Test-only override for `log_sectors_for` (see the comment there).
#[cfg(test)]
pub(crate) static TEST_LOG_SECTORS_OVERRIDE: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(crate) fn test_set_log_sectors_override(sectors: u64) {
    TEST_LOG_SECTORS_OVERRIDE.store(sectors, Ordering::Relaxed);
}

/// Test-only (N-2 item 4, 2026-11-26): `(next_seq, log_records)`, so a
/// power-cut test can position the log exactly one record before a wrap.
#[cfg(test)]
pub(crate) fn test_log_position() -> (u64, u32) {
    FS.with_ref(|fs| (fs.next_seq, fs.log_records))
}

/// Test-only (2026-11-26, efs2-review I-1): the current generation's log
/// as replay reads it, in seq order — `(kind, inode, parent, new_parent)` —
/// so a test can check the strict parents-before-children rule an older
/// kernel's replay applies.
#[cfg(test)]
pub(crate) fn test_current_log() -> Vec<(&'static str, u16, u16, u16)> {
    FS.with_ref(|fs| {
        let mut recs: Vec<(u64, RecordView)> = Vec::new();
        for slot in 0..fs.log_records {
            match fs.read_record(slot) {
                Ok(Some(r)) => recs.push(r),
                _ => break,
            }
        }
        recs.sort_unstable_by_key(|(seq, _)| *seq);
        recs.iter()
            .map(|(_, r)| {
                let kind = match r.rtype {
                    REC_CREATE_FILE => "create_file",
                    REC_CREATE_DIR => "create_dir",
                    REC_WRITE_INLINE => "write_inline",
                    REC_EXTEND => "extend",
                    REC_TRUNCATE => "truncate",
                    REC_CHMOD => "chmod",
                    REC_RENAME => "rename",
                    REC_LINK => "link",
                    REC_UNLINK => "unlink",
                    _ => "?",
                };
                (kind, r.inode, r.parent, r.new_parent)
            })
            .collect()
    })
}

/// Test-only (2026-11-26, efs2-review crafted images): append one raw,
/// correctly authenticated record WITHOUT validating or applying it — a
/// stand-in for a log an older kernel (or a bug) wrote.  `kind` as in
/// `test_current_log`.
#[cfg(test)]
pub(crate) fn test_write_raw_record(
    kind: &str,
    inode: u16,
    parent: u16,
    name: &str,
    new_parent: u16,
    new_name: &str,
) -> Result<(), FsError> {
    let rtype = match kind {
        "create_file" => REC_CREATE_FILE,
        "create_dir" => REC_CREATE_DIR,
        "rename" => REC_RENAME,
        "link" => REC_LINK,
        _ => return Err(FsError::InvalidPath),
    };
    FS.with_mut(|fs| {
        fs.write_record(&RecordView {
            rtype,
            flags: 0,
            inode,
            parent,
            name: name.as_bytes().to_vec(),
            size: u64::from(rtype == REC_CREATE_FILE),
            mode: 0o644,
            inline: if rtype == REC_CREATE_FILE {
                b"x".to_vec()
            } else {
                Vec::new()
            },
            extents: Vec::new(),
            new_parent,
            new_name: new_name.as_bytes().to_vec(),
            mtime_unix: record_time(),
        })
    })
}

/// Test-only (owner decision 2, 2026-11-26): replace the FS keys, as a
/// per-boot random key does across a reboot (`seed` = every key byte).
#[cfg(test)]
pub(crate) fn test_rekey(seed: u8) {
    // Safety: host tests serialise every FS access behind FS_TEST_LOCK.
    unsafe {
        *FS_CRYPTO.key.get() = [u32::from_le_bytes([seed; 4]); 8];
        *FS_HMAC.key.get() = [seed; 32];
    }
}

/// Test-only (owner decision 2): rewrite the mounted volume's superblock
/// claiming on-disk format `version` (a newer kernel's volume).
#[cfg(test)]
pub(crate) fn test_write_superblock_version(version: u8) -> Result<(), FsError> {
    FS.with_ref(|fs| {
        let sec = fs.encode_sb6(version, fs.generation, 0, 0, 0);
        fs.disk_write(fs.region_base, &sec)
    })
}

/// Test-only (owner decision 1, 2026-11-26): rewrite the mounted v6 volume
/// as an on-disk format v5 volume, exactly as a pre-2026-11-26 kernel wrote
/// it (v5 record layout + trailing tag, the v5 positional keystream, the v5
/// 4 KiB superblock with its keystream-encrypted zero padding).  Slots that
/// hold no valid record are left as they are.  The fixture for the
/// migration and the P-1 regression tests.  Uses the production v5 encoders
/// (`encode_record`, `encode_sb5`) that the deferred-migration path (R1)
/// writes with.
#[cfg(test)]
pub(crate) fn test_rewrite_as_v5() -> Result<(), FsError> {
    FS.with_mut(|fs| {
        for slot in 0..fs.log_records {
            let lba = fs.record_lba(slot);
            let mut raw = [0u8; RECORD_BYTES];
            fs.disk_read(lba, &mut raw)?;
            let Some(body) = decode_record6(&fs.volume_id, slot, &raw) else {
                continue;
            };
            let mut b = [0u8; REC6_BODY_LEN];
            b.copy_from_slice(&body);
            b[R_VERSION] = FS_STATE_VERSION_V5;
            let buf = encode_record(FS_STATE_VERSION_V5, &fs.volume_id, slot, &b)?;
            fs.disk_write(lba, &buf)?;
        }
        let sb = fs.encode_sb5(fs.generation, 0, 0);
        fs.disk_write(fs.region_base, &sb)?;
        fs.disk_version = FS_STATE_VERSION_V5;
        Ok(())
    })
}

/// Test-only (crypto review T-2, 2026-11-27): a v5 fixture with the residue
/// a real pre-v6 card carries, on top of `test_rewrite_as_v5`: superblock
/// `flags` and `checkpoint_records` as given, a TORN v5 record (its first 4
/// sectors only) in the first free slot, an older generation's v5 record and
/// a SAME-generation stale record (a format that reused the generation
/// number left it) in the slots after it.  Returns the first free slot.
#[cfg(test)]
pub(crate) fn test_rewrite_as_v5_with_residue(
    flags: u8,
    checkpoint_records: u32,
) -> Result<u32, FsError> {
    test_rewrite_as_v5()?;
    FS.with_mut(|fs| {
        let tail = u32::try_from(fs.next_seq % u64::from(fs.log_records)).unwrap_or(0);
        if tail + 4 > fs.log_records {
            return Err(FsError::NoDirentSpace);
        }
        // A plausible record body to fake from: slot 0's.
        let mut raw = [0u8; RECORD_BYTES];
        fs.disk_read(fs.record_lba(0), &mut raw)?;
        let Some(body) = decode_record5(0, &raw) else {
            return Err(FsError::Corrupted);
        };
        let make = |slot: u32, generation: u32, seq: u64| -> Result<[u8; RECORD_BYTES], FsError> {
            let mut b = [0u8; REC6_BODY_LEN];
            b.copy_from_slice(&body);
            put_u64(&mut b, R_SEQ, seq);
            put_u32(&mut b, R_GENERATION, generation);
            encode_record(FS_STATE_VERSION_V5, &[0; VOLUME_ID_LEN], slot, &b)
        };
        let n = u64::from(fs.log_records);
        let base = fs.next_seq - u64::from(tail);
        // Torn: a record whose payload + trailing tag end past its first
        // sector, of which only the first sector landed (a v5 record whose
        // tag lies in the landed sectors IS complete: v5 never MACed its
        // padding).
        let mut long = [0u8; REC6_BODY_LEN];
        long.copy_from_slice(&body);
        put_u64(&mut long, R_SEQ, base + u64::from(tail));
        put_u32(&mut long, R_GENERATION, fs.generation);
        long[R_TYPE] = REC_CREATE_FILE;
        put_u16(&mut long, R_EXT_COUNT, 0);
        put_u16(&mut long, R_INLINE_LEN, 1000);
        long[R_PAYLOAD..R_PAYLOAD + 1000].fill(0x41);
        let torn = encode_record(FS_STATE_VERSION_V5, &[0; VOLUME_ID_LEN], tail, &long)?;
        fs.disk_write(fs.record_lba(tail), &torn[..SECTOR])?;
        let old = make(
            tail + 1,
            fs.generation.wrapping_sub(1),
            base.wrapping_sub(n) + u64::from(tail) + 1,
        )?;
        fs.disk_write(fs.record_lba(tail + 1), &old)?;
        let stale = make(tail + 3, fs.generation, base + u64::from(tail) + 3)?;
        fs.disk_write(fs.record_lba(tail + 3), &stale)?;
        let sb = fs.encode_sb5(fs.generation, flags, checkpoint_records);
        fs.disk_write(fs.region_base, &sb)?;
        Ok(tail)
    })
}

/// Test-only (T-2): slot `slot` holds a valid v6 record of THIS volume
/// (its id, that slot) — any generation.
#[cfg(test)]
pub(crate) fn test_slot_is_record_of_this_volume(slot: u32) -> bool {
    FS.with_ref(|fs| {
        let mut raw = [0u8; RECORD_BYTES];
        fs.disk_read(fs.record_lba(slot), &mut raw).is_ok()
            && decode_record6(&fs.volume_id, slot, &raw).is_some()
    })
}

/// Test-only (degraded-review m-4): format a CONFINED volume of `sectors`
/// at the device's safe base (what the staging tool's `--region-end-lba`
/// leaves on a QEMU pack image).
#[cfg(test)]
pub(crate) fn test_format_confined(sectors: u64) -> Result<(), FsError> {
    FS.with_mut(|fs| {
        let base = fs.region_base;
        fs.configure_region(base, sectors);
        fs.format()
    })
}

/// Test-only: the mounted region's sector count.
#[cfg(test)]
pub(crate) fn test_region_sectors() -> u64 {
    FS.with_ref(|fs| fs.region_sectors)
}

/// Test-only: the mounted generation.
#[cfg(test)]
pub(crate) fn test_generation() -> u32 {
    FS.with_ref(|fs| fs.generation)
}

/// Test-only (I-1): the scrub marker as the mount would read it.
#[cfg(test)]
pub(crate) fn test_scrub_marker() -> Option<u32> {
    FS.with_ref(FileSystem::read_scrub_marker)
}

/// Test-only: the mounted superblock's raw `(flags, checkpoint records)`.
#[cfg(test)]
pub(crate) fn test_sb_state() -> (u8, u32) {
    FS.with_ref(|fs| (fs.sb_disk.1, fs.sb_disk.2))
}

/// Test-only (T-4): run the FS with encryption on or off (the branding
/// switch), keys re-derived the way `init` does it; `init()` restores on.
#[cfg(test)]
pub(crate) fn test_set_encryption(enabled: bool) {
    FS_CRYPTO.enabled.store(enabled, Ordering::Release);
    init_hmac_key();
}

/// Test-only (I-2): rewrite the mounted v6 volume's superblock with
/// generation `g` (to line two volumes up on the same generation).
#[cfg(test)]
pub(crate) fn test_force_generation(g: u32) -> Result<(), FsError> {
    FS.with_mut(|fs| {
        fs.generation = g;
        fs.write_superblock()
    })
}

/// Test-only (T-1, 2026-11-27): the exact bytes the production encoders
/// write for one v6 record / one v6 superblock sector under the current
/// keys, for the known-answer vectors of `tests/fixtures/efs2_siv/`.
#[cfg(test)]
pub(crate) fn test_encode_record6(
    volume_id: &[u8; 16],
    slot: u32,
    body: &[u8; 4064],
) -> [u8; RECORD_BYTES] {
    encode_record6(volume_id, slot, body)
}

#[cfg(test)]
pub(crate) fn test_encode_sb6(
    volume_id: &[u8; 16],
    region_sectors: u64,
    log_records: u32,
    generation: u32,
    flags: u8,
) -> [u8; SECTOR] {
    let mut fs = FileSystem::new();
    fs.volume_id = *volume_id;
    fs.region_sectors = region_sectors;
    fs.log_records = log_records;
    fs.encode_sb6(FS_STATE_VERSION, generation, flags, 0, 0)
}

/// Test-only (R1, 2026-11-26): byte-compatibility check of the v5 writer.
/// For every log slot that holds a valid v5 record, decode it and re-encode
/// it with the production v5 encoder; likewise the superblock.  Returns
/// `(v5 records, of them byte-identical, superblock byte-identical, slots
/// or superblock that read as v6)`.  On an image written by the pre-v6
/// staging tool (c5acdf3f) this proves the restored writer produces the
/// exact bytes the old format has.
#[cfg(test)]
pub(crate) fn test_v5_byte_check() -> Result<(usize, usize, bool, usize), FsError> {
    FS.with_ref(|fs| {
        let mut v5 = 0;
        let mut same = 0;
        let mut v6 = 0;
        for slot in 0..fs.log_records {
            let mut raw = [0u8; RECORD_BYTES];
            fs.disk_read(fs.record_lba(slot), &mut raw)?;
            if looks_like_v6_record(slot, fs.log_records, &raw) {
                v6 += 1;
            }
            let Some(body) = decode_record5(slot, &raw) else {
                continue;
            };
            v5 += 1;
            let mut b = [0u8; REC6_BODY_LEN];
            b.copy_from_slice(&body);
            if encode_record(FS_STATE_VERSION_V5, &fs.volume_id, slot, &b)? == raw {
                same += 1;
            }
        }
        let mut sb = [0u8; SUPERBLOCK_BYTES];
        fs.disk_read(fs.region_base, &mut sb)?;
        let mut plain = sb;
        v5_crypt(0, &mut plain);
        if plain[SB_VERSION] != FS_STATE_VERSION_V5 {
            v6 += 1;
        }
        Ok((v5, same, sb, v6))
    })
    .map(|(v5, same, sb, v6)| (v5, same, test_reencode_sb5(&sb) == sb, v6))
}

/// Test-only: the mounted volume's on-disk format version.
#[cfg(test)]
pub(crate) fn test_disk_version() -> u8 {
    FS.with_ref(|fs| fs.disk_version)
}

/// Test-only: `(log_records, region_base)` for raw sector arithmetic.
#[cfg(test)]
pub(crate) fn test_geometry() -> (u32, u64) {
    FS.with_ref(|fs| (fs.log_records, fs.region_base))
}

/// Test-only: extent count of a file (fragmentation tests).
#[cfg(test)]
pub(crate) fn test_extent_count(path: &str) -> usize {
    let id = resolve_path(path).ok().flatten().unwrap_or(u16::MAX);
    FS.with_ref(|fs| fs.inodes.get(id as usize).map_or(0, |i| i.extents.len()))
}

/// Test-only: format a volume at legacy base 0 directly, bypassing the
/// `set_backend` OTA-window-avoidance logic (OTA-6, 2026-10-10). Simulates
/// a dev disk formatted by pre-N1 kernel code so the regression test for
/// "an existing legacy volume keeps mounting at base 0" can set up that
/// state before exercising the real `select_storage_backend` mount path.
#[cfg(test)]
pub(crate) fn test_format_legacy_base0() -> Result<(), FsError> {
    ensure_init()?;
    FS.with_mut(|fs| {
        fs.backend_kind = StorageBackendKind::VirtioBlk;
        let capacity = blk_virtio::capacity_sectors().ok_or(FsError::UnsupportedBackend)?;
        fs.configure_region(0, capacity);
        fs.format()
    })
}

// ---------------------------------------------------------------------------
// Log records: decoded view, validation, write, read
// ---------------------------------------------------------------------------

struct RecordView {
    rtype: u8,
    flags: u8,
    inode: u16,
    parent: u16,
    name: Vec<u8>,
    size: u64,
    mode: u16,
    inline: Vec<u8>,
    extents: Vec<Extent>,
    new_parent: u16,
    new_name: Vec<u8>,
    /// `R_MTIME`; only read from records that carry content or create a node.
    mtime_unix: u32,
}

impl FileSystem {
    fn record_lba(&self, slot: u32) -> u64 {
        self.region_base + SB_SECTORS + u64::from(slot) * RECORD_SECTORS
    }

    /// Serialise + HMAC + encrypt one record and append it at the next log
    /// slot.  THE commit point: callers write data first, then this.
    fn write_record(&mut self, r: &RecordView) -> Result<(), FsError> {
        // Wrap check FIRST: at slot 0 the live table is checkpointed under
        // a new generation (a bare bump would silently orphan every live
        // file — replay rejects older generations).  The checkpoint writes
        // through `write_record_raw` (no wrap branch) so it cannot recurse.
        let slot0 = u32::try_from(self.next_seq % u64::from(self.log_records)).unwrap_or(0);
        if self.next_seq > 0 && slot0 == 0 {
            self.checkpoint_log()?;
        }
        self.write_record_raw(r)
    }

    /// Encode + HMAC + encrypt + write one record at the next log slot.
    /// No wrap handling — `write_record` (the public-in-impl entry) owns
    /// that; the wrap checkpoint calls this directly.
    fn write_record_raw(&mut self, r: &RecordView) -> Result<(), FsError> {
        let seq = self.next_seq;
        let slot = u32::try_from(seq % u64::from(self.log_records)).unwrap_or(0);

        // v6 (2026-11-26): `buf` is the record BODY (the v5 layout without
        // its trailing tag); `encode_record` adds the tag (v6: SIV tag in
        // front; v5 while the migration is deferred, R1: trailing tag).
        let version = self.write_version();
        let mut buf = [0u8; REC6_BODY_LEN];
        buf[..4].copy_from_slice(&REC_MAGIC);
        buf[R_VERSION] = version;
        buf[R_TYPE] = r.rtype;
        buf[R_FLAGS] = r.flags;
        put_u64(&mut buf, R_SEQ, seq);
        put_u32(&mut buf, R_GENERATION, self.generation);
        put_u16(&mut buf, R_INODE, r.inode);
        put_u16(&mut buf, R_PARENT, r.parent);
        buf[R_NAME_LEN] = u8::try_from(r.name.len()).unwrap_or(u8::MAX);
        buf[R_NAME..R_NAME + r.name.len()].copy_from_slice(&r.name);
        put_u64(&mut buf, R_SIZE, r.size);
        put_u16(&mut buf, R_MODE, r.mode);
        put_u16(
            &mut buf,
            R_INLINE_LEN,
            u16::try_from(r.inline.len()).unwrap_or(u16::MAX),
        );
        put_u16(
            &mut buf,
            R_EXT_COUNT,
            u16::try_from(r.extents.len()).unwrap_or(u16::MAX),
        );
        let mut off = R_PAYLOAD;
        if r.rtype == REC_RENAME {
            put_u16(&mut buf, R_NEW_PARENT, r.new_parent);
            buf[R_NEW_NAME_LEN] = u8::try_from(r.new_name.len()).unwrap_or(u8::MAX);
            buf[R_NEW_NAME..R_NEW_NAME + r.new_name.len()].copy_from_slice(&r.new_name);
            // The tag MUST follow the rename payload: with off left at
            // R_PAYLOAD the tag lands at 71 and CLOBBERS new_parent /
            // new_name_len, and the reader then rejects the record
            // (nnl > MAX_NAME_LEN) — silently truncating the whole log tail
            // on next mount (found via offline log decode, 2026-08-30).
            off = R_NEW_NAME + MAX_NAME_LEN;
        } else {
            buf[off..off + r.inline.len()].copy_from_slice(&r.inline);
            off += r.inline.len();
            for e in &r.extents {
                put_u32(&mut buf, off, e.start);
                put_u32(&mut buf, off + 4, e.len);
                off += 8;
            }
        }
        // A v5 record (migration deferred) ends at its payload: no date there.
        if off <= R_MTIME {
            put_u32(&mut buf, R_MTIME, r.mtime_unix);
        }
        // Crypto review I-1 (2026-11-27): the scrub mark covers every slot a
        // record ever lands in, BEFORE the record (see `scrub_mark_before`).
        self.scrub_mark_before(slot)?;
        let raw = encode_record(version, &self.volume_id, slot, &buf)?;
        self.disk_write(self.record_lba(slot), &raw)?;
        self.next_seq += 1;
        Ok(())
    }

    /// Log-wrap checkpoint: rewrite the ENTIRE live state as fresh records
    /// under a new generation.  Without this, wrapping would orphan every
    /// pre-wrap file (replay rejects older generations).  Order matters:
    /// the superblock (new generation) is written FIRST.  This is the one
    /// wider-than-one-record loss window in EFS2; it exists because a wrap
    /// means the log was about to be overwritten anyway.  What a cut inside
    /// it does (efs2-followup-review F-5, 2026-11-26: it never formats):
    /// Correction (N-2 item 4 + efs2-review I-3/M-6, 2026-11-26, measured
    /// per sector by the host test `fs_wrap_power_cut_is_old_new_or_reported`):
    /// a cut inside the window does NOT simply format.  Cut after the
    /// opening superblock alone: the previous generation's log is still
    /// whole, and the mount recovers it (`try_previous_generation`).  Cut
    /// after k of the records: slot 0 onward is overwritten, the old state
    /// is gone, and the volume mounts the first k records — a partial tree
    /// (parents-first order means never an orphan, so never a format),
    /// reported as an incomplete checkpoint.  Cut after every record but
    /// before the closing superblock: complete, a clean mount.  Closing the
    /// k-records window needs a second log area (not done); the
    /// `SB_FLAG_CHECKPOINT_OPEN` superblock flag at least makes such a mount
    /// REPORTED rather than silent.  Each live file
    /// re-lands as a CreateFile/CreateDir carrying its full content state
    /// (inline bytes or FULL extent list), links as LINK records; inode ids
    /// are preserved so runtime handles stay stable across the wrap.
    fn checkpoint_log(&mut self) -> Result<(), FsError> {
        // efs2-review I-1 (2026-11-26): emit parents FIRST.  The writer used
        // to walk inode ids in order, and ids are reused lowest-slot-first,
        // so a child could land before its parent's CREATE_DIR.  This
        // kernel's replay tolerates that (N-2), but an older kernel booted by
        // an A/B fallback replays strictly in order and would format.  Order
        // now: every directory reachable from the root, breadth-first (one
        // CREATE_DIR each — directories have one name), then every file in
        // id order (CREATE on its first reachable name, LINK for the rest).
        // A directory NOT reachable from the root (a cycle an older kernel
        // let `mv` create, efs2-review I-2) has no path, so nothing can name
        // it; it and names inside it are left out instead of writing a log
        // no replay can apply.
        let plan = self.checkpoint_plan();
        // efs2-followup-review F-4 (2026-11-26): what the plan leaves out is
        // counted, never silent (`fs` shows it).  The mount re-attaches
        // detached cycles first (`reattach_detached`), so this stays zero
        // unless that failed (name clash, full volume).
        let planned: usize = plan.iter().map(|(_, names)| names.len()).sum();
        let live = self.dirents.iter().filter(|d| d.used).count();
        let dropped = u32::try_from(live.saturating_sub(planned)).unwrap_or(u32::MAX);
        // Guard: if the live state cannot fit in the log, the checkpoint
        // records would themselves wrap (infinite recursion via
        // write_record's wrap arm).  Fail loudly instead.
        let records: usize = plan
            .iter()
            .map(|(id, names)| {
                let f = &self.inodes[*id as usize];
                let content = if f.node_type == NodeType::File
                    && f.inline_data.as_ref().is_none_or(Vec::is_empty)
                    && f.extents.len() > RECORD_EXTENTS_WRITE_MAX
                {
                    1 + f.extents.len().div_ceil(RECORD_EXTENTS_WRITE_MAX)
                } else {
                    1
                };
                content + names.len() - 1
            })
            .sum();
        let records = u32::try_from(records).unwrap_or(u32::MAX);
        if records >= self.log_records {
            return Err(FsError::NoDirentSpace);
        }
        self.checkpoint_dropped = self.checkpoint_dropped.saturating_add(dropped);
        self.generation = self.generation.wrapping_add(1);
        // N-2 item 4 (2026-11-26): the opening superblock says "checkpoint
        // open" and how many records follow; the closing write below clears
        // it.  A cut in between leaves the flag set: the next mount falls
        // back to the previous generation when no record landed (I-3), and
        // otherwise reports the tree as incomplete unless all `records` are
        // there (M-6).
        self.write_superblock_flags(SB_FLAG_CHECKPOINT_OPEN, records)?;
        for (id, names) in plan {
            self.checkpoint_inode(id, &names)?;
        }
        self.write_superblock()?;
        // The closing write above cleared the "checkpoint open" bit; a
        // still-unacknowledged mount report survives it (F-2, 2026-11-26).
        if self.pending_report == 0 {
            self.flag_clear_pending = false;
        }
        self.checkpoint_open = false;
        Ok(())
    }

    /// Parents-first checkpoint order (see `checkpoint_log`): `(inode,
    /// dirent slots naming it)`, every slot's parent emitted earlier.
    /// Bounded: one pass over the dirents to sort, one visit per directory,
    /// no recursion.
    fn checkpoint_plan(&self) -> Vec<(u16, Vec<usize>)> {
        let mut by_parent: Vec<usize> = (0..self.dirents.len())
            .filter(|&i| self.dirents[i].used)
            .collect();
        by_parent.sort_by_key(|&i| (self.dirents[i].parent_inode, i));
        let mut reachable = alloc::vec![false; self.inodes.len()];
        reachable[ROOT_INODE as usize] = true;
        let mut plan: Vec<(u16, Vec<usize>)> = Vec::new();
        let mut queue: Vec<u16> = alloc::vec![ROOT_INODE];
        let mut head = 0usize;
        while head < queue.len() {
            let dir = queue[head];
            head += 1;
            let start = by_parent.partition_point(|&i| self.dirents[i].parent_inode < dir);
            for &i in &by_parent[start..] {
                let d = &self.dirents[i];
                if d.parent_inode != dir {
                    break;
                }
                let c = d.child_inode as usize;
                let is_dir = self
                    .inodes
                    .get(c)
                    .is_some_and(|n| n.used && n.node_type == NodeType::Directory);
                if is_dir && !reachable[c] {
                    reachable[c] = true;
                    queue.push(d.child_inode);
                    plan.push((d.child_inode, alloc::vec![i]));
                }
            }
        }
        for id in 1..self.inodes.len() {
            let f = &self.inodes[id];
            if !f.used || f.node_type != NodeType::File {
                continue;
            }
            let Ok(inode_id) = u16::try_from(id) else {
                continue;
            };
            let names: Vec<usize> = (0..self.dirents.len())
                .filter(|&i| {
                    let d = &self.dirents[i];
                    d.used && d.child_inode == inode_id && reachable[d.parent_inode as usize]
                })
                .collect();
            if !names.is_empty() {
                plan.push((inode_id, names));
            }
        }
        plan
    }

    /// Write one inode's checkpoint records: CREATE (with its full content
    /// state) on `names[0]`, LINK for every further name.
    fn checkpoint_inode(&mut self, inode_id: u16, names: &[usize]) -> Result<(), FsError> {
        let id = inode_id as usize;
        let (node_type, mode, size, inline, extents, logged, mtime_unix) = {
            let f = &self.inodes[id];
            (
                f.node_type,
                f.mode,
                f.size,
                f.inline_data.clone(),
                f.extents.clone(),
                f.logged_extents,
                f.mtime_unix,
            )
        };
        for (n, &slot) in names.iter().enumerate() {
            let d = &self.dirents[slot];
            let name = d.name[..d.name_len as usize].to_vec();
            let parent = d.parent_inode;
            if n == 0 {
                let is_dir = node_type == NodeType::Directory;
                if is_dir
                    || !inline.clone().unwrap_or_default().is_empty()
                    || extents.len() <= RECORD_EXTENTS_WRITE_MAX
                {
                    self.write_record_raw(&RecordView {
                        rtype: if is_dir {
                            REC_CREATE_DIR
                        } else {
                            REC_CREATE_FILE
                        },
                        flags: 0,
                        inode: inode_id,
                        parent,
                        name,
                        size: if is_dir { 0 } else { size },
                        mode,
                        inline: inline.clone().unwrap_or_default(),
                        extents: if is_dir { Vec::new() } else { extents.clone() },
                        new_parent: 0,
                        new_name: Vec::new(),
                        mtime_unix,
                    })?;
                } else {
                    // Extent list longer than one record (fragmented):
                    // create empty, then EXTEND(ADD) chunks, last one
                    // carrying the size.
                    self.write_record_raw(&RecordView {
                        rtype: REC_CREATE_FILE,
                        flags: 0,
                        inode: inode_id,
                        parent,
                        name,
                        size: 0,
                        mode,
                        inline: Vec::new(),
                        extents: Vec::new(),
                        new_parent: 0,
                        new_name: Vec::new(),
                        mtime_unix,
                    })?;
                    let mut off = 0usize;
                    while off < extents.len() {
                        let end = (off + RECORD_EXTENTS_WRITE_MAX).min(extents.len());
                        self.write_record_raw(&RecordView {
                            rtype: REC_EXTEND,
                            flags: 0,
                            inode: inode_id,
                            parent: 0,
                            name: Vec::new(),
                            size: if end == extents.len() { size } else { 0 },
                            mode: 0,
                            inline: Vec::new(),
                            extents: extents[off..end].to_vec(),
                            new_parent: 0,
                            new_name: Vec::new(),
                            mtime_unix,
                        })?;
                        off = end;
                    }
                }
            } else {
                // Hard link: additional dirent for the same inode.
                self.write_record_raw(&RecordView {
                    rtype: REC_LINK,
                    flags: 0,
                    inode: inode_id,
                    parent,
                    name,
                    size: 0,
                    mode: 0,
                    inline: Vec::new(),
                    extents: Vec::new(),
                    new_parent: 0,
                    new_name: Vec::new(),
                    mtime_unix: 0,
                })?;
            }
        }
        let f = &mut self.inodes[id];
        f.logged_extents = logged.min(f.extents.len());
        Ok(())
    }

    /// Read + decrypt + structurally validate one record slot.  `Ok(None)` =
    /// not a valid current-generation record (end of log, torn tail, or
    /// pre-wrap residue) — the caller stops the scan there.
    ///
    /// v6 (2026-11-26): the slot is read under the v6 format; a v5 volume
    /// (not yet migrated) under the v5 formula; a volume whose migration is
    /// in progress under v6, then v5, then from the migration's scratch copy
    /// of the one record in flight (`migrate_to_v6`) — so a power cut
    /// anywhere inside the migration replays exactly the same records.
    ///
    /// Crypto review I-2 (2026-11-27): a record also counts only in the slot
    /// its seq maps to (`seq % log_records == slot` — every writer puts it
    /// there; for v6 the MAC binds the slot as well, for v5 the positional
    /// keystream did).  The decrypted body is zeroized after parsing (M-6).
    fn read_record(&self, slot: u32) -> Result<Option<(u64, RecordView)>, FsError> {
        use zeroize::Zeroize;
        let mut raw = [0u8; RECORD_BYTES];
        self.disk_read(self.record_lba(slot), &mut raw)?;
        let Some(mut body) = self.decode_slot(slot, &raw)? else {
            return Ok(None);
        };
        let parsed = parse_record_body(&body);
        body.zeroize();
        let Some((seq, generation, view)) = parsed else {
            return Ok(None);
        };
        if generation != self.generation
            || seq % u64::from(self.log_records.max(1)) != u64::from(slot)
        {
            return Ok(None);
        }
        Ok(Some((seq, view)))
    }

    /// The authenticated v6-layout body (version byte as stored) of `raw`
    /// read from `slot`, under whichever format the volume allows now.
    fn decode_slot(&self, slot: u32, raw: &[u8; RECORD_BYTES]) -> Result<Option<Vec<u8>>, FsError> {
        if self.disk_version == FS_STATE_VERSION_V5 && !self.migrating {
            return Ok(decode_record5(slot, raw));
        }
        if let Some(body) = decode_record6(&self.volume_id, slot, raw) {
            return Ok(Some(body));
        }
        if !self.migrating {
            return Ok(None);
        }
        if let Some(body) = decode_record5(slot, raw) {
            return Ok(Some(body));
        }
        Ok(self.scratch_for(slot)?.map(|(body, _)| body))
    }

    /// The migration's scratch copy, when it is a valid v6 record that
    /// belongs to `slot` (its seq maps there): `(body, raw)`.
    fn scratch_for(&self, slot: u32) -> Result<Option<(Vec<u8>, [u8; RECORD_BYTES])>, FsError> {
        if self.scratch_lba == 0 {
            return Ok(None);
        }
        let mut raw = [0u8; RECORD_BYTES];
        self.disk_read(self.scratch_lba, &mut raw)?;
        // The scratch copy was encoded for the slot it belongs to: it
        // verifies only when asked for that slot.
        let Some(body) = decode_record6(&self.volume_id, slot, &raw) else {
            return Ok(None);
        };
        let Some((seq, _, _)) = parse_record_body(&body) else {
            return Ok(None);
        };
        if seq % u64::from(self.log_records.max(1)) != u64::from(slot) {
            return Ok(None);
        }
        Ok(Some((body, raw)))
    }
}

/// Encode one log record body (version byte already set to `version`) for
/// `slot` in on-disk format `version` (R1, 2026-11-26: one entry point, the
/// two formulas of `efs2_siv::MetaStream`).
fn encode_record(
    version: u8,
    volume_id: &[u8; VOLUME_ID_LEN],
    slot: u32,
    body: &[u8; REC6_BODY_LEN],
) -> Result<[u8; RECORD_BYTES], FsError> {
    if body[R_VERSION] != version {
        return Err(FsError::Corrupted);
    }
    match version {
        FS_STATE_VERSION => Ok(encode_record6(volume_id, slot, body)),
        FS_STATE_VERSION_V5 => encode_record5(slot, body).ok_or(FsError::Corrupted),
        _ => Err(FsError::Corrupted),
    }
}

/// v5 record encode — ONLY while the v6 migration is deferred by OTA
/// probation (R1, 2026-11-26), and for the test fixtures.  The pre-v6
/// layout byte for byte: header + payload, the HMAC tag right after the
/// payload (`record_payload_end`), zero padding, the whole 4 KiB under the
/// v5 positional stream at index `1 + slot`.  This is the P-1 format: its
/// padding exposes keystream for the neighbouring slots (documented).
fn encode_record5(slot: u32, body: &[u8; REC6_BODY_LEN]) -> Option<[u8; RECORD_BYTES]> {
    let off = record_payload_end(body)?;
    if off + 32 > RECORD_BYTES {
        return None;
    }
    let mut buf = [0u8; RECORD_BYTES];
    buf[..off].copy_from_slice(&body[..off]);
    let tag = hmac_tag(&buf[..off]);
    buf[off..off + 32].copy_from_slice(&tag);
    v5_crypt(1 + u64::from(slot), &mut buf);
    Some(buf)
}

/// v6 record encode: SIV tag over `label || volume id || slot || body`
/// (2026-11-27, crypto review I-2: bound to its slot and volume), tag in
/// clear, body encrypted (`efs2_siv`).
fn encode_record6(
    volume_id: &[u8; VOLUME_ID_LEN],
    slot: u32,
    body: &[u8; REC6_BODY_LEN],
) -> [u8; RECORD_BYTES] {
    let tag = mac6(
        efs2_siv::MAC_LABEL_RECORD,
        &record_binding(volume_id, slot),
        body,
    );
    let mut raw = [0u8; RECORD_BYTES];
    raw[..REC6_BODY].copy_from_slice(&tag);
    raw[REC6_BODY..].copy_from_slice(body);
    siv_crypt(efs2_siv::DOMAIN_RECORD, &tag, &mut raw[REC6_BODY..]);
    raw
}

/// v6 record decode: the authenticated body, or `None` (not a v6 record,
/// torn, tampered, another key, ANOTHER SLOT or ANOTHER VOLUME — crypto
/// review I-2, 2026-11-27).  The HMAC covers the binding and the whole body,
/// padding included, and is checked BEFORE any field is parsed.  A rejected
/// body is zeroized (M-6).
fn decode_record6(
    volume_id: &[u8; VOLUME_ID_LEN],
    slot: u32,
    raw: &[u8; RECORD_BYTES],
) -> Option<Vec<u8>> {
    use zeroize::Zeroize;
    let mut tag = [0u8; 32];
    tag.copy_from_slice(&raw[..REC6_BODY]);
    let mut body = raw[REC6_BODY..].to_vec();
    siv_crypt(efs2_siv::DOMAIN_RECORD, &tag, &mut body);
    let want = mac6(
        efs2_siv::MAC_LABEL_RECORD,
        &record_binding(volume_id, slot),
        &body,
    );
    if !ct_eq_32(&want, &tag) || body[R_VERSION] != FS_STATE_VERSION {
        body.zeroize();
        return None;
    }
    Some(body)
}

/// Crypto review M-1 (2026-11-27): does `raw`, read from `slot`, decrypt
/// under this key to a v6 record header that maps to `slot`?  Used on a
/// volume whose superblock says v5, where the v6 volume id is unknown (a
/// replayed v5 superblock destroyed it), so the MAC cannot be checked.
/// Structural, not cryptographic: the 4-byte magic, version 6, a valid
/// payload end and `seq % log_records == slot` under the record's own SIV
/// keystream.  A genuine v6 record always passes; random or v5 data passes
/// with probability ~2^-40 per slot (with encryption off a v5 record cannot
/// pass: bytes 32..37 of a v5 record lie inside its name, which can never
/// hold the control byte 0x06).
fn looks_like_v6_record(slot: u32, log_records: u32, raw: &[u8; RECORD_BYTES]) -> bool {
    use zeroize::Zeroize;
    let mut tag = [0u8; 32];
    tag.copy_from_slice(&raw[..REC6_BODY]);
    const HEAD: usize = R_PAYLOAD + 2 * MAX_NAME_LEN + 8;
    let mut head = [0u8; HEAD];
    head.copy_from_slice(&raw[REC6_BODY..REC6_BODY + HEAD]);
    siv_crypt(efs2_siv::DOMAIN_RECORD, &tag, &mut head);
    let ok = head[..4] == REC_MAGIC
        && head[R_VERSION] == FS_STATE_VERSION
        && record_payload_end(&head).is_some()
        && get_u64(&head, R_SEQ) % u64::from(log_records.max(1)) == u64::from(slot);
    head.zeroize();
    ok
}

/// v5 record decode (READ ONLY — the migration source): decrypt with the
/// v5 positional formula at `slot`, check the v5 trailing tag, and return
/// the body re-laid as v6 (tag bytes zeroed, version byte still 5).
fn decode_record5(slot: u32, raw: &[u8; RECORD_BYTES]) -> Option<Vec<u8>> {
    let mut buf = *raw;
    v5_crypt(1 + u64::from(slot), &mut buf);
    if buf[R_VERSION] != FS_STATE_VERSION_V5 {
        return None;
    }
    let off = record_payload_end(&buf)?;
    if off + 32 > RECORD_BYTES {
        return None;
    }
    let tag = hmac_tag(&buf[..off]);
    if !ct_eq_32(&tag, buf[off..off + 32].try_into().ok()?) {
        return None;
    }
    let mut body = alloc::vec![0u8; REC6_BODY_LEN];
    body[..off].copy_from_slice(&buf[..off]);
    Some(body)
}

/// End of a record's header + payload (where the v5 tag starts), from its
/// plaintext header, or `None` when the lengths are out of range.
fn record_payload_end(buf: &[u8]) -> Option<usize> {
    if buf.len() < R_PAYLOAD || buf[..4] != REC_MAGIC {
        return None;
    }
    let rtype = buf[R_TYPE];
    if !(REC_CREATE_FILE..=REC_UNLINK).contains(&rtype) {
        return None;
    }
    let name_len = buf[R_NAME_LEN] as usize;
    let inline_len = get_u16(buf, R_INLINE_LEN) as usize;
    let ext_count = get_u16(buf, R_EXT_COUNT) as usize;
    if name_len > MAX_NAME_LEN || inline_len > INLINE_MAX || ext_count > MAX_RECORD_EXTENTS {
        return None;
    }
    let off = if rtype == REC_RENAME {
        if buf[R_NEW_NAME_LEN] as usize > MAX_NAME_LEN {
            return None;
        }
        R_NEW_NAME + MAX_NAME_LEN
    } else {
        R_PAYLOAD + inline_len + ext_count * 8
    };
    (off <= REC6_BODY_LEN).then_some(off)
}

/// Parse an authenticated record body (either version's layout):
/// `(seq, generation, view)`.
fn parse_record_body(buf: &[u8]) -> Option<(u64, u32, RecordView)> {
    let off = record_payload_end(buf)?;
    let rtype = buf[R_TYPE];
    let name_len = buf[R_NAME_LEN] as usize;
    let inline_len = get_u16(buf, R_INLINE_LEN) as usize;
    let ext_count = get_u16(buf, R_EXT_COUNT) as usize;
    let mut new_parent = 0u16;
    let mut new_name = Vec::new();
    let mut inline = Vec::new();
    let mut extents = Vec::new();
    if rtype == REC_RENAME {
        new_parent = get_u16(buf, R_NEW_PARENT);
        let nnl = buf[R_NEW_NAME_LEN] as usize;
        new_name.extend_from_slice(&buf[R_NEW_NAME..R_NEW_NAME + nnl]);
    } else {
        let mut o = R_PAYLOAD;
        inline.extend_from_slice(&buf[o..o + inline_len]);
        o += inline_len;
        for _ in 0..ext_count {
            extents.push(Extent {
                start: get_u32(buf, o),
                len: get_u32(buf, o + 4),
            });
            o += 8;
        }
        debug_assert_eq!(o, off);
    }
    let view = RecordView {
        rtype,
        flags: buf[R_FLAGS],
        inode: get_u16(buf, R_INODE),
        parent: get_u16(buf, R_PARENT),
        name: buf[R_NAME..R_NAME + name_len].to_vec(),
        size: get_u64(buf, R_SIZE),
        mode: get_u16(buf, R_MODE),
        inline,
        extents,
        new_parent,
        new_name,
        mtime_unix: if off <= R_MTIME && buf.len() >= REC6_BODY_LEN {
            get_u32(buf, R_MTIME)
        } else {
            0
        },
    };
    Some((get_u64(buf, R_SEQ), get_u32(buf, R_GENERATION), view))
}

// ---------------------------------------------------------------------------
// Extent allocator (free list rebuilt from the log at mount)
// ---------------------------------------------------------------------------

impl FileSystem {
    /// Rebuild the free list: data area minus the union of all file extents.
    /// Never trusted from disk — this is what makes extents orphaned by a
    /// crash (data written, commit record lost) self-healing.
    fn rebuild_free_list(&mut self) {
        // Clamp rather than wrap: a >2 TiB region simply goes underused.
        let total = u32::try_from(self.data_sectors).unwrap_or(u32::MAX);
        let total = total - total % EXTENT_UNIT_U32;
        let mut used: Vec<Extent> = Vec::new();
        for f in &self.inodes {
            if f.used {
                used.extend_from_slice(&f.extents);
            }
        }
        used.sort_by_key(|e| e.start);
        self.free.clear();
        let mut cursor = 0u32;
        for e in used {
            if e.start > cursor {
                self.free.push(Extent {
                    start: cursor,
                    len: e.start - cursor,
                });
            }
            cursor = cursor.max(e.start.saturating_add(e.len));
        }
        if cursor < total {
            self.free.push(Extent {
                start: cursor,
                len: total - cursor,
            });
        }
    }

    /// Allocate `units` extent units.  Tail-adjacency preference: if the free
    /// run starting exactly at `tail_end` fits, take from it (sequential
    /// writes merge into one extent); otherwise first-fit.
    fn alloc_units(&mut self, units: usize, tail_end: Option<u32>) -> Option<Extent> {
        let need = u32::try_from(units.saturating_mul(EXTENT_UNIT)).ok()?;
        let pick = if let Some(tail) = tail_end {
            self.free
                .iter()
                .position(|r| r.start == tail && r.len >= need)
                .or_else(|| self.free.iter().position(|r| r.len >= need))?
        } else {
            self.free.iter().position(|r| r.len >= need)?
        };
        let start = self.free[pick].start;
        self.free[pick].start += need;
        self.free[pick].len -= need;
        if self.free[pick].len == 0 {
            self.free.remove(pick);
        }
        Some(Extent { start, len: need })
    }

    /// Return an extent to the free list, merging with adjacent runs so the
    /// list does not fragment into unit-sized slivers.
    fn free_extent(&mut self, e: Extent) {
        if e.len == 0 {
            return;
        }
        let pos = self.free.partition_point(|f| f.start < e.start);
        self.free.insert(pos, e);
        if pos + 1 < self.free.len()
            && self.free[pos].start + self.free[pos].len == self.free[pos + 1].start
        {
            self.free[pos].len += self.free[pos + 1].len;
            self.free.remove(pos + 1);
        }
        if pos > 0 && self.free[pos - 1].start + self.free[pos - 1].len == self.free[pos].start {
            self.free[pos - 1].len += self.free[pos].len;
            self.free.remove(pos);
        }
    }

    fn free_extents_of(&mut self, inode_id: u16) {
        let extents = core::mem::take(&mut self.inodes[inode_id as usize].extents);
        for e in extents {
            self.free_extent(e);
        }
        let f = &mut self.inodes[inode_id as usize];
        f.logged_extents = 0;
    }

    /// Map a file-relative sector to an absolute device LBA.
    fn file_sector_lba(&self, inode_id: u16, file_sector: u64) -> Option<u64> {
        self.file_sector_run(inode_id, file_sector)
            .map(|(lba, _)| lba)
    }

    /// Like `file_sector_lba`, plus how many sectors (this one included)
    /// follow it on the device, so whole-sector I/O can go out as one request.
    fn file_sector_run(&self, inode_id: u16, file_sector: u64) -> Option<(u64, u64)> {
        let mut cursor = 0u64;
        for e in &self.inode_ref(inode_id).ok()?.extents {
            let len = u64::from(e.len);
            if file_sector < cursor + len {
                let into = file_sector - cursor;
                return Some((self.data_base + u64::from(e.start) + into, len - into));
            }
            cursor += len;
        }
        None
    }

    /// The whole sectors at file byte `pos` that one device request can
    /// cover: at most `left` bytes and one extent unit (the scratch size).
    /// `None` when `pos` is not on a sector or less than a sector is left.
    fn whole_run(
        &self,
        inode_id: u16,
        pos: u64,
        left: usize,
    ) -> Result<Option<(u64, usize)>, FsError> {
        if !pos.is_multiple_of(SECTOR as u64) || left < SECTOR {
            return Ok(None);
        }
        let (lba, run) = self
            .file_sector_run(inode_id, pos / SECTOR as u64)
            .ok_or(FsError::Corrupted)?;
        let sectors = (left / SECTOR)
            .min(EXTENT_UNIT)
            .min(usize::try_from(run).unwrap_or(EXTENT_UNIT));
        Ok(Some((lba, sectors * SECTOR)))
    }
}

// ---------------------------------------------------------------------------
// Data-area I/O (encrypted; write path used by fresh writes and chunk RMW)
// ---------------------------------------------------------------------------

/// BSS scratch for bulk data writes (one extent unit).  Kept off the stack;
/// callers serialise through the FS singleton.
struct CryptScratch {
    inner: UnsafeCell<[u8; EXTENT_UNIT * SECTOR]>,
}

// Safety: CRYPT_SCRATCH is only used inside the FS singleton's serialized write path.
unsafe impl Sync for CryptScratch {}

static CRYPT_SCRATCH: CryptScratch = CryptScratch {
    inner: UnsafeCell::new([0; EXTENT_UNIT * SECTOR]),
};

impl FileSystem {
    /// Write `data` into the given extents (fresh content): data-first into
    /// the data area, NO record here — the caller's EXTEND/CREATE record is
    /// the commit point.  The last unit is zero-padded to a sector boundary;
    /// padding past EOF is never observable (reads clamp to size).
    fn write_data_units(&self, extents: &[Extent], data: &[u8]) -> Result<(), FsError> {
        let mut done = 0usize;
        for e in extents {
            let mut off_in_unit = 0usize;
            let unit_bytes = e.len as usize * SECTOR;
            while off_in_unit < unit_bytes && done < data.len() {
                // Cap each burst at the scratch size (one extent unit) —
                // an allocated run may span many units.
                let take = (unit_bytes - off_in_unit)
                    .min(data.len() - done)
                    .min(EXTENT_UNIT * SECTOR);
                let sectors = take.div_ceil(SECTOR);
                // Safety: FS-singleton serialization; take <= EXTENT_UNIT*SECTOR capped above.
                let scratch = unsafe { &mut *CRYPT_SCRATCH.inner.get() };
                scratch[..sectors * SECTOR].fill(0);
                scratch[..take].copy_from_slice(&data[done..done + take]);
                let lba = self.data_base + u64::from(e.start) + (off_in_unit / SECTOR) as u64;
                crypt_sectors(
                    DATA_NONCE,
                    lba - self.data_base,
                    &mut scratch[..sectors * SECTOR],
                );
                self.disk_write(lba, &scratch[..sectors * SECTOR])?;
                done += take;
                off_in_unit += sectors * SECTOR;
            }
        }
        if done < data.len() {
            return Err(FsError::NoBlockSpace);
        }
        Ok(())
    }

    /// Random-access write into an extent-backed file, handling misaligned
    /// head/tail sectors with read-modify-write (the lesson of the bigfs
    /// `sync` bug, 2026-08-30: a blind sector-aligned write from a
    /// misaligned offset destroys the previous tail bytes).
    ///
    /// Whole sectors go out in runs of up to one extent unit (2026-12-22):
    /// one request per sector held a large DICOM object to under 1 MB/s.
    fn write_data_at(&self, inode_id: u16, offset: u64, data: &[u8]) -> Result<(), FsError> {
        let mut done = 0usize;
        while done < data.len() {
            let pos = offset + done as u64;
            if let Some((lba, n)) = self.whole_run(inode_id, pos, data.len() - done)? {
                // Safety: FS-singleton serialization; n <= EXTENT_UNIT*SECTOR.
                let scratch = unsafe { &mut (&mut *CRYPT_SCRATCH.inner.get())[..n] };
                scratch.copy_from_slice(&data[done..done + n]);
                crypt_sectors(DATA_NONCE, lba - self.data_base, scratch);
                self.disk_write(lba, scratch)?;
                done += n;
                continue;
            }
            let file_sector = pos / SECTOR as u64;
            let sector_off = usize::try_from(pos % SECTOR as u64).unwrap_or(0);
            let n = (SECTOR - sector_off).min(data.len() - done);
            let lba = self
                .file_sector_lba(inode_id, file_sector)
                .ok_or(FsError::Corrupted)?;
            let mut one = [0u8; SECTOR];
            self.disk_read(lba, &mut one)?;
            crypt_sectors(DATA_NONCE, lba - self.data_base, &mut one);
            one[sector_off..sector_off + n].copy_from_slice(&data[done..done + n]);
            crypt_sectors(DATA_NONCE, lba - self.data_base, &mut one);
            self.disk_write(lba, &one)?;
            done += n;
        }
        Ok(())
    }

    /// Zero-fill [`from_byte`, `to_byte`) of an extent-backed file (sparse-gap
    /// and preallocate semantics, EFS1 parity: never-written bytes read as
    /// zeros).  Sector-wise via the RMW-capable path is correct but 2x I/O;
    /// the gap is usually large and zero, so write zeros directly for whole
    /// sectors and RMW the partial edges.
    fn zero_fill_range(&self, inode_id: u16, from: u64, to: u64) -> Result<(), FsError> {
        if from >= to {
            return Ok(());
        }
        let mut pos = from;
        while pos < to {
            let left = usize::try_from(to - pos).unwrap_or(usize::MAX);
            if let Some((lba, n)) = self.whole_run(inode_id, pos, left)? {
                // Safety: FS-singleton serialization; n <= EXTENT_UNIT*SECTOR.
                let scratch = unsafe { &mut (&mut *CRYPT_SCRATCH.inner.get())[..n] };
                scratch.fill(0);
                crypt_sectors(DATA_NONCE, lba - self.data_base, scratch);
                self.disk_write(lba, scratch)?;
                pos += n as u64;
                continue;
            }
            let file_sector = pos / SECTOR as u64;
            let sector_off = usize::try_from(pos % SECTOR as u64).unwrap_or(0);
            let n = (SECTOR - sector_off).min(left);
            let lba = self
                .file_sector_lba(inode_id, file_sector)
                .ok_or(FsError::Corrupted)?;
            // Partial edge: preserve the rest of the sector.
            let mut one = [0u8; SECTOR];
            self.disk_read(lba, &mut one)?;
            crypt_sectors(DATA_NONCE, lba - self.data_base, &mut one);
            one[sector_off..sector_off + n].fill(0);
            crypt_sectors(DATA_NONCE, lba - self.data_base, &mut one);
            self.disk_write(lba, &one)?;
            pos += n as u64;
        }
        Ok(())
    }

    /// Read into `out` starting at file byte `offset`; returns bytes read
    /// (short at EOF).  Extent-backed files read straight into `out` and
    /// decrypt in place.
    fn read_data_at(&self, inode_id: u16, offset: u64, out: &mut [u8]) -> Result<usize, FsError> {
        let size = self.inode_ref(inode_id)?.size;
        if offset >= size {
            return Ok(0);
        }
        // `fs salvage` (2026-11-27): extent bytes carry no integrity tag, and
        // on a log with a hole a unit this prefix's file points at may have
        // been freed and reused by a lost or later record — it would decrypt
        // (same data key, same LBA keystream) to ANOTHER file's bytes and read
        // as valid.  Refused as an error; inline bytes (inside a MAC'd record)
        // are read normally.
        if self.salvage {
            return Err(FsError::Corrupted);
        }
        let want = usize::try_from((size - offset).min(out.len() as u64)).unwrap_or(0);
        let mut done = 0usize;
        while done < want {
            let pos = offset + done as u64;
            if let Some((lba, n)) = self.whole_run(inode_id, pos, want - done)? {
                let run = &mut out[done..done + n];
                self.disk_read(lba, run)?;
                crypt_sectors(DATA_NONCE, lba - self.data_base, run);
                done += n;
                continue;
            }
            let file_sector = pos / SECTOR as u64;
            let sector_off = usize::try_from(pos % SECTOR as u64).unwrap_or(0);
            let n = (SECTOR - sector_off).min(want - done);
            let lba = self
                .file_sector_lba(inode_id, file_sector)
                .ok_or(FsError::Corrupted)?;
            let mut one = [0u8; SECTOR];
            self.disk_read(lba, &mut one)?;
            crypt_sectors(DATA_NONCE, lba - self.data_base, &mut one);
            out[done..done + n].copy_from_slice(&one[sector_off..sector_off + n]);
            done += n;
        }
        Ok(done)
    }
}

// ---------------------------------------------------------------------------
// Replay + validation (tamper discipline ported from validate_loaded_state)
// ---------------------------------------------------------------------------

impl FileSystem {
    /// Validate one decoded record against the CURRENT replay state before
    /// applying it.  Every field is checked — a record is attacker-planted
    /// ciphertext until proven otherwise (all-zero HMAC key images are
    /// forgeable by construction when encryption is disabled).
    fn validate_record(&self, r: &RecordView) -> Result<(), FsError> {
        if !r.name.is_empty() {
            let ok = core::str::from_utf8(&r.name).is_ok_and(|n| validate_component(n).is_ok());
            if !ok {
                return Err(FsError::Corrupted);
            }
        }
        let parent_ok = {
            let p = self.inodes.get(r.parent as usize);
            matches!(p, Some(i) if i.used && i.node_type == NodeType::Directory)
        };
        match r.rtype {
            REC_CREATE_FILE | REC_CREATE_DIR => {
                if r.name.is_empty() || !parent_ok {
                    return Err(FsError::Corrupted);
                }
                let id = r.inode as usize;
                if id >= MAX_FILES || self.inodes[id].used {
                    return Err(FsError::Corrupted);
                }
                if self.dirents.iter().any(|d| {
                    d.used
                        && d.parent_inode == r.parent
                        && d.name[..d.name_len as usize] == r.name[..]
                }) {
                    return Err(FsError::Corrupted);
                }
                if r.rtype == REC_CREATE_FILE {
                    self.validate_content(r)?;
                }
                Ok(())
            }
            REC_WRITE_INLINE => {
                if !self.file_inode_ok(r.inode) || r.inline.len() > INLINE_MAX {
                    return Err(FsError::Corrupted);
                }
                if r.inline.len() as u64 != r.size {
                    return Err(FsError::Corrupted);
                }
                Ok(())
            }
            REC_EXTEND | REC_TRUNCATE => {
                if !self.file_inode_ok(r.inode) {
                    return Err(FsError::Corrupted);
                }
                if r.rtype == REC_EXTEND {
                    self.validate_extents(&r.extents)?;
                }
                Ok(())
            }
            REC_CHMOD => {
                if !self.inode_ok(r.inode) {
                    return Err(FsError::Corrupted);
                }
                Ok(())
            }
            REC_RENAME => {
                if r.name.is_empty() || r.new_name.is_empty() {
                    return Err(FsError::Corrupted);
                }
                let nn_ok =
                    core::str::from_utf8(&r.new_name).is_ok_and(|s| validate_component(s).is_ok());
                if !nn_ok {
                    return Err(FsError::Corrupted);
                }
                let p = self.inodes.get(r.new_parent as usize);
                if !matches!(p, Some(i) if i.used && i.node_type == NodeType::Directory) {
                    return Err(FsError::Corrupted);
                }
                // efs2-followup-review F-1 (2026-11-26): a directory moved
                // into its own subtree is NOT refused at replay.  The API
                // refuses new ones (`op_move_rename_node`), but a volume an
                // older kernel let `mv /var /var/log/old` still holds such a
                // record, and refusing it made that whole volume fail to
                // mount.  It mounts; the detached cycle is re-attached under
                // `/lost+found` right after the mount (`reattach_detached`).
                Ok(())
            }
            REC_LINK => {
                if r.name.is_empty() || !parent_ok || !self.file_inode_ok(r.inode) {
                    return Err(FsError::Corrupted);
                }
                Ok(())
            }
            REC_UNLINK => {
                if r.name.is_empty() {
                    return Err(FsError::Corrupted);
                }
                Ok(())
            }
            _ => Err(FsError::Corrupted),
        }
    }

    /// Is directory `dir` the directory `ancestor` or inside its subtree?
    /// Walks the parent links up to the root (directories have exactly one
    /// name), at most `MAX_FILES` steps, no recursion.  A chain that never
    /// reaches the root (already detached, or a loop) counts as "inside":
    /// the caller refuses.
    fn dir_within(&self, dir: u16, ancestor: u16) -> bool {
        let mut cur = dir;
        for _ in 0..=MAX_FILES {
            if cur == ancestor {
                return true;
            }
            if cur == ROOT_INODE {
                return false;
            }
            match self.dirents.iter().find(|d| d.used && d.child_inode == cur) {
                Some(d) => cur = d.parent_inode,
                None => return true,
            }
        }
        true
    }

    fn inode_ok(&self, inode_id: u16) -> bool {
        matches!(self.inodes.get(inode_id as usize), Some(i) if i.used)
    }

    fn file_inode_ok(&self, inode_id: u16) -> bool {
        matches!(self.inodes.get(inode_id as usize), Some(i) if i.used && i.node_type == NodeType::File)
    }

    /// Extents must sit inside the data area and be unit-aligned.
    fn validate_extents(&self, extents: &[Extent]) -> Result<(), FsError> {
        for e in extents {
            if e.len == 0 || e.len % EXTENT_UNIT_U32 != 0 || e.start % EXTENT_UNIT_U32 != 0 {
                return Err(FsError::Corrupted);
            }
            if u64::from(e.start) + u64::from(e.len) > self.data_sectors {
                return Err(FsError::Corrupted);
            }
        }
        Ok(())
    }

    fn validate_content(&self, r: &RecordView) -> Result<(), FsError> {
        if r.inline.is_empty() {
            self.validate_extents(&r.extents)?;
            let covered: u64 = r.extents.iter().map(|e| u64::from(e.len)).sum();
            if (covered * SECTOR as u64) < r.size {
                return Err(FsError::Corrupted);
            }
        } else if r.inline.len() > INLINE_MAX || r.inline.len() as u64 != r.size {
            return Err(FsError::Corrupted);
        }
        Ok(())
    }

    /// Apply a validated record.  Shared by replay and (indirectly, via
    /// write-record-then-apply) the runtime path, so runtime and remount can
    /// never diverge in semantics.
    fn apply_record(&mut self, r: &RecordView) {
        match r.rtype {
            REC_CREATE_FILE | REC_CREATE_DIR => {
                let id = r.inode as usize;
                let f = &mut self.inodes[id];
                f.used = true;
                f.node_type = if r.rtype == REC_CREATE_DIR {
                    NodeType::Directory
                } else {
                    NodeType::File
                };
                f.link_count = 1;
                f.mode = r.mode;
                f.size = r.size;
                if r.rtype == REC_CREATE_FILE {
                    if r.inline.is_empty() && !r.extents.is_empty() {
                        f.inline_data = None;
                        f.extents.clone_from(&r.extents);
                    } else {
                        f.inline_data = Some(r.inline.clone());
                        f.extents = Vec::new();
                    }
                } else {
                    f.inline_data = None;
                    f.extents = Vec::new();
                }
                f.logged_extents = f.extents.len();
                self.add_dirent_slot(r.parent, r.inode, &r.name);
            }
            REC_WRITE_INLINE => {
                self.free_extents_of(r.inode);
                let f = &mut self.inodes[r.inode as usize];
                f.inline_data = Some(r.inline.clone());
                f.size = r.size;
            }
            REC_EXTEND => {
                if r.flags & EXT_FULL != 0 {
                    // Replace: the old extents return to the free list.
                    self.free_extents_of(r.inode);
                    let f = &mut self.inodes[r.inode as usize];
                    f.inline_data = None;
                    f.extents.clone_from(&r.extents);
                } else {
                    let f = &mut self.inodes[r.inode as usize];
                    f.inline_data = None;
                    f.extents.extend_from_slice(&r.extents);
                }
                let f = &mut self.inodes[r.inode as usize];
                f.size = r.size;
                f.logged_extents = f.extents.len();
            }
            REC_TRUNCATE => {
                self.truncate_inode(r.inode, r.size);
            }
            REC_CHMOD => {
                self.inodes[r.inode as usize].mode = r.mode;
            }
            REC_RENAME => {
                if let Some(idx) = self.find_dirent_slot(r.parent, &r.name) {
                    let entry = &mut self.dirents[idx];
                    entry.parent_inode = r.new_parent;
                    entry.name_len = u8::try_from(r.new_name.len()).unwrap_or(u8::MAX);
                    entry.name = [0; MAX_NAME_LEN];
                    entry.name[..r.new_name.len()].copy_from_slice(&r.new_name);
                }
            }
            REC_LINK => {
                self.add_dirent_slot(r.parent, r.inode, &r.name);
                let f = &mut self.inodes[r.inode as usize];
                f.link_count = f.link_count.saturating_add(1);
            }
            REC_UNLINK => {
                self.unlink_apply(r.parent, &r.name);
            }
            _ => {}
        }
        if matches!(
            r.rtype,
            REC_CREATE_FILE | REC_CREATE_DIR | REC_WRITE_INLINE | REC_EXTEND | REC_TRUNCATE
        ) {
            // 0 included: changed at an unknown time is not the old date.
            self.inodes[r.inode as usize].mtime_unix = r.mtime_unix;
        }
    }

    fn unlink_apply(&mut self, parent: u16, name: &[u8]) {
        let Some(idx) = self.find_dirent_slot(parent, name) else {
            return;
        };
        let child = self.dirents[idx].child_inode;
        self.dirents[idx] = DirEntry::empty();
        let lc = self.inodes[child as usize].link_count;
        if lc > 1 {
            self.inodes[child as usize].link_count = lc - 1;
        } else {
            self.free_extents_of(child);
            self.inodes[child as usize] = Inode::empty();
        }
    }

    fn truncate_inode(&mut self, inode_id: u16, new_size: u64) {
        // Extent files: drop tail extents past the new size.  Inline files
        // shrink the inline buffer.
        let (is_inline, mut extents) = {
            let f = &self.inodes[inode_id as usize];
            (f.inline_data.is_some(), f.extents.clone())
        };
        if is_inline {
            let f = &mut self.inodes[inode_id as usize];
            let v = f.inline_data.get_or_insert_with(Vec::new);
            let keep = usize::try_from(new_size).unwrap_or(usize::MAX).min(v.len());
            v.truncate(keep);
            f.size = new_size;
            return;
        }
        let needed_sectors = new_size.div_ceil(SECTOR as u64);
        let mut kept = 0u64;
        let mut kept_extents: Vec<Extent> = Vec::new();
        let mut dropped: Vec<Extent> = Vec::new();
        for e in extents.drain(..) {
            if kept >= needed_sectors {
                dropped.push(e);
                continue;
            }
            if kept + u64::from(e.len) <= needed_sectors {
                kept += u64::from(e.len);
                kept_extents.push(e);
            } else {
                let keep_len = u32::try_from(needed_sectors - kept).unwrap_or(0);
                // Partial-unit keep: extents are unit-aligned, so a partial
                // tail happens only for a size mid-unit; keep the whole unit
                // (the bytes past EOF are unreadable anyway) — keeps extents
                // unit-aligned, which validate_extents requires.
                let keep_len = keep_len.div_ceil(EXTENT_UNIT_U32) * EXTENT_UNIT_U32;
                if keep_len > 0 {
                    kept_extents.push(Extent {
                        start: e.start,
                        len: keep_len,
                    });
                    if keep_len < e.len {
                        dropped.push(Extent {
                            start: e.start + keep_len,
                            len: e.len - keep_len,
                        });
                    }
                    kept += u64::from(keep_len);
                } else {
                    dropped.push(e);
                }
            }
        }
        for e in dropped {
            self.free_extent(e);
        }
        let f = &mut self.inodes[inode_id as usize];
        f.extents = kept_extents;
        f.size = new_size;
        f.logged_extents = f.extents.len();
    }

    /// Post-replay cross-checks — the `validate_loaded_state` discipline:
    /// structural consistency of the whole table, and NO double-claimed
    /// extent (a tampered log could make two files share storage so a write
    /// to one clobbers the other).
    fn validate_replayed_state(&self) -> Result<(), FsError> {
        let root = &self.inodes[ROOT_INODE as usize];
        if !root.used || root.node_type != NodeType::Directory {
            return Err(FsError::Corrupted);
        }
        for f in &self.inodes {
            if !f.used {
                continue;
            }
            if f.link_count == 0 {
                return Err(FsError::Corrupted);
            }
            if f.node_type == NodeType::Directory && f.size != 0 {
                return Err(FsError::Corrupted);
            }
            if let Some(inline) = &f.inline_data {
                if inline.len() > INLINE_MAX || inline.len() as u64 != f.size {
                    return Err(FsError::Corrupted);
                }
            } else {
                self.validate_extents(&f.extents)?;
                let covered: u64 = f.extents.iter().map(|e| u64::from(e.len)).sum();
                if (covered * SECTOR as u64) < f.size {
                    return Err(FsError::Corrupted);
                }
            }
        }
        for d in &self.dirents {
            if !d.used {
                continue;
            }
            if !self.inode_ok(d.child_inode) {
                return Err(FsError::Corrupted);
            }
            let p = &self.inodes[d.parent_inode as usize];
            if !p.used || p.node_type != NodeType::Directory {
                return Err(FsError::Corrupted);
            }
            // Same control-byte discipline as validate_loaded_state: a name
            // with embedded NUL would silently truncate as a C string later.
            for &b in &d.name[..d.name_len as usize] {
                if b < 0x20 || b == 0x7F || b == b'\\' || b == b'/' {
                    return Err(FsError::Corrupted);
                }
            }
            if d.name_len == 0 {
                return Err(FsError::Corrupted);
            }
        }
        // Duplicate (parent, name) detection.
        for (i, a) in self.dirents.iter().enumerate() {
            if !a.used {
                continue;
            }
            for b in self.dirents.iter().skip(i + 1) {
                if b.used
                    && a.parent_inode == b.parent_inode
                    && a.name[..a.name_len as usize] == b.name[..b.name_len as usize]
                {
                    return Err(FsError::Corrupted);
                }
            }
        }
        // Double-claimed extent detection: sort all extents, scan overlaps.
        let mut all: Vec<Extent> = Vec::new();
        for f in &self.inodes {
            if f.used {
                all.extend_from_slice(&f.extents);
            }
        }
        all.sort_by_key(|e| e.start);
        for pair in all.windows(2) {
            if pair[0].start + pair[0].len > pair[1].start {
                return Err(FsError::Corrupted);
            }
        }
        Ok(())
    }

    fn replay_log(&mut self) -> Result<(), FsError> {
        // Rebuild from scratch: the table must contain ONLY what the log
        // says (remounting on top of live state would duplicate entries).
        self.reset_tables();
        // THE REPLAY RULE (crypto review I-2, 2026-11-27; reference page
        // docs/architecture/efs2-format-v6.md "Replay rule").  A generation's
        // records are written strictly in order from slot 0 (a format and
        // every log-wrap checkpoint start the generation at slot 0, at a seq
        // that is a multiple of `log_records`), one per slot, each at
        // `seq % log_records`, and a generation never holds more than one
        // lap.  So:
        // 1. A slot holds a RECORD when it verifies (v6: under this volume's
        //    id and this slot), carries this generation and maps to this
        //    slot (`read_record`).  Anything else — zeros, a torn write, an
        //    older generation of this volume, another volume's or another
        //    key's record, a record moved from another slot — is NOT one.
        // 2. The committed log is the run of records from slot 0 up to the
        //    first slot that is not one (all `log_records` slots: a full
        //    generation, the wrap is next).  Their seqs must be consecutive
        //    (`seq(s) == seq(0) + s`); a gap inside the run is refused.
        // 3. What lies past it is a torn tail or residue and is ignored —
        //    UNLESS one of the next `TAIL_LOOKAHEAD_SLOTS` slots holds a
        //    record of this volume and generation.  Such a record can only
        //    have been written after the slot in front of it, so that slot
        //    is a lost record in the MIDDLE of the log (a bad sector, a
        //    destroyed record), not the tail: the mount is refused
        //    (LogReplay -> degraded, owner decision 2) instead of truncating
        //    the log and later overwriting acknowledged records.  A power cut
        //    tears at most the one record being written, and everything
        //    after it is zero or residue, so a legitimate log never trips
        //    this.  A hole wider than the look-ahead reads as a truncated
        //    tail (as every hole did before 2026-11-27).  Applied to v6
        //    volumes only: v5 logs (read for the migration or written while
        //    it is deferred) can hold same-generation residue from a format
        //    that reused a generation number, which the migration zeroes.
        //    Not applied while migrating (unconverted v5 slots are mixed in).
        // Truncation of the newest records and whole-image rollback by a
        // card writer stay undetectable (no monotonic anchor; out of scope,
        // SECURITY.md).
        let mut records: Vec<(u64, RecordView)> = Vec::new();
        let mut wrapped = true;
        let mut tail = self.log_records;
        for slot in 0..self.log_records {
            // Fix round 1 I-1 (2026-11-27), salvage ONLY: an unreadable slot
            // ends the prefix like an integrity hole (read-only, nothing is
            // ever truncated or overwritten), and the long read loop pets the
            // watchdog like the scan does.  A normal mount still fails on it.
            let rec = if self.salvage {
                #[cfg(not(test))]
                if slot % 256 == 0 {
                    crate::kernel::fault::pet_tick();
                }
                self.read_record(slot).unwrap_or(None)
            } else {
                self.read_record(slot)?
            };
            if let Some(r) = rec {
                if let Some(first) = records.first() {
                    if r.0 != first.0 + u64::from(slot) {
                        return Err(FsError::Corrupted);
                    }
                }
                records.push(r);
            } else {
                wrapped = false;
                tail = slot;
                break;
            }
        }
        // `fs salvage` (2026-11-27): a salvage replay WANTS the committed
        // prefix and stops at the hole; the records past it are counted by
        // `salvage_rules::scan_log`, never applied (rule 3 still refuses
        // every normal mount).
        if !wrapped && self.disk_version == FS_STATE_VERSION && !self.migrating && !self.salvage {
            let end = self
                .log_records
                .min(tail.saturating_add(1 + TAIL_LOOKAHEAD_SLOTS));
            for slot in tail + 1..end {
                if self.read_record(slot)?.is_some() {
                    return Err(FsError::Corrupted);
                }
            }
        }
        let had_records = !records.is_empty();
        let max_seq = records.iter().map(|(seq, _)| *seq).max().unwrap_or(0);
        let min_seq = records.iter().map(|(seq, _)| *seq).min().unwrap_or(0);
        // N-2 (2026-11-26): the log-wrap checkpoint re-lands the live state
        // in INODE-ID order, and inode ids are reused lowest-slot-first, so
        // a file or directory can carry a lower id than its parent (`mv /x
        // /d/x` with /d made later; a deleted low slot reused under a newer
        // directory).  Strict seq-order replay then met the child's CREATE
        // before the parent's CREATE_DIR, rejected it, and `mount_or_format`
        // formatted the whole volume.  Fixed in REPLAY rather than in the
        // checkpoint writer so volumes the old checkpoint already wrote
        // mount too (an OTA'd board reboots onto exactly such a log).
        //
        // Scope of the relaxation: only the LEADING run of create-only
        // records (CREATE_FILE / CREATE_DIR / EXTEND / LINK — the checkpoint
        // writes nothing else, and nothing in that run removes or renames
        // anything, so the state only grows).  Its CREATE_DIRs are applied
        // first, breadth-first from the root, each one fully validated by
        // `validate_record` against the state at that point; then every
        // other record replays in seq order exactly as before.  A permuted
        // run of additions converges on the same state as its valid order,
        // and anything the strict order rejects for a reason other than a
        // parent appearing later (duplicate name, inode reuse, bad extents,
        // an orphan whose parent never appears, a parent cycle) is still
        // rejected, so no metadata or HMAC check is weakened.  Bounded: each
        // run directory is applied at most once (a second CREATE_DIR for the
        // same id fails the in-use check), the queue holds at most one entry
        // per directory plus the root, and there is no recursion.
        let run_len = records
            .iter()
            .take_while(|(_, r)| {
                matches!(
                    r.rtype,
                    REC_CREATE_FILE | REC_CREATE_DIR | REC_EXTEND | REC_LINK
                )
            })
            .count();
        let mut run_dirs: Vec<usize> = (0..run_len)
            .filter(|&i| records[i].1.rtype == REC_CREATE_DIR)
            .collect();
        run_dirs.sort_by_key(|&i| (records[i].1.parent, i));
        let mut queue: Vec<u16> = Vec::with_capacity(run_dirs.len() + 1);
        queue.push(ROOT_INODE);
        let mut head = 0usize;
        let mut applied_dirs = 0usize;
        while head < queue.len() {
            let parent = queue[head];
            head += 1;
            let start = run_dirs.partition_point(|&i| records[i].1.parent < parent);
            for &i in &run_dirs[start..] {
                let rec = &records[i].1;
                if rec.parent != parent {
                    break;
                }
                self.replay_one(rec)?;
                queue.push(rec.inode);
                applied_dirs += 1;
            }
        }
        if applied_dirs != run_dirs.len() {
            // A run directory never reachable from the root: orphan or cycle.
            return Err(FsError::Corrupted);
        }
        for (i, (_, rec)) in records.iter().enumerate() {
            if i < run_len && rec.rtype == REC_CREATE_DIR {
                continue; // applied above, parents first
            }
            self.replay_one(rec)?;
        }
        let n = u32::try_from(records.len()).unwrap_or(u32::MAX);
        self.next_seq = if had_records { max_seq + 1 } else { 0 };
        self.validate_replayed_state()?;
        self.rebuild_free_list();
        self.replayed_records = n;
        self.replay_wrapped = wrapped && had_records;
        self.replay_min_seq = min_seq;
        self.replay_max_seq = max_seq;
        Ok(())
    }

    /// Validate + apply one replayed record.
    fn replay_one(&mut self, rec: &RecordView) -> Result<(), FsError> {
        self.validate_record(rec)?;
        self.apply_record(rec);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// FileSystem: table helpers + operations
// ---------------------------------------------------------------------------

impl FileSystem {
    const fn new() -> Self {
        Self {
            backend_kind: StorageBackendKind::Ram,
            region_base: 0,
            region_sectors: 0,
            log_records: 0,
            data_base: 0,
            data_sectors: 0,
            generation: 0,
            next_seq: 0,
            inodes: Vec::new(),
            dirents: Vec::new(),
            free: Vec::new(),
            mount_outcome: MountOutcome::NotAttempted,
            checkpoint_open: false,
            checkpoint_records: 0,
            recovered_previous: false,
            replayed_records: 0,
            replay_wrapped: false,
            flag_clear_pending: false,
            pending_report: 0,
            replay_min_seq: 0,
            replay_max_seq: 0,
            reattached: 0,
            still_detached: 0,
            reattached_ids: Vec::new(),
            checkpoint_dropped: 0,
            degraded: None,
            disk_version: FS_STATE_VERSION,
            migrating: false,
            scratch_lba: 0,
            sb_disk: (0, 0, 0),
            migrated_records: None,
            migration_deferred: None,
            defer_counts: (0, 0),
            unknown_bound_reached: false,
            volume_id: [0; VOLUME_ID_LEN],
            scrub_hw: None,
            defer_trial_tag: 0,
            unknown_counted: false,
            count_write_failed: false,
            device_seen_v6: false,
            salvage: false,
        }
    }

    fn reset_tables(&mut self) {
        self.inodes = alloc::vec![Inode::empty(); MAX_FILES];
        self.dirents = alloc::vec![DirEntry::empty(); MAX_DIRENTS];
        self.free.clear();
        // Root inode: always present, never logged.
        self.inodes[ROOT_INODE as usize] = Inode {
            used: true,
            node_type: NodeType::Directory,
            link_count: 1,
            mode: 0o755,
            size: 0,
            mtime_unix: 0,
            inline_data: None,
            extents: Vec::new(),
            logged_extents: 0,
        };
    }

    /// Format: fresh tables, generation bump, a NEW random volume id (every
    /// record of the previous volume fails its MAC here, crypto review I-2),
    /// new superblock — and, since 2026-11-27 (crypto review I-1), the
    /// metadata log is ZEROED: a format used to leave the previous volume's
    /// whole log on the card, and a v5 log is readable without the key
    /// (P-1).  Order, so a cut never leaves an old volume half-scrubbed and
    /// still mounting:
    /// 1. `H` = the scrub marker's high-water slot (sector 1), or the whole
    ///    log when there is no valid marker;
    /// 2. the new superblock (the old volume is gone from here on);
    /// 3. sectors 2-7 zeroed, the marker rewritten with `H` (it still bounds
    ///    the residue);
    /// 4. log slots `[0, H)` zeroed (`scrub_log`: read, write zeros only
    ///    where needed);
    /// 5. the marker set to 0.
    /// A cut anywhere after step 2 mounts the new, EMPTY volume, and an
    /// empty log is always scrub-pending (`try_mount`: up to a valid
    /// marker's `H`, else the whole log — so a cut before the marker landed
    /// is covered too); that mount finishes the scrub before anything else
    /// writes.  A cut before step 2 leaves the old volume mounted and
    /// unchanged (the operator's format did not happen).  Cost: the full log once per card (no marker yet: the
    /// first format by this kernel, after a migration or a v5 superblock),
    /// up to 262 144 sectors = 128 MiB; afterwards only the slots written
    /// since, rounded up to 256 (1 MiB).  Data extents are NOT zeroed (the
    /// whole card, minutes to hours): they stay encrypted under the data
    /// key, unreachable without metadata, until overwritten — readable
    /// sector by sector to whoever holds a persistent key (docs).
    fn format(&mut self) -> Result<(), FsError> {
        let scrub_to = if self.is_device_backend() {
            self.read_scrub_marker().unwrap_or(self.log_records)
        } else {
            self.log_records
        };
        let volume_id = self.fresh_volume_id()?;
        self.volume_id = volume_id;
        self.scrub_hw = None;
        self.reset_tables();
        self.generation = self.generation.wrapping_add(1);
        self.next_seq = 0;
        self.checkpoint_open = false;
        self.flag_clear_pending = false;
        self.pending_report = 0;
        self.migrating = false;
        self.scratch_lba = 0;
        // R1 (2026-11-26): a DEVICE volume formatted while the v6 migration
        // is deferred (blank region, or the operator's `format fs CONFIRM`
        // on a probation boot) is written as v5 too — the previous slot's
        // older kernel must be able to mount whatever this boot leaves.
        //
        // M-8 (efs2 gate review, 2026-11-27): but never over a device that
        // already carried v6 (or newer) on this boot.  The deferral exists to
        // keep an EXISTING v5 volume readable by the previous slot; a device
        // that was v6 already left that behind (an older kernel there met v6
        // before this format), and writing v5 would only bring the P-1
        // metadata leak back until the next confirmed boot.  So: v5 only over
        // a v5 volume or a region with no recognisable superblock.
        let defer =
            self.is_device_backend() && v6_migration_gate().deferred() && !self.device_seen_v6;
        self.defer_counts = (0, 0);
        self.defer_trial_tag = 0;
        self.disk_version = if defer {
            FS_STATE_VERSION_V5
        } else {
            FS_STATE_VERSION
        };
        self.migration_deferred = if defer {
            Some(v6_migration_gate())
        } else {
            None
        };
        self.rebuild_free_list();
        self.write_superblock()?;
        // v6 (2026-11-26): sectors 1-7 of the superblock reservation held a
        // v5 volume's keystream-exposing padding; zeroed (2-7) and sector 1
        // carries the clear scrub marker (2026-11-27).  A v5 superblock (the
        // migration deferred) is the whole 4 KiB and covers them; it holds
        // no marker, so the next format zeroes the whole log again.
        if !defer && self.is_device_backend() {
            let zero = [0u8; SUPERBLOCK_BYTES - 2 * SECTOR];
            self.disk_write(self.region_base + 2, &zero)?;
            self.write_scrub_marker(scrub_to)?;
        }
        self.scrub_log(0, scrub_to, false)?;
        if !defer && self.is_device_backend() {
            self.write_scrub_marker(0)?;
        }
        Ok(())
    }

    fn inode_ref(&self, inode_id: u16) -> Result<&Inode, FsError> {
        match self.inodes.get(inode_id as usize) {
            Some(i) if i.used => Ok(i),
            _ => Err(FsError::InvalidInode),
        }
    }

    fn inode_mut(&mut self, inode_id: u16) -> Result<&mut Inode, FsError> {
        match self.inodes.get_mut(inode_id as usize) {
            Some(i) if i.used => Ok(i),
            _ => Err(FsError::InvalidInode),
        }
    }

    fn alloc_inode_slot(&self) -> Option<u16> {
        self.inodes
            .iter()
            .position(|i| !i.used)
            .and_then(|i| u16::try_from(i).ok())
    }

    fn add_dirent_slot(&mut self, parent_inode: u16, child_inode: u16, name: &[u8]) {
        for entry in &mut self.dirents {
            if !entry.used {
                entry.used = true;
                entry.parent_inode = parent_inode;
                entry.child_inode = child_inode;
                entry.name_len = u8::try_from(name.len()).unwrap_or(u8::MAX);
                entry.name = [0; MAX_NAME_LEN];
                entry.name[..name.len()].copy_from_slice(name);
                return;
            }
        }
    }

    fn find_dirent_slot(&self, parent_inode: u16, name: &[u8]) -> Option<usize> {
        self.dirents.iter().position(|entry| {
            entry.used
                && entry.parent_inode == parent_inode
                && entry.name_len as usize == name.len()
                && entry.name[..name.len()] == *name
        })
    }

    fn child_entries_exist(&self, parent_inode: u16) -> bool {
        self.dirents
            .iter()
            .any(|entry| entry.used && entry.parent_inode == parent_inode)
    }

    fn name_exists(&self, parent_inode: u16, name: &[u8]) -> bool {
        self.find_dirent_slot(parent_inode, name).is_some()
    }

    fn lookup(&self, parent_inode: u16, name: &str) -> Option<u16> {
        let name_bytes = name.as_bytes();
        self.dirents
            .iter()
            .find(|entry| {
                entry.used
                    && entry.parent_inode == parent_inode
                    && entry.name_len as usize == name_bytes.len()
                    && entry.name[..name_bytes.len()] == *name_bytes
            })
            .map(|entry| entry.child_inode)
    }

    fn resolve_path_internal(&self, path: &str) -> Result<Option<u16>, FsError> {
        if path == "/" {
            return Ok(Some(ROOT_INODE));
        }

        let mut current = ROOT_INODE;
        for component in path.split('/').filter(|part| !part.is_empty()) {
            validate_component(component)?;
            let inode = self.inode_ref(current)?;
            if inode.node_type != NodeType::Directory {
                return Err(FsError::NotDirectory);
            }

            let Some(next) = self.lookup(current, component) else {
                return Ok(None);
            };
            current = next;
        }

        Ok(Some(current))
    }

    fn list_dir(&self, parent_inode: u16, out: &mut [DirListEntry]) -> Result<usize, FsError> {
        let parent = self.inode_ref(parent_inode)?;
        if parent.node_type != NodeType::Directory {
            return Err(FsError::NotDirectory);
        }

        let mut count = 0usize;
        for entry in &self.dirents {
            if !entry.used || entry.parent_inode != parent_inode {
                continue;
            }
            if count >= out.len() {
                break;
            }

            let inode = self.inode_ref(entry.child_inode)?;
            out[count] = DirListEntry {
                inode_id: entry.child_inode,
                node_type: inode.node_type,
                name_len: entry.name_len,
                name: entry.name,
                mode: inode.mode,
                size: inode.size,
                mtime_unix: inode.mtime_unix,
            };
            count += 1;
        }

        Ok(count)
    }

    // -- operations: each mutating op writes its data first, then ONE log
    // record (the commit point), then applies to RAM.  See the module doc.

    fn op_create_node(
        &mut self,
        parent_inode: u16,
        name: &str,
        node_type: NodeType,
        content: Option<&[u8]>,
    ) -> Result<u16, FsError> {
        let parent = self.inode_ref(parent_inode)?;
        if parent.node_type != NodeType::Directory {
            return Err(FsError::NotDirectory);
        }
        validate_component(name)?;
        let name_bytes = name.as_bytes();
        if self.name_exists(parent_inode, name_bytes) {
            return Err(FsError::AlreadyExists);
        }
        let inode_id = self.alloc_inode_slot().ok_or(FsError::NoInodeSpace)?;
        let mode = if node_type == NodeType::Directory {
            0o755u16
        } else {
            0o644u16
        };

        match node_type {
            NodeType::Directory => {
                self.commit(&RecordView {
                    rtype: REC_CREATE_DIR,
                    flags: 0,
                    inode: inode_id,
                    parent: parent_inode,
                    name: name_bytes.to_vec(),
                    size: 0,
                    mode,
                    inline: Vec::new(),
                    extents: Vec::new(),
                    new_parent: 0,
                    new_name: Vec::new(),
                    mtime_unix: record_time(),
                })?;
            }
            NodeType::File => {
                let data = content.unwrap_or(&[]);
                if data.len() <= INLINE_WRITE_MAX {
                    // Small file: content lives IN the create record — one
                    // record total, no data-area I/O.
                    self.commit(&RecordView {
                        rtype: REC_CREATE_FILE,
                        flags: 0,
                        inode: inode_id,
                        parent: parent_inode,
                        name: name_bytes.to_vec(),
                        size: data.len() as u64,
                        mode,
                        inline: data.to_vec(),
                        extents: Vec::new(),
                        new_parent: 0,
                        new_name: Vec::new(),
                        mtime_unix: record_time(),
                    })?;
                } else {
                    self.write_large_fresh(inode_id, parent_inode, name_bytes, mode, data)?;
                }
            }
        }
        Ok(inode_id)
    }

    /// Fresh large-file content: allocate extents (tail-merge from nothing),
    /// write the data, then commit.  One `CREATE_FILE` record with the full
    /// extent list when it fits; otherwise a create + EXTEND(ADD) chain —
    /// each record individually consistent, the last one committing the
    /// final size (see the module doc's commit model).
    fn write_large_fresh(
        &mut self,
        inode_id: u16,
        parent_inode: u16,
        name: &[u8],
        mode: u16,
        data: &[u8],
    ) -> Result<(), FsError> {
        let units = data.len().div_ceil(EXTENT_UNIT * SECTOR);
        let e = self.alloc_units(units, None).ok_or(FsError::NoBlockSpace)?;
        // Roll back the allocation on any failure path below.
        let result = (|fs: &mut Self| {
            fs.write_data_units(&[e], data)?;
            if units_extent_fits(&[e]) {
                fs.commit(&RecordView {
                    rtype: REC_CREATE_FILE,
                    flags: 0,
                    inode: inode_id,
                    parent: parent_inode,
                    name: name.to_vec(),
                    size: data.len() as u64,
                    mode,
                    inline: Vec::new(),
                    extents: alloc::vec![e],
                    new_parent: 0,
                    new_name: Vec::new(),
                    mtime_unix: record_time(),
                })
            } else {
                // Extent list too long for one record (fragmented device):
                // create empty, then ADD-chain.  Never hit for a single
                // contiguous allocation, kept for completeness.
                fs.commit(&RecordView {
                    rtype: REC_CREATE_FILE,
                    flags: 0,
                    inode: inode_id,
                    parent: parent_inode,
                    name: name.to_vec(),
                    size: 0,
                    mode,
                    inline: Vec::new(),
                    extents: Vec::new(),
                    new_parent: 0,
                    new_name: Vec::new(),
                    mtime_unix: record_time(),
                })?;
                fs.commit(&RecordView {
                    rtype: REC_EXTEND,
                    flags: 0,
                    inode: inode_id,
                    parent: 0,
                    name: Vec::new(),
                    size: data.len() as u64,
                    mode: 0,
                    inline: Vec::new(),
                    extents: alloc::vec![e],
                    new_parent: 0,
                    new_name: Vec::new(),
                    mtime_unix: record_time(),
                })
            }
        })(self);
        if result.is_err() {
            self.free_extent(e);
        }
        result
    }

    /// `write_file_fresh`: full-content replace (EFS1 semantics).  Small → one
    /// `WRITE_INLINE` record; large → data-first then one EXTEND(FULL) record.
    fn op_write_file_fresh(&mut self, inode_id: u16, data: &[u8]) -> Result<(), FsError> {
        if self.inode_ref(inode_id)?.node_type != NodeType::File {
            return Err(FsError::NotFile);
        }
        if data.len() <= INLINE_WRITE_MAX {
            self.commit(&RecordView {
                rtype: REC_WRITE_INLINE,
                flags: 0,
                inode: inode_id,
                parent: 0,
                name: Vec::new(),
                size: data.len() as u64,
                mode: 0,
                inline: data.to_vec(),
                extents: Vec::new(),
                new_parent: 0,
                new_name: Vec::new(),
                mtime_unix: record_time(),
            })
        } else {
            let units = data.len().div_ceil(EXTENT_UNIT * SECTOR);
            let e = self.alloc_units(units, None).ok_or(FsError::NoBlockSpace)?;
            let result = (|fs: &mut Self| {
                fs.write_data_units(&[e], data)?;
                fs.commit(&RecordView {
                    rtype: REC_EXTEND,
                    flags: EXT_FULL,
                    inode: inode_id,
                    parent: 0,
                    name: Vec::new(),
                    size: data.len() as u64,
                    mode: 0,
                    inline: Vec::new(),
                    extents: alloc::vec![e],
                    new_parent: 0,
                    new_name: Vec::new(),
                    mtime_unix: record_time(),
                })
            })(self);
            if result.is_err() {
                self.free_extent(e);
            }
            result
        }
    }

    /// Grow an extent-backed file to `size_bytes`: allocate tail-adjacent
    /// units and zero-fill the gap (EFS1 sparse/preallocate semantics —
    /// never-written bytes within size must read as zeros).  Zeros go up to
    /// `zero_to` only: the caller writes the bytes from there to `size_bytes`
    /// itself before its record commits the new size.  Returns the newly
    /// allocated extents for the caller's EXTEND(ADD) record.
    ///
    /// The new extents are pushed onto the inode IMMEDIATELY (the data
    /// writes below need the sector mapping) and rolled back on any error —
    /// RAM is ahead of the disk only inside one op, and a crash leaves the
    /// orphans to the free-list rebuild.
    fn grow_to_size(
        &mut self,
        inode_id: u16,
        size_bytes: u64,
        zero_to: u64,
    ) -> Result<Vec<Extent>, FsError> {
        let current_size = self.inode_ref(inode_id)?.size;
        if current_size >= size_bytes {
            return Ok(Vec::new());
        }
        let mut added: Vec<Extent> = Vec::new();
        let result = (|fs: &mut Self| -> Result<(), FsError> {
            loop {
                let (covered, tail) = {
                    let f = fs.inode_ref(inode_id)?;
                    (
                        f.extents.iter().map(|e| u64::from(e.len)).sum::<u64>(),
                        f.extents.last().map(|e| e.start + e.len),
                    )
                };
                let need = size_bytes.div_ceil(SECTOR as u64);
                if covered >= need {
                    break;
                }
                let missing = need - covered;
                let units = usize::try_from(missing)
                    .map_err(|_| FsError::NoBlockSpace)?
                    .div_ceil(EXTENT_UNIT);
                let Some(e) = fs.alloc_units(units, tail) else {
                    return Err(FsError::NoBlockSpace);
                };
                added.push(e);
                fs.inode_mut(inode_id)?.extents.push(e);
            }
            // Zero-fill the gap between the old size and the new size.
            fs.zero_fill_range(inode_id, current_size, zero_to)?;
            Ok(())
        })(self);
        if let Err(err) = result {
            let f = &mut self.inodes[inode_id as usize];
            for _ in 0..added.len() {
                f.extents.pop();
            }
            for e in added {
                self.free_extent(e);
            }
            return Err(err);
        }
        Ok(added)
    }

    /// Commit point helper: the record write IS the commit; RAM state is
    /// applied only after the record lands.  Ram/PersistentStub run the same
    /// write path into `RAM_DISK`, so the volatile backend exercises identical
    /// logic.
    fn commit(&mut self, r: &RecordView) -> Result<(), FsError> {
        self.write_record(r)?;
        self.apply_record(r);
        Ok(())
    }

    /// Random-access write (EFS1 `write_file_chunk` semantics): grow +
    /// zero-fill if the write extends the file, write the data sectors, then
    /// one EXTEND record commits the new size and any new extents.
    fn op_write_file_chunk(
        &mut self,
        inode_id: u16,
        offset: usize,
        data: &[u8],
    ) -> Result<usize, FsError> {
        let end_u = offset.checked_add(data.len()).ok_or(FsError::OutOfRange)?;
        let end = end_u as u64;
        if self.inode_ref(inode_id)?.node_type != NodeType::File {
            return Err(FsError::NotFile);
        }

        if self.inode_ref(inode_id)?.inline_data.is_some() {
            // Inline file: apply the chunk to the in-RAM copy, then either
            // rewrite inline (one record) or promote to extents (data-first,
            // one EXTEND(FULL) record).
            let mut content = self
                .inode_ref(inode_id)?
                .inline_data
                .clone()
                .unwrap_or_default();
            if end_u > content.len() {
                content.resize(end_u, 0);
            }
            content[offset..end_u].copy_from_slice(data);
            return self
                .op_write_file_fresh(inode_id, &content)
                .map(|()| data.len());
        }

        let old_size = self.inode_ref(inode_id)?.size;
        let final_size = old_size.max(end);
        let added = if final_size > old_size {
            self.grow_to_size(inode_id, final_size, offset as u64)?
        } else {
            Vec::new()
        };

        let mtime_unix = record_time();
        let result = (|fs: &mut Self| -> Result<(), FsError> {
            fs.write_data_at(inode_id, offset as u64, data)?;
            fs.write_record(&RecordView {
                rtype: REC_EXTEND,
                flags: 0,
                inode: inode_id,
                parent: 0,
                name: Vec::new(),
                size: final_size,
                mode: 0,
                inline: Vec::new(),
                extents: added.clone(),
                new_parent: 0,
                new_name: Vec::new(),
                mtime_unix,
            })
        })(self);
        if result.is_err() {
            // Roll back the tentative growth (see grow_to_size).
            let f = &mut self.inodes[inode_id as usize];
            for _ in 0..added.len() {
                f.extents.pop();
            }
            for e in added {
                self.free_extent(e);
            }
            return Err(result.err().unwrap_or(FsError::UnsupportedBackend));
        }
        let f = self.inode_mut(inode_id)?;
        f.size = final_size;
        f.mtime_unix = mtime_unix;
        f.logged_extents = f.extents.len();
        Ok(data.len())
    }

    fn op_append_file(&mut self, inode_id: u16, data: &[u8]) -> Result<(), FsError> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.inode_ref(inode_id)?.size;
        let off = usize::try_from(size).map_err(|_| FsError::OutOfRange)?;
        self.op_write_file_chunk(inode_id, off, data)?;
        Ok(())
    }

    fn op_preallocate_file(&mut self, inode_id: u16, size_bytes: usize) -> Result<(), FsError> {
        let size = u64::try_from(size_bytes).map_err(|_| FsError::OutOfRange)?;
        if self.inode_ref(inode_id)?.node_type != NodeType::File {
            return Err(FsError::NotFile);
        }
        let is_inline = self.inode_ref(inode_id)?.inline_data.is_some();

        if is_inline && size <= INLINE_WRITE_MAX as u64 {
            // Small target: grow the inline buffer with zeros — one record,
            // no extent involvement (inline files never need preallocation).
            let mut content = self
                .inode_ref(inode_id)?
                .inline_data
                .clone()
                .unwrap_or_default();
            content.resize(size_bytes, 0);
            return self.op_write_file_fresh(inode_id, &content);
        }

        if is_inline {
            // Promote inline → extent-backed.  The EXTEND record carries no
            // content, so the inline bytes MUST land in the data area BEFORE
            // the commit record — replay rebuilds the file from the record
            // alone.  (2026-08-30 bug: the previous version grew extents on
            // an inline file without clearing inline_data — a dual state
            // where the next chunk write took the inline path and silently
            // dropped the preallocation AND any bytes past INLINE_MAX.)
            //
            // The extent is deliberately NOT pushed onto the inode before
            // commit: apply_record's EXT_FULL arm frees the inode's current
            // extent list, so an already-pushed extent would end up both
            // freed and owned.  write_data_units takes the extent directly.
            let content = self
                .inode_ref(inode_id)?
                .inline_data
                .clone()
                .unwrap_or_default();
            let content_len = content.len() as u64;
            let units_u64 = size
                .max(content_len)
                .div_ceil(EXTENT_UNIT as u64 * SECTOR as u64)
                .max(1);
            let units = usize::try_from(units_u64).map_err(|_| FsError::NoBlockSpace)?;
            let e = self.alloc_units(units, None).ok_or(FsError::NoBlockSpace)?;
            let result = (|fs: &mut Self| -> Result<(), FsError> {
                // Inline content (zero-padded to its last sector), then zero
                // the readable gap [content_len, size) sector-wise.
                fs.write_data_units(&[e], &content)?;
                let base_lba = fs.data_base + u64::from(e.start);
                let mut s = content_len.div_ceil(SECTOR as u64);
                let gap_end = size.div_ceil(SECTOR as u64).min(u64::from(e.len));
                while s < gap_end {
                    let mut z = [0u8; SECTOR];
                    crypt_sectors(DATA_NONCE, base_lba + s - fs.data_base, &mut z);
                    fs.disk_write(base_lba + s, &z)?;
                    s += 1;
                }
                fs.commit(&RecordView {
                    rtype: REC_EXTEND,
                    flags: EXT_FULL,
                    inode: inode_id,
                    parent: 0,
                    name: Vec::new(),
                    size,
                    mode: 0,
                    inline: Vec::new(),
                    extents: alloc::vec![e],
                    new_parent: 0,
                    new_name: Vec::new(),
                    mtime_unix: record_time(),
                })
            })(self);
            if result.is_err() {
                self.free_extent(e);
            }
            return result;
        }
        let added = self.grow_to_size(inode_id, size, size)?;
        let mtime_unix = record_time();
        self.write_record(&RecordView {
            rtype: REC_EXTEND,
            flags: 0,
            inode: inode_id,
            parent: 0,
            name: Vec::new(),
            size,
            mode: 0,
            inline: Vec::new(),
            extents: added,
            new_parent: 0,
            new_name: Vec::new(),
            mtime_unix,
        })?;
        let f = self.inode_mut(inode_id)?;
        f.size = size;
        f.mtime_unix = mtime_unix;
        f.logged_extents = f.extents.len();
        Ok(())
    }

    fn op_read_file(&self, inode_id: u16, out: &mut [u8]) -> Result<usize, FsError> {
        let inode = self.inode_ref(inode_id)?;
        if inode.node_type != NodeType::File {
            return Err(FsError::NotFile);
        }
        let file_len = usize::try_from(inode.size).map_err(|_| FsError::OutOfRange)?;
        if out.len() < file_len {
            return Err(FsError::BufferTooSmall);
        }
        if let Some(inline) = &inode.inline_data {
            out[..inline.len()].copy_from_slice(inline);
            return Ok(inline.len());
        }
        self.read_data_at(inode_id, 0, &mut out[..file_len])
    }

    fn op_read_file_chunk(
        &self,
        inode_id: u16,
        offset: usize,
        out: &mut [u8],
    ) -> Result<usize, FsError> {
        if out.is_empty() {
            return Ok(0);
        }
        let inode = self.inode_ref(inode_id)?;
        if inode.node_type != NodeType::File {
            return Err(FsError::NotFile);
        }
        let offset_u = offset as u64;
        if let Some(inline) = &inode.inline_data {
            if offset >= inline.len() {
                return Ok(0);
            }
            let n = (inline.len() - offset).min(out.len());
            out[..n].copy_from_slice(&inline[offset..offset + n]);
            return Ok(n);
        }
        self.read_data_at(inode_id, offset_u, out)
    }

    fn op_rename_node(
        &mut self,
        parent_inode: u16,
        old_name: &str,
        new_name: &str,
    ) -> Result<(), FsError> {
        let parent = self.inode_ref(parent_inode)?;
        if parent.node_type != NodeType::Directory {
            return Err(FsError::NotDirectory);
        }
        validate_component(old_name)?;
        validate_component(new_name)?;
        let old_bytes = old_name.as_bytes();
        let new_bytes = new_name.as_bytes();

        let Some(entry_index) = self.find_dirent_slot(parent_inode, old_bytes) else {
            return Err(FsError::NotFound);
        };
        if self.find_dirent_slot(parent_inode, new_bytes).is_some() {
            return Err(FsError::AlreadyExists);
        }
        let child = self.dirents[entry_index].child_inode;
        self.commit(&RecordView {
            rtype: REC_RENAME,
            flags: 0,
            inode: child,
            parent: parent_inode,
            name: old_bytes.to_vec(),
            size: 0,
            mode: 0,
            inline: Vec::new(),
            extents: Vec::new(),
            new_parent: parent_inode,
            new_name: new_bytes.to_vec(),
            mtime_unix: 0,
        })
    }

    fn op_move_rename_node(
        &mut self,
        src_parent_inode: u16,
        src_name: &str,
        dst_parent_inode: u16,
        dst_name: &str,
    ) -> Result<(), FsError> {
        let src_parent = self.inode_ref(src_parent_inode)?;
        let dst_parent = self.inode_ref(dst_parent_inode)?;
        if src_parent.node_type != NodeType::Directory
            || dst_parent.node_type != NodeType::Directory
        {
            return Err(FsError::NotDirectory);
        }
        validate_component(src_name)?;
        validate_component(dst_name)?;
        let src_bytes = src_name.as_bytes();
        let dst_bytes = dst_name.as_bytes();

        let Some(entry_index) = self.find_dirent_slot(src_parent_inode, src_bytes) else {
            return Err(FsError::NotFound);
        };
        if self.find_dirent_slot(dst_parent_inode, dst_bytes).is_some() {
            return Err(FsError::AlreadyExists);
        }
        let child = self.dirents[entry_index].child_inode;
        // efs2-review I-2 (2026-11-26): a directory may not move into its
        // own subtree (`mv /a /a/b/a`).  That detached a cycle from the root;
        // it still mounted, but the next wrap's checkpoint could not place
        // it and the volume formatted.  Console `mv`, the Python/Wasm/syscall
        // rename and `rename_path` callers and SFTP
        // all land here.
        if self.inode_ref(child)?.node_type == NodeType::Directory
            && self.dir_within(dst_parent_inode, child)
        {
            return Err(FsError::InvalidPath);
        }
        self.commit(&RecordView {
            rtype: REC_RENAME,
            flags: 0,
            inode: child,
            parent: src_parent_inode,
            name: src_bytes.to_vec(),
            size: 0,
            mode: 0,
            inline: Vec::new(),
            extents: Vec::new(),
            new_parent: dst_parent_inode,
            new_name: dst_bytes.to_vec(),
            mtime_unix: 0,
        })
    }

    fn op_delete_node(&mut self, parent_inode: u16, name: &str) -> Result<(), FsError> {
        let parent = self.inode_ref(parent_inode)?;
        if parent.node_type != NodeType::Directory {
            return Err(FsError::NotDirectory);
        }
        validate_component(name)?;
        let name_bytes = name.as_bytes();

        let Some(entry_index) = self.find_dirent_slot(parent_inode, name_bytes) else {
            return Err(FsError::NotFound);
        };
        let child_inode = self.dirents[entry_index].child_inode;
        let child = self.inode_ref(child_inode)?;
        if child.node_type == NodeType::Directory && self.child_entries_exist(child_inode) {
            return Err(FsError::NotEmpty);
        }
        self.commit(&RecordView {
            rtype: REC_UNLINK,
            flags: 0,
            inode: child_inode,
            parent: parent_inode,
            name: name_bytes.to_vec(),
            size: 0,
            mode: 0,
            inline: Vec::new(),
            extents: Vec::new(),
            new_parent: 0,
            new_name: Vec::new(),
            mtime_unix: 0,
        })
    }

    fn op_chmod(&mut self, inode_id: u16, mode: u16) -> Result<(), FsError> {
        self.inode_ref(inode_id)?;
        self.commit(&RecordView {
            rtype: REC_CHMOD,
            flags: 0,
            inode: inode_id,
            parent: 0,
            name: Vec::new(),
            size: 0,
            mode,
            inline: Vec::new(),
            extents: Vec::new(),
            new_parent: 0,
            new_name: Vec::new(),
            mtime_unix: 0,
        })
    }

    fn op_link(&mut self, target_inode: u16, parent_inode: u16, name: &str) -> Result<(), FsError> {
        if self.inode_ref(target_inode)?.node_type != NodeType::File {
            return Err(FsError::NotFile); // hard-linking directories not permitted
        }
        let parent = self.inode_ref(parent_inode)?;
        if parent.node_type != NodeType::Directory {
            return Err(FsError::NotDirectory);
        }
        validate_component(name)?;
        if self.lookup(parent_inode, name).is_some() {
            return Err(FsError::AlreadyExists);
        }
        if self.dirents.iter().filter(|d| d.used).count() >= MAX_DIRENTS {
            return Err(FsError::NoDirentSpace);
        }
        self.commit(&RecordView {
            rtype: REC_LINK,
            flags: 0,
            inode: target_inode,
            parent: parent_inode,
            name: name.as_bytes().to_vec(),
            size: 0,
            mode: 0,
            inline: Vec::new(),
            extents: Vec::new(),
            new_parent: 0,
            new_name: Vec::new(),
            mtime_unix: 0,
        })
    }

    fn op_create_dir_path(&mut self, path: &str) -> Result<u16, FsError> {
        if path == "/" {
            return Ok(ROOT_INODE);
        }
        if !path.starts_with('/') {
            return Err(FsError::InvalidPath);
        }

        let mut current = ROOT_INODE;
        for component in path.split('/').filter(|part| !part.is_empty()) {
            validate_component(component)?;
            match self.lookup(current, component) {
                Some(next_inode) => {
                    let next = self.inode_ref(next_inode)?;
                    if next.node_type != NodeType::Directory {
                        return Err(FsError::NotDirectory);
                    }
                    current = next_inode;
                }
                None => {
                    current = self.op_create_node(current, component, NodeType::Directory, None)?;
                }
            }
        }

        Ok(current)
    }

    // -- Backend selection / mount / format ---------------------------------

    fn configure_region(&mut self, base: u64, sectors: u64) {
        self.region_base = base;
        self.region_sectors = sectors;
        let log_sectors = log_sectors_for(sectors);
        self.log_records = u32::try_from(log_sectors / RECORD_SECTORS).unwrap_or(u32::MAX);
        self.data_base = base + SB_SECTORS + log_sectors;
        self.data_sectors =
            (sectors - SB_SECTORS - log_sectors) / EXTENT_UNIT as u64 * EXTENT_UNIT as u64;
    }

    fn configure_ram(&mut self) {
        self.configure_region(0, RAM_SECTORS as u64);
    }

    /// Mount an existing volume or format fresh.  Superblock/content
    /// failures (bad magic, HMAC mismatch, torn log, tampered records) are
    /// fail-closed: format clean.  EFS1 behaved the same on Corrupted loads.
    ///
    /// N-2 (2026-11-26): the format-on-failure policy is unchanged, but the
    /// outcome is recorded (`mount_outcome`) so a format that destroyed an
    /// existing volume is reported instead of silent.
    ///
    /// Owner decision 2 (2026-11-26): only a `NoVolume` failure formats.
    /// Anything else degrades the boot to the RAM store and leaves the
    /// device untouched (`enter_degraded`).
    fn mount_or_format(&mut self) -> Result<(), FsError> {
        // The DEVICE geometry, before `read_superblock` may adopt a smaller
        // on-disk region: that is what a blank-device format would use.
        let (base, sectors) = (self.region_base, self.region_sectors);
        match self.try_mount() {
            Ok(()) => {
                self.mounted();
                Ok(())
            }
            Err(f) if f.blocks_format() => self.enter_degraded(f, base, sectors),
            Err(f) => self.format_after(Some(f)),
        }
    }

    /// Owner decision 2 (2026-11-26): "never destroy what the user depends
    /// on to fix our own bug".  The device holds a volume this kernel cannot
    /// mount (corrupt log, replay refusal, a newer format, an unreadable
    /// superblock): do NOT format it.  Switch to the existing in-RAM fallback
    /// store (the same `PersistentStub` backend a board without any medium
    /// uses — no second fallback path), remember where the volume is, and
    /// report.  Nothing writes to the device's FS region from here on: every
    /// FS write lands in RAM, `virtio_region` reports no region (so the OTA
    /// doorbell refuses on `persistence_degraded` instead of trusting it),
    /// and only the operator's `format fs CONFIRM` at the local console
    /// touches the region again.  `Ok` so boot does not fall through to the
    /// next backend (on QEMU that would be the same RAM store anyway).
    fn enter_degraded(
        &mut self,
        failure: MountFailure,
        base: u64,
        sectors: u64,
    ) -> Result<(), FsError> {
        // degraded-review m-4 (2026-11-27): when the superblock verified, its
        // (possibly confined) region is evidence of where the volume ends —
        // a QEMU pack image confines it below a model pack — so the
        // operator's format keeps it instead of formatting the whole device.
        let sectors = degraded_sectors(
            failure,
            self.region_base,
            self.region_sectors,
            base,
            sectors,
        );
        self.degraded = Some(DegradedTarget {
            kind: self.backend_kind,
            base,
            sectors,
            failure,
            report_bits: self.pending_report & SB_FLAG_REPORT_MASK,
        });
        self.backend_kind = StorageBackendKind::PersistentStub;
        self.configure_ram();
        let r = self.format();
        self.mount_outcome = MountOutcome::Degraded(failure);
        r
    }

    /// The operator's `format fs CONFIRM` while degraded: format the
    /// device region the failed volume occupied (the region a blank-device
    /// boot would format) and switch the FS to it.  The session's RAM
    /// files are dropped, exactly as `format fs` drops a mounted volume's
    /// files.  The generation is drawn fresh from the RNG: the old
    /// superblock may be unreadable, so its generation is unknown, and a
    /// stale old record that happened to carry the new generation would
    /// otherwise replay (same key).  On a write error the boot stays
    /// degraded on the RAM store.
    fn format_degraded_target(&mut self, t: DegradedTarget) -> Result<(), FsError> {
        // degraded-review m-3 (2026-11-27): without the RNG the generation
        // would fall back to the RAM store's small counter — exactly the
        // colliding case the draw exists for.  Refuse; nothing written, the
        // boot stays degraded.  (The volume id is drawn by `format` and has
        // the same rule.)  A failed MEDIUM has no region to format (m-6).
        if t.failure.stage == MountStage::MediumUnavailable || t.sectors == 0 {
            note_format_refusal(FormatRefusal::MediumUnavailable);
            return Err(FsError::UnsupportedBackend);
        }
        let mut g = [0u8; 4];
        if crate::kernel::rng::try_getrandom(&mut g).is_err() {
            note_format_refusal(FormatRefusal::NoRandom);
            return Err(FsError::UnsupportedBackend);
        }
        self.backend_kind = t.kind;
        self.configure_region(t.base, t.sectors);
        self.generation = u32::from_le_bytes(g);
        match self.format() {
            Ok(()) => {
                self.degraded = None;
                self.mount_outcome = MountOutcome::FormattedByOperator;
                Ok(())
            }
            Err(e) => {
                self.degraded = Some(t);
                self.backend_kind = StorageBackendKind::PersistentStub;
                self.configure_ram();
                let _ = self.format();
                self.mount_outcome = MountOutcome::Degraded(t.failure);
                Err(e)
            }
        }
    }

    /// Record a successful mount.  A superblock still flagged
    /// "checkpoint open" means the last log-wrap checkpoint was cut short
    /// (N-2 item 4): the tree mounted, but files may be missing.  Report it,
    /// and clear the flag so the next boot does not repeat a stale report
    /// (best effort — a failed clear only repeats the report).
    ///
    /// efs2-review M-3 (2026-11-26): the flag is no longer cleared here.  A
    /// reset between this mount and the audit row about it lost the report
    /// for good; `acknowledge_mount_report` (main.rs, after the boot audit
    /// flush) clears it.  M-6: a checkpoint whose records ALL landed (only
    /// the closing superblock write was cut) is a clean mount.
    ///
    /// efs2-followup-review F-2 (2026-11-26): the verdict is decided ONCE,
    /// here, before any boot write, and persisted at once in the superblock
    /// (`SB_FLAG_REPORT_*`, kept by every later superblock write) — the
    /// count comparison used to be re-run on the next boot, after boot writes
    /// had added records past a partial checkpoint, and then said "clean".
    /// Completeness is "the checkpoint's LAST record (seq = first + n - 1)
    /// was replayed".  Then detached directories are re-attached (F-1).
    fn mounted(&mut self) {
        self.mount_outcome = if self.pending_report & SB_FLAG_REPORT_RECOVERED != 0 {
            MountOutcome::RecoveredPreviousGeneration
        } else if self.pending_report & SB_FLAG_REPORT_INCOMPLETE != 0 {
            MountOutcome::MountedIncompleteCheckpoint
        } else if !self.checkpoint_open {
            MountOutcome::Mounted
        } else if self.recovered_previous {
            MountOutcome::RecoveredPreviousGeneration
        } else if self.checkpoint_records > 0
            && self.replayed_records > 0
            && self.replay_max_seq >= self.replay_min_seq + u64::from(self.checkpoint_records) - 1
        {
            MountOutcome::Mounted
        } else {
            MountOutcome::MountedIncompleteCheckpoint
        };
        if self.checkpoint_open || self.pending_report != 0 {
            self.flag_clear_pending = true;
        }
        let bits = match self.mount_outcome {
            MountOutcome::RecoveredPreviousGeneration => SB_FLAG_REPORT_RECOVERED,
            MountOutcome::MountedIncompleteCheckpoint => SB_FLAG_REPORT_INCOMPLETE,
            _ => 0,
        };
        if bits != 0 && self.pending_report != bits {
            // Persist the verdict before anything else writes.  After a
            // recovery this writes generation G's superblock (no "open"
            // bit), which matches the all-G log; after a partial mount it
            // keeps G+1 and drops "open" (the report bit carries it now).
            // Best effort: a failed write leaves the "open" bit, which
            // re-derives the same verdict on the next mount.
            self.pending_report = bits;
            if self.write_superblock().is_ok() {
                self.checkpoint_open = false;
            }
        }
        self.reattach_detached();
    }

    /// Clear a still-set "checkpoint open" bit and the persisted report
    /// (see `mounted`), once main.rs has flushed the audit row about it.
    fn acknowledge_mount_report(&mut self) {
        if !self.flag_clear_pending {
            return;
        }
        let pending = self.pending_report;
        self.pending_report = 0;
        if self.write_superblock().is_ok() {
            self.flag_clear_pending = false;
            self.checkpoint_open = false;
        } else {
            self.pending_report = pending;
        }
    }

    /// Directories no path from the root reaches (efs2-followup-review
    /// F-1, 2026-11-26).  Only a self-subtree RENAME an older kernel
    /// accepted can produce one — replay rejects orphans — and every such
    /// component hangs off a parent cycle.  Bounded BFS, no recursion.
    fn unreachable_dirs(&self) -> Vec<u16> {
        let mut by_parent: Vec<usize> = (0..self.dirents.len())
            .filter(|&i| self.dirents[i].used)
            .collect();
        by_parent.sort_by_key(|&i| (self.dirents[i].parent_inode, i));
        let mut reach = alloc::vec![false; self.inodes.len()];
        reach[ROOT_INODE as usize] = true;
        let mut queue: Vec<u16> = alloc::vec![ROOT_INODE];
        let mut head = 0usize;
        while head < queue.len() {
            let dir = queue[head];
            head += 1;
            let start = by_parent.partition_point(|&i| self.dirents[i].parent_inode < dir);
            for &i in &by_parent[start..] {
                let d = &self.dirents[i];
                if d.parent_inode != dir {
                    break;
                }
                let c = d.child_inode as usize;
                if c < reach.len()
                    && !reach[c]
                    && self.inodes[c].used
                    && self.inodes[c].node_type == NodeType::Directory
                {
                    reach[c] = true;
                    queue.push(d.child_inode);
                }
            }
        }
        (1..self.inodes.len())
            .filter(|&i| {
                !reach[i] && self.inodes[i].used && self.inodes[i].node_type == NodeType::Directory
            })
            .filter_map(|i| u16::try_from(i).ok())
            .collect()
    }

    /// Owner rule "never destroy what the user depends on" (F-1/F-4,
    /// 2026-11-26): a detached directory cycle used to be left out of the
    /// next log-wrap checkpoint, i.e. deleted.  Right after the mount, move
    /// ONE directory of each cycle to `/lost+found/<name>.<id>` with an
    /// ordinary, logged RENAME (the same validated op `mv` uses); that makes
    /// its whole component reachable again.  Bounded: at most `MAX_FILES`
    /// moves, each a parent walk of at most `MAX_FILES` steps.  A name
    /// clash or a full volume leaves the rest detached and counted
    /// (`still_detached`, reported — the checkpoint then reports what it
    /// leaves out).  Volatile (RAM) volumes never hold a cycle.
    fn reattach_detached(&mut self) {
        self.reattached = 0;
        self.still_detached = 0;
        self.reattached_ids.clear();
        if self.unreachable_dirs().is_empty() {
            return;
        }
        let lf = match self.op_create_dir_path("/lost+found") {
            Ok(id) => id,
            Err(_) => {
                self.still_detached =
                    u32::try_from(self.unreachable_dirs().len()).unwrap_or(u32::MAX);
                return;
            }
        };
        for _ in 0..MAX_FILES {
            let detached = self.unreachable_dirs();
            let Some(&start) = detached.first() else {
                return;
            };
            // Walk parents from `start` until a directory repeats: that one
            // is on the cycle.
            let mut seen = alloc::vec![false; self.inodes.len()];
            let mut cur = start;
            let mut slot = None;
            for _ in 0..=MAX_FILES {
                if seen[cur as usize] {
                    break;
                }
                seen[cur as usize] = true;
                match self
                    .dirents
                    .iter()
                    .position(|d| d.used && d.child_inode == cur)
                {
                    Some(i) => {
                        slot = Some(i);
                        cur = self.dirents[i].parent_inode;
                    }
                    None => {
                        slot = None;
                        break;
                    }
                }
            }
            let moved = slot.and_then(|_| {
                let i = self
                    .dirents
                    .iter()
                    .position(|d| d.used && d.child_inode == cur)?;
                let d = &self.dirents[i];
                let old = d.name[..d.name_len as usize].to_vec();
                let parent = d.parent_inode;
                let o = core::str::from_utf8(&old).ok()?;
                let suffix = alloc::format!(".{cur}");
                let mut keep = o.len().min(MAX_NAME_LEN - suffix.len());
                while !o.is_char_boundary(keep) {
                    keep -= 1;
                }
                let n = alloc::format!("{}{suffix}", &o[..keep]);
                self.op_move_rename_node(parent, o, lf, &n).ok()?;
                Some(cur)
            });
            match moved {
                Some(id) => {
                    self.reattached += 1;
                    if self.reattached_ids.len() < 4 {
                        self.reattached_ids.push(id);
                    }
                }
                None => {
                    self.still_detached = u32::try_from(detached.len()).unwrap_or(u32::MAX);
                    return;
                }
            }
        }
    }

    /// Format after failed mount attempt(s) and record why.  `failure` is
    /// the most telling failure seen: an existing-volume failure wins over
    /// `NoVolume` (the caller keeps the first one when it tried twice).
    fn format_after(&mut self, failure: Option<MountFailure>) -> Result<(), FsError> {
        // Owner decision 2 (2026-11-26): callers only get here for a
        // `NoVolume` failure (or none): nothing readable is lost.
        debug_assert!(failure.is_none_or(|f| !f.blocks_format()));
        let r = self.format();
        self.mount_outcome = MountOutcome::FormattedBlank;
        r
    }

    /// Mount the volume at the configured region without formatting on
    /// failure.  `read_superblock` adopts the on-disk geometry; a torn or
    /// tampered log is an `Err` the caller decides about.
    fn try_mount(&mut self) -> Result<(), MountFailure> {
        self.migrated_records = None;
        self.migration_deferred = None;
        self.unknown_bound_reached = false;
        self.volume_id = [0; VOLUME_ID_LEN];
        self.scrub_hw = None;
        self.unknown_counted = false;
        self.count_write_failed = false;
        V6_TRIAL_KNOWN.store(false, Ordering::Release);
        self.read_superblock()?;
        // Crypto review M-1 (2026-11-27): a superblock that says v5 over a
        // log that holds v6 records is an old v5 superblock replayed over a
        // v6 volume (or an old kernel's format of one).  Its replay would
        // see an empty tree, and the "migration" — or v5 writes while
        // deferred — would overwrite the v6 records.  Refuse; never write.
        // Costs one read of the whole log on a v5 mount (the migration that
        // follows reads it again).
        if self.disk_version == FS_STATE_VERSION_V5 && !self.migrating {
            for slot in 0..self.log_records {
                #[cfg(not(test))]
                if slot % 256 == 0 {
                    crate::kernel::fault::pet_tick();
                }
                let mut raw = [0u8; RECORD_BYTES];
                self.disk_read(self.record_lba(slot), &mut raw)
                    .map_err(|e| MountFailure::at(MountStage::LogReplay, e))?;
                if looks_like_v6_record(slot, self.log_records, &raw) {
                    return Err(MountFailure::at(MountStage::V5OverV6, FsError::Corrupted));
                }
            }
        }
        if self.disk_version == FS_STATE_VERSION && !self.migrating && self.is_device_backend() {
            self.scrub_hw = self.read_scrub_marker();
        }
        self.recovered_previous = false;
        self.replay_log()
            .map_err(|e| MountFailure::at(MountStage::LogReplay, e))?;
        if self.checkpoint_open && self.replayed_records == 0 {
            self.try_previous_generation();
        }
        // Crypto review I-1 + security review (2026-11-27): a format whose
        // new superblock landed but whose scrub did not finish left an EMPTY
        // volume over the previous volume's log.  INVARIANT (no extra state
        // to keep durable): an empty log is ALWAYS treated as scrub-pending —
        // up to the marker's high-water slot when sector 1 holds a valid
        // marker, else the WHOLE log (a cut before the new marker landed, a
        // v5 superblock, which covers sector 1, no marker ever).  Finished
        // here, before anything else writes; safe because an empty log has no
        // record of this volume and generation, so every slot is residue.  A
        // finished scrub leaves marker 0 (v6) and costs one read of the log
        // per such mount — a v5 volume (no marker) that stays empty reads its
        // whole log at each mount.  Not after a cut checkpoint
        // (`checkpoint_open`: those slots are the previous generation the
        // report is about).  Best effort: an I/O error leaves the state as it
        // was and the next mount retries.
        if self.is_device_backend()
            && !self.migrating
            && self.replayed_records == 0
            && !self.checkpoint_open
        {
            let pending = match (self.disk_version, self.scrub_hw) {
                (FS_STATE_VERSION, Some(hw)) => hw,
                _ => self.log_records,
            };
            // Binding final review m-1 (2026-11-27): own-volume records of
            // another generation survive the scrub (see `scrub_log`); the
            // marker then still covers them, so the next format zeroes them.
            let v6 = self.disk_version == FS_STATE_VERSION;
            if pending > 0 {
                if let Ok(kept_end) = self.scrub_log(0, pending, v6) {
                    if v6 {
                        let hw = kept_end
                            .div_ceil(SCRUB_STEP_SLOTS)
                            .saturating_mul(SCRUB_STEP_SLOTS)
                            .min(self.log_records);
                        let _ = self.write_scrub_marker(hw);
                    }
                }
            }
        }
        // Owner decision 1 (2026-11-26): a v5 volume (or one whose
        // migration a power cut interrupted) is converted in place NOW,
        // before anything else writes.  A failure leaves the volume
        // readable as it was (see the power-cut argument on
        // `migrate_to_v6`) and degrades the boot.
        //
        // R1 (owner decision, 2026-11-26): NOT on an unconfirmed boot.  An
        // OTA trial boot that fails probation falls back to the previous
        // slot, and a kernel there older than c5acdf3f FORMATS a volume it
        // cannot read.  So while `v6_migration_gate()` defers (main.rs sets
        // it from the BCB + measured-boot handoff BEFORE this mount), a v5
        // volume stays v5 and every write is v5 (`write_version`); the
        // first mount on a confirmed boot migrates.  An interrupted
        // migration (`migrating`) is finished regardless: its superblock is
        // already v6, an older kernel cannot read it either way, and only
        // finishing it leaves one consistent writer.
        //
        // Bound (security review, 2026-11-26): `DeferUnknown` (no positive
        // evidence of a trial boot) defers at most `DEFER_BOUND_BOOTS` boots,
        // counted in the v5 superblock, then migrates.  `DeferProbation`
        // (positive evidence) is never overridden — its count only makes a
        // slot that never confirms LOUD (main.rs).  The count write is the
        // same v5 superblock (only bytes 25-27 change), written before any
        // other boot write.  A failed write does not fail the mount (it
        // succeeded) but is REPORTED (gate review M-4, 2026-11-27: the
        // bound holds only if the count lands; a card that rejects the write
        // would sit at "1/3" for ever, so main.rs prints a line and writes a
        // Failure row every such boot).
        //
        // Gate review I-2 (2026-11-27): the unknown count is a count of
        // CONSECUTIVE unknown boots — a boot with positive BCB evidence of a
        // trial (`DeferProbation`) resets it (an `Allow` boot migrates) —
        // and post-mount knowledge of a trial takes this boot back out of it
        // (`note_ota_trial_pending`), so a trial boot whose kernel-side BCB
        // read glitched never reaches the bound.  M-3: the probation count
        // restarts with each trial (`SB_DEFER_TRIAL_TAG`).
        if self.disk_version == FS_STATE_VERSION_V5 && !self.migrating {
            let gate = v6_migration_gate();
            let defer = match gate {
                V6MigrationGate::Allow => false,
                V6MigrationGate::DeferUnknown => {
                    if self.defer_counts.0 >= DEFER_BOUND_BOOTS {
                        self.unknown_bound_reached = true;
                        false
                    } else {
                        self.defer_counts.0 += 1;
                        self.unknown_counted = true;
                        true
                    }
                }
                V6MigrationGate::DeferProbation => {
                    let tag = V6_TRIAL_TAG.load(Ordering::Acquire);
                    if tag != self.defer_trial_tag {
                        self.defer_counts.1 = 0;
                        self.defer_trial_tag = tag;
                    }
                    self.defer_counts.0 = 0;
                    self.defer_counts.1 = self.defer_counts.1.saturating_add(1);
                    true
                }
            };
            if defer {
                let (generation, flags, ckpt) = self.sb_disk;
                let sb = self.encode_sb5(generation, flags, ckpt);
                self.count_write_failed = self.disk_write(self.region_base, &sb).is_err();
                self.migration_deferred = Some(gate);
                return Ok(());
            }
        }
        if self.disk_version == FS_STATE_VERSION_V5 || self.migrating {
            let n = self
                .migrate_to_v6()
                .map_err(|e| MountFailure::at(MountStage::Migration, e))?;
            self.migrated_records = Some(n);
        }
        Ok(())
    }

    /// In-place v5 -> v6 migration (owner decision 1, 2026-11-26).  The
    /// TREE never changes — no checkpoint, no new generation: every log slot
    /// of the committed log the mount just replayed (slots `0..n`; all of
    /// them after a previous-generation recovery, so that recovery still
    /// works) is re-encoded as the same record under v6, bound to its slot
    /// and to a NEW volume id (2026-11-27, crypto review I-2), every other
    /// slot is zeroed (it held stale or torn v5 ciphertext and, through its
    /// zero padding, v5 keystream), and the superblock's v5 padding sectors
    /// 1-7 are zeroed (sector 1 then gets the scrub marker).  Order, each
    /// step durable before the next (in-order persistence assumed, as
    /// everywhere in EFS2):
    ///
    /// 1. v6 superblock with `SB_FLAG_MIGRATING`, the scratch LBA and the
    ///    volume id (one atomic sector 0 write; the v5 superblock's fields
    ///    and flags are kept exactly), then zero superblock sectors 1-7;
    /// 2. per slot: copy the v6 record to the SCRATCH unit (a free extent
    ///    unit) and read it back (M-4), then over the slot, then read it
    ///    back and compare;
    /// 3. v6 superblock without the flag;
    /// 4. zero the scratch copy (not referenced any more); scrub marker at
    ///    the committed log's end (every slot past it is zero).
    ///
    /// Power-cut argument: before step 1's sector lands, the volume is the
    /// untouched v5 volume.  From then until step 3 lands, the superblock
    /// says "migrating" and every mount reads a slot under v6, else v5, else
    /// from the scratch copy when it is a valid v6 record whose seq maps to
    /// that slot — and every live slot is in exactly one of those states:
    /// not yet converted (v5 valid), converted (v6 valid), or torn mid-write
    /// (neither, but its complete v6 copy is in scratch, written before the
    /// slot write began).  A slot that was not a valid record before is not
    /// one after either (zeroed or still stale).  So every cut mounts the
    /// SAME records, and the next mount resumes the migration (idempotent:
    /// converted slots are skipped).  After step 3 every live slot is v6.
    /// The host test cuts power after every single sector write of the
    /// migration and remounts (`fs_v5_volume_migrates_in_place_power_cut_
    /// safe`).  Assumptions (not verified on the RK3588 SD card): 512-byte
    /// sector atomicity and in-order persistence; there is no flush barrier.
    ///
    /// Bounded: one pass over `log_records` slots, 3 x 4 KiB writes + 3
    /// reads each (128 MiB log on a large card: ~32 768 slots, seconds to
    /// tens of seconds once).  Needs one free extent unit for the scratch
    /// copy; a full data area returns `NoBlockSpace` (the boot degrades and
    /// the v5 volume stays readable — free space by mounting it on an older
    /// kernel, or `format fs CONFIRM`).
    fn migrate_to_v6(&mut self) -> Result<u32, FsError> {
        use zeroize::Zeroize;
        let resuming = self.migrating && self.scratch_lba != 0;
        let scratch = if resuming {
            self.scratch_lba
        } else {
            let unit = self.free.first().ok_or(FsError::NoBlockSpace)?;
            self.data_base + u64::from(unit.start)
        };
        // Crypto review I-2 (2026-11-27): a migrated volume gets its volume
        // id here, before any write (an RNG refusal leaves the v5 volume
        // untouched and degrades the boot); a resumed migration keeps the
        // one its MIGRATING superblock carries.
        if !resuming {
            self.volume_id = self.fresh_volume_id()?;
        }
        // The committed log the replay just mounted: slots 0..n (the replay
        // rule) — n = every slot after a previous-generation recovery.  Only
        // those are converted; every other slot is zeroed (2026-11-27: it
        // used to convert valid records of ANY generation, which kept stale
        // residue — and a same-generation stale record past the tail would
        // have tripped the v6 hole check at the next mount).
        let committed = self.replayed_records.min(self.log_records);
        let (generation, raw_flags, checkpoint_records) = self.sb_disk;
        let flags = raw_flags & !SB_FLAG_MIGRATING;
        self.scratch_lba = scratch;
        self.migrating = true;
        self.write_sb6(
            generation,
            flags | SB_FLAG_MIGRATING,
            checkpoint_records,
            scratch,
        )?;
        self.zero_superblock_tail()?;
        self.scrub_hw = None;
        let mut live = 0u32;
        let mut kept_end = 0u32;
        let zero = [0u8; RECORD_BYTES];
        for slot in 0..self.log_records {
            // A 128 MiB log is 32 768 slots: seconds of SD I/O inside the
            // boot phase.  Each batch is proof of progress (the 5B no-BL31
            // chain never delivers the timer IRQ that otherwise pets it).
            #[cfg(not(test))]
            if slot % 256 == 0 {
                crate::kernel::fault::pet_tick();
            }
            let lba = self.record_lba(slot);
            let mut raw = [0u8; RECORD_BYTES];
            self.disk_read(lba, &mut raw)?;
            if slot >= committed {
                // Binding final review m-1 (2026-11-27): a slot that verifies
                // as a record of THIS volume and ANOTHER generation (a v5
                // record under this key, or a v6 record of the new volume id
                // from a resumed migration) is kept: after a checkpoint cut
                // with slot 0 torn it can be the only copy of a file that
                // checkpoint lost.  A v5 one is CONVERTED to v6 in place (a v5
                // record is readable without the key, P-1; written directly,
                // a cut only loses this salvage copy).  A record of the
                // mounted generation past the committed log is zeroed as
                // before (it would trip the hole check / resurrect).  The
                // marker below covers kept slots, so the next format zeroes
                // them.
                if raw.iter().any(|&b| b != 0) {
                    let mounted_gen = self.generation;
                    let other_gen = |body: &[u8]| {
                        parse_record_body(body).is_some_and(|(_, g, _)| g != mounted_gen)
                    };
                    if let Some(mut b) = decode_record6(&self.volume_id, slot, &raw) {
                        let keep = other_gen(&b);
                        b.zeroize();
                        if keep {
                            kept_end = slot + 1;
                            continue;
                        }
                    } else if let Some(mut body) = decode_record5(slot, &raw) {
                        if other_gen(&body) {
                            body[R_VERSION] = FS_STATE_VERSION;
                            let mut b = [0u8; REC6_BODY_LEN];
                            b.copy_from_slice(&body);
                            let v6 = encode_record6(&self.volume_id, slot, &b);
                            b.zeroize();
                            body.zeroize();
                            self.disk_write(lba, &v6)?;
                            kept_end = slot + 1;
                            continue;
                        }
                        body.zeroize();
                    }
                    self.disk_write(lba, &zero)?;
                }
                continue;
            }
            if let Some(mut body) = decode_record6(&self.volume_id, slot, &raw) {
                body.zeroize();
                live += 1;
                continue;
            }
            let (mut body, v6) = if let Some(mut body) = decode_record5(slot, &raw) {
                body[R_VERSION] = FS_STATE_VERSION;
                let mut b = [0u8; REC6_BODY_LEN];
                b.copy_from_slice(&body);
                let v6 = encode_record6(&self.volume_id, slot, &b);
                b.zeroize();
                self.disk_write(scratch, &v6)?;
                // Crypto review M-4 (2026-11-27): the scratch copy is READ
                // BACK before the slot is overwritten — the slot write may
                // start only once a complete copy of the record is on the
                // card.  Durability assumption (stated once, here and on the
                // reference page): there is no flush barrier; a write that
                // returned and reads back is taken as durable, and writes are
                // taken to persist in issue order — unverified on the RK3588
                // SD card (the driver does not enable the SD cache).
                let mut back = [0u8; RECORD_BYTES];
                self.disk_read(scratch, &mut back)?;
                if back != v6 {
                    body.zeroize();
                    return Err(FsError::Corrupted);
                }
                (body, v6)
            } else if let Some((body, v6)) = self.scratch_for(slot)? {
                (body, v6)
            } else {
                // The replay used this slot, so one of the three must hold.
                return Err(FsError::Corrupted);
            };
            self.disk_write(lba, &v6)?;
            let mut back = [0u8; RECORD_BYTES];
            self.disk_read(lba, &mut back)?;
            let readback = decode_record6(&self.volume_id, slot, &back);
            let same = readback.as_deref() == Some(&body[..]);
            body.zeroize();
            if let Some(mut r) = readback {
                r.zeroize();
            }
            if !same {
                return Err(FsError::Corrupted);
            }
            live += 1;
        }
        self.migrating = false;
        self.write_sb6(generation, flags, checkpoint_records, 0)?;
        self.disk_version = FS_STATE_VERSION;
        let _ = self.disk_write(scratch, &zero);
        self.scratch_lba = 0;
        // Every slot >= `committed` is zero now, apart from kept own records
        // (m-1, up to `kept_end`): the scrub marker can say so (best effort —
        // without it the next format zeroes the whole log).
        let hw = committed
            .max(kept_end)
            .div_ceil(SCRUB_STEP_SLOTS)
            .saturating_mul(SCRUB_STEP_SLOTS)
            .min(self.log_records);
        let _ = self.write_scrub_marker(hw);
        Ok(live)
    }

    /// efs2-review I-3 (2026-11-26): the checkpoint was cut after its
    /// opening superblock and before its first record landed.  Nothing of
    /// the previous generation G was overwritten yet (records go to slot 0
    /// onward and slot 0 still holds no generation-G+1 record), so replay G
    /// instead of presenting an empty tree.  Sound, because:
    /// - every record still passes the same magic/version/generation/HMAC
    ///   checks (under G) and the same validation; only the key holder can
    ///   have written them, and the HMAC'd superblock flag says a checkpoint
    ///   from G was in progress;
    /// - it is taken only when EVERY slot is a valid G record and the next
    ///   seq is the wrap point, i.e. exactly the state the checkpoint was
    ///   copying — the last committed state, not an older one;
    /// - EFS2 gives no rollback protection against a card holder anyway (a
    ///   saved image restores any earlier state), and nothing the device
    ///   acknowledged is lost: only the operation that triggered the wrap,
    ///   which had not returned.
    ///
    /// Nothing is written here: RAM is at G with `next_seq` at the wrap
    /// point, so the next write re-runs the checkpoint exactly as before.
    /// On any doubt the empty G+1 mount stands (reported incomplete).
    fn try_previous_generation(&mut self) {
        let current = self.generation;
        self.generation = current.wrapping_sub(1);
        let ok = self.replay_log().is_ok()
            && self.replay_wrapped
            && self
                .next_seq
                .is_multiple_of(u64::from(self.log_records.max(1)));
        if ok {
            self.recovered_previous = true;
            return;
        }
        self.generation = current;
        let restored = self.replay_log();
        debug_assert!(restored.is_ok());
        if restored.is_err() {
            // Cannot happen (it just succeeded); leave an empty tree.
            self.reset_tables();
            self.next_seq = 0;
            self.rebuild_free_list();
        }
    }

    fn set_backend(&mut self, kind: StorageBackendKind) -> Result<(), FsError> {
        match kind {
            StorageBackendKind::Ram | StorageBackendKind::PersistentStub => {
                // Volatile volume: fresh format every boot, same as EFS1.
                self.degraded = None;
                self.backend_kind = kind;
                self.configure_ram();
                self.mount_outcome = MountOutcome::Volatile;
                self.format()
            }
            StorageBackendKind::VirtioBlk => {
                if !blk_virtio::init() {
                    self.backend_kind = StorageBackendKind::PersistentStub;
                    return Err(FsError::UnsupportedBackend);
                }
                let Some(capacity) = blk_virtio::capacity_sectors() else {
                    self.backend_kind = StorageBackendKind::PersistentStub;
                    return Err(FsError::UnsupportedBackend);
                };
                if capacity < MIN_REGION_SECTORS {
                    self.backend_kind = StorageBackendKind::PersistentStub;
                    return Err(FsError::UnsupportedBackend);
                }
                self.backend_kind = kind;
                self.degraded = None;
                // Gap review 2026-10-10 N1: on QEMU this device also carries
                // the A/B OTA window (BCB at LBA 16383, slots at 16384 and
                // 81920 — 72 MiB).  Prefer a region that starts past the
                // window; keep mounting a legacy base-0 volume when one
                // exists (dev disks formatted before this fix); format past
                // the window only when nothing mounts.  A device too small
                // for both stays at base 0 and the doorbell refuses OTA
                // writes (`ota_doorbell_plan::region_overlaps_ota_window`).
                let safe_base = crate::kernel::ota_doorbell_plan::efs2_base_for_shared_disk(
                    capacity,
                    MIN_REGION_SECTORS,
                );
                if safe_base != 0 {
                    self.configure_region(safe_base, capacity - safe_base);
                    let first = match self.try_mount() {
                        Ok(()) => {
                            self.mounted();
                            return Ok(());
                        }
                        Err(f) => f,
                    };
                    // m-4: the safe-base volume's own region, if it verified.
                    let first_sectors = degraded_sectors(
                        first,
                        self.region_base,
                        self.region_sectors,
                        safe_base,
                        capacity - safe_base,
                    );
                    self.configure_region(0, capacity);
                    let legacy = match self.try_mount() {
                        Ok(()) => {
                            self.mounted();
                            return Ok(());
                        }
                        Err(f) => f,
                    };
                    self.configure_region(safe_base, capacity - safe_base);
                    // N-2 (2026-11-26): report the volume that was really
                    // there — the safe-base one if it existed, else a legacy
                    // base-0 one, else neither (blank).  Owner decision 2:
                    // either one existing means DEGRADED, never a format.
                    // The operator's format then targets the safe base (the
                    // region a blank disk gets); the legacy base-0 volume
                    // overlaps the OTA window, which the doorbell refuses
                    // while degraded.
                    let failure = if first.blocks_format() { first } else { legacy };
                    if failure.blocks_format() {
                        // The region the configure above restored is the
                        // device's; a verified safe-base volume keeps its own.
                        let sectors = if first.blocks_format() {
                            first_sectors
                        } else {
                            capacity - safe_base
                        };
                        return self.enter_degraded(failure, safe_base, sectors);
                    }
                    return self.format_after(Some(failure));
                }
                self.configure_region(0, capacity);
                self.mount_or_format()
            }
            #[cfg(any(feature = "blk-tf-sdmmc", test))]
            StorageBackendKind::DwmmcSd => {
                // degraded-review m-6 (2026-11-27): the BOOT medium failing
                // is not "no medium by design": it is remembered across the
                // fallback to the RAM store, so persistence reads OFF (OTA
                // delivery refused, indicator up) instead of Volatile.
                MEDIUM_FAILED.store(true, Ordering::Release);
                // blk_dwmmc::init is idempotent; the disk-blob loader may
                // already have brought the card up during LLM staging.
                if !blk_dwmmc::init() {
                    self.backend_kind = StorageBackendKind::PersistentStub;
                    return Err(FsError::UnsupportedBackend);
                }
                // CSD-decoded capacity only — REFUSE to mount on a guess
                // (the FS region runs to the card end; a guessed size could
                // write past it).
                let Some(capacity) = blk_dwmmc::real_capacity_sectors() else {
                    self.backend_kind = StorageBackendKind::PersistentStub;
                    return Err(FsError::UnsupportedBackend);
                };
                if capacity < FS_SD_BASE_LBA + MIN_REGION_SECTORS + SD_TAIL_GUARD_SECTORS {
                    self.backend_kind = StorageBackendKind::PersistentStub;
                    return Err(FsError::UnsupportedBackend);
                }
                MEDIUM_FAILED.store(false, Ordering::Release);
                self.backend_kind = kind;
                self.degraded = None;
                self.configure_region(
                    FS_SD_BASE_LBA,
                    capacity - FS_SD_BASE_LBA - SD_TAIL_GUARD_SECTORS,
                );
                // Soft-reboot mount failure (board 2026-11-30): after a warm
                // reboot init reached `I` (sdr104), yet the very first data
                // read -- the superblock -- failed, and the boot degraded to
                // the RAM store ("superblock-read: unsupported-backend")
                // while later pack reads worked.  The card survives an
                // SoC-only reset in a stale state the read path's own retry
                // ladder cannot clear (same class as the 2026-10-29
                // `pack-read-failed` fix in `llm_engine`).  Probe the
                // superblock sectors BEFORE `mount_or_format` decides: on a
                // read error, power-cycle + re-init the card once
                // (`reinit_card`) and let the mount proceed either way -- a
                // second failure still lands in degraded mode, never a format.
                #[cfg(feature = "blk-tf-sdmmc")]
                {
                    let mut probe = [0u8; SUPERBLOCK_BYTES];
                    let lba = usize::try_from(FS_SD_BASE_LBA).unwrap_or(usize::MAX);
                    if blk_dwmmc::read_blocks(lba, &mut probe).is_err() {
                        crate::kernel::console_log::status_note(
                            "nexusai: fs: superblock read failed -- power-cycling sd card and retrying once",
                        );
                        if !blk_dwmmc::reinit_card() {
                            crate::kernel::console_log::status_note(
                                "nexusai: fs: sd card re-init failed",
                            );
                        }
                        // Still unreadable in the mode the re-init
                        // negotiated (5 Plus 2026-12-18: SDR104 tuned twice,
                        // superblock read failed twice): one last bring-up
                        // without the UHS modes before the mount decides.
                        // Printed unconditionally - the operator must know
                        // why the card is slow this boot.
                        if blk_dwmmc::read_blocks(lba, &mut probe).is_err() {
                            crate::drivers::uart::Uart::new().write_line(
                                "nexusai: fs: superblock still unreadable -- sd card re-started without UHS (slow mode this boot; see `dwmmc`)",
                            );
                            if !blk_dwmmc::reinit_card_no_uhs() {
                                crate::kernel::console_log::status_note(
                                    "nexusai: fs: sd card re-init without UHS failed",
                                );
                            }
                        }
                    }
                }
                self.mount_or_format()
            }
        }
    }
}

/// degraded-review m-4 (2026-11-27): the region the operator's format of a
/// degraded volume uses — the volume's own (adopted, possibly confined)
/// region when its superblock VERIFIED (the failure came later: log replay,
/// migration, v5-over-v6), else the device region a blank boot would use.
fn degraded_sectors(
    failure: MountFailure,
    adopted_base: u64,
    adopted_sectors: u64,
    base: u64,
    device_sectors: u64,
) -> u64 {
    match failure.stage {
        MountStage::LogReplay | MountStage::Migration | MountStage::V5OverV6
            if adopted_base == base && adopted_sectors <= device_sectors =>
        {
            adopted_sectors
        }
        _ => device_sectors,
    }
}

/// `fs salvage` (2026-11-27): how a failed-mount stage reads for salvage
/// (`salvage_rules::eligibility`).  Exhaustive on purpose: a new stage must
/// be classified here before it compiles.
fn salvage_stage_class(stage: MountStage) -> salvage_rules::StageClass {
    use salvage_rules::StageClass;
    match stage {
        MountStage::LogReplay => StageClass::ReplayRejected,
        MountStage::Migration => StageClass::ReplayedThenFailed,
        MountStage::SuperblockRead | MountStage::SuperblockGeometry | MountStage::SuperblockTag => {
            StageClass::NoTrustedSuperblock
        }
        MountStage::NoVolume | MountStage::NewerVersion | MountStage::ForeignOrRekeyed => {
            StageClass::ForeignOrNewer
        }
        MountStage::V5OverV6 | MountStage::UnboundV6 => StageClass::Unbound,
        MountStage::MediumUnavailable => StageClass::NoMedium,
    }
}

/// What `fs salvage status|mount` found.  Ids and counts only (the console
/// line is tee'd to the persisted console log; names can be PHI).
#[derive(Clone, Copy)]
pub struct SalvageReport {
    /// The stage the boot's mount failed at.
    pub stage: MountStage,
    pub scan: salvage_rules::LogScan,
    pub tree: salvage_rules::TreeCounts,
    /// A cut checkpoint left the prefix empty and the previous generation
    /// (whole on disk) was replayed instead, as a normal mount would.
    pub recovered_previous: bool,
    /// The prefix ends inside a cut log-wrap checkpoint: files written
    /// before that wrap may be missing (fix round 1 m-2).
    pub partial_checkpoint: bool,
}

/// Why `fs salvage` refused.  Nothing was written in any of these cases.
#[derive(Clone, Copy)]
pub enum SalvageRefusal {
    NotInitialized,
    /// The boot is not degraded (the volume mounted, or the store is
    /// volatile by design): there is nothing to salvage.
    NotDegraded,
    /// The failed stage does not allow a prefix (`salvage_rules::eligibility`).
    Stage(&'static str),
    /// mount while mounted / off while not mounted.
    State(&'static str),
    /// The superblock no longer reads as it did at boot (re-read now).
    Superblock(MountStage),
    /// A log slot could not be read: the scan stops, nothing is guessed.
    Io(FsError),
    /// The committed prefix itself does not replay / validate.
    PrefixRejected(FsError),
    /// The scan and the replay disagree about the prefix (the device
    /// changed between the two reads).
    Changed,
}

impl SalvageRefusal {
    /// The console text (no names).
    pub fn text(self) -> alloc::string::String {
        use alloc::format;
        use alloc::string::String;
        match self {
            Self::NotInitialized => String::from("the filesystem is not initialized"),
            Self::NotDegraded => String::from(
                "nothing to salvage - this boot did not degrade (no volume failed to mount)",
            ),
            Self::Stage(why) | Self::State(why) => String::from(why),
            Self::Superblock(st) => format!(
                "the superblock no longer verifies (stage={}); nothing read",
                mount_stage_name(st)
            ),
            Self::Io(e) => format!(
                "a log slot could not be read (err={}); nothing is guessed",
                fs_error_name(e)
            ),
            Self::PrefixRejected(e) => format!(
                "the committed prefix itself does not replay (err={}); nothing mounted",
                fs_error_name(e)
            ),
            Self::Changed => {
                String::from("the log changed between the scan and the replay; nothing mounted")
            }
        }
    }
}

impl FileSystem {
    /// `fs salvage` (2026-11-27, `PRODUCTION_READINESS` blocker 9): open the
    /// volume a degraded boot left untouched as a READ-ONLY instance.  Reads
    /// only: the superblock (re-verified now, the same `read_superblock` the
    /// boot ran), the v5-over-v6 structural check for a v5 superblock, one
    /// pass over every log slot (`salvage_rules::scan_log`: prefix / hole /
    /// valid records after it) and the replay of the committed prefix with
    /// the rule-3 hole refusal off (`salvage`).  No scrub, no migration, no
    /// report-flag write, no `/lost+found` re-attach (that one only edits RAM
    /// but changes what the prefix shows) — `mounted()` is never called.  The
    /// instance has `salvage` set, so even a missed path cannot write
    /// (`disk_write`).  Records after the hole are counted, never applied:
    /// over a missing record they can resurrect deleted or superseded state.
    fn salvage_open(t: DegradedTarget) -> Result<(FileSystem, SalvageReport), SalvageRefusal> {
        if let salvage_rules::Eligibility::Refused(why) =
            salvage_rules::eligibility(salvage_stage_class(t.failure.stage))
        {
            return Err(SalvageRefusal::Stage(why));
        }
        if t.sectors == 0 {
            return Err(SalvageRefusal::Stage("the failed volume has no region"));
        }
        let mut s = FileSystem::new();
        s.salvage = true;
        s.backend_kind = t.kind;
        s.configure_region(t.base, t.sectors);
        s.read_superblock()
            .map_err(|f| SalvageRefusal::Superblock(f.stage))?;
        if s.disk_version == FS_STATE_VERSION_V5 && !s.migrating {
            for slot in 0..s.log_records {
                #[cfg(not(test))]
                if slot % 256 == 0 {
                    crate::kernel::fault::pet_tick();
                }
                let mut raw = [0u8; RECORD_BYTES];
                s.disk_read(s.record_lba(slot), &mut raw)
                    .map_err(SalvageRefusal::Io)?;
                if looks_like_v6_record(slot, s.log_records, &raw) {
                    return Err(SalvageRefusal::Superblock(MountStage::V5OverV6));
                }
            }
        }
        let scan = salvage_rules::scan_log(s.log_records, |slot| {
            #[cfg(not(test))]
            if slot % 256 == 0 {
                crate::kernel::fault::pet_tick();
            }
            match s.read_record(slot) {
                Ok(Some(_)) => salvage_rules::Slot::Record,
                Ok(None) => salvage_rules::Slot::NotRecord,
                Err(_) => salvage_rules::Slot::Unreadable,
            }
        });
        s.recovered_previous = false;
        s.replay_log().map_err(SalvageRefusal::PrefixRejected)?;
        if s.checkpoint_open && s.replayed_records == 0 {
            s.try_previous_generation();
        }
        if !s.recovered_previous && s.replayed_records != scan.prefix {
            return Err(SalvageRefusal::Changed);
        }
        let tree = s.salvage_counts();
        // Fix round 1 m-2: the same completeness verdict `mounted()` gives a
        // normal mount — a cut log-wrap checkpoint whose LAST record is not in
        // the prefix (or a persisted incomplete report) is a partial snapshot.
        let partial_checkpoint = !s.recovered_previous
            && (s.pending_report & SB_FLAG_REPORT_INCOMPLETE != 0
                || (s.checkpoint_open
                    && !(s.checkpoint_records > 0
                        && s.replayed_records > 0
                        && s.replay_max_seq
                            >= s.replay_min_seq + u64::from(s.checkpoint_records) - 1)));
        s.degraded = Some(t);
        s.mount_outcome = MountOutcome::Degraded(t.failure);
        let report = SalvageReport {
            stage: t.failure.stage,
            scan,
            tree,
            recovered_previous: s.recovered_previous,
            partial_checkpoint,
        };
        Ok((s, report))
    }

    /// Directories and files reachable from the root of the replayed tree
    /// (each inode once, hard links included once).  Bounded BFS, no
    /// recursion (same shape as `unreachable_dirs`).
    fn salvage_counts(&self) -> salvage_rules::TreeCounts {
        let mut by_parent: Vec<usize> = (0..self.dirents.len())
            .filter(|&i| self.dirents[i].used)
            .collect();
        by_parent.sort_by_key(|&i| (self.dirents[i].parent_inode, i));
        let mut seen = alloc::vec![false; self.inodes.len()];
        seen[ROOT_INODE as usize] = true;
        let mut queue: Vec<u16> = alloc::vec![ROOT_INODE];
        let mut head = 0usize;
        let mut t = salvage_rules::TreeCounts::default();
        while head < queue.len() {
            let dir = queue[head];
            head += 1;
            let start = by_parent.partition_point(|&i| self.dirents[i].parent_inode < dir);
            for &i in &by_parent[start..] {
                let d = &self.dirents[i];
                if d.parent_inode != dir {
                    break;
                }
                let c = d.child_inode as usize;
                if c >= self.inodes.len() || seen[c] || !self.inodes[c].used {
                    continue;
                }
                seen[c] = true;
                let node = &self.inodes[c];
                if node.node_type == NodeType::Directory {
                    t.dirs += 1;
                    queue.push(d.child_inode);
                } else {
                    t.files += 1;
                    if node.inline_data.is_some() || node.size == 0 {
                        t.inline_files += 1;
                    } else {
                        t.extent_files += 1;
                    }
                }
            }
        }
        t
    }
}

/// Why `fs repair` did not run to the end.
#[derive(Clone, Copy)]
pub enum RepairRefusal {
    NotInitialized,
    /// `check_rules::repair_plan` refused; nothing was written.
    Plan(&'static str),
    /// The volume is not one the log rewrite may touch (format v5 kept for
    /// an unconfirmed image, a migration in progress).  Nothing written.
    Format,
    /// The corrected tables still do not validate: the log was NOT
    /// rewritten (a `/lost+found` directory may have been created).
    StillInvalid,
    /// The log rewrite failed part-way (a device write error, or the live
    /// state does not fit the log).  The next mount reports an incomplete
    /// checkpoint if the cut was inside it.
    Write(FsError),
}

impl RepairRefusal {
    pub fn text(self) -> alloc::string::String {
        use alloc::string::String;
        match self {
            Self::NotInitialized => String::from("the filesystem is not initialized"),
            Self::Plan(why) => String::from(why),
            Self::Format => String::from(
                "the volume is still on-disk format v5 (kept for an unconfirmed image) or mid-migration: nothing written; see `fs`",
            ),
            Self::StillInvalid => String::from(
                "the corrected tables still do not validate: the log was NOT rewritten; see `fs check`",
            ),
            Self::Write(e) => alloc::format!(
                "the log rewrite FAILED (err={}): the medium did not accept it; do not power off before copying what you need, then replace the card",
                fs_error_name(e)
            ),
        }
    }
}

impl FileSystem {
    /// A read-only second look at a region's superblock (`salvage` set, so
    /// no path of the instance can write).
    fn check_probe(kind: StorageBackendKind, base: u64, sectors: u64) -> FileSystem {
        let mut t = FileSystem::new();
        t.salvage = true;
        t.backend_kind = kind;
        t.configure_region(base, sectors);
        t
    }

    fn check_slot(&self, slot: u32) -> check_rules::SlotRead {
        #[cfg(not(test))]
        if slot.is_multiple_of(256) {
            crate::kernel::fault::pet_tick();
        }
        match self.read_record(slot) {
            Ok(Some(_)) => check_rules::SlotRead::Record,
            Ok(None) => check_rules::SlotRead::NotRecord,
            Err(_) => check_rules::SlotRead::Unreadable,
        }
    }

    fn check_nodes(&self) -> (Vec<check_rules::Node>, Vec<check_rules::Name>) {
        let nodes = self
            .inodes
            .iter()
            .map(|f| check_rules::Node {
                used: f.used,
                dir: f.node_type == NodeType::Directory,
                links: f.link_count,
            })
            .collect();
        let names = self
            .dirents
            .iter()
            .filter(|d| d.used)
            .map(|d| check_rules::Name {
                parent: d.parent_inode,
                child: d.child_inode,
            })
            .collect();
        (nodes, names)
    }

    /// The live tables against themselves (`check_rules` holds the rules;
    /// the extent and size rules are the ones `validate_replayed_state`
    /// applies at mount, counted instead of refused).
    fn check_tree(&mut self) -> check_rules::TreeFindings {
        let (nodes, names) = self.check_nodes();
        let mut t = check_rules::check_names(&nodes, &names, ROOT_INODE);
        let mut extents: Vec<(u32, u32)> = Vec::new();
        for f in &self.inodes {
            if !f.used {
                continue;
            }
            extents.extend(f.extents.iter().map(|e| (e.start, e.len)));
            let holds = match &f.inline_data {
                Some(inline) => {
                    if inline.len() as u64 == f.size {
                        f.size
                    } else {
                        0
                    }
                }
                None => f.extents.iter().map(|e| u64::from(e.len)).sum::<u64>() * SECTOR as u64,
            };
            if (f.node_type == NodeType::Directory && f.size != 0) || holds < f.size {
                t.size_over_content += 1;
            }
        }
        let (bad, overlaps) =
            check_rules::check_extents(&mut extents, self.data_sectors, EXTENT_UNIT_U32);
        t.bad_extents = bad;
        t.extent_overlaps = overlaps;
        // Detached = a directory WITH a sound name that no path reaches (a
        // parent cycle); one without a name is counted as an orphan above.
        let unreachable = self.unreachable_dirs();
        let detached = unreachable
            .iter()
            .filter(|&&id| {
                names
                    .iter()
                    .any(|&n| n.child == id && check_rules::name_fault(&nodes, n).is_none())
            })
            .count();
        t.detached_dirs = u32::try_from(detached).unwrap_or(u32::MAX);
        if t.first_inode.is_none() && detached != 0 {
            t.first_inode = unreachable.first().copied();
        }
        // Free list: recompute, compare, put the live one back (a scan
        // changes nothing).
        if bad == 0 {
            let live = core::mem::take(&mut self.free);
            self.rebuild_free_list();
            t.free_mismatch = live.len() != self.free.len()
                || live
                    .iter()
                    .zip(&self.free)
                    .any(|(a, b)| a.start != b.start || a.len != b.len);
            self.free = live;
        }
        t
    }

    /// `fs check data`: every extent of every file read once, one extent
    /// unit (64 KiB) per read.  Readability only - there is no tag to check
    /// the bytes against.
    fn check_data(&self) -> check_rules::DataHealth {
        let mut d = check_rules::DataHealth::default();
        let mut buf = alloc::vec![0u8; EXTENT_UNIT * SECTOR];
        for (i, f) in self.inodes.iter().enumerate() {
            if !f.used || f.node_type != NodeType::File || f.extents.is_empty() {
                continue;
            }
            d.files += 1;
            let mut bad_here = false;
            for e in &f.extents {
                let mut off = 0u32;
                while off < e.len {
                    #[cfg(not(test))]
                    crate::kernel::fault::pet_tick();
                    let n = (e.len - off).min(EXTENT_UNIT_U32) as usize;
                    let lba = self.data_base + u64::from(e.start) + u64::from(off);
                    d.units += 1;
                    if u64::from(e.start) + u64::from(off) + n as u64 > self.data_sectors
                        || self.disk_read(lba, &mut buf[..n * SECTOR]).is_err()
                    {
                        d.unreadable_units += 1;
                        bad_here = true;
                    }
                    off += EXTENT_UNIT_U32;
                }
            }
            if bad_here {
                d.files_affected += 1;
                if d.first_inode.is_none() {
                    d.first_inode = u16::try_from(i).ok();
                }
            }
        }
        {
            use zeroize::Zeroize;
            buf.zeroize();
        }
        d
    }

    /// One scan of the mounted volume.  Reads only.
    fn check_mounted(&mut self, deep: bool) -> check_rules::Report {
        let mut probe =
            FileSystem::check_probe(self.backend_kind, self.region_base, self.region_sectors);
        let superblock = match probe.read_superblock() {
            Ok(()) if probe.generation == self.generation && probe.volume_id == self.volume_id => {
                check_rules::Superblock::Sound
            }
            Ok(()) => check_rules::Superblock::Differs,
            Err(f) if f.stage == MountStage::SuperblockRead => check_rules::Superblock::Unreadable,
            Err(_) => check_rules::Superblock::Invalid,
        };
        // A seq that is a multiple of the log size is an empty generation or
        // a full one; either end slot holding a record says full.
        let n = self.log_records;
        let full = n != 0
            && self.next_seq != 0
            && self.next_seq.is_multiple_of(u64::from(n))
            && (matches!(self.read_record(0), Ok(Some(_)))
                || matches!(self.read_record(n - 1), Ok(Some(_))));
        let expected = check_rules::committed_records(self.next_seq, n, full);
        let log = check_rules::scan_committed(expected, |slot| self.check_slot(slot));
        let tree = self.check_tree();
        let data = deep.then(|| self.check_data());
        check_rules::Report::Mounted {
            volatile: !self.is_device_backend(),
            superblock,
            log,
            tree,
            data,
        }
    }

    /// The volume a degraded boot left untouched, looked at again.  Reads
    /// only (the probe cannot write).
    fn check_degraded(t: DegradedTarget) -> check_rules::Report {
        let mut probe = FileSystem::check_probe(t.kind, t.base, t.sectors);
        let (now, log) = match probe.read_superblock() {
            Err(f) => (Some(mount_stage_name(f.stage)), None),
            Ok(()) => {
                let scan = salvage_rules::scan_log(probe.log_records, |slot| {
                    match probe.check_slot(slot) {
                        check_rules::SlotRead::Record => salvage_rules::Slot::Record,
                        check_rules::SlotRead::NotRecord => salvage_rules::Slot::NotRecord,
                        check_rules::SlotRead::Unreadable => salvage_rules::Slot::Unreadable,
                    }
                });
                let hole_unreadable =
                    matches!(scan.hole_at, Some((_, salvage_rules::HoleKind::Unreadable)));
                (
                    None,
                    Some((
                        scan.prefix,
                        scan.after_hole,
                        scan.unreadable_after + u32::from(hole_unreadable),
                    )),
                )
            }
        };
        check_rules::Report::Degraded(check_rules::DegradedLook {
            stage: mount_stage_name(t.failure.stage),
            was_read_failure: t.failure.stage == MountStage::SuperblockRead,
            now,
            log,
        })
    }

    /// `fs repair CONFIRM` on the mounted volume (see `efs2_check.rs` for
    /// what it does and never does).  The caller has checked the console
    /// rules; this checks the volume's.
    fn repair(&mut self) -> Result<(check_rules::RepairDone, check_rules::Report), RepairRefusal> {
        let before = self.check_mounted(false);
        let mut done = check_rules::RepairDone::default();
        match check_rules::repair_plan(&before) {
            check_rules::RepairPlan::Refused(why) => return Err(RepairRefusal::Plan(why)),
            check_rules::RepairPlan::Nothing => return Ok((done, before)),
            check_rules::RepairPlan::Rewrite => {}
        }
        if self.salvage || self.migrating || self.write_version() != FS_STATE_VERSION {
            return Err(RepairRefusal::Format);
        }
        let check_rules::Report::Mounted { tree, .. } = before else {
            return Err(RepairRefusal::Format);
        };
        if tree.correctable() != 0 {
            // 1. Entries that name nothing or hang under a non-directory:
            //    dropped (the entry, never the inode it may still name).
            let (nodes, _) = self.check_nodes();
            for d in &mut self.dirents {
                if d.used
                    && check_rules::name_fault(
                        &nodes,
                        check_rules::Name {
                            parent: d.parent_inode,
                            child: d.child_inode,
                        },
                    )
                    .is_some()
                {
                    *d = DirEntry::empty();
                    done.names_dropped += 1;
                }
            }
            // 2. In-use inodes no entry names: a name under /lost+found,
            //    `inode.<id>` (an id, never a guess at the lost name).
            let mut named = alloc::vec![0u32; self.inodes.len()];
            for d in self.dirents.iter().filter(|d| d.used) {
                named[d.child_inode as usize] += 1;
            }
            let orphans: Vec<u16> = (0..self.inodes.len())
                .filter(|&i| self.inodes[i].used && i != ROOT_INODE as usize && named[i] == 0)
                .filter_map(|i| u16::try_from(i).ok())
                .collect();
            if !orphans.is_empty() {
                if let Ok(lf) = self.op_create_dir_path("/lost+found") {
                    for id in orphans {
                        let name = alloc::format!("inode.{id}");
                        let room = self.dirents.iter().any(|d| !d.used);
                        if id == lf || !room || self.find_dirent_slot(lf, name.as_bytes()).is_some()
                        {
                            continue;
                        }
                        self.add_dirent_slot(lf, id, name.as_bytes());
                        named[id as usize] = 1;
                        done.attached += 1;
                    }
                }
            }
            // 3. Link counts = names (a directory has exactly one).
            for (i, f) in self.inodes.iter_mut().enumerate() {
                if !f.used || i == ROOT_INODE as usize || named[i] == 0 {
                    continue;
                }
                let want = u8::try_from(named[i].min(255)).unwrap_or(u8::MAX);
                if f.link_count != want {
                    f.link_count = want;
                    done.links_fixed += 1;
                }
            }
            // 4. Directory cycles: the mount's own re-attach.
            self.reattach_detached();
            done.reattached = self.reattached;
            // 5. Free list from the extents.
            if tree.free_mismatch {
                self.rebuild_free_list();
                done.free_rebuilt = true;
            }
            if self.validate_replayed_state().is_err() {
                return Err(RepairRefusal::StillInvalid);
            }
        }
        // The rewrite: the log-wrap checkpoint, started early.  A generation
        // must start at slot 0 (the replay rule), i.e. at a seq that is a
        // multiple of the log size.
        let n = u64::from(self.log_records.max(1));
        self.next_seq = self.next_seq.div_ceil(n) * n;
        let seq0 = self.next_seq;
        self.checkpoint_log().map_err(RepairRefusal::Write)?;
        done.records_written = u32::try_from(self.next_seq - seq0).unwrap_or(u32::MAX);
        let after = self.check_mounted(false);
        Ok((done, after))
    }
}

/// `fs check [data]`: one read-only scan of the mounted volume, or of the
/// volume a degraded boot left untouched.  Nothing is written.
pub fn check(deep: bool) -> Result<check_rules::Report, FsError> {
    ensure_init()?;
    Ok(FS.with_mut(|fs| match fs.degraded {
        Some(t) => FileSystem::check_degraded(t),
        None if MEDIUM_FAILED.load(Ordering::Acquire) => check_rules::Report::NoMedium,
        None => fs.check_mounted(deep),
    }))
}

/// `fs repair CONFIRM`.  Confirmation and the local-console rule are the
/// caller's job (`check_rules::repair_may_run`).
pub fn repair() -> Result<(check_rules::RepairDone, check_rules::Report), RepairRefusal> {
    ensure_init().map_err(|_| RepairRefusal::NotInitialized)?;
    if SALVAGE_MOUNTED.load(Ordering::Acquire) {
        return Err(RepairRefusal::Plan(
            "a salvage mount is active; `fs salvage off` first (nothing written)",
        ));
    }
    FS.with_mut(|fs| match fs.degraded {
        Some(_) => Err(RepairRefusal::Plan(check_rules::REFUSE_DEGRADED)),
        None if MEDIUM_FAILED.load(Ordering::Acquire) => {
            Err(RepairRefusal::Plan(check_rules::REFUSE_NO_MEDIUM))
        }
        None => fs.repair(),
    })
}

/// Test-only: damage the LIVE tables the way a kernel bug would, so the
/// scanner and the repair have something to find.  `kind`: 0 = wrong link
/// count on `path`, 1 = drop every name of `path` (orphan), 2 = add an entry
/// that names an unused inode, 3 = put the first free run on the free list
/// twice, 4 = make `path` claim the extents of `other`.
#[cfg(test)]
pub(crate) fn test_damage_tables(kind: u8, path: &str, other: &str) {
    FS.with_mut(|fs| {
        let id = fs.resolve_path_internal(path).ok().flatten().unwrap_or(0);
        match kind {
            0 => fs.inodes[id as usize].link_count = 7,
            1 => {
                for d in &mut fs.dirents {
                    if d.used && d.child_inode == id {
                        *d = DirEntry::empty();
                    }
                }
            }
            2 => fs.add_dirent_slot(ROOT_INODE, (MAX_FILES - 1) as u16, b"ghost"),
            3 => {
                if let Some(first) = fs.free.first().copied() {
                    fs.free.push(first);
                }
            }
            _ => {
                let o = fs.resolve_path_internal(other).ok().flatten().unwrap_or(0);
                fs.inodes[id as usize].extents = fs.inodes[o as usize].extents.clone();
            }
        }
    });
}

/// `fault inject fs-log-damage` (fault-injection builds only, never in a
/// shipped image; `make test-fs-check`): flip one byte of the SECOND
/// committed log record on the medium, the way a decayed sector would read,
/// so `fs check` has something real to find on a mounted volume.  Returns
/// the damaged slot, `None` when the log holds fewer than two records.
#[cfg(feature = "fault-injection")]
pub fn fault_damage_log_slot() -> Option<u32> {
    ensure_init().ok()?;
    FS.with_mut(|fs| {
        if fs.degraded.is_some() || fs.next_seq % u64::from(fs.log_records.max(1)) < 2 {
            return None;
        }
        let mut raw = [0u8; RECORD_BYTES];
        let lba = fs.record_lba(1);
        fs.disk_read(lba, &mut raw).ok()?;
        raw[0] ^= 0xFF;
        fs.disk_write(lba, &raw).ok()?;
        Some(1)
    })
}

/// Test-only: absolute LBA of the first data sector of an extent file.
#[cfg(test)]
pub(crate) fn test_first_extent_lba(path: &str) -> Option<u64> {
    FS.with_ref(|fs| {
        let id = fs.resolve_path_internal(path).ok().flatten()?;
        let e = fs.inodes[id as usize].extents.first()?;
        Some(fs.data_base + u64::from(e.start))
    })
}

/// Helper: does this extent list fit one record?
fn units_extent_fits(extents: &[Extent]) -> bool {
    extents.len() <= RECORD_EXTENTS_WRITE_MAX
}

// ---------------------------------------------------------------------------
// Global singleton + public API (signatures unchanged from EFS1 except the
// three stat fns, whose size field is u64 now — required by "unlimited":
// 128 GiB > u32).
// ---------------------------------------------------------------------------

struct GlobalFs {
    inner: UnsafeCell<FileSystem>,
}

// Safety: with_mut/with_ref are the only accessors; callers serialize through the kernel FS lock path.
unsafe impl Sync for GlobalFs {}

impl GlobalFs {
    const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(FileSystem::new()),
        }
    }

    fn with_mut<R>(&self, f: impl FnOnce(&mut FileSystem) -> R) -> R {
        // Safety: GlobalFs contract above — exclusive borrow for the closure.
        let fs = unsafe { &mut *self.inner.get() };
        f(fs)
    }

    fn with_ref<R>(&self, f: impl FnOnce(&FileSystem) -> R) -> R {
        // Safety: GlobalFs contract above — shared borrow for the closure.
        let fs = unsafe { &*self.inner.get() };
        f(fs)
    }
}

static FS: GlobalFs = GlobalFs::new();
/// `fs salvage` (2026-11-27; shape fixed by the security review the same
/// day): the READ-ONLY salvage view of the damaged volume, a SEPARATE
/// instance.  `FS` stays the degraded RAM store throughout, so every reader
/// and writer of the normal API — SSH/SFTP, Python, agent tools, NXUI, and
/// every kernel config or security load (sshd keys and config, the fs ACL,
/// revocation lists, server pins, the user store, the trust bundle, autonomy
/// settings) — sees the live RAM store and NEVER the committed prefix, which
/// may be an older state (a revoked key or a removed user would come back).
/// This cell is reached only through the `salvage_*` read functions below,
/// whose one caller is the local-console `fs salvage` verb.  Empty
/// (`FileSystem::new()`) when nothing is mounted.  Never persisted.
static SALVAGE_VIEW: GlobalFs = GlobalFs::new();
static SALVAGE_MOUNTED: AtomicBool = AtomicBool::new(false);
static INITIALIZED: AtomicBool = AtomicBool::new(false);
/// The SD boot medium failed this boot (degraded-review m-6, 2026-11-27).
static MEDIUM_FAILED: AtomicBool = AtomicBool::new(false);
/// Why the last `format_volume` refused (degraded final review m-2,
/// 2026-11-27): the console printed "the boot medium did not accept the
/// write" for an RNG refusal too.  `FormatRefusal as u8`.
static LAST_FORMAT_REFUSAL: AtomicU8 = AtomicU8::new(FormatRefusal::Write as u8);

/// Cause of a refused / failed `format_volume` (console text only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatRefusal {
    /// The format ran and a write (or read) failed.
    Write = 0,
    /// No boot medium to format (m-6).
    MediumUnavailable = 1,
    /// The random generator refused (no volume id / generation draw, m-3).
    NoRandom = 2,
}

fn note_format_refusal(r: FormatRefusal) {
    LAST_FORMAT_REFUSAL.store(r as u8, Ordering::Release);
}

/// The cause of the last refused `format_volume` (meaningful after an `Err`).
pub fn last_format_refusal() -> FormatRefusal {
    match LAST_FORMAT_REFUSAL.load(Ordering::Acquire) {
        1 => FormatRefusal::MediumUnavailable,
        2 => FormatRefusal::NoRandom,
        _ => FormatRefusal::Write,
    }
}

pub const ROOT_INODE: u16 = 0;

pub fn init() {
    // Keys BEFORE the initial Ram format: the format writes a superblock
    // (HMAC'd, and encrypted when encryption is on) — doing it keyless and
    // enabling crypto afterwards would read that superblock back as garbage.
    // Boot must fail closed on key failure (HIPAA §164.312(a)(2)(iv)).
    if crate::kernel::branding::FS_ENCRYPTION_ENABLED {
        if let Err(why) = init_encryption() {
            panic!("fs: filesystem encryption initialization failed: {}", why);
        }
    }
    init_hmac_key();
    MEDIUM_FAILED.store(false, Ordering::Release);
    FS.with_mut(|fs| {
        fs.backend_kind = StorageBackendKind::Ram;
        fs.configure_ram();
        let _ = fs.format();
    });
    INITIALIZED.store(true, Ordering::Release);
}

pub fn select_storage_backend(kind: StorageBackendKind) -> Result<(), FsError> {
    ensure_init()?;
    // `fs salvage` (2026-11-27): a backend switch drops the salvage view
    // (it belongs to the failed mount this switch replaces).
    salvage_drop();
    FS.with_mut(|fs| fs.set_backend(kind))
}

/// Reformat the active backend: ALL files are destroyed.  On EFS2 this is a
/// superblock with a NEW random volume id (and generation + 1), then a scrub
/// of the old log up to the scrub marker (crypto review I-1/I-2, 2026-11-27;
/// doc brought up to date by the binding final review m-4): the old records
/// no longer verify under the new id, and the scrub zeroes them; a cut scrub
/// is finished by the next mount.  Data extents are not overwritten.
/// Confirmation is the caller's job (the CLI requires CONFIRM).
///
/// Owner decision 2 (2026-11-26): while the boot is DEGRADED this formats
/// the device's unmounted volume (the operator's resolution) and puts it
/// back in use; see `FileSystem::format_degraded_target`.
pub fn format_volume() -> Result<(), FsError> {
    ensure_init()?;
    note_format_refusal(FormatRefusal::Write);
    // `fs salvage` (2026-11-27): the operator leaves the salvage view first
    // (`fs salvage off`); the console says so before calling here.
    if SALVAGE_MOUNTED.load(Ordering::Acquire) {
        return Err(FsError::UnsupportedBackend);
    }
    // m-6: a failed boot medium has nothing to format; formatting the RAM
    // store would only look like a resolution.
    if MEDIUM_FAILED.load(Ordering::Acquire) && FS.with_ref(|fs| fs.degraded.is_none()) {
        note_format_refusal(FormatRefusal::MediumUnavailable);
        return Err(FsError::UnsupportedBackend);
    }
    FS.with_mut(|fs| match fs.degraded {
        Some(t) => fs.format_degraded_target(t),
        None => fs.format(),
    })
}

/// `Some(live records)` when this boot's mount migrated the volume from
/// on-disk format v5 to v6 (owner decision 1, 2026-11-26): main.rs prints
/// one UART line and writes one audit row.
pub fn migration_report() -> Option<u32> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return None;
    }
    FS.with_ref(|fs| fs.migrated_records)
}

/// On-disk format version this kernel writes (6).
pub const fn on_disk_format_version() -> u8 {
    FS_STATE_VERSION
}

/// Whether the v5 -> v6 migration may run at this boot's mount (R1, owner
/// decision 2026-11-26: "the migration waits until the running image is
/// confirmed").  Decided by main.rs BEFORE the mount from what exists
/// outside the volume — the boot-control block and the measured-boot
/// handoff (`ota_boot_reconcile::fs_migration_gate`); `/ota/state.bin`
/// lives IN the volume and cannot be read first.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum V6MigrationGate {
    /// Not under OTA (no boot-control block: QEMU, dev boards, images
    /// flashed directly, first boot) or the running slot is confirmed.
    Allow,
    /// The BCB shows a candidate on a probationary boot (or its last try):
    /// the running image may be rolled back.
    DeferProbation,
    /// The first stage read a boot-control block this kernel could not:
    /// the confirmation state is unknown.  BOUNDED: defers at most
    /// `DEFER_BOUND_BOOTS` boots (counted in the v5 superblock), then the
    /// mount migrates; `fs migrate CONFIRM` asks for it at the next boot.
    DeferUnknown,
}

impl V6MigrationGate {
    pub const fn deferred(self) -> bool {
        !matches!(self, V6MigrationGate::Allow)
    }

    /// Stable short reason for the boot line, `fs`, `svc status`, audit.
    pub const fn reason(self) -> &'static str {
        match self {
            V6MigrationGate::Allow => "confirmed",
            V6MigrationGate::DeferProbation => "probation",
            V6MigrationGate::DeferUnknown => "boot-state-unknown",
        }
    }

    const fn to_u8(self) -> u8 {
        match self {
            V6MigrationGate::Allow => 0,
            V6MigrationGate::DeferProbation => 1,
            V6MigrationGate::DeferUnknown => 2,
        }
    }

    const fn from_u8(v: u8) -> Self {
        match v {
            1 => V6MigrationGate::DeferProbation,
            2 => V6MigrationGate::DeferUnknown,
            _ => V6MigrationGate::Allow,
        }
    }
}

/// Default Allow: a kernel that never consults the BCB (tests, a build
/// without a boot medium) migrates at once, as before R1.
static V6_MIGRATION_GATE: AtomicU8 = AtomicU8::new(0);
/// Set once the running slot was confirmed after a deferred mount (OTA
/// probation passed): the volume stays v5 for the rest of this boot and is
/// migrated by the next mount.
static V6_CONFIRMED_AFTER_DEFER: AtomicBool = AtomicBool::new(false);
/// Gate review M-3 (2026-11-27): this boot's trial tag
/// (`ota_boot_reconcile::fs_trial_tag`; 0 = none), set by main.rs with the
/// gate.
static V6_TRIAL_TAG: AtomicU8 = AtomicU8::new(0);
/// Gate review I-2/I-3 (2026-11-27): after the mount the kernel learnt that
/// an OTA trial is pending or running (`note_ota_trial_pending`).  Cleared
/// by every mount.
static V6_TRIAL_KNOWN: AtomicBool = AtomicBool::new(false);

fn v6_migration_gate() -> V6MigrationGate {
    V6MigrationGate::from_u8(V6_MIGRATION_GATE.load(Ordering::Acquire))
}

/// main.rs, before `select_storage_backend` (R1).
pub fn set_v6_migration_gate(gate: V6MigrationGate) {
    V6_MIGRATION_GATE.store(gate.to_u8(), Ordering::Release);
}

/// main.rs, with the gate: the trial tag the probation count is keyed to
/// (M-3, 2026-11-27).
pub fn set_v6_trial_tag(tag: u8) {
    V6_TRIAL_TAG.store(tag, Ordering::Release);
}

/// Gate review I-2/I-3 (2026-11-27): the kernel knows, AFTER the mount,
/// that an OTA trial is pending or may be running — its own
/// `/ota/state.bin` says `PendingBoot`, the reconcile verdict is
/// `Probation`/`PendingUnknownToKernel`
/// (`ota_boot_reconcile::trial_may_be_running`), or a candidate was armed
/// this boot (`ota_doorbell::deliver`).  Post-mount knowledge vetoes the
/// migration the unknown bound would trigger: this boot's count is taken
/// back out and the count is held below `DEFER_BOUND_BOOTS` (which also
/// cancels an earlier `fs migrate CONFIRM`), and the operator request is
/// refused for the rest of the boot.  `Ok(true)` when the count changed
/// (written back), `Ok(false)` when nothing was deferred or nothing
/// changed, `Err(())` when the superblock write did not land.
#[allow(clippy::result_unit_err)]
pub fn note_ota_trial_pending() -> Result<bool, ()> {
    V6_TRIAL_KNOWN.store(true, Ordering::Release);
    if !INITIALIZED.load(Ordering::Acquire) {
        return Ok(false);
    }
    FS.with_mut(|fs| {
        if fs.degraded.is_some()
            || !fs.is_device_backend()
            || fs.migration_deferred.is_none()
            || fs.disk_version != FS_STATE_VERSION_V5
        {
            return Ok(false);
        }
        let before = fs.defer_counts.0;
        let mut n = before;
        if fs.unknown_counted {
            n = n.saturating_sub(1);
            fs.unknown_counted = false;
        }
        n = n.min(DEFER_BOUND_BOOTS - 1);
        if n == before {
            return Ok(false);
        }
        fs.defer_counts.0 = n;
        fs.write_superblock().map(|()| true).map_err(|_| ())
    })
}

/// M-4 (2026-11-27): this boot's deferred-boot count write did not land
/// (main.rs: one line and one Failure row).
pub fn migration_count_write_failed() -> bool {
    INITIALIZED.load(Ordering::Acquire) && FS.with_ref(|fs| fs.count_write_failed)
}

/// `Some((gate, deferred boots))` when this boot mounted a v5 volume and
/// left it v5 (R1): main.rs prints one line and writes one audit row;
/// `fs`/`svc status`.  The count is this gate's deferred-boot count,
/// including this boot.
pub fn migration_deferral() -> Option<(V6MigrationGate, u8)> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return None;
    }
    FS.with_ref(|fs| {
        if fs.degraded.is_some() || !fs.is_device_backend() {
            return None;
        }
        fs.migration_deferred.map(|g| {
            let n = match g {
                V6MigrationGate::DeferUnknown => fs.defer_counts.0,
                _ => fs.defer_counts.1,
            };
            (g, n)
        })
    })
}

/// True when this boot's migration ran because an UNKNOWN boot state had
/// reached `DEFER_BOUND_BOOTS` (main.rs: one line, the migration row).
pub fn migration_after_unknown_bound() -> bool {
    INITIALIZED.load(Ordering::Acquire) && FS.with_ref(|fs| fs.unknown_bound_reached)
}

/// Why `request_migration_at_next_boot` refused.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MigrationRequestRefusal {
    /// The volume is not a deferred v5 volume (already v6, degraded, RAM).
    NothingDeferred,
    /// A trial boot is in progress (positive evidence): confirm the slot.
    TrialInProgress,
    /// The superblock write failed.
    WriteFailed,
}

/// The operator's `fs migrate CONFIRM` (local console only, audited by the
/// caller; R1 bound, 2026-11-26): the next mount migrates even if the boot
/// state is still UNKNOWN.  Refused while a trial boot is in progress — the
/// slot must be confirmed first (`ota confirm`) — whether the gate saw it
/// (`DeferProbation`) or the kernel learnt it after the mount
/// (`note_ota_trial_pending`, 2026-11-27).  Not run online (the
/// migration is tested only as the mount step).
pub fn request_migration_at_next_boot() -> Result<(), MigrationRequestRefusal> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return Err(MigrationRequestRefusal::NothingDeferred);
    }
    FS.with_mut(|fs| {
        if fs.degraded.is_some() || !fs.is_device_backend() {
            return Err(MigrationRequestRefusal::NothingDeferred);
        }
        let Some(gate) = fs.migration_deferred else {
            return Err(MigrationRequestRefusal::NothingDeferred);
        };
        if gate == V6MigrationGate::DeferProbation
            && !V6_CONFIRMED_AFTER_DEFER.load(Ordering::Acquire)
        {
            return Err(MigrationRequestRefusal::TrialInProgress);
        }
        // Gate review I-3 (2026-11-27): also refused when the kernel knows
        // after the mount that a trial is pending or running, although the
        // gate (BCB + handoff only) could not say so.
        if V6_TRIAL_KNOWN.load(Ordering::Acquire) {
            return Err(MigrationRequestRefusal::TrialInProgress);
        }
        fs.defer_counts.0 = DEFER_BOUND_BOOTS;
        fs.write_superblock()
            .map_err(|_| MigrationRequestRefusal::WriteFailed)
    })
}

/// `ota_probation::on_confirmed` (R1): the slot this boot runs was just
/// confirmed.  Returns true when a deferred v5 volume is mounted — the
/// caller audits "migrates at the next boot".  The migration itself is NOT
/// run online: the next mount takes the tested `try_mount` path, before any
/// writer is up (2026-11-26).
pub fn note_running_image_confirmed() -> bool {
    set_v6_migration_gate(V6MigrationGate::Allow);
    let deferred = migration_deferral().is_some();
    if deferred {
        V6_CONFIRMED_AFTER_DEFER.store(true, Ordering::Release);
    }
    deferred
}

/// One status line for the `fs` verb and `svc status` (R1): the mounted
/// device volume's on-disk format and, while it is v5, why and for how many
/// boots (`n/N`: deferred boots of `DEFER_BOUND_BOOTS`; an unknown state
/// migrates after N, a probation turns loud after N).  `None` when no device
/// volume is mounted (RAM store, degraded).
pub fn on_disk_format_status() -> Option<alloc::string::String> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return None;
    }
    let deferral = migration_deferral();
    let requested = FS.with_ref(|fs| {
        fs.degraded.is_none()
            && fs.is_device_backend()
            && fs.migration_deferred.is_some()
            && fs.defer_counts.0 >= DEFER_BOUND_BOOTS
    });
    FS.with_ref(|fs| {
        if fs.degraded.is_some() || !fs.is_device_backend() {
            return None;
        }
        Some(match deferral {
            None => alloc::string::String::from("format v6"),
            Some(_) if V6_CONFIRMED_AFTER_DEFER.load(Ordering::Acquire) => {
                alloc::string::String::from(
                    "format v5 (slot confirmed: migrates to v6 at the next boot)",
                )
            }
            Some((V6MigrationGate::DeferUnknown, _)) if requested => {
                alloc::string::String::from("format v5 (migrates to v6 at the next boot)")
            }
            Some((g @ V6MigrationGate::DeferUnknown, n))
                if V6_TRIAL_KNOWN.load(Ordering::Acquire) =>
            {
                alloc::format!(
                    "format v5 (migration deferred: {}, OTA trial pending, {}/{})",
                    g.reason(),
                    n,
                    DEFER_BOUND_BOOTS
                )
            }
            Some((g, n)) => alloc::format!(
                "format v5 (migration deferred: {}, {}/{})",
                g.reason(),
                n,
                DEFER_BOUND_BOOTS
            ),
        })
    })
}

/// Test-only: reset the R1 gate state between host tests.
/// Test-only: re-encode a raw v5 superblock (as read from an image) with the
/// production v5 encoder from its own decrypted fields.
#[cfg(test)]
pub(crate) fn test_reencode_sb5(raw: &[u8; SUPERBLOCK_BYTES]) -> [u8; SUPERBLOCK_BYTES] {
    FS.with_mut(|fs| {
        let mut plain = *raw;
        v5_crypt(0, &mut plain);
        let saved = fs.defer_counts;
        fs.defer_counts = (plain[SB_DEFER_UNKNOWN], plain[SB_DEFER_PROBATION]);
        let saved_tag = fs.defer_trial_tag;
        fs.defer_trial_tag = plain[SB_DEFER_TRIAL_TAG];
        let out = fs.encode_sb5(
            get_u32(&plain, SB_GENERATION),
            plain[SB_FLAGS],
            get_u32(&plain, SB_CHECKPOINT_RECORDS),
        );
        fs.defer_counts = saved;
        fs.defer_trial_tag = saved_tag;
        out
    })
}

#[cfg(test)]
pub(crate) fn test_reset_migration_gate() {
    set_v6_migration_gate(V6MigrationGate::Allow);
    V6_CONFIRMED_AFTER_DEFER.store(false, Ordering::Release);
    V6_TRIAL_TAG.store(0, Ordering::Release);
    V6_TRIAL_KNOWN.store(false, Ordering::Release);
}

/// `Some(why)` while persistence is OFF: an existing volume (or an
/// unreadable device) did not mount and was left untouched, and the boot
/// runs on the in-RAM store (owner decision 2, 2026-11-26).  The `fs` verb,
/// `svc status`, the console prompt reminder and the OTA doorbell read it.
pub fn persistence_degraded() -> Option<MountFailure> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return None;
    }
    FS.with_ref(|fs| fs.degraded.map(|t| t.failure))
        .or_else(|| {
            MEDIUM_FAILED
                .load(Ordering::Acquire)
                .then_some(MountFailure::at(
                    MountStage::MediumUnavailable,
                    FsError::UnsupportedBackend,
                ))
        })
}

/// The persistence state the GUI indicator, the operation gates and the
/// fail-closed posture read (`persistence_policy`, 2026-11-27).
pub fn persist_state() -> crate::kernel::persistence_policy::PersistState {
    use crate::kernel::persistence_policy::PersistState;
    if persistence_degraded().is_some() {
        return PersistState::Degraded;
    }
    match mount_outcome() {
        MountOutcome::FormattedByOperator => PersistState::RebootRequired,
        MountOutcome::Volatile | MountOutcome::NotAttempted => PersistState::Volatile,
        _ => PersistState::Persistent,
    }
}

/// What the degraded boot knew about the volume it left untouched, for the
/// operator-format audit rows (degraded-review I-1): `(failure, report
/// bits)`.  Ids and counts only.
pub fn degraded_report() -> Option<(MountFailure, u8)> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return None;
    }
    FS.with_ref(|fs| fs.degraded.map(|t| (t.failure, t.report_bits)))
}

/// `fs salvage` (2026-11-27): the separate read-only salvage view is
/// mounted (`SALVAGE_VIEW`).  The normal API keeps serving the RAM store.
pub fn salvage_mounted() -> bool {
    SALVAGE_MOUNTED.load(Ordering::Acquire)
}

/// The degraded boot's target (on the RAM store, which `FS` always is).
fn salvage_target() -> Result<DegradedTarget, SalvageRefusal> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return Err(SalvageRefusal::NotInitialized);
    }
    match FS.with_ref(|fs| fs.degraded) {
        Some(t) => Ok(t),
        None if MEDIUM_FAILED.load(Ordering::Acquire) => Err(SalvageRefusal::Stage(
            match salvage_rules::eligibility(salvage_rules::StageClass::NoMedium) {
                salvage_rules::Eligibility::Refused(why) => why,
                salvage_rules::Eligibility::Allowed => "the boot medium is unavailable",
            },
        )),
        None => Err(SalvageRefusal::NotDegraded),
    }
}

/// `fs salvage status`: the read-only scan.  Allowed with or without a
/// salvage view mounted (it builds its own instance and drops it).
pub fn salvage_status() -> Result<SalvageReport, SalvageRefusal> {
    let t = salvage_target()?;
    FileSystem::salvage_open(t).map(|(_, r)| r)
}

/// `fs salvage mount CONFIRM`: open the committed prefix read-only into
/// `SALVAGE_VIEW`.  `FS` (the RAM store) is not touched.
pub fn salvage_mount() -> Result<SalvageReport, SalvageRefusal> {
    salvage_rules::transition(salvage_mounted(), salvage_rules::Verb::Mount)
        .map_err(SalvageRefusal::State)?;
    let t = salvage_target()?;
    let (view, report) = FileSystem::salvage_open(t)?;
    SALVAGE_VIEW.with_mut(|v| *v = view);
    SALVAGE_MOUNTED.store(true, Ordering::Release);
    Ok(report)
}

/// `fs salvage off`: drop the salvage view.
pub fn salvage_off() -> Result<(), SalvageRefusal> {
    salvage_rules::transition(salvage_mounted(), salvage_rules::Verb::Off)
        .map_err(SalvageRefusal::State)?;
    salvage_drop();
    Ok(())
}

fn salvage_drop() {
    SALVAGE_MOUNTED.store(false, Ordering::Release);
    SALVAGE_VIEW.with_mut(|v| *v = FileSystem::new());
}

/// Run `f` on the mounted salvage view with `path` resolved there.
fn with_salvage_path<R>(
    path: &str,
    f: impl FnOnce(&FileSystem, u16) -> Result<R, FsError>,
) -> Result<R, FsError> {
    if !SALVAGE_MOUNTED.load(Ordering::Acquire) {
        return Err(FsError::NotInitialized);
    }
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;
    SALVAGE_VIEW.with_ref(|v| match v.resolve_path_internal(canonical)? {
        Some(id) => f(v, id),
        None => Err(FsError::NotFound),
    })
}

/// `fs salvage ls <path>` (LOCAL CONSOLE ONLY — the one caller): the
/// entries of a directory of the salvage view.  Names are operator-requested
/// output, like `ls`; they never go to an audit row or a status line.
/// Returns `(listed, total)`: `total` counts every live entry of the
/// directory, so the caller can say how many did not fit (fix round 1 m-1).
pub fn salvage_list_dir(path: &str, out: &mut [DirListEntry]) -> Result<(usize, usize), FsError> {
    with_salvage_path(path, |v, id| {
        let n = v.list_dir(id, out)?;
        let total = v
            .dirents
            .iter()
            .filter(|d| d.used && d.parent_inode == id)
            .count();
        Ok((n, total.max(n)))
    })
}

/// `(type, size)` of a salvage-view path (local console only).
pub fn salvage_stat(path: &str) -> Result<(NodeType, u64), FsError> {
    with_salvage_path(path, |v, id| {
        let i = v.inode_ref(id)?;
        Ok((i.node_type, i.size))
    })
}

/// `fs salvage cat|copy` (local console only): bytes of a salvage-view
/// file.  Extent-backed files return `Corrupted` (`read_data_at`).
pub fn salvage_read_chunk(path: &str, offset: usize, out: &mut [u8]) -> Result<usize, FsError> {
    with_salvage_path(path, |v, id| v.op_read_file_chunk(id, offset, out))
}

/// Test-only: run as an `ephemeral-random` (per-boot key) build, or back to
/// the shim's provisioned mode.
#[cfg(test)]
pub(crate) fn test_set_ephemeral_key_mode(ephemeral: bool) {
    FS_KEY_PERSISTENCE_MODE.store(
        if ephemeral {
            FsKeyPersistenceMode::EphemeralRandom as u8
        } else {
            FsKeyPersistenceMode::ProvisionedHmac as u8
        },
        Ordering::Release,
    );
}

/// What the last `select_storage_backend` did to the volume (N-2,
/// 2026-11-26): mounted, formatted a blank device, or FORMATTED an existing
/// volume that failed to mount (stage + error).  Read by main.rs for the
/// unconditional boot line + audit row, and by the bare `fs` verb.
pub fn mount_outcome() -> MountOutcome {
    if !INITIALIZED.load(Ordering::Acquire) {
        return MountOutcome::NotAttempted;
    }
    FS.with_ref(|fs| fs.mount_outcome)
}

/// Detached directories the mount re-attached under `/lost+found`
/// (efs2-followup-review F-1/F-4, 2026-11-26): `(re-attached, still
/// detached, first inode ids, entries a checkpoint left out this boot)`.
/// Inode ids only — directory names can be PHI and every place this is
/// reported (boot line tee'd to console.log, audit row) is persisted; the
/// names are visible to an operator who opens `/lost+found` (`fs acl set ro
/// /lost+found/`) and lists it.
pub struct DetachedReport {
    pub reattached: u32,
    pub still_detached: u32,
    pub ids: Vec<u16>,
    pub checkpoint_dropped: u32,
}

pub fn detached_report() -> DetachedReport {
    if !INITIALIZED.load(Ordering::Acquire) {
        return DetachedReport {
            reattached: 0,
            still_detached: 0,
            ids: Vec::new(),
            checkpoint_dropped: 0,
        };
    }
    FS.with_ref(|fs| DetachedReport {
        reattached: fs.reattached,
        still_detached: fs.still_detached,
        ids: fs.reattached_ids.clone(),
        checkpoint_dropped: fs.checkpoint_dropped,
    })
}

/// efs2-review M-3 (2026-11-26): clear the "checkpoint open" superblock
/// flag a mount reported, once main.rs has written (and flushed) the audit
/// row about it.  No-op when nothing is pending.
pub fn acknowledge_mount_report() {
    if INITIALIZED.load(Ordering::Acquire) {
        FS.with_mut(FileSystem::acknowledge_mount_report);
    }
}

pub fn storage_backend() -> Result<StorageBackendKind, FsError> {
    ensure_init()?;
    Ok(FS.with_ref(|fs| fs.backend_kind))
}

/// `(region_base, region_sectors)` of the mounted volume when it lives on
/// the virtio-blk device the OTA doorbell also writes (gap review
/// 2026-10-10 N1).  `None` for RAM/stub/SD backends, where the doorbell's
/// window cannot collide with the FS.
pub fn virtio_region() -> Option<(u64, u64)> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return None;
    }
    FS.with_ref(|fs| match fs.backend_kind {
        StorageBackendKind::VirtioBlk => Some((fs.region_base, fs.region_sectors)),
        _ => None,
    })
}

fn recover_initialization_flag() -> bool {
    let can_recover = FS.with_ref(|fs| {
        fs.inodes
            .get(ROOT_INODE as usize)
            .is_some_and(|root| root.used && root.node_type == NodeType::Directory)
    });

    if can_recover {
        INITIALIZED.store(true, Ordering::Release);
        true
    } else {
        false
    }
}

fn ensure_init() -> Result<(), FsError> {
    if INITIALIZED.load(Ordering::Acquire) || recover_initialization_flag() {
        Ok(())
    } else {
        Err(FsError::NotInitialized)
    }
}

fn with_mut_commit<R>(f: impl FnOnce(&mut FileSystem) -> Result<R, FsError>) -> Result<R, FsError> {
    ensure_init()?;
    FS.with_mut(f)
}

pub fn create_dir(parent_inode: u16, name: &str) -> Result<u16, FsError> {
    with_mut_commit(|fs| fs.op_create_node(parent_inode, name, NodeType::Directory, None))
}

pub fn create_file(parent_inode: u16, name: &str, data: &[u8]) -> Result<u16, FsError> {
    with_mut_commit(|fs| fs.op_create_node(parent_inode, name, NodeType::File, Some(data)))
}

pub fn append_file(inode_id: u16, data: &[u8]) -> Result<(), FsError> {
    with_mut_commit(|fs| fs.op_append_file(inode_id, data))
}

pub fn read_file(inode_id: u16, out: &mut [u8]) -> Result<usize, FsError> {
    ensure_init()?;
    FS.with_ref(|fs| fs.op_read_file(inode_id, out))
}

pub fn read_file_chunk(inode_id: u16, offset: usize, out: &mut [u8]) -> Result<usize, FsError> {
    ensure_init()?;
    FS.with_ref(|fs| fs.op_read_file_chunk(inode_id, offset, out))
}

pub fn lookup(parent_inode: u16, name: &str) -> Result<Option<u16>, FsError> {
    ensure_init()?;
    Ok(FS.with_ref(|fs| fs.lookup(parent_inode, name)))
}

pub fn list_dir(parent_inode: u16, out: &mut [DirListEntry]) -> Result<usize, FsError> {
    ensure_init()?;
    FS.with_ref(|fs| fs.list_dir(parent_inode, out))
}

/// (files used, file cap, bytes used, bytes total) of the data area.
pub fn capacity_summary() -> (usize, usize, usize, usize) {
    FS.with_ref(|fs| {
        let files_used = fs.inodes.iter().filter(|inode| inode.used).count();
        let total_bytes = fs.data_sectors * SECTOR as u64;
        let free_bytes: u64 = fs
            .free
            .iter()
            .map(|e| u64::from(e.len) * SECTOR as u64)
            .sum();
        let used_bytes = total_bytes.saturating_sub(free_bytes);
        (
            files_used,
            MAX_FILES,
            usize::try_from(used_bytes).unwrap_or(usize::MAX),
            usize::try_from(total_bytes).unwrap_or(usize::MAX),
        )
    })
}

/// Returns true if inode or data-area usage exceeds 80% of capacity.
pub fn capacity_warning() -> bool {
    let (inode_used, inode_cap, block_used, block_cap) = capacity_summary();
    (inode_used * 100 / inode_cap.max(1)) > 80 || (block_used * 100 / block_cap.max(1)) > 80
}

pub fn normalize_path(path: &str, out: &mut [u8; MAX_PATH_LEN]) -> Result<usize, FsError> {
    ensure_init()?;
    normalize_path_internal(path, out)
}

pub fn resolve_path(path: &str) -> Result<Option<u16>, FsError> {
    ensure_init()?;
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;
    FS.with_ref(|fs| fs.resolve_path_internal(canonical))
}

pub fn stat_path(path: &str) -> Result<(NodeType, u64), FsError> {
    ensure_init()?;
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;

    FS.with_ref(|fs| match fs.resolve_path_internal(canonical)? {
        Some(inode_id) => {
            let inode = fs.inode_ref(inode_id)?;
            Ok((inode.node_type, inode.size))
        }
        None => Err(FsError::NotFound),
    })
}

pub fn stat_inode(inode_id: u16) -> Result<(NodeType, u64), FsError> {
    ensure_init()?;
    FS.with_ref(|fs| {
        let inode = fs.inode_ref(inode_id)?;
        Ok((inode.node_type, inode.size))
    })
}

/// Extended stat: returns `(node_type, size_bytes, mode)`.
pub fn stat_path_full(path: &str) -> Result<(NodeType, u64, u16), FsError> {
    ensure_init()?;
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;
    FS.with_ref(|fs| match fs.resolve_path_internal(canonical)? {
        Some(inode_id) => {
            let inode = fs.inode_ref(inode_id)?;
            Ok((inode.node_type, inode.size, inode.mode))
        }
        None => Err(FsError::NotFound),
    })
}

/// Change the permission bits of a file or directory.
pub fn chmod_path(path: &str, mode: u16) -> Result<(), FsError> {
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;
    with_mut_commit(|fs| match fs.resolve_path_internal(canonical)? {
        Some(inode_id) => fs.op_chmod(inode_id, mode),
        None => Err(FsError::NotFound),
    })
}

/// Ownership is not tracked yet; this validates that the path exists so the
/// CLI can expose a POSIX-like `chown` surface without mutating metadata.
pub fn chown_path(path: &str, _owner: &str) -> Result<(), FsError> {
    ensure_init()?;
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;
    FS.with_ref(|fs| match fs.resolve_path_internal(canonical)? {
        Some(_) => Ok(()),
        None => Err(FsError::NotFound),
    })
}

/// Create a hard link: `link` becomes a new directory entry pointing to the same inode as `target`.
pub fn link_path(target: &str, link: &str) -> Result<(), FsError> {
    let mut t_norm = [0u8; MAX_PATH_LEN];
    let t_len = normalize_path_internal(target, &mut t_norm)?;
    let t_str = core::str::from_utf8(&t_norm[..t_len]).map_err(|_| FsError::InvalidPath)?;
    let mut l_norm = [0u8; MAX_PATH_LEN];
    let l_len = normalize_path_internal(link, &mut l_norm)?;
    let l_str = core::str::from_utf8(&l_norm[..l_len]).map_err(|_| FsError::InvalidPath)?;
    with_mut_commit(|fs| {
        let Some(target_inode) = fs.resolve_path_internal(t_str)? else {
            return Err(FsError::NotFound);
        };
        let (parent_path, link_name) = split_parent_name(l_str)?;
        let Some(parent_inode) = fs.resolve_path_internal(parent_path)? else {
            return Err(FsError::NotFound);
        };
        fs.op_link(target_inode, parent_inode, link_name)
    })
}

pub fn create_dir_path(path: &str) -> Result<u16, FsError> {
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;
    with_mut_commit(|fs| fs.op_create_dir_path(canonical))
}

pub fn create_file_path(path: &str, data: &[u8]) -> Result<u16, FsError> {
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;
    with_mut_commit(|fs| {
        let (parent_path, name) = split_parent_name(canonical)?;
        let Some(parent_inode) = fs.resolve_path_internal(parent_path)? else {
            return Err(FsError::NotFound);
        };
        fs.op_create_node(parent_inode, name, NodeType::File, Some(data))
    })
}

pub fn upsert_file_path(path: &str, data: &[u8]) -> Result<u16, FsError> {
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;
    with_mut_commit(|fs| {
        let (parent_path, name) = split_parent_name(canonical)?;
        let Some(parent_inode) = fs.resolve_path_internal(parent_path)? else {
            return Err(FsError::NotFound);
        };

        if let Some(existing_inode) = fs.lookup(parent_inode, name) {
            fs.op_write_file_fresh(existing_inode, data)?;
            return Ok(existing_inode);
        }

        fs.op_create_node(parent_inode, name, NodeType::File, Some(data))
    })
}

pub fn create_ai_blob_path(path: &str, expected_size: usize) -> Result<u16, FsError> {
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;

    let inode_id = with_mut_commit(|fs| {
        let (parent_path, name) = split_parent_name(canonical)?;
        let Some(parent_inode) = fs.resolve_path_internal(parent_path)? else {
            return Err(FsError::NotFound);
        };

        if let Some(existing_inode) = fs.lookup(parent_inode, name) {
            Ok(existing_inode)
        } else {
            fs.op_create_node(parent_inode, name, NodeType::File, None)
        }
    })?;

    with_mut_commit(|fs| fs.op_preallocate_file(inode_id, expected_size))?;
    Ok(inode_id)
}

pub fn preallocate_file_path(path: &str, size_bytes: usize) -> Result<(), FsError> {
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;
    with_mut_commit(|fs| {
        let Some(inode_id) = fs.resolve_path_internal(canonical)? else {
            return Err(FsError::NotFound);
        };
        fs.op_preallocate_file(inode_id, size_bytes)
    })
}

pub fn write_file_chunk_path(path: &str, offset: usize, data: &[u8]) -> Result<usize, FsError> {
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;
    with_mut_commit(|fs| {
        let Some(inode_id) = fs.resolve_path_internal(canonical)? else {
            return Err(FsError::NotFound);
        };
        fs.op_write_file_chunk(inode_id, offset, data)
    })
}

pub fn write_file_chunks_path(path: &str, chunks: &[AiChunkWrite<'_>]) -> Result<usize, FsError> {
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;

    with_mut_commit(|fs| {
        let Some(inode_id) = fs.resolve_path_internal(canonical)? else {
            return Err(FsError::NotFound);
        };

        let mut total_written = 0usize;
        for chunk in chunks {
            total_written = total_written
                .checked_add(fs.op_write_file_chunk(inode_id, chunk.offset, chunk.data)?)
                .ok_or(FsError::OutOfRange)?;
        }
        Ok(total_written)
    })
}

pub fn read_file_chunk_path(path: &str, offset: usize, out: &mut [u8]) -> Result<usize, FsError> {
    ensure_init()?;
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;
    FS.with_ref(|fs| {
        let Some(inode_id) = fs.resolve_path_internal(canonical)? else {
            return Err(FsError::NotFound);
        };
        fs.op_read_file_chunk(inode_id, offset, out)
    })
}

pub fn append_file_path(path: &str, data: &[u8]) -> Result<(), FsError> {
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;
    with_mut_commit(|fs| {
        let Some(inode_id) = fs.resolve_path_internal(canonical)? else {
            return Err(FsError::NotFound);
        };
        fs.op_append_file(inode_id, data)
    })
}

pub fn read_file_path(path: &str, out: &mut [u8]) -> Result<usize, FsError> {
    ensure_init()?;
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;
    FS.with_ref(|fs| {
        let Some(inode_id) = fs.resolve_path_internal(canonical)? else {
            return Err(FsError::NotFound);
        };
        fs.op_read_file(inode_id, out)
    })
}

pub fn rename(parent_inode: u16, old_name: &str, new_name: &str) -> Result<(), FsError> {
    with_mut_commit(|fs| fs.op_rename_node(parent_inode, old_name, new_name))
}

pub fn rename_path(old_path: &str, new_path: &str) -> Result<(), FsError> {
    let mut normalized_old = [0u8; MAX_PATH_LEN];
    let old_len = normalize_path_internal(old_path, &mut normalized_old)?;
    let old_canonical =
        core::str::from_utf8(&normalized_old[..old_len]).map_err(|_| FsError::InvalidPath)?;
    let mut normalized_new = [0u8; MAX_PATH_LEN];
    let new_len = normalize_path_internal(new_path, &mut normalized_new)?;
    let new_canonical =
        core::str::from_utf8(&normalized_new[..new_len]).map_err(|_| FsError::InvalidPath)?;
    with_mut_commit(|fs| {
        let (src_parent_path, src_name) = split_parent_name(old_canonical)?;
        let (dst_parent_path, dst_name) = split_parent_name(new_canonical)?;
        let Some(src_parent_inode) = fs.resolve_path_internal(src_parent_path)? else {
            return Err(FsError::NotFound);
        };
        let Some(dst_parent_inode) = fs.resolve_path_internal(dst_parent_path)? else {
            return Err(FsError::NotFound);
        };

        if src_parent_inode == dst_parent_inode {
            fs.op_rename_node(src_parent_inode, src_name, dst_name)
        } else {
            fs.op_move_rename_node(src_parent_inode, src_name, dst_parent_inode, dst_name)
        }
    })
}

pub fn delete(parent_inode: u16, name: &str) -> Result<(), FsError> {
    with_mut_commit(|fs| fs.op_delete_node(parent_inode, name))
}

pub fn delete_path(path: &str) -> Result<(), FsError> {
    let mut normalized = [0u8; MAX_PATH_LEN];
    let len = normalize_path_internal(path, &mut normalized)?;
    let canonical = core::str::from_utf8(&normalized[..len]).map_err(|_| FsError::InvalidPath)?;
    with_mut_commit(|fs| {
        let (parent_path, name) = split_parent_name(canonical)?;
        let Some(parent_inode) = fs.resolve_path_internal(parent_path)? else {
            return Err(FsError::NotFound);
        };
        fs.op_delete_node(parent_inode, name)
    })
}
