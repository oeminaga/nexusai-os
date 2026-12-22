//! Minimal X.509 `SubjectPublicKeyInfo` extractor.
//!
//! This module implements a tiny DER walker just sufficient to pull the raw
//! Ed25519 (RFC 8410) or P-256 SEC1-uncompressed public key out of a TLS 1.3
//! `Certificate` message leaf. It is **not** a general-purpose X.509 parser —
//! it does **not** validate signatures, names, validity periods or extensions.
//! Callers are expected to perform their own certificate verification (typically
//! via an ATS / pinned key check) before trusting the extracted SPKI bytes.
//!
//! Design constraints:
//!
//! * `#![no_std]`-friendly: only `core::` is used.
//! * Zero allocations.
//! * Hard cap of 8 KiB on the input certificate to bound parser work.
//! * BER indefinite-length (`0x80` length byte) is rejected — DER only.

#![allow(dead_code)]

/// Hard cap on accepted certificate DER. Any leaf cert in TLS 1.3 will be well
/// under this; longer inputs are rejected up-front to bound parser work.
const MAX_CERT_BYTES: usize = 8 * 1024;

// --- DER tag constants ----------------------------------------------------
const TAG_INTEGER: u8 = 0x02;
const TAG_BIT_STRING: u8 = 0x03;
const TAG_OID: u8 = 0x06;
const TAG_NULL: u8 = 0x05;
const TAG_SEQUENCE: u8 = 0x30;
const TAG_CTX0: u8 = 0xA0; // [0] EXPLICIT (used for tbsCertificate version)

// --- Algorithm OIDs (full TLV including tag+length) -----------------------

/// id-Ed25519 (1.3.101.112), DER-encoded as `06 03 2B 65 70`.
const OID_ED25519: &[u8] = &[0x06, 0x03, 0x2B, 0x65, 0x70];
/// id-ML-DSA-65 (2.16.840.1.101.3.4.3.18), RFC 9881, no parameters.
const OID_MLDSA65: &[u8] = &[
    0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x12,
];

/// id-ecPublicKey (1.2.840.10045.2.1), `06 07 2A 86 48 CE 3D 02 01`.
const OID_EC_PUBLIC_KEY: &[u8] = &[0x06, 0x07, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];

/// secp256r1 / prime256v1 (1.2.840.10045.3.1.7), `06 08 2A 86 48 CE 3D 03 01 07`.
const OID_SECP256R1: &[u8] = &[0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];

/// rsaEncryption (1.2.840.113549.1.1.1), `06 09 2A 86 48 86 F7 0D 01 01 01`.
const OID_RSA_ENCRYPTION: &[u8] = &[
    0x06, 0x09, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01,
];

/// RSA modulus upper bound in bytes (4096-bit key).
pub const MAX_RSA_MOD_BYTES: usize = 512;
/// RSA modulus lower bound in bits.  KEYS-1 (2026-09-29 gap review
/// [security-crypto-trust-16]): the SPKI parser only bounded the modulus
/// from above, so a 1024-bit (or smaller) server key verified.  NIST
/// SP 800-131A Rev. 2 disallows < 2048-bit RSA for signature verification
/// of new data; 2048 (not 3072) is deliberate because the public LLM /
/// FHIR endpoints the TLS client pins (e.g. Azure `OpenAI`) present 2048-bit
/// RSA leaves.  `CRYPTO_MODULE_STATEMENT.md` §2.2 records the rationale.
pub const MIN_RSA_MOD_BITS: usize = 2048;

/// Bit length of a big-endian unsigned integer (0 for an empty slice).
pub const fn be_bit_len(n: &[u8]) -> usize {
    if n.is_empty() {
        return 0;
    }
    (n.len() - 1) * 8 + (8 - n[0].leading_zeros() as usize)
}

/// Parse a single DER TLV from `bytes`. Returns `(tag, contents, rest)` where
/// `contents` is the value octets (length is implicit in the slice) and `rest`
/// is whatever follows the TLV. Rejects BER indefinite length encoding and
/// length octets longer than 4 bytes.
fn read_tlv(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    if bytes.len() < 2 {
        return None;
    }
    let tag = bytes[0];
    let len_byte = bytes[1];
    // 2026-10-29 (IEC 62304 §5.5.2): keep the if-chain — it mirrors the
    // DER length octet tiers (X.690 §8.1.3) literally.
    #[allow(clippy::comparison_chain)]
    let (len, header_len) = if len_byte < 0x80 {
        (len_byte as usize, 2usize)
    } else if len_byte == 0x80 {
        // Indefinite length is BER, never valid in DER.
        return None;
    } else {
        let n = (len_byte & 0x7F) as usize;
        if n == 0 || n > 4 {
            return None;
        }
        if bytes.len() < 2 + n {
            return None;
        }
        let mut len: usize = 0;
        for i in 0..n {
            len = len.checked_shl(8)?.checked_add(bytes[2 + i] as usize)?;
        }
        // Long form must be the minimum encoding; reject leading zero bytes
        // and lengths that should have used short form.
        if bytes[2] == 0x00 || len < 0x80 {
            return None;
        }
        (len, 2 + n)
    };
    let end = header_len.checked_add(len)?;
    if end > bytes.len() {
        return None;
    }
    let contents = &bytes[header_len..end];
    let rest = &bytes[end..];
    Some((tag, contents, rest))
}

/// Read one TLV and require its tag to equal `expected`.
fn read_tag(bytes: &[u8], expected: u8) -> Option<(&[u8], &[u8])> {
    let (tag, contents, rest) = read_tlv(bytes)?;
    if tag != expected {
        return None;
    }
    Some((contents, rest))
}

/// Skip exactly one TLV, returning the remainder.
fn skip_field(bytes: &[u8]) -> Option<&[u8]> {
    let (_tag, _contents, rest) = read_tlv(bytes)?;
    Some(rest)
}

/// If the next TLV has tag `[0] EXPLICIT` (0xA0), skip it. Otherwise return
/// the slice unchanged. Used for the optional tbsCertificate `version` field.
fn skip_optional_explicit_tag(bytes: &[u8], tag: u8) -> &[u8] {
    if let Some((t, _c, rest)) = read_tlv(bytes) {
        if t == tag {
            return rest;
        }
    }
    bytes
}

/// Walk into `Certificate ::= SEQUENCE { tbsCertificate, ... }` and then into
/// `tbsCertificate`, returning the slice positioned at `subjectPublicKeyInfo`.
fn locate_spki(cert_der: &[u8]) -> Option<&[u8]> {
    if cert_der.is_empty() || cert_der.len() > MAX_CERT_BYTES {
        return None;
    }
    // Outer Certificate SEQUENCE.
    let (cert_seq, _trailing) = read_tag(cert_der, TAG_SEQUENCE)?;
    // Inner tbsCertificate SEQUENCE.
    let (tbs, _rest_of_cert) = read_tag(cert_seq, TAG_SEQUENCE)?;
    // Optional version [0] EXPLICIT INTEGER.
    let tbs = skip_optional_explicit_tag(tbs, TAG_CTX0);
    // serialNumber INTEGER.
    let (st, _, after_serial) = read_tlv(tbs)?;
    if st != TAG_INTEGER {
        return None;
    }
    // signature AlgorithmIdentifier SEQUENCE.
    let after_sig = skip_field(after_serial)?;
    // issuer Name SEQUENCE.
    let after_issuer = skip_field(after_sig)?;
    // validity SEQUENCE.
    let after_validity = skip_field(after_issuer)?;
    // subject Name SEQUENCE.
    let after_subject = skip_field(after_validity)?;
    // What remains starts with subjectPublicKeyInfo.
    Some(after_subject)
}

/// Read the SPKI SEQUENCE and split it into (algorithm SEQUENCE contents,
/// BIT STRING contents). The BIT STRING contents include the leading
/// `unused-bits` byte.
fn split_spki(spki_at: &[u8]) -> Option<(&[u8], &[u8])> {
    let (spki, _trailing) = read_tag(spki_at, TAG_SEQUENCE)?;
    let (alg, after_alg) = read_tag(spki, TAG_SEQUENCE)?;
    let (bs, _trailing2) = read_tag(after_alg, TAG_BIT_STRING)?;
    Some((alg, bs))
}

/// Extract the 32-byte raw Ed25519 public key from a TLS 1.3 Certificate-message
/// leaf DER. Returns `None` on any parse error or if the SPKI algorithm OID
/// is not Ed25519 (id-Ed25519, OID 1.3.101.112).
pub fn parse_ed25519_spki(cert_der: &[u8]) -> Option<[u8; 32]> {
    let spki_at = locate_spki(cert_der)?;
    let (alg, bs) = split_spki(spki_at)?;
    // Per RFC 8410 §3, the AlgorithmIdentifier for Ed25519 has NO parameters:
    // it is exactly the OID, nothing else.
    if alg != OID_ED25519 {
        return None;
    }
    // BIT STRING content = [unused_bits | key_octets].
    if bs.len() != 1 + 32 {
        return None;
    }
    if bs[0] != 0 {
        return None;
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bs[1..]);
    Some(out)
}

/// Extract the raw 1952-byte ML-DSA-65 public key from a leaf certificate.
/// RFC 9881 requires the `AlgorithmIdentifier` to contain only id-ML-DSA-65.
pub fn parse_mldsa65_spki(cert_der: &[u8]) -> Option<[u8; 1952]> {
    let spki_at = locate_spki(cert_der)?;
    let (alg, bs) = split_spki(spki_at)?;
    if alg != OID_MLDSA65 || bs.len() != 1 + 1952 || bs[0] != 0 {
        return None;
    }
    let mut out = [0u8; 1952];
    out.copy_from_slice(&bs[1..]);
    Some(out)
}

/// Extract the 65-byte uncompressed SEC1-encoded P-256 public key from a leaf
/// cert DER. Returns `None` on any parse error or if SPKI algorithm is not
/// id-ecPublicKey + secp256r1 (OIDs 1.2.840.10045.2.1 / 1.2.840.10045.3.1.7).
pub fn parse_p256_spki(cert_der: &[u8]) -> Option<[u8; 65]> {
    let spki_at = locate_spki(cert_der)?;
    let (alg, bs) = split_spki(spki_at)?;
    // Algorithm is `id-ecPublicKey` followed by the named-curve OID.
    if alg.len() != OID_EC_PUBLIC_KEY.len() + OID_SECP256R1.len() {
        return None;
    }
    let (oid, params) = alg.split_at(OID_EC_PUBLIC_KEY.len());
    if oid != OID_EC_PUBLIC_KEY {
        return None;
    }
    if params != OID_SECP256R1 {
        return None;
    }
    // BIT STRING content = unused_bits(0) || 0x04 || X(32) || Y(32) = 66 bytes.
    if bs.len() != 1 + 65 {
        return None;
    }
    if bs[0] != 0 {
        return None;
    }
    if bs[1] != 0x04 {
        return None;
    }
    let mut out = [0u8; 65];
    out.copy_from_slice(&bs[1..]);
    Some(out)
}

/// Extract RSA public key components (modulus and exponent) from leaf cert SPKI.
///
/// Accepts only `rsaEncryption` `AlgorithmIdentifier` with DER NULL parameters.
/// Returns `(modulus, modulus_len, exponent)` where modulus is big-endian.
pub fn parse_rsa_spki(cert_der: &[u8]) -> Option<([u8; MAX_RSA_MOD_BYTES], usize, u32)> {
    let spki_at = locate_spki(cert_der)?;
    let (alg, bs) = split_spki(spki_at)?;

    // RSA AlgorithmIdentifier is OID + NULL parameter.
    let expected_alg_len = OID_RSA_ENCRYPTION.len() + 2;
    if alg.len() != expected_alg_len {
        return None;
    }
    let (oid, rest) = alg.split_at(OID_RSA_ENCRYPTION.len());
    if oid != OID_RSA_ENCRYPTION {
        return None;
    }
    if rest != [TAG_NULL, 0x00] {
        return None;
    }

    // BIT STRING content = unused_bits(0) || DER RSAPublicKey.
    if bs.len() < 1 + 8 || bs[0] != 0 {
        return None;
    }
    let rsa_der = &bs[1..];

    // RSAPublicKey ::= SEQUENCE { modulus INTEGER, publicExponent INTEGER }
    let (rsa_seq, trailing) = read_tag(rsa_der, TAG_SEQUENCE)?;
    if !trailing.is_empty() {
        return None;
    }
    let (n_tag, n_contents, after_n) = read_tlv(rsa_seq)?;
    if n_tag != TAG_INTEGER {
        return None;
    }
    let (e_tag, e_contents, after_e) = read_tlv(after_n)?;
    if e_tag != TAG_INTEGER || !after_e.is_empty() {
        return None;
    }

    // INTEGERs are signed in DER. Public keys are positive and may carry a
    // leading 0x00 to force non-negative interpretation; strip exactly one.
    let n = if n_contents.len() >= 2 && n_contents[0] == 0x00 {
        &n_contents[1..]
    } else {
        n_contents
    };
    if n.is_empty() || n.len() > MAX_RSA_MOD_BYTES {
        return None;
    }
    // KEYS-1: refuse sub-2048-bit moduli (see MIN_RSA_MOD_BITS).
    if be_bit_len(n) < MIN_RSA_MOD_BITS {
        return None;
    }

    let e_bytes = if e_contents.len() >= 2 && e_contents[0] == 0x00 {
        &e_contents[1..]
    } else {
        e_contents
    };
    if e_bytes.is_empty() || e_bytes.len() > 4 {
        return None;
    }
    let mut e: u32 = 0;
    for &b in e_bytes {
        e = e.checked_shl(8)?.checked_add(u32::from(b))?;
    }
    if e < 3 || (e & 1) == 0 {
        return None;
    }

    let mut modulus = [0u8; MAX_RSA_MOD_BYTES];
    modulus[..n.len()].copy_from_slice(n);
    Some((modulus, n.len(), e))
}
