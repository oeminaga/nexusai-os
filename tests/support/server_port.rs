//! Loopback ports for the OpenSSL `s_server` children of the interop tests
//! (`wifi_eap_tests.rs`, `tls_client_certverify.rs`).

use std::net::TcpListener;

/// A loopback port for one `s_server`, never handed out twice by this
/// process (2026-12-21).  Before, each test asked the system for a free port
/// and released it for OpenSSL to take: a parallel test could be given the
/// same one and talk to the wrong server ("range start index 11 out of range
/// for slice of length 0").  The range lies below the ports that Linux
/// (32768..) and macOS (49152..) give to outgoing connections.
pub fn server_port() -> u16 {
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
