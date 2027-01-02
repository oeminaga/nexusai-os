//! The detection log (2027-01-01, owner: "record the detections in a
//! separate dedicated logging").  Glue over the pure leaf `det_log`.
//!
//! OFF unless the session asked for it: `detect on ... log=on
//! [logevery_ms=N]` or `cv2.detect_on(..., log=True)`.  It ends with the
//! session.  Rows go to `/var/log/detect.log` (one rotated generation) and
//! nowhere else: not the console, its log, the audit chain or the
//! interaction log.  Readable like any file under `/var` (console `cat`,
//! SFTP, an app's `open()`).
//!
//! Ticked from every service pass; rows wait in RAM and reach the file only
//! where a file write is legal (EFS2 has no lock, each append is a commit).
//! A session that ends inside a script leaves its last rows here for the
//! next legal pass.  `try_lock` only; a full buffer counts `lost`, it never
//! blocks the detector.

use super::det_log::{self, Pace};
use super::det_svc;
use super::fs;
use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicBool, Ordering};

pub const LOG_PATH: &str = "/var/log/detect.log";
pub const LOG_PREV_PATH: &str = "/var/log/detect.1.log";
/// Per generation, two are kept.
const LOG_ROTATE_BYTES: u64 = 8 * 1024 * 1024;
/// Rows wait in RAM this long: each append is a file-system commit.
const FLUSH_MS: u64 = 10_000;
const FLUSH_BYTES: usize = 8 * 1024;
/// Most that waits in RAM (a long script without a legal pass).
const BUF_CAP: usize = 256 * 1024;

/// Something to do: a session that logs, or rows still owed to the file.
static BUSY: AtomicBool = AtomicBool::new(false);

struct State {
    /// The logging session; None = ended, only `buf` is left.
    live: Option<Live>,
    flushed_ms: u64,
    buf: String,
    /// Kept after the end for `detect status`.
    rows: u64,
    lost: u64,
    write_failed: bool,
}

struct Live {
    session: u64,
    pace: Pace,
}

static STATE: spin::Mutex<Option<State>> = spin::Mutex::new(None);

fn now_ms() -> u64 {
    super::wallclock::monotonic_ms()
}

fn unix() -> Option<u64> {
    super::wallclock::now_unix_secs()
}

fn push(st: &mut State, write: impl FnOnce(&mut String) -> core::fmt::Result) {
    // A row is at most ~2.5 KiB (100 boxes).
    if st.buf.len() + 4096 > BUF_CAP || st.buf.try_reserve(4096).is_err() {
        st.lost += 1;
        return;
    }
    let before = st.buf.len();
    if write(&mut st.buf).is_err() {
        st.buf.truncate(before);
        st.lost += 1;
    }
}

fn end(st: &mut State, now: u64) {
    if let Some(l) = st.live.take() {
        let (rows, lost) = (st.rows, st.lost);
        push(st, |b| {
            det_log::end_row(b, unix(), now, l.session, rows, lost)
        });
    }
}

/// The detector just started with `log=on`.  False = the log could not be
/// set up (busy); the detection runs without it and the caller says so.
pub fn begin(every_ms: u64) -> bool {
    let Some((session, source, frame, model)) = det_svc::log_info() else {
        return false;
    };
    let Some(mut g) = STATE.try_lock() else {
        return false;
    };
    let now = now_ms();
    let st = g.get_or_insert_with(|| State {
        live: None,
        flushed_ms: now,
        buf: String::new(),
        rows: 0,
        lost: 0,
        write_failed: false,
    });
    end(st, now);
    let pace = Pace::new(every_ms);
    st.rows = 0;
    st.lost = 0;
    push(st, |b| {
        det_log::start_row(
            b,
            unix(),
            now,
            session,
            source,
            frame,
            pace.every_ms(),
            model,
        )
    });
    st.live = Some(Live { session, pace });
    BUSY.store(true, Ordering::Release);
    true
}

/// From every service pass.  `fs_legal`: this caller is never inside a file
/// system call.  One atomic load when there is nothing to do.
pub fn tick(fs_legal: bool) {
    if !BUSY.load(Ordering::Acquire) {
        return;
    }
    let Some(mut g) = STATE.try_lock() else {
        return;
    };
    let Some(st) = g.as_mut() else {
        return;
    };
    let now = now_ms();
    if let Some(l) = st.live.as_mut() {
        if det_svc::is_on() && det_svc::session() == l.session {
            // Busy detector: the next pass looks again.
            if let Some(d) = det_svc::published_raw() {
                if l.pace.take(now, d.seq) {
                    st.rows += 1;
                    push(st, |b| det_log::row(b, unix(), now, &d));
                }
            }
        } else {
            end(st, now);
        }
    }
    let ended = st.live.is_none();
    if fs_legal
        && !st.buf.is_empty()
        && (ended || st.buf.len() >= FLUSH_BYTES || now.saturating_sub(st.flushed_ms) >= FLUSH_MS)
    {
        flush(st, now);
    }
    if ended && st.buf.is_empty() {
        BUSY.store(false, Ordering::Release);
    }
}

fn flush(st: &mut State, now: u64) {
    st.flushed_ms = now;
    if matches!(fs::stat_path(LOG_PATH), Ok((_, size)) if size >= LOG_ROTATE_BYTES) {
        let _ = fs::delete_path(LOG_PREV_PATH);
        let _ = fs::rename_path(LOG_PATH, LOG_PREV_PATH);
    }
    if fs::resolve_path(LOG_PATH).ok().flatten().is_none() {
        let _ = fs::create_file_path(LOG_PATH, b"");
    }
    if fs::append_file_path(LOG_PATH, st.buf.as_bytes()).is_err() {
        st.lost += st.buf.lines().count() as u64;
        st.write_failed = true;
    } else {
        st.write_failed = false;
    }
    st.buf.clear();
}

/// One line for `detect status` (counts only), None when no session of this
/// start-up logged.
pub fn status_line() -> Option<String> {
    let g = STATE.try_lock()?;
    let st = g.as_ref()?;
    Some(format!(
        "detect: log={} file={LOG_PATH} every_ms={} rows={} lost={} waiting_bytes={}{}",
        if st.live.is_some() { "on" } else { "ended" },
        st.live.as_ref().map_or(0, |l| l.pace.every_ms()),
        st.rows,
        st.lost,
        st.buf.len(),
        if st.write_failed {
            " (the last write to the file failed)"
        } else {
            ""
        }
    ))
}
