//! QUIC/HTTP3 client interop against an independent server (2026-11-16).
//!
//! Mounts the REAL `tls_client.rs` (QUIC mode), `quic_*.rs` and drives them
//! over a host UDP socket.  Runs only when `QUIC_INTEROP=<host:port>` names
//! a live HTTP/3 server (`make test-quic-interop` starts quic-go); otherwise
//! each test returns early, so the ordinary host-test run stays offline.

extern crate alloc;

mod drivers {
    pub mod uart {
        pub struct Uart;
        impl Uart {
            pub fn new() -> Self {
                Uart
            }
            pub fn write_line(&self, s: &str) {
                if std::env::var_os("QUIC_TRACE").is_some() {
                    eprintln!("uart: {s}");
                }
            }
        }
    }
}

mod kernel {
    pub use crate::{kernel_crypto_policy as crypto_policy, kernel_pqc_sig as pqc_sig};

    pub mod rng {
        /// Host entropy: the interop peer is real, so connection IDs and
        /// key shares must differ per run.
        pub fn getrandom(buf: &mut [u8]) {
            use std::io::Read;
            std::fs::File::open("/dev/urandom")
                .and_then(|mut f| f.read_exact(buf))
                .expect("/dev/urandom");
        }
    }
    pub mod logging {
        #[derive(Copy, Clone, Debug)]
        pub enum LogOutcome {
            Info,
            Success,
            Failure,
            Denied,
        }
        pub fn log_network(_t: u64, a: &str, b: &str, c: &str, o: LogOutcome, r: &str) {
            if std::env::var_os("QUIC_TRACE").is_some() {
                eprintln!("net: {a} {b} {c} {o:?} {r}");
            }
        }
        pub fn log_security(_t: u64, a: &str, b: &str, c: &str, o: LogOutcome, r: &str) {
            log_network(0, a, b, c, o, r);
        }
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
            // 2026-12-12: operator revocation list (mirrors
            // tests/tls_client_certverify.rs).
            #[allow(dead_code)]
            DenyRevoked,
        }
        pub const MAX_CHAIN_ENTRIES: usize = 9;
        /// The interop server's certificate is self-signed per run.
        pub fn verify_handshake_chain(_host: &str, _chain: &[&[u8]]) -> PinDecision {
            PinDecision::Allow
        }
    }
    pub mod ssh_crypto {
        pub use crate::ssh_hkdf::*;
    }
    pub mod x509_spki {
        pub use crate::x509_spki_real::*;
    }
    pub mod hpke {
        pub use crate::hpke_real::*;
    }
    pub mod ech {
        pub use crate::ech_real::*;
    }
    pub mod tls_pqc {
        pub use crate::tls_pqc_real::*;
    }
    pub mod tls_cv_verify {
        pub use crate::kernel_tls_cv_verify::*;
    }
    pub mod identity_material {
        pub use crate::kernel_identity_material::*;
    }
    /// tls_client.rs answers a TCP CertificateRequest from the device
    /// identity (Plan D Task 1, 2026-11-26).  QUIC never offers client
    /// auth, so no identity here.
    pub mod device_identity {
        pub fn scheme() -> Option<[u8; 2]> {
            None
        }
        pub fn with_served_cert<R>(_f: impl FnOnce(&[u8]) -> R) -> Option<R> {
            None
        }
        pub fn sign_client_cert_verify(_t: &[u8; 32]) -> Option<([u8; 2], Vec<u8>)> {
            None
        }
    }
}

/// The real HKDF the TLS key schedule uses (ssh_crypto.rs is not a leaf).
mod ssh_hkdf {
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
    ) -> Result<Vec<u8>, &'static str> {
        let hk = hkdf::Hkdf::<Sha256>::from_prk(prk).map_err(|_| "prk")?;
        let mut out = vec![0u8; length];
        hk.expand(info, &mut out).map_err(|_| "len")?;
        Ok(out)
    }
}

#[path = "../src/kernel/ech.rs"]
mod ech_real;
#[allow(dead_code)]
#[path = "../src/kernel/hpack_huffman.rs"]
mod hpack_huffman;
#[path = "../src/kernel/hpke.rs"]
mod hpke_real;
#[allow(dead_code)]
#[path = "../src/kernel/http3.rs"]
mod http3;
#[path = "../src/kernel/crypto_policy.rs"]
pub mod kernel_crypto_policy;
#[path = "../src/kernel/identity_material.rs"]
mod kernel_identity_material;
#[path = "../src/kernel/pqc_sig.rs"]
pub mod kernel_pqc_sig;
#[path = "../src/kernel/tls_cv_verify.rs"]
mod kernel_tls_cv_verify;
#[allow(dead_code)]
#[path = "../src/kernel/quic_conn.rs"]
mod quic_conn;
#[allow(dead_code)]
#[path = "../src/kernel/quic_frame.rs"]
mod quic_frame;
#[allow(dead_code)]
#[path = "../src/kernel/quic_packet.rs"]
mod quic_packet;
#[allow(dead_code)]
#[path = "../src/kernel/quic_tls.rs"]
mod quic_tls;
#[allow(dead_code)]
#[path = "../src/kernel/tls_client.rs"]
mod tls_client;
#[path = "../src/kernel/tls_pqc.rs"]
mod tls_pqc_real;
#[path = "../src/kernel/x509_spki.rs"]
mod x509_spki_real;

use std::net::UdpSocket;
use std::time::{Duration, Instant};

use quic_conn::{Config, Connection};
use quic_tls::QuicTls;

fn server() -> Option<String> {
    std::env::var("QUIC_INTEROP").ok()
}

struct Driver {
    sock: UdpSocket,
    conn: Connection<QuicTls>,
    t0: Instant,
    random: [u8; 16],
}

impl Driver {
    fn connect(addr: &str) -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.connect(addr).unwrap();
        let mut random = [0u8; 16];
        kernel::rng::getrandom(&mut random);
        let cfg = Config::default();
        let params = Connection::<QuicTls>::local_params(&cfg, &random).encode_client();
        let tls = QuicTls::new(b"localhost", params);
        Self {
            sock,
            conn: Connection::new(tls, cfg, random),
            t0: Instant::now(),
            random,
        }
    }

    fn now(&self) -> u64 {
        self.t0.elapsed().as_micros() as u64
    }

    /// Pump I/O until `done` or `limit` elapses.
    fn run(
        &mut self,
        limit: Duration,
        mut done: impl FnMut(&mut Connection<QuicTls>) -> bool,
    ) -> bool {
        let mut buf = [0u8; 2048];
        let end = Instant::now() + limit;
        while Instant::now() < end {
            let now = self.now();
            while let Some(d) = self.conn.poll_transmit(now) {
                assert!(d.len() <= 1200, "datagram {} > 1200", d.len());
                self.sock.send(&d).unwrap();
            }
            if done(&mut self.conn) {
                return true;
            }
            if self.conn.is_closed() {
                return false;
            }
            let wait = self
                .conn
                .next_timeout()
                .map_or(50_000, |t| t.saturating_sub(now))
                .clamp(1_000, 50_000);
            self.sock
                .set_read_timeout(Some(Duration::from_micros(wait)))
                .unwrap();
            match self.sock.recv(&mut buf) {
                Ok(n) => {
                    let now = self.now();
                    self.conn.recv_datagram(now, &buf[..n]);
                }
                Err(_) => {
                    let now = self.now();
                    self.conn.on_timeout(now);
                }
            }
        }
        false
    }
}

#[test]
fn handshake_completes_against_quic_go() {
    let Some(addr) = server() else {
        eprintln!("skip: QUIC_INTEROP not set");
        return;
    };
    let mut d = Driver::connect(&addr);
    let ok = d.run(Duration::from_secs(5), |c| c.is_established());
    assert!(ok, "handshake failed: {:?}", d.conn.error());
    d.conn.close(0x100); // H3_NO_ERROR
    d.run(Duration::from_millis(200), |c| c.is_closed());
}

/// Security review 2026-11-17: an off-path sender spoofing the server's
/// address could send a short-header packet that carries our DCID but is too
/// short for a header-protection sample; the key-phase probe sliced it
/// unchecked and panicked (a device reset under panic = "abort").  Every
/// truncation must be dropped and leave the connection usable.
#[test]
fn truncated_short_header_packets_are_dropped() {
    let Some(addr) = server() else {
        eprintln!("skip: QUIC_INTEROP not set");
        return;
    };
    let mut d = Driver::connect(&addr);
    assert!(d.run(Duration::from_secs(5), |c| c.is_established()));
    let dcid = d.random[8..16].to_vec(); // Connection::new's local CID
    for extra in 0..40 {
        let mut pkt = vec![0x40];
        pkt.extend_from_slice(&dcid);
        pkt.extend((0..extra).map(|i| i as u8));
        let now = d.now();
        d.conn.recv_datagram(now, &pkt);
    }
    assert!(
        !d.conn.is_closed(),
        "garbage closed the connection: {:?}",
        d.conn.error()
    );
    let ping = d.conn.open_bidi().is_some();
    assert!(ping, "connection unusable after garbage");
    d.conn.close(0x100);
    d.run(Duration::from_millis(200), |c| c.is_closed());
}

/// Board 2026-11-21: the idle timer started at time zero, and the kernel
/// feeds device uptime as `now` — every connection opened more than 30 s
/// after boot closed with `IdleTimeout` on its first empty poll, before the
/// server could answer.  No server needed: a late-epoch connection must
/// survive its first timeout call and still expire 30 s later.
#[test]
fn idle_timer_starts_at_first_activity_not_time_zero() {
    let mut random = [0u8; 16];
    kernel::rng::getrandom(&mut random);
    let cfg = Config::default();
    let params = Connection::<QuicTls>::local_params(&cfg, &random).encode_client();
    let mut conn = Connection::new(QuicTls::new(b"localhost", params), cfg, random);
    let t0: u64 = 3_600_000_000; // one hour of uptime
    while conn.poll_transmit(t0).is_some() {}
    conn.on_timeout(t0 + 1_000);
    assert!(!conn.is_closed(), "closed at once: {:?}", conn.error());
    assert!(conn.next_timeout().is_some_and(|t| t > t0));
    conn.on_timeout(t0 + 31_000_000);
    assert!(conn.is_closed(), "idle timeout never fired");
}

/// One HTTP/3 request on a fresh connection: (status, x-proto, body).
fn h3_request(addr: &str, method: &str, path: &str, body: &[u8]) -> (u16, Option<String>, Vec<u8>) {
    h3_request_lossy(addr, method, path, body, 0)
}

/// Same, dropping every `drop_every`-th datagram in BOTH directions after
/// the handshake (0 = no loss) to exercise loss detection and PTO.
fn h3_request_lossy(
    addr: &str,
    method: &str,
    path: &str,
    body: &[u8],
    drop_every: u32,
) -> (u16, Option<String>, Vec<u8>) {
    let mut d = Driver::connect(addr);
    assert!(
        d.run(Duration::from_secs(5), |c| c.is_established()),
        "handshake: {:?}",
        d.conn.error()
    );
    let Driver { sock, conn, t0, .. } = d;
    let mut h3 = http3::H3Client::new(conn);
    h3.pump();
    let id = h3
        .send_request(&http3::Request {
            method,
            authority: "localhost",
            path,
            headers: &[("user-agent", "nexusai-quic-interop")],
            body,
        })
        .expect("send_request");
    let mut got = Vec::new();
    let mut buf = [0u8; 2048];
    let mut tx_n = 0u32;
    let mut rx_n = 0u32;
    let drop = |n: &mut u32| {
        *n += 1;
        drop_every != 0 && *n % drop_every == 0
    };
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end && !h3.is_complete(id) {
        let now = t0.elapsed().as_micros() as u64;
        while let Some(dg) = h3.conn.poll_transmit(now) {
            if !drop(&mut tx_n) {
                sock.send(&dg).unwrap();
            }
        }
        assert!(
            h3.request_error(id).is_none(),
            "request error {:x?}",
            h3.request_error(id)
        );
        assert!(h3.error().is_none(), "h3 error {:x?}", h3.error());
        assert!(!h3.conn.is_closed(), "closed: {:?}", h3.conn.error());
        let wait = h3
            .conn
            .next_timeout()
            .map_or(50_000, |t| t.saturating_sub(now))
            .clamp(1_000, 50_000);
        sock.set_read_timeout(Some(Duration::from_micros(wait)))
            .unwrap();
        let now = t0.elapsed().as_micros() as u64;
        match sock.recv(&mut buf) {
            Ok(n) => {
                if !drop(&mut rx_n) {
                    h3.conn.recv_datagram(now, &buf[..n]);
                }
            }
            Err(_) => h3.conn.on_timeout(now),
        }
        h3.pump();
        got.extend_from_slice(&h3.take_body(id));
    }
    assert!(
        h3.is_complete(id),
        "response incomplete after 20 s ({} body bytes)",
        got.len()
    );
    got.extend_from_slice(&h3.take_body(id));
    let head = h3.response(id).cloned().unwrap();
    h3.close();
    let now = t0.elapsed().as_micros() as u64;
    if let Some(dg) = h3.conn.poll_transmit(now) {
        let _ = sock.send(&dg);
    }
    (head.status, head.header("x-proto").map(String::from), got)
}

#[test]
fn http3_get_hello() {
    let Some(addr) = server() else { return };
    let (status, proto, body) = h3_request(&addr, "GET", "/hello", b"");
    assert_eq!(status, 200);
    assert_eq!(proto.as_deref(), Some("HTTP/3.0"));
    assert_eq!(body, b"hello from quic-go GET /hello\n");
}

#[test]
fn http3_get_256k_body() {
    let Some(addr) = server() else { return };
    let (status, _, body) = h3_request(&addr, "GET", "/big", b"");
    assert_eq!(status, 200);
    assert_eq!(body.len(), 256 * 1024);
    assert!(body.chunks(16).all(|c| c == b"0123456789abcdef"));
}

#[test]
fn http3_post_echo() {
    let Some(addr) = server() else { return };
    let payload: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
    let (status, _, body) = h3_request(&addr, "POST", "/echo", &payload);
    assert_eq!(status, 200);
    assert_eq!(body, payload);
}

#[test]
fn http3_256k_with_7pct_loss_both_ways() {
    let Some(addr) = server() else { return };
    let (status, _, body) = h3_request_lossy(&addr, "GET", "/big", b"", 14);
    assert_eq!(status, 200);
    assert_eq!(body.len(), 256 * 1024);
    assert!(body.chunks(16).all(|c| c == b"0123456789abcdef"));
}

/// `QUIC_INTEROP_RETRY=<host:port>` names a server that forces Retry.
#[test]
fn http3_after_retry() {
    let Ok(addr) = std::env::var("QUIC_INTEROP_RETRY") else {
        return;
    };
    let (status, _, body) = h3_request(&addr, "GET", "/hello", b"");
    assert_eq!(status, 200);
    assert_eq!(body, b"hello from quic-go GET /hello\n");
}
