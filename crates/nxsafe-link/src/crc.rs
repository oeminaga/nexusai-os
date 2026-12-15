//! CRC-32C (Castagnoli): reflected, init `0xFFFF_FFFF`, xorout `0xFFFF_FFFF`.
//!
//! Chosen for the frame size: the largest frame is 648 bytes (5184 bits) and
//! CRC-32C keeps Hamming distance 6 up to 5243 bits (Koopman's tables; the
//! risk file must cite and re-verify this), so any 5 flipped bits in a frame
//! are detected.  The CRC is the random-fault detector; the frame tag
//! (`auth`) is the separate, keyed check against insertion and masquerade.
//!
//! Bitwise on purpose: no lookup table means no indexing, and at most 648
//! bytes per frame the cost is negligible on either processor.

const POLY_REFLECTED: u32 = 0x82F6_3B78;

/// Incremental CRC-32C, for inputs assembled from many pieces.
#[derive(Clone, Copy)]
pub struct Crc32c(u32);

impl Crc32c {
    pub fn new() -> Self {
        Crc32c(0xFFFF_FFFF)
    }

    pub fn update(&mut self, bytes: &[u8]) {
        let mut crc = self.0;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (POLY_REFLECTED & mask);
            }
        }
        self.0 = crc;
    }

    pub fn finish(self) -> u32 {
        !self.0
    }
}

impl Default for Crc32c {
    fn default() -> Self {
        Crc32c::new()
    }
}

/// CRC-32C over the concatenation of `parts`.
pub fn crc32c(parts: &[&[u8]]) -> u32 {
    let mut crc = Crc32c::new();
    for part in parts {
        crc.update(part);
    }
    crc.finish()
}
