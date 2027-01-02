//! Host tests for the detection frame-slot state machine (2026-12-09):
//! `src/kernel/det_pipeline.rs`.

#[allow(dead_code)]
#[path = "../src/kernel/det_pipeline.rs"]
mod det_pipeline;

#[allow(dead_code)]
#[path = "../src/kernel/det_tiles.rs"]
mod det_tiles;

#[allow(dead_code)]
#[path = "../src/kernel/det_decode.rs"]
mod det_decode;

#[allow(dead_code)]
#[path = "../src/kernel/det_seg.rs"]
mod det_seg;

#[allow(dead_code)]
#[path = "../src/kernel/det_caption.rs"]
mod det_caption;

// The detection log's rows and pace (its tests are inline).
#[allow(dead_code)]
#[path = "../src/kernel/det_log.rs"]
mod det_log;

// The arguments of `detect on` (its tests are inline).
#[allow(dead_code)]
#[path = "../src/kernel/det_args.rs"]
mod det_args;

use det_decode::{decode_yolo, letterbox, nms};
#[allow(unused_imports)]
use det_pipeline::capture_stamp;
use det_pipeline::*;
use det_tiles::{grid, Rect, Scheduler};

#[test]
fn capture_never_blocks_when_detector_stalls() {
    let mut s = Slots::<3>::new();
    for q in 1..=300u64 {
        let w = s.on_capture(q).expect("never blocks");
        s.capture_done(w, q);
    }
    assert_eq!(s.stats.captured, 300);
    assert_eq!(s.stats.dropped, 299);
}

#[test]
fn detect_takes_newest() {
    let mut s = Slots::<3>::new();
    for q in 1..=5u64 {
        let w = s.on_capture(q).unwrap();
        s.capture_done(w, q);
    }
    let (_, q) = s.take_for_detect().unwrap();
    assert_eq!(q, 5);
    assert_eq!(s.stats.dropped, 4);
}

#[test]
fn slot_in_detect_not_overwritten() {
    let mut s = Slots::<3>::new();
    let w = s.on_capture(1).unwrap();
    s.capture_done(w, 1);
    let (busy, _) = s.take_for_detect().unwrap();
    for q in 2..=50u64 {
        let w = s.on_capture(q).unwrap();
        assert_ne!(w, busy);
        s.capture_done(w, q);
    }
    assert!(s.take_for_detect().is_none(), "one detection at a time");
    s.detect_done(busy);
    assert_eq!(s.stats.detected, 1);
    assert_eq!(s.take_for_detect().unwrap().1, 50);
}

#[test]
fn stale_done_ignored_and_detections_fixed_size() {
    let mut s = Slots::<3>::new();
    s.detect_done(0);
    s.detect_done(99);
    assert_eq!(s.stats.detected, 0);
    let mut d = Detections::empty(7, 1);
    for i in 0..MAX_BOXES {
        assert!(d.push(Box {
            x: i as u16,
            ..Default::default()
        }));
    }
    assert!(!d.push(Box::default()));
    assert_eq!((d.seq, d.as_slice().len()), (7, MAX_BOXES));
}

#[test]
fn writing_slot_never_detected() {
    let mut s = Slots::<3>::new();
    let w0 = s.on_capture(1).unwrap();
    assert!(s.take_for_detect().is_none(), "Writing is not Ready");
    s.capture_done(w0, 1);
    let w1 = s.on_capture(2).unwrap();
    let (slot, q) = s.take_for_detect().unwrap();
    assert_eq!((slot, q), (w0, 1), "older Ready, never the Writing slot");
    assert_ne!(w1, slot);
    // Writing + Ready + Detecting all occupied: next capture still works.
    s.capture_done(w1, 2);
    let w2 = s.on_capture(3).unwrap();
    assert!(w2 != slot && w2 != w1);
}

#[test]
fn stale_capture_done_ignored() {
    let mut s = Slots::<3>::new();
    let w1 = s.on_capture(1).unwrap();
    // Frame 1's completion never came; frame 2 reclaims the Writing slot and
    // may be handed the very same slot index.
    let w2 = s.on_capture(2).unwrap();
    assert_eq!(s.stats.dropped, 1);
    // The late completion of frame 1 must not promote frame 2's slot.
    s.capture_done(w1, 1);
    if w1 == w2 {
        assert!(
            s.take_for_detect().is_none(),
            "stale done promoted a re-issued slot"
        );
    }
    s.capture_done(w2, 2);
    assert_eq!(s.take_for_detect().unwrap(), (w2, 2));
}

fn covered(w: u32, h: u32, g: &det_tiles::TileGrid) -> bool {
    // Every pixel column/row sample on a coarse lattice plus the edges.
    let xs = [0, 1, w / 3, w / 2, w - 2, w - 1];
    let ys = [0, 1, h / 3, h / 2, h - 2, h - 1];
    xs.iter().all(|&x| {
        ys.iter().all(|&y| {
            g.tiles()
                .iter()
                .any(|r| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
        })
    })
}

#[test]
fn grid_1080p_640_64() {
    let g = grid(1920, 1080, 640, 64).unwrap();
    assert_eq!(g.len(), 8);
    assert!(covered(1920, 1080, &g));
    assert!(g
        .tiles()
        .iter()
        .all(|r| r.x + r.w <= 1920 && r.y + r.h <= 1080));
}

#[test]
fn grid_4k_640_64() {
    let g = grid(3840, 2160, 640, 64).unwrap();
    assert_eq!(g.len(), 28);
    assert!(covered(3840, 2160, &g));
    assert!(g
        .tiles()
        .iter()
        .all(|r| r.x + r.w <= 3840 && r.y + r.h <= 2160));
}

#[test]
fn tile_larger_than_frame_is_one_clipped_tile() {
    let g = grid(320, 240, 640, 64).unwrap();
    assert_eq!(
        g.tiles(),
        &[det_tiles::Rect {
            x: 0,
            y: 0,
            w: 320,
            h: 240
        }]
    );
}

#[test]
fn round_robin_covers_all_in_sweep() {
    let g = grid(3840, 2160, 640, 64).unwrap();
    let mut s = Scheduler::new(g.len());
    assert_eq!(s.sweep_frames(5, 0), 6);
    let mut seen = [false; 28];
    for _ in 0..6 {
        let (n, idx) = s.next(5, &[]);
        assert_eq!(n, 5);
        for &i in &idx[..n] {
            seen[i as usize] = true;
        }
    }
    assert!(seen.iter().all(|&b| b));
}

#[test]
fn hot_tile_every_frame() {
    let mut s = Scheduler::new(28);
    let mut hot = [false; 28];
    hot[17] = true;
    for _ in 0..40 {
        let (n, idx) = s.next(5, &hot);
        assert_eq!(n, 5);
        assert_eq!(idx[0], 17);
        assert_eq!(idx[1..n].iter().filter(|&&i| i == 17).count(), 0);
    }
}

#[test]
fn all_hot_still_sweeps() {
    let mut s = Scheduler::new(8);
    let hot = [true; 8];
    let mut seen = [false; 8];
    for _ in 0..16 {
        let (n, idx) = s.next(3, &hot);
        for &i in &idx[..n] {
            seen[i as usize] = true;
        }
    }
    assert!(seen.iter().all(|&b| b));
}

#[test]
fn regrid_on_resolution_change() {
    let mut s = Scheduler::new(grid(1920, 1080, 640, 64).unwrap().len());
    s.next(5, &[]);
    let g = grid(3840, 2160, 640, 64).unwrap();
    s.reset(g.len());
    for _ in 0..12 {
        let (n, idx) = s.next(5, &[]);
        assert!(idx[..n].iter().all(|&i| (i as usize) < g.len()));
    }
}

#[test]
fn grid_refuses_over_capacity() {
    assert!(grid(3840, 2160, 160, 16).is_none());
    assert!(grid(0, 100, 64, 8).is_none());
    assert!(grid(100, 100, 0, 0).is_none());
}

#[test]
fn grid_never_has_gaps() {
    for (w, h) in [(1920u32, 1080u32), (3840, 2160)] {
        let g = grid(w, h, 640, 64).unwrap();
        let hit = |x: u32, y: u32| {
            g.tiles()
                .iter()
                .any(|r| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
        };
        for y in (0..h).step_by(16).chain([h - 1]) {
            for x in (0..w).step_by(16).chain([w - 1]) {
                assert!(hit(x, y), "gap at {x},{y} in {w}x{h}");
            }
        }
    }
}

#[test]
fn sweep_frames_reports_worst_case_with_hot_cap() {
    let s = Scheduler::new(28);
    assert_eq!(s.sweep_frames(5, 0), 6);
    assert_eq!(s.sweep_frames(5, 2), 10); // 3 slots
    assert_eq!(s.sweep_frames(5, 9), 28); // capped at k-1 hot -> 1 slot
    assert_eq!(s.sweep_frames(1, 3), 28);
    // matches reality: all-hot, every tile still seen within the report
    let mut s = Scheduler::new(28);
    let hot = [true; 28];
    let mut seen = [false; 28];
    for _ in 0..s.sweep_frames(5, 28) {
        let (n, idx) = s.next(5, &hot);
        for &i in &idx[..n] {
            seen[i as usize] = true;
        }
    }
    assert!(seen.iter().all(|&b| b));
}

#[test]
fn sweep_frames_small_grid_k_over_n() {
    let mut s = Scheduler::new(3);
    // k clamps to 3, hot cap 2 -> one sweep slot -> 3 frames.
    assert_eq!(s.sweep_frames(5, 3), 3);
    let hot = [true; 3];
    let mut seen = [false; 3];
    for _ in 0..s.sweep_frames(5, 3) {
        let (n, idx) = s.next(5, &hot);
        for &i in &idx[..n] {
            seen[i as usize] = true;
        }
    }
    assert!(seen.iter().all(|&b| b));
}

// ---- det_decode -----------------------------------------------------------

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/det/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn fixture_out(name: &str) -> Vec<f32> {
    fixture(name)
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

fn run_case(name: &str, origin: Rect) {
    let out = fixture_out(&format!("{name}_out.bin"));
    let lb = letterbox(origin, 64, 64);
    let mut d = Detections::empty(1, 0);
    decode_yolo(&out, 3, 64, &lb, origin, 0.5, 0.45, &mut d);
    nms(&mut d, 0.45);
    let want: Vec<Vec<i32>> = String::from_utf8(fixture(&format!("{name}_boxes.txt")))
        .unwrap()
        .lines()
        .map(|l| l.split_whitespace().map(|v| v.parse().unwrap()).collect())
        .collect();
    assert_eq!(d.n, want.len(), "{name}: box count");
    for (b, w) in d.as_slice().iter().zip(&want) {
        let got = [
            b.x as i32,
            b.y as i32,
            b.w as i32,
            b.h as i32,
            b.class as i32,
            b.score_x1000 as i32,
        ];
        for k in 0..4 {
            assert!(
                got[k] == w[k],
                "{name}: {got:?} vs {w:?} all={:?}",
                d.as_slice()
            );
        }
        assert_eq!(got[4], w[4], "{name}: class");
        assert!((got[5] - w[5]).abs() <= 1, "{name}: score");
    }
}

#[test]
fn decode_matches_onnxruntime() {
    run_case(
        "img0",
        Rect {
            x: 0,
            y: 0,
            w: 64,
            h: 64,
        },
    );
    run_case(
        "img1",
        Rect {
            x: 200,
            y: 100,
            w: 128,
            h: 128,
        },
    );
}

fn one_box_out(cx: f32, cy: f32, w: f32, h: f32, score: f32) -> Vec<f32> {
    vec![cx, cy, w, h, score]
}

#[test]
fn letterbox_416_maps_back() {
    let tile = Rect {
        x: 1000,
        y: 500,
        w: 416,
        h: 416,
    };
    let lb = letterbox(tile, 416, 416);
    assert_eq!((lb.scale_x1000, lb.pad_x, lb.pad_y), (1000, 0, 0));
    let mut d = Detections::empty(1, 0);
    decode_yolo(
        &one_box_out(208.0, 208.0, 20.0, 20.0, 0.9),
        1,
        1,
        &lb,
        tile,
        0.3,
        0.45,
        &mut d,
    );
    let b = d.as_slice()[0];
    assert_eq!((b.x + b.w / 2, b.y + b.h / 2), (1000 + 208, 500 + 208));
    // Smaller tile: padded, never stretched, centred.
    let small = Rect {
        x: 0,
        y: 0,
        w: 200,
        h: 100,
    };
    let lb = letterbox(small, 416, 416);
    assert_eq!((lb.scale_x1000, lb.pad_x, lb.pad_y), (1000, 108, 158));
    let big = letterbox(
        Rect {
            x: 0,
            y: 0,
            w: 832,
            h: 416,
        },
        416,
        416,
    );
    assert_eq!((big.scale_x1000, big.pad_x, big.pad_y), (500, 0, 104));
}

#[test]
fn seam_box_merged_once() {
    // Same object (frame x 90..110) seen by two overlapping tiles.
    let mut d = Detections::empty(1, 0);
    for ox in [0u32, 64] {
        let tile = Rect {
            x: ox,
            y: 0,
            w: 128,
            h: 128,
        };
        let lb = letterbox(tile, 128, 128);
        let cx = 100.0 - ox as f32;
        decode_yolo(
            &one_box_out(cx, 30.0, 20.0, 20.0, 0.8),
            1,
            1,
            &lb,
            tile,
            0.3,
            0.45,
            &mut d,
        );
    }
    // Greedy NMS at insert already folded the duplicate.
    assert_eq!(d.n, 1);
    nms(&mut d, 0.45);
    assert_eq!(d.n, 1);
}

#[test]
fn nms_is_class_wise() {
    let mut d = Detections::empty(1, 0);
    for class in [0u16, 1] {
        d.push(Box {
            x: 10,
            y: 10,
            w: 20,
            h: 20,
            class,
            score_x1000: 900,
        });
    }
    nms(&mut d, 0.45);
    assert_eq!(d.n, 2);
}

#[test]
fn cap_at_100() {
    let tile = Rect {
        x: 0,
        y: 0,
        w: 640,
        h: 640,
    };
    let lb = letterbox(tile, 640, 640);
    let anchors = 250;
    let mut out = vec![0.0f32; 5 * anchors];
    for a in 0..anchors {
        out[a] = 5.0 + (a % 120) as f32 * 5.0;
        out[anchors + a] = 5.0 + (a / 120) as f32 * 300.0;
        out[2 * anchors + a] = 4.0;
        out[3 * anchors + a] = 4.0;
        out[4 * anchors + a] = 0.5 + a as f32 / 1000.0;
    }
    let mut d = Detections::empty(1, 0);
    decode_yolo(&out, 1, anchors, &lb, tile, 0.3, 0.45, &mut d);
    assert_eq!(d.n, 100);
    // The strongest (a = 249 -> 0.749) survives the cap.
    assert!(d.as_slice().iter().any(|b| b.score_x1000 == 749));
    nms(&mut d, 0.45);
    assert!(d.n <= 100);
}

#[test]
fn dense_duplicates_never_evict_distinct() {
    // 60 distinct 6x6 objects, each wholly inside two of three 128-wide
    // tiles (x 0, 64, 128): 120 detections for a 100-slot sink.
    let mut objs = Vec::new();
    for j in 0..5u32 {
        for i in 0..6u32 {
            objs.push((66 + 10 * i, 4 + 22 * j));
            objs.push((130 + 10 * i, 4 + 22 * j));
        }
    }
    assert_eq!(objs.len(), 60);
    let mut d = Detections::empty(1, 0);
    for (t, ox) in [0u32, 64, 128].into_iter().enumerate() {
        let here: Vec<&(u32, u32)> = objs
            .iter()
            .filter(|(x, _)| *x >= ox && x + 6 <= ox + 128)
            .collect();
        let n = here.len();
        let mut out = vec![0.0f32; 5 * n];
        for (a, (x, y)) in here.iter().enumerate() {
            out[a] = (x - ox) as f32 + 3.0;
            out[n + a] = *y as f32 + 3.0;
            out[2 * n + a] = 6.0;
            out[3 * n + a] = 6.0;
            out[4 * n + a] = 0.6 + 0.1 * t as f32 + (a % 7) as f32 * 0.01;
        }
        let tile = Rect {
            x: ox,
            y: 0,
            w: 128,
            h: 128,
        };
        let lb = letterbox(tile, 128, 128);
        decode_yolo(&out, 1, n, &lb, tile, 0.3, 0.45, &mut d);
    }
    nms(&mut d, 0.45);
    assert_eq!(d.n, 60);
    for (x, y) in &objs {
        assert!(d
            .as_slice()
            .iter()
            .any(|b| b.x as u32 == *x && b.y as u32 == *y));
    }
}

#[test]
fn capture_without_done_is_reclaimed_and_dropped() {
    let mut s = Slots::<3>::new();
    let _ = s.on_capture(1).unwrap();
    let w = s.on_capture(2).unwrap();
    assert_eq!(s.stats.dropped, 1, "lost frame 1 counted dropped");
    s.capture_done(w, 2);
    assert_eq!(s.take_for_detect().unwrap().1, 2);
}

#[test]
fn failed_detection_frees_slot_counts_failed() {
    let mut s = Slots::<3>::new();
    let w = s.on_capture(1).unwrap();
    s.capture_done(w, 1);
    let (slot, _) = s.take_for_detect().unwrap();
    s.detect_failed(slot);
    assert_eq!((s.stats.failed, s.stats.detected), (1, 0));
    s.detect_failed(slot); // not Detecting any more: ignored
    assert_eq!(s.stats.failed, 1);
    let w = s.on_capture(2).unwrap();
    s.capture_done(w, 2);
    assert!(s.take_for_detect().is_some(), "slot usable again");
}

#[test]
fn pad_cleared_after_tile_then_coarse() {
    use det_decode::{clear_pad, scaled_size};
    let (iw, ih, bpp) = (64u32, 64u32, 4usize);
    let mut buf = vec![0u8; (iw * ih) as usize * bpp];
    // A full 640x640 tile fills the whole input (no pad): simulate the
    // scaler writing every pixel.
    let tile = Rect {
        x: 0,
        y: 0,
        w: 640,
        h: 640,
    };
    let lb = letterbox(tile, iw, ih);
    let (sw, sh) = scaled_size(tile, &lb, iw, ih);
    assert_eq!((sw, sh, lb.pad_x, lb.pad_y), (64, 64, 0, 0));
    clear_pad(&mut buf, iw, ih, bpp, &lb, sw, sh);
    buf.fill(0xAB);
    // Then the coarse 1920x1080 pass: letterboxed with bars top and bottom.
    let frame = Rect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1080,
    };
    let lb = letterbox(frame, iw, ih);
    let (sw, sh) = scaled_size(frame, &lb, iw, ih);
    assert!(lb.pad_y > 0);
    clear_pad(&mut buf, iw, ih, bpp, &lb, sw, sh);
    for y in 0..ih {
        for x in 0..iw {
            let inside = x >= lb.pad_x && x < lb.pad_x + sw && y >= lb.pad_y && y < lb.pad_y + sh;
            let i = ((y * iw + x) as usize) * bpp;
            let want = if inside { 0xAB } else { 0 };
            assert!(buf[i..i + bpp].iter().all(|b| *b == want), "pixel {x},{y}");
        }
    }
}

#[test]
fn capture_stamp_on_time_late_first() {
    // Stamp = previous success - period bound.
    assert_eq!(capture_stamp(1000, Some(984), 21), Some(963));
    // Late: 50 ms > 2*21+2 = 44 -> drop; boundary 44 kept, 45 dropped.
    assert_eq!(capture_stamp(1050, Some(1000), 21), None);
    assert_eq!(capture_stamp(1044, Some(1000), 21), Some(979));
    assert_eq!(capture_stamp(1045, Some(1000), 21), None);
    // No previous success: unknown age -> drop.
    assert_eq!(capture_stamp(1000, None, 21), None);
    // Time going backwards -> drop.
    assert_eq!(capture_stamp(900, Some(1000), 21), None);
}

/// Model of the HDMI ping-pong path (review round 5): two buffers, the DMA
/// latches the programmed buffer at each frame START, a sticky frame-done
/// bit, polls that often find nothing, a copy that takes several ms (longer
/// at 4K) before the swap, and the second frame-done read after the swap
/// (a done during the copy = missed frame = prev_success None).  Every
/// stamped frame must have started at or after its stamp.
fn sim_hdmi(p_us: u64, bound_ms: u64, copy_us: u64, seed: u64) -> (u32, u32) {
    let mut rng = seed;
    let mut next_rand = |m: u64| {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (rng >> 33) % m
    };
    let mut reg = 1usize; // B programmed while A streams
    let mut prog = 1usize;
    let mut sticky = false;
    // Per buffer: start time (us) of the newest frame COMPLETED in it.
    let mut done_in: [Option<u64>; 2] = [None, None];
    let mut frame_buf: Option<usize> = None; // buffer of the frame in flight
    let mut frame_start = 0u64;
    // Frame 0 latched A at start (before the B write).
    let mut first = true;
    let mut prev_success: Option<u64> = None;
    let (mut stamped, mut dropped) = (0u32, 0u32);
    let mut t = 0u64;
    let mut next_poll = 1_000u64;
    let mut copy_until: Option<(u64, usize)> = None;
    let end = 3_000_000u64;
    while t < end {
        // Frame boundaries.
        if t % p_us == 0 {
            if let Some(b) = frame_buf {
                done_in[b] = Some(frame_start);
                sticky = true;
            }
            frame_buf = Some(if first { 0 } else { reg });
            first = false;
            frame_start = t;
        }
        if let Some((until, old)) = copy_until {
            if t >= until {
                reg = old;
                prog = old;
                let missed = sticky;
                sticky = false;
                prev_success = if missed { None } else { Some(next_poll / 1000) };
                copy_until = None;
                next_poll = t + 1_000 + next_rand(60_000);
            }
        } else if t >= next_poll {
            let now_ms = t / 1000;
            if sticky {
                sticky = false;
                let old = 1 - prog;
                match capture_stamp(now_ms, prev_success, bound_ms) {
                    Some(stamp) => {
                        if let Some(start) = done_in[old] {
                            assert!(
                                stamp * 1000 <= start,
                                "stamp {stamp} ms newer than copied frame start {start} us (t={t})"
                            );
                        }
                        stamped += 1;
                    }
                    None => dropped += 1,
                }
                // Swap after the copy; the success reference is this poll.
                copy_until = Some((t + copy_us, old));
                next_poll = t; // remembered as the success time
            } else {
                next_poll = t + 1_000 + next_rand(60_000);
            }
        }
        t += 1;
    }
    (stamped, dropped)
}

#[test]
fn capture_stamp_never_newer_than_truth() {
    // 1080p60 (bound 21 ms, copy 5 ms) and 4K60 / 4K30 (bound 21 / 42 ms,
    // copy 20 ms), several poll schedules each.
    let mut total = 0;
    for seed in 1..=4u64 {
        for &(p_us, bound, copy) in &[
            (16_667u64, 21u64, 5_000u64),
            (16_667, 21, 20_000),
            (33_333, 42, 20_000),
        ] {
            let (s, d) = sim_hdmi(p_us, bound, copy, seed);
            assert!(s + d > 0);
            total += s;
        }
    }
    assert!(total > 0, "the simulation must stamp some frames");
}

// ---- det_seg --------------------------------------------------------------

use det_seg::{
    decode_classes, outlines, to_frame, MaskSet, Point, MAP_H, MAP_LEN, MAP_W, MAX_REGIONS,
    OUTLINE_CAP,
};

/// Counts heap allocations made by the CURRENT thread while armed (tests run
/// in parallel threads, so the counter is thread-local).
mod alloc_count {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;
    thread_local! {
        static ARMED: Cell<bool> = const { Cell::new(false) };
        static COUNT: Cell<usize> = const { Cell::new(0) };
    }
    pub struct Counting;
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            let _ = ARMED.try_with(|a| {
                if a.get() {
                    COUNT.with(|c| c.set(c.get() + 1));
                }
            });
            unsafe { System.alloc(l) }
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            unsafe { System.dealloc(p, l) }
        }
    }
    pub fn measure(f: impl FnOnce()) -> usize {
        COUNT.with(|c| c.set(0));
        ARMED.with(|a| a.set(true));
        f();
        ARMED.with(|a| a.set(false));
        COUNT.with(|c| c.get())
    }
}

#[global_allocator]
static ALLOC: alloc_count::Counting = alloc_count::Counting;

fn seg_set_from_fixture() -> std::boxed::Box<MaskSet> {
    let out = fixture_out("seg_out.bin");
    let mut set = std::boxed::Box::new(MaskSet::empty());
    assert!(decode_classes(&out, 4, &mut set));
    set
}

#[test]
fn mask_matches_onnxruntime() {
    let set = seg_set_from_fixture();
    let want = fixture("seg_classes.bin");
    assert_eq!(want.len(), MAP_LEN);
    let same = set
        .classes
        .iter()
        .zip(&want)
        .filter(|(a, b)| a == b)
        .count();
    assert!(
        same * 100 >= MAP_LEN * 99,
        "class map equal {same}/{MAP_LEN}"
    );
    // More than one class present, or the check proves nothing.
    assert!(set.classes.iter().any(|&c| c != set.classes[0]));
}

#[test]
fn decode_refuses_bad_input() {
    let mut set = std::boxed::Box::new(MaskSet::empty());
    assert!(!decode_classes(&[0.0; 10], 4, &mut set), "wrong size");
    assert!(
        !decode_classes(&vec![0.0; MAP_LEN], 0, &mut set),
        "no class"
    );
    let mut out = vec![0.0f32; 2 * MAP_LEN];
    out[MAP_LEN + 77] = f32::NAN;
    assert!(!decode_classes(&out, 2, &mut set), "NaN fails the frame");
    out[MAP_LEN + 77] = f32::INFINITY;
    assert!(!decode_classes(&out, 2, &mut set), "inf fails the frame");
    // Ties go to the lower class (numpy argmax).
    let out = vec![1.0f32; 3 * MAP_LEN];
    assert!(decode_classes(&out, 3, &mut set));
    assert!(set.classes.iter().all(|&c| c == 0));
}

/// Split the outline buffer into polygons; asserts the layout contract.
fn polygons(pts: &[Point]) -> Vec<Vec<Point>> {
    let mut v = Vec::new();
    let mut cur = Vec::new();
    for &p in pts {
        if p == Point::BREAK {
            v.push(core::mem::take(&mut cur));
        } else {
            cur.push(p);
        }
    }
    assert!(cur.is_empty(), "last polygon not terminated by BREAK");
    v
}

fn check_closed_in_frame(polys: &[Vec<Point>]) {
    for p in polys {
        assert!(
            p.len() >= 4,
            "closed polygon needs >= 3 vertices + closure: {p:?}"
        );
        assert_eq!(p.first(), p.last(), "polygon not closed");
        let distinct: std::collections::BTreeSet<_> = p.iter().map(|q| (q.x, q.y)).collect();
        assert!(distinct.len() >= 3, "degenerate polygon {p:?}");
        for q in p {
            assert!(
                q.x as usize <= MAP_W && q.y as usize <= MAP_H,
                "out of frame {q:?}"
            );
        }
    }
}

fn shoelace2(p: &[Point]) -> i64 {
    p.windows(2)
        .map(|w| w[0].x as i64 * w[1].y as i64 - w[1].x as i64 * w[0].y as i64)
        .sum()
}

#[test]
fn outline_closed_and_in_frame() {
    let set = seg_set_from_fixture();
    for class in 0..4u8 {
        let mut out = [Point::default(); OUTLINE_CAP];
        let n = outlines(&set, class, &mut out).used;
        assert!(n <= OUTLINE_CAP);
        let polys = polygons(&out[..n]);
        let present = set.classes.iter().filter(|&&c| c == class).count();
        assert_eq!(polys.is_empty(), present == 0, "class {class}");
        check_closed_in_frame(&polys);
        // Not simplified here: every edge axis-aligned, and the outer areas
        // cover at least the class's pixels.
        let mut area = 0i64;
        for p in &polys {
            for w in p.windows(2) {
                assert!(w[0].x == w[1].x || w[0].y == w[1].y, "diagonal edge {w:?}");
            }
            area += shoelace2(p);
        }
        assert!(
            area / 2 >= present as i64,
            "class {class}: area {} < {present}",
            area / 2
        );
    }
}

#[test]
fn outline_shapes() {
    let mut set = std::boxed::Box::new(MaskSet::empty());
    // A 10x5 rectangle with a hole: one polygon, the outer 4 corners.
    for y in 10..15 {
        for x in 20..30 {
            set.classes[y * MAP_W + x] = 1;
        }
    }
    set.classes[12 * MAP_W + 25] = 0;
    // One single pixel and two diagonal pixels (4-connectivity: separate).
    set.classes[50 * MAP_W + 50] = 1;
    set.classes[60 * MAP_W + 60] = 1;
    set.classes[61 * MAP_W + 61] = 1;
    // A region on the frame corner.
    set.classes[(MAP_H - 1) * MAP_W + MAP_W - 1] = 1;
    let mut out = [Point::default(); OUTLINE_CAP];
    let n = outlines(&set, 1, &mut out).used;
    let polys = polygons(&out[..n]);
    check_closed_in_frame(&polys);
    assert_eq!(polys.len(), 5, "{polys:?}");
    let p = |x, y| Point { x, y };
    assert_eq!(
        polys[0],
        vec![p(20, 10), p(30, 10), p(30, 15), p(20, 15), p(20, 10)]
    );
    assert_eq!(
        polys[1],
        vec![p(50, 50), p(51, 50), p(51, 51), p(50, 51), p(50, 50)]
    );
    assert_eq!(polys[4].len(), 5);
    assert!(polys[4].contains(&p(MAP_W as u16, MAP_H as u16)));
    // Map to a 1920x1080 frame through a 320x180 coarse input.
    set.in_w = 320;
    set.in_h = 180;
    set.frame_w = 1920;
    set.frame_h = 1080;
    set.lb = letterbox(
        Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        },
        320,
        180,
    );
    let (fx, fy) = to_frame(&set, p(MAP_W as u16, MAP_H as u16));
    assert!(fx <= 1920 && fy <= 1080);
    assert!(fx >= 1900 && fy >= 1070, "{fx},{fy}");
    assert_eq!(to_frame(&set, p(0, 0)), (0, 0));
}

#[test]
fn outline_over_capacity_simplified_closed() {
    // A comb: a spine with 70 teeth = far more than 512 corners.
    let mut set = std::boxed::Box::new(MaskSet::empty());
    for x in 0..MAP_W {
        set.classes[5 * MAP_W + x] = 2;
    }
    for t in 0..(MAP_W / 2) {
        for y in 6..80 {
            set.classes[y * MAP_W + 2 * t] = 2;
        }
    }
    // A second region after it in raster order.
    for x in 10..20 {
        set.classes[85 * MAP_W + x] = 2;
    }
    let mut out = [Point::default(); OUTLINE_CAP];
    let n = outlines(&set, 2, &mut out).used;
    assert!(n <= OUTLINE_CAP);
    let polys = polygons(&out[..n]);
    assert!(!polys.is_empty());
    check_closed_in_frame(&polys);
    assert!(
        polys[0].len() > 100,
        "simplified, not collapsed: {}",
        polys[0].len()
    );
    // Every vertex of the simplified comb lies on the region's boundary.
    for q in &polys[0] {
        let (x, y) = (q.x as i32, q.y as i32);
        let at = |x: i32, y: i32| {
            x >= 0
                && y >= 0
                && (x as usize) < MAP_W
                && (y as usize) < MAP_H
                && set.classes[y as usize * MAP_W + x as usize] == 2
        };
        let k = [at(x - 1, y - 1), at(x, y - 1), at(x - 1, y), at(x, y)];
        assert!(
            k.iter().any(|&b| b) && !k.iter().all(|&b| b),
            "{q:?} not on boundary"
        );
    }
}

#[test]
fn no_alloc_decode() {
    let out = fixture_out("seg_out.bin");
    let mut set = std::boxed::Box::new(MaskSet::empty());
    let mut pts = std::boxed::Box::new([Point::default(); OUTLINE_CAP]);
    let allocs = alloc_count::measure(|| {
        assert!(decode_classes(&out, 4, &mut set));
        for c in 0..4u8 {
            let _ = outlines(&set, c, &mut pts);
            let _ = to_frame(&set, pts[0]);
        }
    });
    assert_eq!(allocs, 0, "decode/outlines must use fixed buffers only");
}

/// Blobs of `side` x `side` pixels on a grid with 1-pixel gaps.
fn blobs(set: &mut MaskSet, count: usize, side: usize, jagged: bool) {
    let per_row = MAP_W / (side + 1);
    for b in 0..count {
        let (bx, by) = ((b % per_row) * (side + 1), (b / per_row) * (side + 1));
        for y in 0..side {
            for x in 0..side {
                // Jagged: a staircase edge = many corners per blob.
                if jagged && x + y < side - 1 {
                    continue;
                }
                set.classes[(by + y) * MAP_W + bx + x] = 3;
            }
        }
    }
}

#[test]
fn many_regions_fair_share() {
    // 60 jagged blobs: together far over 512 corners, each drawn closed.
    let mut set = std::boxed::Box::new(MaskSet::empty());
    blobs(&mut set, 60, 9, true);
    let mut out = [Point::default(); OUTLINE_CAP];
    let r = outlines(&set, 3, &mut out);
    assert_eq!((r.regions, r.omitted), (60, 0));
    // share 512/60 = 8 < MIN_SPACE: every jagged blob is its bounding quad,
    // and the count says so (the engine draws those DASHED).
    assert_eq!(r.quads, 60);
    assert!((0..60).all(|i| r.is_quad(i)) && !r.is_quad(60));
    assert!(r.used <= OUTLINE_CAP);
    let polys = polygons(&out[..r.used]);
    assert_eq!(polys.len(), 60);
    check_closed_in_frame(&polys);
    // The test is only meaningful if the exact outlines would not fit.
    let exact: usize = (0..1)
        .map(|_| {
            let mut one = std::boxed::Box::new(MaskSet::empty());
            blobs(&mut one, 1, 9, true);
            outlines(&one, 3, &mut [Point::default(); OUTLINE_CAP]).used
        })
        .sum();
    assert!(exact * 60 > OUTLINE_CAP, "exact {exact} per blob");
    // Exactly MAX_REGIONS single pixels: none dropped.
    let mut set = std::boxed::Box::new(MaskSet::empty());
    blobs(&mut set, MAX_REGIONS, 1, false);
    let r = outlines(&set, 3, &mut out);
    assert_eq!((r.regions as usize, r.omitted), (MAX_REGIONS, 0));
    // A single pixel fits its exact 4-corner outline in a share of 6.
    assert_eq!(r.quads, 0);
    assert!(!r.is_quad(0));
    check_closed_in_frame(&polygons(&out[..r.used]));
}

#[test]
fn omitted_counted_beyond_capacity() {
    let mut set = std::boxed::Box::new(MaskSet::empty());
    blobs(&mut set, 200, 1, false);
    let mut out = [Point::default(); OUTLINE_CAP];
    let r = outlines(&set, 3, &mut out);
    assert_eq!(r.regions as usize, MAX_REGIONS);
    assert_eq!(r.omitted as usize, 200 - MAX_REGIONS);
    assert_eq!(r.quads, 0);
    let polys = polygons(&out[..r.used]);
    assert_eq!(polys.len(), MAX_REGIONS);
    check_closed_in_frame(&polys);
}

#[test]
fn quads_counted_per_region() {
    // One jagged blob alone has the whole buffer: exact, no quad.
    let mut set = std::boxed::Box::new(MaskSet::empty());
    blobs(&mut set, 1, 9, true);
    let mut out = [Point::default(); OUTLINE_CAP];
    let r = outlines(&set, 3, &mut out);
    assert_eq!((r.regions, r.quads, r.omitted), (1, 0, 0));
    // Nothing of the class: all zero.
    let r = outlines(&set, 7, &mut out);
    assert_eq!(r, det_seg::Outlines::default());
}

#[test]
fn overlay_age_policy() {
    use det_pipeline::{overlay_age, OverlayAge};
    // Fresh within two frame periods: solid.
    assert_eq!(overlay_age(0, 33), OverlayAge::Solid);
    assert_eq!(overlay_age(66, 33), OverlayAge::Solid);
    // Older than two periods: dashed.
    assert_eq!(overlay_age(67, 33), OverlayAge::Dashed);
    assert_eq!(overlay_age(500, 33), OverlayAge::Dashed);
    // Older than 500 ms: removed, whatever the period.
    assert_eq!(overlay_age(501, 33), OverlayAge::Removed);
    assert_eq!(overlay_age(501, 1000), OverlayAge::Removed);
    // A period of 0 (unknown) never makes a fresh box dashed at age 0.
    assert_eq!(overlay_age(0, 0), OverlayAge::Solid);
    assert_eq!(overlay_age(1, 0), OverlayAge::Dashed);
}

#[test]
fn seg_background_never_drawn() {
    // Class 0 = background: no classes= entry, so the overlay never fills
    // or outlines it; entry i names class i+1.
    assert_eq!(det_seg::seg_entry(0), None);
    assert_eq!(det_seg::seg_entry(1), Some(0));
    assert_eq!(det_seg::seg_entry(255), Some(254));
}

#[test]
fn overlay_dashes_on_video_period_not_detector_rate() {
    use det_pipeline::{overlay_age, overlay_period_ms, OverlayAge};
    // 5 Hz detector (200 ms between results) on 30 fps video: the period
    // is the video's 33 ms, so a 70 ms old box is dashed.
    let p = overlay_period_ms(Some(33));
    assert_eq!(p, 33);
    assert_eq!(overlay_age(66, p), OverlayAge::Solid);
    assert_eq!(overlay_age(70, p), OverlayAge::Dashed);
    assert_eq!(overlay_age(199, p), OverlayAge::Dashed);
    // Unknown source period: 33 ms fallback, never the detection spacing.
    assert_eq!(overlay_period_ms(None), 33);
    assert_eq!(overlay_period_ms(Some(0)), 33);
}

#[test]
fn overlay_period_kept_on_contention() {
    use det_pipeline::{overlay_period_ms, overlay_period_update};
    // HDMI 1080p60-ish: 14 ms known; a contended read keeps it.
    let known = overlay_period_update(None, Ok(Some(14)));
    assert_eq!(known, Some(14));
    let kept = overlay_period_update(known, Err(()));
    assert_eq!(overlay_period_ms(kept), 14);
    // Never known + contended: the 33 ms fallback.
    assert_eq!(overlay_period_ms(overlay_period_update(None, Err(()))), 33);
    // Source reports none (off / UVC): fallback, the old value is dropped.
    assert_eq!(overlay_period_update(Some(14), Ok(None)), None);
}

// ---- det_caption ----------------------------------------------------------

mod caption {
    use super::det_caption::*;

    fn san(raw: &[u8]) -> (bool, String) {
        let mut c = Caption::empty();
        let ok = sanitize_into(raw, &mut c);
        (ok, c.as_str().to_string())
    }

    #[test]
    fn sanitize_printable_ascii_only_and_collapsed() {
        let (ok, t) = san(b"  a\tcat\x00\x07 on\n\n the \xc3\xa9 mat  ");
        assert!(ok);
        assert_eq!(t, "a cat on the mat");
    }

    #[test]
    fn empty_or_unprintable_is_a_failure() {
        assert!(!san(b"").0);
        assert!(!san(b" \t\x01\xff ").0);
    }

    #[test]
    fn long_text_cut_at_word_boundary() {
        let mut raw = Vec::new();
        while raw.len() < 400 {
            raw.extend_from_slice(b"word ");
        }
        let (ok, t) = san(&raw);
        assert!(ok);
        assert!(t.len() <= TEXT_CAP);
        assert!(t.ends_with("word"), "{t}");
        assert!(t.split(' ').all(|w| w == "word"));
        // A word straddling the cap is dropped, not cut.
        let mut raw = vec![b'a'; TEXT_CAP - 2];
        raw.extend_from_slice(b" abcdef");
        let (_, t) = san(&raw);
        assert_eq!(t.len(), TEXT_CAP - 2);
        // One word longer than the cap is cut hard.
        let (ok, t) = san(&[b'x'; 300]);
        assert!(ok);
        assert_eq!(t.len(), TEXT_CAP);
        // Exactly the cap fits whole.
        let (_, t) = san(&[b'y'; TEXT_CAP]);
        assert_eq!(t.len(), TEXT_CAP);
    }

    #[test]
    fn freshness_limit_and_rate() {
        assert_eq!(stale_ms(100), 500);
        assert_eq!(stale_ms(166), 500);
        assert_eq!(stale_ms(200), 600);
        assert_eq!(stale_ms(1000), 3000);
        assert!(due(0, None, 100));
        assert!(!due(150, Some(100), 100));
        assert!(due(200, Some(100), 100));
        assert!(!due(50, Some(100), 100)); // clock behind: not due
    }

    #[test]
    fn stub_is_deterministic_and_reads_brightness() {
        let (w, h) = (32u32, 18u32);
        let mut px = vec![0u8; (w * h * 4) as usize];
        let mut b = StubBackend;
        let mut out = [0u8; RAW_CAP];
        let n = b.caption(&px, w, h, &mut out).unwrap();
        let dark = String::from_utf8(out[..n].to_vec()).unwrap();
        assert!(
            dark.contains("stubcaption") && dark.contains("dark") && dark.contains("no bright")
        );
        for p in px.chunks_exact_mut(4).take(40) {
            p[..3].fill(0xF0);
        }
        let n2 = b.caption(&px, w, h, &mut out).unwrap();
        let t2 = String::from_utf8(out[..n2].to_vec()).unwrap();
        assert!(t2.contains("one bright region"), "{t2}");
        let n3 = b.caption(&px, w, h, &mut out).unwrap();
        assert_eq!(&out[..n3], t2.as_bytes());
        assert!(b.caption(&px[..8], w, h, &mut out).is_err());
        let mut c = Caption::empty();
        assert!(sanitize_into(&out[..n3], &mut c));
    }

    struct Slow(u64);
    impl CaptionBackend for Slow {
        fn name(&self) -> &'static str {
            "slow"
        }
        fn caption(
            &mut self,
            _: &[u8],
            _: u32,
            _: u32,
            out: &mut [u8; RAW_CAP],
        ) -> Result<usize, ()> {
            out[..4].copy_from_slice(b"text");
            Ok(4)
        }
    }

    #[test]
    fn over_budget_run_latches_and_publishes_nothing() {
        let px = vec![0u8; 16];
        let mut raw = [0u8; RAW_CAP];
        let mut out = Caption::empty();
        let mut ms = 0;
        // Fake clock: each read advances by the backend's "run time".
        let mut b = Slow(40);
        let mut t = 1000u64;
        let step = b.0;
        let mut clock = || {
            let v = t;
            t += step;
            v
        };
        let r = run_once(
            &mut b,
            &px,
            2,
            2,
            &mut raw,
            false,
            RUN_BUDGET_MS,
            &mut clock,
            &mut out,
            &mut ms,
        );
        assert_eq!(r, RunOutcome::OverBudget);
        assert_eq!(ms, 40);
        assert_eq!(out.len, 0, "nothing published");
        // Within budget the same backend publishes.
        let mut t2 = 0u64;
        let mut fast = || {
            t2 += 1;
            t2
        };
        let r = run_once(
            &mut b,
            &px,
            2,
            2,
            &mut raw,
            false,
            RUN_BUDGET_MS,
            &mut fast,
            &mut out,
            &mut ms,
        );
        assert_eq!(r, RunOutcome::Ok);
        assert_eq!(out.as_str(), "text");
        // A failed run publishes nothing.
        let mut o2 = Caption::empty();
        let r = run_once(
            &mut b,
            &px,
            2,
            2,
            &mut raw,
            true,
            RUN_BUDGET_MS,
            &mut fast,
            &mut o2,
            &mut ms,
        );
        assert_eq!(r, RunOutcome::Failed);
        assert_eq!(o2.len, 0);
    }
}

// ── Picture / result pairing (Task 11 fix round 2) ─────────────────────────

#[test]
fn pair_takes_a_new_result_and_keeps_the_same_one() {
    let fresh = |seq| PairRead::Fresh { seq, t_ms: 1000 };
    assert_eq!(pair_step(None, fresh(5), 1000, 500), PairAction::Take);
    assert_eq!(
        pair_step(Some((5, 1000)), fresh(5), 1100, 500),
        PairAction::Keep
    );
    assert_eq!(
        pair_step(Some((5, 1000)), fresh(6), 1100, 500),
        PairAction::Take
    );
}

#[test]
fn pair_busy_keeps_the_held_pair_until_it_ages_out() {
    assert_eq!(
        pair_step(Some((5, 1000)), PairRead::Busy, 1500, 500),
        PairAction::Keep
    );
    assert_eq!(
        pair_step(Some((5, 1000)), PairRead::Busy, 1501, 500),
        PairAction::Withdraw
    );
    assert_eq!(pair_step(None, PairRead::Busy, 9999, 500), PairAction::Keep);
}

#[test]
fn pair_gone_withdraws_picture_and_layers() {
    assert_eq!(
        pair_step(Some((5, 1000)), PairRead::Gone, 1001, 500),
        PairAction::Withdraw
    );
    assert_eq!(pair_step(None, PairRead::Gone, 1001, 500), PairAction::Keep);
}

#[test]
fn layers_draw_only_over_their_own_frame() {
    assert!(layer_matches(Some(7), 7));
    assert!(!layer_matches(Some(7), 8));
    assert!(!layer_matches(Some(8), 7));
    assert!(!layer_matches(None, 7));
}

#[test]
fn paired_seg_shows_on_every_frame_of_its_cadence() {
    // segevery=3 at 33 ms: seg ran on frame 30 (t=990); pictures 30, 31, 32.
    assert_eq!(paired_layer_age(30, 990, 30, 990), OverlayAge::Solid);
    assert_eq!(paired_layer_age(31, 1023, 30, 990), OverlayAge::Dashed);
    assert_eq!(paired_layer_age(32, 1056, 30, 990), OverlayAge::Dashed);
    // Its next run is solid again.
    assert_eq!(paired_layer_age(33, 1089, 33, 1089), OverlayAge::Solid);
    // Older than the removal limit relative to the picture: removed.
    assert_eq!(paired_layer_age(50, 1501, 30, 1000), OverlayAge::Removed);
    assert_eq!(paired_layer_age(45, 1500, 30, 1000), OverlayAge::Dashed);
}

#[test]
fn paired_seg_newer_than_the_picture_is_never_drawn() {
    assert_eq!(paired_layer_age(30, 990, 31, 1023), OverlayAge::Removed);
    assert_eq!(
        worse_age(OverlayAge::Solid, OverlayAge::Dashed),
        OverlayAge::Dashed
    );
    assert_eq!(
        worse_age(OverlayAge::Removed, OverlayAge::Solid),
        OverlayAge::Removed
    );
}

// ---- live pane: colour copy paired with its own result (2026-12-10) ----

#[test]
fn skipped_copy_keeps_previous_pair() {
    let mut p: LivePairs<u32> = LivePairs::new();
    assert!(p.read(0).is_none(), "nothing published yet");
    p.on_publish(10, 1000, 0xA, Some((800, 450)));
    let r = p.read(0).unwrap();
    assert_eq!(
        (r.seq, r.t_ms, r.pic, r.payload, r.new),
        (10, 1000, (800, 450), 0xA, true)
    );
    // Frame 11's copy was skipped (RGA2 busy): its results are NOT paired
    // with frame 10's picture - the whole frame-10 pair stays.
    p.on_publish(11, 1033, 0xB, None);
    let r = p.read(10).unwrap();
    assert_eq!((r.seq, r.payload, r.new), (10, 0xA, false));
    assert_eq!(p.skipped, 1);
    // RGA2 busy while detecting: the copy plan says skip, never CPU.
    assert_eq!(
        live_copy_plan((1920, 1080), 1920 * 1080 * 4, 4, (800, 450), true, true),
        CopyPlan::Skip
    );
    assert_eq!(
        live_copy_plan((1920, 1080), 1920 * 1080 * 4, 4, (800, 450), true, false),
        CopyPlan::Rga { w: 800, h: 450 }
    );
    assert_eq!(
        live_copy_plan((1920, 1080), 1920 * 1080 * 4, 4, (800, 450), false, false),
        CopyPlan::Cpu { w: 800, h: 450 }
    );
}

#[test]
fn geometry_change_skips() {
    // The slot holds less than the frame size claims: never read past it.
    assert_eq!(
        live_copy_plan((3840, 2160), 1920 * 1080 * 4, 4, (800, 600), false, false),
        CopyPlan::Skip
    );
    // No pane asked yet / degenerate pane: skip.
    assert_eq!(
        live_copy_plan((1920, 1080), 1920 * 1080 * 4, 4, (0, 0), false, false),
        CopyPlan::Skip
    );
    // Contain-fit, whole pixels, never above the source, capped at 3840x2160.
    assert_eq!(live_copy_size((3840, 2160), (800, 600)), Some((800, 450)));
    assert_eq!(live_copy_size((640, 360), (1920, 1080)), Some((640, 360)));
    assert_eq!(
        live_copy_size((7680, 4320), (9000, 9000)),
        Some((3840, 2160))
    );
    assert_eq!(live_copy_size((0, 1080), (800, 600)), None);
}

#[test]
fn pair_same_seq() {
    let mut p: LivePairs<u32> = LivePairs::new();
    p.on_publish(5, 500, 1, Some((320, 180)));
    assert!(p.read(4).unwrap().new);
    let r = p.read(5).unwrap();
    assert!(!r.new, "same seq held: no copy needed");
    assert_eq!(r.seq, 5);
    // A new complete pair replaces it as one unit.
    p.on_publish(6, 533, 2, Some((320, 180)));
    let r = p.read(5).unwrap();
    assert_eq!((r.seq, r.payload, r.new), (6, 2, true));
    p.clear();
    assert!(p.read(6).is_none());
}

#[test]
fn pending_copy_not_shown() {
    let mut p: LivePairs<u32> = LivePairs::new();
    p.on_publish(10, 1000, 0xA, Some((800, 450)));
    p.on_pending(11, 1033, 0xB, (800, 450), 2000, 7);
    assert!(p.read(10).is_none() && p.read(0).is_none());
    assert_eq!(p.poll(2010, true, 7), LivePoll::Waiting);
    assert_eq!(p.poll(2020, false, 7), LivePoll::Completed);
    let r = p.read(10).unwrap();
    assert_eq!((r.seq, r.payload, r.new), (11, 0xB, true));
}

#[test]
fn no_read_while_pending() {
    let mut p: LivePairs<u32> = LivePairs::new();
    p.on_publish(10, 1000, 0xA, Some((800, 450)));
    p.on_pending(11, 1033, 0xB, (800, 450), 2000, 7);
    // Even the holder of frame 10 gets nothing: the buffer is RGA2's.
    assert!(p.in_use());
    assert!(p.read(10).is_none());
}

#[test]
fn pending_timeout_releases_slot() {
    let mut p: LivePairs<u32> = LivePairs::new();
    p.on_publish(10, 1000, 0xA, Some((800, 450)));
    p.on_pending(11, 1033, 0xB, (800, 450), 2000, 7);
    assert_eq!(p.poll(2100, true, 7), LivePoll::Waiting);
    assert_eq!(p.poll(2101, true, 7), LivePoll::TimedOut);
    assert_eq!(p.skipped, 1);
    // Quarantined while RGA2 may still write: no read, no new copy.
    assert!(!p.pending() && p.in_use());
    assert!(p.read(0).is_none());
    assert_eq!(p.poll(2200, true, 8), LivePoll::Idle);
    assert!(p.in_use());
    // Engine idle: the buffer is usable again, but the half-written pair
    // is gone.
    assert_eq!(p.poll(2300, false, 8), LivePoll::Idle);
    assert!(!p.in_use());
    assert!(p.read(0).is_none());
    p.on_publish(12, 1066, 0xC, Some((800, 450)));
    assert_eq!(p.read(0).unwrap().seq, 12);
}

#[test]
fn foreign_idle_not_promoted() {
    let mut p: LivePairs<u32> = LivePairs::new();
    p.on_publish(10, 1000, 0xA, Some((800, 450)));
    p.on_pending(11, 1033, 0xB, (800, 450), 2000, 7);
    // Engine idle but another job (or a reset) bumped the generation.
    assert_eq!(p.poll(2010, false, 8), LivePoll::Foreign);
    assert_eq!(p.skipped, 1);
    assert!(!p.in_use());
    // Frame 11's results are never shown; nothing is offered from a
    // buffer our cut-off job may have torn.
    assert!(p.read(0).is_none());
}
