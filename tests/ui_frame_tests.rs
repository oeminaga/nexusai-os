//! Host tests for `src/kernel/ui_frame.rs` (2026-11-30): the camera widget's
//! frame store, fit and scale.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/ui_frame.rs"]
mod ui_frame;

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
