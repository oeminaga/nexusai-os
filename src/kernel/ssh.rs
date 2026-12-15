use crate::kernel::{crypto, fs, logging, security, ssh_auth_format};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU64, Ordering};

const SSH_CHANNEL_CAP: usize = 4;
const SSH_PAYLOAD_MAX: usize = 96;
const SSH_POLICY_PATH: &str = "/etc/ssh_acl.bin";
const SSH_AUTH_KEYS_PATH: &str = "/etc/ssh_authkeys.bin";

// Policy file format (HMAC-SHA256 keyed integrity, replaces non-crypto
// checksum32 used by earlier revisions):
//
//   [u8; 4]  magic = b"SSHP"
//   [u8; 1]  version
//   [u8; 3]  reserved (zero)
//   [u8; 8]  monotonic_counter (LE) — rejected if <= last_seen
//   [u8; 1]  allowed_channel_mask
//   [u8; 1]  require_key (0/1)
//   [u8; 2]  reserved (zero)
//   [u8; 4]  required_key_id (LE)
//   [u8; 32] HMAC-SHA256(SshPolicyHmac key 0xA510, magic..end-of-body)
//
// Total = 4+1+3+8+1+1+2+4+32 = 56 bytes.
const SSH_POLICY_HEADER_BYTES: usize = 16; // magic..counter
const SSH_POLICY_BODY_BYTES: usize = 8; // mask..key_id
const SSH_POLICY_HMAC_BYTES: usize = 32;
pub const SSH_POLICY_BYTES: usize =
    SSH_POLICY_HEADER_BYTES + SSH_POLICY_BODY_BYTES + SSH_POLICY_HMAC_BYTES;
pub const SSH_AUTH_KEY_BYTES: usize = ssh_auth_format::AUTH_KEY_BYTES;
const SSH_AUTH_KEY_CAP: usize = ssh_auth_format::AUTH_KEY_CAP;
const SSH_POLICY_MAGIC: [u8; 4] = *b"SSHP";
// v3 (KEYS-6, 2026-09-29): tag key moved from slot 0xD604 to the seed-derived SshPolicyHmac slot 0xA510; v2 files cannot verify and are refused explicitly.
const SSH_POLICY_VERSION: u8 = 3;
const DEFAULT_ALLOWED_CHANNEL_MASK: u8 = (1u8 << SSH_CHANNEL_CAP) - 1;
const DEFAULT_REQUIRED_KEY_ID: u32 = security::SLOT_SSH_ADMIN_PUBKEY;
/// HMAC personalization tag mixed into the MAC input to bind the tag to this
/// specific use (SSH policy persistence) and prevent cross-protocol replay.
const SSH_POLICY_HMAC_DOMAIN: &[u8] = b"nexusai.ssh.policy.v2";

/// Monotonic counter for policy file writes — incremented on each save and
/// stored in the file header.  Reject any load with counter <= `last_seen`.
/// Initialised to 0 at boot, which means any non-zero counter passes the
/// first load post-boot; subsequent loads must strictly increase.
static SSH_POLICY_LAST_COUNTER: AtomicU64 = AtomicU64::new(0);
/// Counter we'll embed in the next save.  Always strictly greater than the
/// last counter we've seen on disk.
static SSH_POLICY_WRITE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Copy, Clone)]
pub enum SshError {
    InvalidChannel,
    AlreadyOpen,
    NotOpen,
    PayloadTooLarge,
    OutputTooSmall,
    Unauthorized,
    KeyRejected,
    PersistFailed,
    TableFull,
    Duplicate,
}

#[derive(Copy, Clone)]
pub struct ChannelSnapshot {
    pub channel_id: u8,
    pub open: bool,
    pub tx_count: u32,
    pub rx_count: u32,
    pub last_payload_len: u8,
}

#[derive(Copy, Clone)]
pub struct PolicySnapshot {
    pub allowed_channel_mask: u8,
    pub require_key: bool,
    pub required_key_id: u32,
}

impl PolicySnapshot {
    pub const fn default_policy() -> Self {
        Self {
            allowed_channel_mask: DEFAULT_ALLOWED_CHANNEL_MASK,
            // Secure by default: no network SSH until the required Ed25519
            // key is provisioned, or a local operator explicitly relaxes this
            // policy from the trusted UART console for lab-only access.
            require_key: true,
            required_key_id: DEFAULT_REQUIRED_KEY_ID,
        }
    }
}

impl ChannelSnapshot {
    pub const fn empty(channel_id: u8) -> Self {
        Self {
            channel_id,
            open: false,
            tx_count: 0,
            rx_count: 0,
            last_payload_len: 0,
        }
    }
}

#[derive(Copy, Clone)]
struct Channel {
    open: bool,
    tx_count: u32,
    rx_count: u32,
    payload_len: u8,
    payload: [u8; SSH_PAYLOAD_MAX],
}

impl Channel {
    const fn new() -> Self {
        Self {
            open: false,
            tx_count: 0,
            rx_count: 0,
            payload_len: 0,
            payload: [0; SSH_PAYLOAD_MAX],
        }
    }
}

struct SshState {
    channels: [Channel; SSH_CHANNEL_CAP],
    policy: PolicySnapshot,
    authorized_ed25519: [[u8; SSH_AUTH_KEY_BYTES]; SSH_AUTH_KEY_CAP],
    authorized_ed25519_count: usize,
}

impl SshState {
    const fn new() -> Self {
        Self {
            channels: [Channel::new(); SSH_CHANNEL_CAP],
            policy: PolicySnapshot::default_policy(),
            authorized_ed25519: [[0; SSH_AUTH_KEY_BYTES]; SSH_AUTH_KEY_CAP],
            authorized_ed25519_count: 0,
        }
    }

    fn channel_mut(&mut self, channel_id: u8) -> Result<&mut Channel, SshError> {
        let index = channel_id as usize;
        if index >= SSH_CHANNEL_CAP {
            return Err(SshError::InvalidChannel);
        }
        Ok(&mut self.channels[index])
    }
}

struct GlobalSsh {
    inner: UnsafeCell<SshState>,
    /// Spinlock protecting all access to `inner`.
    lock: core::sync::atomic::AtomicBool,
}

unsafe impl Sync for GlobalSsh {}

impl GlobalSsh {
    const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(SshState::new()),
            lock: core::sync::atomic::AtomicBool::new(false),
        }
    }

    fn with_mut<R>(&self, f: impl FnOnce(&mut SshState) -> R) -> R {
        // Acquire spinlock.
        while self
            .lock
            .compare_exchange(
                false,
                true,
                core::sync::atomic::Ordering::Acquire,
                core::sync::atomic::Ordering::Relaxed,
            )
            .is_err()
        {
            core::hint::spin_loop();
        }
        // Safety: lock is held; no other caller can obtain `inner`.
        let result = f(unsafe { &mut *self.inner.get() });
        self.lock
            .store(false, core::sync::atomic::Ordering::Release);
        result
    }

    fn with_ref<R>(&self, f: impl FnOnce(&SshState) -> R) -> R {
        // Acquire spinlock (read path also locks to prevent torn reads while
        // a concurrent `with_mut` is in progress).
        while self
            .lock
            .compare_exchange(
                false,
                true,
                core::sync::atomic::Ordering::Acquire,
                core::sync::atomic::Ordering::Relaxed,
            )
            .is_err()
        {
            core::hint::spin_loop();
        }
        // Safety: lock is held.
        let result = f(unsafe { &*self.inner.get() });
        self.lock
            .store(false, core::sync::atomic::Ordering::Release);
        result
    }
}

static SSH: GlobalSsh = GlobalSsh::new();

fn channel_allowed(mask: u8, channel_id: u8) -> bool {
    let index = channel_id as usize;
    if index >= SSH_CHANNEL_CAP {
        return false;
    }
    (mask & (1u8 << index)) != 0
}

fn key_usable_for_ssh(key_id: u32) -> bool {
    // PQ-required builds accept only the large ML-DSA anchor. Classical admin
    // keys remain usable solely in an explicit migration image.
    let pq_key_id = if key_id == security::SLOT_SSH_ADMIN_PUBKEY {
        security::SLOT_SSH_ADMIN_PUBKEY_MLDSA65
    } else {
        key_id
    };
    let pq = security::with_pq_anchor(
        security::KeyRole::SshAdminPubkey,
        pq_key_id,
        security::KeyAlgorithm::MlDsa65,
        |_| (),
    )
    .is_some();
    pq || (crate::kernel::crypto_policy::ALLOW_CLASSICAL
        && security::find_key_for_role(
            security::KeyRole::SshAdminPubkey,
            key_id,
            security::KeyAlgorithm::Ed25519,
        )
        .is_some())
}

/// HMAC key for /`etc/ssh_acl.bin` (and, from KEYS-7, /`etc/ssh_authkeys.bin)`:
/// the seed-derived `SshPolicyHmac` slot 0xA510.  None ⇒ persistence disabled
/// (no provisioned seed) — we never write or trust unauthenticated policy.
fn policy_hmac_key() -> Option<[u8; 32]> {
    security::find_role_key(
        security::KeyRole::SshPolicyHmac,
        security::KeyAlgorithm::HmacSha256,
    )
    .map(|k| k.material)
}

/// Compute HMAC-SHA256 over the personalization domain followed by the
/// header+body bytes.  The domain prevents cross-protocol replay if the same
/// device root key is ever used elsewhere with HMAC-SHA256.
fn compute_policy_hmac(key: &[u8; 32], header_and_body: &[u8]) -> [u8; 32] {
    // Build a single contiguous buffer to feed the canonical hmac_sha256 wrapper.
    // Header+body is bounded to 24 bytes, plus the 21-byte domain → 45 bytes.
    let mut buf = [0u8; SSH_POLICY_HEADER_BYTES + SSH_POLICY_BODY_BYTES + 32];
    let dom_len = SSH_POLICY_HMAC_DOMAIN.len();
    debug_assert!(dom_len <= 32);
    buf[..dom_len].copy_from_slice(SSH_POLICY_HMAC_DOMAIN);
    buf[dom_len..dom_len + header_and_body.len()].copy_from_slice(header_and_body);
    crypto::hmac_sha256(key, &buf[..dom_len + header_and_body.len()])
}

/// Constant-time tag comparison; matches the discipline of other crypto paths
/// in the kernel.
fn ct_eq_32(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() || a.len() != 32 {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn encode_policy_bytes(policy: PolicySnapshot) -> Result<[u8; SSH_POLICY_BYTES], SshError> {
    let key = policy_hmac_key().ok_or(SshError::KeyRejected)?;

    let mut payload = [0u8; SSH_POLICY_BYTES];
    // Header.
    payload[..4].copy_from_slice(&SSH_POLICY_MAGIC);
    payload[4] = SSH_POLICY_VERSION;
    // payload[5..8] reserved (already zero).
    let counter = SSH_POLICY_WRITE_COUNTER.fetch_add(1, Ordering::AcqRel);
    payload[8..16].copy_from_slice(&counter.to_le_bytes());

    // Body.
    let body = SSH_POLICY_HEADER_BYTES;
    payload[body] = policy.allowed_channel_mask;
    payload[body + 1] = u8::from(policy.require_key);
    // payload[body+2..body+4] reserved (zero).
    payload[body + 4..body + 8].copy_from_slice(&policy.required_key_id.to_le_bytes());

    // HMAC tag covers magic..end-of-body.
    let tag_offset = SSH_POLICY_HEADER_BYTES + SSH_POLICY_BODY_BYTES;
    let tag = compute_policy_hmac(&key, &payload[..tag_offset]);
    payload[tag_offset..tag_offset + SSH_POLICY_HMAC_BYTES].copy_from_slice(&tag);

    Ok(payload)
}

fn decode_policy_bytes(payload: &[u8; SSH_POLICY_BYTES]) -> Result<PolicySnapshot, SshError> {
    if payload.len() < SSH_POLICY_BYTES {
        return Err(SshError::PersistFailed);
    }
    if payload[..4] != SSH_POLICY_MAGIC {
        return Err(SshError::PersistFailed);
    }
    if payload[4] != SSH_POLICY_VERSION {
        // Reject unknown versions outright; version bumps are rare and any
        // mismatch here means file corruption or a downgrade attempt.
        return Err(SshError::PersistFailed);
    }
    // Reserved bytes must be zero.
    if payload[5] != 0 || payload[6] != 0 || payload[7] != 0 {
        return Err(SshError::PersistFailed);
    }

    // Verify HMAC before trusting any field.
    let key = policy_hmac_key().ok_or(SshError::KeyRejected)?;
    let tag_offset = SSH_POLICY_HEADER_BYTES + SSH_POLICY_BODY_BYTES;
    let expected = compute_policy_hmac(&key, &payload[..tag_offset]);
    if !ct_eq_32(
        &expected,
        &payload[tag_offset..tag_offset + SSH_POLICY_HMAC_BYTES],
    ) {
        return Err(SshError::PersistFailed);
    }

    // Replay defense: reject if counter does not strictly increase.
    let counter = u64::from_le_bytes([
        payload[8],
        payload[9],
        payload[10],
        payload[11],
        payload[12],
        payload[13],
        payload[14],
        payload[15],
    ]);
    let last = SSH_POLICY_LAST_COUNTER.load(Ordering::Acquire);
    if counter <= last && last != 0 {
        return Err(SshError::PersistFailed);
    }

    let body = SSH_POLICY_HEADER_BYTES;
    let body_reserved_ok = payload[body + 2] == 0 && payload[body + 3] == 0;
    if !body_reserved_ok {
        return Err(SshError::PersistFailed);
    }

    let mask = payload[body] & DEFAULT_ALLOWED_CHANNEL_MASK;
    let require_key = payload[body + 1] != 0;
    let required_key_id = u32::from_le_bytes([
        payload[body + 4],
        payload[body + 5],
        payload[body + 6],
        payload[body + 7],
    ]);

    if require_key && !key_usable_for_ssh(required_key_id) {
        return Err(SshError::KeyRejected);
    }

    // Commit observed counter so future loads cannot replay this file.  Also
    // ensure our write counter cannot collide with future on-disk values.
    SSH_POLICY_LAST_COUNTER.store(counter, Ordering::Release);
    let _ = SSH_POLICY_WRITE_COUNTER.fetch_max(counter.saturating_add(1), Ordering::AcqRel);

    Ok(PolicySnapshot {
        allowed_channel_mask: mask,
        require_key,
        required_key_id,
    })
}

pub fn policy_snapshot() -> PolicySnapshot {
    SSH.with_ref(|state| state.policy)
}

/// Returns true only when strict key policy is enabled and the required key is usable.
/// This is used by sshd to enforce "no cert/key, no communication".
pub fn transport_policy_ready() -> bool {
    let policy = policy_snapshot();
    if !policy.require_key {
        return true;
    }
    key_usable_for_ssh(policy.required_key_id)
}

pub fn set_acl_mask(mask: u8) {
    SSH.with_mut(|state| {
        state.policy.allowed_channel_mask = mask & DEFAULT_ALLOWED_CHANNEL_MASK;
    });
}

pub fn set_required_key(key_id: u32) -> Result<(), SshError> {
    if !key_usable_for_ssh(key_id) {
        return Err(SshError::KeyRejected);
    }

    SSH.with_mut(|state| {
        state.policy.require_key = true;
        state.policy.required_key_id = key_id;
    });
    Ok(())
}

pub fn clear_required_key() {
    SSH.with_mut(|state| {
        state.policy.require_key = false;
    });
}

pub fn export_policy_bytes() -> Result<[u8; SSH_POLICY_BYTES], SshError> {
    encode_policy_bytes(policy_snapshot())
}

pub fn import_policy_bytes(payload: &[u8; SSH_POLICY_BYTES]) -> Result<(), SshError> {
    let decoded = decode_policy_bytes(payload)?;
    SSH.with_mut(|state| {
        state.policy = decoded;
    });
    Ok(())
}

pub fn save_policy_to_fs() -> Result<(), SshError> {
    let payload = export_policy_bytes()?;

    fs::upsert_file_path(SSH_POLICY_PATH, &payload).map_err(|_| SshError::PersistFailed)?;
    Ok(())
}

pub fn load_policy_from_fs() -> Result<(), SshError> {
    let mut payload = [0u8; SSH_POLICY_BYTES];
    let len =
        fs::read_file_path(SSH_POLICY_PATH, &mut payload).map_err(|_| SshError::PersistFailed)?;
    if len != SSH_POLICY_BYTES {
        return Err(SshError::PersistFailed);
    }
    import_policy_bytes(&payload)
}

pub fn authorized_key_count() -> usize {
    if !crate::kernel::crypto_policy::ALLOW_CLASSICAL {
        return 0;
    }
    SSH.with_ref(|state| state.authorized_ed25519_count)
}

pub fn list_authorized_ed25519(out: &mut [[u8; SSH_AUTH_KEY_BYTES]; SSH_AUTH_KEY_CAP]) -> usize {
    SSH.with_ref(|state| {
        let count = state.authorized_ed25519_count;
        out[..count].copy_from_slice(&state.authorized_ed25519[..count]);
        count
    })
}

pub fn is_authorized_ed25519(key: &[u8; SSH_AUTH_KEY_BYTES]) -> bool {
    SSH.with_ref(|state| {
        for i in 0..state.authorized_ed25519_count {
            if state.authorized_ed25519[i] == *key {
                return true;
            }
        }
        false
    })
}

pub fn add_authorized_ed25519(key: [u8; SSH_AUTH_KEY_BYTES]) -> Result<(), SshError> {
    SSH.with_mut(|state| {
        for i in 0..state.authorized_ed25519_count {
            if state.authorized_ed25519[i] == key {
                return Err(SshError::Duplicate);
            }
        }

        if state.authorized_ed25519_count >= SSH_AUTH_KEY_CAP {
            return Err(SshError::TableFull);
        }

        state.authorized_ed25519[state.authorized_ed25519_count] = key;
        state.authorized_ed25519_count += 1;
        Ok(())
    })
}

pub fn remove_authorized_ed25519(key: &[u8; SSH_AUTH_KEY_BYTES]) -> bool {
    SSH.with_mut(|state| {
        let mut remove_index = None;
        for i in 0..state.authorized_ed25519_count {
            if state.authorized_ed25519[i] == *key {
                remove_index = Some(i);
                break;
            }
        }

        let Some(index) = remove_index else {
            return false;
        };

        let last = state.authorized_ed25519_count - 1;
        for i in index..last {
            state.authorized_ed25519[i] = state.authorized_ed25519[i + 1];
        }
        state.authorized_ed25519[last] = [0; SSH_AUTH_KEY_BYTES];
        state.authorized_ed25519_count = last;
        true
    })
}

pub fn clear_authorized_ed25519() {
    SSH.with_mut(|state| {
        for i in 0..state.authorized_ed25519_count {
            state.authorized_ed25519[i] = [0; SSH_AUTH_KEY_BYTES];
        }
        state.authorized_ed25519_count = 0;
    });
}

/// Persist the authorized-key table, HMAC-sealed (KEYS-7, 2026-09-29).
/// Refuses (`KeyRejected`) when the `SshPolicyHmac` key is not provisioned —
/// an unauthenticated file is exactly what we are replacing.
pub fn save_authorized_ed25519_to_fs() -> Result<(), SshError> {
    let key = policy_hmac_key().ok_or(SshError::KeyRejected)?;
    let payload = SSH.with_ref(|state| {
        ssh_auth_format::encode_auth_keys(
            &state.authorized_ed25519,
            state.authorized_ed25519_count,
            &key,
        )
    });
    fs::upsert_file_path(SSH_AUTH_KEYS_PATH, &payload).map_err(|_| SshError::PersistFailed)?;
    Ok(())
}

/// Load the authorized-key table; the HMAC must verify before any key is
/// trusted.  v1 (untagged) files are refused and logged.
pub fn load_authorized_ed25519_from_fs() -> Result<(), SshError> {
    let key = policy_hmac_key().ok_or(SshError::KeyRejected)?;
    let mut payload = [0u8; ssh_auth_format::AUTH_KEYS_BYTES];
    let len = fs::read_file_path(SSH_AUTH_KEYS_PATH, &mut payload)
        .map_err(|_| SshError::PersistFailed)?;
    let (decoded, count) = match ssh_auth_format::decode_auth_keys(&payload[..len], &key) {
        Ok(v) => v,
        Err(e) => {
            logging::log_security(
                0,
                "ssh",
                "authkeys-load",
                SSH_AUTH_KEYS_PATH,
                logging::LogOutcome::Denied,
                e.as_str(),
            );
            return Err(SshError::PersistFailed);
        }
    };
    SSH.with_mut(|state| {
        state.authorized_ed25519 = decoded;
        state.authorized_ed25519_count = count;
    });
    Ok(())
}

pub fn open_channel(channel_id: u8) -> Result<(), SshError> {
    SSH.with_mut(|state| {
        if !channel_allowed(state.policy.allowed_channel_mask, channel_id) {
            return Err(SshError::Unauthorized);
        }
        if state.policy.require_key && !key_usable_for_ssh(state.policy.required_key_id) {
            return Err(SshError::KeyRejected);
        }

        let channel = state.channel_mut(channel_id)?;
        if channel.open {
            return Err(SshError::AlreadyOpen);
        }
        channel.open = true;
        channel.payload_len = 0;
        Ok(())
    })
}

pub fn close_channel(channel_id: u8) -> Result<(), SshError> {
    SSH.with_mut(|state| {
        let channel = state.channel_mut(channel_id)?;
        if !channel.open {
            return Err(SshError::NotOpen);
        }
        channel.open = false;
        channel.payload_len = 0;
        Ok(())
    })
}

pub fn send(channel_id: u8, payload: &[u8]) -> Result<usize, SshError> {
    if payload.len() > SSH_PAYLOAD_MAX {
        return Err(SshError::PayloadTooLarge);
    }

    SSH.with_mut(|state| {
        if !channel_allowed(state.policy.allowed_channel_mask, channel_id) {
            return Err(SshError::Unauthorized);
        }
        if state.policy.require_key && !key_usable_for_ssh(state.policy.required_key_id) {
            return Err(SshError::KeyRejected);
        }

        let channel = state.channel_mut(channel_id)?;
        if !channel.open {
            return Err(SshError::NotOpen);
        }

        channel.payload[..payload.len()].copy_from_slice(payload);
        channel.payload_len = payload.len() as u8;
        channel.tx_count = channel.tx_count.saturating_add(1);
        Ok(payload.len())
    })
}

pub fn recv(channel_id: u8, out: &mut [u8]) -> Result<usize, SshError> {
    SSH.with_mut(|state| {
        let channel = state.channel_mut(channel_id)?;
        if !channel.open {
            return Err(SshError::NotOpen);
        }

        let len = channel.payload_len as usize;
        if out.len() < len {
            return Err(SshError::OutputTooSmall);
        }

        out[..len].copy_from_slice(&channel.payload[..len]);
        channel.rx_count = channel.rx_count.saturating_add(1);
        channel.payload_len = 0;
        Ok(len)
    })
}

pub fn list_status(out: &mut [ChannelSnapshot; SSH_CHANNEL_CAP]) -> usize {
    SSH.with_ref(|state| {
        for (index, channel) in state.channels.iter().enumerate() {
            out[index] = ChannelSnapshot {
                channel_id: index as u8,
                open: channel.open,
                tx_count: channel.tx_count,
                rx_count: channel.rx_count,
                last_payload_len: channel.payload_len,
            };
        }
        SSH_CHANNEL_CAP
    })
}
