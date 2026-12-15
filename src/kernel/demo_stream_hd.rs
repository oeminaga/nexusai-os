//! Demo video stream, hardware glue (2026-11-21): the buffers, the RGA2
//! fill and the bench that gates the 4K60 design on a board measurement.
//!
//! The decisions live in the pure leaf `demo_stream_fmt.rs`; this file owns
//! what cannot be host-tested: physical buffers below 4 GiB, RGA2 jobs and
//! the VOP2 overlay window.  Spec:
//! docs/superpowers/specs/2026-11-21-demo-video-stream-design.md.
//!
//! Memory.  RGA2 runs with its MMU off and VOP2 takes a 32-bit address, so
//! every buffer here is physically contiguous and below 4 GiB.  They are
//! taken ONCE, at the largest stream size, and kept for the life of the
//! boot: the stream can be switched between formats and stopped and started
//! any number of times without a second allocation (spec anti-goal: no
//! per-format allocation from memory that is hard to get back).
//!
//!   lum     480x360      luminance, the script render target   169 KiB
//!   small   480x360 x4   coloured picture, RGA2 source          675 KiB
//!   stream  3840x2160 x4 two of them (front / back)          2 x 31.6 MiB

#![allow(dead_code)]

/// Internal render size.  4K needs >= 270 source lines to stay inside
/// RGA2's 8x scale limit; 360 gives 6x to 2160 lines.
pub const SMALL_W: usize = 480;
pub const SMALL_H: usize = 360;
/// Largest stream frame; also the stride (in pixels) of both stream buffers
/// whatever the selected format, so a format switch never moves memory.
pub const MAX_W: usize = 3840;
pub const MAX_H: usize = 2160;
pub const STREAM_STRIDE_BYTES: usize = MAX_W * 4;

/// The stream's physical buffers (see the module header).
pub struct Buffers {
    pub lum: &'static mut [u8],
    pub small: &'static mut [u32],
    pub small_pa: usize,
    /// Front / back stream buffers, XRGB8888, stride [`STREAM_STRIDE_BYTES`].
    pub stream_pa: [usize; 2],
}

#[cfg(all(target_os = "none", feature = "rga-2d"))]
mod hw {
    use super::*;
    use crate::drivers::rga_rk3588 as rga;
    use crate::kernel::endo_demo;
    use core::sync::atomic::{AtomicBool, Ordering};

    static mut BUFFERS: Option<Buffers> = None;
    static TRIED: AtomicBool = AtomicBool::new(false);

    /// Physically contiguous, 4K-aligned frames wholly below 4 GiB (the same
    /// rule as `drivers/rkvdec/mod.rs::alloc_dma`: the consumers' address
    /// registers are 32-bit, IOMMU-bypass).
    fn alloc_dma(bytes: usize) -> Option<usize> {
        let page = crate::kernel::memory::PAGE_SIZE_4K;
        let pages = bytes.div_ceil(page).max(1);
        let addr = crate::kernel::frame_allocator::PAGE_FRAMES.alloc_frames(pages)?;
        let end = addr.checked_add(pages * page)?;
        if end > 0x1_0000_0000 || !crate::kernel::memory::dma_pa_ok(addr as u64) {
            return None;
        }
        Some(addr)
    }

    /// The buffers, allocated on first use.  `None` when memory below 4 GiB
    /// could not be had; the attempt is made once (a failed attempt may have
    /// taken some frames, and retrying on every `monitor video` would take
    /// more each time).  GUI thread only.
    pub fn buffers() -> Option<&'static mut Buffers> {
        // SAFETY: called from the GUI/console thread only (the producer
        // never runs on a secondary core - spec constraint), so there is one
        // mutable user at a time.
        unsafe {
            let slot = &mut *core::ptr::addr_of_mut!(BUFFERS);
            if slot.is_none() && !TRIED.swap(true, Ordering::AcqRel) {
                let stream_bytes = STREAM_STRIDE_BYTES * MAX_H;
                let lum = alloc_dma(SMALL_W * SMALL_H);
                let small = alloc_dma(SMALL_W * SMALL_H * 4);
                let s0 = alloc_dma(stream_bytes);
                let s1 = alloc_dma(stream_bytes);
                if lum.is_none() || small.is_none() || s0.is_none() || s1.is_none() {
                    // Spec: say so once.  Frames a partial attempt did take
                    // are not returned (the attempt is made once per boot).
                    crate::kernel::console_log::status_note(
                        "monitor video: no stream buffers (64 MiB contiguous below 4 GiB); the stream runs on the simulated (CPU) path",
                    );
                }
                if let (Some(lum), Some(small), Some(s0), Some(s1)) = (lum, small, s0, s1) {
                    for (pa, bytes) in [(s0, stream_bytes), (s1, stream_bytes)] {
                        core::ptr::write_bytes(pa as *mut u8, 0, bytes);
                        crate::arch::aarch64::flush_data_cache_range(pa, pa + bytes);
                    }
                    *slot = Some(Buffers {
                        lum: core::slice::from_raw_parts_mut(lum as *mut u8, SMALL_W * SMALL_H),
                        small: core::slice::from_raw_parts_mut(
                            small as *mut u32,
                            SMALL_W * SMALL_H,
                        ),
                        small_pa: small,
                        stream_pa: [s0, s1],
                    });
                }
            }
            slot.as_mut()
        }
    }

    fn now_us() -> u64 {
        let f = crate::arch::aarch64::counter_frequency_hz().max(1);
        (u128::from(crate::arch::aarch64::counter_value()) * 1_000_000 / u128::from(f)) as u64
    }

    /// Script rows per worker-pool tile: 30 tiles of the 360-row picture,
    /// about 0.5 ms each on an A55, so the cores claim work in small enough
    /// pieces that four A76 and four A55 finish together.
    const TILE_ROWS: usize = 12;

    struct TileCtx {
        frame: endo_demo::Frame,
        /// `lum` base address (`usize` keeps the context `Sync`; the tiles
        /// below index disjoint row ranges of it).
        lum: usize,
    }

    fn render_tile(ctx: &TileCtx, i: usize) {
        let oy0 = i * TILE_ROWS;
        let rows = TILE_ROWS.min(SMALL_H - oy0);
        // Safety: `render_small` checked `lum` holds SMALL_W * SMALL_H
        // bytes and dispatches `i < SMALL_H.div_ceil(TILE_ROWS)`, so every
        // tile is in bounds; tiles cover disjoint rows, and the caller's
        // `&mut` borrow of `lum` is held until the dispatch returns.
        let out = unsafe {
            core::slice::from_raw_parts_mut((ctx.lum as *mut u8).add(oy0 * SMALL_W), rows * SMALL_W)
        };
        ctx.frame.rows(out, oy0);
    }

    /// The script picture for one stream frame, `SMALL_W x SMALL_H`
    /// luminance, rendered in row tiles on the worker pool.  Returns whether
    /// the pool took it; otherwise it was rendered here, serially.
    ///
    /// Board gate G0, 2026-11-23: the serial render measured 14.07 ms on the
    /// boot A55 against a 4 ms budget, with RGA2 inside its own (9.6 ms for
    /// the 4K fill).  The picture is a pure function of the frame terms and
    /// the pixel position, so tiles are bit-identical to the serial render
    /// (host test `frame_rendered_in_row_tiles_equals_the_whole_frame`).
    /// A single-core image, `npu pool off`, or a pool job already in flight
    /// all fall back to the serial render.
    pub fn render_small(
        lum: &mut [u8],
        style: endo_demo::Style,
        frame_no: u32,
        phase: u32,
        phases: u32,
        seed: u32,
    ) -> bool {
        if lum.len() < SMALL_W * SMALL_H {
            return false;
        }
        let ctx = TileCtx {
            frame: endo_demo::Frame::new(SMALL_W, SMALL_H, style, frame_no, phase, phases, seed),
            lum: lum.as_mut_ptr() as usize,
        };
        let pooled = crate::kernel::llm_workers::parallel_for_each(
            SMALL_H.div_ceil(TILE_ROWS),
            1,
            2,
            &ctx,
            render_tile,
        )
        .is_ok();
        if !pooled {
            ctx.frame.rows(&mut lum[..SMALL_W * SMALL_H], 0);
        }
        pooled
    }

    /// Render + colour + boxes for one stream frame into `b.small`.
    pub fn draw_small(
        b: &mut Buffers,
        style: endo_demo::Style,
        lut: &[u32; 256],
        frame_no: u32,
        phase: u32,
        phases: u32,
        seed: u32,
    ) {
        render_small(b.lum, style, frame_no, phase, phases, seed);
        for (d, &v) in b.small.iter_mut().zip(b.lum.iter()) {
            *d = lut[usize::from(v)];
        }
        // No boxes here: they go into the display copy after the scale
        // (`draw_boxes_display`), never into this source picture.
        let _ = (style, frame_no);
    }

    struct Span {
        min: u64,
        max: u64,
        sum: u64,
        n: u64,
    }

    impl Span {
        fn new() -> Span {
            Span {
                min: u64::MAX,
                max: 0,
                sum: 0,
                n: 0,
            }
        }
        fn add(&mut self, us: u64) {
            self.min = self.min.min(us);
            self.max = self.max.max(us);
            self.sum += us;
            self.n += 1;
        }
        fn avg(&self) -> u64 {
            self.sum / self.n.max(1)
        }
        fn line(&self, uart: &mut crate::drivers::uart::Uart, what: &str) {
            uart.write_line(&alloc::format!(
                "monitor video bench: {what}  min {} avg {} max {} us",
                if self.n == 0 { 0 } else { self.min },
                self.avg(),
                self.max
            ));
        }
    }

    /// Gate G0 (spec "Gates on the board"): is RGA2 fast enough to fill a 4K
    /// stream frame inside a 60 Hz period, and is the script render cheap
    /// enough to share a core with the vitals?  Nothing about 4K60 is
    /// assumed until this has run on silicon.
    pub fn bench(uart: &mut crate::drivers::uart::Uart) {
        const ITERS: u32 = 100;
        let Some(b) = buffers() else {
            uart.write_line(
                "monitor video bench: FAILED: no stream buffers (64 MiB contiguous below 4 GiB)",
            );
            return;
        };
        let style = endo_demo::Style::Gi;
        let lut = endo_demo::lut(endo_demo::Palette::Gi);

        let (mut render, mut colour) = (Span::new(), Span::new());
        let mut pooled = 0u32;
        for i in 0..ITERS {
            // A frame with a lesion in view, stepping the phase, so the cost
            // measured includes the lesion shading and the box outlines.
            let (frame_no, phase) = (300 + i / 6, i % 6);
            let t0 = now_us();
            pooled += u32::from(render_small(b.lum, style, frame_no, phase, 6, 41));
            let t1 = now_us();
            for (d, &v) in b.small.iter_mut().zip(b.lum.iter()) {
                *d = lut[usize::from(v)];
            }
            // Boxes are drawn into the display copy, not this picture
            // (source-image integrity): their cost is not in this figure.
            let t2 = now_us();
            render.add(t1 - t0);
            colour.add(t2 - t1);
        }
        render.line(uart, "render 480x360  ");
        // Which render the figure above is: the pool, or this core alone
        // (single-core image, `npu pool off`, or no worker assigned).
        uart.write_line(&alloc::format!(
            "monitor video bench: render on the worker pool {pooled}/{ITERS} frames ({} workers)",
            crate::kernel::llm_workers::worker_count()
        ));
        colour.line(uart, "colour          ");

        let mut rga4k_avg = u64::MAX;
        for (dw, dh, name) in [
            (2880u32, 2160u32, "rga 480x360->2880x2160"),
            (1920, 1440, "rga 480x360->1920x1440"),
            (1440, 1080, "rga 480x360->1440x1080"),
        ] {
            // Centred in the 16:9 stream frame, as the producer places it.
            let frame_w = dh * 16 / 9;
            let dx = (frame_w - dw) / 2;
            let mut span = Span::new();
            let mut failed = false;
            for _ in 0..ITERS {
                let t0 = now_us();
                if !rga::blit_submit(
                    b.small_pa,
                    SMALL_W * 4,
                    SMALL_W as u32,
                    SMALL_H as u32,
                    b.stream_pa[0],
                    STREAM_STRIDE_BYTES,
                    dx,
                    0,
                    dw,
                    dh,
                ) {
                    failed = true;
                    break;
                }
                // 200 ms is an order of magnitude past any plausible job.
                while rga::busy() {
                    if now_us() - t0 > 200_000 {
                        failed = true;
                        break;
                    }
                    core::hint::spin_loop();
                }
                if failed {
                    break;
                }
                span.add(now_us() - t0);
            }
            if failed {
                uart.write_line(&alloc::format!(
                    "monitor video bench: {name}  FAILED (rga2 refused or timed out)"
                ));
            } else {
                span.line(uart, name);
                if dh == 2160 {
                    rga4k_avg = span.avg();
                }
            }
        }
        // Each half named: the 2026-11-23 board run passed RGA2 and failed
        // the render, and one FAIL word did not say which.
        let rga_ok = rga4k_avg <= 12_000;
        let cpu_ok = render.avg() + colour.avg() <= 4_000;
        let word = |ok: bool| if ok { "ok" } else { "TOO SLOW" };
        uart.write_line(&alloc::format!(
            "monitor video bench: G0 {} (rga4k avg <= 12000 us: {}; render+colour avg <= 4000 us: {})",
            if rga_ok && cpu_ok { "PASS" } else { "FAIL" },
            word(rga_ok),
            word(cpu_ok)
        ));
    }

    /// A grid of 120-px coloured tiles with white seams, so ANY sub-rectangle
    /// of the buffer is recognisable on screen; `variant` rotates the tile
    /// colours, which makes a flip between the two buffers (and a tear across
    /// one) obvious to the eye.
    fn paint_card(pa: usize, variant: u32) {
        const TILE: usize = 120;
        const COLORS: [u32; 6] = [
            0xFFC0_3030,
            0xFF30_A040,
            0xFF30_50C0,
            0xFFC0_A020,
            0xFF90_30B0,
            0xFF20_A0A0,
        ];
        // SAFETY: `pa` is one of the stream buffers from `buffers()`:
        // identity-mapped, MAX_W * MAX_H pixels, used from this thread only.
        let px = unsafe { core::slice::from_raw_parts_mut(pa as *mut u32, MAX_W * MAX_H) };
        for y in 0..MAX_H {
            let row = &mut px[y * MAX_W..(y + 1) * MAX_W];
            for (x, p) in row.iter_mut().enumerate() {
                *p = if x % TILE < 4 || y % TILE < 4 {
                    0xFFFF_FFFF
                } else {
                    COLORS[(x / TILE + y / TILE + variant as usize) % COLORS.len()]
                };
            }
        }
        crate::arch::aarch64::flush_data_cache_range(pa, pa + STREAM_STRIDE_BYTES * MAX_H);
    }

    fn hold(ms: u64) {
        let t = crate::drivers::timer::Timer::new();
        let mut left = ms;
        while left > 0 {
            let step = left.min(100);
            t.delay_ms(step);
            crate::drivers::wdt::pet();
            left -= step;
        }
    }

    /// Gate G1 (spec "Gates on the board"): does the VOP2 overlay window show
    /// a buffer above the UI, position it, scale it both ways, and flip
    /// between two buffers at the frame boundary?  The operator reports what
    /// is on the panel after each printed step.
    pub fn overlay_test(uart: &mut crate::drivers::uart::Uart, flip: bool) {
        let Some(b) = buffers() else {
            uart.write_line("monitor video overlay-test: FAILED: no stream buffers");
            return;
        };
        let (a, bpa) = (b.stream_pa[0], b.stream_pa[1]);
        paint_card(a, 0);
        paint_card(bpa, 3);
        // (label, src_w, src_h, dst_x, dst_y, dst_w, dst_h)
        let steps: [(&str, u32, u32, u32, u32, u32, u32); 4] = [
            ("1: 640x360 1:1 at (0,0)", 640, 360, 0, 0, 640, 360),
            (
                "2: 1920x1080 -> 1280x720 at (200,150), down 1.5x",
                1920,
                1080,
                200,
                150,
                1280,
                720,
            ),
            (
                "3: 3840x2160 -> 960x540 at (200,150), down 4x (gt4)",
                3840,
                2160,
                200,
                150,
                960,
                540,
            ),
            (
                "4: 480x360 -> 1440x1080 at (200,0), up 3x",
                480,
                360,
                200,
                0,
                1440,
                1080,
            ),
        ];
        for (label, sw, sh, dx, dy, dw, dh) in steps {
            let ok = ovl::show(a, MAX_W as u32, sw, sh, dx, dy, dw, dh);
            uart.write_line(&alloc::format!(
                "monitor video overlay-test: step {label}  window={}  {}",
                ovl::window().unwrap_or("none"),
                if ok { "shown, 3 s" } else { "REFUSED" }
            ));
            if ok {
                hold(3_000);
            }
        }
        if flip {
            // Step 3's geometry, alternating the two cards at every frame
            // boundary for 5 s.
            let ok = ovl::show(a, MAX_W as u32, 3840, 2160, 200, 150, 960, 540);
            let (mut flips, mut latched, mut missed) = (0u32, 0u32, 0u32);
            if ok {
                let t0 = now_us();
                let mut front_a = true;
                while now_us() - t0 < 5_000_000 {
                    front_a = !front_a;
                    ovl::flip(if front_a { a } else { bpa });
                    flips += 1;
                    let f0 = now_us();
                    let mut got = false;
                    while now_us() - f0 < 100_000 {
                        if ovl::flip_latched() {
                            got = true;
                            break;
                        }
                        core::hint::spin_loop();
                    }
                    if got {
                        latched += 1;
                    } else {
                        missed += 1;
                    }
                    crate::drivers::wdt::pet();
                }
            }
            uart.write_line(&alloc::format!(
                "monitor video overlay-test: flips {flips} latched {latched} missed {missed}{}",
                if ok { "" } else { "  (REFUSED)" }
            ));
        }
        ovl::hide();
        uart.write_line("monitor video overlay-test: overlay off");
    }
}

#[cfg(all(target_os = "none", feature = "rga-2d"))]
pub use hw::{bench, buffers, draw_small, overlay_test};

/// Builds without RGA2 (QEMU, host): no stream buffers exist, the stream
/// runs on the `simulated` path.
#[cfg(not(all(target_os = "none", feature = "rga-2d")))]
pub fn buffers() -> Option<&'static mut Buffers> {
    None
}

#[cfg(not(all(target_os = "none", feature = "rga-2d")))]
pub fn bench(uart: &mut crate::drivers::uart::Uart) {
    uart.write_line("monitor video bench: needs RGA2");
}

#[cfg(not(all(target_os = "none", feature = "rga-2d")))]
pub fn overlay_test(uart: &mut crate::drivers::uart::Uart, _flip: bool) {
    uart.write_line("monitor video overlay-test: needs the RK3588 display");
}

/// The VOP2 video overlay window, or inert stand-ins on builds without the
/// native RK3588 display driver (same `cfg` as `drivers::vop2_rk3588`).
pub mod ovl {
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    ))]
    pub use crate::drivers::vop2_rk3588::{
        video_overlay_flip as flip, video_overlay_flip_latched as flip_latched,
        video_overlay_geometry_is as geometry_is, video_overlay_hide as hide,
        video_overlay_on as on, video_overlay_show as show, video_overlay_window as window,
    };

    #[cfg(not(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )))]
    mod none {
        #[allow(clippy::too_many_arguments)]
        pub fn show(_: usize, _: u32, _: u32, _: u32, _: u32, _: u32, _: u32, _: u32) -> bool {
            false
        }
        pub fn geometry_is(_: u32, _: u32, _: u32, _: u32, _: u32, _: u32) -> bool {
            false
        }
        pub fn flip(_: usize) {}
        pub fn flip_latched() -> bool {
            true
        }
        pub fn hide() {}
        pub fn on() -> bool {
            false
        }
        pub fn window() -> Option<&'static str> {
            None
        }
    }
    #[cfg(not(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )))]
    pub use none::*;

    /// Whether the overlay window can scale `src` to `dst` (pure).
    pub fn scale_ok(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> bool {
        crate::drivers::vop2_planes::esmart_scale(src_w, src_h, dst_w, dst_h).is_some()
    }
}

// ── The running stream ──────────────────────────────────────────────────────

use super::demo_stream_fmt::{self as fmt, Core, Do, Format, Path, Place, Stats};
use super::endo_demo;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

/// Monotonic microseconds (the architected counter).
pub fn now_us() -> u64 {
    let f = crate::arch::aarch64::counter_frequency_hz().max(1);
    (u128::from(crate::arch::aarch64::counter_value()) * 1_000_000 / u128::from(f)) as u64
}

/// What `vitals::stream_source` reports: the scenario's stream offer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Source {
    pub bed: usize,
    pub cat_idx: usize,
    pub style: endo_demo::Style,
    /// 10 fps frame number last published on the bus.
    pub frame_no: u32,
    /// The scenario's starting format.
    pub format: Format,
    pub seed: u32,
}

/// What a `video` widget needs to show the stream.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct View {
    pub format: Format,
    pub path: Path,
    /// Stream buffer to show (0 on the simulated path) and the small
    /// coloured picture, both physical; stride [`STREAM_STRIDE_BYTES`] /
    /// `SMALL_W * 4`.
    pub front_pa: usize,
    pub small_pa: usize,
    /// Where the 4:3 picture sits inside the 16:9 stream frame.
    pub pic: Place,
    pub style: endo_demo::Style,
    /// Script frame of the picture on screen (for the lesion labels).
    pub frame_no: u32,
    /// Counts frames shown; a change means "redraw".
    pub seq: u32,
    pub shown_x10: u32,
    pub source_1080: bool,
}

struct Run {
    key: (usize, usize),
    style: endo_demo::Style,
    seed: u32,
    lut: [u32; 256],
    core: Core,
    path: Path,
    /// Bus frame number and stream frames produced since it last changed
    /// (the sub-frame phase).
    bus_frame: u32,
    since: u32,
    /// Frame number of the frame in the pipeline / on screen.
    pending_frame: u32,
    shown_frame: u32,
    seq: u32,
    /// Simulated path: the 320x240 script picture the widget upscales.
    lum: alloc::vec::Vec<u8>,
    render_us: u64,
    colour_us: u64,
}

static RUN: Mutex<Option<Run>> = Mutex::new(None);
/// The VOP2 overlay path is opt-in until board gate G1 has passed
/// (`monitor video overlay on`; RAM only).  A wrong overlay register on a
/// running display can drop the live plane, and this is a medical GUI: the
/// default is the RGA2 blit into the pane.
static OVERLAY_ENABLED: AtomicBool = AtomicBool::new(false);
/// RGA2 refused a job it should have taken: stay on the CPU path this boot.
static RGA_FAILED: AtomicBool = AtomicBool::new(false);

pub fn overlay_enable(on: bool) {
    OVERLAY_ENABLED.store(on, Ordering::Release);
    if !on {
        ovl::hide();
    }
}

pub fn overlay_enabled() -> bool {
    OVERLAY_ENABLED.load(Ordering::Acquire)
}

/// Byte offset into a stream buffer of the source rectangle the overlay
/// shows (non-zero for a `fit=cover` crop); the producer's flips add it.
static OVL_OFFSET: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Put the overlay window on `dst`, showing `src` of the stream frame.
/// Cheap when it already is there.  False when the overlay cannot be used
/// (not a hardware path, no free window, out of scale range): the caller
/// draws the pane another way.
pub fn overlay_place(view: &View, src: Place, dst: Place) -> bool {
    if view.path != Path::Overlay || view.front_pa == 0 || src.x < 0 || src.y < 0 {
        return false;
    }
    let (Ok(dx), Ok(dy)) = (u32::try_from(dst.x), u32::try_from(dst.y)) else {
        return false;
    };
    let off = src.y as usize * STREAM_STRIDE_BYTES + src.x as usize * 4;
    if OVL_OFFSET.load(Ordering::Acquire) == off
        && ovl::geometry_is(src.w, src.h, dx, dy, dst.w, dst.h)
    {
        return true;
    }
    OVL_OFFSET.store(off, Ordering::Release);
    ovl::show(
        view.front_pa + off,
        MAX_W as u32,
        src.w,
        src.h,
        dx,
        dy,
        dst.w,
        dst.h,
    )
}

fn palette_of(style: endo_demo::Style) -> endo_demo::Palette {
    use endo_demo::{Palette as P, Style as S};
    match style {
        S::Gi => P::Gi,
        S::Uro => P::Uro,
        S::Gastro => P::Gastro,
        S::Colon => P::Colon,
        S::Cysto => P::Cysto,
        S::Turbt => P::Turbt,
        S::Turp => P::Turp,
    }
}

fn pic_of(f: Format) -> Place {
    let (w, h) = f.res.dims();
    fmt::fit(SMALL_W as u32, SMALL_H as u32, w, h, false)
}

fn start_path() -> Path {
    if RGA_FAILED.load(Ordering::Acquire) || buffers().is_none() {
        Path::Simulated
    } else if overlay_enabled() {
        Path::Overlay
    } else {
        Path::Rga
    }
}

/// RGA2 (or the buffers) cannot be used: the stream carries on as a CPU
/// upscale and says so in its tag.  One note, not one per frame.
pub fn latch_simulated(reason: &'static str) {
    if !RGA_FAILED.swap(true, Ordering::AcqRel) {
        crate::kernel::console_log::status_note(&alloc::format!(
            "monitor video: {reason}; the stream continues on the simulated (CPU) path"
        ));
    }
    ovl::hide();
    if let Some(run) = RUN.lock().as_mut() {
        run.path = Path::Simulated;
    }
}

/// The operator's format choice (`monitor video <res> <fps>`), RAM only.
/// It overrides the scenario's starting format on the next stream start and
/// is applied at once to a running stream.  The console is blocked while a
/// monitor window is open on it, so the usual order is: choose, then open.
static SELECTED: Mutex<Option<Format>> = Mutex::new(None);
/// `monitor video off`: no stream is produced; the panes show their 10 fps
/// bus frame as before the feature existed.
static DISABLED: AtomicBool = AtomicBool::new(false);
/// Figures of the stream that last stopped, so the rate can be read at the
/// console AFTER the window was closed (the board acceptance table).
static LAST: Mutex<Option<(Stats, Path, u64, u64)>> = Mutex::new(None);

/// Stop the stream: overlay off first, then forget the run (keeping its
/// last figures).  The buffers stay allocated for the next start.
pub fn stop() {
    ovl::hide();
    let mut guard = RUN.lock();
    if let Some(r) = guard.as_ref() {
        *LAST.lock() = Some((r.core.stats(now_us()), r.path, r.render_us, r.colour_us));
    }
    *guard = None;
}

/// Choose the stream format and (re-)enable the stream.  Returns the path of
/// the running stream when one is running (the switch is live), else `None`
/// (the choice applies when a video preset next opens).
pub fn select(f: Format) -> Option<Path> {
    *SELECTED.lock() = Some(f);
    DISABLED.store(false, Ordering::Release);
    // The overlay shows the old geometry until the widget re-places it.
    ovl::hide();
    RUN.lock().as_mut().map(|run| {
        run.core.set_format(f, now_us());
        run.path
    })
}

pub fn selected() -> Option<Format> {
    *SELECTED.lock()
}

/// `monitor video off`.
pub fn disable() {
    DISABLED.store(true, Ordering::Release);
    stop();
}

pub fn disabled() -> bool {
    DISABLED.load(Ordering::Acquire)
}

/// Figures of the stream that last stopped.
pub fn last() -> Option<(Stats, Path, u64, u64)> {
    *LAST.lock()
}

pub fn wait_us(now_us: u64) -> Option<u64> {
    RUN.lock().as_ref().map(|r| r.core.wait_us(now_us))
}

/// `(stats, path, render us, colour us)` of the running stream.
pub fn stats() -> Option<(Stats, Path, u64, u64)> {
    RUN.lock()
        .as_ref()
        .map(|r| (r.core.stats(now_us()), r.path, r.render_us, r.colour_us))
}

/// True while a stream is being produced (the board-only test verbs refuse
/// to run over it: they rewrite the stream buffers and hold the GUI thread).
pub fn running() -> bool {
    RUN.lock().is_some()
}

/// The stream as seen by the `video` widget bound to (`bed`, `cat_idx`).
pub fn running_for(bed: usize, cat_idx: usize) -> Option<View> {
    let guard = RUN.lock();
    let r = guard.as_ref().filter(|r| r.key == (bed, cat_idx))?;
    let f = r.core.format();
    // `front_pa` is 0 until a frame of this run and format has been flipped
    // to (final review I1): the pane then shows black, not a stale picture.
    let (front_pa, small_pa) = match (r.path, buffers()) {
        (Path::Simulated, _) | (_, None) => (0, 0),
        (_, Some(b)) if r.core.front_valid() => (b.stream_pa[r.core.front()], b.small_pa),
        (_, Some(_)) => (0, 0),
    };
    Some(View {
        format: f,
        path: r.path,
        front_pa,
        small_pa,
        pic: pic_of(f),
        style: r.style,
        frame_no: r.shown_frame,
        seq: r.seq,
        shown_x10: r.core.stats(now_us()).shown_x10,
        source_1080: false,
    })
}

/// Simulated path: copy the current 320x240 script picture into `dst`
/// (the widget's frame buffer).  False when there is none.
pub fn copy_lum(dst: &mut alloc::vec::Vec<u8>) -> bool {
    match RUN.lock().as_ref() {
        Some(r) if !r.lum.is_empty() => {
            dst.clear();
            dst.extend_from_slice(&r.lum);
            true
        }
        _ => false,
    }
}

/// The scripted finding boxes, drawn into the picture area of stream buffer
/// `pa` after RGA2 scaled the source picture into it (source-image
/// integrity, 2026-12-10: the source picture `small` is never drawn on;
/// RGA2 rewrites the picture area every frame, so boxes never pile up).
/// Only the written spans are flushed.
#[cfg(all(target_os = "none", feature = "rga-2d"))]
fn draw_boxes_display(
    pa: usize,
    pic: Place,
    style: crate::kernel::endo_demo::Style,
    frame_no: u32,
) {
    // SAFETY: as `write_bars`: a stream buffer from `buffers()`, MAX_W x
    // MAX_H, identity-mapped; GUI thread only.
    let px = unsafe { core::slice::from_raw_parts_mut(pa as *mut u32, MAX_W * MAX_H) };
    let mut touched = |y: usize, x0: usize, x1: usize| {
        let a = pa + (y * MAX_W + x0) * 4;
        crate::arch::aarch64::flush_data_cache_range(a, a + (x1 - x0) * 4);
    };
    crate::kernel::endo_demo::draw_boxes(
        px,
        MAX_W,
        pic.x.max(0) as usize,
        pic.y.max(0) as usize,
        pic.w as usize,
        pic.h as usize,
        style,
        frame_no,
        &mut touched,
    );
}

/// Black bars beside the picture, rows `0..h` of stream buffer `pa`.
#[cfg(all(target_os = "none", feature = "rga-2d"))]
fn write_bars(pa: usize, f: Format, pic: Place) {
    let (w, h) = f.res.dims();
    let (w, h) = (w as usize, h as usize);
    let (l, r) = (
        pic.x.max(0) as usize,
        (pic.x.max(0) as usize + pic.w as usize).min(w),
    );
    // SAFETY: `pa` is a stream buffer from `buffers()` (MAX_W x MAX_H,
    // identity-mapped), `w <= MAX_W`, `h <= MAX_H`; GUI thread only.
    let px = unsafe { core::slice::from_raw_parts_mut(pa as *mut u32, MAX_W * MAX_H) };
    for y in 0..h {
        let row = &mut px[y * MAX_W..y * MAX_W + w];
        row[..l].fill(0xFF00_0000);
        row[r..].fill(0xFF00_0000);
    }
    crate::arch::aarch64::flush_data_cache_range(pa, pa + STREAM_STRIDE_BYTES * h);
}

/// Drive the stream.  Called once per GUI poll, on the GUI thread, with what
/// the scenario currently offers (`None` = nothing to stream).
pub fn tick(now_us: u64, src: Option<Source>) {
    let Some(src) = src.filter(|_| !disabled()) else {
        if RUN.lock().is_some() {
            stop();
        }
        return;
    };
    let mut guard = RUN.lock();
    let fresh = !matches!(guard.as_ref(), Some(r) if r.key == (src.bed, src.cat_idx) && r.style == src.style);
    if fresh {
        ovl::hide();
        let path = start_path();
        *guard = Some(Run {
            key: (src.bed, src.cat_idx),
            style: src.style,
            seed: src.seed,
            lut: endo_demo::lut(palette_of(src.style)),
            core: Core::new(selected().unwrap_or(src.format), now_us),
            path,
            bus_frame: src.frame_no,
            since: 0,
            pending_frame: src.frame_no,
            shown_frame: src.frame_no,
            seq: 0,
            lum: alloc::vec::Vec::new(),
            render_us: 0,
            colour_us: 0,
        });
    }
    let Some(run) = guard.as_mut() else {
        return;
    };
    // The overlay switch can change while a stream runs.
    if run.path != Path::Simulated {
        run.path = if overlay_enabled() {
            Path::Overlay
        } else {
            Path::Rga
        };
    }
    if src.frame_no != run.bus_frame {
        run.bus_frame = src.frame_no;
        run.since = 0;
    }
    let hw = run.path != Path::Simulated;
    #[cfg(all(target_os = "none", feature = "rga-2d"))]
    let rga_busy = hw && crate::drivers::rga_rk3588::busy();
    #[cfg(not(all(target_os = "none", feature = "rga-2d")))]
    let rga_busy = false;
    let latched = !ovl::on() || ovl::flip_latched();
    match run.core.step(now_us, rga_busy, latched) {
        Do::Nothing => {}
        Do::Abort => {
            #[cfg(all(target_os = "none", feature = "rga-2d"))]
            crate::drivers::rga_rk3588::reset();
            drop(guard);
            latch_simulated("an RGA2 stream job did not finish in 200 ms (engine reset)");
        }
        Do::Render { back } => {
            let f = run.core.format();
            let n = fmt::phases(f.fps);
            let phase = run.since.min(n - 1);
            run.since += 1;
            run.pending_frame = run.bus_frame;
            let t0 = self::now_us();
            let mut ok = true;
            if hw {
                #[cfg(all(target_os = "none", feature = "rga-2d"))]
                if let Some(b) = buffers() {
                    hw::render_small(b.lum, run.style, run.bus_frame, phase, n, run.seed);
                    let t1 = self::now_us();
                    for (d, &v) in b.small.iter_mut().zip(b.lum.iter()) {
                        *d = run.lut[usize::from(v)];
                    }
                    let pic = pic_of(f);
                    if run.core.bars_dirty(back) {
                        write_bars(b.stream_pa[back], f, pic);
                    }
                    run.render_us = t1 - t0;
                    run.colour_us = self::now_us() - t1;
                    ok = crate::drivers::rga_rk3588::blit_submit(
                        b.small_pa,
                        SMALL_W * 4,
                        SMALL_W as u32,
                        SMALL_H as u32,
                        b.stream_pa[back],
                        STREAM_STRIDE_BYTES,
                        pic.x.max(0) as u32,
                        pic.y.max(0) as u32,
                        pic.w,
                        pic.h,
                    );
                }
            } else {
                // Allocated on the first simulated frame (a hardware path
                // never needs it; a later latch to `simulated` does).
                run.lum.resize(endo_demo::W * endo_demo::H, 0);
                endo_demo::render_sized(
                    &mut run.lum,
                    endo_demo::W,
                    endo_demo::H,
                    run.style,
                    run.bus_frame,
                    phase,
                    n,
                    run.seed,
                );
                run.render_us = self::now_us() - t0;
                run.colour_us = 0;
            }
            run.core.submitted(ok, self::now_us());
            if !ok {
                // The engine was idle (the core checked) and the geometry
                // is one the format table guarantees: RGA2 itself failed.
                drop(guard);
                latch_simulated("RGA2 refused a stream frame");
            }
        }
        Do::Flip { to } => {
            run.seq = run.seq.wrapping_add(1);
            run.shown_frame = run.pending_frame;
            // The scale into this buffer is finished (the core only flips
            // after RGA2 went idle): draw the boxes into the DISPLAY copy.
            #[cfg(all(target_os = "none", feature = "rga-2d"))]
            if hw {
                if let Some(b) = buffers() {
                    draw_boxes_display(
                        b.stream_pa[to],
                        pic_of(run.core.format()),
                        run.style,
                        run.shown_frame,
                    );
                }
            }
            if hw && ovl::on() {
                if let Some(b) = buffers() {
                    ovl::flip(b.stream_pa[to] + OVL_OFFSET.load(Ordering::Acquire));
                }
            }
        }
    }
}
