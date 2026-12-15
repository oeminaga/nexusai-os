//! Streaming PNG encoder for screen captures (2026-11-30, `shot screen`,
//! `rec screen`, `gui.screenshot`).  Pure leaf: no kernel imports, host
//! tested in `tests/capture_tests.rs`.
//!
//! Compression: PNG filter "Up" (2) on every row after the first, then a
//! fixed-Huffman deflate block per row whose only back-references are
//! runs (distance 1, length 3..258).  Screens are flat fills and repeated
//! rows, which Up turns into long zero runs, so a 1280x800 UI frame is
//! tens of KiB instead of 3 MB (QEMU 2026-11-30: raw stored frames filled
//! the test disk after one frame).  No dictionary search and no dependency;
//! worst case (noise) is 9 bits per byte.  Every decoder reads it.
//!
//! Streaming: each row becomes one IDAT chunk holding the whole bytes the
//! bit writer produced for it; the leftover bits carry to the next row
//! (IDAT boundaries are arbitrary splits of the zlib stream).  The row
//! count is known from IHDR, so the last row sets BFINAL, flushes the bit
//! buffer and appends adler32 — no look-ahead needed.

use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PngError {
    /// Width or height 0, or a row wider than u32 bytes.
    Size,
    /// `push_row` got a slice that is not width*3 bytes.
    RowLength,
    /// Too many rows pushed, or `finish` before all rows.
    RowCount,
}

/// CRC-32 (ISO-HDLC, the PNG chunk CRC).  Local table so the leaf stays
/// pure; built at compile time.
const CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        t[n] = c;
        n += 1;
    }
    t
};

fn crc_update(mut c: u32, data: &[u8]) -> u32 {
    for &b in data {
        c = CRC_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    c
}

#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    crc_update(0xFFFF_FFFF, data) ^ 0xFFFF_FFFF
}

#[derive(Clone, Copy)]
struct Adler {
    a: u32,
    b: u32,
}

impl Adler {
    fn update(&mut self, data: &[u8]) {
        // 5552 = largest n with 255n(n+1)/2 + (n+1)(65520) < 2^32.
        for chunk in data.chunks(5552) {
            for &x in chunk {
                self.a += u32::from(x);
                self.b += self.a;
            }
            self.a %= 65_521;
            self.b %= 65_521;
        }
    }
    fn value(self) -> u32 {
        (self.b << 16) | self.a
    }
}

#[must_use]
pub fn adler32(data: &[u8]) -> u32 {
    let mut a = Adler { a: 1, b: 0 };
    a.update(data);
    a.value()
}

pub struct PngWriter {
    width: u32,
    height: u32,
    rows: u32,
    adler: Adler,
    prev: Vec<u8>,
    filt: Vec<u8>,
    bits: Bits,
}

/// LSB-first bit writer (deflate order).
struct Bits {
    acc: u64,
    n: u32,
    out: Vec<u8>,
}

impl Bits {
    fn put(&mut self, v: u32, n: u32) {
        self.acc |= u64::from(v) << self.n;
        self.n += n;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }
    /// Huffman codes are defined MSB-first: reverse before `put`.
    fn code(&mut self, code: u32, len: u32) {
        self.put(code.reverse_bits() >> (32 - len), len);
    }
    fn align(&mut self) {
        if self.n > 0 {
            self.put(0, 8 - self.n);
        }
    }
    fn lit(&mut self, v: u32) {
        match v {
            0..=143 => self.code(0x30 + v, 8),
            144..=255 => self.code(0x190 + (v - 144), 9),
            256..=279 => self.code(v - 256, 7),
            _ => self.code(0xC0 + (v - 280), 8),
        }
    }
    /// One match of `len` (3..=258) at distance 1.
    fn run(&mut self, len: u32) {
        const BASE: [u16; 29] = [
            3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99,
            115, 131, 163, 195, 227, 258,
        ];
        const EXTRA: [u8; 29] = [
            0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
        ];
        let i = BASE.iter().rposition(|&b| u32::from(b) <= len).unwrap_or(0);
        self.lit(257 + i as u32);
        if EXTRA[i] > 0 {
            self.put(len - u32::from(BASE[i]), u32::from(EXTRA[i]));
        }
        self.code(0, 5); // distance code 0 = distance 1, no extra bits
    }
}

fn chunk(out: &mut Vec<u8>, ty: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(ty);
    out.extend_from_slice(data);
    let c = crc_update(crc_update(0xFFFF_FFFF, ty), data) ^ 0xFFFF_FFFF;
    out.extend_from_slice(&c.to_be_bytes());
}

impl PngWriter {
    #[must_use]
    pub fn new(width: u32, height: u32) -> PngWriter {
        PngWriter {
            width,
            height,
            rows: 0,
            adler: Adler { a: 1, b: 0 },
            prev: Vec::new(),
            filt: Vec::new(),
            bits: Bits {
                acc: 0,
                n: 0,
                out: Vec::new(),
            },
        }
    }

    /// Byte length of one RGB row (without the filter byte).
    #[must_use]
    pub fn row_bytes(&self) -> usize {
        self.width as usize * 3
    }

    /// PNG signature + IHDR (8-bit RGB, no interlace).
    pub fn header(&mut self, out: &mut Vec<u8>) {
        out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let mut ihdr = [0u8; 13];
        ihdr[..4].copy_from_slice(&self.width.to_be_bytes());
        ihdr[4..8].copy_from_slice(&self.height.to_be_bytes());
        ihdr[8] = 8; // bit depth
        ihdr[9] = 2; // colour type RGB
        chunk(out, b"IHDR", &ihdr);
    }

    /// Append a `tEXt` chunk (2026-12-10, source-image integrity).  Call it
    /// right after `header`: PNG readers only promise to see text chunks
    /// that come before the image data.  `key` must be 1..=79 Latin-1
    /// bytes without NUL and `val` must hold no NUL; anything else is
    /// skipped rather than written as a malformed chunk.
    pub fn text(&self, key: &str, val: &str, out: &mut Vec<u8>) {
        if key.is_empty() || key.len() > 79 || key.contains('\0') || val.contains('\0') {
            return;
        }
        let mut d = Vec::with_capacity(key.len() + 1 + val.len());
        d.extend_from_slice(key.as_bytes());
        d.push(0);
        d.extend_from_slice(val.as_bytes());
        chunk(out, b"tEXt", &d);
    }

    /// Append one IDAT chunk carrying this row (filter byte 0 + `rgb`).
    ///
    /// # Errors
    /// `RowLength` if `rgb` is not width*3 bytes, `RowCount` past height.
    pub fn push_row(&mut self, rgb: &[u8], out: &mut Vec<u8>) -> Result<(), PngError> {
        if self.width == 0 || self.height == 0 {
            return Err(PngError::Size);
        }
        if rgb.len() != self.row_bytes() {
            return Err(PngError::RowLength);
        }
        if self.rows >= self.height {
            return Err(PngError::RowCount);
        }
        let first = self.rows == 0;
        self.rows += 1;
        let last = self.rows == self.height;

        // Filter: None for the first row, Up after it.
        self.filt.clear();
        if first {
            self.filt.push(0);
            self.filt.extend_from_slice(rgb);
        } else {
            self.filt.push(2);
            self.filt
                .extend(rgb.iter().zip(&self.prev).map(|(&c, &u)| c.wrapping_sub(u)));
        }
        self.prev.clear();
        self.prev.extend_from_slice(rgb);
        self.adler.update(&self.filt);

        // One fixed-Huffman block for the row: literal, then distance-1 runs.
        self.bits.put(u32::from(last), 1);
        self.bits.put(1, 2); // BTYPE = 01 (fixed)
        let f = &self.filt;
        let mut i = 0;
        while i < f.len() {
            let b = f[i];
            self.bits.lit(u32::from(b));
            i += 1;
            let mut r = 0usize;
            while i + r < f.len() && f[i + r] == b {
                r += 1;
            }
            while r >= 3 {
                let n = r.min(258);
                // Never leave a 1-2 byte tail that a match cannot carry.
                let n = if r - n > 0 && r - n < 3 { n - 3 } else { n };
                self.bits.run(n as u32);
                i += n;
                r -= n;
            }
        }
        self.bits.lit(256); // end of block
        if last {
            self.bits.align();
            let a = self.adler.value().to_be_bytes();
            self.bits.out.extend_from_slice(&a);
        }

        let start = out.len();
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(b"IDAT");
        if first {
            out.extend_from_slice(&[0x78, 0x01]);
        }
        out.extend_from_slice(&self.bits.out);
        self.bits.out.clear();
        let len = (out.len() - start - 8) as u32;
        out[start..start + 4].copy_from_slice(&len.to_be_bytes());
        let c = crc32(&out[start + 4..]);
        out.extend_from_slice(&c.to_be_bytes());
        Ok(())
    }

    /// IEND.
    ///
    /// # Errors
    /// `RowCount` unless exactly `height` rows were pushed.
    pub fn finish(self, out: &mut Vec<u8>) -> Result<(), PngError> {
        if self.rows != self.height {
            return Err(PngError::RowCount);
        }
        chunk(out, b"IEND", &[]);
        Ok(())
    }
}

/// One-shot encode of a packed RGB888 image.
///
/// # Errors
/// `Size` for a zero dimension, `RowLength` if `rgb` is not w*h*3 bytes.
pub fn encode_rgb(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, PngError> {
    if width == 0 || height == 0 {
        return Err(PngError::Size);
    }
    let row = width as usize * 3;
    if rgb.len() != row * height as usize {
        return Err(PngError::RowLength);
    }
    let mut out = Vec::with_capacity(rgb.len() / 8 + 1024);
    let mut w = PngWriter::new(width, height);
    w.header(&mut out);
    for r in rgb.chunks_exact(row) {
        w.push_row(r, &mut out)?;
    }
    w.finish(&mut out)?;
    Ok(out)
}
