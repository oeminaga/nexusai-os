//! CMS AuthEnvelopedData with AES-256-GCM (RFC 5083 + RFC 5084), streamed
//! for the USB certificate export (2026-11-24).
//!
//! This is a pure `core` + `alloc` leaf: the caller supplies an already-encoded
//! [`RecipientInfo`], the content key, IV and bytes.  It performs no filesystem
//! access, random-number generation or recipient key handling.  Sizes are known
//! before encryption, ciphertext reads can seek to any offset, and the tag is
//! accumulated during one ordered prepare pass.
//!
//! [`header`] encodes the caller's per-file IV directly in `GCMParameters`;
//! the same IV must be passed to [`apply_keystream`] and [`TagState`].  GCM's
//! 32-bit content counter space limits every object to [`MAX_CONTENT_LEN`].

#![forbid(unsafe_code)]

use alloc::vec::Vec;

use aes::cipher::{BlockEncrypt, KeyInit, KeyIvInit, StreamCipher, StreamCipherSeek};
use ghash::{universal_hash::UniversalHash, GHash};
use zeroize::{Zeroize, Zeroizing};

/// NIST SP 800-38D's content limit: (2^39 - 256) bits, or 2^36 - 32 bytes.
pub const MAX_CONTENT_LEN: u64 = (1 << 36) - 32;
const MAX_RECIPIENTS: usize = 16;
const MAC_TLV_LEN: u64 = 18;
const ID_DATA: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x01,
];
const ID_AUTH_ENVELOPED_DATA: &[u8] = &[
    0x06, 0x0b, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x10, 0x01, 0x17,
];

// AlgorithmIdentifier { id-aes256-GCM, GCMParameters { nonce, ICVlen = 16 } },
// split around the nonce so header() writes the supplied IV directly.  ICVlen
// is explicit because 16 differs from the DEFAULT 12.
const AES256_GCM_ALGORITHM_LEN: u64 = 32;
const AES256_GCM_ALGORITHM_PREFIX: &[u8] = &[
    0x30, 0x1e, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x2e, 0x30, 0x11, 0x04,
    0x0c,
];
const AES256_GCM_ICVLEN: &[u8] = &[0x02, 0x01, 0x10];

/// An opaque, complete DER encoding supplied by the recipient wrapper.
pub struct RecipientInfo {
    pub der: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub header_len: u64,
    pub content_start: u64,
    pub tag_start: u64,
    pub total_len: u64,
}

struct Sizes {
    layout: Layout,
    recipients_content_len: u64,
    auth_enveloped_data_len: u64,
    auth_enveloped_data_content_len: u64,
    encrypted_content_info_content_len: u64,
    content_info_content_len: u64,
}

fn der_length_len(len: u64) -> u64 {
    if len < 128 {
        1
    } else {
        1 + u64::from((64 - len.leading_zeros() + 7) / 8)
    }
}

fn der_tlv_len(content_len: u64) -> Option<u64> {
    1u64.checked_add(der_length_len(content_len))?
        .checked_add(content_len)
}

fn sizes(plain_len: u64, recipients: &[RecipientInfo]) -> Option<Sizes> {
    if plain_len > MAX_CONTENT_LEN || recipients.is_empty() || recipients.len() > MAX_RECIPIENTS {
        return None;
    }

    let recipients_content_len = recipients.iter().try_fold(0u64, |total, recipient| {
        total.checked_add(recipient.der.len() as u64)
    })?;
    let recipient_infos_len = der_tlv_len(recipients_content_len)?;
    let encrypted_content_len = der_tlv_len(plain_len)?;
    let encrypted_content_info_content_len = (ID_DATA.len() as u64)
        .checked_add(AES256_GCM_ALGORITHM_LEN)?
        .checked_add(encrypted_content_len)?;
    let encrypted_content_info_len = der_tlv_len(encrypted_content_info_content_len)?;
    // version (INTEGER 0), recipientInfos, authEncryptedContentInfo, mac;
    // originatorInfo, authAttrs and unauthAttrs are absent.
    let auth_enveloped_data_content_len = 3u64
        .checked_add(recipient_infos_len)?
        .checked_add(encrypted_content_info_len)?
        .checked_add(MAC_TLV_LEN)?;
    let auth_enveloped_data_len = der_tlv_len(auth_enveloped_data_content_len)?;
    let explicit_len = der_tlv_len(auth_enveloped_data_len)?;
    let content_info_content_len =
        (ID_AUTH_ENVELOPED_DATA.len() as u64).checked_add(explicit_len)?;
    let total_len = der_tlv_len(content_info_content_len)?;
    let tag_start = total_len.checked_sub(MAC_TLV_LEN)?;
    let header_len = tag_start.checked_sub(plain_len)?;

    Some(Sizes {
        layout: Layout {
            header_len,
            content_start: header_len,
            tag_start,
            total_len,
        },
        recipients_content_len,
        auth_enveloped_data_len,
        auth_enveloped_data_content_len,
        encrypted_content_info_content_len,
        content_info_content_len,
    })
}

/// Exact object offsets, including every outer DER length-of-length octet.
/// Returns `None` when `plain_len` exceeds [`MAX_CONTENT_LEN`], the recipient
/// set is empty/oversized, or size arithmetic overflows.
pub fn layout(plain_len: u64, recipients: &[RecipientInfo]) -> Option<Layout> {
    Some(sizes(plain_len, recipients)?.layout)
}

fn put_length(out: &mut Vec<u8>, len: u64) {
    if len < 128 {
        out.push(len as u8);
        return;
    }
    let bytes = len.to_be_bytes();
    let first = bytes
        .iter()
        .position(|&byte| byte != 0)
        .unwrap_or(bytes.len() - 1);
    let count = bytes.len() - first;
    out.push(0x80 | count as u8);
    out.extend_from_slice(&bytes[first..]);
}

fn put_header(out: &mut Vec<u8>, tag: u8, content_len: u64) {
    out.push(tag);
    put_length(out, content_len);
}

/// Everything before the ciphertext, with `iv` encoded in `GCMParameters`.
/// Append `plain_len` ciphertext octets, then `04 10` and the 16-byte tag to
/// complete the object.  Returns an empty vector when `plain_len` exceeds
/// [`MAX_CONTENT_LEN`], the recipient set is empty/oversized, or size
/// arithmetic overflows.
pub fn header(plain_len: u64, recipients: &[RecipientInfo], iv: &[u8; 12]) -> Vec<u8> {
    let Some(sizes) = sizes(plain_len, recipients) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(sizes.layout.header_len as usize);

    put_header(&mut out, 0x30, sizes.content_info_content_len);
    out.extend_from_slice(ID_AUTH_ENVELOPED_DATA);
    put_header(&mut out, 0xa0, sizes.auth_enveloped_data_len);
    put_header(&mut out, 0x30, sizes.auth_enveloped_data_content_len);
    out.extend_from_slice(&[0x02, 0x01, 0x00]);
    put_header(&mut out, 0x31, sizes.recipients_content_len);

    // RecipientInfos is a SET OF: DER orders complete encodings octetwise.
    let mut encoded = recipients
        .iter()
        .map(|recipient| recipient.der.as_slice())
        .collect::<Vec<_>>();
    encoded.sort_unstable();
    for recipient in encoded {
        out.extend_from_slice(recipient);
    }

    put_header(&mut out, 0x30, sizes.encrypted_content_info_content_len);
    out.extend_from_slice(ID_DATA);
    out.extend_from_slice(AES256_GCM_ALGORITHM_PREFIX);
    out.extend_from_slice(iv);
    out.extend_from_slice(AES256_GCM_ICVLEN);
    // IMPLICIT encryptedContent keeps the OCTET STRING contents but replaces
    // its universal tag with primitive [0], as OpenSSL's definite DER does.
    put_header(&mut out, 0x80, plain_len);
    debug_assert_eq!(out.len() as u64, sizes.layout.header_len);
    out
}

type Aes256GcmCtr = ctr::Ctr32BE<aes::Aes256>;

/// XOR GCM's content keystream into `buf` at any plaintext byte offset.
/// J0 = IV || 0^31 || 1, so content encryption starts at counter block 2.
/// The caller must ensure `offset + buf.len() <= MAX_CONTENT_LEN`; an empty
/// buffer may start at exactly [`MAX_CONTENT_LEN`].  This keeps the 32-bit
/// counter away from its prohibited wrap and the `ctr` crate's seek limit.
pub fn apply_keystream(key: &[u8; 32], iv: &[u8; 12], offset: u64, buf: &mut [u8]) {
    debug_assert!(
        offset <= MAX_CONTENT_LEN && (buf.len() as u64) <= MAX_CONTENT_LEN - offset,
        "GCM content range exceeds MAX_CONTENT_LEN"
    );
    let mut counter = [0u8; 16];
    counter[..12].copy_from_slice(iv);
    counter[15] = 2;
    let mut cipher = Aes256GcmCtr::new(key.into(), &counter.into());
    cipher.seek(offset);
    cipher.apply_keystream(buf);
}

/// Ordered GHASH over ciphertext, with no associated data.  A local partial
/// block is essential: `GHash::update_padded` pads each call, while GCM pads
/// only the final ciphertext block, not arbitrary caller chunk boundaries.
/// The mask/pending fields and every constructor temporary are Zeroizing;
/// dropping the state also replaces GHASH with a zero-key instance so the
/// polyval backend's enabled Drop erasure runs for the live authentication key.
pub struct TagState {
    ghash: GHash,
    tag_mask: Zeroizing<ghash::Block>,
    pending: Zeroizing<[u8; 16]>,
    pending_len: usize,
    ciphertext_len: u64,
}

impl TagState {
    pub fn new(key: &[u8; 32], iv: &[u8; 12]) -> Self {
        let cipher = aes::Aes256::new(key.into());
        let mut hash_key = Zeroizing::new(ghash::Key::default());
        cipher.encrypt_block(&mut *hash_key);

        let mut j0 = Zeroizing::new(ghash::Block::default());
        j0[..12].copy_from_slice(iv);
        j0[15] = 1;
        let mut tag_mask = Zeroizing::new(*j0);
        cipher.encrypt_block(&mut *tag_mask);

        Self {
            ghash: GHash::new(&hash_key),
            tag_mask,
            pending: Zeroizing::new([0; 16]),
            pending_len: 0,
            ciphertext_len: 0,
        }
    }

    pub fn update(&mut self, ciphertext: &[u8]) {
        self.ciphertext_len = self
            .ciphertext_len
            .checked_add(ciphertext.len() as u64)
            .expect("GCM ciphertext length overflow");
        let mut input = ciphertext;

        if self.pending_len != 0 {
            let take = (16 - self.pending_len).min(input.len());
            self.pending[self.pending_len..self.pending_len + take].copy_from_slice(&input[..take]);
            self.pending_len += take;
            input = &input[take..];
            if self.pending_len != 16 {
                return;
            }
            self.ghash.update_padded(&self.pending[..]);
            self.pending.zeroize();
            self.pending_len = 0;
        }

        let full_len = input.len() - input.len() % 16;
        self.ghash.update_padded(&input[..full_len]);
        if full_len != input.len() {
            self.pending[..input.len() - full_len].copy_from_slice(&input[full_len..]);
            self.pending_len = input.len() - full_len;
        }
    }

    pub fn finish(mut self) -> [u8; 16] {
        if self.pending_len != 0 {
            self.ghash.update_padded(&self.pending[..self.pending_len]);
        }
        let ciphertext_bits = self
            .ciphertext_len
            .checked_mul(8)
            .expect("GCM ciphertext bit length overflow");
        let mut lengths = Zeroizing::new(ghash::Block::default());
        lengths[8..].copy_from_slice(&ciphertext_bits.to_be_bytes());
        self.ghash.update(core::slice::from_ref(&*lengths));

        // `finalize` consumes its input. Clone so `self` and its live state
        // still pass through Drop; the consumed clone is erased on its drop.
        let mut tag = Zeroizing::new(self.ghash.clone().finalize());
        for (byte, mask) in tag.iter_mut().zip(self.tag_mask.iter()) {
            *byte ^= mask;
        }
        let mut output = [0u8; 16];
        output.copy_from_slice(&tag);
        output
    }
}

impl Drop for TagState {
    fn drop(&mut self) {
        self.ghash = GHash::new(&ghash::Key::default());
        self.pending_len.zeroize();
        self.ciphertext_len.zeroize();
    }
}

pub fn tag(key: &[u8; 32], iv: &[u8; 12], ciphertext: &[u8]) -> [u8; 16] {
    let mut state = TagState::new(key, iv);
    state.update(ciphertext);
    state.finish()
}
