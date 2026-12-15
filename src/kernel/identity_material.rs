//! Parsers and signing helpers for the provisioned device identity: the TLS
//! server key + certificate (branding `tls_key_pem` / `tls_cert_pem`) and the
//! SSH host key (branding `ssh_host_key`).
//!
//! KEYS-2 (2026-09-29 gap review [security-crypto-trust-03/04/v01]): build.rs
//! embedded those branding files but nothing parsed them, so the TLS server
//! fell back to a synthetic certificate carrying trusted-key slot 0xD604 (the
//! same bytes it signed `CertificateVerify` with) and sshd generated a fresh
//! host key on every boot.  This module is the parsing half of the fix;
//! `device_identity.rs` and sshd.rs consume it.
//!
//! Leaf module by design (core + alloc + `RustCrypto` + the leaf TLS helpers
//! `x509_spki` / `tls_cv_verify`) so `tests/kernel_unit_tests.rs` #[path]-mounts it
//! and drives it with real Ed25519 / P-256 key material.  Nothing here reads
//! the filesystem, touches MMIO or kernel globals.
//!
//! PEM armor lines are assembled at runtime from ARMOR_* + label, so this file
//! never contains a literal private-key armor line (the detect-private-key
//! pre-commit hook and the gitleaks `private-key` rule match those).
//!
//! Controls: IEC 81001-5-1 §5.4.5 (key management), SOC 2 CC6.1,
//! HIPAA §164.312(e)(1) (the identity every TLS listener presents).

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec::Vec;
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use crate::kernel::tls_cv_verify::{
    build_signed_content, CvPubKey, CONTEXT_CLIENT, CONTEXT_SERVER, SIG_SCHEME_ECDSA_P256_SHA256,
    SIG_SCHEME_ED25519, SIG_SCHEME_MLDSA65,
};
use crate::kernel::x509_spki::{parse_ed25519_spki, parse_mldsa65_spki, parse_p256_spki};

pub const LABEL_PKCS8: &[u8] = b"PRIVATE KEY";
pub const LABEL_SEC1_EC: &[u8] = b"EC PRIVATE KEY";
pub const LABEL_PKCS8_ENCRYPTED: &[u8] = b"ENCRYPTED PRIVATE KEY";
pub const LABEL_OPENSSH: &[u8] = b"OPENSSH PRIVATE KEY";
pub const LABEL_CERTIFICATE: &[u8] = b"CERTIFICATE";

const ARMOR_BEGIN: &[u8] = b"-----BEGIN ";
const ARMOR_END: &[u8] = b"-----END ";
const ARMOR_TAIL: &[u8] = b"-----";
/// RFC 1421 header OpenSSL writes into legacy password-protected PEM.
const LEGACY_ENCRYPTED_HEADER: &[u8] = b"Proc-Type: 4,ENCRYPTED";

const TAG_INTEGER: u8 = 0x02;
const TAG_BIT_STRING: u8 = 0x03;
const TAG_OCTET_STRING: u8 = 0x04;
const TAG_SEQUENCE: u8 = 0x30;
const TAG_CTX0: u8 = 0xA0;
const TAG_CTX1: u8 = 0xA1;
const TAG_CTX0_PRIMITIVE: u8 = 0x80;

/// `AlgorithmIdentifier` contents for id-Ed25519 (RFC 8410 §3: OID, no params).
const ALG_ED25519: &[u8] = &[0x06, 0x03, 0x2B, 0x65, 0x70];
/// `AlgorithmIdentifier` contents for id-ML-DSA-65 (RFC 9881, no params).
const ALG_MLDSA65: &[u8] = &[
    0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x12,
];
/// `AlgorithmIdentifier` contents for id-ecPublicKey + secp256r1 (RFC 5480 §2.1.1).
const ALG_EC_P256: &[u8] = &[
    0x06, 0x07, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01, 0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D,
    0x03, 0x01, 0x07,
];
const OID_SECP256R1: &[u8] = &[0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
const OPENSSH_MAGIC: &[u8] = b"openssh-key-v1\0";
const SSH_ED25519: &[u8] = b"ssh-ed25519";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityError {
    /// No armor block with the expected label.
    NoPem,
    /// Password-protected key (PKCS#8 `EncryptedPrivateKeyInfo`, legacy
    /// Proc-Type PEM, or an OpenSSH key with a cipher).  Unattended boot
    /// cannot prompt for a passphrase, so these are refused, never guessed.
    Encrypted,
    /// DER / OpenSSH structure violation.
    Malformed,
    /// Well-formed key of an algorithm the TLS server cannot sign with.
    UnsupportedAlgorithm,
    /// Scalar outside the curve order / not a usable key.
    InvalidKey,
    /// The file's embedded public key disagrees with its private key.
    PublicKeyMismatch,
}

impl IdentityError {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoPem => "no-pem-block",
            Self::Encrypted => "encrypted-key-refused",
            Self::Malformed => "malformed",
            Self::UnsupportedAlgorithm => "unsupported-algorithm",
            Self::InvalidKey => "invalid-key",
            Self::PublicKeyMismatch => "public-key-mismatch",
        }
    }
}

/// A private signing key for the TLS server identity.  Zeroized on drop.
pub enum IdentityKey {
    Ed25519 { seed: [u8; 32] },
    P256 { scalar: [u8; 32] },
    MlDsa65 { seed: [u8; 32] },
}

impl Drop for IdentityKey {
    fn drop(&mut self) {
        match self {
            IdentityKey::Ed25519 { seed } | IdentityKey::P256 { scalar: seed } => seed.zeroize(),
            IdentityKey::MlDsa65 { seed } => seed.zeroize(),
        }
    }
}

impl IdentityKey {
    /// RFC 8446 §4.2.3 `SignatureScheme` this key signs `CertificateVerify` with.
    pub fn scheme(&self) -> [u8; 2] {
        match self {
            IdentityKey::Ed25519 { .. } => SIG_SCHEME_ED25519,
            IdentityKey::P256 { .. } => SIG_SCHEME_ECDSA_P256_SHA256,
            IdentityKey::MlDsa65 { .. } => SIG_SCHEME_MLDSA65,
        }
    }

    /// Public half, in the same representation the TLS verifiers use.
    pub fn public_key(&self) -> Option<CvPubKey> {
        match self {
            IdentityKey::Ed25519 { seed } => Some(CvPubKey::Ed25519(
                ed25519_dalek::SigningKey::from_bytes(seed)
                    .verifying_key()
                    .to_bytes(),
            )),
            IdentityKey::P256 { scalar } => {
                let sk = p256::ecdsa::SigningKey::from_slice(scalar).ok()?;
                let point = p256::elliptic_curve::sec1::ToSec1Point::to_sec1_point(
                    sk.verifying_key().as_affine(),
                    false,
                );
                let bytes = point.as_bytes();
                if bytes.len() != 65 {
                    return None;
                }
                let mut out = [0u8; 65];
                out.copy_from_slice(bytes);
                Some(CvPubKey::P256(out))
            }
            IdentityKey::MlDsa65 { seed } => Some(CvPubKey::MlDsa65(
                crate::kernel::pqc_sig::public_mldsa65(seed),
            )),
        }
    }
}

/// Human label for a `SignatureScheme` (boot / CLI output only).
pub fn scheme_label(scheme: [u8; 2]) -> &'static str {
    if scheme == SIG_SCHEME_ED25519 {
        "ed25519"
    } else if scheme == SIG_SCHEME_ECDSA_P256_SHA256 {
        "ecdsa_secp256r1_sha256"
    } else if scheme == SIG_SCHEME_MLDSA65 {
        "mldsa65"
    } else {
        "unknown"
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn armor(prefix: &[u8], label: &[u8]) -> Vec<u8> {
    let mut line = Vec::with_capacity(prefix.len() + label.len() + ARMOR_TAIL.len());
    line.extend_from_slice(prefix);
    line.extend_from_slice(label);
    line.extend_from_slice(ARMOR_TAIL);
    line
}

/// Decode the first PEM block with exactly `label`.  Returns `None` when
/// the block is absent, malformed, or carries legacy encryption headers.
pub fn pem_decode(pem: &[u8], label: &[u8]) -> Option<Vec<u8>> {
    let begin = armor(ARMOR_BEGIN, label);
    let end = armor(ARMOR_END, label);
    let start = find(pem, &begin)? + begin.len();
    let stop = start + find(&pem[start..], &end)?;
    let body = &pem[start..stop];
    if find(body, LEGACY_ENCRYPTED_HEADER).is_some() {
        return None;
    }
    base64_decode(body)
}

/// RFC 4648 standard-alphabet base64 decoder; whitespace ignored, padding
/// only at the end, total quanta must be complete.
pub fn base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let mut pad = 0usize;
    let mut seen = 0usize;
    for &c in input {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                pad += 1;
                seen += 1;
                continue;
            }
            b' ' | b'\r' | b'\n' | b'\t' => continue,
            _ => return None,
        };
        if pad > 0 {
            return None;
        }
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        seen += 1;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1u32 << bits) - 1;
        }
    }
    if !seen.is_multiple_of(4) || pad > 2 {
        return None;
    }
    Some(out)
}

/// Base64 without padding (OpenSSH fingerprint convention).
pub fn base64_encode_nopad(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() * 4).div_ceil(3));
    for chunk in data.chunks(3) {
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        let n = (u32::from(chunk[0]) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(T[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(T[n as usize & 63] as char);
        }
    }
    out
}

/// One DER TLV: (tag, contents, rest).  Short form and minimal 1-/2-byte
/// long form only — identity files are small and DER forbids anything else.
fn read_tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    if input.len() < 2 {
        return None;
    }
    let tag = input[0];
    let first = input[1];
    let (len, header): (usize, usize) = if first < 0x80 {
        (first as usize, 2)
    } else if first == 0x81 {
        let l = *input.get(2)? as usize;
        if l < 0x80 {
            return None;
        }
        (l, 3)
    } else if first == 0x82 {
        let l = ((*input.get(2)? as usize) << 8) | *input.get(3)? as usize;
        if l < 0x100 {
            return None;
        }
        (l, 4)
    } else {
        return None;
    };
    let end = header.checked_add(len)?;
    if end > input.len() {
        return None;
    }
    Some((tag, &input[header..end], &input[end..]))
}

/// PKCS#8 `PrivateKeyInfo` / `OneAsymmetricKey` (RFC 5208, RFC 5958) holding an
/// Ed25519 (RFC 8410) or P-256 (RFC 5915 inside) private key.
pub fn parse_pkcs8(der: &[u8]) -> Result<IdentityKey, IdentityError> {
    use IdentityError::{Malformed, UnsupportedAlgorithm};
    let (tag, body, rest) = read_tlv(der).ok_or(Malformed)?;
    if tag != TAG_SEQUENCE || !rest.is_empty() {
        return Err(Malformed);
    }
    let (tag, version, body) = read_tlv(body).ok_or(Malformed)?;
    if tag != TAG_INTEGER || !matches!(version, [0x00 | 0x01]) {
        return Err(Malformed);
    }
    let (tag, alg, body) = read_tlv(body).ok_or(Malformed)?;
    if tag != TAG_SEQUENCE {
        return Err(Malformed);
    }
    // Trailing [0] attributes / [1] publicKey (v2) are allowed and ignored;
    // the public key is re-derived from the private key instead.
    let (tag, private_key, _optional) = read_tlv(body).ok_or(Malformed)?;
    if tag != TAG_OCTET_STRING {
        return Err(Malformed);
    }
    if alg == ALG_ED25519 {
        let (tag, seed_bytes, rest) = read_tlv(private_key).ok_or(Malformed)?;
        if tag != TAG_OCTET_STRING || seed_bytes.len() != 32 || !rest.is_empty() {
            return Err(Malformed);
        }
        let mut seed = [0u8; 32];
        seed.copy_from_slice(seed_bytes);
        let key = IdentityKey::Ed25519 { seed };
        seed.zeroize();
        Ok(key)
    } else if alg == ALG_MLDSA65 {
        let (tag, seed_bytes, rest) = read_tlv(private_key).ok_or(Malformed)?;
        // RFC 9881 permits a direct [0] seed and OpenSSL 4's sequence form
        // (seed || expandedKey). Only the seed is needed; expanded private
        // material is intentionally ignored and the public key is re-derived.
        let (tag, seed_bytes) = if tag == TAG_SEQUENCE {
            let (inner_tag, inner_seed, expanded) = read_tlv(seed_bytes).ok_or(Malformed)?;
            if !expanded.is_empty() {
                let (expanded_tag, _, trailing) = read_tlv(expanded).ok_or(Malformed)?;
                if expanded_tag != TAG_OCTET_STRING || !trailing.is_empty() {
                    return Err(Malformed);
                }
            }
            (inner_tag, inner_seed)
        } else {
            if !rest.is_empty() {
                return Err(Malformed);
            }
            (tag, seed_bytes)
        };
        if !matches!(tag, TAG_OCTET_STRING | TAG_CTX0_PRIMITIVE) || seed_bytes.len() != 32 {
            return Err(Malformed);
        }
        let mut seed = [0u8; 32];
        seed.copy_from_slice(seed_bytes);
        let key = IdentityKey::MlDsa65 { seed };
        seed.zeroize();
        Ok(key)
    } else if alg == ALG_EC_P256 {
        parse_sec1(private_key)
    } else {
        Err(UnsupportedAlgorithm)
    }
}

/// SEC1 `ECPrivateKey` (RFC 5915) for P-256.  An embedded public key, when
/// present, must equal the one derived from the scalar.
pub fn parse_sec1(der: &[u8]) -> Result<IdentityKey, IdentityError> {
    use IdentityError::{InvalidKey, Malformed, PublicKeyMismatch, UnsupportedAlgorithm};
    let (tag, body, rest) = read_tlv(der).ok_or(Malformed)?;
    if tag != TAG_SEQUENCE || !rest.is_empty() {
        return Err(Malformed);
    }
    let (tag, version, body) = read_tlv(body).ok_or(Malformed)?;
    if tag != TAG_INTEGER || !matches!(version, [0x01]) {
        return Err(Malformed);
    }
    let (tag, private_octets, mut body) = read_tlv(body).ok_or(Malformed)?;
    if tag != TAG_OCTET_STRING || private_octets.len() != 32 {
        return Err(Malformed);
    }
    let mut embedded_public: Option<&[u8]> = None;
    while !body.is_empty() {
        let (tag, value, rest) = read_tlv(body).ok_or(Malformed)?;
        match tag {
            TAG_CTX0 => {
                if value != OID_SECP256R1 {
                    return Err(UnsupportedAlgorithm);
                }
            }
            TAG_CTX1 => {
                let (bit_tag, bits, bit_rest) = read_tlv(value).ok_or(Malformed)?;
                if bit_tag != TAG_BIT_STRING
                    || !bit_rest.is_empty()
                    || bits.len() != 66
                    || bits[0] != 0
                {
                    return Err(Malformed);
                }
                embedded_public = Some(&bits[1..]);
            }
            _ => return Err(Malformed),
        }
        body = rest;
    }
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(private_octets);
    let key = IdentityKey::P256 { scalar };
    scalar.zeroize();
    let Some(CvPubKey::P256(derived)) = key.public_key() else {
        return Err(InvalidKey);
    };
    if let Some(public) = embedded_public {
        if public != &derived[..] {
            return Err(PublicKeyMismatch);
        }
    }
    Ok(key)
}

/// Parse the branding `tls_key_pem` file: PKCS#8 (Ed25519 or P-256) or SEC1
/// P-256.  Encrypted keys are refused explicitly.
pub fn parse_tls_key_pem(pem: &[u8]) -> Result<IdentityKey, IdentityError> {
    if let Some(mut der) = pem_decode(pem, LABEL_PKCS8) {
        let parsed = parse_pkcs8(&der);
        der.zeroize();
        return parsed;
    }
    if let Some(mut der) = pem_decode(pem, LABEL_SEC1_EC) {
        let parsed = parse_sec1(&der);
        der.zeroize();
        return parsed;
    }
    if pem_decode(pem, LABEL_PKCS8_ENCRYPTED).is_some()
        || find(pem, LEGACY_ENCRYPTED_HEADER).is_some()
    {
        return Err(IdentityError::Encrypted);
    }
    Err(IdentityError::NoPem)
}

/// True when the certificate's `SubjectPublicKeyInfo` is exactly `key`'s
/// public key — the invariant that makes a served certificate honest.
pub fn cert_matches_key(cert_der: &[u8], key: &IdentityKey) -> bool {
    match key.public_key() {
        Some(CvPubKey::Ed25519(pk)) => parse_ed25519_spki(cert_der) == Some(pk),
        Some(CvPubKey::P256(pk)) => parse_p256_spki(cert_der).is_some_and(|c| c == pk),
        Some(CvPubKey::MlDsa65(pk)) => parse_mldsa65_spki(cert_der) == Some(pk),
        None => false,
    }
}

/// Server `CertificateVerify` signature (RFC 8446 §4.4.3) over `transcript`.
/// Ed25519 → 64-byte signature (0x0807); P-256 → DER ECDSA (0x0403,
/// RFC 6979 deterministic nonce, so no RNG dependency at handshake time).
pub fn sign_cert_verify(key: &IdentityKey, transcript: &[u8; 32]) -> Option<([u8; 2], Vec<u8>)> {
    sign_cert_verify_with_context(key, CONTEXT_SERVER, transcript)
}

/// Client `CertificateVerify` signature (RFC 8446 §4.4.3, context string
/// `TLS 1.3, client CertificateVerify`) over `transcript` — the outbound
/// client answering a `CertificateRequest` (Plan D Task 1, 2026-11-26).  The
/// context differs from the server one so a signature made for one role can
/// never be replayed in the other; same key, same schemes.
pub fn sign_client_cert_verify(
    key: &IdentityKey,
    transcript: &[u8; 32],
) -> Option<([u8; 2], Vec<u8>)> {
    sign_cert_verify_with_context(key, CONTEXT_CLIENT, transcript)
}

fn sign_cert_verify_with_context(
    key: &IdentityKey,
    context: &[u8],
    transcript: &[u8; 32],
) -> Option<([u8; 2], Vec<u8>)> {
    let signed = build_signed_content(context, transcript);
    match key {
        IdentityKey::Ed25519 { seed } => {
            use ed25519_dalek::Signer;
            let sk = ed25519_dalek::SigningKey::from_bytes(seed);
            Some((SIG_SCHEME_ED25519, sk.sign(&signed).to_bytes().to_vec()))
        }
        IdentityKey::P256 { scalar } => {
            use p256::ecdsa::signature::Signer;
            let sk = p256::ecdsa::SigningKey::from_slice(scalar).ok()?;
            let sig: p256::ecdsa::Signature = sk.sign(&signed);
            Some((
                SIG_SCHEME_ECDSA_P256_SHA256,
                sig.to_der().as_bytes().to_vec(),
            ))
        }
        IdentityKey::MlDsa65 { seed } => Some((
            SIG_SCHEME_MLDSA65,
            crate::kernel::pqc_sig::sign_mldsa65(seed, &signed).to_vec(),
        )),
    }
}

struct SshReader<'a> {
    buf: &'a [u8],
}

impl<'a> SshReader<'a> {
    fn u32(&mut self) -> Result<u32, IdentityError> {
        if self.buf.len() < 4 {
            return Err(IdentityError::Malformed);
        }
        let v = u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]);
        self.buf = &self.buf[4..];
        Ok(v)
    }

    fn string(&mut self) -> Result<&'a [u8], IdentityError> {
        let len = self.u32()? as usize;
        if self.buf.len() < len {
            return Err(IdentityError::Malformed);
        }
        let (s, rest) = self.buf.split_at(len);
        self.buf = rest;
        Ok(s)
    }
}

/// Parse an unencrypted OpenSSH-format Ed25519 private key (the format
/// `ssh-keygen -t ed25519 -N ""` writes; PROTOCOL.key) and return its seed.
pub fn parse_openssh_ed25519(pem: &[u8]) -> Result<[u8; 32], IdentityError> {
    let mut blob = pem_decode(pem, LABEL_OPENSSH).ok_or(IdentityError::NoPem)?;
    let parsed = parse_openssh_blob(&blob);
    blob.zeroize();
    parsed
}

fn parse_openssh_blob(b: &[u8]) -> Result<[u8; 32], IdentityError> {
    use IdentityError::{Encrypted, Malformed, PublicKeyMismatch, UnsupportedAlgorithm};
    if !b.starts_with(OPENSSH_MAGIC) {
        return Err(Malformed);
    }
    let mut r = SshReader {
        buf: &b[OPENSSH_MAGIC.len()..],
    };
    let cipher = r.string()?;
    let kdf = r.string()?;
    let _kdf_options = r.string()?;
    if cipher != b"none" || kdf != b"none" {
        return Err(Encrypted);
    }
    if r.u32()? != 1 {
        return Err(Malformed);
    }
    let public_blob = r.string()?;
    let private_section = r.string()?;
    if !r.buf.is_empty() {
        return Err(Malformed);
    }
    let mut p = SshReader { buf: public_blob };
    if p.string()? != SSH_ED25519 {
        return Err(UnsupportedAlgorithm);
    }
    let public = p.string()?;
    if public.len() != 32 {
        return Err(Malformed);
    }
    let mut s = SshReader {
        buf: private_section,
    };
    if s.u32()? != s.u32()? {
        return Err(Malformed);
    }
    if s.string()? != SSH_ED25519 {
        return Err(UnsupportedAlgorithm);
    }
    if s.string()? != public {
        return Err(PublicKeyMismatch);
    }
    let secret = s.string()?;
    if secret.len() != 64 || &secret[32..] != public {
        return Err(PublicKeyMismatch);
    }
    let _comment = s.string()?;
    for (i, &byte) in s.buf.iter().enumerate() {
        if byte as usize != i + 1 {
            return Err(Malformed);
        }
    }
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&secret[..32]);
    let derived = ed25519_dalek::SigningKey::from_bytes(&seed)
        .verifying_key()
        .to_bytes();
    if &derived[..] != public {
        seed.zeroize();
        return Err(PublicKeyMismatch);
    }
    Ok(seed)
}

fn ssh_fingerprint(algorithm: &[u8], pk: &[u8]) -> String {
    let mut blob = Vec::with_capacity(4 + algorithm.len() + 4 + pk.len());
    blob.extend_from_slice(&(algorithm.len() as u32).to_be_bytes());
    blob.extend_from_slice(algorithm);
    blob.extend_from_slice(&(pk.len() as u32).to_be_bytes());
    blob.extend_from_slice(pk);
    let digest = Sha256::digest(&blob);
    let mut out = String::from("SHA256:");
    out.push_str(&base64_encode_nopad(&digest));
    out
}

/// OpenSSH SHA256 fingerprint of an Ed25519 public key
/// (`ssh-keygen -lf` format: "SHA256:" + unpadded base64 of the blob hash).
pub fn ssh_ed25519_fingerprint(pk: &[u8; 32]) -> String {
    ssh_fingerprint(SSH_ED25519, pk)
}

/// SHA256 fingerprint of the SSH `ssh-mldsa-65` public-key blob.
pub fn ssh_mldsa65_fingerprint(pk: &[u8; 1952]) -> String {
    ssh_fingerprint(b"ssh-mldsa-65", pk)
}
