// Minimal baseline JPEG (ITU-T T.81 / ISO 10918-1) decoder for NexusAI OS.
//
// Supported:
//   • SOF0  — baseline DCT only (no progressive / lossless)
//   • YCbCr 4:4:4, 4:2:2, 4:2:0 and greyscale (1-component)
//   • Up to 4 quantisation tables and 8 Huffman tables (4 DC + 4 AC)
//   • JFIF APP0 header (ignored except to confirm JPEG)
//   • DRI / RST restart markers in the RGB888 paths (2026-12-28)
//
// Produces a tightly-packed `alloc::vec::Vec<u8>` of RGB888 samples
// (width * height * 3 bytes) with origin at the top-left corner.
//
// Intentional omissions (uncommon in MJPEG streams):
//   • DRI / RST restart markers in the ARGB paths
//   • CMYK / YCCK colour spaces
//   • Multiple scans

use alloc::vec::Vec;

// ─── Public API ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JpegError {
    InvalidHeader,
    UnsupportedFormat,
    TruncatedData,
    HuffmanOverflow,
    OutputTooSmall,
}

/// Decode a baseline JPEG byte slice into a raw RGB888 buffer.
///
/// Returns `(pixels, width, height)` on success.
pub fn decode(data: &[u8]) -> Result<(Vec<u8>, usize, usize), JpegError> {
    Decoder::new(data)?.decode()
}

/// As [`decode`], but an image whose data ends early or is damaged is an
/// error, not a picture that is black from there on (2026-12-28, for PDFs
/// and DICOM objects).
/// More than `most` pixels are refused before any of them is decoded.
pub fn decode_whole(data: &[u8], most: usize) -> Result<(Vec<u8>, usize, usize), JpegError> {
    let (pixels, w, h, whole) = Decoder::new(data)?.decode_marked(most)?;
    if whole {
        Ok((pixels, w, h))
    } else {
        Err(JpegError::TruncatedData)
    }
}

/// Decode a baseline JPEG byte slice into a caller-provided RGB888 buffer.
///
/// Returns `(width, height)` on success.  The buffer must be large enough
/// to hold `width * height * 3` bytes.
///
/// This variant performs **zero heap allocations**, making it safe to call
/// from contexts where the global allocator lock must be avoided.
pub fn decode_into(data: &[u8], out: &mut [u8]) -> Result<(usize, usize), JpegError> {
    Decoder::new(data)?.decode_to_slice(out)
}

/// Decode a baseline JPEG byte slice directly into a packed ARGB (0xFFRRGGBB)
/// u32 buffer.  Returns `(width, height)` on success.
///
/// The buffer must hold at least `width * height` u32 entries.
/// This avoids the intermediate RGB888 stage and the per-pixel RGB→ARGB
/// conversion in the blit path — one fewer full-frame traversal.
pub fn decode_into_argb(data: &[u8], out: &mut [u32]) -> Result<(usize, usize), JpegError> {
    Decoder::new(data)?.decode_to_argb(out)
}

/// Decode a baseline JPEG byte slice directly into ARGB pixels at a given
/// stride (row spacing in pixels).  The caller provides a buffer starting at
/// the first output pixel; the decoder writes `width` pixels per row
/// separated by `stride_px` pixels.  The buffer must be large enough for
/// `stride_px * (height - 1) + width` u32 entries.
///
/// This enables zero-copy decode into a sub-region of a larger framebuffer.
pub fn decode_into_argb_strided(
    data: &[u8],
    out: &mut [u32],
    stride_px: usize,
) -> Result<(usize, usize), JpegError> {
    Decoder::new(data)?.decode_to_argb_strided(out, stride_px)
}

// ─── Internal structures ──────────────────────────────────────────────────────

const MAX_QUANT: usize = 4;
const MAX_HUFF: usize = 8; // 4 DC (class 0) + 4 AC (class 1)
const MAX_COMP: usize = 3;
const BLOCK: usize = 64;

/// Hard upper bound on either JPEG dimension. Beyond this, allocation math
/// for `width * height * 3` becomes a `DoS` vector (and no real medical-imaging
/// or MJPEG payload we serve exceeds this).
const MAX_JPEG_DIM: usize = 8192;

/// Hard upper bound on total pixel count. 16 MP comfortably covers 4K
/// (3840×2160 ≈ 8.3 MP) and 8K-class still images while keeping the RGB888
/// output buffer below 48 MB.
const MAX_JPEG_PIXELS: usize = 16 * 1024 * 1024;

struct QuantTable {
    q: [u16; BLOCK],
    present: bool,
}

impl QuantTable {
    const fn new() -> Self {
        Self {
            q: [0u16; BLOCK],
            present: false,
        }
    }
}

struct HuffTable {
    sizes: [u8; 17],
    values: [u8; 256],
    // Derived canonical-code lookup
    min_code: [u32; 17],
    max_code: [i32; 17], // -1 if no codes of this length
    val_ptr: [usize; 17],
    /// Fast 12-bit LUT: entry = (symbol << 8) | length.  0 = miss (code > 12 bits).
    fast: [u16; 4096],
    present: bool,
}

impl HuffTable {
    const fn new() -> Self {
        Self {
            sizes: [0u8; 17],
            values: [0u8; 256],
            min_code: [0u32; 17],
            max_code: [-1i32; 17],
            val_ptr: [0usize; 17],
            fast: [0u16; 4096],
            present: false,
        }
    }

    fn build(&mut self) {
        // Phase 1: canonical code tables (unchanged)
        let mut code: u32 = 0;
        let mut vi: usize = 0;
        for l in 1usize..=16 {
            let n = self.sizes[l] as usize;
            if n == 0 {
                self.min_code[l] = 0xFFFF_FFFF;
                self.max_code[l] = -1;
                self.val_ptr[l] = 0;
            } else {
                self.min_code[l] = code;
                self.max_code[l] = (code + n as u32 - 1) as i32;
                self.val_ptr[l] = vi;
                vi += n;
                code += n as u32;
            }
            code <<= 1;
        }

        // Phase 2: build 12-bit fast lookup table (covers ~99.8% of codes)
        self.fast = [0u16; 4096];
        let mut code2: u32 = 0;
        let mut vi2: usize = 0;
        for l in 1usize..=12 {
            let n = self.sizes[l] as usize;
            for s in 0..n {
                let idx = vi2 + s;
                if idx >= 256 {
                    break;
                }
                let sym = self.values[idx];
                // code2 is the canonical code for this symbol at length l.
                // Left-shift to 12 bits and fill remaining bits with all combinations.
                let shift = 12 - l;
                let base = (code2 << shift) as usize;
                let count = 1usize << shift;
                for fill in 0..count {
                    let k = base | fill;
                    if k < 4096 {
                        self.fast[k] = (u16::from(sym) << 8) | (l as u16);
                    }
                }
                code2 += 1;
            }
            vi2 += n;
            code2 <<= 1;
        }
    }

    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn decode(&self, br: &mut BitReader) -> Option<u8> {
        // Pre-fill enough bits for worst-case Huffman code.
        // With the 64-bit accumulator, a single refill fills ~7 bytes;
        // after a successful fast-path decode (≤8 bits) there are usually
        // enough bits left for the next symbol without another refill.
        if !br.ensure(16) {
            return self.decode_slow(br);
        }
        let bits16 = br.peek(16);

        // Fast path: 12-bit LUT covers codes of length 1–12 (~99.8% of symbols).
        let top12 = (bits16 >> 4) as usize;
        let entry = self.fast[top12];
        if entry != 0 {
            let len = (entry & 0xFF) as u8;
            br.consume(len);
            return Some((entry >> 8) as u8);
        }

        // Slow path: canonical decode for lengths 13–16 only (LUT handled 1–12).
        let mut code: u32 = bits16 >> 4; // reuse the 12 bits already examined
        for l in 13..=16usize {
            code = (code << 1) | ((bits16 >> (16 - l)) & 1);
            if self.max_code[l] < 0 {
                continue;
            }
            if code <= self.max_code[l] as u32 {
                let idx = self.val_ptr[l] + (code - self.min_code[l]) as usize;
                br.consume(l as u8);
                return Some(self.values[idx]);
            }
        }
        None
    }

    /// Fallback Huffman decode when fewer than 16 bits remain in the stream.
    fn decode_slow(&self, br: &mut BitReader) -> Option<u8> {
        let mut code: u32 = 0;
        for l in 1..=16usize {
            code = (code << 1) | u32::from(br.next_bit()?);
            if self.max_code[l] < 0 {
                continue;
            }
            if code <= self.max_code[l] as u32 {
                let idx = self.val_ptr[l] + (code - self.min_code[l]) as usize;
                return Some(self.values[idx]);
            }
        }
        None
    }
}

#[derive(Clone, Copy)]
struct Component {
    id: u8,
    q_id: u8,
    dc_huff: u8,
    ac_huff: u8,
    h_samp: u8,
    v_samp: u8,
}

impl Component {
    const fn new() -> Self {
        Self {
            id: 0,
            q_id: 0,
            dc_huff: 0,
            ac_huff: 0,
            h_samp: 1,
            v_samp: 1,
        }
    }
}

// ─── BitReader ────────────────────────────────────────────────────────────────

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    /// Accumulator holding up to 57 valid bits in the MSB positions.
    acc: u64,
    /// Number of valid bits currently in `acc` (0..=57).
    bits: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            acc: 0,
            bits: 0,
        }
    }

    /// Go on behind the next restart marker.  False: there is none here.
    fn restart(&mut self) -> bool {
        self.acc = 0;
        self.bits = 0;
        while let Some(&[a, b]) = self.data.get(self.pos..self.pos + 2) {
            match (a, b) {
                (0xFF, 0xD0..=0xD7) => {
                    self.pos += 2;
                    return true;
                }
                // Fill bytes, or data the last block did not need.
                (0xFF, 0x00 | 0xFF) | (0..=0xFE, _) => self.pos += 1,
                _ => return false,
            }
        }
        false
    }

    /// Load one byte from the JPEG stream into the accumulator,
    /// handling byte-stuffing (0xFF 0x00 → 0xFF).
    /// Returns false on end-of-entropy (real marker or EOF).
    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn load_byte(&mut self) -> bool {
        if self.pos >= self.data.len() {
            return false;
        }
        let b = self.data[self.pos];
        self.pos += 1;
        if b == 0xFF {
            if self.pos < self.data.len() && self.data[self.pos] == 0x00 {
                self.pos += 1;
            } else {
                self.pos -= 1;
                return false;
            }
        }
        self.acc |= u64::from(b) << (56 - self.bits);
        self.bits += 8;
        true
    }

    /// Bulk refill: load up to 4 bytes at once to minimise per-byte overhead.
    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn refill(&mut self) {
        // Load bytes until we have at least 33 bits (enough for any
        // Huffman decode + coefficient read in one shot).
        while self.bits <= 49 {
            if self.pos >= self.data.len() {
                return;
            }
            let b = self.data[self.pos];
            self.pos += 1;
            if b == 0xFF {
                if self.pos < self.data.len() && self.data[self.pos] == 0x00 {
                    self.pos += 1;
                } else {
                    self.pos -= 1;
                    return;
                }
            }
            self.acc |= u64::from(b) << (56 - self.bits);
            self.bits += 8;
        }
    }

    /// Ensure at least `n` bits are available (n ≤ 57).
    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn ensure(&mut self, n: u8) -> bool {
        if self.bits >= n {
            return true;
        }
        self.refill();
        self.bits >= n
    }

    /// Peek at the top `n` bits without consuming them.
    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn peek(&self, n: u8) -> u32 {
        (self.acc >> (64 - n)) as u32
    }

    /// Consume `n` bits from the accumulator.
    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn consume(&mut self, n: u8) {
        self.acc <<= n;
        self.bits -= n;
    }

    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn next_bit(&mut self) -> Option<u8> {
        if !self.ensure(1) {
            return None;
        }
        let bit = (self.acc >> 63) as u8;
        self.acc <<= 1;
        self.bits -= 1;
        Some(bit)
    }

    /// Read `n` bits (n ≤ 16) in one shot — much faster than per-bit loops.
    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn read_bits(&mut self, n: u8) -> Option<u32> {
        if n == 0 {
            return Some(0);
        }
        if !self.ensure(n) {
            return None;
        }
        let v = (self.acc >> (64 - n)) as u32;
        self.acc <<= n;
        self.bits -= n;
        Some(v)
    }
}

/// Extend a magnitude-coded JPEG coefficient to its signed value (T.81 Table F.1).
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
#[allow(clippy::inline_always)]
#[inline(always)]
fn extend(vv: u32, t: u8) -> i32 {
    if t == 0 {
        return 0;
    }
    let vt = 1i32 << (t - 1);
    let v = vv as i32;
    if v < vt {
        v - (2 * vt - 1)
    } else {
        v
    }
}

// ─── Fixed-point 1-D IDCT (Loeffler et al., 1989) ────────────────────────────
//
// All intermediate precision is scaled by 2^13.  The final right-shift is 13.
//
//   c1 = cos(1π/16) × 2^13 ≈ 8035    (used as 4017 for √2-normalised pair)
//   c3 = cos(3π/16) × 2^13 ≈ 6811    (used as 3406 for √2-normalised pair)
//   c5 = cos(5π/16) × 2^13 ≈ 4551    (used as 2276 for √2-normalised pair)
//   c4 = cos(4π/16) × 2^13 ≈ 5793    (used as 2896)
//   c7 = cos(7π/16) × 2^13 ≈ 1598    (used as 799  for √2-normalised pair)
//   c6 = cos(6π/16) × 2^13 ≈ 3134    (used as 1567 for 2-point rotation)
//   c2 = cos(2π/16) × 2^13 ≈ 7568    (used as 3784 for 2-point rotation)
//
// Until 2026-12-28 the odd half used 2896 for c3 and c5 and the even half had
// c2 and c6 exchanged: every picture was off by 7 to 12 levels on average.
// `tests/pdf_text_tests.rs a_jpeg_is_whole_or_missing` holds the numbers.

// ─── NEON-accelerated 2D IDCT ────────────────────────────────────────────────
//
// Processes the full 8×8 block using AArch64 NEON SIMD.
// Strategy: transpose → row-IDCT → transpose → row-IDCT.
// The row IDCT is performed 4 rows at a time, vectorising across rows
// (column k of 4 rows forms one int32x4 lane-vector).

/// NEON-accelerated 2D IDCT on a 64-element i32 block (row-major 8×8).
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
#[allow(clippy::inline_always)]
#[inline(always)]
fn idct_2d(block: &mut [i32; BLOCK]) {
    // Row pass
    idct_rows_neon(block);
    // Transpose so columns become rows
    transpose_8x8_i32(block);
    // Column pass (on transposed data)
    idct_rows_neon(block);
    // Transpose back
    transpose_8x8_i32(block);
}

/// Perform 1-D IDCT on all 8 rows using NEON, 4 rows at a time.
/// Vectorises across rows: column k of 4 rows → one int32x4 register.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
#[allow(clippy::inline_always)]
#[inline(always)]
fn idct_rows_neon(block: &mut [i32; BLOCK]) {
    for batch in 0..2usize {
        let base = batch * 32; // 4 rows × 8 elements
        let ptr = block.as_mut_ptr();
        // Safety: NEON asm over the stack block/slices above; loads/stores stay within them (see the layout notes); register-only otherwise.
        unsafe {
            core::arch::asm!(
                // Load 4 rows into v0..v7 (2 regs per row)
                "ld1 {{v0.4s, v1.4s}}, [{r0}]",
                "ld1 {{v2.4s, v3.4s}}, [{r1}]",
                "ld1 {{v4.4s, v5.4s}}, [{r2}]",
                "ld1 {{v6.4s, v7.4s}}, [{r3}]",

                // ── Transpose 4×4 left half (cols 0-3) ──
                "trn1 v16.4s, v0.4s, v2.4s",
                "trn2 v17.4s, v0.4s, v2.4s",
                "trn1 v18.4s, v4.4s, v6.4s",
                "trn2 v19.4s, v4.4s, v6.4s",
                "trn1 v20.2d, v16.2d, v18.2d",  // s0
                "trn2 v22.2d, v16.2d, v18.2d",  // s2
                "trn1 v21.2d, v17.2d, v19.2d",  // s1
                "trn2 v23.2d, v17.2d, v19.2d",  // s3

                // ── Transpose 4×4 right half (cols 4-7) ──
                "trn1 v16.4s, v1.4s, v3.4s",
                "trn2 v17.4s, v1.4s, v3.4s",
                "trn1 v18.4s, v5.4s, v7.4s",
                "trn2 v19.4s, v5.4s, v7.4s",
                "trn1 v24.2d, v16.2d, v18.2d",  // s4
                "trn2 v26.2d, v16.2d, v18.2d",  // s6
                "trn1 v25.2d, v17.2d, v19.2d",  // s5
                "trn2 v27.2d, v17.2d, v19.2d",  // s7

                // s0=v20, s1=v21, s2=v22, s3=v23, s4=v24, s5=v25, s6=v26, s7=v27

                // ── Load constants ──
                "mov w8, #2896",
                "dup v0.4s, w8",
                "mov w8, #1567",
                "dup v1.4s, w8",
                "mov w8, #3784",
                "dup v2.4s, w8",
                "mov w8, #4017",
                "dup v3.4s, w8",
                "mov w8, #799",
                "dup v4.4s, w8",
                "mov w8, #4096",
                "dup v5.4s, w8",
                "mov w8, #3406",
                "dup v6.4s, w8",
                "mov w8, #2276",
                "dup v7.4s, w8",

                // ── Even butterfly ──
                "mul v8.4s, v20.4s, v0.4s",      // x0 = s0*2896
                "mul v9.4s, v24.4s, v0.4s",      // x1 = s4*2896
                "mul v10.4s, v22.4s, v1.4s",     // x2 = s2*1567
                "mls v10.4s, v26.4s, v2.4s",     //    - s6*3784
                "mul v11.4s, v22.4s, v2.4s",     // x3 = s2*3784
                "mla v11.4s, v26.4s, v1.4s",     //    + s6*1567
                "add v12.4s, v8.4s, v9.4s",      // a
                "sub v13.4s, v8.4s, v9.4s",      // b
                "add v28.4s, v12.4s, v11.4s",    // c = a+x3
                "sub v29.4s, v12.4s, v11.4s",    // d = a-x3
                "add v30.4s, v13.4s, v10.4s",    // e = b+x2
                "sub v31.4s, v13.4s, v10.4s",    // f = b-x2

                // ── Odd butterfly ──
                "mul v15.4s, v21.4s, v3.4s",     // j = s1*4017
                "mla v15.4s, v23.4s, v6.4s",     //    + s3*3406
                "mla v15.4s, v25.4s, v7.4s",     //    + s5*2276
                "mla v15.4s, v27.4s, v4.4s",     //    + s7*799
                "mul v17.4s, v21.4s, v6.4s",     // l = s1*3406
                "mls v17.4s, v23.4s, v4.4s",     //    - s3*799
                "mls v17.4s, v25.4s, v3.4s",     //    - s5*4017
                "mls v17.4s, v27.4s, v7.4s",     //    - s7*2276
                "mul v16.4s, v21.4s, v7.4s",     // k = s1*2276
                "mls v16.4s, v23.4s, v3.4s",     //    - s3*4017
                "mla v16.4s, v25.4s, v4.4s",     //    + s5*799
                "mla v16.4s, v27.4s, v6.4s",     //    + s7*3406
                "mul v18.4s, v21.4s, v4.4s",     // hi = s1*799
                "mls v18.4s, v23.4s, v7.4s",     //    - s3*2276
                "mla v18.4s, v25.4s, v6.4s",     //    + s5*3406
                "mls v18.4s, v27.4s, v3.4s",     //    - s7*4017

                "add v20.4s, v28.4s, v15.4s",    // c+j
                "add v20.4s, v20.4s, v5.4s",
                "sshr v20.4s, v20.4s, #13",
                "add v21.4s, v30.4s, v17.4s",    // e+l
                "add v21.4s, v21.4s, v5.4s",
                "sshr v21.4s, v21.4s, #13",
                "add v22.4s, v31.4s, v16.4s",    // f+k
                "add v22.4s, v22.4s, v5.4s",
                "sshr v22.4s, v22.4s, #13",
                "add v23.4s, v29.4s, v18.4s",    // d+hi
                "add v23.4s, v23.4s, v5.4s",
                "sshr v23.4s, v23.4s, #13",
                "sub v24.4s, v29.4s, v18.4s",    // d-hi
                "add v24.4s, v24.4s, v5.4s",
                "sshr v24.4s, v24.4s, #13",
                "sub v25.4s, v31.4s, v16.4s",    // f-k
                "add v25.4s, v25.4s, v5.4s",
                "sshr v25.4s, v25.4s, #13",
                "sub v26.4s, v30.4s, v17.4s",    // e-l
                "add v26.4s, v26.4s, v5.4s",
                "sshr v26.4s, v26.4s, #13",
                "sub v27.4s, v28.4s, v15.4s",    // c-j
                "add v27.4s, v27.4s, v5.4s",
                "sshr v27.4s, v27.4s, #13",

                // ── Un-transpose cols back to row-major ──
                // Left half → rows[0..3][0..3]
                "trn1 v0.4s, v20.4s, v21.4s",
                "trn2 v1.4s, v20.4s, v21.4s",
                "trn1 v2.4s, v22.4s, v23.4s",
                "trn2 v3.4s, v22.4s, v23.4s",
                "trn1 v8.2d, v0.2d, v2.2d",
                "trn2 v10.2d, v0.2d, v2.2d",
                "trn1 v9.2d, v1.2d, v3.2d",
                "trn2 v11.2d, v1.2d, v3.2d",
                // Right half → rows[0..3][4..7]
                "trn1 v0.4s, v24.4s, v25.4s",
                "trn2 v1.4s, v24.4s, v25.4s",
                "trn1 v2.4s, v26.4s, v27.4s",
                "trn2 v3.4s, v26.4s, v27.4s",
                "trn1 v12.2d, v0.2d, v2.2d",
                "trn2 v14.2d, v0.2d, v2.2d",
                "trn1 v13.2d, v1.2d, v3.2d",
                "trn2 v15.2d, v1.2d, v3.2d",

                // ── Store 4 rows: row0={v8,v12}, row1={v9,v13}, ... ──
                "stp q8,  q12, [{r0}]",
                "stp q9,  q13, [{r1}]",
                "stp q10, q14, [{r2}]",
                "stp q11, q15, [{r3}]",

                r0 = in(reg) ptr.add(base),
                r1 = in(reg) ptr.add(base + 8),
                r2 = in(reg) ptr.add(base + 16),
                r3 = in(reg) ptr.add(base + 24),
                out("w8") _,
                out("v0") _, out("v1") _, out("v2") _, out("v3") _,
                out("v4") _, out("v5") _, out("v6") _, out("v7") _,
                out("v8") _, out("v9") _, out("v10") _, out("v11") _,
                out("v12") _, out("v13") _, out("v14") _, out("v15") _,
                out("v16") _, out("v17") _, out("v18") _, out("v19") _,
                out("v20") _, out("v21") _, out("v22") _, out("v23") _,
                out("v24") _, out("v25") _, out("v26") _, out("v27") _,
                out("v28") _, out("v29") _, out("v30") _, out("v31") _,
                options(nostack),
            );
        }
    }
}

/// Transpose an 8×8 matrix of i32 in-place using NEON.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
#[allow(clippy::inline_always)]
#[inline(always)]
fn transpose_8x8_i32(block: &mut [i32; BLOCK]) {
    // Transpose via two 4×8 halves then swap quadrants.
    // Uses TRN1/TRN2 instructions on .4s and .2d granularity.
    let ptr = block.as_mut_ptr();
    // Safety: NEON asm over the stack block/slices above; loads/stores stay within them (see the layout notes); register-only otherwise.
    unsafe {
        core::arch::asm!(
            // Load all 8 rows (each row = 2 × v regs of .4s)
            // Row k at ptr + k*32 bytes (8 × i32 × 4 bytes)
            "mov x9, {ptr}",
            "ld1 {{v0.4s, v1.4s}}, [x9]",      // row 0
            "add x9, x9, #32",
            "ld1 {{v2.4s, v3.4s}}, [x9]",      // row 1
            "add x9, x9, #32",
            "ld1 {{v4.4s, v5.4s}}, [x9]",      // row 2
            "add x9, x9, #32",
            "ld1 {{v6.4s, v7.4s}}, [x9]",      // row 3
            "add x9, x9, #32",
            "ld1 {{v8.4s, v9.4s}}, [x9]",      // row 4
            "add x9, x9, #32",
            "ld1 {{v10.4s, v11.4s}}, [x9]",    // row 5
            "add x9, x9, #32",
            "ld1 {{v12.4s, v13.4s}}, [x9]",    // row 6
            "add x9, x9, #32",
            "ld1 {{v14.4s, v15.4s}}, [x9]",    // row 7

            // ── Transpose top-left 4×4 (cols 0-3, rows 0-3): v0,v2,v4,v6 ──
            "trn1 v16.4s, v0.4s, v2.4s",
            "trn2 v17.4s, v0.4s, v2.4s",
            "trn1 v18.4s, v4.4s, v6.4s",
            "trn2 v19.4s, v4.4s, v6.4s",
            "trn1 v0.2d, v16.2d, v18.2d",
            "trn2 v4.2d, v16.2d, v18.2d",
            "trn1 v2.2d, v17.2d, v19.2d",
            "trn2 v6.2d, v17.2d, v19.2d",

            // ── Transpose top-right 4×4 (cols 4-7, rows 0-3): v1,v3,v5,v7 ──
            "trn1 v16.4s, v1.4s, v3.4s",
            "trn2 v17.4s, v1.4s, v3.4s",
            "trn1 v18.4s, v5.4s, v7.4s",
            "trn2 v19.4s, v5.4s, v7.4s",
            "trn1 v1.2d, v16.2d, v18.2d",
            "trn2 v5.2d, v16.2d, v18.2d",
            "trn1 v3.2d, v17.2d, v19.2d",
            "trn2 v7.2d, v17.2d, v19.2d",

            // ── Transpose bottom-left 4×4 (cols 0-3, rows 4-7): v8,v10,v12,v14 ──
            "trn1 v16.4s, v8.4s, v10.4s",
            "trn2 v17.4s, v8.4s, v10.4s",
            "trn1 v18.4s, v12.4s, v14.4s",
            "trn2 v19.4s, v12.4s, v14.4s",
            "trn1 v8.2d, v16.2d, v18.2d",
            "trn2 v12.2d, v16.2d, v18.2d",
            "trn1 v10.2d, v17.2d, v19.2d",
            "trn2 v14.2d, v17.2d, v19.2d",

            // ── Transpose bottom-right 4×4 (cols 4-7, rows 4-7): v9,v11,v13,v15 ──
            "trn1 v16.4s, v9.4s, v11.4s",
            "trn2 v17.4s, v9.4s, v11.4s",
            "trn1 v18.4s, v13.4s, v15.4s",
            "trn2 v19.4s, v13.4s, v15.4s",
            "trn1 v9.2d, v16.2d, v18.2d",
            "trn2 v13.2d, v16.2d, v18.2d",
            "trn1 v11.2d, v17.2d, v19.2d",
            "trn2 v15.2d, v17.2d, v19.2d",

            // ── Swap off-diagonal quadrants ──
            // Top-right (v1,v3,v5,v7) ↔ bottom-left (v8,v10,v12,v14)
            "mov v16.16b, v1.16b",
            "mov v1.16b, v8.16b",
            "mov v8.16b, v16.16b",
            "mov v16.16b, v3.16b",
            "mov v3.16b, v10.16b",
            "mov v10.16b, v16.16b",
            "mov v16.16b, v5.16b",
            "mov v5.16b, v12.16b",
            "mov v12.16b, v16.16b",
            "mov v16.16b, v7.16b",
            "mov v7.16b, v14.16b",
            "mov v14.16b, v16.16b",

            // ── Store all 8 transposed rows ──
            "mov x9, {ptr}",
            "st1 {{v0.4s, v1.4s}}, [x9]",
            "add x9, x9, #32",
            "st1 {{v2.4s, v3.4s}}, [x9]",
            "add x9, x9, #32",
            "st1 {{v4.4s, v5.4s}}, [x9]",
            "add x9, x9, #32",
            "st1 {{v6.4s, v7.4s}}, [x9]",
            "add x9, x9, #32",
            "st1 {{v8.4s, v9.4s}}, [x9]",
            "add x9, x9, #32",
            "st1 {{v10.4s, v11.4s}}, [x9]",
            "add x9, x9, #32",
            "st1 {{v12.4s, v13.4s}}, [x9]",
            "add x9, x9, #32",
            "st1 {{v14.4s, v15.4s}}, [x9]",
            ptr = in(reg) ptr,
            out("x9") _,
            out("v0") _, out("v1") _, out("v2") _, out("v3") _,
            out("v4") _, out("v5") _, out("v6") _, out("v7") _,
            out("v8") _, out("v9") _, out("v10") _, out("v11") _,
            out("v12") _, out("v13") _, out("v14") _, out("v15") _,
            out("v16") _, out("v17") _, out("v18") _, out("v19") _,
            options(nostack),
        );
    }
}

// ─── YCbCr → RGB (BT.601 / JFIF default) ────────────────────────────────────

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
#[allow(clippy::inline_always)]
#[inline(always)]
fn clamp_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
#[allow(clippy::inline_always)]
#[inline(always)]
fn ycbcr_to_rgb(y: i32, cb: i32, cr: i32) -> (u8, u8, u8) {
    let cb = cb.wrapping_sub(128);
    let cr = cr.wrapping_sub(128);
    // Wrapping: a hostile file can hold any coefficient, and overflow checks
    // of a debug kernel would reset the device (2026-12-28).
    let mul = |v: i32, by: i32| v.wrapping_mul(by).wrapping_add(2048);
    let r = y.wrapping_add(mul(cr, 5742) >> 12);
    let g = y.wrapping_sub(mul(cb, 1409).wrapping_add(cr.wrapping_mul(2926)) >> 12);
    let b = y.wrapping_add(mul(cb, 7258) >> 12);
    (clamp_u8(r), clamp_u8(g), clamp_u8(b))
}

/// NEON-accelerated YCbCr→ARGB conversion for 4 pixels at a time.
/// Writes 4 × u32 (0xFFRRGGBB) to `dst`.
/// `y`, `cb`, `cr` are 4-element slices of sample values (already +128).
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
#[allow(clippy::inline_always)]
#[inline(always)]
fn ycbcr_to_argb_neon4(y: &[i32], cb: &[i32], cr: &[i32], dst: &mut [u32]) {
    // Safety: NEON asm over the stack block/slices above; loads/stores stay within them (see the layout notes); register-only otherwise.
    unsafe {
        core::arch::asm!(
            // Load 4 Y, Cb, Cr values as int32x4
            "ld1 {{v0.4s}}, [{y_ptr}]",     // Y
            "ld1 {{v1.4s}}, [{cb_ptr}]",    // Cb
            "ld1 {{v2.4s}}, [{cr_ptr}]",    // Cr

            // cb = Cb - 128, cr = Cr - 128
            "mov w8, #128",
            "dup v3.4s, w8",
            "sub v1.4s, v1.4s, v3.4s",     // cb
            "sub v2.4s, v2.4s, v3.4s",     // cr

            // BT.601 fixed-point (12-bit):
            //   R = Y + (5742*cr + 2048) >> 12
            //   G = Y - (1409*cb + 2926*cr + 2048) >> 12
            //   B = Y + (7258*cb + 2048) >> 12
            "mov w8, #2048",
            "dup v16.4s, w8",              // rounding

            // R channel
            "mov w8, #5742",
            "dup v4.4s, w8",
            "mul v5.4s, v2.4s, v4.4s",    // 5742*cr
            "add v5.4s, v5.4s, v16.4s",   // + 2048
            "sshr v5.4s, v5.4s, #12",     // >> 12
            "add v5.4s, v0.4s, v5.4s",    // Y + ...

            // G channel
            "mov w8, #1409",
            "dup v6.4s, w8",
            "mov w8, #2926",
            "dup v7.4s, w8",
            "mul v8.4s, v1.4s, v6.4s",    // 1409*cb
            "mla v8.4s, v2.4s, v7.4s",    // + 2926*cr
            "add v8.4s, v8.4s, v16.4s",   // + 2048
            "sshr v8.4s, v8.4s, #12",     // >> 12
            "sub v8.4s, v0.4s, v8.4s",    // Y - ...

            // B channel
            "mov w8, #7258",
            "dup v9.4s, w8",
            "mul v10.4s, v1.4s, v9.4s",   // 7258*cb
            "add v10.4s, v10.4s, v16.4s", // + 2048
            "sshr v10.4s, v10.4s, #12",   // >> 12
            "add v10.4s, v0.4s, v10.4s",  // Y + ...

            // Clamp to [0, 255] — narrow i32 → i16 → u8 with saturation
            // SQXTN saturates i32→i16, SQXTUN saturates i16→u8(unsigned)
            "sqxtn v5.4h, v5.4s",          // R: i32→i16 sat
            "sqxtn v8.4h, v8.4s",          // G: i32→i16 sat
            "sqxtn v10.4h, v10.4s",        // B: i32→i16 sat
            "sqxtun v5.8b, v5.8h",         // R: i16→u8 sat (lower 4 valid)
            "sqxtun v8.8b, v8.8h",         // G: i16→u8 sat
            "sqxtun v10.8b, v10.8h",       // B: i16→u8 sat

            // Pack as 0xFFRRGGBB (little-endian u32 = [B, G, R, 0xFF] bytes)
            // We need: byte0=B, byte1=G, byte2=R, byte3=0xFF per pixel
            "movi v11.8b, #0xFF",          // alpha
            // ZIP to interleave: first B+G → v12, then R+A → v13, then merge
            "zip1 v12.8b, v10.8b, v8.8b",  // [B0,G0,B1,G1,B2,G2,B3,G3]
            "zip1 v13.8b, v5.8b, v11.8b",  // [R0,FF,R1,FF,R2,FF,R3,FF]
            "zip1 v14.4h, v12.4h, v13.4h", // [B0,G0,R0,FF, B1,G1,R1,FF]
            "zip2 v15.4h, v12.4h, v13.4h", // [B2,G2,R2,FF, B3,G3,R3,FF]

            // Store 4 ARGB pixels
            "stp d14, d15, [{dst}]",

            y_ptr = in(reg) y.as_ptr(),
            cb_ptr = in(reg) cb.as_ptr(),
            cr_ptr = in(reg) cr.as_ptr(),
            dst = in(reg) dst.as_mut_ptr(),
            out("w8") _,
            out("v0") _, out("v1") _, out("v2") _, out("v3") _,
            out("v4") _, out("v5") _, out("v6") _, out("v7") _,
            out("v8") _, out("v9") _, out("v10") _, out("v11") _,
            out("v12") _, out("v13") _, out("v14") _, out("v15") _,
            out("v16") _,
            options(nostack),
        );
    }
}

/// NEON-accelerated YCbCr→ARGB for 8 pixels in a 4:2:0 MCU row.
///
/// `y8`: 8 contiguous luma samples (i32×8).
/// `cb4` / `cr4`: 4 chroma samples each — cb4[k] and cr4[k] serve luma[2k] and luma[2k+1].
/// `dst`: output for 8 × `0xFF_RR_GG_BB` u32 values.
///
/// BT.601 fixed-point (12-bit fraction) identical to `ycbcr_to_argb_neon4`.
/// Processing 8 pixels at once loads the 6 NEON constants only once instead of twice,
/// halving the constant-setup overhead for the innermost 4:2:0 loop.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
#[allow(clippy::inline_always)]
#[inline(always)]
fn ycbcr_to_argb_neon8_420(y8: &[i32], cb4: &[i32], cr4: &[i32], dst: &mut [u32]) {
    // Safety: NEON asm over the stack block/slices above; loads/stores stay within them (see the layout notes); register-only otherwise.
    unsafe {
        core::arch::asm!(
            // ── Load 8 Y values as two int32x4 ──────────────────────────────
            "ld1 {{v0.4s}}, [{y}]",
            "ldr q1, [{y}, #16]",
            // ── Load 4 Cb and 4 Cr values ───────────────────────────────────
            "ld1 {{v2.4s}}, [{cb}]",
            "ld1 {{v3.4s}}, [{cr}]",
            // ── Expand chroma: each sample serves 2 luma pixels ─────────────
            // zip1 .4s interleaves the lower 2 lanes of both operands.
            // With Vn = Vm = v2 = [c0,c1,c2,c3]: result = [c0,c0,c1,c1]
            "zip1 v4.4s, v2.4s, v2.4s",       // cb_lo = [cb0,cb0,cb1,cb1]
            "zip2 v5.4s, v2.4s, v2.4s",       // cb_hi = [cb2,cb2,cb3,cb3]
            "zip1 v6.4s, v3.4s, v3.4s",       // cr_lo = [cr0,cr0,cr1,cr1]
            "zip2 v7.4s, v3.4s, v3.4s",       // cr_hi = [cr2,cr2,cr3,cr3]
            // ── Load BT.601 constants once for all 8 pixels ─────────────────
            "movi v16.4s, #128",               // Cb/Cr level-shift by 128
            "mov w9, #2048",  "dup v17.4s, w9",  // rounding bias (1<<11)
            "mov w9, #5742",  "dup v18.4s, w9",  // R: cr coefficient
            "mov w9, #1409",  "dup v19.4s, w9",  // G: cb coefficient
            "mov w9, #2926",  "dup v20.4s, w9",  // G: cr coefficient
            "mov w9, #7258",  "dup v21.4s, w9",  // B: cb coefficient
            // ── Lo half: pixels 0-3 ─────────────────────────────────────────
            "sub v8.4s, v4.4s, v16.4s",       // cb_lo_adj = cb_lo - 128
            "sub v9.4s, v6.4s, v16.4s",       // cr_lo_adj = cr_lo - 128
            // R_lo = Y_lo + (5742*cr_lo_adj + 2048) >> 12
            "mul v22.4s, v9.4s, v18.4s",
            "add v22.4s, v22.4s, v17.4s",
            "sshr v22.4s, v22.4s, #12",
            "add v22.4s, v0.4s, v22.4s",
            // G_lo = Y_lo - (1409*cb_lo_adj + 2926*cr_lo_adj + 2048) >> 12
            "mul v23.4s, v8.4s, v19.4s",
            "mla v23.4s, v9.4s, v20.4s",
            "add v23.4s, v23.4s, v17.4s",
            "sshr v23.4s, v23.4s, #12",
            "sub v23.4s, v0.4s, v23.4s",
            // B_lo = Y_lo + (7258*cb_lo_adj + 2048) >> 12
            "mul v24.4s, v8.4s, v21.4s",
            "add v24.4s, v24.4s, v17.4s",
            "sshr v24.4s, v24.4s, #12",
            "add v24.4s, v0.4s, v24.4s",
            // Clamp lo: i32 → i16 (signed sat) → u8 (unsigned sat)
            "sqxtn v22.4h, v22.4s",
            "sqxtn v23.4h, v23.4s",
            "sqxtn v24.4h, v24.4s",
            "sqxtun v22.8b, v22.8h",
            "sqxtun v23.8b, v23.8h",
            "sqxtun v24.8b, v24.8h",
            // Pack lo as 0xFF_RR_GG_BB (little-endian: B, G, R, 0xFF per pixel)
            "movi v25.8b, #0xFF",
            "zip1 v26.8b, v24.8b, v23.8b",    // [B0,G0,B1,G1,B2,G2,B3,G3]
            "zip1 v27.8b, v22.8b, v25.8b",    // [R0,FF,R1,FF,R2,FF,R3,FF]
            "zip1 v28.4h, v26.4h, v27.4h",    // px0={B0G0R0FF}, px1={B1G1R1FF}
            "zip2 v29.4h, v26.4h, v27.4h",    // px2={B2G2R2FF}, px3={B3G3R3FF}
            "stp d28, d29, [{dst}]",           // store pixels 0-3
            // ── Hi half: pixels 4-7 ─────────────────────────────────────────
            // v5=cb_hi, v7=cr_hi, v1=y_hi still valid; reuse v0 and v2
            "sub v0.4s, v5.4s, v16.4s",       // cb_hi_adj (reuse v0)
            "sub v2.4s, v7.4s, v16.4s",       // cr_hi_adj (reuse v2)
            // R_hi
            "mul v22.4s, v2.4s, v18.4s",
            "add v22.4s, v22.4s, v17.4s",
            "sshr v22.4s, v22.4s, #12",
            "add v22.4s, v1.4s, v22.4s",
            // G_hi
            "mul v23.4s, v0.4s, v19.4s",
            "mla v23.4s, v2.4s, v20.4s",
            "add v23.4s, v23.4s, v17.4s",
            "sshr v23.4s, v23.4s, #12",
            "sub v23.4s, v1.4s, v23.4s",
            // B_hi
            "mul v24.4s, v0.4s, v21.4s",
            "add v24.4s, v24.4s, v17.4s",
            "sshr v24.4s, v24.4s, #12",
            "add v24.4s, v1.4s, v24.4s",
            // Clamp hi
            "sqxtn v22.4h, v22.4s",
            "sqxtn v23.4h, v23.4s",
            "sqxtn v24.4h, v24.4s",
            "sqxtun v22.8b, v22.8h",
            "sqxtun v23.8b, v23.8h",
            "sqxtun v24.8b, v24.8h",
            // Pack hi (v25 = alpha 0xFF still valid)
            "zip1 v26.8b, v24.8b, v23.8b",
            "zip1 v27.8b, v22.8b, v25.8b",
            "zip1 v28.4h, v26.4h, v27.4h",
            "zip2 v29.4h, v26.4h, v27.4h",
            "stp d28, d29, [{dst}, #16]",      // store pixels 4-7
            y   = in(reg) y8.as_ptr(),
            cb  = in(reg) cb4.as_ptr(),
            cr  = in(reg) cr4.as_ptr(),
            dst = in(reg) dst.as_mut_ptr(),
            out("w9") _,
            out("v0") _, out("v1") _, out("v2") _, out("v3") _,
            out("v4") _, out("v5") _, out("v6") _, out("v7") _,
            out("v8") _, out("v9") _,
            out("v16") _, out("v17") _, out("v18") _, out("v19") _,
            out("v20") _, out("v21") _,
            out("v22") _, out("v23") _, out("v24") _, out("v25") _,
            out("v26") _, out("v27") _, out("v28") _, out("v29") _,
            options(nostack),
        );
    }
}

/// NEON-accelerated dequantise: block[z] * qt[z] for 64 elements, 4 at a time.
/// Then scatter via zigzag into `out`.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
#[allow(clippy::inline_always)]
#[inline(always)]
fn dequant_zigzag_neon(block: &[i32; BLOCK], qt: &[u16; BLOCK], out: &mut [i32; BLOCK]) {
    // Vectorise the multiply in z-order (4-wide), then scatter.
    // The scatter is still scalar (zigzag indices are irregular),
    // but the 64 multiplies are reduced to 16 NEON MUL ops.
    let mut dequant = [0i32; BLOCK];
    let bptr = block.as_ptr();
    let qptr = qt.as_ptr();
    let dptr = dequant.as_mut_ptr();
    // Safety: NEON asm over the stack block/slices above; loads/stores stay within them (see the layout notes); register-only otherwise.
    unsafe {
        core::arch::asm!(
            // Process 64 elements in chunks of 4:
            //   load 4 × i32 from block
            //   load 4 × u16 from qt, widen to i32
            //   multiply, store
            "mov x9, #0",                   // loop counter (0..16)
            "2:",
            "lsl x10, x9, #4",             // byte offset for block (4 × i32 = 16 bytes)
            "ldr q0, [{bptr}, x10]",        // 4 × i32 from block
            "lsl x11, x9, #3",             // byte offset for qt (4 × u16 = 8 bytes)
            "ldr d1, [{qptr}, x11]",        // 4 × u16 from qt
            "ushll v1.4s, v1.4h, #0",      // widen u16→u32 (= i32 since values are positive)
            "mul v2.4s, v0.4s, v1.4s",     // block[z] * qt[z]
            "str q2, [{dptr}, x10]",        // store to dequant
            "add x9, x9, #1",
            "cmp x9, #16",
            "b.lt 2b",
            bptr = in(reg) bptr,
            qptr = in(reg) qptr,
            dptr = in(reg) dptr,
            out("x9") _, out("x10") _, out("x11") _,
            out("v0") _, out("v1") _, out("v2") _,
            options(nostack),
        );
    }
    // Scatter via zigzag (scalar — irregular permutation)
    for (z, &nat) in ZZ_IDX.iter().enumerate() {
        out[nat as usize] = dequant[z];
    }
}

// ─── Decoder ──────────────────────────────────────────────────────────────────

struct Decoder<'a> {
    data: &'a [u8],
    pos: usize,
    width: usize,
    height: usize,
    n_comp: usize,
    comps: [Component; MAX_COMP],
    qtables: [QuantTable; MAX_QUANT],
    htables: [HuffTable; MAX_HUFF],
    max_h_samp: u8,
    max_v_samp: u8,
    /// MCUs between two restart markers, 0 = none.
    restart: usize,
}

impl<'a> Decoder<'a> {
    fn new(data: &'a [u8]) -> Result<Self, JpegError> {
        if data.len() < 2 || data[0] != 0xFF || data[1] != 0xD8 {
            return Err(JpegError::InvalidHeader);
        }
        Ok(Self {
            data,
            pos: 2,
            width: 0,
            height: 0,
            n_comp: 0,
            comps: [Component::new(); MAX_COMP],
            qtables: [
                QuantTable::new(),
                QuantTable::new(),
                QuantTable::new(),
                QuantTable::new(),
            ],
            htables: [
                HuffTable::new(),
                HuffTable::new(),
                HuffTable::new(),
                HuffTable::new(),
                HuffTable::new(),
                HuffTable::new(),
                HuffTable::new(),
                HuffTable::new(),
            ],
            max_h_samp: 1,
            max_v_samp: 1,
            restart: 0,
        })
    }

    fn read_u8(&mut self) -> Option<u8> {
        let v = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(v)
    }

    fn read_u16_be(&mut self) -> Option<u16> {
        let hi = u16::from(self.read_u8()?);
        let lo = u16::from(self.read_u8()?);
        Some((hi << 8) | lo)
    }

    fn read_segment(&mut self) -> Option<(u8, &'a [u8])> {
        loop {
            // Find 0xFF prefix
            while self.pos < self.data.len() && self.data[self.pos] != 0xFF {
                self.pos += 1;
            }
            self.pos += 1; // consume 0xFF
                           // Skip padding 0xFF bytes
            let marker = loop {
                let m = self.read_u8()?;
                if m != 0xFF {
                    break m;
                }
            };
            match marker {
                0xD8 | 0xD9 => return Some((marker, &[])),
                0x00 | 0xD0..=0xD7 => continue, // stuffed byte; RST markers
                _ => {}
            }
            let len = self.read_u16_be()? as usize;
            if len < 2 {
                return None;
            }
            let payload_len = len - 2;
            let start = self.pos;
            let end = start + payload_len;
            if end > self.data.len() {
                return None;
            }
            self.pos = end;
            return Some((marker, &self.data[start..end]));
        }
    }

    fn parse_dqt(&mut self, seg: &[u8]) -> Result<(), JpegError> {
        let mut i = 0;
        while i < seg.len() {
            let b = *seg.get(i).ok_or(JpegError::TruncatedData)?;
            i += 1;
            let precision = (b >> 4) & 0x0F;
            // T.81: only Pq=0 (8-bit) and Pq=1 (16-bit) are defined; reject 2..=15.
            if precision > 1 {
                return Err(JpegError::InvalidHeader);
            }
            let table_id = (b & 0x0F) as usize;
            if table_id >= MAX_QUANT {
                return Err(JpegError::UnsupportedFormat);
            }
            let qt = &mut self.qtables[table_id];
            qt.present = true;
            for k in 0..BLOCK {
                qt.q[k] = if precision == 0 {
                    let v = u16::from(*seg.get(i).ok_or(JpegError::TruncatedData)?);
                    i += 1;
                    v
                } else {
                    let hi = u16::from(*seg.get(i).ok_or(JpegError::TruncatedData)?);
                    let lo = u16::from(*seg.get(i + 1).ok_or(JpegError::TruncatedData)?);
                    i += 2;
                    (hi << 8) | lo
                };
            }
        }
        Ok(())
    }

    fn parse_sof0(&mut self, seg: &[u8]) -> Result<(), JpegError> {
        if seg.len() < 6 {
            return Err(JpegError::TruncatedData);
        }
        self.height = ((seg[1] as usize) << 8) | seg[2] as usize;
        self.width = ((seg[3] as usize) << 8) | seg[4] as usize;
        // Reject pathological dimensions before any allocation math.
        // 8192×8192 is well above any sensor/MJPEG payload we expect to handle
        // and keeps width*height*3 inside MAX_JPEG_PIXELS budgeting.
        if self.width > MAX_JPEG_DIM || self.height > MAX_JPEG_DIM {
            return Err(JpegError::InvalidHeader);
        }
        self.n_comp = seg[5] as usize;
        if self.n_comp != 1 && self.n_comp != 3 {
            return Err(JpegError::UnsupportedFormat);
        }
        if seg.len() < 6 + self.n_comp * 3 {
            return Err(JpegError::TruncatedData);
        }
        let (mut max_h, mut max_v) = (1u8, 1u8);
        for c in 0..self.n_comp {
            let base = 6 + c * 3;
            self.comps[c].id = seg[base];
            let h_samp = (seg[base + 1] >> 4) & 0x0F;
            let v_samp = seg[base + 1] & 0x0F;
            // T.81 allows 1..=4, but the comp_buf layout in decode_scan_into
            // (and the [usize; 16] component sample maps) only handle up to 2.
            // h_samp/v_samp > 2 would cause OOB writes into comp_buf[256].
            if !(1..=2).contains(&h_samp) || !(1..=2).contains(&v_samp) {
                return Err(JpegError::UnsupportedFormat);
            }
            let q_id = seg[base + 2];
            // q_id is read 0..=255 from the wire; clamp to the qtables array
            // bound (MAX_QUANT) before any dequantise step indexes into it.
            if (q_id as usize) >= MAX_QUANT {
                return Err(JpegError::InvalidHeader);
            }
            self.comps[c].h_samp = h_samp;
            self.comps[c].v_samp = v_samp;
            self.comps[c].q_id = q_id;
            max_h = max_h.max(h_samp);
            max_v = max_v.max(v_samp);
        }
        self.max_h_samp = max_h;
        self.max_v_samp = max_v;
        Ok(())
    }

    fn parse_dht(&mut self, seg: &[u8]) -> Result<(), JpegError> {
        let mut i = 0;
        while i < seg.len() {
            let b = *seg.get(i).ok_or(JpegError::TruncatedData)?;
            i += 1;
            let class = ((b >> 4) & 0x01) as usize; // 0 = DC, 1 = AC
            let table_id = (b & 0x0F) as usize;
            if table_id >= 4 {
                return Err(JpegError::UnsupportedFormat);
            }
            let ht = &mut self.htables[class * 4 + table_id];
            ht.present = true;
            let mut total = 0usize;
            for l in 1..=16 {
                let n = *seg.get(i).ok_or(JpegError::TruncatedData)? as usize;
                i += 1;
                ht.sizes[l] = n as u8;
                total += n;
            }
            if total > 256 || i + total > seg.len() {
                return Err(JpegError::TruncatedData);
            }
            ht.values[..total].copy_from_slice(&seg[i..i + total]);
            i += total;
            ht.build();
        }
        Ok(())
    }

    fn parse_sos(&mut self, seg: &[u8]) -> Result<(), JpegError> {
        let ns = *seg.first().ok_or(JpegError::TruncatedData)? as usize;
        if seg.len() < 1 + ns * 2 + 3 {
            return Err(JpegError::TruncatedData);
        }
        // Ns must match the number of components decoded from SOF0; otherwise
        // we'd silently skip components or read past comps[].
        if ns == 0 || ns > self.n_comp {
            return Err(JpegError::InvalidHeader);
        }
        for s in 0..ns {
            let cs = seg[1 + s * 2];
            let td = (seg[2 + s * 2] >> 4) & 0x0F;
            let ta = seg[2 + s * 2] & 0x0F;
            // td/ta range from the wire is 0..=15, but htables holds only
            // 4 DC + 4 AC slots. Permissively allow 0..=3 (baseline maxima).
            if td >= 4 || ta >= 4 {
                return Err(JpegError::InvalidHeader);
            }
            // SOS Cs must reference a component declared in SOF0; otherwise
            // the (silent) miss in the previous loop would leave dc_huff/ac_huff
            // at their defaults, producing wrong but well-formed output.
            let mut cs_matched = false;
            for c in 0..self.n_comp {
                if self.comps[c].id == cs {
                    self.comps[c].dc_huff = td;
                    self.comps[c].ac_huff = ta;
                    cs_matched = true;
                    break;
                }
            }
            if !cs_matched {
                return Err(JpegError::InvalidHeader);
            }
        }
        Ok(())
    }

    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: JPEG decoder inner loop (bit reader / IDCT / colour convert).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn decode_block(
        &self,
        br: &mut BitReader,
        dc_prev: &mut i32,
        comp_idx: usize,
        block: &mut [i32; BLOCK],
    ) -> bool {
        let comp = &self.comps[comp_idx];
        let dc_ht = &self.htables[comp.dc_huff as usize];
        let ac_ht = &self.htables[4 + comp.ac_huff as usize];

        // Bulk refill before DC decode — one call covers DC symbol + DC value
        br.refill();

        // DC coefficient
        let Some(t) = dc_ht.decode(br) else {
            return false;
        };
        // Baseline has categories 0..=11; more would shift past an i32.
        if t > 11 {
            return false;
        }
        let diff = match br.read_bits(t) {
            Some(v) => extend(v, t),
            None => return false,
        };
        *dc_prev = dc_prev.wrapping_add(diff);
        block[0] = *dc_prev;

        // AC coefficients — refill once before the loop to cover several
        // symbols without per-iteration ensure() calls.
        let mut k = 1usize;
        let mut has_ac = false;
        while k < BLOCK {
            // Refill when accumulator is getting low (every ~3-4 symbols)
            if br.bits < 24 {
                br.refill();
            }
            let Some(rs) = ac_ht.decode(br) else {
                return false;
            };
            if rs == 0x00 {
                break;
            } // EOB
            if rs == 0xF0 {
                k += 16;
                continue;
            } // ZRL
            let run = (rs >> 4) as usize;
            let cat = rs & 0x0F;
            k += run;
            if k >= BLOCK {
                break;
            }
            block[k] = match br.read_bits(cat) {
                Some(v) => extend(v, cat),
                None => return false,
            };
            k += 1;
            has_ac = true;
        }

        // Dequantise (zigzag → natural order) then IDCT
        let qt = &self.qtables[comp.q_id as usize];

        // Fast path: DC-only blocks skip the full IDCT.
        // Detected inline during entropy decode — no post-scan needed.
        if !has_ac {
            let dc_val = block[0].wrapping_mul(i32::from(qt.q[0])).wrapping_add(4) >> 3;
            *block = [dc_val; BLOCK];
            return true;
        }

        let mut out = [0i32; BLOCK];
        dequant_zigzag_neon(block, &qt.q, &mut out);
        *block = out;
        idct_2d(block);
        true
    }

    /// Parse headers and prepare for entropy decode; returns a `BitReader`
    /// positioned at the start of the scan data.
    fn parse_headers(&mut self) -> Result<(), JpegError> {
        // Loop until we find the SOS (Start of Scan) marker; all other exit
        // paths return Err, so reaching the check below guarantees SOS was seen.
        loop {
            let (marker, seg) = self.read_segment().ok_or(JpegError::TruncatedData)?;
            match marker {
                0xDB => self.parse_dqt(seg)?,
                0xC0 => self.parse_sof0(seg)?,
                0xC4 => self.parse_dht(seg)?,
                0xDD => {
                    if let [a, b, ..] = seg {
                        self.restart = usize::from(u16::from_be_bytes([*a, *b]));
                    }
                }
                0xDA => {
                    self.parse_sos(seg)?;
                    break;
                }
                0xD9 => return Err(JpegError::InvalidHeader),
                // Reject extended/progressive/lossless/differential SOF
                // variants explicitly: only baseline (0xC0) and DHT (0xC4)
                // are supported. Falling through silently would produce
                // wrong output for SOF1/2/3/5..15.
                0xC1 | 0xC2 | 0xC3 | 0xC5..=0xCB | 0xCD..=0xCF => {
                    return Err(JpegError::UnsupportedFormat);
                }
                _ => {}
            }
        }
        if self.width == 0 || self.height == 0 {
            return Err(JpegError::InvalidHeader);
        }
        // Verify every Huffman / quantisation slot referenced by the active
        // scan was actually populated by an earlier DHT / DQT segment.
        // Otherwise indexing into htables/qtables with `present == false`
        // gives a zero-initialised table and silently mis-decodes the image.
        for c in 0..self.n_comp {
            let comp = &self.comps[c];
            let dc_idx = comp.dc_huff as usize;
            let ac_idx = 4 + comp.ac_huff as usize;
            let q_idx = comp.q_id as usize;
            if dc_idx >= MAX_HUFF || ac_idx >= MAX_HUFF || q_idx >= MAX_QUANT {
                return Err(JpegError::InvalidHeader);
            }
            if !self.htables[dc_idx].present
                || !self.htables[ac_idx].present
                || !self.qtables[q_idx].present
            {
                return Err(JpegError::InvalidHeader);
            }
        }
        Ok(())
    }

    /// Decode entropy-coded scan data into `pixels`.
    /// `pixels` must be at least `self.width * self.height * 3` bytes long
    /// (or shorter — output is clipped to `pixels.len()`).
    /// False: the data ended early, the rest of `pixels` is as it was.
    fn decode_scan_into(&self, pixels: &mut [u8]) -> bool {
        let entropy = &self.data[self.pos..];
        let mut br = BitReader::new(entropy);

        let mcu_w = self.max_h_samp as usize * 8;
        let mcu_h = self.max_v_samp as usize * 8;
        let mcus_x = self.width.div_ceil(mcu_w);
        let mcus_y = self.height.div_ceil(mcu_h);

        let mut dc_prev = [0i32; MAX_COMP];
        // Per-component decoded sample buffers (up to 16×16 = 256 samples each)
        let mut comp_buf = [[0i32; 256]; MAX_COMP];
        let mut comp_x_map = [[0usize; 16]; MAX_COMP];
        let mut comp_y_map = [[0usize; 16]; MAX_COMP];

        for ci in 0..self.n_comp {
            let comp_w = self.comps[ci].h_samp as usize * 8;
            let comp_h = self.comps[ci].v_samp as usize * 8;
            for (px, item) in comp_x_map[ci].iter_mut().enumerate().take(mcu_w) {
                *item = (px * comp_w / mcu_w).min(comp_w.saturating_sub(1));
            }
            for (py, item) in comp_y_map[ci].iter_mut().enumerate().take(mcu_h) {
                *item = (py * comp_h / mcu_h).min(comp_h.saturating_sub(1));
            }
        }

        for mcu_y in 0..mcus_y {
            for mcu_x in 0..mcus_x {
                let done = mcu_y * mcus_x + mcu_x;
                if self.restart > 0 && done > 0 && done.is_multiple_of(self.restart) {
                    if !br.restart() {
                        return false;
                    }
                    dc_prev = [0; MAX_COMP];
                }
                // Decode blocks for each component
                for ci in 0..self.n_comp {
                    let h = self.comps[ci].h_samp as usize;
                    let v = self.comps[ci].v_samp as usize;
                    let buf_w = h * 8;
                    for bv in 0..v {
                        for bh in 0..h {
                            let mut block = [0i32; BLOCK];
                            if !self.decode_block(&mut br, &mut dc_prev[ci], ci, &mut block) {
                                return false;
                            }
                            for row in 0..8 {
                                for col in 0..8 {
                                    let bx = bh * 8 + col;
                                    let by = bv * 8 + row;
                                    comp_buf[ci][by * buf_w + bx] =
                                        block[row * 8 + col].wrapping_add(128);
                                }
                            }
                        }
                    }
                }

                // Write MCU pixels into the output image
                let base_px = mcu_x * mcu_w;
                let base_py = mcu_y * mcu_h;

                // Pre-compute component strides (hoisted out of the pixel loop)
                // An absent component is not read; its entry stays valid.
                let [stride0, stride1, stride2] =
                    [0, 1, 2].map(|c| self.comps[c].h_samp as usize * 8);

                // Determine safe limits (avoid per-pixel bounds checks)
                let py_end = mcu_h.min(self.height.saturating_sub(base_py));
                let px_end = mcu_w.min(self.width.saturating_sub(base_px));

                if self.n_comp == 1 {
                    // 2026-10-29 (IEC 62304 §5.5.2): shared py/px coordinates index
                    // several comp_* arrays plus the flat pixels[] output — a range
                    // loop is the honest form here; an iterator would force a zip.
                    #[allow(clippy::needless_range_loop)]
                    for py in 0..py_end {
                        let row_off = ((base_py + py) * self.width + base_px) * 3;
                        let cy = comp_y_map[0][py];
                        for px in 0..px_end {
                            let y = comp_buf[0][cy * 8 + comp_x_map[0][px]];
                            let luma = clamp_u8(y);
                            let o = row_off + px * 3;
                            pixels[o] = luma;
                            pixels[o + 1] = luma;
                            pixels[o + 2] = luma;
                        }
                    }
                } else {
                    // Same shape as the n_comp == 1 arm above (2026-10-29).
                    #[allow(clippy::needless_range_loop)]
                    for py in 0..py_end {
                        let row_off = ((base_py + py) * self.width + base_px) * 3;
                        let cy0 = comp_y_map[0][py] * stride0;
                        let cy1 = comp_y_map[1][py] * stride1;
                        let cy2 = comp_y_map[2][py] * stride2;
                        for px in 0..px_end {
                            let cx0 = comp_x_map[0][px];
                            let cx1 = comp_x_map[1][px];
                            let cx2 = comp_x_map[2][px];
                            let y = comp_buf[0][cy0 + cx0];
                            let cb = comp_buf[1][cy1 + cx1];
                            let cr = comp_buf[2][cy2 + cx2];
                            let (r, g, b) = ycbcr_to_rgb(y, cb, cr);
                            let o = row_off + px * 3;
                            pixels[o] = r;
                            pixels[o + 1] = g;
                            pixels[o + 2] = b;
                        }
                    }
                }
            }
        }
        true
    }

    fn decode(self) -> Result<(Vec<u8>, usize, usize), JpegError> {
        let (pixels, w, h, _) = self.decode_marked(MAX_JPEG_PIXELS)?;
        Ok((pixels, w, h))
    }

    /// Pixels, width, height, and whether every block was there.
    fn decode_marked(mut self, most: usize) -> Result<(Vec<u8>, usize, usize, bool), JpegError> {
        self.parse_headers()?;
        // Belt-and-braces: parse_sof0 already enforces MAX_JPEG_DIM, but a
        // future widening of those bounds must still go through the pixel-
        // count cap before committing to a heap allocation.
        let pixels_count = self
            .width
            .checked_mul(self.height)
            .ok_or(JpegError::OutputTooSmall)?;
        if pixels_count > most.min(MAX_JPEG_PIXELS) {
            return Err(JpegError::OutputTooSmall);
        }
        let out_len = pixels_count
            .checked_mul(3)
            .ok_or(JpegError::OutputTooSmall)?;
        // try_reserve_exact returns Err on alloc failure rather than panicking,
        // so a hostile image can't fault the allocator.
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(out_len)
            .map_err(|_| JpegError::OutputTooSmall)?;
        pixels.resize(out_len, 0);
        let whole = self.decode_scan_into(&mut pixels);
        Ok((pixels, self.width, self.height, whole))
    }

    fn decode_to_slice(mut self, out: &mut [u8]) -> Result<(usize, usize), JpegError> {
        self.parse_headers()?;
        let out_len = self
            .width
            .checked_mul(self.height)
            .and_then(|px| px.checked_mul(3))
            .ok_or(JpegError::UnsupportedFormat)?;
        if out.len() < out_len {
            return Err(JpegError::OutputTooSmall);
        }
        let usable = &mut out[..out_len];
        usable.fill(0);
        self.decode_scan_into(usable);
        Ok((self.width, self.height))
    }

    fn decode_to_argb(mut self, out: &mut [u32]) -> Result<(usize, usize), JpegError> {
        self.parse_headers()?;
        let out_len = self
            .width
            .checked_mul(self.height)
            .ok_or(JpegError::UnsupportedFormat)?;
        if out.len() < out_len {
            return Err(JpegError::OutputTooSmall);
        }
        let usable = &mut out[..out_len];
        self.decode_scan_into_argb_impl(usable, self.width);
        Ok((self.width, self.height))
    }

    fn decode_to_argb_strided(
        mut self,
        out: &mut [u32],
        stride_px: usize,
    ) -> Result<(usize, usize), JpegError> {
        self.parse_headers()?;
        if stride_px < self.width {
            return Err(JpegError::OutputTooSmall);
        }
        let needed = if self.height == 0 {
            0
        } else {
            stride_px
                .checked_mul(self.height.saturating_sub(1))
                .and_then(|base| base.checked_add(self.width))
                .ok_or(JpegError::UnsupportedFormat)?
        };
        if out.len() < needed {
            return Err(JpegError::OutputTooSmall);
        }
        self.decode_scan_into_argb_impl(out, stride_px);
        Ok((self.width, self.height))
    }

    /// Decode entropy-coded scan data directly into ARGB u32 buffer with a
    /// configurable row stride.  When `stride_px == self.width` this produces
    /// packed output; when `stride_px > self.width` it writes into a sub-region
    /// of a larger framebuffer.
    fn decode_scan_into_argb_impl(&self, pixels: &mut [u32], stride_px: usize) {
        let entropy = &self.data[self.pos..];
        let mut br = BitReader::new(entropy);

        let mcu_w = self.max_h_samp as usize * 8;
        let mcu_h = self.max_v_samp as usize * 8;
        let mcus_x = self.width.div_ceil(mcu_w);
        let mcus_y = self.height.div_ceil(mcu_h);

        let mut dc_prev = [0i32; MAX_COMP];
        let mut comp_buf = [[0i32; 256]; MAX_COMP];
        let mut comp_x_map = [[0usize; 16]; MAX_COMP];
        let mut comp_y_map = [[0usize; 16]; MAX_COMP];

        for ci in 0..self.n_comp {
            let comp_w = self.comps[ci].h_samp as usize * 8;
            let comp_h = self.comps[ci].v_samp as usize * 8;
            for (px, item) in comp_x_map[ci].iter_mut().enumerate().take(mcu_w) {
                *item = (px * comp_w / mcu_w).min(comp_w.saturating_sub(1));
            }
            for (py, item) in comp_y_map[ci].iter_mut().enumerate().take(mcu_h) {
                *item = (py * comp_h / mcu_h).min(comp_h.saturating_sub(1));
            }
        }

        'mcus: for mcu_y in 0..mcus_y {
            for mcu_x in 0..mcus_x {
                for ci in 0..self.n_comp {
                    let h = self.comps[ci].h_samp as usize;
                    let v = self.comps[ci].v_samp as usize;
                    let buf_w = h * 8;
                    for bv in 0..v {
                        for bh in 0..h {
                            let mut block = [0i32; BLOCK];
                            if !self.decode_block(&mut br, &mut dc_prev[ci], ci, &mut block) {
                                break 'mcus;
                            }
                            // NEON-accelerated scatter: block→comp_buf with +128 level shift.
                            // Processes 8 i32s per row using 128-bit NEON loads/stores.
                            // Safety: NEON asm over the stack block/slices above; loads/stores stay within them (see the layout notes); register-only otherwise.
                            unsafe {
                                let src_ptr = block.as_ptr();
                                let dst_ptr =
                                    comp_buf[ci].as_mut_ptr().add(bv * 8 * buf_w + bh * 8);
                                core::arch::asm!(
                                    "dup v16.4s, {off:w}",
                                    "mov x9, #0",
                                    "2:",
                                    "lsl x10, x9, #5",
                                    "ldr q0, [{src}, x10]",
                                    "add x10, x10, #16",
                                    "ldr q1, [{src}, x10]",
                                    "add v0.4s, v0.4s, v16.4s",
                                    "add v1.4s, v1.4s, v16.4s",
                                    "mul x10, x9, {stride}",
                                    "lsl x10, x10, #2",
                                    "str q0, [{dst}, x10]",
                                    "add x10, x10, #16",
                                    "str q1, [{dst}, x10]",
                                    "add x9, x9, #1",
                                    "cmp x9, #8",
                                    "b.lt 2b",
                                    src = in(reg) src_ptr,
                                    dst = in(reg) dst_ptr,
                                    stride = in(reg) buf_w as u64,
                                    off = in(reg) 128i32,
                                    out("x9") _, out("x10") _,
                                    out("v0") _, out("v1") _, out("v16") _,
                                    options(nostack),
                                );
                            }
                        }
                    }
                }

                let base_px = mcu_x * mcu_w;
                let base_py = mcu_y * mcu_h;
                let stride0 = self.comps[0].h_samp as usize * 8;
                let stride1 = if self.n_comp > 1 {
                    self.comps[1].h_samp as usize * 8
                } else {
                    8
                };
                let stride2 = if self.n_comp > 2 {
                    self.comps[2].h_samp as usize * 8
                } else {
                    8
                };
                let py_end = mcu_h.min(self.height.saturating_sub(base_py));
                let px_end = mcu_w.min(self.width.saturating_sub(base_px));

                if self.n_comp == 1 {
                    // 2026-10-29 (IEC 62304 §5.5.2): shared py/px coordinates index
                    // several comp_* arrays plus the flat pixels[] output — a range
                    // loop is the honest form here; an iterator would force a zip.
                    #[allow(clippy::needless_range_loop)]
                    for py in 0..py_end {
                        let row_off = (base_py + py) * stride_px + base_px;
                        let cy = comp_y_map[0][py];
                        for px in 0..px_end {
                            let y = comp_buf[0][cy * 8 + comp_x_map[0][px]];
                            let luma = u32::from(clamp_u8(y));
                            pixels[row_off + px] = 0xFF00_0000 | (luma << 16) | (luma << 8) | luma;
                        }
                    }
                } else {
                    // Check subsampling pattern for fast paths
                    let is_444 = self.comps[0].h_samp == 1
                        && self.comps[0].v_samp == 1
                        && self.comps[1].h_samp == 1
                        && self.comps[1].v_samp == 1
                        && self.comps[2].h_samp == 1
                        && self.comps[2].v_samp == 1;
                    let is_420 = self.comps[0].h_samp == 2
                        && self.comps[0].v_samp == 2
                        && self.comps[1].h_samp == 1
                        && self.comps[1].v_samp == 1
                        && self.comps[2].h_samp == 1
                        && self.comps[2].v_samp == 1;

                    if is_420 {
                        // 4:2:0 fast path: Y is 16×16 (stride0=16), CbCr are 8×8 (stride1,2=8).
                        // Chroma upsampling: px>>1 and py>>1 directly (nearest neighbor).
                        for py in 0..py_end {
                            let row_off = (base_py + py) * stride_px + base_px;
                            let cy_y = py * stride0;
                            let cy_c = (py >> 1) * stride1;
                            let mut px = 0usize;
                            // 8-wide NEON: loads BT.601 constants once per 8 pixels,
                            // halving constant-setup overhead vs the 4-wide variant.
                            while px + 8 <= px_end {
                                let cx = px >> 1;
                                ycbcr_to_argb_neon8_420(
                                    &comp_buf[0][cy_y + px..cy_y + px + 8],
                                    &comp_buf[1][cy_c + cx..cy_c + cx + 4],
                                    &comp_buf[2][cy_c + cx..cy_c + cx + 4],
                                    &mut pixels[row_off + px..row_off + px + 8],
                                );
                                px += 8;
                            }
                            // 4-wide tail for sub-MCU boundary rows
                            while px + 4 <= px_end {
                                let y0 = comp_buf[0][cy_y + px];
                                let y1 = comp_buf[0][cy_y + px + 1];
                                let y2 = comp_buf[0][cy_y + px + 2];
                                let y3 = comp_buf[0][cy_y + px + 3];
                                let cx0 = px >> 1;
                                let cx1 = (px + 2) >> 1;
                                let cb0 = comp_buf[1][cy_c + cx0];
                                let cr0 = comp_buf[2][cy_c + cx0];
                                let cb1 = comp_buf[1][cy_c + cx1];
                                let cr1 = comp_buf[2][cy_c + cx1];
                                // Two pairs share CbCr
                                ycbcr_to_argb_neon4(
                                    &[y0, y1, y2, y3],
                                    &[cb0, cb0, cb1, cb1],
                                    &[cr0, cr0, cr1, cr1],
                                    &mut pixels[row_off + px..row_off + px + 4],
                                );
                                px += 4;
                            }
                            while px < px_end {
                                let y = comp_buf[0][cy_y + px];
                                let cb = comp_buf[1][cy_c + (px >> 1)];
                                let cr = comp_buf[2][cy_c + (px >> 1)];
                                let (r, g, b) = ycbcr_to_rgb(y, cb, cr);
                                pixels[row_off + px] = 0xFF00_0000
                                    | (u32::from(r) << 16)
                                    | (u32::from(g) << 8)
                                    | u32::from(b);
                                px += 1;
                            }
                        }
                    } else if is_444 {
                        for py in 0..py_end {
                            let row_off = (base_py + py) * stride_px + base_px;
                            let cy0 = py * stride0;
                            let cy1 = py * stride1;
                            let cy2 = py * stride2;
                            // NEON fast path: comp_x_map is identity, samples contiguous
                            let mut px = 0usize;
                            while px + 4 <= px_end {
                                // Gather 4 contiguous samples
                                let y_base = cy0 + px;
                                let cb_base = cy1 + px;
                                let cr_base = cy2 + px;
                                ycbcr_to_argb_neon4(
                                    &comp_buf[0][y_base..y_base + 4],
                                    &comp_buf[1][cb_base..cb_base + 4],
                                    &comp_buf[2][cr_base..cr_base + 4],
                                    &mut pixels[row_off + px..row_off + px + 4],
                                );
                                px += 4;
                            }
                            // Scalar tail
                            while px < px_end {
                                let y = comp_buf[0][cy0 + px];
                                let cb = comp_buf[1][cy1 + px];
                                let cr = comp_buf[2][cy2 + px];
                                let (r, g, b) = ycbcr_to_rgb(y, cb, cr);
                                pixels[row_off + px] = 0xFF00_0000
                                    | (u32::from(r) << 16)
                                    | (u32::from(g) << 8)
                                    | u32::from(b);
                                px += 1;
                            }
                        }
                    } else {
                        // Generic subsampled path
                        // Shared py/px coordinates index several comp_* arrays
                        // plus the flat pixels[] output (2026-10-29, IEC 62304
                        // §5.5.2) — a range loop is the honest form here.
                        #[allow(clippy::needless_range_loop)]
                        for py in 0..py_end {
                            let row_off = (base_py + py) * stride_px + base_px;
                            let cy0 = comp_y_map[0][py] * stride0;
                            let cy1 = comp_y_map[1][py] * stride1;
                            let cy2 = comp_y_map[2][py] * stride2;
                            for px in 0..px_end {
                                let y = comp_buf[0][cy0 + comp_x_map[0][px]];
                                let cb = comp_buf[1][cy1 + comp_x_map[1][px]];
                                let cr = comp_buf[2][cy2 + comp_x_map[2][px]];
                                let (r, g, b) = ycbcr_to_rgb(y, cb, cr);
                                pixels[row_off + px] = 0xFF00_0000
                                    | (u32::from(r) << 16)
                                    | (u32::from(g) << 8)
                                    | u32::from(b);
                            }
                        }
                    }
                }
            }
        }
    }
}

// ─── JPEG zigzag index table (zigzag position → row-major 8×8 index) ─────────
#[rustfmt::skip]
const ZZ_IDX: [u8; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10,
    17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];
