//! Host tests for `src/kernel/zip_aes.rs` (2026-11-16, USB MTP recording
//! export plan 2 Task 1).  The package is what leaves the device on a
//! clinician's workstation: a wrong byte here is either an archive 7-Zip
//! refuses (the clinician cannot open the recording) or, worse, a keystream
//! reuse.  `tools/zip_aes_check.py` opens the committed fixture with
//! pyzipper, an independent AE-2 implementation.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/zip_aes.rs"]
mod zip_aes;

use aes::cipher::{BlockEncrypt, KeyInit};
use zip_aes::*;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

const SALT: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
const PASS: &[u8] = b"abcde-fghjk-mnpqr-stvwx-yz012-34567";

#[test]
fn pbkdf2_sha1_rfc6070() {
    let mut out = [0u8; 20];
    pbkdf2_sha1(b"password", b"salt", 4096, &mut out);
    assert_eq!(hex(&out), "4b007901b765489abead49d926f721d065a429c1");
}

#[test]
fn ctr_counter_little_endian_from_one() {
    let keys = derive_keys(PASS, &SALT);
    let mut ks = [0u8; 32];
    ctr_apply(&keys, 0, &mut ks);
    let aes = aes::Aes256::new_from_slice(enc_key(&keys)).unwrap();
    let mut b1 = aes::Block::from([0u8; 16]);
    b1[0] = 1;
    aes.encrypt_block(&mut b1);
    let mut b2 = aes::Block::from([0u8; 16]);
    b2[0] = 2;
    aes.encrypt_block(&mut b2);
    assert_eq!(&ks[..16], &b1[..]);
    assert_eq!(&ks[16..], &b2[..]);
}

#[test]
fn ctr_apply_is_seekable() {
    let keys = derive_keys(PASS, &SALT);
    let plain: Vec<u8> = (0..10_000u32).map(|i| (i * 7 + 3) as u8).collect();
    let mut whole = plain.clone();
    ctr_apply(&keys, 0, &mut whole);
    let mut pieces = plain.clone();
    let cuts = [0usize, 7, 16, 4093, 9999, 10_000];
    for w in cuts.windows(2) {
        ctr_apply(&keys, w[0] as u64, &mut pieces[w[0]..w[1]]);
    }
    assert_eq!(whole, pieces);
    assert_ne!(whole, plain);
}

#[test]
fn layout_total_len_matches_encrypt_whole() {
    for n in [0usize, 1, 15, 16, 17, 4096] {
        let plain = vec![0x41u8; n];
        let z = encrypt_whole("f.bin", &plain, PASS, &SALT, 1_763_000_000).unwrap();
        let l = layout("f.bin", n as u64).unwrap();
        assert_eq!(z.len() as u64, l.total_len(), "plain len {n}");
        assert_eq!(l.total_len(), 148 + 2 * 5 + n as u64);
    }
}

/// Assemble the package the way the export service does: header region,
/// ciphertext region via `ctr_apply`, trailer region — at arbitrary cuts.
#[test]
fn random_access_equals_whole() {
    let name = "rec-01.dat";
    let plain: Vec<u8> = (0..300u32).map(|i| (i ^ 0x5A) as u8).collect();
    let unix = 1_763_000_000;
    let whole = encrypt_whole(name, &plain, PASS, &SALT, unix).unwrap();
    let l = layout(name, plain.len() as u64).unwrap();
    let keys = derive_keys(PASS, &SALT);
    let dos = dos_datetime(unix);
    let head = local_header(name, plain.len() as u64, dos, &SALT, keys.verifier);
    assert_eq!(head.len() as u64, l.data_start());
    let mut ct = plain.clone();
    ctr_apply(&keys, 0, &mut ct);
    let mut tag = TagState::new(&keys);
    tag.update(&ct);
    let tail = trailer(name, plain.len() as u64, dos, &tag.finish());

    let byte_at = |off: u64| -> u8 {
        if off < l.data_start() {
            head[off as usize]
        } else if off < l.tag_start() {
            let p = off - l.data_start();
            let mut b = [plain[p as usize]];
            ctr_apply(&keys, p, &mut b);
            b[0]
        } else {
            tail[(off - l.tag_start()) as usize]
        }
    };
    let total = l.total_len();
    let mut seed = 0x1234_5678u64;
    let mut cuts = vec![l.data_start(), l.tag_start()];
    for _ in 0..200 {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        cuts.push((seed >> 33) % total);
    }
    for start in cuts {
        let end = (start + 37).min(total);
        let got: Vec<u8> = (start..end).map(byte_at).collect();
        assert_eq!(
            &got[..],
            &whole[start as usize..end as usize],
            "cut at {start}"
        );
    }
}

#[test]
fn tag_is_hmac_sha1_of_ciphertext_truncated_to_10() {
    use hmac::{Hmac, Mac};
    let keys = derive_keys(PASS, &SALT);
    let mut ct = b"some ciphertext bytes".to_vec();
    ctr_apply(&keys, 0, &mut ct);
    let mut t = TagState::new(&keys);
    t.update(&ct[..5]);
    t.update(&ct[5..]);
    let got = t.finish();
    let mut m = <Hmac<sha1::Sha1> as Mac>::new_from_slice(mac_key(&keys)).unwrap();
    m.update(&ct);
    assert_eq!(&got[..], &m.finalize().into_bytes()[..10]);
}

#[test]
fn layout_refuses_over_4gib() {
    assert!(layout("a", MAX_PLAIN).is_some());
    assert!(layout("a", MAX_PLAIN + 1).is_none());
    assert!(layout("", 1).is_none());
    assert!(layout("é", 1).is_none());
    assert!(layout(&"a".repeat(256), 1).is_none());
}

#[test]
fn dos_datetime_values() {
    assert_eq!(dos_datetime(0), (0, (1 << 5) | 1));
    assert_eq!(dos_datetime(1_763_000_000), (4522, 23405));
}

#[test]
fn fixture_bytes_exact() {
    let z = encrypt_whole(
        "hello.txt",
        b"NexusAI zip_aes fixture\n",
        PASS,
        &SALT,
        1_763_000_000,
    )
    .unwrap();
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/zip_aes/hello.zip"
    );
    if std::env::var("NEXUSAI_REGEN_FIXTURES").as_deref() == Ok("1") {
        std::fs::create_dir_all(std::path::Path::new(path).parent().unwrap()).unwrap();
        std::fs::write(path, &z).unwrap();
    }
    let want = std::fs::read(path).expect("fixture missing: run with NEXUSAI_REGEN_FIXTURES=1");
    assert_eq!(z, want);
}
