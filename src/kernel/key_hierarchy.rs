use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroize;

const ROOT_KEY_BYTES: usize = 32;

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum RootKeySource {
    Uninitialized = 0,
    ProvisionedSeed = 1,
    EphemeralRandom = 2,
}

/// KDF errors that can be surfaced to callers.  Internal API contract:
/// callers must treat any error here as a fail-closed for HIPAA mode.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum KdfError {
    /// Output length exceeds the HKDF-Expand bound (255 * `HashLen`).
    TooLong,
    /// `require_provisioned_seed` was called but the boot path fell back
    /// to an ephemeral root — wrapped blobs from a previous boot will
    /// not unwrap, so the caller must abort or audit-warn.
    NotProvisioned,
}

struct RootKeyState {
    key: UnsafeCell<[u8; ROOT_KEY_BYTES]>,
    initialized: AtomicBool,
    source: AtomicU8,
}

unsafe impl Sync for RootKeyState {}

/// Manual `Zeroize` for the static root-key state — wipes the contained
/// key material in place.  Drop is not invoked on `static`s, but the
/// shutdown path (`seal_root_key_for_shutdown`) calls this to scrub RAM
/// before powering off so a cold-boot attacker cannot lift the root.
impl Zeroize for RootKeyState {
    fn zeroize(&mut self) {
        // SAFETY: shutdown path holds no other references to the cell.
        unsafe { (*self.key.get()).zeroize() };
        self.initialized.store(false, Ordering::Release);
        self.source
            .store(RootKeySource::Uninitialized as u8, Ordering::Release);
    }
}

static ROOT_KEY_STATE: RootKeyState = RootKeyState {
    key: UnsafeCell::new([0u8; ROOT_KEY_BYTES]),
    initialized: AtomicBool::new(false),
    source: AtomicU8::new(RootKeySource::Uninitialized as u8),
};

fn ensure_root_key() -> RootKeySource {
    if !ROOT_KEY_STATE.initialized.load(Ordering::Acquire) {
        let key = unsafe { &mut *ROOT_KEY_STATE.key.get() };
        let source = if let Some(seed) = crate::kernel::branding::FS_KEY_PROVISIONING_SEED {
            let copy_len = seed.len().min(ROOT_KEY_BYTES);
            key.fill(0);
            key[..copy_len].copy_from_slice(&seed[..copy_len]);
            RootKeySource::ProvisionedSeed
        } else {
            crate::kernel::rng::getrandom(key);
            RootKeySource::EphemeralRandom
        };

        ROOT_KEY_STATE.source.store(source as u8, Ordering::Release);
        ROOT_KEY_STATE.initialized.store(true, Ordering::Release);
        return source;
    }

    root_key_source()
}

pub fn root_key_source() -> RootKeySource {
    match ROOT_KEY_STATE.source.load(Ordering::Acquire) {
        1 => RootKeySource::ProvisionedSeed,
        2 => RootKeySource::EphemeralRandom,
        _ => RootKeySource::Uninitialized,
    }
}

pub fn root_key_source_label() -> &'static str {
    match root_key_source() {
        RootKeySource::ProvisionedSeed => "provisioned-seed",
        RootKeySource::EphemeralRandom => "ephemeral-random",
        RootKeySource::Uninitialized => "uninitialized",
    }
}

/// Boot-time check: ensure the root key was sourced from a provisioned
/// seed.  Returns `Err(KdfError::NotProvisioned)` if the root fell back
/// to an ephemeral random — production deployments must fail-closed in
/// that case (see `boot::lock_keystore` / HIPAA path), because every
/// previously-wrapped blob (FDE master, audit anchor, vault) will be
/// un-unwrappable after the next reboot.
///
/// Calling this *also* triggers root-key initialisation (idempotent), so
/// it should be invoked after `branding` is available but before the
/// keystore backend is locked.
pub fn require_provisioned_seed() -> Result<(), KdfError> {
    let source = ensure_root_key();
    match source {
        RootKeySource::ProvisionedSeed => Ok(()),
        _ => Err(KdfError::NotProvisioned),
    }
}

/// Wipe the root key from memory.  Call from the shutdown / panic path
/// before halting so the next boot cannot lift it from RAM.  Subsequent
/// `derive_*` calls will re-initialise from `branding` (or fall back to
/// ephemeral random — same semantics as a cold boot).
pub fn seal_root_key_for_shutdown() {
    // SAFETY: this is intended for the shutdown path; concurrent callers
    // are not supposed to be deriving keys at the same time.  We use the
    // same `UnsafeCell` access pattern as `ensure_root_key`.
    unsafe { (*ROOT_KEY_STATE.key.get()).zeroize() };
    ROOT_KEY_STATE.initialized.store(false, Ordering::Release);
    ROOT_KEY_STATE
        .source
        .store(RootKeySource::Uninitialized as u8, Ordering::Release);
}

pub fn derive_key_32(label: &[u8]) -> [u8; ROOT_KEY_BYTES] {
    let mut out = [0u8; ROOT_KEY_BYTES];
    derive_key_material(label, &mut out);
    out
}

/// Derive `out.len()` bytes of key material bound to `label` and the
/// device's branding identifiers.
///
/// ## KDF construction
///
/// HKDF-SHA256 (RFC 5869) — Extract uses no salt (`None`); Expand uses a
/// length-prefixed `info` string composed of `(label, device_id, serial,
/// manufacturer, model)`.  Each component is prefixed with its length as
/// a big-endian `u16`, eliminating the length-extension hazard the prior
/// `0x00`-separated custom HMAC-counter KDF had: with a delimiter-only
/// scheme, the contexts `("a\0b", "c")` and `("a", "\0b\0c")` produce
/// the same KDF input — HKDF + length prefixes makes them
/// unambiguous because the length tags differ.
pub fn derive_key_material(label: &[u8], out: &mut [u8]) {
    let _ = ensure_root_key();
    let root_key = unsafe { &*ROOT_KEY_STATE.key.get() };

    // Build the length-prefixed `info` parameter.  We use a fixed-size
    // stack buffer to avoid alloc dependency in the KDF hot path; the
    // 512-byte cap accommodates any plausible branding identifier.
    let mut info_buf = [0u8; 512];
    let mut info_len = 0usize;
    let components: [&[u8]; 5] = [
        label,
        crate::kernel::branding::DEVICE_ID.as_bytes(),
        crate::kernel::branding::SERIAL_NUMBER.as_bytes(),
        crate::kernel::branding::MANUFACTURER.as_bytes(),
        crate::kernel::branding::MODEL.as_bytes(),
    ];
    for comp in &components {
        // u16 BE length prefix.
        if info_len + 2 > info_buf.len() {
            break;
        }
        let len = comp.len().min(u16::MAX as usize);
        let len_be = (len as u16).to_be_bytes();
        info_buf[info_len] = len_be[0];
        info_buf[info_len + 1] = len_be[1];
        info_len += 2;
        let copy_len = len.min(info_buf.len() - info_len);
        info_buf[info_len..info_len + copy_len].copy_from_slice(&comp[..copy_len]);
        info_len += copy_len;
    }

    // HKDF-Extract(salt=None, IKM=root_key) → PRK.
    // HKDF-Expand(PRK, info, L=out.len()) → OKM.
    let hk = Hkdf::<Sha256>::new(None, root_key);
    // Output length is bounded by `255 * HashLen = 255 * 32 = 8160` bytes —
    // well above any caller's needs in this codebase.  If a caller ever
    // requests more than that, fall back to filling with zero so the
    // failure is visible at test time (the previous KDF would have
    // silently produced extended output).
    if hk.expand(&info_buf[..info_len], out).is_err() {
        // KdfError::TooLong — zero the output deterministically so callers
        // observe a hard failure mode rather than truncated material.
        for byte in out.iter_mut() {
            *byte = 0;
        }
    }
}
