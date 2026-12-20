//! Host tests for the WPA3 / PMF / OWE crypto leaves (2026-12-17):
//! `wifi_crypto` (AES-CMAC, KDF-SHA256, HKDF, BIP) and `wifi_sae` (SAE on
//! group 19, OWE).  Pure modules are `#[path]`-mounted like
//! tests/kernel_unit_tests.rs does.
//!
//! Reference values:
//! - AES-CMAC: RFC 4493 section 4 examples.
//! - SAE: IEEE Std 802.11-2020 Annex J.10, as carried in hostapd's
//!   `src/common/common_module_tests.c` `sae_tests` (BSD; copied from the
//!   greearb/hostap-ct mirror, git.w1.fi refused automated fetches).
//! - BIP MIC, KDF-SHA256 PTK, OWE PMK/PMKID, OWE EAPOL MIC: computed with
//!   Python `cryptography` 46 (an independent implementation) by a
//!   throwaway script; the frame and IGTK are hostapd's 802.11-2012 M.9.1
//!   BIP example (hostapd prints that MMIE but asserts nothing).

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/drivers/wifi_crypto.rs"]
mod wifi_crypto;
#[allow(dead_code)]
#[path = "../src/drivers/wifi_sae.rs"]
mod wifi_sae;
#[allow(dead_code)]
#[path = "../src/drivers/wpa2_ccmp.rs"]
mod wpa2_ccmp;

use wifi_crypto::*;
use wifi_sae::*;

fn hex(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
fn a32(s: &str) -> [u8; 32] {
    hex(s).try_into().unwrap()
}

#[test]
fn aes_cmac_rfc4493() {
    let k: [u8; 16] = hex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap();
    let m = hex(
        "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51\
         30c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710",
    );
    for (n, want) in [
        (0, "bb1d6929e95937287fa37d129b756746"),
        (16, "070a16b46b4d4144f79bdd9dd04a287c"),
        (40, "dfa66747de9ae63030ca32611497c827"),
        (64, "51f0bebf7e3b9d92fc49741779363cfe"),
    ] {
        assert_eq!(aes_cmac(&k, &m[..n])[..], hex(want)[..], "len {n}");
        // Split input gives the same MAC.
        let h = n / 3;
        assert_eq!(
            aes_cmac_parts(&k, &[&m[..h], &m[h..n]]),
            aes_cmac(&k, &m[..n])
        );
    }
}

#[test]
fn kdf_sha256_ptk_matches_reference() {
    let pmk: [u8; 32] = core::array::from_fn(|i| i as u8);
    let aa = [0x02, 0, 0, 0, 0, 1];
    let spa = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    let ptk = derive_ptk_sha256(&pmk, aa, spa, &[0x5a; 32], &[0x33; 32]);
    assert_eq!(
        ptk[..],
        hex(
            "4a86f1402c166b5d4a96ca8bebb9aa62e2edd618010e6b6d597ddb8c07d50065\
             929a57aa87dbef3f783e93f86c31f5e6"
        )[..]
    );
    // Role symmetry.
    assert_eq!(
        derive_ptk_sha256(&pmk, spa, aa, &[0x33; 32], &[0x5a; 32]),
        ptk
    );
}

#[test]
fn bip_cmac_protect_and_verify() {
    let igtk: [u8; 16] = hex("4ea9543e09cf2b1eca66ffc58bdecbcf").try_into().unwrap();
    let frame = hex("c0000000ffffffffffff02000000000002000000000009000200");
    let mut buf = [0u8; 64];
    buf[..frame.len()].copy_from_slice(&frame);
    let n = bip_protect(&igtk, 4, 4, &mut buf, frame.len()).unwrap();
    assert_eq!(n, frame.len() + MMIE_LEN);
    assert_eq!(&buf[n - 18..n - 8], &hex("4c10040004000000 0000")[..]);
    assert_eq!(&buf[n - 8..n], &hex("48dfbfa7b8278872")[..]);
    assert_eq!(bip_verify(&igtk, 4, Some(3), &buf[..n]), Ok(4));
    // Replay, wrong key id, flipped bit, no MMIE.
    assert_eq!(
        bip_verify(&igtk, 4, Some(4), &buf[..n]),
        Err(BipError::Replay)
    );
    assert_eq!(bip_verify(&igtk, 5, None, &buf[..n]), Err(BipError::KeyId));
    let mut t = buf;
    t[25] ^= 1;
    assert_eq!(bip_verify(&igtk, 4, None, &t[..n]), Err(BipError::BadMic));
    assert_eq!(bip_verify(&igtk, 4, None, &frame), Err(BipError::NoMmie));
    // Retry / PwrMgt / MoreData are masked out of the AAD.
    let mut r = buf;
    r[1] |= 0x08;
    assert_eq!(bip_verify(&igtk, 4, None, &r[..n]), Ok(4));
}

#[test]
fn robust_management_frames() {
    assert!(is_robust_mgmt(12, &[1, 0]));
    assert!(is_robust_mgmt(10, &[1, 0]));
    assert!(is_robust_mgmt(13, &[3, 0])); // Block Ack
    assert!(is_robust_mgmt(13, &[8, 0])); // SA Query
    assert!(!is_robust_mgmt(13, &[4, 0])); // Public
    assert!(!is_robust_mgmt(13, &[15, 0])); // Self-protected
    assert!(!is_robust_mgmt(8, &[]));
    assert!(!is_robust_mgmt(13, &[]));
}

#[test]
fn igtk_kde_found() {
    let mut kd = vec![0xdd, 22, 0x00, 0x0f, 0xac, 0x01, 1, 0];
    kd.extend_from_slice(&[0x77; 16]);
    kd.extend_from_slice(&[0xdd, 28, 0x00, 0x0f, 0xac, 0x09, 4, 0, 9, 0, 0, 0, 0, 0]);
    kd.extend_from_slice(&[0x55; 16]);
    kd.extend_from_slice(&[0xdd, 0]);
    assert_eq!(find_igtk(&kd), Some((4, 9, [0x55; 16])));
    assert_eq!(find_igtk(&kd[..30]), None);
}

// ── SAE: IEEE 802.11-2020 Annex J.10 ──────────────────────────────────

const ADDR1: [u8; 6] = [0x4d, 0x3f, 0x2f, 0xff, 0xe3, 0x87];
const ADDR2: [u8; 6] = [0xa5, 0xd8, 0xaa, 0x95, 0x8e, 0x3c];

const LOCAL_COMMIT: &str = "13002e2c0f0db52440ad146d967114ce005ce1eab0aa2c2e5c2871b774f6c257\
    5c65d5ad9e00829707aa36ba8b859738fc961d08243505f47c035376d7ac4bc8\
    d7b95083bf43827d0fc31ed778dd3671fd21a46d1091d64b6f9a1e1272621325dbe1";
const PEER_COMMIT: &str = "1300591b96f3397fb945100848e7b550543b6720d88337ee93fc49fd6df7e08b\
    5223e71b9bb048d3873f20556953a96c91536fd8ee6ca9b4a68a148b056a909b\
    e03e83ae208f60f8ef5537858074db06687032399862999b511e0a1552a5fea317c2";

#[test]
fn sae_hunting_and_pecking_annex_j10() {
    let pwe = pwe_hnp(ADDR1, ADDR2, b"mekmitasdigoat").unwrap();
    let rand = a32("992465fd3daa3c60aa6565b7f62a2a7f2e12dd12f198faf4fbed89d7ff1ace94");
    let mask = a32("9507a90f777a044d6a0830b91ea3d5dd70bece44e1acffb86983b5e1bf9fb322");
    let mut sae = Sae::commit(pwe, rand, mask).unwrap();
    let local = hex(LOCAL_COMMIT);
    assert_eq!(&local[..2], &GROUP.to_le_bytes());
    assert_eq!(sae.commit_fields()[..], local[2..], "local commit");
    let peer = hex(PEER_COMMIT);
    sae.process_peer(&peer[2..]).unwrap();
    assert_eq!(
        sae.kck[..],
        hex("1e733f6d9bd5325628730433883 1b09a39406d121017073a5c30db36f36cb81a")[..]
    );
    assert_eq!(
        sae.pmk[..],
        hex("4e4dfab1a2dd8ac1a91790f953faaa452ae5c6873ab75b63605ba663f8a7fe59")[..]
    );
    assert_eq!(sae.pmkid[..], hex("8747a600eea3f9f22475df58ca1e5498")[..]);
}

#[test]
fn sae_hash_to_element_annex_j10() {
    let pt = derive_pt(b"byteme", b"mekmitasdigoat", b"psk4internet").unwrap();
    let a1b = [0x00, 0x09, 0x5b, 0x66, 0xec, 0x1e];
    let a2b = [0x00, 0x0b, 0x6b, 0xd9, 0x02, 0x46];
    let pwe = pwe_from_pt(&pt, a1b, a2b).unwrap();
    assert_eq!(
        pwe.0[..32],
        hex("c93049b9e64000f848201649e999f2b5c22dea69b5632c9df4d633b8aa1f6c1e")[..]
    );
    assert_eq!(
        pwe.0[32..],
        hex("73634e94b53d82e7383a8d258199d9dc1a5ee8269d060382ccbf33e614ff59a0")[..]
    );
    // Address order does not matter.
    assert_eq!(pwe_from_pt(&pt, a2b, a1b), Some(pwe));
}

/// Both sides of a full exchange agree; confirms check; the classic
/// attacks are refused.
#[test]
fn sae_exchange_both_sides() {
    let sta = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    let ap = [0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];
    for h2e in [false, true] {
        let pwe = if h2e {
            pwe_from_pt(
                &derive_pt(b"NexusLab", b"correct horse", b"").unwrap(),
                sta,
                ap,
            )
        } else {
            pwe_hnp(sta, ap, b"correct horse")
        }
        .unwrap();
        let mut a = Sae::commit(pwe, [0x11; 32], [0x22; 32]).unwrap();
        let mut b = Sae::commit(pwe, [0x33; 32], [0x44; 32]).unwrap();
        let (fa, fb) = (a.commit_fields(), b.commit_fields());
        // Reflection of our own commit is refused.
        let mut a2 = Sae::commit(pwe, [0x11; 32], [0x22; 32]).unwrap();
        assert_eq!(a2.process_peer(&fa), Err(SaeError::Reflection));
        a.process_peer(&fb).unwrap();
        b.process_peer(&fa).unwrap();
        assert_eq!(a.pmk, b.pmk);
        assert_eq!(a.pmkid, b.pmkid);
        let mut ca = vec![1, 0];
        ca.extend_from_slice(&a.confirm(1));
        let mut cb = vec![1, 0];
        cb.extend_from_slice(&b.confirm(1));
        assert_eq!(b.verify_confirm(&ca), Ok(()));
        assert_eq!(a.verify_confirm(&cb), Ok(()));
        cb[5] ^= 1;
        assert_eq!(a.verify_confirm(&cb), Err(SaeError::BadConfirm));
        // A wrong password gives another PMK and a failing confirm.
        let wrong = pwe_hnp(sta, ap, b"wrong horse").unwrap();
        let mut c = Sae::commit(wrong, [0x33; 32], [0x44; 32]).unwrap();
        c.process_peer(&fa).unwrap();
        let mut cc = vec![1, 0];
        cc.extend_from_slice(&c.confirm(1));
        assert_eq!(a.verify_confirm(&cc), Err(SaeError::BadConfirm));
    }
}

#[test]
fn sae_peer_commit_validation() {
    let sta = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    let ap = [0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];
    let pwe = pwe_hnp(sta, ap, b"correct horse").unwrap();
    let mut a = Sae::commit(pwe, [0x11; 32], [0x22; 32]).unwrap();
    let b = Sae::commit(pwe, [0x33; 32], [0x44; 32]).unwrap();
    let good = b.commit_fields();
    // scalar 0, 1 and >= r refused
    for s in [
        [0u8; 32],
        {
            let mut x = [0u8; 32];
            x[31] = 1;
            x
        },
        [0xff; 32],
    ] {
        let mut f = good;
        f[..32].copy_from_slice(&s);
        assert_eq!(a.process_peer(&f), Err(SaeError::BadCommit));
    }
    // element off the curve
    let mut f = good;
    f[95] ^= 1;
    assert_eq!(a.process_peer(&f), Err(SaeError::BadCommit));
    assert_eq!(a.process_peer(&good[..95]), Err(SaeError::BadCommit));
    // rand / mask out of range
    assert!(Sae::commit(pwe, [0; 32], [0x22; 32]).is_none());
    assert!(Sae::commit(pwe, [0x11; 32], [0xff; 32]).is_none());
}

#[test]
fn owe_matches_reference_and_both_sides() {
    let sta = OweKey::new([0x11; 32]).unwrap();
    let ap = OweKey::new([0x22; 32]).unwrap();
    assert_eq!(
        sta.public_x[..],
        hex("0217e617f0b6443928278f96999e69a23a4f2c152bdf6d6cdf66e5b80282d4ed")[..]
    );
    assert_eq!(
        ap.public_x[..],
        hex("d65a93977caa3d1b081852ff57a79e465f1660577304baead505dd3a48589cf3")[..]
    );
    let (pmk, pmkid) = sta.derive(&ap.public_x).unwrap();
    assert_eq!(
        pmk[..],
        hex("6b03b935036e08247653fe6fcd7b0916ef8f0c05c733f80564771cdd96d967c2")[..]
    );
    assert_eq!(pmkid[..], hex("088d4133252a88261a22f1a4d5fe80a6")[..]);
    assert!(OweKey::new([0; 32]).is_none());
    assert!(sta.derive(&[0xff; 32]).is_none(), "x >= p");
}

#[test]
fn eapol_mic_per_akm() {
    let k: [u8; 16] = core::array::from_fn(|i| i as u8);
    assert_eq!(
        Akm::Owe.eapol_mic(&k, b"eapol frame")[..],
        hex("71992feeab78df8c763b61af41f81d18")[..]
    );
    assert_eq!(Akm::Sae.eapol_mic(&k, b"x"), aes_cmac(&k, b"x"));
    assert_eq!(Akm::Psk.key_desc_version(), 2);
    assert_eq!(Akm::PskSha256.key_desc_version(), 3);
    assert_eq!(Akm::Sae.key_desc_version(), 0);
    assert!(Akm::Sae.requires_pmf() && Akm::Owe.requires_pmf() && !Akm::Psk.requires_pmf());
}

/// CCMP on a robust management frame (PMF): the nonce carries the
/// Management flag.  Frame and TK are hostapd's 802.11-2012 M.9.2 unicast
/// deauthentication example (hostapd round-trips it without asserting the
/// ciphertext); the expected MPDU is from Python `cryptography` AES-CCM.
#[test]
fn ccmp_management_frame_nonce_flag() {
    let tk: [u8; 16] = hex("66ed21042f9f26d7115706e40414cf2e").try_into().unwrap();
    let frame = hex("c00000000200000001000200000000000200000000006000 0200");
    let mut out = [0u8; 64];
    let n = wpa2_ccmp::encrypt(&tk, 0, 1, &frame, &mut out).unwrap();
    assert_eq!(
        out[..n],
        hex("c0400000020000000100020000000000020000000000600001000020000000001d07cafd0409bb8bafef")
            [..]
    );
    let mut rx = out;
    let (m, pn) = wpa2_ccmp::decrypt(&tk, None, &mut rx[..n]).unwrap();
    assert_eq!((m, pn), (frame.len(), 1));
    assert_eq!(rx[..m][24..], frame[24..]);
}

/// A QoS Data frame from the AP with the Order bit set carries a 4-byte
/// HT Control field after QoS Control (+HTC, which the station
/// advertises).  It is header, not payload: CCMP starts after it, the AAD
/// leaves it out and masks the Order bit (12.5.3.3.3).  Before 2026-12-17
/// the field was read as the CCMP header and every such frame failed its
/// MIC (first 5 Plus board run: connected, rx=0, mic_fail=2).  Expected
/// bytes computed with Python `cryptography` 46 AESCCM from the AAD and
/// nonce built by hand (independent of this crate).
#[test]
fn ccmp_qos_data_with_ht_control() {
    let tk: [u8; 16] = hex("66ed21042f9f26d7115706e40414cf2e").try_into().unwrap();
    let wire = hex(
        "88c2000002112233445502aabbccddee02aabbccddef3012050003000000\
         07000020000000005e9b85e7d839d9fc56dd5fcce6e5de825cda736b3c",
    );
    let plain = hex(
        // Protected bit cleared, as `decrypt` leaves it.
        "8882000002112233445502aabbccddee02aabbccddef3012050003000000\
         aaaa03000000080068656c6c6f",
    );
    assert_eq!(wpa2_ccmp::hdr_len(&wire), 30);
    let mut rx = wire.clone();
    let (m, pn) = wpa2_ccmp::decrypt(&tk, None, &mut rx).unwrap();
    assert_eq!(pn, 7);
    assert_eq!(rx[30..m], plain[30..]);
    assert_eq!(rx[..30], plain[..30], "header incl. HT Control kept");
    // The other direction gives the same bytes.
    let mut out = [0u8; 128];
    let n = wpa2_ccmp::encrypt(&tk, 0, 7, &plain, &mut out).unwrap();
    assert_eq!(out[..n], wire[..]);
}
