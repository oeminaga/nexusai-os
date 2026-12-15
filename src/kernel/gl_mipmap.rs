//! Pure mip-chain helpers for the GLES stack (`gles2.rs`).
//!
//! Split into a dependency-free module so the host-side unit tests
//! (`tests/kernel_unit_tests.rs`) can exercise the box filter and the
//! level-layout math without dragging in the `VirGL` driver layer.

extern crate alloc;

use alloc::vec::Vec;

/// Round `v` up to a multiple of `a` (`GL_PACK/UNPACK_ALIGNMENT` math).
pub(crate) fn align_up(v: u32, a: u32) -> u32 {
    if a == 0 {
        return v;
    }
    v.div_ceil(a) * a
}

/// Full mip-chain level count: floor(log2(max(w, h))) + 1.
pub(crate) fn mip_chain_levels(w: u32, h: u32) -> u32 {
    let mut m = w.max(h);
    let mut n = 1;
    while m > 1 {
        m >>= 1;
        n += 1;
    }
    n
}

/// Dimensions and byte offset of every level in a tightly packed RGBA8 mip
/// chain: `(width, height, offset)` per level, level 0 first.
pub(crate) fn mip_chain_layout(w: u32, h: u32) -> Vec<(u32, u32, u32)> {
    let mut out = Vec::new();
    let (mut lw, mut lh, mut off) = (w, h, 0u32);
    loop {
        out.push((lw, lh, off));
        if lw == 1 && lh == 1 {
            break;
        }
        off += lw * lh * 4;
        lw = (lw / 2).max(1);
        lh = (lh / 2).max(1);
    }
    out
}

/// 2x2 box filter from one RGBA8 mip level to the next (edge-clamped).
pub(crate) fn box_filter_rgba8(src: &[u8], sw: u32, sh: u32, dst: &mut [u8], dw: u32, dh: u32) {
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
    for y in 0..dh {
        for x in 0..dw {
            let mut acc = [0u32; 4];
            for (ky, kx) in [(0usize, 0usize), (0, 1), (1, 0), (1, 1)] {
                let sx = (x * 2 + kx).min(sw - 1);
                let sy = (y * 2 + ky).min(sh - 1);
                let p = (sy * sw + sx) * 4;
                for ch in 0..4 {
                    acc[ch] += u32::from(src[p + ch]);
                }
            }
            let q = (y * dw + x) * 4;
            for ch in 0..4 {
                dst[q + ch] = ((acc[ch] + 2) / 4) as u8;
            }
        }
    }
}
