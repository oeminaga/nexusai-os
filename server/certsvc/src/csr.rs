use std::{error::Error, fmt};

use p256::pkcs8::{DecodePublicKey, EncodePublicKey};
use rsa::{signature::Verifier, traits::PublicKeyParts};
use sha2::Sha256;
use x509_parser::{
    pem::parse_x509_pem,
    prelude::{FromDer, X509CertificationRequest},
    x509::SubjectPublicKeyInfo,
};

pub const MAX_CSR_BYTES: usize = 16 * 1024;
const RSA_SHA256_OID: &str = "1.2.840.113549.1.1.11";
const ECDSA_SHA256_OID: &str = "1.2.840.10045.4.3.2";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyType {
    Rsa { bits: usize },
    P256,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CsrError {
    TooLarge,
    Malformed,
    UnsupportedAlgorithm,
    InvalidKey,
    InvalidSignature,
    KeyPolicy,
}

impl fmt::Display for CsrError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::TooLarge => "CSR exceeds the 16 KiB limit",
            Self::Malformed => "CSR is not exactly one PEM or DER PKCS#10 request",
            Self::UnsupportedAlgorithm => "CSR algorithm is not RSA-SHA256 or P-256-SHA256",
            Self::InvalidKey => "CSR public key is invalid or has a disallowed size",
            Self::InvalidSignature => "CSR proof-of-possession signature is invalid",
            Self::KeyPolicy => "CSR key is not permitted by tenant policy",
        })
    }
}

impl Error for CsrError {}

#[derive(Debug, Clone)]
pub struct VerifiedCsr {
    der: Vec<u8>,
    public_key_der: Vec<u8>,
    key_type: KeyType,
}

impl VerifiedCsr {
    pub fn der(&self) -> &[u8] {
        &self.der
    }

    pub fn public_key_der(&self) -> &[u8] {
        &self.public_key_der
    }

    pub const fn key_type(&self) -> KeyType {
        self.key_type
    }

    pub fn check_policy(&self, allowed: &[String], rsa_sizes: &[i32]) -> Result<(), CsrError> {
        let permitted = match self.key_type {
            KeyType::Rsa { bits } => {
                allowed.iter().any(|kind| kind == "rsa") && rsa_sizes.contains(&(bits as i32))
            }
            KeyType::P256 => allowed.iter().any(|kind| kind == "p256"),
        };
        if permitted {
            Ok(())
        } else {
            Err(CsrError::KeyPolicy)
        }
    }
}

pub fn parse_and_verify(input: &[u8]) -> Result<VerifiedCsr, CsrError> {
    if input.is_empty() || input.len() > MAX_CSR_BYTES {
        return Err(CsrError::TooLarge);
    }
    let der = if input.starts_with(b"-----BEGIN") {
        parse_one_pem(input)?
    } else {
        input.to_vec()
    };
    let (remainder, csr) =
        X509CertificationRequest::from_der(&der).map_err(|_| CsrError::Malformed)?;
    if !remainder.is_empty() || csr.certification_request_info.version.0 != 0 {
        return Err(CsrError::Malformed);
    }
    if csr.signature_value.unused_bits != 0 {
        return Err(CsrError::Malformed);
    }

    let spki = &csr.certification_request_info.subject_pki;
    let signature_oid = csr.signature_algorithm.algorithm.to_id_string();
    let tbs = csr.certification_request_info.raw;
    let signature = csr.signature_value.data.as_ref();
    let (key_type, public_key_der) = match signature_oid.as_str() {
        RSA_SHA256_OID => {
            let public_key = rsa::RsaPublicKey::from_public_key_der(spki.raw)
                .map_err(|_| CsrError::InvalidKey)?;
            let bits = public_key.n().bits();
            if !matches!(bits, 2048 | 3072 | 4096) {
                return Err(CsrError::InvalidKey);
            }
            let signature = rsa::pkcs1v15::Signature::try_from(signature)
                .map_err(|_| CsrError::InvalidSignature)?;
            rsa::pkcs1v15::VerifyingKey::<Sha256>::new(public_key.clone())
                .verify(tbs, &signature)
                .map_err(|_| CsrError::InvalidSignature)?;
            let encoded = public_key
                .to_public_key_der()
                .map_err(|_| CsrError::InvalidKey)?
                .into_vec();
            (KeyType::Rsa { bits }, encoded)
        }
        ECDSA_SHA256_OID => {
            let public_key =
                p256::PublicKey::from_public_key_der(spki.raw).map_err(|_| CsrError::InvalidKey)?;
            let signature = p256::ecdsa::DerSignature::try_from(signature)
                .map_err(|_| CsrError::InvalidSignature)?;
            p256::ecdsa::VerifyingKey::from(public_key)
                .verify(tbs, &signature)
                .map_err(|_| CsrError::InvalidSignature)?;
            let encoded = public_key
                .to_public_key_der()
                .map_err(|_| CsrError::InvalidKey)?
                .into_vec();
            (KeyType::P256, encoded)
        }
        _ => return Err(CsrError::UnsupportedAlgorithm),
    };
    Ok(VerifiedCsr {
        der,
        public_key_der,
        key_type,
    })
}

fn parse_one_pem(input: &[u8]) -> Result<Vec<u8>, CsrError> {
    let trimmed = input.trim_ascii();
    if !trimmed.starts_with(b"-----BEGIN CERTIFICATE REQUEST-----") {
        return Err(CsrError::Malformed);
    }
    let (remainder, pem) = parse_x509_pem(trimmed).map_err(|_| CsrError::Malformed)?;
    if pem.label != "CERTIFICATE REQUEST" || !remainder.trim_ascii().is_empty() {
        return Err(CsrError::Malformed);
    }
    Ok(pem.contents)
}

pub(crate) fn canonical_spki(spki: &SubjectPublicKeyInfo<'_>) -> Result<Vec<u8>, CsrError> {
    if let Ok(public_key) = rsa::RsaPublicKey::from_public_key_der(spki.raw) {
        if matches!(public_key.n().bits(), 2048 | 3072 | 4096) {
            return public_key
                .to_public_key_der()
                .map(|der| der.into_vec())
                .map_err(|_| CsrError::InvalidKey);
        }
    }
    if let Ok(public_key) = p256::PublicKey::from_public_key_der(spki.raw) {
        return public_key
            .to_public_key_der()
            .map(|der| der.into_vec())
            .map_err(|_| CsrError::InvalidKey);
    }
    Err(CsrError::InvalidKey)
}

/// Human label of a stored SubjectPublicKeyInfo (`RSA-3072`, `ECDSA P-256`)
/// for the approval view (whole-service review I1).  Only the two accepted
/// key types are named; anything else is `unknown`.
pub fn describe_spki(der: &[u8]) -> String {
    if let Ok(public_key) = rsa::RsaPublicKey::from_public_key_der(der) {
        return format!("RSA-{}", public_key.n().bits());
    }
    if p256::PublicKey::from_public_key_der(der).is_ok() {
        return "ECDSA P-256".to_owned();
    }
    "unknown".to_owned()
}
