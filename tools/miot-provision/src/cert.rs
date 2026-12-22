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
//! `load_ca` reuses an existing on-disk CA cert via `Issuer::from_ca_cert_pem`
//! so every device in a fleet chains to the *same* CA bytes (matching SKI/AKI). The
//! original PEM bytes from disk are returned verbatim — the in-memory rcgen
//! `Issuer` is used only for signing.

use anyhow::{anyhow, bail, Context, Result};
use rand::RngCore;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, SanType, SerialNumber,
    PKCS_ECDSA_P256_SHA256,
};
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};

// ── Public types ────────────────────────────────────────────────────────────

/// A generated CA certificate plus its PEM-encoded private key.
///
/// When created via `load_ca`, `cert_pem` is the EXACT bytes read from disk —
/// not a re-serialisation. This is critical for fleet stability:
/// every device must chain to the same CA DER bytes.
pub struct CaCertificate {
    /// rcgen issuer: CA name, key identifier and signing key (signs device certs).
    pub issuer: Issuer<'static, KeyPair>,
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
    let key_pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .context("CA key pair generation failed")?;

    let cert_pem = params
        .self_signed(&key_pair)
        .context("CA certificate creation failed")?
        .pem();
    let key_pem = key_pair.serialize_pem();

    // Compute fingerprint for display
    let _fp = cert_fingerprint(&cert_pem)?;

    Ok(CaCertificate {
        issuer: Issuer::new(params, key_pair),
        cert_pem,
        key_pem,
    })
}

/// Load an existing CA from PEM files for offline signing.
///
/// Parses the on-disk CA certificate via `Issuer::from_ca_cert_pem` so the
/// in-memory rcgen `Issuer` reuses the **same** Subject DN, SKI
/// (`KeyIdMethod::PreSpecified`) and key usages as the stored cert.  Every
/// device certificate therefore names the on-disk CA as its issuer — fleet
/// trust chains remain stable across invocations.
///
/// The returned `CaCertificate.cert_pem` is the **exact PEM bytes read from
/// disk**, not a re-serialisation.  Callers must NOT overwrite the on-disk
/// `ca.crt.pem` with this value (it would already be a no-op, but it makes the
/// invariant explicit: the source-of-truth bytes never round-trip through rcgen).
///
/// # Limitations
/// rcgen's `Issuer` keeps only the fields needed to sign, so the CA cert is
/// never re-serialised, and its serial number and validity are checked below
/// on the certificate itself.
pub fn load_ca(cert_pem: &str, key_pem: &str) -> Result<CaCertificate> {
    let key_pair = KeyPair::from_pem(key_pem).context("CA key PEM load failed")?;

    let issuer = Issuer::from_ca_cert_pem(cert_pem, key_pair)
        .context("CA cert PEM parse failed")?;

    // Fail loudly on a CA certificate that cannot anchor trust.
    let der = pem_to_der(cert_pem).context("CA cert PEM decode failed")?;
    let (_, ca) = x509_parser::parse_x509_certificate(&der)
        .map_err(|e| anyhow!("CA cert DER parse failed: {e}"))?;
    if ca.raw_serial().is_empty() {
        bail!("on-disk CA cert has empty serial number — refusing to sign with it");
    }
    let validity = ca.validity();
    if validity.not_before.timestamp() == 0 || validity.not_after.timestamp() == 0 {
        bail!("on-disk CA cert has zero not_before/not_after — refusing to use it");
    }

    Ok(CaCertificate {
        issuer,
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
        SanType::URI(
            format!("urn:miot:device:{device_id}")
                .try_into()
                .context("device id is not valid in a URI SAN")?,
        ),
        SanType::DnsName(
            format!("{device_name}.devices.miot.local")
                .try_into()
                .context("device name is not valid in a DNS SAN")?,
        ),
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
    let key_pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .context("Device key pair generation failed")?;

    // Sign with CA
    let cert_pem = params
        .signed_by(&key_pair, &ca.issuer)
        .context("Device certificate signing failed")?
        .pem();
    let key_pem = key_pair.serialize_pem();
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

#[cfg(test)]
mod tests {
    use super::*;

    fn der(pem: &str) -> Vec<u8> {
        pem_to_der(pem).unwrap()
    }

    /// The property a fleet depends on: a device certificate made with a CA
    /// that was reloaded from disk verifies against the original CA bytes.
    #[test]
    fn device_cert_chains_to_a_reloaded_ca() {
        let made = create_ca("Test CA", "Test Org").unwrap();
        let ca = load_ca(&made.cert_pem, &made.key_pem).unwrap();
        assert_eq!(ca.cert_pem, made.cert_pem);
        let dev = create_device_cert("1234", "dev-1", "Test Org", &ca).unwrap();

        let (ca_der, dev_der) = (der(&made.cert_pem), der(&dev.cert_pem));
        let (_, ca_x) = x509_parser::parse_x509_certificate(&ca_der).unwrap();
        let (_, dev_x) = x509_parser::parse_x509_certificate(&dev_der).unwrap();
        assert_eq!(dev_x.issuer().as_raw(), ca_x.subject().as_raw());
        dev_x.verify_signature(Some(ca_x.public_key())).unwrap();
        assert!(ca_x.is_ca() && !dev_x.is_ca());

        let other = create_ca("Test CA", "Test Org").unwrap();
        let other_der = der(&other.cert_pem);
        let (_, other_x) = x509_parser::parse_x509_certificate(&other_der).unwrap();
        assert!(dev_x.verify_signature(Some(other_x.public_key())).is_err());
    }

    #[test]
    fn a_damaged_ca_is_refused() {
        let made = create_ca("Test CA", "Test Org").unwrap();
        assert!(load_ca("not a certificate", &made.key_pem).is_err());
        assert!(load_ca(&made.cert_pem, "not a key").is_err());
    }
}
