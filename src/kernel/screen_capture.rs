//! Screen and console capture (2026-11-30): `shot screen|console`,
//! `rec screen|console`, Python `gui.screenshot`.  Spec
//! `docs/superpowers/specs/2026-11-30-screen-console-capture-design.md`.
//!
//! Background jobs (owner request 2026-12-01: the console must stay usable
//! while a shot or a recording runs).  A verb only QUEUES the job and
//! returns; `tick` advances it inside a small time budget from the service
//! pump, and the result is announced from the main loop via `take_notice`
//! (same pattern as `sensor_svc`).  At most one screenshot job and one
//! screen recording at a time, plus one console session recording.
//!
//! Re-entrancy: EFS2 has no lock (`fs::GlobalFs` is a bare `UnsafeCell`),
//! so FS writes happen only from pump origins that never sit inside an FS
//! call — the main loop, the GUI event loop and the Python VM hook — and
//! never from the inference callback or client waits (`svc.rs` gates the
//! origin).  The state is `try_lock` only, plus a re-entry flag.
//!
//! PHI: a screen can show patient data.  Captures land under `/rec`
//! (encrypted EFS2, ACL rw), every saved file is a `DataWrite` audit row,
//! and they leave the board only through the signed-in `rec export` / USB
//! path.  The console session copy is taken AFTER `console_log`'s
//! credential redaction, so it never holds more than `console.log` does.

use super::private_line::{active, shown_if};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use spin::Mutex;

use super::png_enc::{self, PngWriter};
use super::screen_rec_fmt;
use super::screen_rec_pace::{self, Rate};
use crate::drivers::vga;

/// Shots live directly in `/rec`: `rec export` names are plain file names
/// (`usb_export_rules::valid_export_name` refuses `/`), so a sub-folder
/// could never leave the board through the signed-in export path.
pub const SHOT_DIR: &str = "/rec";
pub const REC_DIR: &str = "/rec";
pub const DEFAULT_CONSOLE_LINES: usize = 200;
pub use super::screen_rec_pace::{MAX_FPS, MAX_FRAMES};
/// Work budget per `tick`, ms.  The pump runs at ~20 Hz on the main loop;
/// 8 ms keeps keystroke echo and the GUI responsive while a 1080p frame
/// (~6 MB of rows) finishes in well under a second of ticks on the board.
const TICK_BUDGET_MS: u64 = 8;
/// Encoder output is flushed to EFS2 in pieces of about this size: one
/// `append_file_path` per row would be one metadata log record per row.
const FLUSH_BYTES: usize = 64 * 1024;
const CONSOLE_PNG_MAX_COLS: usize = 160;
/// `shot console N png` renders at most this many lines: the image is
/// built whole in RAM (160 cols x 500 lines = ~24 MB RGB); `shot console
/// 10000 png` would otherwise ask for ~600 MB (security review 2026-12-01).
/// The text form keeps the full count.
pub const CONSOLE_PNG_MAX_LINES: usize = 500;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CaptureError {
    NoDisplay,
    /// The device's own panel is on the screen (2026-12-24).
    Private,
    TooWide,
    Busy,
    NotRunning,
    ModeChanged,
    Fs(super::fs::FsError),
    Png(png_enc::PngError),
}

impl CaptureError {
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            CaptureError::NoDisplay => "no display",
            CaptureError::Private => "the screen shows a sign-in or patient data",
            CaptureError::TooWide => "display mode too wide",
            CaptureError::Busy => "already running",
            CaptureError::NotRunning => "not running",
            CaptureError::ModeChanged => "display mode changed during capture",
            CaptureError::Fs(e) => super::fs::fs_error_name(e),
            CaptureError::Png(_) => "png encoder error",
        }
    }
}

/// One PNG being streamed row by row from the scanout into a file.
struct FrameJob {
    w: usize,
    h: usize,
    pw: PngWriter,
    row: usize,
    rowbuf: Vec<u8>,
    out: Vec<u8>,
    /// `Some` for a SOURCE frame: a private copy of the camera frame
    /// (packed RGB888, `w * h * 3`), encoded as is.  `None` = the screen.
    src: Option<Vec<u8>>,
}

impl FrameJob {
    /// A source-recording frame: `pixels` is the copied camera frame.  The
    /// PNG says it is a source frame and carries the sha256 of the raw
    /// pixels and the camera's frame counter (source-image integrity
    /// slice 2, 2026-12-10).
    fn start_source(
        mut out: Vec<u8>,
        pixels: Vec<u8>,
        w: usize,
        h: usize,
        seq: u64,
        backend: &str,
        t_ms: u32,
        chain: &mut [u8; 32],
    ) -> FrameJob {
        let digest = super::crypto::sha256(&pixels);
        *chain = screen_rec_fmt::chain_next(super::crypto::sha256, chain, seq, t_ms, &digest);
        let sha = screen_rec_fmt::hex32(&digest);
        let mut pw = PngWriter::new(w as u32, h as u32);
        pw.header(&mut out);
        pw.text(
            screen_rec_fmt::COMPOSITE_TEXT_KEY,
            screen_rec_fmt::SOURCE_TEXT,
            &mut out,
        );
        pw.text(screen_rec_fmt::SOURCE_SHA_KEY, &sha, &mut out);
        pw.text(screen_rec_fmt::SOURCE_SEQ_KEY, &format!("{seq}"), &mut out);
        // Which capture path produced the frame (`test-pattern` and
        // `host-stream` are not a patient camera; a reader must see that).
        pw.text(screen_rec_fmt::SOURCE_BACKEND_KEY, backend, &mut out);
        pw.text(
            screen_rec_fmt::SOURCE_CHAIN_KEY,
            &screen_rec_fmt::hex32(chain),
            &mut out,
        );
        FrameJob {
            w,
            h,
            pw,
            row: 0,
            rowbuf: Vec::new(),
            out,
            src: Some(pixels),
        }
    }

    fn start(out: Vec<u8>) -> Result<FrameJob, CaptureError> {
        if vga::is_private() {
            return Err(CaptureError::Private);
        }
        let st = vga::status();
        let (w, h) = (st.mode_width, st.mode_height);
        if w == 0 || h == 0 {
            return Err(CaptureError::NoDisplay);
        }
        if w > 8192 {
            return Err(CaptureError::TooWide);
        }
        let mut pw = PngWriter::new(w as u32, h as u32);
        let mut out = out;
        pw.header(&mut out);
        // Every screen frame is a composite (GUI + overlays over any
        // camera / endoscope picture): say so inside the file, so a copy
        // that leaves the device can never pass for a source image
        // (source-image integrity, 2026-12-10).
        pw.text(
            screen_rec_fmt::COMPOSITE_TEXT_KEY,
            screen_rec_fmt::COMPOSITE_TEXT,
            &mut out,
        );
        Ok(FrameJob {
            w,
            h,
            pw,
            row: 0,
            rowbuf: alloc::vec![0u8; w * 3],
            out,
            src: None,
        })
    }

    /// Encode rows until `deadline`; flush full pieces through `sink`.
    /// Returns Ok(true) when the PNG is complete (and flushed).
    fn step(
        &mut self,
        deadline: u64,
        sink: &mut impl FnMut(&[u8]) -> Result<(), CaptureError>,
    ) -> Result<bool, CaptureError> {
        if let Some(px) = self.src.as_ref() {
            let stride = self.w * 3;
            while self.row < self.h {
                let r = &px[self.row * stride..(self.row + 1) * stride];
                self.pw
                    .push_row(r, &mut self.out)
                    .map_err(CaptureError::Png)?;
                self.row += 1;
                if self.out.len() >= FLUSH_BYTES {
                    sink(&self.out)?;
                    self.out.clear();
                }
                if self.row.is_multiple_of(16) && now_ms() >= deadline {
                    return Ok(false);
                }
            }
            let pw = core::mem::replace(&mut self.pw, PngWriter::new(0, 0));
            pw.finish(&mut self.out).map_err(CaptureError::Png)?;
            sink(&self.out)?;
            self.out.clear();
            return Ok(true);
        }
        let st = vga::status();
        if st.mode_width != self.w || st.mode_height != self.h {
            return Err(CaptureError::ModeChanged);
        }
        // While a TOTP enrolment is on screen the WHOLE frame is stored
        // black, not just the QR: `user add` also prints the base32 secret
        // as console text, which may be mirrored on the display (final
        // review 2026-12-01).
        let secret_on_screen = REDACT.lock().is_some();
        while self.row < self.h {
            if vga::read_row_rgb888(self.row, &mut self.rowbuf).is_err() {
                // A row the backend cannot read is stored black rather than
                // failing the whole capture (same policy as `vga dump`).
                self.rowbuf.fill(0);
            }
            if secret_on_screen {
                self.rowbuf.fill(0);
            }
            self.pw
                .push_row(&self.rowbuf, &mut self.out)
                .map_err(CaptureError::Png)?;
            self.row += 1;
            if self.out.len() >= FLUSH_BYTES {
                sink(&self.out)?;
                self.out.clear();
            }
            if self.row.is_multiple_of(16) && now_ms() >= deadline {
                return Ok(false);
            }
        }
        let pw = core::mem::replace(&mut self.pw, PngWriter::new(0, 0));
        pw.finish(&mut self.out).map_err(CaptureError::Png)?;
        sink(&self.out)?;
        self.out.clear();
        Ok(true)
    }
}

struct ShotJob {
    path: String,
    private: bool,
    created: bool,
    frame: FrameJob,
}

struct RecJob {
    path: String,
    /// Started by a line about a patient (2026-12-24): the job goes on after
    /// it, and what it says then goes to the console log, so without the path
    /// (`private_line::shown_if`).
    private: bool,
    interval_ms: u64,
    start_ms: u64,
    next_ms: u64,
    frames: u32,
    skipped: u32,
    bytes: u64,
    frame: Option<FrameJob>,
    /// Compressed PNG of the frame in progress.  Its length must precede
    /// it in the file and is only known at the end, so a frame is held in
    /// RAM (tens of KiB for a UI screen; ~9/8 of raw for noise).
    buf: Vec<u8>,
    t_ms: u32,
    /// `rec screen auto`: store changed frames only, pace by `auto_wait`.
    auto: bool,
    /// Stop by itself after this long.
    dur_ms: Option<u64>,
    /// Keep `last`: for `auto` (compare) and for a set duration of `rec
    /// screen` (repeated as the closing frame).
    keep_last: bool,
    /// The last stored record (prefix + PNG).
    last: Vec<u8>,
}

impl RecJob {
    fn summary(&self, end_ms: u64) -> RecSummary {
        RecSummary {
            path: String::from(shown_if(self.private, &self.path)),
            frames: self.frames,
            skipped: self.skipped,
            bytes: self.bytes,
            ms: end_ms.saturating_sub(self.start_ms),
        }
    }
}

/// Source recording (`rec source`, 2026-12-10, source-image integrity
/// slice 2): the camera frames exactly as captured, plus a separate
/// `.overlay` text track of detector boxes.  It records the frames the
/// camera user (GUI / Python) already captured - it never calls
/// `camera::read_frame` itself, which would take frames from that user.
struct SrcJob {
    rec: RecJob,
    overlay_path: String,
    overlay_created: bool,
    overlay_lines: u32,
    /// `camera::content_frames()` of the last frame taken (new pixels only,
    /// never a repeat of the previous frame).
    last_seen: u32,
    last_det_seq: Option<u64>,
    dims: Option<(usize, usize)>,
    /// Last link of the frame hash chain (`screen_rec_fmt::chain_next`).
    chain: [u8; 32],
    /// Frames whose PNG is complete in the file (the chain head covers
    /// exactly these).
    chained: u32,
    chain_done: [u8; 32],
}

struct ConsoleRec {
    path: String,
    private: bool,
    start_ms: u64,
    pending: String,
    lines: u32,
    bytes: u64,
    created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecSummary {
    /// For the console: "(name withheld)" when a private line gave it.
    pub path: String,
    pub frames: u32,
    pub skipped: u32,
    pub bytes: u64,
    /// Time recorded so far (0 where the verb does not report it).
    pub ms: u64,
}

struct State {
    shot: Option<ShotJob>,
    rec: Option<RecJob>,
    src: Option<SrcJob>,
    console: Option<ConsoleRec>,
}

static STATE: Mutex<State> = Mutex::new(State {
    shot: None,
    rec: None,
    src: None,
    console: None,
});
/// Screen area holding a secret (the TOTP enrolment QR drawn by
/// `user_cli`; security review 2026-12-01): masked black in every shot and
/// recording frame.  Bound to the user it belongs to, and lifted only by
/// `erase_redaction` for that user, which first wipes the QR from the
/// screen — the TOTP secret stays valid after confirm, so "lifted" must
/// mean "no longer on screen".  Over-redacting that corner is the safe
/// failure (e.g. after a mode change).
struct Redact {
    user: String,
    rect: (usize, usize, usize, usize),
}

static REDACT: Mutex<Option<Redact>> = Mutex::new(None);

/// Mark (x, y, w, h) as `user`'s secret on screen (replaces any earlier
/// one: a new QR is drawn over the same corner).
pub fn redact_region(user: &str, x: usize, y: usize, w: usize, h: usize) {
    *REDACT.lock() = Some(Redact {
        user: String::from(user),
        rect: (x, y, w, h),
    });
}

/// `user` confirmed or was removed: wipe their QR from the screen, then
/// stop masking.  Another user's event leaves the mask in place.
pub fn erase_redaction(user: &str) {
    let mut r = REDACT.lock();
    if let Some(cur) = r.as_ref() {
        if cur.user == user {
            let (x, y, w, h) = cur.rect;
            vga::fill_rect(x, y, w, h, 0xFF00_0000);
            vga::flush_rects(&[(x, y, w, h)]);
            *r = None;
        }
    }
}

static IN_TICK: AtomicBool = AtomicBool::new(false);
static CONSOLE_ON: AtomicBool = AtomicBool::new(false);
/// Console lines a session recording lost (lock contended in the tee path,
/// or the pending buffer full because flushes keep failing).  Reported as
/// `dropped=` by `rec console stop`, so a gap is never silent.
static CONSOLE_DROPPED: AtomicU32 = AtomicU32::new(0);
static NOTICES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn now_ms() -> u64 {
    super::wallclock::monotonic_ms()
}

fn notice(s: String) {
    if let Some(mut n) = NOTICES.try_lock() {
        if n.len() < 16 {
            n.push(s);
        }
    }
}

/// Main loop: one finished-job line to print, if any.
pub fn take_notice() -> Option<String> {
    let mut n = NOTICES.try_lock()?;
    if n.is_empty() {
        None
    } else {
        Some(n.remove(0))
    }
}

fn audit_saved(private: bool, path: &str) {
    super::audit::audit_log(
        0,
        super::audit::AuditAction::DataWrite,
        "capture",
        super::audit::AuditResult::Success,
        super::audit_path::path_hash_if(private, path),
    );
}

fn write_piece(path: &str, created: &mut bool, data: &[u8]) -> Result<(), CaptureError> {
    if *created {
        super::fs::append_file_path(path, data).map_err(CaptureError::Fs)
    } else {
        super::fs::upsert_file_path(path, data).map_err(CaptureError::Fs)?;
        *created = true;
        Ok(())
    }
}

fn ensure_dir(path: &str) {
    // Each parent in turn (e.g. `/var`, then `/var/log`): an existing one is
    // an error we ignore.
    let mut i = 1;
    while let Some(j) = path[i..].find('/') {
        let _ = super::fs::create_dir_path(&path[..i + j]);
        i += j + 1;
    }
}

/// First free `<dir>/<stem>-<n>.<ext>`.
#[must_use]
pub fn next_path(dir: &str, stem: &str, ext: &str) -> String {
    for n in 0..10_000u32 {
        let p = format!("{dir}/{stem}-{n}.{ext}");
        if super::fs::stat_path(&p).is_err() {
            return p;
        }
    }
    format!("{dir}/{stem}-last.{ext}")
}

/// Note for a screenshot taken while a live pane is on the hardware overlay
/// layer (path A): the file is the GUI plane, which holds the CPU's copy of
/// the same pane - possibly one pair newer than the window (a skipped flip).
#[must_use]
pub fn overlay_note() -> Option<&'static str> {
    super::live_pane_svc::overlay_shown().then_some(
        "shot: note - the live video pane is on a hardware overlay layer; the file holds the GUI's copy of the pane, not the overlay itself",
    )
}

/// Queue a screenshot.  Returns (w, h) of the mode being captured.
///
/// # Errors
/// `Busy` while another shot runs, `NoDisplay` with no mode set.
pub fn shot_screen_start(path: &str) -> Result<(usize, usize), CaptureError> {
    let mut st = STATE.try_lock().ok_or(CaptureError::Busy)?;
    if st.shot.is_some() {
        return Err(CaptureError::Busy);
    }
    let frame = FrameJob::start(Vec::with_capacity(FLUSH_BYTES + 32 * 1024))?;
    let dims = (frame.w, frame.h);
    ensure_dir(path);
    // Reserve the name now: `next_path` only sees existing files, so a
    // `gui.screenshot` between queueing and the first flush would pick the
    // same name and be overwritten (final review 2026-12-01).
    super::fs::upsert_file_path(path, &[]).map_err(CaptureError::Fs)?;
    st.shot = Some(ShotJob {
        path: String::from(path),
        private: active(),
        created: true,
        frame,
    });
    Ok(dims)
}

/// Screenshot run to completion on the caller's thread (Python
/// `gui.screenshot`: the script expects the file to exist on return).
///
/// # Errors
/// As `shot_screen_start`, plus FS / mode-change errors.
pub fn shot_screen_blocking(path: &str) -> Result<(usize, usize, u64), CaptureError> {
    let mut frame = FrameJob::start(Vec::with_capacity(FLUSH_BYTES + 32 * 1024))?;
    ensure_dir(path);
    let mut created = false;
    let mut bytes = 0u64;
    let mut sink = |d: &[u8]| {
        bytes += d.len() as u64;
        write_piece(path, &mut created, d)
    };
    let r = loop {
        match frame.step(u64::MAX, &mut sink) {
            Ok(true) => break Ok(()),
            Ok(false) => {}
            Err(e) => break Err(e),
        }
    };
    if let Err(e) = r {
        // No half-written PNG (it may hold PHI rows) is left behind.
        if created {
            let _ = super::fs::delete_path(path);
        }
        super::audit::audit_log(
            0,
            super::audit::AuditAction::DataWrite,
            "capture",
            super::audit::AuditResult::Failure,
            super::audit_path::path_hash(path),
        );
        return Err(e);
    }
    audit_saved(active(), path);
    Ok((frame.w, frame.h, bytes))
}

/// Shot job in progress: (path, rows done, rows total).
#[must_use]
pub fn shot_status() -> Option<(String, usize, usize)> {
    let st = STATE.try_lock()?;
    st.shot.as_ref().map(|j| {
        let path = String::from(shown_if(j.private, &j.path));
        (path, j.frame.row, j.frame.h)
    })
}

/// Start a screen recording; returns its path.
///
/// # Errors
/// `Busy` when one is running, `NoDisplay` with no mode set, FS errors.
pub fn screen_start(rate: Rate, secs: Option<u32>, path: &str) -> Result<String, CaptureError> {
    let mut st = STATE.try_lock().ok_or(CaptureError::Busy)?;
    if st.rec.is_some() {
        return Err(CaptureError::Busy);
    }
    let s = vga::status();
    if s.mode_width == 0 || s.mode_height == 0 {
        return Err(CaptureError::NoDisplay);
    }
    let fps = rate.nominal();
    ensure_dir(path);
    let hdr = screen_rec_fmt::header(
        s.mode_width as u32,
        s.mode_height as u32,
        fps,
        screen_rec_fmt::FLAG_COMPOSITE,
    );
    super::fs::upsert_file_path(path, &hdr).map_err(CaptureError::Fs)?;
    let now = now_ms();
    st.rec = Some(RecJob {
        path: String::from(path),
        private: active(),
        interval_ms: 1000 / u64::from(fps),
        start_ms: now,
        next_ms: now,
        frames: 0,
        skipped: 0,
        bytes: hdr.len() as u64,
        frame: None,
        buf: Vec::new(),
        t_ms: 0,
        auto: rate == Rate::Auto,
        dur_ms: secs.map(|s| u64::from(s) * 1000),
        keep_last: rate == Rate::Auto || secs.is_some(),
        last: Vec::new(),
    });
    Ok(String::from(path))
}

/// Stop the screen recording.  A frame still being encoded is finished
/// first (blocking, at most one frame) so the file ends on a whole record.
///
/// # Errors
/// `NotRunning`, or `Busy` if the state is momentarily held by the pump.
pub fn screen_stop() -> Result<RecSummary, CaptureError> {
    let mut st = STATE.try_lock().ok_or(CaptureError::Busy)?;
    let mut job = st.rec.take().ok_or(CaptureError::NotRunning)?;
    if job.frame.is_some() && rec_step(&mut job, u64::MAX).is_err() {
        // The tail record is incomplete; readers stop before it.
    }
    let end = now_ms();
    let _ = rec_close(&mut job, end);
    audit_saved(job.private, &job.path);
    Ok(job.summary(end))
}

/// Any recording of the screen, a camera source or the console; `None` while
/// the service is busy.
#[must_use]
pub fn recording() -> Option<bool> {
    let st = STATE.try_lock()?;
    Some(st.rec.is_some() || st.src.is_some() || CONSOLE_ON.load(Ordering::Acquire))
}

#[must_use]
pub fn screen_status() -> Option<RecSummary> {
    let st = STATE.try_lock()?;
    st.rec.as_ref().map(|j| j.summary(now_ms()))
}

/// Start recording the console session (timestamped lines).
///
/// # Errors
/// `Busy` when a session recording already runs.
pub fn console_start(path: &str) -> Result<String, CaptureError> {
    let mut st = STATE.try_lock().ok_or(CaptureError::Busy)?;
    if st.console.is_some() {
        return Err(CaptureError::Busy);
    }
    ensure_dir(path);
    st.console = Some(ConsoleRec {
        path: String::from(path),
        private: active(),
        start_ms: now_ms(),
        pending: String::new(),
        lines: 0,
        bytes: 0,
        created: false,
    });
    CONSOLE_DROPPED.store(0, Ordering::Relaxed);
    CONSOLE_ON.store(true, Ordering::Release);
    Ok(String::from(path))
}

/// # Errors
/// `NotRunning`, `Busy`, or the final flush's FS error.
pub fn console_stop() -> Result<RecSummary, CaptureError> {
    // Lock first: clearing the flag before a `Busy` return would leave the
    // session registered but no longer collecting lines.
    let mut st = STATE.try_lock().ok_or(CaptureError::Busy)?;
    let mut c = st.console.take().ok_or(CaptureError::NotRunning)?;
    CONSOLE_ON.store(false, Ordering::Release);
    console_flush(&mut c)?;
    audit_saved(c.private, &c.path);
    Ok(RecSummary {
        path: String::from(shown_if(c.private, &c.path)),
        frames: c.lines,
        skipped: CONSOLE_DROPPED.load(Ordering::Relaxed),
        bytes: c.bytes,
        ms: 0,
    })
}

/// Called by `console_log` for every completed (already redacted) console
/// line.  Hot path: one atomic load when no session is recording; never
/// blocks (a contended lock drops the line).
pub fn console_line(line: &str) {
    if !CONSOLE_ON.load(Ordering::Acquire) {
        return;
    }
    let Some(mut st) = STATE.try_lock() else {
        CONSOLE_DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    };
    if let Some(c) = st.console.as_mut() {
        if c.pending.len() < 256 * 1024 {
            let t = now_ms().saturating_sub(c.start_ms);
            c.pending
                .push_str(&format!("[+{}.{:03}] {}\n", t / 1000, t % 1000, line));
            c.lines += 1;
        } else {
            CONSOLE_DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn console_flush(c: &mut ConsoleRec) -> Result<(), CaptureError> {
    if c.pending.is_empty() {
        if !c.created {
            write_piece(&c.path, &mut c.created, b"")?;
        }
        return Ok(());
    }
    let data = core::mem::take(&mut c.pending);
    write_piece(&c.path, &mut c.created, data.as_bytes())?;
    c.bytes += data.len() as u64;
    Ok(())
}

/// Last `lines` lines of the persisted console tee (current + previous
/// generation).
#[must_use]
pub fn console_tail(lines: usize) -> Vec<u8> {
    super::console_log::flush_pending_limited(usize::MAX);
    fn read(p: &str) -> Vec<u8> {
        let Ok((_, size)) = super::fs::stat_path(p) else {
            return Vec::new();
        };
        let mut buf = alloc::vec![0u8; size as usize];
        let n = super::fs::read_file_path(p, &mut buf).unwrap_or(0);
        buf.truncate(n);
        buf
    }
    // Start of the last `lines` lines of `all`, or None if it has fewer.
    fn tail_start(all: &[u8], lines: usize) -> Option<usize> {
        let mut seen = 0usize;
        let mut i = all.len();
        while i > 0 {
            if all[i - 1] == b'\n' && i != all.len() {
                seen += 1;
                if seen == lines {
                    return Some(i);
                }
            }
            i -= 1;
        }
        None
    }
    // The current generation alone usually holds enough lines; the previous
    // one (up to the rotation size again) is read only when it does not.
    let mut all = read("/var/log/console.log");
    if tail_start(&all, lines).is_none() {
        let mut prev = read("/var/log/console.log.1");
        prev.extend_from_slice(&all);
        all = prev;
    }
    let start = tail_start(&all, lines).unwrap_or(0);
    all.split_off(start)
}

/// Save the console tail as text.  Returns bytes written.
///
/// # Errors
/// FS errors.
pub fn save_console_text(path: &str, lines: usize) -> Result<u64, CaptureError> {
    let text = console_tail(lines);
    ensure_dir(path);
    super::fs::upsert_file_path(path, &text).map_err(CaptureError::Fs)?;
    audit_saved(active(), path);
    Ok(text.len() as u64)
}

/// Render the console tail with the builtin font (8x16 cells, light text
/// on the console's dark background) into a PNG.  Returns (w, h, bytes).
///
/// # Errors
/// FS / encoder errors.
pub fn save_console_png(path: &str, lines: usize) -> Result<(usize, usize, u64), CaptureError> {
    let text = console_tail(lines.min(CONSOLE_PNG_MAX_LINES));
    let text = String::from_utf8_lossy(&text);
    let rows: Vec<&str> = text.lines().collect();
    let cols = rows
        .iter()
        .map(|r| r.chars().count())
        .max()
        .unwrap_or(1)
        .clamp(1, CONSOLE_PNG_MAX_COLS);
    let (cw, ch, pad) = (8usize, 16usize, 8usize);
    let w = cols * cw + 2 * pad;
    let h = rows.len().max(1) * ch + 2 * pad;
    let bg = [0x10u8, 0x14, 0x1a];
    let fg = [0xd8u8, 0xde, 0xe6];
    let mut rgb = Vec::with_capacity(w * h * 3);
    for _ in 0..w * h {
        rgb.extend_from_slice(&bg);
    }
    for (i, r) in rows.iter().enumerate() {
        let clipped: String = r.chars().take(cols).collect();
        super::font::for_each_text_pixel(pad, pad + i * ch, &clipped, 1, |x, y| {
            if x < w && y < h {
                let o = (y * w + x) * 3;
                rgb[o..o + 3].copy_from_slice(&fg);
            }
        });
    }
    let png = png_enc::encode_rgb(w as u32, h as u32, &rgb).map_err(CaptureError::Png)?;
    ensure_dir(path);
    super::fs::upsert_file_path(path, &png).map_err(CaptureError::Fs)?;
    audit_saved(active(), path);
    Ok((w, h, png.len() as u64))
}

/// Start a source recording of the camera; returns its path.  The overlay
/// track is `<path>.overlay` (written only when the detector reports).
/// `secs` counts from here, not from the first camera frame.
///
/// # Errors
/// `Busy` when one is running, FS errors.
pub fn source_start(fps: u16, secs: Option<u32>, path: &str) -> Result<String, CaptureError> {
    let mut st = STATE.try_lock().ok_or(CaptureError::Busy)?;
    if st.src.is_some() {
        return Err(CaptureError::Busy);
    }
    let fps = fps.clamp(1, MAX_FPS);
    ensure_dir(path);
    // Width/height in the header are filled from the first frame's PNG;
    // the header carries 0 x 0 until then (a reader takes each frame's own
    // IHDR).  The camera may not be open yet.
    let hdr = screen_rec_fmt::header(0, 0, fps, screen_rec_fmt::FLAG_SOURCE);
    super::fs::upsert_file_path(path, &hdr).map_err(CaptureError::Fs)?;
    let now = now_ms();
    let last_seen = crate::drivers::camera::content_frames();
    st.src = Some(SrcJob {
        rec: RecJob {
            path: String::from(path),
            private: active(),
            interval_ms: 1000 / u64::from(fps),
            start_ms: now,
            next_ms: now,
            frames: 0,
            skipped: 0,
            bytes: hdr.len() as u64,
            frame: None,
            buf: Vec::new(),
            t_ms: 0,
            auto: false,
            dur_ms: secs.map(|s| u64::from(s) * 1000),
            keep_last: false,
            last: Vec::new(),
        },
        overlay_path: format!("{path}.overlay"),
        overlay_created: false,
        overlay_lines: 0,
        last_seen,
        last_det_seq: None,
        dims: None,
        chain: screen_rec_fmt::chain_start(super::crypto::sha256),
        chained: 0,
        chain_done: screen_rec_fmt::chain_start(super::crypto::sha256),
    });
    Ok(String::from(path))
}

/// Stop the source recording (finishing a frame in progress).
///
/// # Errors
/// `NotRunning`, or `Busy` if the state is momentarily held by the pump.
pub fn source_stop() -> Result<RecSummary, CaptureError> {
    let mut st = STATE.try_lock().ok_or(CaptureError::Busy)?;
    let mut job = st.src.take().ok_or(CaptureError::NotRunning)?;
    if job.rec.frame.is_some() {
        let before = job.rec.frames;
        if rec_step(&mut job.rec, u64::MAX).is_ok() && job.rec.frames != before {
            job.chained = job.rec.frames;
            job.chain_done = job.chain;
        }
        // On error the tail record is incomplete; readers stop before it
        // and the chain sidecar covers only the complete frames.
    }
    src_write_chain(&job);
    audit_saved(job.rec.private, &job.rec.path);
    if job.overlay_created {
        audit_saved(job.rec.private, &job.overlay_path);
    }
    Ok(job.rec.summary(now_ms()))
}

#[must_use]
pub fn source_status() -> Option<RecSummary> {
    let st = STATE.try_lock()?;
    st.src.as_ref().map(|j| j.rec.summary(now_ms()))
}

fn src_stopped(job: &SrcJob, end_ms: u64, why: &str) {
    src_write_chain(job);
    notice(format!(
        "rec source: stopped {}: {why}",
        job.rec.summary(end_ms).text()
    ));
    audit_saved(job.rec.private, &job.rec.path);
    if job.overlay_created {
        audit_saved(job.rec.private, &job.overlay_path);
    }
}

fn src_tick(job: &mut SrcJob, now: u64, deadline: u64) -> Result<(), &'static str> {
    // The set time (2026-12-22).  A frame in progress is finished first.  No
    // closing frame here, unlike `rec screen`: every frame of a source
    // recording is a captured one, in the signed chain once.
    let over = job.rec.dur_ms.is_some_and(|d| now >= job.rec.start_ms + d);
    if over && job.rec.frame.is_none() {
        return Err("set time reached");
    }
    // Overlay track: one line per new detector result, separate from the
    // frames (the frames are never drawn on).
    if !over && super::det_svc::is_on() {
        if let Some(d) = super::det_svc::latest() {
            if job.last_det_seq != Some(d.seq) {
                job.last_det_seq = Some(d.seq);
                let boxes: Vec<_> = d.boxes[..d.n.min(d.boxes.len())]
                    .iter()
                    .map(|b| (b.x, b.y, b.w, b.h, b.class, b.score_x1000))
                    .collect();
                let t = (now - job.rec.start_ms) as u32;
                let line = screen_rec_fmt::overlay_line(t, d.seq, &boxes);
                write_piece(&job.overlay_path, &mut job.overlay_created, line.as_bytes())
                    .map_err(|e| e.describe())?;
                job.overlay_lines += 1;
            }
        }
    }
    if job.rec.frame.is_none() && now >= job.rec.next_ms {
        if job.rec.frames >= MAX_FRAMES {
            return Err("frame cap reached");
        }
        let Some(info) = crate::drivers::camera::info() else {
            return Ok(()); // camera closed: wait for it
        };
        let seen = crate::drivers::camera::content_frames();
        if seen == job.last_seen {
            return Ok(()); // no new frame captured since the last one
        }
        // The shared buffer must still hold THAT frame: a numbered-camera
        // read decodes over it without moving the counter (security review
        // 2026-12-10).  Wait for the open camera's next frame instead.
        if !crate::drivers::camera::main_frame_intact() {
            return Ok(());
        }
        let (w, h) = (info.width, info.height);
        if *job.dims.get_or_insert((w, h)) != (w, h) {
            return Err("camera size changed");
        }
        let n = w * h * 3;
        let buf = crate::drivers::camera::frame_buf();
        if n == 0 || buf.len() < n {
            return Err("no frame");
        }
        let mut px = Vec::new();
        if px.try_reserve_exact(n).is_err() {
            return Err("out of memory");
        }
        px.extend_from_slice(&buf[..n]);
        let late = now - job.rec.next_ms;
        let missed = late / job.rec.interval_ms;
        job.rec.skipped += missed as u32;
        job.rec.next_ms += (missed + 1) * job.rec.interval_ms;
        job.rec.t_ms = (now - job.rec.start_ms) as u32;
        job.last_seen = seen;
        job.rec.buf.clear();
        job.rec.buf.extend_from_slice(&[0u8; 8]); // record prefix slot
        job.rec.frame = Some(FrameJob::start_source(
            Vec::with_capacity(FLUSH_BYTES),
            px,
            w,
            h,
            u64::from(info.frames_captured),
            if crate::drivers::camera::last_frame_synthetic() {
                "test-pattern"
            } else {
                crate::drivers::camera::backend_name(info.backend)
            },
            job.rec.t_ms,
            &mut job.chain,
        ));
    }
    let before = job.rec.frames;
    rec_step(&mut job.rec, deadline).map_err(|e| e.describe())?;
    if job.rec.frames != before {
        job.chained = job.rec.frames;
        job.chain_done = job.chain;
    }
    Ok(())
}

/// Write the `.chain` sidecar: frame count + last link of the frames that
/// are complete in the file.
fn src_write_chain(job: &SrcJob) {
    let path = format!("{}.chain", job.rec.path);
    let text = screen_rec_fmt::chain_sidecar(job.chained, &job.chain_done);
    if super::fs::upsert_file_path(&path, text.as_bytes()).is_ok() {
        audit_saved(job.rec.private, &path);
        // Signed only once the chain file is down: the `.sig` covers exactly
        // the bytes a reader finds in `.chain`.
        let sig_path = format!("{}.sig", job.rec.path);
        if super::fs::upsert_file_path(&sig_path, rec_key::sidecar(text.as_bytes()).as_bytes())
            .is_ok()
        {
            audit_saved(job.rec.private, &sig_path);
        }
    }
}

/// Recording key (2026-12-10, owner decision: a key role of its own, not
/// the attestation or config keys).  Hybrid Ed25519 + ML-DSA-65 seeds from
/// the device root key under their own labels, so no other key's signature
/// can be replayed as a recording signature or the other way round.  Under
/// an ephemeral root (default builds) the key changes at every boot; the
/// first use per boot writes an audit row whose `data_hash` is CRC32 of the
/// key id and prints the full id on the console (tee'd to
/// `/var/log/console.log`), which is what a reader pins.
pub mod rec_key {
    use super::screen_rec_fmt;
    use alloc::string::String;
    use core::sync::atomic::{AtomicBool, Ordering};

    const ED_LABEL: &[u8] = b"recording-sign-ed25519-v1";
    const PQ_LABEL: &[u8] = b"recording-sign-mldsa65-v1";
    static ANNOUNCED: AtomicBool = AtomicBool::new(false);

    fn sha(d: &[u8]) -> [u8; 32] {
        let mut o = [0u8; 32];
        o.copy_from_slice(&crate::kernel::crypto::sha256(d));
        o
    }

    fn root_label() -> &'static str {
        match crate::kernel::key_hierarchy::root_key_source() {
            crate::kernel::key_hierarchy::RootKeySource::ProvisionedSeed => "provisioned",
            _ => "ephemeral",
        }
    }

    /// (key id, root label, ed25519 pk, ml-dsa-65 pk); announces once per boot.
    pub fn public() -> (
        String,
        &'static str,
        [u8; 32],
        [u8; crate::kernel::pqc_sig::MLDSA65_PUBKEY_BYTES],
    ) {
        let mut ed = crate::kernel::key_hierarchy::derive_key_32(ED_LABEL);
        let mut pq = crate::kernel::key_hierarchy::derive_key_32(PQ_LABEL);
        let (ed_pk, pq_pk) = crate::kernel::hybrid_sig::public_hybrid(&ed, &pq);
        zeroize::Zeroize::zeroize(&mut ed);
        zeroize::Zeroize::zeroize(&mut pq);
        let kid = screen_rec_fmt::key_id(sha, &ed_pk, &pq_pk);
        let root = root_label();
        if !ANNOUNCED.swap(true, Ordering::AcqRel) {
            crate::kernel::audit::audit_log(
                0,
                crate::kernel::audit::AuditAction::ConfigChange,
                "capture/recording-key",
                crate::kernel::audit::AuditResult::Success,
                crate::kernel::crypto::crc32(kid.as_bytes()),
            );
            super::notice(alloc::format!(
                "rec source: recording key {kid} ({root} root) signs this boot's recordings"
            ));
        }
        (kid, root, ed_pk, pq_pk)
    }

    /// The `.sig` sidecar for a `.chain` text.
    #[must_use]
    pub fn sidecar(chain_text: &[u8]) -> String {
        let (kid, root, ed_pk, pq_pk) = public();
        let mut ed = crate::kernel::key_hierarchy::derive_key_32(ED_LABEL);
        let mut pq = crate::kernel::key_hierarchy::derive_key_32(PQ_LABEL);
        let sig = crate::kernel::hybrid_sig::sign_hybrid(
            &ed,
            &pq,
            &screen_rec_fmt::sig_message(chain_text),
        );
        zeroize::Zeroize::zeroize(&mut ed);
        zeroize::Zeroize::zeroize(&mut pq);
        screen_rec_fmt::sig_sidecar(root, &kid, &ed_pk, &pq_pk, &sig)
    }
}

impl RecSummary {
    /// The counts of a screen or source recording, with the rate it really reached.
    #[must_use]
    pub fn text(&self) -> String {
        let ds = self.ms / 100;
        let rate = (u64::from(self.frames) * 10_000)
            .checked_div(self.ms)
            .unwrap_or(0);
        format!(
            "{} frames={} skipped={} bytes={} length={}.{}s avg={}.{}fps",
            self.path,
            self.frames,
            self.skipped,
            self.bytes,
            ds / 10,
            ds % 10,
            rate / 10,
            rate % 10
        )
    }
}

/// The closing frame: the last picture once more, stamped with the end, so
/// the file lasts as long as the recording did even when the screen stood
/// still at the end.
fn rec_close(job: &mut RecJob, end_ms: u64) -> Result<(), CaptureError> {
    let t = end_ms.saturating_sub(job.start_ms) as u32;
    let Some(stamp) = job.last.first_chunk_mut::<4>() else {
        return Ok(());
    };
    if t <= u32::from_le_bytes(*stamp) {
        return Ok(());
    }
    *stamp = t.to_le_bytes();
    super::fs::append_file_path(&job.path, &job.last).map_err(CaptureError::Fs)?;
    job.bytes += job.last.len() as u64;
    job.frames += 1;
    Ok(())
}

/// Notice for a recording that ended on its own (cap, mode change, FS
/// error): the same numbers `rec screen stop` prints, plus the reason.
fn rec_stopped(job: &RecJob, end_ms: u64, why: &str) {
    notice(format!(
        "rec screen: stopped {}: {why}",
        job.summary(end_ms).text()
    ));
    audit_saved(job.private, &job.path);
}

fn rec_step(job: &mut RecJob, deadline: u64) -> Result<(), CaptureError> {
    let buf = &mut job.buf;
    let mut sink = |d: &[u8]| {
        buf.extend_from_slice(d);
        Ok(())
    };
    let done = match job.frame.as_mut() {
        Some(f) => f.step(deadline, &mut sink)?,
        None => return Ok(()),
    };
    if done {
        job.frame = None;
        // `buf` starts with an 8-byte prefix slot (see the frame start), so
        // prefix + frame go out in ONE append without a second copy of the
        // frame, and the file only ever ends on a whole record.
        let png_len = (job.buf.len() - 8) as u32;
        job.buf[..8].copy_from_slice(&screen_rec_fmt::record_prefix(job.t_ms, png_len));
        if job.auto {
            // The encoder is deterministic: equal PNG bytes = equal picture.
            let changed = job.last.get(8..) != Some(&job.buf[8..]);
            let at = u64::from(job.t_ms);
            let left = job.dur_ms.map(|d| d.saturating_sub(at));
            job.interval_ms =
                screen_rec_pace::auto_wait(job.interval_ms, changed, left, job.frames + 1);
            job.next_ms = job.start_ms + at + job.interval_ms;
            if !changed {
                job.buf.clear();
                return Ok(());
            }
        }
        super::fs::append_file_path(&job.path, &job.buf).map_err(CaptureError::Fs)?;
        job.bytes += job.buf.len() as u64;
        if job.keep_last {
            core::mem::swap(&mut job.last, &mut job.buf);
        }
        job.buf.clear();
        job.frames += 1;
    }
    Ok(())
}

/// Advance background jobs.  Called from `svc::service_pump` for origins
/// that are never inside an FS call (see module doc).
pub fn tick() {
    // A running job waits for the panel to go and goes on with the restored
    // screen.
    if vga::is_private() {
        return;
    }
    if IN_TICK.swap(true, Ordering::Acquire) {
        return;
    }
    tick_inner();
    IN_TICK.store(false, Ordering::Release);
}

fn tick_inner() {
    let Some(mut st) = STATE.try_lock() else {
        return;
    };
    if st.shot.is_none() && st.rec.is_none() && st.src.is_none() && st.console.is_none() {
        return;
    }
    let now = now_ms();
    let deadline = now + TICK_BUDGET_MS;

    if let Some(job) = st.shot.as_mut() {
        let path = job.path.clone();
        let shown = shown_if(job.private, &path);
        let created = &mut job.created;
        let mut sink = |d: &[u8]| write_piece(&path, created, d);
        match job.frame.step(deadline, &mut sink) {
            Ok(false) => {}
            Ok(true) => {
                let (w, h) = (job.frame.w, job.frame.h);
                audit_saved(job.private, &path);
                let size = super::fs::stat_path(&path).map_or(0, |(_, s)| s);
                notice(format!("shot: saved {shown} {w}x{h} {size} bytes"));
                st.shot = None;
            }
            Err(e) => {
                notice(format!("shot: failed {shown}: {}", e.describe()));
                // Only a file this job created (or reserved) is removed —
                // never an operator's existing file (final review).
                if job.created {
                    let _ = super::fs::delete_path(&path);
                }
                st.shot = None;
            }
        }
    }

    if let Some(job) = st.rec.as_mut() {
        let end = job.dur_ms.map(|d| job.start_ms + d);
        if let Some(end) = end.filter(|&e| job.frame.is_none() && now >= e) {
            let why = match rec_close(job, end) {
                Ok(()) => "set time reached",
                Err(e) => e.describe(),
            };
            rec_stopped(job, end, why);
            st.rec = None;
        } else if job.frame.is_none() && now >= job.next_ms {
            if job.frames >= MAX_FRAMES {
                rec_stopped(job, now, "frame cap reached");
                st.rec = None;
            } else {
                // Late by more than one interval: those slots are skipped.
                // `auto` has no slots: `rec_step` sets the next look.
                if !job.auto {
                    let late = now - job.next_ms;
                    let missed = late / job.interval_ms;
                    job.skipped += missed as u32;
                    job.next_ms += (missed + 1) * job.interval_ms;
                }
                job.t_ms = (now - job.start_ms) as u32;
                job.buf.clear();
                job.buf.extend_from_slice(&[0u8; 8]); // record prefix slot
                let out = Vec::with_capacity(FLUSH_BYTES);
                match FrameJob::start(out) {
                    Ok(f) => job.frame = Some(f),
                    Err(e) => {
                        rec_stopped(job, now, e.describe());
                        st.rec = None;
                    }
                }
            }
        }
        if let Some(job) = st.rec.as_mut() {
            if let Err(e) = rec_step(job, deadline) {
                rec_stopped(job, now, e.describe());
                st.rec = None;
            }
        }
    }

    if let Some(job) = st.src.as_mut() {
        if let Err(why) = src_tick(job, now, deadline) {
            let end = job
                .rec
                .dur_ms
                .map_or(now, |d| now.min(job.rec.start_ms + d));
            src_stopped(job, end, why);
            st.src = None;
        }
    }

    if let Some(c) = st.console.as_mut() {
        if c.pending.len() >= 4096 || (!c.pending.is_empty() && now % 1000 < 60) {
            if let Err(e) = console_flush(c) {
                let path = shown_if(c.private, &c.path);
                notice(format!("rec console: stopped {path}: {}", e.describe()));
                CONSOLE_ON.store(false, Ordering::Release);
                st.console = None;
            }
        }
    }
}
