//! Cryptographic power-on self-tests (known-answer tests) — pure,
//! host-mountable; kernel-specific primitives arrive through `KatHooks`.
//!
//! Gap review 2026-09-29 security-crypto-trust-v05: KATs for the crates we
//! link ran only in the upstream crates' CI, so nothing on the device
//! detected a mis-built or mis-linked primitive (e.g. a NEON/alignment
//! codegen regression — cf. the `-strict-align` rustflag history in
//! .cargo/config.toml) before keys were generated.  `run_all` runs at boot
//! BEFORE `rng::init_entropy()` (src/main.rs) and on `rng selftest`; a
//! failure is sticky, makes `rng::require_healthy()` refuse long-term keys,
//! and halts HIPAA boots.  UCF RNG-003; FIPS 140-3 IG 10.3.A (CAST
//! coverage, informative), IEC 62304 §5.5, IEC 81001-5-1 §5.4.5.
//!
//! Vectors (re-verified 2026-09-29 with Python `cryptography` 46.0.5 and
//! hashlib): FIPS 180-2 SHA-256 "abc" and the 448-bit two-block message;
//! RFC 4231 §4.3 HMAC-SHA-256 test case 2 (a 4-byte key zero-padded to 32
//! bytes gives the identical MAC — HMAC pads keys to the 64-byte block);
//! McGrew–Viega GCM test case 14; RFC 8439 §2.8.2 AEAD; RFC 8032 §7.1
//! TEST 1; RFC 7748 §6.1; RFC 7539 §2.3.2 mapped onto the kernel's 64-bit
//! counter/nonce layout (counter `0x0900_0000_0000_0001`, nonce `0x4a00_0000`).

use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KatId {
    Sha256,
    Sha256Accel,
    HmacSha256,
    HmacSha256Accel,
    Aes256Gcm,
    ChaCha20Poly1305,
    Ed25519,
    X25519,
    ChaCha20Drbg,
}

impl KatId {
    pub fn name(self) -> &'static str {
        match self {
            KatId::Sha256 => "sha256",
            KatId::Sha256Accel => "sha256-accel",
            KatId::HmacSha256 => "hmac-sha256",
            KatId::HmacSha256Accel => "hmac-sha256-accel",
            KatId::Aes256Gcm => "aes256-gcm",
            KatId::ChaCha20Poly1305 => "chacha20-poly1305",
            KatId::Ed25519 => "ed25519",
            KatId::X25519 => "x25519",
            KatId::ChaCha20Drbg => "chacha20-drbg",
        }
    }
}

pub const KAT_COUNT: u8 = 9;

/// Kernel-specific primitives under test.
#[derive(Clone, Copy)]
pub struct KatHooks {
    pub chacha20_block: fn(&[u32; 8], u64, u64, &mut [u32; 16]),
    pub sha256_accel: fn(&[u8]) -> [u8; 32],
    pub hmac_sha256_accel: fn(&[u8; 32], &[u8]) -> [u8; 32],
}

const fn nibble(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => panic!("crypto_kat: bad hex digit"),
    }
}

/// Compile-time hex decoding (a malformed vector is a build error).
const fn hex<const N: usize>(s: &str) -> [u8; N] {
    let b = s.as_bytes();
    assert!(b.len() == 2 * N, "crypto_kat: hex length mismatch");
    let mut out = [0u8; N];
    let mut i = 0;
    while i < N {
        out[i] = (nibble(b[2 * i]) << 4) | nibble(b[2 * i + 1]);
        i += 1;
    }
    out
}

const SHA256_ABC: [u8; 32] =
    hex("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
const SHA256_TWO_BLOCK_MSG: &[u8] = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
const SHA256_TWO_BLOCK: [u8; 32] =
    hex("248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
const HMAC_TC2_KEY: &[u8] = b"Jefe";
const HMAC_TC2_MSG: &[u8] = b"what do ya want for nothing?";
const HMAC_TC2_MAC: [u8; 32] =
    hex("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");

/// 5000-byte message (`i % 251` for `i` in `0..5000`), re-verified with
/// Python `hashlib`/`hmac` 2026-10-11. Every prior vector here is 56 bytes
/// or shorter — the gap review that found cpufeatures.rs's SHA-256/HMAC
/// silently truncated any input over ~1836-1900 bytes to a wrong digest
/// (OTA-8, `ota_doorbell::verify_readback`) noted this power-on self-test
/// could never have caught that class of regression, because nothing here
/// exercised more than one 64-byte block. This vector is deliberately well
/// past every historical cap (1900 for sha256, ~1836 for the inner HMAC
/// hash) so a future reintroduction of a fixed-size input buffer fails here
/// before it ever reaches a real OTA image.
const fn sha256_long_msg() -> [u8; 5000] {
    let mut out = [0u8; 5000];
    let mut i = 0usize;
    while i < out.len() {
        out[i] = (i % 251) as u8;
        i += 1;
    }
    out
}
const SHA256_LONG_MSG: [u8; 5000] = sha256_long_msg();
const SHA256_LONG: [u8; 32] =
    hex("69dbee893909fa17d1be397e0c07691336fe42049c29d403467d3d4a1fc3b5a1");
const HMAC_LONG_KEY: [u8; 32] = [0x2a; 32];
const HMAC_LONG_MAC: [u8; 32] =
    hex("77958fe57ab686aea08bc512a0f1e3e3908b11685a2dcfffb3aa481f9bfa7422");
const GCM_TC14_CT_TAG: [u8; 32] =
    hex("cea7403d4d606b6e074ec5d3baf39d18d0d1c8a799996bf0265b98b5d48ab919");
const CP_KEY: [u8; 32] = hex("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f");
const CP_NONCE: [u8; 12] = hex("070000004041424344454647");
const CP_AAD: [u8; 12] = hex("50515253c0c1c2c3c4c5c6c7");
const CP_PT: &[u8] = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
const CP_CT_TAG: [u8; 130] = hex(concat!(
    "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6",
    "3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36",
    "92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc",
    "3ff4def08e4b7a9de576d26586cec64b61161ae10b594f09e26a7e902ecbd060",
    "0691"
));
const ED25519_SK: [u8; 32] =
    hex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
const ED25519_PK: [u8; 32] =
    hex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
const ED25519_SIG: [u8; 64] = hex(concat!(
    "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155",
    "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
));
const X25519_ALICE_SK: [u8; 32] =
    hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
const X25519_BOB_PK: [u8; 32] =
    hex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f");
const X25519_SHARED: [u8; 32] =
    hex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
#[rustfmt::skip]
const CHACHA20_RFC7539_2_3_2: [u32; 16] = [
    0xe4e7_f110, 0x1559_3bd1, 0x1fdd_0f50, 0xc471_20a3, 0xc7f4_d1c7, 0x0368_c033, 0x9aaa_2204, 0x4e6c_d4c3,
    0x4664_82d2, 0x09aa_9f07, 0x05d7_c214, 0xa202_8bd9, 0xd19c_12b5, 0xb94e_16de, 0xe883_d0cb, 0x4e3c_50a2,
];

fn kat_sha256() -> bool {
    Sha256::digest(b"abc").as_slice() == &SHA256_ABC[..]
        && Sha256::digest(SHA256_TWO_BLOCK_MSG).as_slice() == &SHA256_TWO_BLOCK[..]
        && Sha256::digest(&SHA256_LONG_MSG[..]).as_slice() == &SHA256_LONG[..]
}

fn kat_sha256_accel(h: &KatHooks) -> bool {
    (h.sha256_accel)(b"abc") == SHA256_ABC
        && (h.sha256_accel)(SHA256_TWO_BLOCK_MSG) == SHA256_TWO_BLOCK
        && (h.sha256_accel)(&SHA256_LONG_MSG[..]) == SHA256_LONG
}

fn kat_hmac_sha256() -> bool {
    use hmac::{Hmac, Mac};
    let Ok(mut mac) = <Hmac<Sha256> as Mac>::new_from_slice(HMAC_TC2_KEY) else {
        return false;
    };
    mac.update(HMAC_TC2_MSG);
    if mac.finalize().into_bytes().as_slice() != &HMAC_TC2_MAC[..] {
        return false;
    }
    let Ok(mut mac) = <Hmac<Sha256> as Mac>::new_from_slice(&HMAC_LONG_KEY) else {
        return false;
    };
    mac.update(&SHA256_LONG_MSG[..]);
    mac.finalize().into_bytes().as_slice() == &HMAC_LONG_MAC[..]
}

fn kat_hmac_sha256_accel(h: &KatHooks) -> bool {
    let mut key = [0u8; 32];
    key[..HMAC_TC2_KEY.len()].copy_from_slice(HMAC_TC2_KEY);
    (h.hmac_sha256_accel)(&key, HMAC_TC2_MSG) == HMAC_TC2_MAC
        && (h.hmac_sha256_accel)(&HMAC_LONG_KEY, &SHA256_LONG_MSG[..]) == HMAC_LONG_MAC
}

fn kat_aes256_gcm() -> bool {
    use aes_gcm::aead::{Aead, KeyInit};
    use aes_gcm::{Aes256Gcm, Key, Nonce};
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&[0u8; 32]));
    let nonce = Nonce::from_slice(&[0u8; 12]);
    let Ok(ct) = cipher.encrypt(nonce, &[0u8; 16][..]) else {
        return false;
    };
    if ct.as_slice() != &GCM_TC14_CT_TAG[..] {
        return false;
    }
    let mut tampered = ct.clone();
    tampered[0] ^= 1;
    let round_trip_ok = matches!(cipher.decrypt(nonce, ct.as_slice()), Ok(ref pt) if pt.as_slice() == &[0u8; 16][..]);
    round_trip_ok && cipher.decrypt(nonce, tampered.as_slice()).is_err()
}

fn kat_chacha20_poly1305() -> bool {
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&CP_KEY));
    let nonce = Nonce::from_slice(&CP_NONCE);
    let Ok(ct) = cipher.encrypt(
        nonce,
        Payload {
            msg: CP_PT,
            aad: &CP_AAD,
        },
    ) else {
        return false;
    };
    if ct.as_slice() != &CP_CT_TAG[..] {
        return false;
    }
    matches!(cipher.decrypt(nonce, Payload { msg: ct.as_slice(), aad: &CP_AAD }), Ok(ref pt) if pt.as_slice() == CP_PT)
}

fn kat_ed25519() -> bool {
    use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
    let sk = SigningKey::from_bytes(&ED25519_SK);
    if sk.verifying_key().to_bytes() != ED25519_PK {
        return false;
    }
    let sig = sk.sign(b"");
    if sig.to_bytes() != ED25519_SIG {
        return false;
    }
    let Ok(vk) = VerifyingKey::from_bytes(&ED25519_PK) else {
        return false;
    };
    if vk.verify_strict(b"", &sig).is_err() {
        return false;
    }
    let mut bad = ED25519_SIG;
    bad[0] ^= 1;
    vk.verify_strict(b"", &Signature::from_bytes(&bad)).is_err()
}

fn kat_x25519() -> bool {
    use x25519_dalek::{PublicKey, StaticSecret};
    let a = StaticSecret::from(X25519_ALICE_SK);
    let b = PublicKey::from(X25519_BOB_PK);
    a.diffie_hellman(&b).to_bytes() == X25519_SHARED
}

fn kat_chacha20_block(h: &KatHooks) -> bool {
    let mut key = [0u32; 8];
    for (i, w) in key.iter_mut().enumerate() {
        let b = (4 * i) as u32;
        *w = b | ((b + 1) << 8) | ((b + 2) << 16) | ((b + 3) << 24);
    }
    let mut out = [0u32; 16];
    (h.chacha20_block)(&key, 0x0900_0000_0000_0001, 0x0000_0000_4a00_0000, &mut out);
    out == CHACHA20_RFC7539_2_3_2
}

/// One known-answer test: its audit-visible id plus the check fn.
type KatCheck = (KatId, fn(&KatHooks) -> bool);

/// Run every KAT in a fixed order; `Ok(n)` = all `n` passed, `Err(id)` =
/// the first failure.
pub fn run_all(h: &KatHooks) -> Result<u8, KatId> {
    let checks: [KatCheck; KAT_COUNT as usize] = [
        (KatId::Sha256, |_| kat_sha256()),
        (KatId::Sha256Accel, kat_sha256_accel),
        (KatId::HmacSha256, |_| kat_hmac_sha256()),
        (KatId::HmacSha256Accel, kat_hmac_sha256_accel),
        (KatId::Aes256Gcm, |_| kat_aes256_gcm()),
        (KatId::ChaCha20Poly1305, |_| kat_chacha20_poly1305()),
        (KatId::Ed25519, |_| kat_ed25519()),
        (KatId::X25519, |_| kat_x25519()),
        (KatId::ChaCha20Drbg, kat_chacha20_block),
    ];
    let mut passed = 0u8;
    for (id, check) in &checks {
        if !check(h) {
            return Err(*id);
        }
        passed += 1;
    }
    Ok(passed)
}
