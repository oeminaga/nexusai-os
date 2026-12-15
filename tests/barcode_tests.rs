//! Host tests for `src/kernel/barcode.rs` (2026-11-03).  Unit vectors here;
//! scannability is proven by a reference decoder: with `BARCODE_DUMP_DIR`
//! set, `dump_corpus_for_reference_decoder` writes every corpus symbol as a
//! PBM and `tools/barcode_check.py` decodes them with zxing-cpp and compares
//! the text.  The golden digests below pin those zxing-verified symbols, so
//! CI catches a regression without needing the decoder.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/barcode.rs"]
mod barcode;

use barcode::*;

/// Symbols the reference decoder round-trips (format, data).
const CORPUS: &[(&str, &str)] = &[
    ("qr", "HELLO WORLD"),
    ("qr", "01234567"),
    ("qr", "https://example.org/patient?id=12345"),
    ("qr", "NexusAI OS — lab sample 7, café"),
    ("qr", "WIFI:T:WPA;S:ward-3;P:correct horse battery;;"),
    ("qr", "Version seven needs 154+ bytes of data so this line keeps going with words until it is long enough, alright, nearly there, just a bit more."),
    ("qr", "A much longer payload that pushes the symbol well past version ten so the character-count field widens to sixteen bits and the block structure gets several short and long blocks interleaved together, which is the part of the encoder most likely to be wrong if any table entry were off by one. Repeat: the quick brown fox jumps over the lazy dog 0123456789."),
    ("code128", "PJJ123C"),
    ("code128", "12345678"),
    ("code128", "SPEC-0042-77"),
    ("code128", "LOT 2026110312345"),
    ("code128", "1234567"),
    ("code128", "Hello, World!"),
    ("ean13", "400638133393"),
    ("ean13", "5901234123457"),
    ("upca", "03600029145"),
    ("upca", "012345678905"),
    ("datamatrix", "A"),
    ("datamatrix", "123456"),
    ("datamatrix", "Hello DM"),
    ("datamatrix", "(01)00012345678905(17)271231(10)LOT42"),
    ("datamatrix", "UDI device 0042 serial SN-778899 lot 2026-11-03 exp 2028"),
    ("datamatrix", "A Data Matrix symbol with enough text to need the multi-region thirty-two and larger sizes, testing the region split."),
    ("datamatrix", "naïve"),
];

fn enc(f: &str, d: &str) -> Symbol {
    encode(Format::from_name(f).unwrap(), d.as_bytes())
        .unwrap_or_else(|e| panic!("{f} {d:?}: {}", e.code()))
}

/// FNV-1a over the module matrix — a stable fingerprint for the goldens.
fn digest(s: &Symbol) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for y in 0..s.height {
        for x in 0..s.width {
            h ^= u64::from(s.get(x, y));
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h ^ (s.width as u64) << 32 ^ s.height as u64
}

#[test]
fn format_names_round_trip() {
    for f in [
        Format::Qr,
        Format::Code128,
        Format::Ean13,
        Format::UpcA,
        Format::DataMatrix,
    ] {
        assert_eq!(Format::from_name(f.name()), Some(f));
    }
    assert_eq!(Format::from_name("dm"), Some(Format::DataMatrix));
    assert_eq!(Format::from_name("QR"), None);
}

#[test]
fn ean_check_digits_match_published_examples() {
    let d = |s: &str| s.bytes().map(|c| c - b'0').collect::<Vec<u8>>();
    assert_eq!(ean_check_digit(&d("400638133393")), 1);
    assert_eq!(ean_check_digit(&d("590123412345")), 7);
    // UPC-A 036000291452: check over the 11 digits.
    assert_eq!(ean_check_digit(&d("03600029145")), 2);
}

#[test]
fn ean13_computes_or_verifies_the_check_digit() {
    assert_eq!(enc("ean13", "400638133393").text, "4006381333931");
    assert_eq!(enc("ean13", "4006381333931").text, "4006381333931");
    assert_eq!(
        encode(Format::Ean13, b"4006381333932"),
        Err(Error::BadCheckDigit)
    );
    assert_eq!(encode(Format::Ean13, b"40063813339"), Err(Error::BadLength));
    assert_eq!(encode(Format::Ean13, b"40063813339x"), Err(Error::BadChar));
    assert_eq!(enc("ean13", "400638133393").width, 95);
}

#[test]
fn upca_is_ean13_with_a_leading_zero() {
    let u = enc("upca", "03600029145");
    let e = enc("ean13", "003600029145");
    assert_eq!(u.text, "036000291452");
    assert_eq!(digest(&u), digest(&e));
}

#[test]
fn code128_values_use_set_b_and_switch_to_c_for_digit_runs() {
    let v = code128_values(b"PJJ123C").unwrap();
    assert_eq!(&v[..8], &[104, 48, 42, 42, 17, 18, 19, 35]);
    assert_eq!(v.len(), 9);
    // All-digit even input starts in C and packs pairs.
    let v = code128_values(b"12345678").unwrap();
    assert_eq!(&v[..5], &[105, 12, 34, 56, 78]);
    // An odd leading run starts C, then drops to B for the last digit.
    let v = code128_values(b"1234567").unwrap();
    assert_eq!(&v[..6], &[105, 12, 34, 56, 100, 23]);
    assert_eq!(code128_values("é".as_bytes()), Err(Error::BadChar));
    assert_eq!(code128_values(b"tab\there"), Err(Error::BadChar));
}

#[test]
fn code128_width_is_eleven_per_value_plus_stop() {
    let s = enc("code128", "PJJ123C");
    assert_eq!(s.width, 9 * 11 + 13);
    assert!(s.get(0, 0), "starts with a bar");
    assert!(s.get(s.width - 1, 0), "stop ends with a bar");
}

#[test]
fn datamatrix_ascii_encodation_packs_digit_pairs() {
    assert_eq!(datamatrix_codewords(b"123456"), vec![142, 164, 186]);
    assert_eq!(datamatrix_codewords(b"A"), vec![66]);
    assert_eq!(datamatrix_codewords(b"1A"), vec![50, 66]);
    assert_eq!(datamatrix_codewords(&[0xE9]), vec![235, 0xE9 - 128 + 1]);
}

#[test]
fn datamatrix_picks_the_smallest_square_and_draws_the_finder() {
    let s = enc("datamatrix", "A");
    assert_eq!((s.width, s.height), (10, 10));
    for k in 0..10 {
        assert!(s.get(0, k), "left edge solid");
        assert!(s.get(k, 9), "bottom edge solid");
        assert_eq!(s.get(k, 0), k % 2 == 0, "top edge alternates");
    }
    assert_eq!(enc("datamatrix", &"7".repeat(124)).width, 32);
    assert_eq!(
        encode(Format::DataMatrix, "x".repeat(175).as_bytes()),
        Err(Error::TooLong)
    );
}

#[test]
fn qr_picks_version_and_mode_by_content() {
    assert_eq!(enc("qr", "HELLO WORLD").width, 21); // alnum, v1-M
    assert_eq!(enc("qr", "01234567").width, 21); // numeric
                                                 // 14 lowercase bytes is v1-M's byte capacity; 15 needs v2.
    assert_eq!(enc("qr", &"a".repeat(14)).width, 21);
    assert_eq!(enc("qr", &"a".repeat(15)).width, 25);
    // Finder: 7x7 dark ring at the top-left.
    let s = enc("qr", "HELLO WORLD");
    for k in 0..7 {
        assert!(s.get(k, 0) && s.get(0, k) && s.get(k, 6) && s.get(6, k));
    }
    assert!(!s.get(1, 1) && s.get(2, 2));
}

#[test]
fn input_bounds_are_errors_not_panics() {
    for f in [
        Format::Qr,
        Format::Code128,
        Format::Ean13,
        Format::UpcA,
        Format::DataMatrix,
    ] {
        assert_eq!(encode(f, b""), Err(Error::Empty));
        assert_eq!(encode(f, &[b'1'; MAX_DATA + 1]), Err(Error::TooLong));
    }
    // Largest QR the cap allows encodes.
    assert!(encode(Format::Qr, &[b'z'; MAX_DATA]).is_ok());
    // Every byte value is valid QR byte-mode data.
    let all: Vec<u8> = (0..=255).collect();
    assert!(encode(Format::Qr, &all).is_ok());
    assert!(encode(Format::DataMatrix, &all[..100]).is_ok());
}

#[test]
fn fit_uses_whole_pixels_per_module_and_centres() {
    let s = enc("qr", "HELLO WORLD"); // 21 + 2*4 = 29
    let p = fit(&s, 300, 200, 16).unwrap();
    assert_eq!(p.scale, 6); // 200 / 29
    assert_eq!(p.x, (300 - 29 * 6) / 2 + 4 * 6);
    assert_eq!(p.y, (200 - 29 * 6) / 2 + 4 * 6);
    assert_eq!(fit(&s, 28, 200, 16), None, "no sub-pixel modules");
    let c = enc("code128", "PJJ123C"); // 112 + 20 = 132
    let p = fit(&c, 400, 120, 16).unwrap();
    assert_eq!(p.scale, 3);
    assert_eq!(p.text_h, 16);
    assert!(p.bar_h + p.text_h <= 120);
    let p = fit(&c, 400, 20, 16).unwrap();
    assert_eq!(p.text_h, 0, "text dropped when it would crowd the bars");
}

#[test]
fn runs_cover_exactly_the_dark_modules() {
    let s = enc("code128", "SPEC-0042-77");
    let dark: usize = s.runs(0).iter().map(|r| r.1).sum();
    assert_eq!(dark, (0..s.width).filter(|&x| s.get(x, 0)).count());
}

#[test]
fn preview_has_one_line_per_two_rows_for_2d() {
    let s = enc("qr", "HELLO WORLD"); // 29 total rows
    let lines = preview_lines(&s, 0);
    assert_eq!(lines.len(), 15);
    assert!(lines.iter().all(|l| l.chars().count() == 29));
    let c = enc("ean13", "400638133393");
    let lines = preview_lines(&c, 3);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0].chars().count(), (95 + 20 + 1) / 2);
}

/// Goldens: digests of the corpus symbols zxing-cpp decoded correctly
/// (tools/barcode_check.py, 2026-11-03).  A change here means the encoder
/// output changed — re-run the reference decoder before updating them.
const GOLDEN: &[u64] = &[
    0x1c37614dce5b2c40,
    0xe95cf1bdab601f02,
    0x45338174ea73e1f9,
    0xddfdfc9d7e626441,
    0x11320791507a4089,
    0x23125c0053b80a1a,
    0xf2188e5a264f42aa,
    0x5967030cff1cd476,
    0xce69757e185fbd36,
    0xb6bf2802631c4e22,
    0x5a9019fad00a9050,
    0x4248492619793b54,
    0xd3cd218eb10d4928,
    0x2bb46d13d5c53c15,
    0xbd2ae8074cfbffc5,
    0x86ed2ed18f7f1612,
    0x1c4b1a1f684b23d8,
    0x79f9096094ddb27f,
    0x6822eb74ffb057da,
    0x4f1916d6e99932fd,
    0xaa70e4166ca67b95,
    0xb68baa4813c586b6,
    0xdaf7572f6dba25a0,
    0x1c69ef12e42cd506,
];

#[test]
fn corpus_matches_reference_verified_goldens() {
    let got: Vec<u64> = CORPUS.iter().map(|(f, d)| digest(&enc(f, d))).collect();
    assert_eq!(
        got, GOLDEN,
        "encoder output changed: run tools/barcode_check.py, then update"
    );
}

#[test]
fn dump_corpus_for_reference_decoder() {
    let Ok(dir) = std::env::var("BARCODE_DUMP_DIR") else {
        return;
    };
    let mut manifest = String::new();
    for (i, (f, d)) in CORPUS.iter().enumerate() {
        let s = enc(f, d);
        let scale = 4;
        let tw = s.total_width() * scale;
        let th = if s.format.is_linear() {
            80
        } else {
            s.total_height() * scale
        };
        let mut pbm = format!("P1\n{tw} {th}\n");
        for py in 0..th {
            for px in 0..tw {
                let mx = (px / scale) as isize - s.quiet as isize;
                let my = if s.format.is_linear() {
                    0
                } else {
                    (py / scale) as isize - s.quiet as isize
                };
                let dark = mx >= 0 && my >= 0 && s.get(mx as usize, my as usize);
                pbm.push_str(if dark { "1 " } else { "0 " });
            }
            pbm.push('\n');
        }
        let name = format!("{i:02}-{f}.pbm");
        std::fs::write(format!("{dir}/{name}"), pbm).unwrap();
        manifest.push_str(&format!("{name}\t{f}\t{}\n", hex(d.as_bytes())));
    }
    std::fs::write(format!("{dir}/manifest.tsv"), manifest).unwrap();
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
