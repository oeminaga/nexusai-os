//! Host tests for the font library (2026-11-28): the `NXFP0001` pack parser
//! (`src/kernel/font_pack.rs`).  Packs are built by the std-only
//! `support/font_pack_builder.rs`, which carries its own CRC, so writer and
//! parser check each other.  Spec:
//! docs/superpowers/specs/2026-11-28-font-library-design.md

#[path = "support/font_pack_builder.rs"]
mod builder;
#[allow(dead_code)]
#[path = "../src/kernel/font_pack.rs"]
mod font_pack;

use builder::{refix_crc, PackBuilder, GLYPH_ENTRY_LEN, HEADER_LEN, STRIKE_ENTRY_LEN};
use font_pack::{parse, PackError};

fn two_strike_pack() -> Vec<u8> {
    PackBuilder::new("inter", false)
        .strike(16, 12, 4)
        .glyph('A', 7, 1, 2, 3, 2, &[0xF, 0x0, 0x8, 0x1, 0x2, 0x3])
        .strike(32, 24, 8)
        .glyph('A', 14, 2, 4, 2, 1, &[0x0, 0xF])
        .build()
}

fn code_of(bytes: &[u8]) -> &'static str {
    match parse(bytes) {
        Ok(_) => "ok",
        Err(e) => e.code(),
    }
}

#[test]
fn parses_built_pack() {
    let bytes = two_strike_pack();
    let pack = parse(&bytes).expect("valid pack");
    assert_eq!(pack.family(), "inter");
    assert!(!pack.bold());
    assert!(!pack.monospace());
    assert_eq!(pack.strike_heights().collect::<Vec<_>>(), vec![16, 32]);
    let s = pack.strike_for(32).unwrap();
    assert_eq!(s.box_h(), 32);
    assert_eq!(s.ascent(), 24);
    let g = s.glyph('A' as u32).unwrap();
    assert_eq!((g.advance, g.bx, g.by, g.w, g.h), (14, 2, 4, 2, 1));
    assert_eq!(g.alpha(0, 0), 0);
    assert_eq!(g.alpha(1, 0), 255);
    let g16 = pack.strike_for(16).unwrap().glyph('A' as u32).unwrap();
    assert_eq!((g16.advance, g16.bx, g16.by, g16.w, g16.h), (7, 1, 2, 3, 2));
    assert_eq!(g16.alpha(0, 0), 255);
    assert_eq!(g16.alpha(2, 0), 0x8 * 17);
    assert_eq!(g16.alpha(0, 1), 17);
    assert_eq!(g16.alpha(2, 1), 0x3 * 17);
    // Outside the bitmap reads as transparent, never panics.
    assert_eq!(g16.alpha(3, 0), 0);
    assert_eq!(g16.alpha(0, 2), 0);
    assert!(s.glyph('B' as u32).is_none());
}

#[test]
fn bold_and_flags_round_trip() {
    let bytes = PackBuilder::new("jetbrains-mono", true)
        .flags(0b11)
        .strike(16, 12, 4)
        .build();
    let pack = parse(&bytes).unwrap();
    assert_eq!(pack.family(), "jetbrains-mono");
    assert!(pack.bold());
    assert!(pack.monospace());
}

#[test]
fn strike_selection() {
    let bytes = PackBuilder::new("x", false)
        .strike(16, 12, 4)
        .strike(32, 24, 8)
        .strike(64, 48, 16)
        .build();
    let pack = parse(&bytes).unwrap();
    assert_eq!(pack.strike_for(48).unwrap().box_h(), 32);
    assert_eq!(pack.strike_for(96).unwrap().box_h(), 64);
    assert_eq!(pack.strike_for(64).unwrap().box_h(), 64);
    assert!(pack.strike_for(8).is_none());
}

#[test]
fn space_glyph_has_no_bitmap() {
    let bytes = PackBuilder::new("x", false)
        .strike(16, 12, 4)
        .glyph(' ', 5, 0, 0, 0, 0, &[])
        .build();
    let pack = parse(&bytes).unwrap();
    let g = pack.strike_for(16).unwrap().glyph(0x20).unwrap();
    assert_eq!(g.advance, 5);
    assert!(g.coverage.is_empty());
    assert_eq!(g.alpha(0, 0), 0);
}

#[test]
fn kern_lookup() {
    let bytes = PackBuilder::new("x", false)
        .strike(16, 12, 4)
        .solid('A', 8, 2, 2)
        .solid('V', 8, 2, 2)
        .kern('A', 'V', -2)
        .kern('A', 'A', 1)
        .build();
    let pack = parse(&bytes).unwrap();
    let s = pack.strike_for(16).unwrap();
    assert_eq!(s.kern('A' as u32, 'V' as u32), -2);
    assert_eq!(s.kern('A' as u32, 'A' as u32), 1);
    assert_eq!(s.kern('V' as u32, 'A' as u32), 0);
}

#[test]
fn crc_matches_independent_implementation() {
    let data = b"123456789";
    assert_eq!(font_pack::crc32c(data), 0xE306_9283);
    assert_eq!(builder::crc32c_bitwise(data), 0xE306_9283);
}

#[test]
fn refusals() {
    let good = PackBuilder::new("x", false)
        .strike(16, 12, 4)
        .solid('A', 8, 2, 2)
        .solid('B', 8, 2, 2)
        .kern('A', 'A', 1)
        .kern('A', 'B', 1)
        .build();
    assert_eq!(code_of(&good), "ok");
    let strike0 = HEADER_LEN;
    let glyph0 = HEADER_LEN + STRIKE_ENTRY_LEN;
    let kern0 = glyph0 + 2 * GLYPH_ENTRY_LEN;
    let mutate = |f: &dyn Fn(&mut Vec<u8>)| {
        let mut b = good.clone();
        f(&mut b);
        refix_crc(&mut b);
        code_of(&b)
    };

    assert_eq!(code_of(&good[..10]), "FP01");
    let mut b = good.clone();
    b[0] ^= 1;
    assert_eq!(code_of(&b), "FP02");
    let mut b = good.clone();
    b.push(0);
    assert_eq!(code_of(&b), "FP03");
    let mut big = vec![0u8; 4 * 1024 * 1024 + 1];
    big[..8].copy_from_slice(b"NXFP0001");
    let n = big.len() as u32;
    big[8..12].copy_from_slice(&n.to_le_bytes());
    assert_eq!(code_of(&big), "FP04");
    let mut b = good.clone();
    let last = b.len() - 1;
    b[last] ^= 0x10;
    assert_eq!(code_of(&b), "FP05");

    assert_eq!(
        code_of(&PackBuilder::new("Inter!", false).strike(16, 12, 4).build()),
        "FP06"
    );
    assert_eq!(
        code_of(&PackBuilder::new("", false).strike(16, 12, 4).build()),
        "FP06"
    );
    // A 24-byte name leaves no NUL terminator.
    assert_eq!(
        code_of(
            &PackBuilder::new("abcdefghijklmnopqrstuvwx", false)
                .strike(16, 12, 4)
                .build()
        ),
        "FP06"
    );
    // Bytes after the first NUL must be NUL.
    assert_eq!(mutate(&|b| b[16 + 5] = b'z'), "FP06");
    assert_eq!(mutate(&|b| b[40] = 2), "FP07");
    assert_eq!(mutate(&|b| b[42] = 0), "FP08");
    assert_eq!(mutate(&|b| b[42] = 13), "FP08");
    assert_eq!(mutate(&|b| b[strike0] = 0), "FP09");
    assert_eq!(
        mutate(&|b| {
            let n = b.len() as u32;
            b[44..48].copy_from_slice(&n.to_le_bytes());
        }),
        "FP09"
    );
    // Ascent taller than the box.
    assert_eq!(mutate(&|b| b[strike0 + 1] = 17), "FP09");
    // Unsorted glyph table: 'A' becomes 'C', after 'B'.
    assert_eq!(mutate(&|b| b[glyph0] = b'C'), "FP10");
    assert_eq!(
        mutate(&|b| b[strike0 + 4..strike0 + 6].copy_from_slice(&4097u16.to_le_bytes())),
        "FP10"
    );
    assert_eq!(
        mutate(&|b| b[glyph0..glyph0 + 4].copy_from_slice(&0x0011_0000u32.to_le_bytes())),
        "FP10"
    );
    assert_eq!(mutate(&|b| b[glyph0 + 7] = 129), "FP11");
    assert_eq!(mutate(&|b| b[glyph0 + 8] = 129), "FP11");
    assert_eq!(
        mutate(&|b| b[glyph0 + 12..glyph0 + 16].copy_from_slice(&0xFFFF_FF00u32.to_le_bytes())),
        "FP12"
    );
    // Unsorted kern table: (A,A) becomes (A,C), after (A,B).
    assert_eq!(mutate(&|b| b[kern0 + 4] = b'C'), "FP13");
    assert_eq!(
        mutate(&|b| b[strike0 + 8..strike0 + 12].copy_from_slice(&0x00FF_FFFFu32.to_le_bytes())),
        "FP13"
    );
}

#[test]
fn strikes_must_ascend() {
    let bytes = PackBuilder::new("x", false)
        .strike(32, 24, 8)
        .strike(16, 12, 4)
        .build();
    assert_eq!(code_of(&bytes), "FP09");
}

#[test]
fn error_codes_are_stable() {
    use PackError::*;
    let all = [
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
    ];
    for (i, e) in all.iter().enumerate() {
        assert_eq!(e.code(), format!("FP{:02}", i + 1));
    }
}

/// The committed fixture pack (Inter, U+0020..007E, boxes 16 and 32, built by
/// `tools/font_to_pack.py`) read by the kernel parser must match the dump the
/// PACKER's own reader wrote: two independent readers, one file.
#[test]
fn fixture_matches_packer_dump() {
    let bytes = std::fs::read("tests/fixtures/fontpack/fixture-regular.nxf").expect("fixture pack");
    let dump =
        std::fs::read_to_string("tests/fixtures/fontpack/fixture-regular.dump.txt").expect("dump");
    let pack = parse(&bytes).expect("fixture parses");
    assert_eq!(pack.family(), "fixture");
    assert_eq!(pack.strike_heights().collect::<Vec<_>>(), vec![16, 32]);
    let mut lines = 0usize;
    for line in dump
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
    {
        // box_h cp advance bx by w h crc32c(coverage)
        let f: Vec<i64> = line
            .split_whitespace()
            .map(|t| {
                i64::from_str_radix(
                    t.trim_start_matches("0x"),
                    if t.starts_with("0x") { 16 } else { 10 },
                )
                .unwrap()
            })
            .collect();
        let s = pack.strike_for(f[0] as usize).unwrap();
        assert_eq!(i64::from(s.box_h()), f[0]);
        let g = s
            .glyph(f[1] as u32)
            .unwrap_or_else(|| panic!("glyph {:#x} missing", f[1]));
        assert_eq!(
            (
                i64::from(g.advance),
                i64::from(g.bx),
                i64::from(g.by),
                i64::from(g.w),
                i64::from(g.h)
            ),
            (f[2], f[3], f[4], f[5], f[6]),
            "glyph {:#x} at {}",
            f[1],
            f[0]
        );
        assert_eq!(
            i64::from(font_pack::crc32c(g.coverage)),
            f[7],
            "coverage of {:#x} at {}",
            f[1],
            f[0]
        );
        lines += 1;
    }
    assert_eq!(lines, 2 * 95, "95 printable ASCII glyphs per strike");
    // Sanity of the conversion itself: letters are inked, the space is not.
    let s16 = pack.strike_for(16).unwrap();
    assert!(s16
        .glyph('A' as u32)
        .unwrap()
        .coverage
        .iter()
        .any(|b| *b != 0));
    assert!(s16.glyph(' ' as u32).unwrap().coverage.is_empty());
}

// ---------------------------------------------------------------------------
// Text layout walk (`src/kernel/font_text.rs`): which glyph comes from the
// pack, which falls back to the builtin font, and where each one sits.
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[path = "../src/kernel/font_text.rs"]
mod font_text;

use font_text::{clip_span, layout, Run};

/// Builtin stand-in: CJK advances two 8-px cells, everything else one.
fn builtin_adv(scale: usize) -> impl Fn(char) -> usize {
    move |ch| {
        if (ch as u32) >= 0x2E80 {
            16 * scale
        } else {
            8 * scale
        }
    }
}

fn collect(strike: Option<&font_pack::Strike>, s: &str, scale: usize) -> (usize, Vec<Run>) {
    let mut runs = Vec::new();
    let w = layout(strike, s, builtin_adv(scale), |r| runs.push(r));
    (w, runs)
}

fn latin_pack() -> Vec<u8> {
    let mut b = PackBuilder::new("x", false).strike(32, 24, 8);
    for ch in ['G', 'r', 'ö', 'ß', 'e', ' ', 'A', 'V'] {
        b = b.solid(ch, 9, 2, 2);
    }
    b.kern('A', 'V', -2).build()
}

#[test]
fn layout_mixed_fallback() {
    let bytes = latin_pack();
    let pack = parse(&bytes).unwrap();
    let strike = pack.strike_for(32).unwrap();
    let (w, runs) = collect(Some(&strike), "Größe 日", 2);
    // Six pack glyphs at 9 px, then the CJK char from the builtin font.
    assert_eq!(w, 6 * 9 + 32);
    assert_eq!(runs.len(), 7);
    assert!(matches!(runs[0], Run::Pack { cp: 0x47, x: 0 }));
    assert!(matches!(runs[2], Run::Pack { cp: 0xF6, x: 18 }));
    assert!(matches!(runs[6], Run::Builtin { ch: '日', x: 54 }));
}

#[test]
fn layout_kerning_and_saturation() {
    let bytes = latin_pack();
    let pack = parse(&bytes).unwrap();
    let strike = pack.strike_for(32).unwrap();
    let (w, runs) = collect(Some(&strike), "AV", 2);
    assert_eq!(w, 2 * 9 - 2);
    assert!(matches!(runs[1], Run::Pack { cp: 0x56, x: 7 }));
    // Kerning never applies across a builtin glyph: A, CJK, V.
    let (w, _) = collect(Some(&strike), "A日V", 2);
    assert_eq!(w, 9 + 32 + 9);

    // A kern larger than the pen position cannot move a glyph left of the
    // start: x saturates at 0.
    let tight = PackBuilder::new("x", false)
        .strike(16, 12, 4)
        .solid('A', 3, 2, 2)
        .solid('V', 3, 2, 2)
        .kern('A', 'V', -127)
        .build();
    let pack = parse(&tight).unwrap();
    let strike = pack.strike_for(16).unwrap();
    let (w, runs) = collect(Some(&strike), "AV", 1);
    assert!(matches!(runs[1], Run::Pack { cp: 0x56, x: 0 }));
    assert_eq!(w, 3);
}

#[test]
fn layout_none_strike_is_builtin() {
    let (w, runs) = collect(None, "ab日", 3);
    assert_eq!(w, 24 + 24 + 48);
    assert!(runs.iter().all(|r| matches!(r, Run::Builtin { .. })));
}

#[test]
fn width_equals_draw_extent() {
    let bytes = std::fs::read("tests/fixtures/fontpack/fixture-regular.nxf").unwrap();
    let pack = parse(&bytes).unwrap();
    let strike = pack.strike_for(32).unwrap();
    // xorshift: deterministic pseudo-random printable strings, some with a
    // codepoint the fixture lacks.
    let mut seed = 0x2026_1128u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for _ in 0..200 {
        let len = (next() % 24) as usize;
        let s: String = (0..len)
            .map(|_| {
                let r = next();
                if r % 11 == 0 {
                    'é'
                } else {
                    char::from(0x20 + (r % 95) as u8)
                }
            })
            .collect();
        let mut last_end = 0usize;
        let w = layout(Some(&strike), &s, builtin_adv(2), |r| {
            last_end = match r {
                Run::Pack { cp, x } => x as usize + usize::from(strike.glyph(cp).unwrap().advance),
                Run::Builtin { ch, x } => x as usize + builtin_adv(2)(ch),
            };
        });
        assert_eq!(w, last_end, "string {s:?}");
    }
}

#[test]
fn clip_span_edges() {
    // (dst start, src start, len) of a w-wide span at x on a `limit`-wide row.
    assert_eq!(clip_span(-10, 4, 100), None); // fully left
    assert_eq!(clip_span(-3, 8, 100), Some((0, 3, 5))); // straddles left
    assert_eq!(clip_span(10, 8, 100), Some((10, 0, 8))); // inside
    assert_eq!(clip_span(96, 8, 100), Some((96, 0, 4))); // straddles right
    assert_eq!(clip_span(100, 8, 100), None); // fully right
    assert_eq!(clip_span(5, 0, 100), None); // empty
    assert_eq!(clip_span(-2, 200, 100), Some((0, 2, 100))); // wider than the row
    assert_eq!(clip_span(i32::MAX, 8, 100), None);
    assert_eq!(clip_span(i32::MIN, 8, 100), None);
}

#[test]
fn open_validated_matches_parse() {
    let bytes = std::fs::read("tests/fixtures/fontpack/fixture-regular.nxf").unwrap();
    let a = parse(&bytes).unwrap();
    let b = font_pack::open_validated(&bytes).expect("reopens");
    assert_eq!(a.family(), b.family());
    assert_eq!(
        a.strike_heights().collect::<Vec<_>>(),
        b.strike_heights().collect::<Vec<_>>()
    );
    let (ga, gb) = (
        a.strike_for(32).unwrap().glyph('g' as u32).unwrap(),
        b.strike_for(32).unwrap().glyph('g' as u32).unwrap(),
    );
    assert_eq!(ga.coverage, gb.coverage);
    // It is a cheap re-open, not a validator: garbage is still refused at
    // the header, and lookups on a damaged body return None, never panic.
    assert!(font_pack::open_validated(&bytes[..40]).is_none());
    let mut bad = bytes.clone();
    bad[0] = b'X';
    assert!(font_pack::open_validated(&bad).is_none());
}

#[test]
fn pack_file_stems() {
    assert_eq!(
        font_pack::split_stem("inter-regular"),
        Some(("inter", false))
    );
    assert_eq!(
        font_pack::split_stem("jetbrains-mono-bold"),
        Some(("jetbrains-mono", true))
    );
    assert_eq!(font_pack::split_stem("inter"), None);
    assert_eq!(font_pack::split_stem("-bold"), None);
    assert_eq!(font_pack::split_stem("Inter-regular"), None);
}

// ---------------------------------------------------------------------------
// Default-font policy (`font_text.rs`): what the UI font is after a reboot
// or after a family is removed.
// ---------------------------------------------------------------------------

#[test]
fn default_resolution() {
    use font_text::{default_after_remove, resolve_default};
    let has_inter = |n: &str| n == "inter";
    assert_eq!(resolve_default("inter", has_inter), "inter");
    assert_eq!(resolve_default("inter\n", has_inter), "inter");
    // The family is gone after a reboot (board per-boot FS key): builtin.
    assert_eq!(resolve_default("inter", |_| false), "builtin");
    assert_eq!(resolve_default("", has_inter), "builtin");
    assert_eq!(resolve_default("builtin", has_inter), "builtin");
    assert_eq!(resolve_default("Not A Name", |_| true), "builtin");

    // Removing the default's files: an embedded twin keeps the name...
    assert_eq!(default_after_remove("inter", "inter", true), "inter");
    // ...without one the default reverts to builtin...
    assert_eq!(default_after_remove("inter", "inter", false), "builtin");
    // ...and removing some other family changes nothing.
    assert_eq!(default_after_remove("inter", "noto-serif", false), "inter");
    assert_eq!(default_after_remove("builtin", "inter", false), "builtin");
}

/// 2026-11-28 (owner: "use the font"): with no saved choice the GUI uses the
/// preferred family when the image carries it; an explicit `builtin` stays.
#[test]
fn initial_default_prefers_inter_when_present() {
    use font_text::{initial_default, PREFERRED_FAMILY};
    assert_eq!(PREFERRED_FAMILY, "inter");
    let has_inter = |n: &str| n == "inter";
    let has_both = |n: &str| n == "inter" || n == "noto-serif";
    // Nothing saved (fresh device, or a board whose FS key changed).
    assert_eq!(initial_default(None, has_inter), "inter");
    assert_eq!(initial_default(Some(""), has_inter), "inter");
    // No packs in this image: the builtin font, as before.
    assert_eq!(initial_default(None, |_| false), "builtin");
    // The operator's saved choice wins, including an explicit builtin.
    assert_eq!(initial_default(Some("builtin\n"), has_inter), "builtin");
    assert_eq!(initial_default(Some("noto-serif"), has_both), "noto-serif");
    // A saved family that is gone falls to the preferred one, else builtin.
    assert_eq!(initial_default(Some("noto-serif"), has_inter), "inter");
    assert_eq!(initial_default(Some("noto-serif"), |_| false), "builtin");
}
