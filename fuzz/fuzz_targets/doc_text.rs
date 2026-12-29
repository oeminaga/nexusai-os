#![no_main]

//! Fuzz the reader of HTML, Word and PowerPoint files (2026-12-29).  Such a
//! file may be refused, but it may never panic, and no control character may
//! reach the text (it is printed on a terminal).

extern crate alloc;

use libfuzzer_sys::fuzz_target;

#[allow(dead_code)]
#[path = "../../src/kernel/doc_text.rs"]
mod doc_text;
#[allow(dead_code)]
#[path = "../../src/kernel/inflate.rs"]
mod inflate;
#[allow(dead_code)]
#[path = "../../src/kernel/png_enc.rs"]
mod png_enc;

use doc_text::Doc;

fuzz_target!(|data: &[u8]| {
    let mut tick = || false;
    let Ok(mut doc) = Doc::open(data, &mut tick) else {
        return;
    };
    for i in 0..doc.part_count().min(4) {
        let Ok(p) = doc.part(i) else { continue };
        assert!(!p.text.chars().any(|c| c.is_control() && c != '\n'));
        for t in &p.tables {
            let wide = t.rows[0].len();
            assert!(wide > 1 && t.rows.iter().all(|r| r.len() == wide));
            assert!(!t.rows.iter().flatten().any(|c| c.contains('\x1b')));
        }
    }
    for i in doc.images().unwrap_or_default().iter().take(2) {
        let _ = doc.image(i);
    }
});
