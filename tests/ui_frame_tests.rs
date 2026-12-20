//! Host tests for `src/kernel/ui_frame.rs` (2026-11-30): the camera widget's
//! frame store, fit and scale.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/ui_frame.rs"]
mod ui_frame;

#[allow(dead_code)]
#[path = "../src/kernel/ui_overlay.rs"]
mod ui_overlay;

use ui_frame::*;

fn rgb(w: usize, h: usize) -> Vec<u8> {
    (0..w * h)
        .flat_map(|i| [(i % 251) as u8, (i % 13) as u8 * 19, 7])
        .collect()
}

#[test]
fn sizes_channels_and_byte_counts_are_checked() {
    assert!(Frame::new(&rgb(4, 3), 4, 3, 3, 1).is_ok());
    assert!(Frame::new(&[9; 12], 4, 3, 1, 1).is_ok());
    assert_eq!(
        Frame::new(&rgb(4, 3), 4, 3, 1, 1),
        Err(FrameError::BadFrame)
    );
    assert_eq!(Frame::new(&[0; 11], 4, 3, 1, 1), Err(FrameError::BadFrame));
    assert_eq!(Frame::new(&[], 0, 3, 3, 1), Err(FrameError::BadFrame));
    assert_eq!(Frame::new(&[0; 12], 4, 3, 2, 1), Err(FrameError::BadFrame));
    // One pixel over the cap is refused without touching the data.
    let w = 1281;
    assert_eq!(Frame::new(&[], w, 800, 3, 1), Err(FrameError::BadFrame));
    assert_eq!(
        Frame::new(&[], usize::MAX, 2, 3, 1),
        Err(FrameError::BadFrame)
    );
}

#[test]
fn replace_bumps_the_serial_and_keeps_the_old_frame_on_error() {
    let mut f = Frame::new(&rgb(2, 2), 2, 2, 3, 5).unwrap();
    f.replace(&rgb(3, 2), 3, 2, 3).unwrap();
    assert_eq!((f.w, f.h, f.serial), (3, 2, 6));
    assert!(f.replace(&[0; 5], 3, 2, 3).is_err());
    assert_eq!((f.w, f.h, f.serial), (3, 2, 6));
}

#[test]
fn contain_keeps_aspect_and_centres() {
    // 4:3 into a wide box: height limits.
    let f = fit(640, 480, 800, 300, false).unwrap();
    assert_eq!((f.dst_w, f.dst_h, f.off_x, f.off_y), (400, 300, 200, 0));
    // 4:3 into a tall box: width limits.
    let f = fit(640, 480, 300, 600, false).unwrap();
    assert_eq!((f.dst_w, f.dst_h, f.off_x, f.off_y), (300, 225, 0, 187));
    // Cover fills.
    let f = fit(640, 480, 300, 600, true).unwrap();
    assert_eq!((f.dst_w, f.dst_h, f.off_x, f.off_y), (300, 600, 0, 0));
    assert_eq!(fit(0, 480, 10, 10, false), None);
    assert_eq!(fit(640, 480, 0, 10, false), None);
}

#[test]
fn scale_is_nearest_neighbour_and_mirror_flips() {
    // 2x1: red, blue.
    let f = Frame::new(&[255, 0, 0, 0, 0, 255], 2, 1, 3, 1).unwrap();
    let fit4 = Fit {
        dst_w: 4,
        dst_h: 2,
        off_x: 0,
        off_y: 0,
    };
    let px = to_argb(&f, fit4, false, false);
    assert_eq!(px.len(), 8);
    assert_eq!(&px[..4], &[0xFFFF0000, 0xFFFF0000, 0xFF0000FF, 0xFF0000FF]);
    assert_eq!(&px[4..], &px[..4]);
    let m = to_argb(&f, fit4, false, true);
    assert_eq!(&m[..4], &[0xFF0000FF, 0xFF0000FF, 0xFFFF0000, 0xFFFF0000]);
    // Gray expands to equal channels.
    let g = Frame::new(&[10, 200], 2, 1, 1, 1).unwrap();
    let px = to_argb(
        &g,
        Fit {
            dst_w: 2,
            dst_h: 1,
            off_x: 0,
            off_y: 0,
        },
        false,
        false,
    );
    assert_eq!(px, [0xFF0A0A0A, 0xFFC8C8C8]);
}

#[test]
fn cover_crops_the_centre_of_the_source() {
    // 4x1 source (r,g,b,w); cover into a 2x1... aspect 2:1 vs 4:1 => centre 2.
    let src = [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
    let f = Frame::new(&src, 4, 1, 3, 1).unwrap();
    let px = to_argb(
        &f,
        Fit {
            dst_w: 2,
            dst_h: 1,
            off_x: 0,
            off_y: 0,
        },
        true,
        false,
    );
    assert_eq!(px, [0xFF00FF00, 0xFF0000FF]);
}

#[test]
fn every_output_pixel_is_opaque_and_in_bounds_for_odd_sizes() {
    let f = Frame::new(&rgb(7, 5), 7, 5, 3, 1).unwrap();
    for (dw, dh) in [(1, 1), (3, 9), (50, 2), (13, 13)] {
        for cover in [false, true] {
            for mirror in [false, true] {
                let px = to_argb(
                    &f,
                    Fit {
                        dst_w: dw,
                        dst_h: dh,
                        off_x: 0,
                        off_y: 0,
                    },
                    cover,
                    mirror,
                );
                assert_eq!(px.len(), dw * dh);
                assert!(px.iter().all(|p| p >> 24 == 0xFF));
            }
        }
    }
}

// ── Live pictures and overlays (2026-12-18) ────────────────────────────────

/// A picture drawn in bands straight from the pixels equals `to_argb`.
#[test]
fn bands_of_any_height_give_the_same_picture() {
    let f = Frame::new(&rgb(31, 17), 31, 17, 3, 1).unwrap();
    for (dw, dh) in [(40, 23), (9, 5), (64, 64)] {
        for cover in [false, true] {
            for mirror in [false, true] {
                let fit = Fit {
                    dst_w: dw,
                    dst_h: dh,
                    off_x: 0,
                    off_y: 0,
                };
                let whole = to_argb(&f, fit, cover, mirror);
                let win = window(f.w, f.h, fit, cover);
                let mut cols = Vec::new();
                col_map(win, dw, mirror, &mut cols);
                for band in [1usize, 4, 7, 64] {
                    let mut got = vec![0u32; dw * dh];
                    let mut y = 0;
                    while y < dh {
                        let rows = band.min(dh - y);
                        scale_rows(
                            f.rgb(),
                            f.w,
                            win,
                            dh,
                            &cols,
                            y,
                            rows,
                            &mut got[y * dw..(y + rows) * dw],
                        );
                        y += rows;
                    }
                    assert_eq!(got, whole, "{dw}x{dh} cover={cover} band={band}");
                }
            }
        }
    }
}

/// A short buffer (a camera that changed size under the reader) is never
/// read past its end.
#[test]
fn scale_rows_stops_at_the_end_of_a_short_buffer() {
    let mut out = vec![7u32; 4 * 4];
    let mut cols = Vec::new();
    col_map((0, 0, 4, 4), 4, false, &mut cols);
    scale_rows(&[1; 4 * 2 * 3], 4, (0, 0, 4, 4), 4, &cols, 0, 4, &mut out);
    assert!(out[..8].iter().all(|p| *p == 0xFF01_0101));
    assert!(out[8..].iter().all(|p| *p == 7));
}

mod overlay {
    use super::ui_overlay::*;

    fn map(dw: usize, dh: usize) -> Map {
        Map {
            frame_w: 1000,
            frame_h: 1000,
            win: (0, 0, 1000, 1000),
            dst_w: dw,
            dst_h: dh,
            mirror: false,
        }
    }

    fn draw(src: &str, m: &Map, band: usize) -> Vec<u32> {
        let ov = parse(src).unwrap();
        let mut px = vec![0xFF10_2030u32; m.dst_w * m.dst_h];
        let mut y = 0;
        while y < m.dst_h {
            let rows = band.min(m.dst_h - y);
            paint(&ov, m, y, rows, &mut px[y * m.dst_w..(y + rows) * m.dst_w]);
            y += rows;
        }
        px
    }

    #[test]
    fn parses_every_shape_with_defaults() {
        let ov = parse(
            "rect 100 200 300 400\n\nfill 0 900 1000 100 #fff 25; line 0 0 1000 1000 #FF8800 5\n\
             text 10 20 #0cf 3  Left kidney,  12 mm ",
        )
        .unwrap();
        assert_eq!(
            ov.shapes,
            [
                Shape::Rect {
                    x: 100,
                    y: 200,
                    w: 300,
                    h: 400,
                    color: 0xFF00_FF00,
                    thick: 2
                },
                Shape::Fill {
                    x: 0,
                    y: 900,
                    w: 1000,
                    h: 100,
                    color: 0xFFFF_FFFF,
                    percent: 25
                },
                Shape::Line {
                    x1: 0,
                    y1: 0,
                    x2: 1000,
                    y2: 1000,
                    color: 0xFFFF_8800,
                    thick: 5
                },
                Shape::Text {
                    x: 10,
                    y: 20,
                    color: 0xFF00_CCFF,
                    size: 3,
                    text: "Left kidney,  12 mm".into()
                },
            ]
        );
        assert_eq!(parse("").unwrap().shapes, []);
        assert_eq!(parse(" \n ; ").unwrap().shapes, []);
    }

    #[test]
    fn refuses_what_it_does_not_describe() {
        for bad in [
            "circle 1 2 3 4",
            "rect 1 2 3",
            "rect 1 2 3 1001",
            "rect 1 2 3 -4",
            "rect 1 2 3 4 red",
            "rect 1 2 3 4 #12345",
            "rect 1 2 3 4 #fff 0",
            "rect 1 2 3 4 #fff 17",
            "rect 1 2 3 4 #fff 2 extra",
            "fill 1 2 3 4 #000 101",
            "line 1 2 3 4 5",
            "text 1 2 #fff 5 words",
            "text 1 2 #fff 2",
            "text 1 2 2 words",
            "rect",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        // Too long a text, too many shapes, too long a description.
        assert!(parse(&format!("text 0 0 #fff 1 {}", "a".repeat(MAX_TEXT))).is_ok());
        assert!(parse(&format!("text 0 0 #fff 1 {}", "a".repeat(MAX_TEXT + 1))).is_err());
        assert!(parse(&"rect 0 0 1 1\n".repeat(MAX_SHAPES)).is_ok());
        assert!(parse(&"rect 0 0 1 1\n".repeat(MAX_SHAPES + 1)).is_err());
        assert!(parse(&" ".repeat(MAX_SRC + 1)).is_err());
        // One bad line refuses the whole description.
        assert!(parse("rect 0 0 10 10\nbogus").is_err());
    }

    #[test]
    fn outline_and_fill_land_on_the_right_pixels() {
        let m = map(100, 50);
        let px = draw("rect 100 200 300 400 #ff0000 2", &m, 50);
        let at = |x: usize, y: usize| px[y * 100 + x];
        // Box = x 10..40, y 10..30; two pixels thick, inside it.
        for (x, y) in [(10, 10), (39, 29), (11, 20), (38, 20), (25, 11), (25, 28)] {
            assert_eq!(at(x, y), 0xFFFF_0000, "({x},{y})");
        }
        for (x, y) in [(9, 10), (40, 20), (25, 9), (25, 30), (12, 12), (25, 20)] {
            assert_eq!(at(x, y), 0xFF10_2030, "({x},{y})");
        }
        // Half black over (0x10, 0x20, 0x30) halves every channel.
        let px = draw("fill 0 0 1000 1000 #000 50", &m, 50);
        assert!(px.iter().all(|p| *p == 0xFF08_1018));
        let px = draw("fill 0 0 500 1000 #fff 100", &m, 50);
        assert_eq!(px[49], 0xFFFF_FFFF);
        assert_eq!(px[50], 0xFF10_2030);
        // 0 percent changes nothing.
        assert!(draw("fill 0 0 1000 1000 #fff 0", &m, 50)
            .iter()
            .all(|p| *p == 0xFF10_2030));
    }

    #[test]
    fn lines_are_connected_and_as_thick_as_asked() {
        let m = map(100, 100);
        let on = |px: &[u32], x: usize, y: usize| px[y * 100 + x] != 0xFF10_2030;
        // Horizontal, 1 and 4 pixels.
        for t in 1..=6usize {
            let px = draw(&format!("line 100 500 900 500 #fff {t}"), &m, 100);
            let rows = (0..100).filter(|y| on(&px, 50, *y)).count();
            assert_eq!(rows, t, "horizontal thickness {t}");
            let cols = (0..100).filter(|x| on(&px, *x, 50)).count();
            assert!((81..=81 + t).contains(&cols), "length {cols} at {t}");
        }
        // Vertical.
        for t in 1..=6usize {
            let px = draw(&format!("line 500 100 500 900 #fff {t}"), &m, 100);
            assert_eq!((0..100).filter(|x| on(&px, *x, 50)).count(), t);
        }
        // A shallow and a steep diagonal: every row / column between the
        // ends has a pixel (no gaps), whichever end comes first.
        for src in [
            "line 0 100 990 300 #fff 1",
            "line 990 300 0 100 #fff 1",
            "line 100 0 300 990 #fff 1",
            "line 990 100 0 300 #fff 1",
        ] {
            let px = draw(src, &m, 100);
            let steep = src.contains("line 100 0");
            if steep {
                for y in 0..=99 {
                    assert!((0..100).any(|x| on(&px, x, y)), "{src} row {y}");
                }
            } else {
                for x in 0..=99 {
                    assert!((0..100).any(|y| on(&px, x, y)), "{src} col {x}");
                }
            }
            // A thin line stays thin: a few thousand pixels would be a bug.
            assert!(
                px.iter().filter(|p| **p != 0xFF10_2030).count() < 260,
                "{src}"
            );
        }
    }

    /// `rows` names every row `paint` changes (the direct screen path
    /// cleans the cache for those rows only).
    #[test]
    fn rows_cover_everything_paint_changes() {
        let m = map(120, 90);
        for src in [
            "rect 100 100 300 200 #0f0 16",
            "fill 0 600 1000 100 #000 50",
            "line 0 0 1000 1000 #fff 3",
            "line 900 950 100 20 #fff 16;rect 500 500 10 10 #f00 1",
            "rect 0 0 500 300 #0f0 4;fill 900 900 100 100 #00f 100",
        ] {
            let ov = parse(src).unwrap();
            let px = draw(src, &m, 90);
            let (a, b) = rows(&ov, &m).expect(src);
            for (y, row) in px.chunks(120).enumerate() {
                if y < a || y >= b {
                    assert!(
                        row.iter().all(|&p| p == 0xFF10_2030),
                        "{src}: row {y} outside {a}..{b}"
                    );
                }
            }
        }
        assert_eq!(rows(&parse("text 10 10 #fff 2 hi").unwrap(), &m), None);
    }

    #[test]
    fn boxes_cover_everything_paint_changes() {
        let m = map(120, 90);
        for src in [
            "rect 100 100 300 200 #0f0 16",
            "fill 0 600 1000 100 #000 50",
            "line 333 0 333 1000 #fff 1;line 0 667 1000 667 #fff 1",
            "line 900 950 100 20 #fff 16;rect 500 500 10 10 #f00 1",
            "rect 0 0 500 300 #0f0 4;fill 900 900 100 100 #00f 100",
        ] {
            let ov = parse(src).unwrap();
            let px = draw(src, &m, 90);
            let mut bx = Vec::new();
            boxes(&ov, &m, &mut bx);
            for (i, &p) in px.iter().enumerate() {
                let (x, y) = (i % 120, i / 120);
                if p != 0xFF10_2030 {
                    assert!(
                        bx.iter()
                            .any(|b| x >= b.0 && x < b.1 && y >= b.2 && y < b.3),
                        "{src}: pixel {x},{y} outside every box"
                    );
                }
            }
        }
        // A grid's boxes are strips, not the picture.
        let mut bx = Vec::new();
        let m4k = map(3840, 2160);
        boxes(&parse("line 333 0 333 1000 #fff 1").unwrap(), &m4k, &mut bx);
        assert!(bx[0].1 - bx[0].0 < 64, "{bx:?}");
    }

    #[test]
    fn a_layer_blended_over_the_picture_is_the_painted_picture() {
        let m = map(120, 90);
        let bg = 0xFF10_2030u32;
        for src in [
            "rect 100 100 300 200 #0f0 16",
            "fill 0 600 1000 100 #000 50",
            "fill 100 100 500 500 #0f0 40;fill 300 300 500 500 #f00 60",
            "fill 0 0 1000 1000 #fff 55;line 0 0 1000 1000 #00f 4;fill 200 200 300 300 #000 30",
        ] {
            let ov = parse(src).unwrap();
            let direct = draw(src, &m, 90);
            let mut layer = vec![0u32; 120 * 90];
            paint_layer(&ov, &m, 0, 90, &mut layer);
            for (i, (&l, &d)) in layer.iter().zip(&direct).enumerate() {
                let a = l >> 24;
                for sh in [16, 8, 0] {
                    // The plane's blend: straight alpha over the picture.
                    let (c, b) = (l >> sh & 0xFF, bg >> sh & 0xFF);
                    let got = (c * a + b * (255 - a) + 127) / 255;
                    let want = d >> sh & 0xFF;
                    assert!(
                        got.abs_diff(want) <= 3,
                        "{src}: pixel {i} shift {sh}: {got} vs {want}"
                    );
                }
            }
            // Where the picture is untouched the layer is transparent.
            assert!(layer
                .iter()
                .zip(&direct)
                .all(|(&l, &d)| l >> 24 != 0 || d == bg));
        }
    }

    #[test]
    fn any_band_split_gives_the_same_pixels() {
        let m = map(120, 67);
        let src = "fill 100 100 500 500 #0f0 40\nrect 50 50 900 900 #f00 3\n\
                   line 0 0 1000 1000 #00f 4\nline 1000 0 0 700 #ff0 1\nline 0 500 1000 510 #fff 2";
        let whole = draw(src, &m, 67);
        for band in [1, 2, 5, 32] {
            assert_eq!(draw(src, &m, band), whole, "band {band}");
        }
    }

    #[test]
    fn cover_cuts_and_mirror_flips_with_the_picture() {
        // A 2000x1000 frame shown as its centre 1000x1000 on 100x100.
        let mut m = Map {
            frame_w: 2000,
            frame_h: 1000,
            win: (500, 0, 1000, 1000),
            dst_w: 100,
            dst_h: 100,
            mirror: false,
        };
        // Left quarter of the frame is outside the shown part.
        assert!(draw("fill 0 0 250 1000 #fff 100", &m, 100)
            .iter()
            .all(|p| *p == 0xFF10_2030));
        // 250..500 thousandths = the left half of what is shown.
        let px = draw("fill 250 0 250 1000 #fff 100", &m, 100);
        assert_eq!(
            (px[0], px[49], px[50]),
            (0xFFFF_FFFF, 0xFFFF_FFFF, 0xFF10_2030)
        );
        assert_eq!(m.point(500, 500), (50, 50));
        m.mirror = true;
        let px = draw("fill 250 0 250 1000 #fff 100", &m, 100);
        assert_eq!(
            (px[49], px[50], px[99]),
            (0xFF10_2030, 0xFFFF_FFFF, 0xFFFF_FFFF)
        );
        assert_eq!(m.point(250, 0), (99, 0));
        // Shapes far outside never write out of the band.
        let px = draw(
            "line 0 0 1000 1000 #fff 16\nrect 0 0 1000 1000 #fff 16",
            &m,
            3,
        );
        assert_eq!(px.len(), 100 * 100);
    }
}
