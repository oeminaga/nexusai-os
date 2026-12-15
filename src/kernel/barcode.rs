//! Barcode encoders (2026-11-03): QR Code (ISO/IEC 18004), Code 128
//! (ISO/IEC 15417), EAN-13 / UPC-A (ISO/IEC 15420) and Data Matrix ECC 200
//! (ISO/IEC 16022).  Pure leaf — `core` + `alloc` only, no kernel imports —
//! so the host tests (`tests/barcode_tests.rs`) mount the real module and a
//! reference decoder (zxing-cpp, `tools/barcode_check.py`) round-trips every
//! symbol it emits.
//!
//! The output is a module matrix ([`Symbol`]); drawing lives with the callers
//! (`_gui.draw_barcode`, the NXUI `barcode` widget, the `barcode` console
//! verb), which all place it through [`fit`] so a symbol is only ever drawn
//! at a whole number of pixels per module — a scaled, anti-aliased or
//! fractional module is what makes a phone or a lab scanner misread.
//!
//! Choices that are fixed rather than configurable, and why:
//! - QR uses error-correction level M (15 %): the level ISO recommends for
//!   general use and the usual one on device labels and screens; the
//!   encoder picks the smallest version (1..40) that fits and the single
//!   densest mode (numeric / alphanumeric / byte) valid for the whole text.
//!   The mask is the lowest-penalty one of the eight (ISO 18004 §7.8.3).
//! - Code 128 is printable ASCII (32..126) in sets B and C, switching to C
//!   for digit runs where that is shorter.  No GS1 FNC1 (non-goal for now).
//! - Data Matrix is ECC 200, square symbols 10x10..48x48 (single RS block),
//!   ASCII encodation (digit pairs packed, bytes > 127 via Upper Shift).
//! - EAN-13 takes 12 digits (check digit computed) or 13 (check verified);
//!   UPC-A takes 11 or 12.  A wrong check digit is an error, never silently
//!   corrected: a label that scans as a different product is worse than none.

// Every cast here is between small bounded integers: data is capped at
// MAX_DATA bytes, symbols at 177 modules a side, codeword values at 255, so
// none of usize<->isize<->u32<->u8 can wrap or truncate.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Longest input any format accepts here.  Bounds the work a console or
/// Python caller can ask of the kernel; well above what fits a screen.
pub const MAX_DATA: usize = 512;

/// Supported symbologies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Qr,
    Code128,
    Ean13,
    UpcA,
    DataMatrix,
}

const FORMAT_NAMES: &[(Format, &str)] = &[
    (Format::Qr, "qr"),
    (Format::Code128, "code128"),
    (Format::Ean13, "ean13"),
    (Format::UpcA, "upca"),
    (Format::DataMatrix, "datamatrix"),
];

impl Format {
    /// The format a name selects (exact, lowercase; `dm` is an alias).
    pub fn from_name(name: &str) -> Option<Format> {
        if name == "dm" {
            return Some(Format::DataMatrix);
        }
        FORMAT_NAMES
            .iter()
            .find(|(_, n)| *n == name)
            .map(|(f, _)| *f)
    }

    pub fn name(self) -> &'static str {
        FORMAT_NAMES
            .iter()
            .find(|(f, _)| *f == self)
            .map_or("?", |(_, n)| n)
    }

    /// The names, for usage lines and error messages.
    pub fn names() -> &'static str {
        "qr|code128|ean13|upca|datamatrix"
    }

    /// 1D (bars) rather than 2D (modules).
    pub fn is_linear(self) -> bool {
        matches!(self, Format::Code128 | Format::Ean13 | Format::UpcA)
    }
}

/// Why an input could not be encoded.  Stable kebab codes ([`Error::code`])
/// are what scripts and the LLM repair loop see.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Empty,
    TooLong,
    BadChar,
    BadLength,
    BadCheckDigit,
}

impl Error {
    pub fn code(self) -> &'static str {
        match self {
            Error::Empty => "empty",
            Error::TooLong => "too-long",
            Error::BadChar => "bad-char",
            Error::BadLength => "bad-length",
            Error::BadCheckDigit => "bad-check-digit",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Error::Empty => "nothing to encode",
            Error::TooLong => "data does not fit this format",
            Error::BadChar => "character not allowed in this format",
            Error::BadLength => "wrong number of digits for this format",
            Error::BadCheckDigit => "check digit does not match",
        }
    }
}

/// An encoded symbol: a `width` x `height` matrix of modules, row-major,
/// `true` = dark.  Linear formats have `height == 1` (each module is a bar
/// slice; renderers stretch it).  `quiet` is the light margin the format
/// requires on every side, in modules; `text` is the human-readable line
/// printed under a linear symbol (empty for 2D).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbol {
    pub format: Format,
    pub width: usize,
    pub height: usize,
    pub quiet: usize,
    pub text: String,
    modules: Vec<bool>,
}

impl Symbol {
    fn new(format: Format, width: usize, height: usize, quiet: usize) -> Symbol {
        Symbol {
            format,
            width,
            height,
            quiet,
            text: String::new(),
            modules: vec![false; width * height],
        }
    }

    /// Module at column `x`, row `y`; out of range reads light.
    pub fn get(&self, x: usize, y: usize) -> bool {
        x < self.width && y < self.height && self.modules[y * self.width + x]
    }

    fn set(&mut self, x: usize, y: usize, dark: bool) {
        self.modules[y * self.width + x] = dark;
    }

    /// Width including both quiet zones, in modules.
    pub fn total_width(&self) -> usize {
        self.width + 2 * self.quiet
    }

    /// Height including both quiet zones, in modules (2D only; a linear
    /// symbol's height is the renderer's choice).
    pub fn total_height(&self) -> usize {
        self.height + 2 * self.quiet
    }

    /// Dark runs of row `y` as `(start, len)` — what a renderer fills.
    pub fn runs(&self, y: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut x = 0;
        while x < self.width {
            if self.get(x, y) {
                let start = x;
                while x < self.width && self.get(x, y) {
                    x += 1;
                }
                out.push((start, x - start));
            } else {
                x += 1;
            }
        }
        out
    }
}

/// Encode `data` as `format`.
pub fn encode(format: Format, data: &[u8]) -> Result<Symbol, Error> {
    if data.is_empty() {
        return Err(Error::Empty);
    }
    if data.len() > MAX_DATA {
        return Err(Error::TooLong);
    }
    match format {
        Format::Qr => qr::encode(data),
        Format::Code128 => code128::encode(data),
        Format::Ean13 => ean::encode_ean13(data),
        Format::UpcA => ean::encode_upca(data),
        Format::DataMatrix => datamatrix::encode(data),
    }
}

/// Where a symbol lands in a `w` x `h` pixel box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    /// Pixels per module (>= 1).
    pub scale: usize,
    /// Top-left of the first module (inside the quiet zone), box-relative.
    pub x: usize,
    pub y: usize,
    /// Bar height in pixels (linear) or `height * scale` (2D).
    pub bar_h: usize,
    /// Pixel height reserved under a linear symbol for its text line
    /// (0 = no room, the text is omitted).
    pub text_h: usize,
}

/// Fit `sym` into a `w` x `h` box at a whole number of pixels per module,
/// quiet zone included, centred.  `None` when even one pixel per module
/// does not fit — callers show the error instead of a squeezed symbol no
/// scanner can read.  `line_h` is the caller's text-line height for the
/// human-readable line under linear symbols.
pub fn fit(sym: &Symbol, w: usize, h: usize, line_h: usize) -> Option<Placement> {
    let tw = sym.total_width();
    if tw == 0 || w < tw {
        return None;
    }
    if sym.format.is_linear() {
        let scale = w / tw;
        // Bars at least 3x the module height of a quarter of the width
        // look like a barcode; cap them so a tall box doesn't give a wall.
        let want_text = !sym.text.is_empty() && h >= line_h + 8;
        let text_h = if want_text { line_h } else { 0 };
        let avail = h.checked_sub(text_h)?;
        if avail < 4 {
            return None;
        }
        let max_bar = (tw * scale / 2).max(4);
        let bar_h = avail.min(max_bar);
        let used_w = tw * scale;
        let used_h = bar_h + text_h;
        Some(Placement {
            scale,
            x: (w - used_w) / 2 + sym.quiet * scale,
            y: (h - used_h) / 2,
            bar_h,
            text_h,
        })
    } else {
        let th = sym.total_height();
        if h < th {
            return None;
        }
        let scale = (w / tw).min(h / th);
        Some(Placement {
            scale,
            x: (w - tw * scale) / 2 + sym.quiet * scale,
            y: (h - th * scale) / 2 + sym.quiet * scale,
            bar_h: sym.height * scale,
            text_h: 0,
        })
    }
}

/// A terminal preview: 2D symbols as Unicode half blocks (two module rows
/// per line), linear symbols as half-width blocks (two modules per column)
/// repeated `lines` times.  Quiet zone included, rendered dark-on-light
/// INVERTED for a dark terminal (light modules print as blocks) so phones
/// can scan the serial console too.
pub fn preview_lines(sym: &Symbol, lines: usize) -> Vec<String> {
    let q = sym.quiet as isize;
    let light = |x: isize, y: isize| -> bool {
        if x < 0 || y < 0 {
            return true;
        }
        !sym.get(x as usize, y as usize)
    };
    let mut out = Vec::new();
    let tw = sym.total_width() as isize;
    if sym.format.is_linear() {
        let mut line = String::new();
        let mut x = -q;
        while x < tw - q {
            let a = light(x, 0);
            let b = light(x + 1, 0) || x + 1 >= tw - q;
            line.push(match (a, b) {
                (true, true) => '█',
                (true, false) => '▌',
                (false, true) => '▐',
                (false, false) => ' ',
            });
            x += 2;
        }
        for _ in 0..lines.max(1) {
            out.push(line.clone());
        }
    } else {
        let th = sym.total_height() as isize;
        let mut y = -q;
        while y < th - q {
            let mut line = String::new();
            for x in -q..tw - q {
                let top = light(x, y);
                let bot = y + 1 >= th - q || light(x, y + 1);
                line.push(match (top, bot) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                });
            }
            out.push(line);
            y += 2;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Reed-Solomon over GF(256) — QR uses x^8+x^4+x^3+x^2+1 (0x11D) with roots
// a^0..a^(n-1); Data Matrix uses x^8+x^5+x^3+x^2+1 (0x12D) with a^1..a^n.

fn gf_mul(mut a: u8, mut b: u8, poly: u16) -> u8 {
    let mut r: u8 = 0;
    while b != 0 {
        if b & 1 != 0 {
            r ^= a;
        }
        let carry = a & 0x80 != 0;
        a <<= 1;
        if carry {
            a ^= (poly & 0xFF) as u8;
        }
        b >>= 1;
    }
    r
}

/// Generator polynomial coefficients (highest degree first, leading 1
/// dropped) for `degree` ECC codewords, roots a^first .. a^(first+degree-1).
fn rs_divisor(degree: usize, poly: u16, first_root: usize) -> Vec<u8> {
    let mut result = vec![0u8; degree];
    result[degree - 1] = 1;
    let mut root: u8 = 1;
    for _ in 0..first_root {
        root = gf_mul(root, 2, poly);
    }
    for _ in 0..degree {
        for j in 0..degree {
            result[j] = gf_mul(result[j], root, poly);
            if j + 1 < degree {
                result[j] ^= result[j + 1];
            }
        }
        root = gf_mul(root, 2, poly);
    }
    result
}

fn rs_remainder(data: &[u8], divisor: &[u8], poly: u16) -> Vec<u8> {
    let mut result = vec![0u8; divisor.len()];
    for &b in data {
        let factor = b ^ result[0];
        result.remove(0);
        result.push(0);
        for (r, &d) in result.iter_mut().zip(divisor) {
            *r ^= gf_mul(d, factor, poly);
        }
    }
    result
}

// ---------------------------------------------------------------------------

mod qr {
    use super::{rs_divisor, rs_remainder, Error, Format, Symbol};
    use alloc::vec;
    use alloc::vec::Vec;

    const POLY: u16 = 0x11D;

    // Level M only (see the module doc).  Index = version, 0 unused.
    const ECC_PER_BLOCK: [u8; 41] = [
        0, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26, 26, 28,
        28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28,
    ];
    const BLOCKS: [u8; 41] = [
        0, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16, 17, 17, 18, 20, 21,
        23, 25, 26, 28, 29, 31, 33, 35, 37, 38, 40, 43, 45, 47, 49,
    ];
    /// Format-information ECL bits for M.
    const ECL_BITS: u32 = 0;

    const ALNUM: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";

    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        Numeric,
        Alnum,
        Byte,
    }

    fn raw_data_modules(ver: usize) -> usize {
        let mut r = (16 * ver + 128) * ver + 64;
        if ver >= 2 {
            let n = ver / 7 + 2;
            r -= (25 * n - 10) * n - 55;
            if ver >= 7 {
                r -= 36;
            }
        }
        r
    }

    fn data_codewords(ver: usize) -> usize {
        raw_data_modules(ver) / 8 - ECC_PER_BLOCK[ver] as usize * BLOCKS[ver] as usize
    }

    fn count_bits(mode: Mode, ver: usize) -> usize {
        let i = if ver <= 9 {
            0
        } else if ver <= 26 {
            1
        } else {
            2
        };
        match mode {
            Mode::Numeric => [10, 12, 14][i],
            Mode::Alnum => [9, 11, 13][i],
            Mode::Byte => [8, 16, 16][i],
        }
    }

    fn payload_bits(mode: Mode, n: usize) -> usize {
        match mode {
            Mode::Numeric => n / 3 * 10 + [0, 4, 7][n % 3],
            Mode::Alnum => n / 2 * 11 + (n % 2) * 6,
            Mode::Byte => n * 8,
        }
    }

    struct Bits(Vec<bool>);
    impl Bits {
        fn push(&mut self, val: u32, n: usize) {
            for i in (0..n).rev() {
                self.0.push((val >> i) & 1 != 0);
            }
        }
    }

    fn alpha(c: u8) -> u32 {
        ALNUM.iter().position(|&a| a == c).unwrap_or(0) as u32
    }

    pub fn encode(data: &[u8]) -> Result<Symbol, Error> {
        let mode = if data.iter().all(u8::is_ascii_digit) {
            Mode::Numeric
        } else if data.iter().all(|c| ALNUM.contains(c)) {
            Mode::Alnum
        } else {
            Mode::Byte
        };
        let n = data.len();
        let ver = (1..=40)
            .find(|&v| {
                n < (1usize << count_bits(mode, v))
                    && 4 + count_bits(mode, v) + payload_bits(mode, n) <= data_codewords(v) * 8
            })
            .ok_or(Error::TooLong)?;
        let mut bits = Bits(Vec::new());
        bits.push(
            match mode {
                Mode::Numeric => 1,
                Mode::Alnum => 2,
                Mode::Byte => 4,
            },
            4,
        );
        bits.push(n as u32, count_bits(mode, ver));
        match mode {
            Mode::Numeric => {
                for chunk in data.chunks(3) {
                    let v = chunk
                        .iter()
                        .fold(0u32, |a, &c| a * 10 + u32::from(c - b'0'));
                    bits.push(v, chunk.len() * 3 + 1);
                }
            }
            Mode::Alnum => {
                for chunk in data.chunks(2) {
                    if chunk.len() == 2 {
                        bits.push(alpha(chunk[0]) * 45 + alpha(chunk[1]), 11);
                    } else {
                        bits.push(alpha(chunk[0]), 6);
                    }
                }
            }
            Mode::Byte => {
                for &b in data {
                    bits.push(u32::from(b), 8);
                }
            }
        }
        let cap = data_codewords(ver) * 8;
        let term = (cap - bits.0.len()).min(4);
        bits.push(0, term);
        let pad = (8 - bits.0.len() % 8) % 8;
        bits.push(0, pad);
        let mut codewords: Vec<u8> = bits
            .0
            .chunks(8)
            .map(|c| c.iter().fold(0u8, |a, &b| (a << 1) | u8::from(b)))
            .collect();
        let mut alt = 0xEC;
        while codewords.len() < data_codewords(ver) {
            codewords.push(alt);
            alt ^= 0xEC ^ 0x11;
        }
        let all = add_ecc_and_interleave(&codewords, ver);
        Ok(build(ver, &all))
    }

    fn add_ecc_and_interleave(data: &[u8], ver: usize) -> Vec<u8> {
        let num_blocks = BLOCKS[ver] as usize;
        let ecc_len = ECC_PER_BLOCK[ver] as usize;
        let raw = raw_data_modules(ver) / 8;
        let num_short = num_blocks - raw % num_blocks;
        let short_len = raw / num_blocks;
        let div = rs_divisor(ecc_len, POLY, 0);
        let mut blocks: Vec<Vec<u8>> = Vec::new();
        let mut k = 0;
        for i in 0..num_blocks {
            let dlen = short_len - ecc_len + usize::from(i >= num_short);
            let mut dat = data[k..k + dlen].to_vec();
            k += dlen;
            let ecc = rs_remainder(&dat, &div, POLY);
            if i < num_short {
                dat.push(0);
            }
            dat.extend_from_slice(&ecc);
            blocks.push(dat);
        }
        let mut out = Vec::with_capacity(raw);
        for i in 0..blocks[0].len() {
            for (j, b) in blocks.iter().enumerate() {
                if i != short_len - ecc_len || j >= num_short {
                    out.push(b[i]);
                }
            }
        }
        out
    }

    struct Grid {
        size: usize,
        dark: Vec<bool>,
        func: Vec<bool>,
    }

    impl Grid {
        fn set_func(&mut self, x: usize, y: usize, d: bool) {
            let i = y * self.size + x;
            self.dark[i] = d;
            self.func[i] = true;
        }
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
        let mut v = vec![6];
        let mut pos = size - 7;
        let mut tail = Vec::new();
        while tail.len() + 1 < n {
            tail.push(pos);
            pos -= step;
        }
        tail.reverse();
        v.extend(tail);
        v
    }

    fn draw_format(g: &mut Grid, mask: u32) {
        let data = (ECL_BITS << 3) | mask;
        let mut rem = data;
        for _ in 0..10 {
            rem = (rem << 1) ^ ((rem >> 9) * 0x537);
        }
        let bits = ((data << 10) | rem) ^ 0x5412;
        let bit = |i: u32| (bits >> i) & 1 != 0;
        let s = g.size;
        for i in 0..=5 {
            g.set_func(8, i, bit(i as u32));
        }
        g.set_func(8, 7, bit(6));
        g.set_func(8, 8, bit(7));
        g.set_func(7, 8, bit(8));
        for i in 9..15 {
            g.set_func(14 - i, 8, bit(i as u32));
        }
        for i in 0..8 {
            g.set_func(s - 1 - i, 8, bit(i as u32));
        }
        for i in 8..15 {
            g.set_func(8, s - 15 + i, bit(i as u32));
        }
        g.set_func(8, s - 8, true);
    }

    fn masked(mask: u32, x: usize, y: usize) -> bool {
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

    /// Timing, finders, alignment, format placeholder and version info.
    fn draw_function_patterns(g: &mut Grid, ver: usize) {
        let size = g.size;
        for i in 0..size {
            g.set_func(6, i, i % 2 == 0);
            g.set_func(i, 6, i % 2 == 0);
        }
        for &(cx, cy) in &[(3, 3), (size - 4, 3), (3, size - 4)] {
            for dy in -4isize..=4 {
                for dx in -4isize..=4 {
                    let x = cx as isize + dx;
                    let y = cy as isize + dy;
                    if x >= 0 && y >= 0 && (x as usize) < size && (y as usize) < size {
                        let d = dx.abs().max(dy.abs());
                        g.set_func(x as usize, y as usize, d != 2 && d != 4);
                    }
                }
            }
        }
        let al = alignment_positions(ver);
        let last = al.len().saturating_sub(1);
        for (i, &ay) in al.iter().enumerate() {
            for (j, &ax) in al.iter().enumerate() {
                if (i == 0 && (j == 0 || j == last)) || (i == last && j == 0) {
                    continue;
                }
                for dy in -2isize..=2 {
                    for dx in -2isize..=2 {
                        let d = dx.abs().max(dy.abs());
                        g.set_func(
                            (ax as isize + dx) as usize,
                            (ay as isize + dy) as usize,
                            d != 1,
                        );
                    }
                }
            }
        }
        draw_format(g, 0);
        if ver >= 7 {
            let mut rem = ver as u32;
            for _ in 0..12 {
                rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
            }
            let bits = ((ver as u32) << 12) | rem;
            for i in 0..18 {
                let b = (bits >> i) & 1 != 0;
                let a = size - 11 + i % 3;
                let c = i / 3;
                g.set_func(a, c, b);
                g.set_func(c, a, b);
            }
        }
    }

    fn build(ver: usize, codewords: &[u8]) -> Symbol {
        let size = ver * 4 + 17;
        let mut g = Grid {
            size,
            dark: vec![false; size * size],
            func: vec![false; size * size],
        };
        draw_function_patterns(&mut g, ver);
        // Codeword placement (zigzag from the bottom-right, skipping the
        // vertical timing column).
        let mut i = 0usize;
        let total = codewords.len() * 8;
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
                    let idx = y * size + x;
                    if !g.func[idx] && i < total {
                        g.dark[idx] = (codewords[i >> 3] >> (7 - (i & 7))) & 1 != 0;
                        i += 1;
                    }
                }
            }
            right -= 2;
        }
        // Lowest-penalty mask.
        let mut best: Option<(u32, Vec<bool>)> = None;
        let mut best_score = u32::MAX;
        for mask in 0..8 {
            let mut t = Grid {
                size,
                dark: g.dark.clone(),
                func: g.func.clone(),
            };
            for y in 0..size {
                for x in 0..size {
                    let idx = y * size + x;
                    if !t.func[idx] && masked(mask, x, y) {
                        t.dark[idx] = !t.dark[idx];
                    }
                }
            }
            draw_format(&mut t, mask);
            let score = penalty(&t.dark, size);
            if score < best_score {
                best_score = score;
                best = Some((mask, t.dark));
            }
        }
        let (_, dark) = best.unwrap_or((0, g.dark));
        let mut sym = Symbol::new(Format::Qr, size, size, 4);
        for y in 0..size {
            for x in 0..size {
                sym.set(x, y, dark[y * size + x]);
            }
        }
        sym
    }

    /// ISO 18004 §7.8.3 penalty rules N1..N4.
    fn penalty(d: &[bool], size: usize) -> u32 {
        const P1: [bool; 11] = [
            true, false, true, true, true, false, true, false, false, false, false,
        ];
        const P2: [bool; 11] = [
            false, false, false, false, true, false, true, true, true, false, true,
        ];
        let at = |x: usize, y: usize| d[y * size + x];
        let mut score = 0u32;
        let line_score = |get: &dyn Fn(usize) -> bool| -> u32 {
            let mut s = 0u32;
            let mut run = 1usize;
            for i in 1..size {
                if get(i) == get(i - 1) {
                    run += 1;
                } else {
                    if run >= 5 {
                        s += 3 + (run - 5) as u32;
                    }
                    run = 1;
                }
            }
            if run >= 5 {
                s += 3 + (run - 5) as u32;
            }
            // N3: 1:1:3:1:1 finder-like pattern with 4 light on a side.
            if size >= 11 {
                for i in 0..=size - 11 {
                    if (0..11).all(|k| get(i + k) == P1[k]) {
                        s += 40;
                    }
                    if (0..11).all(|k| get(i + k) == P2[k]) {
                        s += 40;
                    }
                }
            }
            s
        };
        for y in 0..size {
            score += line_score(&|x| at(x, y));
        }
        for x in 0..size {
            score += line_score(&|y| at(x, y));
        }
        for y in 0..size - 1 {
            for x in 0..size - 1 {
                let c = at(x, y);
                if at(x + 1, y) == c && at(x, y + 1) == c && at(x + 1, y + 1) == c {
                    score += 3;
                }
            }
        }
        let darks = d.iter().filter(|&&b| b).count();
        let total = size * size;
        let pct = darks * 100 / total;
        let dev = pct.abs_diff(50);
        score += (dev / 5) as u32 * 10;
        score
    }
}

// ---------------------------------------------------------------------------

mod code128 {
    use super::{Error, Format, Symbol};
    use alloc::string::String;
    use alloc::vec::Vec;

    /// Bar/space widths of symbol values 0..=105 (each sums to 11 modules).
    pub(super) const PATTERNS: [&[u8; 6]; 106] = [
        b"212222", b"222122", b"222221", b"121223", b"121322", b"131222", b"122213", b"122312",
        b"132212", b"221213", b"221312", b"231212", b"112232", b"122132", b"122231", b"113222",
        b"123122", b"123221", b"223211", b"221132", b"221231", b"213212", b"223112", b"312131",
        b"311222", b"321122", b"321221", b"312212", b"322112", b"322211", b"212123", b"212321",
        b"232121", b"111323", b"131123", b"131321", b"112313", b"132113", b"132311", b"211313",
        b"231113", b"231311", b"112133", b"112331", b"132131", b"113123", b"113321", b"133121",
        b"313121", b"211331", b"231131", b"213113", b"213311", b"213131", b"311123", b"311321",
        b"331121", b"312113", b"312311", b"332111", b"314111", b"221411", b"431111", b"111224",
        b"111422", b"121124", b"121421", b"141122", b"141221", b"112214", b"112412", b"122114",
        b"122411", b"142112", b"142211", b"241211", b"221114", b"413111", b"241112", b"134111",
        b"111242", b"121142", b"121241", b"114212", b"124112", b"124211", b"411212", b"421112",
        b"421211", b"212141", b"214121", b"412121", b"111143", b"111341", b"131141", b"114113",
        b"114311", b"411113", b"411311", b"113141", b"114131", b"311141", b"411131", b"211412",
        b"211214", b"211232",
    ];
    const STOP: &[u8; 7] = b"2331112";
    const CODE_C: u32 = 99;
    const CODE_B: u32 = 100;
    const START_B: u32 = 104;
    const START_C: u32 = 105;

    fn digit_run(d: &[u8], i: usize) -> usize {
        d[i..].iter().take_while(|c| c.is_ascii_digit()).count()
    }

    /// Symbol values (start .. data .. check), excluding stop.
    pub fn values(data: &[u8]) -> Result<Vec<u32>, Error> {
        if data.iter().any(|&c| !(32..=126).contains(&c)) {
            return Err(Error::BadChar);
        }
        let mut out = Vec::new();
        let n = data.len();
        let lead = digit_run(data, 0);
        // Start in C for 4+ leading digits, or an all-digit even input.
        let mut in_c = lead >= 4 || (lead == n && n >= 2 && n.is_multiple_of(2));
        out.push(if in_c { START_C } else { START_B });
        let mut i = 0;
        while i < n {
            let run = digit_run(data, i);
            if in_c {
                if run >= 2 {
                    out.push(u32::from(data[i] - b'0') * 10 + u32::from(data[i + 1] - b'0'));
                    i += 2;
                    continue;
                }
                out.push(CODE_B);
                in_c = false;
                continue;
            }
            // In B: switch to C for an even digit run of 6+, or 4+ that
            // ends the data (ISO 15417 Annex E minimisation, simplified).
            let even = run - run % 2;
            if even >= 6 || (even >= 4 && i + run == n) {
                // An odd run keeps its first digit in B.
                if run % 2 == 1 {
                    out.push(u32::from(data[i]) - 32);
                    i += 1;
                }
                out.push(CODE_C);
                in_c = true;
                continue;
            }
            out.push(u32::from(data[i]) - 32);
            i += 1;
        }
        let check = out
            .iter()
            .enumerate()
            .map(|(k, &v)| if k == 0 { v } else { v * k as u32 })
            .sum::<u32>()
            % 103;
        out.push(check);
        Ok(out)
    }

    pub fn encode(data: &[u8]) -> Result<Symbol, Error> {
        let vals = values(data)?;
        let width = vals.len() * 11 + 13;
        let mut sym = Symbol::new(Format::Code128, width, 1, 10);
        let mut x = 0;
        let mut put = |pat: &[u8], sym: &mut Symbol| {
            for (k, &w) in pat.iter().enumerate() {
                for _ in 0..(w - b'0') {
                    sym.set(x, 0, k % 2 == 0);
                    x += 1;
                }
            }
        };
        for &v in &vals {
            put(PATTERNS[v as usize], &mut sym);
        }
        put(STOP, &mut sym);
        sym.text = String::from_utf8_lossy(data).into_owned();
        Ok(sym)
    }
}

// ---------------------------------------------------------------------------

mod ean {
    use super::{Error, Format, Symbol};
    use alloc::string::String;

    pub(super) const L: [u8; 10] = [
        0b000_1101, 0b001_1001, 0b001_0011, 0b011_1101, 0b010_0011, 0b011_0001, 0b010_1111,
        0b011_1011, 0b011_0111, 0b000_1011,
    ];
    /// Parity of digits 2..7 per leading digit; bit 5 = digit 2, 1 = G.
    pub(super) const PARITY: [u8; 10] = [
        0b00_0000, 0b00_1011, 0b00_1101, 0b00_1110, 0b01_0011, 0b01_1001, 0b01_1100, 0b01_0101,
        0b01_0110, 0b01_1010,
    ];

    /// The EAN/UPC check digit of `digits` (without it).
    pub fn check_digit(digits: &[u8]) -> u8 {
        let n = digits.len();
        let sum: u32 = digits
            .iter()
            .enumerate()
            .map(|(i, &d)| {
                let w = if (n - i) % 2 == 1 { 3 } else { 1 };
                u32::from(d) * w
            })
            .sum();
        ((10 - sum % 10) % 10) as u8
    }

    fn digits_with_check(data: &[u8], body: usize) -> Result<[u8; 13], Error> {
        if !data.iter().all(u8::is_ascii_digit) {
            return Err(Error::BadChar);
        }
        if data.len() != body && data.len() != body + 1 {
            return Err(Error::BadLength);
        }
        let mut d = [0u8; 13];
        let off = 13 - (body + 1);
        for (i, &c) in data[..body].iter().enumerate() {
            d[off + i] = c - b'0';
        }
        let check = check_digit(&d[..12]);
        if data.len() == body + 1 && data[body] - b'0' != check {
            return Err(Error::BadCheckDigit);
        }
        d[12] = check;
        Ok(d)
    }

    fn draw(digits: &[u8; 13], format: Format) -> Symbol {
        let mut sym = Symbol::new(format, 95, 1, 10);
        let mut col = 0;
        let mut put = |bits: u8, n: usize, sym: &mut Symbol| {
            for shift in (0..n).rev() {
                sym.set(col, 0, (bits >> shift) & 1 != 0);
                col += 1;
            }
        };
        put(0b101, 3, &mut sym);
        let parity = PARITY[digits[0] as usize];
        for pos in 0..6 {
            let left = L[digits[1 + pos] as usize];
            let code = if (parity >> (5 - pos)) & 1 != 0 {
                // G = R reversed; R = L complemented.
                let right = !left & 0x7F;
                (0..7).fold(0u8, |acc, k| (acc << 1) | ((right >> k) & 1))
            } else {
                left
            };
            put(code, 7, &mut sym);
        }
        put(0b01010, 5, &mut sym);
        for pos in 0..6 {
            put(!L[digits[7 + pos] as usize] & 0x7F, 7, &mut sym);
        }
        put(0b101, 3, &mut sym);
        sym
    }

    pub fn encode_ean13(data: &[u8]) -> Result<Symbol, Error> {
        let d = digits_with_check(data, 12)?;
        let mut sym = draw(&d, Format::Ean13);
        sym.text = d.iter().map(|&c| char::from(b'0' + c)).collect::<String>();
        Ok(sym)
    }

    /// UPC-A is EAN-13 with a leading 0.
    pub fn encode_upca(data: &[u8]) -> Result<Symbol, Error> {
        let d = digits_with_check(data, 11)?;
        let mut sym = draw(&d, Format::UpcA);
        sym.text = d[1..]
            .iter()
            .map(|&c| char::from(b'0' + c))
            .collect::<String>();
        Ok(sym)
    }
}

// ---------------------------------------------------------------------------

mod datamatrix {
    use super::{rs_divisor, rs_remainder, Error, Format, Symbol};
    use alloc::vec;
    use alloc::vec::Vec;

    const POLY: u16 = 0x12D;

    /// Square ECC 200 sizes with one RS block: (symbol size, data region
    /// size, regions per side, data codewords, ECC codewords).
    const SIZES: [(usize, usize, usize, usize, usize); 15] = [
        (10, 8, 1, 3, 5),
        (12, 10, 1, 5, 7),
        (14, 12, 1, 8, 10),
        (16, 14, 1, 12, 12),
        (18, 16, 1, 18, 14),
        (20, 18, 1, 22, 18),
        (22, 20, 1, 30, 20),
        (24, 22, 1, 36, 24),
        (26, 24, 1, 44, 28),
        (32, 14, 2, 62, 36),
        (36, 16, 2, 86, 42),
        (40, 18, 2, 114, 48),
        (44, 20, 2, 144, 56),
        (48, 22, 2, 174, 68),
        // 52x52 has two RS blocks; not supported (see the module doc).
        (0, 0, 0, 0, 0),
    ];

    /// ASCII encodation (ISO 16022 §5.2.3).
    pub fn ascii_codewords(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < data.len() {
            let c = data[i];
            if c.is_ascii_digit() && i + 1 < data.len() && data[i + 1].is_ascii_digit() {
                out.push(130 + (c - b'0') * 10 + (data[i + 1] - b'0'));
                i += 2;
                continue;
            }
            if c > 127 {
                out.push(235);
                out.push(c - 128 + 1);
            } else {
                out.push(c + 1);
            }
            i += 1;
        }
        out
    }

    pub fn encode(data: &[u8]) -> Result<Symbol, Error> {
        let mut cw = ascii_codewords(data);
        let &(size, region, per_side, ndata, necc) = SIZES
            .iter()
            .find(|s| s.0 != 0 && s.3 >= cw.len())
            .ok_or(Error::TooLong)?;
        if cw.len() < ndata {
            cw.push(129);
            while cw.len() < ndata {
                let pos = cw.len() + 1;
                let r = ((149 * pos) % 253) + 1;
                let t = 129 + r;
                cw.push(if t <= 254 { t } else { t - 254 } as u8);
            }
        }
        let div = rs_divisor(necc, POLY, 1);
        let ecc = rs_remainder(&cw, &div, POLY);
        cw.extend_from_slice(&ecc);
        let n = region * per_side;
        let grid = placement(n, n);
        let mut sym = Symbol::new(Format::DataMatrix, size, size, 1);
        for ry in 0..per_side {
            for rx in 0..per_side {
                let ox = rx * (region + 2);
                let oy = ry * (region + 2);
                let s = region + 2;
                for k in 0..s {
                    sym.set(ox, oy + k, true); // left: solid
                    sym.set(ox + k, oy + s - 1, true); // bottom: solid
                    sym.set(ox + k, oy, k % 2 == 0); // top: clock
                    sym.set(ox + s - 1, oy + k, k % 2 == 1 || k == s - 1); // right: clock
                }
                for y in 0..region {
                    for x in 0..region {
                        let v = grid[(ry * region + y) * n + rx * region + x];
                        let dark = if v == 1 {
                            true
                        } else if v >= 10 {
                            let chr = (v / 10) as usize - 1;
                            let bit = v % 10;
                            chr < cw.len() && (cw[chr] >> (8 - bit)) & 1 != 0
                        } else {
                            false
                        };
                        sym.set(ox + 1 + x, oy + 1 + y, dark);
                    }
                }
            }
        }
        Ok(sym)
    }

    /// ISO 16022 Annex F module placement: cell value 10*codeword+bit
    /// (bit 1 = MSB), 1 = fixed dark, 0 = light.
    struct Placer {
        nr: isize,
        nc: isize,
        cells: Vec<u32>,
    }

    impl Placer {
        fn module(&mut self, mut r: isize, mut c: isize, chr: u32, bit: u32) {
            if r < 0 {
                r += self.nr;
                c += 4 - ((self.nr + 4) % 8);
            }
            if c < 0 {
                c += self.nc;
                r += 4 - ((self.nc + 4) % 8);
            }
            self.cells[(r * self.nc + c) as usize] = 10 * chr + bit;
        }

        /// The standard L-shaped 8-module codeword with its corner at (r, c).
        fn utah(&mut self, r: isize, c: isize, chr: u32) {
            let shape = [
                (r - 2, c - 2),
                (r - 2, c - 1),
                (r - 1, c - 2),
                (r - 1, c - 1),
                (r - 1, c),
                (r, c - 2),
                (r, c - 1),
                (r, c),
            ];
            self.place(shape, chr);
        }

        fn place(&mut self, shape: [(isize, isize); 8], chr: u32) {
            for (k, (r, c)) in shape.into_iter().enumerate() {
                self.module(r, c, chr, k as u32 + 1);
            }
        }

        /// The four special corner codeword shapes, placed when the sweep
        /// reaches their trigger position; returns the next codeword index.
        fn corners(&mut self, row: isize, col: isize, mut chr: u32) -> u32 {
            let (nr, nc) = (self.nr, self.nc);
            if row == nr && col == 0 {
                self.place(
                    [
                        (nr - 1, 0),
                        (nr - 1, 1),
                        (nr - 1, 2),
                        (0, nc - 2),
                        (0, nc - 1),
                        (1, nc - 1),
                        (2, nc - 1),
                        (3, nc - 1),
                    ],
                    chr,
                );
                chr += 1;
            }
            if row == nr - 2 && col == 0 && nc % 4 != 0 {
                self.place(
                    [
                        (nr - 3, 0),
                        (nr - 2, 0),
                        (nr - 1, 0),
                        (0, nc - 4),
                        (0, nc - 3),
                        (0, nc - 2),
                        (0, nc - 1),
                        (1, nc - 1),
                    ],
                    chr,
                );
                chr += 1;
            }
            if row == nr - 2 && col == 0 && nc % 8 == 4 {
                self.place(
                    [
                        (nr - 3, 0),
                        (nr - 2, 0),
                        (nr - 1, 0),
                        (0, nc - 2),
                        (0, nc - 1),
                        (1, nc - 1),
                        (2, nc - 1),
                        (3, nc - 1),
                    ],
                    chr,
                );
                chr += 1;
            }
            if row == nr + 4 && col == 2 && nc % 8 == 0 {
                self.place(
                    [
                        (nr - 1, 0),
                        (nr - 1, nc - 1),
                        (0, nc - 3),
                        (0, nc - 2),
                        (0, nc - 1),
                        (1, nc - 3),
                        (1, nc - 2),
                        (1, nc - 1),
                    ],
                    chr,
                );
                chr += 1;
            }
            chr
        }

        fn empty(&self, r: isize, c: isize) -> bool {
            self.cells[(r * self.nc + c) as usize] == 0
        }
    }

    fn placement(nrow: usize, ncol: usize) -> Vec<u32> {
        let (nr, nc) = (nrow as isize, ncol as isize);
        let mut p = Placer {
            nr,
            nc,
            cells: vec![0u32; nrow * ncol],
        };
        let mut chr: u32 = 1;
        let mut row: isize = 4;
        let mut col: isize = 0;
        loop {
            chr = p.corners(row, col, chr);
            // Sweep up-right, then down-left.
            loop {
                if row < nr && col >= 0 && p.empty(row, col) {
                    p.utah(row, col, chr);
                    chr += 1;
                }
                row -= 2;
                col += 2;
                if row < 0 || col >= nc {
                    break;
                }
            }
            row += 1;
            col += 3;
            loop {
                if row >= 0 && col < nc && p.empty(row, col) {
                    p.utah(row, col, chr);
                    chr += 1;
                }
                row += 2;
                col -= 2;
                if row >= nr || col < 0 {
                    break;
                }
            }
            row += 3;
            col += 1;
            if row >= nr && col >= nc {
                break;
            }
        }
        // Untouched bottom-right corner: fixed 2x2 checker.
        let last = nrow * ncol - 1;
        if p.cells[last] == 0 {
            p.cells[last] = 1;
            p.cells[last - ncol - 1] = 1;
        }
        p.cells
    }
}

/// EAN/UPC check digit over decimal digits (exposed for tests and callers
/// that print the full number).
pub fn ean_check_digit(digits: &[u8]) -> u8 {
    ean::check_digit(digits)
}

/// Code 128 symbol values (start, data, check) — exposed for tests.
pub fn code128_values(data: &[u8]) -> Result<Vec<u32>, Error> {
    code128::values(data)
}

/// Data Matrix ASCII-encodation codewords — exposed for tests.
pub fn datamatrix_codewords(data: &[u8]) -> Vec<u8> {
    datamatrix::ascii_codewords(data)
}

/// Code 128 bar/space widths of symbol value `v` (0..=105), 6 digits `'1'..'4'`
/// summing to 11 modules.  Exposed for the decoder (`barcode_scan.rs`), which
/// must read exactly what this encoder writes.
pub fn code128_pattern(v: usize) -> Option<&'static [u8; 6]> {
    code128::PATTERNS.get(v).copied()
}

/// The 7-module bit pattern (MSB first, 1 = dark) of EAN/UPC left-half digit
/// `d` in the L set (odd parity); the G set is its reverse of the complement,
/// the right half the complement.  Exposed for the decoder.
pub fn ean_l_bits(d: usize) -> u8 {
    ean::L[d]
}

/// EAN-13 parity pattern of the six left digits for leading digit `d`
/// (bit 5 = digit 2, 1 = G set).  Exposed for the decoder.
pub fn ean_parity(d: usize) -> u8 {
    ean::PARITY[d]
}
