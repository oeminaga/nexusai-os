//! `ChaCha20` DRBG core for `kernel::rng` — pure, host-mountable (no `crate::`).
//!
//! Replaces the pre-2026-09-29 design (gap review security-crypto-trust-05)
//! in which `mix_entropy` XOR-ed LCG-spread 64-bit seeds into a key that
//! started from compile-time constants and was never rotated after output:
//!
//! * **Reseed** = SHA-256 extractor over (domain ‖ old key ‖ nonce ‖ counter
//!   ‖ len ‖ material); the nonce is a second SHA-256 of the new key.  Mixing
//!   can never lower the entropy already in the state.
//! * **Output** = `ChaCha20` (RFC 7539 block function, original 64-bit
//!   counter / 64-bit nonce layout — the same one fs.rs:289 uses).
//! * **Fast key erasure** (Bernstein, "Fast-key-erasure random-number
//!   generators", 2017): after every `fill` one extra block replaces the key,
//!   so a later state compromise cannot reconstruct earlier output.
//! * **Reseed interval** `RESEED_INTERVAL_BYTES` — rng/mod.rs re-reads the
//!   hardware source when `needs_reseed()`.
//!
//! Frameworks: NIST SP 800-90A §8.6 (reseed), SOC2 CC6.1, ISO 27001 A.8.24.

use sha2::{Digest, Sha256};
use zeroize::Zeroize;

/// Hardware reseed interval (bytes of output).
pub const RESEED_INTERVAL_BYTES: u64 = 1 << 20;

/// `ChaCha20` "expand 32-byte k" constant words.
const CHACHA20_CONST: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: ChaCha DRBG quarter-round.
#[allow(clippy::inline_always)]
#[inline(always)]
fn quarter_round(w: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    w[a] = w[a].wrapping_add(w[b]);
    w[d] ^= w[a];
    w[d] = w[d].rotate_left(16);
    w[c] = w[c].wrapping_add(w[d]);
    w[b] ^= w[c];
    w[b] = w[b].rotate_left(12);
    w[a] = w[a].wrapping_add(w[b]);
    w[d] ^= w[a];
    w[d] = w[d].rotate_left(8);
    w[c] = w[c].wrapping_add(w[d]);
    w[b] ^= w[c];
    w[b] = w[b].rotate_left(7);
}

/// One 512-bit `ChaCha20` block.  `key` = 8 LE words, `counter` → words
/// 12..13, `nonce` → words 14..15.  Semantics identical to the function
/// previously at rng/mod.rs:210 (moved here 2026-09-29).
pub fn chacha20_block(key: &[u32; 8], counter: u64, nonce: u64, out: &mut [u32; 16]) {
    let state = [
        CHACHA20_CONST[0],
        CHACHA20_CONST[1],
        CHACHA20_CONST[2],
        CHACHA20_CONST[3],
        key[0],
        key[1],
        key[2],
        key[3],
        key[4],
        key[5],
        key[6],
        key[7],
        (counter & 0xFFFF_FFFF) as u32,
        (counter >> 32) as u32,
        (nonce & 0xFFFF_FFFF) as u32,
        (nonce >> 32) as u32,
    ];
    let mut w = state;
    for _ in 0..10 {
        quarter_round(&mut w, 0, 4, 8, 12);
        quarter_round(&mut w, 1, 5, 9, 13);
        quarter_round(&mut w, 2, 6, 10, 14);
        quarter_round(&mut w, 3, 7, 11, 15);
        quarter_round(&mut w, 0, 5, 10, 15);
        quarter_round(&mut w, 1, 6, 11, 12);
        quarter_round(&mut w, 2, 7, 8, 13);
        quarter_round(&mut w, 3, 4, 9, 14);
    }
    for i in 0..16 {
        out[i] = w[i].wrapping_add(state[i]);
    }
}

/// DRBG state.  The kernel holds exactly one behind a `spin::Mutex`.
pub struct ChaChaDrbg {
    key: [u32; 8],
    nonce: u64,
    counter: u64,
    bytes_since_reseed: u64,
    reseeds: u64,
}

impl ChaChaDrbg {
    /// Unseeded state (all-zero key).  Callers must `reseed` before use;
    /// rng/mod.rs guarantees this via `init_entropy`.
    pub const fn new() -> Self {
        Self {
            key: [0; 8],
            nonce: 0,
            counter: 0,
            bytes_since_reseed: 0,
            reseeds: 0,
        }
    }

    /// Fold `material` into the state through SHA-256.
    pub fn reseed(&mut self, material: &[u8]) {
        let mut h = Sha256::new();
        h.update(b"nexusai-rng-reseed-v1");
        for w in &self.key {
            h.update(w.to_le_bytes());
        }
        h.update(self.nonce.to_le_bytes());
        h.update(self.counter.to_le_bytes());
        h.update((material.len() as u64).to_le_bytes());
        h.update(material);
        let mut digest = h.finalize();
        let mut k = [0u8; 32];
        k.copy_from_slice(&digest);
        digest.as_mut_slice().zeroize();
        for (i, w) in self.key.iter_mut().enumerate() {
            *w = u32::from_le_bytes([k[4 * i], k[4 * i + 1], k[4 * i + 2], k[4 * i + 3]]);
        }
        let mut hn = Sha256::new();
        hn.update(b"nexusai-rng-nonce-v1");
        hn.update(k);
        let n = hn.finalize();
        let mut nb = [0u8; 8];
        nb.copy_from_slice(&n[..8]);
        self.nonce = u64::from_le_bytes(nb);
        k.zeroize();
        self.counter = 0;
        self.bytes_since_reseed = 0;
        self.reseeds = self.reseeds.saturating_add(1);
    }

    /// Fill `out`, then rotate the key (fast key erasure).
    pub fn fill(&mut self, out: &mut [u8]) {
        let mut block = [0u32; 16];
        let mut bytes = [0u8; 64];
        for chunk in out.chunks_mut(64) {
            chacha20_block(&self.key, self.counter, self.nonce, &mut block);
            self.counter = self.counter.wrapping_add(1);
            for (i, w) in block.iter().enumerate() {
                bytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
            }
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
        chacha20_block(&self.key, self.counter, self.nonce, &mut block);
        self.counter = self.counter.wrapping_add(1);
        self.key.copy_from_slice(&block[..8]);
        block.zeroize();
        bytes.zeroize();
        self.bytes_since_reseed = self.bytes_since_reseed.saturating_add(out.len() as u64);
    }

    /// `true` once `RESEED_INTERVAL_BYTES` have been emitted since the last reseed.
    pub fn needs_reseed(&self) -> bool {
        self.bytes_since_reseed >= RESEED_INTERVAL_BYTES
    }

    /// Number of `reseed` calls so far (the initial seeding included).
    pub fn reseeds(&self) -> u64 {
        self.reseeds
    }

    /// Bytes emitted since the last reseed.
    pub fn bytes_since_reseed(&self) -> u64 {
        self.bytes_since_reseed
    }

    /// Test-only view of the key (fast-key-erasure test).
    #[cfg(test)]
    pub fn key_words(&self) -> [u32; 8] {
        self.key
    }
}
