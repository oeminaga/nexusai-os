//! Demo video stream formats, geometry, pacing and rate meter (2026-11-21,
//! operator: "add video stream at 30, 60 at 4k, 2k, 1080p ... videos should
//! be fake ... for demo").
//!
//! Pure leaf - no hardware, no clock, no allocation beyond the tag string -
//! so the host tests pin it (`tests/medical_gui_tests.rs`).  The glue that
//! owns the RK3588 buffers, RGA2 and the VOP2 overlay window lives in
//! `demo_stream_hd.rs`; everything that can be decided without silicon is
//! decided here.
//!
//! The stream is a stand-in for a real endoscopy-tower source: a native-size
//! frame buffer refreshed at the nominal rate.  The CONTENT is the scripted
//! `endo_demo` picture, so every tag this module builds ends in `DEMO`, and
//! the rate it prints is the measured one, never the nominal one.
//!
//! Spec: docs/superpowers/specs/2026-11-21-demo-video-stream-design.md.

extern crate alloc;

use alloc::string::String;

/// Stream resolutions.  "2K" is 2560x1440 here, not DCI 2048x1080 (spec
/// non-goal).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Res {
    P1080,
    P1440,
    P2160,
}

impl Res {
    pub fn dims(self) -> (u32, u32) {
        match self {
            Res::P1080 => (1920, 1080),
            Res::P1440 => (2560, 1440),
            Res::P2160 => (3840, 2160),
        }
    }

    /// `1080p` | `2k` | `1440p` | `4k` | `2160p`, ASCII case-insensitive.
    pub fn parse(s: &str) -> Option<Res> {
        const NAMES: [(&str, Res); 5] = [
            ("1080p", Res::P1080),
            ("2k", Res::P1440),
            ("1440p", Res::P1440),
            ("4k", Res::P2160),
            ("2160p", Res::P2160),
        ];
        NAMES
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(s))
            .map(|(_, r)| *r)
    }

    /// The name the tag shows.
    pub fn short(self) -> &'static str {
        match self {
            Res::P1080 => "1080p",
            Res::P1440 => "2K",
            Res::P2160 => "4K",
        }
    }
}

/// A stream format: a resolution at 30 or 60 frames per second.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Format {
    pub res: Res,
    pub fps: u32,
}

/// Only 30 and 60 are stream rates (spec goal 1).
pub fn parse_format(res: &str, fps: &str) -> Option<Format> {
    let res = Res::parse(res)?;
    let fps = match fps {
        "30" => 30,
        "60" => 60,
        _ => return None,
    };
    Some(Format { res, fps })
}

/// Sub-frame phases per 10 fps script frame (the script is written in 100 ms
/// frames; a 60 fps stream shows six new pictures inside each).
pub fn phases(fps: u32) -> u32 {
    (fps / 10).max(1)
}

/// A placed rectangle.  `x`/`y` may be negative for a `cover` placement that
/// overhangs its destination.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// Aspect-preserving placement of a `src_w x src_h` picture in a
/// `dst_w x dst_h` area, centred, whole pixels, even sizes (RGA2 and the VOP2
/// scaler both want even extents).  `cover` fills the area and overhangs;
/// otherwise the picture is contained and letter/pillarboxed.
pub fn fit(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32, cover: bool) -> Place {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Place {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        };
    }
    let (sw, sh, dw, dh) = (
        u64::from(src_w),
        u64::from(src_h),
        u64::from(dst_w),
        u64::from(dst_h),
    );
    // Compare dst_w/src_w with dst_h/src_h without dividing.
    let width_limited = dw * sh <= dh * sw;
    let by_width = width_limited != cover;
    let (w, h) = if by_width {
        (dw, dw * sh / sw)
    } else {
        (dh * sw / sh, dh)
    };
    let (w, h) = ((w & !1).max(2), (h & !1).max(2));
    Place {
        x: ((dw as i64 - w as i64) / 2) as i32,
        y: ((dh as i64 - h as i64) / 2) as i32,
        w: w as u32,
        h: h as u32,
    }
}

/// Where the sub-rectangle `pic` of a `src_w x src_h` source lands when the
/// whole source is shown at `outer`.  Used to put the lesion boxes on the
/// 4:3 picture inside the pillarboxed 16:9 stream frame.
pub fn inner(outer: Place, src_w: u32, src_h: u32, pic: Place) -> Place {
    if src_w == 0 || src_h == 0 {
        return outer;
    }
    let (ow, oh) = (i64::from(outer.w), i64::from(outer.h));
    let (sw, sh) = (i64::from(src_w), i64::from(src_h));
    Place {
        x: outer.x + (i64::from(pic.x) * ow / sw) as i32,
        y: outer.y + (i64::from(pic.y) * oh / sh) as i32,
        w: (i64::from(pic.w) * ow / sw) as u32,
        h: (i64::from(pic.h) * oh / sh) as u32,
    }
}

/// Frame pacer.  Deadlines sit at `base + k * 1 s / fps` computed from the
/// frame index, so the 2/3 us a 60 fps period loses to integer division
/// never accumulates: 600 frames take exactly 10 s.
///
/// At most one frame per call.  More than one period late (the GUI thread
/// was busy drawing vitals, which outrank the video): the missed frames are
/// counted as dropped and the schedule restarts from now - a late producer
/// never floods the display with a burst of stale frames.
pub struct Pacer {
    fps: u64,
    base_us: u64,
    k: u64,
    pub dropped: u32,
}

impl Pacer {
    /// The first frame is due at `now_us`.
    pub fn new(fps: u32, now_us: u64) -> Pacer {
        Pacer {
            fps: u64::from(fps.max(1)),
            base_us: now_us,
            k: 0,
            dropped: 0,
        }
    }

    fn deadline(&self) -> u64 {
        self.base_us + self.k * 1_000_000 / self.fps
    }

    pub fn due(&mut self, now_us: u64) -> bool {
        let d = self.deadline();
        if now_us < d {
            return false;
        }
        let late = now_us - d;
        let period = 1_000_000 / self.fps;
        if late > period {
            let skipped = late * self.fps / 1_000_000;
            self.dropped = self.dropped.saturating_add(skipped as u32);
            self.base_us = now_us;
            self.k = 1;
        } else {
            self.k += 1;
        }
        true
    }

    /// Microseconds until the next frame is due; 0 when it already is.
    pub fn wait_us(&self, now_us: u64) -> u64 {
        self.deadline().saturating_sub(now_us)
    }

    /// One frame could not be produced at its due time (RGA2 busy with
    /// someone else's job, the previous flip not latched).
    pub fn note_drop(&mut self) {
        self.dropped = self.dropped.saturating_add(1);
    }
}

/// Measured rate: frames noted in the last second, in tenths.  A ring of the
/// last 64 stamps is enough for 60 fps and needs no allocation.
pub struct FpsMeter {
    stamps: [u64; 64],
    n: usize,
    head: usize,
}

impl Default for FpsMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl FpsMeter {
    pub const fn new() -> FpsMeter {
        FpsMeter {
            stamps: [0; 64],
            n: 0,
            head: 0,
        }
    }

    pub fn note(&mut self, now_us: u64) {
        self.stamps[self.head] = now_us;
        self.head = (self.head + 1) % self.stamps.len();
        self.n = (self.n + 1).min(self.stamps.len());
    }

    /// Frames in the last second, times 10.  The window is half-open -
    /// `(now - 1 s, now]` - so a steady 30 fps reads 30.0, not 31.0 (a
    /// closed window counts the frame on each edge).
    pub fn x10(&self, now_us: u64) -> u32 {
        let live = self.stamps[..self.n]
            .iter()
            .filter(|&&s| s <= now_us && now_us - s < 1_000_000)
            .count();
        (live * 10) as u32
    }

    pub fn reset(&mut self) {
        self.n = 0;
        self.head = 0;
    }
}

/// How the stream reaches the screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Path {
    /// VOP2 Cluster0 overlay window scans the stream buffer (the 4K60 path).
    Overlay,
    /// RGA2 blits the stream buffer into the GUI pane.
    Rga,
    /// No stream buffer: the script frame is upscaled on the CPU.
    Simulated,
}

impl Path {
    pub fn name(self) -> &'static str {
        match self {
            Path::Overlay => "overlay",
            Path::Rga => "rga",
            Path::Simulated => "simulated",
        }
    }
}

/// The pane's tag, e.g. `4K60  58.7 fps  DEMO`.  The rate is the measured
/// one and `DEMO` is never dropped (spec anti-goal).  `source_1080` marks
/// approach 2c (a 1080p buffer upscaled by the display hardware).
pub fn tag(f: Format, measured_x10: u32, path: Path, source_1080: bool) -> String {
    let note = if path == Path::Simulated {
        " simulated"
    } else if source_1080 {
        " (1080p source)"
    } else {
        ""
    };
    alloc::format!(
        "{}{}{}  {}.{} fps  DEMO",
        f.res.short(),
        f.fps,
        note,
        measured_x10 / 10,
        measured_x10 % 10
    )
}

// ── Producer state machine ──────────────────────────────────────────────────

/// What the glue must do after a [`Core::step`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Do {
    Nothing,
    /// Draw the next frame and start the RGA2 job into stream buffer `back`,
    /// then report whether the job started with [`Core::submitted`].
    Render {
        back: usize,
    },
    /// The finished frame is in buffer `to`: point the display at it.
    Flip {
        to: usize,
    },
    /// The submitted job has been running for [`JOB_TIMEOUT_US`]: reset the
    /// engine and stop using it (final review I4).
    Abort,
}

/// Snapshot for the tag and `monitor video status`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stats {
    pub format: Format,
    /// Frames that reached the screen in the last second, in tenths.
    pub shown_x10: u32,
    /// Frames the producer finished in the last second, in tenths.
    pub produced_x10: u32,
    pub dropped: u32,
    /// Duration of the last RGA2 job, submit to done.
    pub last_job_us: u64,
}

/// A flip that has not latched this long after it was issued is treated as
/// latched: a panel with no vsync progress (dead dclk, unplugged) must slow
/// the stream down, never hang it (plan Review Focus 5).
const FLIP_TIMEOUT_US: u64 = 100_000;

/// A stream job that has not finished this long after submit is hung (a 4K
/// fill is ~10 ms).  The producer does not wait on its jobs, so nobody else
/// would ever reset the engine - and every other RGA2 user (the GUI present
/// blit among them) spins on the busy bit before it starts (final review I4).
pub const JOB_TIMEOUT_US: u64 = 200_000;

/// GUI doze for a producer wait: rounded UP to whole milliseconds.  The doze
/// is what runs the service pump (SSH, the medical listeners, the safety
/// link); rounding a 1..999 us "look again soon" down to 0 made the loop spin
/// without it for as long as the pipeline sat in that band (final review I5).
pub fn doze_ms(wait_us: u64) -> u32 {
    u32::try_from(wait_us.div_ceil(1_000)).unwrap_or(u32::MAX)
}

/// Title row of a streaming pane.  The tag leads: when the row is too narrow
/// the label and lesion names are what truncation removes, never the measured
/// rate or `DEMO` (spec anti-goal; final review I2).
pub fn title(tag: &str, label: &str, findings: &[Option<&str>]) -> String {
    let mut t = String::from(tag);
    if !label.is_empty() {
        t.push_str("   ");
        t.push_str(label);
    }
    for f in findings.iter().flatten() {
        t.push_str("  ");
        t.push_str(f);
    }
    t
}

/// The producer's sequencing, free of hardware: render -> RGA2 job -> flip
/// -> latch, over two stream buffers.
///
/// One frame is in the pipeline at a time.  A new render starts only when
/// the previous job is done AND the previous flip has latched, because the
/// buffer the display scans until the latch is the one the next frame is
/// written to.  At 60 Hz that is not a rate limit: a job that finishes inside
/// the frame is flipped, latches at the vsync, and the next frame is due at
/// that same instant.  A job slower than a frame period shows up as a lower
/// measured rate and a drop count - never as a tear.
pub struct Core {
    f: Format,
    pacer: Pacer,
    shown: FpsMeter,
    produced: FpsMeter,
    /// Stream buffer on screen (or being flipped to).
    front: usize,
    /// `front` holds a frame of THIS run and format.  False from `new` /
    /// `set_format` until the first such frame is flipped to: until then the
    /// buffer is the previous run's last picture, or an old-format frame that
    /// would be scaled with the new geometry (final review I1).
    front_valid: bool,
    in_flight: bool,
    /// The in-flight job predates a format switch: finish it, never show it.
    abandoned: bool,
    submitted_us: u64,
    /// When the pending flip was issued.
    flip_at: Option<u64>,
    last_job_us: u64,
    bars: [bool; 2],
}

impl Core {
    pub fn new(f: Format, now_us: u64) -> Core {
        Core {
            f,
            pacer: Pacer::new(f.fps, now_us),
            shown: FpsMeter::new(),
            produced: FpsMeter::new(),
            front: 0,
            front_valid: false,
            in_flight: false,
            abandoned: false,
            submitted_us: now_us,
            flip_at: None,
            last_job_us: 0,
            bars: [true; 2],
        }
    }

    pub fn format(&self) -> Format {
        self.f
    }

    pub fn front(&self) -> usize {
        self.front
    }

    /// Whether `front` may be shown (see the field).
    pub fn front_valid(&self) -> bool {
        self.front_valid
    }

    /// One call per GUI tick.  `rga_busy`: RGA2 is running a job (ours or a
    /// GUI present blit).  `flip_latched`: the display has taken the last
    /// flip.
    pub fn step(&mut self, now_us: u64, rga_busy: bool, flip_latched: bool) -> Do {
        if let Some(t) = self.flip_at {
            if flip_latched || now_us.saturating_sub(t) >= FLIP_TIMEOUT_US {
                self.flip_at = None;
                self.shown.note(now_us);
            }
        }
        if self.in_flight {
            if rga_busy {
                if now_us.saturating_sub(self.submitted_us) >= JOB_TIMEOUT_US {
                    self.in_flight = false;
                    self.abandoned = false;
                    self.pacer.note_drop();
                    return Do::Abort;
                }
                return Do::Nothing;
            }
            self.in_flight = false;
            self.last_job_us = now_us.saturating_sub(self.submitted_us);
            if self.abandoned {
                self.abandoned = false;
            } else {
                self.produced.note(now_us);
                // `flip_at` is None here: a render is only issued once the
                // previous flip has latched.
                self.front = 1 - self.front;
                self.front_valid = true;
                self.flip_at = Some(now_us);
                return Do::Flip { to: self.front };
            }
        }
        if self.flip_at.is_some() {
            // The other buffer is still on screen.  The deadline is not
            // consumed: the frame starts the moment the latch arrives.
            return Do::Nothing;
        }
        if !self.pacer.due(now_us) {
            return Do::Nothing;
        }
        if rga_busy {
            // Someone else's job (a GUI present blit).  The producer runs on
            // the GUI thread and must not wait: this frame is skipped.
            self.pacer.note_drop();
            return Do::Nothing;
        }
        self.in_flight = true;
        self.submitted_us = now_us;
        Do::Render {
            back: 1 - self.front,
        }
    }

    /// After a `Render`: did the RGA2 job start?
    pub fn submitted(&mut self, ok: bool, now_us: u64) {
        if ok {
            self.submitted_us = now_us;
        } else {
            self.in_flight = false;
            self.pacer.note_drop();
        }
    }

    /// Switch format.  A job still running was drawn for the old geometry:
    /// it is left to finish and then discarded.  Both buffers need their
    /// pillarbox bars rewritten, and the meters start again.
    pub fn set_format(&mut self, f: Format, now_us: u64) {
        self.f = f;
        self.front_valid = false;
        self.abandoned = self.in_flight;
        let dropped = self.pacer.dropped;
        self.pacer = Pacer::new(f.fps, now_us);
        self.pacer.dropped = dropped;
        self.shown.reset();
        self.produced.reset();
        self.bars = [true; 2];
    }

    /// True once per buffer after `new` / `set_format`: the bars beside the
    /// picture must be (re)written before the buffer is shown.
    pub fn bars_dirty(&mut self, buf: usize) -> bool {
        core::mem::take(&mut self.bars[buf & 1])
    }

    /// How long the GUI loop may doze before the producer needs a tick.
    pub fn wait_us(&self, now_us: u64) -> u64 {
        if self.in_flight || self.flip_at.is_some() {
            // Waiting on hardware: look again within a millisecond.
            return self.pacer.wait_us(now_us).clamp(1, 1_000);
        }
        self.pacer.wait_us(now_us)
    }

    pub fn stats(&self, now_us: u64) -> Stats {
        Stats {
            format: self.f,
            shown_x10: self.shown.x10(now_us),
            produced_x10: self.produced.x10(now_us),
            dropped: self.pacer.dropped,
            last_job_us: self.last_job_us,
        }
    }
}

// ── How a pane shows the stream ─────────────────────────────────────────────

/// The mechanism a `video` pane uses for one draw.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PaneKind {
    /// The VOP2 overlay window scans the stream buffer; the widget draws
    /// nothing per frame.
    Overlay,
    /// RGA2 scales the stream buffer into the pane.
    Blit,
    /// The pane is too small for RGA2 to shrink the stream into (8x limit):
    /// the small coloured picture is blitted instead, for this draw only.
    BlitSmall,
    /// CPU upscale of the script picture (path `simulated`).
    Cpu,
}

/// One draw's geometry: `src` is the part of the stream frame shown, `dst`
/// where it lands on screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Pane {
    pub kind: PaneKind,
    pub src: Place,
    pub dst: Place,
}

/// Decide how the pane at `plot` shows a `stream`-sized frame.
///
/// `clear`: nothing else - the pointer included - is over the plot and its
/// window is in front.  The overlay window sits above the GUI plane and would
/// hide whatever crosses it, so it is used only while the pane is clear.
/// `overlay_ok` / `rga_ok` are the drivers' answers to "can you scale `src`
/// to `dst`?".
///
/// `cover` fills the plot by cropping the source (never by overhanging the
/// plot: neither RGA2 nor the overlay window may write outside it).
pub fn pane(
    path: Path,
    clear: bool,
    stream: (u32, u32),
    plot: Place,
    cover: bool,
    overlay_ok: &dyn Fn(Place, Place) -> bool,
    rga_ok: &dyn Fn(Place, Place) -> bool,
) -> Pane {
    let (sw, sh) = stream;
    let whole = Place {
        x: 0,
        y: 0,
        w: sw,
        h: sh,
    };
    let contain = {
        let f = fit(sw, sh, plot.w, plot.h, false);
        Place {
            x: plot.x + f.x,
            y: plot.y + f.y,
            ..f
        }
    };
    let (src, dst) = if cover && plot.w >= 2 && plot.h >= 2 && sw >= 2 && sh >= 2 {
        // The largest centred part of the source with the plot's aspect.
        let (pw, ph) = (u64::from(plot.w), u64::from(plot.h));
        let (cw, ch) = if u64::from(sw) * ph > u64::from(sh) * pw {
            (u64::from(sh) * pw / ph, u64::from(sh))
        } else {
            (u64::from(sw), u64::from(sw) * ph / pw)
        };
        let (cw, ch) = (((cw & !1).max(2)) as u32, ((ch & !1).max(2)) as u32);
        (
            Place {
                x: (((sw - cw) / 2) & !1) as i32,
                y: (((sh - ch) / 2) & !1) as i32,
                w: cw,
                h: ch,
            },
            Place {
                w: plot.w & !1,
                h: plot.h & !1,
                ..plot
            },
        )
    } else {
        (whole, contain)
    };
    let kind = match path {
        Path::Simulated => PaneKind::Cpu,
        Path::Overlay if clear && overlay_ok(src, dst) => PaneKind::Overlay,
        _ if rga_ok(src, dst) => PaneKind::Blit,
        _ => PaneKind::BlitSmall,
    };
    // The two picture-only paths always show the whole frame, contained.
    match kind {
        PaneKind::Cpu | PaneKind::BlitSmall => Pane {
            kind,
            src: whole,
            dst: contain,
        },
        _ => Pane { kind, src, dst },
    }
}

/// Whether a pointer at (`px`, `py`), drawn as a `cur_w x cur_h` image whose
/// top-left is the hotspot, touches `plot`.
pub fn pointer_over(px: i32, py: i32, cur_w: i32, cur_h: i32, plot: Place) -> bool {
    px + cur_w > plot.x
        && px < plot.x + plot.w as i32
        && py + cur_h > plot.y
        && py < plot.y + plot.h as i32
}
