//! Host tests for the screen/console capture leaves (2026-11-30):
//! `src/kernel/png_enc.rs` and `src/kernel/screen_rec_fmt.rs`.  The PNG
//! output is also checked by an independent decoder (Python zlib) through
//! `tools/png_check.py` when `CAPTURE_DUMP_DIR` is set.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/png_enc.rs"]
mod png_enc;

use png_enc::*;

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// Walk the chunks; check every CRC; return (IHDR, concatenated IDAT).
fn chunks(png: &[u8]) -> (Vec<u8>, Vec<u8>) {
    assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let (mut i, mut ihdr, mut idat, mut end) = (8, Vec::new(), Vec::new(), false);
    while i < png.len() {
        let len = be32(&png[i..]) as usize;
        let ty = &png[i + 4..i + 8];
        let data = &png[i + 8..i + 8 + len];
        let crc = be32(&png[i + 8 + len..]);
        assert_eq!(crc, png_enc::crc32(&png[i + 4..i + 8 + len]), "chunk crc");
        match ty {
            b"IHDR" => ihdr = data.to_vec(),
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => end = true,
            b"tEXt" => {}
            _ => panic!("unexpected chunk"),
        }
        i += 12 + len;
    }
    assert!(end);
    (ihdr, idat)
}

/// Inflate with an independent decoder (Python zlib) and undo the
/// per-row PNG filter, so the test does not trust the encoder's own code.
fn inflate(z: &[u8]) -> Vec<u8> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("python3")
        .args([
            "-c",
            "import sys,zlib;sys.stdout.buffer.write(zlib.decompress(sys.stdin.buffer.read()))",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("python3 on the host");
    child.stdin.take().unwrap().write_all(z).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "zlib rejected the stream");
    out.stdout
}

fn unfilter(raw: &[u8], w: usize, h: usize) -> Vec<u8> {
    let stride = w * 3;
    let mut img = vec![0u8; stride * h];
    for y in 0..h {
        let row = &raw[y * (stride + 1)..(y + 1) * (stride + 1)];
        for x in 0..stride {
            let up = if y > 0 { img[(y - 1) * stride + x] } else { 0 };
            img[y * stride + x] = match row[0] {
                0 => row[1 + x],
                2 => row[1 + x].wrapping_add(up),
                f => panic!("filter {f}"),
            };
        }
    }
    img
}

fn image(w: usize, h: usize) -> Vec<u8> {
    (0..w * h * 3).map(|i| (i * 7 % 251) as u8).collect()
}

fn check(w: usize, h: usize) -> Vec<u8> {
    let rgb = image(w, h);
    let png = encode_rgb(w as u32, h as u32, &rgb).unwrap();
    let (ihdr, idat) = chunks(&png);
    assert_eq!(be32(&ihdr), w as u32);
    assert_eq!(be32(&ihdr[4..]), h as u32);
    assert_eq!(&ihdr[8..13], &[8, 2, 0, 0, 0]);
    let raw = inflate(&idat);
    assert_eq!(raw.len(), h * (w * 3 + 1));
    assert_eq!(unfilter(&raw, w, h), rgb);
    png
}

#[test]
fn png_signature_and_ihdr() {
    check(1, 1);
}

#[test]
fn png_roundtrip_small() {
    check(3, 2);
    check(1366, 3);
}

#[test]
fn png_wide_rows() {
    check(3840, 8);
    check(30000, 2);
}

/// A UI-like screen (flat fills, a few edges) must compress well: the
/// whole point of the encoder change (QEMU 2026-11-30: 3 MB raw frames
/// filled the test disk after one frame).
#[test]
fn png_flat_screen_compresses() {
    let (w, h) = (1280usize, 800usize);
    let mut rgb = vec![0u8; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            let c: [u8; 3] = if y < 40 {
                [30, 30, 40]
            } else if x % 200 < 100 {
                [240, 240, 240]
            } else {
                [20, 90, 200]
            };
            rgb[(y * w + x) * 3..][..3].copy_from_slice(&c);
        }
    }
    let png = encode_rgb(w as u32, h as u32, &rgb).unwrap();
    assert!(png.len() < rgb.len() / 20, "{} bytes", png.len());
    let (_, idat) = chunks(&png);
    assert_eq!(unfilter(&inflate(&idat), w, h), rgb);
}

/// Noise must not blow up: worst case is 9 bits per byte.
#[test]
fn png_noise_bounded() {
    let (w, h) = (64usize, 64usize);
    let mut x = 0x1234_5678u32;
    let rgb: Vec<u8> = (0..w * h * 3)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect();
    let png = encode_rgb(w as u32, h as u32, &rgb).unwrap();
    assert!(png.len() < rgb.len() * 9 / 8 + 2048);
    let (_, idat) = chunks(&png);
    assert_eq!(unfilter(&inflate(&idat), w, h), rgb);
}

#[test]
fn png_streaming_matches_one_shot() {
    let (w, h) = (17u32, 5u32);
    let rgb = image(17, 5);
    let mut pw = PngWriter::new(w, h);
    let mut out = Vec::new();
    pw.header(&mut out);
    for y in 0..5 {
        pw.push_row(&rgb[y * 51..(y + 1) * 51], &mut out).unwrap();
    }
    pw.finish(&mut out).unwrap();
    assert_eq!(out, encode_rgb(w, h, &rgb).unwrap());
}

/// Chunk types in file order, each CRC checked.
fn chunk_list(png: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let mut v = Vec::new();
    let mut i = 8;
    while i + 12 <= png.len() {
        let n = be32(&png[i..]) as usize;
        let ty: [u8; 4] = png[i + 4..i + 8].try_into().unwrap();
        let data = png[i + 8..i + 8 + n].to_vec();
        let crc = be32(&png[i + 8 + n..]);
        let mut c = 0xFFFF_FFFFu32;
        for &b in ty.iter().chain(data.iter()) {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                };
            }
        }
        assert_eq!(crc, c ^ 0xFFFF_FFFF, "bad CRC on {:?}", ty);
        v.push((ty, data));
        i += 12 + n;
    }
    v
}

/// Source-image integrity (2026-12-10): a screen capture says inside the
/// file that it is a composite, in a tEXt chunk before the image data.
#[test]
fn png_text_chunk_before_image_data() {
    let rgb = image(3, 2);
    let mut pw = PngWriter::new(3, 2);
    let mut out = Vec::new();
    pw.header(&mut out);
    pw.text("Description", "screen composite", &mut out);
    pw.text("", "skipped", &mut out);
    pw.text("Bad\0Key", "skipped", &mut out);
    for y in 0..2 {
        pw.push_row(&rgb[y * 9..(y + 1) * 9], &mut out).unwrap();
    }
    pw.finish(&mut out).unwrap();
    let list = chunk_list(&out);
    assert_eq!(&list[0].0, b"IHDR");
    assert_eq!(&list[1].0, b"tEXt");
    assert_eq!(list[1].1, b"Description\0screen composite");
    assert_eq!(list.iter().filter(|c| &c.0 == b"tEXt").count(), 1);
    assert_eq!(&list[2].0, b"IDAT");
    // The pixels are unchanged by the label.
    let (_, idat) = chunks(&out);
    assert_eq!(unfilter(&inflate(&idat), 3, 2), rgb);
}

#[test]
fn png_rejects_wrong_row_len() {
    let mut pw = PngWriter::new(4, 1);
    let mut out = Vec::new();
    pw.header(&mut out);
    assert_eq!(pw.push_row(&[0; 11], &mut out), Err(PngError::RowLength));
}

#[test]
fn png_rejects_missing_rows() {
    let mut pw = PngWriter::new(2, 2);
    let mut out = Vec::new();
    pw.header(&mut out);
    pw.push_row(&[0; 6], &mut out).unwrap();
    assert_eq!(pw.finish(&mut out), Err(PngError::RowCount));
    let mut pw = PngWriter::new(1, 1);
    pw.header(&mut out);
    pw.push_row(&[0; 3], &mut out).unwrap();
    assert_eq!(pw.push_row(&[0; 3], &mut out), Err(PngError::RowCount));
}

#[test]
fn png_rejects_zero_size() {
    assert_eq!(encode_rgb(0, 1, &[]), Err(PngError::Size));
}

/// Independent decoder check: `CAPTURE_DUMP_DIR=d cargo test ... png_dump`
/// then `python3 tools/png_check.py d/*.png`.
#[test]
fn png_dump_for_reference_decoder() {
    let Ok(dir) = std::env::var("CAPTURE_DUMP_DIR") else {
        return;
    };
    for (w, h) in [(1usize, 1usize), (3, 2), (1366, 7), (3840, 4)] {
        std::fs::write(format!("{dir}/t{w}x{h}.png"), check(w, h)).unwrap();
    }
}

#[allow(dead_code)]
#[path = "../src/kernel/screen_rec_fmt.rs"]
mod screen_rec_fmt;

fn nxsr(frames: &[(u32, &[u8])]) -> Vec<u8> {
    let mut v = screen_rec_fmt::header(640, 480, 2, screen_rec_fmt::FLAG_COMPOSITE).to_vec();
    for (t, f) in frames {
        v.extend_from_slice(&screen_rec_fmt::record_prefix(*t, f.len() as u32));
        v.extend_from_slice(f);
    }
    v
}

#[test]
fn nxsr_header_layout() {
    let h = screen_rec_fmt::header(1920, 1080, 5, screen_rec_fmt::FLAG_COMPOSITE);
    assert_eq!(&h[..8], b"NXSR0001");
    assert_eq!(u32::from_le_bytes([h[8], h[9], h[10], h[11]]), 1920);
    assert_eq!(u32::from_le_bytes([h[12], h[13], h[14], h[15]]), 1080);
    assert_eq!(u16::from_le_bytes([h[16], h[17]]), 5);
    assert_eq!(u16::from_le_bytes([h[18], h[19]]), 1);
    assert_eq!(h.len(), screen_rec_fmt::HEADER_LEN);
}

#[test]
fn nxsr_composite_flag_roundtrip_and_old_files_read_as_plain() {
    let v = nxsr(&[]);
    let (hdr, _) = screen_rec_fmt::Reader::new(&v).unwrap();
    assert!(hdr.composite());
    // A file written before the flag existed has 0 in the reserved field.
    let old = screen_rec_fmt::header(640, 480, 2, 0);
    let (hdr, _) = screen_rec_fmt::Reader::new(&old).unwrap();
    assert!(!hdr.composite());
}

#[test]
fn nxsr_roundtrip_three_frames() {
    let v = nxsr(&[(0, b"aa"), (500, b"bbb"), (1000, b"")]);
    let (hdr, r) = screen_rec_fmt::Reader::new(&v).unwrap();
    assert_eq!(
        (hdr.width, hdr.height, hdr.fps, hdr.flags),
        (640, 480, 2, 1)
    );
    let got: Vec<_> = r.collect();
    assert_eq!(
        got,
        vec![(0, &b"aa"[..]), (500, &b"bbb"[..]), (1000, &b""[..])]
    );
}

#[test]
fn nxsr_reader_ignores_truncated_tail() {
    let mut v = nxsr(&[(0, b"aa"), (500, b"bbbb")]);
    v.truncate(v.len() - 2);
    let (_, r) = screen_rec_fmt::Reader::new(&v).unwrap();
    assert_eq!(r.count(), 1);
    let v = nxsr(&[(0, b"aa")]);
    let (_, r) = screen_rec_fmt::Reader::new(&v[..v.len() - 4]).unwrap();
    assert_eq!(r.count(), 0);
}

#[test]
fn nxsr_source_flag_and_overlay_line() {
    let h = screen_rec_fmt::header(0, 0, 2, screen_rec_fmt::FLAG_SOURCE);
    let (hdr, _) = screen_rec_fmt::Reader::new(&h).unwrap();
    assert!(hdr.source() && !hdr.composite());
    assert_eq!(
        screen_rec_fmt::overlay_line(1500, 42, &[(1, 2, 3, 4, 5, 987), (0, 0, 9, 9, 0, 0)]),
        "1500 42 2 1,2,3,4,5,987 0,0,9,9,0,0\n"
    );
    assert_eq!(screen_rec_fmt::overlay_line(0, 7, &[]), "0 7 0\n");
    let mut d = [0u8; 32];
    d[0] = 0xab;
    d[31] = 0x01;
    let x = screen_rec_fmt::hex32(&d);
    assert_eq!(x.len(), 64);
    assert!(x.starts_with("ab00") && x.ends_with("01"));
}

fn sha(d: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(d).into()
}

#[test]
fn source_chain_links_and_sidecar() {
    let c0 = screen_rec_fmt::chain_start(sha);
    assert_eq!(c0, sha(b"NXSR-SOURCE-CHAIN-1"));
    let f = sha(b"frame");
    let c1 = screen_rec_fmt::chain_next(sha, &c0, 7, 500, &f);
    let mut m = c0.to_vec();
    m.extend_from_slice(&7u64.to_le_bytes());
    m.extend_from_slice(&500u32.to_le_bytes());
    m.extend_from_slice(&f);
    assert_eq!(c1, sha(&m));
    // Any change in seq, time or frame changes the link.
    assert_ne!(c1, screen_rec_fmt::chain_next(sha, &c0, 8, 500, &f));
    assert_ne!(c1, screen_rec_fmt::chain_next(sha, &c0, 7, 501, &f));
    assert_ne!(c1, screen_rec_fmt::chain_next(sha, &c1, 7, 500, &f));
    let side = screen_rec_fmt::chain_sidecar(1, &c1);
    assert!(side.starts_with("NXSR-SOURCE-CHAIN-1\nframes 1\nhead "));
    assert!(side.ends_with(&format!("{}\n", screen_rec_fmt::hex32(&c1))));
}

#[test]
fn nxsr_rejects_bad_magic() {
    let mut v = nxsr(&[]);
    v[0] = b'X';
    assert!(screen_rec_fmt::Reader::new(&v).is_err());
    assert!(screen_rec_fmt::Reader::new(&v[..5]).is_err());
}

#[test]
fn mask_row_blacks_only_the_rect() {
    let mut row = vec![9u8; 10 * 3];
    screen_rec_fmt::mask_row(&mut row, 5, (2, 4, 3, 2));
    assert_eq!(&row[..6], &[9; 6]);
    assert_eq!(&row[6..15], &[0; 9]);
    assert_eq!(&row[15..], &[9; 15]);
    let mut row = vec![9u8; 10 * 3];
    screen_rec_fmt::mask_row(&mut row, 6, (2, 4, 3, 2)); // below the rect
    assert_eq!(row, vec![9u8; 30]);
    screen_rec_fmt::mask_row(&mut row, 0, (8, 0, 100, 1)); // clipped right
    assert_eq!(&row[24..], &[0; 6]);
    assert_eq!(&row[..24], &[9; 24]);
}

#[test]
fn source_sig_sidecar_format() {
    let chain = screen_rec_fmt::chain_sidecar(3, &[7u8; 32]);
    let msg = screen_rec_fmt::sig_message(chain.as_bytes());
    assert!(msg.starts_with(b"NXSR-SOURCE-SIG-1\n"));
    assert!(msg.ends_with(chain.as_bytes()));
    let kid = screen_rec_fmt::key_id(sha, &[1u8; 32], &[2u8; 1952]);
    assert_eq!(kid.len(), 32);
    // A different public half gives a different id.
    assert_ne!(kid, screen_rec_fmt::key_id(sha, &[1u8; 32], &[3u8; 1952]));
    let side =
        screen_rec_fmt::sig_sidecar("ephemeral", &kid, &[1u8; 32], &[2u8; 1952], &[9u8; 3373]);
    let lines: Vec<&str> = side.lines().collect();
    assert_eq!(lines[0], "NXSR-SOURCE-SIG-1");
    assert_eq!(lines[1], "root ephemeral");
    assert_eq!(lines[2], format!("keyid {kid}"));
    assert_eq!(lines[3].len(), "ed25519 ".len() + 64);
    assert_eq!(lines[4].len(), "mldsa65 ".len() + 1952 * 2);
    assert_eq!(lines[5].len(), "sig ".len() + 3373 * 2);
}

#[path = "../src/kernel/screen_rec_pace.rs"]
mod screen_rec_pace;
use screen_rec_pace::{auto_wait, parse_source_start, parse_start, ArgError, Rate, MAX_FRAMES};

#[test]
fn rec_screen_start_arguments() {
    assert_eq!(parse_start(""), Ok((Rate::Auto, None)));
    assert_eq!(parse_start(" 30s "), Ok((Rate::Auto, Some(30))));
    assert_eq!(parse_start("auto 5m"), Ok((Rate::Auto, Some(300))));
    assert_eq!(parse_start("1h 1"), Ok((Rate::Fixed(1), Some(3600))));
    assert_eq!(parse_start("4"), Ok((Rate::Fixed(4), None)));
    assert_eq!(parse_start("99"), Ok((Rate::Fixed(10), None)));
    assert_eq!(parse_start("0"), Ok((Rate::Fixed(1), None)));
    assert_eq!(parse_start("65537"), Ok((Rate::Fixed(10), None)));
    assert_eq!(parse_start("99999999999"), Ok((Rate::Fixed(10), None)));
    for bad in [
        "fast",
        "s",
        "-5s",
        "1.5m",
        "4 5",
        "10s 20s",
        "auto auto",
        "é",
    ] {
        assert_eq!(parse_start(bad), Err(ArgError::Usage), "{bad}");
    }
    for bad in ["0s", "2h", "99999999999h"] {
        assert_eq!(parse_start(bad), Err(ArgError::Duration), "{bad}");
    }
    assert_eq!(parse_start("10 6m"), Ok((Rate::Fixed(10), Some(360))));
    assert_eq!(parse_start("10 7m"), Err(ArgError::TooLong(360)));
}

#[test]
fn rec_source_start_arguments() {
    assert_eq!(parse_source_start(""), Ok((2, None)));
    assert_eq!(parse_source_start("30s"), Ok((2, Some(30))));
    assert_eq!(parse_source_start("10 5m"), Ok((10, Some(300))));
    assert_eq!(parse_source_start("auto"), Err(ArgError::Usage));
    assert_eq!(parse_source_start("fast"), Err(ArgError::Usage));
    // The limit holds for the rate nobody typed too.
    assert_eq!(parse_source_start("1h"), Err(ArgError::TooLong(1800)));
}

#[test]
fn rec_screen_auto_pace_follows_the_screen() {
    // Changing: full rate.  Still: waits grow to half a second, then a
    // change brings the full rate back at once.
    assert_eq!(auto_wait(500, true, None, 0), 33);
    let mut w = 33;
    let mut seen = Vec::new();
    for _ in 0..6 {
        w = auto_wait(w, false, None, 1);
        seen.push(w);
    }
    assert_eq!(seen, [66, 132, 264, 500, 500, 500]);
    assert_eq!(auto_wait(w, true, None, 1), 33);
}

#[test]
fn rec_screen_auto_never_runs_out_of_frames_before_the_set_end() {
    for total in [10_000u64, 300_000, 3_600_000] {
        let (mut t, mut frames, mut w) = (0u64, 0u32, 33u64);
        while t < total {
            frames += 1;
            w = auto_wait(w, true, Some(total - t), frames);
            t += w;
        }
        assert!(frames <= MAX_FRAMES, "{total}: {frames}");
    }
}
