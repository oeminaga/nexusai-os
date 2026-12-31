//! Host tests for the HTML page renderer (2026-12-29): `html_page.rs` and its
//! children, `html_url.rs` and `png_dec.rs`.  The letters here are plain
//! blocks, half as wide as their size, so every place can be worked out.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/doc_text.rs"]
mod doc_text;
#[allow(dead_code)]
#[path = "../src/kernel/font_pack.rs"]
mod font_pack;
#[allow(dead_code)]
#[path = "../src/kernel/html_page.rs"]
mod html_page;
#[path = "../src/kernel/html_url.rs"]
mod html_url;
#[allow(dead_code)]
#[path = "../src/kernel/inflate.rs"]
mod inflate;
#[allow(dead_code)]
#[path = "../src/kernel/pdf_url.rs"]
mod pdf_url;
#[path = "../src/kernel/png_dec.rs"]
mod png_dec;
#[allow(dead_code)]
#[path = "../src/kernel/png_enc.rs"]
mod png_enc;

use html_page::{Area, DocError, Glyphs, Kind, Page, Raw};
use png_dec::{Picture, PngError};

/// Every letter is a block: a font of size 10 has a 12 pixel box, and a letter
/// is half the size wide.
struct Blocks;

impl Glyphs for Blocks {
    fn raw(&mut self, c: char, _bold: bool, _mono: bool, _box_h: i32) -> Raw {
        let ink = !c.is_whitespace();
        Raw {
            box_h: 96,
            ascent: 72,
            advance: 40,
            x: 0,
            y: 16,
            w: if ink { 40 } else { 0 },
            h: if ink { 56 } else { 0 },
            alpha: vec![255; if ink { 40 * 56 } else { 0 }],
        }
    }
}

fn open(html: &str) -> Page {
    Page::open(html.as_bytes(), "https://a.example/d/p.html", &mut || false).unwrap()
}

fn lay(html: &str, width: i32) -> Page {
    let mut p = open(html);
    p.layout(width, 1, &mut Blocks, &mut || false).unwrap();
    p
}

/// No margins, size 10: letters are 5 wide, lines 20 high.
fn small(body: &str, width: i32) -> Page {
    lay(
        &format!("<style>body{{margin:0;font-size:10px;line-height:20px}}</style>{body}"),
        width,
    )
}

/// For a large screen everything is twice as large, `@media` sees the page.
#[test]
fn a_page_can_be_drawn_larger() {
    let html = "<style>body{margin:0;font-size:10px;line-height:20px} p{margin:0 0 1rem 7px} \
                @media (max-width:100px){a{padding-left:3px}}</style><p>one<p><a href=x>two</a>";
    let one = lay(html, 100);
    let mut two = open(html);
    two.layout(200, 2, &mut Blocks, &mut || false).unwrap();
    assert_eq!(two.height(), 2 * one.height());
    let (x, y) = at(&one, 0);
    assert!(x >= 7 && y >= 36, "{x} {y}");
    assert_eq!(at(&two, 0), (2 * x, 2 * y));
}

fn at(p: &Page, link: u32) -> (i32, i32) {
    let a = p.areas().iter().find(|a| a.link == link).unwrap();
    (a.x, a.y)
}

fn paint(p: &mut Page, y: i32, w: i32, h: i32) -> Vec<u32> {
    p.paint(y, w, h, None, &mut Blocks, &mut || false).unwrap()
}

/// Smallest box around the pixels of a colour.
fn extent(px: &[u32], w: usize, color: u32) -> Option<(usize, usize, usize, usize)> {
    let mut out: Option<(usize, usize, usize, usize)> = None;
    for (i, _) in px.iter().enumerate().filter(|(_, p)| **p == color) {
        let (x, y) = (i % w, i / w);
        let (a, b, c, d) = out.unwrap_or((x, y, x, y));
        out = Some((a.min(x), b.min(y), c.max(x), d.max(y)));
    }
    out.map(|(a, b, c, d)| (a, b, c + 1 - a, d + 1 - b))
}

fn sees(p: &mut Page, w: i32, color: u32) -> Option<(usize, usize, usize, usize)> {
    let h = p.height().min(2000);
    extent(&paint(p, 0, w, h), w as usize, color)
}

const RED: u32 = 0xFFFF_0000;
const BLUE: u32 = 0xFF00_00FF;

// ── Addresses ───────────────────────────────────────────────────────────────

#[test]
fn addresses_are_joined_as_browsers_do() {
    let j = |r| html_url::join("https://a.b/c/d?x=1#y", r);
    let is = |r, want: &str| assert_eq!(j(r).as_deref(), Some(want), "{r}");
    is("e", "https://a.b/c/e");
    is("/e", "https://a.b/e");
    is("./e", "https://a.b/c/e");
    is("../../../e", "https://a.b/e");
    is("//h/p", "https://h/p");
    is("?q=2", "https://a.b/c/d?q=2");
    is("#s", "https://a.b/c/d?x=1#s");
    is("a b/ü", "https://a.b/c/a%20b/%C3%BC");
    is("HTTPS://H.x", "https://H.x/");
    is("e?u=/../x", "https://a.b/c/e?u=/../x");
    is(" e\n ", "https://a.b/c/e");
    for bad in [
        "javascript:alert(1)",
        "mailto:x@y",
        "http://a.b/",
        "data:image/png;base64,AA",
        "file:///etc/x",
    ] {
        assert_eq!(j(bad), None, "{bad}");
    }
    assert_eq!(html_url::split_fragment("a#b"), ("a", Some("b")));
}

/// An app that keeps people below one address compares its front.
#[test]
fn an_address_shows_where_it_leads() {
    let j = |r| html_url::join("https://a.b/help/x.html", r);
    for r in [
        "../admin",
        "%2e%2E/admin",
        ".%2e/admin",
        "..\\admin",
        "/help/../admin",
        "\\admin",
        "//a.b/help/../admin",
        "https://a.b/help/../admin",
        "https://a.b/help/%2e%2e/admin",
        "https://a.b\\help\\..\\admin",
        "https://a.b/../../admin",
    ] {
        assert_eq!(j(r).as_deref(), Some("https://a.b/admin"), "{r}");
    }
    for r in [
        "..%2fadmin",
        "https://a.b/help/..%2Fadmin",
        "c%5c%2e%2e%5cadmin",
    ] {
        assert_eq!(j(r), None, "{r}");
    }
    // Only the path is touched.
    for r in [
        "https://a.b/x//y/?u=../z%2f..",
        "https://a.b/v1..2/a%2fb#../c",
    ] {
        assert_eq!(j(r).as_deref(), Some(r));
    }
    assert_eq!(j("https://a.b").as_deref(), Some("https://a.b/"));
    assert_eq!(j("https://a.b?q").as_deref(), Some("https://a.b/?q"));
}

#[test]
fn a_local_page_stays_in_its_folder() {
    let j = |r| html_url::join("/sandbox/help/index.html", r);
    assert_eq!(j("p/a.png").as_deref(), Some("/sandbox/help/p/a.png"));
    assert_eq!(
        j("p/../a%20b.css").as_deref(),
        Some("/sandbox/help/a b.css")
    );
    assert_eq!(j("#x").as_deref(), Some("/sandbox/help/index.html#x"));
    assert_eq!(j("https://a.b/").as_deref(), Some("https://a.b/"));
    for bad in ["../x", "/etc/x", "p/../../x", "%2e%2e/x", "..%2fx", "a%00b"] {
        assert_eq!(j(bad), None, "{bad}");
    }
    // The app may write its folder another way.
    for b in ["/s/app//help/i.html", "/s/app/x/../help/i.html"] {
        let to = html_url::join(b, "two.html");
        assert_eq!(to.as_deref(), Some("/s/app/help/two.html"));
        assert_eq!(html_url::join(b, "../two.html"), None);
    }
    assert_eq!(html_url::join("", "x.html"), None);
    assert_eq!(html_url::join("", "#x").as_deref(), Some("#x"));
}

// ── PNG ─────────────────────────────────────────────────────────────────────

fn chunk(out: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
    out.extend((data.len() as u32).to_be_bytes());
    let mut body = name.to_vec();
    body.extend(data);
    out.extend(&body);
    out.extend(png_enc::crc32(&body).to_be_bytes());
}

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let n = data.len() as u16;
    out.push(1);
    out.extend(n.to_le_bytes());
    out.extend((!n).to_le_bytes());
    out.extend(data);
    out.extend(png_enc::adler32(data).to_be_bytes());
    out
}

/// `rows` are the raw scan lines, each with its filter byte.
fn png(w: u32, h: u32, depth: u8, kind: u8, extra: &[(&[u8; 4], &[u8])], rows: &[u8]) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut head = [w.to_be_bytes(), h.to_be_bytes()].concat();
    head.extend([depth, kind, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &head);
    for (n, d) in extra {
        chunk(&mut out, n, d);
    }
    chunk(&mut out, b"IDAT", &zlib(rows));
    chunk(&mut out, b"IEND", &[]);
    out
}

fn dec(data: &[u8]) -> Result<Picture, PngError> {
    png_dec::decode(data, 1 << 20, &mut || false)
}

#[test]
fn png_colours_and_depths() {
    let px = |d: &[u8]| dec(d).unwrap().px;
    assert_eq!(
        px(&png(2, 1, 8, 2, &[], &[0, 1, 2, 3, 4, 5, 6])),
        [0xFF01_0203, 0xFF04_0506]
    );
    assert_eq!(px(&png(1, 1, 8, 6, &[], &[0, 1, 2, 3, 9])), [0x0901_0203]);
    assert_eq!(px(&png(1, 1, 8, 4, &[], &[0, 7, 9])), [0x0907_0707]);
    assert_eq!(
        px(&png(1, 1, 16, 2, &[], &[0, 1, 99, 2, 99, 3, 99])),
        [0xFF01_0203]
    );
    assert_eq!(
        px(&png(3, 1, 1, 0, &[], &[0, 0b1010_0000])),
        [0xFFFF_FFFF, 0xFF00_0000, 0xFFFF_FFFF]
    );
    assert_eq!(
        px(&png(2, 1, 4, 0, &[], &[0, 0x1F])),
        [0xFF11_1111, 0xFFFF_FFFF]
    );
    let pal: &[(&[u8; 4], &[u8])] = &[(b"PLTE", &[1, 2, 3, 4, 5, 6]), (b"tRNS", &[0x80])];
    assert_eq!(
        px(&png(2, 1, 2, 3, pal, &[0, 0b0001_0000])),
        [0x8001_0203, 0xFF04_0506]
    );
    let clear: &[(&[u8; 4], &[u8])] = &[(b"tRNS", &[0, 1, 0, 2, 0, 3])];
    assert_eq!(
        px(&png(2, 1, 8, 2, clear, &[0, 1, 2, 3, 4, 5, 6])),
        [0x0001_0203, 0xFF04_0506]
    );
}

#[test]
fn png_filters() {
    // Grey, 3 wide: none, sub, up, average, Paeth; all give 10 20 30.
    let rows = [
        0, 10, 20, 30, //
        1, 10, 10, 10, //
        2, 0, 0, 0, //
        3, 5, 5, 5, //
        4, 0, 0, 0,
    ];
    let p = dec(&png(3, 5, 8, 0, &[], &rows)).unwrap();
    for row in p.px.chunks(3) {
        assert_eq!(row, [0xFF0A_0A0A, 0xFF14_1414, 0xFF1E_1E1E]);
    }
}

#[test]
fn png_damage_is_refused() {
    let good = png(2, 1, 8, 2, &[], &[0, 1, 2, 3, 4, 5, 6]);
    for cut in 0..good.len() - 12 {
        assert!(dec(&good[..cut]).is_err(), "cut at {cut}");
    }
    for i in 8..good.len() - 12 {
        let mut bad = good.clone();
        bad[i] ^= 0x10;
        assert!(dec(&bad).is_err(), "changed at {i}");
    }
    let mut woven = png(2, 1, 8, 2, &[], &[0; 7]);
    woven[28] = 1;
    let crc = png_enc::crc32(&woven[12..29]).to_be_bytes();
    woven[29..33].copy_from_slice(&crc);
    assert!(dec(&woven).is_err());
    // Too many pixels, before anything is unpacked.
    assert!(dec(&png(60_000, 60_000, 8, 2, &[], &[])).is_err());
    assert!(dec(&png(0, 1, 8, 2, &[], &[])).is_err());
    // An index the palette does not have.
    let pal: &[(&[u8; 4], &[u8])] = &[(b"PLTE", &[1, 2, 3])];
    let _ = dec(&png(1, 1, 8, 3, pal, &[0, 200]));
}

#[test]
fn png_of_our_own_writer() {
    let rgb: Vec<u8> = (0..40 * 30 * 3).map(|i| (i * 7 % 251) as u8).collect();
    let p = dec(&png_enc::encode_rgb(40, 30, &rgb).unwrap()).unwrap();
    let back: Vec<u8> =
        p.px.iter()
            .flat_map(|c| [(c >> 16) as u8, (c >> 8) as u8, *c as u8])
            .collect();
    assert_eq!((p.w, p.h, back), (40, 30, rgb));
}

// ── Lines and blocks ────────────────────────────────────────────────────────

#[test]
fn words_wrap_at_the_window() {
    // 5 a letter: "aaaa bbbb" is 45 wide.
    let p = small("aaaa bbbb <a href=x>cccc</a>", 50);
    assert_eq!(at(&p, 0).0, 0);
    assert_eq!(p.height(), 40);
    let p = small("aaaa bbbb <a href=x>cccc</a>", 70);
    assert_eq!((at(&p, 0).0, p.height()), (50, 20));
}

#[test]
fn white_space_is_one_space() {
    let p = small("a \n\t b<b> </b> <a href=x>c</a>", 500);
    assert_eq!(at(&p, 0).0, 20);
    let p = small("<pre>a  b\n\n<a href=x>c</a></pre>", 500);
    // The margins of `pre` (its size is 9), two lines before.
    assert_eq!(at(&p, 0).0, 0);
    assert_eq!(p.height(), 60 + 9 + 9);
}

#[test]
fn long_words_are_broken_not_lost() {
    let mut p = small(
        &format!("<span style='color:red'>{}</span>", "x".repeat(100)),
        50,
    );
    assert_eq!(p.height(), 200);
    let (x, _, w, _) = sees(&mut p, 50, RED).unwrap();
    assert_eq!((x, w), (0, 50));
    // Without a space between them, over two elements.
    let p = small("aaaaaa<b>bbbbbb</b>", 50);
    assert_eq!(p.height(), 40);
}

#[test]
fn margins_collapse() {
    let p = small("<p>a</p><p><a href=x>b</a></p>", 500);
    assert_eq!(p.height(), 10 + 20 + 10 + 20 + 10);
    let p = small(
        "<div style='margin-top:30px'><p style='margin-top:10px'><a href=x>b</a></p></div>",
        500,
    );
    assert_eq!(p.height(), 60);
    let p = small("a<br><br>b", 500);
    assert_eq!(p.height(), 60);
    let p = small("a<br></div>b", 500);
    assert_eq!(p.height(), 40);
}

#[test]
fn boxes_have_their_colours_and_sizes() {
    let mut p = small(
        "<div style='background:red;width:100px;margin:5px auto;padding:3px;\
         border:2px solid blue'>&nbsp;</div>",
        200,
    );
    // 110 wide with padding and border; in the middle.
    assert_eq!(sees(&mut p, 200, BLUE), Some((45, 5, 110, 30)));
    assert_eq!(sees(&mut p, 200, RED), Some((47, 7, 106, 26)));
    let mut p = small("<div style='background:red;width:900px'>&nbsp;</div>", 200);
    assert_eq!(sees(&mut p, 200, RED), Some((0, 0, 200, 20)));
    let mut p = small("<div style='background:red;height:50px'></div>", 200);
    assert_eq!(sees(&mut p, 200, RED), Some((0, 0, 200, 50)));
}

#[test]
fn text_is_aligned() {
    let p = small("<center><a href=x>aaaa</a></center>", 100);
    assert_eq!(at(&p, 0).0, 40);
    let p = small("<p align=right><a href=x>aaaa</a> </p>", 100);
    assert_eq!(at(&p, 0).0, 80);
}

#[test]
fn lists_have_marks() {
    let mut p = small("<ol style='color:red'><li>a<li>b</ol>", 200);
    assert_eq!(p.height(), 10 + 40 + 10);
    // "1." ends half a size before the text at 40.
    let (x, ..) = sees(&mut p, 200, RED).unwrap();
    assert_eq!(x, 40 - 5 - 10);
    let mut p = small("<ul style='color:red;list-style:none'><li>a</ul>", 200);
    assert_eq!(sees(&mut p, 200, RED).unwrap().0, 40);
    let p = small("<ul><li><li></ul>", 200);
    assert_eq!(p.height(), 60);
}

#[test]
fn inline_blocks_sit_on_the_line() {
    let mut p = small(
        "ab<span style='display:inline-block;width:30px;height:40px;background:red'></span> \
         <a href=x>c</a>",
        200,
    );
    assert_eq!(sees(&mut p, 200, RED).unwrap(), (10, 0, 30, 40));
    assert_eq!(at(&p, 0).0, 45);
    // A button takes the width of its words.
    let mut p = small(
        "<a href=x style='display:inline-block;background:red;padding:0 5px'>ab</a>",
        200,
    );
    let (x, y, w, h) = sees(&mut p, 200, RED).unwrap();
    assert_eq!((x, y, h), (0, 0, 20));
    assert!((20..=22).contains(&w), "{w}");
    assert_eq!(p.hit(1, 1), Some(0));
}

#[test]
fn inline_backgrounds() {
    let mut p = small(
        "aa<span style='background:red;padding:0 4px'>bb</span>c",
        200,
    );
    let (x, _, w, _) = sees(&mut p, 200, RED).unwrap();
    assert_eq!((x, w), (10, 18));
}

// ── Tables ──────────────────────────────────────────────────────────────────

const BARE: &str = "<style>table{border-spacing:0}td,th{padding:0;text-align:left}</style>";

#[test]
fn columns_are_as_wide_as_needed() {
    let p = small(
        &format!(
            "{BARE}<table><tr><td>aaaa<td><a href=1>b</a><tr><td>a<td><a href=2>b</a></table>"
        ),
        500,
    );
    let ((x1, y1), (x2, y2)) = (at(&p, 0), at(&p, 1));
    assert!(x1 == x2 && (20..=23).contains(&x1), "{x1} {x2}");
    assert_eq!(y2 - y1, 20);
    assert_eq!(p.height(), 40);
}

#[test]
fn wide_tables_wrap_inside_the_window() {
    let words = "word ".repeat(40);
    let mut p = small(
        &format!("{BARE}<table><tr><td>{words}<td bgcolor=red>{words}</table>"),
        300,
    );
    let (x, _, w, h) = sees(&mut p, 300, RED).unwrap();
    assert_eq!(x + w, 300);
    assert!(h > 100);
}

#[test]
fn spans_cover_columns_and_rows() {
    let mut p = small(
        &format!(
            "{BARE}<table width=100><tr><td rowspan=2 bgcolor=red>a<td>b<tr>\
             <td><a href=x>c</a><tr><td colspan=2 bgcolor=blue>d</table>"
        ),
        500,
    );
    let red = sees(&mut p, 500, RED).unwrap();
    assert_eq!((red.0, red.1, red.3), (0, 0, 40));
    assert_eq!(at(&p, 0).0, red.2 as i32);
    assert_eq!(sees(&mut p, 500, BLUE).unwrap(), (0, 40, 100, 20));
}

#[test]
fn borders_between_cells_are_drawn_once() {
    let mut p = small(
        "<style>table,td{border:2px solid red}table{border-collapse:collapse;width:100px}\
         td{padding:0}</style><table><tr><td>a<td>b<tr><td>c<td>d</table>",
        200,
    );
    let h = p.height();
    assert_eq!(h, 2 + 20 + 2 + 20 + 2);
    let px = paint(&mut p, 0, 200, h);
    let red = |i: &&u32| **i == RED;
    // Through the last pixels of the first line: three borders, 2 wide each.
    assert_eq!(px[20 * 200..21 * 200].iter().filter(red).count(), 6);
}

#[test]
fn silly_spans_are_bounded() {
    for t in [
        "<table><tr><td colspan=1000 rowspan=0>a<td>b<tr><td>c</table>",
        "<table><tr><td colspan=99999999999>a<td colspan=-1 rowspan=65534>b</table>",
        "<table><tr></table>",
        "<table></table>",
        "<table><tr><td><table><tr><td><table><tr><td>x</table></table></table>",
    ] {
        let p = small(t, 300);
        assert!(p.height() < 200, "{t}: {}", p.height());
    }
    let row = format!("<tr>{}", "<td colspan=1000 rowspan=0>x".repeat(50));
    let p = small(&format!("<table>{}</table>", row.repeat(500)), 300);
    assert!(p.height() > 0);
}

#[test]
fn a_nested_table_takes_the_width_it_needs() {
    let p = small(
        &format!(
            "{BARE}<table><tr><td><table><tr><td>aaaaaaaa<td>b<tr><td>a<td>bbbbbbbb</table>\
             <td><a href=x>c</a></table>"
        ),
        500,
    );
    assert_eq!(p.height(), 40);
    assert!((80..=90).contains(&at(&p, 0).0), "{:?}", at(&p, 0));
}

// ── Styles ──────────────────────────────────────────────────────────────────

/// Colour of the one letter of `body` under `css`.
fn color(css: &str, body: &str) -> u32 {
    let mut p = small(&format!("<style>{css}</style>{body}"), 100);
    let px = paint(&mut p, 0, 100, 20);
    *px.iter().find(|c| **c != 0xFFFF_FFFF).unwrap_or(&0)
}

#[test]
fn the_right_rule_wins() {
    let body = "<div id=i class='c d'><p><b class=e>x</b></p></div>";
    let last = |css: &str| color(css, body) & 0xFF;
    assert_eq!(last("b{color:#000001} b{color:#000002}"), 2);
    assert_eq!(last(".e{color:#000001} b{color:#000002}"), 1);
    assert_eq!(last("#i b{color:#000001} .c .e{color:#000002}"), 1);
    assert_eq!(last("b{color:#000001!important} #i .e{color:#000002}"), 1);
    assert_eq!(last("div>b{color:#000001} *{color:#000002}"), 2);
    assert_eq!(last("p > b, h1{color:#000003}"), 3);
    assert_eq!(
        last(".c.d b{color:#000004} .c.x b{color:#000005 !important}"),
        4
    );
    assert_eq!(
        last("b:hover{color:#000001} b[x]{color:#000001} b{color:#000006}"),
        6
    );
}

#[test]
fn unknown_css_is_left_out() {
    let is = |css: &str| color(css, "<b>x</b>") & 0xFF;
    assert_eq!(is("b{color:#000007;colour:9;color:nonsense(1;2)}"), 7);
    assert_eq!(
        is("@font-face{a:b}@supports(x:y){b{color:#000001}} b{color:#000007}"),
        7
    );
    assert_eq!(is("b{color:#000007} @media print{b{color:#000001}}"), 7);
    assert_eq!(
        is("@media screen and (min-width:50px){b{color:#000008}}"),
        8
    );
    assert_eq!(
        is("b{color:#000007} @media (max-width:50px){b{color:#000001}}"),
        7
    );
    assert_eq!(is("/* b{color:#000001} */ b{color:rgb(0,0,9)"), 9);
    assert_eq!(is("}}} b{color:#000005}"), 5);
}

#[test]
fn colours_are_read() {
    for (v, want) in [
        ("#f00", RED),
        ("red", RED),
        ("rgb(255, 0, 0)", RED),
        ("rgb(255 0 0)", RED),
        ("rgba(255,0,0,1)", RED),
        ("#0000ffff", BLUE),
    ] {
        assert_eq!(color(&format!("b{{color:{v}}}"), "<b>x</b>"), want, "{v}");
    }
}

#[test]
fn hidden_things_are_hidden() {
    let p = small(
        "<div style='display:none'>a</div><p hidden>b</p><script>c</script>\
         <template>d</template><style>e</style><input type=hidden value=f><!-- g -->",
        100,
    );
    assert_eq!(p.height(), 1);
}

// ── Damaged pages ───────────────────────────────────────────────────────────

#[test]
fn damaged_pages_keep_their_text() {
    for (html, lines) in [
        ("<p>a<p>b<p>c", 3),
        ("<div><span>a</div>b", 2),
        ("a</div></p></table>b", 1),
        ("<table><tr>a<td>b</table>", 1),
        ("<ul><li>a<li>b", 2),
        ("<td>a<tr>b", 2),
        ("a<b", 1),
        ("<select><option>a<option selected>b</select>", 1),
    ] {
        let css = "<style>*{margin:0!important;padding:0!important;border-width:0!important;border-spacing:0!important}</style>";
        let p = small(&format!("{css}{html}"), 300);
        assert_eq!(p.height(), lines * 20, "{html}");
    }
}

#[test]
fn hostile_pages_end() {
    let deep = "<div>".repeat(100_000) + "x";
    assert!(small(&deep, 300).cut());
    assert!(small(&"<b><p>".repeat(40_000), 300).cut());
    assert!(small(&"<table><tr><td>".repeat(2_000), 300).cut());
    assert!(small(&"<br>".repeat(49_000), 300).cut());
    assert!(!small(&"<i>x</i> ".repeat(10_000), 300).cut());
    let rules = "a b c d e f g h{x:y}".repeat(20_000);
    let _ = lay(&format!("<style>{rules}</style>x"), 300);
    let _ = lay(
        &"<div style='margin:99999999px;font-size:9e30px;width:-5px'>x".repeat(60),
        300,
    );
    let _ = lay(&"x".repeat(5 << 20), 16);
    // Many rules that all have to be looked at for every element.
    let rules = "p b{color:red}".repeat(9_000);
    let many = "<p><b>x</b></p>".repeat(12_000);
    let mut p = open(&format!("<style>{rules}</style>{many}"));
    let r = p.layout(300, 1, &mut Blocks, &mut || false);
    assert!(r.is_ok() || r == Err(DocError::TooBig));
}

/// One element or one text is enough to ask for too much.
#[test]
fn a_single_part_cannot_ask_for_too_much() {
    let start = std::time::Instant::now();
    // Many classes, asked for by many rules, deep in the page.
    let names: String = (0..20_000).map(|i| format!("c{i} ")).collect();
    let rule = ".c1.c2.c3.c4.c5.c6.c7.c8 ".repeat(8) + ".c1{color:red}";
    let deep = format!("<div class='{names}'>").repeat(20) + &"<b class=c1>x</b>".repeat(9_000);
    let mut p = open(&format!("<style>{}</style>{deep}", rule.repeat(4_000)));
    let r = p.layout(300, 1, &mut Blocks, &mut || false);
    assert!(r.is_ok() || r == Err(DocError::TooBig));
    // More classes in one selector than anybody writes: the rule is left out.
    let rule = ".a".repeat(100_000);
    lay(
        &format!("<style>{rule}{{color:red}}</style><p class=a>x"),
        300,
    );
    // One text with a million lines, one that never wraps, one of tabs.
    let lines = lay(&format!("<pre>{}", "x\n".repeat(1_000_000)), 300);
    assert!(lines.cut() && lines.height() < 210_000);
    assert!(lay(&"\u{4e00}".repeat(1_000_000), 16).cut());
    assert!(lay(
        &format!(
            "<nobr style='white-space:nowrap'>{}",
            "x ".repeat(2_000_000)
        ),
        300
    )
    .cut());
    lay(&format!("<pre>{}", "\t".repeat(4_000_000)), 300);
    // One word of many different, very large letters.
    let word: String = (0..1_000_000u32)
        .filter_map(|i| char::from_u32(0x400 + i % 700))
        .collect();
    let big = "<style>td{font-size:200px;line-height:1px}</style><table><tr><td>";
    let r = open(&format!("{big}{word}")).layout(300, 1, &mut Blocks, &mut || false);
    assert_eq!(r, Err(DocError::TooBig));
    // A rule with very many settings for very many elements.
    let sets = "color:red;".repeat(90_000);
    let mut p = open(&format!(
        "<style>b{{{sets}}}</style>{}",
        "<b>x</b>".repeat(20_000)
    ));
    let r = p.layout(300, 1, &mut Blocks, &mut || false);
    assert_eq!(r, Err(DocError::TooBig));
    assert!(start.elapsed().as_secs() < 60, "{:?}", start.elapsed());
}

/// Found by the review of the branch (2026-12-29): each of these overflowed.
#[test]
fn far_away_places_can_be_calculated_with() {
    let ids = "#a".repeat(70_000);
    lay(&format!("<style>{ids}{{color:red}}</style><p id=a>x"), 300);
    let gap = format!(
        "<style>b{{padding-left:100000px}}</style><div style='white-space:nowrap'>{}\
         <i style='display:inline-block;padding:9px'>abc</i></div>",
        "<b></b>".repeat(400)
    );
    let mut p = lay(&gap, 300);
    paint(&mut p, 0, 300, 100);
    let cell = "<table><tr><td style='padding:9px;white-space:nowrap'>";
    let mut p = open(&format!(
        "{cell}{}",
        "<img src=a width=100000>".repeat(30_000)
    ));
    let r = p.layout(300, 1, &mut Blocks, &mut || false);
    assert!(r.is_ok() || r == Err(DocError::TooBig));
}

/// Drawing has a limit too, says so, and can be stopped all the time.
#[test]
fn a_drawing_cannot_take_for_ever() {
    // One large picture in very many sizes.
    let sizes: String = (0..3900)
        .map(|i| format!("<img src=a width={} height={}>", i % 63 + 1, i / 63 + 1))
        .collect();
    let mut many = open(&sizes);
    let (w, h) = (2048, 2048);
    let px = vec![RED; w * h];
    many.set_picture(0, Some(Picture { w, h, px })).unwrap();
    // Backgrounds that all cover the whole window.
    let mut over = open(&format!(
        "<style>b{{padding:99999px 9999px;background:rgba(255,0,0,.1)}}</style>{}",
        "<b>x</b><br>".repeat(16_000)
    ));
    for p in [&mut many, &mut over] {
        p.layout(1900, 1, &mut Blocks, &mut || false).unwrap();
        let start = std::time::Instant::now();
        let mut asked = 0;
        let mut tick = || {
            asked += 1;
            false
        };
        p.paint(0, 1900, 1000, None, &mut Blocks, &mut tick)
            .unwrap();
        assert!(p.cut() && asked > 90, "{asked}");
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
        let r = p.paint(0, 1900, 1000, None, &mut Blocks, &mut || true);
        assert_eq!(r, Err(DocError::Cancelled));
    }
    // An ordinary page on a 4K screen is far from the limit.
    let mut p = lay(
        &"<p style='background:#eee'>word word word ".repeat(300),
        3840,
    );
    paint(&mut p, 0, 3840, 2160);
    assert!(!p.cut());
}

/// Very many gaps on one line are not gone through again for each new one.
#[test]
fn many_gaps_on_a_line_are_cheap() {
    let mut p = open(&format!(
        "<style>b{{padding:0 1px}}</style>{}",
        "<b></b> ".repeat(24_000)
    ));
    let mut asked = 0;
    p.layout(300, 1, &mut Blocks, &mut || {
        asked += 1;
        false
    })
    .unwrap();
    assert!(asked < 1000, "{asked}");
}

#[test]
fn it_stops_when_asked() {
    let page = "<p>word</p>".repeat(20_000);
    assert!(Page::open(page.as_bytes(), "", &mut || true).is_err());
    let mut p = open(&page);
    let r = p.layout(300, 1, &mut Blocks, &mut || true);
    assert_eq!(r, Err(DocError::Cancelled));
}

// ── Links, sections, resources ──────────────────────────────────────────────

#[test]
fn links_lead_somewhere() {
    let p = small(
        "<title> A &amp; B\n</title><a href='x y.html'>one</a><br><a name=n>no</a>\
         <a href='javascript:1'>two</a><h2 id='s&amp;t'>S</h2>",
        300,
    );
    assert_eq!(p.title(), "A & B");
    assert_eq!(p.link_count(), 2);
    assert_eq!(p.link(0).as_deref(), Some("https://a.example/d/x%20y.html"));
    assert_eq!(p.link(1), None);
    let Area { x, y, w, h, .. } = p.areas()[0];
    assert!(x == 0 && w == 16 && y > 0 && h > 8);
    assert_eq!((p.hit(3, y + 1), p.hit(50, y + 1)), (Some(0), None));
    assert_eq!(p.anchor("n"), Some(20));
    assert!(p.anchor("s&t").unwrap() >= 40);
    assert_eq!((p.anchor("top"), p.anchor("zz")), (Some(0), None));
}

#[test]
fn it_says_what_it_needs() {
    let mut p = open(
        "<base href='/r/'><link rel=stylesheet href=a.css><link rel=stylesheet media=print href=b.css>\
         <img src=1.png><img src=1.png alt=x><img src='data:x'><img src='http://no/'>",
    );
    let w: Vec<_> = p
        .wanted()
        .iter()
        .map(|w| (w.kind, w.number, w.address.as_str()))
        .collect();
    assert_eq!(
        w,
        [
            (Kind::Sheet, 0, "https://a.example/r/a.css"),
            (Kind::Picture, 0, "https://a.example/r/1.png")
        ]
    );
    p.set_sheet(0, b"body{margin:0;background:blue}").unwrap();
    assert!(p.set_sheet(9, b"").is_err() && p.set_picture(9, None).is_err());
    p.layout(200, 1, &mut Blocks, &mut || false).unwrap();
    assert_eq!(paint(&mut p, 5000, 10, 10)[99], BLUE);

    let many: String = (0..70).map(|i| format!("<img src={i}.png>")).collect();
    let p = open(&many);
    assert!(p.wanted().len() == 64 && p.cut());
}

#[test]
fn pictures_fit_their_column() {
    let red = |w, h| {
        Some(Picture {
            w,
            h,
            px: vec![RED; w * h],
        })
    };
    let show = |html: &str, pic| {
        let mut p = open(&format!("<style>body{{margin:0}}</style>{html}"));
        p.set_picture(0, pic).unwrap();
        p.layout(100, 1, &mut Blocks, &mut || false).unwrap();
        p
    };
    let mut p = show("<img src=a>", red(400, 200));
    assert_eq!(sees(&mut p, 100, RED), Some((0, 0, 100, 50)));
    let mut p = show("<img src=a width=40>", red(400, 200));
    assert_eq!(sees(&mut p, 100, RED), Some((0, 0, 40, 20)));
    let mut p = show(
        "<img src=a style='display:block;margin:0 auto'>",
        red(20, 10),
    );
    assert_eq!(sees(&mut p, 100, RED), Some((40, 0, 20, 10)));
    // Failed: its words; none for decoration.
    let p = show("<img src=a alt='a b'>", None);
    assert_eq!(p.height(), 20);
    let p = show("<img src=a alt=''>", None);
    assert_eq!(p.height(), 1);
}

#[test]
fn a_transparent_picture_lets_the_page_through() {
    let mut p = open("<body style='margin:0;background:#fff'><img src=a>");
    let px = vec![0x80FF_0000; 4];
    p.set_picture(0, Some(Picture { w: 2, h: 2, px })).unwrap();
    p.layout(100, 1, &mut Blocks, &mut || false).unwrap();
    assert_eq!(paint(&mut p, 0, 100, 2)[0], 0xFFFF_7F7F);
}

#[test]
fn a_part_of_the_page_is_the_same_as_in_the_whole() {
    let mut p = lay(include_str!("fixtures/html/demo.html"), 600);
    let all = paint(&mut p, 0, 600, 1200);
    for y in [1, 77, 400] {
        let part = paint(&mut p, y, 600, 90);
        let from = y as usize * 600;
        assert!(part == all[from..from + 90 * 600], "at {y}");
    }
}

#[test]
fn the_example_page_looks_as_it_did() {
    let mut p = open(include_str!("fixtures/html/demo.html"));
    p.set_sheet(0, include_bytes!("fixtures/html/demo.css"))
        .unwrap();
    let pic = dec(include_bytes!("fixtures/html/demo.png")).unwrap();
    p.set_picture(0, Some(pic)).unwrap();
    p.layout(700, 1, &mut Blocks, &mut || false).unwrap();
    let h = p.height();
    let bytes: Vec<u8> = paint(&mut p, 0, 700, h)
        .iter()
        .flat_map(|c| c.to_le_bytes())
        .collect();
    // Change it on purpose only, after a look with `HTML_DUMP`.
    assert_eq!((h, png_enc::crc32(&bytes)), (926, 0x82B8_9C93));
}

// ── A look at it ────────────────────────────────────────────────────────────

/// The real letters, when `make font-packs` was run.
struct Packs(Vec<Vec<u8>>);

impl Packs {
    fn load() -> Option<Self> {
        let get = |n: &str| std::fs::read(format!(".state/fonts/{n}.nxf")).ok();
        [
            "inter-regular",
            "inter-bold",
            "jetbrains-mono-regular",
            "jetbrains-mono-bold",
        ]
        .into_iter()
        .map(get)
        .collect::<Option<_>>()
        .map(Self)
    }
}

impl Glyphs for Packs {
    fn raw(&mut self, c: char, bold: bool, mono: bool, box_h: i32) -> Raw {
        let pack = &self.0[usize::from(mono) * 2 + usize::from(bold)];
        let pack = font_pack::open_validated(pack).unwrap();
        let h = [16, 32, 48, 64, 96].into_iter().find(|h| *h >= box_h);
        let s = pack.strike_for(h.unwrap_or(96) as usize).unwrap();
        let Some(g) = s.glyph(u32::from(c)).or_else(|| s.glyph(0xFFFD)) else {
            return Blocks.raw(c, bold, mono, box_h);
        };
        let (w, h) = (g.w as usize, g.h as usize);
        Raw {
            box_h: i32::from(s.box_h()),
            ascent: i32::from(s.ascent()),
            advance: i32::from(g.advance),
            x: i32::from(g.bx),
            y: i32::from(g.by),
            w,
            h,
            alpha: (0..w * h).map(|i| g.alpha(i % w, i / w)).collect(),
        }
    }
}

/// `HTML_DUMP=<file.html> HTML_DUMP_TO=<file.png>` draws any page.
#[test]
fn dump() {
    let (Ok(from), Ok(to)) = (std::env::var("HTML_DUMP"), std::env::var("HTML_DUMP_TO")) else {
        return;
    };
    let width: i32 = std::env::var("HTML_DUMP_WIDTH").map_or(800, |w| w.parse().unwrap());
    let mut fonts = Packs::load().expect("make font-packs");
    let html = std::fs::read(&from).unwrap();
    let mut p = Page::open(&html, &from, &mut || false).unwrap();
    let want: Vec<_> = p
        .wanted()
        .iter()
        .map(|w| (w.kind, w.number, w.address.clone()))
        .collect();
    for (kind, n, address) in want {
        let data = std::fs::read(&address).ok();
        match (kind, data) {
            (Kind::Sheet, Some(d)) => p.set_sheet(n, &d).unwrap(),
            (Kind::Sheet, None) => {}
            (_, d) => p.set_picture(n, d.and_then(|d| dec(&d).ok())).unwrap(),
        }
    }
    let start = std::time::Instant::now();
    p.layout(width, 1, &mut fonts, &mut || false).unwrap();
    let laid = start.elapsed();
    let h = p.height().min(3000);
    let px = p
        .paint(0, width, h, Some(0), &mut fonts, &mut || false)
        .unwrap();
    println!(
        "height {} cut {} layout {laid:?} paint {:?}",
        p.height(),
        p.cut(),
        start.elapsed() - laid
    );
    let rgb: Vec<u8> = px
        .iter()
        .flat_map(|c| [(c >> 16) as u8, (c >> 8) as u8, *c as u8])
        .collect();
    std::fs::write(
        to,
        png_enc::encode_rgb(width as u32, h as u32, &rgb).unwrap(),
    )
    .unwrap();
}
