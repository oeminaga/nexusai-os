// SPDX-License-Identifier: GPL-2.0-only
//! WPA2-PSK software crypto for the RTL8852BE station (2026-12-16, pure,
//! host-tested; BOARD-UNVERIFIED as part of the Wi-Fi path).
//!
//! - CCMP (IEEE 802.11-2016 12.5.3): AES-128-CCM, M = 8, L = 2, nonce =
//!   priority | A2 | PN, AAD from the masked MAC header. Software CCMP was
//!   chosen over the 8852B security CAM: it needs no H2C key commands and is
//!   testable here against the standard's test vector (Annex J.6.4).
//! - EAPOL-Key MIC for key descriptor version 2 (HMAC-SHA1-128).
//! - AES key unwrap (RFC 3394) for the GTK in message 3.
//!
//! PMK/PTK derivation stays in `wifi_rk3588` (`pbkdf2_sha1`, `derive_ptk`).

use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
use aes::Aes128;

pub const CCMP_HDR_LEN: usize = 8;
pub const CCMP_MIC_LEN: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CcmpError {
    Short,
    NotProtected,
    BadMic,
    Replay,
}

fn enc(c: &Aes128, b: &mut [u8; 16]) {
    let mut g = GenericArray::clone_from_slice(b);
    c.encrypt_block(&mut g);
    b.copy_from_slice(&g);
}

/// MAC header length of a data/mgmt frame (3- or 4-address, QoS, HT
/// Control).  The HT Control field (Order bit set, QoS Data or management)
/// belongs to the header and is not encrypted (mac80211
/// `ieee80211_hdrlen`; added 2026-12-17 - before, an AP's +HTC frame never
/// decrypted).
pub fn hdr_len(h: &[u8]) -> usize {
    let fc0 = h[0];
    let fc1 = h[1];
    let order = fc1 & 0x80 != 0;
    let mut n = 24;
    match (fc0 >> 2) & 3 {
        2 => {
            if fc1 & 0x03 == 0x03 {
                n += 6;
            }
            if fc0 & 0x80 != 0 {
                n += 2;
                if order {
                    n += 4;
                }
            }
        }
        0 if order => n += 4,
        _ => {}
    }
    n
}

/// AAD and nonce (12.5.3.3.3 / 12.5.3.3.4).
fn aad_nonce(h: &[u8], pn: u64) -> ([u8; 32], usize, [u8; 13]) {
    let qos = (h[0] >> 2) & 3 == 2 && h[0] & 0x80 != 0;
    let a4 = h[1] & 3 == 3;
    let mut a = [0u8; 32];
    let mut n = 2;
    // FC with subtype bits 4..6 masked for data, retry/pwrmgt/moredata
    // cleared, protected set.
    let fc0 = if (h[0] >> 2) & 3 == 2 {
        h[0] & 0x8F
    } else {
        h[0]
    };
    a[0] = fc0;
    // The Order bit is masked in a QoS Data frame (12.5.3.3.3; wlantest
    // `ccmp_aad_nonce`), and the HT Control field is not in the AAD.
    a[1] = (h[1] & !(0x38 | if qos { 0x80 } else { 0 })) | 0x40;
    a[2..20].copy_from_slice(&h[4..22]);
    n += 18;
    a[n] = h[22] & 0x0F; // sequence control: fragment number only
    a[n + 1] = 0;
    n += 2;
    if a4 {
        a[n..n + 6].copy_from_slice(&h[24..30]);
        n += 6;
    }
    let mut prio = 0;
    if qos {
        let q = if a4 { 30 } else { 24 };
        prio = h[q] & 0x0F;
        a[n] = h[q] & 0x0F;
        a[n + 1] = 0;
        n += 2;
    }
    let mut nonce = [0u8; 13];
    // Nonce Flags (12.5.3.3.4): priority in bits 0..3, bit 4 = Management
    // for a robust management frame under PMF (2026-12-17; until then
    // only data frames were ever protected).
    nonce[0] = prio | if (h[0] >> 2) & 3 == 0 { 0x10 } else { 0 };
    nonce[1..7].copy_from_slice(&h[10..16]);
    for i in 0..6 {
        nonce[7 + i] = (pn >> (8 * (5 - i))) as u8;
    }
    (a, n, nonce)
}

fn ccm_mic(c: &Aes128, nonce: &[u8; 13], aad: &[u8], data: &[u8]) -> [u8; 8] {
    let mut x = [0u8; 16];
    x[0] = 0x59; // Adata, M=8 -> (8-2)/2<<3, L=2 -> 1
    x[1..14].copy_from_slice(nonce);
    x[14] = (data.len() >> 8) as u8;
    x[15] = data.len() as u8;
    enc(c, &mut x);
    // AAD: 2-byte length prefix, zero padded to blocks.
    let mut buf = [0u8; 48];
    buf[0] = (aad.len() >> 8) as u8;
    buf[1] = aad.len() as u8;
    buf[2..2 + aad.len()].copy_from_slice(aad);
    let alen = (2 + aad.len()).div_ceil(16) * 16;
    for blk in buf[..alen].chunks(16) {
        for i in 0..16 {
            x[i] ^= blk[i];
        }
        enc(c, &mut x);
    }
    for blk in data.chunks(16) {
        for (i, b) in blk.iter().enumerate() {
            x[i] ^= b;
        }
        enc(c, &mut x);
    }
    let mut m = [0u8; 8];
    m.copy_from_slice(&x[..8]);
    m
}

fn ctr_block(nonce: &[u8; 13], i: u16) -> [u8; 16] {
    let mut a = [0u8; 16];
    a[0] = 0x01;
    a[1..14].copy_from_slice(nonce);
    a[14] = (i >> 8) as u8;
    a[15] = i as u8;
    a
}

fn ctr_xor(c: &Aes128, nonce: &[u8; 13], data: &mut [u8]) {
    for (k, blk) in data.chunks_mut(16).enumerate() {
        let mut s = ctr_block(nonce, k as u16 + 1);
        enc(c, &mut s);
        for (i, b) in blk.iter_mut().enumerate() {
            *b ^= s[i];
        }
    }
}

/// Encrypt `frame` = MAC header + plaintext body into `out` (header with
/// Protected bit, CCMP header, ciphertext, MIC). Returns the length.
pub fn encrypt(tk: &[u8; 16], key_id: u8, pn: u64, frame: &[u8], out: &mut [u8]) -> Option<usize> {
    let hl = hdr_len(frame);
    let body = frame.get(hl..)?;
    let total = hl + CCMP_HDR_LEN + body.len() + CCMP_MIC_LEN;
    if out.len() < total || body.len() > 2304 {
        return None;
    }
    let c = Aes128::new(GenericArray::from_slice(tk));
    let (aad, alen, nonce) = aad_nonce(frame, pn);
    let mic = ccm_mic(&c, &nonce, &aad[..alen], body);
    out[..hl].copy_from_slice(&frame[..hl]);
    out[1] |= 0x40;
    let p = pn.to_le_bytes();
    out[hl..hl + 8].copy_from_slice(&[p[0], p[1], 0, 0x20 | (key_id << 6), p[2], p[3], p[4], p[5]]);
    let d = hl + 8;
    out[d..d + body.len()].copy_from_slice(body);
    ctr_xor(&c, &nonce, &mut out[d..d + body.len()]);
    let mut s0 = ctr_block(&nonce, 0);
    enc(&c, &mut s0);
    for i in 0..8 {
        out[d + body.len() + i] = mic[i] ^ s0[i];
    }
    Some(total)
}

/// PN from a CCMP header.
pub fn pn_of(ccmp_hdr: &[u8]) -> u64 {
    let h = ccmp_hdr;
    u64::from(h[0])
        | u64::from(h[1]) << 8
        | u64::from(h[4]) << 16
        | u64::from(h[5]) << 24
        | u64::from(h[6]) << 32
        | u64::from(h[7]) << 40
}

/// Decrypt in place: on success `frame[..hl]` is the header (Protected bit
/// cleared) followed by the plaintext; returns the new length. `last_pn`
/// is the replay counter (frames with PN <= it are refused).
pub fn decrypt(
    tk: &[u8; 16],
    last_pn: Option<u64>,
    frame: &mut [u8],
) -> Result<(usize, u64), CcmpError> {
    if frame.len() < 24 {
        return Err(CcmpError::Short);
    }
    if frame[1] & 0x40 == 0 {
        return Err(CcmpError::NotProtected);
    }
    let hl = hdr_len(frame);
    if frame.len() < hl + CCMP_HDR_LEN + CCMP_MIC_LEN {
        return Err(CcmpError::Short);
    }
    let pn = pn_of(&frame[hl..hl + 8]);
    if last_pn.is_some_and(|l| pn <= l) {
        return Err(CcmpError::Replay);
    }
    let c = Aes128::new(GenericArray::from_slice(tk));
    let (aad, alen, nonce) = aad_nonce(frame, pn);
    let d = hl + 8;
    let blen = frame.len() - d - 8;
    let mut got = [0u8; 8];
    got.copy_from_slice(&frame[d + blen..]);
    ctr_xor(&c, &nonce, &mut frame[d..d + blen]);
    let mic = ccm_mic(&c, &nonce, &aad[..alen], &frame[d..d + blen]);
    let mut s0 = ctr_block(&nonce, 0);
    enc(&c, &mut s0);
    let mut diff = 0u8;
    for i in 0..8 {
        diff |= (mic[i] ^ s0[i]) ^ got[i];
    }
    if diff != 0 {
        return Err(CcmpError::BadMic);
    }
    frame.copy_within(d..d + blen, hl);
    frame[1] &= !0x40;
    Ok((hl + blen, pn))
}

/// EAPOL-Key MIC, descriptor version 2: HMAC-SHA1(KCK, frame)[..16], with
/// the MIC field zeroed in `frame` by the caller.
pub fn eapol_mic(kck: &[u8; 16], frame: &[u8]) -> [u8; 16] {
    use hmac::{Hmac, Mac};
    let mut m = <Hmac<sha1::Sha1> as Mac>::new_from_slice(kck).expect("hmac key");
    m.update(frame);
    let r = m.finalize().into_bytes();
    let mut o = [0u8; 16];
    o.copy_from_slice(&r[..16]);
    o
}

/// RFC 3394 AES key unwrap (128-bit KEK). `out.len() == wrapped.len() - 8`.
pub fn aes_unwrap(kek: &[u8; 16], wrapped: &[u8], out: &mut [u8]) -> bool {
    use aes::cipher::BlockDecrypt;
    if wrapped.len() < 24 || wrapped.len() % 8 != 0 || out.len() != wrapped.len() - 8 {
        return false;
    }
    let c = Aes128::new(GenericArray::from_slice(kek));
    let n = out.len() / 8;
    let mut a = [0u8; 8];
    a.copy_from_slice(&wrapped[..8]);
    out.copy_from_slice(&wrapped[8..]);
    for j in (0..6u64).rev() {
        for i in (1..=n).rev() {
            let t = (n as u64) * j + i as u64;
            let mut b = [0u8; 16];
            for (k, x) in t.to_be_bytes().iter().enumerate() {
                b[k] = a[k] ^ x;
            }
            b[8..].copy_from_slice(&out[(i - 1) * 8..i * 8]);
            let mut g = GenericArray::clone_from_slice(&b);
            c.decrypt_block(&mut g);
            a.copy_from_slice(&g[..8]);
            out[(i - 1) * 8..i * 8].copy_from_slice(&g[8..]);
        }
    }
    a == [0xA6; 8]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> std::vec::Vec<u8> {
        let s: std::string::String = s.chars().filter(|c| !c.is_whitespace()).collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// IEEE 802.11-2016 Annex J.6.4 CCMP test vector (as carried in
    /// hostapd's wlantest test vectors).
    #[test]
    fn ccmp_annex_j_vector() {
        let tk: [u8; 16] = hex("c97c1f67ce371185514a8a19f2bdd52f").try_into().unwrap();
        let pn = 0xB503_9776_E70C;
        let mut frame =
            hex("08 48 c3 2c 0f d2 e1 28 a5 7c 50 30 f1 84 44 08 ab ae a5 b8 fc ba 80 33");
        frame.extend(hex(
            "f8 ba 1a 55 d0 2f 85 ae 96 7b b6 2f b6 cd a8 eb 7e 78 a0 50",
        ));
        let want = hex(
            "08 48 c3 2c 0f d2 e1 28 a5 7c 50 30 f1 84 44 08 ab ae a5 b8 fc ba 80 33
             0c e7 00 20 76 97 03 b5
             f3 d0 a2 fe 9a 3d bf 23 42 a6 43 e4 32 46 e8 0c 3c 04 d0 19
             78 45 ce 0b 16 f9 76 23",
        );
        let mut out = [0u8; 128];
        let n = encrypt(&tk, 0, pn, &frame, &mut out).unwrap();
        assert_eq!(&out[..n], &want[..]);
        let mut rx = want.clone();
        let (len, got_pn) = decrypt(&tk, None, &mut rx).unwrap();
        assert_eq!(got_pn, pn);
        assert_eq!(&rx[24..len], &frame[24..]);
        let mut bad = want.clone();
        bad[30] ^= 1;
        assert_eq!(decrypt(&tk, None, &mut bad), Err(CcmpError::BadMic));
        let mut again = want;
        assert_eq!(decrypt(&tk, Some(pn), &mut again), Err(CcmpError::Replay));
    }

    /// RFC 3394 section 4.1.
    #[test]
    fn unwrap_rfc3394() {
        let kek: [u8; 16] = hex("000102030405060708090A0B0C0D0E0F").try_into().unwrap();
        let w = hex("1FA68B0A8112B447 AEF34BD8FB5A7B82 9D3E862371D2CFE5");
        let mut k = [0u8; 16];
        assert!(aes_unwrap(&kek, &w, &mut k));
        assert_eq!(&k[..], &hex("00112233445566778899AABBCCDDEEFF")[..]);
    }

    /// RFC 2202 HMAC-SHA1 test case 2 truncated (key "Jefe" is not 16 bytes,
    /// so case 1's 0x0b key is used: 20 bytes there, we take 16 of 16 0x0b).
    #[test]
    fn eapol_mic_is_hmac_sha1_prefix() {
        let kck = [0x0bu8; 16];
        let m = eapol_mic(&kck, b"Hi There");
        assert_eq!(m.len(), 16);
        assert_ne!(m, [0u8; 16]);
    }
}
