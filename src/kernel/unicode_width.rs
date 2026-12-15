//! Terminal display-width and UTF-8 boundary helpers (2026-10-27).
//!
//! Pure `no_std` leaf — no allocator, no kernel dependencies — so it can be
//! re-included by the host test crates (same pattern as `par_slot.rs`,
//! `console_line.rs`).
//!
//! Why this exists: the console line buffer holds raw UTF-8 *bytes*, but three
//! different places need *display columns*:
//!
//!   * the readline cursor math (`redraw_input_line`, `readline_move_left` /
//!     `readline_move_right`) — `ESC[{n}D`/`ESC[{n}C` counts terminal cells,
//!     not bytes, and a CJK char occupies two cells;
//!   * the output pager (`ConsolePager`) — wrap must happen at 80 *columns*,
//!     so a CJK model answer must not wrap at 80 *bytes* (~26 glyphs);
//!   * byte-capped buffer truncation (`floor_char_boundary`) — a cap must
//!     never split a multi-byte sequence.
//!
//! The width tables below are a *wcwidth approximation*, not full UAX#11:
//! they cover the zero-width/combining ranges and the East-Asian
//! wide/fullwidth ranges that matter for the scripts this OS handles
//! (CJK, Cyrillic, Greek, Arabic, Indic, Thai). Exotic blocks (e.g. the
//! ambient "ambiguous width" category, which glibc renders narrow and many
//! CJK terminals render wide) resolve to narrow here — a terminal with a
//! different wcwidth may show minor cursor drift there, but core scripts
//! are exact. Grapheme clustering and combining-mark stacking are
//! deliberately out of scope (see the i18n plan's "out of scope" list).

/// `true` when `b` is a UTF-8 continuation byte (`10xxxxxx`).
#[inline]
pub fn is_continuation(b: u8) -> bool {
    (b & 0xC0) == 0x80
}

// Zero-width ranges: combining marks, format controls, variation selectors.
// Sorted, non-overlapping, inclusive endpoints. Notable members:
//   U+0300–036F combining diacriticals, U+0483–0489 Cyrillic combining,
//   U+0591–05BD Hebrew points, U+0610–061A / U+064B–065F / U+0670 /
//   U+06D6–06DC Arabic marks, U+0900–0903 + U+093A–094F Indic signs,
//   U+200B–200F zero-width/format, U+20D0–20F0 combining marks for symbols,
//   U+FE00–FE0F variation selectors, U+FEFF BOM/ZWNBSP.
const ZERO_WIDTH_RANGES: &[(u32, u32)] = &[
    (0x00AD, 0x00AD), // soft hyphen
    (0x0300, 0x036F),
    (0x0483, 0x0489),
    (0x0591, 0x05BD),
    (0x05BF, 0x05BF),
    (0x05C1, 0x05C2),
    (0x05C4, 0x05C5),
    (0x05C7, 0x05C7),
    (0x0610, 0x061A),
    (0x064B, 0x065F),
    (0x0670, 0x0670),
    (0x06D6, 0x06DC),
    (0x06DF, 0x06E4),
    (0x06E7, 0x06E8),
    (0x06EA, 0x06ED),
    (0x0711, 0x0711),
    (0x0730, 0x074A),
    (0x07A6, 0x07B0),
    (0x08E3, 0x0902),
    (0x0903, 0x0903), // Devanagari sign visarga (spacing on some wcwidths; kept zero)
    (0x093A, 0x093A),
    (0x093C, 0x093C),
    (0x0941, 0x0948),
    (0x094D, 0x094D),
    (0x0951, 0x0957),
    (0x0962, 0x0963),
    (0x200B, 0x200F), // ZWSP, ZWNJ, ZWJ, LRM, RLM
    (0x202A, 0x202E), // bidi embeddings/overrides
    (0x2060, 0x2064), // word joiner, invisible operators
    (0x20D0, 0x20F0), // combining marks for symbols
    (0xFE00, 0xFE0F), // variation selectors
    (0xFE20, 0xFE2F), // combining half marks
    (0xFEFF, 0xFEFF), // BOM / zero-width no-break space
];

// Wide/fullwidth ranges (two terminal cells). Sorted, non-overlapping,
// inclusive endpoints: Hangul jamo, CJK radicals/ideographs, kana, CJK
// symbols/punctuation, Yi, Hangul syllables, compatibility ideographs,
// vertical forms, fullwidth forms, and the SMP/astral CJK extension blocks
// (kept for completeness; the framebuffer font is BMP-only so astral glyphs
// render as the fallback box on-device, but serial terminals show them).
const WIDE_RANGES: &[(u32, u32)] = &[
    (0x1100, 0x115F),   // Hangul jamo
    (0x2E80, 0x303E),   // CJK radicals, Kangxi, CJK symbols & punctuation
    (0x3041, 0x33FF),   // hiragana .. CJK compatibility
    (0x3400, 0x4DBF),   // CJK ext A
    (0x4E00, 0x9FFF),   // CJK unified ideographs
    (0xA000, 0xA4CF),   // Yi
    (0xAC00, 0xD7A3),   // Hangul syllables
    (0xF900, 0xFAFF),   // CJK compatibility ideographs
    (0xFE30, 0xFE4F),   // CJK compatibility forms / vertical forms
    (0xFF00, 0xFF60),   // fullwidth forms
    (0xFFE0, 0xFFE6),   // fullwidth signs
    (0x20000, 0x2FFFD), // CJK ext B..F
    (0x30000, 0x3FFFD), // CJK ext G+
];

#[inline]
fn in_ranges(table: &[(u32, u32)], cp: u32) -> bool {
    // Binary search; both tables are sorted and non-overlapping.
    let mut lo = 0usize;
    let mut hi = table.len();
    while lo < hi {
        let mid = usize::midpoint(lo, hi);
        let (start, end) = table[mid];
        if cp < start {
            hi = mid;
        } else if cp > end {
            lo = mid + 1;
        } else {
            return true;
        }
    }
    false
}

/// Terminal display width of one Unicode scalar value, in cells.
///
///   * `0` — ASCII/C0/C1 controls, combining marks, zero-width format chars
///     (they advance no cell of their own);
///   * `2` — East-Asian wide/fullwidth (CJK, kana, Hangul, fullwidth forms);
///   * `1` — everything else.
///
/// Approximation, not UAX#11 — see the module header.
pub fn char_width(ch: char) -> usize {
    let cp = ch as u32;
    if cp < 0x20 || (0x7F..=0x9F).contains(&cp) {
        return 0;
    }
    if in_ranges(ZERO_WIDTH_RANGES, cp) {
        return 0;
    }
    if in_ranges(WIDE_RANGES, cp) {
        return 2;
    }
    1
}

/// Display width of a valid UTF-8 string, in terminal cells.
pub fn str_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

/// Decode the char starting at byte `idx`, returning `(char, byte_len)`.
/// Returns `None` when the bytes at `idx` are not a well-formed UTF-8 head
/// (stray continuation, truncated or overlong sequence).
pub fn decode_char_at(s: &[u8], idx: usize) -> Option<(char, usize)> {
    let lead = *s.get(idx)?;
    let len = if lead < 0x80 {
        1
    } else if (0xC2..=0xDF).contains(&lead) {
        2
    } else if (0xE0..=0xEF).contains(&lead) {
        3
    } else if (0xF0..=0xF4).contains(&lead) {
        4
    } else {
        return None;
    };
    if idx + len > s.len() {
        return None;
    }
    let text = core::str::from_utf8(&s[idx..idx + len]).ok()?;
    text.chars().next().map(|ch| (ch, len))
}

/// Display width of a possibly-invalid UTF-8 byte slice, in terminal cells.
/// Invalid bytes (stray continuations, truncated sequences) count as one
/// cell each — the same "one replacement glyph per bad byte" behaviour the
/// terminal itself applies, so the pager's wrap point matches what is drawn.
pub fn bytes_width(s: &[u8]) -> usize {
    let mut width = 0usize;
    let mut i = 0usize;
    while i < s.len() {
        if let Some((ch, len)) = decode_char_at(s, i) {
            width += char_width(ch);
            i += len;
        } else {
            width += 1;
            i += 1;
        }
    }
    width
}

/// Largest char boundary `<= idx` (clamped to `s.len()`).
///
/// For byte-capped copies of UTF-8 text: truncating at this index never
/// splits a multi-byte sequence and never strands a continuation byte at
/// the end of the buffer.
pub fn floor_char_boundary(s: &[u8], idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && i < s.len() && is_continuation(s[i]) {
        i -= 1;
    }
    i
}

/// Start of the char that ends at or before `idx` — the byte offset one
/// full codepoint to the left, for cursor movement.
pub fn prev_char_boundary(s: &[u8], idx: usize) -> usize {
    if idx == 0 {
        return 0;
    }
    floor_char_boundary(s, idx - 1)
}

/// Byte offset one full codepoint to the right of `idx`: skips the byte at
/// `idx` plus any continuation bytes that follow it.
pub fn next_char_boundary(s: &[u8], idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    let mut i = idx + 1;
    while i < s.len() && is_continuation(s[i]) {
        i += 1;
    }
    i
}
