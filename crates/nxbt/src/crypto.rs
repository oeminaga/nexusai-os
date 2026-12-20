//! The Security Manager's cryptographic toolbox (Core 5.3 Vol 3 Part H
//! 2.2): AES-CMAC (RFC 4493) over the caller's AES-128, and f4, f5, f6, g2
//! and ah on top of it.
//!
//! Every input and output here is MOST significant byte first, as the
//! specification writes it and as its sample data is given; the pairing
//! code reverses at the wire.

use crate::{Addr, Crypto};

fn dbl(b: &mut [u8; 16]) {
    let carry = b[0] & 0x80 != 0;
    for i in 0..16 {
        b[i] = (b[i] << 1) | if i < 15 { b[i + 1] >> 7 } else { 0 };
    }
    if carry {
        b[15] ^= 0x87;
    }
}

/// AES-CMAC of the concatenation of `parts`.
pub fn cmac(c: &mut dyn Crypto, key: &[u8; 16], parts: &[&[u8]]) -> [u8; 16] {
    let mut k1 = [0u8; 16];
    c.aes128(key, &mut k1);
    dbl(&mut k1);
    let mut k2 = k1;
    dbl(&mut k2);

    let total: usize = parts.iter().map(|p| p.len()).sum();
    let mut x = [0u8; 16];
    let mut blk = [0u8; 16];
    let mut fill = 0usize;
    let mut seen = 0usize;
    for p in parts {
        for &byte in p.iter() {
            // A full block is only processed once a further byte shows it
            // is not the last one.
            if fill == 16 {
                for i in 0..16 {
                    x[i] ^= blk[i];
                }
                c.aes128(key, &mut x);
                fill = 0;
            }
            blk[fill] = byte;
            fill += 1;
            seen += 1;
        }
    }
    debug_assert_eq!(seen, total);
    if total != 0 && fill == 16 {
        for i in 0..16 {
            x[i] ^= blk[i] ^ k1[i];
        }
    } else {
        blk[fill] = 0x80;
        for b in blk.iter_mut().skip(fill + 1) {
            *b = 0;
        }
        for i in 0..16 {
            x[i] ^= blk[i] ^ k2[i];
        }
    }
    c.aes128(key, &mut x);
    x
}

/// Confirm value: AES-CMAC_X(U || V || Z).
pub fn f4(c: &mut dyn Crypto, u: &[u8; 32], v: &[u8; 32], x: &[u8; 16], z: u8) -> [u8; 16] {
    cmac(c, x, &[u, v, &[z]])
}

/// The 7-byte address form of f5 / f6: type, then the address most
/// significant byte first.
pub fn addr7(a: &Addr) -> [u8; 7] {
    let d = a.display();
    [a.kind & 1, d[0], d[1], d[2], d[3], d[4], d[5]]
}

/// Key generation: returns (MacKey, LTK).
pub fn f5(
    c: &mut dyn Crypto,
    w: &[u8; 32],
    n1: &[u8; 16],
    n2: &[u8; 16],
    a1: &[u8; 7],
    a2: &[u8; 7],
) -> ([u8; 16], [u8; 16]) {
    const SALT: [u8; 16] = [
        0x6C, 0x88, 0x83, 0x91, 0xAA, 0xF5, 0xA5, 0x38, 0x60, 0x37, 0x0B, 0xDB, 0x5A, 0x60, 0x83,
        0xBE,
    ];
    let t = cmac(c, &SALT, &[w]);
    let mac = cmac(c, &t, &[&[0], b"btle", n1, n2, a1, a2, &[0x01, 0x00]]);
    let ltk = cmac(c, &t, &[&[1], b"btle", n1, n2, a1, a2, &[0x01, 0x00]]);
    (mac, ltk)
}

/// DHKey check value.
#[allow(clippy::too_many_arguments)]
pub fn f6(
    c: &mut dyn Crypto,
    w: &[u8; 16],
    n1: &[u8; 16],
    n2: &[u8; 16],
    r: &[u8; 16],
    iocap: &[u8; 3],
    a1: &[u8; 7],
    a2: &[u8; 7],
) -> [u8; 16] {
    cmac(c, w, &[n1, n2, r, iocap, a1, a2])
}

/// The six digits of Numeric Comparison.
pub fn g2(c: &mut dyn Crypto, u: &[u8; 32], v: &[u8; 32], x: &[u8; 16], y: &[u8; 16]) -> u32 {
    let m = cmac(c, x, &[u, v, y]);
    u32::from_be_bytes([m[12], m[13], m[14], m[15]]) % 1_000_000
}

/// Random address hash: the low 24 bits of e(k, 0^104 || r).
pub fn ah(c: &mut dyn Crypto, irk: &[u8; 16], prand: &[u8; 3]) -> [u8; 3] {
    let mut b = [0u8; 16];
    b[13..].copy_from_slice(prand);
    c.aes128(irk, &mut b);
    [b[13], b[14], b[15]]
}

/// Does the resolvable private address `a` belong to the holder of `irk`
/// (wire order, as stored in a [`crate::Bond`])?
pub fn irk_matches(c: &mut dyn Crypto, irk_wire: &[u8; 16], a: &Addr) -> bool {
    if !a.is_resolvable() || irk_wire.iter().all(|&b| b == 0) {
        return false;
    }
    let d = a.display(); // prand = top 3 bytes, hash = low 3
    let h = ah(c, &crate::rev(*irk_wire), &[d[0], d[1], d[2]]);
    // Not secret-dependent beyond the public address: plain compare.
    h == [d[3], d[4], d[5]]
}

/// Compare two 16-byte values without an early exit.
pub fn ct_eq(a: &[u8; 16], b: &[u8; 16]) -> bool {
    let mut d = 0u8;
    for i in 0..16 {
        d |= a[i] ^ b[i];
    }
    d == 0
}
