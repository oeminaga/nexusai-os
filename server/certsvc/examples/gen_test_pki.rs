//! Throwaway TLS PKI for the hardened OpenBao test stack
//! (`scripts/test-hardened.sh`; production gate "OpenBao hardening").
//!
//! `cargo run --example gen_test_pki -- <dir>` writes into `<dir>`:
//! - `ca.pem`: a fresh self-signed CA (the value of
//!   `CERTSVC_OPENBAO_CA_FILE`);
//! - `server.pem` + `server-key.pem`: an OpenBao server certificate for
//!   `openbao`, `localhost`, `127.0.0.1` and `host.docker.internal`, signed by that CA.
//!
//! rcgen only (no OpenSSL anywhere, `deny.toml`).  The keys exist for one
//! test run: the script creates `<dir>` with mktemp and deletes it on exit.
//! Nothing here is ever a production key.

use std::{env, fs, path::PathBuf};

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = PathBuf::from(
        env::args()
            .nth(1)
            .ok_or("usage: gen_test_pki <output-directory>")?,
    );
    fs::create_dir_all(&directory)?;

    let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    let mut ca_params = CertificateParams::new(Vec::<String>::new())?;
    let mut ca_name = DistinguishedName::new();
    ca_name.push(DnType::CommonName, "certsvc hardened test-only OpenBao CA");
    ca_params.distinguished_name = ca_name;
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca = ca_params.self_signed(&ca_key)?;

    let server_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    let mut server_params = CertificateParams::new(vec![
        "openbao".to_owned(),
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        // scripts/ci-local.sh reaches the host-published port by this name.
        "host.docker.internal".to_owned(),
    ])?;
    let mut server_name = DistinguishedName::new();
    server_name.push(DnType::CommonName, "openbao");
    server_params.distinguished_name = server_name;
    server_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    server_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let server = server_params.signed_by(&server_key, &ca, &ca_key)?;

    fs::write(directory.join("ca.pem"), ca.pem())?;
    fs::write(directory.join("server.pem"), server.pem())?;
    fs::write(directory.join("server-key.pem"), server_key.serialize_pem())?;
    println!("gen_test_pki: wrote ca.pem, server.pem, server-key.pem");
    Ok(())
}
