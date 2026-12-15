//! The one rustls `CryptoProvider` of certsvc (2026-11-28 licence removal;
//! review I1: ring is the default again).
//!
//! Exactly one provider is compiled in, chosen by Cargo feature:
//! - `tls-ring` (DEFAULT): the audited ring provider.  ring is
//!   Apache-2.0-only ("Apache-2.0 AND ISC"), which GPLv2 cannot be combined
//!   with for distribution; that is acceptable under the owner's hosted-only
//!   decision of 2026-11-28 (deny.toml), since nothing ships.
//! - `tls-rustcrypto` (opt-in, `--no-default-features --features
//!   tls-rustcrypto`): the ring-free build for when certsvc must be shipped.
//!   `rustls-rustcrypto` 0.1.0-pre.0 (MIT side of MIT OR Apache-2.0) says
//!   "USE THIS AT YOUR OWN RISK! DO NOT USE THIS IN PRODUCTION"; known
//!   deviations (no all-zero X25519 check, no AEAD confidentiality limit) are
//!   in README "Known limitations".  scripts/ring-free-check.sh (CI) asserts
//!   ring stays out of its normal graph.
//!
//! Every TLS user takes the provider from here: the board listener passes
//! [`provider`] explicitly; reqwest (`rustls-tls-*-no-provider`) and sqlx
//! (ring: its own `tls-rustls-ring-webpki`; ring-free: our patched sqlx-core,
//! `_tls-rustls-process-default`) use the process default, which
//! [`install_default`] sets -- once, early in `main`, and again (a no-op)
//! wherever such a client is built, so test binaries cannot forget it.
//! Both providers offer the same suites, groups and schemes (see the README
//! table), so the board-facing handshake does not change with the switch.

use std::sync::{Arc, OnceLock};

use rustls::crypto::CryptoProvider;
use rustls::pki_types::SignatureVerificationAlgorithm;
use x509_parser::der_parser::asn1_rs::{Any, FromDer};
use x509_parser::prelude::X509Certificate;

#[cfg(all(feature = "tls-ring", feature = "tls-rustcrypto"))]
compile_error!(
    "certsvc: enable exactly one TLS provider -- `tls-ring` (default) OR \
     `tls-rustcrypto` (use `--no-default-features --features tls-rustcrypto`)"
);
#[cfg(not(any(feature = "tls-ring", feature = "tls-rustcrypto")))]
compile_error!(
    "certsvc: no TLS provider -- enable `tls-ring` (default) or \
     `tls-rustcrypto` (`--no-default-features --features tls-rustcrypto`)"
);

/// Name of the compiled-in provider, for start-up logs and tests.
#[cfg(feature = "tls-ring")]
pub const PROVIDER_NAME: &str = "ring";
/// Name of the compiled-in provider, for start-up logs and tests.
#[cfg(all(feature = "tls-rustcrypto", not(feature = "tls-ring")))]
pub const PROVIDER_NAME: &str = "rustls-rustcrypto";

#[cfg(feature = "tls-ring")]
fn build() -> CryptoProvider {
    rustls::crypto::ring::default_provider()
}

#[cfg(all(feature = "tls-rustcrypto", not(feature = "tls-ring")))]
fn build() -> CryptoProvider {
    rustls_rustcrypto::provider()
}

/// The compiled-in provider (one instance per process).
pub fn provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    PROVIDER.get_or_init(|| Arc::new(build())).clone()
}

/// Installs [`provider`] as the rustls process default.  Idempotent; a
/// default installed earlier by someone else is left alone (rustls allows
/// one install per process), which only tests could do.
pub fn install_default() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        let _ = CryptoProvider::install_default((*provider()).clone());
    });
}

/// `certificate_der` (one DER X.509 certificate) carries a valid signature
/// by `issuer`'s public key.
///
/// Replaces x509-parser's `verify_signature` (its `verify` feature pulls
/// ring).  Same matching rule as webpki: the certificate's
/// signatureAlgorithm and the issuer's SPKI algorithm select one of the
/// provider's verification algorithms; no match (an algorithm the provider
/// does not offer) is a refusal, never a pass.  It checks the signature only
/// -- the callers keep their own parse, name, validity and usage checks.
pub fn verify_issued_by(certificate_der: &[u8], issuer: &X509Certificate<'_>) -> bool {
    let Some((tbs, signature_alg, signature)) = split_certificate(certificate_der) else {
        return false;
    };
    let spki = issuer.public_key();
    let Some(public_key_alg) = first_element_content(spki.raw) else {
        return false;
    };
    let public_key = spki.subject_public_key.as_ref();
    let provider = provider();
    provider
        .signature_verification_algorithms
        .all
        .iter()
        .filter(|alg| matches(*alg, signature_alg, public_key_alg))
        .any(|alg| alg.verify_signature(public_key, tbs, signature).is_ok())
}

fn matches(
    alg: &&dyn SignatureVerificationAlgorithm,
    signature_alg: &[u8],
    public_key_alg: &[u8],
) -> bool {
    alg.signature_alg_id().as_ref() == signature_alg
        && alg.public_key_alg_id().as_ref() == public_key_alg
}

/// Certificate ::= SEQUENCE { tbsCertificate, signatureAlgorithm, signature }:
/// returns the whole tbsCertificate TLV (the signed bytes), the CONTENT of
/// the signatureAlgorithm SEQUENCE (the form webpki's algorithm ids use) and
/// the signature BIT STRING's bytes (no unused bits allowed).  Anything after
/// the three elements is refused.
fn split_certificate(der: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let (trailing, outer) = Any::from_der(der).ok()?;
    if !trailing.is_empty() {
        return None;
    }
    let content = outer.data;
    let (after_tbs, _) = Any::from_der(content).ok()?;
    let tbs = &content[..content.len() - after_tbs.len()];
    let (after_alg, signature_alg) = Any::from_der(after_tbs).ok()?;
    let (rest, signature) = Any::from_der(after_alg).ok()?;
    // BIT STRING (tag 3), first content byte = unused bits, must be 0.
    if !rest.is_empty() || signature.header.tag().0 != 3 {
        return None;
    }
    match signature.data.split_first() {
        Some((0, bits)) => Some((tbs, signature_alg.data, bits)),
        _ => None,
    }
}

/// Content of the first element of a SEQUENCE (the SPKI's AlgorithmIdentifier).
fn first_element_content(der: &[u8]) -> Option<&[u8]> {
    let (_, outer) = Any::from_der(der).ok()?;
    let (_, first) = Any::from_der(outer.data).ok()?;
    Some(first.data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{CertificateParams, KeyPair};

    /// rcgen cannot generate RSA keys on ring; the `rsa` crate does, rcgen
    /// signs with it (the shape of the OpenBao shared root: RSA issuer).
    fn key_for(alg: &'static rcgen::SignatureAlgorithm) -> KeyPair {
        if alg == &rcgen::PKCS_RSA_SHA256 {
            use rsa::pkcs8::{EncodePrivateKey, LineEnding};
            let private = rsa::RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).unwrap();
            let pem = private.to_pkcs8_pem(LineEnding::LF).unwrap();
            return KeyPair::from_pkcs8_pem_and_sign_algo(pem.as_str(), alg).unwrap();
        }
        KeyPair::generate_for(alg).unwrap()
    }

    fn issued(alg: &'static rcgen::SignatureAlgorithm) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let ca_key = key_for(alg);
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let leaf_key = key_for(alg);
        let leaf = CertificateParams::new(vec!["leaf".to_owned()])
            .unwrap()
            .signed_by(&leaf_key, &ca, &ca_key)
            .unwrap();
        let other_key = key_for(alg);
        let other = CertificateParams::new(Vec::<String>::new())
            .unwrap()
            .self_signed(&other_key)
            .unwrap();
        (leaf.der().to_vec(), ca.der().to_vec(), other.der().to_vec())
    }

    #[test]
    fn verifies_issuer_signatures_per_algorithm() {
        for alg in [
            &rcgen::PKCS_ECDSA_P256_SHA256,
            &rcgen::PKCS_ECDSA_P384_SHA384,
            &rcgen::PKCS_ED25519,
            &rcgen::PKCS_RSA_SHA256,
        ] {
            let (leaf, ca, other) = issued(alg);
            let (_, ca_cert) = X509Certificate::from_der(&ca).unwrap();
            let (_, leaf_cert) = X509Certificate::from_der(&leaf).unwrap();
            let (_, other_cert) = X509Certificate::from_der(&other).unwrap();
            assert!(verify_issued_by(&leaf, &ca_cert), "{alg:?}");
            assert!(
                !verify_issued_by(&leaf, &other_cert),
                "{alg:?} wrong issuer"
            );
            assert!(!verify_issued_by(&ca, &leaf_cert), "{alg:?} reversed");
            let mut trailing = leaf.clone();
            trailing.push(0);
            assert!(!verify_issued_by(&trailing, &ca_cert), "{alg:?} trailing");
        }
    }

    #[test]
    fn tampered_signature_is_refused() {
        let (mut leaf, ca, _) = issued(&rcgen::PKCS_ECDSA_P256_SHA256);
        let last = leaf.len() - 1;
        leaf[last] ^= 1;
        let (_, ca) = X509Certificate::from_der(&ca).unwrap();
        assert!(!verify_issued_by(&leaf, &ca));
    }

    #[test]
    fn install_default_is_idempotent_and_sets_the_provider() {
        install_default();
        install_default();
        assert!(CryptoProvider::get_default().is_some());
        assert!(!provider().cipher_suites.is_empty());
    }
}
