//! CMS recipient key wrapping for USB certificate export (RFC 4055 + RFC 5753).
//! Public-key operations only: certificate private keys never enter the kernel.

#![forbid(unsafe_code)]

use alloc::vec::Vec;

use aes::cipher::{BlockEncrypt, KeyInit};
use p256::ecdh::EphemeralSecret;
use p256::elliptic_curve::{sec1::ToSec1Point, Generate};
use rand_core_10::CryptoRng;
use rsa::{BoxedUint, Oaep, PublicKey};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::cms_env::RecipientInfo;
use super::x509_cert_info::{key_usage_allows, CertInfo, Spki};

const RSAES_OAEP_SHA256_ALGORITHM: &[u8] = &[
    0x30, 0x38, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x07, 0x30, 0x2b, 0xa0,
    0x0d, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0xa1, 0x1a,
    0x30, 0x18, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x08, 0x30, 0x0b, 0x06,
    0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01,
];
const EC_PUBLIC_KEY_ALGORITHM: &[u8] = &[
    0x30, 0x09, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01,
];
const DH_SINGLE_PASS_SHA256_KDF_AES256_WRAP: &[u8] = &[
    0x30, 0x15, 0x06, 0x06, 0x2b, 0x81, 0x04, 0x01, 0x0b, 0x01, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86,
    0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x2d,
];
// ECC-CMS-SharedInfo { keyInfo id-aes256-wrap, suppPubInfo [2] 256 bits }.
const ECC_CMS_SHARED_INFO: &[u8] = &[
    0x30, 0x15, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x2d, 0xa2,
    0x06, 0x04, 0x04, 0x00, 0x00, 0x01, 0x00,
];

fn put_length(out: &mut Vec<u8>, length: usize) {
    if length < 128 {
        out.push(length as u8);
        return;
    }
    let mut encoded = [0u8; 8];
    let mut first = encoded.len();
    let mut remaining = length as u64;
    while remaining != 0 {
        first -= 1;
        encoded[first] = remaining as u8;
        remaining >>= 8;
    }
    out.push(0x80 | (encoded.len() - first) as u8);
    out.extend_from_slice(&encoded[first..]);
}

fn tlv(tag: u8, parts: &[&[u8]]) -> Option<Vec<u8>> {
    let content_len = parts
        .iter()
        .try_fold(0usize, |total, part| total.checked_add(part.len()))?;
    let mut out = Vec::new();
    out.push(tag);
    put_length(&mut out, content_len);
    for part in parts {
        out.extend_from_slice(part);
    }
    Some(out)
}

fn issuer_and_serial(recipient: &CertInfo) -> Option<Vec<u8>> {
    if recipient.issuer_der.first() != Some(&0x30)
        || recipient.serial.is_empty()
        || recipient.serial[0] & 0x80 != 0
        || (recipient.serial.len() > 1
            && recipient.serial[0] == 0
            && recipient.serial[1] & 0x80 == 0)
    {
        return None;
    }
    let serial = tlv(0x02, &[&recipient.serial])?;
    tlv(0x30, &[&recipient.issuer_der, &serial])
}

/// RSAES-OAEP with SHA-256 for both the message hash and MGF1, carried in a
/// version-0 KeyTransRecipientInfo identified by issuer and serial.
pub fn rsa_wrap(
    recipient: &CertInfo,
    content_key: &[u8; 32],
    rng: &mut impl CryptoRng,
) -> Option<RecipientInfo> {
    if !key_usage_allows(recipient) {
        return None;
    }
    let Spki::Rsa { modulus, exponent } = &recipient.spki else {
        return None;
    };
    let n = BoxedUint::from_be_slice(modulus, (modulus.len() * 8) as u32).ok()?;
    let e = BoxedUint::from_be_slice(&exponent.to_be_bytes(), 32).ok()?;
    let public_key = PublicKey::new(n, e).ok()?;
    let encrypted = Zeroizing::new(
        public_key
            .encrypt(rng, Oaep::<sha2_11::Sha256>::new(), content_key)
            .ok()?,
    );
    let encrypted = Zeroizing::new(tlv(0x04, &[&encrypted[..]])?);
    let rid = issuer_and_serial(recipient)?;
    let der = tlv(
        0x30,
        &[
            &[0x02, 0x01, 0x00],
            &rid,
            RSAES_OAEP_SHA256_ALGORITHM,
            &encrypted,
        ],
    )?;
    Some(RecipientInfo { der })
}

/// RFC 3394 AES-256 key wrap for the 32-byte GCM content key.
pub(crate) fn aes256_wrap(kek: &[u8; 32], plaintext: &[u8; 32]) -> [u8; 40] {
    let cipher = aes::Aes256::new(kek.into());
    let mut a = Zeroizing::new([0xa6u8; 8]);
    let mut blocks = Zeroizing::new(*plaintext);
    let mut scratch = Zeroizing::new([0u8; 16]);
    for round in 0u64..6 {
        for index in 0..4usize {
            scratch[..8].copy_from_slice(&a[..]);
            scratch[8..].copy_from_slice(&blocks[index * 8..index * 8 + 8]);
            cipher.encrypt_block(aes::Block::from_mut_slice(&mut scratch[..]));
            a.copy_from_slice(&scratch[..8]);
            let counter = (4 * round + index as u64 + 1).to_be_bytes();
            for (byte, counter_byte) in a.iter_mut().zip(counter) {
                *byte ^= counter_byte;
            }
            blocks[index * 8..index * 8 + 8].copy_from_slice(&scratch[8..]);
        }
    }
    let mut wrapped = [0u8; 40];
    wrapped[..8].copy_from_slice(&a[..]);
    wrapped[8..].copy_from_slice(&blocks[..]);
    wrapped
}

/// Ephemeral-static P-256 ECDH, X9.63 SHA-256 KDF over ECC-CMS-SharedInfo,
/// and AES-256 key wrap in a version-3 KeyAgreeRecipientInfo.
pub fn p256_wrap(
    recipient: &CertInfo,
    content_key: &[u8; 32],
    rng: &mut impl CryptoRng,
) -> Option<RecipientInfo> {
    if !key_usage_allows(recipient) {
        return None;
    }
    let Spki::P256 { point } = &recipient.spki else {
        return None;
    };
    let recipient_public = p256::PublicKey::from_sec1_bytes(point).ok()?;
    let ephemeral = EphemeralSecret::generate_from_rng(rng);
    let ephemeral_public = ephemeral.public_key().to_sec1_point(false);
    if ephemeral_public.as_bytes().len() != 65 {
        return None;
    }
    let shared = ephemeral.diffie_hellman(&recipient_public);
    let mut kdf_input = Zeroizing::new(Vec::new());
    kdf_input.extend_from_slice(shared.raw_secret_bytes());
    kdf_input.extend_from_slice(&1u32.to_be_bytes());
    kdf_input.extend_from_slice(ECC_CMS_SHARED_INFO);
    let digest = Zeroizing::new(<[u8; 32]>::from(Sha256::digest(kdf_input.as_slice())));
    let encrypted = Zeroizing::new(aes256_wrap(&digest, content_key));

    let mut public_key_bits = Vec::new();
    public_key_bits.push(0);
    public_key_bits.extend_from_slice(ephemeral_public.as_bytes());
    let public_key_bits = tlv(0x03, &[&public_key_bits])?;
    let originator_key = tlv(0xa1, &[EC_PUBLIC_KEY_ALGORITHM, &public_key_bits])?;
    let originator = tlv(0xa0, &[&originator_key])?;
    let rid = issuer_and_serial(recipient)?;
    let encrypted = Zeroizing::new(tlv(0x04, &[&encrypted[..]])?);
    let recipient_key = Zeroizing::new(tlv(0x30, &[&rid, &encrypted])?);
    let recipient_keys = Zeroizing::new(tlv(0x30, &[&recipient_key])?);
    let der = tlv(
        0xa1,
        &[
            &[0x02, 0x01, 0x03],
            &originator,
            DH_SINGLE_PASS_SHA256_KDF_AES256_WRAP,
            &recipient_keys,
        ],
    )?;
    Some(RecipientInfo { der })
}
