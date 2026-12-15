//! Device identity — UUID generation, X25519 encryption keys, AES device key.
//!
//! Each device manufactured with `miot-provision` gets:
//!   1. A universally-unique device ID (UUID v4).
//!   2. An ECDSA P-256 identity certificate (from `cert.rs`).
//!   3. An X25519 key pair  — the public part is registered with the miot server
//!      so the server can derive a shared session key for Layer 2 onion encryption.
//!   4. A 32-byte AES-256 device-bound key  — derived via HKDF from the X25519
//!      private key + device UUID.  Used for Layer 1 (innermost) onion decryption.
//!      This key NEVER leaves the device; it is stored inside the identity blob.
//!
//! Identity blob (binary, embedded in OS image)
//! ────────────────────────────────────────────
//! Offset  Size  Field
//!  0       8    magic          "MIOTDEV\0"
//!  8       4    version        LE u32 = 1
//!  12      36   device_id      UTF-8 UUID string (e.g. "550e8400-…")
//!  48      32   device_id_hash SHA-256("miot-device-id:" || device_id)
//!  80      32   x25519_priv    X25519 private key (32 bytes)
//!  112     32   x25519_pub     X25519 public key  (32 bytes)
//!  144     32   aes_device_key AES-256 device-bound key
//!  176    128   miot_server    null-padded UTF-8 hostname
//!  304      2   miot_port      LE u16 (default 8883)
//!  306      4   update_interval_secs  LE u32
//!  310      2   _reserved      padding to align cert_pem_len
//!  312      4   cert_pem_len   LE u32
//!  316   4096   cert_pem       PEM bytes, null-padded
//!  4412     32   miot_ca_ed_pub miot CA Ed25519 verifying key (32 bytes, sig verify)
//!  4444    128   _reserved2     future expansion
//!  4572     32   checksum       SHA-256 over bytes 0..4572
//!  Total: 4604 bytes

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey as X25519Pub, StaticSecret as X25519Priv};
use zeroize::Zeroize;

pub const BLOB_MAGIC: &[u8; 8] = b"MIOTDEV\0";
pub const BLOB_VERSION: u32 = 1;
pub const BLOB_SIZE: usize = 4604;

/// Certificate PEM field size inside the blob.
const CERT_PEM_FIELD: usize = 4096;

// ── Device identity (in-memory) ───────────────────────────────────────────

/// Complete device identity held in RAM during provisioning.
///
/// Private key material is zeroed when this struct is dropped.
#[derive(Clone)]
pub struct DeviceIdentity {
    pub device_id: String,          // UUID v4
    pub x25519_priv: [u8; 32],     // X25519 private key (sensitive)
    pub x25519_pub: [u8; 32],      // X25519 public key
    pub aes_device_key: [u8; 32],  // AES-256 device-bound key (sensitive)
}

impl Drop for DeviceIdentity {
    fn drop(&mut self) {
        self.x25519_priv.zeroize();
        self.aes_device_key.zeroize();
    }
}

/// Generate a fresh device identity.
pub fn generate_device_identity() -> Result<DeviceIdentity> {
    // Unique device ID
    let device_id = uuid::Uuid::new_v4().to_string();

    // X25519 key pair (used for ECDH in the onion session layer)
    let x25519_priv = X25519Priv::random_from_rng(rand::thread_rng());
    let x25519_pub = X25519Pub::from(&x25519_priv);

    // AES-256 device-bound key — HKDF(X25519_priv, label, device_id)
    let aes_device_key = derive_aes_device_key(x25519_priv.as_bytes(), &device_id)?;

    Ok(DeviceIdentity {
        device_id,
        x25519_priv: *x25519_priv.as_bytes(),
        x25519_pub: *x25519_pub.as_bytes(),
        aes_device_key,
    })
}

/// Derive the AES-256 device-bound key with HKDF-SHA256.
fn derive_aes_device_key(x25519_priv: &[u8; 32], device_id: &str) -> Result<[u8; 32]> {
    use hkdf::Hkdf;
    use sha2::Sha256;

    let hk = Hkdf::<Sha256>::new(
        Some(device_id.as_bytes()),  // salt = device_id
        x25519_priv,                  // IKM  = X25519 private key
    );
    let mut okm = [0u8; 32];
    hk.expand(b"miot-aes-device-key-v1", &mut okm)
        .map_err(|_| anyhow::anyhow!("HKDF expand failed"))?;
    Ok(okm)
}

// ── Binary identity blob ──────────────────────────────────────────────────

/// Pack a complete device identity blob ready to be written into the OS image.
///
/// # Arguments
/// * `identity`      – The device's X25519 / AES keys
/// * `cert_pem`      – DER certificate in PEM format (max 4096 bytes)
/// * `miot_server`   – Hostname of the miot update server (max 128 bytes)
/// * `miot_port`     – TCP/TLS port (typically 8883)
/// * `poll_secs`     – Certificate update poll interval in seconds
/// * `ca_ed25519_pub`– 32-byte Ed25519 public key of the miot CA (for sig verify)
pub fn pack_identity_blob(
    identity: &DeviceIdentity,
    cert_pem: &str,
    miot_server: &str,
    miot_port: u16,
    poll_secs: u32,
    ca_ed25519_pub: &[u8; 32],
) -> Result<Vec<u8>> {
    let cert_bytes = cert_pem.as_bytes();
    if cert_bytes.len() > CERT_PEM_FIELD {
        bail!(
            "Certificate PEM ({} bytes) exceeds field limit ({} bytes)",
            cert_bytes.len(),
            CERT_PEM_FIELD
        );
    }
    let server_bytes = miot_server.as_bytes();
    if server_bytes.len() > 127 {
        bail!("miot server hostname exceeds 127 bytes");
    }
    // Device ID must be exactly a 36-char UUID v4 string
    let id_bytes = identity.device_id.as_bytes();
    if id_bytes.len() != 36 {
        bail!("Device ID must be a 36-character UUID string");
    }

    let mut blob = vec![0u8; BLOB_SIZE];
    let mut off = 0usize;

    // Magic + version
    blob[off..off + 8].copy_from_slice(BLOB_MAGIC);
    off += 8;
    blob[off..off + 4].copy_from_slice(&BLOB_VERSION.to_le_bytes());
    off += 4;

    // Device ID (36 bytes, ASCII UUID)
    blob[off..off + 36].copy_from_slice(id_bytes);
    off += 36;

    // Device ID hash (SHA-256("miot-device-id:" || uuid))
    let id_hash = {
        let mut h = Sha256::new();
        h.update(b"miot-device-id:");
        h.update(id_bytes);
        h.finalize()
    };
    blob[off..off + 32].copy_from_slice(&id_hash);
    off += 32;

    // X25519 private key (32 bytes)
    blob[off..off + 32].copy_from_slice(&identity.x25519_priv);
    off += 32;

    // X25519 public key (32 bytes)
    blob[off..off + 32].copy_from_slice(&identity.x25519_pub);
    off += 32;

    // AES-256 device key (32 bytes)
    blob[off..off + 32].copy_from_slice(&identity.aes_device_key);
    off += 32;

    // miot server hostname (128 bytes, null-padded)
    blob[off..off + server_bytes.len()].copy_from_slice(server_bytes);
    off += 128;

    // Port (LE u16) + poll interval (LE u32) + 2 bytes padding
    blob[off..off + 2].copy_from_slice(&miot_port.to_le_bytes());
    off += 2;
    blob[off..off + 4].copy_from_slice(&poll_secs.to_le_bytes());
    off += 4;
    off += 2; // reserved padding

    // cert_pem_len (LE u32) + cert_pem (4096 bytes, null-padded)
    blob[off..off + 4].copy_from_slice(&(cert_bytes.len() as u32).to_le_bytes());
    off += 4;
    blob[off..off + cert_bytes.len()].copy_from_slice(cert_bytes);
    off += CERT_PEM_FIELD;

    // miot CA Ed25519 verifying key (32 bytes)
    blob[off..off + 32].copy_from_slice(ca_ed25519_pub);
    off += 32;

    off += 128; // reserved2

    // Checksum: SHA-256 over all bytes up to (but not including) the checksum field
    let checksum = Sha256::digest(&blob[..off]);
    blob[off..off + 32].copy_from_slice(&checksum);

    Ok(blob)
}

/// Parse and validate an identity blob previously produced by `pack_identity_blob`.
pub fn parse_identity_blob(blob: &[u8]) -> Result<ParsedBlob> {
    if blob.len() != BLOB_SIZE {
        bail!("Identity blob must be exactly {BLOB_SIZE} bytes, got {}", blob.len());
    }

    // Verify checksum first
    let expected = Sha256::digest(&blob[..BLOB_SIZE - 32]);
    if expected.as_slice() != &blob[BLOB_SIZE - 32..] {
        bail!("Identity blob checksum mismatch — file is corrupt or tampered");
    }

    // Magic
    if &blob[..8] != BLOB_MAGIC {
        bail!("Identity blob: bad magic bytes");
    }

    // Version
    let version = u32::from_le_bytes(blob[8..12].try_into().unwrap());
    if version != BLOB_VERSION {
        bail!("Identity blob: unsupported version {version}");
    }

    let device_id = std::str::from_utf8(&blob[12..48])
        .context("Device ID is not UTF-8")?
        .trim_end_matches('\0')
        .to_owned();

    let mut x25519_priv = [0u8; 32];
    x25519_priv.copy_from_slice(&blob[80..112]);
    let mut x25519_pub = [0u8; 32];
    x25519_pub.copy_from_slice(&blob[112..144]);
    let mut aes_device_key = [0u8; 32];
    aes_device_key.copy_from_slice(&blob[144..176]);

    let miot_server = std::str::from_utf8(&blob[176..304])
        .context("miot server hostname is not UTF-8")?
        .trim_end_matches('\0')
        .to_owned();

    let miot_port = u16::from_le_bytes(blob[304..306].try_into().unwrap());
    let poll_secs = u32::from_le_bytes(blob[306..310].try_into().unwrap());

    let cert_pem_len = u32::from_le_bytes(blob[312..316].try_into().unwrap()) as usize;
    if cert_pem_len > CERT_PEM_FIELD {
        bail!("cert_pem_len {cert_pem_len} exceeds field size");
    }
    let cert_pem = std::str::from_utf8(&blob[316..316 + cert_pem_len])
        .context("Certificate PEM is not valid UTF-8")?
        .to_owned();

    let mut miot_ca_ed_pub = [0u8; 32];
    miot_ca_ed_pub.copy_from_slice(&blob[4412..4444]);

    Ok(ParsedBlob {
        device_id,
        x25519_priv,
        x25519_pub,
        aes_device_key,
        miot_server,
        miot_port,
        poll_secs,
        cert_pem,
        miot_ca_ed_pub,
    })
}

/// Result of `parse_identity_blob`.
pub struct ParsedBlob {
    pub device_id: String,
    pub x25519_priv: [u8; 32],
    pub x25519_pub: [u8; 32],
    pub aes_device_key: [u8; 32],
    pub miot_server: String,
    pub miot_port: u16,
    pub poll_secs: u32,
    pub cert_pem: String,
    pub miot_ca_ed_pub: [u8; 32],
}

impl Drop for ParsedBlob {
    fn drop(&mut self) {
        self.x25519_priv.zeroize();
        self.aes_device_key.zeroize();
    }
}
