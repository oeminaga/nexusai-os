//! Host tests for `src/kernel/barcode_scan.rs` (2026-11-30): every symbol the
//! encoder writes is rendered into a frame and must read back identically.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/barcode.rs"]
mod barcode;
#[allow(dead_code)]
#[path = "../src/kernel/barcode_scan.rs"]
mod barcode_scan;
#[allow(dead_code)]
#[path = "../src/kernel/qr_read.rs"]
mod qr_read;

use barcode::{encode, Format};
use barcode_scan::{scan_gray, scan_rgb, ScanError};

/// Render a linear symbol: `scale` px per module, quiet zone, `h` rows tall.
fn render(fmt: Format, data: &str, scale: usize, w: usize, h: usize) -> Vec<u8> {
    let sym = encode(fmt, data.as_bytes()).unwrap();
    let mut img = vec![235u8; w * h];
    let x0 = (w - sym.width * scale) / 2;
    for y in h / 4..h - h / 4 {
        for m in 0..sym.width {
            if sym.get(m, 0) {
                for s in 0..scale {
                    img[y * w + x0 + m * scale + s] = 20;
                }
            }
        }
    }
    img
}

const CASES: &[(Format, &str)] = &[
    (Format::Code128, "PJJ123C"),
    (Format::Code128, "12345678"),
    (Format::Code128, "SPEC-0042-77"),
    (Format::Code128, "LOT 2026110312345"),
    (Format::Code128, "1234567"),
    (Format::Code128, "Hello, World!"),
    (Format::Ean13, "5901234123457"),
    (Format::Ean13, "4006381333931"),
    (Format::UpcA, "036000291452"),
    (Format::UpcA, "012345678905"),
];

fn expect(fmt: Format, data: &str) -> Vec<u8> {
    // EAN/UPC read back as the full number with check digit.
    encode(fmt, data.as_bytes())
        .map(|s| s.text.into_bytes())
        .unwrap()
}

#[test]
fn round_trips_at_several_scales() {
    for &(fmt, data) in CASES {
        for scale in [2usize, 3, 5] {
            let w = 1400;
            let img = render(fmt, data, scale, w, 120);
            let got = scan_gray(&img, w, 120).unwrap().unwrap_or_else(|| {
                panic!("{fmt:?} {data} scale {scale}: nothing read");
            });
            assert_eq!(got.format, fmt, "{data}");
            assert_eq!(got.text, expect(fmt, data), "{data} scale {scale}");
        }
    }
}

#[test]
fn reads_upside_down_and_rgb_and_a_gradient() {
    let (w, h) = (640, 100);
    for &(fmt, data) in CASES {
        let mut img = render(fmt, data, 3, w, h);
        let want = expect(fmt, data);
        // 180 degrees.
        let rot: Vec<u8> = img.iter().rev().copied().collect();
        assert_eq!(
            scan_gray(&rot, w, h).unwrap().unwrap().text,
            want,
            "rot {data}"
        );
        // Lighting gradient: the right end 40% darker.
        for y in 0..h {
            for x in 0..w {
                let p = &mut img[y * w + x];
                *p = (u32::from(*p) * (100 - 40 * x as u32 / w as u32) / 100) as u8;
            }
        }
        assert_eq!(
            scan_gray(&img, w, h).unwrap().unwrap().text,
            want,
            "grad {data}"
        );
        let rgb: Vec<u8> = img.iter().flat_map(|&v| [v, v, v]).collect();
        assert_eq!(
            scan_rgb(&rgb, w, h).unwrap().unwrap().text,
            want,
            "rgb {data}"
        );
    }
}

#[test]
fn a_damaged_or_empty_frame_is_a_miss_never_a_wrong_read() {
    let (w, h) = (700, 120);
    assert_eq!(scan_gray(&vec![200u8; w * h], w, h).unwrap(), None);
    for &(fmt, data) in CASES {
        let mut img = render(fmt, data, 3, w, h);
        // Smear a band across every row through the middle of the symbol.
        for y in 0..h {
            for x in 330..345 {
                img[y * w + x] = 20;
            }
        }
        if let Some(got) = scan_gray(&img, w, h).unwrap() {
            assert_eq!(got.text, expect(fmt, data), "wrong read of {data}");
        }
    }
}

#[test]
fn bad_frames_are_refused() {
    assert_eq!(scan_gray(&[0; 10], 0, 5), Err(ScanError::BadFrame));
    assert_eq!(scan_gray(&[0; 10], 4, 5), Err(ScanError::BadFrame));
    assert_eq!(scan_rgb(&[0; 10], 2, 2), Err(ScanError::BadFrame));
}

#[test]
fn control_characters_in_a_label_are_a_miss() {
    // Code 128 set A encodes TAB/LF; the encoder cannot write them, so build
    // the module row by hand: START A, TAB(73), 'A'(33), check, STOP.
    let vals = [103u32, 73, 33];
    let chk = (103 + 73 + 2 * 33) % 103;
    let mut seq: Vec<u32> = vals.to_vec();
    seq.push(chk);
    let mut bits: Vec<bool> = Vec::new();
    let mut dark = true;
    let mut push = |pat: &[u8], bits: &mut Vec<bool>| {
        for &w in pat {
            for _ in 0..(w - b'0') {
                bits.push(dark);
            }
            dark = !dark;
        }
    };
    for v in seq {
        push(barcode::code128_pattern(v as usize).unwrap(), &mut bits);
    }
    push(b"2331112", &mut bits);
    let (w, h, scale) = (600usize, 60usize, 3usize);
    let mut img = vec![235u8; w * h];
    for y in 0..h {
        for (m, &d) in bits.iter().enumerate() {
            if d {
                for s in 0..scale {
                    img[y * w + 40 + m * scale + s] = 20;
                }
            }
        }
    }
    assert_eq!(scan_gray(&img, w, h).unwrap(), None);
}

#[test]
fn a_qr_code_in_a_frame_reads_through_the_same_entry_point() {
    let sym = encode(Format::Qr, b"CHECK-IN 0042").unwrap();
    let (scale, pad) = (4usize, 30usize);
    let side = sym.width * scale + 2 * pad;
    let mut img = vec![230u8; side * side];
    for my in 0..sym.width {
        for mx in 0..sym.width {
            if sym.get(mx, my) {
                for sy in 0..scale {
                    for sx in 0..scale {
                        img[(pad + my * scale + sy) * side + pad + mx * scale + sx] = 25;
                    }
                }
            }
        }
    }
    let got = scan_gray(&img, side, side).unwrap().unwrap();
    assert_eq!(
        (got.format, got.text.as_slice()),
        (Format::Qr, &b"CHECK-IN 0042"[..])
    );
    let rgb: Vec<u8> = img.iter().flat_map(|&v| [v, v, v]).collect();
    assert_eq!(
        scan_rgb(&rgb, side, side).unwrap().unwrap().text,
        b"CHECK-IN 0042"
    );
}
