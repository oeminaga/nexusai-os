//! Per-device root seed kept on the boot medium (pure leaf, 2026-12-21).
//!
//! Why: the first published images (v0.1.0-preview) baked ONE file-system
//! key seed into every copy, so anyone holding the image could decrypt any
//! card written from it (automated security review, same day).  Under the
//! `device-seed` key strategy the image carries NO seed: the first boot
//! draws 32 bytes from the hardware-seeded CSPRNG and writes them to two raw
//! sectors of the boot medium, and every later boot reads them back.  Each
//! card then has its own root key (`key_hierarchy`), so the volume, the SSH
//! host key and every derived secret differ per device.
//!
//! The seed sits in clear on the card: someone holding the card can read it.
//! Physical access is out of scope in SECURITY.md; what this removes is the
//! key shared by every downloader.  A hardware-bound key (OTP / secure
//! element) is the follow-up.
//!
//! This file is only the record format and the decision; the I/O lives in
//! `key_hierarchy::load_device_seed`.  Host tests: `tests/kernel_unit_tests.rs`
//! (`device_seed_tests`).

/// Copy 0 and copy 1 of the record.  Below the OTA window (16382) and above
/// the first stage's BL31 (LBA 8192 + about 600 sectors on the 5B); the 5
/// Plus FIT card has nothing between LBA 64 and its FIT at 16384.  Never
/// inside an EFS2 region (SD base 4 GiB).  Keep in sync with
/// `block_dev::FencedDevice` (the write-fence exception) and
/// `tools/rk3588_make_sdimage.py` / `tools/boot/make_opi5plus_fit_image.sh`
/// (both leave these sectors zero).
pub const SEED_LBA: [u64; 2] = [16000, 16001];

pub const SECTOR: usize = 512;
const MAGIC: &[u8; 8] = b"NXDSEED1";
const SEED_LEN: usize = 32;
// Layout: magic[8] | seed[32] | sha256(magic|seed)[32] | zero padding.
const DIGEST_OFF: usize = 8 + SEED_LEN;
const RECORD_LEN: usize = DIGEST_OFF + 32;

/// What one sector holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Copy {
    /// All zero: never written (a freshly flashed card).
    Blank,
    /// A whole, self-consistent record.
    Valid([u8; SEED_LEN]),
    /// Anything else (torn write, foreign data, bit rot).
    Damaged,
}

/// What boot does with the two copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Use this seed (both copies agree, or one is valid and the other is
    /// blank / damaged - then `repair` says which copy to rewrite).
    Use {
        seed: [u8; SEED_LEN],
        repair: Option<usize>,
    },
    /// Both copies blank: first boot of this card, generate and write.
    Generate,
    /// Something is there but no usable seed (or two valid copies that
    /// differ).  NEVER generate here: a new seed would make the existing
    /// volume unreadable, and the mount-failure policy would then format it.
    Refuse,
}

/// `sha` = SHA-256 (the caller passes the kernel's, the host tests theirs).
pub fn parse(sector: &[u8], sha: impl Fn(&[u8]) -> [u8; 32]) -> Copy {
    if sector.len() < SECTOR {
        return Copy::Damaged;
    }
    if sector[..SECTOR].iter().all(|&b| b == 0) {
        return Copy::Blank;
    }
    if &sector[..8] != MAGIC || sector[RECORD_LEN..SECTOR].iter().any(|&b| b != 0) {
        return Copy::Damaged;
    }
    if sha(&sector[..DIGEST_OFF])[..] != sector[DIGEST_OFF..RECORD_LEN] {
        return Copy::Damaged;
    }
    let mut seed = [0u8; SEED_LEN];
    seed.copy_from_slice(&sector[8..DIGEST_OFF]);
    if seed.iter().all(|&b| b == 0) {
        return Copy::Damaged;
    }
    Copy::Valid(seed)
}

pub fn encode(seed: &[u8; SEED_LEN], sha: impl Fn(&[u8]) -> [u8; 32]) -> [u8; SECTOR] {
    let mut s = [0u8; SECTOR];
    s[..8].copy_from_slice(MAGIC);
    s[8..DIGEST_OFF].copy_from_slice(seed);
    let d = sha(&s[..DIGEST_OFF]);
    s[DIGEST_OFF..RECORD_LEN].copy_from_slice(&d);
    s
}

pub fn decide(c0: Copy, c1: Copy) -> Decision {
    match (c0, c1) {
        (Copy::Valid(a), Copy::Valid(b)) => {
            if a == b {
                Decision::Use {
                    seed: a,
                    repair: None,
                }
            } else {
                Decision::Refuse
            }
        }
        (Copy::Valid(a), _) => Decision::Use {
            seed: a,
            repair: Some(1),
        },
        (_, Copy::Valid(b)) => Decision::Use {
            seed: b,
            repair: Some(0),
        },
        (Copy::Blank, Copy::Blank) => Decision::Generate,
        _ => Decision::Refuse,
    }
}
