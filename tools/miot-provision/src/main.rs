//! miot-provision — Device provisioning CLI for the miot platform.
#![allow(unused_imports, dead_code)]
//!
//! Creates per-device certificates, YAML manifests, and binary identity blobs
//! that are embedded into NexusAI OS images at manufacturing time.
//!
//! Usage
//! ─────
//!   # Bootstrap a new local CA
//!   miot-provision ca create --name "MyOrg-miot-CA" --org "MyOrg" --output ./pki
//!
//!   # Provision a single device
//!   miot-provision device create \
//!       --name sensor-001 \
//!       --ca-cert ./pki/ca.crt.pem \
//!       --ca-key  ./pki/ca.key.pem \
//!       --miot-endpoint https://api.miot.example.com \
//!       --update-server miot-update.example.com \
//!       --output ./devices/sensor-001
//!
//!   # Batch provision 50 devices
//!   miot-provision device batch \
//!       --count 50 --prefix ward-A-cam \
//!       --ca-cert ./pki/ca.crt.pem --ca-key ./pki/ca.key.pem \
//!       --output ./devices
//!
//!   # Register a provisioned device with the miot platform (requires `register` feature)
//!   miot-provision register \
//!       --manifest ./devices/sensor-001/manifest.yaml \
//!       --endpoint  https://api.miot.example.com \
//!       --api-key   $MIOT_API_KEY
//!
//!   # Verify an identity blob
//!   miot-provision blob verify --blob ./devices/sensor-001/identity.blob

use std::{
    collections::HashMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use sha2::{Digest, Sha256};

mod cert;
mod device;
mod fleet;
mod miot_client;
mod onion;
mod yaml_config;

// ── CLI types ────────────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(
    name = "miot-provision",
    version,
    about = "NexusAI OS — miot platform device provisioning CLI",
    long_about = "Creates unique X.509 certificates, YAML manifests, and binary\n\
                  identity blobs for each device connecting to the miot platform."
)]
struct Cli {
    /// DEV-ONLY: allow writing an all-zero CA Ed25519 public key into the
    /// identity blob when `--ca-ed25519-pub-hex` is omitted.  Without this
    /// flag, omission of the key is a hard error — never ship a device with a
    /// zero CA pub key as it disables update-signature verification.
    #[arg(long, global = true)]
    allow_placeholder_ca_pub: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Certificate Authority operations
    Ca {
        #[command(subcommand)]
        action: CaAction,
    },
    /// Device provisioning operations
    Device {
        #[command(subcommand)]
        action: DeviceAction,
    },
    /// Register a provisioned device with the miot platform
    #[cfg(feature = "register")]
    Register {
        /// Path to device manifest YAML
        #[arg(long, value_name = "FILE")]
        manifest: PathBuf,
        /// miot API endpoint base URL (e.g. https://api.miot.example.com)
        #[arg(long, value_name = "URL")]
        endpoint: String,
        /// miot API key (or set MIOT_API_KEY env variable)
        #[arg(long, env = "MIOT_API_KEY", value_name = "KEY")]
        api_key: String,
    },
    /// Identity blob operations
    Blob {
        #[command(subcommand)]
        action: BlobAction,
    },
    /// Day-to-day fleet operations against a provisioned device's
    /// management plane (gRPC over mTLS — see docs/MGMT_CHANNELS.md).
    Fleet {
        #[command(subcommand)]
        action: fleet::FleetAction,
    },
}

#[derive(Subcommand)]
enum CaAction {
    /// Create a new local CA key pair and self-signed certificate
    Create {
        /// CA Common Name (e.g. "MyOrg-miot-CA")
        #[arg(long, default_value = "miot-local-CA")]
        name: String,
        /// Organisation name embedded in the CA certificate
        #[arg(long, default_value = "miot Devices")]
        org: String,
        /// Output directory for ca.crt.pem and ca.key.pem
        #[arg(long, default_value = ".", value_name = "DIR")]
        output: PathBuf,
    },
}

#[derive(Subcommand)]
enum DeviceAction {
    /// Provision a single device
    Create {
        /// Human-readable device name (becomes the certificate CN)
        #[arg(long, value_name = "NAME")]
        name: String,
        /// CA certificate PEM for signing the device certificate
        #[arg(long, value_name = "FILE")]
        ca_cert: PathBuf,
        /// CA private key PEM
        #[arg(long, value_name = "FILE")]
        ca_key: PathBuf,
        /// Organisation name for the device certificate
        #[arg(long, default_value = "miot Devices")]
        org: String,
        /// miot API endpoint (stored in manifest for reference)
        #[arg(long, default_value = "https://api.miot.example.com", value_name = "URL")]
        miot_endpoint: String,
        /// miot update server hostname
        #[arg(long, default_value = "update.miot.example.com", value_name = "HOST")]
        update_server: String,
        /// miot update server port
        #[arg(long, default_value_t = 8883)]
        update_port: u16,
        /// Certificate update poll interval in seconds
        #[arg(long, default_value_t = 300)]
        poll_secs: u32,
        /// miot CA Ed25519 public key hex (for on-device signature verification).
        /// If omitted a placeholder is used — update before flashing to production.
        #[arg(long, default_value = "", value_name = "HEX")]
        ca_ed25519_pub_hex: String,
        /// Extra tags written into the manifest (key=value pairs, repeatable)
        #[arg(long, value_name = "KEY=VALUE", value_parser = parse_kv)]
        tag: Vec<(String, String)>,
        /// Output directory (created if absent)
        #[arg(long, default_value = ".", value_name = "DIR")]
        output: PathBuf,
    },
    /// Batch-provision multiple devices
    Batch {
        /// Number of devices to create
        #[arg(long, value_name = "N")]
        count: u32,
        /// Device name prefix (devices will be named prefix-001, prefix-002, …)
        #[arg(long, value_name = "PREFIX")]
        prefix: String,
        /// CA certificate PEM
        #[arg(long, value_name = "FILE")]
        ca_cert: PathBuf,
        /// CA private key PEM
        #[arg(long, value_name = "FILE")]
        ca_key: PathBuf,
        /// Organisation name for device certificates
        #[arg(long, default_value = "miot Devices")]
        org: String,
        /// miot API endpoint (written into each manifest)
        #[arg(long, default_value = "https://api.miot.example.com", value_name = "URL")]
        miot_endpoint: String,
        /// miot update server hostname
        #[arg(long, default_value = "update.miot.example.com", value_name = "HOST")]
        update_server: String,
        /// miot update server port
        #[arg(long, default_value_t = 8883)]
        update_port: u16,
        /// Certificate update poll interval in seconds
        #[arg(long, default_value_t = 300)]
        poll_secs: u32,
        /// miot CA Ed25519 public key hex
        #[arg(long, default_value = "", value_name = "HEX")]
        ca_ed25519_pub_hex: String,
        /// Extra tags for all devices
        #[arg(long, value_name = "KEY=VALUE", value_parser = parse_kv)]
        tag: Vec<(String, String)>,
        /// Root output directory; one sub-directory is created per device
        #[arg(long, default_value = ".", value_name = "DIR")]
        output: PathBuf,
    },
}

#[derive(Subcommand)]
enum BlobAction {
    /// Verify an identity blob checksum and print its contents
    Verify {
        #[arg(long, value_name = "FILE")]
        blob: PathBuf,
    },
    /// Convert a manifest YAML + separate key files into an identity blob.
    /// (Use this if you generated keys externally and want to pack them.)
    Pack {
        #[arg(long, value_name = "FILE")]
        manifest: PathBuf,
        #[arg(long, value_name = "FILE")]
        x25519_priv_hex: String,
        #[arg(long, value_name = "FILE")]
        aes_key_hex: String,
        /// 32-byte (64 hex char) CA Ed25519 public key for update signature
        /// verification.  Required unless `--allow-placeholder-ca-pub` is set.
        #[arg(long, default_value = "", value_name = "HEX")]
        ca_ed25519_pub_hex: String,
        #[arg(long, value_name = "FILE")]
        output: PathBuf,
    },
}

// ── Entry point ───────────────────────────────────────────────────────────────

fn main() -> Result<()> {
    let cli = Cli::parse();
    let allow_placeholder = cli.allow_placeholder_ca_pub;
    match cli.command {
        Commands::Ca { action } => handle_ca(action),
        Commands::Device { action } => handle_device(action, allow_placeholder),
        #[cfg(feature = "register")]
        Commands::Register {
            manifest,
            endpoint,
            api_key,
        } => handle_register(&manifest, &endpoint, &api_key),
        Commands::Blob { action } => handle_blob(action, allow_placeholder),
        Commands::Fleet { action } => fleet::handle(action),
    }
}

// ── CA handler ────────────────────────────────────────────────────────────────

fn handle_ca(action: CaAction) -> Result<()> {
    match action {
        CaAction::Create { name, org, output } => {
            fs::create_dir_all(&output)
                .with_context(|| format!("Cannot create output directory {}", output.display()))?;

            println!("Generating CA key pair (ECDSA P-256)…");
            let ca = cert::create_ca(&name, &org)
                .context("CA generation failed")?;

            let cert_path = output.join("ca.crt.pem");
            let key_path = output.join("ca.key.pem");

            write_file(&cert_path, ca.cert_pem.as_bytes(), 0o644)?;
            write_file_secret(&key_path, ca.key_pem.as_bytes())?;

            let fp = cert::cert_fingerprint(&ca.cert_pem)?;
            println!("  CA certificate  : {}", cert_path.display());
            println!("  CA private key  : {} (chmod 600)", key_path.display());
            println!("  Fingerprint SHA256: {fp}");
            println!("  ⚠  Store the CA private key offline or in an HSM.");

            // Audit: record the CA bootstrap as the first entry in the
            // sibling issuance log.
            append_issuance_log(
                &output.join("issuance.log"),
                &serde_json::json!({
                    "timestamp": chrono_utc_now(),
                    "operator": std::env::var("USER").unwrap_or_default(),
                    "event": "ca_created",
                    "ca_cn": name,
                    "ca_org": org,
                    "ca_fingerprint_sha256": fp,
                }),
            )?;
        }
    }
    Ok(())
}

// ── Device handler ────────────────────────────────────────────────────────────

fn handle_device(action: DeviceAction, allow_placeholder_ca_pub: bool) -> Result<()> {
    match action {
        DeviceAction::Create {
            name,
            ca_cert,
            ca_key,
            org,
            miot_endpoint,
            update_server,
            update_port,
            poll_secs,
            ca_ed25519_pub_hex,
            tag,
            output,
        } => {
            provision_one_device(ProvisionParams {
                name: &name,
                ca_cert_path: &ca_cert,
                ca_key_path: &ca_key,
                org: &org,
                miot_endpoint: &miot_endpoint,
                update_server: &update_server,
                update_port,
                poll_secs,
                ca_ed25519_pub_hex: &ca_ed25519_pub_hex,
                allow_placeholder_ca_pub,
                tags: tag.into_iter().collect(),
                output: &output,
            })?;
        }
        DeviceAction::Batch {
            count,
            prefix,
            ca_cert,
            ca_key,
            org,
            miot_endpoint,
            update_server,
            update_port,
            poll_secs,
            ca_ed25519_pub_hex,
            tag,
            output,
        } => {
            let tags: HashMap<String, String> = tag.into_iter().collect();
            for i in 1..=count {
                let name = format!("{prefix}-{i:03}");
                let device_dir = output.join(&name);
                provision_one_device(ProvisionParams {
                    name: &name,
                    ca_cert_path: &ca_cert,
                    ca_key_path: &ca_key,
                    org: &org,
                    miot_endpoint: &miot_endpoint,
                    update_server: &update_server,
                    update_port,
                    poll_secs,
                    ca_ed25519_pub_hex: &ca_ed25519_pub_hex,
                    allow_placeholder_ca_pub,
                    tags: tags.clone(),
                    output: &device_dir,
                })?;
            }
            println!("Batch complete: {count} devices provisioned in {}", output.display());
        }
    }
    Ok(())
}

// ── Core provisioning logic ───────────────────────────────────────────────────

struct ProvisionParams<'a> {
    name: &'a str,
    ca_cert_path: &'a Path,
    ca_key_path: &'a Path,
    org: &'a str,
    miot_endpoint: &'a str,
    update_server: &'a str,
    update_port: u16,
    poll_secs: u32,
    ca_ed25519_pub_hex: &'a str,
    allow_placeholder_ca_pub: bool,
    tags: HashMap<String, String>,
    output: &'a Path,
}

fn provision_one_device(p: ProvisionParams<'_>) -> Result<()> {
    // ── 1. Load CA ──────────────────────────────────────────────────────────
    let ca_cert_pem = fs::read_to_string(p.ca_cert_path)
        .with_context(|| format!("Cannot read CA cert {}", p.ca_cert_path.display()))?;
    let ca_key_pem = fs::read_to_string(p.ca_key_path)
        .with_context(|| format!("Cannot read CA key {}", p.ca_key_path.display()))?;
    let ca = cert::load_ca(&ca_cert_pem, &ca_key_pem).context("Loading CA")?;

    // ── 2. Generate device identity (UUID + X25519 + AES-device-key) ───────
    let identity = device::generate_device_identity()?;
    println!("[{}] Device ID : {}", p.name, identity.device_id);

    // ── 3. Generate X.509 device certificate signed by CA ──────────────────
    let dev_cert = cert::create_device_cert(&identity.device_id, p.name, p.org, &ca)
        .context("Device certificate generation")?;
    println!("[{}] Cert fingerprint : {}", p.name, dev_cert.fingerprint_hex);

    // ── 4. Parse / derive the CA Ed25519 public key ─────────────────────────
    // The on-device update channel verifies firmware/cert-update signatures
    // against this Ed25519 public key.  An all-zero key disables verification,
    // so we hard-fail unless the operator explicitly opts in via
    // `--allow-placeholder-ca-pub` (a global, dev-only flag).
    let ca_ed25519_pub: [u8; 32] = if p.ca_ed25519_pub_hex.is_empty() {
        if !p.allow_placeholder_ca_pub {
            bail!(
                "CA Ed25519 pubkey not provided; pass --ca-ed25519-pub-hex \
                 or --allow-placeholder-ca-pub for dev only"
            );
        }
        eprintln!(
            "  [WARN] writing all-zero CA Ed25519 pubkey (--allow-placeholder-ca-pub set). \
             This is DEV-ONLY: a device flashed with this blob cannot verify update signatures."
        );
        [0u8; 32]
    } else {
        let bytes = hex::decode(p.ca_ed25519_pub_hex)
            .context("Decoding --ca-ed25519-pub-hex")?;
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| anyhow::anyhow!("Ed25519 pub key must be 32 bytes"))?;
        if arr.iter().all(|&b| b == 0) {
            // Explicit zero pubkey supplied via the flag — same risk as omission.
            if !p.allow_placeholder_ca_pub {
                bail!(
                    "explicit all-zero CA Ed25519 pubkey is rejected; pass \
                     --allow-placeholder-ca-pub for dev only"
                );
            }
            eprintln!(
                "  [WARN] explicit all-zero CA Ed25519 pubkey accepted because \
                 --allow-placeholder-ca-pub is set."
            );
        }
        arr
    };

    // ── 5. Build binary identity blob ───────────────────────────────────────
    let blob = device::pack_identity_blob(
        &identity,
        &dev_cert.cert_pem,
        p.update_server,
        p.update_port,
        p.poll_secs,
        &ca_ed25519_pub,
    )?;

    // ── 6. Build YAML manifest ───────────────────────────────────────────────
    let x25519_pub_hex = hex::encode(identity.x25519_pub);
    let created_at = chrono_utc_now();
    let manifest = yaml_config::build_manifest(yaml_config::ManifestParams {
        device_id: &identity.device_id,
        device_name: p.name,
        created_at: &created_at,
        miot_endpoint: p.miot_endpoint,
        cert_pem: &dev_cert.cert_pem,
        x25519_pub_hex: &x25519_pub_hex,
        cert_fingerprint: &dev_cert.fingerprint_hex,
        update_server: p.update_server,
        update_port: p.update_port,
        poll_secs: p.poll_secs,
        tags: p.tags,
    });
    let yaml = yaml_config::to_yaml(&manifest)?;

    // ── 7. Write output files ────────────────────────────────────────────────
    fs::create_dir_all(p.output)
        .with_context(|| format!("Cannot create {}", p.output.display()))?;

    write_file(&p.output.join("manifest.yaml"), yaml.as_bytes(), 0o644)?;
    write_file(&p.output.join("device.crt.pem"), dev_cert.cert_pem.as_bytes(), 0o644)?;
    write_file_secret(&p.output.join("device.key.pem"), dev_cert.key_pem.as_bytes())?;
    // Identity blob is write-protected after creation (read-only)
    write_file(&p.output.join("identity.blob"), &blob, 0o444)?;

    // ── 8. Append-only issuance audit log (sibling of CA, not per-device) ──
    // The log lives next to the CA cert so a single file captures every cert
    // ever signed by that CA — usable as compliance evidence (FDA 21 CFR §11).
    let log_path = p
        .ca_cert_path
        .parent()
        .map(|d| d.join("issuance.log"))
        .unwrap_or_else(|| PathBuf::from("issuance.log"));
    let ca_fp = cert::cert_fingerprint(&ca.cert_pem)
        .unwrap_or_else(|_| "<unavailable>".to_owned());
    append_issuance_log(
        &log_path,
        &serde_json::json!({
            "timestamp": created_at,
            "operator": std::env::var("USER").unwrap_or_default(),
            "event": "device_cert_issued",
            "ca_fingerprint_sha256": ca_fp,
            "device_id": identity.device_id,
            "device_name": p.name,
            "device_cert_fingerprint_sha256": dev_cert.fingerprint_hex,
        }),
    )?;

    println!(
        "[{}] Output → {}",
        p.name,
        p.output.canonicalize().unwrap_or_else(|_| p.output.to_path_buf()).display()
    );
    println!(
        "  manifest.yaml     — human-readable (safe to archive)\n\
         device.crt.pem    — device certificate (public, safe to distribute)\n\
         device.key.pem    — ECDSA private key (chmod 600, embed in OS image)\n\
         identity.blob     — binary identity blob for OS filesystem (chmod 444)"
    );
    Ok(())
}

// ── Register handler (requires `register` feature) ───────────────────────────

#[cfg(feature = "register")]
fn handle_register(manifest_path: &Path, endpoint: &str, api_key: &str) -> Result<()> {
    let manifest = yaml_config::from_yaml_path(manifest_path).context("Loading manifest")?;

    // Build device_id_hash from UUID
    let mut h = Sha256::new();
    h.update(b"miot-device-id:");
    h.update(manifest.device.id.as_bytes());
    let id_hash_hex = hex::encode(h.finalize());

    let req = miot_client::RegisterRequest {
        device_id: manifest.device.id.clone(),
        device_name: manifest.device.name.clone(),
        certificate_pem: manifest.identity.certificate_pem.clone(),
        x25519_public_key_hex: manifest.identity.x25519_public_key_hex.clone(),
        device_id_hash_hex: id_hash_hex,
        api_version: "v1".to_owned(),
    };

    println!("Registering device {} with miot platform…", manifest.device.id);
    let resp =
        miot_client::register_device(endpoint, api_key, &req).context("miot registration")?;
    println!("  Registration OK: {}", resp.message);
    if !resp.ca_ed25519_pub_hex.is_empty() {
        println!(
            "  miot CA Ed25519 pub key: {}\n  \
             ⚠  Re-provision the identity blob with --ca-ed25519-pub-hex {}",
            resp.ca_ed25519_pub_hex, resp.ca_ed25519_pub_hex
        );
    }
    Ok(())
}

// ── Blob handler ──────────────────────────────────────────────────────────────

fn handle_blob(action: BlobAction, allow_placeholder_ca_pub: bool) -> Result<()> {
    match action {
        BlobAction::Verify { blob } => {
            let data = fs::read(&blob)
                .with_context(|| format!("Reading blob {}", blob.display()))?;
            let parsed = device::parse_identity_blob(&data).context("Blob validation")?;
            println!("Identity blob: OK");
            println!("  Device ID   : {}", parsed.device_id);
            println!("  miot server : {}:{}", parsed.miot_server, parsed.miot_port);
            println!("  Poll interval: {}s", parsed.poll_secs);
            println!("  X25519 pub  : {}", hex::encode(parsed.x25519_pub));
            println!(
                "  CA Ed25519 pub: {}",
                hex::encode(parsed.miot_ca_ed_pub)
            );
            println!(
                "  Cert PEM len: {} bytes",
                parsed.cert_pem.len()
            );
        }
        BlobAction::Pack {
            manifest,
            x25519_priv_hex,
            aes_key_hex,
            ca_ed25519_pub_hex,
            output,
        } => {
            let m = yaml_config::from_yaml_path(&manifest).context("Loading manifest")?;

            let x25519_priv_bytes: [u8; 32] = hex::decode(&x25519_priv_hex)
                .context("Decoding x25519_priv")?
                .try_into()
                .map_err(|_| anyhow::anyhow!("X25519 priv key must be 32 bytes"))?;
            let aes_key_bytes: [u8; 32] = hex::decode(&aes_key_hex)
                .context("Decoding aes_key")?
                .try_into()
                .map_err(|_| anyhow::anyhow!("AES key must be 32 bytes"))?;
            let x25519_pub: [u8; 32] = hex::decode(&m.identity.x25519_public_key_hex)
                .context("Decoding x25519_pub from manifest")?
                .try_into()
                .map_err(|_| anyhow::anyhow!("X25519 pub must be 32 bytes"))?;

            // CA Ed25519 verifying key — same hard-fail rule as `device create`.
            let ca_ed25519_pub: [u8; 32] = if ca_ed25519_pub_hex.is_empty() {
                if !allow_placeholder_ca_pub {
                    bail!(
                        "CA Ed25519 pubkey not provided to `blob pack`; pass \
                         --ca-ed25519-pub-hex or --allow-placeholder-ca-pub for dev only"
                    );
                }
                eprintln!(
                    "  [WARN] writing all-zero CA Ed25519 pubkey into packed blob \
                     (--allow-placeholder-ca-pub set). Update via a separate step \
                     before flashing to production devices."
                );
                [0u8; 32]
            } else {
                let bytes = hex::decode(&ca_ed25519_pub_hex)
                    .context("Decoding --ca-ed25519-pub-hex")?;
                let arr: [u8; 32] = bytes
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("Ed25519 pub key must be 32 bytes"))?;
                if arr.iter().all(|&b| b == 0) && !allow_placeholder_ca_pub {
                    bail!(
                        "explicit all-zero CA Ed25519 pubkey is rejected; pass \
                         --allow-placeholder-ca-pub for dev only"
                    );
                }
                arr
            };

            let identity = device::DeviceIdentity {
                device_id: m.device.id.clone(),
                x25519_priv: x25519_priv_bytes,
                x25519_pub,
                aes_device_key: aes_key_bytes,
            };
            let blob = device::pack_identity_blob(
                &identity,
                &m.identity.certificate_pem,
                &m.update_channel.server,
                m.update_channel.port,
                m.update_channel.poll_interval_secs,
                &ca_ed25519_pub,
            )?;
            write_file(&output, &blob, 0o444)?;
            println!("Blob written to {}", output.display());
        }
    }
    Ok(())
}

// ── Utilities ─────────────────────────────────────────────────────────────────

/// Write a file, setting the given Unix permission bits.
fn write_file(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    fs::write(path, data)
        .with_context(|| format!("Writing {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .with_context(|| format!("Setting permissions on {}", path.display()))?;
    Ok(())
}

/// Write a file with `0600` permissions for private key / secret material.
///
/// Uses `OpenOptions::create_new(true).mode(0o600)` so the permissions are
/// applied **at file-creation time** in a single syscall — closing the TOCTOU
/// window where `fs::write` followed by `set_permissions` would briefly leave
/// the file with the umask-derived (often world-readable) mode.
///
/// `create_new(true)` also refuses to clobber an existing key file: callers
/// must remove the previous key explicitly, preventing accidental overwrites
/// of in-use private keys.
fn write_file_secret(path: &Path, data: &[u8]) -> Result<()> {
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    // If a stale file from a prior run exists, surface that instead of
    // silently overwriting key material.
    if path.exists() {
        bail!(
            "refusing to overwrite existing secret file {} (delete it first if intentional)",
            path.display()
        );
    }

    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("Creating secret file {}", path.display()))?;
    f.write_all(data)
        .with_context(|| format!("Writing secret file {}", path.display()))?;
    f.sync_all()
        .with_context(|| format!("fsync of {}", path.display()))?;
    Ok(())
}

/// Append a single JSON line to the cert-issuance audit log at `path`.
///
/// Format: one JSON object per line (JSONL).  The file is created on first
/// use with mode 0640 and only ever appended to — operators tail it for a
/// chronological record of every CA / device cert ever signed.  Combined with
/// the SHA-256 fingerprints embedded in each entry, a regulator can
/// independently verify which devices were issued from a given CA.
fn append_issuance_log(path: &Path, entry: &serde_json::Value) -> Result<()> {
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    // First-time create needs mode bits; subsequent appends inherit perms.
    let mut f = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o640)
        .open(path)
        .with_context(|| format!("Opening issuance log {}", path.display()))?;
    writeln!(f, "{entry}")
        .with_context(|| format!("Writing issuance log {}", path.display()))?;
    f.sync_all()
        .with_context(|| format!("fsync issuance log {}", path.display()))?;
    Ok(())
}

/// Parse a `key=value` tag argument.
fn parse_kv(s: &str) -> Result<(String, String), String> {
    let mut parts = s.splitn(2, '=');
    let k = parts.next().ok_or("empty tag")?;
    let v = parts.next().ok_or("tag missing '='")?;
    Ok((k.to_owned(), v.to_owned()))
}

/// Return a UTC timestamp string suitable for manifest `created_at`.
fn chrono_utc_now() -> String {
    // We use `time` crate (already a dep via rcgen) to avoid adding chrono.
    use time::format_description::well_known::Rfc3339;
    time::OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}
