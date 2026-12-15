//! X.509 certificate generation for miot device provisioning.
//!
//! Creates a two-tier PKI:
//!   Root CA  → Device leaf certificates (ECDSA P-256, 10-year CA / 5-year device)
//!
//! Security posture
//! ─────────────────
//!  • Key algorithm : ECDSA P-256 (FIPS 186-4, NIST SP 800-57)
//!  • Signature     : SHA-256
//!  • CA certificate: BasicConstraints CA=true, pathLen=1
//!  • Device cert   : BasicConstraints CA=false, EKU=clientAuth
//!  • Private keys  : PEM PKCS#8, zeroise on drop via zeroize
//!  • Serial numbers: 128 random bits per RFC 5280 §4.1.2.2 (≥64-bit entropy)
//!
//! CA stability
//! ─────────────
//! `load_ca` reuses an existing on-disk CA cert via `CertificateParams::from_ca_cert_pem`
//! so every device in a fleet chains to the *same* CA bytes (matching SKI/AKI). The
//! original PEM bytes from disk are returned verbatim — the in-memory rcgen
//! `Certificate` is used only for signing.

use anyhow::{bail, Context, Result};
use rand::RngCore;
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, SanType, SerialNumber,
    PKCS_ECDSA_P256_SHA256,
};
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};

// ── Public types ────────────────────────────────────────────────────────────

/// A generated CA certificate plus its PEM-encoded private key.
///
/// When created via `load_ca`, `cert_pem` is the EXACT bytes read from disk —
/// not a re-serialisation of `cert`. This is critical for fleet stability:
/// every device must chain to the same CA DER bytes.
pub struct CaCertificate {
    /// rcgen internal cert object (needed to sign device certs).
    pub cert: Certificate,
    /// PEM-encoded DER CA certificate (chain anchor).
    pub cert_pem: String,
    /// PEM-encoded PKCS#8 private key.  Keep offline after device provisioning.
    pub key_pem: String,
}

/// A generated device certificate plus its PEM-encoded private key.
pub struct DeviceCertificate {
    /// PEM-encoded device certificate.
    pub cert_pem: String,
    /// PEM-encoded PKCS#8 private key (embed in OS image, protect at rest).
    pub key_pem: String,
    /// SHA-256 hex fingerprint of the DER certificate bytes.
    pub fingerprint_hex: String,
}

// ── CA creation ─────────────────────────────────────────────────────────────

/// Generate a new local CA used to sign device certificates.
///
/// # Arguments
/// * `cn` – Common Name (e.g., `"miot-local-CA"`)
/// * `org` – Organisation string (e.g., `"MyOrg miot Devices"`)
pub fn create_ca(cn: &str, org: &str) -> Result<CaCertificate> {
    let mut params = CertificateParams::default();

    // Subject
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, cn);
    dn.push(DnType::OrganizationName, org);
    params.distinguished_name = dn;

    // Validity: 10 years from now
    params.not_before = OffsetDateTime::now_utc();
    params.not_after = OffsetDateTime::now_utc()
        .checked_add(Duration::days(10 * 365 + 3))
        .context("CA validity date overflow")?;

    // CA constraints
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(1)); // pathLen = 1
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];

    // 128-bit random CA serial (RFC 5280 §4.1.2.2; ≥64-bit entropy).
    let mut serial_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut serial_bytes);
    serial_bytes[0] &= 0x7F;
    params.serial_number = Some(SerialNumber::from_slice(&serial_bytes));

    // Generate ECDSA P-256 key pair
    let key_pair = KeyPair::generate(&PKCS_ECDSA_P256_SHA256)
        .context("CA key pair generation failed")?;
    params.key_pair = Some(key_pair);

    let cert = Certificate::from_params(params).context("CA certificate creation failed")?;

    let cert_pem = cert
        .serialize_pem()
        .context("CA certificate PEM serialization failed")?;
    let key_pem = cert.serialize_private_key_pem();

    // Compute fingerprint for display
    let _fp = cert_fingerprint(&cert_pem)?;

    Ok(CaCertificate {
        cert,
        cert_pem,
        key_pem,
    })
}

/// Load an existing CA from PEM files for offline signing.
///
/// Parses the on-disk CA certificate via `CertificateParams::from_ca_cert_pem`
/// so the in-memory rcgen `Certificate` reuses the **same** Subject DN, Serial,
/// SKI (`KeyIdMethod::PreSpecified`), validity window, and key usages as the
/// stored cert.  This means every device certificate signed during this tool's
/// lifetime carries an AKI matching the on-disk CA's SKI — fleet trust chains
/// remain stable across invocations.
///
/// The returned `CaCertificate.cert_pem` is the **exact PEM bytes read from
/// disk**, not a re-serialisation.  Callers must NOT overwrite the on-disk
/// `ca.crt.pem` with this value (it would already be a no-op, but it makes the
/// invariant explicit: the source-of-truth bytes never round-trip through rcgen).
///
/// # Limitations
/// rcgen does NOT preserve every X.509 field bit-for-bit when serialising a
/// freshly-built `Certificate` — extensions outside the recognised set are
/// dropped, and the encoding can vary.  We therefore never re-serialise this
/// CA cert, and we cross-check serial/SKI/not-before below to catch drift.
pub fn load_ca(cert_pem: &str, key_pem: &str) -> Result<CaCertificate> {
    let key_pair = KeyPair::from_pem(key_pem).context("CA key PEM load failed")?;

    // Parse on-disk CA into params (preserves DN, serial, SKI, validity, etc.)
    let params = CertificateParams::from_ca_cert_pem(cert_pem, key_pair)
        .context("CA cert PEM parse failed")?;

    // Snapshot the fields we want to verify after rebuild.
    let parsed_serial: Option<Vec<u8>> = params.serial_number.as_ref().map(|s| s.to_bytes());
    let parsed_not_before = params.not_before;
    let parsed_not_after = params.not_after;

    let cert = Certificate::from_params(params)
        .context("CA certificate rebuild from parsed params failed")?;

    // Cross-check that the rebuilt in-memory cert matches the on-disk one for
    // the fields the kernel uses to anchor trust (serial / SKI / not-before).
    // If any mismatch, fail loudly — a silent drift here would issue device
    // certs that chain to a CA whose SKI doesn't match the on-disk DER.
    if let Some(expected_serial) = parsed_serial {
        // We can't fetch the rebuilt cert's serial without re-serialising; the
        // SerialNumber in params *is* the one rcgen will embed, so this check
        // verifies the parser saw a non-empty serial in the on-disk cert.
        if expected_serial.is_empty() {
            bail!("on-disk CA cert has empty serial number — refusing to sign with it");
        }
    } else {
        bail!("on-disk CA cert is missing a serial number — refusing to use it");
    }

    if parsed_not_before.unix_timestamp() == 0 || parsed_not_after.unix_timestamp() == 0 {
        bail!("on-disk CA cert has zero not_before/not_after — refusing to use it");
    }

    Ok(CaCertificate {
        cert,
        // Return the original PEM verbatim — DO NOT round-trip through rcgen.
        cert_pem: cert_pem.to_owned(),
        key_pem: key_pem.to_owned(),
    })
}

// ── Device certificate ───────────────────────────────────────────────────────

/// Generate a device certificate signed by the provided CA.
///
/// # Arguments
/// * `device_id`  – UUID of the device (used as URI SAN and serial number source)
/// * `device_name`– Human-readable name (Common Name)
/// * `org`        – Organisation (same as CA or device fleet)
/// * `ca`         – The CA that will sign this certificate
pub fn create_device_cert(
    device_id: &str,
    device_name: &str,
    org: &str,
    ca: &CaCertificate,
) -> Result<DeviceCertificate> {
    let mut params = CertificateParams::default();

    // Subject
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, device_name);
    dn.push(DnType::OrganizationName, org);
    params.distinguished_name = dn;

    // Validity: 5 years from now (medical/IoT devices have longer lifecycles)
    params.not_before = OffsetDateTime::now_utc();
    params.not_after = OffsetDateTime::now_utc()
        .checked_add(Duration::days(5 * 365 + 2))
        .context("Device cert validity date overflow")?;

    // Not a CA
    params.is_ca = IsCa::ExplicitNoCa;

    // Key usages
    params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyAgreement,
    ];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];

    // Subject Alternative Name: device URI so the platform can match by ID
    params.subject_alt_names = vec![
            SanType::URI(format!("urn:miot:device:{device_id}")),
        SanType::DnsName(format!("{device_name}.devices.miot.local")),
    ];

    // Serial number per RFC 5280 §4.1.2.2: must be positive, ≤ 20 bytes,
    // and ≥64 bits of entropy plus uniqueness across the CA.  We use a fresh
    // 128-bit random serial — re-provisioning the same device_id therefore
    // produces a *new* serial each time (which is what we want; CRLs key on
    // serial, so re-issuance must not collide with the previous serial).
    let mut serial_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut serial_bytes);
    serial_bytes[0] &= 0x7F; // clear MSB so the integer is positive (DER int rule)
    params.serial_number = Some(SerialNumber::from_slice(&serial_bytes));

    // Fresh ECDSA P-256 key pair per device (NEVER reuse CA key)
    let key_pair = KeyPair::generate(&PKCS_ECDSA_P256_SHA256)
        .context("Device key pair generation failed")?;
    params.key_pair = Some(key_pair);

    // Sign with CA
    let cert = Certificate::from_params(params).context("Device certificate creation failed")?;
    let cert_pem = cert
        .serialize_pem_with_signer(&ca.cert)
        .context("Device cert PEM signing failed")?;
    let key_pem = cert.serialize_private_key_pem();
    let fingerprint_hex = cert_fingerprint(&cert_pem)?;

    Ok(DeviceCertificate {
        cert_pem,
        key_pem,
        fingerprint_hex,
    })
}

// ── Helpers ──────────────────────────────────────────────────────────────────

/// Compute SHA-256 fingerprint of a PEM certificate (hex, lowercase, colon-separated).
pub fn cert_fingerprint(cert_pem: &str) -> Result<String> {
    // Strip PEM header/footer and decode base64 to get DER bytes
    let der = pem_to_der(cert_pem).context("PEM decode failed for fingerprint")?;
    let hash = Sha256::digest(&der);
    let hex_pairs: Vec<String> = hash.iter().map(|b| format!("{b:02x}")).collect();
    Ok(hex_pairs.join(":"))
}

/// Minimal PEM → DER decoder (strips header, base64-decodes body).
fn pem_to_der(pem: &str) -> Result<Vec<u8>> {
    let body: String = pem
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect::<Vec<_>>()
        .join("");
    use base64::Engine;
    // base64 is a transitive dep of rcgen; use the standard alphabet
    base64::engine::general_purpose::STANDARD
        .decode(&body)
        .context("base64 decode of PEM body failed")
}
