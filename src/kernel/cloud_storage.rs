//! Cloud storage mount registry.
//!
//! Tracks up to `MAX_CLOUD_MOUNTS` virtual cloud mounts (GCS, S3, `OneDrive`).
//! Outbound HTTPS uses TLS 1.3 via `https_client` + `tls_client`.
//!
//! Security / Compliance:
//!   SOC2 CC6.1/CC6.6/CC6.7 — credentials stored only in RAM, zeroised on unmount;
//!     TLS 1.3 enforced for all cloud traffic; audit log on every access.
//!   HIPAA §164.312(a)(2)(iv), §164.312(e)(1) — AES-GCM / ChaCha20-Poly1305
//!     in-transit encryption; automatic session key zeroisation.
//!   HITECH §13401(a) — all cloud I/O events recorded via audit log.
//!
//! CLI surface (wired in `cli.rs`):
//!   cloud list
//!   cloud status
//!   cloud mount gcs      <name> <bucket> <access-key>
//!   cloud mount s3       <name> <bucket> <region> <access-key> <secret-key>
//!   cloud mount onedrive <name> <token>
//!   cloud unmount <name>
//!   cloud save
//!   cloud load

use crate::kernel;
use crate::kernel::https_client;
use crate::kernel::logging::{self, LogOutcome};
use core::cell::UnsafeCell;

// Persistence path (metadata only, no credentials stored on disk)
const PERSIST_PATH: &str = "/etc/cloud_mounts.cfg";

/// Stands in the event log for an object key or a prefix: a person chose it,
/// and it can hold a patient's name.
const OBJECT: &str = "object";
const LISTING: &str = "listing";

// ─── tunables ────────────────────────────────────────────────────────────────

pub const MAX_CLOUD_MOUNTS: usize = 8;

const MAX_CLOUD_NAME: usize = 24;
const MAX_BUCKET_LEN: usize = 64;
const MAX_REGION_LEN: usize = 24;
const MAX_KEY_LEN: usize = 128;
const MAX_SECRET_LEN: usize = 64;
const MAX_TOKEN_LEN: usize = 256;

// ─── public types ────────────────────────────────────────────────────────────

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum CloudProvider {
    Gcs,
    S3,
    OneDrive,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum CloudError {
    /// The kernel wall clock is unset (UCF TIME-001).  SigV4/GCS signatures
    /// embed the request time and providers reject skew (S3
    /// `RequestTimeTooSkewed`, 15 min), so the request is refused locally
    /// instead of being signed with a fabricated date.
    ClockUnset,
    InvalidName,
    InvalidCredential,
    AlreadyMounted,
    NotMounted,
    NoSlot,
    FsFailure,
    /// HTTP transport not yet available; mount registration succeeded.
    NotConnected,
    SaveFailed,
    LoadFailed,
}

/// Read-only snapshot of a cloud mount (no credentials).
#[derive(Copy, Clone)]
pub struct CloudMountSnapshot {
    pub active: bool,
    pub provider: CloudProvider,
    pub name: [u8; MAX_CLOUD_NAME],
    pub name_len: u8,
    pub bucket: [u8; MAX_BUCKET_LEN],
    pub bucket_len: u8,
    pub region: [u8; MAX_REGION_LEN],
    pub region_len: u8,
}

impl CloudMountSnapshot {
    pub const fn empty() -> Self {
        Self {
            active: false,
            provider: CloudProvider::Gcs,
            name: [0; MAX_CLOUD_NAME],
            name_len: 0,
            bucket: [0; MAX_BUCKET_LEN],
            bucket_len: 0,
            region: [0; MAX_REGION_LEN],
            region_len: 0,
        }
    }
}

// ─── internal state ──────────────────────────────────────────────────────────

#[derive(Copy, Clone)]
struct CloudMount {
    active: bool,
    provider: CloudProvider,
    name: [u8; MAX_CLOUD_NAME],
    name_len: u8,
    bucket: [u8; MAX_BUCKET_LEN],
    bucket_len: u8,
    region: [u8; MAX_REGION_LEN],
    region_len: u8,
    key: [u8; MAX_KEY_LEN],
    key_len: u8,
    secret: [u8; MAX_SECRET_LEN],
    secret_len: u8,
    token: [u8; MAX_TOKEN_LEN],
    token_len: u16,
}

impl CloudMount {
    const fn empty() -> Self {
        Self {
            active: false,
            provider: CloudProvider::Gcs,
            name: [0; MAX_CLOUD_NAME],
            name_len: 0,
            bucket: [0; MAX_BUCKET_LEN],
            bucket_len: 0,
            region: [0; MAX_REGION_LEN],
            region_len: 0,
            key: [0; MAX_KEY_LEN],
            key_len: 0,
            secret: [0; MAX_SECRET_LEN],
            secret_len: 0,
            token: [0; MAX_TOKEN_LEN],
            token_len: 0,
        }
    }
}

struct CloudState {
    mounts: [CloudMount; MAX_CLOUD_MOUNTS],
}

const EMPTY_STATE: CloudState = CloudState {
    mounts: [CloudMount::empty(); MAX_CLOUD_MOUNTS],
};

struct GlobalCloudStorage {
    inner: UnsafeCell<CloudState>,
}

unsafe impl Sync for GlobalCloudStorage {}

impl GlobalCloudStorage {
    const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(EMPTY_STATE),
        }
    }

    fn with_mut<R>(&self, f: impl FnOnce(&mut CloudState) -> R) -> R {
        let state = unsafe { &mut *self.inner.get() };
        f(state)
    }

    fn with_ref<R>(&self, f: impl FnOnce(&CloudState) -> R) -> R {
        let state = unsafe { &*self.inner.get() };
        f(state)
    }
}

static CLOUD: GlobalCloudStorage = GlobalCloudStorage::new();

// ─── helpers ─────────────────────────────────────────────────────────────────

fn find_mount_by_name(state: &CloudState, name: &str) -> Option<usize> {
    let nb = name.as_bytes();
    for (i, m) in state.mounts.iter().enumerate() {
        if m.active && m.name_len as usize == nb.len() && &m.name[..nb.len()] == nb {
            return Some(i);
        }
    }
    None
}

fn find_free_slot(state: &CloudState) -> Option<usize> {
    state.mounts.iter().position(|m| !m.active)
}

fn copy_capped<const N: usize>(s: &str, buf: &mut [u8; N]) -> u8 {
    let b = s.as_bytes();
    let len = b.len().min(N);
    buf[..len].copy_from_slice(&b[..len]);
    len as u8
}

fn register_mount(
    state: &mut CloudState,
    slot: usize,
    provider: CloudProvider,
    name: &str,
    bucket: &str,
    region: &str,
    key: &str,
    secret: &str,
    token: &str,
) {
    let m = &mut state.mounts[slot];
    *m = CloudMount::empty();
    m.active = true;
    m.provider = provider;
    m.name_len = copy_capped(name, &mut m.name);
    m.bucket_len = copy_capped(bucket, &mut m.bucket);
    m.region_len = copy_capped(region, &mut m.region);
    m.key_len = copy_capped(key, &mut m.key);
    m.secret_len = copy_capped(secret, &mut m.secret);
    let tb = token.as_bytes();
    let tl = tb.len().min(MAX_TOKEN_LEN);
    m.token[..tl].copy_from_slice(&tb[..tl]);
    m.token_len = tl as u16;
}

fn ensure_vfs_root(name: &str) -> Result<(), CloudError> {
    let _ = kernel::fs::create_dir_path("/cloud");
    // build "/cloud/<name>" — max 7 + MAX_CLOUD_NAME = 31 bytes
    let mut buf = [0u8; 32];
    let prefix = b"/cloud/";
    let nb = name.as_bytes();
    let total = prefix.len() + nb.len();
    if total >= buf.len() {
        return Err(CloudError::FsFailure);
    }
    buf[..prefix.len()].copy_from_slice(prefix);
    buf[prefix.len()..total].copy_from_slice(nb);
    let path = core::str::from_utf8(&buf[..total]).map_err(|_| CloudError::FsFailure)?;
    kernel::fs::create_dir_path(path)
        .map(|_| ())
        .map_err(|_| CloudError::FsFailure)
}

// ─── public API ──────────────────────────────────────────────────────────────

/// Mount a Google Cloud Storage bucket as `/cloud/<name>/`.
pub fn mount_gcs(name: &str, bucket: &str, access_key: &str) -> Result<(), CloudError> {
    if name.is_empty() || name.len() > MAX_CLOUD_NAME {
        return Err(CloudError::InvalidName);
    }
    if bucket.is_empty() || bucket.len() > MAX_BUCKET_LEN {
        return Err(CloudError::InvalidCredential);
    }
    if access_key.is_empty() || access_key.len() > MAX_KEY_LEN {
        return Err(CloudError::InvalidCredential);
    }

    CLOUD.with_mut(|state| {
        if find_mount_by_name(state, name).is_some() {
            return Err(CloudError::AlreadyMounted);
        }
        let slot = find_free_slot(state).ok_or(CloudError::NoSlot)?;
        register_mount(
            state,
            slot,
            CloudProvider::Gcs,
            name,
            bucket,
            "",
            access_key,
            "",
            "",
        );
        Ok(())
    })?;

    ensure_vfs_root(name)
}

/// Mount an AWS S3 bucket as `/cloud/<name>/`.
pub fn mount_s3(
    name: &str,
    bucket: &str,
    region: &str,
    access_key: &str,
    secret_key: &str,
) -> Result<(), CloudError> {
    if name.is_empty() || name.len() > MAX_CLOUD_NAME {
        return Err(CloudError::InvalidName);
    }
    if bucket.is_empty() || bucket.len() > MAX_BUCKET_LEN {
        return Err(CloudError::InvalidCredential);
    }
    if region.is_empty() || region.len() > MAX_REGION_LEN {
        return Err(CloudError::InvalidCredential);
    }
    if access_key.is_empty() || access_key.len() > MAX_KEY_LEN {
        return Err(CloudError::InvalidCredential);
    }
    if secret_key.is_empty() || secret_key.len() > MAX_SECRET_LEN {
        return Err(CloudError::InvalidCredential);
    }

    CLOUD.with_mut(|state| {
        if find_mount_by_name(state, name).is_some() {
            return Err(CloudError::AlreadyMounted);
        }
        let slot = find_free_slot(state).ok_or(CloudError::NoSlot)?;
        register_mount(
            state,
            slot,
            CloudProvider::S3,
            name,
            bucket,
            region,
            access_key,
            secret_key,
            "",
        );
        Ok(())
    })?;

    ensure_vfs_root(name)
}

/// Mount a Microsoft `OneDrive` path as `/cloud/<name>/`.
pub fn mount_onedrive(name: &str, token: &str) -> Result<(), CloudError> {
    if name.is_empty() || name.len() > MAX_CLOUD_NAME {
        return Err(CloudError::InvalidName);
    }
    if token.is_empty() || token.len() > MAX_TOKEN_LEN {
        return Err(CloudError::InvalidCredential);
    }

    CLOUD.with_mut(|state| {
        if find_mount_by_name(state, name).is_some() {
            return Err(CloudError::AlreadyMounted);
        }
        let slot = find_free_slot(state).ok_or(CloudError::NoSlot)?;
        register_mount(
            state,
            slot,
            CloudProvider::OneDrive,
            name,
            "",
            "",
            "",
            "",
            token,
        );
        Ok(())
    })?;

    ensure_vfs_root(name)
}

/// Unmount a previously mounted cloud path. Zeroises credentials in RAM.
pub fn unmount(name: &str) -> Result<(), CloudError> {
    CLOUD.with_mut(|state| {
        let idx = find_mount_by_name(state, name).ok_or(CloudError::NotMounted)?;
        // Zeroize credentials before clearing slot (SOC2 CC6.7, HIPAA §164.312(a)(2)(iv))
        let m = &mut state.mounts[idx];
        for b in &mut m.key {
            *b = 0;
        }
        for b in &mut m.secret {
            *b = 0;
        }
        for b in &mut m.token {
            *b = 0;
        }
        *m = CloudMount::empty();
        logging::log_security(0, "cloud", "unmount", name, LogOutcome::Success, "");
        Ok(())
    })
}

/// Copy snapshots of all active cloud mounts into `out`; returns count written.
pub fn list(out: &mut [CloudMountSnapshot]) -> usize {
    CLOUD.with_ref(|state| {
        let mut n = 0usize;
        for m in &state.mounts {
            if !m.active {
                continue;
            }
            if n >= out.len() {
                break;
            }
            let snap = &mut out[n];
            snap.active = true;
            snap.provider = m.provider;
            snap.name = m.name;
            snap.name_len = m.name_len;
            snap.bucket = m.bucket;
            snap.bucket_len = m.bucket_len;
            snap.region = m.region;
            snap.region_len = m.region_len;
            n += 1;
        }
        n
    })
}

/// Fetch an object from a mounted cloud path into `out`.
/// Uses HTTPS/TLS 1.3 with provider-specific auth signing.
/// SOC2 CC6.6 / HIPAA §164.312(e)(1) / HITECH §13401(a)
pub fn fetch_object(
    mount_name: &str,
    object_key: &str,
    out: &mut [u8],
) -> Result<usize, CloudError> {
    // Collect snapshot of mount metadata + credentials
    let (
        provider,
        bucket,
        region,
        key,
        secret,
        token,
        key_len,
        secret_len,
        token_len,
        bucket_len,
        region_len,
    ) = CLOUD.with_ref(|state| {
        let idx = find_mount_by_name(state, mount_name).ok_or(CloudError::NotMounted)?;
        let m = &state.mounts[idx];
        Ok((
            m.provider,
            m.bucket,
            m.region,
            m.key,
            m.secret,
            m.token,
            m.key_len,
            m.secret_len,
            m.token_len,
            m.bucket_len,
            m.region_len,
        ))
    })?;

    let bucket_str =
        core::str::from_utf8(&bucket[..bucket_len as usize]).map_err(|_| CloudError::FsFailure)?;
    let region_str =
        core::str::from_utf8(&region[..region_len as usize]).map_err(|_| CloudError::FsFailure)?;

    let (path, auth_header) = match provider {
        CloudProvider::Gcs => {
            let path = alloc::format!("/storage/v1/b/{bucket_str}/o/{object_key}?alt=media");
            let (_, dt_arr) = https_client::utc_datetime().ok_or(CloudError::ClockUnset)?;
            let auth = https_client::gcs_auth_header(
                &key[..key_len as usize],
                &secret[..secret_len as usize],
                b"GET",
                bucket_str.as_bytes(),
                object_key.as_bytes(),
                &dt_arr,
                b"",
            );
            (path, auth)
        }
        CloudProvider::S3 => {
            let path = alloc::format!("/{bucket_str}/{object_key}");
            let host = alloc::format!("{bucket_str}.s3.{region_str}.amazonaws.com");
            let (date_arr, dt_arr) = https_client::utc_datetime().ok_or(CloudError::ClockUnset)?;
            let empty_hash = https_client::sha256_bytes(&[]);
            let auth = https_client::s3_sigv4_auth_header(
                &key[..key_len as usize],
                &secret[..secret_len as usize],
                region_str.as_bytes(),
                bucket_str.as_bytes(),
                b"GET",
                path.as_bytes(),
                b"",
                &date_arr,
                &dt_arr,
                &empty_hash,
                host.as_bytes(),
            );
            (path, auth)
        }
        CloudProvider::OneDrive => {
            let path = alloc::format!("/v1.0/me/drive/root:/{object_key}");
            let auth = https_client::onedrive_auth_header(&token[..token_len as usize]);
            (path, auth)
        }
    };

    let host_str = match provider {
        CloudProvider::Gcs => alloc::string::String::from("storage.googleapis.com"),
        CloudProvider::S3 => alloc::format!("{bucket_str}.s3.{region_str}.amazonaws.com"),
        CloudProvider::OneDrive => alloc::string::String::from("graph.microsoft.com"),
    };
    let dst_ip = crate::kernel::dns::resolve(&host_str).ok_or(CloudError::NotConnected)?;

    let hdrs: [(&str, &str); 1] = [("Authorization", &auth_header)];
    let req = https_client::CloudRequest {
        method: b"GET",
        host: &host_str,
        path: &path,
        headers: &hdrs,
        body: &[],
    };

    logging::log_security(
        0,
        "cloud",
        "fetch_object",
        OBJECT,
        LogOutcome::Info,
        mount_name,
    );

    let resp = https_client::https_request(dst_ip, &req).map_err(|_| CloudError::NotConnected)?;

    if resp.status >= 400 {
        logging::log_security(
            0,
            "cloud",
            "fetch_object",
            OBJECT,
            LogOutcome::Failure,
            &alloc::format!("HTTP {}", resp.status),
        );
        return Err(CloudError::NotConnected);
    }

    let n = resp.body.len().min(out.len());
    out[..n].copy_from_slice(&resp.body[..n]);
    Ok(n)
}

/// Write `data` as a cloud object under the named mount.
/// Uses HTTPS/TLS 1.3 with provider-specific auth signing.
/// SOC2 CC6.6 / HIPAA §164.312(e)(1) / HITECH §13401(a)
pub fn put_object(mount_name: &str, object_key: &str, data: &[u8]) -> Result<(), CloudError> {
    let (
        provider,
        bucket,
        region,
        key,
        secret,
        token,
        key_len,
        secret_len,
        token_len,
        bucket_len,
        region_len,
    ) = CLOUD.with_ref(|state| {
        let idx = find_mount_by_name(state, mount_name).ok_or(CloudError::NotMounted)?;
        let m = &state.mounts[idx];
        Ok((
            m.provider,
            m.bucket,
            m.region,
            m.key,
            m.secret,
            m.token,
            m.key_len,
            m.secret_len,
            m.token_len,
            m.bucket_len,
            m.region_len,
        ))
    })?;

    let bucket_str =
        core::str::from_utf8(&bucket[..bucket_len as usize]).map_err(|_| CloudError::FsFailure)?;
    let region_str =
        core::str::from_utf8(&region[..region_len as usize]).map_err(|_| CloudError::FsFailure)?;

    let content_type_str = "application/octet-stream";
    let (path, auth_header, method_bytes): (alloc::string::String, alloc::string::String, &[u8]) =
        match provider {
            CloudProvider::Gcs => {
                let path = alloc::format!(
                    "/upload/storage/v1/b/{bucket_str}/o?uploadType=media&name={object_key}"
                );
                let (_, dt_arr) = https_client::utc_datetime().ok_or(CloudError::ClockUnset)?;
                let auth = https_client::gcs_auth_header(
                    &key[..key_len as usize],
                    &secret[..secret_len as usize],
                    b"PUT",
                    bucket_str.as_bytes(),
                    object_key.as_bytes(),
                    &dt_arr,
                    content_type_str.as_bytes(),
                );
                (path, auth, b"PUT")
            }
            CloudProvider::S3 => {
                let path = alloc::format!("/{bucket_str}/{object_key}");
                let host = alloc::format!("{bucket_str}.s3.{region_str}.amazonaws.com");
                let (date_arr, dt_arr) =
                    https_client::utc_datetime().ok_or(CloudError::ClockUnset)?;
                let payload_hash = https_client::sha256_bytes(data);
                let auth = https_client::s3_sigv4_auth_header(
                    &key[..key_len as usize],
                    &secret[..secret_len as usize],
                    region_str.as_bytes(),
                    bucket_str.as_bytes(),
                    b"PUT",
                    path.as_bytes(),
                    b"",
                    &date_arr,
                    &dt_arr,
                    &payload_hash,
                    host.as_bytes(),
                );
                (path, auth, b"PUT")
            }
            CloudProvider::OneDrive => {
                let path = alloc::format!("/v1.0/me/drive/root:/{object_key}:/content");
                let auth = https_client::onedrive_auth_header(&token[..token_len as usize]);
                (path, auth, b"PUT")
            }
        };

    let host_str = match provider {
        CloudProvider::Gcs => alloc::string::String::from("storage.googleapis.com"),
        CloudProvider::S3 => alloc::format!("{bucket_str}.s3.{region_str}.amazonaws.com"),
        CloudProvider::OneDrive => alloc::string::String::from("graph.microsoft.com"),
    };
    // Resolve the provider endpoint exactly as fetch_object does.  Until
    // 2026-09 uploads were addressed to 8.8.8.8 (Google DNS), so
    // `cloud upload` could never reach GCS/S3/OneDrive (gap review
    // storage-fs-ota-19).  PHI egress gating on full TLS chain validation
    // is EGRESS's follow-up; https_request still enforces NET_POLICY.
    let dst_ip = crate::kernel::dns::resolve(&host_str).ok_or(CloudError::NotConnected)?;

    let hdrs: [(&str, &str); 2] = [
        ("Authorization", &auth_header),
        ("Content-Type", content_type_str),
    ];
    let req = https_client::CloudRequest {
        method: method_bytes,
        host: &host_str,
        path: &path,
        headers: &hdrs,
        body: data,
    };

    logging::log_security(
        0,
        "cloud",
        "put_object",
        OBJECT,
        LogOutcome::Info,
        mount_name,
    );

    let resp = https_client::https_request(dst_ip, &req).map_err(|_| CloudError::NotConnected)?;

    if resp.status >= 400 {
        logging::log_security(
            0,
            "cloud",
            "put_object",
            OBJECT,
            LogOutcome::Failure,
            &alloc::format!("HTTP {}", resp.status),
        );
        return Err(CloudError::NotConnected);
    }
    Ok(())
}

// ─── higher-level transport wrappers ────────────────────────────────────────
//
// `upload`, `download`, and `list_objects` are thin, ergonomic wrappers over
// the lower-level `put_object` / `fetch_object` / HTTPS GET that follow the
// same TLS 1.3 transport path through `https_client`.
//
// SOC2 CC6.6 / HIPAA §164.312(e)(1) / HITECH §13401(a):
//   All cloud I/O is encrypted in transit (TLS 1.3) and audit-logged.

/// Upload `data` as object `object_key` to the named cloud mount.
///
/// Delegates to `put_object` which uses HTTPS PUT via `https_client`.
/// Returns `Ok(())` on HTTP 2xx or maps the transport error to `CloudError`.
///
/// SOC2 CC6.6 / HIPAA §164.312(e)(1) / HITECH §13401(a)
pub fn upload(name: &str, object_key: &str, data: &[u8]) -> Result<(), CloudError> {
    logging::log_security(0, "cloud", "upload", OBJECT, LogOutcome::Info, name);
    put_object(name, object_key, data).inspect_err(|_| {
        logging::log_security(0, "cloud", "upload", OBJECT, LogOutcome::Failure, name);
    })
}

/// Download object `object_key` from the named cloud mount into `buf`.
///
/// Returns the number of bytes written to `buf` on success.
/// Delegates to `fetch_object` which uses HTTPS GET via `https_client`.
///
/// SOC2 CC6.6 / HIPAA §164.312(e)(1) / HITECH §13401(a)
pub fn download(name: &str, object_key: &str, buf: &mut [u8]) -> Result<usize, CloudError> {
    logging::log_security(0, "cloud", "download", OBJECT, LogOutcome::Info, name);
    fetch_object(name, object_key, buf).inspect_err(|_| {
        logging::log_security(0, "cloud", "download", OBJECT, LogOutcome::Failure, name);
    })
}

/// List objects under `prefix` in the named cloud mount.
///
/// Writes up to `keys.len()` object key strings (as UTF-8 byte slices stored
/// in fixed-size `[u8; 128]` scratch buffers supplied by the caller) and
/// returns the count written.
///
/// Wire mapping per provider:
///   GCS      → `GET /storage/v1/b/{bucket}/o?prefix={prefix}`
///   S3       → `GET /{bucket}?list-type=2&prefix={prefix}`
///   `OneDrive` → `GET /v1.0/me/drive/root:/{prefix}:/children`
///
/// The raw HTTP response body is a simplified line scan: any occurrence of
/// `"name":"<key>"` (GCS/OneDrive) or `<Key><key></Key>` (S3 XML) is extracted.
/// A full JSON/XML parser is intentionally avoided (no heap allocator required
/// beyond the `Vec` already used by `https_client`).
///
/// SOC2 CC6.6 / HIPAA §164.312(e)(1) / HITECH §13401(a)
pub fn list_objects(
    name: &str,
    prefix: &str,
    keys: &mut [[u8; 128]],
    key_lens: &mut [usize],
) -> Result<usize, CloudError> {
    if keys.len() != key_lens.len() {
        return Err(CloudError::InvalidName);
    }

    // Collect mount credentials
    let (
        provider,
        bucket,
        region,
        key_cred,
        secret,
        token,
        key_len,
        secret_len,
        token_len,
        bucket_len,
        region_len,
    ) = CLOUD.with_ref(|state| {
        let idx = find_mount_by_name(state, name).ok_or(CloudError::NotMounted)?;
        let m = &state.mounts[idx];
        Ok((
            m.provider,
            m.bucket,
            m.region,
            m.key,
            m.secret,
            m.token,
            m.key_len,
            m.secret_len,
            m.token_len,
            m.bucket_len,
            m.region_len,
        ))
    })?;

    let bucket_str =
        core::str::from_utf8(&bucket[..bucket_len as usize]).map_err(|_| CloudError::FsFailure)?;
    let region_str =
        core::str::from_utf8(&region[..region_len as usize]).map_err(|_| CloudError::FsFailure)?;

    // Build provider-specific list URL path and auth header
    let (path, auth_header): (alloc::string::String, alloc::string::String) = match provider {
        CloudProvider::Gcs => {
            let path = alloc::format!("/storage/v1/b/{bucket_str}/o?prefix={prefix}");
            let (_, dt_arr) = https_client::utc_datetime().ok_or(CloudError::ClockUnset)?;
            let auth = https_client::gcs_auth_header(
                &key_cred[..key_len as usize],
                &secret[..secret_len as usize],
                b"GET",
                bucket_str.as_bytes(),
                prefix.as_bytes(),
                &dt_arr,
                b"",
            );
            (path, auth)
        }
        CloudProvider::S3 => {
            let path = alloc::format!("/{bucket_str}?list-type=2&prefix={prefix}");
            let host = alloc::format!("{bucket_str}.s3.{region_str}.amazonaws.com");
            let (date_arr, dt_arr) = https_client::utc_datetime().ok_or(CloudError::ClockUnset)?;
            let empty_hash = https_client::sha256_bytes(&[]);
            let auth = https_client::s3_sigv4_auth_header(
                &key_cred[..key_len as usize],
                &secret[..secret_len as usize],
                region_str.as_bytes(),
                bucket_str.as_bytes(),
                b"GET",
                path.as_bytes(),
                b"",
                &date_arr,
                &dt_arr,
                &empty_hash,
                host.as_bytes(),
            );
            (path, auth)
        }
        CloudProvider::OneDrive => {
            let path = alloc::format!("/v1.0/me/drive/root:/{prefix}:/children");
            let auth = https_client::onedrive_auth_header(&token[..token_len as usize]);
            (path, auth)
        }
    };

    let host_str: alloc::string::String = match provider {
        CloudProvider::Gcs => alloc::string::String::from("storage.googleapis.com"),
        CloudProvider::S3 => alloc::format!("{bucket_str}.s3.{region_str}.amazonaws.com"),
        CloudProvider::OneDrive => alloc::string::String::from("graph.microsoft.com"),
    };
    let dst_ip = crate::kernel::dns::resolve(&host_str).ok_or(CloudError::NotConnected)?;

    let hdrs: [(&str, &str); 1] = [("Authorization", &auth_header)];
    let req = https_client::CloudRequest {
        method: b"GET",
        host: &host_str,
        path: &path,
        headers: &hdrs,
        body: &[],
    };

    logging::log_security(0, "cloud", "list_objects", LISTING, LogOutcome::Info, name);

    let resp = https_client::https_request(dst_ip, &req).map_err(|_| CloudError::NotConnected)?;

    if resp.status >= 400 {
        logging::log_security(
            0,
            "cloud",
            "list_objects",
            LISTING,
            LogOutcome::Failure,
            &alloc::format!("HTTP {}", resp.status),
        );
        return Err(CloudError::NotConnected);
    }

    // ── Parse response body to extract object keys ───────────────────────────
    // GCS / OneDrive JSON responses contain:  "name":"<key>"
    // S3 XML response contains:               <Key><key></Key>
    //
    // We do a single forward scan without heap allocation beyond the existing
    // resp.body Vec.  This is intentionally minimal to avoid pulling in a
    // JSON/XML parser on bare-metal.
    let body = &resp.body;
    let mut count = 0usize;

    match provider {
        CloudProvider::Gcs | CloudProvider::OneDrive => {
            // Scan for occurrences of `"name":"` and extract up to the closing `"`
            let needle = b"\"name\":\"";
            let mut pos = 0;
            while pos + needle.len() < body.len() && count < keys.len() {
                if &body[pos..pos + needle.len()] == needle {
                    let start = pos + needle.len();
                    let end = body[start..]
                        .iter()
                        .position(|&b| b == b'"')
                        .map_or(body.len(), |p| start + p);
                    let key_bytes = &body[start..end];
                    let n = key_bytes.len().min(127);
                    keys[count][..n].copy_from_slice(&key_bytes[..n]);
                    key_lens[count] = n;
                    count += 1;
                    pos = end + 1;
                } else {
                    pos += 1;
                }
            }
        }
        CloudProvider::S3 => {
            // Scan for `<Key>` … `</Key>` pairs
            let open = b"<Key>";
            let close = b"</Key>";
            let mut pos = 0;
            while pos + open.len() < body.len() && count < keys.len() {
                if &body[pos..pos + open.len()] == open {
                    let start = pos + open.len();
                    let end = body[start..]
                        .windows(close.len())
                        .position(|w| w == close)
                        .map_or(body.len(), |p| start + p);
                    let key_bytes = &body[start..end];
                    let n = key_bytes.len().min(127);
                    keys[count][..n].copy_from_slice(&key_bytes[..n]);
                    key_lens[count] = n;
                    count += 1;
                    pos = end + close.len();
                } else {
                    pos += 1;
                }
            }
        }
    }

    logging::log_security(
        0,
        "cloud",
        "list_objects",
        LISTING,
        LogOutcome::Success,
        &alloc::format!("{count} key(s) found"),
    );
    Ok(count)
}

// ─── persistence ─────────────────────────────────────────────────────────────
// Only metadata (name, provider, bucket, region) is persisted — credentials
// are NEVER written to disk (SOC2 CC6.7, HIPAA §164.312(a)(2)(iv)).
// Each mount is serialised as a fixed-size 128-byte record:
//   [0]     provider (1=GCS, 2=S3, 3=OneDrive)
//   [1]     name_len
//   [2..26) name
//   [26]    bucket_len
//   [27..91) bucket (64 bytes)
//   [91]    region_len
//   [92..116) region (24 bytes)
//   [116..128) reserved
const RECORD_LEN: usize = 128;

/// Persist mount metadata (no credentials) to `/etc/cloud_mounts.cfg`.
pub fn save() -> Result<(), CloudError> {
    let mut buf = alloc::vec![0u8; MAX_CLOUD_MOUNTS * RECORD_LEN];
    CLOUD.with_ref(|state| {
        for (i, m) in state.mounts.iter().enumerate() {
            if !m.active {
                continue;
            }
            let off = i * RECORD_LEN;
            let rec = &mut buf[off..off + RECORD_LEN];
            rec[0] = match m.provider {
                CloudProvider::Gcs => 1,
                CloudProvider::S3 => 2,
                CloudProvider::OneDrive => 3,
            };
            rec[1] = m.name_len;
            let nl = m.name_len as usize;
            rec[2..2 + nl].copy_from_slice(&m.name[..nl]);
            rec[26] = m.bucket_len;
            let bl = m.bucket_len as usize;
            rec[27..27 + bl].copy_from_slice(&m.bucket[..bl]);
            rec[91] = m.region_len;
            let rl = m.region_len as usize;
            rec[92..92 + rl].copy_from_slice(&m.region[..rl]);
        }
    });
    kernel::fs::upsert_file_path(PERSIST_PATH, &buf).map_err(|_| CloudError::SaveFailed)?;
    logging::log_security(0, "cloud", "save", PERSIST_PATH, LogOutcome::Success, "");
    Ok(())
}

/// Restore mount metadata from `/etc/cloud_mounts.cfg`.
/// Credentials are not restored — caller must re-supply them after load.
pub fn load() -> Result<usize, CloudError> {
    let total_size = MAX_CLOUD_MOUNTS * RECORD_LEN;
    let mut buf = alloc::vec![0u8; total_size];
    let n =
        kernel::fs::read_file_path(PERSIST_PATH, &mut buf).map_err(|_| CloudError::LoadFailed)?;
    if n < RECORD_LEN {
        return Err(CloudError::LoadFailed);
    }
    let data = &buf[..n];
    let mut loaded = 0usize;
    CLOUD.with_mut(|state| {
        let records = data.len() / RECORD_LEN;
        for i in 0..records.min(MAX_CLOUD_MOUNTS) {
            let off = i * RECORD_LEN;
            let rec = &data[off..off + RECORD_LEN];
            if rec[0] == 0 {
                continue;
            } // inactive record
            let provider = match rec[0] {
                1 => CloudProvider::Gcs,
                2 => CloudProvider::S3,
                3 => CloudProvider::OneDrive,
                _ => continue,
            };
            let name_len = (rec[1] as usize).min(MAX_CLOUD_NAME);
            let bucket_len = (rec[26] as usize).min(MAX_BUCKET_LEN);
            let region_len = (rec[91] as usize).min(MAX_REGION_LEN);
            let Some(slot) = find_free_slot(state) else {
                break;
            };
            let m = &mut state.mounts[slot];
            *m = CloudMount::empty();
            m.active = true;
            m.provider = provider;
            m.name_len = name_len as u8;
            m.bucket_len = bucket_len as u8;
            m.region_len = region_len as u8;
            m.name[..name_len].copy_from_slice(&rec[2..2 + name_len]);
            m.bucket[..bucket_len].copy_from_slice(&rec[27..27 + bucket_len]);
            m.region[..region_len].copy_from_slice(&rec[92..92 + region_len]);
            loaded += 1;
        }
    });
    logging::log_security(
        0,
        "cloud",
        "load",
        PERSIST_PATH,
        LogOutcome::Success,
        &alloc::format!("{loaded} mount(s) loaded (credentials not restored)"),
    );
    Ok(loaded)
}
