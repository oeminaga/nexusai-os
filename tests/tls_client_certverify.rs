//! Integration test for the outbound TLS 1.3 client CertificateVerify
//! enforcement fix (commit cd48c9e).
//!
//! This mounts the REAL `src/kernel/tls_client.rs` (and the real
//! `x509_spki.rs`) into a host test binary with minimal stubs for its kernel
//! dependencies, then drives the private certificate / certificate-verify /
//! finished state machine via `pub(crate)` test hooks to assert:
//!
//!   1. a valid server CertificateVerify signature SETS the `cv` flag the
//!      Finished gate relies on (the flag is trustworthy);
//!   2. a TAMPERED CertificateVerify is rejected and leaves the flag false;
//!   3. THE FIX: a server Finished arriving WITHOUT a verified CertificateVerify
//!      does NOT reach `Established` — defeating the MITM that completes ECDHE
//!      then omits Certificate/CertificateVerify.
//!
//! This is the host-side round-trip the `TODO(test)` in tls_client.rs describes.

extern crate alloc;

use alloc::vec::Vec;

// ── Minimal stubs for tls_client's kernel/driver dependencies ───────────────
mod drivers {
    pub mod uart {
        pub struct Uart;
        impl Uart {
            pub fn new() -> Self {
                Uart
            }
            pub fn write_line(&self, _s: &str) {}
        }
    }
}

mod kernel {
    pub use crate::{kernel_crypto_policy as crypto_policy, kernel_pqc_sig as pqc_sig};

    pub mod rng {
        /// Deterministic fill — the test never relies on real entropy, and a
        /// fixed stream keeps the run reproducible.
        pub fn getrandom(buf: &mut [u8]) {
            let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
            for b in buf.iter_mut() {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *b = (x >> 24) as u8;
            }
        }
    }

    pub mod logging {
        #[derive(Copy, Clone)]
        pub enum LogOutcome {
            Info,
            Success,
            Failure,
            Denied,
        }
        pub fn log_network(_t: u64, _a: &str, _b: &str, _c: &str, _o: LogOutcome, _r: &str) {}
        pub fn log_security(_t: u64, _a: &str, _b: &str, _c: &str, _o: LogOutcome, _r: &str) {}
    }

    pub mod server_pin {
        #[derive(Copy, Clone, PartialEq, Eq)]
        pub enum PinDecision {
            Allow,
            DenyMismatch,
            DenyUnpinnedStrict,
            AllowUnpinnedPermissive,
            // 2026-12-06: chain validation to a CA trust anchor (the real
            // decision lives in server_pin.rs + x509_chain.rs).
            #[allow(dead_code)]
            AllowChain,
            #[allow(dead_code)]
            DenyChain(&'static str),
            // 2026-12-12: operator revocation list.
            #[allow(dead_code)]
            DenyRevoked,
        }
        pub const MAX_CHAIN_ENTRIES: usize = 9;
        std::thread_local! {
            // Per-test-thread decision (default Allow); the client-auth pin
            // gate test (Plan D Task 2, review M1) switches it to
            // AllowUnpinnedPermissive.
            static DECISION: core::cell::Cell<PinDecision> =
                const { core::cell::Cell::new(PinDecision::Allow) };
        }
        pub fn set_decision(decision: PinDecision) {
            DECISION.with(|d| d.set(decision));
        }
        /// Stub: accept every pin so the test can focus on CertificateVerify.
        pub fn verify_handshake_chain(_host: &str, _chain: &[&[u8]]) -> PinDecision {
            DECISION.with(core::cell::Cell::get)
        }
    }

    pub mod ssh_crypto {
        // The real HKDF the TLS key schedule uses (ssh_crypto.rs is not a
        // leaf).  Was a zero stub until the client-auth handshake tests
        // (Plan D Task 1, 2026-11-26) needed a working key schedule; the
        // older tests never reached it, so their outcomes are unchanged.
        use hmac::{Hmac, Mac};
        use sha2::Sha256;
        pub fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
            let mut m = <Hmac<Sha256> as Mac>::new_from_slice(salt).unwrap();
            m.update(ikm);
            m.finalize().into_bytes().into()
        }
        pub fn hkdf_expand(
            prk: &[u8; 32],
            info: &[u8],
            length: usize,
        ) -> Result<alloc::vec::Vec<u8>, &'static str> {
            let hk = hkdf::Hkdf::<Sha256>::from_prk(prk).map_err(|_| "prk")?;
            let mut out = alloc::vec![0u8; length];
            hk.expand(info, &mut out).map_err(|_| "len")?;
            Ok(out)
        }
    }

    // The REAL identity parsing/signing leaf and the CertificateVerify
    // helpers it builds on (mounted at crate root below).
    pub mod identity_material {
        pub use crate::identity_material_real::*;
    }
    pub mod tls_cv_verify {
        pub use crate::tls_cv_verify_real::*;
    }

    /// Device-identity shim (Plan D Task 1, 2026-11-26).  The kernel module
    /// loads one identity from build-embedded branding PEMs; here each test
    /// thread installs its own key + certificate so Ed25519, P-256 and
    /// "not ready" can be driven side by side.  Signing goes through the
    /// REAL `identity_material::sign_client_cert_verify`, so the signed
    /// context string is the production one.  Call counters let tests prove
    /// that a non-opted-in session never even touches the identity.
    pub mod device_identity {
        use super::identity_material::{self, IdentityKey};
        use std::cell::{Cell, RefCell};
        std::thread_local! {
            static ID: RefCell<Option<(IdentityKey, alloc::vec::Vec<u8>)>> =
                const { RefCell::new(None) };
            pub static CERT_CALLS: Cell<usize> = const { Cell::new(0) };
            pub static SIGN_CALLS: Cell<usize> = const { Cell::new(0) };
        }
        pub fn install(key: Option<IdentityKey>, cert_der: &[u8]) {
            ID.with(|c| *c.borrow_mut() = key.map(|k| (k, cert_der.to_vec())));
            CERT_CALLS.with(|c| c.set(0));
            SIGN_CALLS.with(|c| c.set(0));
        }
        pub fn calls() -> (usize, usize) {
            (CERT_CALLS.with(Cell::get), SIGN_CALLS.with(Cell::get))
        }
        pub fn scheme() -> Option<[u8; 2]> {
            ID.with(|c| c.borrow().as_ref().map(|(k, _)| k.scheme()))
        }
        pub fn with_served_cert<R>(f: impl FnOnce(&[u8]) -> R) -> Option<R> {
            CERT_CALLS.with(|c| c.set(c.get() + 1));
            let cert = ID.with(|c| c.borrow().as_ref().map(|(_, d)| d.clone()))?;
            Some(f(&cert))
        }
        pub fn sign_client_cert_verify(
            transcript: &[u8; 32],
        ) -> Option<([u8; 2], alloc::vec::Vec<u8>)> {
            SIGN_CALLS.with(|c| c.set(c.get() + 1));
            ID.with(|c| {
                c.borrow()
                    .as_ref()
                    .and_then(|(k, _)| identity_material::sign_client_cert_verify(k, transcript))
            })
        }
    }

    // Re-export the real DER SPKI parser (mounted at crate root below — a
    // nested `#[path]` would resolve against a non-existent `tests/kernel/`).
    pub mod x509_spki {
        pub use crate::x509_spki_real::*;
    }
    // Same re-export pattern for the ECH stack: ech.rs and tls_client.rs
    // consume these via the production paths `crate::kernel::{ech,hpke}`.
    pub mod hpke {
        pub use crate::hpke_real::*;
    }
    pub mod ech {
        pub use crate::ech_real::*;
    }
    // PQC-3 (2026-10-10): the real hybrid X25519MLKEM768 KEM core.
    pub mod tls_pqc {
        pub use crate::tls_pqc_real::*;
    }
}

#[path = "../src/kernel/crypto_policy.rs"]
pub mod kernel_crypto_policy;
#[path = "../src/kernel/pqc_sig.rs"]
pub mod kernel_pqc_sig;

// The real, self-contained DER SPKI parser — mounted at top level so its
// `#[path]` resolves against the existing `tests/` directory.
#[path = "../src/kernel/x509_spki.rs"]
mod x509_spki_real;

// The real HPKE (RFC 9180) and ECH (RFC 9849) cores.
#[path = "../src/kernel/ech.rs"]
mod ech_real;
#[path = "../src/kernel/hpke.rs"]
mod hpke_real;
// Both carry their own `#![allow(dead_code)]`.
#[path = "../src/kernel/identity_material.rs"]
mod identity_material_real;
#[path = "../src/kernel/tls_cv_verify.rs"]
mod tls_cv_verify_real;
#[path = "../src/kernel/tls_pqc.rs"]
mod tls_pqc_real;

// The real outbound TLS client under test.
#[path = "../src/kernel/tls_client.rs"]
mod tls_client;

use tls_client::{TlsClientSession, TlsClientState};

const CV_LABEL: &[u8] = b"TLS 1.3, server CertificateVerify";
const SIG_SCHEME_MLDSA65: [u8; 2] = [0x09, 0x05];

/// Build the RFC 8446 §4.4.3 signed content for a server CertificateVerify over
/// `transcript_hash`: 64 spaces || label || 0x00 || transcript_hash.
fn signed_content(transcript_hash: &[u8; 32]) -> Vec<u8> {
    let mut signed = Vec::new();
    signed.extend_from_slice(&[0x20u8; 64]);
    signed.extend_from_slice(CV_LABEL);
    signed.push(0x00);
    signed.extend_from_slice(transcript_hash);
    signed
}

/// CertificateVerify message body: scheme(2) || sig_len(2 BE) || signature.
fn cert_verify_body(scheme: [u8; 2], sig: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&scheme);
    body.extend_from_slice(&(sig.len() as u16).to_be_bytes());
    body.extend_from_slice(sig);
    body
}

#[test]
fn valid_certificate_verify_sets_cv_flag() {
    let seed = [0x11u8; 32];
    let mut s = TlsClientSession::new();
    s.test_set_mldsa65_pubkey(kernel::pqc_sig::public_mldsa65(&seed));

    // Sign over the EXACT transcript hash the verifier will compute (tail_len 0).
    let th = s.test_transcript_hash(0);
    let sig = kernel::pqc_sig::sign_mldsa65(&seed, &signed_content(&th));
    let body = cert_verify_body(SIG_SCHEME_MLDSA65, &sig);

    s.test_drive_cert_verify(&body, 0);

    assert!(
        s.test_cv_verified(),
        "a valid CertificateVerify signature must set the cv flag"
    );
    assert_ne!(s.test_state(), TlsClientState::Error);
}

#[test]
fn tampered_certificate_verify_is_rejected() {
    let seed = [0x22u8; 32];
    let mut s = TlsClientSession::new();
    s.test_set_mldsa65_pubkey(kernel::pqc_sig::public_mldsa65(&seed));

    let th = s.test_transcript_hash(0);
    let mut sig = kernel::pqc_sig::sign_mldsa65(&seed, &signed_content(&th));
    sig[0] ^= 0xFF; // corrupt the signature

    let body = cert_verify_body(SIG_SCHEME_MLDSA65, &sig);
    s.test_drive_cert_verify(&body, 0);

    assert!(
        !s.test_cv_verified(),
        "a tampered CertificateVerify must NOT set the cv flag"
    );
    assert_eq!(s.test_state(), TlsClientState::Error);
}

#[test]
fn finished_without_verified_certverify_does_not_establish() {
    // THE FIX (cd48c9e): the Finished MAC is keyed by the ECDHE handshake
    // secret, so a MITM can complete X25519, omit Certificate + CertificateVerify,
    // and send a valid Finished.  Before the fix the client reached Established
    // with server_pubkey == None and the pin check skipped.  Now it must refuse.
    let mut s = TlsClientSession::new();
    assert!(
        !s.test_cv_verified(),
        "fresh session has no verified CertVerify"
    );

    s.test_force_finished(&[0u8; 32]);

    assert_eq!(
        s.test_state(),
        TlsClientState::Error,
        "a Finished without a verified CertificateVerify must NOT complete the handshake"
    );
    assert_ne!(
        s.test_state(),
        TlsClientState::Established,
        "MITM that omits CertificateVerify must not reach Established"
    );
}

// ── Browser-blend ClientHello profile (2026-09-11) ──────────────────────────

/// Parse a ClientHello handshake message into (cipher_suite_bytes, exts).
fn parse_client_hello(hs: &[u8]) -> (Vec<u8>, Vec<(u16, Vec<u8>)>) {
    assert_eq!(hs[0], 0x01, "ClientHello msg type");
    let body_len = ((hs[1] as usize) << 16) | ((hs[2] as usize) << 8) | hs[3] as usize;
    let body = &hs[4..4 + body_len];
    let mut p = 2 + 32; // legacy_version + random
    let sid_len = body[p] as usize;
    p += 1 + sid_len;
    let cs_len = u16::from_be_bytes([body[p], body[p + 1]]) as usize;
    p += 2;
    let ciphers = body[p..p + cs_len].to_vec();
    p += cs_len;
    let comp_len = body[p] as usize;
    p += 1 + comp_len;
    let ext_total = u16::from_be_bytes([body[p], body[p + 1]]) as usize;
    p += 2;
    let ext_end = p + ext_total;
    let mut exts = Vec::new();
    while p < ext_end {
        let t = u16::from_be_bytes([body[p], body[p + 1]]);
        let l = u16::from_be_bytes([body[p + 2], body[p + 3]]) as usize;
        exts.push((t, body[p + 4..p + 4 + l].to_vec()));
        p += 4 + l;
    }
    assert_eq!(p, ext_end, "extensions must tile exactly");
    (ciphers, exts)
}

/// RFC 8701 GREASE values: 0x0A0A, 0x1A1A, .., 0xFAFA.
fn is_grease(v: u16) -> bool {
    v & 0x0F0F == 0x0A0A && (v >> 8) == (v & 0xFF)
}

#[test]
fn client_hello_browser_blend_profile() {
    let mut s = TlsClientSession::new();
    s.set_server_name(b"example.com");
    let hs = s.test_build_client_hello(&[0x42; 32], &[0x24; 32]);
    let (ciphers, exts) = parse_client_hello(&hs);

    // Cipher list: GREASE first, our real 1.3 suites present, inert 1.2
    // suites present for fingerprint realism.
    assert!(ciphers.len() >= 14);
    let first = u16::from_be_bytes([ciphers[0], ciphers[1]]);
    assert!(
        is_grease(first),
        "first cipher must be GREASE: {first:#06x}"
    );
    for want in [0x1301u16, 0x1303, 0xC02F, 0xC02B] {
        assert!(
            ciphers
                .chunks(2)
                .any(|c| u16::from_be_bytes([c[0], c[1]]) == want),
            "missing cipher {want:#06x}"
        );
    }

    // Extension presence + ordering (GREASE first; ECH computed last per
    // RFC 9849 §6.1.1, supported_versions right before it).
    let types: Vec<u16> = exts.iter().map(|(t, _)| *t).collect();
    assert!(is_grease(types[0]), "first extension must be GREASE");
    for want in [
        0x0000u16, 0x0017, 0xFF01, 0x000A, 0x000B, 0x0023, 0x0010, 0x000D, 0x0033, 0x002B,
    ] {
        assert!(types.contains(&want), "missing ext {want:#06x}");
    }
    assert_eq!(*types.last().unwrap(), 0xFE0D, "ECH extension last");
    assert_eq!(
        types[types.len() - 2],
        0x002B,
        "supported_versions just before ECH"
    );

    // GREASE ECH (0xFE0D) present with the draft §6.2 shape:
    // type=outer(0), kdf HKDF-SHA256(1), aead AES-128-GCM(1), config_id(1),
    // enc(32), payload(64).
    let ech = &exts.iter().find(|(t, _)| *t == 0xFE0D).unwrap().1;
    assert_eq!(ech.len(), 1 + 2 + 2 + 1 + 2 + 32 + 2 + 64);
    assert_eq!(ech[0], 0x00, "outer type");
    assert_eq!(
        &ech[1..5],
        &[0x00, 0x01, 0x00, 0x01],
        "mandatory ciphersuite"
    );

    // supported_versions offers ONLY TLS 1.3 — the inert 1.2 cipher-suite
    // entries can never be negotiated.
    let sv = &exts.iter().find(|(t, _)| *t == 0x002B).unwrap().1;
    assert_eq!(sv.as_slice(), &[0x02, 0x03, 0x04]);

    // supported_groups: GREASE, then X25519MLKEM768 only by default.
    let sg = &exts.iter().find(|(t, _)| *t == 0x000A).unwrap().1;
    let gl = u16::from_be_bytes([sg[0], sg[1]]) as usize;
    assert_eq!(gl + 2, sg.len());
    assert!(is_grease(u16::from_be_bytes([sg[2], sg[3]])));
    assert_eq!(&sg[4..6], &[0x11, 0xEC]);

    // sig_algs: ML-DSA-65 only by default.
    let sa = &exts.iter().find(|(t, _)| *t == 0x000D).unwrap().1;
    assert_eq!(sa.as_slice(), &[0x00, 0x02, 0x09, 0x05]);

    // key_share: GREASE dummy entry first, then only the hybrid share.
    let ks = &exts.iter().find(|(t, _)| *t == 0x0033).unwrap().1;
    assert!(is_grease(u16::from_be_bytes([ks[2], ks[3]])));
    let list_len = u16::from_be_bytes([ks[0], ks[1]]) as usize;
    assert_eq!(list_len + 2, ks.len());
    assert_eq!(&ks[7..9], &[0x11, 0xEC]);
    assert_eq!(u16::from_be_bytes([ks[9], ks[10]]), 1216);
    let x_at = 11 + 1216;
    assert_eq!(ks.len(), x_at);

    // RFC 8446: the GREASE key_share group MUST be one of the advertised
    // supported_groups — OpenSSL 4.0.2's extract_keyshares fatally rejects
    // a mismatch (caught in live interop 2026-09-11).
    let sg_grease = u16::from_be_bytes([sg[2], sg[3]]);
    let ks_grease = u16::from_be_bytes([ks[2], ks[3]]);
    assert_eq!(
        sg_grease, ks_grease,
        "GREASE key_share group must match supported_groups"
    );
}

// ── Real ECH (RFC 9849) ClientHello pair construction ───────────────────────

/// Generated with: openssl ech -out pem -public_name testlocal.example \
///   -max_name_len 32 -suite "0x20,1,1" -ech_version 0xfe0d
fn test_ech_config() -> kernel::ech::EchConfig {
    let kem = kernel::tls_pqc::ClientKem::generate(&[0x11; 32], &[0x22; 32]);
    let public_key = *kem.ek_bytes();
    let public_name = "testlocal.example";
    let mut raw = Vec::new();
    raw.push(0x42);
    raw.extend_from_slice(&0x0041u16.to_be_bytes());
    raw.extend_from_slice(&1184u16.to_be_bytes());
    raw.extend_from_slice(&public_key);
    raw.extend_from_slice(&4u16.to_be_bytes());
    raw.extend_from_slice(&1u16.to_be_bytes());
    raw.extend_from_slice(&1u16.to_be_bytes());
    raw.push(32);
    raw.push(public_name.len() as u8);
    raw.extend_from_slice(public_name.as_bytes());
    raw.extend_from_slice(&0u16.to_be_bytes());
    kernel::ech::EchConfig {
        config_id: 0x42,
        public_key,
        public_name: alloc::string::String::from(public_name),
        maximum_name_length: 32,
        raw,
        source_b64: alloc::string::String::new(),
    }
}

#[test]
fn ech_outer_hello_hides_inner_sni() {
    let mut s = TlsClientSession::new();
    s.set_server_name(b"secret-backend.example");
    s.set_ech_config(test_ech_config());
    s.start_handshake();
    let tx = s.drain_tx();

    // First record: handshake(0x16), then the ClientHelloOuter HS message.
    assert_eq!(tx[0], 0x16);
    let hs = &tx[5..];
    let (_ciphers, exts) = parse_client_hello(hs);

    // Outer SNI is the ECHConfig public_name, NOT the real server name.
    let sni = &exts.iter().find(|(t, _)| *t == 0x0000).unwrap().1;
    // body: list_len(2) type(1) name_len(2) name(...)
    let name = &sni[5..];
    assert_eq!(name, b"testlocal.example");

    // The privacy invariant: the real SNI appears NOWHERE in the outer
    // hello — it exists only inside the HPKE-encrypted payload.
    let real = b"secret-backend.example";
    assert!(
        !hs.windows(real.len()).any(|w| w == &real[..]),
        "inner SNI leaked into ClientHelloOuter"
    );

    // The ECH extension carries the outer variant: type 0, mandatory
    // ciphersuite, our config_id, ML-KEM-768 enc, non-zero ciphertext payload.
    let ech_ext = &exts.iter().find(|(t, _)| *t == 0xFE0D).unwrap().1;
    assert_eq!(ech_ext[0], 0x00, "outer variant");
    assert_eq!(&ech_ext[1..5], &[0x00, 0x01, 0x00, 0x01]);
    assert_eq!(ech_ext[5], 0x42, "config_id from the ML-KEM config");
    let enc_len = u16::from_be_bytes([ech_ext[6], ech_ext[7]]) as usize;
    assert_eq!(enc_len, 1088);
    let pl = u16::from_be_bytes([ech_ext[8 + enc_len], ech_ext[9 + enc_len]]) as usize;
    let payload = &ech_ext[10 + enc_len..10 + enc_len + pl];
    assert!(payload.len() > 32, "payload holds the padded inner hello");
    assert!(
        payload.iter().any(|&b| b != 0),
        "payload must be sealed ciphertext, not the zero placeholder"
    );
}

// ── KEYS-1 (2026-09-29, [security-crypto-trust-16]) ─────────────────────────
// RFC 8446 §4.4.3: RSASSA-PKCS1-v1_5 schemes MUST NOT be used in
// CertificateVerify; they may only be advertised for certificate
// signatures.  The client used to accept rsa_pkcs1_sha256 (0x0401) here.
#[test]
fn rsa_certificate_verify_accepts_only_pss() {
    assert!(TlsClientSession::test_cv_scheme_allowed_for_rsa([
        0x08, 0x04
    ]));
    assert!(!TlsClientSession::test_cv_scheme_allowed_for_rsa([
        0x04, 0x01
    ]));
    assert!(!TlsClientSession::test_cv_scheme_allowed_for_rsa([
        0x08, 0x07
    ]));
    assert!(!TlsClientSession::test_cv_scheme_allowed_for_rsa([
        0x04, 0x03
    ]));
}

// ── PQC-3 (2026-10-10): X25519MLKEM768 ServerHello handling ────────────────

/// Extract (hybrid share, x25519 share) from the client's ClientHello.
fn client_shares(hs: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let (_, exts) = parse_client_hello(hs);
    let ks = &exts.iter().find(|(t, _)| *t == 0x0033).unwrap().1;
    let hybrid = ks[11..11 + 1216].to_vec();
    let x_at = 11 + 1184;
    (hybrid, ks[x_at..x_at + 32].to_vec())
}

fn server_hello(session_id: &[u8; 32], key_share_ext: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&[0x03, 0x03]);
    body.extend_from_slice(&[0x5A; 32]);
    body.push(32);
    body.extend_from_slice(session_id);
    body.extend_from_slice(&[0x13, 0x03]);
    body.push(0);
    let mut exts = Vec::new();
    exts.extend_from_slice(&[0x00, 0x2B, 0x00, 0x02, 0x03, 0x04]);
    exts.extend_from_slice(&[0x00, 0x33]);
    exts.extend_from_slice(&(key_share_ext.len() as u16).to_be_bytes());
    exts.extend_from_slice(key_share_ext);
    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);
    let mut hs = vec![
        0x02,
        (body.len() >> 16) as u8,
        (body.len() >> 8) as u8,
        body.len() as u8,
    ];
    hs.extend_from_slice(&body);
    let mut rec = vec![0x16, 0x03, 0x03];
    rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
    rec.extend_from_slice(&hs);
    rec
}

fn key_share_ext(group: [u8; 2], key: &[u8]) -> Vec<u8> {
    let mut v = group.to_vec();
    v.extend_from_slice(&(key.len() as u16).to_be_bytes());
    v.extend_from_slice(key);
    v
}

fn started_session() -> (TlsClientSession, Vec<u8>, Vec<u8>, [u8; 32]) {
    let mut s = TlsClientSession::new();
    s.set_server_name(b"example.com");
    s.start_handshake();
    let tx = s.drain_tx();
    let hs = tx[5..].to_vec();
    let (hybrid, x) = client_shares(&hs);
    // legacy_session_id = bytes 4+2+32+1 .. +32 of the handshake message
    let mut sid = [0u8; 32];
    sid.copy_from_slice(&hs[39..71]);
    (s, hybrid, x, sid)
}

#[test]
fn hybrid_kem_round_trip_with_test_rng_coins() {
    let mut d = [0u8; 32];
    let mut z = [0u8; 32];
    kernel::rng::getrandom(&mut d);
    kernel::rng::getrandom(&mut z);
    assert_eq!(d, z, "the scripted RNG restarts for each buffer");
    let kem = kernel::tls_pqc::ClientKem::generate(&d, &z);
    let share =
        kernel::tls_pqc::client_share(kem.ek_bytes(), &kernel::tls_pqc::x25519_public(&[0x33; 32]));
    let response = kernel::tls_pqc::server_respond(&share, &[0x55; 32], &[0x44; 32]).unwrap();
    let secret = kem.finish(&response.share, &[0x33; 32]).unwrap();
    assert_eq!(secret.as_slice(), response.secret.as_slice());
}

#[test]
fn hybrid_server_hello_advances_to_encrypted_handshake() {
    install_mldsa65();
    let (mut s, hybrid, _x, sid) = started_session();
    let resp = kernel::tls_pqc::server_respond(&hybrid, &[0x55; 32], &[0x44; 32])
        .expect("client share valid");
    s.feed(&server_hello(
        &sid,
        &key_share_ext([0x11, 0xEC], &resp.share),
    ));
    assert_eq!(s.test_state(), TlsClientState::WaitEncryptedHandshake);
    assert_eq!(s.test_negotiated_group(), [0x11, 0xEC]);
    let expected = scripted::handshake_secret(resp.secret.as_slice());
    assert_eq!(s.test_handshake_secret(), expected);
    assert!(s.drain_tx().is_empty(), "no alert");
}

#[test]
fn hybrid_server_share_wrong_length_is_illegal_parameter() {
    let (mut s, hybrid, _x, sid) = started_session();
    let resp = kernel::tls_pqc::server_respond(&hybrid, &[0x55; 32], &[0x44; 32]).unwrap();
    s.feed(&server_hello(
        &sid,
        &key_share_ext([0x11, 0xEC], &resp.share[..1119]),
    ));
    assert_eq!(s.test_state(), TlsClientState::Error);
    let tx = s.drain_tx();
    assert_eq!(&tx[..5], &[0x15, 0x03, 0x03, 0x00, 0x02]);
    assert_eq!(&tx[5..7], &[2, 47]);
}

#[test]
fn server_selecting_unoffered_group_is_illegal_parameter() {
    // P-256 answer without a HelloRetryRequest: we never sent a P-256 share.
    let (mut s, _hybrid, _x, sid) = started_session();
    s.feed(&server_hello(
        &sid,
        &key_share_ext([0x00, 0x17], &[0x04; 65]),
    ));
    assert_eq!(s.test_state(), TlsClientState::Error);
    let tx = s.drain_tx();
    assert_eq!(&tx[5..7], &[2, 47]);
}

#[test]
fn classical_x25519_server_hello_is_refused_by_default() {
    let (mut s, _hybrid, _x, sid) = started_session();
    s.feed(&server_hello(
        &sid,
        &key_share_ext([0x00, 0x1D], &kernel::tls_pqc::x25519_public(&[0x44; 32])),
    ));
    assert_eq!(s.test_state(), TlsClientState::Error);
    assert_eq!(&s.drain_tx()[5..7], &[2, 47]);
}

#[test]
fn all_zero_x25519_server_share_is_illegal_parameter() {
    let (mut s, _hybrid, _x, sid) = started_session();
    s.feed(&server_hello(
        &sid,
        &key_share_ext([0x00, 0x1D], &[0u8; 32]),
    ));
    assert_eq!(s.test_state(), TlsClientState::Error);
    assert_eq!(&s.drain_tx()[5..7], &[2, 47]);
}

#[test]
fn short_key_share_extension_does_not_panic() {
    // Pre-PQC-3 the parser indexed ext_data[0..2] unconditionally: a 1-byte
    // key_share extension from a MITM panicked the kernel (→ device reset).
    let (mut s, _hybrid, _x, sid) = started_session();
    s.feed(&server_hello(&sid, &[0x11]));
    assert_eq!(s.test_state(), TlsClientState::Error);
    assert_eq!(&s.drain_tx()[5..7], &[2, 50], "decode_error");
}

// ── TLS 1.3 client authentication (Plan D Task 1, 2026-11-26) ──────────────
//
// A scripted TLS 1.3 server drives the REAL client through a complete
// handshake.  Everything on the server side — key schedule, record
// protection, Finished MACs, CertificateVerify signing and checking — is
// written here from RFC 8446 directly on top of RustCrypto primitives
// (hkdf / hmac / chacha20poly1305 / ed25519-dalek / p256), not on top of
// any kernel TLS code, so a transcript or key-schedule mistake in the client
// cannot be mirrored by the peer.  `test_key_schedule_matches_rfc8448` pins
// the scripted schedule itself to the published RFC 8448 §3 values.

mod scripted {
    use super::*;
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    use chacha20poly1305::ChaCha20Poly1305;
    use hmac::{Hmac, Mac};
    use sha2::{Digest, Sha256};

    pub const SERVER_SEED: [u8; 32] = [0x05; 32];
    /// An unprotected change_cipher_spec record (payload 0x01).
    pub const COMPAT_CCS: [u8; 6] = [0x14, 0x03, 0x03, 0x00, 0x01, 0x01];
    pub const SERVER_X25519_SECRET: [u8; 32] = [0x44; 32];

    pub fn sha256(b: &[u8]) -> [u8; 32] {
        Sha256::digest(b).into()
    }
    pub fn extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(salt).unwrap();
        m.update(ikm);
        m.finalize().into_bytes().into()
    }
    pub fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
        extract(key, data)
    }
    /// RFC 8446 §7.1 HKDF-Expand-Label.
    pub fn expand_label(secret: &[u8], label: &[u8], ctx: &[u8], len: usize) -> Vec<u8> {
        let mut info = Vec::new();
        info.extend_from_slice(&(len as u16).to_be_bytes());
        info.push((6 + label.len()) as u8);
        info.extend_from_slice(b"tls13 ");
        info.extend_from_slice(label);
        info.push(ctx.len() as u8);
        info.extend_from_slice(ctx);
        let hk = hkdf::Hkdf::<Sha256>::from_prk(secret).unwrap();
        let mut out = vec![0u8; len];
        hk.expand(&info, &mut out).unwrap();
        out
    }
    pub fn derive(secret: &[u8], label: &[u8], th: &[u8; 32]) -> [u8; 32] {
        expand_label(secret, label, th, 32).try_into().unwrap()
    }
    pub fn early_secret() -> [u8; 32] {
        extract(&[0u8; 32], &[0u8; 32])
    }
    pub fn handshake_secret(ecdhe: &[u8]) -> [u8; 32] {
        extract(&derive(&early_secret(), b"derived", &sha256(b"")), ecdhe)
    }
    pub fn master_secret(hs: &[u8; 32]) -> [u8; 32] {
        extract(&derive(hs, b"derived", &sha256(b"")), &[0u8; 32])
    }

    /// One direction of record protection (TLS_CHACHA20_POLY1305_SHA256).
    pub struct Dir {
        key: [u8; 32],
        iv: [u8; 12],
        seq: u64,
    }
    impl Dir {
        pub fn new(traffic_secret: &[u8; 32]) -> Self {
            Self {
                key: expand_label(traffic_secret, b"key", b"", 32)
                    .try_into()
                    .unwrap(),
                iv: expand_label(traffic_secret, b"iv", b"", 12)
                    .try_into()
                    .unwrap(),
                seq: 0,
            }
        }
        fn nonce(&self) -> [u8; 12] {
            let mut n = self.iv;
            for (i, b) in self.seq.to_be_bytes().iter().enumerate() {
                n[4 + i] ^= b;
            }
            n
        }
        pub fn seal(&mut self, inner_type: u8, data: &[u8]) -> Vec<u8> {
            let mut inner = data.to_vec();
            inner.push(inner_type);
            let len = (inner.len() + 16) as u16;
            let hdr = [0x17, 0x03, 0x03, (len >> 8) as u8, len as u8];
            let ct = ChaCha20Poly1305::new_from_slice(&self.key)
                .unwrap()
                .encrypt(
                    (&self.nonce()).into(),
                    Payload {
                        msg: &inner,
                        aad: &hdr,
                    },
                )
                .unwrap();
            self.seq += 1;
            let mut rec = hdr.to_vec();
            rec.extend_from_slice(&ct);
            rec
        }
        /// Open one record (header included); returns (inner_type, data).
        pub fn open(&mut self, rec: &[u8]) -> Option<(u8, Vec<u8>)> {
            let pt = ChaCha20Poly1305::new_from_slice(&self.key)
                .unwrap()
                .decrypt(
                    (&self.nonce()).into(),
                    Payload {
                        msg: &rec[5..],
                        aad: &rec[..5],
                    },
                )
                .ok()?;
            self.seq += 1;
            let (ty, data) = pt.split_last()?;
            Some((*ty, data.to_vec()))
        }
    }

    pub fn hs_msg(ty: u8, body: &[u8]) -> Vec<u8> {
        let mut m = vec![
            ty,
            (body.len() >> 16) as u8,
            (body.len() >> 8) as u8,
            body.len() as u8,
        ];
        m.extend_from_slice(body);
        m
    }

    /// Split a byte stream into TLS records.
    pub fn records(mut b: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while b.len() >= 5 {
            let l = u16::from_be_bytes([b[3], b[4]]) as usize;
            out.push(b[..5 + l].to_vec());
            b = &b[5 + l..];
        }
        assert!(b.is_empty(), "trailing partial record");
        out
    }

    /// Split concatenated handshake messages into (type, body).
    pub fn messages(mut b: &[u8]) -> Vec<(u8, Vec<u8>)> {
        let mut out = Vec::new();
        while b.len() >= 4 {
            let l = u32::from_be_bytes([0, b[1], b[2], b[3]]) as usize;
            out.push((b[0], b[4..4 + l].to_vec()));
            b = &b[4 + l..];
        }
        assert!(b.is_empty(), "trailing partial handshake message");
        out
    }

    /// What the scripted server puts in its CertificateRequest.
    pub struct CertReq {
        pub context: Vec<u8>,
        pub sig_algs: Vec<[u8; 2]>,
    }

    pub fn cert_request_body(cr: &CertReq) -> Vec<u8> {
        let mut b = vec![cr.context.len() as u8];
        b.extend_from_slice(&cr.context);
        let mut list = Vec::new();
        for s in &cr.sig_algs {
            list.extend_from_slice(s);
        }
        let mut ext = (list.len() as u16).to_be_bytes().to_vec();
        ext.extend_from_slice(&list);
        let mut exts = vec![0x00, 0x0D];
        exts.extend_from_slice(&(ext.len() as u16).to_be_bytes());
        exts.extend_from_slice(&ext);
        b.extend_from_slice(&(exts.len() as u16).to_be_bytes());
        b.extend_from_slice(&exts);
        b
    }

    /// Everything the server side observed, for the tests to assert on.
    pub struct Run {
        pub client: TlsClientSession,
        /// Transcript THROUGH the server Finished (CH .. server Finished).
        pub th_server_finished: [u8; 32],
        /// Full transcript bytes after the server flight.
        pub transcript: Vec<u8>,
        /// The client's second flight, decrypted, in order.
        pub client_msgs: Vec<(u8, Vec<u8>)>,
        /// Raw handshake bytes of that flight (for transcript slicing).
        pub client_flight: Vec<u8>,
        pub client_hs_secret: [u8; 32],
        pub master: [u8; 32],
        pub records_in_flight: usize,
        /// Fatal alert descriptions the client sent (decrypted).
        pub alerts: Vec<u8>,
    }

    /// Drive `client` (already configured, not started) through a full
    /// handshake.  `cert_req` = Some → a CertificateRequest between
    /// EncryptedExtensions and Certificate (RFC 8446 §4.3.2 order).
    /// `cr_body_override` replaces the CertificateRequest body verbatim
    /// (malformed-input tests).
    pub fn run(
        client: TlsClientSession,
        cert_req: Option<&CertReq>,
        cr_body_override: Option<&[u8]>,
    ) -> Run {
        run_with(client, cert_req, cr_body_override, false)
    }

    /// `run`, optionally with a middlebox-compat change_cipher_spec record
    /// right after the ServerHello (RFC 8446 §5 / D.4).
    pub fn run_with(
        mut client: TlsClientSession,
        cert_req: Option<&CertReq>,
        cr_body_override: Option<&[u8]>,
        compat_ccs_after_sh: bool,
    ) -> Run {
        client.set_server_name(b"localhost");
        client.start_handshake();
        let ch_rec = client.drain_tx();
        assert_eq!(ch_rec[0], 0x16);
        let ch = ch_rec[5..].to_vec();
        let (hybrid, client_x) = client_shares(&ch);
        let mut sid = [0u8; 32];
        sid.copy_from_slice(&ch[39..71]);

        let response = kernel::tls_pqc::server_respond(&hybrid, &[0x55; 32], &[0x44; 32])
            .expect("valid hybrid client share");
        let mut transcript = ch.clone();
        let sh_rec = server_hello(&sid, &key_share_ext([0x11, 0xEC], &response.share));
        transcript.extend_from_slice(&sh_rec[5..]);
        client.feed(&sh_rec);
        assert_eq!(client.test_state(), TlsClientState::WaitEncryptedHandshake);
        if compat_ccs_after_sh {
            client.feed(&COMPAT_CCS);
            assert_eq!(
                client.test_state(),
                TlsClientState::WaitEncryptedHandshake,
                "a compat CCS after ServerHello is ignored"
            );
        }

        let ecdhe = x25519_dalek::x25519(
            SERVER_X25519_SECRET,
            <[u8; 32]>::try_from(client_x.as_slice()).unwrap(),
        );
        assert_eq!(&response.secret[32..], &ecdhe, "X25519 halves must agree");
        let hs = handshake_secret(response.secret.as_slice());
        assert_eq!(client.test_handshake_secret(), hs);
        let th_sh = sha256(&transcript);
        let c_hs = derive(&hs, b"c hs traffic", &th_sh);
        let s_hs = derive(&hs, b"s hs traffic", &th_sh);
        let mut s_write = Dir::new(&s_hs);

        // EncryptedExtensions (empty), [CertificateRequest], Certificate,
        // CertificateVerify, Finished — one record, as most servers send it.
        let mut flight = hs_msg(0x08, &[0x00, 0x00]);
        if let Some(body) = cr_body_override {
            flight.extend_from_slice(&hs_msg(0x0D, body));
        } else if let Some(cr) = cert_req {
            flight.extend_from_slice(&hs_msg(0x0D, &cert_request_body(cr)));
        }
        let cert = include_bytes!("fixtures/tls_client_auth/server_mldsa65.der");
        let mut cbody = vec![0x00];
        let entry_len = 3 + cert.len() + 2;
        cbody.extend_from_slice(&[
            (entry_len >> 16) as u8,
            (entry_len >> 8) as u8,
            entry_len as u8,
        ]);
        cbody.extend_from_slice(&[0, (cert.len() >> 8) as u8, cert.len() as u8]);
        cbody.extend_from_slice(cert);
        cbody.extend_from_slice(&[0, 0]);
        flight.extend_from_slice(&hs_msg(0x0B, &cbody));
        let mut th_buf = transcript.clone();
        th_buf.extend_from_slice(&flight);
        let th_cert = sha256(&th_buf);
        let sig = kernel::pqc_sig::sign_mldsa65(&SERVER_SEED, &signed_content(&th_cert));
        flight.extend_from_slice(&hs_msg(0x0F, &cert_verify_body(SIG_SCHEME_MLDSA65, &sig)));
        let mut th_buf = transcript.clone();
        th_buf.extend_from_slice(&flight);
        let s_fin_key = expand_label(&s_hs, b"finished", b"", 32);
        let s_verify = hmac(&s_fin_key, &sha256(&th_buf));
        flight.extend_from_slice(&hs_msg(0x14, &s_verify));
        transcript.extend_from_slice(&flight);
        let th_server_finished = sha256(&transcript);
        client.feed(&s_write.seal(0x16, &flight));
        if cr_body_override.is_none() {
            assert_eq!(
                client.test_state(),
                TlsClientState::Established,
                "server flight must establish the ML-DSA session"
            );
        }

        // Client's second flight under the client handshake traffic key.
        let out = client.drain_tx();
        let mut c_read = Dir::new(&c_hs);
        let mut client_flight = Vec::new();
        let mut alerts = Vec::new();
        let recs = records(&out);
        for rec in &recs {
            if rec[0] == 0x14 {
                continue; // middlebox-compat CCS, not protected
            }
            let (ty, data) = c_read
                .open(rec)
                .expect("client flight decrypts under c hs traffic");
            if ty == 0x15 {
                alerts.push(data[1]);
                continue;
            }
            assert_eq!(ty, 0x16, "client flight must be handshake content");
            client_flight.extend_from_slice(&data);
        }
        if cr_body_override.is_none() {
            assert!(alerts.is_empty(), "client sent TLS alerts: {alerts:?}");
        }
        Run {
            client,
            th_server_finished,
            transcript,
            client_msgs: messages(&client_flight),
            client_flight,
            client_hs_secret: c_hs,
            master: master_secret(&hs),
            records_in_flight: recs.len(),
            alerts,
        }
    }

    impl Run {
        /// Transcript hash through the first `n` client messages.
        pub fn th_through_client(&self, n: usize) -> [u8; 32] {
            let mut b = self.transcript.clone();
            let mut rest = self.client_flight.as_slice();
            for _ in 0..n {
                let l = u32::from_be_bytes([0, rest[1], rest[2], rest[3]]) as usize;
                b.extend_from_slice(&rest[..4 + l]);
                rest = &rest[4 + l..];
            }
            sha256(&b)
        }

        /// Assert the last client message is a Finished that verifies over
        /// the transcript through every preceding client message.
        pub fn assert_client_finished(&self) {
            let n = self.client_msgs.len();
            let (ty, body) = &self.client_msgs[n - 1];
            assert_eq!(*ty, 0x14, "client flight must end with Finished");
            let key = expand_label(&self.client_hs_secret, b"finished", b"", 32);
            let want = hmac(&key, &self.th_through_client(n - 1));
            assert_eq!(
                body.as_slice(),
                &want,
                "client Finished MAC (RFC 8446 §4.4.4)"
            );
        }

        /// Application data both ways under keys derived from the transcript
        /// THROUGH THE SERVER FINISHED (RFC 8446 §7.1) — never including the
        /// client's Certificate / CertificateVerify.
        pub fn assert_app_data_roundtrip(&mut self) {
            assert_eq!(self.client.test_state(), TlsClientState::Established);
            let c_ap = derive(&self.master, b"c ap traffic", &self.th_server_finished);
            let s_ap = derive(&self.master, b"s ap traffic", &self.th_server_finished);
            self.client.send_app_data(b"GET /v1/boards/self/bundle");
            let tx = self.client.drain_tx();
            let (ty, data) = Dir::new(&c_ap).open(&tx).expect("client app data decrypts");
            assert_eq!(ty, 0x17);
            assert_eq!(data, b"GET /v1/boards/self/bundle");
            self.client
                .feed(&Dir::new(&s_ap).seal(0x17, b"HTTP/1.1 204"));
            assert_eq!(self.client.rx_buf, b"HTTP/1.1 204");
        }

        /// Plan D Task 4 e2e: a response delivered as ONE large TCP drain
        /// (many complete records, far above the 32 KiB pending cap) must
        /// reach `rx_buf` intact, not kill the session.
        pub fn assert_large_burst_delivered(&mut self, total: usize) {
            assert_eq!(self.client.test_state(), TlsClientState::Established);
            let s_ap = derive(&self.master, b"s ap traffic", &self.th_server_finished);
            let mut dir = Dir::new(&s_ap);
            let plain: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
            let mut burst = Vec::new();
            for chunk in plain.chunks(16_384) {
                burst.extend_from_slice(&dir.seal(0x17, chunk));
            }
            assert!(burst.len() > 8 * 32_768);
            // Also split mid-record: the tail of the first drain is partial.
            let cut = burst.len() - 1_000;
            self.client.feed(&burst[..cut]);
            assert_eq!(self.client.test_state(), TlsClientState::Established);
            self.client.feed(&burst[cut..]);
            assert_eq!(self.client.test_state(), TlsClientState::Established);
            assert_eq!(self.client.rx_buf, plain);
        }

        /// Fix round 3 (2026-11-26, review I-C): an AUTHENTICATED
        /// close_notify (inner content type 21) in the middle of one large
        /// drain, followed by more than the 32 KiB pending cap of further
        /// records.  The session ends `Closing` with everything before the
        /// alert delivered — not `Error`, and not dropped (it was silently
        /// ignored before this round).
        pub fn assert_encrypted_close_notify_mid_burst(&mut self) {
            let s_ap = derive(&self.master, b"s ap traffic", &self.th_server_finished);
            let mut dir = Dir::new(&s_ap);
            let before: Vec<u8> = (0..40_000).map(|i| (i % 241) as u8).collect();
            let mut burst = Vec::new();
            for chunk in before.chunks(16_384) {
                burst.extend_from_slice(&dir.seal(0x17, chunk));
            }
            burst.extend_from_slice(&dir.seal(0x15, &[0x01, 0x00]));
            for _ in 0..6 {
                burst.extend_from_slice(&dir.seal(0x17, &[0xAB; 16_384]));
            }
            assert!(burst.len() > 2 * 32_768);
            self.client.feed(&burst);
            assert_eq!(self.client.test_state(), TlsClientState::Closing);
            assert_eq!(self.client.rx_buf, before);
            // More bytes after the close are ignored, the state stays.
            self.client.feed(&[0x17; 70_000]);
            assert_eq!(self.client.test_state(), TlsClientState::Closing);
            assert_eq!(self.client.rx_buf, before);
        }

        /// Review I-C: the 7 bytes an on-path attacker can inject
        /// (`15 03 03 00 02 01 00`, an UNPROTECTED warning close_notify) after
        /// part of a response used to end the session as a clean close, so a
        /// truncated body was returned as success.  Once handshake keys are
        /// installed any unprotected alert, handshake or (after the
        /// handshake) change_cipher_spec record is `unexpected_message`:
        /// `Error`, an encrypted fatal alert queued, records after it unread.
        pub fn assert_plaintext_record_after_handshake_is_error(&mut self, record: &[u8]) {
            let s_ap = derive(&self.master, b"s ap traffic", &self.th_server_finished);
            let c_ap = derive(&self.master, b"c ap traffic", &self.th_server_finished);
            let mut dir = Dir::new(&s_ap);
            let mut burst = dir.seal(0x17, b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nhalf");
            burst.extend_from_slice(record);
            burst.extend_from_slice(&dir.seal(0x17, b"-a-body"));
            self.client.feed(&burst);
            assert_eq!(self.client.test_state(), TlsClientState::Error);
            assert_eq!(
                self.client.rx_buf, b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nhalf",
                "nothing after the injected record is delivered"
            );
            let tx = self.client.drain_tx();
            let (ty, data) = Dir::new(&c_ap)
                .open(&tx)
                .expect("the alert is protected under c ap traffic");
            assert_eq!((ty, data.as_slice()), (0x15, &[0x02, 10][..]));
        }

        /// A protected FATAL alert after the handshake fails the session
        /// (it used to be dropped like the close_notify).
        pub fn assert_encrypted_fatal_alert_is_error(&mut self) {
            let s_ap = derive(&self.master, b"s ap traffic", &self.th_server_finished);
            let mut dir = Dir::new(&s_ap);
            let mut burst = dir.seal(0x17, b"partial");
            burst.extend_from_slice(&dir.seal(0x15, &[0x02, 80]));
            self.client.feed(&burst);
            assert_eq!(self.client.test_state(), TlsClientState::Error);
            assert_eq!(self.client.last_alert_code, 80);
            assert_eq!(self.client.rx_buf, b"partial");
        }

        /// A record header announcing more than the 2^14 + 256 maximum, in
        /// the middle of a burst: `Error` at once, no panic, no unbounded
        /// buffering, records before it delivered.
        pub fn assert_overlength_record_mid_burst(&mut self) {
            let s_ap = derive(&self.master, b"s ap traffic", &self.th_server_finished);
            let mut dir = Dir::new(&s_ap);
            let mut burst = dir.seal(0x17, b"HTTP/1.1 200 OK");
            burst.extend_from_slice(&[0x17, 0x03, 0x03, 0xFF, 0xFF]);
            burst.extend(core::iter::repeat_n(0u8, 100_000));
            self.client.feed(&burst);
            assert_eq!(self.client.test_state(), TlsClientState::Error);
            assert_eq!(self.client.rx_buf, b"HTTP/1.1 200 OK");
        }
    }
}

use scripted::CertReq;

const CLIENT_MLDSA65_SEED: [u8; 32] = [0x06; 32];
const CLIENT_P256_SCALAR: [u8; 32] = {
    let mut s = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        s[i] = 0x21 + i as u8;
        i += 1;
    }
    s
};
const CLIENT_MLDSA65_CERT: &[u8] = include_bytes!("fixtures/tls_client_auth/client_mldsa65.der");
const CLIENT_P256_CERT: &[u8] = include_bytes!("fixtures/tls_client_auth/client_p256.der");
const CLIENT_CV_LABEL: &[u8] = b"TLS 1.3, client CertificateVerify";

fn install_mldsa65() {
    kernel::device_identity::install(
        Some(kernel::identity_material::IdentityKey::MlDsa65 {
            seed: CLIENT_MLDSA65_SEED,
        }),
        CLIENT_MLDSA65_CERT,
    );
}
fn install_p256() {
    kernel::device_identity::install(
        Some(kernel::identity_material::IdentityKey::P256 {
            scalar: CLIENT_P256_SCALAR,
        }),
        CLIENT_P256_CERT,
    );
}
fn both_schemes() -> CertReq {
    CertReq {
        context: Vec::new(),
        sig_algs: vec![[0x09, 0x05]],
    }
}
fn opted_in() -> TlsClientSession {
    let mut s = TlsClientSession::new();
    s.set_client_auth(true);
    s
}

/// Parse a Certificate body → (context, list of cert_data).
fn parse_certificate(body: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
    let cl = body[0] as usize;
    let ctx = body[1..1 + cl].to_vec();
    let mut p = 1 + cl;
    let list_len = u32::from_be_bytes([0, body[p], body[p + 1], body[p + 2]]) as usize;
    p += 3;
    let end = p + list_len;
    assert_eq!(end, body.len(), "certificate_list tiles the body");
    let mut certs = Vec::new();
    while p < end {
        let l = u32::from_be_bytes([0, body[p], body[p + 1], body[p + 2]]) as usize;
        p += 3;
        certs.push(body[p..p + l].to_vec());
        p += l;
        let el = u16::from_be_bytes([body[p], body[p + 1]]) as usize;
        p += 2 + el;
    }
    (ctx, certs)
}

/// Independently check a client CertificateVerify body against `cert_der`.
fn client_cv_ok(cert_der: &[u8], body: &[u8], th: &[u8; 32]) -> bool {
    let scheme = [body[0], body[1]];
    let sl = u16::from_be_bytes([body[2], body[3]]) as usize;
    assert_eq!(4 + sl, body.len());
    let sig = &body[4..];
    let mut signed = vec![0x20u8; 64];
    signed.extend_from_slice(CLIENT_CV_LABEL);
    signed.push(0);
    signed.extend_from_slice(th);
    assert_eq!(scheme, [0x09, 0x05]);
    let pk = kernel::x509_spki::parse_mldsa65_spki(cert_der).expect("mldsa65 spki");
    let signature: &[u8; 3309] = sig.try_into().expect("ML-DSA-65 signature length");
    kernel::pqc_sig::verify_mldsa65(&pk, &signed, signature)
}

#[test]
fn test_key_schedule_matches_rfc8448() {
    // RFC 8448 §3 (Simple 1-RTT Handshake): pins the SCRIPTED server's key
    // schedule, so the assertions below check the client against RFC values
    // rather than against a second copy of the same mistake.
    let hex = |s: &str| -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    };
    assert_eq!(
        scripted::early_secret().to_vec(),
        hex("33ad0a1c607ec03b09e6cd9893680ce210adf300aa1f2660e1b22e10f170f92a")
    );
    let hs = scripted::handshake_secret(&hex(
        "8bd4054fb55b9d63fdfbacf9f04b9f0d35e6d63f537563efd46272900f89492d",
    ));
    assert_eq!(
        hs.to_vec(),
        hex("1dc826e93606aa6fdc0aadc12f741b01046aa6b99f691ed221a9f0ca043fbeac")
    );
    assert_eq!(
        scripted::master_secret(&hs).to_vec(),
        hex("18df06843d13a08bf2a449844c5f8a478001bc4d4c627984d5a41da8d0402919")
    );
}

#[test]
fn client_auth_sends_identity_when_opted_in() {
    for (install, cert, scheme) in [(install_mldsa65 as fn(), CLIENT_MLDSA65_CERT, [0x09, 0x05])] {
        install();
        let mut run = scripted::run(opted_in(), Some(&both_schemes()), None);
        let types: Vec<u8> = run.client_msgs.iter().map(|(t, _)| *t).collect();
        assert_eq!(
            types,
            vec![0x0B, 0x0F, 0x14],
            "Certificate, CertificateVerify, Finished"
        );
        let (ctx, certs) = parse_certificate(&run.client_msgs[0].1);
        assert!(ctx.is_empty(), "context echoed (empty in-handshake)");
        assert_eq!(certs, vec![cert.to_vec()], "the device certificate, alone");
        assert_eq!(&run.client_msgs[1].1[..2], &scheme);
        // CertificateVerify covers CH .. client Certificate.
        assert!(
            client_cv_ok(cert, &run.client_msgs[1].1, &run.th_through_client(1)),
            "client CertificateVerify must verify over H(CH .. client Certificate)"
        );
        run.assert_client_finished();
        run.assert_app_data_roundtrip();
        assert_eq!(kernel::device_identity::calls(), (1, 1));
    }
}

#[test]
fn large_burst_of_complete_records_is_accepted() {
    install_mldsa65();
    let mut run = scripted::run(opted_in(), None, None);
    run.assert_large_burst_delivered(300 * 1024);
}

#[test]
fn encrypted_close_notify_mid_burst_is_a_clean_close() {
    install_mldsa65();
    let mut run = scripted::run(opted_in(), None, None);
    run.assert_encrypted_close_notify_mid_burst();
}

#[test]
fn plaintext_alert_after_handshake_is_an_error() {
    // Review I-C: the injected unprotected close_notify.
    install_mldsa65();
    let mut run = scripted::run(opted_in(), None, None);
    run.assert_plaintext_record_after_handshake_is_error(&[
        0x15, 0x03, 0x03, 0x00, 0x02, 0x01, 0x00,
    ]);
    // A plaintext fatal alert, a plaintext handshake record and a
    // post-handshake change_cipher_spec are refused the same way.
    for rec in [
        &[0x15, 0x03, 0x03, 0x00, 0x02, 0x02, 0x28][..],
        &[0x16, 0x03, 0x03, 0x00, 0x04, 0x04, 0x00, 0x00, 0x00][..],
        &[0x14, 0x03, 0x03, 0x00, 0x01, 0x01][..],
    ] {
        let mut run = scripted::run(opted_in(), None, None);
        run.assert_plaintext_record_after_handshake_is_error(rec);
    }
}

#[test]
fn compat_change_cipher_spec_is_accepted_until_established() {
    // Plan D fix3 review m-6 (2026-11-26): the middlebox-compat CCS that
    // OpenSSL and rustls send (we offer a non-empty session id) must stay
    // legal after a ServerHello and after a HelloRetryRequest; only once
    // Established is it `unexpected_message` (covered with the other
    // unprotected records in `plaintext_alert_after_handshake_is_an_error`).
    // One extra arm in `unprotected_after_keys` would break every
    // handshake; this pins it on the host.
    install_mldsa65();
    let mut run = scripted::run_with(opted_in(), None, None, true);
    run.assert_client_finished();
    assert_eq!(run.client.test_state(), TlsClientState::Established);
    run.assert_plaintext_record_after_handshake_is_error(&scripted::COMPAT_CCS);

    // After a HelloRetryRequest (still WaitServerHello): ignored as well,
    // and the client has sent its second ClientHello.
    let mut client = opted_in();
    client.set_server_name(b"localhost");
    client.start_handshake();
    let ch_rec = client.drain_tx();
    let mut sid = [0u8; 32];
    sid.copy_from_slice(&ch_rec[5 + 39..5 + 71]);
    let mut hrr = server_hello(&sid, &[0x00, 0x17]); // selected group: P-256
                                                     // RFC 8446 §4.1.3: the HelloRetryRequest "random" value.
    const HRR_RANDOM: [u8; 32] = [
        0xCF, 0x21, 0xAD, 0x74, 0xE5, 0x9A, 0x61, 0x11, 0xBE, 0x1D, 0x8C, 0x02, 0x1E, 0x65, 0xB8,
        0x91, 0xC2, 0xA2, 0x11, 0x16, 0x7A, 0xBB, 0x8C, 0x5E, 0x07, 0x9E, 0x09, 0xE2, 0xC8, 0xA8,
        0x33, 0x9C,
    ];
    hrr[11..43].copy_from_slice(&HRR_RANDOM);
    client.feed(&hrr);
    assert_eq!(client.test_state(), TlsClientState::WaitServerHello);
    let second_hello = client.drain_tx();
    assert!(
        scripted::records(&second_hello)
            .iter()
            .any(|rec| rec[0] == 0x16 && rec.get(5) == Some(&0x01)),
        "a second ClientHello after the HRR"
    );
    client.feed(&scripted::COMPAT_CCS);
    assert_eq!(
        client.test_state(),
        TlsClientState::WaitServerHello,
        "a compat CCS after HelloRetryRequest is ignored"
    );
}

#[test]
fn encrypted_fatal_alert_after_handshake_is_an_error() {
    install_mldsa65();
    let mut run = scripted::run(opted_in(), None, None);
    run.assert_encrypted_fatal_alert_is_error();
}

#[test]
fn overlength_record_mid_burst_is_an_error_without_panic() {
    install_mldsa65();
    let mut run = scripted::run(opted_in(), None, None);
    run.assert_overlength_record_mid_burst();
}

#[test]
fn client_auth_echoes_request_context() {
    install_mldsa65();
    let cr = CertReq {
        context: vec![0xA5, 0x5A, 0x01],
        sig_algs: vec![[0x09, 0x05]],
    };
    let mut run = scripted::run(opted_in(), Some(&cr), None);
    let (ctx, certs) = parse_certificate(&run.client_msgs[0].1);
    assert_eq!(ctx, vec![0xA5, 0x5A, 0x01]);
    assert_eq!(certs.len(), 1);
    run.assert_client_finished();
    run.assert_app_data_roundtrip();
}

/// A remote medical server's policy (2026-12-23): its own trust decision and
/// its own key.
fn peer_policy(decision: kernel::server_pin::PinDecision) -> tls_client::PeerPolicy {
    tls_client::PeerPolicy {
        authenticate: Box::new(move |_, _| decision),
        identity: Some((
            kernel::identity_material::IdentityKey::P256 {
                scalar: CLIENT_P256_SCALAR,
            },
            CLIENT_P256_CERT.to_vec(),
        )),
        alpn_http: false,
    }
}

#[test]
fn only_a_peer_policy_offers_classical_and_hybrid_stays_first() {
    let offered = |s: &mut TlsClientSession| {
        let (_, exts) = parse_client_hello(&s.test_build_client_hello(&[0x42; 32], &[0x24; 32]));
        let ext = |t: u16| exts.iter().find(|(x, _)| *x == t).map(|(_, b)| b.clone());
        let list = |b: Vec<u8>| -> Vec<u16> {
            b[2..]
                .chunks(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .filter(|v| !is_grease(*v))
                .collect()
        };
        (
            list(ext(0x000A).unwrap()),
            list(ext(0x000D).unwrap()),
            ext(0x0010).is_some(),
        )
    };
    let mut plain = TlsClientSession::new();
    plain.set_server_name(b"example.com");
    assert_eq!(offered(&mut plain), (vec![0x11EC], vec![0x0905], true));
    let mut peer = TlsClientSession::new();
    peer.set_server_name(b"example.com");
    peer.set_peer_policy(peer_policy(kernel::server_pin::PinDecision::Allow));
    let (groups, algs, alpn) = offered(&mut peer);
    assert_eq!(groups[0], 0x11EC, "hybrid first: {groups:04x?}");
    assert!(groups.contains(&0x001D), "{groups:04x?}");
    // ECDSA P-256 and RSA-PSS, never SHA-1 or PKCS#1 with SHA-1.
    assert!(
        algs.contains(&0x0403) && algs.contains(&0x0804),
        "{algs:04x?}"
    );
    assert!(
        !algs.contains(&0x0201) && !algs.contains(&0x0203),
        "{algs:04x?}"
    );
    assert!(!alpn, "MLLP has no ALPN name");
}

#[test]
fn a_peer_policy_shows_its_own_key_never_the_boards() {
    install_mldsa65();
    let asks = CertReq {
        context: Vec::new(),
        sig_algs: vec![[0x09, 0x05], [0x04, 0x03]],
    };
    let mut s = opted_in();
    s.set_peer_policy(peer_policy(kernel::server_pin::PinDecision::Allow));
    let mut run = scripted::run(s, Some(&asks), None);
    let (_, certs) = parse_certificate(&run.client_msgs[0].1);
    assert_eq!(certs, vec![CLIENT_P256_CERT.to_vec()]);
    assert_eq!(&run.client_msgs[1].1[..2], &[0x04, 0x03]);
    run.assert_client_finished();
    run.assert_app_data_roundtrip();
    assert_eq!(kernel::device_identity::calls(), (0, 0), "board key unused");
}

#[test]
fn client_auth_empty_list_when_not_opted_in() {
    // Privacy (plan Global Constraints): a server that asks gets an EMPTY
    // list unless the caller opted in — and the identity is never touched.
    install_mldsa65();
    let mut run = scripted::run(TlsClientSession::new(), Some(&both_schemes()), None);
    let types: Vec<u8> = run.client_msgs.iter().map(|(t, _)| *t).collect();
    assert_eq!(
        types,
        vec![0x0B, 0x14],
        "empty Certificate, Finished — no CertificateVerify"
    );
    let (ctx, certs) = parse_certificate(&run.client_msgs[0].1);
    assert!(ctx.is_empty());
    assert!(certs.is_empty(), "empty certificate_list");
    run.assert_client_finished();
    run.assert_app_data_roundtrip();
    assert_eq!(
        kernel::device_identity::calls(),
        (0, 0),
        "identity untouched"
    );
    // Opt-in followed by opt-out is also "not opted in".
    let mut s = TlsClientSession::new();
    s.set_client_auth(true);
    s.set_client_auth(false);
    let run = scripted::run(s, Some(&both_schemes()), None);
    assert!(parse_certificate(&run.client_msgs[0].1).1.is_empty());
}

#[test]
fn client_auth_empty_when_scheme_not_offered() {
    // Ed25519 identity, server offers only ECDSA-P256 / RSA-PSS: empty list
    // (the server decides), no signature made.
    install_mldsa65();
    let cr = CertReq {
        context: Vec::new(),
        sig_algs: vec![[0x04, 0x03], [0x08, 0x04]],
    };
    let mut run = scripted::run(opted_in(), Some(&cr), None);
    let types: Vec<u8> = run.client_msgs.iter().map(|(t, _)| *t).collect();
    assert_eq!(types, vec![0x0B, 0x14]);
    assert!(parse_certificate(&run.client_msgs[0].1).1.is_empty());
    run.assert_client_finished();
    run.assert_app_data_roundtrip();
    assert_eq!(kernel::device_identity::calls().1, 0, "nothing signed");

    // Identity not ready (not provisioned / invalid): also empty, no abort.
    kernel::device_identity::install(None, &[]);
    let mut run = scripted::run(opted_in(), Some(&both_schemes()), None);
    let types: Vec<u8> = run.client_msgs.iter().map(|(t, _)| *t).collect();
    assert_eq!(types, vec![0x0B, 0x14]);
    assert!(parse_certificate(&run.client_msgs[0].1).1.is_empty());
    run.assert_client_finished();
    run.assert_app_data_roundtrip();
}

#[test]
fn client_auth_transcript_matches_rfc8448_style_vector() {
    // RFC 8446 §4.4.1 / §7.1, checked with a key schedule pinned to RFC 8448
    // (`test_key_schedule_matches_rfc8448`):
    //   CertificateVerify  = sig over H(CH .. client Certificate)
    //   client Finished    = HMAC over H(CH .. client CertificateVerify)
    //   *_ap_traffic       = derived from H(CH .. server Finished)
    // and each WRONG choice is shown to fail, so the test discriminates.
    install_mldsa65();
    let mut run = scripted::run(opted_in(), Some(&both_schemes()), None);
    let cv = run.client_msgs[1].1.clone();
    assert!(client_cv_ok(
        CLIENT_MLDSA65_CERT,
        &cv,
        &run.th_through_client(1)
    ));
    assert!(
        !client_cv_ok(CLIENT_MLDSA65_CERT, &cv, &run.th_server_finished),
        "CV must NOT verify over H(.. server Finished)"
    );

    run.assert_client_finished();
    let fin_key = scripted::expand_label(&run.client_hs_secret, b"finished", b"", 32);
    assert_ne!(
        run.client_msgs[2].1,
        scripted::hmac(&fin_key, &run.th_through_client(1)).to_vec(),
        "Finished must cover the CertificateVerify"
    );

    // App keys from H(.. client CV) — the classic mistake — must NOT work;
    // the RFC choice H(.. server Finished) must.
    run.client.send_app_data(b"x");
    let tx = run.client.drain_tx();
    let wrong = scripted::derive(&run.master, b"c ap traffic", &run.th_through_client(2));
    assert!(
        scripted::Dir::new(&wrong).open(&tx).is_none(),
        "app traffic must not include the client's second flight"
    );
    let right = scripted::derive(&run.master, b"c ap traffic", &run.th_server_finished);
    assert_eq!(scripted::Dir::new(&right).open(&tx).unwrap().1, b"x");
}

#[test]
fn no_certificate_request_handshake_unchanged() {
    // No CertificateRequest: exactly the pre-change second flight — one
    // protected Finished, nothing else — even when opted in.
    install_mldsa65();
    for s in [TlsClientSession::new(), opted_in()] {
        let mut run = scripted::run(s, None, None);
        let types: Vec<u8> = run.client_msgs.iter().map(|(t, _)| *t).collect();
        assert_eq!(types, vec![0x14], "Finished only");
        assert_eq!(run.records_in_flight, 1, "a single record, as before");
        run.assert_client_finished();
        run.assert_app_data_roundtrip();
    }
    assert_eq!(kernel::device_identity::calls(), (0, 0));
}

#[test]
fn malformed_certificate_request_is_rejected() {
    install_mldsa65();
    // Truncated context.
    let run = scripted::run(opted_in(), None, Some(&[0x05, 0x00]));
    assert_eq!(run.client.test_state(), TlsClientState::Error);
    assert_eq!(run.alerts, vec![50], "decode_error");
    assert!(run.client_msgs.is_empty(), "nothing but the alert is sent");
    // No signature_algorithms extension (RFC 8446 §4.3.2: MUST be present).
    let run = scripted::run(opted_in(), None, Some(&[0x00, 0x00, 0x00]));
    assert_eq!(run.client.test_state(), TlsClientState::Error);
    assert_eq!(run.alerts, vec![109], "missing_extension");
    // Odd-length signature list.
    let run = scripted::run(
        opted_in(),
        None,
        Some(&[0x00, 0x00, 0x07, 0x00, 0x0D, 0x00, 0x03, 0x00, 0x01, 0x08]),
    );
    assert_eq!(run.alerts, vec![50], "decode_error");
    assert_eq!(kernel::device_identity::calls(), (0, 0));
}

#[test]
fn quic_session_never_offers_client_auth() {
    // QUIC (HTTP/3) behaviour is unchanged: the opt-in is ignored there.
    let mut q = TlsClientSession::new_quic(Vec::new());
    q.set_client_auth(true);
    assert!(!q.test_client_auth());
    let mut t = TlsClientSession::new();
    t.set_client_auth(true);
    assert!(t.test_client_auth());
}

// ── Interop: the REAL client against OpenSSL `s_server` (independent stack) ──
//
// Opt-in: runs only when `TLS_MTLS_INTEROP_OPENSSL=<path to openssl 3.5+>` is
// set (the ordinary host-test run stays offline and tool-free, as
// quic_interop.rs does with QUIC_INTEROP).  The client is driven over a real
// loopback TCP socket; OpenSSL REQUIRES a client certificate
// (`-Verify 1 -verify_return_error`) and verifies it against the two
// fixture client certificates (converted to a PEM `-CAfile` by openssl at
// run time — `*.pem` is gitignored), so a wrong transcript, signature
// context or Finished MAC fails the handshake on OpenSSL's side.

#[path = "support/server_port.rs"]
mod server_port;

fn interop_openssl() -> Option<String> {
    std::env::var("TLS_MTLS_INTEROP_OPENSSL").ok()
}

struct SServer {
    child: std::process::Child,
    port: u16,
    _dir: std::path::PathBuf,
}

impl SServer {
    fn log(&self) -> String {
        std::fs::read_to_string(self._dir.join("stderr.log")).unwrap_or_default()
    }
}

impl Drop for SServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self._dir);
    }
}

fn start_s_server(openssl: &str, tag: &str, extra: &[&str]) -> SServer {
    use std::process::{Command, Stdio};
    let dir = std::env::temp_dir().join(format!("nexusai-mtls-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Unarmored PKCS#8 ML-DSA-65 (RFC 9881), public test seed only.
    let mut key = vec![
        0x30, 0x34, 0x02, 0x01, 0x00, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03,
        0x04, 0x03, 0x12, 0x04, 0x22, 0x80, 0x20,
    ];
    key.extend_from_slice(&scripted::SERVER_SEED);
    std::fs::write(dir.join("server.key.der"), &key).unwrap();
    std::fs::write(
        dir.join("server.der"),
        include_bytes!("fixtures/tls_client_auth/server_mldsa65.der"),
    )
    .unwrap();
    let mut ca_pem = Vec::new();
    for name in ["client_mldsa65.der"] {
        let out = Command::new(openssl)
            .args(["x509", "-inform", "DER", "-in"])
            .arg(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/tls_client_auth")
                    .join(name),
            )
            .output()
            .expect("openssl x509");
        assert!(out.status.success());
        ca_pem.extend_from_slice(&out.stdout);
    }
    let ca_path = dir.join("client_ca.pem");
    std::fs::write(&ca_path, &ca_pem).unwrap();
    let ca = ca_path.to_str().unwrap();
    let mut args: Vec<String> = [
        "s_server",
        "-tls1_3",
        "-cert",
        dir.join("server.der").to_str().unwrap(),
        "-certform",
        "DER",
        "-key",
        dir.join("server.key.der").to_str().unwrap(),
        "-keyform",
        "DER",
        "-Verify",
        "1",
        "-verify_return_error",
        "-CAfile",
        ca,
        "-www",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    args.extend(extra.iter().map(|s| s.to_string()));
    // Wait for OpenSSL's own "ACCEPT" line: a successful connect would also
    // be answered by another program that took the port first.  In that case
    // s_server exits, and the next port is tried.
    for _ in 0..5 {
        let port = server_port::server_port();
        let mut child = Command::new(openssl)
            .args(&args)
            .args(["-accept", &format!("127.0.0.1:{port}")])
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(dir.join("stdout.log")).unwrap())
            .stderr(std::fs::File::create(dir.join("stderr.log")).unwrap())
            .spawn()
            .expect("spawn openssl s_server");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() {
            let said = std::fs::read(dir.join("stdout.log")).unwrap();
            if said.windows(6).any(|w| w == b"ACCEPT") {
                return SServer {
                    child,
                    port,
                    _dir: dir,
                };
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("s_server did not listen");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    panic!(
        "s_server did not start: {}",
        std::fs::read_to_string(dir.join("stderr.log")).unwrap_or_default()
    );
}

/// Run one HTTPS GET with the real client; returns (reached Established,
/// response bytes).  (OpenSSL's refusal alert arrives encrypted after our
/// Finished; the client drops encrypted alerts — pre-existing behaviour,
/// see the Task 1 report — so refusals are read from s_server's log.)
fn drive_https(mut tls: TlsClientSession, port: u16) -> (bool, Vec<u8>) {
    let t0 = std::time::Instant::now();
    use std::io::{Read, Write};
    let mut sock = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    sock.set_read_timeout(Some(std::time::Duration::from_millis(200)))
        .unwrap();
    tls.set_server_name(b"localhost");
    tls.start_handshake();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut established = false;
    let mut sent_request = false;
    let mut buf = [0u8; 16384];
    while std::time::Instant::now() < deadline {
        let out = tls.drain_tx();
        if !out.is_empty() && sock.write_all(&out).is_err() {
            break;
        }
        if tls.state == TlsClientState::Established {
            established = true;
            if !sent_request {
                sent_request = true;
                tls.send_app_data(b"GET / HTTP/1.0\r\n\r\n");
                continue;
            }
        }
        if matches!(tls.state, TlsClientState::Error | TlsClientState::Closing) {
            break;
        }
        // `-www` ends its status page with </HTML>; its close_notify comes
        // encrypted, which the client does not act on (see above).
        if tls.rx_buf.windows(7).any(|w| w == b"</HTML>") {
            break;
        }
        match sock.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => tls.feed(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => break,
        }
    }
    eprintln!("  drive_https: {:?}, state {:?}", t0.elapsed(), tls.state);
    (established, tls.rx_buf.clone())
}

#[test]
fn openssl_s_server_mtls_interop() {
    let Some(openssl) = interop_openssl() else {
        eprintln!("skipped: set TLS_MTLS_INTEROP_OPENSSL=<openssl 3.5+> to run");
        return;
    };
    const REFUSED: &str = "peer did not return a certificate";
    let srv = start_s_server(&openssl, "both", &[]);
    for (name, install) in [("mldsa65", install_mldsa65 as fn())] {
        install();
        let (est, resp) = drive_https(opted_in(), srv.port);
        let text = String::from_utf8_lossy(&resp);
        eprintln!("[{name}] established={est} resp={} bytes", resp.len());
        assert!(est, "[{name}] handshake must complete against OpenSSL");
        assert!(
            text.starts_with("HTTP/1.0 200"),
            "[{name}] OpenSSL must answer after verifying the client: {text}"
        );
        assert!(
            text.contains("Verify return code: 0 (ok)"),
            "[{name}] OpenSSL verified the client certificate"
        );
        assert_eq!(kernel::device_identity::calls(), (1, 1));
    }
    assert!(!srv.log().contains(REFUSED));
    // Not opted in: empty list → OpenSSL (-Verify) refuses the handshake.
    install_mldsa65();
    let (_est, resp) = drive_https(TlsClientSession::new(), srv.port);
    eprintln!("[not-opted-in] resp={} bytes", resp.len());
    assert!(
        resp.is_empty(),
        "no HTTP answer without a client certificate"
    );
    assert!(srv.log().contains(REFUSED), "OpenSSL saw the EMPTY list");
    assert_eq!(kernel::device_identity::calls(), (0, 0));
    drop(srv);

    // A classical-only client-signature offer is refused without signing;
    // ML-DSA-65 succeeds when the server offers it.
    let srv = start_s_server(
        &openssl,
        "classical-only",
        &["-client_sigalgs", "ECDSA+SHA256"],
    );
    install_mldsa65();
    let (_est, resp) = drive_https(opted_in(), srv.port);
    eprintln!("[scheme-not-offered] resp={} bytes", resp.len());
    assert!(resp.is_empty());
    assert!(srv.log().contains(REFUSED));
    assert_eq!(kernel::device_identity::calls().1, 0, "nothing signed");
    drop(srv);
    let srv = start_s_server(&openssl, "mldsa65", &["-client_sigalgs", "mldsa65"]);
    install_mldsa65();
    let (est, resp) = drive_https(opted_in(), srv.port);
    assert!(est && String::from_utf8_lossy(&resp).starts_with("HTTP/1.0 200"));
}

#[test]
fn client_auth_requires_pinned_server() {
    // Review M1 (Plan D Task 2, 2026-11-26): an opted-in connection whose
    // server passed only as AllowUnpinnedPermissive (no pin entry, strict
    // mode off) answers the CertificateRequest with an EMPTY list — the
    // board certificate is never disclosed to an unpinned server — and the
    // identity is not consulted at all.
    use kernel::server_pin::{set_decision, PinDecision};
    install_mldsa65();
    set_decision(PinDecision::AllowUnpinnedPermissive);
    let run = scripted::run(opted_in(), Some(&both_schemes()), None);
    let types: Vec<u8> = run.client_msgs.iter().map(|(t, _)| *t).collect();
    assert_eq!(types, vec![0x0B, 0x14], "empty Certificate, Finished");
    let (_, certs) = parse_certificate(&run.client_msgs[0].1);
    assert!(certs.is_empty(), "no certificate for an unpinned server");
    run.assert_client_finished();
    assert_eq!(kernel::device_identity::calls(), (0, 0));

    // A real pin match restores the identity on the same thread.
    set_decision(PinDecision::Allow);
    install_mldsa65();
    let run = scripted::run(opted_in(), Some(&both_schemes()), None);
    let (_, certs) = parse_certificate(&run.client_msgs[0].1);
    assert_eq!(certs, vec![CLIENT_MLDSA65_CERT.to_vec()]);
}

// ── Internal pre-audit findings 3, 4, 5, 7, 8, 12 (2026-12-12) ─────────────
// docs/security/TLS_INTERNAL_REVIEW_2026-12-12.md.  Records are sealed
// with the module's own record format (`test_seal`), so these drive the
// real `feed` -> decrypt -> dispatch path.

const SRV_TS: [u8; 32] = [0x51; 32];
const CLI_TS: [u8; 32] = [0x52; 32];

fn session(state: TlsClientState) -> TlsClientSession {
    let mut s = TlsClientSession::new();
    s.test_set_traffic(state, SRV_TS, CLI_TS);
    s
}

fn inner(content: &[u8], ty: u8) -> Vec<u8> {
    let mut v = content.to_vec();
    v.push(ty);
    v
}

/// EncryptedExtensions with an empty extension block.
const EE: [u8; 6] = [0x08, 0, 0, 2, 0, 0];

/// CertificateRequest: empty context, signature_algorithms = ed25519.
fn cert_request() -> Vec<u8> {
    let body = [0u8, 0, 8, 0x00, 0x0d, 0, 4, 0, 2, 0x08, 0x07];
    let mut m = vec![0x0d, 0, 0, body.len() as u8];
    m.extend_from_slice(&body);
    m
}

/// Finding 4: a handshake message split across two records is reassembled;
/// the message after it in the second record is processed.  The old code
/// parsed the second record from the middle of EncryptedExtensions and
/// never reached the CertificateRequest.
#[test]
fn handshake_message_split_across_records_is_reassembled() {
    let mut s = session(TlsClientState::WaitEncryptedHandshake);
    let r1 = TlsClientSession::test_seal(&SRV_TS, 0, &inner(&EE[..3], 0x16));
    let mut second = EE[3..].to_vec();
    second.extend(cert_request());
    let r2 = TlsClientSession::test_seal(&SRV_TS, 1, &inner(&second, 0x16));
    s.feed(&r1);
    assert_eq!(s.test_state(), TlsClientState::WaitEncryptedHandshake);
    s.feed(&r2);
    assert_eq!(s.test_state(), TlsClientState::WaitEncryptedHandshake);
    assert!(s.test_cert_request_seen());
}

/// Finding 3: CertificateRequest before EncryptedExtensions, and an
/// unknown handshake type, are `unexpected_message` (the old code
/// accepted the first and ignored the second).
#[test]
fn encrypted_flight_order_is_enforced() {
    let mut s = session(TlsClientState::WaitEncryptedHandshake);
    s.feed(&TlsClientSession::test_seal(
        &SRV_TS,
        0,
        &inner(&cert_request(), 0x16),
    ));
    assert_eq!(s.test_state(), TlsClientState::Error);
    assert!(!s.test_cert_request_seen());

    let mut s = session(TlsClientState::WaitEncryptedHandshake);
    let mut m = EE.to_vec();
    m.extend([0x63, 0, 0, 0]);
    s.feed(&TlsClientSession::test_seal(&SRV_TS, 0, &inner(&m, 0x16)));
    assert_eq!(s.test_state(), TlsClientState::Error);
}

/// Finding 5: KeyUpdate(update_requested) rotates the read key, the next
/// record under the new key is read, and the client answers with
/// KeyUpdate(update_not_requested) under its OLD write key.  The old code
/// dropped the KeyUpdate and failed on the next record.
#[test]
fn key_update_rotates_and_answers() {
    let mut s = session(TlsClientState::Established);
    s.feed(&TlsClientSession::test_seal(
        &SRV_TS,
        0,
        &inner(&[0x18, 0, 0, 1, 1], 0x16),
    ));
    assert_eq!(s.test_state(), TlsClientState::Established);
    let next = TlsClientSession::test_next_secret(&SRV_TS);
    s.feed(&TlsClientSession::test_seal(
        &next,
        0,
        &inner(b"after", 0x17),
    ));
    assert_eq!(s.test_state(), TlsClientState::Established);
    assert_eq!(s.rx_buf, b"after");
    let tx = s.drain_tx();
    let answer = TlsClientSession::test_open(&CLI_TS, 0, &tx).expect("answer under old key");
    assert_eq!(answer, [0x18, 0, 0, 1, 0, 0x16]);
    // Our next record is under the rotated write key.
    s.send_app_data(b"x");
    let tx = s.drain_tx();
    let cnext = TlsClientSession::test_next_secret(&CLI_TS);
    assert!(TlsClientSession::test_open(&cnext, 0, &tx).is_some());
}

/// More than one record holds (2026-12-23): a FHIR transaction with 20
/// results did not fit into the one record `send_app_data` made, and a server
/// ends the connection on such a record - after the request, so the results
/// were "not confirmed" for good.
#[test]
fn long_app_data_is_split_into_records() {
    for (len, records) in [(0, 1), (1, 1), (16_384, 1), (16_385, 2), (40_000, 3)] {
        let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let mut s = session(TlsClientState::Established);
        s.send_app_data(&data);
        let tx = s.drain_tx();
        let (mut rest, mut got, mut seq) = (&tx[..], Vec::new(), 0);
        while !rest.is_empty() {
            let n = 5 + usize::from(u16::from_be_bytes([rest[3], rest[4]]));
            let mut part =
                TlsClientSession::test_open(&CLI_TS, seq, &rest[..n]).expect("whole record");
            assert_eq!(part.pop(), Some(0x17));
            assert!(part.len() <= 16_384, "{} bytes in one record", part.len());
            got.extend(part);
            rest = &rest[n..];
            seq += 1;
        }
        assert_eq!((got, seq), (data, records), "{len}");
    }
}

/// A record that cannot be made ends the session, and nothing of that data
/// goes out: a beginning without its end could be read as a whole request.
#[test]
fn app_data_goes_out_whole_or_not_at_all() {
    let mut s = session(TlsClientState::Established);
    s.test_set_write_seq((1 << 24) - 2); // room for two records
    s.send_app_data(b"before");
    let before = s.tx_buf.clone();
    assert!(!before.is_empty());
    s.send_app_data(&vec![7u8; 40_000]);
    assert_eq!(s.test_state(), TlsClientState::Error);
    assert_eq!(s.drain_tx(), before);
    s.send_app_data(b"after");
    assert!(s.drain_tx().is_empty());
}

/// Finding 8: zero padding after the inner type is stripped; an all-zero
/// plaintext and an oversize one fail the session.
#[test]
fn record_padding_is_stripped() {
    let mut s = session(TlsClientState::Established);
    let mut p = inner(b"data", 0x17);
    p.extend([0u8; 40]);
    s.feed(&TlsClientSession::test_seal(&SRV_TS, 0, &p));
    assert_eq!(s.test_state(), TlsClientState::Established);
    assert_eq!(s.rx_buf, b"data");

    let mut s = session(TlsClientState::Established);
    s.feed(&TlsClientSession::test_seal(&SRV_TS, 0, &[0u8; 8]));
    assert_eq!(s.test_state(), TlsClientState::Error);

    let mut s = session(TlsClientState::Established);
    let big = inner(&vec![1u8; 16_384], 0x17);
    let mut big = big;
    big.push(0); // 2^14 + 2 bytes
    s.feed(&TlsClientSession::test_seal(&SRV_TS, 0, &big));
    assert_eq!(s.test_state(), TlsClientState::Error);
}

/// Finding 12: at the sequence cap the record is refused (the old code
/// wrapped and kept decrypting).
#[test]
fn read_sequence_cap_fails_closed() {
    let cap = 1u64 << 24;
    let mut s = session(TlsClientState::Established);
    s.test_set_read_seq(cap);
    s.feed(&TlsClientSession::test_seal(
        &SRV_TS,
        cap,
        &inner(b"x", 0x17),
    ));
    assert_eq!(s.test_state(), TlsClientState::Error);
    assert!(s.rx_buf.is_empty());
}

/// Finding 7: a server Finished longer than 32 bytes whose first 32 bytes
/// are correct is refused (the old check compared only the first 32).
#[test]
fn server_finished_must_be_exactly_32_bytes() {
    let mut s = session(TlsClientState::WaitEncryptedHandshake);
    s.test_set_cv_verified();
    s.test_mark_enc_ext_seen();
    // Transcript as the client sees it with a 33-byte Finished message.
    let mut fin = vec![0x14, 0, 0, 33];
    fin.extend([0u8; 33]);
    s.test_push_transcript(&fin);
    let expected = s.test_expected_server_finished(fin.len());
    let mut verify = expected.to_vec();
    verify.push(0xAA);
    s.test_force_finished(&verify);
    assert_eq!(s.test_state(), TlsClientState::Error);
}
