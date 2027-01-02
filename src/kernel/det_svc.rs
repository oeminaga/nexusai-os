//! Real-time detection service (2026-12-09, M1 of
//! docs/superpowers/specs/2026-12-09-realtime-4k-detection-design.md): the
//! glue that drives the pure leaves `det_pipeline` (frame slots),
//! `det_tiles` (tile grid + scheduler) and `det_decode` (YOLO decode, NMS)
//! with a frame source, a scaler and an `NXGraph` detector.
//!
//! Pump-driven, never blocking:
//!  * `tick(origin)` is called from `svc::service_pump`.  It takes the state
//!    with `try_lock` only (a console verb holding it skips this tick) and
//!    does at most `TICK_BUDGET_MS` of detection work, one model input at a
//!    time, so the console, the network and the GUI keep their turn.
//!  * Capture is never waited on: a new frame goes into a Free slot
//!    (`Slots::on_capture`), and the detector always takes the NEWEST Ready
//!    frame; older ones are dropped and counted.
//!  * The scaler is never waited on: on RK3588 a tile crop+scale is an RGA2
//!    job submitted with `blit_submit` and polled with `busy` on later ticks
//!    (refused or busy = try again next tick, or the CPU path when RGA2
//!    refuses the geometry); on QEMU `img_ops::crop_rows` / `resize_rows` do
//!    it on the CPU.
//!  * Detection work runs only from the main loop, the GUI event loop and the
//!    `MicroPython` VM hook - never inside an LLM per-layer callback (the NPU
//!    is not re-entrant) or a client wait.
//!
//! Per frame: one COARSE whole-frame pass plus K full-resolution tiles
//! (`det_tiles::Scheduler`: tiles near the last frame's boxes first, the rest
//! round-robin).  Every input is letterboxed (never stretched), decoded with
//! the shared `det_decode::{SCORE_MIN, IOU_MAX}` (score overridable with
//! `score=`), and the merged frame ALWAYS goes through the final class-wise
//! `nms` before it is published with the `seq` of the frame it describes.
//!
//! Medical-grade timing (spec "Timing"): a published result older than
//! `STALE_MS` (500 ms, age = now - capture time, computed at READ time) is
//! withdrawn - `latest()` returns None and `latest_or_reason()` says why -
//! never shown as current.  When no frame completes detection for
//! `STALE_MS` while on, `detect status` reports `AI PAUSED`; the picture is
//! never held for the detector.
//!
//! Memory: every buffer (three frame slots, the scaler staging, the crop
//! buffer, the model input) is taken at `detect on` and given back at
//! `detect off`; the per-frame path allocates nothing in this module.
//! (The `NXGraph` executor's own per-op scratch is outside this module: see
//! the M1 report's concerns.)
//!
//! Segmentation (`tasks=det,seg`, M1 Task 8): a second `NXGraph` model
//! (`segmodel=`) runs once per frame on the COARSE whole-frame input (never
//! per tile; CPU letterbox + nearest resize from the frame slot) as the last
//! job of the frame, its logits `[1, C, 90, 160]` reduced by
//! `det_seg::decode_classes` into a preallocated `MaskSet` (two of them,
//! taken at `on`, swapped on publish - nothing per frame).  A seg result
//! carries the frame's `seq` and capture time and follows the same rules as
//! the detections: withdrawn after `STALE_MS`, its own `AI PAUSED` line, a
//! failed seg run (or a non-finite logit) is never published and is counted
//! in seg `failed` only - the frame's detections still publish.  No mask
//! data is ever printed or logged (status shows seq/age/counts only).
//!
//! Descriptive text (`tasks=det,txt` / `det,seg,txt`, M1 Task 9): a
//! `det_caption::CaptionBackend` runs on the COARSE input of the newest
//! frame whose detections published, at most once per `txtevery_ms`
//! (default 100, minimum 100).  Lowest priority: it runs only at a frame
//! boundary (no frame job in flight - the frame's detections are published
//! and its seg job, when due, has run) and ends that pump tick, so it never
//! delays a publish or splits a frame's det/seg work.  The coarse input is
//! copied into the text buffer (taken at `on`) only when a run is due.  A
//! caption carries the frame's `seq` and capture time and is withdrawn after
//! `det_caption::stale_ms(every)` = max(500 ms, 3 x every); a failed run (or
//! empty text) is never published.  The TEXT is never logged or printed by
//! `detect status` (seq / age / length only); `detect caption` prints it on
//! the local console through the untee'd `write_echo`.  No model backend
//! exists yet: only the test-only stub (`fault-injection`); without it
//! `tasks=...,txt` is refused.
//!
//! Logs: only on/off are audited (`AuditAction::Detect`, model sha256 prefix)
//! and one interaction-log session row with counts is written at off.  No
//! box coordinate is ever logged or printed by `detect status` (the console
//! tee persists console output to /var/log/console.log, and a box can
//! describe a patient).
//!
//! SP1: everything here runs on core 0 (the pump never runs off core 0);
//! no secondary core is used.  Board-unverified (camera/HDMI sources, RGA2
//! tile path, NPU detector time).

use alloc::boxed::Box as HBox;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use spin::Mutex;

use super::audit::{audit_log, AuditAction, AuditResult};
use super::det_caption::{self, Caption, CaptionBackend, RAW_CAP};
use super::det_decode::{self, Letterbox, IOU_MAX};
use super::det_pipeline::{self as dp, CopyPlan, Detections, LivePairs, LivePoll, Slots, Stats};
use super::det_seg::{self, MaskSet, MAP_H, MAP_W};
use super::det_tiles::{self, Rect, Scheduler, TileGrid, MAX_PER_FRAME, MAX_TILES};
use super::live_pane::RateMeter;
use super::nxgraph::{Int8CpuBackend, Int8Family, NxModel};
use super::nxgraph_npu::NxNpuBackend;
use super::svc_policy::PumpOrigin;

/// A published result older than this is withdrawn; no detection for this
/// long while on = `AI PAUSED`.
pub const STALE_MS: u64 = 500;
/// Full-resolution tile side and overlap in SOURCE pixels (4K = 7x4 = 28).
pub const TILE: u32 = 640;
pub const OVERLAP: u32 = 64;
/// Defaults of `tiles=` and `segevery=` (with the argument parser).
pub use super::det_args::{DEFAULT_SEG_EVERY, DEFAULT_TILES};
/// Frame slots (triple buffering, `det_pipeline` needs >= 3).
const SLOTS: usize = 3;
/// Slot pixel format: XRGB8888 little-endian (bytes B, G, R, X) - RGA2's
/// ARGB8888, so on RK3588 a tile is cut and scaled straight from the slot.
const BPP: usize = 4;
/// Detection work per tick (one model input at a time, checked between).
const TICK_BUDGET_MS: u64 = 15;
/// Upper bound of a UVC frame interval for the capture stamp (5 fps).
const UVC_PERIOD_UB_MS: u64 = 200;
/// `source=view` on the HDMI input: upper bound of one frame period (24 fps).
const VIEW_PERIOD_UB_MS: u64 = 42;
/// Picture of the published frame for an NXUI `video src=detect` pane
/// (2026-12-09, Task 11 fix round 1): 8-bit luma, 16:9 like every source.
pub const PREVIEW_W: usize = 320;
pub const PREVIEW_H: usize = 180;
/// Synthetic source frame period (30 fps).
const SYNTH_PERIOD_MS: u64 = 33;
/// Largest model file read at `detect on`.
const MODEL_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Largest model input side accepted (staging buffer bound).
const MODEL_IN_MAX: u32 = 1280;
/// Synthetic moving square side (source pixels).
const SQUARE: u32 = 160;

/// Where frames come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// USB UVC capture dongle (MJPEG via the hardware JPEG decoder).
    Camera,
    /// RK3588 on-chip HDMI-RX.
    Hdmi,
    /// Deterministic generated frames (QEMU and bench): a horizontal
    /// gradient with a bright square that moves every frame.
    Synthetic { w: u32, h: u32 },
    /// The picture an app is already showing (2026-12-19): the frames of
    /// the OPEN camera, taken after the viewer read them and never read
    /// here.  The HDMI receiver has one owner, so this is the only way to
    /// analyse a picture while `camera stream` or a live view shows it.
    /// The camera is not opened and not closed by the detector; no frames
    /// while nobody shows the picture.
    View,
}

/// Where the model runs (`run=`, 2026-12-19).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exec {
    /// In slices on core 0 (the pump), with the NPU backend where the
    /// build has one.  One model input is never split, so the picture and
    /// the console wait for the longest single run.
    Inline,
    /// On a worker core (`bg_job`), CPU int8 arithmetic (`Int8CpuBackend`,
    /// the twin of the NPU's W8A8 math).  Core 0 only posts and collects:
    /// nothing waits for the model, whatever its size.
    Core,
}

impl Exec {
    pub fn name(self) -> &'static str {
        match self {
            Exec::Inline => "inline",
            Exec::Core => "core",
        }
    }

    /// Parse a `run=` value.
    pub fn parse(s: &str) -> Option<Exec> {
        match s {
            "inline" => Some(Exec::Inline),
            "core" => Some(Exec::Core),
            _ => None,
        }
    }
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::Camera => "camera",
            Source::Hdmi => "hdmi",
            Source::Synthetic { w: 3840, .. } => "synth4k",
            Source::Synthetic { .. } => "synth1080",
            Source::View => "view",
        }
    }

    /// Parse a `source=` value.
    pub fn parse(s: &str) -> Option<Source> {
        match s {
            "camera" => Some(Source::Camera),
            "hdmi" => Some(Source::Hdmi),
            "synth4k" => Some(Source::Synthetic { w: 3840, h: 2160 }),
            "synth1080" => Some(Source::Synthetic { w: 1920, h: 1080 }),
            "view" => Some(Source::View),
            _ => None,
        }
    }
}

/// Settings of a `detect on`.
pub struct Config<'a> {
    pub model_path: &'a str,
    pub source: Source,
    pub tiles: usize,
    pub score: f32,
    /// `tasks=det,seg`: the segmentation model (None = `tasks=det`).
    pub seg_model_path: Option<&'a str>,
    /// Segment every Nth frame (`segevery=`, default `DEFAULT_SEG_EVERY`).
    pub seg_every: u32,
    /// `tasks=...,txt`: caption period in ms (None = no text layer).
    pub txt_every_ms: Option<u64>,
    /// `run=` (default `Exec::Inline`).
    pub exec: Exec,
    /// Audit principal of the session that switched it on.
    pub principal: u32,
    /// An app started it (`cv2.detect_on`, 2027-01-01), not a person: the
    /// camera stays whose it is.  A script-opened camera is still closed,
    /// and a changed one restored, when the script ends
    /// (`camera::undo_script_camera`), so such a start never takes the
    /// camera over and never opens one of its own.
    pub by_script: bool,
}

/// A buffer of whole 4 KiB frames from the frame allocator: physically
/// contiguous (RGA2 needs that), handed back at `detect off`.
struct PageBuf {
    pa: usize,
    pages: usize,
    len: usize,
}

impl PageBuf {
    fn alloc(len: usize) -> Option<PageBuf> {
        let page = super::memory::PAGE_SIZE_4K;
        let pages = len.div_ceil(page).max(1);
        let pa = super::frame_allocator::PAGE_FRAMES.alloc_frames(pages)?;
        Some(PageBuf { pa, pages, len })
    }
    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: `pa..pa + pages * 4 KiB` was handed to this buffer alone by
        // the frame allocator (identity-mapped kernel RAM) and is returned
        // only in `Drop`; `&mut self` makes the slice unique.
        unsafe { core::slice::from_raw_parts_mut(self.pa as *mut u8, self.len) }
    }
    fn bytes_ref(&self) -> &[u8] {
        // SAFETY: as `bytes`, shared borrow.
        unsafe { core::slice::from_raw_parts(self.pa as *const u8, self.len) }
    }
}

impl Drop for PageBuf {
    fn drop(&mut self) {
        // SAFETY: the run was allocated by `alloc` and nothing else holds it.
        unsafe { super::frame_allocator::PAGE_FRAMES.free_frames(self.pa, self.pages) };
    }
}

/// The frame being detected: its jobs (coarse + tiles) and what they found.
struct FrameJob {
    slot: usize,
    seq: u64,
    t_capture: u64,
    jobs: [Rect; MAX_PER_FRAME + 1],
    n_jobs: usize,
    next: usize,
    /// RGA2 job for `jobs[next]` is running (RK3588).
    scaling: bool,
    /// Some model run of this frame failed: never published.
    failed: bool,
    acc: Detections,
    ms: [u32; 3],
    /// The coarse segmentation job of this frame is still to run (every
    /// `seg_every`-th frame).  The frame's slot stays pinned (not freed)
    /// until it has run, so the seg input is the frame the det result named.
    seg_todo: bool,
}

/// Seg-layer counters.
#[derive(Clone, Copy, Default)]
pub struct SegStats {
    pub done: u64,
    pub failed: u64,
    pub last_ms: u32,
}

/// The segmentation model and its fixed buffers (all taken at `on`).
struct SegRun {
    model: NxModel,
    backend: Int8Family<NxNpuBackend>,
    /// `run=core`: the worker's backend (never the NPU off core 0).
    cpu: Int8CpuBackend,
    in_w: u32,
    in_h: u32,
    classes: usize,
    /// Coarse letterboxed input as XRGB (CPU scaled).
    staging: Vec<u8>,
    input: Vec<f32>,
    /// Decoded into `work`; swapped with `published` on success.
    work: HBox<MaskSet>,
    published: HBox<MaskSet>,
    has_pub: bool,
    stats: SegStats,
    last_done_ms: u64,
    every: u32,
    /// Frames taken for detection since on (seg runs when % every == 0).
    frames: u64,
    model_path: String,
    sha256: [u8; 32],
}

/// Text-layer counters.
#[derive(Clone, Copy, Default)]
pub struct TxtStats {
    pub done: u64,
    pub failed: u64,
    pub last_ms: u32,
}

/// The caption backend and its fixed buffers (all taken at `on`).
struct TxtRun {
    backend: HBox<dyn CaptionBackend + Send>,
    every: u64,
    /// Copy of a coarse det input (`in_w` x `in_h` XRGB).
    input: Vec<u8>,
    /// Frame (seq, capture time) the copy in `input` belongs to.
    in_frame: Option<(u64, u64)>,
    /// The copy's frame published its detections: ready to caption.
    in_ready: bool,
    raw: HBox<[u8; RAW_CAP]>,
    published: Caption,
    has_pub: bool,
    last_run_ms: Option<u64>,
    last_done_ms: u64,
    stats: TxtStats,
    /// The most recent run failed (status says so next to the age).
    last_failed: bool,
    /// A run exceeded the tick budget: txt is off until `detect off`.
    latched: bool,
}

/// Outcome of one live-pane colour copy at publish.
enum LiveCopy {
    Done((u32, u32)),
    /// RGA2 is writing it; `poll_live` completes it.
    /// With the RGA2 job generation read right after the submit.
    Pending((u32, u32), u64),
    Skipped,
}

struct Run {
    source: Source,
    w: u32,
    h: u32,
    frames: [PageBuf; SLOTS],
    /// Capture seq / capture time of what each slot holds.
    slot_t: [u64; SLOTS],
    /// Synthetic: where each slot's square was last drawn.
    slot_sq: [Option<(u32, u32)>; SLOTS],
    slots: Slots<SLOTS>,
    grid: TileGrid,
    sched: Scheduler,
    k: usize,
    score: f32,
    hot: [bool; MAX_TILES],
    model: NxModel,
    backend: Int8Family<NxNpuBackend>,
    in_w: u32,
    in_h: u32,
    classes: usize,
    anchors: usize,
    /// Scaler output: model input as XRGB, letterboxed (pads stay 0).
    staging: PageBuf,
    /// CPU crop of one tile (QEMU path / RGA2 fallback).
    crop: Vec<u8>,
    /// Model input, f32 CHW RGB in 0..1.
    input: Vec<f32>,
    job: Option<FrameJob>,
    published: Option<Detections>,
    next_seq: u64,
    next_frame_ms: u64,
    on_ms: u64,
    last_done_ms: u64,
    boxes_total: u64,
    model_path: String,
    sha256: [u8; 32],
    seg: Option<HBox<SegRun>>,
    txt: Option<HBox<TxtRun>>,
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    hdmi: Option<HdmiCap>,
    /// Luma of the frame `published` was computed on (`PREVIEW_W` x
    /// `PREVIEW_H`, taken at publish while the slot is still pinned), so a
    /// pane shows exactly the picture the boxes describe.  Allocated at `on`.
    preview: Vec<u8>,
    /// Source-delivered frames, counted at capture BEFORE the slot logic
    /// (`detect status` `src_fps`=, 2026-12-10 live pane).
    src_rate: RateMeter,
    /// Live pane colour copy (2026-12-10): XRGB, made at publish from the
    /// published frame's own slot; `live` names the frame it holds.
    live_buf: Option<PageBuf>,
    /// Capacity of `live_buf` in pixels.
    live_cap: usize,
    live: LivePairs<Detections>,
    /// The detector job whose slot an RGA2 live copy still reads: its
    /// `release` waits (the slot stays Detecting, so capture cannot write
    /// it and the detector takes no new frame) until `poll_live` sees the
    /// engine idle.  Never a spin.
    live_hold: Option<FrameJob>,
    /// `live_buf` is not wholly below 4 GiB: kept (allocated once), CPU
    /// copies only.
    live_cpu_only: bool,
    /// Last pane size a `live_pair_into` asked for (capped 3840x2160);
    /// (0, 0) = nobody asked, no copy is made.
    live_pane: (u32, u32),
    /// Capture stamp of the newest source frame (live pane `NO SIGNAL`
    /// basis: a source that stops delivering is not a paused detector).
    last_src_ms: Option<u64>,
    /// Where the model runs for this session (`run=core` falls back to
    /// inline when no worker core exists; `exec_asked` keeps the request).
    exec: Exec,
    exec_asked: Exec,
    /// `run=core`: the worker's backend for the detector.
    cpu: Int8CpuBackend,
    /// `run=core`: the job a worker core holds.  While it is Some, the
    /// buffers named in `work` are the worker's and core 0 leaves them.
    bg: Option<Bg>,
    work: HBox<BgWork>,
    /// `source=view`: the viewer frame taken last (HDMI ring / packed).
    view_seq: u64,
    view_packed: u64,
}

/// What the worker core is doing (`run=core`).
#[derive(Clone, Copy)]
enum Bg {
    /// Copying the viewer's frame into a slot.
    Copy { slot: usize, seq: u64, t: u64 },
    /// A whole frame: every detector input (coarse + tiles) and, when
    /// due, the segmentation.  ONE job per frame (board 2026-12-19: one
    /// job per input was collected once per pump tick, about 100 ms under
    /// a live view, so a 4K frame of 7-8 inputs never ended inside the
    /// 500 ms result limit and the screen said AI PAUSED).
    Frame,
}

/// The worker's view of one job: raw pointers into buffers `Run` owns and
/// does not touch while `Run::bg` is Some, and the result words.
struct BgWork {
    kind: u8,
    /// Copy: the camera ring frame (B,G,R rows of `pitch`).
    src: usize,
    pitch: usize,
    /// The frame slot (XRGB, `fw` x `fh`).
    frame: usize,
    fw: usize,
    fh: usize,
    /// The frame's detector inputs, in order (coarse first).
    jobs: [Rect; MAX_PER_FRAME + 1],
    n_jobs: usize,
    classes: usize,
    anchors: usize,
    score: f32,
    seg_todo: bool,
    /// Text layer: copy the coarse input here (0 = no copy).
    txt_in: usize,
    txt_len: usize,
    /// The letterbox the segmentation used.
    lb: Letterbox,
    crop: usize,
    crop_len: usize,
    staging: usize,
    staging_len: usize,
    in_w: u32,
    in_h: u32,
    input: usize,
    input_len: usize,
    model: usize,
    cpu: usize,
    seg: usize,
    /// Results.
    ok: bool,
    /// Candidates of every input, before NMS (core 0 runs that).
    acc: Detections,
    seg_ok: bool,
    ms: u32,
    seg_ms: u32,
}

const BG_COPY: u8 = 1;
const BG_FRAME: u8 = 2;

impl BgWork {
    fn empty() -> BgWork {
        let lb = det_decode::letterbox(Rect::default(), 1, 1);
        BgWork {
            kind: 0,
            src: 0,
            pitch: 0,
            frame: 0,
            fw: 0,
            fh: 0,
            jobs: [Rect::default(); MAX_PER_FRAME + 1],
            n_jobs: 0,
            classes: 0,
            anchors: 0,
            score: 0.0,
            seg_todo: false,
            txt_in: 0,
            txt_len: 0,
            lb,
            crop: 0,
            crop_len: 0,
            staging: 0,
            staging_len: 0,
            in_w: 0,
            in_h: 0,
            input: 0,
            input_len: 0,
            model: 0,
            cpu: 0,
            seg: 0,
            ok: false,
            acc: Detections::empty(0, 0),
            seg_ok: false,
            ms: 0,
            seg_ms: 0,
        }
    }
}

/// The worker core's entry (`bg_job`): one job described by `BgWork`.
///
/// # Safety
/// `ctx` is the session's `BgWork` (boxed, so its address is stable), filled
/// by `Run::post` on core 0, which then leaves it and every buffer it names
/// alone until `bg_job::poll_done`.  Nothing here touches a driver, the file
/// system, the console or the NPU (`bg_job` rules): CPU copies, the CPU
/// scaler, and the `NXGraph` executor with the CPU int8 backend.
unsafe fn bg_entry(ctx: *mut ()) {
    // SAFETY: see above.
    let w = unsafe { &mut *ctx.cast::<BgWork>() };
    let t0 = now_ms();
    w.ok = false;
    match w.kind {
        BG_COPY => {
            // SAFETY: `src` is the camera's capture ring (never freed,
            // `pitch * fh` bytes checked by the poster); `frame` is a slot
            // in state Writing, which nobody reads.
            let (src, dst) = unsafe {
                (
                    core::slice::from_raw_parts(w.src as *const u8, w.pitch * w.fh),
                    core::slice::from_raw_parts_mut(w.frame as *mut u8, w.fw * w.fh * BPP),
                )
            };
            // The receiver wrote this buffer by DMA: drop the cached copy
            // before reading (here, not on core 0: ms at 4K).
            crate::arch::aarch64::invalidate_data_cache_range(w.src, w.src + w.pitch * w.fh);
            copy_bgr_rows(src, w.pitch, w.fw, w.fh, dst);
            w.ok = true;
        }
        BG_FRAME => {
            // SAFETY: the poster's buffers (module contract); the slot is
            // pinned in state Detecting, so nobody writes it.
            let (frame, crop, st, input, model, cpu) = unsafe {
                (
                    core::slice::from_raw_parts(w.frame as *const u8, w.fw * w.fh * BPP),
                    core::slice::from_raw_parts_mut(w.crop as *mut u8, w.crop_len),
                    core::slice::from_raw_parts_mut(w.staging as *mut u8, w.staging_len),
                    core::slice::from_raw_parts_mut(w.input as *mut f32, w.input_len),
                    &mut *(w.model as *mut NxModel),
                    &mut *(w.cpu as *mut Int8CpuBackend),
                )
            };
            let mut ok = true;
            for i in 0..w.n_jobs.min(w.jobs.len()) {
                let rect = w.jobs[i];
                let lb = det_decode::letterbox(rect, w.in_w, w.in_h);
                let (sw, sh) = det_decode::scaled_size(rect, &lb, w.in_w, w.in_h);
                cpu_letterbox(
                    frame, w.fw, w.fh, rect, &lb, sw, sh, crop, st, w.in_w, w.in_h,
                );
                if i == 0 && w.txt_in != 0 {
                    // SAFETY: the text layer's input buffer, which core 0
                    // reads only after `finish_bg` marked this frame.
                    let t =
                        unsafe { core::slice::from_raw_parts_mut(w.txt_in as *mut u8, w.txt_len) };
                    let n = t.len().min(st.len());
                    t[..n].copy_from_slice(&st[..n]);
                }
                to_chw(st, (w.in_w * w.in_h) as usize, input);
                if FAIL_INFER.load(Ordering::Relaxed) {
                    ok = false;
                    continue;
                }
                match model.run(input, cpu) {
                    Ok(out) => det_decode::decode_yolo(
                        out, w.classes, w.anchors, &lb, rect, w.score, IOU_MAX, &mut w.acc,
                    ),
                    Err(_) => ok = false,
                }
            }
            w.ok = ok;
            w.ms = now_ms().saturating_sub(t0) as u32;
            w.seg_ok = false;
            w.seg_ms = 0;
            if w.seg_todo && w.seg != 0 {
                let t1 = now_ms();
                // SAFETY: the session's boxed `SegRun`, of which core 0
                // reads only `published`, `has_pub` and the counters while
                // this runs, none of them written here.
                let seg = unsafe { &mut *(w.seg as *mut SegRun) };
                let (sok, lb) = seg_compute(frame, w.fw as u32, w.fh as u32, seg, true);
                w.seg_ok = sok;
                w.lb = lb;
                w.seg_ms = now_ms().saturating_sub(t1) as u32;
            }
            return;
        }
        _ => {}
    }
    w.ms = now_ms().saturating_sub(t0) as u32;
}

/// B,G,R rows of `pitch` bytes -> the slot's B,G,R,X.
fn copy_bgr_rows(src: &[u8], pitch: usize, w: usize, h: usize, dst: &mut [u8]) {
    for y in 0..h {
        let r = &src[y * pitch..y * pitch + w * 3];
        let d = &mut dst[y * w * BPP..(y + 1) * w * BPP];
        for (d, s) in d.chunks_exact_mut(BPP).zip(r.chunks_exact(3)) {
            d[..3].copy_from_slice(s);
            d[3] = 0xFF;
        }
    }
}

/// Letterbox `rect` of an XRGB frame into the model-input staging buffer on
/// the CPU (the QEMU path, the RGA2 fallback and every `run=core` input).
#[allow(clippy::too_many_arguments)]
fn cpu_letterbox(
    frame: &[u8],
    fw: usize,
    fh: usize,
    rect: Rect,
    lb: &Letterbox,
    sw: u32,
    sh: u32,
    crop: &mut [u8],
    st: &mut [u8],
    in_w: u32,
    in_h: u32,
) {
    let (tw, th) = (rect.w as usize, rect.h as usize);
    let in_row = in_w as usize * BPP;
    let whole = rect.x == 0 && rect.y == 0 && tw == fw && th == fh;
    let src: &[u8] = if whole {
        frame
    } else {
        let n = tw * th * BPP;
        super::img_ops::crop_rows(
            frame,
            fw,
            BPP,
            rect.x as usize,
            rect.y as usize,
            tw,
            0,
            th,
            &mut crop[..n],
        );
        &crop[..n]
    };
    // Pad bars of THIS input: the resize below writes only the scaled
    // rectangle (review 2026-12-09: stale tile pixels in the bars).
    det_decode::clear_pad(st, in_w, in_h, BPP, lb, sw, sh);
    for y in 0..sh as usize {
        let o = (lb.pad_y as usize + y) * in_row + lb.pad_x as usize * BPP;
        super::img_ops::resize_rows(
            src,
            tw,
            th,
            BPP,
            sw as usize,
            sh as usize,
            false,
            y,
            y + 1,
            &mut st[o..o + sw as usize * BPP],
        );
    }
}

/// XRGB -> f32 CHW RGB in 0..1.
fn to_chw(st: &[u8], plane: usize, input: &mut [f32]) {
    for (i, p) in st.chunks_exact(BPP).take(plane).enumerate() {
        input[i] = f32::from(p[2]) / 255.0;
        input[plane + i] = f32::from(p[1]) / 255.0;
        input[2 * plane + i] = f32::from(p[0]) / 255.0;
    }
}

/// The segmentation of one frame up to the decoded class map in `seg.work`:
/// letterbox the WHOLE frame into the seg input on the CPU, run the model
/// (`cpu` = the worker's backend), decode.  (ok, the letterbox used).
fn seg_compute(frame: &[u8], fw: u32, fh: u32, seg: &mut SegRun, cpu: bool) -> (bool, Letterbox) {
    let rect = Rect {
        x: 0,
        y: 0,
        w: fw,
        h: fh,
    };
    let lb = det_decode::letterbox(rect, seg.in_w, seg.in_h);
    let (sw, sh) = det_decode::scaled_size(rect, &lb, seg.in_w, seg.in_h);
    let in_row = seg.in_w as usize * BPP;
    det_decode::clear_pad(&mut seg.staging, seg.in_w, seg.in_h, BPP, &lb, sw, sh);
    for y in 0..sh as usize {
        let o = (lb.pad_y as usize + y) * in_row + lb.pad_x as usize * BPP;
        super::img_ops::resize_rows(
            frame,
            fw as usize,
            fh as usize,
            BPP,
            sw as usize,
            sh as usize,
            false,
            y,
            y + 1,
            &mut seg.staging[o..o + sw as usize * BPP],
        );
    }
    let plane = (seg.in_w * seg.in_h) as usize;
    to_chw(&seg.staging, plane, &mut seg.input);
    if FAIL_SEG.load(Ordering::Relaxed) {
        return (false, lb);
    }
    let run = if cpu {
        seg.model.run(&seg.input, &mut seg.cpu)
    } else {
        seg.model.run(&seg.input, &mut seg.backend)
    };
    let ok = match run {
        Ok(out) => det_seg::decode_classes(out, seg.classes, &mut seg.work),
        Err(_) => false,
    };
    (ok, lb)
}

// SAFETY: `Run` holds the NPU backend's DMA buffers (raw pointers inside);
// it is only ever touched on core 0 (the pump and the console both run
// there, SP1) and always behind `RUN`'s lock.
unsafe impl Send for Run {}

static RUN: Mutex<Option<HBox<Run>>> = Mutex::new(None);
/// Bumped at every `detect on` and `detect off`: Python's cached copies are
/// keyed by it so one session's result is never served in another.
static SESSION: AtomicU64 = AtomicU64::new(0);

/// One atomic load per pump when off.
static ON: AtomicBool = AtomicBool::new(false);
/// Test-only (`fault inject detect-infer-fail|ok`, feature fault-injection):
/// every model run fails.  Always false in a shipped image (the verb is
/// compiled only with fault-injection).
static FAIL_INFER: AtomicBool = AtomicBool::new(false);

pub fn fault_fail_infer(on: bool) {
    FAIL_INFER.store(on, Ordering::Relaxed);
}

/// Test-only (`fault inject detect-seg-fail|ok`): every SEG model run fails
/// (the detector keeps working).
static FAIL_SEG: AtomicBool = AtomicBool::new(false);

/// Test-only (`fault inject detect-src-stall|detect-src-ok`, live video
/// pane 2026-12-10): the synthetic source delivers no frames, so the pane
/// must say `NO SIGNAL` within 500 ms (`live_pane::banner`).
static STALL_SRC: AtomicBool = AtomicBool::new(false);

pub fn fault_stall_src(on: bool) {
    STALL_SRC.store(on, Ordering::Relaxed);
}

pub fn fault_fail_seg(on: bool) {
    FAIL_SEG.store(on, Ordering::Relaxed);
}

/// Test-only (`fault inject detect-txt-fail|ok`): every caption run fails.
static FAIL_TXT: AtomicBool = AtomicBool::new(false);

pub fn fault_fail_txt(on: bool) {
    FAIL_TXT.store(on, Ordering::Relaxed);
}

/// Test-only (`fault inject detect-txt-slow`): the next caption runs spin
/// 30 ms inside the timed region, over the tick budget, to trip the latch.
static SLOW_TXT: AtomicBool = AtomicBool::new(false);

pub fn fault_slow_txt(on: bool) {
    SLOW_TXT.store(on, Ordering::Relaxed);
}

/// The caption backend of this build.  Only the TEST-ONLY stub exists
/// (fault-injection builds, never shipped); a real model is a follow-up.
fn caption_backend() -> Option<HBox<dyn CaptionBackend + Send>> {
    #[cfg(feature = "fault-injection")]
    {
        Some(HBox::new(det_caption::StubBackend))
    }
    #[cfg(not(feature = "fault-injection"))]
    {
        None
    }
}

/// True when this build can run `tasks=...,txt`.
pub fn caption_available() -> bool {
    cfg!(feature = "fault-injection")
}

fn now_ms() -> u64 {
    super::wallclock::monotonic_ms()
}

/// Why `detect on` was refused.
#[derive(Debug)]
pub enum OnError {
    AlreadyOn,
    /// The service state was held by the pump at that instant; try again.
    Busy,
    NoModel,
    Denied,
    NotNxGraph,
    NotDetector,
    NoDevice(&'static str),
    /// The HDMI receiver is held by another user (2026-12-16 owner token);
    /// the text names it.
    InUse(&'static str),
    NoMemory,
    BadGrid,
    /// The `segmodel=` file was refused; the text says why.
    Seg(&'static str),
    /// `tasks=...,txt` in a build with no captioning backend.
    NoCaptioner,
}

impl OnError {
    pub fn message(&self) -> &'static str {
        match self {
            OnError::AlreadyOn => "already on (detect off first)",
            OnError::Busy => "detector busy, try again",
            OnError::NoModel => "model file not found",
            OnError::Denied => "model file not readable (fs acl)",
            OnError::NotNxGraph => "not an NXGraph model",
            OnError::NotDetector => "not a detector: expected input [1,3,H,W] and output [1,4+C,A]",
            OnError::NoDevice("app") => {
                "an app opens its camera itself and gives source=view (or a synth source)"
            }
            OnError::NoDevice("view") => {
                "no open camera to share (open it first: camera hdmi, or start the app that shows it)"
            }
            OnError::NoDevice(_) => "no such capture device",
            OnError::InUse(m) => m,
            OnError::NoMemory => "not enough memory for the frame buffers",
            OnError::BadGrid => "frame size has no tile grid",
            OnError::Seg(m) => m,
            OnError::NoCaptioner => {
                "txt: no captioning model in this build (a model backend is not built yet)"
            }
        }
    }
}

fn sha_word(sha: &[u8; 32]) -> u32 {
    u32::from_be_bytes([sha[0], sha[1], sha[2], sha[3]])
}

/// Start detection.  Everything is allocated here; nothing per frame.
pub fn on(cfg: &Config) -> Result<(), OnError> {
    if ON.load(Ordering::Acquire) {
        return Err(OnError::AlreadyOn);
    }
    let path = cfg.model_path;
    let (model, sha256) = load_model(path)?;
    let (idims, irank) = model.input_shape();
    let (odims, orank) = model.output_shape();
    if irank != 4 || idims[0] != 1 || idims[1] != 3 || orank != 3 || odims[0] != 1 {
        return Err(OnError::NotDetector);
    }
    let (in_h, in_w) = (idims[2], idims[3]);
    let classes = (odims[1] as usize).saturating_sub(4);
    let anchors = odims[2] as usize;
    if classes == 0
        || anchors == 0
        || in_w == 0
        || in_h == 0
        || in_w > MODEL_IN_MAX
        || in_h > MODEL_IN_MAX
    {
        return Err(OnError::NotDetector);
    }
    let txt = match cfg.txt_every_ms {
        Some(every) => {
            let backend = caption_backend().ok_or(OnError::NoCaptioner)?;
            let mut input = Vec::new();
            if input
                .try_reserve_exact(in_w as usize * in_h as usize * BPP)
                .is_err()
            {
                return Err(OnError::NoMemory);
            }
            input.resize(in_w as usize * in_h as usize * BPP, 0);
            Some(HBox::new(TxtRun {
                backend,
                every: every.clamp(det_caption::MIN_EVERY_MS, det_caption::MAX_EVERY_MS),
                input,
                in_frame: None,
                in_ready: false,
                raw: HBox::new([0; RAW_CAP]),
                published: Caption::empty(),
                has_pub: false,
                last_run_ms: None,
                last_done_ms: now_ms(),
                stats: TxtStats::default(),
                last_failed: false,
                latched: false,
            }))
        }
        None => None,
    };
    let seg = match cfg.seg_model_path {
        Some(p) => Some(open_seg(p, cfg.seg_every.max(1))?),
        None => None,
    };

    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    let mut hdmi: Option<HdmiCap> = None;
    let (w, h) = match cfg.source {
        Source::Synthetic { w, h } => (w, h),
        // An app opens its camera itself (`camera::by_script`) and gives
        // `source=view`: a camera opened here would not be undone with it.
        Source::Camera | Source::Hdmi if cfg.by_script => {
            return Err(OnError::NoDevice("app"));
        }
        Source::Camera => {
            // The detector's camera is the operator's: which USB one it is
            // must not hang on a script's choice, or the next interpreter
            // reset would switch a running detection to the other one.
            #[cfg(feature = "usb-uvc")]
            crate::drivers::usb_uvc::forget_script_selection();
            open_camera()?
        }
        Source::View => {
            // The operator uses the open camera, whoever opened it.  An
            // app's start leaves it with its owner.
            if !cfg.by_script {
                crate::drivers::camera::take_over_from_script();
            }
            view_size()?
        }
        #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
        Source::Hdmi => {
            let cap = HdmiCap::open()?;
            let wh = (cap.w, cap.h);
            hdmi = Some(cap);
            wh
        }
        #[cfg(not(all(feature = "hdmi-rx", feature = "soc-rk3588")))]
        Source::Hdmi => return Err(OnError::NoDevice("hdmi")),
    };
    // (An open HdmiCap stops its DMA in Drop, so the early returns below
    // need nothing for it; the UVC camera is closed explicitly.)
    let close_cam = |src: Source| {
        if src == Source::Camera {
            crate::drivers::camera::close();
        }
    };
    let Some(grid) = det_tiles::grid(w, h, TILE, OVERLAP) else {
        close_cam(cfg.source);
        return Err(OnError::BadGrid);
    };
    let frame_len = w as usize * h as usize * BPP;
    let mk = || PageBuf::alloc(frame_len);
    let (Some(f0), Some(f1), Some(f2), Some(mut staging)) = (
        mk(),
        mk(),
        mk(),
        PageBuf::alloc(in_w as usize * in_h as usize * BPP),
    ) else {
        close_cam(cfg.source);
        return Err(OnError::NoMemory);
    };
    // The frame allocator zeroed the staging run through the CPU cache;
    // write it back once so the RGA2 path's later invalidate cannot drop it.
    let st = staging.bytes();
    crate::arch::aarch64::clean_data_cache_range(
        st.as_ptr() as usize,
        st.as_ptr() as usize + st.len(),
    );
    let tile_bytes = TILE as usize * TILE as usize * BPP;
    let mut crop = Vec::new();
    let mut input = Vec::new();
    if crop.try_reserve_exact(tile_bytes).is_err()
        || input
            .try_reserve_exact(3 * in_w as usize * in_h as usize)
            .is_err()
    {
        close_cam(cfg.source);
        return Err(OnError::NoMemory);
    }
    let mut preview = Vec::new();
    if preview.try_reserve_exact(PREVIEW_W * PREVIEW_H).is_err() {
        close_cam(cfg.source);
        return Err(OnError::NoMemory);
    }
    preview.resize(PREVIEW_W * PREVIEW_H, 0);
    crop.resize(tile_bytes, 0);
    input.resize(3 * in_w as usize * in_h as usize, 0.0);

    let mut frames = [f0, f1, f2];
    if let Source::Synthetic { .. } = cfg.source {
        for f in frames.iter_mut() {
            synth_background(f.bytes(), w, h);
        }
    }
    let t = now_ms();
    let seg_sha = seg.as_ref().map(|s| s.sha256);
    let k = cfg.tiles.clamp(1, MAX_PER_FRAME);
    let run = Run {
        source: cfg.source,
        w,
        h,
        frames,
        slot_t: [0; SLOTS],
        slot_sq: [None; SLOTS],
        slots: Slots::new(),
        sched: Scheduler::new(grid.len()),
        grid,
        k,
        score: cfg.score,
        hot: [false; MAX_TILES],
        model,
        backend: Int8Family::new(NxNpuBackend::new()),
        in_w,
        in_h,
        classes,
        anchors,
        staging,
        crop,
        input,
        job: None,
        published: None,
        next_seq: 1,
        next_frame_ms: t,
        on_ms: t,
        last_done_ms: t,
        boxes_total: 0,
        model_path: String::from(path),
        sha256,
        seg,
        txt,
        #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
        hdmi,
        preview,
        src_rate: RateMeter::new(),
        live_buf: None,
        live_cap: 0,
        live: LivePairs::new(),
        live_hold: None,
        live_cpu_only: false,
        live_pane: (0, 0),
        last_src_ms: None,
        exec: if cfg.exec == Exec::Core && !super::bg_job::available() {
            Exec::Inline
        } else {
            cfg.exec
        },
        exec_asked: cfg.exec,
        cpu: Int8CpuBackend::default(),
        bg: None,
        work: HBox::new(BgWork::empty()),
        view_seq: crate::drivers::camera::view_slot().map_or(0, |v| v.seq),
        view_packed: u64::from(crate::drivers::camera::content_frames()),
    };
    let Some(mut slot) = RUN.try_lock() else {
        close_cam(cfg.source);
        return Err(OnError::Busy);
    };
    if slot.is_some() {
        drop(slot);
        close_cam(cfg.source);
        return Err(OnError::AlreadyOn);
    }
    *slot = Some(HBox::new(run));
    SESSION.fetch_add(1, Ordering::AcqRel);
    ON.store(true, Ordering::Release);
    drop(slot);
    audit_log(
        cfg.principal,
        AuditAction::Detect,
        "detect/on",
        AuditResult::Success,
        sha_word(&sha256),
    );
    // The second model's hash: its own row (the audit detail is one word).
    if let Some(sha) = seg_sha {
        audit_log(
            cfg.principal,
            AuditAction::Detect,
            "detect/on-seg",
            AuditResult::Success,
            sha_word(&sha),
        );
    }
    if cfg.txt_every_ms.is_some() {
        audit_log(
            cfg.principal,
            AuditAction::Detect,
            "detect/on-txt",
            AuditResult::Success,
            0,
        );
    }
    Ok(())
}

/// (asked, in effect) `run=` of the running session.
pub fn exec_state() -> Option<(Exec, Exec)> {
    let g = RUN.try_lock()?;
    g.as_ref().map(|r| (r.exec_asked, r.exec))
}

/// Read and parse an `NXGraph` model file (`fs_acl` read gate).
fn load_model(path: &str) -> Result<(NxModel, [u8; 32]), OnError> {
    if !super::fs_acl::read_allowed(path) {
        return Err(OnError::Denied);
    }
    let size = match super::fs::stat_path(path) {
        Ok((super::fs::NodeType::File, n)) => n,
        _ => return Err(OnError::NoModel),
    };
    if size == 0 || size > MODEL_MAX_BYTES {
        return Err(OnError::NotNxGraph);
    }
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(size as usize).is_err() {
        return Err(OnError::NoMemory);
    }
    bytes.resize(size as usize, 0);
    let n = super::fs::read_file_path(path, &mut bytes).map_err(|_| OnError::NoModel)?;
    bytes.truncate(n);
    let sha256 = super::crypto::sha256(&bytes);
    let model = NxModel::parse(&bytes).map_err(|_| OnError::NotNxGraph)?;
    Ok((model, sha256))
}

/// Load the `segmodel=` file and take every seg buffer.
fn open_seg(path: &str, every: u32) -> Result<HBox<SegRun>, OnError> {
    let (model, sha256) = load_model(path).map_err(|e| {
        OnError::Seg(match e {
            OnError::Denied => "seg model file not readable (fs acl)",
            OnError::NoModel => "seg model file not found",
            OnError::NoMemory => "not enough memory for the seg model",
            _ => "seg model is not an NXGraph model",
        })
    })?;
    let (idims, irank) = model.input_shape();
    let (odims, orank) = model.output_shape();
    let classes = odims[1] as usize;
    if irank != 4
        || idims[0] != 1
        || idims[1] != 3
        || orank != 4
        || odims[0] != 1
        || odims[2] as usize != MAP_H
        || odims[3] as usize != MAP_W
        || !(1..=255).contains(&classes)
        || idims[2] == 0
        || idims[3] == 0
        || idims[2] > MODEL_IN_MAX
        || idims[3] > MODEL_IN_MAX
    {
        return Err(OnError::Seg(
            "not a segmenter: expected input [1,3,H,W] and output [1,C,90,160]",
        ));
    }
    let (in_h, in_w) = (idims[2], idims[3]);
    let px = in_w as usize * in_h as usize;
    let mut staging = Vec::new();
    let mut input = Vec::new();
    if staging.try_reserve_exact(px * BPP).is_err() || input.try_reserve_exact(3 * px).is_err() {
        return Err(OnError::Seg("not enough memory for the seg buffers"));
    }
    staging.resize(px * BPP, 0);
    input.resize(3 * px, 0.0);
    Ok(HBox::new(SegRun {
        model,
        backend: Int8Family::new(NxNpuBackend::new()),
        cpu: Int8CpuBackend::default(),
        in_w,
        in_h,
        classes,
        staging,
        input,
        work: HBox::new(MaskSet::empty()),
        published: HBox::new(MaskSet::empty()),
        has_pub: false,
        stats: SegStats::default(),
        last_done_ms: now_ms(),
        every,
        frames: 0,
        model_path: String::from(path),
        sha256,
    }))
}

/// `source=view`: the size of the frames the open camera's viewer gets.
/// On the HDMI input shown at source size that is the received mode (the
/// viewer takes the receiver's own buffer); otherwise the camera's size.
fn view_size() -> Result<(u32, u32), OnError> {
    use crate::drivers::camera;
    let Some(i) = camera::info() else {
        return Err(OnError::NoDevice("view"));
    };
    let (w, h) = if camera::hdmi_open() && camera::hdmi_at_source_size() {
        (i.src_width, i.src_height)
    } else {
        (i.width, i.height)
    };
    if w == 0 || h == 0 {
        return Err(OnError::NoDevice("view"));
    }
    Ok((w as u32, h as u32))
}

/// Open the USB UVC camera and return its frame size.  Frames are then
/// taken with `camera::read_frame_fresh`, which for UVC returns None at once
/// when no new frame was decoded (never waits for the wire).  NOT
/// `camera::read_frame`: for HDMI-RX that one blocks in
/// `HdmiRx::capture_frame` (up to ~0.5 s of DMA-idle polling, plus a full
/// `init` when the signal was lost) and on failure it renders a TEST
/// PATTERN into the buffer - the detector would run on a fake picture.
fn open_camera() -> Result<(u32, u32), OnError> {
    use crate::drivers::camera;
    if !camera::open_usb(1920, 1080, 30) {
        return Err(OnError::NoDevice("camera"));
    }
    match camera::info() {
        Some(i) if i.width > 0 && i.height > 0 => Ok((i.width as u32, i.height as u32)),
        _ => {
            camera::close();
            Err(OnError::NoDevice("camera"))
        }
    }
}

/// HDMI-RX capture owned by the detector (2026-12-09 review fix rounds 1-3).
/// BOARD-UNVERIFIED (board gate in the M1 Task 5 report: moving test
/// pattern with a frame-number band at top and bottom, zero mismatches).
/// `camera::read_frame` blocks for HDMI (see `open_camera`), so the detector
/// drives the DMA itself and the pump only polls (one register read, never
/// a wait).
///
/// Rounds 1-3 ran their own ping-pong over `start_continuous` /
/// `poll_frame_done` / `set_capture_buffer`: one continuous buffer tore
/// nearly every frame (round 1), stop-at-poll still tore whenever the poll
/// came after the ~1 ms vblank (round 2), and round 3 re-pointed the DMA at
/// each frame end (after mainline `line_flag_int_handler` /
/// `dma_idle_int_handler`).  2026-12-16: moved onto the driver's two-buffer
/// stream (`HdmiRx::stream_start` / `stream_poll`), the one the camera
/// uses; its bookkeeping (`hdmi_rx_rk3588::StreamRing`) hands frames out at
/// any poll rate, and drops the first six frames of a stream and any frame
/// with a FIFO/AXI error.  The buffers are the CAMERA's capture ring
/// (`camera::hdmi_stream_ring`, 2 x 25.3 MiB taken at boot, sized for the
/// largest frame, never given back): the owner token keeps the camera and
/// the detector from streaming at the same time, and a ring that is never
/// freed cannot take a stopped stream's last frame into memory someone else
/// got (review, same day: this struct freed its own pair right after
/// clearing DMA_EN, while mainline waits for the frame in flight).
///
/// Receiver lost (signal gone, mode change, or another handle's `init`):
/// the session marks `src=lost` in `detect status` and posts one notice.
/// The pump never runs `init` (link training blocks); recovery is `detect
/// off` then `detect on`.  `detect on` takes the single-owner token
/// (`hdmi_rx_rk3588::owner_take`), so the camera and the hotplug poller
/// leave the receiver alone until `detect off` (Drop).
#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
struct HdmiCap {
    rx: crate::drivers::hdmi_rx_rk3588::HdmiRx,
    /// The camera's ring: physical (identity-mapped) addresses.
    bufs: [usize; 2],
    /// Time of the poll that pointed the DMA at the other buffer (the
    /// driver's `stream_take_armed`): the frame handed out next started at
    /// most one true frame period before it.  Taken by each hand-out.
    armed_ms: Option<u64>,
    /// Time of the last frame handed out (or of the start): the lock is
    /// checked when none came for `lost_after_ms`.
    last_frame_ms: u64,
    /// UPPER bound of the frame period: active pixels x 1.5 / pixel clock.
    /// Every CEA timing has total/active <= ~1.35 (1080p 1.19, 720p 1.34,
    /// 480p 1.30), so x1.5 is >= the true period and `capture_stamp` stays
    /// never-newer-than-truth.  42 ms (24 fps) when the clock is unknown.
    period_ms: u64,
    pitch: usize,
    w: u32,
    h: u32,
    /// The stream stopped (2026-12-16): `detect status` says `src=lost`.
    lost: bool,
}

#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
impl HdmiCap {
    fn open() -> Result<HdmiCap, OnError> {
        use crate::drivers::hdmi_rx_rk3588::{owner_release, owner_take, RxOwner};
        // Single owner (2026-12-16): our `init` would stop the camera's
        // stream under it.  Refused at once, never waited for.
        if let Err(holder) = owner_take(RxOwner::Detect) {
            return Err(OnError::InUse(match holder {
                RxOwner::Camera => "HDMI receiver in use by the camera (camera close first)",
                RxOwner::Detect => "HDMI receiver in use by detection",
            }));
        }
        let r = Self::open_inner();
        if r.is_err() {
            owner_release(RxOwner::Detect);
        }
        r
    }

    fn open_inner() -> Result<HdmiCap, OnError> {
        use crate::drivers::hdmi_rx_rk3588::{HdmiRx, HdmiRxPixelFormat};
        let mut rx = HdmiRx::new();
        if !rx.probe() {
            return Err(OnError::NoDevice("hdmi"));
        }
        rx.set_pixel_format(HdmiRxPixelFormat::Rgb888);
        let fmt = rx.init().map_err(|_| OnError::NoDevice("hdmi"))?;
        let (w, h) = (u32::from(fmt.width), u32::from(fmt.height));
        let pitch = rx.pitch();
        // Taken at boot; DMA-reachable and cache-clean (`hdmi_ring`).
        let (bufs, len) = crate::drivers::camera::hdmi_stream_ring().ok_or(OnError::NoMemory)?;
        if w == 0 || h == 0 || pitch.saturating_mul(h as usize) > len {
            rx.stop();
            return Err(OnError::NoDevice("hdmi"));
        }
        let px = u64::from(w) * u64::from(h);
        let period_ms = if fmt.pix_clk_khz == 0 {
            42
        } else {
            (px * 3 / 2).div_ceil(u64::from(fmt.pix_clk_khz)).max(1)
        };
        rx.stream_start(bufs[0], bufs[1], len)
            .map_err(|_| OnError::NoDevice("hdmi"))?;
        Ok(HdmiCap {
            rx,
            bufs,
            armed_ms: None,
            last_frame_ms: now_ms(),
            period_ms,
            pitch,
            w,
            h,
            lost: false,
        })
    }

    /// No frame for this long: look at the lock (a source that is unplugged
    /// simply stops ending frames, so `stream_poll` alone never says so).
    fn lost_after_ms(&self) -> u64 {
        (6 * self.period_ms).max(250)
    }

    /// Stop the stream and say so once (`src=lost`, main-loop notice).
    fn mark_lost(&mut self) {
        self.rx.stop();
        self.lost = true;
        SRC_LOST_NOTICE.store(true, Ordering::Release);
    }
}

#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
impl Drop for HdmiCap {
    fn drop(&mut self) {
        // Stop the DMA (the ring stays the camera's, never freed: a frame
        // still in flight lands in it harmlessly), then give the receiver
        // back (owner token, 2026-12-16).
        self.rx.stop();
        crate::drivers::hdmi_rx_rk3588::owner_release(
            crate::drivers::hdmi_rx_rk3588::RxOwner::Detect,
        );
    }
}

/// One notice per lost HDMI stream, printed by the main loop (2026-12-16),
/// never from the pump (which may run under the console).
static SRC_LOST_NOTICE: AtomicBool = AtomicBool::new(false);

/// Main loop: the line to print when the detector's HDMI stream was lost.
pub fn take_notice() -> Option<&'static str> {
    if SRC_LOST_NOTICE.swap(false, Ordering::AcqRel) {
        Some("detect: HDMI source lost (no signal, mode change or receiver re-initialised); detection paused - detect off, then detect on")
    } else {
        None
    }
}

/// Session summary returned by `off`.
pub struct OffSummary {
    pub stats: Stats,
    pub boxes: u64,
    pub ms: u64,
    /// RGA2 was still busy at off: the staging run was not freed.
    pub staging_leaked: bool,
    /// Seg-layer counters (None = `tasks=det`).
    pub seg: Option<SegStats>,
    /// Text-layer counters (None = no `txt`).
    pub txt: Option<TxtStats>,
}

/// Why `off` did not switch off.
#[derive(Debug, PartialEq, Eq)]
pub enum OffError {
    NotOn,
    /// The pump held the state for every retry (bounded); try again.
    Busy,
}

/// Stop detection and give every buffer back.
pub fn off(principal: u32) -> Result<OffSummary, OffError> {
    // try_lock with a bounded retry: `off` runs on the console core, so the
    // only holder can be a pump step lower on this core's stack (it cannot
    // finish while we spin) - never block on it.
    let mut g = None;
    for _ in 0..1000 {
        if let Some(l) = RUN.try_lock() {
            g = Some(l);
            break;
        }
        core::hint::spin_loop();
    }
    let mut g = g.ok_or(OffError::Busy)?;
    let mut run = g.take().ok_or(OffError::NotOn)?;
    ON.store(false, Ordering::Release);
    SESSION.fetch_add(1, Ordering::AcqRel);
    drop(g);
    if run.source == Source::Camera {
        crate::drivers::camera::close();
    }
    // `run=core`: a worker core may still be inside a job that reads and
    // writes this session's buffers.  Wait for it (bounded; `off` is an
    // operator verb and a large model's run is seconds at most).  Still
    // running after that = the whole session is leaked, never freed under
    // the worker (reported like a leaked staging run).
    if run.bg.is_some() {
        let t0 = now_ms();
        let mut done = super::bg_job::poll_done();
        while !done && now_ms() - t0 < 20_000 {
            crate::arch::aarch64::wait_for_event();
            done = super::bg_job::poll_done();
        }
        if !done {
            let stats = run.slots.stats;
            let boxes = run.boxes_total;
            let ms = now_ms().saturating_sub(run.on_ms);
            audit_log(
                principal,
                AuditAction::Detect,
                "detect/off",
                AuditResult::Success,
                sha_word(&run.sha256),
            );
            core::mem::forget(run);
            return Ok(OffSummary {
                stats,
                boxes,
                ms,
                staging_leaked: true,
                seg: None,
                txt: None,
            });
        }
        run.bg = None;
    }
    // An RGA2 job we submitted may still be writing the staging buffer we
    // are about to hand back.  Wait (bounded; `off` is an operator verb).
    // NEVER reset the engine: once our job ends another user may start one
    // and `busy` cannot tell whose it is.  Still busy after 200 ms = the
    // staging run is leaked (never freed, so nothing can be written over a
    // reused page) and reported.
    let mut leaked = false;
    #[cfg(feature = "soc-rk3588")]
    if run.job.as_ref().is_some_and(|j| j.scaling) || run.live.in_use() {
        let t0 = now_ms();
        while crate::drivers::rga_rk3588::busy() {
            if now_ms() - t0 > 200 {
                leaked = true;
                break;
            }
            core::hint::spin_loop();
        }
    }
    if leaked {
        let st = core::mem::replace(
            &mut run.staging,
            PageBuf {
                pa: 0,
                pages: 0,
                len: 0,
            },
        );
        core::mem::forget(st);
        // A live copy may be the job still running: its destination is
        // leaked the same way (fix round 1, 2026-12-10).
        if let Some(lb) = run.live_buf.take() {
            core::mem::forget(lb);
        }
    }
    let ms = now_ms().saturating_sub(run.on_ms);
    let sum = OffSummary {
        stats: run.slots.stats,
        boxes: run.boxes_total,
        ms,
        staging_leaked: leaked,
        seg: run.seg.as_ref().map(|s| s.stats),
        txt: run.txt.as_ref().map(|t| t.stats),
    };
    audit_log(
        principal,
        AuditAction::Detect,
        "detect/off",
        AuditResult::Success,
        sha_word(&run.sha256),
    );
    let model = run
        .model_path
        .rsplit('/')
        .next()
        .unwrap_or(run.model_path.as_str());
    super::interaction_svc::detect_session(
        model,
        run.source.name(),
        sum.stats.captured,
        sum.stats.detected,
        sum.stats.dropped,
        sum.boxes,
        ms,
    );
    drop(run); // frames, staging, model, NPU staging, HDMI DMA freed here
    Ok(sum)
}

pub fn is_on() -> bool {
    ON.load(Ordering::Acquire)
}

/// Pipeline counters (zero when off or busy).
pub fn stats() -> Stats {
    RUN.try_lock()
        .and_then(|g| g.as_ref().map(|r| r.slots.stats))
        .unwrap_or_default()
}

/// The newest published result, or why there is none to show.
pub fn latest_or_reason() -> Result<Detections, &'static str> {
    let Some(g) = RUN.try_lock() else {
        return Err("busy");
    };
    let Some(r) = g.as_ref() else {
        return Err("off");
    };
    let Some(d) = r.published else {
        return Err("no result yet");
    };
    if now_ms().saturating_sub(d.t_ms) > STALE_MS {
        return Err("withdrawn: older than 500 ms");
    }
    Ok(d)
}

/// The newest published result whatever its age (the detection log writes
/// what was reported, once per frame number), None when off, none yet or
/// busy.
pub fn published_raw() -> Option<Detections> {
    RUN.try_lock()?.as_ref()?.published
}

/// What the detection log's first row says: session, source name, frame
/// size and the first word of the model's sha256.
pub fn log_info() -> Option<(u64, &'static str, (u32, u32), u32)> {
    let g = RUN.try_lock()?;
    let r = g.as_ref()?;
    Some((session(), r.source.name(), (r.w, r.h), sha_word(&r.sha256)))
}

/// The newest published result, None when off, none yet or withdrawn
/// (older than `STALE_MS`).  A copy, taken with `try_lock`.
pub fn latest() -> Option<Detections> {
    latest_or_reason().ok()
}

/// Copy the newest published class map into `out` (`try_lock`, no heap) and
/// return its age in ms.  Err: "busy" (contended - the caller may serve its
/// own fresh copy of the same session), "off", "no seg" (`tasks=det`), "no
/// result yet", or withdrawn (older than `STALE_MS`).
pub fn seg_latest_into(out: &mut MaskSet) -> Result<u64, &'static str> {
    let Some(g) = RUN.try_lock() else {
        return Err("busy");
    };
    let Some(r) = g.as_ref() else {
        return Err("off");
    };
    let Some(sg) = r.seg.as_ref() else {
        return Err("no seg");
    };
    if !sg.has_pub {
        return Err("no result yet");
    }
    let age = now_ms().saturating_sub(sg.published.t_ms);
    if age > STALE_MS {
        return Err("withdrawn: older than 500 ms");
    }
    out.clone_from(&sg.published);
    Ok(age)
}

/// The newest published caption and its age in ms.  Err: "busy"
/// (contended), "off", "no txt", "no result yet", or withdrawn (older than
/// `det_caption::stale_ms(every)`).  Second value of Ok = that limit.
pub fn caption_latest() -> Result<(Caption, u64, u64), &'static str> {
    let Some(g) = RUN.try_lock() else {
        return Err("busy");
    };
    let Some(r) = g.as_ref() else {
        return Err("off");
    };
    let Some(t) = r.txt.as_ref() else {
        return Err("no txt");
    };
    if !t.has_pub {
        return Err("no result yet");
    }
    let limit = det_caption::stale_ms(t.every);
    let age = now_ms().saturating_sub(t.published.t_ms);
    if age > limit {
        return Err("withdrawn: older than its freshness limit");
    }
    Ok((t.published, age, limit))
}

/// Picture AND result of the newest publish, under ONE `try_lock` (Task 11
/// fix round 2): the boxes always describe the picture returned.  The luma
/// preview (`PREVIEW_W` x `PREVIEW_H`) is copied into `out` only when its
/// seq differs from `held_seq` (`out` keeps its capacity: no per-frame
/// heap).  Also returns the source frame size the boxes are in.  Err as
/// `latest_or_reason`: "busy", "off", "no result yet", withdrawn.
pub fn pair_into(
    out: &mut Vec<u8>,
    held_seq: u64,
) -> Result<(Detections, (u32, u32)), &'static str> {
    let Some(g) = RUN.try_lock() else {
        return Err("busy");
    };
    let Some(r) = g.as_ref() else {
        return Err("off");
    };
    let Some(d) = r.published else {
        return Err("no result yet");
    };
    if now_ms().saturating_sub(d.t_ms) > STALE_MS {
        return Err("withdrawn: older than 500 ms");
    }
    if d.seq != held_seq || out.len() != r.preview.len() {
        out.clear();
        out.extend_from_slice(&r.preview);
    }
    Ok((d, (r.w, r.h)))
}

/// One live-pane read (2026-12-10): the colour picture of frame `det.seq`
/// and the results computed on that same frame.
pub struct LivePair {
    pub det: Detections,
    /// Source frame size the boxes are in.
    pub frame: (u32, u32),
    /// Size of the colour copy in `out` (XRGB `0xFFRRGGBB`).
    pub pic: (u32, u32),
    /// Capture stamp of the frame (lag basis, as `Detections.t_ms`).
    pub t_ms: u64,
    /// `out` was refilled (seq differs from `held_seq`).
    pub new: bool,
}

/// Newest COMPLETE pair under ONE `try_lock`.  Records `pane_w` x `pane_h`
/// (capped 3840x2160) as the size later copies are made at.  When the newest
/// result's copy was skipped the PREVIOUS complete pair is returned: a
/// result is never returned with another frame's picture.  `out` is
/// refilled only when the pair's seq differs from `held_seq`.  Err "busy",
/// "off", "no result yet" (no complete pair), withdrawn (older than 500 ms).
pub fn live_pair_into(
    out: &mut Vec<u32>,
    pane_w: u32,
    pane_h: u32,
    held_seq: u64,
) -> Result<LivePair, &'static str> {
    let Some(mut g) = RUN.try_lock() else {
        return Err("busy");
    };
    let Some(r) = g.as_mut() else {
        return Err("off");
    };
    r.live_pane = (pane_w.min(dp::LIVE_MAX_W), pane_h.min(dp::LIVE_MAX_H));
    let Some(p) = r.live.read(held_seq) else {
        return Err(if r.live.in_use() {
            "busy"
        } else {
            "no result yet"
        });
    };
    if now_ms().saturating_sub(p.t_ms) > STALE_MS {
        return Err("withdrawn: older than 500 ms");
    }
    let n = p.pic.0 as usize * p.pic.1 as usize;
    let Some(buf) = r.live_buf.as_ref() else {
        return Err("no result yet");
    };
    if p.new || out.len() != n {
        out.clear();
        if out.try_reserve(n).is_err() {
            return Err("busy");
        }
        let b = buf.bytes_ref();
        out.extend(
            b[..n * BPP]
                .chunks_exact(BPP)
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])),
        );
    }
    Ok(LivePair {
        det: p.payload,
        frame: (r.w, r.h),
        pic: p.pic,
        t_ms: p.t_ms,
        new: p.new,
    })
}

/// Live pane bookkeeping (2026-12-10): `Ok((last source frame ms, on))`,
/// `Err(())` when contended (the pane keeps what it knew).
pub fn live_meta() -> Result<(Option<u64>, bool), ()> {
    let g = RUN.try_lock().ok_or(())?;
    Ok(g.as_ref().map_or((None, false), |r| (r.last_src_ms, true)))
}

/// No live pane has asked for 2 s (`live_pane_svc::pump`): stop making
/// colour copies and give the copy buffer back.  `try_lock` only; a buffer
/// RGA2 may still write (`live.in_use()`) is kept until a later call.
/// True when nothing is held any more (or detection is off).
pub fn live_release() -> bool {
    let Some(mut g) = RUN.try_lock() else {
        return false;
    };
    let Some(r) = g.as_mut() else {
        return true;
    };
    r.live_pane = (0, 0);
    if r.live.in_use() || r.live_hold.is_some() {
        return false;
    }
    r.live.clear();
    r.live_buf = None;
    r.live_cap = 0;
    true
}

/// Source-frame size the detections are in (`try_lock`; None when off or
/// contended).  The NXUI overlay maps boxes with it.
pub fn frame_size() -> Option<(u32, u32)> {
    let g = RUN.try_lock()?;
    g.as_ref().map(|r| (r.w, r.h))
}

/// Frame period of the VIDEO source in ms, when known (the overlay dashes
/// against it, never the detection spacing): synthetic 33; HDMI-RX the
/// active-time estimate (its capture-stamp upper bound / 1.5); UVC unknown.
/// `Err(())` = contended (the caller keeps what it knew).
pub fn source_period_ms() -> Result<Option<u64>, ()> {
    let g = RUN.try_lock().ok_or(())?;
    let Some(r) = g.as_ref() else {
        return Ok(None);
    };
    Ok(match r.source {
        Source::Synthetic { .. } => Some(SYNTH_PERIOD_MS),
        #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
        Source::Hdmi => r.hdmi.as_ref().map(|c| (c.period_ms * 2 / 3).max(1)),
        _ => None,
    })
}

/// Monotonic clock the published `t_ms` stamps are in (for ages).
pub fn clock_ms() -> u64 {
    now_ms()
}

/// Session number (changes at every `detect on` / `detect off`).
pub fn session() -> u64 {
    SESSION.load(Ordering::Acquire)
}

/// Read-only state for Python (`cv2.detect_status`): state 0 off, 1 running,
/// 2 AI PAUSED, 3 unknown; reason code 0 none, 1 off, 2 busy, 3 no detection
/// for `STALE_MS`, 4 result older than `STALE_MS`.  Fails closed: AI PAUSED
/// whenever `latest()` would be withdrawn, so `cv2.detections()` None always
/// coincides with a non-running state.  On RUN contention the last snapshot
/// of the same session is returned while younger than `STALE_MS`, else
/// state 3 / busy - never "running" with zero counters.
pub fn py_snapshot() -> (u8, u8, Stats) {
    static LAST: Mutex<Option<(u64, u64, u8, u8, Stats)>> = Mutex::new(None);
    let now = now_ms();
    let sess = session();
    if !is_on() {
        return (0, 1, Stats::default());
    }
    if let Some(g) = RUN.try_lock() {
        let Some(r) = g.as_ref() else {
            return (0, 1, Stats::default());
        };
        let (st, why) = if now.saturating_sub(r.last_done_ms) >= STALE_MS {
            (2, 3)
        } else if r
            .published
            .is_some_and(|d| now.saturating_sub(d.t_ms) > STALE_MS)
        {
            (2, 4)
        } else {
            (1, 0)
        };
        let stats = r.slots.stats;
        if let Some(mut l) = LAST.try_lock() {
            // A cached 'running' is replayed only until the moment it would
            // itself turn into AI PAUSED / withdrawn.
            let until = if st == 1 {
                let done = r.last_done_ms.saturating_add(STALE_MS);
                r.published
                    .map_or(done, |d| done.min(d.t_ms.saturating_add(STALE_MS)))
            } else {
                now.saturating_add(STALE_MS)
            };
            *l = Some((sess, until, st, why, stats));
        }
        return (st, why, stats);
    }
    match LAST.try_lock().and_then(|l| *l) {
        Some((ls, until, st, why, stats)) if ls == sess && now <= until => (st, why, stats),
        _ => (3, 2, Stats::default()),
    }
}

/// Pump hook.  One atomic load when off.
/// `run=core` only: collect a finished worker job and post the next one.
/// For the native frame loops of a live picture (`_gui.live_run`, the NXUI
/// poll), which pump the services about once per 100 ms: called once per
/// shown frame, so a frame's results are not held back for a pump tick.
/// Cheap by construction (no copy, no model run on this core); an inline
/// session is left to the pump, so it never gets more ticks than before.
pub fn tick_core() {
    if !ON.load(Ordering::Acquire) {
        return;
    }
    let Some(mut g) = RUN.try_lock() else {
        return;
    };
    if let Some(r) = g.as_mut() {
        if r.exec == Exec::Core {
            r.step_core(now_ms());
        }
    }
}

pub fn tick(origin: PumpOrigin) {
    if !ON.load(Ordering::Acquire) {
        return;
    }
    if !matches!(
        origin,
        PumpOrigin::MainLoop | PumpOrigin::GuiEventLoop | PumpOrigin::PythonVmHook
    ) {
        return;
    }
    let Some(mut g) = RUN.try_lock() else {
        return;
    };
    if let Some(r) = g.as_mut() {
        r.step(TICK_BUDGET_MS);
    }
}

/// `detect bench [frames]`: drive the pipeline from the console until
/// `frames` more frames are detected (or 60 s), returning
/// (frames, elapsed ms, last stage ms).
pub fn bench(frames: u64, cancel: &mut dyn FnMut() -> bool) -> Option<(u64, u64, [u32; 4])> {
    let start_det = stats().detected;
    let t0 = now_ms();
    loop {
        if cancel() {
            return None;
        }
        {
            let mut g = RUN.try_lock()?;
            let r = g.as_mut()?;
            r.step(50);
            let done = r.slots.stats.detected.saturating_sub(start_det);
            if done >= frames || now_ms() - t0 > 60_000 {
                return Some((done, now_ms() - t0, r.slots.stats.last_ms));
            }
        }
    }
}

/// Status lines for `detect status` (no box coordinates, ever).
pub fn status_lines() -> Vec<String> {
    let mut out = Vec::new();
    let Some(g) = RUN.try_lock() else {
        out.push(String::from("detect: busy, try again"));
        return out;
    };
    let Some(r) = g.as_ref() else {
        out.push(String::from("detect: idle (off)"));
        return out;
    };
    let now = now_ms();
    let mut s = String::new();
    let _ = write!(
        s,
        "detect: on source={}{} {}x{} model={} sha256=",
        r.source.name(),
        if r.source == Source::Hdmi {
            " (board-unverified)"
        } else {
            ""
        },
        r.w,
        r.h,
        r.model_path
    );
    for b in r.sha256.iter() {
        let _ = write!(s, "{b:02x}");
    }
    out.push(s);
    if r.exec_asked == Exec::Core {
        let (jobs, core) = super::bg_job::stats();
        out.push(if r.exec == Exec::Core {
            alloc::format!(
                "detect: run=core (model on a worker core, CPU int8; board-unverified) worker_jobs={jobs} last_core={}",
                core.map_or(-1, i32::from)
            )
        } else {
            String::from("detect: run=inline (run=core asked: this build or boot has no worker core)")
        });
    }
    out.push(alloc::format!(
        "detect: model input {}x{} classes={} anchors={} score={} iou={}",
        r.in_w,
        r.in_h,
        r.classes,
        r.anchors,
        r.score,
        IOU_MAX
    ));
    let hot = r.hot.iter().take(r.grid.len()).filter(|h| **h).count();
    out.push(alloc::format!(
        "detect: {} tiles ({} px, overlap {}) k={} sweep {} frames (cold; {} with {} hot)",
        r.grid.len(),
        TILE,
        OVERLAP,
        r.k,
        r.sched.sweep_frames(r.k, 0),
        r.sched.sweep_frames(r.k, hot),
        hot
    ));
    let st = r.slots.stats;
    out.push(alloc::format!(
        "detect: captured={} detected={} dropped={} failed={}",
        st.captured,
        st.detected,
        st.dropped,
        st.failed
    ));
    // Source rate counted at capture, before the slot logic (2026-12-10):
    // what the source delivers, not what the detector kept.  `live=` names
    // the live-pane path (`live_pane_svc`, atomics only: safe under RUN).
    let fps = r.src_rate.fps_x10(now);
    // `src=lost` (2026-12-16): the HDMI stream stopped (signal gone, mode
    // change, receiver re-initialised); the pump never re-inits.
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    let lost = r.hdmi.as_ref().is_some_and(|c| c.lost);
    #[cfg(not(all(feature = "hdmi-rx", feature = "soc-rk3588")))]
    let lost = false;
    out.push(alloc::format!(
        "detect: src_fps={}.{} live={} live_copy_skipped={}{}{}",
        fps / 10,
        fps % 10,
        super::live_pane_svc::path_label(),
        r.live.skipped,
        super::live_pane_svc::status_suffix(),
        if lost {
            " src=lost (detect off, then detect on)"
        } else {
            ""
        }
    ));
    out.push(alloc::format!(
        "detect: last frame ms scale={} infer={} decode={} total={}",
        st.last_ms[0],
        st.last_ms[1],
        st.last_ms[2],
        st.last_ms[3]
    ));
    let since = now.saturating_sub(r.last_done_ms);
    if since >= STALE_MS {
        out.push(alloc::format!(
            "detect: AI PAUSED (no detection for {since} ms; the picture is not held)"
        ));
    }
    if let Some(sg) = r.seg.as_ref() {
        let mut s = alloc::format!("detect: seg model={} sha256=", sg.model_path);
        for b in sg.sha256.iter() {
            let _ = write!(s, "{b:02x}");
        }
        out.push(s);
        out.push(alloc::format!(
            "detect: seg input {}x{} classes={} map {}x{} (coarse whole frame)",
            sg.in_w,
            sg.in_h,
            sg.classes,
            MAP_W,
            MAP_H
        ));
        out.push(alloc::format!(
            "detect: seg done={} failed={} last ms={}",
            sg.stats.done,
            sg.stats.failed,
            sg.stats.last_ms
        ));
        let since = now.saturating_sub(sg.last_done_ms);
        let up = now.saturating_sub(r.on_ms).max(1);
        let rate_x10 = sg.stats.done * 10_000 / up;
        out.push(alloc::format!(
            "detect: seg every {} frames rate={}.{}/s last seg age_ms={}",
            sg.every,
            rate_x10 / 10,
            rate_x10 % 10,
            since
        ));
        if since >= STALE_MS {
            out.push(alloc::format!(
                "detect: seg AI PAUSED (no segmentation for {since} ms; the picture is not held)"
            ));
        }
        // seq and age only: no mask data on the console (it is persisted).
        if sg.has_pub {
            let age = now.saturating_sub(sg.published.t_ms);
            let mut l =
                alloc::format!("detect: seg result seq={} age_ms={}", sg.published.seq, age);
            if age > STALE_MS {
                l.push_str(" WITHDRAWN (older than 500 ms, not current)");
            }
            out.push(l);
        } else {
            out.push(String::from("detect: seg result none yet"));
        }
    }
    if let Some(t) = r.txt.as_ref() {
        let limit = det_caption::stale_ms(t.every);
        let since = now.saturating_sub(t.last_done_ms);
        let up = now.saturating_sub(r.on_ms).max(1);
        let rate_x10 = t.stats.done * 10_000 / up;
        out.push(alloc::format!(
            "detect: txt backend={} every {} ms rate={}.{}/s done={} failed={} last ms={} limit {} ms",
            t.backend.name(),
            t.every,
            rate_x10 / 10,
            rate_x10 % 10,
            t.stats.done,
            t.stats.failed,
            t.stats.last_ms,
            limit
        ));
        if t.latched {
            out.push(alloc::format!(
                "detect: txt LATCHED OFF (a caption run took {} ms, over the {} ms tick budget; detect off to reset)",
                t.stats.last_ms, TICK_BUDGET_MS
            ));
        }
        if since >= limit {
            out.push(alloc::format!(
                "detect: txt AI PAUSED (no generated text for {since} ms)"
            ));
        }
        // seq, age and length only: the text itself is never on the
        // persisted console (`detect caption` shows it, untee'd).
        if t.has_pub {
            let age = now.saturating_sub(t.published.t_ms);
            let mut l = alloc::format!(
                "detect: Generated text seq={} age_ms={} len={}",
                t.published.seq,
                age,
                t.published.len
            );
            if age > limit {
                l.push_str(" WITHDRAWN (older than its limit, not current)");
            }
            if t.last_failed {
                l.push_str(" last run failed");
            }
            out.push(l);
        } else {
            out.push(String::from("detect: Generated text none yet"));
        }
    }
    match r.published {
        None => out.push(String::from("detect: result none yet")),
        Some(d) => {
            let age = now.saturating_sub(d.t_ms);
            let mut l = alloc::format!("detect: result seq={} age_ms={} boxes={}", d.seq, age, d.n);
            if age > STALE_MS {
                l.push_str(" WITHDRAWN (older than 500 ms, not current)");
            }
            out.push(l);
            for (i, b) in d.as_slice().iter().take(5).enumerate() {
                out.push(alloc::format!(
                    "detect:   box {} seq={} age_ms={} class={} score={}.{:03}",
                    i,
                    d.seq,
                    age,
                    b.class,
                    b.score_x1000 / 1000,
                    b.score_x1000 % 1000
                ));
            }
        }
    }
    out
}

/// Horizontal gradient background (each row is a copy of the first).
fn synth_background(f: &mut [u8], w: u32, h: u32) {
    let row = w as usize * BPP;
    for x in 0..w as usize {
        let v = (x * 255 / w as usize) as u8;
        f[x * BPP] = v; // B
        f[x * BPP + 1] = 96; // G
        f[x * BPP + 2] = 255 - v; // R
        f[x * BPP + 3] = 0xFF;
    }
    let (first, rest) = f.split_at_mut(row);
    for y in 0..(h as usize - 1) {
        rest[y * row..(y + 1) * row].copy_from_slice(first);
    }
}

/// Square position of frame `seq`: a diagonal bounce, deterministic.
fn synth_square_at(seq: u64, w: u32, h: u32) -> (u32, u32) {
    let span_x = u64::from(w - SQUARE);
    let span_y = u64::from(h - SQUARE);
    let p = seq.wrapping_mul(37);
    let bounce = |p: u64, span: u64| {
        let m = p % (2 * span.max(1));
        if m > span {
            2 * span - m
        } else {
            m
        }
    };
    (bounce(p, span_x) as u32, bounce(p * 3 / 5, span_y) as u32)
}

impl Run {
    /// Capture, then detection jobs until `budget_ms` is spent.
    fn step(&mut self, budget_ms: u64) {
        let t0 = now_ms();
        self.poll_live();
        if self.exec == Exec::Core {
            self.step_core(t0);
            return;
        }
        self.capture(t0);
        loop {
            // Lowest priority: a due caption runs only at a frame boundary
            // and ends the tick (never splits or delays a frame's work).
            if self.job.is_none() && self.caption_ready(now_ms()) {
                self.run_caption();
                break;
            }
            if !self.detect_one() {
                break;
            }
            // HDMI (2026-12-16 review): poll the stream between jobs too.
            // One status read when nothing is due; at one poll per tick a
            // 60 Hz source gave a frame per two ticks at best.
            if matches!(self.source, Source::Hdmi) {
                self.capture(now_ms());
            }
            if now_ms().saturating_sub(t0) >= budget_ms {
                break;
            }
        }
    }

    /// Put a new frame into a slot if the source has one.  Never waits.
    fn capture(&mut self, now: u64) {
        match self.source {
            Source::View => self.capture_view(now),
            Source::Synthetic { w, h } => {
                if now < self.next_frame_ms || STALL_SRC.load(Ordering::Relaxed) {
                    return;
                }
                self.src_tick(now);
                // Behind by more than one period: skip ahead, never burst.
                self.next_frame_ms = (self.next_frame_ms + SYNTH_PERIOD_MS).max(now);
                let seq = self.next_seq;
                self.next_seq += 1;
                let Some(slot) = self.slots.on_capture(seq) else {
                    return;
                };
                let (x, y) = synth_square_at(seq, w, h);
                let old = self.slot_sq[slot];
                let f = self.frames[slot].bytes();
                let row = w as usize * BPP;
                if let Some((ox, oy)) = old {
                    // Restore the gradient under the old square.
                    for yy in oy..oy + SQUARE {
                        for xx in ox..ox + SQUARE {
                            let i = yy as usize * row + xx as usize * BPP;
                            let v = (xx as usize * 255 / w as usize) as u8;
                            f[i] = v;
                            f[i + 1] = 96;
                            f[i + 2] = 255 - v;
                        }
                    }
                }
                for yy in y..y + SQUARE {
                    let i = yy as usize * row + x as usize * BPP;
                    f[i..i + SQUARE as usize * BPP].fill(0xF0);
                }
                self.slot_sq[slot] = Some((x, y));
                self.slot_t[slot] = now;
                self.slots.capture_done(slot, seq);
            }
            #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
            Source::Hdmi => {
                // Scoped: `src_tick` borrows all of `self` (board build
                // broke at 1099dc37 - the QEMU builds compile this out).
                // 2026-12-16: the driver's stream (`HdmiCap`); one status
                // read, never a wait, never an `init`.
                let done = match self.hdmi.as_mut() {
                    Some(cap) if !cap.lost => {
                        let r = cap.rx.stream_poll();
                        if cap.rx.stream_take_armed() {
                            cap.armed_ms = Some(now);
                        }
                        match r {
                            Ok(Some(i)) => i,
                            Ok(None) => {
                                // A source that is unplugged just stops
                                // ending frames (review, same day): look at
                                // the lock when none came for a while.
                                if now.saturating_sub(cap.last_frame_ms) > cap.lost_after_ms() {
                                    if crate::drivers::hdmi_rx_rk3588::HdmiRx::signal_present() {
                                        cap.last_frame_ms = now;
                                    } else {
                                        cap.mark_lost();
                                    }
                                }
                                return;
                            }
                            Err(_) => {
                                // Mode change or superseded: the stream is
                                // stopped.  Say so once.
                                cap.mark_lost();
                                return;
                            }
                        }
                    }
                    _ => return,
                };
                self.src_tick(now);
                let Some(cap) = self.hdmi.as_mut() else {
                    return;
                };
                cap.last_frame_ms = now;
                // Honest capture time (round 4; 2026-12-16 review): the
                // frame handed out was in flight when the DMA was pointed
                // at the other buffer (`armed_ms`), so it started no earlier
                // than one true period before that poll; the stamp is one
                // period bound (>= the true period) before it, never newer
                // than the frame.  Too long since that poll = age unknown
                // well enough: dropped (`det_pipeline::capture_stamp`).
                let stamp =
                    super::det_pipeline::capture_stamp(now, cap.armed_ms.take(), cap.period_ms);
                if stamp.is_none() {
                    self.slots.skip_capture();
                }
                let slot_seq = stamp.and_then(|t| {
                    let seq = self.next_seq;
                    self.next_seq += 1;
                    self.slots.on_capture(seq).map(|slot| (slot, seq, t))
                });
                if let Some((slot, seq, t)) = slot_seq {
                    let (pitch, w, h) = (cap.pitch, cap.w as usize, cap.h as usize);
                    let a = cap.bufs[done];
                    crate::arch::aarch64::invalidate_data_cache_range(a, a + pitch * h);
                    // SAFETY: `a..a + pitch * h` lies in the camera's ring
                    // (`hdmi_stream_ring`, identity-mapped, never freed,
                    // checked against `pitch * h` at open); the driver
                    // writes buffer `done` again only after a later
                    // `stream_poll`, and this copy ends before the next.
                    let src = unsafe { core::slice::from_raw_parts(a as *const u8, pitch * h) };
                    let f = self.frames[slot].bytes();
                    for y in 0..h {
                        let r = &src[y * pitch..y * pitch + w * 3];
                        let d = &mut f[y * w * BPP..(y + 1) * w * BPP];
                        // The ring holds B,G,R (`RGB888_STORE_IS_BGR`,
                        // board 2026-12-17) and the slot wants B,G,R,X.
                        for (d, s) in d.chunks_exact_mut(BPP).zip(r.chunks_exact(3)) {
                            d[..3].copy_from_slice(s);
                            d[3] = 0xFF;
                        }
                    }
                    self.slot_t[slot] = t;
                    self.slots.capture_done(slot, seq);
                }
            }
            #[cfg(not(all(feature = "hdmi-rx", feature = "soc-rk3588")))]
            Source::Hdmi => {}
            Source::Camera => {
                // Capture time (round 4): the UVC driver stamps the counter
                // when the frame's reassembly completed (`frame_ready_ticks`,
                // same CNTVCT as `monotonic_ms`).  The picture started at
                // most one frame interval before that; the negotiated
                // interval is not exposed here, so `UVC_PERIOD_UB_MS` (5 fps,
                // the slowest mode the 1080p dongles were seen to pick) is
                // subtracted - never newer than the truth, possibly older.
                // No held frame = nothing to read.
                #[cfg(feature = "usb-uvc")]
                let Some(ready) = crate::drivers::usb_uvc::frame_ready_ticks() else {
                    return;
                };
                // No UVC driver in this build: no camera can be open.
                #[cfg(not(feature = "usb-uvc"))]
                let Some(ready): Option<u64> = None
                else {
                    return;
                };
                let f = crate::arch::aarch64::counter_frequency_hz().max(1);
                let ready_ms = ((u128::from(ready) * 1000) / u128::from(f)) as u64;
                let stamp = ready_ms.saturating_sub(UVC_PERIOD_UB_MS).min(now);
                // Non-blocking: None at once when no new UVC frame decoded.
                let Some(rgb) = crate::drivers::camera::read_frame_fresh() else {
                    return;
                };
                self.src_tick(now);
                let seq = self.next_seq;
                self.next_seq += 1;
                let Some(slot) = self.slots.on_capture(seq) else {
                    return;
                };
                let px = self.w as usize * self.h as usize;
                if rgb.len() < px * 3 {
                    // Geometry changed under us: this frame is lost (the
                    // slot is reclaimed as dropped by the next capture).
                    return;
                }
                let f = self.frames[slot].bytes();
                for (d, s) in f.chunks_exact_mut(BPP).zip(rgb.chunks_exact(3)) {
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = 0xFF;
                }
                self.slot_t[slot] = stamp;
                self.slots.capture_done(slot, seq);
            }
        }
    }

    /// `source=view`: the frame the camera's viewer took last, when the
    /// detector can use one.  On demand only (no frame job in flight): a
    /// copy of every source frame would cost more than the model.
    fn capture_view(&mut self, now: u64) {
        use crate::drivers::camera;
        if self.job.is_some() || self.bg.is_some() {
            return;
        }
        let px = self.w as usize * self.h as usize;
        // The HDMI viewer's own buffer (`camera::view_slot`): no copy was
        // made for the viewer, so this is the only copy of the frame.
        if let Some(v) = camera::view_slot() {
            if v.seq != self.view_seq {
                self.view_seq = v.seq;
                if v.width != self.w as usize
                    || v.height != self.h as usize
                    || v.pitch < v.width * 3
                {
                    // The input's mode changed under the session: no frames
                    // (status shows the result ageing; detect off, then on).
                    return;
                }
                self.src_tick(now);
                // Capture time, never newer than the truth: the frame was
                // complete when the viewer took it and began at most one
                // frame period before that.  The period is not known here;
                // `VIEW_PERIOD_UB_MS` (24 fps) bounds every mode in use.
                let f = crate::arch::aarch64::counter_frequency_hz().max(1);
                let read_ms = ((u128::from(v.ticks) * 1000) / u128::from(f)) as u64;
                let t = read_ms.saturating_sub(VIEW_PERIOD_UB_MS).min(now);
                let seq = self.next_seq;
                self.next_seq += 1;
                let Some(slot) = self.slots.on_capture(seq) else {
                    return;
                };
                if self.exec == Exec::Core {
                    let w = &mut *self.work;
                    w.kind = BG_COPY;
                    w.src = v.phys;
                    w.pitch = v.pitch;
                    w.frame = self.frames[slot].pa;
                    w.fw = v.width;
                    w.fh = v.height;
                    if self.post() {
                        self.bg = Some(Bg::Copy { slot, seq, t });
                    }
                    return;
                }
                crate::arch::aarch64::invalidate_data_cache_range(
                    v.phys,
                    v.phys + v.pitch * v.height,
                );
                // SAFETY: the camera's capture ring (never freed; a frame
                // of this mode fits it, the viewer just showed it from
                // there).  The receiver writes this buffer again only after
                // the viewer's next read, which cannot happen before this
                // copy returns (one core, no yield).
                let src =
                    unsafe { core::slice::from_raw_parts(v.phys as *const u8, v.pitch * v.height) };
                copy_bgr_rows(src, v.pitch, v.width, v.height, self.frames[slot].bytes());
                self.slot_t[slot] = t;
                self.slots.capture_done(slot, seq);
                return;
            }
        }
        // Every other viewer: the packed R,G,B frame it read into the
        // camera buffer.
        let n = u64::from(camera::content_frames());
        if n == self.view_packed {
            return;
        }
        self.view_packed = n;
        let Some(i) = camera::info() else {
            return;
        };
        if i.width != self.w as usize || i.height != self.h as usize || !camera::main_frame_intact()
        {
            return;
        }
        // On a board the generated NO SIGNAL pattern is never analysed as
        // if it were a picture; under QEMU it is the only source there is.
        #[cfg(feature = "soc-rk3588")]
        if camera::last_frame_synthetic() {
            return;
        }
        let rgb = camera::frame_buf();
        if rgb.len() < px * 3 {
            return;
        }
        self.src_tick(now);
        let seq = self.next_seq;
        self.next_seq += 1;
        let Some(slot) = self.slots.on_capture(seq) else {
            return;
        };
        let f = self.frames[slot].bytes();
        for (d, s) in f.chunks_exact_mut(BPP).zip(rgb[..px * 3].chunks_exact(3)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = 0xFF;
        }
        // When the viewer read it is not kept for this route: the slowest
        // camera mode bounds the age, as for `source=camera`.
        self.slot_t[slot] = now.saturating_sub(UVC_PERIOD_UB_MS);
        self.slots.capture_done(slot, seq);
    }

    /// Hand `self.work` to a worker core.
    fn post(&mut self) -> bool {
        let ctx = core::ptr::addr_of_mut!(*self.work).cast::<()>();
        // SAFETY: `work` is boxed (stable address) and lives until `off`,
        // which waits for the job; every buffer it names belongs to this
        // session and is left alone while `self.bg` is Some (`step_core`
        // returns before touching them, readers use only published state).
        unsafe { super::bg_job::post(bg_entry, ctx) }
    }

    /// `run=core`: collect what the worker finished, then post the next
    /// piece.  Core 0 does only the cheap parts here (job layout, decode,
    /// NMS, publish); nothing waits for the model.
    fn step_core(&mut self, now: u64) {
        if let Some(bg) = self.bg {
            if !super::bg_job::poll_done() {
                return;
            }
            self.bg = None;
            self.finish_bg(bg);
        }
        if self.source != Source::View {
            self.capture(now);
        }
        // A frame that ends and the next one that starts, at most.
        for _ in 0..3 {
            if self.bg.is_some() {
                return;
            }
            if self.job.is_none() {
                if self.caption_ready(now_ms()) {
                    self.run_caption();
                    return;
                }
                // A copied frame is analysed BEFORE another one is taken
                // (board 2026-12-19: taking first posted a new copy every
                // time the last one ended - the viewer always has a newer
                // frame at 60 fps - so no frame was ever analysed: AI
                // PAUSED with captured rising and detected 0).
                if !self.begin_frame() {
                    if self.source != Source::View {
                        return;
                    }
                    self.capture(now_ms());
                    if self.bg.is_some() || !self.begin_frame() {
                        return;
                    }
                }
            }
            if !self.post_frame() {
                return;
            }
        }
    }

    /// Post the frame in `self.job` as ONE worker job: every detector input
    /// and, when due, its segmentation.
    fn post_frame(&mut self) -> bool {
        let Some(job) = self.job.as_ref() else {
            return false;
        };
        let t0 = now_ms();
        let (seq, t_capture) = (job.seq, job.t_capture);
        // Text layer: the worker copies the coarse input when a caption is
        // due and no published frame waits for one (`keep_coarse_for_txt`).
        let (txt_in, txt_len) = match self.txt.as_mut() {
            Some(t)
                if !t.latched && !t.in_ready && det_caption::due(t0, t.last_run_ms, t.every) =>
            {
                t.in_frame = Some((seq, t_capture));
                (t.input.as_mut_ptr() as usize, t.input.len())
            }
            _ => (0, 0),
        };
        let seg = match (job.seg_todo, self.seg.as_mut()) {
            (true, Some(seg)) => core::ptr::addr_of_mut!(**seg) as usize,
            _ => 0,
        };
        let w = &mut *self.work;
        w.kind = BG_FRAME;
        w.frame = self.frames[job.slot].pa;
        w.fw = self.w as usize;
        w.fh = self.h as usize;
        w.jobs = job.jobs;
        w.n_jobs = job.n_jobs;
        w.classes = self.classes;
        w.anchors = self.anchors;
        w.score = self.score;
        w.acc = Detections::empty(seq, t_capture);
        w.seg_todo = seg != 0;
        w.seg = seg;
        w.txt_in = txt_in;
        w.txt_len = txt_len;
        w.crop = self.crop.as_mut_ptr() as usize;
        w.crop_len = self.crop.len();
        w.staging = self.staging.pa;
        w.staging_len = self.staging.len;
        w.in_w = self.in_w;
        w.in_h = self.in_h;
        w.input = self.input.as_mut_ptr() as usize;
        w.input_len = self.input.len();
        w.model = core::ptr::addr_of_mut!(self.model) as usize;
        w.cpu = core::ptr::addr_of_mut!(self.cpu) as usize;
        if !self.post() {
            return false;
        }
        self.bg = Some(Bg::Frame);
        true
    }

    /// The worker ended `bg`: take its result into the session's state.
    fn finish_bg(&mut self, bg: Bg) {
        match bg {
            Bg::Copy { slot, seq, t } => {
                self.slot_t[slot] = t;
                self.slots.capture_done(slot, seq);
            }
            Bg::Frame => {
                let Some(mut job) = self.job.take() else {
                    return;
                };
                let (ok, acc, ms, seg_done, seg_ok, seg_lb, seg_ms) = {
                    let w = &*self.work;
                    (w.ok, w.acc, w.ms, w.seg_todo, w.seg_ok, w.lb, w.seg_ms)
                };
                let t1 = now_ms();
                job.acc = acc;
                job.failed = !ok;
                job.next = job.n_jobs;
                // Scale, run and decode all happened on the worker.
                job.ms[1] = ms;
                self.publish_det(&mut job);
                job.ms[2] = now_ms().saturating_sub(t1) as u32;
                if seg_done {
                    // `seg_publish` takes the start of the seg run.
                    let seg_t0 = now_ms().saturating_sub(u64::from(seg_ms));
                    self.seg_publish(&job, seg_ok, seg_lb, seg_t0);
                }
                self.release(job);
            }
        }
    }

    /// Advance detection by one model input.  False when there is nothing
    /// to do now (no frame, or the scaler is still busy).
    fn detect_one(&mut self) -> bool {
        if self.job.is_none() && !self.begin_frame() {
            return false;
        }
        self.detect_input()
    }

    /// Take the newest Ready frame and lay out its jobs (coarse + tiles).
    /// False when there is no frame to take.
    fn begin_frame(&mut self) -> bool {
        {
            let Some((slot, seq)) = self.slots.take_for_detect() else {
                return false;
            };
            let mut jobs = [Rect::default(); MAX_PER_FRAME + 1];
            jobs[0] = Rect {
                x: 0,
                y: 0,
                w: self.w,
                h: self.h,
            };
            let (n, idx) = self.sched.next(self.k, &self.hot[..self.grid.len()]);
            for i in 0..n {
                jobs[1 + i] = self.grid.tiles()[idx[i] as usize];
            }
            self.job = Some(FrameJob {
                slot,
                seq,
                t_capture: self.slot_t[slot],
                jobs,
                n_jobs: 1 + n,
                next: 0,
                scaling: false,
                failed: false,
                acc: Detections::empty(seq, self.slot_t[slot]),
                ms: [0; 3],
                seg_todo: self.seg.as_mut().is_some_and(|sg| {
                    let due = sg.frames % u64::from(sg.every) == 0;
                    sg.frames += 1;
                    due
                }),
            });
        }
        true
    }

    /// One model input of the frame in `self.job`, on this core.
    fn detect_input(&mut self) -> bool {
        let Some(mut job) = self.job.take() else {
            return false;
        };
        if job.next >= job.n_jobs {
            // Detections already published; only the coarse segmentation
            // job is left.  The slot is released after it.
            self.run_seg(&job);
            self.release(job);
            return true;
        }
        let rect = job.jobs[job.next];
        let lb = det_decode::letterbox(rect, self.in_w, self.in_h);
        let t0 = now_ms();
        if !self.scale(&mut job, rect, &lb) {
            self.job = Some(job);
            return false; // RGA2 still running: next tick
        }
        let t1 = now_ms();
        if job.next == 0 {
            self.keep_coarse_for_txt(&job, t1);
        }
        // XRGB -> f32 CHW RGB.
        let plane = (self.in_w * self.in_h) as usize;
        to_chw(self.staging.bytes_ref(), plane, &mut self.input);
        let run = if FAIL_INFER.load(Ordering::Relaxed) {
            Err(super::nxgraph::NxError::BadInput)
        } else {
            self.model.run(&self.input, &mut self.backend)
        };
        let ok = match run {
            Ok(out) => {
                let t2 = now_ms();
                det_decode::decode_yolo(
                    out,
                    self.classes,
                    self.anchors,
                    &lb,
                    rect,
                    self.score,
                    IOU_MAX,
                    &mut job.acc,
                );
                job.ms[1] = job.ms[1].saturating_add((t2 - t1) as u32);
                job.ms[2] = job.ms[2].saturating_add((now_ms() - t2) as u32);
                true
            }
            Err(_) => false,
        };
        job.ms[0] = job.ms[0].saturating_add((t1 - t0) as u32);
        // One failed input fails the whole frame: a partial frame must never
        // be published as if every tile had been screened.
        job.failed |= !ok;
        job.next += 1;
        if job.next < job.n_jobs {
            self.job = Some(job);
            return true;
        }
        // Publish the detections NOW (never held for the seg run), then
        // keep the slot pinned for the seg job when one is due.
        self.publish_det(&mut job);
        if job.seg_todo {
            self.job = Some(job);
        } else {
            self.release(job);
        }
        true
    }

    /// Letterbox `rect` of the job's frame into `staging`.  True when the
    /// staging buffer holds the result.
    fn scale(&mut self, job: &mut FrameJob, rect: Rect, lb: &Letterbox) -> bool {
        let (sw, sh) = det_decode::scaled_size(rect, lb, self.in_w, self.in_h);
        #[cfg(feature = "soc-rk3588")]
        {
            use crate::drivers::rga_rk3588 as rga;
            if !job.scaling && !rga::busy() {
                // The scaler writes only the scaled rectangle: zero the pad
                // bars of THIS input first (a CPU memset of at most one
                // model input - cheaper than a second RGA2 fill job and its
                // own completion poll) and write them back to memory before
                // RGA2 runs, since the CPU reads the buffer through an
                // invalidate afterwards.
                let st = self.staging.bytes();
                det_decode::clear_pad(st, self.in_w, self.in_h, BPP, lb, sw, sh);
                let a = st.as_ptr() as usize;
                crate::arch::aarch64::clean_data_cache_range(a, a + st.len());
            }
            if job.scaling {
                if rga::busy() {
                    return false;
                }
                job.scaling = false;
                let st = self.staging.bytes_ref();
                let a = st.as_ptr() as usize;
                crate::arch::aarch64::invalidate_data_cache_range(a, a + st.len());
                return true;
            }
            if rga::busy() {
                return false; // someone else's job: never wait
            }
            let stride = self.w as usize * BPP;
            let src = self.frames[job.slot].pa + rect.y as usize * stride + rect.x as usize * BPP;
            if rga::blit_submit(
                src,
                stride,
                rect.w,
                rect.h,
                self.staging.pa,
                self.in_w as usize * BPP,
                lb.pad_x,
                lb.pad_y,
                sw,
                sh,
            ) {
                job.scaling = true;
                return false;
            }
            // Refused (geometry or engine down): CPU path below.
        }
        #[cfg(not(feature = "soc-rk3588"))]
        let _ = &job.scaling;
        let (fw, fh, in_w, in_h) = (self.w as usize, self.h as usize, self.in_w, self.in_h);
        let frame = self.frames[job.slot].bytes_ref();
        cpu_letterbox(
            frame,
            fw,
            fh,
            rect,
            lb,
            sw,
            sh,
            &mut self.crop,
            self.staging.bytes(),
            in_w,
            in_h,
        );
        true
    }

    /// The frame's coarse segmentation: letterbox the WHOLE frame into the
    /// seg input on the CPU, run the seg model, decode the class map and
    /// publish it with the frame's seq and capture time.  A failure is
    /// counted in seg `failed` and publishes nothing; detections unaffected.
    fn run_seg(&mut self, job: &FrameJob) {
        let (fw, fh) = (self.w, self.h);
        let Some(seg) = self.seg.as_mut() else {
            return;
        };
        let t0 = now_ms();
        let frame = self.frames[job.slot].bytes_ref();
        let (ok, lb) = seg_compute(frame, fw, fh, seg, false);
        self.seg_publish(job, ok, lb, t0);
    }

    /// Publish (or count as failed) the class map `seg_compute` left in
    /// `seg.work`, with the frame's seq and capture time.
    fn seg_publish(&mut self, job: &FrameJob, ok: bool, lb: Letterbox, t0: u64) {
        let (fw, fh) = (self.w, self.h);
        let Some(seg) = self.seg.as_mut() else {
            return;
        };
        let now = now_ms();
        seg.stats.last_ms = now.saturating_sub(t0) as u32;
        if !ok {
            seg.stats.failed += 1;
            return;
        }
        let w = &mut seg.work;
        w.seq = job.seq;
        w.t_ms = job.t_capture;
        w.lb = lb;
        w.in_w = seg.in_w;
        w.in_h = seg.in_h;
        w.frame_w = fw;
        w.frame_h = fh;
        core::mem::swap(&mut seg.work, &mut seg.published);
        seg.has_pub = true;
        seg.stats.done += 1;
        seg.last_done_ms = now;
    }

    /// All det jobs of the frame are done: final NMS (always), publish,
    /// update the hot tiles.  The slot is NOT freed here (`release`).
    fn publish_det(&mut self, job: &mut FrameJob) {
        if job.failed {
            // Never publish a frame whose screening did not complete:
            // `last_done_ms` stays, so a persistent failure turns into
            // `AI PAUSED` after STALE_MS and the last good result is
            // withdrawn by age.
            return;
        }
        det_decode::nms(&mut job.acc, IOU_MAX);
        for (i, t) in self.grid.tiles().iter().enumerate() {
            self.hot[i] = job.acc.as_slice().iter().any(|b| {
                let cx = u32::from(b.x) + u32::from(b.w) / 2;
                let cy = u32::from(b.y) + u32::from(b.h) / 2;
                cx >= t.x && cx < t.x + t.w && cy >= t.y && cy < t.y + t.h
            });
        }
        self.boxes_total += job.acc.n as u64;
        job.acc.seq = job.seq;
        job.acc.t_ms = job.t_capture;
        self.fill_preview(job.slot);
        // The colour copy of THIS frame, while its slot is still pinned;
        // skipped = the previous complete pair stays (never these boxes
        // over another frame's picture).
        // No pane asked yet: nothing to copy and nothing counted skipped.
        if self.live_pane != (0, 0) {
            match self.live_copy(job.slot) {
                LiveCopy::Done(pic) => {
                    self.live
                        .on_publish(job.seq, job.t_capture, job.acc, Some(pic));
                }
                LiveCopy::Pending(pic, gen) => {
                    self.live
                        .on_pending(job.seq, job.t_capture, job.acc, pic, now_ms(), gen);
                }
                LiveCopy::Skipped => {
                    self.live.on_publish(job.seq, job.t_capture, job.acc, None);
                }
            }
        }
        self.published = Some(job.acc);
        if let Some(t) = self.txt.as_mut() {
            if t.in_frame.is_some_and(|(s, _)| s == job.seq) {
                t.in_ready = true;
            }
        }
        self.slots.record_ms(job.ms[0], job.ms[1], job.ms[2]);
        self.last_done_ms = now_ms();
    }

    /// The coarse input of this frame is in `staging`: copy it for the text
    /// layer when a caption is due and no published frame waits for one.
    fn keep_coarse_for_txt(&mut self, job: &FrameJob, now: u64) {
        let Some(t) = self.txt.as_mut() else {
            return;
        };
        // Latched: no copy (review 2026-12-09: a memcpy per frame for nothing).
        if t.latched || t.in_ready || !det_caption::due(now, t.last_run_ms, t.every) {
            return;
        }
        let st = self.staging.bytes_ref();
        let n = t.input.len().min(st.len());
        t.input[..n].copy_from_slice(&st[..n]);
        t.in_frame = Some((job.seq, job.t_capture));
    }

    fn caption_ready(&self, now: u64) -> bool {
        self.txt.as_ref().is_some_and(|t| {
            !t.latched && t.in_ready && det_caption::due(now, t.last_run_ms, t.every)
        })
    }

    /// One caption on the kept coarse input; published with that frame's
    /// seq and capture time.  A failure (or empty text) publishes nothing.
    fn run_caption(&mut self) {
        let (in_w, in_h) = (self.in_w, self.in_h);
        let Some(t) = self.txt.as_mut() else {
            return;
        };
        let Some((seq, t_capture)) = t.in_frame.take() else {
            t.in_ready = false;
            return;
        };
        t.in_ready = false;
        if t.latched {
            return;
        }
        t.last_run_ms = Some(now_ms());
        let mut cap = Caption::empty();
        let mut ms = 0u64;
        let slow = SLOW_TXT.load(Ordering::Relaxed);
        let mut first = true;
        // The fault spin runs between the two clock reads: really timed.
        let mut clock = || {
            let v = now_ms();
            if slow && first {
                while now_ms().saturating_sub(v) < 30 {
                    core::hint::spin_loop();
                }
            }
            first = false;
            v
        };
        let outcome = det_caption::run_once(
            &mut *t.backend,
            &t.input,
            in_w,
            in_h,
            &mut t.raw,
            FAIL_TXT.load(Ordering::Relaxed),
            TICK_BUDGET_MS,
            &mut clock,
            &mut cap,
            &mut ms,
        );
        let now = now_ms();
        t.stats.last_ms = ms.min(u64::from(u32::MAX)) as u32;
        match outcome {
            det_caption::RunOutcome::Ok => t.last_failed = false,
            det_caption::RunOutcome::Failed => {
                t.stats.failed += 1;
                t.last_failed = true;
                return;
            }
            det_caption::RunOutcome::OverBudget => {
                // Latched off for the session: a caption run must never
                // eat the detector's tick (CaptionBackend precondition).
                t.stats.failed += 1;
                t.last_failed = true;
                t.latched = true;
                return;
            }
        }
        cap.seq = seq;
        cap.t_ms = t_capture;
        t.published = cap;
        t.has_pub = true;
        t.stats.done += 1;
        t.last_done_ms = now;
    }

    /// Nearest-sample luma of slot `slot` into `preview` (no heap).  The
    /// slot is still pinned by the job being published.  Synthetic frames
    /// are CPU-written; a DMA-filled slot is read the way the CPU crop
    /// path already reads it.
    fn fill_preview(&mut self, slot: usize) {
        let (w, h) = (self.w as usize, self.h as usize);
        let f = self.frames[slot].bytes();
        for py in 0..PREVIEW_H {
            let row = (py * h / PREVIEW_H) * w * BPP;
            for px in 0..PREVIEW_W {
                let i = row + (px * w / PREVIEW_W) * BPP;
                let (b, g, r) = (u32::from(f[i]), u32::from(f[i + 1]), u32::from(f[i + 2]));
                self.preview[py * PREVIEW_W + px] = ((29 * b + 150 * g + 77 * r) >> 8) as u8;
            }
        }
    }

    /// A submitted RGA2 live copy is done once the engine is idle: it
    /// becomes the pair and the held slot is released.  Polled, never
    /// waited (fix round 1, 2026-12-10: the pump holds RUN).
    /// One frame delivered by the source (counted before the slot logic).
    fn src_tick(&mut self, now: u64) {
        self.src_rate.tick(now);
        self.last_src_ms = Some(now);
    }

    fn poll_live(&mut self) {
        #[cfg(feature = "soc-rk3588")]
        let (busy, gen) = (
            crate::drivers::rga_rk3588::busy(),
            crate::drivers::rga_rk3588::job_gen(),
        );
        #[cfg(not(feature = "soc-rk3588"))]
        let (busy, gen) = (false, 0);
        if self.live.pending() && !busy {
            // RGA2 wrote the destination behind the CPU cache: drop any
            // line cached before the write so the reader sees its bytes
            // (fix round 2, 2026-12-10).
            if let Some(b) = self.live_buf.as_ref() {
                crate::arch::aarch64::invalidate_data_cache_range(b.pa, b.pa + b.len);
            }
        }
        match self.live.poll(now_ms(), busy, gen) {
            LivePoll::Completed | LivePoll::TimedOut | LivePoll::Foreign => {
                // Timed out: the slot is released (RGA2 may still READ it,
                // harmless); the buffer stays quarantined until idle.
                if let Some(j) = self.live_hold.take() {
                    self.release_now(j);
                }
            }
            LivePoll::Idle | LivePoll::Waiting => {}
        }
    }

    /// Colour copy of slot `slot` for the live pane (2026-12-10): sized to
    /// the last pane asked for; RGA2 submitted when idle (the detector's
    /// crop owns it otherwise: skip) and finished by `poll_live`; CPU
    /// nearest without RGA2 or when the buffer is not DMA-reachable.
    fn live_copy(&mut self, slot: usize) -> LiveCopy {
        self.poll_live();
        if self.live_pane == (0, 0) || self.live.in_use() {
            return LiveCopy::Skipped;
        }
        #[cfg(feature = "soc-rk3588")]
        let (rga_present, rga_busy) = (true, crate::drivers::rga_rk3588::busy());
        #[cfg(not(feature = "soc-rk3588"))]
        let (rga_present, rga_busy) = (false, false);
        let plan = dp::live_copy_plan(
            (self.w, self.h),
            self.frames[slot].len,
            BPP,
            self.live_pane,
            rga_present,
            rga_busy,
        );
        let (w, h, rga) = match plan {
            CopyPlan::Skip => return LiveCopy::Skipped,
            CopyPlan::Rga { w, h } => (w, h, true),
            CopyPlan::Cpu { w, h } => (w, h, false),
        };
        let px = w as usize * h as usize;
        if px > self.live_cap {
            // Grow: the old picture goes with its buffer, so the pair goes
            // too (a later skip must not pair old results with nothing).
            self.live.clear();
            self.live_buf = None;
            self.live_cap = 0;
            let Some(b) = PageBuf::alloc(px * BPP) else {
                return LiveCopy::Skipped;
            };
            // The WHOLE buffer must be below 4 GiB for RGA2; one that is
            // not is kept (no alloc/free per publish) and copied by CPU.
            let end = (b.pa + b.len).saturating_sub(1) as u64;
            self.live_cpu_only =
                !(super::memory::dma_pa_ok(b.pa as u64) && super::memory::dma_pa_ok(end));
            self.live_buf = Some(b);
            self.live_cap = px;
        }
        let rga = rga && !self.live_cpu_only;
        let src_pa = self.frames[slot].pa;
        let (sw, sh) = (self.w as usize, self.h as usize);
        let Some(buf) = self.live_buf.as_mut() else {
            return LiveCopy::Skipped;
        };
        #[cfg(feature = "soc-rk3588")]
        if rga {
            // The destination is read by the CPU afterwards: clean+invalidate
            // it now so no dirty line is evicted over RGA2's write.
            let d = buf.pa;
            crate::arch::aarch64::flush_data_cache_range(d, d + px * BPP);
            if crate::drivers::rga_rk3588::blit_submit(
                src_pa,
                sw * BPP,
                self.w,
                self.h,
                buf.pa,
                w as usize * BPP,
                0,
                0,
                w,
                h,
            ) {
                return LiveCopy::Pending((w, h), crate::drivers::rga_rk3588::job_gen());
            }
            if crate::drivers::rga_rk3588::busy() {
                return LiveCopy::Skipped; // lost the race: never wait
            }
            // Refused the geometry: CPU path below.
        }
        // CPU nearest: overwrites the whole w x h picture, so nothing of
        // the previous frame remains.
        let _ = (rga, src_pa);
        let src = self.frames[slot].bytes_ref();
        let dst = buf.bytes();
        let (wu, hu) = (w as usize, h as usize);
        for y in 0..hu {
            let srow = (y * sh / hu) * sw * BPP;
            let drow = y * wu * BPP;
            for x in 0..wu {
                let si = srow + (x * sw / wu) * BPP;
                let di = drow + x * BPP;
                dst[di..di + 3].copy_from_slice(&src[si..si + 3]);
                dst[di + 3] = 0xFF;
            }
        }
        LiveCopy::Done((w, h))
    }

    /// Every job of the frame (det and, when due, seg) has run: free the
    /// slot, counted as detected or failed.
    fn release(&mut self, job: FrameJob) {
        if self.live.pending() && self.live_hold.is_none() {
            // (a timed-out copy is no longer pending: its slot is free)
            // RGA2 still reads this slot for the live copy: keep it pinned
            // until `poll_live` sees the engine idle.
            self.live_hold = Some(job);
            return;
        }
        self.release_now(job);
    }

    fn release_now(&mut self, job: FrameJob) {
        if job.failed {
            self.slots.detect_failed(job.slot);
        } else {
            self.slots.detect_done(job.slot);
        }
    }
}
