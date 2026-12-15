//! Shared test support: a `Platform` backed by the RustCrypto reference
//! implementations (dev-dependencies only).
#![allow(dead_code)]

use hmac::{Hmac, Mac};
use nxsafe_link::auth::Platform;
use sha2::Sha256;

#[derive(Clone)]
pub struct TestPlatform {
    pub next_nonce: [u8; 16],
}

impl Platform for TestPlatform {
    fn hmac_sha256(&self, key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
        for part in parts {
            mac.update(part);
        }
        mac.finalize().into_bytes().into()
    }

    /// Returns `next_nonce`, then bumps its first byte so every call differs.
    fn nonce(&mut self) -> [u8; 16] {
        let nonce = self.next_nonce;
        self.next_nonce[0] = self.next_nonce[0].wrapping_add(1);
        nonce
    }
}
