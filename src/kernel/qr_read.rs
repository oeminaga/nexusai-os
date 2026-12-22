//! QR Code READER (2026-11-30, ISO/IEC 18004): module-grid decoder for every
//! version 1..40 and all four error-correction levels, plus the locator that
//! finds a symbol in a camera frame.  Pure leaf — `core` + `alloc` only.
//!
//! Why: "we need code reader" after the 1-D scanner (`barcode_scan.rs`)
//! could not read the QR codes that check-in passes and phones show.
//!
//! Pipeline (the standard one, nothing exotic):
//! 1. binarise against a horizontal local mean into a packed bit plane;
//! 2. find finder patterns (1:1:3:1:1) along rows, confirm down the column
//!    and back across the row, cluster the hits;
//! 3. choose three finders that form a right isosceles triangle, order them
//!    top-left / top-right / bottom-left (this handles any ROTATION; a
//!    mirrored symbol is not read);
//! 4. sample the module grid with the affine map the three centres define
//!    (no perspective: a symbol held reasonably square to the camera; the
//!    module-size estimate is tried at the nearest valid size and +-4);
//! 5. decode the grid: BCH format information (both copies), unmask, undo
//!    the block interleave, Reed-Solomon correct each block, parse segments.
//!
//! Not supported, and each is a clean `None`: Kanji and FNC1 / structured-
//! append segments, a light-on-dark (inverted) symbol, a heavily tilted or
//! curved one, micro QR.  A decode never returns text the error correction
//! did not verify.
//!
//! Output is bytes exactly as encoded (UTF-8 for nearly everything).  Control
//! bytes (< 0x20, 0x7F) are refused: callers store and print this text, and a
//! forged code must not be able to split or forge a line-based record.

use alloc::vec;
use alloc::vec::Vec;

/// Largest decoded payload returned.
pub const MAX_TEXT: usize = 3000;
/// Finder confirmations (column + row walks) per frame.
const MAX_CONFIRMS: usize = 4000;
/// Finder candidates kept per frame.
const MAX_CANDIDATES: usize = 64;
/// Largest frame (pixels) the locator accepts; bounds time and memory.
pub const MAX_PIXELS: usize = 4_000_000;

// ---- error-correction tables (index = version 1..=40) -----------------------

// Level order everywhere: L, M, Q, H.
const ECC_PER_BLOCK: [[u8; 41]; 4] = [
    [
        0, 7, 10, 15, 20, 26, 18, 20, 24, 30, 18, 20, 24, 26, 30, 22, 24, 28, 30, 28, 28, 28, 28,
        30, 30, 26, 28, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30,
    ],
    [
        0, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26, 26, 28,
        28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28,
    ],
    [
        0, 13, 22, 18, 26, 18, 24, 18, 22, 20, 24, 28, 26, 24, 20, 30, 24, 28, 28, 26, 30, 28, 30,
        30, 30, 30, 28, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30,
    ],
    [
        0, 17, 28, 22, 16, 22, 28, 26, 26, 24, 28, 24, 28, 22, 24, 24, 30, 28, 28, 26, 28, 30, 24,
        30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30,
    ],
];
const BLOCKS: [[u8; 41]; 4] = [
    [
        0, 1, 1, 1, 1, 1, 2, 2, 2, 2, 4, 4, 4, 4, 4, 6, 6, 6, 6, 7, 8, 8, 9, 9, 10, 12, 12, 12, 13,
        14, 15, 16, 17, 18, 19, 19, 20, 21, 22, 24, 25,
    ],
    [
        0, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16, 17, 17, 18, 20, 21,
        23, 25, 26, 28, 29, 31, 33, 35, 37, 38, 40, 43, 45, 47, 49,
    ],
    [
        0, 1, 1, 2, 2, 4, 4, 6, 6, 8, 8, 8, 10, 12, 16, 12, 17, 16, 18, 21, 20, 23, 23, 25, 27, 29,
        34, 34, 35, 38, 40, 43, 45, 48, 51, 53, 56, 59, 62, 65, 68,
    ],
    [
        0, 1, 1, 2, 4, 4, 4, 5, 6, 8, 8, 11, 11, 16, 16, 18, 16, 19, 21, 25, 25, 25, 34, 30, 32,
        35, 37, 40, 42, 45, 48, 51, 54, 57, 60, 63, 66, 70, 74, 77, 81,
    ],
];
/// Format-information bits of each level, in L, M, Q, H order.
const LEVEL_BITS: [u32; 4] = [1, 0, 3, 2];

// ---- GF(256) / Reed-Solomon (poly 0x11D, roots a^0..) -----------------------

struct Gf {
    exp: [u8; 512],
    log: [u8; 256],
}

impl Gf {
    fn new() -> Gf {
        let mut exp = [0u8; 512];
        let mut log = [0u8; 256];
        let mut x: u16 = 1;
        for i in 0..255 {
            exp[i] = x as u8;
            log[x as usize] = i as u8;
            x <<= 1;
            if x & 0x100 != 0 {
                x ^= 0x11D;
            }
        }
        for i in 255..512 {
            exp[i] = exp[i - 255];
        }
        Gf { exp, log }
    }

    fn mul(&self, a: u8, b: u8) -> u8 {
        if a == 0 || b == 0 {
            0
        } else {
            self.exp[usize::from(self.log[a as usize]) + usize::from(self.log[b as usize])]
        }
    }

    fn div(&self, a: u8, b: u8) -> u8 {
        if a == 0 || b == 0 {
            0
        } else {
            self.exp[usize::from(self.log[a as usize]) + 255 - usize::from(self.log[b as usize])]
        }
    }
}

/// Correct `block` (data then `nsym` check bytes) in place.  False when the
/// damage exceeds what the code can repair or the repair does not verify.
fn rs_correct(gf: &Gf, block: &mut [u8], nsym: usize) -> bool {
    let n = block.len();
    let syndromes = |blk: &[u8]| -> Vec<u8> {
        (0..nsym)
            .map(|j| {
                let root = gf.exp[j];
                blk.iter().fold(0u8, |s, &b| gf.mul(s, root) ^ b)
            })
            .collect()
    };
    let s = syndromes(block);
    if s.iter().all(|&v| v == 0) {
        return true;
    }
    // Berlekamp-Massey.
    let mut c: Vec<u8> = vec![1];
    let mut b: Vec<u8> = vec![1];
    let (mut l, mut m, mut bb) = (0usize, 1usize, 1u8);
    for i in 0..nsym {
        let mut d = s[i];
        for k in 1..=l {
            if k < c.len() {
                d ^= gf.mul(c[k], s[i - k]);
            }
        }
        if d == 0 {
            m += 1;
            continue;
        }
        let t = c.clone();
        let coef = gf.div(d, bb);
        if c.len() < b.len() + m {
            c.resize(b.len() + m, 0);
        }
        for (k, &bv) in b.iter().enumerate() {
            c[k + m] ^= gf.mul(coef, bv);
        }
        if 2 * l <= i {
            l = i + 1 - l;
            b = t;
            bb = d;
            m = 1;
        } else {
            m += 1;
        }
    }
    c.truncate(l + 1);
    if l == 0 || 2 * l > nsym {
        return false;
    }
    // Error positions: roots of the locator at a^-i for position power i.
    let poly_at = |poly: &[u8], x: u8| poly.iter().rev().fold(0u8, |acc, &co| gf.mul(acc, x) ^ co);
    let mut found: Vec<usize> = Vec::new();
    for i in 0..n {
        let xinv = gf.exp[(255 - i % 255) % 255];
        if poly_at(&c, xinv) == 0 {
            found.push(i);
        }
    }
    if found.len() != l {
        return false;
    }
    // Error evaluator Omega = S(x) * Lambda(x) mod x^nsym.
    let mut omega = vec![0u8; nsym];
    for (t, o) in omega.iter_mut().enumerate() {
        for i in 0..=t.min(c.len() - 1) {
            *o ^= gf.mul(c[i], s[t - i]);
        }
    }
    // Formal derivative of Lambda: odd-degree terms only.
    let deriv: Vec<u8> = (1..c.len())
        .map(|j| if j % 2 == 1 { c[j] } else { 0 })
        .collect();
    for &pos in &found {
        let x = gf.exp[pos % 255];
        let xinv = gf.exp[(255 - pos % 255) % 255];
        let denom = poly_at(&deriv, xinv);
        if denom == 0 {
            return false;
        }
        let mag = gf.mul(x, gf.div(poly_at(&omega, xinv), denom));
        block[n - 1 - pos] ^= mag;
    }
    syndromes(block).iter().all(|&v| v == 0)
}

// ---- grid decode ------------------------------------------------------------

fn format_code(level_bits: u32, mask: u32) -> u32 {
    let data = (level_bits << 3) | mask;
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    ((data << 10) | rem) ^ 0x5412
}

/// (level index, mask) from the 15 raw format bits, tolerating 3 bit errors.
fn read_format(raw: u32) -> Option<(usize, u32)> {
    let mut best: Option<(u32, usize, u32)> = None;
    for (li, &lb) in LEVEL_BITS.iter().enumerate() {
        for mask in 0..8 {
            let dist = (format_code(lb, mask) ^ raw).count_ones();
            if best.is_none_or(|(d, _, _)| dist < d) {
                best = Some((dist, li, mask));
            }
        }
    }
    best.filter(|&(d, _, _)| d <= 3).map(|(_, l, m)| (l, m))
}

fn alignment_positions(ver: usize) -> Vec<usize> {
    if ver == 1 {
        return Vec::new();
    }
    let n = ver / 7 + 2;
    let size = ver * 4 + 17;
    let step = if ver == 32 {
        26
    } else {
        (ver * 4 + n * 2 + 1) / (n * 2 - 2) * 2
    };
    let mut tail = Vec::new();
    let mut pos = size - 7;
    while tail.len() + 1 < n {
        tail.push(pos);
        pos -= step;
    }
    tail.reverse();
    let mut v = vec![6];
    v.extend(tail);
    v
}

/// True for modules that are not data: finders + separators + format areas,
/// timing, alignment, version information, the dark module.
fn function_mask(ver: usize) -> Vec<bool> {
    let size = ver * 4 + 17;
    let mut f = vec![false; size * size];
    for y in 0..size {
        for x in 0..size {
            let corner =
                (x <= 8 && y <= 8) || (x >= size - 8 && y <= 8) || (x <= 8 && y >= size - 8);
            if corner || x == 6 || y == 6 {
                f[y * size + x] = true;
            }
        }
    }
    let al = alignment_positions(ver);
    let last = al.len().saturating_sub(1);
    for (i, &ay) in al.iter().enumerate() {
        for (j, &ax) in al.iter().enumerate() {
            if (i == 0 && j == 0) || (i == 0 && j == last) || (i == last && j == 0) {
                continue;
            }
            for dy in 0..5 {
                for dx in 0..5 {
                    f[(ay + dy - 2) * size + ax + dx - 2] = true;
                }
            }
        }
    }
    if ver >= 7 {
        for i in 0..6 {
            for j in 0..3 {
                f[i * size + size - 11 + j] = true;
                f[(size - 11 + j) * size + i] = true;
            }
        }
    }
    f
}

fn mask_bit(mask: u32, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y).is_multiple_of(2),
        1 => y.is_multiple_of(2),
        2 => x.is_multiple_of(3),
        3 => (x + y).is_multiple_of(3),
        4 => (x / 3 + y / 2).is_multiple_of(2),
        5 => x * y % 2 + x * y % 3 == 0,
        6 => (x * y % 2 + x * y % 3).is_multiple_of(2),
        _ => ((x + y) % 2 + x * y % 3).is_multiple_of(2),
    }
}

/// Decode a `size` x `size` module grid (`get(x, y)` = dark).  `None` when
/// the format information, error correction or segment parse fails.
pub fn decode_grid(size: usize, get: &dyn Fn(usize, usize) -> bool) -> Option<Vec<u8>> {
    if !(21..=177).contains(&size) || size % 4 != 1 {
        return None;
    }
    let ver = (size - 17) / 4;
    let bit = |x: usize, y: usize| u32::from(get(x, y));
    // Format copy 1 (around the top-left finder) and copy 2.
    let mut c1 = 0u32;
    for i in 0..=5 {
        c1 |= bit(8, i) << i;
    }
    c1 |= bit(8, 7) << 6;
    c1 |= bit(8, 8) << 7;
    c1 |= bit(7, 8) << 8;
    for i in 9..15 {
        c1 |= bit(14 - i, 8) << i;
    }
    let mut c2 = 0u32;
    for i in 0..8 {
        c2 |= bit(size - 1 - i, 8) << i;
    }
    for i in 8..15 {
        c2 |= bit(8, size - 15 + i) << i;
    }
    let (level, mask) = read_format(c1).or_else(|| read_format(c2))?;
    // Data bits, zigzag from the bottom right, unmasked.
    let func = function_mask(ver);
    let mut bits: Vec<bool> = Vec::new();
    let mut right = size as isize - 1;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        for vert in 0..size {
            for j in 0..2 {
                let x = (right - j) as usize;
                let upward = (right + 1) & 2 == 0;
                let y = if upward { size - 1 - vert } else { vert };
                if !func[y * size + x] {
                    bits.push(get(x, y) ^ mask_bit(mask, x, y));
                }
            }
        }
        right -= 2;
    }
    let total = bits.len() / 8;
    let nb = usize::from(BLOCKS[level][ver]);
    let ec = usize::from(ECC_PER_BLOCK[level][ver]);
    if nb == 0 || total < nb * (ec + 1) {
        return None;
    }
    let cw: Vec<u8> = bits
        .chunks_exact(8)
        .map(|c| c.iter().fold(0u8, |a, &b| (a << 1) | u8::from(b)))
        .collect();
    // Undo the interleave.
    let short_len = total / nb;
    let num_short = nb - total % nb;
    let mut blocks: Vec<Vec<u8>> = vec![Vec::new(); nb];
    let mut idx = 0;
    for i in 0..=(short_len - ec) {
        for (j, blk) in blocks.iter_mut().enumerate() {
            if i == short_len - ec && j < num_short {
                continue;
            }
            blk.push(cw[idx]);
            idx += 1;
        }
    }
    for _ in 0..ec {
        for blk in blocks.iter_mut() {
            blk.push(cw[idx]);
            idx += 1;
        }
    }
    let gf = Gf::new();
    let mut data: Vec<u8> = Vec::new();
    for blk in blocks.iter_mut() {
        if !rs_correct(&gf, blk, ec) {
            return None;
        }
        let dl = blk.len() - ec;
        data.extend_from_slice(&blk[..dl]);
    }
    parse_segments(&data, ver)
}

const ALNUM: &[u8; 45] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";

struct BitReader<'a> {
    d: &'a [u8],
    pos: usize,
}

impl BitReader<'_> {
    fn left(&self) -> usize {
        self.d.len() * 8 - self.pos
    }
    fn take(&mut self, n: usize) -> Option<u32> {
        if n > self.left() {
            return None;
        }
        let mut v = 0u32;
        for _ in 0..n {
            let b = (self.d[self.pos >> 3] >> (7 - (self.pos & 7))) & 1;
            v = (v << 1) | u32::from(b);
            self.pos += 1;
        }
        Some(v)
    }
}

fn parse_segments(data: &[u8], ver: usize) -> Option<Vec<u8>> {
    let class = if ver <= 9 {
        0
    } else if ver <= 26 {
        1
    } else {
        2
    };
    let mut r = BitReader { d: data, pos: 0 };
    let mut out: Vec<u8> = Vec::new();
    loop {
        if r.left() < 4 {
            break;
        }
        match r.take(4)? {
            0 => break,
            1 => {
                let mut n = r.take([10, 12, 14][class])? as usize;
                while n > 0 {
                    let (k, bits) = if n >= 3 {
                        (3, 10)
                    } else if n == 2 {
                        (2, 7)
                    } else {
                        (1, 4)
                    };
                    let v = r.take(bits)?;
                    let digits = match k {
                        3 => [v / 100, v / 10 % 10, v % 10],
                        2 => [v / 10, v % 10, 10],
                        _ => [v, 10, 10],
                    };
                    if digits.iter().take(k).any(|&d| d > 9) {
                        return None;
                    }
                    for &d in digits.iter().take(k) {
                        out.push(b'0' + d as u8);
                    }
                    n -= k;
                }
            }
            2 => {
                let mut n = r.take([9, 11, 13][class])? as usize;
                while n >= 2 {
                    let v = r.take(11)? as usize;
                    if v / 45 > 44 {
                        return None;
                    }
                    out.push(ALNUM[v / 45]);
                    out.push(ALNUM[v % 45]);
                    n -= 2;
                }
                if n == 1 {
                    let v = r.take(6)? as usize;
                    if v > 44 {
                        return None;
                    }
                    out.push(ALNUM[v]);
                }
            }
            4 => {
                let n = r.take([8, 16, 16][class])? as usize;
                for _ in 0..n {
                    out.push(r.take(8)? as u8);
                }
            }
            7 => {
                // ECI designator: read and ignore (UTF-8 / Latin-1 pass through).
                let first = r.take(8)?;
                if first & 0x80 != 0 {
                    r.take(8)?;
                    if first & 0x40 != 0 {
                        r.take(8)?;
                    }
                }
            }
            _ => return None,
        }
        if out.len() > MAX_TEXT {
            return None;
        }
    }
    (!out.is_empty() && out.iter().all(|&c| c >= 0x20 && c != 0x7F)).then_some(out)
}

// ---- locating a symbol in a frame -------------------------------------------

/// Packed 1-bit plane, 1 = dark.
struct Bin {
    w: usize,
    h: usize,
    stride: usize,
    bits: Vec<u8>,
}

impl Bin {
    fn dark(&self, x: usize, y: usize) -> bool {
        x < self.w && y < self.h && self.bits[y * self.stride + (x >> 3)] & (0x80 >> (x & 7)) != 0
    }
}

fn binarise(w: usize, h: usize, mut fill: impl FnMut(usize, &mut Vec<u8>)) -> Bin {
    let stride = w.div_ceil(8);
    let mut bin = Bin {
        w,
        h,
        stride,
        bits: vec![0u8; stride * h],
    };
    let win = (w / 8).max(15) | 1;
    let mut row: Vec<u8> = Vec::with_capacity(w);
    let mut pre: Vec<u32> = vec![0; w + 1];
    for y in 0..h {
        row.clear();
        fill(y, &mut row);
        for (x, &v) in row.iter().enumerate() {
            pre[x + 1] = pre[x] + u32::from(v);
        }
        // A solid dark area wider than the window has local mean == value and
        // would read light (a big finder ring); the row's own darkest quarter
        // is dark regardless.  Skipped on a flat row (nothing to separate).
        let (lo, hi) = row
            .iter()
            .fold((255u8, 0u8), |(l, h), &v| (l.min(v), h.max(v)));
        let floor = if hi.saturating_sub(lo) >= 60 {
            u32::from(lo) + u32::from(hi - lo) / 4
        } else {
            0
        };
        for (x, &v) in row.iter().enumerate() {
            let a = x.saturating_sub(win / 2);
            let b = (x + win / 2 + 1).min(w);
            let mean = (pre[b] - pre[a]) / (b - a) as u32;
            if u32::from(v) * 100 < mean * 90 || u32::from(v) < floor {
                bin.bits[y * stride + (x >> 3)] |= 0x80 >> (x & 7);
            }
        }
    }
    bin
}

#[derive(Clone, Copy)]
struct Finder {
    x: f32,
    y: f32,
    m: f32,
    n: u32,
}

fn ratio_ok(runs: &[usize; 5]) -> Option<f32> {
    let t: usize = runs.iter().sum();
    let m = t as f32 / 7.0;
    if m < 1.0 {
        return None;
    }
    let near = |r: usize, k: f32| (r as f32 - k * m).abs() < k * m * 0.5 + 0.5;
    (near(runs[0], 1.0)
        && near(runs[1], 1.0)
        && near(runs[2], 3.0)
        && near(runs[3], 1.0)
        && near(runs[4], 1.0))
    .then_some(m)
}

/// Run lengths (dark, light, dark, light, dark = 1:1:3:1:1) through (x, y)
/// along (dx, dy); `None` if the centre is not dark or a run is cut off.
fn cross_runs(
    b: &Bin,
    x: usize,
    y: usize,
    dx: isize,
    dy: isize,
    limit: isize,
) -> Option<([usize; 5], isize)> {
    let at = |t: isize| -> bool {
        let (px, py) = (x as isize + dx * t, y as isize + dy * t);
        px >= 0 && py >= 0 && b.dark(px as usize, py as usize)
    };
    if !at(0) {
        return None;
    }
    let mut runs = [0usize; 5];
    // Centre run.
    let (mut lo, mut hi) = (0isize, 0isize);
    while lo > -limit && at(lo - 1) {
        lo -= 1;
    }
    while hi < limit && at(hi + 1) {
        hi += 1;
    }
    runs[2] = (hi - lo + 1) as usize;
    // Outwards: light then dark, both sides.
    let walk = |start: isize, step: isize, want_dark: bool| -> Option<(usize, isize)> {
        let mut t = start;
        let mut n = 0usize;
        while at(t) == want_dark {
            n += 1;
            t += step;
            if t.abs() > limit {
                return None;
            }
        }
        (n > 0).then_some((n, t))
    };
    let (l1, t1) = walk(lo - 1, -1, false)?;
    let (l2, _) = walk(t1, -1, true)?;
    let (r1, t2) = walk(hi + 1, 1, false)?;
    let (r2, _) = walk(t2, 1, true)?;
    runs[1] = l1;
    runs[0] = l2;
    runs[3] = r1;
    runs[4] = r2;
    let centre = (lo + hi) / 2;
    Some((runs, centre))
}

fn find_finders(b: &Bin) -> Vec<Finder> {
    let mut out: Vec<Finder> = Vec::new();
    let mut runs: Vec<(usize, usize, bool)> = Vec::new();
    // Work bound (a checkerboard frame matches 1:1:3:1:1 everywhere): at most
    // this many column/row confirmations per frame, and a short candidate list.
    let mut budget = MAX_CONFIRMS;
    'rows: for y in 0..b.h {
        runs.clear();
        let mut x = 0;
        while x < b.w {
            let d = b.dark(x, y);
            let s = x;
            while x < b.w && b.dark(x, y) == d {
                x += 1;
            }
            runs.push((s, x - s, d));
        }
        for i in 0..runs.len().saturating_sub(4) {
            if !runs[i].2 {
                continue;
            }
            let r = [
                runs[i].1,
                runs[i + 1].1,
                runs[i + 2].1,
                runs[i + 3].1,
                runs[i + 4].1,
            ];
            if ratio_ok(&r).is_none() {
                continue;
            }
            let cx = runs[i + 2].0 + runs[i + 2].1 / 2;
            // A finder is 7 modules; any walk past twice that is not one.
            let reach = 2 * r.iter().sum::<usize>() as isize;
            if budget == 0 {
                break 'rows;
            }
            budget -= 1;
            // Confirm down the column, then back across the row.
            let Some((vr, vc)) = cross_runs(b, cx, y, 0, 1, reach) else {
                continue;
            };
            let Some(mv) = ratio_ok(&vr) else { continue };
            let cy = (y as isize + vc) as usize;
            let Some((hr, hc)) = cross_runs(b, cx, cy, 1, 0, reach) else {
                continue;
            };
            let Some(mh) = ratio_ok(&hr) else { continue };
            let fx = cx as f32 + hc as f32;
            let m = (mv + mh) / 2.0;
            let mut merged = false;
            for f in out.iter_mut() {
                if (f.x - fx).abs() < 2.0 * m && (f.y - cy as f32).abs() < 2.0 * m {
                    let n = f.n as f32;
                    f.x = (f.x * n + fx) / (n + 1.0);
                    f.y = (f.y * n + cy as f32) / (n + 1.0);
                    f.m = (f.m * n + m) / (n + 1.0);
                    f.n += 1;
                    merged = true;
                    break;
                }
            }
            if !merged && out.len() < MAX_CANDIDATES {
                out.push(Finder {
                    x: fx,
                    y: cy as f32,
                    m,
                    n: 1,
                });
            }
        }
    }
    out.sort_by(|a, c| c.n.cmp(&a.n));
    out.truncate(10);
    out
}

fn dist(a: &Finder, b: &Finder) -> f32 {
    let (dx, dy) = (a.x - b.x, a.y - b.y);
    // No libm in no_std: integer-free Newton sqrt.
    sqrt(dx * dx + dy * dy)
}

fn sqrt(v: f32) -> f32 {
    if v <= 0.0 {
        return 0.0;
    }
    let mut x = v;
    for _ in 0..24 {
        x = 0.5 * (x + v / x);
    }
    x
}

fn round(v: f32) -> isize {
    if v >= 0.0 {
        (v + 0.5) as isize
    } else {
        -((-v + 0.5) as isize)
    }
}

/// Sample the grid for a finder triple and try to decode it.
fn try_triple(b: &Bin, tl: &Finder, tr: &Finder, bl: &Finder) -> Option<Vec<u8>> {
    let m = (tl.m + tr.m + bl.m) / 3.0;
    let d = (dist(tl, tr) + dist(tl, bl)) / 2.0;
    let est = d / m + 7.0;
    let nearest = (round((est - 17.0) / 4.0).clamp(1, 40) * 4 + 17) as usize;
    for size in [nearest, nearest + 4, nearest.saturating_sub(4)] {
        if !(21..=177).contains(&size) {
            continue;
        }
        let span = (size - 7) as f32;
        let (ax, ay) = ((tr.x - tl.x) / span, (tr.y - tl.y) / span);
        let (bx, by) = ((bl.x - tl.x) / span, (bl.y - tl.y) / span);
        let sample = |i: usize, j: usize| -> bool {
            let (u, v) = (i as f32 + 0.5 - 3.5, j as f32 + 0.5 - 3.5);
            let (cx, cy) = (tl.x + u * ax + v * bx, tl.y + u * ay + v * by);
            let pts = [
                (cx, cy),
                (cx + 0.3 * ax, cy + 0.3 * ay),
                (cx - 0.3 * ax, cy - 0.3 * ay),
                (cx + 0.3 * bx, cy + 0.3 * by),
                (cx - 0.3 * bx, cy - 0.3 * by),
            ];
            let dark = pts
                .iter()
                .filter(|&&(px, py)| {
                    px >= 0.0 && py >= 0.0 && b.dark(round(px) as usize, round(py) as usize)
                })
                .count();
            dark >= 3
        };
        if let Some(t) = decode_grid(size, &sample) {
            return Some(t);
        }
    }
    None
}

/// Find and decode one QR code in a frame; `fill(y, row)` supplies luma.
pub fn scan_frame(w: usize, h: usize, fill: impl FnMut(usize, &mut Vec<u8>)) -> Option<Vec<u8>> {
    if w < 21 || h < 21 || w * h > MAX_PIXELS {
        return None;
    }
    let bin = binarise(w, h, fill);
    let f = find_finders(&bin);
    if f.len() < 3 {
        return None;
    }
    for i in 0..f.len() {
        for j in i + 1..f.len() {
            for k in j + 1..f.len() {
                let t = [f[i], f[j], f[k]];
                // The corner is the vertex opposite the longest side.
                let d = [dist(&t[1], &t[2]), dist(&t[0], &t[2]), dist(&t[0], &t[1])];
                let (mut c, mut longest) = (0, d[0]);
                for (idx, &dv) in d.iter().enumerate() {
                    if dv > longest {
                        c = idx;
                        longest = dv;
                    }
                }
                let (p, a, q) = (t[c], t[(c + 1) % 3], t[(c + 2) % 3]);
                let (da, dq) = (dist(&p, &a), dist(&p, &q));
                // Right isosceles, module sizes alike.
                if da < 1.0 || dq < 1.0 || (da / dq) > 1.35 || (dq / da) > 1.35 {
                    continue;
                }
                let (mx, mn) = (a.m.max(q.m).max(p.m), a.m.min(q.m).min(p.m));
                if mx > mn * 1.6 {
                    continue;
                }
                let cross = (a.x - p.x) * (q.y - p.y) - (a.y - p.y) * (q.x - p.x);
                let (tr, bl) = if cross > 0.0 { (a, q) } else { (q, a) };
                if let Some(text) = try_triple(&bin, &p, &tr, &bl) {
                    return Some(text);
                }
            }
        }
    }
    None
}
