//! Adapter: the outbound TLS 1.3 client in QUIC mode as the handshake of a
//! `quic_conn::Connection` (RFC 9001).  Kept in its own module so the
//! kernel and the host interop test (`tests/quic_interop.rs`) share it.

use alloc::vec::Vec;

use super::quic_conn::{Handshake, Level};
use super::quic_packet::Suite;
use super::tls_client::{CipherSuite, QuicLevel, TlsClientSession, TlsClientState};

pub struct QuicTls(pub TlsClientSession);

impl QuicTls {
    /// A QUIC-mode TLS client for `host` carrying `transport_params`.
    pub fn new(host: &[u8], transport_params: Vec<u8>) -> Self {
        let mut s = TlsClientSession::new_quic(transport_params);
        s.set_server_name(host);
        Self(s)
    }
}

const fn level(l: Level) -> QuicLevel {
    match l {
        Level::Initial => QuicLevel::Initial,
        Level::Handshake => QuicLevel::Handshake,
        Level::OneRtt => QuicLevel::OneRtt,
    }
}

const fn suite(c: CipherSuite) -> Suite {
    match c {
        CipherSuite::Aes128Gcm => Suite::Aes128Gcm,
        CipherSuite::ChaCha20Poly1305 => Suite::ChaCha20Poly1305,
    }
}

impl Handshake for QuicTls {
    fn start(&mut self) {
        self.0.start_handshake();
    }
    fn feed(&mut self, l: Level, data: &[u8]) {
        self.0.quic_feed(level(l), data);
    }
    fn take_output(&mut self, l: Level) -> Vec<u8> {
        self.0.quic_take_output(level(l))
    }
    fn take_handshake_secrets(&mut self) -> Option<(Suite, [u8; 32], [u8; 32])> {
        let s = suite(self.0.quic_suite());
        self.0
            .quic_take_handshake_secrets()
            .map(|(c, sv)| (s, c, sv))
    }
    fn take_app_secrets(&mut self) -> Option<(Suite, [u8; 32], [u8; 32])> {
        let s = suite(self.0.quic_suite());
        self.0.quic_take_app_secrets().map(|(c, sv)| (s, c, sv))
    }
    fn peer_params(&self) -> Option<Vec<u8>> {
        self.0.quic_peer_params().map(<[u8]>::to_vec)
    }
    fn is_complete(&self) -> bool {
        self.0.state == TlsClientState::Established && self.0.handshake_ok
    }
    fn alert(&self) -> Option<u8> {
        self.0.quic_alert()
    }
}
