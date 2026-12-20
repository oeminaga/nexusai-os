// SPDX-License-Identifier: GPL-2.0-only
//! WPA3 / PMF / OWE key algorithms for the software station (2026-12-17,
//! pure, host-tested in `tests/wifi_security_tests.rs` and
//! `tests/kernel_unit_tests.rs`; BOARD-UNVERIFIED as part of the RTL8852BE
//! Wi-Fi path).
//!
//! - AES-128-CMAC (RFC 4493): EAPOL-Key MIC for the SHA-256 AKMs and the
//!   BIP-CMAC-128 group management MIC (12.5.4).
//! - KDF-SHA-256 (12.7.1.6.2): PTK derivation for AKMs 6, 8 and 18, SAE's
//!   hunting-and-pecking value and its KCK/PMK split.
//! - HKDF-SHA-256 (RFC 5869): SAE hash-to-element and the OWE PMK.
//! - [`Akm`]: which PTK function, MIC function and key descriptor version
//!   an AKM uses (Table 12-11), so the 4-way handshake is written once.
//! - BIP: MMIE build/verify for broadcast robust management frames.
//!
//! Section numbers are IEEE 802.11-2020.  Side channels are out of scope
//! (SECURITY.md); nothing here is claimed to be constant time.

use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
use aes::Aes128;
use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// AKM suites the station implements (00-0F-AC:n).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Akm {
    /// 2: PSK, HMAC-SHA1 PRF, descriptor version 2.
    Psk,
    /// 6: PSK-SHA256, KDF-SHA256, AES-CMAC MIC, descriptor version 3.
    PskSha256,
    /// 8: SAE, KDF-SHA256, AES-CMAC MIC, descriptor version 0.
    Sae,
    /// 18: OWE (group 19), KDF-SHA256, HMAC-SHA256-128 MIC, version 0.
    Owe,
    /// 1: IEEE 802.1X (WPA2-Enterprise), PMK = first 32 octets of the EAP
    /// MSK, HMAC-SHA1 PRF + MIC, descriptor version 2 (2026-12-17).
    Eap,
    /// 5: IEEE 802.1X-SHA256 (WPA3-Enterprise with PMF required), KDF-SHA256,
    /// AES-CMAC MIC, descriptor version 3.
    EapSha256,
}

impl Akm {
    /// Console name (`wifi status sec=`).
    pub fn name(self) -> &'static str {
        match self {
            Akm::Psk => "wpa2-psk",
            Akm::PskSha256 => "wpa2-psk-sha256",
            Akm::Sae => "wpa3-sae",
            Akm::Owe => "owe",
            Akm::Eap => "wpa2-enterprise",
            Akm::EapSha256 => "wpa3-enterprise",
        }
    }
    pub fn suite(self) -> u8 {
        match self {
            Akm::Psk => 2,
            Akm::PskSha256 => 6,
            Akm::Sae => 8,
            Akm::Owe => 18,
            Akm::Eap => 1,
            Akm::EapSha256 => 5,
        }
    }
    /// Key Information bits 0..2 (12.7.2): 2 = HMAC-SHA1/AES, 3 =
    /// AES-CMAC/AES, 0 = AKM-defined.
    pub fn key_desc_version(self) -> u16 {
        match self {
            Akm::Psk | Akm::Eap => 2,
            Akm::PskSha256 | Akm::EapSha256 => 3,
            Akm::Sae | Akm::Owe => 0,
        }
    }
    /// Uses the SHA-256 KDF for the PTK (every AKM but plain PSK).
    pub fn sha256_kdf(self) -> bool {
        !matches!(self, Akm::Psk | Akm::Eap)
    }
    /// The PMK comes from an 802.1X EAP exchange (AKMs 1 and 5).
    pub fn is_8021x(self) -> bool {
        matches!(self, Akm::Eap | Akm::EapSha256)
    }
    /// PMF is mandatory with this AKM (SAE, OWE).
    pub fn requires_pmf(self) -> bool {
        matches!(self, Akm::Sae | Akm::Owe)
    }
    /// EAPOL-Key MIC (16 octets) over `frame` with the MIC field zeroed.
    pub fn eapol_mic(self, kck: &[u8; 16], frame: &[u8]) -> [u8; 16] {
        match self {
            Akm::Psk | Akm::Eap => super::wpa2_ccmp::eapol_mic(kck, frame),
            Akm::PskSha256 | Akm::Sae | Akm::EapSha256 => aes_cmac(kck, frame),
            Akm::Owe => {
                let mut m = <HmacSha256 as Mac>::new_from_slice(kck).expect("hmac key");
                m.update(frame);
                let r = m.finalize().into_bytes();
                let mut o = [0u8; 16];
                o.copy_from_slice(&r[..16]);
                o
            }
        }
    }
}

fn enc(c: &Aes128, b: &mut [u8; 16]) {
    let mut g = GenericArray::clone_from_slice(b);
    c.encrypt_block(&mut g);
    b.copy_from_slice(&g);
}

fn dbl(b: &[u8; 16]) -> [u8; 16] {
    let mut o = [0u8; 16];
    let mut carry = 0u8;
    for i in (0..16).rev() {
        o[i] = (b[i] << 1) | carry;
        carry = b[i] >> 7;
    }
    if b[0] & 0x80 != 0 {
        o[15] ^= 0x87;
    }
    o
}

/// AES-128-CMAC (RFC 4493) over the concatenation of `parts`.
pub fn aes_cmac_parts(key: &[u8; 16], parts: &[&[u8]]) -> [u8; 16] {
    let c = Aes128::new(GenericArray::from_slice(key));
    let mut l = [0u8; 16];
    enc(&c, &mut l);
    let k1 = dbl(&l);
    let k2 = dbl(&k1);
    let total: usize = parts.iter().map(|p| p.len()).sum();
    let mut x = [0u8; 16];
    let mut blk = [0u8; 16];
    let mut fill = 0usize;
    let mut seen = 0usize;
    for p in parts {
        for &byte in p.iter() {
            // Hold back the final block: it is mixed with K1 or K2.
            if fill == 16 {
                for i in 0..16 {
                    x[i] ^= blk[i];
                }
                enc(&c, &mut x);
                fill = 0;
            }
            blk[fill] = byte;
            fill += 1;
            seen += 1;
        }
    }
    debug_assert_eq!(seen, total);
    if fill == 16 && total > 0 {
        for i in 0..16 {
            x[i] ^= blk[i] ^ k1[i];
        }
    } else {
        blk[fill] = 0x80;
        for b in blk.iter_mut().skip(fill + 1) {
            *b = 0;
        }
        for i in 0..16 {
            x[i] ^= blk[i] ^ k2[i];
        }
    }
    enc(&c, &mut x);
    x
}

pub fn aes_cmac(key: &[u8; 16], msg: &[u8]) -> [u8; 16] {
    aes_cmac_parts(key, &[msg])
}

pub fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut m = <HmacSha256 as Mac>::new_from_slice(key).expect("hmac key");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

/// KDF-SHA-256 (12.7.1.6.2): HMAC-SHA256(K, i || label || context ||
/// Length) for i = 1.., i and Length (bits) as 16-bit little endian.
/// `out.len()` is the length in octets.
pub fn kdf_sha256(key: &[u8], label: &[u8], context: &[&[u8]], out: &mut [u8]) {
    let bits = (out.len() * 8) as u16;
    let mut i = 1u16;
    let mut pos = 0;
    while pos < out.len() {
        let mut m = <HmacSha256 as Mac>::new_from_slice(key).expect("hmac key");
        m.update(&i.to_le_bytes());
        m.update(label);
        for c in context {
            m.update(c);
        }
        m.update(&bits.to_le_bytes());
        let d = m.finalize().into_bytes();
        let n = (out.len() - pos).min(32);
        out[pos..pos + n].copy_from_slice(&d[..n]);
        pos += n;
        i += 1;
    }
}

/// HKDF-Extract with SHA-256 (RFC 5869); `ikm` is the concatenation.
pub fn hkdf_extract(salt: &[u8], ikm: &[&[u8]]) -> [u8; 32] {
    hmac_sha256(salt, ikm)
}

/// HKDF-Expand with SHA-256 (RFC 5869).  `out.len()` <= 255 * 32.
pub fn hkdf_expand(prk: &[u8; 32], info: &[u8], out: &mut [u8]) {
    let mut t = [0u8; 32];
    let mut tl = 0;
    let mut pos = 0;
    let mut i = 1u8;
    while pos < out.len() {
        t = hmac_sha256(prk, &[&t[..tl], info, &[i]]);
        tl = 32;
        let n = (out.len() - pos).min(32);
        out[pos..pos + n].copy_from_slice(&t[..n]);
        pos += n;
        i = i.wrapping_add(1);
    }
}

/// PTK for the SHA-256 AKMs (12.7.1.3, KDF-SHA-256): 48 octets = KCK |
/// KEK | TK (CCMP-128; KCK and KEK are 128 bits for AKMs 6, 8 and 18 on
/// group 19).  Context = Min(AA,SPA) || Max(AA,SPA) || Min(ANonce,SNonce)
/// || Max(ANonce,SNonce).  Plain PSK (AKM 2) keeps the SHA-1 PRF in
/// `wifi_sta::derive_ptk`.
pub fn derive_ptk_sha256(
    pmk: &[u8; 32],
    aa: [u8; 6],
    spa: [u8; 6],
    anonce: &[u8; 32],
    snonce: &[u8; 32],
) -> [u8; 48] {
    let (lo, hi) = if aa <= spa { (aa, spa) } else { (spa, aa) };
    let (nl, nh) = if anonce <= snonce {
        (anonce, snonce)
    } else {
        (snonce, anonce)
    };
    let mut ptk = [0u8; 48];
    kdf_sha256(
        pmk,
        b"Pairwise key expansion",
        &[&lo, &hi, nl, nh],
        &mut ptk,
    );
    ptk
}

// ── BIP-CMAC-128 (12.5.4) ────────────────────────────────────────────

/// Management MIC element (9.4.2.54): ID 76, length 16.
pub const IE_MMIE: u8 = 76;
pub const MMIE_LEN: usize = 18;

/// BIP AAD: FC with Retry, PwrMgt and MoreData masked, then A1 A2 A3.
fn bip_aad(h: &[u8]) -> [u8; 20] {
    let mut a = [0u8; 20];
    a[0] = h[0];
    a[1] = h[1] & !0x38;
    a[2..20].copy_from_slice(&h[4..22]);
    a
}

/// BIP-CMAC-128 MIC (64 bits) over a 24-byte header + body whose MMIE
/// MIC field is zero.
pub fn bip_mic(igtk: &[u8; 16], frame: &[u8]) -> [u8; 8] {
    let aad = bip_aad(frame);
    let m = aes_cmac_parts(igtk, &[&aad, &frame[24..]]);
    let mut o = [0u8; 8];
    o.copy_from_slice(&m[..8]);
    o
}

/// Append an MMIE (key id, IPN, MIC) to the frame in `buf[..len]`.
/// Returns the new length.
pub fn bip_protect(
    igtk: &[u8; 16],
    key_id: u16,
    ipn: u64,
    buf: &mut [u8],
    len: usize,
) -> Option<usize> {
    if len < 24 {
        return None;
    }
    let m = buf.get_mut(len..len + MMIE_LEN)?;
    m[0] = IE_MMIE;
    m[1] = 16;
    m[2..4].copy_from_slice(&key_id.to_le_bytes());
    m[4..10].copy_from_slice(&ipn.to_le_bytes()[..6]);
    m[10..18].fill(0);
    let mic = bip_mic(igtk, &buf[..len + MMIE_LEN]);
    buf[len + 10..len + 18].copy_from_slice(&mic);
    Some(len + MMIE_LEN)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BipError {
    /// No MMIE as the last element.
    NoMmie,
    /// The MMIE names another key id.
    KeyId,
    Replay,
    BadMic,
}

/// Check the MMIE at the end of a broadcast robust management frame
/// (24-byte header).  `last` = highest IPN accepted so far.  Returns the
/// frame's IPN.
pub fn bip_verify(
    igtk: &[u8; 16],
    key_id: u16,
    last: Option<u64>,
    frame: &[u8],
) -> Result<u64, BipError> {
    if frame.len() < 24 + MMIE_LEN {
        return Err(BipError::NoMmie);
    }
    let m = &frame[frame.len() - MMIE_LEN..];
    if m[0] != IE_MMIE || m[1] != 16 {
        return Err(BipError::NoMmie);
    }
    if u16::from_le_bytes([m[2], m[3]]) != key_id {
        return Err(BipError::KeyId);
    }
    let mut ib = [0u8; 8];
    ib[..6].copy_from_slice(&m[4..10]);
    let ipn = u64::from_le_bytes(ib);
    if last.is_some_and(|l| ipn <= l) {
        return Err(BipError::Replay);
    }
    let mut c = [0u8; 2400];
    let n = frame.len();
    if n > c.len() {
        return Err(BipError::BadMic);
    }
    c[..n].copy_from_slice(frame);
    c[n - 8..n].fill(0);
    let mic = bip_mic(igtk, &c[..n]);
    let mut d = 0u8;
    for i in 0..8 {
        d |= mic[i] ^ frame[n - 8 + i];
    }
    if d != 0 {
        return Err(BipError::BadMic);
    }
    Ok(ipn)
}

/// IGTK KDE (12.7.2, OUI 00-0F-AC type 9) in decrypted Key Data:
/// (key id, IPN, IGTK).
pub fn find_igtk(kd: &[u8]) -> Option<(u16, u64, [u8; 16])> {
    let mut p = 0;
    while p + 2 <= kd.len() {
        let t = kd[p];
        let n = kd[p + 1] as usize;
        if t == 0xDD && n == 0 {
            break;
        }
        let v = kd.get(p + 2..p + 2 + n)?;
        if t == 0xDD && n >= 4 + 2 + 6 + 16 && v[..4] == [0x00, 0x0F, 0xAC, 0x09] {
            let id = u16::from_le_bytes([v[4], v[5]]);
            let mut ib = [0u8; 8];
            ib[..6].copy_from_slice(&v[6..12]);
            let mut k = [0u8; 16];
            k.copy_from_slice(&v[12..28]);
            return Some((id, u64::from_le_bytes(ib), k));
        }
        p += 2 + n;
    }
    None
}

/// Robust management frame (12.6.18 / Table 9-47): deauth, disassoc and
/// action frames whose category is not one of the non-robust ones (Public
/// 4, HT 7, Unprotected WNM 11, Self-protected 15, VHT 21, Unprotected
/// S1G 22).
pub fn is_robust_mgmt(subtype: u8, body: &[u8]) -> bool {
    match subtype {
        10 | 12 => true,
        13 => body
            .first()
            .is_some_and(|c| !matches!(*c & 0x7F, 4 | 7 | 11 | 15 | 21 | 22)),
        _ => false,
    }
}
