#![no_main]

//! Fuzz the PNG reader of HTML pages (2026-12-29).  A damaged picture may be
//! refused, but it may never panic or give more pixels than allowed.

extern crate alloc;

use libfuzzer_sys::fuzz_target;

#[allow(dead_code)]
#[path = "../../src/kernel/inflate.rs"]
mod inflate;
#[allow(dead_code)]
#[path = "../../src/kernel/png_dec.rs"]
mod png_dec;
#[allow(dead_code)]
#[path = "../../src/kernel/png_enc.rs"]
mod png_enc;

fn chunk(out: &mut Vec<u8>, name: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    let at = out.len();
    out.extend_from_slice(name);
    out.extend_from_slice(body);
    let sum = png_enc::crc32(&out[at..]);
    out.extend_from_slice(&sum.to_be_bytes());
}

/// The rows as one stored block with a right checksum.
fn stored(rows: &[u8]) -> Vec<u8> {
    let rows = &rows[..rows.len().min(65535)];
    let n = rows.len() as u16;
    let mut out = vec![0x78, 0x01, 1];
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&(!n).to_le_bytes());
    out.extend_from_slice(rows);
    let (mut a, mut b) = (1u32, 0u32);
    for r in rows {
        a = (a + u32::from(*r)) % 65521;
        b = (b + a) % 65521;
    }
    out.extend_from_slice(&(b << 16 | a).to_be_bytes());
    out
}

fn check(file: &[u8]) {
    if let Ok(p) = png_dec::decode(file, 1 << 20, &mut || false) {
        assert!(p.px.len() == p.w * p.h && p.px.len() <= 1 << 20);
    }
}

// Random bytes never have a right mark and right chunk checksums, so the file
// is built around them; the bytes as they are go in too.
fuzz_target!(|data: &[u8]| {
    check(data);
    let [how, w, h, depth, colour, plte, trns, rest @ ..] = data else {
        return;
    };
    let mut file = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut head = vec![0, 0, 0, *w, 0, 0, 0, *h];
    head.extend_from_slice(&[1 << (depth % 6), colour % 8, 0, 0, u8::from(how & 4 != 0)]);
    chunk(&mut file, b"IHDR", &head);
    let (plte, rest) = rest.split_at(usize::from(*plte).min(rest.len()));
    let (trns, rest) = rest.split_at(usize::from(trns % 16).min(rest.len()));
    if !plte.is_empty() {
        chunk(&mut file, b"PLTE", plte);
    }
    if !trns.is_empty() {
        chunk(&mut file, b"tRNS", trns);
    }
    let body = if how & 1 == 0 {
        stored(rest)
    } else {
        rest.to_vec()
    };
    let (one, two) = body.split_at(if how & 2 == 0 {
        body.len()
    } else {
        body.len() / 2
    });
    chunk(&mut file, b"IDAT", one);
    if !two.is_empty() {
        chunk(&mut file, b"IDAT", two);
    }
    chunk(&mut file, b"IEND", &[]);
    check(&file);
});
