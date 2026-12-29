//! Host tests for `src/kernel/doc_text.rs` (2026-12-29): HTML, Word and
//! PowerPoint files.  The fixtures come from the Python script beside them;
//! the hostile files are built here.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/doc_text.rs"]
mod doc_text;
#[allow(dead_code)]
#[path = "../src/kernel/inflate.rs"]
mod inflate;
#[allow(dead_code)]
#[path = "../src/kernel/png_enc.rs"]
mod png_enc;

use doc_text::{looks_like, Doc, DocError, Kind, Part};

const DOCX: &[u8] = include_bytes!("fixtures/doc/demo.docx");
const PPTX: &[u8] = include_bytes!("fixtures/doc/demo.pptx");
const HTML: &[u8] = include_bytes!("fixtures/doc/demo.html");

fn part(data: &[u8], index: usize) -> Result<Part, DocError> {
    let mut tick = || false;
    Doc::open(data, &mut tick)?.part(index)
}

fn html(s: &str) -> Part {
    part(format!("<html>{s}").as_bytes(), 0).unwrap()
}

fn rows(p: &Part, table: usize) -> Vec<Vec<&str>> {
    let rows = &p.tables[table].rows;
    rows.iter()
        .map(|r| r.iter().map(String::as_str).collect())
        .collect()
}

/// A zip file with stored entries.
fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let (mut out, mut dir) = (Vec::new(), Vec::new());
    for (name, body) in files {
        let at = out.len() as u32;
        let mut head = vec![20, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        head.extend(png_enc::crc32(body).to_le_bytes());
        head.extend((body.len() as u32).to_le_bytes());
        head.extend((body.len() as u32).to_le_bytes());
        head.extend((name.len() as u16).to_le_bytes());
        head.extend([0, 0]);
        out.extend(b"PK\x03\x04");
        out.extend(&head);
        out.extend(name.as_bytes());
        out.extend(*body);
        dir.extend(b"PK\x01\x02\x14\x00");
        dir.extend(&head);
        dir.extend([0; 10]);
        dir.extend(at.to_le_bytes());
        dir.extend(name.as_bytes());
    }
    let (at, n) = (out.len() as u32, files.len() as u16);
    out.extend(&dir);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(n.to_le_bytes());
    out.extend(n.to_le_bytes());
    out.extend((dir.len() as u32).to_le_bytes());
    out.extend(at.to_le_bytes());
    out.extend([0, 0]);
    out
}

fn word_file(document: &str) -> Vec<u8> {
    let rels = r#"<Relationships><Relationship Id="a" Type="x/officeDocument" Target="w/d.xml"/></Relationships>"#;
    zip(&[
        ("_rels/.rels", rels.as_bytes()),
        ("w/d.xml", document.as_bytes()),
    ])
}

#[test]
fn a_page_reads_as_a_browser_shows_it() {
    let mut tick = || false;
    let mut doc = Doc::open(HTML, &mut tick).unwrap();
    assert_eq!((doc.kind(), doc.part_count()), (Kind::Html, 1));
    assert_eq!(doc.title(), Some("Pump & valve page"));
    let p = doc.part(0).unwrap();
    let want = "Pump list

Café €5 ≤ 7 – a < b &unknown;
next

second
- one
- two
  3. three

Table 1: Limits
Signal | Limits |\nHR | 50 | 120
 | =40+1 | \"130\"

left | right

a  b
  c
[picture: Pump, front] 3 < 4 and 5 > 2
";
    assert_eq!(p.text, want);
    assert_eq!((p.images, p.tables.len(), p.cut), (2, 1, false));
    assert_eq!(p.tables[0].caption, "Table 1: Limits");
    assert_eq!(
        rows(&p, 0),
        [
            ["Signal", "Limits", ""],
            ["HR", "50", "120"],
            ["", "=40+1", "\"130\""]
        ]
    );
    assert_eq!(doc.part(1).unwrap_err(), DocError::NoSuchPart);
}

#[test]
fn a_word_file_is_read_whole() {
    let mut tick = || false;
    let mut doc = Doc::open(DOCX, &mut tick).unwrap();
    assert_eq!((doc.kind(), doc.part_count()), (Kind::Word, 1));
    assert_eq!(doc.title(), Some("Pump report"));
    let p = doc.part(0).unwrap();
    let want = "Pump report & plan
Café €5  right
next
- first
  - inner
no list
kept inserted[2]

Signal | Limits |\nHR | 50 | 120
SpO2
90
(adult)

[picture: Pump, front]
\u{fffd}

[2] Checked by hand.
";
    assert_eq!(p.text, want);
    assert_eq!((p.images, p.objects, p.unmapped), (1, 1, 1));
    assert_eq!(
        rows(&p, 0),
        [
            ["Signal", "Limits", ""],
            ["HR", "50", "120"],
            ["SpO2", "90\n(adult)", ""]
        ]
    );
    let images = doc.images().unwrap();
    assert_eq!((images.len(), images[0].kind), (1, "png"));
    let data = doc.image(&images[0]).unwrap();
    assert!(data.starts_with(b"\x89PNG") && data.len() == images[0].size);
}

#[test]
fn slides_come_in_the_order_they_are_shown() {
    let mut tick = || false;
    let mut doc = Doc::open(PPTX, &mut tick).unwrap();
    assert_eq!((doc.kind(), doc.part_count()), (Kind::Slides, 2));
    let p = doc.part(0).unwrap();
    assert_eq!((p.title.as_str(), p.hidden), ("Pump training", false));
    assert_eq!(
        p.text,
        "Pump\ntraining\nOpen\n  the valve\n\nNotes: Speak slowly.\nThen stop.\n"
    );
    let p = doc.part(1).unwrap();
    assert_eq!((p.title.as_str(), p.hidden, p.images), ("Steps", true, 1));
    assert_eq!(
        rows(&p, 0),
        [["Step", "Time"], ["Fill", ""], ["Run", "5 min"]]
    );
    assert!(p.text.ends_with("[picture: A valve]\n"), "{:?}", p.text);
    assert_eq!(doc.images().unwrap().len(), 1);
}

#[test]
fn other_files_are_refused_by_name() {
    let open = |d: &[u8]| part(d, 0).unwrap_err();
    assert_eq!(open(b""), DocError::Unknown);
    assert_eq!(open(b"just words, a < b"), DocError::Unknown);
    assert_eq!(open(b"%PDF-1.7"), DocError::Pdf);
    assert_eq!(
        open(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1rest"),
        DocError::OldFormat
    );
    // A zip file, and a spreadsheet.
    assert_eq!(open(&zip(&[("a.txt", b"x")])), DocError::Unknown);
    assert_eq!(open(&word_file("<workbook/>")), DocError::Unknown);
    assert!(looks_like(DOCX) && looks_like(HTML) && !looks_like(b"{\"a\": 1}"));
}

#[test]
fn character_sets() {
    let text = |d: &[u8]| part(d, 0).map(|p| p.text);
    assert_eq!(text("<p>é€".as_bytes()).unwrap(), "é€\n");
    // Not UTF-8 and nothing said: Windows-1252.
    assert_eq!(text(b"<p>\xe9\x80").unwrap(), "é€\n");
    assert_eq!(
        text(b"<meta charset=utf-8><p>a\xffb").unwrap(),
        "a\u{fffd}b\n"
    );
    let mut wide = vec![0xff, 0xfe];
    wide.extend("<p>Grüße 😀".encode_utf16().flat_map(u16::to_le_bytes));
    assert_eq!(text(&wide).unwrap(), "Grüße 😀\n");
    assert_eq!(
        text(b"<meta charset='shift_jis'><p>\x83e").unwrap_err(),
        DocError::Charset
    );
    assert_eq!(text(b"<meta charset='shift_jis'><p>ok").unwrap(), "ok\n");
}

#[test]
fn tables_inside_tables() {
    // The outer one only places things; its text stays.
    let p = html("<table><tr><td>menu<td><table><tr><td>a<td>b<tr><td>c</table></table>");
    assert_eq!(p.tables.len(), 1);
    assert_eq!(rows(&p, 0), [["a", "b"], ["c", ""]]);
    assert!(p.text.contains("menu") && p.text.contains("a | b"));
    // Deeper than the reader follows: the words stay, end tags still pair up.
    let deep = "<table><tr><td>x".repeat(50) + &"</table>".repeat(50) + "after";
    let p = html(&deep);
    assert_eq!(p.text.matches('x').count(), 50);
    assert!(p.text.ends_with("after\n"));
}

#[test]
fn damaged_markup_costs_little() {
    assert_eq!(html("a<b>c").text, "ac\n");
    assert_eq!(html("1 < 2 é<é").text, "1 < 2 é<é\n");
    assert_eq!(
        html("</p></table></td></tr></li></caption>x</").text,
        "x</\n"
    );
    assert_eq!(html("a<!-- open").text, "a\n");
    assert_eq!(html("a<p title=\"open").text, "a\n");
    assert_eq!(html("a<script>b").text, "a\n");
    assert_eq!(
        html("&#0;&#xD800;&#x110000;&amp &;&").text,
        "\u{fffd}\u{fffd}&amp &;&\n"
    );
    // A hidden paragraph has no end one could trust: it is shown.
    assert_eq!(html("<p hidden>a<p>b").text, "a\n\nb\n");
    assert_eq!(html("<div hidden>a</div>b").text, "b\n");
    // `caption` left open, a table inside it.
    let p = html("<table><caption>c<table><tr><td>1<td>2</table><tr><td>3<td>4</table>");
    assert!(p.text.contains("1 | 2") && p.text.contains("3 | 4"));
}

#[test]
fn no_control_character_comes_out() {
    let p = html(
        "a\x1b[2J\x07b&#27;c&#155;<table><tr><td>\x1bx<td>&#7;y</table><img alt='\x1b&#27;z'>",
    );
    let all = format!("{}{:?}", p.text, rows(&p, 0));
    assert!(!all.chars().any(|c| c.is_control() && c != '\n'), "{all:?}");
    let f = word_file("<document><p><r><t>a\x1b&#x1b;b</t></r></p></document>");
    assert_eq!(part(&f, 0).unwrap().text, "ab\n");
}

#[test]
fn a_claim_about_size_is_no_order() {
    // 100 bytes that ask for a billion cells.
    let p = html("<table><tr><td colspan=999999999 rowspan=999999999>a<td>b<tr><td>c</table>");
    assert!(p.tables[0].rows[0].len() <= 1001);
    // Wide first row, then many short ones.
    let p = html(&format!(
        "<table><tr><td>a<td colspan=1000>b<td>c{}</table>",
        "<tr><td>x".repeat(5000)
    ));
    assert!(p.cut && p.tables[0].rows.len() < 200);
    let wide = p.tables[0].rows[0].len();
    assert!(p.tables[0].rows.iter().all(|r| r.len() == wide));
    // The words of the rows left out of the table are in the text.
    assert_eq!(p.text.matches('x').count(), 5000);
    let p = html(&"<table><tr><td rowspan=1000 colspan=1000>".repeat(3000));
    assert!(p.text.len() < 1000);
    // More text than a part may hold.
    let p = html(&"word ".repeat(1_000_000));
    assert!(p.cut && p.text.len() <= 4 * 1024 * 1024 + 1);
    // Prefixes cost, too.
    let p = html(&("<ul>".repeat(40) + &"<li>a".repeat(400_000)));
    assert!(p.text.len() <= 4 * 1024 * 1024 + 1);
}

#[test]
fn entities_a_file_declares_stay_names() {
    let f = word_file(
        "<!DOCTYPE d [<!ENTITY a \"aaaa\"><!ENTITY b \"&a;&a;\">]><document><p><r><t>x&b;</t></r></p></document>",
    );
    assert_eq!(part(&f, 0).unwrap().text, "x&b;\n");
}

#[test]
fn a_damaged_zip_is_refused_not_guessed() {
    // One changed byte in the packed text.
    let mut d = DOCX.to_vec();
    let at = d
        .windows(17)
        .position(|w| w == b"word/document.xml")
        .unwrap();
    d[at + 60] ^= 0x10;
    assert_eq!(part(&d, 0).unwrap_err(), DocError::Damaged);
    for n in (0..DOCX.len()).step_by(7) {
        assert!(part(&DOCX[..n], 0).is_err());
    }
    let mut d = zip(&[("_rels/.rels", b"x")]);
    let at = d.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    d[at + 8] = 1;
    assert_eq!(part(&d, 0).unwrap_err(), DocError::OldFormat);
}

#[test]
fn a_changed_file_never_breaks_the_reader() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    // The XML inside is changed, not the packing: that is refused at once.
    let body = {
        let mut tick = || false;
        assert!(Doc::open(DOCX, &mut tick).is_ok());
        String::from("<w:document><w:p><w:r><w:t>a</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:tcPr><w:gridSpan w:val=\"3\"/></w:tcPr><w:p><w:r><w:t>b</w:t><w:footnoteReference w:id=\"1\"/></w:r></w:p></w:tc><w:tc/></w:tr></w:tbl><mc:Fallback><w:t>c</w:t></mc:Fallback></w:document>")
    };
    for round in 0..20_000 {
        let word = round % 2 == 0;
        let mut d = if word { body.as_bytes() } else { HTML }.to_vec();
        for _ in 0..=next(6) {
            let (a, b, n) = (next(d.len()), next(d.len()), next(40));
            match next(3) {
                0 => d[a] = b"<>/&;\"'= a\x1b\xff"[next(12)],
                1 => {
                    let piece = d[b..(b + n).min(d.len())].to_vec();
                    d.splice(a..a, piece);
                }
                _ => {
                    d.drain(a..(a + n).min(d.len()));
                }
            }
            if d.is_empty() {
                d.push(b'<');
            }
        }
        let d = if word {
            word_file(&String::from_utf8_lossy(&d))
        } else {
            d
        };
        if let Ok(p) = part(&d, 0) {
            assert!(!p.text.chars().any(|c| c.is_control() && c != '\n'));
            for t in &p.tables {
                let wide = t.rows[0].len();
                assert!(wide > 1 && t.rows.iter().all(|r| r.len() == wide));
            }
        }
    }
}

#[test]
fn ctrl_c_ends_it() {
    let page = "<p>a".repeat(200_000);
    let mut n = 0;
    let mut tick = || {
        n += 1;
        n > 5
    };
    let result = Doc::open(page.as_bytes(), &mut tick).and_then(|mut d| d.part(0));
    assert_eq!(result.unwrap_err(), DocError::Cancelled);
}

/// `DOC_FILE=<file> cargo test ... -- --nocapture a_real_file`
#[test]
fn a_real_file() {
    let Ok(name) = std::env::var("DOC_FILE") else {
        return;
    };
    let data = std::fs::read(name).unwrap();
    let mut tick = || false;
    let mut doc = Doc::open(&data, &mut tick).unwrap();
    println!("{:?} {:?}", doc.kind(), doc.title());
    for i in 0..doc.part_count() {
        println!("{:#?}", doc.part(i));
    }
    for i in doc.images().unwrap() {
        println!("{} {} {}", i.kind, i.size, doc.image(&i).unwrap().len());
    }
}
