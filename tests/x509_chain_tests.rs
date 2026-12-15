//! Host tests for the outbound TLS client's certificate chain validation.
//!
//! Mounts the REAL `src/kernel/x509_chain.rs` (and the real ML-DSA verifier
//! it calls) and validates certificates minted by OpenSSL
//! (`tests/fixtures/x509_chain/make_fixtures.sh`): the independent
//! implementation is what makes an "accept" meaningful.  The clock is an
//! argument, so the fixtures never age.
//!
//! IEC 62304 §5.5 unit verification for the server-authentication path;
//! NIST SP 800-52 Rev. 2 §4.5.

#![allow(dead_code)]

extern crate alloc;

#[path = "../src/kernel/pqc_sig.rs"]
mod kernel_pqc_sig;
#[path = "../src/kernel/x509_chain.rs"]
mod x509_chain;

mod kernel {
    pub mod pqc_sig {
        pub use crate::kernel_pqc_sig::*;
    }
}

use sha2::{Digest, Sha256};
use x509_chain::{
    decide_server_auth, validate_server_chain, ChainError, ChainOk, ServerAuth, MAX_CHAIN_CERTS,
};

/// 2026-12-06T00:00:00Z — inside every fixture's normal validity window.
const NOW: u64 = 1_796_515_200;
const HOST: &str = "device.example.test";

macro_rules! der {
    ($name:literal) => {
        include_bytes!(concat!("fixtures/x509_chain/", $name, ".der")).as_slice()
    };
}

const ROOT: &[u8] = der!("root");
const INT: &[u8] = der!("int");
const LEAF: &[u8] = der!("leaf");

fn fp(der: &[u8]) -> [u8; 32] {
    Sha256::digest(der).into()
}

/// Validate with classical algorithms allowed and one trusted certificate.
fn check(chain: &[&[u8]], host: &str, anchor: &[u8]) -> Result<ChainOk, ChainError> {
    check_at(chain, host, anchor, NOW, true)
}

fn check_at(
    chain: &[&[u8]],
    host: &str,
    anchor: &[u8],
    now: u64,
    allow_classical: bool,
) -> Result<ChainOk, ChainError> {
    let trusted = fp(anchor);
    validate_server_chain(chain, host, now, allow_classical, &|f| *f == trusted)
}

// ── Accepted chains ──────────────────────────────────────────────────────────

#[test]
fn leaf_under_anchored_intermediate_is_accepted() {
    let ok = check(&[LEAF, INT], HOST, INT).expect("valid chain");
    assert_eq!(ok.anchor, fp(INT));
    assert_eq!(ok.path_certs, 2);
}

#[test]
fn chain_to_anchored_root_is_accepted() {
    let ok = check(&[LEAF, INT, ROOT], HOST, ROOT).expect("valid chain");
    assert_eq!(ok.anchor, fp(ROOT));
    assert_eq!(ok.path_certs, 3);
}

#[test]
fn issuer_order_and_surplus_certificates_do_not_matter() {
    let surplus = der!("rsa_root");
    assert!(check(&[LEAF, ROOT, surplus, INT], HOST, ROOT).is_ok());
    // Bytes that are not a certificate at all are skipped, not fatal.
    assert!(check(&[LEAF, b"not a certificate", INT], HOST, INT).is_ok());
}

#[test]
fn anchored_leaf_still_needs_name_and_validity() {
    let ok = check(&[LEAF], HOST, LEAF).expect("leaf is the anchor");
    assert_eq!(ok.path_certs, 1);
    assert_eq!(
        check(&[LEAF], "other.example.test", LEAF),
        Err(ChainError::HostMismatch)
    );
    let expired = der!("leaf_expired");
    assert_eq!(check(&[expired], HOST, expired), Err(ChainError::Expired));
}

#[test]
fn every_supported_signature_algorithm_verifies() {
    assert!(check(&[der!("leaf_sha384"), INT], HOST, INT).is_ok());
    let rsa_root = der!("rsa_root");
    for leaf in [
        der!("rsa_leaf_sha256"),
        der!("rsa_leaf_sha384"),
        der!("rsa_leaf_sha512"),
    ] {
        assert!(check(&[leaf, rsa_root], HOST, rsa_root).is_ok());
    }
    let ed_root = der!("ed_root");
    assert!(check(&[der!("ed_leaf"), ed_root], HOST, ed_root).is_ok());
}

#[test]
fn ml_dsa_chain_is_accepted_without_classical_algorithms() {
    let (leaf, int, root) = (der!("pq_leaf"), der!("pq_int"), der!("pq_root"));
    let ok = check_at(&[leaf, int, root], HOST, root, NOW, false).expect("PQ chain");
    assert_eq!(ok.path_certs, 3);
    assert!(check_at(&[leaf, int], HOST, int, NOW, false).is_ok());
}

// ── Host name ────────────────────────────────────────────────────────────────

#[test]
fn host_name_rules() {
    let chain: &[&[u8]] = &[LEAF, INT];
    for host in [
        "device.example.test",
        "DEVICE.Example.Test",
        "device.example.test.",
        "a.wild.example.test",
        "192.0.2.7",
    ] {
        assert!(check(chain, host, INT).is_ok(), "{host} must match");
    }
    for host in [
        "evil.example.test",
        "example.test",
        "xdevice.example.test",
        "device.example.test.evil",
        // A wildcard covers exactly one label.
        "wild.example.test",
        "a.b.wild.example.test",
        ".wild.example.test",
        "192.0.2.8",
        "",
    ] {
        assert_eq!(
            check(chain, host, INT),
            Err(ChainError::HostMismatch),
            "{host:?} must not match"
        );
    }
}

#[test]
fn subject_common_name_is_never_a_host_name() {
    // CN=device.example.test, no subjectAltName.
    assert_eq!(
        check(&[der!("leaf_nosan"), INT], HOST, INT),
        Err(ChainError::HostMismatch)
    );
}

// ── Validity ─────────────────────────────────────────────────────────────────

#[test]
fn validity_window_is_enforced_on_leaf_and_issuer() {
    assert_eq!(
        check(&[der!("leaf_expired"), INT], HOST, INT),
        Err(ChainError::Expired)
    );
    assert_eq!(
        check(&[der!("leaf_future"), INT], HOST, INT),
        Err(ChainError::NotYetValid)
    );
    let expired_ca = der!("int_expired");
    assert_eq!(
        check(&[der!("leaf_under_expired"), expired_ca], HOST, expired_ca),
        Err(ChainError::Expired)
    );
    // The same good chain, with the clock outside the window.
    let before = 1_767_225_600 - 1; // 2026-01-01T00:00:00Z - 1 s
    let after = 2_082_758_400 + 1; // 2036-01-01T00:00:00Z + 1 s
    assert_eq!(
        check_at(&[LEAF, INT], HOST, INT, before, true),
        Err(ChainError::NotYetValid)
    );
    assert_eq!(
        check_at(&[LEAF, INT], HOST, INT, after, true),
        Err(ChainError::Expired)
    );
    assert!(check_at(&[LEAF, INT], HOST, INT, before + 1, true).is_ok());
    assert!(check_at(&[LEAF, INT], HOST, INT, after - 1, true).is_ok());
}

// ── Trust ────────────────────────────────────────────────────────────────────

#[test]
fn no_path_to_a_trusted_certificate_is_refused() {
    // Nothing trusted is presented.
    assert_eq!(
        check(&[LEAF, INT, ROOT], HOST, der!("rsa_root")),
        Err(ChainError::NoTrustAnchor)
    );
    // The anchor is trusted but the server did not send it.
    assert_eq!(check(&[LEAF], HOST, INT), Err(ChainError::NoTrustAnchor));
    // The anchor is present but unrelated to the leaf.
    let rsa_root = der!("rsa_root");
    assert_eq!(
        check(&[LEAF, rsa_root], HOST, rsa_root),
        Err(ChainError::NoTrustAnchor)
    );
    // A self-signed leaf is not its own authority.
    let ed_root = der!("ed_root");
    assert_eq!(
        check(&[der!("ed_leaf"), ed_root], HOST, ROOT),
        Err(ChainError::NoTrustAnchor)
    );
}

#[test]
fn trusted_name_with_the_wrong_key_is_refused() {
    // `fake_int` carries the issuing CA's exact subject but another key.
    // Trusting it must not authenticate a leaf it never signed …
    let fake = der!("fake_int");
    assert_eq!(
        check(&[LEAF, fake], HOST, fake),
        Err(ChainError::BadSignature)
    );
    // … and its presence must not stop the search reaching the real issuer.
    assert!(check(&[LEAF, fake, INT], HOST, INT).is_ok());
}

#[test]
fn tampered_certificates_are_refused() {
    // Flip one bit in the leaf's signature, then one in its signed body.
    let mut bad_sig = LEAF.to_vec();
    let last = bad_sig.len() - 1;
    bad_sig[last] ^= 0x01;
    assert_eq!(
        check(&[&bad_sig, INT], HOST, INT),
        Err(ChainError::BadSignature)
    );

    let mut bad_body = LEAF.to_vec();
    let at = bad_body
        .windows(6)
        .position(|w| w == b"device")
        .expect("subject CN");
    bad_body[at] = b'D';
    assert_eq!(
        check(&[&bad_body, INT], HOST, INT),
        Err(ChainError::BadSignature)
    );

    // The same for ML-DSA-65.
    let (leaf, int) = (der!("pq_leaf"), der!("pq_int"));
    let mut bad = leaf.to_vec();
    let last = bad.len() - 1;
    bad[last] ^= 0x01;
    assert_eq!(
        check_at(&[&bad, int], HOST, int, NOW, false),
        Err(ChainError::BadSignature)
    );
}

// ── CA constraints ───────────────────────────────────────────────────────────

#[test]
fn an_end_entity_certificate_cannot_issue() {
    // leaf_by_leaf was really signed by `leaf`'s key (CA:FALSE).
    assert_eq!(
        check(&[der!("leaf_by_leaf"), LEAF, INT], HOST, INT),
        Err(ChainError::IssuerNotCa)
    );
}

#[test]
fn ca_without_cert_sign_or_for_another_purpose_cannot_issue() {
    let no_sign = der!("int_nosign");
    assert_eq!(
        check(&[der!("leaf_nosign"), no_sign, ROOT], HOST, ROOT),
        Err(ChainError::IssuerNotCa)
    );
    let client_only = der!("int_client");
    assert_eq!(
        check(&[der!("leaf_client"), client_only, ROOT], HOST, ROOT),
        Err(ChainError::IssuerNotCa)
    );
}

#[test]
fn path_length_constraint_is_enforced() {
    // int is pathlen:0, yet int2 (a CA) sits beneath it.
    let (leaf, int2) = (der!("leaf_deep"), der!("int2"));
    assert_eq!(
        check(&[leaf, int2, INT, ROOT], HOST, ROOT),
        Err(ChainError::PathLen)
    );
    assert_eq!(
        check(&[leaf, int2, INT], HOST, INT),
        Err(ChainError::PathLen)
    );
    // Trusting int2 itself ends the path below the constraint.
    assert!(check(&[leaf, int2, INT], HOST, int2).is_ok());
}

/// Leaf under the name-constrained CA `int_nc_<case>`, anchored at the root.
macro_rules! constrained {
    ($case:literal) => {
        check(
            &[
                include_bytes!(concat!("fixtures/x509_chain/leaf_nc_", $case, ".der")).as_slice(),
                include_bytes!(concat!("fixtures/x509_chain/int_nc_", $case, ".der")).as_slice(),
                ROOT,
            ],
            HOST,
            ROOT,
        )
    };
}

#[test]
fn name_constraints_that_hold_are_accepted() {
    // permitted DNS:.example.test — every dNSName of the leaf is inside it,
    // and iPAddress names are not constrained at all.
    assert!(check(&[der!("leaf_nc"), der!("int_nc"), ROOT], HOST, ROOT).is_ok());
    // permitted DNS:example.test + IP 192.0.2.0/24: the leaf's 192.0.2.7.
    assert!(constrained!("ip").is_ok());
    // A constraint on a name form the leaf does not carry binds nothing.
    assert!(constrained!("email").is_ok());
}

#[test]
fn name_constraint_violations_are_refused() {
    let violation = Err(ChainError::NameConstraintViolation);
    // excluded DNS:device.example.test.
    assert_eq!(constrained!("excl"), violation);
    // permitted DNS:other.test only.
    assert_eq!(constrained!("other"), violation);
    // permitted IP 10.0.0.0/8 only; the leaf also names 192.0.2.7.
    assert_eq!(constrained!("ipbad"), violation);
    // excluded DNS:a.wild.example.test — the leaf's `*.wild.example.test`
    // would cover it.
    assert_eq!(constrained!("wild"), violation);
    // The constraint binds even when the constrained CA is the anchor.
    let int = der!("int_nc_excl");
    assert_eq!(check(&[der!("leaf_nc_excl"), int], HOST, int), violation);
}

#[test]
fn directory_name_constraints_are_refused_not_ignored() {
    assert_eq!(constrained!("dir"), Err(ChainError::NameConstraints));
}

// ── Leaf usage and extensions ────────────────────────────────────────────────

#[test]
fn leaf_must_be_usable_as_a_tls_server() {
    assert_eq!(
        check(&[der!("leaf_clientauth"), INT], HOST, INT),
        Err(ChainError::LeafUsage)
    );
    assert_eq!(
        check(&[der!("leaf_noku_sig"), INT], HOST, INT),
        Err(ChainError::LeafUsage)
    );
}

#[test]
fn unknown_critical_extension_is_refused_noncritical_ignored() {
    assert_eq!(
        check(&[der!("leaf_critical"), INT], HOST, INT),
        Err(ChainError::UnsupportedCritical)
    );
    assert!(check(&[der!("leaf_noncritical"), INT], HOST, INT).is_ok());
}

// ── Algorithm policy ─────────────────────────────────────────────────────────

#[test]
fn classical_chains_need_the_migration_build() {
    assert_eq!(
        check_at(&[LEAF, INT], HOST, INT, NOW, false),
        Err(ChainError::ClassicalRefused)
    );
    let rsa_root = der!("rsa_root");
    assert_eq!(
        check_at(
            &[der!("rsa_leaf_sha256"), rsa_root],
            HOST,
            rsa_root,
            NOW,
            false
        ),
        Err(ChainError::ClassicalRefused)
    );
}

#[test]
fn weak_or_unimplemented_issuer_keys_are_refused() {
    // 1024-bit RSA issuer (KEYS-1: nothing under 2048 bits verifies).
    let weak = der!("rsa1024_root");
    assert_eq!(
        check(&[der!("rsa1024_leaf"), weak], HOST, weak),
        Err(ChainError::UnsupportedAlgorithm)
    );
    // P-521 issuer key: not implemented, reported as such.
    let p521 = der!("p521_root");
    assert_eq!(
        check(&[der!("p521_leaf"), p521], HOST, p521),
        Err(ChainError::UnsupportedAlgorithm)
    );
}

#[test]
fn p384_issuer_keys_verify() {
    let root = der!("p384_root");
    let int = der!("p384_int");
    // P-384 key, SHA-384.
    assert!(check(&[der!("p384_leaf"), root], HOST, root).is_ok());
    // P-384 key signing with SHA-256, under a P-384 intermediate.
    assert_eq!(
        check(&[der!("p384_leaf_sha256"), int, root], HOST, root).map(|ok| ok.path_certs),
        Ok(3)
    );
    // A P-384 signature does not verify under another P-384 key.
    assert_eq!(
        check(&[der!("p384_leaf"), int], HOST, int),
        Err(ChainError::NoTrustAnchor)
    );
    let mut forged = der!("p384_leaf").to_vec();
    let last = forged.len() - 1;
    forged[last] ^= 1;
    assert_eq!(
        check(&[&forged, root], HOST, root),
        Err(ChainError::BadSignature)
    );
    assert_eq!(
        check_at(&[der!("p384_leaf"), root], HOST, root, NOW, false),
        Err(ChainError::ClassicalRefused)
    );
}

#[test]
fn rsa_pss_certificate_signatures_verify() {
    let root = der!("rsa_pss_root");
    for leaf in [
        der!("rsa_pss_leaf_sha256"),
        der!("rsa_pss_leaf_sha384"),
        der!("rsa_pss_leaf_sha512"),
    ] {
        assert!(check(&[leaf, root], HOST, root).is_ok());
        let mut forged = leaf.to_vec();
        let last = forged.len() - 1;
        forged[last] ^= 1;
        assert_eq!(
            check(&[&forged, root], HOST, root),
            Err(ChainError::BadSignature)
        );
        assert_eq!(
            check_at(&[leaf, root], HOST, root, NOW, false),
            Err(ChainError::ClassicalRefused)
        );
    }
    // A PSS signature made by another RSA key.
    let other = der!("rsa_root");
    assert_eq!(
        check(&[der!("rsa_pss_leaf_sha256"), other], HOST, other),
        Err(ChainError::NoTrustAnchor)
    );
}

// ── Structure and bounds ─────────────────────────────────────────────────────

#[test]
fn empty_overlong_and_malformed_input() {
    assert_eq!(check(&[], HOST, INT), Err(ChainError::Empty));
    let too_many = [LEAF; MAX_CHAIN_CERTS + 1];
    assert_eq!(check(&too_many, HOST, INT), Err(ChainError::TooManyCerts));
    assert_eq!(check(&[b"", INT], HOST, INT), Err(ChainError::Malformed));
    assert_eq!(
        check(&[&LEAF[..LEAF.len() - 1], INT], HOST, INT),
        Err(ChainError::Malformed)
    );
    let mut trailing = LEAF.to_vec();
    trailing.push(0);
    assert_eq!(
        check(&[&trailing, INT], HOST, INT),
        Err(ChainError::Malformed)
    );
}

#[test]
fn every_truncation_and_single_byte_change_of_the_leaf_is_refused_or_harmless() {
    // No prefix of the leaf validates, and no parse panics.
    for len in 0..LEAF.len() {
        assert!(
            check(&[&LEAF[..len], INT], HOST, INT).is_err(),
            "prefix {len}"
        );
    }
    // Any one-byte change breaks the encoding, the signature, the name or a
    // constraint.  (The outer signatureAlgorithm is covered because it must
    // equal the signed copy.)
    for at in 0..LEAF.len() {
        let mut changed = LEAF.to_vec();
        changed[at] ^= 0x20;
        assert!(check(&[&changed, INT], HOST, INT).is_err(), "byte {at}");
    }
}

#[test]
fn the_trust_callback_sees_only_verified_issuers() {
    // With a forged same-name issuer in the list, the callback must never be
    // asked about it: its signature check on the leaf fails first.
    let (fake, leaf) = (fp(der!("fake_int")), fp(LEAF));
    let asked_fake = core::cell::Cell::new(false);
    // Trusts anything it is asked about, except the leaf itself.
    let result = validate_server_chain(&[LEAF, der!("fake_int")], HOST, NOW, true, &|f| {
        if *f == fake {
            asked_fake.set(true);
        }
        *f != leaf
    });
    assert_eq!(result, Err(ChainError::BadSignature));
    assert!(!asked_fake.get());
}

// ── Pin / anchor precedence ──────────────────────────────────────────────────

#[test]
fn leaf_pin_decides_alone_and_never_runs_chain_validation() {
    let never = |_| -> Result<ChainOk, ChainError> { panic!("chain validation must not run") };
    for (has_anchor, strict) in [(false, false), (false, true), (true, false), (true, true)] {
        assert_eq!(
            decide_server_auth(Some(true), has_anchor, strict, Some(NOW), never),
            ServerAuth::PinMatch
        );
        // A valid chain to an anchor never rescues a leaf-pin mismatch.
        assert_eq!(
            decide_server_auth(Some(false), has_anchor, strict, Some(NOW), never),
            ServerAuth::PinMismatch
        );
    }
}

#[test]
fn anchor_verdict_is_final_in_strict_and_permissive_mode() {
    for strict in [false, true] {
        let good = decide_server_auth(None, true, strict, Some(NOW), |now| {
            check_at(&[LEAF, INT], HOST, INT, now, true)
        });
        assert_eq!(good, ServerAuth::ChainValid);
        assert!(good.allowed());

        let bad = decide_server_auth(None, true, strict, Some(NOW), |now| {
            check_at(&[LEAF, INT], "evil.example.test", INT, now, true)
        });
        assert_eq!(bad, ServerAuth::ChainInvalid("host-mismatch"));
        assert!(
            !bad.allowed(),
            "permissive mode must not override an anchor"
        );
    }
}

#[test]
fn chain_validation_without_a_clock_is_refused() {
    let never = |_| -> Result<ChainOk, ChainError> { panic!("no time, no validation") };
    let decision = decide_server_auth(None, true, false, None, never);
    assert_eq!(decision, ServerAuth::ChainInvalid("no-trusted-time"));
    assert!(!decision.allowed());
}

#[test]
fn unconfigured_host_follows_strict_mode() {
    let never = |_| -> Result<ChainOk, ChainError> { panic!("no anchor, no validation") };
    assert_eq!(
        decide_server_auth(None, false, true, Some(NOW), never),
        ServerAuth::UnknownStrict
    );
    assert!(!ServerAuth::UnknownStrict.allowed());
    assert_eq!(
        decide_server_auth(None, false, false, Some(NOW), never),
        ServerAuth::UnknownPermissive
    );
    assert!(!ServerAuth::PinMismatch.allowed());
    assert!(ServerAuth::PinMatch.allowed());
}

// ── Operator revocation list (2026-12-12) ───────────────────────────────────

#[test]
fn revoked_position_finds_leaf_and_intermediate_and_nothing_else() {
    let leaf: &[u8] = b"leaf certificate bytes";
    let mid: &[u8] = b"intermediate certificate bytes";
    let root: &[u8] = b"root certificate bytes";
    let chain = [leaf, mid, root];
    // Empty list: nothing is revoked.
    assert_eq!(x509_chain::revoked_position(&chain, |_| false), None);
    // The leaf.
    let revoked = fp(leaf);
    assert_eq!(
        x509_chain::revoked_position(&chain, |f| *f == revoked),
        Some(0)
    );
    // An intermediate revokes every leaf under it.
    let revoked = fp(mid);
    assert_eq!(
        x509_chain::revoked_position(&chain, |f| *f == revoked),
        Some(1)
    );
    // Two revoked entries: the first position is reported.
    let (a, b) = (fp(mid), fp(root));
    assert_eq!(
        x509_chain::revoked_position(&chain, |f| *f == a || *f == b),
        Some(1)
    );
    // A certificate that is not presented does not match.
    let other = fp(b"some other certificate");
    assert_eq!(x509_chain::revoked_position(&chain, |f| *f == other), None);
    // An empty Certificate message has nothing to revoke.
    assert_eq!(x509_chain::revoked_position(&[], |_| true), None);
}

#[test]
fn revoked_position_checks_every_certificate() {
    // No early exit: the callback sees every entry even after a hit.
    let chain: [&[u8]; 3] = [b"a", b"b", b"c"];
    let mut seen = 0;
    let hit = x509_chain::revoked_position(&chain, |_| {
        seen += 1;
        true
    });
    assert_eq!(hit, Some(0));
    assert_eq!(seen, 3);
}

#[test]
fn revoked_position_is_the_fingerprint_of_the_whole_der() {
    // One changed byte is another certificate: the list holds exact
    // fingerprints, never a serial number or a name.
    let cert = b"certificate".to_vec();
    let mut other = cert.clone();
    other[0] ^= 1;
    let revoked = fp(&cert);
    assert_eq!(
        x509_chain::revoked_position(&[other.as_slice()], |f| *f == revoked),
        None
    );
}
