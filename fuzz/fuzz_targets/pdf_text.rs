#![no_main]

//! Fuzz the PDF text reader (2026-12-28).  A PDF is a file somebody else
//! made: it may be refused, but it may never panic, and no control character
//! may reach the text (it is printed on a terminal).

extern crate alloc;

use libfuzzer_sys::fuzz_target;

#[allow(dead_code)]
#[path = "../../src/kernel/inflate.rs"]
mod inflate;
#[allow(dead_code)]
#[path = "../../src/kernel/jpeg.rs"]
mod jpeg;
#[allow(dead_code)]
#[path = "../../src/kernel/pdf_text.rs"]
mod pdf_text;
#[allow(dead_code)]
#[path = "../../src/kernel/png_enc.rs"]
mod png_enc;

use pdf_text::{Mode, Pdf, Tools};

const TOOLS: fn() -> Tools = || Tools {
    jpeg: |d, most| jpeg::decode_whole(d, most).ok(),
    glyph: |_| (8, [0x55; 16]),
};

fuzz_target!(|data: &[u8]| {
    if data.starts_with(&[0xff, 0xd8]) {
        let _ = jpeg::decode(data);
        return;
    }
    let mut tick = || false;
    let Ok(mut pdf) = Pdf::open(data, &mut tick) else {
        return;
    };
    let _ = pdf.title();
    for i in 0..pdf.page_count().min(4) {
        for mode in [Mode::Reading, Mode::Layout] {
            if let Ok(p) = pdf.page_text(i, mode) {
                assert!(!p.text.chars().any(|c| c.is_control() && c != '\n'));
            }
        }
        if let Ok(parts) = pdf.page_parts(i) {
            for t in &parts.tables {
                let wide = t.rows[0].len();
                assert!(t.rows.iter().all(|r| r.len() == wide));
                assert!(!t.rows.iter().flatten().any(|c| c.contains('\x1b')));
            }
            for f in parts.figures.iter().take(2) {
                let _ = pdf.figure(i, f, TOOLS());
            }
        }
    }
});
