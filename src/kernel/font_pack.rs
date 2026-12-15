//! `NXFP0001` font pack parser (pure leaf, 2026-11-28).
//!
//! A font pack is one typeface weight converted on the HOST by
//! `tools/font_to_pack.py`: anti-aliased glyph coverage bitmaps pre-drawn at a
//! few fixed line-box heights, with proportional advances and optional pair
//! kerning.  The device never parses TTF/OTF and never rasterizes outlines —
//! a pack is operator-addable data (`font install`), so the reader here is
//! deliberately small, bounded and total: `parse` validates EVERY offset,
//! count and table order once, and no later lookup can index out of range.
//! Fuzz target `font_pack`; host tests `tests/font_pack_tests.rs`.  Spec:
//! docs/superpowers/specs/2026-11-28-font-library-design.md
//!
//! No vga, no fs, no alloc: a `Pack` is a validated view over a byte slice.
//!
//! Layout (little-endian).  `tools/font_to_pack.py` and
//! `tests/support/font_pack_builder.rs` mirror this table — change all three
//! together and bump the magic.
//!
//! | Block | Bytes | Fields |
//! |---|---|---|
//! | Header | 64 | magic `NXFP0001` (8), `total_len` u32, `crc32c` u32 (over the whole file with this field zero), family `[u8; 24]` NUL-padded, weight u8 (0 regular, 1 bold), flags u8 (bit0 monospace, bit1 tabular digits), `strike_count` u8, pad u8, `strike_dir_off` u32, reserved (zero) |
//! | Strike entry | 24 | `box_h` u8, ascent u8, descent u8, pad u8, `glyph_count` u16, pad u16, `kern_count` u32, `glyph_off` u32, `kern_off` u32, `bitmap_off` u32 |
//! | Glyph entry | 16 | codepoint u32, advance u8, `bx` i8, `by` i8, `w` u8, `h` u8, pad `[u8; 3]`, `bitmap_off` u32 (relative to the strike's `bitmap_off`) |
//! | Kern entry | 12 | left u32, right u32, adj i8, pad `[u8; 3]` |
//!
//! A glyph bitmap is `h` rows of `ceil(w / 2)` bytes, 4-bit coverage, the
//! HIGH nibble is the left pixel.  `by` counts rows from the top of the line
//! box to the top of the bitmap; `bx` is the left bearing.  Glyph entries are
//! sorted by codepoint, kern entries by `(left, right)`, strikes by `box_h`,
//! all strictly ascending — the lookups are binary searches.
#![allow(dead_code)]

/// The line-box heights the converter bakes (Edge Neo scale 1, 2, 3, 4, 6),
/// so pack text sits in the same rows as the builtin font and vertical
/// layout does not move.  The parser itself accepts any ascending heights.
pub const BOX_HEIGHTS: [u8; 5] = [16, 32, 48, 64, 96];

pub const MAGIC: &[u8; 8] = b"NXFP0001";
pub const HEADER_LEN: usize = 64;
/// A pack is whole-file resident; 4 MiB bounds one weight comfortably
/// (Inter Latin at five sizes is ~0.5 MiB) and bounds the install read.
pub const MAX_PACK_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_STRIKES: usize = 12;
pub const MAX_GLYPHS_PER_STRIKE: usize = 4096;
pub const MAX_GLYPH_DIM: usize = 128;
/// Longest family name; the 24-byte field always keeps a NUL.
pub const MAX_FAMILY_LEN: usize = 23;

const STRIKE_ENTRY_LEN: usize = 24;
const GLYPH_ENTRY_LEN: usize = 16;
const KERN_ENTRY_LEN: usize = 12;
const CRC_FIELD: core::ops::Range<usize> = 12..16;

/// Why a pack was refused.  The order is the validation order and the
/// `code()` strings are stable operator-facing identifiers (`font: refused
/// FP05`), mirrored by `tools/font_to_pack.py --check` — append, never
/// renumber.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackError {
    TooShort,
    BadMagic,
    BadLength,
    TooLarge,
    BadCrc,
    BadName,
    BadWeight,
    BadStrikeCount,
    BadStrike,
    BadGlyphTable,
    GlyphTooLarge,
    BadBitmapRange,
    BadKernTable,
}

impl PackError {
    pub fn code(self) -> &'static str {
        match self {
            Self::TooShort => "FP01",
            Self::BadMagic => "FP02",
            Self::BadLength => "FP03",
            Self::TooLarge => "FP04",
            Self::BadCrc => "FP05",
            Self::BadName => "FP06",
            Self::BadWeight => "FP07",
            Self::BadStrikeCount => "FP08",
            Self::BadStrike => "FP09",
            Self::BadGlyphTable => "FP10",
            Self::GlyphTooLarge => "FP11",
            Self::BadBitmapRange => "FP12",
            Self::BadKernTable => "FP13",
        }
    }
}

// ---------------------------------------------------------------------------
// CRC-32C (Castagnoli).  Own table instead of `cpufeatures::crc32c` so this
// leaf mounts in host tests and the fuzz crate with no dependencies.
// ---------------------------------------------------------------------------

const fn build_crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        // `i` < 256: lossless.
        #[allow(clippy::cast_possible_truncation)]
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0x82F6_3B78
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

static CRC_TABLE: [u32; 256] = build_crc_table();

fn crc_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        crc = CRC_TABLE[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

/// CRC-32C of `bytes` (init and final XOR `0xFFFF_FFFF`).
pub fn crc32c(bytes: &[u8]) -> u32 {
    !crc_update(!0, bytes)
}

/// The pack checksum: CRC-32C over the file with the CRC field read as zero.
fn pack_crc(bytes: &[u8]) -> u32 {
    let head = bytes.get(..CRC_FIELD.start).unwrap_or(&[]);
    let tail = bytes.get(CRC_FIELD.end..).unwrap_or(&[]);
    let crc = crc_update(!0, head);
    let crc = crc_update(crc, &[0; 4]);
    !crc_update(crc, tail)
}

fn rd_u16(bytes: &[u8], off: usize) -> Option<u16> {
    let b = bytes.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn rd_u32(bytes: &[u8], off: usize) -> Option<u32> {
    let b = bytes.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn rd_usize(bytes: &[u8], off: usize) -> Option<usize> {
    rd_u32(bytes, off).and_then(|v| usize::try_from(v).ok())
}

/// `[off, off + count * entry)` as a slice, or `None` when it leaves the file.
fn table(bytes: &[u8], off: usize, count: usize, entry: usize) -> Option<&[u8]> {
    let len = count.checked_mul(entry)?;
    bytes.get(off..off.checked_add(len)?)
}

/// Bytes of a `w x h` 4-bit bitmap.
fn bitmap_len(w: usize, h: usize) -> usize {
    w.div_ceil(2) * h
}

/// One glyph of one strike.  `coverage` is exactly `h * ceil(w / 2)` bytes
/// (empty for a blank such as the space).
#[derive(Clone, Copy, Debug)]
pub struct Glyph<'a> {
    pub advance: u8,
    pub bx: i8,
    pub by: i8,
    pub w: u8,
    pub h: u8,
    pub coverage: &'a [u8],
}

impl Glyph<'_> {
    /// Coverage 0..=255 at (`col`, `row`); anything outside the bitmap is 0.
    /// The stored 4-bit value is widened by x17 so 0xF is exactly 255.
    pub fn alpha(&self, col: usize, row: usize) -> u8 {
        if col >= usize::from(self.w) || row >= usize::from(self.h) {
            return 0;
        }
        let stride = usize::from(self.w).div_ceil(2);
        let Some(&byte) = self.coverage.get(row * stride + col / 2) else {
            return 0;
        };
        let nibble = if col.is_multiple_of(2) {
            byte >> 4
        } else {
            byte & 0x0F
        };
        nibble * 17
    }
}

/// One baked size of a pack.
#[derive(Clone, Copy, Debug)]
pub struct Strike<'a> {
    box_h: u8,
    ascent: u8,
    descent: u8,
    glyphs: &'a [u8],
    kerns: &'a [u8],
    bitmaps: &'a [u8],
}

impl<'a> Strike<'a> {
    pub fn box_h(&self) -> u8 {
        self.box_h
    }

    pub fn ascent(&self) -> u8 {
        self.ascent
    }

    pub fn descent(&self) -> u8 {
        self.descent
    }

    pub fn glyph_count(&self) -> usize {
        self.glyphs.len() / GLYPH_ENTRY_LEN
    }

    fn glyph_cp(&self, idx: usize) -> Option<u32> {
        rd_u32(self.glyphs, idx * GLYPH_ENTRY_LEN)
    }

    fn glyph_at(&self, idx: usize) -> Option<Glyph<'a>> {
        let glyphs: &'a [u8] = self.glyphs;
        let bitmaps: &'a [u8] = self.bitmaps;
        let e = glyphs.get(idx * GLYPH_ENTRY_LEN..(idx + 1) * GLYPH_ENTRY_LEN)?;
        let (w, h) = (e[7], e[8]);
        let off = rd_usize(e, 12)?;
        let len = bitmap_len(usize::from(w), usize::from(h));
        let coverage = bitmaps.get(off..off.checked_add(len)?)?;
        Some(Glyph {
            advance: e[4],
            bx: i8::from_le_bytes([e[5]]),
            by: i8::from_le_bytes([e[6]]),
            w,
            h,
            coverage,
        })
    }

    /// The glyph for `cp`, or `None` when this strike does not carry it (the
    /// caller then falls back to the builtin font for that character).
    pub fn glyph(&self, cp: u32) -> Option<Glyph<'a>> {
        let (mut lo, mut hi) = (0usize, self.glyph_count());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let at = self.glyph_cp(mid)?;
            if at == cp {
                return self.glyph_at(mid);
            }
            if at < cp {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        None
    }

    /// Pixel adjustment between `left` and `right` (0 when the pair is not
    /// in the table).
    pub fn kern(&self, left: u32, right: u32) -> i8 {
        let (mut lo, mut hi) = (0usize, self.kerns.len() / KERN_ENTRY_LEN);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let off = mid * KERN_ENTRY_LEN;
            let (Some(l), Some(r)) = (rd_u32(self.kerns, off), rd_u32(self.kerns, off + 4)) else {
                return 0;
            };
            match (l, r).cmp(&(left, right)) {
                core::cmp::Ordering::Equal => {
                    return self
                        .kerns
                        .get(off + 8)
                        .map_or(0, |b| i8::from_le_bytes([*b]));
                }
                core::cmp::Ordering::Less => lo = mid + 1,
                core::cmp::Ordering::Greater => hi = mid,
            }
        }
        0
    }
}

/// A validated font pack: a view over the caller's bytes.
#[derive(Clone, Copy, Debug)]
pub struct Pack<'a> {
    bytes: &'a [u8],
    family_len: usize,
    strike_count: usize,
    strike_dir_off: usize,
}

impl<'a> Pack<'a> {
    pub fn family(&self) -> &'a str {
        let bytes: &'a [u8] = self.bytes;
        bytes
            .get(16..16 + self.family_len)
            .and_then(|b| core::str::from_utf8(b).ok())
            .unwrap_or("")
    }

    pub fn bold(&self) -> bool {
        self.bytes.get(40) == Some(&1)
    }

    pub fn monospace(&self) -> bool {
        self.bytes.get(41).is_some_and(|f| f & 1 != 0)
    }

    pub fn tabular_digits(&self) -> bool {
        self.bytes.get(41).is_some_and(|f| f & 2 != 0)
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn strike_count(&self) -> usize {
        self.strike_count
    }

    fn strike_at(&self, idx: usize) -> Option<Strike<'a>> {
        if idx >= self.strike_count {
            return None;
        }
        read_strike(self.bytes, self.strike_dir_off + idx * STRIKE_ENTRY_LEN).ok()
    }

    /// Baked line-box heights, ascending.
    pub fn strike_heights(&self) -> impl Iterator<Item = u8> + 'a {
        let pack = *self;
        (0..pack.strike_count).filter_map(move |i| pack.strike_at(i).map(|s| s.box_h()))
    }

    /// The strike to draw a `box_h`-px text row with: the exact height, else
    /// the largest one not taller.  A strike is never scaled; `None` (every
    /// strike is taller) sends the caller to the builtin font.
    pub fn strike_for(&self, box_h: usize) -> Option<Strike<'a>> {
        let mut best = None;
        for i in 0..self.strike_count {
            let s = self.strike_at(i)?;
            if usize::from(s.box_h()) > box_h {
                break;
            }
            best = Some(s);
        }
        best
    }
}

/// Decode and range-check one strike directory entry and its three areas.
/// Table CONTENT (order, glyph sizes, bitmap ranges) is checked by
/// `validate_strike`; `parse` runs both, so a `Strike` handed out later is
/// already known good.
fn read_strike(bytes: &[u8], entry_off: usize) -> Result<Strike<'_>, PackError> {
    let e = bytes
        .get(entry_off..entry_off.saturating_add(STRIKE_ENTRY_LEN))
        .ok_or(PackError::BadStrike)?;
    let (box_h, ascent, descent) = (e[0], e[1], e[2]);
    if box_h == 0 || usize::from(ascent) + usize::from(descent) > usize::from(box_h) {
        return Err(PackError::BadStrike);
    }
    let glyph_count = usize::from(rd_u16(e, 4).ok_or(PackError::BadStrike)?);
    let kern_count = rd_usize(e, 8).ok_or(PackError::BadStrike)?;
    let glyph_off = rd_usize(e, 12).ok_or(PackError::BadStrike)?;
    let kern_off = rd_usize(e, 16).ok_or(PackError::BadStrike)?;
    let bitmap_off = rd_usize(e, 20).ok_or(PackError::BadStrike)?;
    if glyph_count > MAX_GLYPHS_PER_STRIKE {
        return Err(PackError::BadGlyphTable);
    }
    let glyphs =
        table(bytes, glyph_off, glyph_count, GLYPH_ENTRY_LEN).ok_or(PackError::BadGlyphTable)?;
    let kerns =
        table(bytes, kern_off, kern_count, KERN_ENTRY_LEN).ok_or(PackError::BadKernTable)?;
    let bitmaps = bytes.get(bitmap_off..).ok_or(PackError::BadBitmapRange)?;
    Ok(Strike {
        box_h,
        ascent,
        descent,
        glyphs,
        kerns,
        bitmaps,
    })
}

fn validate_strike(s: &Strike<'_>) -> Result<(), PackError> {
    let mut prev: Option<u32> = None;
    for e in s.glyphs.chunks_exact(GLYPH_ENTRY_LEN) {
        let cp = rd_u32(e, 0).ok_or(PackError::BadGlyphTable)?;
        if cp > 0x0010_FFFF || prev.is_some_and(|p| p >= cp) {
            return Err(PackError::BadGlyphTable);
        }
        prev = Some(cp);
        let (w, h) = (usize::from(e[7]), usize::from(e[8]));
        if w > MAX_GLYPH_DIM || h > MAX_GLYPH_DIM {
            return Err(PackError::GlyphTooLarge);
        }
        let off = rd_usize(e, 12).ok_or(PackError::BadBitmapRange)?;
        let end = off
            .checked_add(bitmap_len(w, h))
            .ok_or(PackError::BadBitmapRange)?;
        if end > s.bitmaps.len() {
            return Err(PackError::BadBitmapRange);
        }
    }
    let mut prev: Option<(u32, u32)> = None;
    for e in s.kerns.chunks_exact(KERN_ENTRY_LEN) {
        let pair = (
            rd_u32(e, 0).ok_or(PackError::BadKernTable)?,
            rd_u32(e, 4).ok_or(PackError::BadKernTable)?,
        );
        if prev.is_some_and(|p| p >= pair) {
            return Err(PackError::BadKernTable);
        }
        prev = Some(pair);
    }
    Ok(())
}

/// Family names are `[a-z0-9-]`, 1..=23 bytes: they become file stems
/// (`<family>-regular.nxf`, EFS2 32-byte components), NXUI `font=` tokens
/// and console arguments, so one conservative alphabet serves all three.
pub fn valid_family(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= MAX_FAMILY_LEN
        && name
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Validate `bytes` as a whole pack.  Everything is checked here, once, in
/// the `PackError` order; the returned view's lookups cannot leave the slice.
pub fn parse(bytes: &[u8]) -> Result<Pack<'_>, PackError> {
    if bytes.len() < HEADER_LEN {
        return Err(PackError::TooShort);
    }
    if bytes.get(..8) != Some(&MAGIC[..]) {
        return Err(PackError::BadMagic);
    }
    if rd_usize(bytes, 8) != Some(bytes.len()) {
        return Err(PackError::BadLength);
    }
    if bytes.len() > MAX_PACK_BYTES {
        return Err(PackError::TooLarge);
    }
    if rd_u32(bytes, CRC_FIELD.start) != Some(pack_crc(bytes)) {
        return Err(PackError::BadCrc);
    }
    let name_field = bytes.get(16..40).ok_or(PackError::BadName)?;
    let family_len = name_field
        .iter()
        .position(|b| *b == 0)
        .ok_or(PackError::BadName)?;
    let (name, pad) = name_field.split_at(family_len);
    if !valid_family(name) || pad.iter().any(|b| *b != 0) {
        return Err(PackError::BadName);
    }
    if bytes[40] > 1 {
        return Err(PackError::BadWeight);
    }
    let strike_count = usize::from(bytes[42]);
    if strike_count == 0 || strike_count > MAX_STRIKES {
        return Err(PackError::BadStrikeCount);
    }
    let strike_dir_off = rd_usize(bytes, 44).ok_or(PackError::BadStrike)?;
    if table(bytes, strike_dir_off, strike_count, STRIKE_ENTRY_LEN).is_none() {
        return Err(PackError::BadStrike);
    }
    let mut prev_h = 0u8;
    for i in 0..strike_count {
        let strike = read_strike(bytes, strike_dir_off + i * STRIKE_ENTRY_LEN)?;
        if strike.box_h() <= prev_h {
            return Err(PackError::BadStrike);
        }
        prev_h = strike.box_h();
        validate_strike(&strike)?;
    }
    Ok(Pack {
        bytes,
        family_len,
        strike_count,
        strike_dir_off,
    })
}

/// Re-open bytes that `parse` ALREADY accepted (the registry keeps a loaded
/// pack's bytes and re-opens them per draw; re-running the CRC and the table
/// walk over ~0.5 MiB for every string would dominate text drawing).  Only
/// the header is re-read.  This is not a validator — but it is still safe on
/// arbitrary bytes, because every later lookup is bounds-checked and returns
/// `None`/0 instead of indexing.
pub fn open_validated(bytes: &[u8]) -> Option<Pack<'_>> {
    if bytes.len() < HEADER_LEN || bytes.get(..8) != Some(&MAGIC[..]) {
        return None;
    }
    let family_len = bytes.get(16..40)?.iter().position(|b| *b == 0)?;
    let strike_count = usize::from(*bytes.get(42)?);
    let strike_dir_off = rd_usize(bytes, 44)?;
    if strike_count == 0 || strike_count > MAX_STRIKES {
        return None;
    }
    table(bytes, strike_dir_off, strike_count, STRIKE_ENTRY_LEN)?;
    Some(Pack {
        bytes,
        family_len,
        strike_count,
        strike_dir_off,
    })
}

/// File extension of a font pack in `/system/fonts/`.
pub const PACK_EXT: &str = ".nxf";

/// `inter-bold` -> (`inter`, true).  A pack file is named
/// `<family>-<regular|bold>.nxf`; this splits the stem (no extension) and
/// refuses anything else, so a stray file in the fonts directory is ignored
/// instead of guessed at.
pub fn split_stem(stem: &str) -> Option<(&str, bool)> {
    let (family, bold) = if let Some(f) = stem.strip_suffix("-regular") {
        (f, false)
    } else if let Some(f) = stem.strip_suffix("-bold") {
        (f, true)
    } else {
        return None;
    };
    valid_family(family.as_bytes()).then_some((family, bold))
}

/// The weight word used in pack file names and listings.
pub fn weight_name(bold: bool) -> &'static str {
    if bold {
        "bold"
    } else {
        "regular"
    }
}
