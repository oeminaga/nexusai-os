#![no_main]

//! Fuzz the drawing of HTML pages (2026-12-29).  A page may be refused, but it
//! may never panic, and what is drawn stays inside the window.

extern crate alloc;

use libfuzzer_sys::fuzz_target;

#[allow(dead_code)]
#[path = "../../src/kernel/doc_text.rs"]
mod doc_text;
#[allow(dead_code)]
#[path = "../../src/kernel/html_page.rs"]
mod html_page;
#[allow(dead_code)]
#[path = "../../src/kernel/html_url.rs"]
mod html_url;
#[allow(dead_code)]
#[path = "../../src/kernel/inflate.rs"]
mod inflate;
#[allow(dead_code)]
#[path = "../../src/kernel/png_dec.rs"]
mod png_dec;
#[allow(dead_code)]
#[path = "../../src/kernel/png_enc.rs"]
mod png_enc;

use html_page::{Glyphs, Page, Raw};

struct Blocks;

impl Glyphs for Blocks {
    fn raw(&mut self, _: char, _: bool, _: bool, _: i32) -> Raw {
        Raw {
            box_h: 16,
            ascent: 12,
            advance: 8,
            x: 0,
            y: 2,
            w: 7,
            h: 10,
            alpha: vec![255; 70],
        }
    }
}

// First byte: how much of the rest is the stylesheet; second: the width.
fuzz_target!(|data: &[u8]| {
    let [cut, wide, rest @ ..] = data else { return };
    let (css, html) = rest.split_at(rest.len() * usize::from(*cut) / 256);
    let mut tick = || false;
    let Ok(mut p) = Page::open(html, "https://a.example/d/p.html", &mut tick) else {
        return;
    };
    let wanted: Vec<_> = p.wanted().iter().map(|w| w.number).collect();
    for n in wanted {
        let _ = p.set_sheet(n, css);
    }
    let width = i32::from(*wide) * 4;
    if p.layout(width, 1 + i32::from(*cut % 3), &mut Blocks, &mut tick)
        .is_err()
    {
        return;
    }
    assert!(!p.title().chars().any(char::is_control));
    for l in 0..p.link_count().min(8) {
        let _ = p.link(l as u32);
    }
    for y in [0, p.height() / 2, i32::MAX] {
        if let Ok(px) = p.paint(y, 200, 100, Some(0), &mut Blocks, &mut tick) {
            assert_eq!(px.len(), 200 * 100);
        }
    }
});
