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
#[path = "../../src/kernel/pdf_text.rs"]
mod pdf_text;

use pdf_text::{Mode, Pdf};

fuzz_target!(|data: &[u8]| {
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
    }
});
