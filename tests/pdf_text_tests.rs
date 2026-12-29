//! Host tests for PDF text extraction (2026-12-28): `src/kernel/inflate.rs`
//! and `src/kernel/pdf_text.rs`.  `fixtures/pdf/modern.pdf` comes from the
//! Python script beside it (its own zlib, so packer and reader check each
//! other); the small files are built here.

extern crate alloc;

#[path = "../src/kernel/inflate.rs"]
mod inflate;
#[allow(dead_code)]
#[path = "../src/kernel/jpeg.rs"]
mod jpeg;
#[allow(dead_code)]
#[path = "../src/kernel/pdf_text.rs"]
mod pdf_text;
#[path = "../src/kernel/pdf_url.rs"]
mod pdf_url;
#[allow(dead_code)]
#[path = "../src/kernel/png_enc.rs"]
mod png_enc;

use inflate::InflateError;
use pdf_text::{Mode, PageText, Pdf, PdfError};

const MODERN: &[u8] = include_bytes!("fixtures/pdf/modern.pdf");

fn page(data: &[u8], index: usize, mode: Mode) -> Result<PageText, PdfError> {
    let mut tick = || false;
    Pdf::open(data, &mut tick)?.page_text(index, mode)
}

/// A file with one page; `font` is the font dictionary, `more` further
/// objects from number 6 on.  The table of contents is left out on purpose
/// (`table` = false) or written the classic way.
fn build(content: &[u8], filter: &str, font: &str, more: &[&str], table: bool) -> Vec<u8> {
    let mut objs: Vec<Vec<u8>> = vec![
        b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
        b"<</Type/Pages/Kids[3 0 R]/Count 1>>".to_vec(),
        b"<</Type/Page/Parent 2 0 R/Contents 4 0 R/Resources<</Font<</F 5 0 R>>/XObject<</X 6 0 R>>>>>>".to_vec(),
    ];
    let mut s = format!("<<{filter}/Length {}>>stream\n", content.len()).into_bytes();
    s.extend_from_slice(content);
    s.extend_from_slice(b"\nendstream");
    objs.push(s);
    objs.push(font.as_bytes().to_vec());
    objs.extend(more.iter().map(|m| m.as_bytes().to_vec()));
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut at = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        at.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    if table {
        let x = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", at.len() + 1).as_bytes(),
        );
        for a in &at {
            out.extend_from_slice(format!("{a:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{x}\n%%EOF",
                at.len() + 1
            )
            .as_bytes(),
        );
    }
    out
}

const PLAIN: &str = "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>";

fn text(content: &str) -> String {
    let f = build(content.as_bytes(), "", PLAIN, &[], true);
    page(&f, 0, Mode::Reading).unwrap().text
}

#[test]
fn a_modern_file_is_read_whole() {
    let mut tick = || false;
    let mut pdf = Pdf::open(MODERN, &mut tick).unwrap();
    assert_eq!(pdf.page_count(), 2);
    assert_eq!(pdf.title().unwrap().as_deref(), Some("Demo datasheet"));
    let p = pdf.page_text(0, Mode::Reading).unwrap();
    for want in [
        "Quad Core\n",
        "Clock (max): 2.4 GHz\ncafé € 5\n",
        "ABCD x\nαfi\u{FFFD}\n",
        "In a form\n",
    ] {
        assert!(p.text.contains(want), "{want:?} not in {:?}", p.text);
    }
    assert_eq!((p.unmapped, p.images), (1, 0));
    // The words of page 2 are a picture: that must show.
    let p = pdf.page_text(1, Mode::Reading).unwrap();
    assert_eq!((p.text.as_str(), p.chars, p.images), ("2\n", 1, 1));
    assert_eq!(
        pdf.page_text(2, Mode::Reading).unwrap_err(),
        PdfError::NoSuchPage
    );
}

#[test]
fn layout_keeps_the_columns_of_a_table() {
    let p = page(MODERN, 0, Mode::Layout).unwrap();
    let col = |a: &str, b: &str| {
        let l = p.text.lines().find(|l| l.contains(a)).unwrap();
        l.find(b).unwrap()
    };
    assert_eq!(col("Name", "Value"), col("Cores", "8"));
    assert!(col("Name", "Value") > 20);
}

#[test]
fn layout_keeps_a_space_the_file_drew() {
    // 18x, a space of its own, PLL: too close together to see a gap.
    let c = "BT /F 10 Tf 1 0 0 1 72 700 Tm (18x) Tj 1 0 0 1 88 700 Tm ( ) Tj 1 0 0 1 89 700 Tm (PLL) Tj ET";
    let f = build(c.as_bytes(), "", PLAIN, &[], true);
    assert_eq!(page(&f, 0, Mode::Layout).unwrap().text, "18x PLL\n");
}

#[test]
fn a_missing_or_wrong_table_is_rebuilt() {
    let c = b"BT /F 10 Tf 72 700 Td (still here) Tj ET";
    let f = build(c, "", PLAIN, &[], false);
    assert_eq!(page(&f, 0, Mode::Reading).unwrap().text, "still here\n");
    // Every offset is off by three.
    let mut f = build(c, "", PLAIN, &[], true);
    f.splice(9..9, *b"%x\n");
    assert_eq!(page(&f, 0, Mode::Reading).unwrap().text, "still here\n");
    // The compressed form: cut before the cross-reference stream.
    let cut = MODERN.windows(8).position(|w| w == b"16 0 obj").unwrap();
    let p = page(&MODERN[..cut], 0, Mode::Reading).unwrap();
    assert!(p.text.contains("Quad Core"));
}

#[test]
fn refusals_have_their_own_names() {
    assert_eq!(
        page(b"hello", 0, Mode::Reading).unwrap_err(),
        PdfError::NotPdf
    );
    assert_eq!(
        page(b"%PDF-1.4\n", 0, Mode::Reading).unwrap_err(),
        PdfError::Damaged
    );
    let f = build(b"", "", PLAIN, &[], true);
    let at = f.windows(5).position(|w| w == b"/Root").unwrap();
    let mut enc = f.clone();
    enc.splice(at..at, *b"/Encrypt 9 0 R");
    assert_eq!(
        page(&enc, 0, Mode::Reading).unwrap_err(),
        PdfError::Encrypted
    );
    let mut stop = || true;
    assert_eq!(
        Pdf::open(MODERN, &mut stop).err(),
        Some(PdfError::Cancelled)
    );
}

#[test]
fn nothing_that_steers_a_terminal_comes_out() {
    let t = text("BT /F 10 Tf 72 700 Td (a\\033[2Jb\\007\\177c) Tj ET");
    assert!(!t.chars().any(|c| c.is_control() && c != '\n'), "{t:?}");
}

#[test]
fn text_operators_move_as_they_should() {
    assert_eq!(
        text("BT /F 10 Tf 12 TL 72 700 Td (one) Tj (two) ' 0 0 (three) \" ET"),
        "one\ntwo\nthree\n"
    );
    // Drawn twice for bold: once in the text.
    assert_eq!(
        text("BT /F 10 Tf 72 700 Td (Bold) Tj ET BT /F 10 Tf 72.3 700 Td (Bold) Tj ET"),
        "Bold\n"
    );
    // Turned by 90 degrees: still one line, in order.
    assert_eq!(
        text("BT /F 10 Tf 0 1 -1 0 300 100 Tm (up) Tj 0 1 -1 0 300 114 Tm (wards) Tj ET"),
        "up wards\n"
    );
    // An inline image does not swallow what follows it.
    let f = build(
        b"BI /W 1 /H 1 /BPC 8 /CS /G ID \x01 EI\xff\x02 EI BT /F 10 Tf 72 700 Td (after) Tj ET",
        "",
        PLAIN,
        &[],
        true,
    );
    let p = page(&f, 0, Mode::Reading).unwrap();
    assert_eq!((p.text.as_str(), p.images), ("after\n", 1));
}

#[test]
fn glyph_names_and_encodings() {
    let font = "<</Type/Font/Subtype/Type1/Encoding<</Differences[1/fi/eacute/Scaron/uni20AC/a.sc/g17]>>>>";
    let f = build(
        b"BT /F 10 Tf 72 700 Td <010203040506> Tj ET",
        "",
        font,
        &[],
        true,
    );
    let p = page(&f, 0, Mode::Reading).unwrap();
    assert_eq!((p.text.as_str(), p.unmapped), ("fiéŠ€a\u{FFFD}\n", 1));
    let font = "<</Type/Font/Subtype/Type1/Encoding/MacRomanEncoding>>";
    let f = build(b"BT /F 10 Tf 72 700 Td <8AA5FF> Tj ET", "", font, &[], true);
    assert_eq!(page(&f, 0, Mode::Reading).unwrap().text, "ä•ˇ\n");
}

#[test]
fn the_font_program_brings_its_own_encoding() {
    let c = b"BT /F 10 Tf 72 700 Td <0C6C65> Tj ET";
    let font = "<</Type/Font/Subtype/Type1/FontDescriptor<</FontFile 6 0 R>>>>";
    let program = "%!PS\n/Encoding 256 array 0 1 255 {1 index exch /.notdef put} for\ndup 12 /fi put\ndup 101 /e put\ndup 108 /l put\nreadonly def\neexec";
    let obj = format!("<</Length {}>>stream\n{program}\nendstream", program.len());
    let f = build(c, "", font, &[&obj], true);
    assert_eq!(page(&f, 0, Mode::Reading).unwrap().text, "file\n");

    // CFF: header, names, top DICT (charset 28, encoding 35), strings, tables.
    let cff: &[u8] = &[
        1, 0, 4, 1, // header
        0, 1, 1, 1, 2, b'F', // name INDEX
        0, 1, 1, 1, 7, 28, 0, 28, 15, 174, 16, // top DICT INDEX
        0, 0, // string INDEX
        0, 0, 0, 0, 0, // filler to 28
        0, 0, 109, 0, 70, 0, 77, // charset 0: fi, e, l
        0, 3, 12, 101, 108, // encoding 0
    ];
    let hex: String = cff.iter().map(|b| format!("{b:02x}")).collect();
    let font = "<</Type/Font/Subtype/Type1/FontDescriptor<</FontFile3 6 0 R>>>>";
    let obj = format!(
        "<</Filter/ASCIIHexDecode/Length {}>>stream\n{hex}>\nendstream",
        hex.len() + 1
    );
    let f = build(c, "", font, &[&obj], true);
    assert_eq!(page(&f, 0, Mode::Reading).unwrap().text, "file\n");
}

#[test]
fn the_other_filters() {
    // The example of the PDF standard for LZW is 45 45 45 45 45 65 45 45 45 66.
    let want = "BT /F 10 Tf 72 700 Td (filtered) Tj ET";
    let hex: String = want.bytes().map(|b| format!("{b:02X}")).collect::<String>() + ">";
    let mut rl = vec![want.len() as u8 - 1];
    rl.extend(want.bytes());
    rl.push(128);
    let mut a85 = String::new();
    for c in want.as_bytes().chunks(4) {
        let mut b = [0u8; 4];
        b[..c.len()].copy_from_slice(c);
        let mut v = u32::from_be_bytes(b);
        let mut d = [0u8; 5];
        for x in d.iter_mut().rev() {
            *x = (v % 85) as u8 + b'!';
            v /= 85;
        }
        a85.push_str(core::str::from_utf8(&d[..=c.len()]).unwrap());
    }
    a85.push_str("~>");
    // LZW: clear, then plain codes, with the width a reader must be at.
    let (mut acc, mut n, mut lzw) = (0u64, 0, Vec::new());
    for code in core::iter::once(256)
        .chain(want.bytes().map(u64::from))
        .chain([257])
    {
        acc = acc << 9 | code;
        n += 9;
        while n >= 8 {
            n -= 8;
            lzw.push((acc >> n) as u8);
        }
    }
    lzw.push((acc << (8 - n)) as u8);
    for (name, body) in [
        ("ASCIIHexDecode", hex.as_bytes()),
        ("RunLengthDecode", &rl),
        ("ASCII85Decode", a85.as_bytes()),
        ("LZWDecode", &lzw),
    ] {
        let f = build(body, &format!("/Filter/{name}"), PLAIN, &[], true);
        assert_eq!(
            page(&f, 0, Mode::Reading).unwrap().text,
            "filtered\n",
            "{name}"
        );
    }
}

#[test]
fn a_form_that_draws_itself_ends() {
    let body = "BT /F 10 Tf 72 700 Td (x) Tj ET /X Do /X Do /X Do /X Do /X Do /X Do /X Do /X Do";
    let form = format!(
        "<</Type/XObject/Subtype/Form/Length {}>>stream\n{body}\nendstream",
        body.len()
    );
    let f = build(b"/X Do", "", PLAIN, &[&form], true);
    assert!(page(&f, 0, Mode::Reading).is_ok());
}

#[test]
fn a_bomb_stops_at_the_cap() {
    let mut tick = || false;
    // zlib.compress(bytes(100000), 9): 120 bytes, most of them zero.
    let mut zeros = vec![0u8; 120];
    zeros[..17].copy_from_slice(&[
        0x78, 0xda, 0xed, 0xc1, 0x31, 0x01, 0, 0, 0, 0xc2, 0xa0, 0xf5, 0x4f, 0x6d, 0x0d, 0x0f, 0xa0,
    ]);
    zeros[113..].copy_from_slice(&[0x80, 0x57, 0x03, 0x86, 0xaf, 0, 1]);
    let whole = inflate::zlib(&zeros, 100_000, &mut tick).unwrap();
    assert!(whole.len() == 100_000 && whole.iter().all(|b| *b == 0));
    assert_eq!(
        inflate::zlib(&zeros, 100, &mut tick),
        Err(InflateError::TooBig)
    );
    assert_eq!(
        inflate::zlib(&[0x78], 100, &mut tick),
        Err(InflateError::Corrupt)
    );
    assert_eq!(
        inflate::raw(&[7], 100, &mut tick),
        Err(InflateError::Corrupt)
    );
    // Stored: `ab`; and one whose length does not match its complement.
    assert_eq!(
        inflate::raw(&[1, 2, 0, 0xfd, 0xff, b'a', b'b'], 2, &mut tick).unwrap(),
        b"ab"
    );
    assert_eq!(
        inflate::raw(&[1, 2, 0, 0xfd, 0xfe, b'a', b'b'], 2, &mut tick),
        Err(InflateError::Corrupt)
    );
}

#[test]
fn a_damaged_file_never_panics() {
    let mut s = 0x9E37_79B9_7F4A_7C15u64;
    let mut rnd = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s as usize
    };
    let classic = build(
        b"BT /F 10 Tf 72 700 Td [(a)-500(b)] TJ ET",
        "",
        PLAIN,
        &[],
        true,
    );
    for i in 0..4000 {
        let mut d = if i % 2 == 0 {
            MODERN.to_vec()
        } else {
            classic.clone()
        };
        for _ in 0..1 + rnd() % 12 {
            let at = rnd() % d.len();
            d[at] = rnd() as u8;
        }
        if i % 7 == 0 {
            d.truncate(1 + rnd() % d.len());
        }
        for mode in [Mode::Reading, Mode::Layout] {
            let _ = page(&d, 0, mode);
        }
    }
}

/// Objects 1.. as given, no table: the reader has to scan.
fn loose(objs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.5\n".to_vec();
    for (i, o) in objs.iter().enumerate() {
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    out
}

/// A stream object whose filter lies inside that same stream sent the reader
/// round in circles until the stack ended (security review 2026-12-28).
#[test]
fn an_object_stream_that_needs_itself_is_refused() {
    let inner = "9 0 /FlateDecode";
    let table = || {
        // Object 1 = the stream (at 9), object 9 = entry 0 of stream 1.
        let rows: &[(u8, u16, u8)] = &[(1, 9, 0), (2, 1, 0)];
        let mut b = Vec::new();
        for (k, a, i) in rows {
            b.push(*k);
            b.extend_from_slice(&a.to_be_bytes());
            b.push(*i);
        }
        b
    };
    for key in ["/Filter 9 0 R", "/Filter/FlateDecode/DecodeParms 9 0 R"] {
        let mut f = b"%PDF-1.5\n".to_vec();
        f.extend_from_slice(
            format!(
                "1 0 obj\n<</Type/ObjStm/N 1/First 4 {key}/Length {}>>stream\n{inner}\nendstream\nendobj\n",
                inner.len()
            )
            .as_bytes(),
        );
        let at = f.len();
        let rows = table();
        f.extend_from_slice(
            format!(
                "2 0 obj\n<</Type/XRef/W[1 2 1]/Index[1 1 9 1]/Root 9 0 R/Length {}>>stream\n",
                rows.len()
            )
            .as_bytes(),
        );
        f.extend_from_slice(&rows);
        f.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{at}\n%%EOF").as_bytes());
        assert_eq!(page(&f, 0, Mode::Reading).unwrap_err(), PdfError::Damaged);
    }
}

/// One long list named many times: 16,000 x 40,000 widths would take 10 GB.
#[test]
fn a_width_table_does_not_grow_without_end() {
    let list = format!("[{}]", "1 ".repeat(40_000));
    let groups = format!("[{}]", "0 8 0 R ".repeat(16_000));
    let f = build(
        b"BT /F 10 Tf 72 700 Td <0041> Tj ET",
        "",
        "<</Type/Font/Subtype/Type0/Encoding/Identity-H/DescendantFonts[7 0 R]>>",
        &["null", "<</Type/Font/W 9 0 R>>", &list, &groups],
        true,
    );
    let start = std::time::Instant::now();
    assert_eq!(page(&f, 0, Mode::Reading).unwrap().unmapped, 1);
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
}

/// Every node names all 6,000 nodes as its children: 36 million entries when
/// each mention is listed, 6,000 when each node is.
#[test]
fn page_nodes_are_listed_once() {
    let n = 6_000;
    let kids: String = (2..n + 2).map(|k| format!("{k} 0 R ")).collect();
    let mut objs = vec![b"<</Type/Catalog/Pages 2 0 R>>".to_vec()];
    // All share one list, so the file stays small.
    objs.extend((0..n).map(|_| format!("<</Kids {} 0 R>>", n + 2).into_bytes()));
    objs.push(format!("[{kids}]").into_bytes());
    let mut asked = 0u32;
    let mut tick = || {
        asked += 1;
        asked > 40_000
    };
    assert_eq!(
        Pdf::open(&loose(&objs), &mut tick).err(),
        Some(PdfError::Damaged)
    );
}

#[test]
fn pages_keep_their_order_when_a_node_is_named_twice() {
    let f = loose(&[
        b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
        b"<</Kids[3 0 R 4 0 R 3 0 R 2 0 R 5 0 R]>>".to_vec(),
        b"<</Type/Page/Resources<</Font<</F 9 0 R>>>>/Contents 6 0 R>>".to_vec(),
        b"<</Type/Page/Resources<</Font<</F 9 0 R>>>>/Contents 7 0 R>>".to_vec(),
        b"<</Type/Page/Resources<</Font<</F 9 0 R>>>>/Contents 8 0 R>>".to_vec(),
        b"<<>>stream\nBT /F 9 Tf (one) Tj ET\nendstream".to_vec(),
        b"<<>>stream\nBT /F 9 Tf (two) Tj ET\nendstream".to_vec(),
        b"<<>>stream\nBT /F 9 Tf (three) Tj ET\nendstream".to_vec(),
        PLAIN.as_bytes().to_vec(),
    ]);
    let got: Vec<String> = (0..3)
        .map(|i| page(&f, i, Mode::Reading).unwrap().text)
        .collect();
    assert_eq!(got, ["one\n", "two\n", "three\n"]);
}

/// Unclosed strings behind `obj` marks each ran to the end of the file, with
/// no question to `tick` in between.
#[test]
fn a_scan_has_a_budget_and_can_be_stopped() {
    let mut f = b"%PDF-1.5\n".to_vec();
    f.extend_from_slice("1 0 obj<</A(\n".repeat(150_000).as_bytes());
    let mut tick = || false;
    assert_eq!(Pdf::open(&f, &mut tick).err(), Some(PdfError::TooBig));
    let mut asked = 0;
    let mut tick = || {
        asked += 1;
        asked > 3
    };
    assert_eq!(Pdf::open(&f, &mut tick).err(), Some(PdfError::Cancelled));
}

/// Fonts held by saved graphics states count too: 200 fonts of about 1 MB
/// each, every one of them still in use.
#[test]
fn fonts_in_use_are_limited() {
    let list = format!("[0[{}]]", "1 ".repeat(45_000));
    let n = 200;
    let mut objs = vec![
        b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
        b"<</Kids[3 0 R]>>".to_vec(),
    ];
    let names: String = (0..n).map(|i| format!("/F{i} {} 0 R", i + 7)).collect();
    objs.push(format!("<</Type/Page/Contents 4 0 R/Resources<</Font<<{names}>>>>>>").into_bytes());
    let ops: String = (0..n).map(|i| format!("/F{i} 9 Tf q ")).collect();
    objs.push(format!("<<>>stream\n{ops}\nendstream").into_bytes());
    objs.push(b"<</Type/Font/W 6 0 R>>".to_vec());
    objs.push(list.into_bytes());
    let font = "<</Type/Font/Subtype/Type0/DescendantFonts[5 0 R]>>";
    objs.extend((0..n).map(|_| font.as_bytes().to_vec()));
    let f = loose(&objs);
    assert_eq!(page(&f, 0, Mode::Reading).unwrap_err(), PdfError::TooBig);
}

/// One letter per line, far to the right: 400 blanks for each.
#[test]
fn blanks_of_the_layout_count_for_the_limit() {
    let mut ops = String::from("BT /F 1 Tf 1 0 0 1 0 99999 Tm (left) Tj ");
    for y in 0..20_000 {
        ops.push_str(&format!("1 0 0 1 9000 {} Tm (x) Tj ", 90_000 - y * 2));
    }
    let f = build(ops.as_bytes(), "", PLAIN, &[], true);
    let p = page(&f, 0, Mode::Layout).unwrap();
    assert!(
        p.cut && p.text.len() < 2 * 1024 * 1024 + 1024,
        "{}",
        p.text.len()
    );
    assert!(!page(&f, 0, Mode::Reading).unwrap().cut);
}

// ── Tables, figures, addresses (2026-12-28) ─────────────────────────────────

const HELV: &str = "<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding/FirstChar 32/LastChar 126/Widths[500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500 500]>>";

fn tools() -> pdf_text::Tools {
    pdf_text::Tools {
        jpeg: |d, most| jpeg::decode_whole(d, most).ok(),
        // A full block for every letter.
        glyph: |_| (8, [0xff; 16]),
    }
}

fn parts(content: &str, more: &[&str]) -> pdf_text::PageParts {
    let data = build(content.as_bytes(), "", HELV, more, true);
    let mut tick = || false;
    Pdf::open(&data, &mut tick).unwrap().page_parts(0).unwrap()
}

/// `text` at a place, letters of 10 points (5 wide).
fn say(x: f64, y: f64, text: &str) -> String {
    format!("BT /F 10 Tf {x} {y} Td ({text}) Tj ET\n")
}

fn cells(t: &pdf_text::Table) -> Vec<Vec<&str>> {
    t.rows
        .iter()
        .map(|r| r.iter().map(String::as_str).collect())
        .collect()
}

/// Width, height and RGB of a PNG as `png_enc` writes it (no filter or Up).
fn png(data: &[u8]) -> (usize, usize, Vec<u8>) {
    let be = |i: usize| u32::from_be_bytes(data[i..i + 4].try_into().unwrap()) as usize;
    let (w, h) = (be(16), be(20));
    let (mut at, mut z) = (8, Vec::new());
    while at < data.len() {
        let n = be(at);
        if &data[at + 4..at + 8] == b"IDAT" {
            z.extend_from_slice(&data[at + 8..at + 8 + n]);
        }
        at += n + 12;
    }
    let raw = inflate::zlib(&z, 64 << 20, &mut || false).unwrap();
    let mut out: Vec<u8> = Vec::new();
    for row in raw.chunks(w * 3 + 1) {
        for (i, b) in row[1..].iter().enumerate() {
            let up = match row[0] {
                0 => 0,
                2 if out.len() >= w * 3 => out[out.len() - w * 3],
                2 => 0,
                f => panic!("filter {f} at {i}"),
            };
            out.push(b.wrapping_add(up));
        }
    }
    assert_eq!(out.len(), w * h * 3);
    (w, h, out)
}

#[test]
fn a_ruled_table_with_merged_cells() {
    // 3 x 3 with outer lines; the first row is one cell.
    let mut c = String::from("1 w\n");
    for y in [700, 680, 660, 640] {
        c += &format!("100 {y} m 400 {y} l S\n");
    }
    for (x, top) in [(100, 700), (200, 680), (300, 680), (400, 700)] {
        c += &format!("{x} 640 m {x} {top} l S\n");
    }
    c += &say(210.0, 686.0, "Limits");
    for (r, y) in [666.0, 646.0].into_iter().enumerate() {
        for k in 0..3 {
            c += &say(110.0 + 100.0 * f64::from(k), y, &format!("r{r}c{k}"));
        }
    }
    c += &say(100.0, 710.0, "Table 7: Ratings");
    let p = parts(&c, &[]);
    assert_eq!(p.tables.len(), 1);
    let t = &p.tables[0];
    assert!(t.ruled);
    assert_eq!(t.caption, "Table 7: Ratings");
    assert_eq!(
        cells(t),
        [
            ["Limits", "", ""],
            ["r0c0", "r0c1", "r0c2"],
            ["r1c0", "r1c1", "r1c2"]
        ]
    );
    assert!(p.figures.is_empty(), "the lines of a table are no figure");
}

#[test]
fn a_table_with_lines_above_and_below_only() {
    let mut c = String::from("0.5 w\n");
    for y in [700, 670, 630] {
        c += &format!("100 {y} m 400 {y} l S\n");
    }
    // One head over the columns 2 and 3.
    c += &say(230.0, 688.0, "Training cost");
    c += &say(105.0, 676.0, "Model");
    c += &say(220.0, 676.0, "DE");
    c += &say(300.0, 676.0, "FR");
    c += &say(105.0, 656.0, "Base");
    c += &say(210.0, 656.0, "1.0 x 10");
    c += "BT /F 7 Tf 250.5 660 Td (20) Tj ET\n";
    c += &say(300.0, 656.0, "40.4");
    c += &say(105.0, 638.0, "Big");
    c += &say(300.0, 638.0, "41.8");
    let p = parts(&c, &[]);
    assert_eq!(p.tables.len(), 1);
    // Its columns are read from the words.
    assert!(!p.tables[0].ruled);
    assert_eq!(
        cells(&p.tables[0]),
        [
            ["", "Training cost", ""],
            ["Model", "DE", "FR"],
            ["Base", "1.0 x 10^20", "40.4"],
            ["Big", "", "41.8"],
        ]
    );
}

#[test]
fn columns_without_lines_are_a_guess_and_need_numbers() {
    let rows = |cols: &[[&str; 3]]| {
        let mut c = String::new();
        for (i, r) in (0u32..).zip(cols) {
            for (k, t) in (0u32..).zip(r) {
                c += &say(80.0 + 120.0 * f64::from(k), 600.0 - 14.0 * f64::from(i), t);
            }
        }
        parts(&c, &[]).tables
    };
    let t = rows(&[
        ["Pin", "Min", "Max"],
        ["VDD", "3.0", "3.6"],
        ["VIO", "1.7", "1.9"],
    ]);
    assert_eq!(t.len(), 1);
    assert!(!t[0].ruled);
    assert_eq!(cells(&t[0])[1], ["VDD", "3.0", "3.6"]);
    let names = [
        ["Ann", "Bob", "Cid"],
        ["Oslo", "Rome", "Bern"],
        ["ann@x", "bob@y", "cid@z"],
    ];
    assert!(rows(&names).is_empty());
}

#[test]
fn running_text_is_no_table() {
    // Two columns of prose between the lines of a page head and foot.
    let mut c = String::from("50 740 m 560 740 l S 50 735 m 560 735 l S 50 60 m 560 60 l S\n");
    for i in 0..30 {
        let y = 700.0 - 12.0 * f64::from(i);
        c += &say(50.0, y, "words of a first column that go on in 2024 ab");
        c += &say(320.0, y, "and those of a second one next to it with 17");
    }
    // Then a numbered list.
    for i in 1..6 {
        let y = 300.0 - 12.0 * f64::from(i);
        c += &say(50.0, y, &format!("{i}."));
        c += &say(80.0, y, "an entry of the list 12");
    }
    let p = parts(&c, &[]);
    let found: Vec<_> = p.tables.iter().map(cells).collect();
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn a_figure_is_drawn_whole_with_its_labels() {
    // A red box touching a blue one, a half-seen green group, a label beside.
    let form = "<</Type/XObject/Subtype/Form/BBox[0 0 50 100]/Group<</S/Transparency>>/Length 26>>stream\n0 1 0 rg 0 0 200 100 re f \nendstream";
    let mut c = String::from(
        "1 0 0 rg 100 500 100 100 re f 0 0 1 rg 200 500 100 100 re f\n\
         q /G gs 1 0 0 1 100 400 cm /X Do Q\n0 g\n\
         q 110 510 9 9 re W n /S sh Q q 9 9 9 9 re W n /S sh Q\n",
    );
    c += &say(303.0, 550.0, "Vout");
    c += &say(100.0, 385.0, "Figure 1: Two boxes");
    let data = build(c.as_bytes(), "", HELV, &[form], true);
    let data = String::from_utf8(data)
        .unwrap()
        .replace("/XObject<<", "/ExtGState<</G<</ca 0.5>>>>/XObject<<");
    let mut tick = || false;
    let mut pdf = Pdf::open(data.as_bytes(), &mut tick).unwrap();
    let p = pdf.page_parts(0).unwrap();
    assert_eq!((p.tables.len(), p.figures.len()), (0, 1));
    let f = &p.figures[0];
    assert_eq!(f.caption, "Figure 1: Two boxes");
    assert_eq!(f.words, "Vout");
    let area = f.area.map(|v| v.round());
    assert_eq!(area, [100.0, 400.0, 323.0, 600.0]);
    let pic = pdf.figure(0, f, tools()).unwrap();
    // One shading lies in the figure, the other elsewhere on the page.
    assert_eq!((pic.kind, pic.missing), ("png", 1));
    let (w, h, rgb) = png(&pic.data);
    assert_eq!((w, h), (pic.w, pic.h));
    let at = |x: f64, y: f64| {
        let (sx, sy) = (
            w as f64 / (f.area[2] - f.area[0]),
            h as f64 / (f.area[3] - f.area[1]),
        );
        let i = ((f.area[3] - y) * sy) as usize * w + ((x - f.area[0]) * sx) as usize;
        [rgb[3 * i], rgb[3 * i + 1], rgb[3 * i + 2]]
    };
    assert_eq!(at(150.0, 550.0), [255, 0, 0]);
    assert_eq!(at(250.0, 550.0), [0, 0, 255]);
    // The group fades as a whole, and ends at the box of its form.
    let green = at(125.0, 450.0);
    assert!(
        green[1] == 255 && (126..=129).contains(&green[0]),
        "{green:?}"
    );
    assert_eq!(at(170.0, 450.0), [255; 3]);
    assert_eq!(at(310.0, 552.0), [0; 3]);
}

fn image_page(dict: &str, body: &str, more: &[&str]) -> Vec<u8> {
    let x = format!(
        "<</Type/XObject/Subtype/Image {dict}/Length {}>>stream\n{body}\nendstream",
        body.len()
    );
    let mut all = vec![x.as_str()];
    all.extend(more);
    build(b"q 200 0 0 100 100 500 cm /X Do Q", "", HELV, &all, true)
}

fn only_picture(data: &[u8]) -> pdf_text::Picture {
    let mut tick = || false;
    let mut pdf = Pdf::open(data, &mut tick).unwrap();
    let p = pdf.page_parts(0).unwrap();
    assert_eq!(p.figures.len(), 1);
    pdf.figure(0, &p.figures[0], tools()).unwrap()
}

#[test]
fn an_image_alone_keeps_its_own_pixels() {
    // The bytes of a JPEG are handed out as they are, never packed again.
    let data = image_page(
        "/Width 20/Height 10/BitsPerComponent 8/ColorSpace/DeviceRGB/Filter[/ASCIIHexDecode/DCTDecode]",
        "FFD8FFE000104A46494600FFD9>",
        &[],
    );
    let p = only_picture(&data);
    assert_eq!((p.kind, p.w, p.h), ("jpg", 20, 10));
    assert_eq!(p.data[..4], [0xff, 0xd8, 0xff, 0xe0]);
    assert_eq!(p.data.len(), 13);

    // Two pixels of a palette, the second hidden by the mask.
    let mask = "<</Type/XObject/Subtype/Image/Width 2/Height 1/BitsPerComponent 8/ColorSpace/DeviceGray/Filter/ASCIIHexDecode/Length 5>>stream\nFF00>\nendstream";
    let data = image_page(
        "/Width 2/Height 1/BitsPerComponent 4/ColorSpace[/Indexed/DeviceRGB 1<102030AABBCC>]/SMask 7 0 R/Filter/ASCIIHexDecode",
        "10>",
        &[mask],
    );
    let p = only_picture(&data);
    assert_eq!(png(&p.data), (2, 1, vec![0xaa, 0xbb, 0xcc, 255, 255, 255]));

    // CMYK; and a format that is not decoded is said to be missing.
    let data = image_page(
        "/Width 1/Height 1/BitsPerComponent 8/ColorSpace/DeviceCMYK/Filter/ASCIIHexDecode",
        "FF000000>",
        &[],
    );
    assert_eq!(png(&only_picture(&data).data).2, [0, 255, 255]);
    let data = image_page("/Width 9/Height 9/Filter/JPXDecode", "xx", &[]);
    assert_eq!(only_picture(&data).missing, 1);
}

#[test]
fn a_hostile_page_ends() {
    let began = std::time::Instant::now();
    // One large image drawn again and again, and shapes over the whole page.
    let mut c = String::new();
    for i in 0..20_000 {
        c += "q 600 0 0 780 0 0 cm /X Do Q\n";
        c += &format!("0.{i} g 0 0 m 600 0 l 600 700 l h f\n");
    }
    let image = "<</Type/XObject/Subtype/Image/Width 4000/Height 4000/BitsPerComponent 1/ColorSpace/DeviceGray/Length 4>>stream\nabcd\nendstream";
    let data = build(c.as_bytes(), "", HELV, &[image], true);
    let mut tick = || false;
    let mut pdf = Pdf::open(&data, &mut tick).unwrap();
    pdf.page_parts(0).unwrap();
    assert!(pdf.page_picture(0, tools()).is_err());

    // Lines without number, and words without number between them.
    let mut c = String::new();
    for i in 0..6_000 {
        let v = f64::from(i) * 0.1;
        c += &format!("0 {v} m 600 {v} l S {v} 0 m {v} 780 l S\n");
        c += &say(v, f64::from(i % 97) * 8.0, "7");
    }
    let data = build(c.as_bytes(), "", HELV, &[], true);
    let mut tick = || false;
    let mut pdf = Pdf::open(&data, &mut tick).unwrap();
    let _ = pdf.page_parts(0);
    let _ = pdf.page_picture(0, tools());
    // `cargo llvm-cov` sets `coverage`: its counters made this about ten times
    // slower in CI (78 s, 2026-12-29), so only that build gets more time.
    #[allow(unexpected_cfgs)]
    let limit = if cfg!(coverage) { 300 } else { 60 };
    assert!(began.elapsed().as_secs() < limit, "{:?}", began.elapsed());

    // Numbers no page has.
    for bad in [
        "1e38 0 0 1e38 0 0 cm 0 0 9e37 9e37 re f 0 0 m 1e30 1 l S",
        "0 0 0 0 0 0 cm 0 0 5 5 re B /X Do",
    ] {
        let data = build(bad.as_bytes(), "", HELV, &[image], true);
        let mut tick = || false;
        let mut pdf = Pdf::open(&data, &mut tick).unwrap();
        let _ = pdf.page_parts(0);
        let _ = pdf.page_picture(0, tools());
    }
}

#[test]
fn drawing_stops_when_asked() {
    let data = build(b"0 0 600 700 re f", "", HELV, &[], true);
    for (after, whole) in [(3, false), (3, true), (0, true)] {
        let mut n = 0;
        let armed = std::cell::Cell::new(false);
        let mut tick = || {
            n += u32::from(armed.get());
            n > after
        };
        let mut pdf = Pdf::open(&data, &mut tick).unwrap();
        armed.set(true);
        if whole {
            assert_eq!(
                pdf.page_picture(0, tools()).err(),
                Some(PdfError::Cancelled)
            );
        } else {
            let _ = pdf.page_parts(0);
        }
    }
}

#[test]
fn csv_is_quoted_and_runs_no_formula() {
    let row = [
        "=1+1",
        "-5",
        "-A1",
        "-2+3+cmd|' /C calc'!A0",
        "-1,234.5 %",
        "a,b",
        "say \"x\"",
        "+",
        "@SUM(1)",
        "two\nlines",
    ];
    let t = pdf_text::Table {
        area: [0.0; 4],
        ruled: true,
        caption: "Table 1, all".into(),
        rows: vec![row.map(String::from).to_vec()],
    };
    let mut out = String::new();
    t.to_csv(&mut out).unwrap();
    assert_eq!(
        out,
        "\"Table 1, all\"\n'=1+1,-5,'-A1,'-2+3+cmd|' /C calc'!A0,\"-1,234.5 %\",\"a,b\",\"say \"\"x\"\"\",+,'@SUM(1),\"two\nlines\"\n\n"
    );
}

#[test]
fn addresses() {
    use pdf_url::{ipv4, is_url, parse, Url};
    let url = |host, port, path| Ok(Url { host, port, path });
    assert_eq!(
        parse("https://a.example/x%20y.pdf?q=1#p2"),
        url("a.example", 443, "/x%20y.pdf?q=1")
    );
    assert_eq!(parse("HTTPS://10.0.2.2:8443"), url("10.0.2.2", 8443, "/"));
    for bad in [
        "http://a/x.pdf",
        "https://",
        "https:///x",
        "https://user@a/x",
        "https://a:0/x",
        "https://a:+1/x",
        "https://a:70000/x",
        "https://a?x",
        "https://a b/x",
        "https://a/x\r\nHost: b",
        "https://ä.example/x",
        "https://[::1]/x",
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
    assert!(parse(&format!("https://a/{}", "x".repeat(3000))).is_err());
    assert!(is_url("http://a") && !is_url("/var/https://x") && !is_url("httpsä"));
    assert_eq!(ipv4("10.0.2.2"), Some([10, 0, 2, 2]));
    for bad in [
        "10.0.2",
        "10.0.2.2.1",
        "10.0.2.256",
        "a.b.c.d",
        "10.0..2",
        "+1.0.0.0",
    ] {
        assert_eq!(ipv4(bad), None, "{bad}");
    }
}

/// 48x48, colour 4:2:0, a restart marker after every MCU:
/// `cjpeg -quality 90 -restart 1B` of (4x + 16, 5y + 10, xy / 12).
const RESTART: &[u8] = include_bytes!("fixtures/pdf/restart.jpg");

#[test]
fn a_jpeg_is_whole_or_missing() {
    let (rgb, w, h) = jpeg::decode_whole(RESTART, 1 << 24).unwrap();
    assert_eq!((w, h), (48, 48));
    for (x, y) in [(2, 2), (24, 24), (45, 20), (20, 45), (40, 40)] {
        let at = (y * w + x) * 3;
        for (got, want) in rgb[at..at + 3]
            .iter()
            .zip([4 * x + 16, 5 * y + 10, x * y / 12])
        {
            assert!(usize::from(*got).abs_diff(want) < 6, "{x} {y} {got} {want}");
        }
    }
    assert!(jpeg::decode_whole(RESTART, 48 * 48).is_ok());
    assert!(jpeg::decode_whole(RESTART, 48 * 48 - 1).is_err());
    // Cut short: the old call still gives what it has.
    let half = &RESTART[..RESTART.len() - 60];
    assert!(jpeg::decode(half).is_ok());
    assert!(jpeg::decode_whole(half, 1 << 24).is_err());

    // Whatever stands in the data, there is no overflow.
    let scan = RESTART.windows(2).position(|b| b == [0xff, 0xda]).unwrap();
    let sof = RESTART.windows(2).position(|b| b == [0xff, 0xc0]).unwrap();
    let mut seed = 7u32;
    for _ in 0..2000 {
        let mut bad = RESTART.to_vec();
        for _ in 0..6 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let at = 20 + (seed >> 8) as usize % (bad.len() - 20);
            if (sof..sof + 9).contains(&at) {
                continue; // a large image only takes long
            }
            bad[at] = (seed >> 3) as u8;
        }
        let _ = jpeg::decode(&bad);
    }
    // Category 40 for every DC value, and quantisers of 255.
    let mut bad = RESTART.to_vec();
    let mut i = 2;
    while i < scan {
        let len = usize::from(bad[i + 2]) << 8 | usize::from(bad[i + 3]);
        match bad[i + 1] {
            0xc4 if bad[i + 4] < 16 => bad[i + 21..i + 2 + len].fill(40),
            0xdb => bad[i + 5..i + 2 + len].fill(255),
            _ => {}
        }
        i += 2 + len;
    }
    assert!(jpeg::decode_whole(&bad, 1 << 24).is_err());
}

#[test]
fn what_a_picture_lacks_or_hides_is_said() {
    // A mask in a format that is not decoded.
    let mask = "<</Type/XObject/Subtype/Image/Width 2/Height 1/Filter/JPXDecode/Length 2>>stream\nxx\nendstream";
    let data = image_page(
        "/Width 1/Height 1/BitsPerComponent 8/ColorSpace/DeviceRGB/SMask 7 0 R/Filter/ASCIIHexDecode",
        "FF0000>",
        &[mask],
    );
    assert_eq!(only_picture(&data).missing, 1);

    // Words behind a scan are read, but not painted.
    for (mode, painted) in [(0, true), (3, false), (7, false)] {
        let c = format!("0 g BT {mode} Tr /F 40 Tf 100 700 Td (HHHH) Tj ET");
        let data = build(c.as_bytes(), "", HELV, &[], true);
        assert_eq!(page(&data, 0, Mode::Reading).unwrap().text.trim(), "HHHH");
        let mut tick = || false;
        let mut pdf = Pdf::open(&data, &mut tick).unwrap();
        let p = pdf.page_picture(0, tools()).unwrap();
        assert_eq!(png(&p.data).2.iter().any(|v| *v < 100), painted);
    }
}

#[test]
fn a_jpeg_in_other_colours_is_turned_round() {
    let hex: String = RESTART
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
        + ">";
    let dark = |more: &str| {
        let dict = format!(
            "/Width 48/Height 48/BitsPerComponent 8{more}/Filter[/ASCIIHexDecode/DCTDecode]"
        );
        let p = only_picture(&image_page(&dict, &hex, &[]));
        (
            p.kind,
            p.missing,
            if p.kind == "png" {
                png(&p.data).2[0]
            } else {
                0
            },
        )
    };
    assert_eq!(dark("/ColorSpace/DeviceRGB").0, "jpg");
    let (kind, missing, first) = dark("/ColorSpace/DeviceRGB/Decode[1 0 1 0 1 0]");
    assert!(kind == "png" && missing == 0 && first > 220);
}

/// A page pays for the size an image names: a larger JPEG behind a small one
/// was work nobody counted, and a mask was not counted at all.
#[test]
fn an_image_cannot_hide_its_size() {
    let hex: String = RESTART.iter().map(|b| format!("{b:02x}")).collect();
    let sized = |w: u32, h: u32| {
        let dict = format!(
            "/Width {w}/Height {h}/BitsPerComponent 8/ColorSpace/DeviceRGB/Decode[1 0 1 0 1 0]/Filter[/ASCIIHexDecode/DCTDecode]"
        );
        only_picture(&image_page(&dict, &format!("{hex}>"), &[])).missing
    };
    assert_eq!(sized(48, 48), 0);
    assert_eq!(sized(47, 41), 0); // the file holds whole blocks
    assert_eq!(sized(1, 1), 1);
    assert_eq!(sized(48, 32), 1);

    // Small images that all name one large mask: each decodes it again.
    let work = |side: u32| {
        const N: usize = 200;
        let mut content = String::from("q 200 0 0 100 100 500 cm ");
        let mut names = String::new();
        for i in 0..N {
            content += &format!("/I{i} Do ");
            names += &format!("/I{i} {} 0 R", i + 8);
        }
        let form = format!(
            "<</Type/XObject/Subtype/Form/BBox[0 0 612 792]/Resources<</XObject<<{names}>>>>/Length {}>>stream\n{content}Q\nendstream",
            content.len() + 1
        );
        let mask = format!("<</Type/XObject/Subtype/Image/Width {side}/Height {side}/BitsPerComponent 8/ColorSpace/DeviceGray/Filter/JPXDecode/Length 1>>stream\nx\nendstream");
        let image = "<</Type/XObject/Subtype/Image/Width 1/Height 1/BitsPerComponent 8/ColorSpace/DeviceGray/SMask 7 0 R/Length 1>>stream\nx\nendstream";
        let mut all = vec![form.as_str(), mask.as_str()];
        all.extend([image; N]);
        let data = build(b"/X Do", "", HELV, &all, true);
        let mut tick = || false;
        let mut pdf = Pdf::open(&data, &mut tick).unwrap();
        pdf.page_picture(0, tools()).map(|p| p.missing)
    };
    assert_eq!(work(8), Ok(200));
    assert_ne!(work(4096), Ok(200));
}
