//! The PostgreSQL TLS link on the ring-free build (2026-11-28 licence
//! removal): our patched sqlx-core (third_party/sqlx-core,
//! `_tls-rustls-process-default`) must handshake with the process-default
//! provider certsvc installs (src/tls.rs), verify the server against the
//! pinned `sslrootcert`, and refuse a server from another CA.
//!
//! No database needed: a fake server answers PostgreSQL's SSLRequest with
//! 'S', runs the TLS server side with the service's provider and reports
//! whether the handshake completed; it then hangs up, so the client's
//! connect itself always fails after the handshake.

use std::{path::PathBuf, sync::Arc, time::Duration};

use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
use sqlx::{postgres::PgConnectOptions, ConnectOptions};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};
use tokio_rustls::{
    rustls::{
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
        ServerConfig,
    },
    TlsAcceptor,
};

struct Pki {
    ca_pem: String,
    acceptor: TlsAcceptor,
}

fn pki() -> Pki {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let server_key = KeyPair::generate().unwrap();
    let server = CertificateParams::new(vec!["localhost".to_owned()])
        .unwrap()
        .signed_by(&server_key, &ca, &ca_key)
        .unwrap();
    let configuration = ServerConfig::builder_with_provider(certsvc::tls::provider())
        .with_protocol_versions(&[&tokio_rustls::rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(server.der().to_vec())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(server_key.serialize_der())),
        )
        .unwrap();
    Pki {
        ca_pem: ca.pem(),
        acceptor: TlsAcceptor::from(Arc::new(configuration)),
    }
}

/// Runs one fake server connection; returns whether the TLS handshake
/// completed on the server side.
async fn handshake_against(server: Pki, client_ca_pem: &str, name: &str) -> bool {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let acceptor = server.acceptor;
    let fake = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 8];
        socket.read_exact(&mut request).await.unwrap();
        // SSLRequest: length 8, code 80877103.
        assert_eq!(request, [0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f]);
        socket.write_all(b"S").await.unwrap();
        acceptor.accept(socket).await.is_ok()
    });
    let root: PathBuf =
        std::env::temp_dir().join(format!("certsvc-db-tls-{}-{name}.pem", std::process::id()));
    std::fs::write(&root, client_ca_pem).unwrap();
    certsvc::tls::install_default();
    let options = format!(
        "postgres://certsvc:unused@localhost:{port}/certsvc?sslmode=verify-full&sslrootcert={}",
        root.display()
    )
    .parse::<PgConnectOptions>()
    .unwrap();
    let connected = timeout(Duration::from_secs(20), options.connect())
        .await
        .expect("client connect timed out");
    assert!(
        connected.is_err(),
        "the fake server never speaks PostgreSQL"
    );
    let completed = timeout(Duration::from_secs(20), fake)
        .await
        .expect("fake server timed out")
        .unwrap();
    let _ = std::fs::remove_file(&root);
    completed
}

#[tokio::test]
async fn postgres_tls_uses_the_service_provider_and_the_pinned_root() {
    let server = pki();
    let ca_pem = server.ca_pem.clone();
    assert!(
        handshake_against(server, &ca_pem, "pinned").await,
        "TLS handshake with the pinned root failed ({})",
        certsvc::tls::PROVIDER_NAME
    );
}

#[tokio::test]
async fn postgres_tls_refuses_a_server_from_another_ca() {
    let server = pki();
    let other = pki();
    assert!(
        !handshake_against(server, &other.ca_pem, "other").await,
        "a server outside the pinned root completed the handshake"
    );
}
