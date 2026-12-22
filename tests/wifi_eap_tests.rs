//! Host tests for WPA2/3-Enterprise (2026-12-17): the MSCHAPv2 leaf against
//! the RFC 2759 / RFC 3079 vectors, the TLS 1.2 PRF against the published
//! vector, and the Enterprise TLS 1.2 client against a REAL TLS server
//! (`openssl s_server`, any OpenSSL 3.x / 4.x on PATH): handshake with RSA
//! and ECDSA servers over X25519 and P-256, client certificates (P-256 and
//! RSA), the RFC 5216 keying material compared with OpenSSL's exporter,
//! and the refusals (wrong name, unknown CA, no clock).
//!
//! The FreeRADIUS end-to-end run (EAP-TLS and PEAP-MSCHAPv2 through a RADIUS
//! server, MSK compared with the MS-MPPE keys) is `#[ignore]`d: it needs
//! Docker (`make test-wifi-eap-radius`).
//!
//! IEC 62304 §5.5 unit verification; nothing here is board evidence.

#![allow(dead_code)]

extern crate alloc;

#[path = "../src/kernel/pqc_sig.rs"]
mod kernel_pqc_sig;
#[path = "../src/kernel/x509_chain.rs"]
mod kernel_x509_chain;

mod kernel {
    pub mod pqc_sig {
        pub use crate::kernel_pqc_sig::*;
    }
    pub mod x509_chain {
        pub use crate::kernel_x509_chain::*;
    }
}

#[path = "../src/drivers/wifi_eap.rs"]
mod wifi_eap;
#[path = "../src/drivers/wifi_mschapv2.rs"]
mod wifi_mschapv2;
#[path = "../src/drivers/wifi_tls12.rs"]
mod wifi_tls12;
// The station end to end (802.1X through a simulated AP): mounted at the
// crate root under their real names so `super::wifi_*` resolves as in the
// kernel.
#[path = "../src/drivers/wifi_crypto.rs"]
mod wifi_crypto;
#[path = "../src/drivers/wifi_frame.rs"]
mod wifi_frame;
#[path = "../src/drivers/wifi_ht.rs"]
mod wifi_ht;
#[path = "../src/drivers/wifi_net.rs"]
mod wifi_net;
#[path = "../src/drivers/wifi_sae.rs"]
mod wifi_sae;
#[path = "../src/drivers/wifi_sta.rs"]
mod wifi_sta;
#[allow(dead_code)]
#[path = "../src/drivers/wifi_trace.rs"]
mod wifi_trace;
#[path = "../src/drivers/wpa2_ccmp.rs"]
mod wpa2_ccmp;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use wifi_mschapv2 as ms;
use wifi_tls12 as tls;

fn hex(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

// ── MSCHAPv2 (RFC 2759 §9.2, RFC 3079 §3.5.3) ───────────────────────────────

const AUTH_CHALLENGE: &str = "5B5D7C7D7B3F2F3E3C2C602132262628";
const PEER_CHALLENGE: &str = "21402324255E262A28295F2B3A337C7E";

fn arr16(s: &str) -> [u8; 16] {
    hex(s).try_into().unwrap()
}

#[test]
fn mschapv2_rfc2759_vectors() {
    let (auth, peer) = (arr16(AUTH_CHALLENGE), arr16(PEER_CHALLENGE));
    assert_eq!(
        ms::challenge_hash(&peer, &auth, b"User").to_vec(),
        hex("D02E4386BCE91226")
    );
    let pw = ms::nt_password_hash(b"clientPass").unwrap();
    assert_eq!(pw.to_vec(), hex("44EBBA8D5312B8D611474411F56989AE"));
    let ch: [u8; 8] = hex("D02E4386BCE91226").try_into().unwrap();
    let nt = ms::challenge_response(&ch, &pw);
    assert_eq!(
        nt.to_vec(),
        hex("82309ECD8D708B5EA08FAA3981CD83544233114A3D85D6DF")
    );
    assert_eq!(
        ms::hash_nt_password_hash(&pw).to_vec(),
        hex("41C00C584BD2D91C4017A2A12FA59F3F")
    );
    let ar = ms::authenticator_response(&pw, &nt, &peer, &auth, b"User");
    assert_eq!(ar.to_vec(), hex("407A5589115FD0D6209F510FE9C04566932CDA56"));
    assert!(ms::verify_success_message(
        &ar,
        b"S=407A5589115FD0D6209F510FE9C04566932CDA56 M=welcome"
    ));
    assert!(ms::verify_success_message(
        &ar,
        b"S=407a5589115fd0d6209f510fe9c04566932cda56"
    ));
    let mut bad = ar;
    bad[19] ^= 1;
    assert!(!ms::verify_success_message(
        &bad,
        b"S=407A5589115FD0D6209F510FE9C04566932CDA56"
    ));
    // The domain is not part of the challenge hash.
    assert_eq!(
        ms::challenge_hash(&peer, &auth, b"EXAMPLE\\User"),
        ms::challenge_hash(&peer, &auth, b"User")
    );
}

#[test]
fn mschapv2_rfc3079_keys() {
    let hh: [u8; 16] = arr16("41C00C584BD2D91C4017A2A12FA59F3F");
    let nt: [u8; 24] = hex("82309ECD8D708B5EA08FAA3981CD83544233114A3D85D6DF")
        .try_into()
        .unwrap();
    let mk = ms::master_key(&hh, &nt);
    assert_eq!(mk.to_vec(), hex("FDECE3717A8C838CB388E527AE3CDD31"));
    // RFC 3079's SendStartKey128 is the SERVER's send key (Magic3), which
    // is the peer's receive key.
    assert_eq!(
        ms::asymmetric_start_key(&mk, true, true).to_vec(),
        hex("8B7CDC149B993A1BA118CB153F56DCCB")
    );
    assert_eq!(
        ms::asymmetric_start_key(&mk, false, false),
        ms::asymmetric_start_key(&mk, true, true)
    );
    // The peer's ISK = MasterSendKey || MasterReceiveKey.
    let r = ms::peer_response(
        b"User",
        b"clientPass",
        &arr16(AUTH_CHALLENGE),
        &arr16(PEER_CHALLENGE),
    )
    .unwrap();
    assert_eq!(r.nt_response, nt);
    assert_eq!(r.isk[..16], ms::asymmetric_start_key(&mk, true, false));
    assert_eq!(
        r.isk[16..].to_vec(),
        hex("8B7CDC149B993A1BA118CB153F56DCCB")
    );
}

#[test]
fn mschapv2_password_rules() {
    assert!(ms::nt_password_hash(&[0xff, 0xfe]).is_none(), "not UTF-8");
    assert!(ms::nt_password_hash("ä".repeat(256).as_bytes()).is_some());
    assert!(ms::nt_password_hash("ä".repeat(257).as_bytes()).is_none());
    // Non-ASCII passwords hash their UTF-16LE form (Windows behaviour).
    assert_ne!(
        ms::nt_password_hash("pässword".as_bytes()),
        ms::nt_password_hash(b"passsword")
    );
}

// ── TLS 1.2 PRF (the IETF TLS WG test vector for P_SHA256) ──────────────────

#[test]
fn tls12_prf_sha256_vector() {
    let secret = hex("9bbe436ba940f017b17652849a71db35");
    let seed = hex("a0ba9f936cda311827a6f796ffd5198c");
    let mut out = [0u8; 100];
    tls::prf_sha256(&secret, b"test label", &seed, &mut out);
    assert_eq!(
        out.to_vec(),
        hex(
            "e3f229ba727be17b8d122620557cd453c2aab21d07c3d495329b52d4e61edb5a\
             6b301791e90d35c9c9a46b4e14baf9af0fa022f7077def17abfd3797c0564bab\
             4fbc91666e9def9b97fce34f796789baa48082d122ee42c5a72e5a5110fff701\
             87347b66"
        )
    );
}

// ── Against openssl s_server ─────────────────────────────────────────────────

const SERVER_NAME: &str = "radius.example.test";

fn openssl() -> Option<String> {
    let bin = std::env::var("OPENSSL").unwrap_or_else(|_| "openssl".into());
    let out = Command::new(&bin).arg("version").output().ok()?;
    let v = String::from_utf8_lossy(&out.stdout).to_string();
    (v.starts_with("OpenSSL 3") || v.starts_with("OpenSSL 4")).then_some(bin)
}

fn run(bin: &str, dir: &Path, args: &[&str]) {
    let st = Command::new(bin)
        .args(args)
        .current_dir(dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(st.success(), "openssl {args:?}");
}

/// A PKI in a fresh directory: two CAs, RSA and ECDSA server certificates
/// for SERVER_NAME (plus one for another name), P-256 and RSA client
/// certificates.
fn pki(bin: &str) -> PathBuf {
    // One directory per call: the tests run in parallel threads of one
    // process, and a shared directory let one test's `req` overwrite the
    // key another had just converted.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "nexus-eap-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ca = |name: &str| {
        run(
            bin,
            &dir,
            &[
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                &format!("{name}.key"),
                "-out",
                &format!("{name}.pem"),
                "-days",
                "30",
                "-subj",
                &format!("/CN={name}"),
                "-addext",
                "basicConstraints=critical,CA:TRUE",
                "-addext",
                "keyUsage=critical,keyCertSign,cRLSign",
            ],
        );
    };
    ca("ca");
    ca("otherca");
    let leaf = |name: &str, key: &[&str], san: &str, eku: &str| {
        let mut a = vec!["req", "-new", "-nodes"];
        a.extend_from_slice(key);
        let kf = format!("{name}.key");
        let csr = format!("{name}.csr");
        let subj = format!("/CN={name}");
        a.extend_from_slice(&["-keyout", &kf, "-out", &csr, "-subj", &subj]);
        run(bin, &dir, &a);
        let ext = format!("{name}.ext");
        std::fs::write(
            dir.join(&ext),
            format!("subjectAltName={san}\nextendedKeyUsage={eku}\nkeyUsage=critical,digitalSignature,keyEncipherment\n"),
        )
        .unwrap();
        run(
            bin,
            &dir,
            &[
                "x509",
                "-req",
                "-in",
                &csr,
                "-CA",
                "ca.pem",
                "-CAkey",
                "ca.key",
                "-CAcreateserial",
                "-days",
                "30",
                "-out",
                &format!("{name}.pem"),
                "-extfile",
                &ext,
            ],
        );
    };
    let san = format!("DNS:{SERVER_NAME}");
    leaf("srv-rsa", &["-newkey", "rsa:2048"], &san, "serverAuth");
    leaf(
        "srv-ec",
        &["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256"],
        &san,
        "serverAuth",
    );
    leaf(
        "srv-other",
        &["-newkey", "rsa:2048"],
        "DNS:other.example.test",
        "serverAuth",
    );
    leaf(
        "cli-ec",
        &["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256"],
        "DNS:device.example.test",
        "clientAuth",
    );
    leaf(
        "cli-rsa",
        &["-newkey", "rsa:2048"],
        "DNS:device.example.test",
        "clientAuth",
    );
    dir
}

struct Server {
    child: Child,
    port: u16,
    out: std::sync::mpsc::Receiver<String>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A loopback port for one `s_server`, never handed out twice by this
/// process (2026-12-21).  Before, each test asked the system for a free port
/// and released it for OpenSSL to take: a parallel test could be given the
/// same one and talk to the wrong server ("range start index 11 out of range
/// for slice of length 0").  The range lies below the ports that Linux
/// (32768..) and macOS (49152..) give to outgoing connections.
fn server_port() -> u16 {
    use std::sync::atomic::{AtomicU32, Ordering};
    const FIRST: u32 = 20_000;
    const COUNT: u32 = 12_000;
    static NEXT: AtomicU32 = AtomicU32::new(0);
    // Two test processes at the same time start at different places.
    let start = std::process::id().wrapping_mul(97);
    for _ in 0..COUNT {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        assert!(n < COUNT, "every test port was used");
        let port = (FIRST + start.wrapping_add(n) % COUNT) as u16;
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free test port");
}

fn server(bin: &str, dir: &Path, cert: &str, extra: &[&str]) -> Server {
    let port = server_port();
    let mut a: Vec<String> = [
        "s_server",
        "-tls1_2",
        "-accept",
        &format!("127.0.0.1:{port}"),
        "-cert",
        &format!("{cert}.pem"),
        "-key",
        &format!("{cert}.key"),
        "-keymatexport",
        "client EAP encryption",
        "-keymatexportlen",
        "128",
        "-naccept",
        "1",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    a.extend(extra.iter().map(|s| s.to_string()));
    let mut child = Command::new(bin)
        .args(&a)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (tx, rx2) = std::sync::mpsc::channel();
    let so = child.stdout.take().unwrap();
    let tx2 = tx.clone();
    std::thread::spawn(move || {
        for l in BufReader::new(so).lines().map_while(Result::ok) {
            let _ = tx.send(l);
        }
    });
    let se = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        for l in BufReader::new(se).lines().map_while(Result::ok) {
            let _ = tx2.send(l);
        }
    });
    let t0 = Instant::now();
    loop {
        if let Ok(l) = rx2.recv_timeout(Duration::from_millis(100)) {
            if l.contains("ACCEPT") {
                break;
            }
        }
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "s_server did not start"
        );
    }
    Server {
        child,
        port,
        out: rx2,
    }
}

fn read(dir: &Path, f: &str) -> Vec<u8> {
    std::fs::read(dir.join(f)).unwrap()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn seeds(n: u8) -> tls::Seeds {
    let mut s = tls::Seeds {
        client_random: [0; 32],
        x25519: [0; 32],
        p256: [0; 32],
    };
    for i in 0..32 {
        s.client_random[i] = n.wrapping_mul(31).wrapping_add(i as u8);
        s.x25519[i] = n.wrapping_mul(17).wrapping_add(3 * i as u8);
        s.p256[i] = 0x40 ^ n.wrapping_add(i as u8);
    }
    s
}

fn config(dir: &Path, client: Option<(&str, &str)>) -> tls::Config {
    let cl = client.map(|(cert, key)| tls::ClientIdentity {
        chain: tls::parse_certificates(&read(dir, cert)),
        key: tls::parse_client_key(&read(dir, key)).expect("client key"),
    });
    tls::Config {
        server_name: SERVER_NAME.into(),
        anchors: tls::parse_certificates(&read(dir, "ca.pem")),
        client: cl,
        now_unix: now(),
    }
}

/// Drive the client over TCP; returns the client and everything the server
/// printed.
fn handshake(s: &mut Server, mut c: tls::Tls12Client) -> (tls::Tls12Client, Vec<String>) {
    let mut sock = TcpStream::connect(("127.0.0.1", s.port)).unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    c.start();
    let t0 = Instant::now();
    while !c.established() && c.failed().is_none() && t0.elapsed() < Duration::from_secs(10) {
        let o = c.take_output();
        if !o.is_empty() {
            sock.write_all(&o).unwrap();
        }
        let mut buf = [0u8; 16384];
        match sock.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => c.feed(&buf[..n]),
            Err(_) => {}
        }
    }
    let o = c.take_output();
    if !o.is_empty() {
        let _ = sock.write_all(&o);
    }
    if c.established() {
        assert!(c.send_app(b"hello from nexusai\n"));
        sock.write_all(&c.take_output()).unwrap();
    }
    std::thread::sleep(Duration::from_millis(400));
    let mut lines = Vec::new();
    while let Ok(l) = s.out.recv_timeout(Duration::from_millis(300)) {
        lines.push(l);
    }
    (c, lines)
}

fn keymat(lines: &[String]) -> Vec<u8> {
    let l = lines
        .iter()
        .find(|l| l.contains("Keying material:"))
        .expect("s_server printed the exporter output");
    hex(l.split("Keying material:").nth(1).unwrap().trim())
}

#[test]
fn tls12_against_openssl_server() {
    let Some(bin) = openssl() else {
        eprintln!("SKIPPED: no OpenSSL 3/4 on PATH");
        return;
    };
    let dir = pki(&bin);
    for (n, (cert, groups)) in [
        ("srv-rsa", "X25519"),
        ("srv-rsa", "P-256"),
        ("srv-ec", "X25519"),
        ("srv-ec", "P-256"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut s = server(&bin, &dir, cert, &["-groups", groups]);
        let c = tls::Tls12Client::new(config(&dir, None), seeds(n as u8));
        let (c, lines) = handshake(&mut s, c);
        assert!(
            c.established(),
            "{cert}/{groups}: {:?} {lines:?}",
            c.failed()
        );
        assert!(c.ems(), "extended master secret negotiated");
        assert!(
            lines.iter().any(|l| l.contains("hello from nexusai")),
            "app data decrypted by the server"
        );
        let mut ours = [0u8; 128];
        assert!(c.export(b"client EAP encryption", &mut ours));
        assert_eq!(
            keymat(&lines),
            ours.to_vec(),
            "{cert}/{groups}: RFC 5216 key material"
        );
    }
}

#[test]
fn tls12_client_certificates_against_openssl_server() {
    let Some(bin) = openssl() else {
        eprintln!("SKIPPED: no OpenSSL 3/4 on PATH");
        return;
    };
    let dir = pki(&bin);
    for (n, (cert, key)) in [("cli-ec.pem", "cli-ec.key"), ("cli-rsa.pem", "cli-rsa.key")]
        .into_iter()
        .enumerate()
    {
        let mut s = server(
            &bin,
            &dir,
            "srv-rsa",
            &["-Verify", "1", "-CAfile", "ca.pem", "-verify_return_error"],
        );
        let c = tls::Tls12Client::new(config(&dir, Some((cert, key))), seeds(10 + n as u8));
        let (c, lines) = handshake(&mut s, c);
        assert!(c.established(), "{cert}: {:?} {lines:?}", c.failed());
        assert!(lines.iter().any(|l| l.contains("hello from nexusai")));
    }
    // A client key that is not the certificate's is caught before use.
    let k = tls::parse_client_key(&read(&dir, "cli-rsa.key")).unwrap();
    let c = &tls::parse_certificates(&read(&dir, "cli-ec.pem"))[0];
    assert!(!tls::key_matches_certificate(&k, c));
    let k = tls::parse_client_key(&read(&dir, "cli-ec.key")).unwrap();
    assert!(tls::key_matches_certificate(&k, c));
}

#[test]
fn tls12_refusals() {
    let Some(bin) = openssl() else {
        eprintln!("SKIPPED: no OpenSSL 3/4 on PATH");
        return;
    };
    let dir = pki(&bin);
    // Certificate for another name.
    let mut s = server(&bin, &dir, "srv-other", &[]);
    let (c, _) = handshake(&mut s, tls::Tls12Client::new(config(&dir, None), seeds(20)));
    assert_eq!(c.failed().map(tls::Fail::as_str), Some("host-mismatch"));
    // A CA the operator did not install.
    let mut s = server(&bin, &dir, "srv-rsa", &[]);
    let mut cfg = config(&dir, None);
    cfg.anchors = tls::parse_certificates(&read(&dir, "otherca.pem"));
    let (c, _) = handshake(&mut s, tls::Tls12Client::new(cfg, seeds(21)));
    assert_eq!(c.failed().map(tls::Fail::as_str), Some("no-trust-anchor"));
    // No clock: refused, never "skip the date check".
    let mut s = server(&bin, &dir, "srv-rsa", &[]);
    let mut cfg = config(&dir, None);
    cfg.now_unix = 0;
    let (c, _) = handshake(&mut s, tls::Tls12Client::new(cfg, seeds(22)));
    assert_eq!(c.failed().map(tls::Fail::as_str), Some("no-clock"));
    // A server that only offers suites we do not (CBC).
    let mut s = server(
        &bin,
        &dir,
        "srv-rsa",
        &["-cipher", "ECDHE-RSA-AES128-SHA256"],
    );
    let (c, _) = handshake(&mut s, tls::Tls12Client::new(config(&dir, None), seeds(23)));
    assert!(
        matches!(c.failed(), Some(tls::Fail::PeerAlert(_))),
        "{:?}",
        c.failed()
    );
}

#[test]
fn client_key_formats() {
    let Some(bin) = openssl() else {
        eprintln!("SKIPPED: no OpenSSL 3/4 on PATH");
        return;
    };
    let dir = pki(&bin);
    // PKCS#8 PEM (what `req -newkey` wrote), then PKCS#1 / SEC1 and DER.
    run(
        &bin,
        &dir,
        &[
            "rsa",
            "-in",
            "cli-rsa.key",
            "-traditional",
            "-out",
            "cli-rsa-pkcs1.pem",
        ],
    );
    run(
        &bin,
        &dir,
        &["ec", "-in", "cli-ec.key", "-out", "cli-ec-sec1.pem"],
    );
    run(
        &bin,
        &dir,
        &[
            "pkey",
            "-in",
            "cli-ec.key",
            "-outform",
            "DER",
            "-out",
            "cli-ec.der",
        ],
    );
    run(
        &bin,
        &dir,
        &[
            "pkey",
            "-in",
            "cli-rsa.key",
            "-aes256",
            "-passout",
            "pass:x",
            "-out",
            "cli-rsa-enc.pem",
        ],
    );
    let ec_cert = &tls::parse_certificates(&read(&dir, "cli-ec.pem"))[0];
    let rsa_cert = &tls::parse_certificates(&read(&dir, "cli-rsa.pem"))[0];
    for f in ["cli-ec.key", "cli-ec-sec1.pem", "cli-ec.der"] {
        let k = tls::parse_client_key(&read(&dir, f)).unwrap_or_else(|e| panic!("{f}: {e:?}"));
        assert!(tls::key_matches_certificate(&k, ec_cert), "{f}");
    }
    for f in ["cli-rsa.key", "cli-rsa-pkcs1.pem"] {
        let k = tls::parse_client_key(&read(&dir, f)).unwrap_or_else(|e| panic!("{f}: {e:?}"));
        assert!(tls::key_matches_certificate(&k, rsa_cert), "{f}");
    }
    assert_eq!(
        tls::parse_client_key(&read(&dir, "cli-rsa-enc.pem")).err(),
        Some(tls::KeyError::Encrypted)
    );
}

// ── EAP framing ──────────────────────────────────────────────────────────────

fn peer(method: wifi_eap::Method) -> wifi_eap::EapPeer {
    wifi_eap::EapPeer::new(
        wifi_eap::Config {
            method,
            identity: b"alice".to_vec(),
            outer_identity: Some(b"anonymous@example.test".to_vec()),
            password: b"secret".to_vec(),
            tls: tls::Config {
                server_name: SERVER_NAME.into(),
                anchors: Vec::new(),
                client: None,
                now_unix: now(),
            },
        },
        wifi_eap::Seeds {
            tls: seeds(30),
            peer_challenge: [7; 16],
        },
    )
}

#[test]
fn eap_identity_nak_and_early_success() {
    use wifi_eap::*;
    let mut p = peer(Method::Peap);
    // Outer identity is the anonymous one.
    let r = p.on_packet(&[1, 1, 0, 5, TYPE_IDENTITY]).unwrap();
    assert_eq!(&r[5..], b"anonymous@example.test");
    // The same request again (retransmission) gets the same answer.
    assert_eq!(p.on_packet(&[1, 1, 0, 5, TYPE_IDENTITY]).unwrap(), r);
    // MD5-Challenge offered: NAK naming PEAP.
    let r = p.on_packet(&[1, 2, 0, 6, 4, 0]).unwrap();
    assert_eq!(r, vec![2, 2, 0, 6, TYPE_NAK, TYPE_PEAP]);
    // EAP-Success before any method ran: refused, nothing keyed.
    p.on_packet(&[3, 3, 0, 4]);
    assert_eq!(p.outcome(), Outcome::Failed(Fail::EarlySuccess));
    assert!(p.pmk().is_none());

    // EAP-TLS start: a ClientHello in the response, our type, no flags but
    // version 0, and a different method afterwards is a protocol error.
    let mut p = peer(Method::Tls);
    let r = p.on_packet(&[1, 5, 0, 6, TYPE_TLS, 0x20]).unwrap();
    assert_eq!(r[4], TYPE_TLS);
    assert_eq!(r[6], 22, "a TLS handshake record");
    assert!(p.on_packet(&[1, 6, 0, 6, TYPE_PEAP, 0x20]).is_none());
    assert_eq!(p.outcome(), Outcome::Failed(Fail::Protocol));
    // EAP-Failure ends it.
    let mut p = peer(Method::Tls);
    p.on_packet(&[4, 9, 0, 4]);
    assert_eq!(p.outcome(), Outcome::Failed(Fail::Rejected));
}

#[test]
fn eap_tls_fragments_and_reassembly() {
    use wifi_eap::*;
    let mut p = peer(Method::Tls);
    // Start, then the server's (fake) message in 3 fragments: each gets an
    // ACK; the reassembled message goes to TLS (which refuses it, as it is
    // not a ServerHello) - the framing is what is checked.
    p.on_packet(&[1, 1, 0, 6, TYPE_TLS, 0x20]).unwrap();
    let total = 3000usize;
    let msg: Vec<u8> = (0..total).map(|i| i as u8).collect();
    let mut id = 2u8;
    let mut pos = 0;
    while pos < total {
        let n = (total - pos).min(1200);
        let more = pos + n < total;
        let mut d = vec![if more { 0x40 } else { 0 } | if pos == 0 { 0x80 } else { 0 }];
        if pos == 0 {
            d.extend_from_slice(&(total as u32).to_be_bytes());
        }
        d.extend_from_slice(&msg[pos..pos + n]);
        let mut pkt = vec![1, id, 0, 0, TYPE_TLS];
        pkt.extend_from_slice(&d);
        let l = pkt.len() as u16;
        pkt[2..4].copy_from_slice(&l.to_be_bytes());
        let r = p.on_packet(&pkt);
        if more {
            assert_eq!(r.unwrap(), vec![2, id, 0, 6, TYPE_TLS, 0], "ACK");
        }
        pos += n;
        id += 1;
    }
    assert!(matches!(p.outcome(), Outcome::Failed(Fail::Tls(_))));
    // A fragment claiming more than the announced total is refused.
    let mut p = peer(Method::Tls);
    p.on_packet(&[1, 1, 0, 6, TYPE_TLS, 0x20]).unwrap();
    let mut pkt = vec![1, 2, 0, 0, TYPE_TLS, 0x80, 0, 0, 0, 2, 1, 2, 3];
    let l = pkt.len() as u16;
    pkt[2..4].copy_from_slice(&l.to_be_bytes());
    assert!(p.on_packet(&pkt).is_none());
    assert_eq!(p.outcome(), Outcome::Failed(Fail::Protocol));
}

#[test]
fn peap_prf_plus_shape() {
    // T1 = HMAC-SHA1(K, label | seed | 01 00 00), T2 chains T1.
    use hmac::{Hmac, Mac};
    let k = [1u8; 40];
    let mut out = [0u8; 60];
    wifi_eap::peap_prf_plus(&k, b"Inner Methods Compound Keys", &[2; 32], &mut out);
    let mut m = <Hmac<sha1::Sha1> as Mac>::new_from_slice(&k).unwrap();
    m.update(b"Inner Methods Compound Keys");
    m.update(&[2; 32]);
    m.update(&[1, 0, 0]);
    let t1 = m.finalize().into_bytes();
    assert_eq!(&out[..20], t1.as_slice());
    let mut m = <Hmac<sha1::Sha1> as Mac>::new_from_slice(&k).unwrap();
    m.update(&t1);
    m.update(b"Inner Methods Compound Keys");
    m.update(&[2; 32]);
    m.update(&[2, 0, 0]);
    assert_eq!(&out[20..40], m.finalize().into_bytes().as_slice());
}

// ── The station end to end: 802.1X through the simulated air ────────────────
//
// `wifi_sta` (the real station) <-> a simulated AP (beacons, association,
// EAP authenticator, 4-way handshake) <-> the authentication server's EAP
// side written here, which relays the TLS records to a real `openssl
// s_server` (-quiet: raw application data on stdin/stdout; the master
// secret from -keylogfile gives the MSK the AP keys the handshake with).
// For PEAP the phase-2 server (MSCHAPv2, Result + Crypto-Binding TLVs) is
// this test's own, with the RFC 2759 functions the vectors above pin.

mod sta_e2e {
    use super::wifi_crypto::{self as wc, Akm};
    use super::wifi_eap::{self, Method};
    use super::wifi_frame as wf;
    use super::wifi_sta::*;
    use super::*;
    use std::collections::VecDeque;

    const STA: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    const BSSID: [u8; 6] = [0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];
    const SSID: &[u8] = b"NexusCorp";
    const CH: u8 = 6;
    const USER: &[u8] = b"alice";
    const PASSWORD: &[u8] = b"correct horse";

    #[derive(Default)]
    struct Air {
        to_ap: VecDeque<Vec<u8>>,
        channel: u8,
        rnd: u8,
        clock: u64,
        /// Channel changes (each one a retune + calibration on the board).
        tunes: u32,
        /// Frames waiting in the radio's RX ring (`WifiNet` tests).
        rx: VecDeque<Vec<u8>>,
        /// `install_keys` calls (the key itself is kept in software).
        key_installs: u32,
        /// Order of the calls that matter when the station leaves.
        events: Vec<&'static str>,
        /// The radio tunes 40 / 80 MHz and 5 GHz channels.
        wide: bool,
        all_channels: bool,
        /// Operating channels of the joins (`set_chan`).
        ops: Vec<super::wifi_ht::OpChan>,
    }

    impl super::wifi_net::WifiRx for Air {
        fn rx_frame(&mut self, buf: &mut [u8]) -> Option<(usize, i8)> {
            let f = self.rx.pop_front()?;
            buf[..f.len()].copy_from_slice(&f);
            Some((f.len(), -40))
        }
    }

    impl WifiHw for Air {
        fn tx_mgmt(&mut self, f: &[u8]) {
            if f[0] >> 4 == wf::ST_DEAUTH {
                self.events.push("deauth");
            }
            self.to_ap.push_back(f.to_vec());
        }
        fn tx_flush(&mut self, _max_ms: u32) {
            self.events.push("flush");
        }
        fn on_disassoc(&mut self) {
            self.events.push("disassoc");
        }
        fn clear_keys(&mut self) {
            self.events.push("clear-keys");
        }
        fn set_chan(&mut self, op: &super::wifi_ht::OpChan) -> bool {
            if (op.bw != super::wifi_ht::Bw::B20 && !self.wide) || !self.set_channel(op.primary) {
                return false;
            }
            self.ops.push(*op);
            true
        }
        fn tx_data(&mut self, f: &[u8]) {
            self.to_ap.push_back(f.to_vec());
        }
        fn set_channel(&mut self, ch: u8) -> bool {
            self.tunes += 1;
            self.channel = ch;
            ch <= 13 || self.all_channels
        }
        fn install_keys(&mut self, _k: KeyKind, _id: u8, _key: &[u8; 16], _p: [u8; 6]) -> bool {
            self.key_installs += 1;
            false
        }
        fn mac(&self) -> [u8; 6] {
            STA
        }
        fn fill_random(&mut self, b: &mut [u8]) {
            for x in b {
                self.rnd = self.rnd.wrapping_mul(31).wrapping_add(7);
                *x = self.rnd;
            }
        }
        fn unix_time(&self) -> u64 {
            self.clock
        }
    }

    fn hmac_sha1(key: &[u8], parts: &[&[u8]]) -> [u8; 20] {
        use hmac::{Hmac, Mac};
        let mut m = <Hmac<sha1::Sha1> as Mac>::new_from_slice(key).unwrap();
        for p in parts {
            m.update(p);
        }
        m.finalize().into_bytes().into()
    }

    /// The authentication server's EAP side.
    struct Radius {
        method: Method,
        child: Child,
        stdin: std::process::ChildStdin,
        app: std::sync::mpsc::Receiver<Vec<u8>>,
        port: u16,
        keylog: PathBuf,
        tcp: Option<TcpStream>,
        id: u8,
        out: Vec<u8>,
        out_pos: usize,
        inbuf: Vec<u8>,
        cr: Option<[u8; 32]>,
        sr: Option<[u8; 32]>,
        tls_done: bool,
        /// PEAP phase 2: 0 idle, 1 identity asked, 2 challenge sent, 3
        /// success sent, 4 result sent, 5 done, 9 refused.
        p2: u8,
        auth_ch: [u8; 16],
        binding: bool,
        refuse: bool,
        /// Refuse the password with a bare outer EAP-Failure (no MSCHAPv2
        /// failure packet, no Result TLV).
        bare_refusal: bool,
        /// After the bare refusal, a forger's outer EAP-Success and
        /// Identity request (neither may undo the held failure).
        then_forge: bool,
        isk: [u8; 32],
        nonce: [u8; 32],
        cmk: [u8; 20],
        ipmk: [u8; 40],
        msk: Option<[u8; 64]>,
    }

    impl Drop for Radius {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl Radius {
        fn new(bin: &str, dir: &Path, method: Method, binding: bool, refuse: bool) -> Radius {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let port = server_port();
            let keylog = dir.join(format!(
                "keylog-{}.txt",
                N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            let mut a: Vec<String> = [
                "s_server",
                "-tls1_2",
                "-quiet",
                "-accept",
                &format!("127.0.0.1:{port}"),
                "-cert",
                "srv-ec.pem",
                "-key",
                "srv-ec.key",
                "-naccept",
                "1",
                "-cipher",
                "ECDHE-ECDSA-AES128-GCM-SHA256",
                "-keylogfile",
                keylog.to_str().unwrap(),
            ]
            .iter()
            .map(|s| s.to_string())
            .collect();
            if method == Method::Tls {
                // EAP-TLS: the client certificate is required.
                a.extend(["-Verify", "1", "-CAfile", "ca.pem"].map(String::from));
            }
            let mut child = Command::new(bin)
                .args(&a)
                .current_dir(dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let stdin = child.stdin.take().unwrap();
            let mut so = child.stdout.take().unwrap();
            let (tx, app) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut b = [0u8; 4096];
                while let Ok(n) = so.read(&mut b) {
                    if n == 0 || tx.send(b[..n].to_vec()).is_err() {
                        break;
                    }
                }
            });
            Radius {
                method,
                child,
                stdin,
                app,
                port,
                keylog,
                tcp: None,
                id: 0x40,
                out: Vec::new(),
                out_pos: 0,
                inbuf: Vec::new(),
                cr: None,
                sr: None,
                tls_done: false,
                p2: 0,
                auth_ch: [0x5c; 16],
                binding,
                refuse,
                bare_refusal: false,
                then_forge: false,
                isk: [0; 32],
                nonce: [0x9e; 32],
                cmk: [0; 20],
                ipmk: [0; 40],
                msk: None,
            }
        }

        fn ty(&self) -> u8 {
            self.method.eap_type()
        }

        fn req(&mut self, ty: Option<u8>, data: &[u8]) -> Vec<u8> {
            self.id = self.id.wrapping_add(1);
            let len = 4 + usize::from(ty.is_some()) + data.len();
            let mut v = vec![1, self.id];
            v.extend_from_slice(&(len as u16).to_be_bytes());
            v.extend(ty);
            v.extend_from_slice(data);
            v
        }

        fn identity_request(&mut self) -> Vec<u8> {
            self.req(Some(wifi_eap::TYPE_IDENTITY), &[])
        }

        /// The server's next bytes: everything it writes until it has been
        /// quiet for a moment.
        fn flight(&mut self) -> Vec<u8> {
            let t = self.tcp.as_mut().unwrap();
            t.set_read_timeout(Some(Duration::from_millis(150)))
                .unwrap();
            let t0 = Instant::now();
            let mut v = Vec::new();
            let mut b = [0u8; 8192];
            loop {
                match t.read(&mut b) {
                    Ok(0) => break,
                    Ok(n) => v.extend_from_slice(&b[..n]),
                    Err(_) if !v.is_empty() => break,
                    Err(_) => assert!(t0.elapsed() < Duration::from_secs(10), "s_server silent"),
                }
            }
            v
        }

        fn next_fragment(&mut self) -> Vec<u8> {
            const FRAG: usize = 1000;
            let left = self.out.len() - self.out_pos;
            let n = left.min(FRAG);
            let first = self.out_pos == 0;
            let more = n < left;
            let flags = if more { 0x40 } else { 0 } | if first && more { 0x80 } else { 0 };
            let mut d = vec![flags];
            if first && more {
                d.extend_from_slice(&(self.out.len() as u32).to_be_bytes());
            }
            d.extend_from_slice(&self.out[self.out_pos..self.out_pos + n]);
            self.out_pos += n;
            if self.out_pos >= self.out.len() {
                self.out.clear();
                self.out_pos = 0;
            }
            let ty = self.ty();
            self.req(Some(ty), &d)
        }

        /// TLS key material (RFC 5216 / MS-PEAP) from the master secret
        /// s_server logged.
        fn key_data(&self) -> [u8; 128] {
            let cr = self.cr.unwrap();
            let sr = self.sr.unwrap();
            let log = std::fs::read_to_string(&self.keylog).unwrap();
            let crh: String = cr.iter().map(|b| format!("{b:02x}")).collect();
            let master = log
                .lines()
                .find_map(|l| l.strip_prefix(&format!("CLIENT_RANDOM {crh} ")))
                .expect("master secret in the keylog");
            let mut seed = cr.to_vec();
            seed.extend_from_slice(&sr);
            let mut kd = [0u8; 128];
            tls::prf_sha256(&hex(master), b"client EAP encryption", &seed, &mut kd);
            kd
        }

        fn success(&mut self) -> Vec<u8> {
            self.id = self.id.wrapping_add(1);
            vec![3, self.id, 0, 4]
        }

        /// One EAP response from the peer; the packets to send back.
        fn on_response(&mut self, pkt: &[u8]) -> Vec<Vec<u8>> {
            assert_eq!(pkt[0], 2, "a response");
            let len = usize::from(u16::from_be_bytes([pkt[2], pkt[3]]));
            let pkt = &pkt[..len];
            match pkt[4] {
                wifi_eap::TYPE_IDENTITY => {
                    let ty = self.ty();
                    return vec![self.req(Some(ty), &[0x20])];
                }
                wifi_eap::TYPE_NAK => panic!("the peer refused {:?}", self.method),
                t => assert_eq!(t, self.ty()),
            }
            let d = &pkt[5..];
            let flags = d.first().copied().unwrap_or(0);
            let mut body = d.get(1..).unwrap_or(&[]);
            if flags & 0x80 != 0 {
                body = &body[4..];
            }
            if flags & 0x40 != 0 {
                self.inbuf.extend_from_slice(body);
                let ty = self.ty();
                return vec![self.req(Some(ty), &[0])];
            }
            if !body.is_empty() || !self.inbuf.is_empty() {
                self.inbuf.extend_from_slice(body);
                let msg = std::mem::take(&mut self.inbuf);
                return self.on_tls_message(&msg);
            }
            // An empty response: the ACK of a fragment, or the end of the
            // TLS handshake.
            if !self.out.is_empty() {
                return vec![self.next_fragment()];
            }
            assert!(self.tls_done, "empty response mid-handshake");
            match self.method {
                Method::Tls => {
                    let kd = self.key_data();
                    self.msk = Some(kd[..64].try_into().unwrap());
                    vec![self.success()]
                }
                Method::Peap => {
                    assert_eq!(self.p2, 0);
                    self.p2 = 1;
                    // Compressed PEAPv0 Identity request.
                    self.tunnel(&[wifi_eap::TYPE_IDENTITY])
                }
            }
        }

        fn on_tls_message(&mut self, msg: &[u8]) -> Vec<Vec<u8>> {
            if !self.tls_done {
                if self.cr.is_none() {
                    assert_eq!(&msg[..1], &[22], "ClientHello record");
                    self.cr = Some(msg[11..43].try_into().unwrap());
                    let t0 = Instant::now();
                    self.tcp = Some(loop {
                        if let Ok(t) = TcpStream::connect(("127.0.0.1", self.port)) {
                            break t;
                        }
                        assert!(
                            t0.elapsed() < Duration::from_secs(10),
                            "s_server did not start"
                        );
                        std::thread::sleep(Duration::from_millis(30));
                    });
                }
                self.tcp.as_mut().unwrap().write_all(msg).unwrap();
                let f = self.flight();
                if self.sr.is_none() {
                    assert!(f.len() >= 43, "s_server closed without a ServerHello");
                    self.sr = Some(f[11..43].try_into().unwrap());
                }
                // The flight with ChangeCipherSpec is the server's last.
                let mut i = 0;
                while i + 5 <= f.len() {
                    if f[i] == 20 {
                        self.tls_done = true;
                    }
                    i += 5 + usize::from(u16::from_be_bytes([f[i + 3], f[i + 4]]));
                }
                self.out = f;
                self.out_pos = 0;
                return vec![self.next_fragment()];
            }
            // Phase 2: s_server decrypts the peer's record onto stdout.
            assert_eq!(self.method, Method::Peap);
            self.tcp.as_mut().unwrap().write_all(msg).unwrap();
            let inner = self
                .app
                .recv_timeout(Duration::from_secs(10))
                .expect("phase-2 data from the peer");
            self.phase2(&inner)
        }

        /// Encrypt `inner` through s_server and send it.
        fn tunnel(&mut self, inner: &[u8]) -> Vec<Vec<u8>> {
            self.stdin.write_all(inner).unwrap();
            self.stdin.flush().unwrap();
            self.out = self.flight();
            self.out_pos = 0;
            vec![self.next_fragment()]
        }

        fn binding_mac(&self, tlv: &[u8; 60]) -> [u8; 20] {
            let mut b = tlv.to_vec();
            b[40..60].fill(0);
            b.push(wifi_eap::TYPE_PEAP);
            hmac_sha1(&self.cmk, &[&b])
        }

        fn phase2(&mut self, m: &[u8]) -> Vec<Vec<u8>> {
            match self.p2 {
                1 => {
                    assert_eq!(m[0], wifi_eap::TYPE_IDENTITY);
                    assert_eq!(&m[1..], USER, "inner identity (the real user)");
                    let name = b"radius";
                    let ms_len = 4 + 1 + 16 + name.len();
                    let mut v = vec![wifi_eap::TYPE_MSCHAPV2, 1, 7];
                    v.extend_from_slice(&(ms_len as u16).to_be_bytes());
                    v.push(16);
                    v.extend_from_slice(&self.auth_ch);
                    v.extend_from_slice(name);
                    self.p2 = 2;
                    self.tunnel(&v)
                }
                2 => {
                    assert_eq!(&m[..3], &[wifi_eap::TYPE_MSCHAPV2, 2, 7]);
                    assert_eq!(m[5], 49);
                    let peer: [u8; 16] = m[6..22].try_into().unwrap();
                    let nt: [u8; 24] = m[30..54].try_into().unwrap();
                    assert_eq!(&m[55..], USER);
                    let pwh = ms::nt_password_hash(PASSWORD).unwrap();
                    let ch = ms::challenge_hash(&peer, &self.auth_ch, USER);
                    if self.bare_refusal {
                        self.id = self.id.wrapping_add(1);
                        let mut v = vec![vec![4, self.id, 0, 4]];
                        if self.then_forge {
                            v.push(vec![3, self.id, 0, 4]);
                            v.push(vec![
                                1,
                                self.id.wrapping_add(1),
                                0,
                                5,
                                wifi_eap::TYPE_IDENTITY,
                            ]);
                        }
                        return v;
                    }
                    if self.refuse || ms::challenge_response(&ch, &pwh) != nt {
                        let t = b"E=691 R=0 C=00000000000000000000000000000000 V=3 M=refused";
                        let mut v = vec![wifi_eap::TYPE_MSCHAPV2, 4, 7];
                        v.extend_from_slice(&((4 + t.len()) as u16).to_be_bytes());
                        v.extend_from_slice(t);
                        self.p2 = 9;
                        return self.tunnel(&v);
                    }
                    let ar = ms::authenticator_response(&pwh, &nt, &peer, &self.auth_ch, USER);
                    let hexs: String = ar.iter().map(|b| format!("{b:02X}")).collect();
                    let t = format!("S={hexs} M=welcome");
                    let mk = ms::master_key(&ms::hash_nt_password_hash(&pwh), &nt);
                    // The ISK as the peer derives it (wpa_supplicant's
                    // eap_mschapv2_getKey).
                    self.isk[..16].copy_from_slice(&ms::asymmetric_start_key(&mk, true, false));
                    self.isk[16..].copy_from_slice(&ms::asymmetric_start_key(&mk, false, false));
                    let mut v = vec![wifi_eap::TYPE_MSCHAPV2, 3, 7];
                    v.extend_from_slice(&((4 + t.len()) as u16).to_be_bytes());
                    v.extend_from_slice(t.as_bytes());
                    self.p2 = 3;
                    self.tunnel(&v)
                }
                3 => {
                    assert_eq!(m, &[wifi_eap::TYPE_MSCHAPV2, 3], "MSCHAPv2 success ack");
                    // EAP-TLV request (full header): Result success, and a
                    // Crypto-Binding TLV the way Windows NPS sends one.
                    let mut tlvs = vec![0x80, 0x03, 0, 2, 0, 1];
                    if self.binding {
                        let kd = self.key_data();
                        let mut imck = [0u8; 60];
                        wifi_eap::peap_prf_plus(
                            &kd[..40],
                            b"Inner Methods Compound Keys",
                            &self.isk,
                            &mut imck,
                        );
                        self.ipmk.copy_from_slice(&imck[..40]);
                        self.cmk.copy_from_slice(&imck[40..]);
                        let mut b = [0u8; 60];
                        b[..4].copy_from_slice(&[0, 12, 0, 56]);
                        b[8..40].copy_from_slice(&self.nonce);
                        let mac = self.binding_mac(&b);
                        b[40..].copy_from_slice(&mac);
                        tlvs.extend_from_slice(&b);
                    }
                    let mut v = vec![1, 0x42];
                    v.extend_from_slice(&((5 + tlvs.len()) as u16).to_be_bytes());
                    v.push(wifi_eap::TYPE_TLV);
                    v.extend_from_slice(&tlvs);
                    self.p2 = 4;
                    self.tunnel(&v)
                }
                4 => {
                    assert_eq!(&m[..2], &[2, 0x42], "TLV response to our id");
                    assert_eq!(m[4], wifi_eap::TYPE_TLV);
                    let mut d = &m[5..];
                    let mut result = None;
                    let mut binding = None;
                    while d.len() >= 4 {
                        let t = u16::from_be_bytes([d[0], d[1]]) & 0x3FFF;
                        let l = usize::from(u16::from_be_bytes([d[2], d[3]]));
                        match t {
                            3 => result = Some(u16::from_be_bytes([d[4], d[5]])),
                            12 => binding = Some(<[u8; 60]>::try_from(&d[..60]).unwrap()),
                            _ => {}
                        }
                        d = &d[4 + l..];
                    }
                    assert_eq!(result, Some(1), "Result TLV success");
                    let kd = self.key_data();
                    let msk: [u8; 64] = if self.binding {
                        let b = binding.expect("the peer answered the binding");
                        assert_eq!(b[7], 1, "binding response subtype");
                        assert_eq!(b[8..40], self.nonce);
                        assert_eq!(b[40..], self.binding_mac(&b), "the peer's Compound MAC");
                        let mut csk = [0u8; 128];
                        wifi_eap::peap_prf_plus(
                            &self.ipmk,
                            b"Session Key Generating Function",
                            &[0],
                            &mut csk,
                        );
                        csk[..64].try_into().unwrap()
                    } else {
                        assert!(binding.is_none());
                        kd[..64].try_into().unwrap()
                    };
                    self.msk = Some(msk);
                    self.p2 = 5;
                    vec![self.success()]
                }
                9 => {
                    // After the refusal the peer reports failure inside
                    // the tunnel (Result TLV = 2); the server ends with an
                    // outer EAP-Failure.
                    assert!(
                        m.windows(6).any(|w| w == [0x80, 0x03, 0, 2, 0, 2]),
                        "Result TLV failure from the peer"
                    );
                    self.id = self.id.wrapping_add(1);
                    vec![vec![4, self.id, 0, 4]]
                }
                n => panic!("phase 2 message in state {n}"),
            }
        }
    }

    /// RFC 3394 key wrap (the AP side; the station only unwraps).
    fn aes_wrap(kek: &[u8; 16], p: &[u8]) -> Vec<u8> {
        use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
        let c = aes::Aes128::new(GenericArray::from_slice(kek));
        let n = p.len() / 8;
        let mut a = [0xA6u8; 8];
        let mut r: Vec<[u8; 8]> = p.chunks(8).map(|x| x.try_into().unwrap()).collect();
        for j in 0..6u64 {
            for i in 0..n {
                let mut b = [0u8; 16];
                b[..8].copy_from_slice(&a);
                b[8..].copy_from_slice(&r[i]);
                let mut g = GenericArray::clone_from_slice(&b);
                c.encrypt_block(&mut g);
                let t = (n as u64) * j + i as u64 + 1;
                a.copy_from_slice(&g[..8]);
                for (k, x) in t.to_be_bytes().iter().enumerate() {
                    a[k] ^= x;
                }
                r[i].copy_from_slice(&g[8..]);
            }
        }
        let mut o = a.to_vec();
        for x in r {
            o.extend_from_slice(&x);
        }
        o
    }

    /// An 802.1X access point.
    struct Ap {
        akm: Akm,
        mfpc: bool,
        mfpr: bool,
        /// Wait for the station's EAPOL-Start instead of opening with an
        /// Identity request.
        wait_for_start: bool,
        new_radius: Box<dyn FnMut() -> Radius>,
        radius: Option<Radius>,
        seq: wf::SeqCounter,
        assocs: u32,
        starts: u32,
        pmk: Option<[u8; 32]>,
        anonce: [u8; 32],
        replay: u64,
        ptk: Option<[u8; 48]>,
        tk: Option<[u8; 16]>,
        msg4_seen: bool,
        /// Answer this many EAP responses with a forged outer EAP-Failure
        /// (an attacker in radio range) instead of the RADIUS reply.
        forge_failures: u32,
        /// Race the server: a forged outer EAP-Failure goes out just
        /// before the RADIUS answer to the MSCHAPv2 password response
        /// (`Some(number sent)`).
        forge_after_password: Option<u32>,
    }

    impl Ap {
        fn rsn(&self) -> Vec<u8> {
            let (ie, n) = wf::rsn_ie(self.akm.suite(), self.mfpc, self.mfpr, None);
            ie[..n].to_vec()
        }

        fn mgmt(&mut self, st: u8, da: [u8; 6], body: &[u8]) -> Vec<u8> {
            let mut f = vec![0u8; 24];
            let s = self.seq.next();
            wf::mgmt_hdr(&mut f, st, da, BSSID, BSSID, s);
            f.extend_from_slice(body);
            f
        }

        fn beacon(&mut self, st: u8, da: [u8; 6]) -> Vec<u8> {
            let mut b = vec![0u8; 8];
            b.extend_from_slice(&100u16.to_le_bytes());
            b.extend_from_slice(&0x11u16.to_le_bytes());
            b.extend_from_slice(&[0, SSID.len() as u8]);
            b.extend_from_slice(SSID);
            b.extend_from_slice(&[1, 8]);
            b.extend_from_slice(&wf::RATES);
            b.extend_from_slice(&[3, 1, CH]);
            b.extend_from_slice(&self.rsn());
            b.extend_from_slice(&[45, 26]);
            b.extend_from_slice(&wf::HT_CAP);
            let mut op = vec![61, 22, CH];
            op.extend_from_slice(&[0u8; 21]);
            b.extend_from_slice(&op);
            self.mgmt(st, da, &b)
        }

        /// FromDS QoS data frame to the station (plaintext: the EAP and
        /// handshake frames before keys).
        fn data(&mut self, payload: &[u8]) -> Vec<u8> {
            let mut f = vec![0x88, 0x02, 0, 0];
            f.extend_from_slice(&STA);
            f.extend_from_slice(&BSSID);
            f.extend_from_slice(&BSSID);
            let s = self.seq.next();
            f.extend_from_slice(&s.to_le_bytes());
            f.extend_from_slice(&[0, 0]);
            f.extend_from_slice(&wf::LLC_SNAP);
            f.extend_from_slice(&wf::ETHERTYPE_EAPOL.to_be_bytes());
            f.extend_from_slice(payload);
            f
        }

        fn eap_frame(&mut self, pkt: &[u8]) -> Vec<u8> {
            let mut e = vec![2, 0];
            e.extend_from_slice(&(pkt.len() as u16).to_be_bytes());
            e.extend_from_slice(pkt);
            self.data(&e)
        }

        fn eapol_key(
            &self,
            info: u16,
            nonce: &[u8; 32],
            data: &[u8],
            kck: Option<[u8; 16]>,
        ) -> Vec<u8> {
            let mut e = vec![0u8; 99];
            e[0] = 2;
            e[1] = 3;
            e[4] = 2;
            e[5..7].copy_from_slice(&info.to_be_bytes());
            e[7..9].copy_from_slice(&16u16.to_be_bytes());
            e[9..17].copy_from_slice(&self.replay.to_be_bytes());
            e[17..49].copy_from_slice(nonce);
            e[65..73].copy_from_slice(&1u64.to_le_bytes());
            e[97..99].copy_from_slice(&(data.len() as u16).to_be_bytes());
            e.extend_from_slice(data);
            let l = (e.len() - 4) as u16;
            e[2..4].copy_from_slice(&l.to_be_bytes());
            if let Some(k) = kck {
                let m = self.akm.eapol_mic(&k, &e);
                e[81..97].copy_from_slice(&m);
            }
            e
        }

        fn msg3_key_data(&self) -> Vec<u8> {
            let mut kd = self.rsn();
            kd.extend_from_slice(&[0xdd, 22, 0x00, 0x0f, 0xac, 0x01, 1, 0]);
            kd.extend_from_slice(&[0x77; 16]);
            if self.mfpc {
                kd.extend_from_slice(&[0xdd, 28, 0x00, 0x0f, 0xac, 0x09, 4, 0]);
                kd.extend_from_slice(&1u64.to_le_bytes()[..6]);
                kd.extend_from_slice(&[0x66; 16]);
            }
            if kd.len() % 8 != 0 || kd.len() < 16 {
                kd.push(0xdd);
                while kd.len() % 8 != 0 || kd.len() < 16 {
                    kd.push(0);
                }
            }
            let kek: [u8; 16] = self.ptk.unwrap()[16..32].try_into().unwrap();
            aes_wrap(&kek, &kd)
        }

        fn handle(&mut self, f: &[u8], sta_ch: u8) -> Vec<Vec<u8>> {
            let mut out = Vec::new();
            if sta_ch != CH {
                return out;
            }
            let h = wf::parse_hdr(f).unwrap();
            if h.ftype == wf::FC_MGMT {
                match h.subtype {
                    wf::ST_PROBE_REQ => out.push(self.beacon(wf::ST_PROBE_RESP, h.addr2)),
                    wf::ST_AUTH => {
                        let mut b = vec![0u8; 30];
                        let s = self.seq.next();
                        wf::build_auth(&mut b, h.addr2, BSSID, BSSID, s, 2, 0).unwrap();
                        out.push(b);
                    }
                    wf::ST_ASSOC_REQ => {
                        let r = wf::ies(&f[28..])
                            .find_map(|(id, v)| (id == 48).then(|| wf::parse_rsn(v)))
                            .flatten()
                            .expect("RSN element");
                        assert_eq!(r.akms, 1 << self.akm.suite(), "the AP's 802.1X AKM");
                        assert_eq!(r.mfpc, self.mfpc, "PMF whenever the AP is capable");
                        self.assocs += 1;
                        self.pmk = None;
                        self.ptk = None;
                        self.tk = None;
                        self.radius = Some((self.new_radius)());
                        let rb = [1, 0, 0, 0, 5, 0xc0];
                        out.push(self.mgmt(wf::ST_ASSOC_RESP, h.addr2, &rb));
                        if !self.wait_for_start {
                            let r = self.radius.as_mut().unwrap().identity_request();
                            out.push(self.eap_frame(&r));
                        }
                    }
                    _ => {}
                }
                return out;
            }
            assert!(!h.protected, "the test stops at the first protected frame");
            let body = f[h.len + 8..].to_vec();
            match body[1] {
                1 => {
                    self.starts += 1;
                    let r = self.radius.as_mut().unwrap().identity_request();
                    out.push(self.eap_frame(&r));
                }
                0 => {
                    assert_eq!(body[0], 1, "EAPOL version 1 for EAP");
                    if self.forge_failures > 0 {
                        self.forge_failures -= 1;
                        out.push(self.eap_frame(&[4, body[5], 0, 4]));
                        return out;
                    }
                    let l = usize::from(u16::from_be_bytes([body[2], body[3]]));
                    let rad = self.radius.as_mut().unwrap();
                    if let (Some(n), 2) = (self.forge_after_password.as_mut(), rad.p2) {
                        *n += 1;
                        out.push(self.eap_frame(&[4, body[5], 0, 4]));
                    }
                    let rad = self.radius.as_mut().unwrap();
                    let replies = rad.on_response(&body[4..4 + l]);
                    let msk = rad.msk;
                    for r in replies {
                        out.push(self.eap_frame(&r));
                    }
                    if let (Some(m), None) = (msk, self.pmk) {
                        self.pmk = Some(m[..32].try_into().unwrap());
                        self.replay += 1;
                        let an = self.anonce;
                        let ver = self.akm.key_desc_version();
                        let e = self.eapol_key(ver | KI_PAIRWISE | KI_ACK, &an, &[], None);
                        out.push(self.data(&e));
                    }
                }
                3 => {
                    let info = u16::from_be_bytes([body[5], body[6]]);
                    let mut z = body.clone();
                    z[81..97].fill(0);
                    let ver = self.akm.key_desc_version();
                    assert_eq!(info & 7, ver, "key descriptor version");
                    let pmk = self.pmk.expect("handshake only after EAP");
                    if info & KI_SECURE == 0 {
                        let sn: [u8; 32] = body[17..49].try_into().unwrap();
                        let ptk = if self.akm.sha256_kdf() {
                            wc::derive_ptk_sha256(&pmk, BSSID, STA, &self.anonce, &sn)
                        } else {
                            derive_ptk(&pmk, BSSID, STA, &self.anonce, &sn)
                        };
                        let kck: [u8; 16] = ptk[..16].try_into().unwrap();
                        assert_eq!(self.akm.eapol_mic(&kck, &z)[..], body[81..97], "msg2 MIC");
                        self.ptk = Some(ptk);
                        self.replay += 1;
                        let kd = self.msg3_key_data();
                        let an = self.anonce;
                        let e = self.eapol_key(
                            ver | KI_PAIRWISE | KI_ACK | KI_MIC | KI_INSTALL | KI_SECURE | KI_ENC,
                            &an,
                            &kd,
                            Some(kck),
                        );
                        out.push(self.data(&e));
                    } else {
                        let kck: [u8; 16] = self.ptk.unwrap()[..16].try_into().unwrap();
                        assert_eq!(self.akm.eapol_mic(&kck, &z)[..], body[81..97], "msg4 MIC");
                        self.msg4_seen = true;
                        self.tk = Some(self.ptk.unwrap()[32..48].try_into().unwrap());
                    }
                }
                t => panic!("EAPOL type {t}"),
            }
            out
        }
    }

    fn run(sta: &mut WifiSta, air: &mut Air, ap: &mut Ap, now: &mut u64, steps: usize) {
        let mut eth = [0u8; 2048];
        for _ in 0..steps {
            sta.tick(air, *now);
            while let Some(f) = air.to_ap.pop_front() {
                let ch = air.channel;
                // Protected frames (after the handshake) are not followed.
                if wf::parse_hdr(&f).is_some_and(|h| h.protected) {
                    continue;
                }
                for r in ap.handle(&f, ch) {
                    let _ = sta.on_rx_frame(air, &r, -40, *now, &mut eth);
                }
            }
            if *now % 100 == 0 && air.channel == CH {
                let b = ap.beacon(wf::ST_BEACON, wf::BROADCAST);
                let _ = sta.on_rx_frame(air, &b, -40, *now, &mut eth);
            }
            *now += 10;
            if sta.state() == State::Connected && ap.msg4_seen {
                break;
            }
        }
    }

    fn eap_config(dir: &Path, method: Method) -> wifi_eap::Config {
        wifi_eap::Config {
            method,
            identity: if method == Method::Tls {
                b"device.example.test".to_vec()
            } else {
                USER.to_vec()
            },
            outer_identity: (method == Method::Peap).then(|| b"anonymous@example.test".to_vec()),
            password: if method == Method::Peap {
                PASSWORD.to_vec()
            } else {
                Vec::new()
            },
            tls: tls::Config {
                server_name: SERVER_NAME.into(),
                anchors: tls::parse_certificates(&read(dir, "ca.pem")),
                client: (method == Method::Tls).then(|| tls::ClientIdentity {
                    chain: tls::parse_certificates(&read(dir, "cli-ec.pem")),
                    key: tls::parse_client_key(&read(dir, "cli-ec.key")).unwrap(),
                }),
                now_unix: 0,
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn join(
        bin: &str,
        dir: &Path,
        method: Method,
        akm: Akm,
        mfpc: bool,
        mfpr: bool,
        wait_for_start: bool,
        binding: bool,
        refuse: bool,
        steps: usize,
    ) -> (WifiSta, Ap) {
        let (b, d) = (bin.to_string(), dir.to_path_buf());
        let mut ap = Ap {
            akm,
            mfpc,
            mfpr,
            wait_for_start,
            new_radius: Box::new(move || Radius::new(&b, &d, method, binding, refuse)),
            radius: None,
            seq: wf::SeqCounter::default(),
            assocs: 0,
            starts: 0,
            pmk: None,
            anonce: [0x5a; 32],
            replay: 0,
            ptk: None,
            tk: None,
            msg4_seen: false,
            forge_failures: 0,
            forge_after_password: None,
        };
        let mut air = Air {
            clock: now(),
            ..Air::default()
        };
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[1, CH, 11]);
        let mut t = 0u64;
        assert!(sta.connect_enterprise(&mut air, SSID, eap_config(dir, method), false, t));
        run(&mut sta, &mut air, &mut ap, &mut t, steps);
        (sta, ap)
    }

    /// EAP-TLS with a P-256 client certificate on a WPA3-Enterprise AP
    /// (AKM 5, PMF required): the MSK from the real TLS session keys the
    /// 4-way handshake both sides run.  The AP waits for EAPOL-Start.
    #[test]
    fn eap_tls_wpa3_enterprise_end_to_end() {
        let Some(bin) = openssl() else {
            eprintln!("SKIPPED: no OpenSSL 3/4 on PATH");
            return;
        };
        let dir = pki(&bin);
        let (sta, ap) = join(
            &bin,
            &dir,
            Method::Tls,
            Akm::EapSha256,
            true,
            true,
            true,
            false,
            false,
            600,
        );
        let st = sta.status();
        assert_eq!(sta.state(), State::Connected, "eap_fail={:?}", st.eap_fail);
        assert!(ap.msg4_seen);
        assert_eq!(ap.starts, 1, "one EAPOL-Start after the quiet second");
        assert_eq!(st.akm, Some(Akm::EapSha256));
        assert!(st.pmf);
        assert_eq!(st.eap_method, Some(Method::Tls));
        assert!(st.eap_ems, "extended master secret");
        assert_eq!(st.eap_fail, None);
        assert_ne!(
            st.td_lock & TD_WPA3_ENTERPRISE,
            0,
            "PMF now required for this network"
        );
    }

    /// PEAPv0-MSCHAPv2, with and without crypto binding, on WPA2-Enterprise
    /// (AKM 1, PMF off: HMAC-SHA1 PRF + MIC) and AKM 5 with PMF optional.
    #[test]
    fn peap_mschapv2_end_to_end() {
        let Some(bin) = openssl() else {
            eprintln!("SKIPPED: no OpenSSL 3/4 on PATH");
            return;
        };
        let dir = pki(&bin);
        for (akm, mfpc, binding) in [(Akm::Eap, false, true), (Akm::EapSha256, true, false)] {
            let (sta, ap) = join(
                &bin,
                &dir,
                Method::Peap,
                akm,
                mfpc,
                false,
                false,
                binding,
                false,
                600,
            );
            let st = sta.status();
            assert_eq!(
                sta.state(),
                State::Connected,
                "{akm:?}: eap_fail={:?}",
                st.eap_fail
            );
            assert!(ap.msg4_seen);
            assert_eq!(ap.starts, 0, "the AP opened with an Identity request");
            assert_eq!(st.akm, Some(akm));
            assert_eq!(st.pmf, mfpc);
            assert_eq!(st.eap_method, Some(Method::Peap));
            assert_eq!(ap.radius.as_ref().unwrap().p2, 5);
        }
    }

    /// The server refuses the password: the station reports it, retries,
    /// and stops after `EAP_MAX_FAILURES` (a directory account is not
    /// locked out by endless retries).
    #[test]
    fn peap_refused_password_stops_after_three() {
        let Some(bin) = openssl() else {
            eprintln!("SKIPPED: no OpenSSL 3/4 on PATH");
            return;
        };
        let dir = pki(&bin);
        let (sta, ap) = join(
            &bin,
            &dir,
            Method::Peap,
            Akm::Eap,
            false,
            false,
            false,
            false,
            true,
            1500,
        );
        let st = sta.status();
        assert_ne!(sta.state(), State::Connected);
        assert_eq!(st.eap_fail, Some(wifi_eap::Fail::Password(691)));
        assert_eq!(st.eap_failures, EAP_MAX_FAILURES);
        assert_eq!(ap.assocs, u32::from(EAP_MAX_FAILURES), "no fourth attempt");
        assert_eq!(sta.state(), State::Idle);
        assert!(ap.pmk.is_none());
    }

    /// Outer EAP-Failures travel unprotected and anyone can forge them:
    /// five in a row cost five backoffs, never the stop-after-three, and
    /// the station joins once they end (security review 2026-12-17).
    #[test]
    fn forged_eap_failures_never_stop_the_station() {
        let Some(bin) = openssl() else {
            eprintln!("SKIPPED: no OpenSSL 3/4 on PATH");
            return;
        };
        let dir = pki(&bin);
        let (b, d) = (bin.clone(), dir.clone());
        let mut ap = Ap {
            akm: Akm::Eap,
            mfpc: false,
            mfpr: false,
            wait_for_start: false,
            new_radius: Box::new(move || Radius::new(&b, &d, Method::Peap, true, false)),
            radius: None,
            seq: wf::SeqCounter::default(),
            assocs: 0,
            starts: 0,
            pmk: None,
            anonce: [0x5a; 32],
            replay: 0,
            ptk: None,
            tk: None,
            msg4_seen: false,
            forge_failures: 5,
            forge_after_password: None,
        };
        let mut air = Air {
            clock: now(),
            ..Air::default()
        };
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut t = 0u64;
        assert!(sta.connect_enterprise(&mut air, SSID, eap_config(&dir, Method::Peap), false, t));
        run(&mut sta, &mut air, &mut ap, &mut t, 6000);
        assert_eq!(ap.forge_failures, 0);
        assert_eq!(ap.assocs, 6, "five forged refusals, joined on the sixth");
        assert_eq!(sta.state(), State::Connected);
        assert_eq!(sta.status().eap_failures, 0);
    }

    /// A forger races the server with an outer EAP-Failure right after the
    /// password response: it is held, the server's own answer (MSCHAPv2
    /// success, inside the tunnel) arrives and wins, nothing is counted.
    #[test]
    fn forged_failure_after_password_loses_to_the_server() {
        let Some(bin) = openssl() else {
            eprintln!("SKIPPED: no OpenSSL 3/4 on PATH");
            return;
        };
        let dir = pki(&bin);
        let (b, d) = (bin.clone(), dir.clone());
        let mut ap = Ap {
            akm: Akm::Eap,
            mfpc: false,
            mfpr: false,
            wait_for_start: false,
            new_radius: Box::new(move || Radius::new(&b, &d, Method::Peap, true, false)),
            radius: None,
            seq: wf::SeqCounter::default(),
            assocs: 0,
            starts: 0,
            pmk: None,
            anonce: [0x5a; 32],
            replay: 0,
            ptk: None,
            tk: None,
            msg4_seen: false,
            forge_failures: 0,
            forge_after_password: Some(0),
        };
        let mut air = Air {
            clock: now(),
            ..Air::default()
        };
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut t = 0u64;
        assert!(sta.connect_enterprise(&mut air, SSID, eap_config(&dir, Method::Peap), false, t));
        run(&mut sta, &mut air, &mut ap, &mut t, 1500);
        assert_eq!(
            ap.forge_after_password,
            Some(1),
            "one forged failure was sent"
        );
        assert_eq!(ap.assocs, 1);
        assert_eq!(sta.state(), State::Connected);
        assert_eq!(sta.status().eap_failures, 0);
        assert_eq!(sta.status().eap_fail, None);
    }

    /// A server that refuses the password with a bare outer EAP-Failure
    /// right after the MSCHAPv2 response still hits the stop-after-three:
    /// the password went out each time.
    #[test]
    fn peap_bare_failure_after_password_stops_after_three() {
        bare_failure_after_password(false);
    }

    /// The same with a forged outer EAP-Success and Identity request after
    /// the refusal: the held failure still decides.
    #[test]
    fn forged_frames_do_not_undo_a_held_failure() {
        bare_failure_after_password(true);
    }

    fn bare_failure_after_password(then_forge: bool) {
        let Some(bin) = openssl() else {
            eprintln!("SKIPPED: no OpenSSL 3/4 on PATH");
            return;
        };
        let dir = pki(&bin);
        let (b, d) = (bin.clone(), dir.clone());
        let mut ap = Ap {
            akm: Akm::Eap,
            mfpc: false,
            mfpr: false,
            wait_for_start: false,
            new_radius: Box::new(move || {
                let mut r = Radius::new(&b, &d, Method::Peap, true, false);
                r.bare_refusal = true;
                r.then_forge = then_forge;
                r
            }),
            radius: None,
            seq: wf::SeqCounter::default(),
            assocs: 0,
            starts: 0,
            pmk: None,
            anonce: [0x5a; 32],
            replay: 0,
            ptk: None,
            tk: None,
            msg4_seen: false,
            forge_failures: 0,
            forge_after_password: None,
        };
        let mut air = Air {
            clock: now(),
            ..Air::default()
        };
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut t = 0u64;
        assert!(sta.connect_enterprise(&mut air, SSID, eap_config(&dir, Method::Peap), false, t));
        run(&mut sta, &mut air, &mut ap, &mut t, 1500);
        let st = sta.status();
        assert_eq!(st.eap_fail, Some(wifi_eap::Fail::RejectedAfterPassword));
        assert_eq!(st.eap_failures, EAP_MAX_FAILURES);
        assert_eq!(ap.assocs, u32::from(EAP_MAX_FAILURES), "no fourth attempt");
        assert_eq!(sta.state(), State::Idle);
    }

    /// With the device clock unset the server certificate is refused and
    /// the password never leaves.
    #[test]
    fn peap_refused_without_clock() {
        let Some(bin) = openssl() else {
            eprintln!("SKIPPED: no OpenSSL 3/4 on PATH");
            return;
        };
        let dir = pki(&bin);
        let (b, d) = (bin.clone(), dir.clone());
        let mut ap = Ap {
            akm: Akm::Eap,
            mfpc: false,
            mfpr: false,
            wait_for_start: false,
            new_radius: Box::new(move || Radius::new(&b, &d, Method::Peap, false, false)),
            radius: None,
            seq: wf::SeqCounter::default(),
            assocs: 0,
            starts: 0,
            pmk: None,
            anonce: [0x5a; 32],
            replay: 0,
            ptk: None,
            tk: None,
            msg4_seen: false,
            forge_failures: 0,
            forge_after_password: None,
        };
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut t = 0u64;
        assert!(sta.connect_enterprise(&mut air, SSID, eap_config(&dir, Method::Peap), false, t));
        run(&mut sta, &mut air, &mut ap, &mut t, 100);
        assert_ne!(sta.state(), State::Connected);
        assert_eq!(
            sta.status().eap_fail.map(wifi_eap::Fail::as_str),
            Some("no-clock")
        );
        assert_eq!(ap.radius.as_ref().unwrap().p2, 0, "phase 2 never started");
    }

    /// `connect_enterprise --wpa3`: a BSS without PMF is never joined;
    /// a PSK BSS of the same name is never joined at all.
    #[test]
    fn enterprise_bss_choice() {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let cfg = wifi_eap::Config {
            method: Method::Peap,
            identity: USER.to_vec(),
            outer_identity: None,
            password: PASSWORD.to_vec(),
            tls: tls::Config {
                server_name: SERVER_NAME.into(),
                anchors: Vec::new(),
                client: None,
                now_unix: 0,
            },
        };
        assert!(sta.connect_enterprise(&mut air, SSID, cfg, true, 0));
        assert_eq!(sta.status().td_lock, TD_WPA3_ENTERPRISE);
        // An AKM-1 AP without PMF: scanned, never authenticated to.
        let mut eth = [0u8; 2048];
        let mut ap = Ap {
            akm: Akm::Eap,
            mfpc: false,
            mfpr: false,
            wait_for_start: true,
            new_radius: Box::new(|| unreachable!("no association")),
            radius: None,
            seq: wf::SeqCounter::default(),
            assocs: 0,
            starts: 0,
            pmk: None,
            anonce: [0; 32],
            replay: 0,
            ptk: None,
            tk: None,
            msg4_seen: false,
            forge_failures: 0,
            forge_after_password: None,
        };
        let mut t = 0u64;
        for _ in 0..100 {
            sta.tick(&mut air, t);
            while let Some(f) = air.to_ap.pop_front() {
                let h = wf::parse_hdr(&f).unwrap();
                assert_ne!(h.subtype, wf::ST_AUTH, "never authenticates");
                let ch = air.channel;
                for r in ap.handle(&f, ch) {
                    let _ = sta.on_rx_frame(&mut air, &r, -40, t, &mut eth);
                }
            }
            t += 10;
        }
        assert_eq!(ap.assocs, 0);
        assert_ne!(sta.state(), State::Connected);
    }

    /// `wifi status` says why joins fail (2026-12-17, first 5 Plus board
    /// run: `reconnects=12` and nothing else).  A network nobody beacons
    /// counts as `not_found` with no `last_fail`; an AP that answers the
    /// probe but never the authentication ends as `auth-no-answer`, and a
    /// new `wifi connect` clears it.
    #[test]
    fn join_failures_are_named() {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let mut t = 0u64;
        for _ in 0..100 {
            sta.tick(&mut air, t);
            air.to_ap.clear();
            t += 10;
        }
        let st = sta.status();
        assert!(st.stats.not_found >= 1);
        assert_eq!(st.last_loss, None);
        assert_eq!(st.stats.reconnects, 0);

        // A WPA2-PSK AP that is heard but never answers authentication.
        let mut eth = [0u8; 2048];
        let mut ap = Ap {
            akm: Akm::Psk,
            mfpc: false,
            mfpr: false,
            wait_for_start: false,
            new_radius: Box::new(|| unreachable!("no association")),
            radius: None,
            seq: wf::SeqCounter::default(),
            assocs: 0,
            starts: 0,
            pmk: None,
            anonce: [0; 32],
            replay: 0,
            ptk: None,
            tk: None,
            msg4_seen: false,
            forge_failures: 0,
            forge_after_password: None,
        };
        assert!(sta.connect(&mut air, SSID, PASSWORD, t));
        for _ in 0..300 {
            sta.tick(&mut air, t);
            while let Some(f) = air.to_ap.pop_front() {
                let h = wf::parse_hdr(&f).unwrap();
                if h.subtype == wf::ST_PROBE_REQ && air.channel == CH {
                    let r = ap.beacon(wf::ST_PROBE_RESP, STA);
                    let _ = sta.on_rx_frame(&mut air, &r, -40, t, &mut eth);
                }
            }
            t += 10;
            if sta.status().last_loss.is_some() {
                break;
            }
        }
        let st = sta.status();
        assert_eq!(st.last_loss, Some((Loss::AuthNoAnswer, 0)));
        assert_eq!(st.stats.reconnects, 1);
        assert_eq!(Loss::AuthNoAnswer.as_str(), "auth-no-answer");
        assert!(sta.connect(&mut air, SSID, PASSWORD, t));
        assert_eq!(sta.status().last_loss, None, "a new connect starts clean");
    }

    /// Association refused with status 30 and an Association Comeback
    /// Time (the AP still holds an old PMF association and SA-Queries it):
    /// the station asks again after that time instead of dropping the
    /// attempt (2026-12-17, board: `last_fail=assoc-refused code=30` on
    /// every rejoin after a beacon loss).
    #[test]
    fn assoc_comeback_after_status_30() {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = Ap {
            akm: Akm::Psk,
            mfpc: false,
            mfpr: false,
            wait_for_start: false,
            new_radius: Box::new(|| unreachable!("no 802.1X")),
            radius: None,
            seq: wf::SeqCounter::default(),
            assocs: 0,
            starts: 0,
            pmk: None,
            anonce: [0; 32],
            replay: 0,
            ptk: None,
            tk: None,
            msg4_seen: false,
            forge_failures: 0,
            forge_after_password: None,
        };
        let mut eth = [0u8; 2048];
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let mut t = 0u64;
        let (mut probes, mut assoc_at) = (0u32, Vec::new());
        for _ in 0..400 {
            sta.tick(&mut air, t);
            while let Some(f) = air.to_ap.pop_front() {
                let h = wf::parse_hdr(&f).unwrap();
                let reply = match h.subtype {
                    wf::ST_PROBE_REQ => {
                        probes += 1;
                        ap.beacon(wf::ST_PROBE_RESP, STA)
                    }
                    wf::ST_AUTH => {
                        let mut b = vec![0u8; 30];
                        let s = ap.seq.next();
                        wf::build_auth(&mut b, STA, BSSID, BSSID, s, 2, 0).unwrap();
                        b
                    }
                    wf::ST_ASSOC_REQ => {
                        assoc_at.push(t);
                        // Status 30 + Timeout Interval (type 3) = 200 TU.
                        let mut body = vec![0x11, 0x00, 30, 0, 0, 0];
                        body.extend_from_slice(&[56, 5, 3]);
                        body.extend_from_slice(&200u32.to_le_bytes());
                        ap.mgmt(wf::ST_ASSOC_RESP, STA, &body)
                    }
                    _ => continue,
                };
                let _ = sta.on_rx_frame(&mut air, &reply, -40, t, &mut eth);
            }
            t += 10;
            if assoc_at.len() >= 2 {
                break;
            }
        }
        assert_eq!(assoc_at.len(), 2, "asked again");
        let gap = assoc_at[1] - assoc_at[0];
        assert!(
            (200..=260).contains(&gap),
            "after the comeback time: {gap} ms"
        );
        assert_eq!(probes, 1, "no new scan in between");
        assert_eq!(sta.state(), State::Associating);
        assert_eq!(sta.status().last_loss, Some((Loss::AssocRefused, 30)));
        assert_eq!(sta.status().stats.reconnects, 0);
    }

    /// An SAE commit that goes unanswered is re-sent unchanged (same
    /// scalar and element), 2 s apart, with no retune in between - so a
    /// late answer from the AP still belongs to the run we keep
    /// (2026-12-18, board: sae-no-answer / sae-no-confirm / deauth 6 when
    /// every timeout started a new commit after a recalibration).
    #[test]
    fn sae_commit_retransmitted_unchanged() {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = Ap {
            akm: Akm::Sae,
            mfpc: true,
            mfpr: false,
            wait_for_start: false,
            new_radius: Box::new(|| unreachable!("no 802.1X")),
            radius: None,
            seq: wf::SeqCounter::default(),
            assocs: 0,
            starts: 0,
            pmk: None,
            anonce: [0; 32],
            replay: 0,
            ptk: None,
            tk: None,
            msg4_seen: false,
            forge_failures: 0,
            forge_after_password: None,
        };
        let mut eth = [0u8; 2048];
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let mut t = 0u64;
        let mut commits: Vec<(u64, u32, Vec<u8>)> = Vec::new();
        for _ in 0..1000 {
            sta.tick(&mut air, t);
            while let Some(f) = air.to_ap.pop_front() {
                let h = wf::parse_hdr(&f).unwrap();
                match h.subtype {
                    wf::ST_PROBE_REQ => {
                        let r = ap.beacon(wf::ST_PROBE_RESP, STA);
                        let _ = sta.on_rx_frame(&mut air, &r, -40, t, &mut eth);
                    }
                    // Algorithm 3 (SAE), transaction 1 (commit): body
                    // after the sequence-control field.
                    wf::ST_AUTH if f[24..26] == [3, 0] && f[26..28] == [1, 0] => {
                        commits.push((t, air.tunes, f[24..].to_vec()));
                    }
                    _ => {}
                }
            }
            t += 10;
            if commits.len() >= 3 {
                break;
            }
        }
        assert_eq!(commits.len(), 3, "first commit + two retransmissions");
        for w in commits.windows(2) {
            assert_eq!(w[0].2, w[1].2, "same commit");
            assert_eq!(w[0].1, w[1].1, "no retune between them");
            assert!(w[1].0 - w[0].0 >= SAE_TIMEOUT_MS);
        }
    }
    /// With the AP's commit in and its confirm missing, the timeout
    /// re-sends the confirm ALONE (12.4.8.6.5).  A commit sent again
    /// there makes an AP that already accepted us start over and answer
    /// the association with deauthentication reason 6 (board 2026-12-19).
    /// Board 2026-12-19: `sae-refused code=1`.  An AP that lost its state
    /// answers a re-sent commit with a new commit of its own; the confirm
    /// must be built from that one.
    #[test]
    fn sae_confirm_follows_a_changed_ap_commit() {
        use super::wifi_sae as sae;
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = Ap {
            akm: Akm::Sae,
            mfpc: true,
            mfpr: false,
            wait_for_start: false,
            new_radius: Box::new(|| unreachable!("no 802.1X")),
            radius: None,
            seq: wf::SeqCounter::default(),
            assocs: 0,
            starts: 0,
            pmk: None,
            anonce: [0; 32],
            replay: 0,
            ptk: None,
            tk: None,
            msg4_seen: false,
            forge_failures: 0,
            forge_after_password: None,
        };
        let mut eth = [0u8; 2048];
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let pwe = sae::pwe_hnp(STA, BSSID, PASSWORD).unwrap();
        let first = sae::Sae::commit(pwe, [7; 32], [9; 32]).unwrap();
        let mut second = sae::Sae::commit(pwe, [11; 32], [13; 32]).unwrap();
        let mut t = 0u64;
        let mut confirms: Vec<Vec<u8>> = Vec::new();
        let mut state = 0;
        for _ in 0..1000 {
            sta.tick(&mut air, t);
            while let Some(f) = air.to_ap.pop_front() {
                let h = wf::parse_hdr(&f).unwrap();
                let send = |ap: &mut Ap, sta: &mut WifiSta, air: &mut Air, c: &sae::Sae| {
                    let mut b = vec![3, 0, 1, 0, 0, 0];
                    b.extend_from_slice(&sae::GROUP.to_le_bytes());
                    b.extend_from_slice(&c.commit_fields());
                    let r = ap.mgmt(wf::ST_AUTH, STA, &b);
                    let mut eth = [0u8; 2048];
                    let _ = sta.on_rx_frame(air, &r, -40, t, &mut eth);
                };
                match h.subtype {
                    wf::ST_PROBE_REQ => {
                        let r = ap.beacon(wf::ST_PROBE_RESP, STA);
                        let _ = sta.on_rx_frame(&mut air, &r, -40, t, &mut eth);
                    }
                    wf::ST_AUTH if f[24..26] == [3, 0] && f[26..28] == [1, 0] && state == 0 => {
                        state = 1;
                        second.process_peer(&f[32..128]).unwrap();
                        send(&mut ap, &mut sta, &mut air, &first);
                    }
                    wf::ST_AUTH if f[24..26] == [3, 0] && f[26..28] == [2, 0] => {
                        confirms.push(f[30..64].to_vec());
                        if state == 1 {
                            // The AP has forgotten the exchange and sends
                            // a commit with a new scalar and element.
                            state = 2;
                            send(&mut ap, &mut sta, &mut air, &second);
                        }
                    }
                    _ => {}
                }
            }
            if confirms.len() >= 2 {
                break;
            }
            t += 10;
        }
        let last_confirm = confirms.get(1).cloned();
        let c = last_confirm.expect("a confirm after the AP's second commit");
        assert!(
            second.verify_confirm(&c).is_ok(),
            "the confirm is built from the AP's latest commit"
        );
    }

    /// Board 2026-12-19: `not_found` with the AP a metre away.  The BSS
    /// table is 32 entries; more neighbours than that heard first must not
    /// cost the wanted network its slot.
    #[test]
    fn wanted_bss_is_found_behind_a_full_table() {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = Ap {
            akm: Akm::Sae,
            mfpc: true,
            mfpr: false,
            wait_for_start: false,
            new_radius: Box::new(|| unreachable!("no 802.1X")),
            radius: None,
            seq: wf::SeqCounter::default(),
            assocs: 0,
            starts: 0,
            pmk: None,
            anonce: [0; 32],
            replay: 0,
            ptk: None,
            tk: None,
            msg4_seen: false,
            forge_failures: 0,
            forge_after_password: None,
        };
        let mut eth = [0u8; 2048];
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let mut t = 0u64;
        let mut auth = false;
        let mut answered = false;
        for _ in 0..200 {
            sta.tick(&mut air, t);
            while let Some(f) = air.to_ap.pop_front() {
                let h = wf::parse_hdr(&f).unwrap();
                match h.subtype {
                    wf::ST_PROBE_REQ if !answered => {
                        answered = true;
                        let real = ap.beacon(wf::ST_PROBE_RESP, STA);
                        let at = real
                            .windows(SSID.len())
                            .position(|w| w == SSID)
                            .expect("SSID in the probe response");
                        // 40 neighbours first, then the wanted network.
                        for i in 0..40u8 {
                            let mut o = real.clone();
                            o[10..16].copy_from_slice(&[0x02, 0x99, 0, 0, 0, i]);
                            o[16..22].copy_from_slice(&[0x02, 0x99, 0, 0, 0, i]);
                            o[at..at + SSID.len()].copy_from_slice(b"Neighbour");
                            let _ = sta.on_rx_frame(&mut air, &o, -30, t, &mut eth);
                        }
                        let _ = sta.on_rx_frame(&mut air, &real, -60, t, &mut eth);
                    }
                    wf::ST_AUTH => auth = true,
                    _ => {}
                }
            }
            if auth {
                break;
            }
            t += 10;
        }
        assert!(auth, "the station found its network and began the join");
        assert_eq!(sta.status().stats.not_found, 0);
    }

    /// Board 2026-12-19: joins failed at a different step each time.  The
    /// NIC wrapper ran the station's timers before it read the radio, so an
    /// answer already in the ring when the deadline passed was a timeout.
    #[test]
    fn answer_waiting_at_the_deadline_is_read_before_the_timeout() {
        use super::wifi_net::{join_active, WifiNet};
        use super::wifi_sae as sae;
        let mut ap = Ap {
            akm: Akm::Sae,
            mfpc: true,
            mfpr: false,
            wait_for_start: false,
            new_radius: Box::new(|| unreachable!("no 802.1X")),
            radius: None,
            seq: wf::SeqCounter::default(),
            assocs: 0,
            starts: 0,
            pmk: None,
            anonce: [0; 32],
            replay: 0,
            ptk: None,
            tk: None,
            msg4_seen: false,
            forge_failures: 0,
            forge_after_password: None,
        };
        let mut nic = WifiNet::new(Air::default());
        nic.sta.set_channels(&[CH]);
        let mut eth = [0u8; 2048];
        assert!(nic.sta.connect(&mut nic.hw, SSID, PASSWORD, 0));
        let pwe = sae::pwe_hnp(STA, BSSID, PASSWORD).unwrap();
        let ap_sae = sae::Sae::commit(pwe, [7; 32], [9; 32]).unwrap();
        let mut t = 0u64;
        let mut commit_at = None;
        for _ in 0..1000 {
            let _ = nic.poll(t, &mut eth);
            while let Some(f) = nic.hw.to_ap.pop_front() {
                let h = wf::parse_hdr(&f).unwrap();
                match h.subtype {
                    wf::ST_PROBE_REQ => {
                        let r = ap.beacon(wf::ST_PROBE_RESP, STA);
                        nic.hw.rx.push_back(r);
                    }
                    wf::ST_AUTH if f[24..26] == [3, 0] && f[26..28] == [1, 0] => {
                        commit_at = Some(t);
                    }
                    _ => {}
                }
            }
            if commit_at.is_some() {
                break;
            }
            t += 10;
        }
        let commit_at = commit_at.expect("station sent its SAE commit");
        assert!(join_active(), "a join is in progress");
        // The AP's commit reaches the ring, and the next poll comes only
        // after the SAE deadline.
        let mut b = vec![3, 0, 1, 0, 0, 0];
        b.extend_from_slice(&sae::GROUP.to_le_bytes());
        b.extend_from_slice(&ap_sae.commit_fields());
        let r = ap.mgmt(wf::ST_AUTH, STA, &b);
        nic.hw.rx.push_back(r);
        let _ = nic.poll(commit_at + SAE_TIMEOUT_MS + 50, &mut eth);
        let sent: Vec<u16> = nic
            .hw
            .to_ap
            .iter()
            .filter(|f| f.len() >= 28 && wf::parse_hdr(f).unwrap().subtype == wf::ST_AUTH)
            .map(|f| u16::from_le_bytes([f[26], f[27]]))
            .collect();
        assert_eq!(sent, [2], "the answer is used: confirm, no second commit");
    }

    #[test]
    fn sae_confirmed_state_resends_confirm_only() {
        use super::wifi_sae as sae;
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = Ap {
            akm: Akm::Sae,
            mfpc: true,
            mfpr: false,
            wait_for_start: false,
            new_radius: Box::new(|| unreachable!("no 802.1X")),
            radius: None,
            seq: wf::SeqCounter::default(),
            assocs: 0,
            starts: 0,
            pmk: None,
            anonce: [0; 32],
            replay: 0,
            ptk: None,
            tk: None,
            msg4_seen: false,
            forge_failures: 0,
            forge_after_password: None,
        };
        let mut eth = [0u8; 2048];
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let pwe = sae::pwe_hnp(STA, BSSID, PASSWORD).unwrap();
        let ap_sae = sae::Sae::commit(pwe, [7; 32], [9; 32]).unwrap();
        let mut t = 0u64;
        // (transaction, time) of every SAE frame the station sends.
        let mut sent: Vec<(u16, u64)> = Vec::new();
        let mut answered = false;
        for _ in 0..1000 {
            sta.tick(&mut air, t);
            while let Some(f) = air.to_ap.pop_front() {
                let h = wf::parse_hdr(&f).unwrap();
                match h.subtype {
                    wf::ST_PROBE_REQ => {
                        let r = ap.beacon(wf::ST_PROBE_RESP, STA);
                        let _ = sta.on_rx_frame(&mut air, &r, -40, t, &mut eth);
                    }
                    wf::ST_AUTH if f[24..26] == [3, 0] => {
                        let tr = u16::from_le_bytes([f[26], f[27]]);
                        sent.push((tr, t));
                        if tr == 1 && !answered {
                            // The AP's commit; its confirm never comes.
                            answered = true;
                            let mut b = vec![3, 0, 1, 0, 0, 0];
                            b.extend_from_slice(&sae::GROUP.to_le_bytes());
                            b.extend_from_slice(&ap_sae.commit_fields());
                            let r = ap.mgmt(wf::ST_AUTH, STA, &b);
                            let _ = sta.on_rx_frame(&mut air, &r, -40, t, &mut eth);
                        }
                    }
                    _ => {}
                }
            }
            t += 10;
            if sent.len() >= 4 {
                break;
            }
        }
        let trs: Vec<u16> = sent.iter().map(|s| s.0).collect();
        assert_eq!(trs, [1, 2, 2, 2], "commit, confirm, then confirms only");
        assert!(sent[2].1 - sent[1].1 >= SAE_TIMEOUT_MS);
        assert_eq!(sta.state(), State::Authenticating);
    }

    // ── 2026-12-20 hardening: helpers ──

    /// An access point with no 802.1X server behind it.
    fn ap(akm: Akm, mfpc: bool) -> Ap {
        Ap {
            akm,
            mfpc,
            mfpr: false,
            wait_for_start: false,
            new_radius: Box::new(|| unreachable!("no 802.1X")),
            radius: None,
            seq: wf::SeqCounter::default(),
            assocs: 0,
            starts: 0,
            pmk: None,
            anonce: [0x5a; 32],
            replay: 0,
            ptk: None,
            tk: None,
            msg4_seen: false,
            forge_failures: 0,
            forge_after_password: None,
        }
    }

    fn sub(f: &[u8]) -> u8 {
        f[0] >> 4
    }

    fn is_mgmt(f: &[u8], st: u8) -> bool {
        (f[0] >> 2) & 3 == wf::FC_MGMT && sub(f) == st
    }

    /// The EAPOL PDU of an unprotected data frame from the station.
    fn eapol_of(f: &[u8]) -> Option<Vec<u8>> {
        let h = wf::parse_hdr(f)?;
        if h.ftype != wf::FC_DATA || h.protected {
            return None;
        }
        (wf::data_ethertype(f) == Some(wf::ETHERTYPE_EAPOL)).then(|| f[h.len + 8..].to_vec())
    }

    /// 2 or 4 for the station's EAPOL-Key messages.
    fn key_msg(e: &[u8]) -> u8 {
        if u16::from_be_bytes([e[5], e[6]]) & KI_SECURE == 0 {
            2
        } else {
            4
        }
    }

    /// The same frame from another BSSID.
    fn as_bssid(mut f: Vec<u8>, b: [u8; 6]) -> Vec<u8> {
        f[10..16].copy_from_slice(&b);
        f[16..22].copy_from_slice(&b);
        f
    }

    /// A beacon / probe response moved to `ch` (DS Parameter Set and the
    /// HT Operation primary channel) with HT Operation octet 1 = `param`.
    fn on_channel(mut f: Vec<u8>, ch: u8, param: u8) -> Vec<u8> {
        let ds = f.windows(3).position(|w| w == [3, 1, CH]).unwrap();
        f[ds + 2] = ch;
        let op = f.windows(3).position(|w| w == [61, 22, CH]).unwrap();
        f[op + 2] = ch;
        f[op + 3] = param;
        f
    }

    fn pairwise_m1(ap: &mut Ap) -> Vec<u8> {
        let ver = ap.akm.key_desc_version();
        let an = ap.anonce;
        let e = ap.eapol_key(ver | KI_PAIRWISE | KI_ACK, &an, &[], None);
        ap.data(&e)
    }

    fn pairwise_m3(ap: &mut Ap) -> Vec<u8> {
        let ver = ap.akm.key_desc_version();
        let kck: [u8; 16] = ap.ptk.unwrap()[..16].try_into().unwrap();
        let kd = ap.msg3_key_data();
        let an = ap.anonce;
        let e = ap.eapol_key(
            ver | KI_PAIRWISE | KI_ACK | KI_MIC | KI_INSTALL | KI_SECURE | KI_ENC,
            &an,
            &kd,
            Some(kck),
        );
        ap.data(&e)
    }

    /// The AP's PTK from the station's message 2 (its MIC is checked).
    fn take_m2(ap: &mut Ap, e: &[u8]) {
        let sn: [u8; 32] = e[17..49].try_into().unwrap();
        let pmk = ap.pmk.unwrap();
        let ptk = if ap.akm.sha256_kdf() {
            wc::derive_ptk_sha256(&pmk, BSSID, STA, &ap.anonce, &sn)
        } else {
            derive_ptk(&pmk, BSSID, STA, &ap.anonce, &sn)
        };
        let kck: [u8; 16] = ptk[..16].try_into().unwrap();
        let mut z = e.to_vec();
        z[81..97].fill(0);
        assert_eq!(ap.akm.eapol_mic(&kck, &z)[..], e[81..97], "msg2 MIC");
        ap.ptk = Some(ptk);
    }

    /// A WPA2-PSK access point (open-system authentication, association,
    /// 4-way handshake) on channel `CH`.
    fn psk_handle(ap: &mut Ap, f: &[u8], sta_ch: u8) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if sta_ch != CH {
            return out;
        }
        let h = wf::parse_hdr(f).unwrap();
        if h.ftype == wf::FC_MGMT {
            match h.subtype {
                wf::ST_PROBE_REQ => out.push(ap.beacon(wf::ST_PROBE_RESP, STA)),
                wf::ST_AUTH => {
                    let mut b = vec![0u8; 30];
                    let s = ap.seq.next();
                    wf::build_auth(&mut b, STA, BSSID, BSSID, s, 2, 0).unwrap();
                    out.push(b);
                }
                wf::ST_ASSOC_REQ => {
                    ap.assocs += 1;
                    ap.ptk = None;
                    ap.tk = None;
                    ap.msg4_seen = false;
                    ap.pmk = pmk_from_passphrase(PASSWORD, SSID);
                    out.push(ap.mgmt(wf::ST_ASSOC_RESP, STA, &[0x11, 0x04, 0, 0, 5, 0xc0]));
                    ap.replay += 1;
                    out.push(pairwise_m1(ap));
                }
                _ => {}
            }
            return out;
        }
        let Some(e) = eapol_of(f) else { return out };
        if e[1] != 3 {
            return out;
        }
        if key_msg(&e) == 2 {
            take_m2(ap, &e);
            ap.replay += 1;
            out.push(pairwise_m3(ap));
        } else {
            let kck: [u8; 16] = ap.ptk.unwrap()[..16].try_into().unwrap();
            let mut z = e.clone();
            z[81..97].fill(0);
            assert_eq!(ap.akm.eapol_mic(&kck, &z)[..], e[81..97], "msg4 MIC");
            assert_eq!(e[9..17], ap.replay.to_be_bytes(), "msg4 replay counter");
            ap.msg4_seen = true;
            ap.tk = Some(ap.ptk.unwrap()[32..48].try_into().unwrap());
        }
        out
    }

    /// One tick; every frame the station sent goes to the PSK AP when
    /// `pass` says so.  Returns the frames sent.
    fn step(
        sta: &mut WifiSta,
        air: &mut Air,
        ap: &mut Ap,
        t: u64,
        pass: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Vec<Vec<u8>> {
        let mut eth = [0u8; 2048];
        sta.tick(air, t);
        let mut sent = Vec::new();
        while let Some(f) = air.to_ap.pop_front() {
            if pass(&f) {
                for r in psk_handle(ap, &f, air.channel) {
                    let _ = sta.on_rx_frame(air, &r, -40, t, &mut eth);
                }
            }
            sent.push(f);
        }
        sent
    }

    fn feed(sta: &mut WifiSta, air: &mut Air, f: &[u8], t: u64) {
        let mut eth = [0u8; 2048];
        let _ = sta.on_rx_frame(air, f, -40, t, &mut eth);
    }

    /// A station joined to the PSK AP (message 4 received by the AP unless
    /// `drop_m4`).
    fn psk_connected(mfpc: bool, drop_m4: bool) -> (WifiSta, Air, Ap, u64) {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = ap(Akm::Psk, mfpc);
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let mut t = 0u64;
        for _ in 0..300 {
            step(&mut sta, &mut air, &mut ap, t, &mut |f| {
                !(drop_m4 && eapol_of(f).is_some_and(|e| e[1] == 3 && key_msg(&e) == 4))
            });
            t += 10;
            if sta.state() == State::Connected {
                break;
            }
        }
        assert_eq!(sta.state(), State::Connected);
        assert_eq!(ap.msg4_seen, !drop_m4);
        (sta, air, ap, t)
    }

    fn steps_text(j: JoinSteps) -> String {
        let mut b = [0u8; 64];
        let n = j.write(&mut b);
        String::from_utf8(b[..n].to_vec()).unwrap()
    }

    fn sae_commit_frame(ap: &mut Ap, c: &super::wifi_sae::Sae) -> Vec<u8> {
        let mut b = vec![3, 0, 1, 0, 0, 0];
        b.extend_from_slice(&super::wifi_sae::GROUP.to_le_bytes());
        b.extend_from_slice(&c.commit_fields());
        ap.mgmt(wf::ST_AUTH, STA, &b)
    }

    fn sae_confirm_frame(ap: &mut Ap, c: &super::wifi_sae::Sae, sc: u16) -> Vec<u8> {
        let mut b = vec![3, 0, 2, 0, 0, 0];
        b.extend_from_slice(&sc.to_le_bytes());
        b.extend_from_slice(&c.confirm(sc));
        ap.mgmt(wf::ST_AUTH, STA, &b)
    }

    fn is_sae(f: &[u8], trans: u8) -> bool {
        is_mgmt(f, wf::ST_AUTH) && f[24..26] == [3, 0] && f[26..28] == [trans, 0]
    }

    // ── 2026-12-20 hardening: tests ──

    /// C1.  Board: the retune of a join blocks for about 300 ms - as long
    /// as the whole open-system timeout.  The timeout must start when the
    /// frame has left, and a timeout must re-send the frame, not retune.
    #[test]
    fn open_auth_timeout_starts_after_the_retune_and_resends_without_retuning() {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = ap(Akm::Psk, false);
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let mut t = 0u64;
        let (mut join_tunes, mut auths) = (0u32, Vec::new());
        for _ in 0..200 {
            let (before, was) = (air.tunes, sta.state());
            let n_auth = auths.len();
            let sent = step(&mut sta, &mut air, &mut ap, t, &mut |f| {
                // The first authentication frame is lost.
                !(is_mgmt(f, wf::ST_AUTH) && n_auth == 0)
            });
            if air.tunes != before && was != State::Scanning || {
                was == State::Scanning && sta.state() == State::Authenticating
            } {
                // The retune of the join returned only now.
                join_tunes += 1;
                t += 400;
            }
            for f in &sent {
                if is_mgmt(f, wf::ST_AUTH) {
                    auths.push(t);
                }
            }
            t += 10;
            if sta.state() == State::Connected || sta.status().last_loss.is_some() {
                break;
            }
        }
        assert_eq!(join_tunes, 1, "one retune per attempt");
        assert_eq!(auths.len(), 2, "the frame again after the timeout");
        assert!(
            auths[1] - auths[0] >= MGMT_TIMEOUT_MS,
            "a whole timeout on the channel: {} ms",
            auths[1] - auths[0]
        );
        assert_eq!(sta.state(), State::Connected);
        assert_eq!(sta.status().last_loss, None);
    }

    /// C2.  A listing scan that hears more BSSs than the table holds keeps
    /// the strongest, not the first.
    #[test]
    fn list_scan_keeps_the_strongest_when_the_table_is_full() {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = ap(Akm::Psk, false);
        assert!(sta.start_scan(&mut air, 0));
        let real = ap.beacon(wf::ST_BEACON, wf::BROADCAST);
        for i in 0..MAX_BSS as u8 {
            let level = if i == 3 { -90 } else { -80 };
            let f = as_bssid(real.clone(), [0x02, 0x99, 0, 0, 0, i]);
            let mut eth = [0u8; 64];
            let _ = sta.on_rx_frame(&mut air, &f, level, 0, &mut eth);
        }
        let mut eth = [0u8; 64];
        let strong = [0x02, 0x77, 0, 0, 0, 1];
        let weak = [0x02, 0x77, 0, 0, 0, 2];
        let _ = sta.on_rx_frame(&mut air, &as_bssid(real.clone(), weak), -95, 0, &mut eth);
        let _ = sta.on_rx_frame(&mut air, &as_bssid(real.clone(), strong), -40, 0, &mut eth);
        assert_eq!(sta.scan_results().count(), MAX_BSS);
        assert!(sta.scan_results().any(|b| b.bssid == strong));
        assert!(!sta.scan_results().any(|b| b.bssid == weak));
        assert!(
            !sta.scan_results()
                .any(|b| b.bssid == [0x02, 0x99, 0, 0, 0, 3]),
            "the weakest entry gave its place"
        );
    }

    /// C2.  The level kept for a BSS is that of its strongest sighting on
    /// its own channel; what leaks into the neighbouring channels does not
    /// replace it.
    #[test]
    fn rssi_is_the_strongest_on_channel_sighting() {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[5, CH, 7]);
        let mut ap = ap(Akm::Psk, false);
        assert!(sta.start_scan(&mut air, 0));
        let b = ap.beacon(wf::ST_BEACON, wf::BROADCAST);
        let mut t = 0u64;
        let mut fed = [false; 3];
        for _ in 0..100 {
            sta.tick(&mut air, t);
            air.to_ap.clear();
            let mut eth = [0u8; 64];
            match air.channel {
                5 if !fed[0] => {
                    fed[0] = true;
                    let _ = sta.on_rx_frame(&mut air, &b, -40, t, &mut eth);
                }
                CH if !fed[1] => {
                    fed[1] = true;
                    let _ = sta.on_rx_frame(&mut air, &b, -60, t, &mut eth);
                    let _ = sta.on_rx_frame(&mut air, &b, -70, t, &mut eth);
                }
                7 if !fed[2] && sta.state() == State::Scanning => {
                    fed[2] = true;
                    let _ = sta.on_rx_frame(&mut air, &b, -30, t, &mut eth);
                }
                _ => {}
            }
            t += 10;
            if sta.scan_done() {
                break;
            }
        }
        assert_eq!(fed, [true; 3]);
        let got = sta.scan_results().next().copied().unwrap();
        assert_eq!((got.channel, got.rssi, got.on_chan), (CH, -60, true));
    }

    /// Runs connect scans against `bss` (frames fed on every probe request)
    /// with nobody answering authentication; returns the BSSID of each
    /// attempt's first authentication frame.
    fn attempts(sta: &mut WifiSta, air: &mut Air, bss: &[(Vec<u8>, i8)], n: usize) -> Vec<[u8; 6]> {
        let mut t = 0u64;
        let mut tried = Vec::new();
        let mut in_attempt = false;
        assert!(sta.connect(air, SSID, PASSWORD, t));
        for _ in 0..6000 {
            sta.tick(air, t);
            while let Some(f) = air.to_ap.pop_front() {
                if is_mgmt(&f, wf::ST_PROBE_REQ) {
                    for (b, level) in bss {
                        let mut eth = [0u8; 64];
                        let _ = sta.on_rx_frame(air, b, *level, t, &mut eth);
                    }
                } else if is_mgmt(&f, wf::ST_AUTH) && !in_attempt {
                    in_attempt = true;
                    tried.push(f[4..10].try_into().unwrap());
                }
            }
            if sta.state() != State::Authenticating {
                in_attempt = false;
            }
            if tried.len() >= n && !in_attempt {
                break;
            }
            t += 20;
        }
        tried
    }

    /// C3.  Among BSSs of the same network and security the one that
    /// answered our probe request is preferred over a beacon-only one a
    /// few dB "stronger", and equal ones are told apart by a fixed rule,
    /// not by the order they were heard in.
    #[test]
    fn choice_prefers_a_probe_response_and_breaks_ties_by_bssid() {
        let (a, b) = ([0x02, 0x10, 0, 0, 0, 1], [0x02, 0x10, 0, 0, 0, 2]);
        let mut ap = ap(Akm::Psk, false);
        let beacon = ap.beacon(wf::ST_BEACON, wf::BROADCAST);
        let resp = ap.beacon(wf::ST_PROBE_RESP, STA);
        // A: beacon only, -50.  B: probe response, -55.
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let set = [
            (as_bssid(beacon.clone(), a), -50),
            (as_bssid(resp.clone(), b), -55),
        ];
        assert_eq!(attempts(&mut sta, &mut air, &set, 1), [b]);
        // Equal in everything: the lower BSSID, whichever came first.
        for order in [[a, b], [b, a]] {
            let mut air = Air::default();
            let mut sta = WifiSta::new(STA);
            sta.set_channels(&[CH]);
            let set = [
                (as_bssid(resp.clone(), order[0]), -50),
                (as_bssid(resp.clone(), order[1]), -50),
            ];
            assert_eq!(attempts(&mut sta, &mut air, &set, 1), [a]);
        }
    }

    /// Board 2026-12-20: the same network on channel 6 at -46 dBm and on
    /// channel 44 at -54 dBm - the join goes to 5 GHz.  A 5 GHz BSS weaker
    /// than `PREFER_5G_MIN_DBM` does not get the preference.
    #[test]
    fn five_ghz_is_preferred_when_it_is_strong_enough() {
        let (a, b) = ([0x02, 0x10, 0, 0, 0, 1], [0x02, 0x10, 0, 0, 0, 2]);
        let mut ap = ap(Akm::Psk, false);
        let resp = ap.beacon(wf::ST_PROBE_RESP, STA);
        for (level_5g, want) in [(-54, b), (-75, a)] {
            let mut air = Air::default();
            air.all_channels = true;
            let mut sta = WifiSta::new(STA);
            sta.set_channels(&[CH, 44]);
            let set = [
                (as_bssid(resp.clone(), a), -46),
                (as_bssid(on_channel(resp.clone(), 44, 0), b), level_5g),
            ];
            assert_eq!(attempts(&mut sta, &mut air, &set, 1), [want], "{level_5g}");
        }
    }

    /// `wifi opt 5g off` (2026-12-20): the 2.4 GHz BSS is taken even
    /// under a strong 5 GHz one.
    #[test]
    fn five_ghz_preference_can_be_switched_off() {
        let (a, b) = ([0x02, 0x10, 0, 0, 0, 1], [0x02, 0x10, 0, 0, 0, 2]);
        let mut ap = ap(Akm::Psk, false);
        let resp = ap.beacon(wf::ST_PROBE_RESP, STA);
        let mut air = Air::default();
        air.all_channels = true;
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH, 44]);
        sta.set_prefer_5g(false);
        let set = [
            (as_bssid(resp.clone(), a), -60),
            (as_bssid(on_channel(resp.clone(), 44, 0), b), -40),
        ];
        assert_eq!(attempts(&mut sta, &mut air, &set, 1), [a]);
    }

    /// C3.  After a failed join the next attempt goes to the next-best
    /// BSSID of the network before the first is tried again - and never to
    /// a weaker security mode (the WPA2-only BSS of the same name).
    #[test]
    fn failed_bssid_is_passed_over_next_time() {
        let (a, b, c) = (
            [0x02, 0x10, 0, 0, 0, 1],
            [0x02, 0x10, 0, 0, 0, 2],
            [0x02, 0x10, 0, 0, 0, 3],
        );
        let mut sae_ap = ap(Akm::Sae, true);
        let mut psk_ap = ap(Akm::Psk, false);
        let sae = sae_ap.beacon(wf::ST_PROBE_RESP, STA);
        let psk = psk_ap.beacon(wf::ST_PROBE_RESP, STA);
        let set = [
            (as_bssid(sae.clone(), a), -40),
            (as_bssid(sae.clone(), b), -60),
            (as_bssid(psk.clone(), c), -30),
        ];
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        assert_eq!(attempts(&mut sta, &mut air, &set, 4), [a, b, a, b]);
        assert_eq!(sta.status().blocked, 2);
        sta.disconnect(&mut air);
        assert_eq!(sta.status().blocked, 0, "forgotten with the network");
    }

    /// C4.  SAE retries are counted per state (12.4.8.6.4 / .5): commits
    /// that went unanswered do not use up the confirm's tries.
    #[test]
    fn sae_retries_are_counted_per_state() {
        use super::wifi_sae as sae;
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = ap(Akm::Sae, true);
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let pwe = sae::pwe_hnp(STA, BSSID, PASSWORD).unwrap();
        let ap_sae = sae::Sae::commit(pwe, [7; 32], [9; 32]).unwrap();
        let (mut commits, mut confirms) = (0u32, 0u32);
        let mut t = 0u64;
        for _ in 0..2000 {
            sta.tick(&mut air, t);
            while let Some(f) = air.to_ap.pop_front() {
                if is_mgmt(&f, wf::ST_PROBE_REQ) {
                    let r = ap.beacon(wf::ST_PROBE_RESP, STA);
                    feed(&mut sta, &mut air, &r, t);
                } else if is_sae(&f, 1) {
                    commits += 1;
                    // Only the third commit is answered.
                    if commits == 3 {
                        let r = sae_commit_frame(&mut ap, &ap_sae);
                        feed(&mut sta, &mut air, &r, t);
                    }
                } else if is_sae(&f, 2) {
                    confirms += 1;
                }
            }
            t += 20;
            if sta.status().last_loss.is_some() {
                break;
            }
        }
        assert_eq!(commits, 3);
        assert_eq!(
            confirms,
            u32::from(MGMT_RETRIES),
            "a full set of tries for the confirm"
        );
        assert_eq!(sta.status().last_loss, Some((Loss::SaeNoConfirm, 0)));
        assert_eq!(steps_text(sta.status().last_join), "scan,sae-commit");
    }

    /// C5.  A frame that comes again with the Retry bit and the sequence
    /// number already received is dropped (10.3.2.14): one message 1 gets
    /// one message 2.
    #[test]
    fn retransmitted_frames_are_dropped_as_duplicates() {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = ap(Akm::Psk, false);
        ap.pmk = pmk_from_passphrase(PASSWORD, SSID);
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let mut t = 0u64;
        // Up to the association; the AP's own message 1 is held back.
        for _ in 0..200 {
            sta.tick(&mut air, t);
            while let Some(f) = air.to_ap.pop_front() {
                let mut r = psk_handle(&mut ap, &f, air.channel);
                if is_mgmt(&f, wf::ST_ASSOC_REQ) {
                    r.truncate(1);
                }
                for x in r {
                    feed(&mut sta, &mut air, &x, t);
                }
            }
            t += 10;
            if sta.state() == State::Handshake {
                break;
            }
        }
        assert_eq!(sta.state(), State::Handshake);
        let m1 = pairwise_m1(&mut ap);
        let mut again = m1.clone();
        again[1] |= 0x08; // Retry
        feed(&mut sta, &mut air, &m1, t);
        feed(&mut sta, &mut air, &again, t);
        feed(&mut sta, &mut air, &again, t);
        let m2s = air.to_ap.iter().filter(|f| eapol_of(f).is_some()).count();
        assert_eq!(m2s, 1, "one answer to one message 1");
        assert_eq!(sta.status().stats.rx_dups, 2);
        // The same sequence number WITHOUT the Retry bit is a new frame
        // (the counter wrapped), and another TID has its own cache.
        feed(&mut sta, &mut air, &m1, t);
        let m2s = air.to_ap.iter().filter(|f| eapol_of(f).is_some()).count();
        assert_eq!(m2s, 2);
    }

    /// C5 + C10.  A repeated message 1 keeps the SNonce, so a message 3
    /// built from ANY of our message 2s verifies; a new ANonce gets a new
    /// SNonce; and message 1's replay counter - which carries no MIC, so
    /// anyone can send it - does not decide whether message 3 is taken
    /// (12.7.2): neither a forged huge one nor one equal to message 3's.
    #[test]
    fn message_1_again_keeps_the_snonce() {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = ap(Akm::Psk, false);
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let mut t = 0u64;
        let mut first_m2 = None;
        for _ in 0..200 {
            // The AP's message 3 is held back: message 2 is not passed on.
            let sent = step(&mut sta, &mut air, &mut ap, t, &mut |f| {
                eapol_of(f).is_none()
            });
            if let Some(e) = sent.iter().find_map(|f| eapol_of(f)) {
                first_m2 = Some(e);
                break;
            }
            t += 10;
        }
        let first_m2 = first_m2.expect("message 2");
        let snonce = |air: &mut Air| -> Vec<u8> {
            let e = air
                .to_ap
                .drain(..)
                .find_map(|f| eapol_of(&f))
                .expect("message 2");
            e[17..49].to_vec()
        };
        // Message 1 again (higher counter, same ANonce): the same SNonce.
        ap.replay += 1;
        let m1 = pairwise_m1(&mut ap);
        feed(&mut sta, &mut air, &m1, t);
        assert_eq!(snonce(&mut air), first_m2[17..49]);
        // Another ANonce: a fresh SNonce; back to the real one: fresh again.
        let real = ap.anonce;
        ap.anonce = [0x33; 32];
        let other = pairwise_m1(&mut ap);
        // (The harness generator has a period of 16 octets: without a new
        // start every 32-octet draw would be the same.)
        air.rnd = 0x55;
        feed(&mut sta, &mut air, &other, t);
        let sn_other = snonce(&mut air);
        assert_ne!(sn_other, first_m2[17..49]);
        ap.anonce = real;
        let m1 = pairwise_m1(&mut ap);
        air.rnd = 0x02;
        feed(&mut sta, &mut air, &m1, t);
        let sn = snonce(&mut air);
        assert_ne!(sn, sn_other);
        // A forged message 1 with the real ANonce and a huge counter.
        let keep = ap.replay;
        ap.replay = u64::MAX - 1;
        let forged = pairwise_m1(&mut ap);
        ap.replay = keep;
        feed(&mut sta, &mut air, &forged, t);
        let e = air
            .to_ap
            .drain(..)
            .find_map(|f| eapol_of(&f))
            .expect("message 2");
        assert_eq!(e[17..49], sn[..], "still the same SNonce");
        // The AP answers the message 2 before the forged one; its message 3
        // carries the counter of its last message 1 (legal: message 1 has
        // no MIC and binds no counter).
        let mut m2 = e.clone();
        m2[9..17].copy_from_slice(&keep.to_be_bytes());
        let _ = m2;
        let snb: [u8; 32] = sn.clone().try_into().unwrap();
        let pmk = pmk_from_passphrase(PASSWORD, SSID).unwrap();
        ap.ptk = Some(derive_ptk(&pmk, BSSID, STA, &ap.anonce, &snb));
        let m3 = pairwise_m3(&mut ap);
        feed(&mut sta, &mut air, &m3, t);
        assert_eq!(sta.state(), State::Connected);
        assert_eq!(sta.status().stats.eapol_bad_mic, 0);
        assert_eq!(
            steps_text(sta.status().last_join),
            "scan,auth,assoc,m1,m2,m3,m4,up"
        );
    }

    /// C6.  Message 4 is lost: the AP sends message 3 again, in clear (it
    /// installs its key only on message 4).  The station answers with
    /// message 4 again - in clear, as the AP can read it - and installs
    /// nothing a second time: its packet number goes on.
    #[test]
    fn lost_message_4_is_sent_again_without_reinstalling() {
        let (mut sta, mut air, mut ap, t) = psk_connected(false, true);
        let installs = air.key_installs;
        assert!(installs >= 1);
        let eth = {
            let mut e = vec![0u8; 14 + 20];
            e[..6].copy_from_slice(&BSSID);
            e[6..12].copy_from_slice(&STA);
            e[12..14].copy_from_slice(&[0x08, 0x00]);
            e
        };
        let pn = |f: &[u8]| -> u64 {
            let h = wf::parse_hdr(f).unwrap();
            assert!(h.protected, "data is encrypted");
            let c = &f[h.len..h.len + 8];
            u64::from_le_bytes([c[0], c[1], c[4], c[5], c[6], c[7], 0, 0])
        };
        air.to_ap.clear();
        assert!(sta.send_eth(&mut air, &eth));
        let pn1 = pn(&air.to_ap.pop_front().unwrap());

        // A replay of the message 3 already answered: nothing.
        let old = pairwise_m3(&mut ap);
        feed(&mut sta, &mut air, &old, t);
        assert!(air.to_ap.is_empty(), "an old counter is not answered");
        // In clear after the key: message 1 is refused.
        ap.replay += 1;
        let m1 = pairwise_m1(&mut ap);
        feed(&mut sta, &mut air, &m1, t);
        assert!(air.to_ap.is_empty(), "no message 2 in clear after the key");

        // The AP's retransmission: a new counter, the same ANonce.
        ap.replay += 1;
        let m3 = pairwise_m3(&mut ap);
        feed(&mut sta, &mut air, &m3, t);
        let reply = air.to_ap.pop_front().expect("message 4 again");
        let e = eapol_of(&reply).expect("in clear, as the AP can read it");
        assert_eq!(key_msg(&e), 4);
        // The AP takes it (MIC and counter are checked in `psk_handle`).
        assert!(psk_handle(&mut ap, &reply, CH).is_empty());
        assert!(ap.msg4_seen);
        assert_eq!(air.key_installs, installs, "no key installed again");
        assert_eq!(sta.state(), State::Connected);
        assert!(sta.send_eth(&mut air, &eth));
        let pn2 = pn(&air.to_ap.pop_front().unwrap());
        assert_eq!(pn2, pn1 + 1, "the packet number goes on, never back");

        // A message 3 with a bad MIC, in clear: not answered.
        ap.replay += 1;
        let mut bad = pairwise_m3(&mut ap);
        let n = bad.len();
        bad[n - 1] ^= 1;
        feed(&mut sta, &mut air, &bad, t);
        assert!(air.to_ap.is_empty());
    }

    /// C8.  2.4 GHz is joined at 20 MHz unless the operator allows 40 MHz,
    /// and never wider than the AP's "STA Channel Width" bit says.
    #[test]
    fn forty_mhz_on_2g_needs_the_switch_and_the_ap_width_bit() {
        use super::wifi_ht::{self as ht, Bw};
        let run = |allow: bool, param: u8| -> (ht::OpChan, bool) {
            let mut air = Air {
                wide: true,
                ..Air::default()
            };
            let mut sta = WifiSta::new(STA);
            sta.set_channels(&[CH]);
            sta.set_allow_2g_40mhz(allow);
            let mut ap = ap(Akm::Psk, false);
            assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
            let mut t = 0u64;
            let mut wide_cap = false;
            for _ in 0..200 {
                sta.tick(&mut air, t);
                while let Some(f) = air.to_ap.pop_front() {
                    if is_mgmt(&f, wf::ST_ASSOC_REQ) {
                        let c = ht::PeerCaps::parse(&f[28..]);
                        wide_cap = c.ht_cap.unwrap().cap & ht::HT_CAP_SUP_WIDTH_20_40 != 0;
                    }
                    for r in psk_handle(&mut ap, &f, air.channel) {
                        let r = if is_mgmt(&r, wf::ST_PROBE_RESP) {
                            on_channel(r, CH, param)
                        } else {
                            r
                        };
                        feed(&mut sta, &mut air, &r, t);
                    }
                }
                t += 10;
                if sta.state() == State::Connected {
                    break;
                }
            }
            assert_eq!(sta.state(), State::Connected);
            (*air.ops.last().unwrap(), wide_cap)
        };
        // Secondary channel above + any width.
        let any = ht::HT_PARAM_CHA_SEC_ABOVE | ht::HT_PARAM_CHAN_WIDTH_ANY;
        let (op, cap) = run(false, any);
        assert_eq!((op.bw, op.center, cap), (Bw::B20, CH, false), "default");
        let (op, cap) = run(true, any);
        assert_eq!((op.bw, op.center, cap), (Bw::B40, CH + 2, true), "allowed");
        // The AP fell back to 20 MHz: offset still there, width bit clear.
        let (op, _) = run(true, ht::HT_PARAM_CHA_SEC_ABOVE);
        assert_eq!(op.bw, Bw::B20, "the AP's width bit");
        // 5 GHz is not touched by the switch.
        let p = ht::PeerCaps::parse(&{
            let mut v = vec![45, 26];
            v.extend_from_slice(&ht::ht_cap_body(Bw::B40));
            let mut o = [0u8; 22];
            o[0] = 36;
            o[1] = any;
            v.extend_from_slice(&[61, 22]);
            v.extend_from_slice(&o);
            v
        });
        assert_eq!(ht::select_for(36, &p, false).bw, Bw::B40);
    }

    /// C9.  A reconnect looks on the channel the network was last seen on;
    /// every third scan is a full one, and so is the next when the short
    /// one finds nothing.
    #[test]
    fn reconnect_scans_the_known_channel_first() {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[1, CH, 11]);
        let mut ap = ap(Akm::Psk, false);
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let mut t = 0u64;
        let mut probed: Vec<u8> = Vec::new();
        let mut silent = false;
        let mut not_found_at = None;
        for _ in 0..4000 {
            sta.tick(&mut air, t);
            while let Some(f) = air.to_ap.pop_front() {
                if is_mgmt(&f, wf::ST_PROBE_REQ) {
                    probed.push(air.channel);
                    if air.channel == CH && !silent {
                        let r = ap.beacon(wf::ST_PROBE_RESP, STA);
                        feed(&mut sta, &mut air, &r, t);
                    }
                }
            }
            // After the ninth probe the AP is gone.
            if probed.len() == 9 {
                silent = true;
            }
            if sta.status().stats.not_found == 1 && not_found_at.is_none() {
                not_found_at = Some(probed.len());
                break;
            }
            t += 10;
        }
        assert_eq!(
            probed,
            // full, short, short, full, short | AP gone: short, then full
            [1, CH, 11, CH, CH, 1, CH, 11, CH, CH, 1, CH, 11],
            "channels probed, in order"
        );
        assert_eq!(not_found_at, Some(13), "not found only after the full scan");
    }

    /// C10.  The association request's capability field and rates follow
    /// the band (short slot time and short preamble on 2.4 GHz only, no
    /// CCK rates on 5 GHz, no basic-rate bits), and so does the probe
    /// request.
    #[test]
    fn requests_follow_the_band() {
        use super::wifi_ht as ht;
        let mut ap = ap(Akm::Psk, false);
        let beacon = ap.beacon(wf::ST_BEACON, wf::BROADCAST);
        let rates = |f: &[u8], from: usize| -> (Vec<u8>, Vec<u8>) {
            let get = |id: u8| {
                wf::ies(&f[from..])
                    .find_map(|(i, v)| (i == id).then(|| v.to_vec()))
                    .unwrap_or_default()
            };
            (get(wf::IE_RATES), get(wf::IE_EXT_RATES))
        };
        for (ch, cap_want) in [
            (CH, 0x0001 | 0x0010 | 0x0020 | 0x0400u16),
            (36, 0x0001 | 0x0010),
        ] {
            let bss = wf::parse_beacon(&on_channel(beacon.clone(), ch, 0), ch, -40).unwrap();
            assert_eq!((bss.channel, bss.on_chan), (ch, true));
            let (rsn, n) = wf::rsn_ie(2, false, false, None);
            let op = ht::OpChan::bw20(ch, ht::PhyMode::Ht);
            let mut out = [0u8; 512];
            let len =
                wf::build_assoc_req(&mut out, STA, &bss, Some(&rsn[..n]), &[], 1, &op).unwrap();
            assert_eq!(
                u16::from_le_bytes([out[24], out[25]]),
                cap_want,
                "channel {ch}"
            );
            let mut preq = [0u8; 256];
            let pl = wf::build_probe_req(&mut preq, STA, SSID, ch, 1).unwrap();
            for (r, x) in [rates(&out[..len], 28), rates(&preq[..pl], 24)] {
                assert!(r.iter().chain(&x).all(|b| b & 0x80 == 0), "no basic bits");
                if ch > 14 {
                    assert_eq!(r, [0x0c, 0x12, 0x18, 0x24, 0x30, 0x48, 0x60, 0x6c]);
                    assert!(x.is_empty(), "no CCK, no extended element on 5 GHz");
                } else {
                    assert_eq!(r, [0x02, 0x04, 0x0b, 0x16, 0x0c, 0x12, 0x18, 0x24]);
                    assert_eq!(x, [0x30, 0x48, 0x60, 0x6c]);
                }
            }
        }
    }

    /// C10.  No probe request on the DFS channels and on 12 / 13: the scan
    /// only listens there.
    #[test]
    fn scan_is_passive_on_dfs_and_12_13() {
        let mut air = Air {
            all_channels: true,
            ..Air::default()
        };
        let mut sta = WifiSta::new(STA);
        let list = [11, 12, 13, 36, 52, 100, 144, 149];
        sta.set_channels(&list);
        assert!(sta.start_scan(&mut air, 0));
        let mut t = 0u64;
        let mut probed = Vec::new();
        for _ in 0..400 {
            sta.tick(&mut air, t);
            while let Some(f) = air.to_ap.pop_front() {
                assert!(is_mgmt(&f, wf::ST_PROBE_REQ));
                probed.push(air.channel);
            }
            t += 10;
            if sta.scan_done() {
                break;
            }
        }
        assert_eq!(probed, [11, 36, 149]);
        let dwelt: Vec<u8> = sta.scan_survey().map(|(c, _)| c).collect();
        assert_eq!(dwelt, list, "every channel is still listened on");
    }

    /// C10 (12.4.8.6.4 / .5).  Our own commit reflected, a confirm before
    /// the AP's commit and a confirm that does not verify are discarded
    /// silently: none of them ends the run, and the AP's real frames then
    /// complete it.
    #[test]
    fn sae_reflection_and_early_confirm_are_discarded() {
        use super::wifi_sae as sae;
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = ap(Akm::Sae, true);
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let pwe = sae::pwe_hnp(STA, BSSID, PASSWORD).unwrap();
        let mut ap_sae = sae::Sae::commit(pwe, [7; 32], [9; 32]).unwrap();
        let mut t = 0u64;
        let mut commit = None;
        for _ in 0..200 {
            sta.tick(&mut air, t);
            while let Some(f) = air.to_ap.pop_front() {
                if is_mgmt(&f, wf::ST_PROBE_REQ) {
                    let r = ap.beacon(wf::ST_PROBE_RESP, STA);
                    feed(&mut sta, &mut air, &r, t);
                } else if is_sae(&f, 1) {
                    commit = Some(f);
                }
            }
            t += 10;
            if commit.is_some() {
                break;
            }
        }
        let commit = commit.expect("the station's commit");
        ap_sae.process_peer(&commit[32..128]).unwrap();
        // Reflection: the station's own commit body, from the AP's address.
        let reflected = ap.mgmt(wf::ST_AUTH, STA, &commit[24..]);
        feed(&mut sta, &mut air, &reflected, t);
        // A confirm before any commit of the AP.
        let early = sae_confirm_frame(&mut ap, &ap_sae, 1);
        feed(&mut sta, &mut air, &early, t);
        assert_eq!(sta.state(), State::Authenticating);
        assert_eq!(sta.status().last_loss, None);
        assert!(air.to_ap.is_empty(), "neither is answered");
        // The AP's commit: our confirm follows.
        let c = sae_commit_frame(&mut ap, &ap_sae);
        feed(&mut sta, &mut air, &c, t);
        assert!(air.to_ap.drain(..).any(|f| is_sae(&f, 2)));
        // A confirm that does not verify (forged), then the real one.
        let mut forged = sae_confirm_frame(&mut ap, &ap_sae, 1);
        let n = forged.len();
        forged[n - 1] ^= 1;
        feed(&mut sta, &mut air, &forged, t);
        assert_eq!(sta.state(), State::Authenticating);
        assert_eq!(sta.status().last_loss, None);
        let real = sae_confirm_frame(&mut ap, &ap_sae, 1);
        feed(&mut sta, &mut air, &real, t);
        assert_eq!(sta.state(), State::Associating);
        assert!(sta.status().join.has(JoinSteps::AUTH));
    }

    /// C10.  A deauthentication from the BSS we are authenticating with
    /// ends the attempt at once, with its reason code.
    #[test]
    fn deauth_while_authenticating_ends_the_attempt() {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = ap(Akm::Psk, false);
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let mut t = 0u64;
        for _ in 0..200 {
            let sent = step(&mut sta, &mut air, &mut ap, t, &mut |f| {
                !is_mgmt(f, wf::ST_AUTH)
            });
            if sent.iter().any(|f| is_mgmt(f, wf::ST_AUTH)) {
                break;
            }
            t += 10;
        }
        assert_eq!(sta.state(), State::Authenticating);
        let d = ap.mgmt(wf::ST_DEAUTH, STA, &6u16.to_le_bytes());
        feed(&mut sta, &mut air, &d, t);
        assert_eq!(sta.state(), State::Backoff);
        assert_eq!(sta.status().last_loss, Some((Loss::Deauth, 6)));
        assert_eq!(steps_text(sta.status().last_join), "scan");
    }

    /// C10.  An EAPOL-Key frame too long to read is named as such when the
    /// handshake then fails - it is not a bad MIC.
    #[test]
    fn oversized_message_3_has_its_own_reason() {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = ap(Akm::Psk, false);
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let mut t = 0u64;
        let mut sent_big = false;
        for _ in 0..1000 {
            let sent = step(&mut sta, &mut air, &mut ap, t, &mut |f| {
                eapol_of(f).is_none()
            });
            if !sent_big {
                if let Some(e) = sent.iter().find_map(|f| eapol_of(f)) {
                    // Message 3 with 600 octets of Key Data.
                    take_m2(&mut ap, &e);
                    ap.replay += 1;
                    let ver = ap.akm.key_desc_version();
                    let kck: [u8; 16] = ap.ptk.unwrap()[..16].try_into().unwrap();
                    let an = ap.anonce;
                    let big = ap.eapol_key(
                        ver | KI_PAIRWISE | KI_ACK | KI_MIC | KI_INSTALL | KI_SECURE | KI_ENC,
                        &an,
                        &[0u8; 600],
                        Some(kck),
                    );
                    let f = ap.data(&big);
                    feed(&mut sta, &mut air, &f, t);
                    sent_big = true;
                }
            }
            t += 10;
            if sta.status().last_loss.is_some() {
                break;
            }
        }
        let st = sta.status();
        assert_eq!(st.last_loss, Some((Loss::Msg3TooLong, 0)));
        assert_eq!(Loss::Msg3TooLong.as_str(), "handshake-msg3-too-long");
        assert_eq!((st.stats.eapol_too_long, st.stats.eapol_bad_mic), (1, 0));
        assert_eq!(steps_text(st.last_join), "scan,auth,assoc,m1,m2");
    }

    /// C10.  Leaving: the deauthentication frame is given time to leave
    /// (`WifiHw::tx_flush`) BEFORE the keys and the role are taken down.
    #[test]
    fn deauth_leaves_before_the_role_goes() {
        let (mut sta, mut air, _ap, _t) = psk_connected(false, false);
        air.events.clear();
        sta.disconnect(&mut air);
        assert_eq!(air.events, ["deauth", "flush", "clear-keys", "disassoc"]);
        assert_eq!(sta.state(), State::Idle);
    }

    /// S5.  With PMF the RSN element names the group management cipher
    /// (PMKID count 0 + BIP-CMAC-128), and message 2 repeats the
    /// association request's element byte for byte.
    #[test]
    fn rsn_element_names_bip_and_message_2_repeats_it() {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = ap(Akm::Psk, true);
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        let mut t = 0u64;
        let (mut assoc_rsn, mut m2_kd) = (None, None);
        for _ in 0..300 {
            let sent = step(&mut sta, &mut air, &mut ap, t, &mut |_| true);
            for f in &sent {
                if is_mgmt(f, wf::ST_ASSOC_REQ) {
                    assoc_rsn = wf::ies(&f[28..]).find_map(|(id, v)| {
                        (id == wf::IE_RSN).then(|| [&[id, v.len() as u8][..], v].concat())
                    });
                } else if let Some(e) = eapol_of(f).filter(|e| e[1] == 3 && key_msg(e) == 2) {
                    let n = usize::from(u16::from_be_bytes([e[97], e[98]]));
                    m2_kd = Some(e[99..99 + n].to_vec());
                }
            }
            t += 10;
            if sta.state() == State::Connected {
                break;
            }
        }
        assert_eq!(sta.state(), State::Connected);
        assert!(sta.status().pmf);
        let rsn = assoc_rsn.expect("RSN element");
        assert_eq!(rsn[rsn.len() - 6..], [0, 0, 0x00, 0x0f, 0xac, 0x06]);
        assert_eq!(m2_kd.expect("message 2"), rsn);
    }

    /// `wifi status` `last_join=`: the steps a failed attempt completed.
    #[test]
    fn join_report_names_the_completed_steps() {
        let mut air = Air::default();
        let mut sta = WifiSta::new(STA);
        sta.set_channels(&[CH]);
        let mut ap = ap(Akm::Psk, false);
        assert!(sta.connect(&mut air, SSID, PASSWORD, 0));
        assert_eq!(steps_text(sta.status().last_join), "-");
        let mut t = 0u64;
        for _ in 0..1000 {
            // The AP never sends message 3.
            step(&mut sta, &mut air, &mut ap, t, &mut |f| {
                eapol_of(f).is_none()
            });
            t += 10;
            if sta.status().last_loss.is_some() {
                break;
            }
        }
        let st = sta.status();
        assert_eq!(st.last_loss, Some((Loss::NoMsg3, 0)));
        assert_eq!(steps_text(st.last_join), "scan,auth,assoc,m1,m2");
        let (sta, ..) = psk_connected(false, false);
        assert_eq!(
            steps_text(sta.status().last_join),
            "scan,auth,assoc,m1,m2,m3,m4,up"
        );
    }

    /// Capabilities the radio side does not implement are not claimed:
    /// no beamformee (VHT and HE), no +HTC-HE, no buffer status reports,
    /// no power save, no triggered beamforming feedback.  What rtw89
    /// advertises and the chip does by itself stays.
    #[test]
    fn capabilities_claim_only_what_the_radio_does() {
        use super::wifi_ht::*;
        // An AP that is an SU and MU beamformer.
        let ap_vht = VhtCap {
            cap: VHT_CAP_SU_BEAMFORMER_CAPABLE | VHT_CAP_MU_BEAMFORMER_CAPABLE | (3 << 16),
            rx_mcs: 0xfffa,
            tx_mcs: 0xfffa,
        };
        let v = vht_cap_body(Some(&ap_vht));
        let cap = u32::from_le_bytes([v[0], v[1], v[2], v[3]]);
        let bf = VHT_CAP_SU_BEAMFORMEE_CAPABLE
            | VHT_CAP_MU_BEAMFORMEE_CAPABLE
            | VHT_CAP_BEAMFORMEE_STS_MASK
            | VHT_CAP_SU_BEAMFORMER_CAPABLE
            | VHT_CAP_MU_BEAMFORMER_CAPABLE;
        assert_eq!(cap & bf, 0);
        assert_ne!(cap & VHT_CAP_RXLDPC, 0);
        assert_ne!(cap & VHT_CAP_RXSTBC_1, 0);
        for is_5g in [false, true] {
            let h = he_cap_body(is_5g, Bw::B20, false);
            let (mac, phy) = (&h[..6], &h[6..17]);
            assert_eq!(mac[0] & HE_MAC_CAP0_HTC_HE, 0);
            assert_eq!(mac[2] & HE_MAC_CAP2_BSR, 0);
            assert_eq!(mac[4] & HE_MAC_CAP4_OPS, 0);
            assert_eq!(mac[5] & HE_MAC_CAP5_HT_VHT_TRIG_FRAME_RX, 0);
            assert_eq!(phy[2] & HE_PHY_CAP2_NDP_4X_LTF_AND_3_2US, 0);
            assert_eq!((phy[4], phy[5]), (0, 0), "beamformee");
            assert_eq!(
                phy[6]
                    & (HE_PHY_CAP6_CODEBOOK_SIZE_42_SU
                        | HE_PHY_CAP6_CODEBOOK_SIZE_75_MU
                        | HE_PHY_CAP6_TRIG_SU_BEAMFORMING_FB),
                0
            );
            assert_eq!(phy[7] & HE_PHY_CAP7_MAX_NC_1, 0);
            assert_ne!(phy[1] & HE_PHY_CAP1_LDPC_CODING_IN_PAYLOAD, 0);
            assert_ne!(phy[2] & HE_PHY_CAP2_STBC_RX_UNDER_80MHZ, 0);
            assert_eq!(mac[1], HE_MAC_CAP1_TF_MAC_PAD_DUR_16US);
        }
    }

    /// Connection monitor: beacons stop but the AP still answers - the
    /// station asks it with a unicast probe request and stays connected.
    #[test]
    fn ap_is_probed_before_the_link_is_given_up() {
        let (mut sta, mut air, mut ap, mut t) = psk_connected(false, false);
        air.to_ap.clear();
        let start = t;
        let mut probes = 0u32;
        while t < start + 3 * BEACON_LOSS_MS {
            sta.tick(&mut air, t);
            while let Some(f) = air.to_ap.pop_front() {
                if is_mgmt(&f, wf::ST_PROBE_REQ) {
                    assert_eq!(f[4..10], BSSID, "to the AP alone");
                    probes += 1;
                    let r = ap.beacon(wf::ST_PROBE_RESP, STA);
                    feed(&mut sta, &mut air, &r, t);
                }
            }
            t += 10;
        }
        assert!(probes >= 2);
        assert_eq!(sta.state(), State::Connected);
        assert_eq!(sta.status().stats.beacon_losses, 0);
    }
}
