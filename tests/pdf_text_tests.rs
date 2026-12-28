//! Host tests for PDF text extraction (2026-12-28): `src/kernel/inflate.rs`
//! and `src/kernel/pdf_text.rs`.  `fixtures/pdf/modern.pdf` comes from the
//! Python script beside it (its own zlib, so packer and reader check each
//! other); the small files are built here.

extern crate alloc;

#[path = "../src/kernel/inflate.rs"]
mod inflate;
#[allow(dead_code)]
#[path = "../src/kernel/pdf_text.rs"]
mod pdf_text;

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
