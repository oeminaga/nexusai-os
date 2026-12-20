//! X.509 server certificate chain validation for the outbound TLS client
//! (2026-12-06).
//!
//! Until this module the outbound client had exactly one way to authenticate
//! a server: the SHA-256 of the leaf certificate had to equal an operator pin
//! (`server_pin.rs`).  A host with no leaf pin was either refused (strict
//! mode) or accepted with no check at all (permissive mode).  Nothing walked
//! the chain, compared the host name, or looked at a validity date.
//!
//! This is the missing path validation (RFC 5280 §6, the subset a TLS client
//! needs), written as a pure leaf: no kernel state, no allocation, the clock
//! and the trust decision are arguments.  The caller supplies
//!
//! * the certificates exactly as the server sent them (leaf first),
//! * the host name the client asked for (SNI),
//! * the current Unix time,
//! * whether classical signature algorithms are acceptable
//!   (`crypto_policy::ALLOW_CLASSICAL`), and
//! * `is_anchor(sha256(cert DER))` — whether the operator trusts that
//!   certificate as an issuing authority for this host.
//!
//! A chain is accepted only when ALL of these hold:
//!
//! 1. the leaf is valid at `now`, names the host in `subjectAltName`
//!    (dNSName or, for an IPv4 literal, iPAddress — the subject CN is never
//!    consulted, RFC 9525 §6.4.4), and its key usage / extended key usage,
//!    when present, allow a TLS server;
//! 2. a path leaf → issuer → … reaches a certificate for which `is_anchor`
//!    is true, where every issuer on the path is a CA (`basicConstraints`
//!    cA), may sign certificates, is valid at `now`, respects every
//!    `pathLenConstraint` above it, and its public key verifies the
//!    signature of the certificate below it;
//! 3. no certificate on the path carries a critical extension this module
//!    does not process;
//! 4. every `nameConstraints` of an issuer on the path holds for every
//!    certificate beneath it (RFC 5280 §4.2.1.10): dNSName and iPAddress
//!    subtrees are enforced against `subjectAltName`; a constraint on a name
//!    form this module cannot compare (directoryName always, any other form
//!    the certificate actually carries) is a refusal, never ignored.
//!
//! The trust anchor is a certificate the server PRESENTS (an intermediate,
//! or the root when the server sends it), identified by fingerprint.  The
//! device still carries no CA bundle: an anchor is an operator decision per
//! host, see `server_pin::ServerPinKind::CaCertSha256`.
//!
//! Signatures: ML-DSA-65 always; with `allow_classical` also Ed25519, ECDSA
//! with a P-256 or P-384 issuer key, RSASSA-PKCS1-v1_5 and RSASSA-PSS
//! (rsaEncryption keys of 2048..=4096 bits), SHA-256 / 384 / 512.
//!
//! Not implemented, by design or for now — each is a refusal, not a gap:
//! revocation (no CRL / OCSP; revoke by removing the anchor or pin),
//! directoryName name constraints, policy processing, P-521 and
//! id-RSASSA-PSS issuer keys (`unsupported-algorithm`).
//!
//! Frameworks: NIST SP 800-52 Rev. 2 §4.5 (server certificate validation),
//! HIPAA §164.312(e)(1), IEC 62443-4-2 CR 1.9 / CR 4.1, IEC 81001-5-1 §5.
//! Host tests: `tests/x509_chain_tests.rs` (OpenSSL-minted fixtures).

#![forbid(unsafe_code)]

use sha2::{Digest, Sha256, Sha384};

/// Most certificates read from one Certificate message.  Public servers send
/// 2–4; anything past this bound is refused before any signature work.
pub const MAX_CHAIN_CERTS: usize = 8;
/// Largest certificate parsed (an ML-DSA-65 certificate is ~5.5 KiB).
pub const MAX_CERT_BYTES: usize = 8192;
/// Upper bound on signature verifications for one chain, so a crafted set of
/// same-named certificates cannot buy unbounded public-key work.
pub const MAX_SIG_CHECKS: u32 = 16;

const ML_DSA_65_PUBKEY_BYTES: usize = 1952;
const ML_DSA_65_SIG_BYTES: usize = 3309;
const MIN_RSA_MOD_BITS: usize = 2048;
const MAX_RSA_MOD_BYTES: usize = 512;

// AlgorithmIdentifier CONTENTS (OID TLV + parameters), compared whole so a
// stray parameter is a refusal, not a tolerated variation.
const ALG_ML_DSA_65: &[u8] = &[
    0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x12,
];
const ALG_ED25519: &[u8] = &[0x06, 0x03, 0x2b, 0x65, 0x70];
const ALG_ECDSA_SHA256: &[u8] = &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const ALG_ECDSA_SHA384: &[u8] = &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03];
const ALG_RSA_SHA256: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b, 0x05, 0x00,
];
const ALG_RSA_SHA384: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c, 0x05, 0x00,
];
const ALG_RSA_SHA512: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d, 0x05, 0x00,
];
/// id-RSASSA-PSS (1.2.840.113549.1.1.10), OID TLV; parameters follow.
const ALG_RSA_PSS_OID: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a,
];
/// id-mgf1 (1.2.840.113549.1.1.8), OID contents.
const OID_MGF1: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x08];
/// id-sha256 / id-sha384 / id-sha512 share this prefix; the last octet is
/// 1 / 2 / 3.
const OID_SHA2_PREFIX: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02];
/// SPKI algorithm: id-ecPublicKey + secp256r1.
const SPKI_EC_P256: &[u8] = &[
    0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d,
    0x03, 0x01, 0x07,
];
/// SPKI algorithm: id-ecPublicKey + secp384r1.
const SPKI_EC_P384: &[u8] = &[
    0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x05, 0x2b, 0x81, 0x04, 0x00, 0x22,
];
/// SPKI algorithm: rsaEncryption + NULL.
const SPKI_RSA: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
];

// id-ce extension OIDs (contents only).
const OID_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x0f];
const OID_SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1d, 0x11];
const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
const OID_NAME_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x1e];
const OID_EXT_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
/// id-kp-serverAuth (1.3.6.1.5.5.7.3.1).
const OID_KP_SERVER_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];

/// `KeyUsage` bits, numbered as in RFC 5280 §4.2.1.3 (bit 0 = first bit).
const KU_DIGITAL_SIGNATURE: u16 = 1 << 0;
const KU_KEY_CERT_SIGN: u16 = 1 << 5;

/// Why a chain was refused.  `as_str` values are stable: they are written to
/// the security log and matched by tests.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum ChainError {
    /// The server sent no certificate.
    Empty,
    /// More than [`MAX_CHAIN_CERTS`] certificates.
    TooManyCerts,
    /// The leaf is not a well-formed DER X.509 v3 certificate.
    Malformed,
    /// The leaf carries a critical extension this module does not process.
    UnsupportedCritical,
    /// An issuer's `nameConstraints` restrict a name form this module
    /// cannot compare, or are not well formed.
    NameConstraints,
    /// A name in a certificate is outside its issuer's permitted subtrees
    /// or inside an excluded one.
    NameConstraintViolation,
    /// The host name is not in the leaf's `subjectAltName`.
    HostMismatch,
    /// The leaf, or the only candidate issuer, is not valid yet.
    NotYetValid,
    /// The leaf, or the only candidate issuer, has expired.
    Expired,
    /// The leaf's key usage / extended key usage forbid a TLS server.
    LeafUsage,
    /// A candidate issuer is not a CA, may not sign certificates, or is
    /// restricted to another purpose.
    IssuerNotCa,
    /// A `pathLenConstraint` above the leaf is exceeded.
    PathLen,
    /// A signature on the path uses an algorithm or key this module does
    /// not implement.
    UnsupportedAlgorithm,
    /// A classical signature in a build that accepts ML-DSA-65 only.
    ClassicalRefused,
    /// A candidate issuer's key does not verify the certificate below it.
    BadSignature,
    /// More than [`MAX_SIG_CHECKS`] signature verifications were needed.
    Budget,
    /// No path from the leaf reaches a certificate the operator trusts.
    NoTrustAnchor,
}

impl ChainError {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "chain-empty",
            Self::TooManyCerts => "chain-too-long",
            Self::Malformed => "leaf-malformed",
            Self::UnsupportedCritical => "unsupported-critical-extension",
            Self::NameConstraints => "name-constraints-unsupported",
            Self::NameConstraintViolation => "name-constraint-violation",
            Self::HostMismatch => "host-mismatch",
            Self::NotYetValid => "not-yet-valid",
            Self::Expired => "expired",
            Self::LeafUsage => "leaf-usage",
            Self::IssuerNotCa => "issuer-not-ca",
            Self::PathLen => "path-length",
            Self::UnsupportedAlgorithm => "unsupported-algorithm",
            Self::ClassicalRefused => "classical-signature-refused",
            Self::BadSignature => "bad-signature",
            Self::Budget => "signature-budget",
            Self::NoTrustAnchor => "no-trust-anchor",
        }
    }
}

/// A validated path.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct ChainOk {
    /// SHA-256 of the trusted certificate the path ended at.
    pub anchor: [u8; 32],
    /// Certificates on the path, leaf and anchor included (1 when the leaf
    /// itself is the anchor).
    pub path_certs: u8,
}

// ─── DER ─────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy)]
struct Tlv<'a> {
    tag: u8,
    content: &'a [u8],
    encoded: &'a [u8],
    rest: &'a [u8],
}

/// One definite-length DER TLV: minimal length octets only (X.690 §10.1),
/// single-octet tags only (every tag X.509 uses here).
fn read_tlv(input: &[u8]) -> Option<Tlv<'_>> {
    if input.len() < 2 {
        return None;
    }
    let tag = input[0];
    if tag & 0x1f == 0x1f {
        return None;
    }
    let first = input[1];
    let (content_len, header_len) = if first < 0x80 {
        (usize::from(first), 2usize)
    } else {
        let octets = usize::from(first & 0x7f);
        if octets == 0 || octets > 3 || input.len() < 2 + octets || input[2] == 0 {
            return None;
        }
        let mut length = 0usize;
        for &octet in &input[2..2 + octets] {
            length = (length << 8) | usize::from(octet);
        }
        if length < 0x80 {
            return None;
        }
        (length, 2 + octets)
    };
    let end = header_len.checked_add(content_len)?;
    if end > input.len() {
        return None;
    }
    Some(Tlv {
        tag,
        content: &input[header_len..end],
        encoded: &input[..end],
        rest: &input[end..],
    })
}

fn read_tag(input: &[u8], tag: u8) -> Option<Tlv<'_>> {
    let tlv = read_tlv(input)?;
    (tlv.tag == tag).then_some(tlv)
}

fn decimal(bytes: &[u8]) -> Option<u32> {
    bytes.iter().try_fold(0u32, |value, &byte| {
        byte.is_ascii_digit()
            .then(|| value * 10 + u32::from(byte - b'0'))
    })
}

fn leap_year(year: u32) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn unix_time(year: u32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> Option<u64> {
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || hour >= 24
        || minute >= 60
        || second >= 60
    {
        return None;
    }
    let mut month_days = [31u32, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if leap_year(year) {
        month_days[1] = 29;
    }
    if day == 0 || day > month_days[(month - 1) as usize] {
        return None;
    }
    let before = |y: u32| {
        let p = u64::from(y - 1);
        365 * p + p / 4 - p / 100 + p / 400
    };
    let day_of_year: u32 = month_days[..(month - 1) as usize].iter().sum::<u32>() + day - 1;
    let days = before(year) - before(1970) + u64::from(day_of_year);
    Some(days * 86_400 + u64::from(hour) * 3_600 + u64::from(minute) * 60 + u64::from(second))
}

/// `UTCTime` `YYMMDDHHMMSSZ` or `GeneralizedTime` `YYYYMMDDHHMMSSZ` — the only
/// two forms RFC 5280 §4.1.2.5 allows.
fn parse_time(tlv: Tlv<'_>) -> Option<u64> {
    let c = tlv.content;
    match (tlv.tag, c.len()) {
        (0x17, 13) if c[12] == b'Z' => {
            let short = decimal(&c[0..2])?;
            let year = if short >= 50 {
                1900 + short
            } else {
                2000 + short
            };
            unix_time(
                year,
                decimal(&c[2..4])?,
                decimal(&c[4..6])?,
                decimal(&c[6..8])?,
                decimal(&c[8..10])?,
                decimal(&c[10..12])?,
            )
        }
        (0x18, 15) if c[14] == b'Z' => unix_time(
            decimal(&c[0..4])?,
            decimal(&c[4..6])?,
            decimal(&c[6..8])?,
            decimal(&c[8..10])?,
            decimal(&c[10..12])?,
            decimal(&c[12..14])?,
        ),
        _ => None,
    }
}

// ─── Certificate ─────────────────────────────────────────────────────────────

#[derive(Clone, Copy)]
struct Cert<'a> {
    der: &'a [u8],
    /// `tbsCertificate`, tag and length included — the signed bytes.
    tbs: &'a [u8],
    /// Outer `signatureAlgorithm` contents.
    sig_alg: &'a [u8],
    /// Signature octets (BIT STRING without the unused-bits octet).
    sig: &'a [u8],
    issuer: &'a [u8],
    subject: &'a [u8],
    not_before: u64,
    not_after: u64,
    spki_alg: &'a [u8],
    spki_key: &'a [u8],
    is_ca: bool,
    path_len: Option<u32>,
    key_usage: Option<u16>,
    /// `Some(true)` = EKU present and lists serverAuth.
    eku_server_auth: Option<bool>,
    /// `GeneralNames` contents of `subjectAltName`.
    san: Option<&'a [u8]>,
    /// `NameConstraints` SEQUENCE contents.
    name_constraints: Option<&'a [u8]>,
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum ParseError {
    Malformed,
    UnsupportedCritical,
}

fn bit_string(tlv: Tlv<'_>) -> Option<&[u8]> {
    // Keys and signatures are whole octets: unused-bits must be 0.
    match tlv.content.split_first() {
        Some((0, bits)) if !bits.is_empty() => Some(bits),
        _ => None,
    }
}

fn parse_key_usage(value: &[u8]) -> Option<u16> {
    let bits = read_tag(value, 0x03)?;
    if !bits.rest.is_empty() {
        return None;
    }
    let (&unused, octets) = bits.content.split_first()?;
    if unused > 7 || octets.is_empty() || octets.len() > 2 {
        return None;
    }
    let mut usage = 0u16;
    for bit in 0..octets.len() * 8 {
        if octets[bit / 8] & (0x80 >> (bit % 8)) != 0 {
            usage |= 1u16 << bit;
        }
    }
    Some(usage)
}

fn parse_basic_constraints(value: &[u8]) -> Option<(bool, Option<u32>)> {
    let seq = read_tag(value, 0x30)?;
    if !seq.rest.is_empty() {
        return None;
    }
    let mut fields = seq.content;
    let mut is_ca = false;
    if fields.first() == Some(&0x01) {
        let flag = read_tag(fields, 0x01)?;
        if flag.content.len() != 1 {
            return None;
        }
        is_ca = flag.content[0] != 0;
        fields = flag.rest;
    }
    let mut path_len = None;
    if !fields.is_empty() {
        let int = read_tag(fields, 0x02)?;
        if !int.rest.is_empty() || int.content.is_empty() || int.content[0] & 0x80 != 0 {
            return None;
        }
        // Anything past 3 octets is "no practical limit" for an 8-cert chain.
        let mut n = 0u32;
        for &octet in int.content.iter().take(3) {
            n = (n << 8) | u32::from(octet);
        }
        if int.content.len() > 3 {
            n = u32::MAX;
        }
        path_len = Some(n);
    }
    Some((is_ca, path_len))
}

fn parse_eku(value: &[u8]) -> Option<bool> {
    let seq = read_tag(value, 0x30)?;
    if !seq.rest.is_empty() || seq.content.is_empty() {
        return None;
    }
    let mut remaining = seq.content;
    let mut server_auth = false;
    while !remaining.is_empty() {
        let oid = read_tag(remaining, 0x06)?;
        server_auth |= oid.content == OID_KP_SERVER_AUTH;
        remaining = oid.rest;
    }
    Some(server_auth)
}

fn parse_cert(der: &[u8]) -> Result<Cert<'_>, ParseError> {
    parse_cert_inner(der).unwrap_or(Err(ParseError::Malformed))
}

/// `None` = malformed (so `?` works on every DER step); `Some(Err)` carries
/// the one non-structural refusal.
fn parse_cert_inner(der: &[u8]) -> Option<Result<Cert<'_>, ParseError>> {
    if der.is_empty() || der.len() > MAX_CERT_BYTES {
        return None;
    }
    let certificate = read_tag(der, 0x30)?;
    if !certificate.rest.is_empty() {
        return None;
    }
    let tbs = read_tag(certificate.content, 0x30)?;
    let outer_alg = read_tag(tbs.rest, 0x30)?;
    let signature = read_tag(outer_alg.rest, 0x03)?;
    if !signature.rest.is_empty() {
        return None;
    }
    let sig = bit_string(signature)?;

    // version [0] EXPLICIT INTEGER — v3 (2) only: every check below lives in
    // an extension, and a v1 certificate cannot say it is a CA.
    let version = read_tag(tbs.content, 0xa0)?;
    let version_int = read_tag(version.content, 0x02)?;
    if !version_int.rest.is_empty() || version_int.content != [2] {
        return None;
    }
    let serial = read_tag(version.rest, 0x02)?;
    if serial.content.is_empty() {
        return None;
    }
    let inner_alg = read_tag(serial.rest, 0x30)?;
    // RFC 5280 §4.1.1.2: the signed algorithm must equal the outer one.
    if inner_alg.content != outer_alg.content {
        return None;
    }
    let issuer = read_tag(inner_alg.rest, 0x30)?;
    let validity = read_tag(issuer.rest, 0x30)?;
    let not_before = read_tlv(validity.content)?;
    let not_after = read_tlv(not_before.rest)?;
    if !not_after.rest.is_empty() {
        return None;
    }
    let (not_before, not_after) = (parse_time(not_before)?, parse_time(not_after)?);
    let subject = read_tag(validity.rest, 0x30)?;
    let spki = read_tag(subject.rest, 0x30)?;
    let spki_alg = read_tag(spki.content, 0x30)?;
    let spki_bits = read_tag(spki_alg.rest, 0x03)?;
    if !spki_bits.rest.is_empty() {
        return None;
    }
    let spki_key = bit_string(spki_bits)?;

    let cert = Cert {
        der,
        tbs: tbs.encoded,
        sig_alg: outer_alg.content,
        sig,
        issuer: issuer.encoded,
        subject: subject.encoded,
        not_before,
        not_after,
        spki_alg: spki_alg.content,
        spki_key,
        is_ca: false,
        path_len: None,
        key_usage: None,
        eku_server_auth: None,
        san: None,
        name_constraints: None,
    };

    // issuerUniqueID [1] / subjectUniqueID [2], then extensions [3].
    let mut remaining = spki.rest;
    for unique_id in [0x81u8, 0x82] {
        if remaining.first() == Some(&unique_id) {
            remaining = read_tlv(remaining)?.rest;
        }
    }
    if remaining.is_empty() {
        return Some(Ok(cert));
    }
    let wrapper = read_tag(remaining, 0xa3)?;
    if !wrapper.rest.is_empty() {
        return None;
    }
    parse_extensions(wrapper.content, cert)
}

/// Walk `Extensions` into `cert`.  `None` = malformed.
fn parse_extensions<'a>(
    wrapper: &'a [u8],
    mut cert: Cert<'a>,
) -> Option<Result<Cert<'a>, ParseError>> {
    let extensions = read_tag(wrapper, 0x30)?;
    if !extensions.rest.is_empty() || extensions.content.is_empty() {
        return None;
    }
    let mut seen = [false; 5];
    let mut remaining = extensions.content;
    while !remaining.is_empty() {
        let extension = read_tag(remaining, 0x30)?;
        remaining = extension.rest;
        let oid = read_tag(extension.content, 0x06)?;
        let mut fields = oid.rest;
        let mut critical = false;
        if fields.first() == Some(&0x01) {
            let flag = read_tag(fields, 0x01)?;
            if flag.content.len() != 1 {
                return None;
            }
            critical = flag.content[0] != 0;
            fields = flag.rest;
        }
        let value = read_tag(fields, 0x04)?;
        if !value.rest.is_empty() {
            return None;
        }
        let slot = match oid.content {
            x if x == OID_KEY_USAGE => 0,
            x if x == OID_SUBJECT_ALT_NAME => 1,
            x if x == OID_BASIC_CONSTRAINTS => 2,
            x if x == OID_NAME_CONSTRAINTS => 3,
            x if x == OID_EXT_KEY_USAGE => 4,
            _ => {
                if critical {
                    // RFC 5280 §4.2: an unrecognised critical extension
                    // MUST cause rejection.
                    return Some(Err(ParseError::UnsupportedCritical));
                }
                continue;
            }
        };
        // RFC 5280 §4.2: at most one instance of an extension.
        if core::mem::replace(&mut seen[slot], true) {
            return None;
        }
        match slot {
            0 => cert.key_usage = Some(parse_key_usage(value.content)?),
            1 => {
                let names = read_tag(value.content, 0x30)?;
                if !names.rest.is_empty() {
                    return None;
                }
                cert.san = Some(names.content);
            }
            2 => {
                let (is_ca, path_len) = parse_basic_constraints(value.content)?;
                cert.is_ca = is_ca;
                cert.path_len = path_len;
            }
            3 => {
                let constraints = read_tag(value.content, 0x30)?;
                if !constraints.rest.is_empty() {
                    return None;
                }
                cert.name_constraints = Some(constraints.content);
            }
            _ => cert.eku_server_auth = Some(parse_eku(value.content)?),
        }
    }
    Some(Ok(cert))
}

// ─── Host name ───────────────────────────────────────────────────────────────

fn parse_ipv4(host: &[u8]) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut parts = host.split(|&b| b == b'.');
    for slot in &mut out {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 3 || (part.len() > 1 && part[0] == b'0') {
            return None;
        }
        *slot = u8::try_from(decimal(part)?).ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// RFC 9525 §6.3 DNS-ID comparison: ASCII case-insensitive; a wildcard is
/// honoured only as the complete left-most label, matches exactly one
/// label, and needs at least two labels after it (`*.com` never matches).
fn dns_name_matches(pattern: &[u8], host: &[u8]) -> bool {
    if pattern.is_empty() || host.is_empty() {
        return false;
    }
    if let Some(suffix) = pattern.strip_prefix(b"*.") {
        if suffix.contains(&b'*') || !suffix.contains(&b'.') {
            return false;
        }
        let Some(dot) = host.iter().position(|&b| b == b'.') else {
            return false;
        };
        return dot > 0 && host[dot + 1..].eq_ignore_ascii_case(suffix);
    }
    !pattern.contains(&b'*') && pattern.eq_ignore_ascii_case(host)
}

/// Whether `host` is named by a `subjectAltName` `GeneralNames` body.
fn san_names_host(san: &[u8], host: &str) -> bool {
    let host = host.as_bytes();
    let host = host.strip_suffix(b".").unwrap_or(host);
    let ip = parse_ipv4(host);
    let mut remaining = san;
    while let Some(name) = read_tlv(remaining) {
        remaining = name.rest;
        let hit = match (name.tag, ip) {
            // iPAddress [7]: an IP literal matches ONLY an iPAddress entry.
            (0x87, Some(addr)) => name.content == addr,
            // dNSName [2].  An IPv6 literal is never a DNS name (internal
            // pre-audit 2026-12-12, finding 11): the stack is IPv4-only, so
            // an IPv6 host matches nothing rather than being compared as one.
            (0x82, None) if !host.contains(&b':') => dns_name_matches(name.content, host),
            _ => false,
        };
        if hit {
            return true;
        }
    }
    false
}

// ─── Name constraints ────────────────────────────────────────────────────────

/// RFC 5280 §4.2.1.10 dNSName subtree: the base itself and every name made
/// by adding labels on the left.  A base with a leading dot covers the
/// sub-domains only (the long-standing reading shared by OpenSSL and NSS);
/// an empty base covers every name.
fn dns_in_subtree(name: &[u8], base: &[u8]) -> bool {
    if base.is_empty() {
        return true;
    }
    let Some(split) = name.len().checked_sub(base.len()) else {
        return false;
    };
    if !name[split..].eq_ignore_ascii_case(base) {
        return false;
    }
    split == 0 || base[0] == b'.' || name[split - 1] == b'.'
}

/// Whether an excluded dNSName subtree takes `name` out.  A wildcard name
/// stands for every host one label below its suffix, so it is also excluded
/// when the excluded base lies at or under that suffix.
fn dns_excluded(name: &[u8], base: &[u8]) -> bool {
    if dns_in_subtree(name, base) {
        return true;
    }
    match name.strip_prefix(b"*.") {
        Some(suffix) => dns_in_subtree(base.strip_prefix(b".").unwrap_or(base), suffix),
        None => false,
    }
}

/// iPAddress subtree: address followed by a mask of the same length
/// (4 + 4 or 16 + 16 octets).  A constraint of the other address family
/// never matches.
fn ip_in_subtree(addr: &[u8], base: &[u8]) -> bool {
    if base.len() != addr.len() * 2 {
        return false;
    }
    let (net, mask) = base.split_at(addr.len());
    addr.iter()
        .zip(net)
        .zip(mask)
        .all(|((a, n), m)| a & m == n & m)
}

/// The base `GeneralName` of the next `GeneralSubtree` in `subtrees`.
/// `minimum` must be absent (DEFAULT 0) and `maximum` absent, as RFC 5280
/// requires of conforming CAs; anything else is not well formed here.
fn next_subtree(subtrees: &[u8]) -> Option<(Tlv<'_>, &[u8])> {
    let subtree = read_tag(subtrees, 0x30)?;
    let base = read_tlv(subtree.content)?;
    if !base.rest.is_empty() {
        return None;
    }
    Some((base, subtree.rest))
}

/// Whether a subtree base covers the name being checked.
type InSubtree<'a> = dyn Fn(&[u8]) -> bool + 'a;

/// How one name fares against a list of subtrees: (a subtree of the name's
/// form exists, the name is inside one of them).
fn subtree_scan(subtrees: &[u8], form: u8, inside: &dyn Fn(&[u8]) -> bool) -> Option<(bool, bool)> {
    let (mut present, mut hit) = (false, false);
    let mut remaining = subtrees;
    while !remaining.is_empty() {
        let (base, rest) = next_subtree(remaining)?;
        remaining = rest;
        if base.tag == form {
            present = true;
            hit |= inside(base.content);
        }
    }
    Some((present, hit))
}

/// Apply an issuer's `NameConstraints` (SEQUENCE contents) to one
/// certificate beneath it.
fn check_name_constraints(constraints: &[u8], cert: &Cert<'_>) -> Result<(), ChainError> {
    const DNS: u8 = 0x82;
    const IP: u8 = 0x87;
    const DIRECTORY: u8 = 0xa4;
    let unsupported = ChainError::NameConstraints;

    // permittedSubtrees [0] / excludedSubtrees [1], at least one, each
    // non-empty (RFC 5280 §4.2.1.10).
    let (mut permitted, mut excluded): (&[u8], &[u8]) = (&[], &[]);
    let mut remaining = constraints;
    if remaining.first() == Some(&0xa0) {
        let list = read_tlv(remaining).ok_or(unsupported)?;
        permitted = list.content;
        remaining = list.rest;
        if permitted.is_empty() {
            return Err(unsupported);
        }
    }
    if remaining.first() == Some(&0xa1) {
        let list = read_tlv(remaining).ok_or(unsupported)?;
        excluded = list.content;
        remaining = list.rest;
        if excluded.is_empty() {
            return Err(unsupported);
        }
    }
    if !remaining.is_empty() || (permitted.is_empty() && excluded.is_empty()) {
        return Err(unsupported);
    }

    // Which name forms are constrained at all.  Every certificate has a
    // subject (a directoryName), and distinguished names are not compared
    // here, so a directoryName constraint is always a refusal.
    let mut constrained = [0u8; 8];
    let mut forms = 0usize;
    for list in [permitted, excluded] {
        let mut remaining = list;
        while !remaining.is_empty() {
            let (base, rest) = next_subtree(remaining).ok_or(unsupported)?;
            remaining = rest;
            match base.tag {
                DIRECTORY => return Err(unsupported),
                IP if base.content.len() != 8 && base.content.len() != 32 => {
                    return Err(unsupported);
                }
                DNS | IP => {}
                other if constrained[..forms].contains(&other) => {}
                other => {
                    *constrained.get_mut(forms).ok_or(unsupported)? = other;
                    forms += 1;
                }
            }
        }
    }

    let mut names = cert.san.unwrap_or(&[]);
    while !names.is_empty() {
        let name = read_tlv(names).ok_or(unsupported)?;
        names = name.rest;
        let value = name.content;
        let (form, in_permitted, in_excluded): (u8, &InSubtree<'_>, &InSubtree<'_>) = match name.tag
        {
            DNS => (DNS, &|base| dns_in_subtree(value, base), &|base| {
                dns_excluded(value, base)
            }),
            IP => (IP, &|base| ip_in_subtree(value, base), &|base| {
                ip_in_subtree(value, base)
            }),
            other if constrained[..forms].contains(&other) => return Err(unsupported),
            _ => continue,
        };
        let (limited, allowed) = subtree_scan(permitted, form, in_permitted).ok_or(unsupported)?;
        let (_, denied) = subtree_scan(excluded, form, in_excluded).ok_or(unsupported)?;
        if (limited && !allowed) || denied {
            return Err(ChainError::NameConstraintViolation);
        }
    }
    Ok(())
}

// ─── Signatures ──────────────────────────────────────────────────────────────

/// Magnitude of a positive DER INTEGER: at most one leading 0x00, present
/// only to clear the sign bit.
fn unsigned(content: &[u8]) -> Option<&[u8]> {
    match content {
        [0, rest @ ..] if rest.first().is_some_and(|b| b & 0x80 != 0) => Some(rest),
        [first, ..] if *first != 0 && first & 0x80 == 0 => Some(content),
        _ => None,
    }
}

fn rsa_key(spki_key: &[u8]) -> Option<rsa::PublicKey> {
    let seq = read_tag(spki_key, 0x30)?;
    if !seq.rest.is_empty() {
        return None;
    }
    let modulus = read_tag(seq.content, 0x02)?;
    let exponent = read_tag(modulus.rest, 0x02)?;
    if !exponent.rest.is_empty() {
        return None;
    }
    let n = unsigned(modulus.content)?;
    let e = unsigned(exponent.content)?;
    let n_bits = (n.len() - 1) * 8 + (8 - n[0].leading_zeros() as usize);
    // KEYS-1 (2026-09-29): no RSA key under 2048 bits verifies anything.
    if n_bits < MIN_RSA_MOD_BITS || n.len() > MAX_RSA_MOD_BYTES || e.len() > 4 {
        return None;
    }
    let mut e_value = 0u32;
    for &octet in e {
        e_value = (e_value << 8) | u32::from(octet);
    }
    if e_value < 3 || e_value.is_multiple_of(2) {
        return None;
    }
    let n = rsa::BoxedUint::from_be_slice(n, u32::try_from(n.len() * 8).ok()?).ok()?;
    let e = rsa::BoxedUint::from_be_slice(&e_value.to_be_bytes(), 32).ok()?;
    rsa::PublicKey::new(n, e).ok()
}

/// RSASSA-PKCS1-v1_5 with the named SHA-2 digest (RFC 8017 §8.2.2).
macro_rules! verify_rsa {
    ($digest:ty, $key:expr, $message:expr, $signature:expr) => {{
        use rsa::signature::Verifier;
        match rsa::pkcs1v15::Signature::try_from($signature) {
            Ok(signature) => rsa::pkcs1v15::VerifyingKey::<$digest>::new($key)
                .verify($message, &signature)
                .is_ok(),
            Err(_) => false,
        }
    }};
}

/// RSASSA-PSS (RFC 8017 §8.1.2) with the named SHA-2 digest and salt length.
macro_rules! verify_rsa_pss {
    ($digest:ty, $key:expr, $salt:expr, $message:expr, $signature:expr) => {{
        use rsa::signature::Verifier;
        match rsa::pss::Signature::try_from($signature) {
            Ok(signature) => rsa::pss::VerifyingKey::<$digest>::new_with_salt_len($key, $salt)
                .verify($message, &signature)
                .is_ok(),
            Err(_) => false,
        }
    }};
}

/// A hash `AlgorithmIdentifier` (SEQUENCE contents) naming SHA-256 / 384 /
/// 512, parameters absent or NULL: its digest length in octets.
fn sha2_digest_len(alg: &[u8]) -> Option<usize> {
    let oid = read_tag(alg, 0x06)?;
    if !oid.rest.is_empty() && oid.rest != [0x05, 0x00] {
        return None;
    }
    match oid.content.strip_prefix(OID_SHA2_PREFIX)? {
        [1] => Some(32),
        [2] => Some(48),
        [3] => Some(64),
        _ => None,
    }
}

/// `RSASSA-PSS-params` (RFC 4055 §3.1) → (digest length, salt length).
/// Accepted: SHA-256 / 384 / 512 named explicitly, MGF1 over the SAME hash,
/// an explicit salt length, the default trailer.  The SHA-1 defaults that
/// absent fields would select are refused.
fn pss_params(params: &[u8]) -> Option<(usize, usize)> {
    let seq = read_tag(params, 0x30)?;
    if !seq.rest.is_empty() {
        return None;
    }
    let hash = read_tag(seq.content, 0xa0)?;
    let hash_alg = read_tag(hash.content, 0x30)?;
    let digest_len = sha2_digest_len(hash_alg.content)?;

    let mgf = read_tag(hash.rest, 0xa1)?;
    let mgf_alg = read_tag(mgf.content, 0x30)?;
    let mgf_oid = read_tag(mgf_alg.content, 0x06)?;
    let mgf_hash = read_tag(mgf_oid.rest, 0x30)?;
    if !hash_alg.rest.is_empty()
        || !mgf_alg.rest.is_empty()
        || !mgf_hash.rest.is_empty()
        || mgf_oid.content != OID_MGF1
        || sha2_digest_len(mgf_hash.content)? != digest_len
    {
        return None;
    }

    let salt = read_tag(mgf.rest, 0xa2)?;
    let salt_int = read_tag(salt.content, 0x02)?;
    let salt_octets = unsigned(salt_int.content).or(match salt_int.content {
        [0] => Some(&[][..]),
        _ => None,
    })?;
    if !salt_int.rest.is_empty() || salt_octets.len() > 2 {
        return None;
    }
    let salt_len = salt_octets
        .iter()
        .fold(0usize, |n, &octet| (n << 8) | usize::from(octet));
    // trailerField [3] may only restate the default (1).
    if !salt.rest.is_empty() && salt.rest != [0xa3, 0x03, 0x02, 0x01, 0x01] {
        return None;
    }
    (salt_len <= MAX_RSA_MOD_BYTES).then_some((digest_len, salt_len))
}

/// ECDSA over P-256 or P-384, chosen by the ISSUER's key; the digest is the
/// one the signature algorithm names.
fn verify_ecdsa(child: &Cert<'_>, issuer: &Cert<'_>, sha384: bool) -> Result<(), ChainError> {
    use p256::ecdsa::signature::hazmat::PrehashVerifier;
    let (d256, d384) = (Sha256::digest(child.tbs), Sha384::digest(child.tbs));
    // FIPS 186-5 §6.4.2: a digest longer than the group order is truncated
    // to its left-most bits and a shorter one is used whole; `verify_prehash`
    // does both.
    let digest: &[u8] = if sha384 { &d384 } else { &d256 };
    let valid = if issuer.spki_alg == SPKI_EC_P256 {
        match (
            p256::ecdsa::VerifyingKey::from_sec1_bytes(issuer.spki_key),
            p256::ecdsa::Signature::from_der(child.sig),
        ) {
            (Ok(key), Ok(sig)) => key.verify_prehash(digest, &sig).is_ok(),
            _ => false,
        }
    } else if issuer.spki_alg == SPKI_EC_P384 {
        match (
            p384::ecdsa::VerifyingKey::from_sec1_bytes(issuer.spki_key),
            p384::ecdsa::Signature::from_der(child.sig),
        ) {
            (Ok(key), Ok(sig)) => key.verify_prehash(digest, &sig).is_ok(),
            _ => false,
        }
    } else {
        // An EC issuer on another curve (P-521) is a missing capability,
        // not a forged signature.
        return Err(if issuer.spki_alg.starts_with(&SPKI_EC_P256[..9]) {
            ChainError::UnsupportedAlgorithm
        } else {
            ChainError::BadSignature
        });
    };
    if valid {
        Ok(())
    } else {
        Err(ChainError::BadSignature)
    }
}

/// Verify `child`'s signature with `issuer`'s public key.
fn verify_signature(
    child: &Cert<'_>,
    issuer: &Cert<'_>,
    allow_classical: bool,
) -> Result<(), ChainError> {
    let ok = |valid: bool| {
        if valid {
            Ok(())
        } else {
            Err(ChainError::BadSignature)
        }
    };
    let alg = child.sig_alg;

    if alg == ALG_ML_DSA_65 {
        if issuer.spki_alg != ALG_ML_DSA_65 {
            return Err(ChainError::BadSignature);
        }
        let (Ok(key), Ok(sig)) = (
            <&[u8; ML_DSA_65_PUBKEY_BYTES]>::try_from(issuer.spki_key),
            <&[u8; ML_DSA_65_SIG_BYTES]>::try_from(child.sig),
        ) else {
            return Err(ChainError::BadSignature);
        };
        // Pure ML-DSA, empty context (the X.509 profile, RFC 9881 §2).
        return ok(crate::kernel::pqc_sig::verify_mldsa65(key, child.tbs, sig));
    }

    let classical = [
        ALG_ED25519,
        ALG_ECDSA_SHA256,
        ALG_ECDSA_SHA384,
        ALG_RSA_SHA256,
        ALG_RSA_SHA384,
        ALG_RSA_SHA512,
    ];
    let pss = match alg.strip_prefix(ALG_RSA_PSS_OID) {
        Some(params) => Some(pss_params(params).ok_or(ChainError::UnsupportedAlgorithm)?),
        None => None,
    };
    if pss.is_none() && !classical.contains(&alg) {
        return Err(ChainError::UnsupportedAlgorithm);
    }
    if !allow_classical {
        // Default builds accept ML-DSA-65 on every artifact signature
        // (`crypto_policy`); a classical chain needs the migration build.
        return Err(ChainError::ClassicalRefused);
    }

    if alg == ALG_ED25519 {
        if issuer.spki_alg != ALG_ED25519 {
            return Err(ChainError::BadSignature);
        }
        let (Ok(key), Ok(sig)) = (
            <&[u8; 32]>::try_from(issuer.spki_key),
            <&[u8; 64]>::try_from(child.sig),
        ) else {
            return Err(ChainError::BadSignature);
        };
        let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(key) else {
            return Err(ChainError::BadSignature);
        };
        let sig = ed25519_dalek::Signature::from_bytes(sig);
        return ok(key.verify_strict(child.tbs, &sig).is_ok());
    }

    if alg == ALG_ECDSA_SHA256 || alg == ALG_ECDSA_SHA384 {
        return verify_ecdsa(child, issuer, alg == ALG_ECDSA_SHA384);
    }

    if issuer.spki_alg != SPKI_RSA {
        return Err(ChainError::BadSignature);
    }
    let Some(key) = rsa_key(issuer.spki_key) else {
        return Err(ChainError::UnsupportedAlgorithm);
    };
    if let Some((digest_len, salt_len)) = pss {
        return ok(match digest_len {
            32 => verify_rsa_pss!(sha2_11::Sha256, key, salt_len, child.tbs, child.sig),
            48 => verify_rsa_pss!(sha2_11::Sha384, key, salt_len, child.tbs, child.sig),
            _ => verify_rsa_pss!(sha2_11::Sha512, key, salt_len, child.tbs, child.sig),
        });
    }
    ok(if alg == ALG_RSA_SHA256 {
        verify_rsa!(sha2_11::Sha256, key, child.tbs, child.sig)
    } else if alg == ALG_RSA_SHA384 {
        verify_rsa!(sha2_11::Sha384, key, child.tbs, child.sig)
    } else {
        verify_rsa!(sha2_11::Sha512, key, child.tbs, child.sig)
    })
}

// ─── Path validation ─────────────────────────────────────────────────────────

fn fingerprint(der: &[u8]) -> [u8; 32] {
    Sha256::digest(der).into()
}

fn check_validity(cert: &Cert<'_>, now_unix: u64) -> Result<(), ChainError> {
    if now_unix < cert.not_before {
        Err(ChainError::NotYetValid)
    } else if now_unix > cert.not_after {
        Err(ChainError::Expired)
    } else {
        Ok(())
    }
}

/// Everything about a candidate issuer except its signature on the child.
/// `cas_below` = CA certificates already on the path beneath it.
fn check_issuer(cert: &Cert<'_>, cas_below: u32, now_unix: u64) -> Result<(), ChainError> {
    if !cert.is_ca
        || cert
            .key_usage
            .is_some_and(|usage| usage & KU_KEY_CERT_SIGN == 0)
        // An EKU on a CA restricts what it may issue for (CA/B Forum BR
        // §7.1.2.10.6; enforced the same way by webpki and NSS).
        || cert.eku_server_auth == Some(false)
    {
        return Err(ChainError::IssuerNotCa);
    }
    if cert.path_len.is_some_and(|limit| cas_below > limit) {
        return Err(ChainError::PathLen);
    }
    check_validity(cert, now_unix)
}

struct Search<'a, 'c> {
    certs: &'c [Option<Cert<'a>>],
    now_unix: u64,
    allow_classical: bool,
    is_anchor: &'c dyn Fn(&[u8; 32]) -> bool,
    sig_checks: u32,
    /// `path[n]` = index of the certificate with `n` CAs beneath it on the
    /// path being explored (`path[0]` is the leaf).
    path: [usize; MAX_CHAIN_CERTS],
    /// The most recent specific reason a candidate was turned down; reported
    /// when no path is found, so the log names the real obstacle.
    why: ChainError,
}

impl Search<'_, '_> {
    /// Depth-first: find an issuer of `certs[current]` among the unused
    /// certificates and follow it until one is a trust anchor.
    fn extend(&mut self, current: usize, used: u32, cas_below: u32) -> Option<ChainOk> {
        let child = self.certs[current]?;
        *self.path.get_mut(cas_below as usize)? = current;
        for (index, candidate) in self.certs.iter().enumerate() {
            let Some(candidate) = candidate else {
                continue;
            };
            if used & (1 << index) != 0 || candidate.subject != child.issuer {
                continue;
            }
            if let Err(reason) = check_issuer(candidate, cas_below, self.now_unix) {
                self.why = reason;
                continue;
            }
            if let Some(constraints) = candidate.name_constraints {
                // The constraints bind every certificate beneath this CA.
                let below = self.path[..=cas_below as usize]
                    .iter()
                    .filter_map(|&index| self.certs[index].as_ref());
                let mut verdict = Ok(());
                for cert in below {
                    verdict = verdict.and(check_name_constraints(constraints, cert));
                }
                if let Err(reason) = verdict {
                    self.why = reason;
                    continue;
                }
            }
            if self.sig_checks >= MAX_SIG_CHECKS {
                self.why = ChainError::Budget;
                return None;
            }
            self.sig_checks += 1;
            if let Err(reason) = verify_signature(&child, candidate, self.allow_classical) {
                self.why = reason;
                continue;
            }
            let anchor = fingerprint(candidate.der);
            if (self.is_anchor)(&anchor) {
                return Some(ChainOk {
                    anchor,
                    // leaf + the CAs beneath this one + this one.
                    path_certs: u8::try_from(cas_below + 2).unwrap_or(u8::MAX),
                });
            }
            if let Some(found) = self.extend(index, used | (1 << index), cas_below + 1) {
                return Some(found);
            }
            if self.why == ChainError::Budget {
                return None;
            }
        }
        None
    }
}

/// Validate the certificates of one TLS Certificate message for `host`.
///
/// `chain[0]` is the leaf; the rest may come in any order and may include
/// certificates that are not on the path.  `is_anchor` is asked about the
/// SHA-256 of a certificate's DER only AFTER that certificate has been
/// checked as an issuer and its signature on the certificate below it has
/// verified (the leaf is the one exception: it is asked about first, after
/// its own name / validity / usage checks).
pub fn validate_server_chain(
    chain: &[&[u8]],
    host: &str,
    now_unix: u64,
    allow_classical: bool,
    is_anchor: &dyn Fn(&[u8; 32]) -> bool,
) -> Result<ChainOk, ChainError> {
    if chain.is_empty() {
        return Err(ChainError::Empty);
    }
    if chain.len() > MAX_CHAIN_CERTS {
        return Err(ChainError::TooManyCerts);
    }
    let leaf = parse_cert(chain[0]).map_err(|e| match e {
        ParseError::Malformed => ChainError::Malformed,
        ParseError::UnsupportedCritical => ChainError::UnsupportedCritical,
    })?;

    check_validity(&leaf, now_unix)?;
    if !leaf.san.is_some_and(|san| san_names_host(san, host)) {
        return Err(ChainError::HostMismatch);
    }
    // TLS 1.3 authenticates the server with a signature (CertificateVerify).
    if leaf.eku_server_auth == Some(false)
        || leaf
            .key_usage
            .is_some_and(|usage| usage & KU_DIGITAL_SIGNATURE == 0)
    {
        return Err(ChainError::LeafUsage);
    }

    let leaf_fingerprint = fingerprint(leaf.der);
    if is_anchor(&leaf_fingerprint) {
        return Ok(ChainOk {
            anchor: leaf_fingerprint,
            path_certs: 1,
        });
    }

    // A CA certificate is not a server identity (RFC 5280 4.2.1.9; internal
    // pre-audit 2026-12-12, finding 11).  Checked after the pinned-leaf
    // shortcut above: a leaf the operator pinned by fingerprint is trusted
    // as itself, whatever its basicConstraints say.
    if leaf.is_ca {
        return Err(ChainError::LeafUsage);
    }

    // A certificate that is not the leaf and does not parse simply cannot
    // be an issuer; servers do send surplus certificates.
    let mut certs: [Option<Cert<'_>>; MAX_CHAIN_CERTS] = [None; MAX_CHAIN_CERTS];
    certs[0] = Some(leaf);
    for (slot, der) in certs.iter_mut().zip(chain).skip(1) {
        *slot = parse_cert(der).ok();
    }
    let mut search = Search {
        certs: &certs,
        now_unix,
        allow_classical,
        is_anchor,
        sig_checks: 0,
        path: [0; MAX_CHAIN_CERTS],
        why: ChainError::NoTrustAnchor,
    };
    match search.extend(0, 1, 0) {
        Some(found) => Ok(found),
        None => Err(search.why),
    }
}

/// A TLS 1.2 `ServerKeyExchange` signature (RFC 5246 §7.4.3, RFC 8422
/// §5.4) by the key of `leaf_der`, over `message`, with the TLS
/// `SignatureScheme` `scheme`: RSA PKCS#1 v1.5 (0x0401/0501/0601),
/// RSA-PSS-RSAE (0x0804/0805/0806, salt = digest length) or ECDSA with
/// SHA-256 / SHA-384 (0x0403/0503) on a P-256 or P-384 key.
///
/// Classical algorithms only.  Used solely by the Wi-Fi Enterprise TLS
/// client (`drivers/wifi_tls12.rs`, 2026-12-17 owner decision: RADIUS
/// servers sign with RSA or ECDSA); the outbound HTTPS client never calls
/// it.  The leaf's chain must already have been validated.
pub fn verify_tls12_signature(leaf_der: &[u8], scheme: u16, message: &[u8], sig: &[u8]) -> bool {
    use p256::ecdsa::signature::hazmat::PrehashVerifier;
    let Ok(leaf) = parse_cert(leaf_der) else {
        return false;
    };
    match scheme {
        0x0403 | 0x0503 => {
            let (d256, d384) = (Sha256::digest(message), Sha384::digest(message));
            let digest: &[u8] = if scheme == 0x0503 { &d384 } else { &d256 };
            if leaf.spki_alg == SPKI_EC_P256 {
                match (
                    p256::ecdsa::VerifyingKey::from_sec1_bytes(leaf.spki_key),
                    p256::ecdsa::Signature::from_der(sig),
                ) {
                    (Ok(key), Ok(sig)) => key.verify_prehash(digest, &sig).is_ok(),
                    _ => false,
                }
            } else if leaf.spki_alg == SPKI_EC_P384 {
                match (
                    p384::ecdsa::VerifyingKey::from_sec1_bytes(leaf.spki_key),
                    p384::ecdsa::Signature::from_der(sig),
                ) {
                    (Ok(key), Ok(sig)) => key.verify_prehash(digest, &sig).is_ok(),
                    _ => false,
                }
            } else {
                false
            }
        }
        0x0401 | 0x0501 | 0x0601 | 0x0804 | 0x0805 | 0x0806 => {
            if leaf.spki_alg != SPKI_RSA {
                return false;
            }
            let Some(key) = rsa_key(leaf.spki_key) else {
                return false;
            };
            match scheme {
                0x0401 => verify_rsa!(sha2_11::Sha256, key, message, sig),
                0x0501 => verify_rsa!(sha2_11::Sha384, key, message, sig),
                0x0601 => verify_rsa!(sha2_11::Sha512, key, message, sig),
                0x0804 => verify_rsa_pss!(sha2_11::Sha256, key, 32, message, sig),
                0x0805 => verify_rsa_pss!(sha2_11::Sha384, key, 48, message, sig),
                _ => verify_rsa_pss!(sha2_11::Sha512, key, 64, message, sig),
            }
        }
        _ => false,
    }
}

// ─── Server authentication policy ────────────────────────────────────────────

/// What the outbound client does with a server's Certificate message.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum ServerAuth {
    /// The leaf equals an operator leaf pin.
    PinMatch,
    /// The host has leaf pins and the leaf equals none of them.
    PinMismatch,
    /// The chain validated up to one of the host's trust anchors.
    ChainValid,
    /// The host has a trust anchor and the chain was refused; the reason is
    /// a [`ChainError::as_str`] code or `no-trusted-time`.
    ChainInvalid(&'static str),
    /// Nothing is configured for the host; strict mode (the boot default in
    /// every compliance mode) refuses it.
    UnknownStrict,
    /// Nothing is configured for the host and the operator switched strict
    /// mode off for this boot (`server-pin strict off`, refused under HIPAA
    /// mode): the handshake continues with NO server authentication.
    UnknownPermissive,
}

impl ServerAuth {
    /// Whether the handshake may continue.
    pub const fn allowed(self) -> bool {
        matches!(
            self,
            Self::PinMatch | Self::ChainValid | Self::UnknownPermissive
        )
    }
}

/// The precedence between the two ways an operator can vouch for a host,
/// kept here (pure) so it is host-tested; `server_pin` supplies the facts.
///
/// 1. Leaf pins decide alone: the exact certificate is the tightest
///    statement an operator can make, and an anchor never widens it.
/// 2. Otherwise a trust anchor means chain validation, and its verdict is
///    final in strict AND permissive mode — permissive mode exists for
///    hosts nobody configured, never to override an operator's anchor.
///    Validity dates need the wall clock: with no time set the chain is
///    refused rather than checked against a guess.
/// 3. Otherwise the host is unknown: strict refuses, permissive continues.
///
/// `leaf_pin` is `Some(matched)` when the host has leaf pins; `validate`
/// runs [`validate_server_chain`] at the given time.
pub fn decide_server_auth(
    leaf_pin: Option<bool>,
    has_anchor: bool,
    strict: bool,
    now_unix: Option<u64>,
    validate: impl FnOnce(u64) -> Result<ChainOk, ChainError>,
) -> ServerAuth {
    match leaf_pin {
        Some(true) => return ServerAuth::PinMatch,
        Some(false) => return ServerAuth::PinMismatch,
        None => {}
    }
    if has_anchor {
        let Some(now_unix) = now_unix else {
            return ServerAuth::ChainInvalid("no-trusted-time");
        };
        return match validate(now_unix) {
            Ok(_) => ServerAuth::ChainValid,
            Err(reason) => ServerAuth::ChainInvalid(reason.as_str()),
        };
    }
    if strict {
        ServerAuth::UnknownStrict
    } else {
        ServerAuth::UnknownPermissive
    }
}

/// Index of the first certificate of a server's Certificate message whose
/// SHA-256 fingerprint the operator has revoked (`server-pin revoke-cert`,
/// pin-file kind 4; 2026-12-12), or `None`.  Every entry is hashed, leaf
/// and intermediates alike, and every one is checked: there is no early
/// exit that would tell an observer which position matched.  This is a
/// deny list held on the device, not CRL or OCSP - nothing is fetched.
pub fn revoked_position(
    chain: &[&[u8]],
    mut is_revoked: impl FnMut(&[u8; 32]) -> bool,
) -> Option<usize> {
    use sha2::{Digest, Sha256};
    let mut found = None;
    for (index, der) in chain.iter().enumerate() {
        let fingerprint: [u8; 32] = Sha256::digest(der).into();
        if is_revoked(&fingerprint) && found.is_none() {
            found = Some(index);
        }
    }
    found
}
