//! Bounded X.509 DER metadata extraction for USB certificate recipients and
//! (`validity` only, Plan D Task 3) the board's renewed TLS identity.
//!
//! This parses identity, validity, key usage and public-key material; it does
//! not verify the certificate signature or establish trust. Callers use only
//! certificates from the verified bundle and apply the time/revocation policy.

#![forbid(unsafe_code)]

use alloc::vec::Vec;

use sha2::{Digest, Sha256};

use super::x509_spki::{parse_p256_spki, parse_rsa_spki};

const MAX_CERT_BYTES: usize = 8192;
const KEY_ENCIPHERMENT: u16 = 1 << 2;
const KEY_AGREEMENT: u16 = 1 << 4;
const OID_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x0f];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertInfo {
    pub issuer_der: Vec<u8>,
    pub serial: Vec<u8>,
    pub not_before: u64,
    pub not_after: u64,
    pub key_usage: Option<u16>,
    pub fingerprint: [u8; 32],
    pub spki: Spki,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Spki {
    Rsa { modulus: Vec<u8>, exponent: u32 },
    P256 { point: [u8; 65] },
}

#[derive(Clone, Copy)]
struct Tlv<'a> {
    tag: u8,
    content: &'a [u8],
    encoded: &'a [u8],
    rest: &'a [u8],
}

fn read_tlv(input: &[u8]) -> Option<Tlv<'_>> {
    if input.len() < 2 {
        return None;
    }
    let tag = input[0];
    let first_len = input[1];
    #[allow(clippy::comparison_chain)]
    let (content_len, header_len) = if first_len < 0x80 {
        (usize::from(first_len), 2usize)
    } else if first_len == 0x80 {
        return None;
    } else {
        let octets = usize::from(first_len & 0x7f);
        if octets == 0 || octets > 4 || input.len() < 2usize.checked_add(octets)? {
            return None;
        }
        if input[2] == 0 {
            return None;
        }
        let mut length = 0usize;
        for &octet in &input[2..2 + octets] {
            length = length.checked_mul(256)?.checked_add(usize::from(octet))?;
        }
        if length < 128 {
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
    if tlv.tag != tag {
        return None;
    }
    Some(tlv)
}

fn canonical_nonnegative_integer(content: &[u8]) -> bool {
    if content.is_empty() || content[0] & 0x80 != 0 {
        return false;
    }
    content.len() == 1 || content[0] != 0 || content[1] & 0x80 != 0
}

fn decimal(bytes: &[u8]) -> Option<u32> {
    bytes.iter().try_fold(0u32, |value, &byte| {
        if !byte.is_ascii_digit() {
            return None;
        }
        value.checked_mul(10)?.checked_add(u32::from(byte - b'0'))
    })
}

fn leap_year(year: u32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_before_year(year: u32) -> u64 {
    let previous = u64::from(year - 1);
    365 * previous + previous / 4 - previous / 100 + previous / 400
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
    const MONTH_START: [u32; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let mut month_days = [31u32, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if leap_year(year) {
        month_days[1] = 29;
    }
    if day == 0 || day > month_days[(month - 1) as usize] {
        return None;
    }
    let mut day_of_year = MONTH_START[(month - 1) as usize] + day - 1;
    if month > 2 && leap_year(year) {
        day_of_year += 1;
    }
    let days = days_before_year(year)
        .checked_sub(days_before_year(1970))?
        .checked_add(u64::from(day_of_year))?;
    days.checked_mul(86_400)?
        .checked_add(u64::from(hour) * 3_600 + u64::from(minute) * 60 + u64::from(second))
}

fn parse_time(tlv: Tlv<'_>) -> Option<u64> {
    match (tlv.tag, tlv.content.len()) {
        (0x17, 13) => {
            if tlv.content[12] != b'Z' {
                return None;
            }
            let short_year = decimal(&tlv.content[0..2])?;
            let year = if short_year >= 50 {
                1900 + short_year
            } else {
                2000 + short_year
            };
            unix_time(
                year,
                decimal(&tlv.content[2..4])?,
                decimal(&tlv.content[4..6])?,
                decimal(&tlv.content[6..8])?,
                decimal(&tlv.content[8..10])?,
                decimal(&tlv.content[10..12])?,
            )
        }
        (0x18, 15) => {
            if tlv.content[14] != b'Z' {
                return None;
            }
            unix_time(
                decimal(&tlv.content[0..4])?,
                decimal(&tlv.content[4..6])?,
                decimal(&tlv.content[6..8])?,
                decimal(&tlv.content[8..10])?,
                decimal(&tlv.content[10..12])?,
                decimal(&tlv.content[12..14])?,
            )
        }
        _ => None,
    }
}

fn parse_validity(tlv: Tlv<'_>) -> Option<(u64, u64)> {
    let not_before = read_tag(tlv.content, 0x17).or_else(|| read_tag(tlv.content, 0x18))?;
    let not_after = read_tag(not_before.rest, 0x17).or_else(|| read_tag(not_before.rest, 0x18))?;
    if !not_after.rest.is_empty() {
        return None;
    }
    Some((parse_time(not_before)?, parse_time(not_after)?))
}

fn parse_key_usage(extension_der: &[u8]) -> Option<u16> {
    let bit_string = read_tag(extension_der, 0x03)?;
    if !bit_string.rest.is_empty() || bit_string.content.is_empty() {
        return None;
    }
    let unused = usize::from(bit_string.content[0]);
    let bits = &bit_string.content[1..];
    if unused > 7 || bits.is_empty() || bits.len() > 2 {
        return None;
    }
    if unused != 0 {
        let padding_mask = (1u8 << unused) - 1;
        if bits[bits.len() - 1] & padding_mask != 0 {
            return None;
        }
    }
    let used_bits = bits.len().checked_mul(8)?.checked_sub(unused)?;
    if used_bits == 0 || used_bits > 9 || bits[bits.len() - 1] == 0 {
        return None;
    }
    let mut usage = 0u16;
    for bit in 0..used_bits {
        if bits[bit / 8] & (0x80 >> (bit % 8)) != 0 {
            usage |= 1u16 << bit;
        }
    }
    Some(usage)
}

fn parse_extensions(tlv: Tlv<'_>) -> Option<Option<u16>> {
    let extensions = read_tag(tlv.content, 0x30)?;
    if !extensions.rest.is_empty() {
        return None;
    }
    let mut remaining = extensions.content;
    let mut key_usage = None;
    while !remaining.is_empty() {
        let extension = read_tag(remaining, 0x30)?;
        remaining = extension.rest;
        let oid = read_tag(extension.content, 0x06)?;
        if oid.content.is_empty() {
            return None;
        }
        let mut fields = oid.rest;
        if fields.first() == Some(&0x01) {
            let critical = read_tag(fields, 0x01)?;
            if critical.content.len() != 1
                || (critical.content[0] != 0 && critical.content[0] != 0xff)
            {
                return None;
            }
            fields = critical.rest;
        }
        let value = read_tag(fields, 0x04)?;
        if !value.rest.is_empty() {
            return None;
        }
        if oid.content == OID_KEY_USAGE {
            if key_usage.is_some() {
                return None;
            }
            key_usage = Some(parse_key_usage(value.content)?);
        }
    }
    Some(key_usage)
}

/// The TBS fields up to and including `validity`, shared by [`parse`] and
/// [`validity`] so both walk the certificate with the same strict DER rules.
struct Head<'a> {
    serial: Tlv<'a>,
    issuer: Tlv<'a>,
    not_before: u64,
    not_after: u64,
    /// TBS content after `validity` (subject, SPKI, unique ids, extensions).
    rest: &'a [u8],
}

fn parse_head(cert_der: &[u8]) -> Option<Head<'_>> {
    if cert_der.is_empty() || cert_der.len() > MAX_CERT_BYTES {
        return None;
    }
    let certificate = read_tag(cert_der, 0x30)?;
    if !certificate.rest.is_empty() {
        return None;
    }
    let tbs = read_tag(certificate.content, 0x30)?;
    let signature_algorithm = read_tag(tbs.rest, 0x30)?;
    let signature = read_tag(signature_algorithm.rest, 0x03)?;
    if !signature.rest.is_empty() {
        return None;
    }

    let mut fields = tbs.content;
    if fields.first() == Some(&0xa0) {
        let version = read_tag(fields, 0xa0)?;
        let integer = read_tag(version.content, 0x02)?;
        if !integer.rest.is_empty()
            || !canonical_nonnegative_integer(integer.content)
            || integer.content.len() != 1
            || integer.content[0] > 2
        {
            return None;
        }
        fields = version.rest;
    }
    let serial = read_tag(fields, 0x02)?;
    if !canonical_nonnegative_integer(serial.content) {
        return None;
    }
    let signature_algorithm = read_tag(serial.rest, 0x30)?;
    let issuer = read_tag(signature_algorithm.rest, 0x30)?;
    let validity = read_tag(issuer.rest, 0x30)?;
    let (not_before, not_after) = parse_validity(validity)?;
    Some(Head {
        serial,
        issuer,
        not_before,
        not_after,
        rest: validity.rest,
    })
}

/// The full subject Name TLV (tag + length + content), for any SPKI.
/// 2026-12-01 (zero-trust bundle policy): the bundle's issuing CAs are keyed
/// by sha256(subject DER) and compared against sha256(leaf issuer DER), so a
/// revoked serial is honoured only for a chain the bundle itself lists.
/// Independent of [`parse`]'s RSA / P-256 SPKI restriction: CA keys may be
/// Ed25519.
pub fn subject_der(cert_der: &[u8]) -> Option<&[u8]> {
    let head = parse_head(cert_der)?;
    Some(read_tag(head.rest, 0x30)?.encoded)
}

/// `(serial INTEGER content, issuer Name TLV)` for any SPKI (2026-12-01):
/// the mTLS leaf fields the bundle client policy needs.  [`parse`] would
/// refuse an Ed25519 client leaf (CMS recipients are RSA / P-256 only) and
/// the policy fails closed on a refusal, so the TLS path uses this instead.
pub fn serial_and_issuer(cert_der: &[u8]) -> Option<(&[u8], &[u8])> {
    let head = parse_head(cert_der)?;
    Some((head.serial.content, head.issuer.encoded))
}

/// `(notBefore, notAfter)` in Unix seconds, for any SPKI (Plan D Task 3,
/// 2026-11-26: the board's own Ed25519 / P-256 TLS identity, which [`parse`]
/// refuses because CMS recipients are RSA / P-256 only).  Same bounds and
/// DER strictness as [`parse`]; no signature check, no trust decision.
pub fn validity(cert_der: &[u8]) -> Option<(u64, u64)> {
    let head = parse_head(cert_der)?;
    Some((head.not_before, head.not_after))
}

/// Extract the fields needed by CMS recipient wrapping and bundle policy.
/// Returns `None` for non-DER, trailing data, certificates over 8192 bytes,
/// malformed fields, times outside the Unix `u64` range, and unsupported SPKIs.
pub fn parse(cert_der: &[u8]) -> Option<CertInfo> {
    let Head {
        serial,
        issuer,
        not_before,
        not_after,
        rest,
    } = parse_head(cert_der)?;
    let subject = read_tag(rest, 0x30)?;
    let spki_tlv = read_tag(subject.rest, 0x30)?;

    let mut remaining = spki_tlv.rest;
    let mut issuer_unique_id = false;
    let mut subject_unique_id = false;
    loop {
        match remaining.first() {
            Some(0x81) if !issuer_unique_id => {
                issuer_unique_id = true;
                remaining = read_tlv(remaining)?.rest;
            }
            Some(0x82) if !subject_unique_id => {
                subject_unique_id = true;
                remaining = read_tlv(remaining)?.rest;
            }
            _ => break,
        }
    }
    let key_usage = if remaining.is_empty() {
        None
    } else {
        let extensions = read_tag(remaining, 0xa3)?;
        if !extensions.rest.is_empty() {
            return None;
        }
        parse_extensions(extensions)?
    };

    let spki = if let Some((modulus, modulus_len, exponent)) = parse_rsa_spki(cert_der) {
        Spki::Rsa {
            modulus: modulus.get(..modulus_len)?.to_vec(),
            exponent,
        }
    } else if let Some(point) = parse_p256_spki(cert_der) {
        Spki::P256 { point }
    } else {
        return None;
    };
    let mut fingerprint = [0u8; 32];
    fingerprint.copy_from_slice(&Sha256::digest(cert_der));
    Some(CertInfo {
        issuer_der: issuer.encoded.to_vec(),
        serial: serial.content.to_vec(),
        not_before,
        not_after,
        key_usage,
        fingerprint,
        spki,
    })
}

pub fn key_usage_allows(info: &CertInfo) -> bool {
    let Some(usage) = info.key_usage else {
        return true;
    };
    match info.spki {
        Spki::Rsa { .. } => usage & KEY_ENCIPHERMENT != 0,
        Spki::P256 { .. } => usage & KEY_AGREEMENT != 0,
    }
}
