//! WinZip AE-2 AES-256 ZIP entry, produced while streaming (2026-11-16, USB
//! MTP recording export — spec
//! docs/superpowers/specs/2026-11-15-usb-mtp-recording-export-design.md §6,
//! plan docs/superpowers/plans/2026-11-16-mtp-export-service.md Task 1).
//!
//! Why AE-2: it is the only encrypted-archive format that 7-Zip, WinZip,
//! Keka and The Unarchiver all open with no plug-in, and an encrypted copy is
//! what keeps a lost workstation from being a reportable HITECH breach (HHS
//! safe harbor).  Pure leaf: no FS, no RNG — the caller supplies salt,
//! passphrase and the plaintext bytes; host tests in `tests/zip_aes_tests.rs`
//! and an independent decoder (pyzipper, `tools/zip_aes_check.py`) pin it.
//!
//! Layout of the one-entry archive (all little-endian), `n` = name length,
//! `p` = plaintext length:
//!
//! | bytes            | content                                           |
//! |------------------|---------------------------------------------------|
//! | 30 + n + 11      | local file header + name + AES extra field 0x9901  |
//! | 16 + 2           | PBKDF2 salt + password verification value          |
//! | p                | AES-256-CTR ciphertext (stored, not deflated)      |
//! | 10               | HMAC-SHA1 over the ciphertext, truncated           |
//! | 46 + n + 11      | central directory header                           |
//! | 22               | end of central directory record                    |
//!
//! Every size is known from `p` up front, so MTP `GetObjectInfo` reports the
//! exact length and `GetPartialObject` maps straight onto CTR offsets — no
//! encrypted copy is ever written to the device.  AE-2 (not AE-1) puts 0 in
//! the CRC field: the HMAC authenticates, and a plaintext CRC would leak.
//! No Zip64 in v1, hence `MAX_PLAIN`.
//!
//! WinZip quirk worth a comment: the CTR counter block is a 128-bit
//! LITTLE-endian integer starting at 1 (not the NIST big-endian layout).

use alloc::vec::Vec;

use aes::cipher::{KeyIvInit, StreamCipher, StreamCipherSeek};
use hmac::{Hmac, Mac};
use zeroize::Zeroize;

pub const SALT_LEN: usize = 16;
pub const TAG_LEN: usize = 10;
/// Fixed by the AE specification (not tunable: readers hard-code it).
pub const KDF_ITERATIONS: u32 = 1000;
/// Compressed size = p + 28 must fit the 32-bit field (no Zip64 in v1).
pub const MAX_PLAIN: u64 = 0xFFFF_FFFF - 28;

const METHOD_AES: u16 = 99;
const VERSION_NEEDED: u16 = 51;
const VERSION_MADE_BY: u16 = 0x0033;
const EXTRA_LEN: u64 = 11;
const HEADER_FIXED: u64 = 30;
const CENTRAL_FIXED: u64 = 46;
const EOCD_LEN: u64 = 22;
const SALT_PV: u64 = (SALT_LEN + 2) as u64;

type HmacSha1 = Hmac<sha1::Sha1>;
type Aes256CtrLe = ctr::Ctr128LE<aes::Aes256>;

pub fn pbkdf2_sha1(password: &[u8], salt: &[u8], iterations: u32, out: &mut [u8]) {
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password, salt, iterations, out);
}

/// Per-entry keys derived from the session passphrase and the entry salt.
pub struct EntryKeys {
    enc: [u8; 32],
    mac: [u8; 32],
    pub verifier: [u8; 2],
}

impl Drop for EntryKeys {
    fn drop(&mut self) {
        self.enc.zeroize();
        self.mac.zeroize();
    }
}

/// Test hook: the raw AES key (the host test re-derives the keystream with
/// the `aes` crate directly to pin the counter layout).
#[doc(hidden)]
pub fn enc_key(k: &EntryKeys) -> &[u8; 32] {
    &k.enc
}

#[doc(hidden)]
pub fn mac_key(k: &EntryKeys) -> &[u8; 32] {
    &k.mac
}

/// 66 bytes of PBKDF2-HMAC-SHA1 = AES key | HMAC key | 2-byte verifier.
pub fn derive_keys(passphrase: &[u8], salt: &[u8; 16]) -> EntryKeys {
    let mut dk = [0u8; 66];
    pbkdf2_sha1(passphrase, salt, KDF_ITERATIONS, &mut dk);
    let mut k = EntryKeys {
        enc: [0; 32],
        mac: [0; 32],
        verifier: [dk[64], dk[65]],
    };
    k.enc.copy_from_slice(&dk[..32]);
    k.mac.copy_from_slice(&dk[32..64]);
    dk.zeroize();
    k
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub name_len: u64,
    pub plain_len: u64,
}

/// None when the entry cannot be represented: empty / > 255-byte /
/// non-ASCII name (no UTF-8 flag games), or a plaintext past `MAX_PLAIN`.
pub fn layout(name: &str, plain_len: u64) -> Option<Layout> {
    if name.is_empty() || name.len() > 255 || !name.is_ascii() || plain_len > MAX_PLAIN {
        return None;
    }
    Some(Layout {
        name_len: name.len() as u64,
        plain_len,
    })
}

impl Layout {
    /// Offset of the first ciphertext byte.
    pub fn data_start(&self) -> u64 {
        HEADER_FIXED + self.name_len + EXTRA_LEN + SALT_PV
    }
    /// Offset of the 10-byte authentication code.
    pub fn tag_start(&self) -> u64 {
        self.data_start() + self.plain_len
    }
    pub fn total_len(&self) -> u64 {
        self.tag_start() + TAG_LEN as u64 + CENTRAL_FIXED + self.name_len + EXTRA_LEN + EOCD_LEN
    }
}

fn put16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn put32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

/// AE extra field: id 0x9901, size 7, vendor version 2 (AE-2), "AE",
/// strength 3 (AES-256), actual method 0 (stored).
fn aes_extra(v: &mut Vec<u8>) {
    put16(v, 0x9901);
    put16(v, 7);
    put16(v, 0x0002);
    v.extend_from_slice(b"AE");
    v.push(3);
    put16(v, 0);
}

/// Shared tail of the local and central headers after the signature /
/// version fields: flags, method, time, date, crc(0), sizes, name len,
/// extra len.
fn common_fields(v: &mut Vec<u8>, name: &str, plain_len: u64, dos: (u16, u16)) {
    put16(v, 0x0001); // encrypted
    put16(v, METHOD_AES);
    put16(v, dos.0);
    put16(v, dos.1);
    put32(v, 0); // AE-2: CRC not stored
    put32(v, (plain_len + SALT_PV + TAG_LEN as u64) as u32);
    put32(v, plain_len as u32);
    put16(v, name.len() as u16);
    put16(v, EXTRA_LEN as u16);
}

/// Bytes `0..data_start`: local header, name, extra field, salt, verifier.
pub fn local_header(
    name: &str,
    plain_len: u64,
    dos: (u16, u16),
    salt: &[u8; 16],
    verifier: [u8; 2],
) -> Vec<u8> {
    let mut v = Vec::with_capacity(HEADER_FIXED as usize + name.len() + 29);
    put32(&mut v, 0x0403_4b50);
    put16(&mut v, VERSION_NEEDED);
    common_fields(&mut v, name, plain_len, dos);
    v.extend_from_slice(name.as_bytes());
    aes_extra(&mut v);
    v.extend_from_slice(salt);
    v.extend_from_slice(&verifier);
    v
}

/// Bytes `tag_start..total_len`: tag, central directory, end record.
pub fn trailer(name: &str, plain_len: u64, dos: (u16, u16), tag: &[u8; 10]) -> Vec<u8> {
    let n = name.len() as u64;
    let mut v = Vec::with_capacity(TAG_LEN + (CENTRAL_FIXED + n + EXTRA_LEN + EOCD_LEN) as usize);
    v.extend_from_slice(tag);
    put32(&mut v, 0x0201_4b50);
    put16(&mut v, VERSION_MADE_BY);
    put16(&mut v, VERSION_NEEDED);
    common_fields(&mut v, name, plain_len, dos);
    put16(&mut v, 0); // comment length
    put16(&mut v, 0); // disk number start
    put16(&mut v, 0); // internal attributes
    put32(&mut v, 0); // external attributes
    put32(&mut v, 0); // local header offset
    v.extend_from_slice(name.as_bytes());
    aes_extra(&mut v);
    let cd_size = CENTRAL_FIXED + n + EXTRA_LEN;
    let cd_offset = HEADER_FIXED + n + EXTRA_LEN + SALT_PV + plain_len + TAG_LEN as u64;
    put32(&mut v, 0x0605_4b50);
    put16(&mut v, 0);
    put16(&mut v, 0);
    put16(&mut v, 1);
    put16(&mut v, 1);
    put32(&mut v, cd_size as u32);
    put32(&mut v, cd_offset as u32);
    put16(&mut v, 0);
    v
}

/// XOR the AE keystream into `buf`, which holds plaintext (or ciphertext)
/// starting at plaintext offset `offset`.  Seekable, so partial reads in any
/// order produce the same bytes as one sequential pass.
pub fn ctr_apply(keys: &EntryKeys, offset: u64, buf: &mut [u8]) {
    let mut iv = [0u8; 16];
    iv[0] = 1; // little-endian counter, first block = 1
    let mut c = Aes256CtrLe::new(&keys.enc.into(), &iv.into());
    c.seek(offset);
    c.apply_keystream(buf);
}

/// Incremental HMAC-SHA1 over the ciphertext, in order.
pub struct TagState {
    mac: HmacSha1,
}

impl TagState {
    pub fn new(keys: &EntryKeys) -> Self {
        Self {
            mac: <HmacSha1 as Mac>::new_from_slice(&keys.mac).expect("hmac accepts any key length"),
        }
    }
    pub fn update(&mut self, ciphertext: &[u8]) {
        self.mac.update(ciphertext);
    }
    pub fn finish(self) -> [u8; 10] {
        let full = self.mac.finalize().into_bytes();
        let mut t = [0u8; 10];
        t.copy_from_slice(&full[..10]);
        t
    }
}

/// MS-DOS (time, date) in UTC; anything before 1980 clamps to
/// 1980-01-01 00:00:00 (the format's epoch).
pub fn dos_datetime(unix: u64) -> (u16, u16) {
    const EPOCH_1980: u64 = 315_532_800;
    if unix < EPOCH_1980 {
        return (0, (1 << 5) | 1);
    }
    let days = unix / 86_400;
    let rem = unix % 86_400;
    let (y, m, d) = civil_from_days(days);
    let year = y.saturating_sub(1980).min(127) as u16;
    let time =
        ((rem / 3600) as u16) << 11 | (((rem / 60) % 60) as u16) << 5 | ((rem % 60) / 2) as u16;
    (time, year << 9 | (m as u16) << 5 | d as u16)
}

/// Days since 1970-01-01 → (year, month, day); Hinnant's algorithm (kept
/// local so this leaf mounts alone in host tests and the fuzzer).
fn civil_from_days(days: u64) -> (u32, u32, u32) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = (yoe + era * 400 + i64::from(m <= 2)) as u32;
    (y, m, d)
}

/// Reference assembly of the whole archive (tests and the loopback).
pub fn encrypt_whole(
    name: &str,
    plain: &[u8],
    passphrase: &[u8],
    salt: &[u8; 16],
    unix: u64,
) -> Option<Vec<u8>> {
    let l = layout(name, plain.len() as u64)?;
    let keys = derive_keys(passphrase, salt);
    let dos = dos_datetime(unix);
    let mut out = local_header(name, l.plain_len, dos, salt, keys.verifier);
    let start = out.len();
    out.extend_from_slice(plain);
    ctr_apply(&keys, 0, &mut out[start..]);
    let mut t = TagState::new(&keys);
    t.update(&out[start..]);
    out.extend_from_slice(&trailer(name, l.plain_len, dos, &t.finish()));
    Some(out)
}
