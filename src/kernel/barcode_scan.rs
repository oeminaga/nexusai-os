//! Barcode READER for camera frames (2026-11-30): Code 128 (sets A/B/C),
//! EAN-13 and UPC-A, from a grayscale or packed-RGB888 frame.  Pure leaf —
//! `core` + `alloc` plus the encoder's pattern tables in `barcode.rs`, so the
//! decoder reads exactly what the encoder writes and the host tests round-trip
//! every symbol the encoder makes.
//!
//! Board request that created it: "build a gui for check in and barcode
//! reader" got a plain form because nothing in the kernel could READ a code.
//!
//! Method (the standard 1-D approach, no photometric tricks):
//! - sample [`SCAN_ROWS`] rows across the middle 3/4 of the frame; each row is
//!   binarised against a local mean (window = a sixth of the width), so a
//!   lighting gradient does not turn one end of the label solid;
//! - the row becomes alternating run lengths; every dark run is tried as the
//!   start of a symbol, forwards and reversed (an upside-down label);
//! - a symbol's runs are quantised to modules by CUMULATIVE rounding (the
//!   error of one edge never accumulates) and matched EXACTLY against the
//!   tables.  A near miss is a miss: a wrong read of a check-in code is worse
//!   than asking the user to hold the label still;
//! - Code 128 must pass its mod-103 checksum and stop pattern, EAN/UPC its
//!   check digit, guards and a quiet zone.
//!
//! QR codes are read by `qr_read.rs`, tried after the 1-D rows find nothing.
//!
//! Not yet: Data Matrix, add-on digits, GS1 FNC1 handling, a blur-tolerant
//! (nearest-pattern) 1-D matcher.  Those return `None`, never a guess.

use super::barcode::{code128_pattern, ean_l_bits, ean_parity, Format};
use alloc::vec::Vec;

/// Rows sampled per frame.
pub const SCAN_ROWS: usize = 24;
/// Largest frame edge accepted (bounds the work a caller can ask for).
pub const MAX_EDGE: usize = 8192;
/// Dark/light contrast below which a row is treated as blank.
const MIN_CONTRAST: u8 = 40;

/// What was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scan {
    pub format: Format,
    pub text: Vec<u8>,
}

/// Why a frame could not even be looked at (a miss is `Ok(None)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanError {
    /// Zero or oversized width/height, or the buffer does not match them.
    BadFrame,
}

/// Look for a code in a grayscale frame (`w * h` bytes, row-major).
pub fn scan_gray(gray: &[u8], w: usize, h: usize) -> Result<Option<Scan>, ScanError> {
    check_frame(gray.len(), w, h, 1)?;
    let fill = |y: usize, row: &mut Vec<u8>| row.extend_from_slice(&gray[y * w..(y + 1) * w]);
    Ok(scan_with(w, h, fill).or_else(|| qr(w, h, fill)))
}

/// Look for a code in a packed RGB888 frame (`w * h * 3` bytes).
pub fn scan_rgb(rgb: &[u8], w: usize, h: usize) -> Result<Option<Scan>, ScanError> {
    check_frame(rgb.len(), w, h, 3)?;
    let fill = |y: usize, row: &mut Vec<u8>| {
        for px in rgb[y * w * 3..(y + 1) * w * 3].chunks_exact(3) {
            // Rec. 601 luma, integer.
            let l = (u32::from(px[0]) * 77 + u32::from(px[1]) * 150 + u32::from(px[2]) * 29) >> 8;
            row.push(l as u8);
        }
    };
    Ok(scan_with(w, h, fill).or_else(|| qr(w, h, fill)))
}

/// 2-D fallback once no 1-D code was found: a QR code (`qr_read.rs`).
fn qr(w: usize, h: usize, fill: impl FnMut(usize, &mut Vec<u8>)) -> Option<Scan> {
    super::qr_read::scan_frame(w, h, fill).map(|text| Scan {
        format: Format::Qr,
        text,
    })
}

fn check_frame(len: usize, w: usize, h: usize, bpp: usize) -> Result<(), ScanError> {
    if w == 0 || h == 0 || w > MAX_EDGE || h > MAX_EDGE || len != w * h * bpp {
        return Err(ScanError::BadFrame);
    }
    Ok(())
}

fn scan_with(w: usize, h: usize, mut fill: impl FnMut(usize, &mut Vec<u8>)) -> Option<Scan> {
    let mut row = Vec::with_capacity(w);
    let (y0, y1) = (h / 8, h - h / 8);
    let span = y1.saturating_sub(y0).max(1);
    let n = SCAN_ROWS.min(span);
    // Centre row first: a label is usually framed in the middle.
    for k in 0..n {
        let order = if k % 2 == 0 { k / 2 } else { n - 1 - k / 2 };
        let y = (y0 + (order * span) / n.max(1) + span / (2 * n.max(1))).min(h - 1);
        row.clear();
        fill(y, &mut row);
        if let Some(s) = scan_row(&row) {
            return Some(s);
        }
    }
    None
}

/// One row of luma -> runs -> symbol.
fn scan_row(row: &[u8]) -> Option<Scan> {
    let (lo, hi) = row
        .iter()
        .fold((255u8, 0u8), |(lo, hi), &v| (lo.min(v), hi.max(v)));
    if hi.saturating_sub(lo) < MIN_CONTRAST {
        return None;
    }
    let (widths, first_dark) = runs(row);
    if widths.len() < 20 {
        return None;
    }
    if let Some(s) = decode_runs(&widths, first_dark) {
        return Some(s);
    }
    let last_dark = first_dark == (widths.len() % 2 == 1);
    let rev: Vec<u32> = widths.iter().rev().copied().collect();
    decode_runs(&rev, last_dark)
}

/// Binarise against a sliding local mean and return the run lengths and
/// whether the first run is dark.
fn runs(row: &[u8]) -> (Vec<u32>, bool) {
    let n = row.len();
    let win = (n / 6).max(16);
    let mut pre = Vec::with_capacity(n + 1);
    pre.push(0u32);
    for &v in row {
        pre.push(pre[pre.len() - 1] + u32::from(v));
    }
    let mut out: Vec<u32> = Vec::new();
    let mut first_dark = false;
    let mut cur = false;
    for (x, &v) in row.iter().enumerate() {
        let a = x.saturating_sub(win / 2);
        let b = (x + win / 2 + 1).min(n);
        let mean = (pre[b] - pre[a]) / (b - a) as u32;
        let dark = u32::from(v) * 100 < mean * 90;
        if x == 0 {
            first_dark = dark;
            cur = dark;
            out.push(1);
        } else if dark == cur {
            let last = out.len() - 1;
            out[last] += 1;
        } else {
            cur = dark;
            out.push(1);
        }
    }
    (out, first_dark)
}

fn is_dark(idx: usize, first_dark: bool) -> bool {
    first_dark == idx.is_multiple_of(2)
}

fn decode_runs(w: &[u32], first_dark: bool) -> Option<Scan> {
    for i in 0..w.len() {
        if !is_dark(i, first_dark) {
            continue;
        }
        if let Some(s) = try_code128(w, i) {
            return Some(s);
        }
        if let Some(s) = try_ean(w, i) {
            return Some(s);
        }
    }
    None
}

/// Quantise `runs` to modules summing to `modules`, by cumulative rounding.
/// `None` if any run collapses to zero modules.
fn quantise(runs: &[u32], modules: u32, out: &mut [u8]) -> Option<()> {
    let total: u32 = runs.iter().sum();
    if total == 0 {
        return None;
    }
    let mut cum = 0u32;
    let mut prev = 0u32;
    for (k, &r) in runs.iter().enumerate() {
        cum += r;
        let edge = (cum * modules * 2 + total) / (total * 2);
        if edge <= prev || edge - prev > 9 {
            return None;
        }
        out[k] = (edge - prev) as u8;
        prev = edge;
    }
    (prev == modules).then_some(())
}

/// Light run before index `i` is wide enough to be a quiet zone.
fn quiet_ok(w: &[u32], i: usize, module: u32) -> bool {
    i == 0 || w[i - 1] >= module * 4
}

// ---- Code 128 -------------------------------------------------------------

fn code128_value(widths: &[u8; 6]) -> Option<u32> {
    (0..106u32).find(|&v| {
        code128_pattern(v as usize)
            .is_some_and(|p| p.iter().zip(widths).all(|(&a, &b)| a - b'0' == b))
    })
}

fn try_code128(w: &[u32], i: usize) -> Option<Scan> {
    if i + 6 + 6 + 7 > w.len() {
        return None;
    }
    let module = w[i..i + 6].iter().sum::<u32>() / 11;
    if module == 0 || !quiet_ok(w, i, module) {
        return None;
    }
    let mut vals: Vec<u32> = Vec::new();
    let mut pos = i;
    loop {
        // The stop pattern ends the symbol: 2 3 3 1 1 1 2 = 13 modules.
        if pos + 7 <= w.len() && !vals.is_empty() {
            let mut q = [0u8; 7];
            if quantise(&w[pos..pos + 7], 13, &mut q).is_some() && q == [2, 3, 3, 1, 1, 1, 2] {
                break;
            }
        }
        if pos + 6 > w.len() || vals.len() > 200 {
            return None;
        }
        let mut q = [0u8; 6];
        quantise(&w[pos..pos + 6], 11, &mut q)?;
        let v = code128_value(&q)?;
        // The start symbol must be first, and only first.
        if vals.is_empty() != (103..=105).contains(&v) {
            return None;
        }
        vals.push(v);
        pos += 6;
    }
    if vals.len() < 3 {
        return None;
    }
    let (check, body) = vals.split_last()?;
    let sum: u32 = body
        .iter()
        .enumerate()
        .map(|(k, &v)| if k == 0 { v } else { v * k as u32 })
        .sum();
    if sum % 103 != *check {
        return None;
    }
    let text = code128_text(body)?;
    Some(Scan {
        format: Format::Code128,
        text,
    })
}

fn code128_text(body: &[u32]) -> Option<Vec<u8>> {
    #[derive(PartialEq, Clone, Copy)]
    enum Set {
        A,
        B,
        C,
    }
    let mut set = match body[0] {
        103 => Set::A,
        104 => Set::B,
        _ => Set::C,
    };
    let mut out = Vec::new();
    let mut shift = false;
    for &v in &body[1..] {
        let cur = if shift {
            shift = false;
            if set == Set::A {
                Set::B
            } else {
                Set::A
            }
        } else {
            set
        };
        match (cur, v) {
            (Set::C, 0..=99) => {
                out.push(b'0' + (v / 10) as u8);
                out.push(b'0' + (v % 10) as u8);
            }
            (Set::A | Set::B, 98) => shift = true,
            (Set::A | Set::B, 99) => set = Set::C,
            (Set::A, 100) | (Set::C, 100) => set = Set::B,
            (Set::B, 101) | (Set::C, 101) => set = Set::A,
            (Set::A, 0..=63) => out.push((v + 32) as u8),
            (Set::A, 64..=95) => out.push((v - 64) as u8),
            (Set::B, 0..=95) => out.push((v + 32) as u8),
            // FNC1..4: carry no text here.
            (_, 96..=97 | 100..=102) => {}
            _ => return None,
        }
    }
    // A control byte (TAB, CR, LF, ESC...) is never text a caller should
    // store or print: set A can encode them, and a forged label would split
    // or forge records in a line-based scan log.  Treat it as a miss.
    (!out.is_empty() && out.iter().all(|&c| (0x20..0x7F).contains(&c))).then_some(out)
}

// ---- EAN-13 / UPC-A ---------------------------------------------------------

/// Run lengths of a 7-module digit pattern (4 runs).
fn bit_runs(bits: u8) -> [u8; 4] {
    let mut out = [0u8; 4];
    let mut k = 0;
    let mut prev = (bits >> 6) & 1;
    out[0] = 1;
    for s in (0..6).rev() {
        let b = (bits >> s) & 1;
        if b == prev {
            out[k] += 1;
        } else {
            k += 1;
            out[k] = 1;
            prev = b;
        }
    }
    out
}

/// (digit, `is_g`) for four quantised runs of the LEFT half, or the digit for
/// the right half when `right`.
fn ean_digit(q: &[u8; 4], right: bool) -> Option<(usize, bool)> {
    for d in 0..10 {
        let l = ean_l_bits(d);
        if bit_runs(l) == *q {
            return Some((d, false));
        }
        if !right {
            let r = !l & 0x7F;
            let g = (0..7).fold(0u8, |acc, k| (acc << 1) | ((r >> k) & 1));
            if bit_runs(g) == *q {
                return Some((d, true));
            }
        }
    }
    None
}

fn try_ean(w: &[u32], i: usize) -> Option<Scan> {
    // 3 + 24 + 5 + 24 + 3 runs.
    if i + 59 > w.len() {
        return None;
    }
    let module = w[i..i + 3].iter().sum::<u32>() / 3;
    if module == 0 || !quiet_ok(w, i, module) {
        return None;
    }
    let mut g = [0u8; 5];
    quantise(&w[i..i + 3], 3, &mut g)?;
    if g[..3] != [1, 1, 1] {
        return None;
    }
    quantise(&w[i + 27..i + 32], 5, &mut g)?;
    if g != [1, 1, 1, 1, 1] {
        return None;
    }
    let mut end = [0u8; 3];
    quantise(&w[i + 56..i + 59], 3, &mut end)?;
    if end != [1, 1, 1] {
        return None;
    }
    let mut digits = [0u8; 13];
    let mut parity = 0u8;
    for k in 0..6 {
        let mut q = [0u8; 4];
        quantise(&w[i + 3 + k * 4..i + 7 + k * 4], 7, &mut q)?;
        let (d, is_g) = ean_digit(&q, false)?;
        digits[1 + k] = d as u8;
        parity = (parity << 1) | u8::from(is_g);
    }
    for k in 0..6 {
        let mut q = [0u8; 4];
        quantise(&w[i + 32 + k * 4..i + 36 + k * 4], 7, &mut q)?;
        let (d, _) = ean_digit(&q, true)?;
        digits[7 + k] = d as u8;
    }
    digits[0] = (0..10).find(|&d| ean_parity(d) == parity)? as u8;
    if super::barcode::ean_check_digit(&digits[..12]) != digits[12] {
        return None;
    }
    let ascii: Vec<u8> = digits.iter().map(|d| b'0' + d).collect();
    // A leading 0 is a UPC-A (12 digits).
    if digits[0] == 0 {
        Some(Scan {
            format: Format::UpcA,
            text: ascii[1..].to_vec(),
        })
    } else {
        Some(Scan {
            format: Format::Ean13,
            text: ascii,
        })
    }
}
