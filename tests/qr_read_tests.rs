//! Host tests for `src/kernel/qr_read.rs` (2026-11-30).  Grids produced by
//! the zxing-cpp ENCODER (all four levels, versions 1..37) must decode to the
//! text they carry; frames drawn from our own encoder must be found and read
//! at any rotation and under module damage.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/barcode.rs"]
mod barcode;
#[allow(dead_code)]
#[path = "../src/kernel/qr_read.rs"]
mod qr_read;

fn fixtures() -> Vec<(String, usize, Vec<u8>, Vec<Vec<bool>>)> {
    let raw = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/qr_read/grids.txt"
    ))
    .unwrap();
    raw.lines()
        .map(|l| {
            let mut it = l.splitn(4, ' ');
            let lv = it.next().unwrap().to_string();
            let ver: usize = it.next().unwrap().parse().unwrap();
            let hex = it.next().unwrap();
            let text: Vec<u8> = (0..hex.len() / 2)
                .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
                .collect();
            let grid = it
                .next()
                .unwrap()
                .split('/')
                .map(|r| r.chars().map(|c| c == '1').collect())
                .collect();
            (lv, ver, text, grid)
        })
        .collect()
}

#[test]
fn zxing_grids_decode_for_every_level() {
    let fx = fixtures();
    let mut levels = std::collections::BTreeSet::new();
    for (lv, ver, text, g) in &fx {
        let got = qr_read::decode_grid(g.len(), &|x, y| g[y][x])
            .unwrap_or_else(|| panic!("level {lv} version {ver}: no decode"));
        assert_eq!(&got, text, "level {lv} version {ver}");
        levels.insert(lv.clone());
    }
    assert_eq!(levels.len(), 4, "fixtures must cover L, M, Q and H");
}

#[test]
fn damage_within_the_code_is_repaired_and_beyond_it_is_refused() {
    let fx = fixtures();
    let (lv, ver, text, g) = fx.iter().find(|f| f.1 >= 5).unwrap();
    let n = g.len();
    // A few flipped data modules: error correction repairs them.
    let flip = |pts: &[(usize, usize)]| {
        let mut h = g.clone();
        for &(x, y) in pts {
            h[y][x] = !h[y][x];
        }
        h
    };
    let h = flip(&[
        (n - 1, n - 1),
        (n - 2, n - 3),
        (n - 4, n - 6),
        (n - 1, n - 9),
    ]);
    assert_eq!(
        qr_read::decode_grid(n, &|x, y| h[y][x]).as_ref(),
        Some(text),
        "{lv} v{ver}"
    );
    // Wiping the whole lower-right quarter is past any level: never a wrong text.
    let mut w = g.clone();
    for y in n / 2..n {
        for x in n / 2..n {
            w[y][x] = (x * 7 + y * 3) % 5 < 2;
        }
    }
    if let Some(got) = qr_read::decode_grid(n, &|x, y| w[y][x]) {
        assert_eq!(&got, text, "a decode must be the real text or nothing");
    }
}

fn render(text: &[u8], scale: usize, pad: usize, rot: usize) -> (Vec<u8>, usize, usize) {
    let sym = barcode::encode(barcode::Format::Qr, text).unwrap();
    let n = sym.width;
    let side = n * scale + 2 * pad;
    let mut img = vec![230u8; side * side];
    for my in 0..n {
        for mx in 0..n {
            if !sym.get(mx, my) {
                continue;
            }
            for sy in 0..scale {
                for sx in 0..scale {
                    let (x, y) = (pad + mx * scale + sx, pad + my * scale + sy);
                    img[y * side + x] = 25;
                }
            }
        }
    }
    for _ in 0..rot {
        let mut r = vec![0u8; side * side];
        for y in 0..side {
            for x in 0..side {
                r[x * side + (side - 1 - y)] = img[y * side + x];
            }
        }
        img = r;
    }
    (img, side, side)
}

fn read(img: &[u8], w: usize, h: usize) -> Option<Vec<u8>> {
    qr_read::scan_frame(w, h, |y, row| {
        row.extend_from_slice(&img[y * w..(y + 1) * w])
    })
}

#[test]
fn frames_are_found_at_every_rotation_and_size() {
    for text in [
        &b"HELLO WORLD"[..],
        b"01234567",
        b"https://example.org/patient?id=12345",
        b"NexusAI OS \xe2\x80\x94 lab sample 7, caf\xc3\xa9",
        b"A longer payload so the symbol grows past version five and gains alignment patterns, which the sampler must place correctly.",
    ] {
        for scale in [3usize, 5] {
            for rot in 0..4 {
                let (img, w, h) = render(text, scale, 40, rot);
                assert_eq!(
                    read(&img, w, h).as_deref(),
                    Some(text),
                    "scale {scale} rot {rot} {:?}",
                    core::str::from_utf8(text)
                );
            }
        }
    }
}

#[test]
fn blank_and_noise_frames_read_nothing() {
    assert_eq!(read(&vec![200u8; 200 * 200], 200, 200), None);
    let noise: Vec<u8> = (0..200 * 200u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 24) as u8)
        .collect();
    assert_eq!(read(&noise, 200, 200), None);
}

#[test]
fn control_characters_never_come_back() {
    let sym_text = b"line one\nline two";
    let (img, w, h) = render(sym_text, 4, 30, 0);
    assert_eq!(read(&img, w, h), None);
}

#[test]
fn a_rotated_blurred_noisy_zxing_frame_reads() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/qr_read/");
    let meta = std::fs::read_to_string(format!("{dir}frame_rot20_blur.txt")).unwrap();
    let mut it = meta.trim_end().splitn(3, ' ');
    let w: usize = it.next().unwrap().parse().unwrap();
    let h: usize = it.next().unwrap().parse().unwrap();
    let text = it.next().unwrap();
    let hex: String = std::fs::read_to_string(format!("{dir}frame_rot20_blur.hex"))
        .unwrap()
        .split_whitespace()
        .collect();
    let img: Vec<u8> = (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
        .collect();
    assert_eq!(img.len(), w * h);
    assert_eq!(read(&img, w, h).as_deref(), Some(text.as_bytes()));
}

#[test]
fn a_newline_is_refused_but_the_same_text_without_it_reads() {
    let (img, w, h) = render(b"line one line two", 4, 30, 0);
    assert_eq!(read(&img, w, h).as_deref(), Some(&b"line one line two"[..]));
}

#[test]
fn a_checkerboard_frame_is_bounded_work_and_reads_nothing() {
    // Every row matches 1:1:3:1:1 somewhere; the locator must give up cheaply.
    let (w, h) = (640usize, 480usize);
    let mut img = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            let on = (x / 3 + y / 3) % 2 == 0 || (x / 9 + y / 9) % 3 == 0;
            img[y * w + x] = if on { 20 } else { 235 };
        }
    }
    let t = std::time::Instant::now();
    assert_eq!(read(&img, w, h), None);
    assert!(t.elapsed().as_secs() < 5, "took {:?}", t.elapsed());
}
