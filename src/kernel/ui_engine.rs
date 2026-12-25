//! NXUI kernel engine (2026-11-03, phase 2): runs `ui_runtime::App`s for
//! Python scripts.
//!
//! One `poll` = at most one key, one pointer edge and a clock tick fed to
//! the app; builtin `save:`/`append:` actions executed here; dirty widgets
//! drawn natively (unless the script asked to draw them itself); and the
//! first queued Python-facing event returned.  Python therefore sees only
//! handler events and allocates nothing per idle frame.
//!
//! File writes go through `mp_ffi::nexusai_fs_write_file`, the exact path
//! `_os.write_text` takes, so the sandbox capability check, the traversal
//! check, the operator FS ACL (`fs_acl`, 2026-10-20) and the audit rows are
//! identical to a script writing the file itself.  Input comes from the
//! same FFIs as `_gui.pop_key`/`_gui.mouse` (`pop_key` keeps the
//! generated-GUI autostop ESC), and drawing reuses the `_gui` widget
//! painters, so an NXUI window looks like every other native GUI.
//!
//! Locking: one `spin::Mutex` over the handle table.  It is held across a
//! whole `poll` (input, fs, drawing) but never across a call into Python;
//! every caller is the single `MicroPython` thread.
//! Spec: docs/superpowers/specs/2026-11-03-nxui-gui-engine-design.md §4.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use spin::Mutex;

use super::medical_catalog::{Prio, Signal};
use super::medical_policy::{doc_limit_x10, monitoring_gate};
use super::medical_settings::{DisplayOpts, Settings};
use super::medical_units::{DisplayUnits, UnitView};
use super::python::mp_ffi;
use super::ui_layout::{has_monitoring, layout_with_status, Chrome, Metrics, Rect, Status};
use super::ui_markup::{parse, Kind, Node};
use super::ui_runtime::{fit_text, idle_budget_stream_ms, tail_start, Action, App, Input, Slots};
use super::vitals_bus::{
    alarm_fit, alarm_text, clinical_color, display_safe, effective_wave_speed, fit_scale, fmt_view,
    fmt_x10, limit_note, merge_hi, merge_lo, monitor_surface_color, more_text, quality_tag,
    value_scales, value_scales_for, violation_from, wave_px, wave_range_text, wave_shown_text,
    Origin, Quality, SurfaceRole, Violation,
};

/// Cap on a `list src=` preload.
const LIST_SRC_MAX: usize = 16 * 1024;

// Theme fields: `wm::theme_field` ids (`wm::get_theme_color`).  Pinned by
// tests/python/test_ui_theme_fields.py — they had drifted (TEXT was 14 =
// BORDER_ACTIVE, HINT 13 = BORDER, BG 0 = DESKTOP_TOP), painting every
// label and caption in near-background colours (2026-11-03).
const TH_WINDOW_BG: u32 = crate::kernel::wm::theme_field::CLIENT_BG;
const TH_ACCENT: u32 = crate::kernel::wm::theme_field::ACCENT;
const TH_BORDER: u32 = crate::kernel::wm::theme_field::BORDER;
const TH_INPUT_BG: u32 = crate::kernel::wm::theme_field::CAPTION_BG;
const TH_HINT: u32 = crate::kernel::wm::theme_field::TEXT_SECONDARY;
const TH_TEXT: u32 = crate::kernel::wm::theme_field::TEXT;

/// One event for Python: `(kind, id, handler)`.
pub struct Event {
    pub kind: &'static str,
    pub id: String,
    pub handler: String,
}

impl Event {
    /// Overwrite the names before the memory is freed.
    fn forget(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.id);
        zeroize::Zeroize::zeroize(&mut self.handler);
    }
}

struct Engine {
    app: App,
    native_draw: bool,
    prev_buttons: u32,
    queue: VecDeque<Event>,
    /// Bus bindings of the medical widgets (2026-11-04, Task 7).
    med: Medical,
    /// USB sign-in window state (2026-11-16, usb-mtp plan 3 Task 6).
    usb: UsbWin,
    /// `vga::mode_generation` the layout was made for (2026-12-17).
    mode_gen: usize,
    /// A monitoring document that does not fit the current display size:
    /// nothing of it is drawn until a size it fits comes back.
    display_refused: bool,
    /// `camera src=` nodes: the kernel shows the open camera in them
    /// (2026-12-18).
    live: Vec<usize>,
    /// What those nodes last drew: (the camera is open, its frame count).
    live_seen: (bool, u32),
    /// After a read that gave no camera picture: no new read before this
    /// (wrapping ms), so a source that went away costs one wait, not one
    /// per step.
    live_retry_ms: Option<u32>,
}

/// The USB sign-in window (`usb_share_ui::DOC`).  `registered` = the kernel
/// opened this document with `usb share window` (`usb_export_cli::
/// window_claim`, one-shot): only then do `usbsignin` / `usbstop` act, the
/// labels refresh, and closing the window ends the session.  Any other
/// document carrying those handlers is refused (fail closed, like the
/// settings window without a registered opener).
#[derive(Default)]
struct UsbWin {
    registered: bool,
    /// Last refresh (wrapping ms); `None` = refresh on the next poll.
    last_ms: Option<u32>,
    /// The (`#status`, `#counter`, `#badge`) last written by a refresh: a
    /// refusal sentence in `#status` stays until the session state changes.
    shown: Option<(String, String, String)>,
    passphrase_shown: bool,
    /// `usb_share_ui::window_state` last announced with a status note.
    state_noted: Option<&'static str>,
    /// `#notice` last written (owner decision 3: trust-bundle expiry while
    /// check-ins are held).
    notice_shown: Option<String>,
}

/// Widget ids of the USB sign-in window whose content is secret (the
/// password, the TOTP code, the session passphrase): `get` and `node`
/// return nothing for them while the window is registered.
fn usb_secret_id(id: &str) -> bool {
    matches!(id, "password" | "code" | "passphrase")
}

/// True when `app` has a `usbsignin` / `usbstop` widget.
fn has_usb_handlers(app: &App) -> bool {
    let doc = app.doc();
    (0..doc.nodes.len()).any(|i| {
        matches!(
            doc.handler(i),
            Some(super::ui_markup::Handler::UsbSignIn | super::ui_markup::Handler::UsbStop)
        )
    })
}

#[cfg(feature = "usb-mtp")]
fn usb_claim() -> bool {
    super::usb_export_cli::window_claim()
}
#[cfg(not(feature = "usb-mtp"))]
fn usb_claim() -> bool {
    false
}

static ENGINES: Mutex<Option<Slots<Engine>>> = Mutex::new(None);
/// Open NXUI windows (atomics only: read while `ENGINES` is held by the
/// draw).  Window-manager occlusion is not tracked, so a live pane treats a
/// second open window as possibly covering it (path A overlay off).
static OPEN_WINDOWS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

fn with_engine<R>(h: u32, f: impl FnOnce(&mut Engine) -> R) -> Option<R> {
    let mut guard = ENGINES.lock();
    guard.as_mut()?.get_mut(h).map(f)
}

/// The display the document lays out on.  `wm::gui_screen_size` is (0, 0)
/// outside a window-manager session — every `python -c`/script launch — and
/// laid every widget out at width 0 (labels clipped away, barcodes "too
/// small"; found by the barcode screenshot test 2026-11-03).  Fall back to
/// the display mode, the same source `_gui.screen_w()` reads.
fn screen_size() -> (i32, i32) {
    let (mut w, mut h) = crate::kernel::wm::gui_screen_size();
    if w == 0 || h == 0 {
        let st = crate::drivers::vga::status();
        (w, h) = (st.mode_width, st.mode_height);
    }
    (
        i32::try_from(w).unwrap_or(i32::MAX),
        i32::try_from(h).unwrap_or(i32::MAX),
    )
}

fn metrics() -> Metrics {
    Metrics {
        char_w: i32::try_from(crate::kernel::font::CHAR_W).unwrap_or(8),
        char_h: i32::try_from(crate::kernel::font::CHAR_H).unwrap_or(16),
    }
}

/// Read a whole file through the `_os.read_text` FFI, so the sandbox
/// `FsRead` capability, the traversal check, the operator FS ACL and the
/// `DataRead` audit row apply exactly as they do to a script reading the
/// file itself (security review 2026-11-03: an ACL-only check here let a
/// document read what the script's sandbox could not).  `None` on any
/// failure, including a file larger than `cap`.
fn read_file(path: &str, cap: usize) -> Option<Vec<u8>> {
    let plen = u32::try_from(path.len()).ok()?;
    let cap32 = u32::try_from(cap).ok()?;
    let mut buf = vec![0u8; cap];
    let mut n = 0u32;
    // SAFETY: `path` and `buf` are live slices whose lengths are passed with
    // them; `n` is a live local.
    let rc = unsafe {
        mp_ffi::nexusai_fs_read_file(path.as_ptr(), plen, buf.as_mut_ptr(), cap32, &raw mut n)
    };
    if rc != 0 {
        return None;
    }
    buf.truncate(usize::try_from(n).ok()?.min(cap));
    Some(buf)
}

/// Create the missing parent directories of an NXUI `save:`/`append:` target.
///
/// EFS2 creates a file only under an existing parent, and nothing else makes
/// `/var/medical` on a fresh device (vitals creates it lazily on export).  The
/// first `on=append:/var/medical/fridge.txt` therefore failed with
/// `append-failed` on a device that had never exported a record, and every
/// medical preset that writes under `/var/medical` hit the same wall.  Only the
/// ancestors of a path the operator ACL already allows are created; the write
/// itself still goes through the gated FFI, so a real fault is still reported.
///
/// Security review 2026-11-21: the first version called `fs::create_dir_path`
/// directly, behind only the ACL check on the leaf.  That left a directory
/// side effect outside the write gates: a script without the sandbox
/// `FsWrite` capability could still leave empty directories behind, no audit
/// row recorded them, and a `..` segment later in the path was not rejected
/// before its earlier ancestors were made.  Each missing ancestor now goes
/// through `nexusai_fs_mkdir` — the same gate as `os.mkdir`: sandbox
/// `FsWrite`, traversal check, operator FS ACL on the directory itself, and a
/// `DataWrite` audit row (SBX-001; SOC 2 CC6.1).  Ancestors that already
/// exist are skipped, so a routine save adds no audit noise.
fn ensure_parent_dirs(path: &str) {
    // Refuse the whole path up front: nothing is created for a traversal
    // attempt or for a leaf the operator ACL denies.
    if path.split('/').any(|seg| seg == ".." || seg == ".") || !super::fs_acl::write_allowed(path) {
        return;
    }
    // Each '/' after the root closes one ancestor (`/var`, `/var/medical`);
    // the leaf is never a '/' terminator, so it is never created as a dir.
    for (i, b) in path.bytes().enumerate().skip(1) {
        if b != b'/' {
            continue;
        }
        let dir = &path[..i];
        if !matches!(super::fs::resolve_path(dir), Ok(None)) {
            continue;
        }
        let Ok(dlen) = u32::try_from(dir.len()) else {
            return;
        };
        // SAFETY: the pointer comes from a live slice whose length is passed
        // alongside; the FFI only reads it for the duration of the call.
        if unsafe { mp_ffi::nexusai_fs_mkdir(dir.as_ptr(), dlen) } != 0 {
            // A refused or failed ancestor: stop, the gated write below
            // reports the fault.
            return;
        }
    }
}

/// Write through the `_os.write_text` FFI (sandbox + ACL + audit).
fn write_file(path: &str, data: &[u8]) -> bool {
    let (Ok(plen), Ok(dlen)) = (u32::try_from(path.len()), u32::try_from(data.len())) else {
        return false;
    };
    // SAFETY: both pointers come from live slices whose lengths are passed
    // alongside; the FFI only reads them for the duration of the call.
    unsafe { mp_ffi::nexusai_fs_write_file(path.as_ptr(), plen, data.as_ptr(), dlen) == 0 }
}

/// Fill `list src=` rows from their files: the last `rows` lines, each cut
/// to the 64-byte row cap on a char boundary, control characters dropped.
fn preload_lists(app: &mut App) {
    let jobs: Vec<(String, String, usize)> = app
        .doc()
        .nodes
        .iter()
        .filter(|n| n.kind == Kind::List)
        .filter_map(|n| {
            let src = n.attr("src")?;
            let rows = n.attr("rows").and_then(|v| v.parse().ok()).unwrap_or(6);
            Some((n.id.clone(), String::from(src), rows))
        })
        .collect();
    for (id, src, rows) in jobs {
        let Some(bytes) = read_file(&src, LIST_SRC_MAX) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<String> = text
            .lines()
            .map(|l| {
                let clean: String = l.chars().filter(|c| !c.is_control()).collect();
                let mut end = clean.len().min(64);
                while !clean.is_char_boundary(end) {
                    end -= 1;
                }
                String::from(&clean[..end])
            })
            .collect();
        let start = lines.len().saturating_sub(rows);
        let _ = app.set(&id, &lines[start..].join("\n"));
    }
}

/// The status chrome to reserve for `doc` (degraded final review I-1 /
/// I-4(b), 2026-11-27): `None` on a healthy device.  A monitoring window also
/// names its host-evaluated alarm limits (catalog DEFAULTS or NOT SAVED); on
/// a safety-link build device-signal tiles keep the safety MCU's limits, the
/// label is about the limits THIS host evaluates (`vital`, `vital_group`,
/// `alarm_bar` on host signals).
fn chrome_status(doc: &super::ui_markup::Doc) -> Option<Status> {
    let state = super::fs::persist_state();
    let full = super::persistence_policy::indicator(state)?;
    let short = super::persistence_policy::indicator_short(state).unwrap_or(full);
    let alarm = if has_monitoring(doc) {
        super::medical_config::alarm_limits_label()
    } else {
        None
    };
    Some(Status { full, short, alarm })
}

/// The monitoring footer's longest text (with DEMO and SIMULATED): the
/// chrome is planned for it, so a later flip of either tag never moves
/// anything (I-1).
fn footer_worst_text() -> String {
    display_safe(&alloc::format!(
        "{FOOTER_TEXT}{FOOTER_DEMO}{FOOTER_SIM}{FOOTER_UNVERIFIED}"
    ))
}

/// Parse, lay out and start a document; returns its handle.
pub fn load(src: &str, native_draw: bool) -> Result<u32, String> {
    // The same dedent the generated-script validator applies
    // (`nxui_script::extract_document`), so review and runtime parse the same
    // text and report the same line numbers.
    let src = super::nxui_script::dedent(src);
    let doc = parse(&src).map_err(|e| e.message())?;
    // `camera overlay="..."` (2026-12-18): shapes `ui_overlay` does not
    // describe refuse the window, in the parser's own error form - never a
    // window that silently draws less than its document says.
    for n in &doc.nodes {
        if let Some(ov) = n.attr("overlay").filter(|_| n.kind == Kind::Camera) {
            if super::ui_overlay::parse(ov).is_err() {
                return Err(alloc::format!("line {}: bad-value: overlay", n.line));
            }
        }
    }
    let mode_gen = crate::drivers::vga::mode_generation();
    let (w, h) = screen_size();
    // 2026-11-30 (5B, small button labels until the first click): the shared
    // button painters (`wm::draw_button*`) size their label from the window
    // manager's UI scale, which starts at 1 and was only set by WM paths —
    // on the board the first one an NXUI window reaches is the cursor
    // overlay move.  So buttons drew at scale 1 and jumped to the real scale
    // on the first pointer event.  Set it here, from the same screen height.
    if let Ok(screen_h) = usize::try_from(h) {
        if screen_h > 0 {
            super::wm::set_scale(screen_h);
        }
    }
    // Degraded final review I-1 (2026-11-27): the storage-OFF chrome is laid
    // out with the document (pure `ui_layout::chrome`): the indicator never
    // covers the title, the DEMO/SIMULATED tag or a widget.  The persistence
    // state cannot return to healthy within a boot (Degraded ->
    // RebootRequired keeps a label), so the placement is fixed per window.
    // A healthy device passes `None`: exactly `layout_filled`, no labels.
    let status = chrome_status(&doc);
    let (lay, chrome) =
        layout_with_status(&doc, w, h, metrics(), true, &footer_worst_text(), status);
    // Monitoring documents pass the medical admission gate here, not only in
    // the `monitor` verb (2026-11-04 final review I2 + I6): a script calling
    // `ui.load` directly gets the same refusal for an overflowing layout, an
    // unchecked binding or a widened limit.  The catalog lock is released
    // before anything is drawn.
    if has_monitoring(&doc) {
        let _ = super::vitals::ensure_loaded();
        let verdict =
            super::vitals::with_bus(|_, cat| monitoring_gate(&doc, lay.overflow, Some(cat)))
                .unwrap_or_else(|| monitoring_gate(&doc, lay.overflow, None));
        verdict.map_err(|e| e.message())?;
    }
    let mut app = App::new(doc, lay);
    preload_lists(&mut app);
    let mut med = Medical::bind(&app);
    med.chrome = chrome;
    let usb = UsbWin {
        registered: has_usb_handlers(&app) && usb_claim(),
        ..UsbWin::default()
    };
    let live = app
        .doc()
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.kind == Kind::Camera && n.attr("src").is_some())
        .map(|(i, _)| i)
        .collect();
    let engine = Engine {
        app,
        native_draw,
        prev_buttons: 0,
        queue: VecDeque::new(),
        med,
        usb,
        mode_gen,
        display_refused: false,
        live,
        live_seen: (false, 0),
        live_retry_ms: None,
    };
    // An ESC / ENTER still down from the screen before is not for this window
    // (2026-12-22); `nexusai_gui_pop_key` drops it.
    crate::drivers::virtio_input::window_keys_at_open(false);
    let mut guard = ENGINES.lock();
    let h = guard.get_or_insert_with(Slots::new).insert(engine);
    OPEN_WINDOWS.fetch_add(1, core::sync::atomic::Ordering::AcqRel);
    Ok(h)
}

/// Whether any NXUI window is open (the board-only video test verbs refuse to
/// run under one: reached from a second session they would run inside this
/// window's idle wait and hold it for seconds).
pub fn any_open() -> bool {
    ENGINES.lock().as_ref().is_some_and(|s| !s.is_empty())
}

/// Drop an app.  Unknown handles are ignored (close is idempotent).
pub fn close(h: u32) {
    // Demo video stream (2026-11-21): the overlay window must be off before
    // the next screen draws, and nothing ticks the producer once this window
    // is gone.  A window that is still open restarts it on its next poll.
    super::demo_stream_hd::stop();
    live_keep_off();
    crate::drivers::vga::release_gui_present();
    layer_off();
    let usb_window = ENGINES
        .lock()
        .as_mut()
        .and_then(|slots| slots.remove(h))
        .inspect(|_| {
            OPEN_WINDOWS.fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
        })
        .is_some_and(|e| e.usb.registered);
    // Plan ruling: closing the sign-in window ends the session (Stopped).
    // After the table lock is released: `usb_export` takes its own.
    #[cfg(feature = "usb-mtp")]
    if usb_window {
        super::usb_export_cli::window_closed();
    }
    #[cfg(not(feature = "usb-mtp"))]
    let _ = usb_window;
    // The next window draws with its own theme again.
    MONITOR_SURFACE.store(false, core::sync::atomic::Ordering::Relaxed);
}

/// Close every window (interpreter reset, 2026-12-24): the scripts that held
/// their handles are gone, and a window keeps what was typed into it.
///
/// Texts and pictures of the windows, the words of a drawing over a live
/// picture and their rasterised bitmaps (one can be a patient's name) are
/// overwritten before they are freed.  Not overwritten: the screen and the
/// overlay plane's own buffers (switched off here, erased before the plane
/// is shown again), and copies already freed.
///
/// `false` = a worker core still paints a drawing after 500 ms: its words
/// are still in memory, ask again.
pub fn close_all() -> bool {
    let handles = ENGINES.lock().as_ref().map(Slots::handles);
    for h in handles.unwrap_or_default() {
        if let Some(e) = ENGINES.lock().as_mut().and_then(|s| s.get_mut(h)) {
            e.app.forget_values();
            for ev in &mut e.queue {
                ev.forget();
            }
            if let Some((a, b, c)) = &mut e.usb.shown {
                for t in [a, b, c] {
                    zeroize::Zeroize::zeroize(t);
                }
            }
        }
        close(h);
    }
    live_camera_closed();
    // Again, whatever the switch says: `live_keep_off` looks at it first.
    forget_live_keep();
    forget_words()
}

/// The words `layer_route` keeps besides the drawing shown (`layer_off`):
/// the job of a worker core and the cache of rasterised texts.
fn forget_words() -> bool {
    use super::bg_job;
    use zeroize::Zeroize;
    let mut st = LAYER.lock();
    if st.job.is_some() {
        let hz = crate::arch::aarch64::counter_frequency_hz().max(1);
        let start = crate::arch::aarch64::counter_value();
        while !bg_job::poll_done_on(bg_job::SLOT_OVERLAY) {
            if crate::arch::aarch64::counter_value().wrapping_sub(start) >= hz / 2 {
                // The job and its bitmaps stay the worker's.
                return false;
            }
            core::hint::spin_loop();
        }
        if let Some(mut job) = st.job.take() {
            job.overlay.forget();
            // Painted for nobody: that buffer is erased before its next use.
            st.wipe[job.idx] = true;
        }
        st.job_dead = false;
    }
    drop(st);
    // The worker let go of its bitmaps, so the cache is their only owner.
    for ((mut text, ..), mut bmp) in core::mem::take(&mut WORD_CACHE.lock().items) {
        text.zeroize();
        if let Some(b) = alloc::sync::Arc::get_mut(&mut bmp) {
            b.px.zeroize();
        }
    }
    true
}

/// What one poll read: the inputs, and the state an idle doze compares
/// against (`idle_wait` wakes as soon as the mouse differs from it or a key
/// is pending).
struct Step {
    inputs: Vec<Input>,
    had_input: bool,
    mouse: (u32, u32, u32),
    now_ms: u32,
}

fn read_input(e: &mut Engine) -> Step {
    let mut inputs = Vec::new();
    let (mut code, mut pressed) = (0u32, 0u32);
    // SAFETY: out-pointers to live locals.
    let got = unsafe { mp_ffi::nexusai_gui_pop_key(&raw mut code, &raw mut pressed) };
    if got == 1 && pressed != 0 {
        // SAFETY: plain value call.
        let ch = unsafe { mp_ffi::nexusai_gui_key_char(code, 1) };
        let ch = u32::try_from(ch)
            .ok()
            .and_then(char::from_u32)
            .filter(|c| !c.is_control());
        inputs.push(Input::Key {
            code: u16::try_from(code).unwrap_or(0),
            ch,
        });
    }
    let (mut x, mut y, mut buttons) = (0u32, 0u32, 0u32);
    // SAFETY: out-pointers to live locals.
    unsafe { mp_ffi::nexusai_gui_mouse_state(&raw mut x, &raw mut y, &raw mut buttons) };
    // NXUI never drew a pointer (2026-11-04): the engine's mouse read moves it.
    mp_ffi::auto_pointer_tick(x, y);
    if buttons & 1 != 0 && e.prev_buttons & 1 == 0 {
        inputs.push(Input::Press {
            x: i32::try_from(x).unwrap_or(i32::MAX),
            y: i32::try_from(y).unwrap_or(i32::MAX),
        });
    }
    // Held and moved / let go (2026-11-28): the runtime turns these into a
    // `view3d` rotation when the press landed on one, and ignores them
    // otherwise.  Only sent while it matters, so an idle window still dozes.
    if e.app.dragging() {
        if buttons & 1 == 0 {
            inputs.push(Input::Release);
        } else if e.prev_buttons & 1 != 0 {
            inputs.push(Input::Drag {
                x: i32::try_from(x).unwrap_or(i32::MAX),
                y: i32::try_from(y).unwrap_or(i32::MAX),
            });
        }
    }
    e.prev_buttons = buttons;
    // SAFETY: plain value call.
    let clock_us = unsafe { mp_ffi::nexusai_gui_monotonic_us() };
    // Wrapping milliseconds: the runtime subtracts with wrapping arithmetic.
    #[allow(clippy::cast_possible_truncation)]
    let now_ms = (clock_us / 1000) as u32;
    let had_input = !inputs.is_empty();
    // A real press / key in a window: push-to-talk evidence (2026-12-02).
    if had_input {
        super::speech_policy::note_window_press();
    }
    inputs.push(Input::Tick { now_ms });
    POINTER_XY.store(
        ((x & 0xffff) << 16) | (y & 0xffff),
        core::sync::atomic::Ordering::Relaxed,
    );
    Step {
        inputs,
        had_input,
        mouse: (x, y, buttons),
        now_ms,
    }
}

fn run_action(e: &mut Engine, action: Action) {
    match action {
        Action::Python { event, id, handler } => e.queue.push_back(Event {
            kind: event,
            id,
            handler,
        }),
        Action::Quit => e.queue.push_back(Event {
            kind: "quit",
            id: String::new(),
            handler: String::new(),
        }),
        Action::Export => {
            let case = super::vitals::export_case_name();
            match super::vitals::export(0, &case) {
                Ok(path) => super::console_log::status_note(&alloc::format!(
                    "vitals: exported {}",
                    super::private_line::shown(&path)
                )),
                Err(why) => e.queue.push_back(error_event(case, why)),
            }
        }
        // Settings window: the outcome goes to the `#status` label; a refusal
        // never raises an `error` event, so the window stays open (Review Focus
        // 4).  Identity comes from `medical_config` (the console session that
        // opened the window), not from the engine.
        Action::MedConfig => {
            let msg = super::medical_config::window_save(&e.app.record_json());
            let _ = e.app.set("status", &msg);
        }
        Action::MedReset => {
            let msg = super::medical_config::window_reset(&e.app.record_json());
            let _ = e.app.set("status", &msg);
        }
        // USB sign-in window (2026-11-16, plan 3 Task 6).  Like MedConfig the
        // outcome goes to `#status` and never raises an event.  The table
        // lock is held (as for MedConfig's file + audit writes), never the
        // `usb_export` lock across anything: each `usb_export_cli` call takes
        // and drops it, and no USB pump / `service_pump` runs from here.
        Action::UsbSignIn => usb_sign_in(e),
        Action::UsbStop => usb_stop(e),
        // Speech (2026-12-02).  Both block the GUI loop for the length of the
        // utterance + transcription; a refusal goes to the console notice
        // line, never into a widget.  The transcript only fills the target
        // field (through `set`, like `set:`): the person reads and corrects
        // it there before any save/append action runs.
        Action::Say(text) => {
            if let Err(why) = super::speech_turn::say(&text) {
                super::console_log::status_note(why);
            }
        }
        Action::Listen(target) => {
            let mut text = String::new();
            match super::speech_turn::listen_turn(&mut text) {
                Ok(()) => {
                    let t = text.trim();
                    if !t.is_empty() {
                        let _ = e.app.set(&target, t);
                    }
                    text.clear();
                }
                Err(why) => super::console_log::status_note(why),
            }
        }
        Action::Save(path) => {
            let mut record = e.app.record_json().into_bytes();
            record.push(b'\n');
            ensure_parent_dirs(&path);
            if !write_file(&path, &record) {
                let why = write_failure_code(&path, "save-failed");
                e.queue.push_back(error_event(path, why));
            }
        }
        Action::Append(path) => {
            let mut record = e.app.record_json().into_bytes();
            record.push(b'\n');
            ensure_parent_dirs(&path);
            if !mp_ffi::fs_append_gated(&path, &record) {
                let why = write_failure_code(&path, "append-failed");
                e.queue.push_back(error_event(path, why));
            }
        }
    }
}

/// `usbsignin`: take (and so clear) the password and code BEFORE anything
/// else, verify in the kernel, start the session, show the passphrase on the
/// screen only.  The taken copies are zeroized before this returns.
fn usb_sign_in(e: &mut Engine) {
    use zeroize::Zeroize;
    let mut pw = e.app.take_text("password").unwrap_or_default();
    let mut code = e.app.take_text("code").unwrap_or_default();
    if !e.usb.registered {
        pw.zeroize();
        code.zeroize();
        let _ = e.app.set("status", USB_NOT_REGISTERED);
        return;
    }
    #[cfg(feature = "usb-mtp")]
    {
        let user = e.app.get("user").unwrap_or_default();
        let r = super::usb_export_cli::window_sign_in(user.trim(), &pw, &code);
        pw.zeroize();
        code.zeroize();
        match r {
            Ok(passphrase) => {
                if let Some(mut p) = passphrase {
                    let mut line = super::usb_share_ui::passphrase_text(&p);
                    let _ = e.app.set_text_native("passphrase", &line);
                    line.zeroize();
                    p.zeroize();
                    e.usb.passphrase_shown = true;
                }
                e.usb.shown = None;
                e.usb.last_ms = None;
            }
            Err(msg) => {
                let _ = e.app.set_text_native("status", &msg);
            }
        }
    }
    #[cfg(not(feature = "usb-mtp"))]
    {
        pw.zeroize();
        code.zeroize();
        let _ = e.app.set("status", USB_NOT_BUILT);
    }
}

/// `usbstop`: end the session (Stopped) and clear the passphrase.
fn usb_stop(e: &mut Engine) {
    if !e.usb.registered {
        let _ = e.app.set("status", USB_NOT_REGISTERED);
        return;
    }
    #[cfg(feature = "usb-mtp")]
    {
        let _ = super::usb_export::stop(super::usb_export_rules::EndReason::Stopped);
        let _ = e.app.set_text_native("passphrase", "");
        e.usb.passphrase_shown = false;
        e.usb.shown = None;
        e.usb.last_ms = None;
    }
    #[cfg(not(feature = "usb-mtp"))]
    {
        let _ = e.app.set("status", USB_NOT_BUILT);
    }
}

#[cfg(feature = "usb-mtp")]
const USB_NOT_REGISTERED: &str = super::usb_share_ui::NOT_REGISTERED;
#[cfg(not(feature = "usb-mtp"))]
const USB_NOT_REGISTERED: &str = "Open this window with: usb share window";
#[cfg(not(feature = "usb-mtp"))]
const USB_NOT_BUILT: &str = "USB sharing is not in this build.";

/// Refresh the registered USB window's labels, at most once a second: the
/// counter moves while a PC copies, and a session that ended elsewhere
/// (unplug, automatic logoff, `usb share stop`, user removed) clears the
/// passphrase from the screen.
#[cfg(feature = "usb-mtp")]
fn usb_refresh(e: &mut Engine, now_ms: u32) {
    if e.usb.last_ms.is_some_and(|t| now_ms.wrapping_sub(t) < 1000) {
        return;
    }
    e.usb.last_ms = Some(now_ms);
    let view = super::usb_export_cli::window_view();
    let live = view.user.is_some();
    // One status note per state change (signed out / preparing / sharing;
    // no name in it), so the console log, and the QEMU sign-in scenario,
    // can see the drive become ready while the window holds the console.
    let state = super::usb_share_ui::window_state(&view);
    if e.usb.state_noted != Some(state) {
        e.usb.state_noted = Some(state);
        super::console_log::status_note(&alloc::format!("usb: sign-in window: {state}"));
    }
    let texts = super::usb_share_ui::status_texts(&view);
    if e.usb.shown.as_ref() != Some(&texts) {
        let _ = e.app.set_text_native("status", &texts.0);
        let _ = e.app.set_text_native("counter", &texts.1);
        let _ = e.app.set_text_native("badge", &texts.2);
        e.usb.shown = Some(texts);
    }
    if !live && e.usb.passphrase_shown {
        let _ = e.app.set_text_native("passphrase", "");
        e.usb.passphrase_shown = false;
    }
    // Owner decision 3 (2026-11-26): one line in THIS window when the trust
    // bundle nears (or passed) expiry.  Only here: never drawn over a
    // clinical display.  A busy lock keeps the last text (review M-2: no
    // flicker on a transient `try_lock` miss).
    #[cfg(feature = "cert-bundle")]
    if let Ok(notice) = super::cert_bundle_svc::expiry_window_notice() {
        let notice = notice.unwrap_or_default();
        if e.usb.notice_shown.as_ref() != Some(&notice) {
            let _ = e.app.set_text_native("notice", &notice);
            e.usb.notice_shown = Some(notice);
        }
    }
}

/// Degraded final review m-3 (2026-11-27): an NXUI `error` event carries a
/// code, not a message — a storage-OFF refusal says `storage-off` (the
/// handler can show `persistence_policy::refusal_text`), never the generic
/// failure.
fn write_failure_code(path: &str, generic: &'static str) -> &'static str {
    if super::fs_acl::persistence_refusal(path).is_some() {
        "storage-off"
    } else {
        generic
    }
}

/// The display changed mode under the window (2026-12-17, operator: "the OS
/// should adapt to the change in resolution of the monitor"): lay the
/// document out again for the new size with the same rules `load` used, and
/// redraw it whole.  A monitoring document must pass the medical admission
/// gate again at the new size; one that no longer fits is NOT shown clipped
/// (a hidden vital is the hazard the gate exists for) - the window ends with
/// an `error` event naming the size, the same refusal `load` gives.
fn adapt_to_display(e: &mut Engine) {
    let gen = crate::drivers::vga::mode_generation();
    if gen == e.mode_gen {
        return;
    }
    e.mode_gen = gen;
    let (w, h) = screen_size();
    if w <= 0 || h <= 0 {
        return;
    }
    if let Ok(screen_h) = usize::try_from(h) {
        super::wm::set_scale(screen_h);
    }
    let status = chrome_status(e.app.doc());
    let (lay, chrome) = layout_with_status(
        e.app.doc(),
        w,
        h,
        metrics(),
        true,
        &footer_worst_text(),
        status,
    );
    if has_monitoring(e.app.doc()) {
        let doc = e.app.doc();
        let verdict =
            super::vitals::with_bus(|_, cat| monitoring_gate(doc, lay.overflow, Some(cat)))
                .unwrap_or_else(|| monitoring_gate(doc, lay.overflow, None));
        if let Err(why) = verdict {
            // Never the old layout clipped, never the last values frozen on
            // screen: a plain notice over the whole display instead.
            e.display_refused = true;
            if e.native_draw {
                let (sw, sh) = (w.unsigned_abs() as usize, h.unsigned_abs() as usize);
                crate::drivers::vga::begin_frame();
                crate::drivers::vga::clear(0xFF00_0000);
                super::wm::draw_message_box(
                    sw,
                    sh,
                    "Display changed",
                    "This monitoring screen does not fit the new display size.",
                );
                crate::drivers::vga::end_frame();
            }
            e.queue.push_back(error_event(
                alloc::format!("display {w}x{h}"),
                &alloc::format!(
                    "this screen does not fit the new display size: {}",
                    why.message()
                ),
            ));
            return;
        }
    }
    e.display_refused = false;
    e.app.set_layout(lay);
    e.med.chrome = chrome;
    super::console_log::status_note(&alloc::format!("gui: window laid out again for {w}x{h}"));
}

fn error_event(path: String, what: &str) -> Event {
    Event {
        kind: "error",
        id: path,
        handler: String::from(what),
    }
}

/// One engine step; `Err(())` for a bad handle.
///
/// When the step had no input and produced no event, it dozes in
/// `idle_wait` (WFE, woken by any key or mouse change) for up to one frame
/// (phase-2 review 2026-11-03: `run()` otherwise spun a core at 100% and
/// never ran `service_pump`, which `idle_wait` drives, so SSH and the
/// medical listeners went quiet while a window was open).  The doze runs
/// after the table lock is released: a pumped service must never find it
/// held.
pub fn poll(h: u32) -> Result<Option<Event>, ()> {
    let (event, doze) = with_engine(h, |e| {
        adapt_to_display(e);
        let step = read_input(e);
        let refused = e.display_refused;
        if refused
            && step.inputs.iter().any(
                |i| matches!(i, Input::Key { code, .. } if *code == super::ui_runtime::KEY_ESC),
            )
        {
            // Security review 2026-12-17: the layout under a refused window
            // is not on screen, so a press or key must never reach a widget
            // there (an alarm silence, a confirm button).  ESC still ends the
            // window; every other input is dropped below.
            run_action(e, Action::Quit);
        }
        for input in step.inputs.into_iter().filter(|_| !refused) {
            // Phase-2a widgets own presses on their buttons and keys while
            // the intake box is focused (Task 6); the rest go to the app.
            if let Some(actions) = e.med.take_input(&mut e.app, &input) {
                for action in actions {
                    run_action(e, action);
                }
                continue;
            }
            for action in e.app.feed(input) {
                run_action(e, action);
            }
        }
        // Medical widgets: advance the simulator and mark what the bus
        // changed.  Takes the vitals lock only inside; drawing below runs
        // without it (SP1 / vitals.rs lock rule).
        // Live pane path A (fix round 1, C1): fail-closed gate re-checked
        // every poll before any draw - the overlay stays only while this is
        // the one, native-drawn NXUI window and nobody else wrote the GUI
        // plane.  Atomics only.
        super::live_pane_svc::plane_check(
            e.native_draw && OPEN_WINDOWS.load(core::sync::atomic::Ordering::Acquire) == 1,
        );
        if !e.med.widgets.is_empty() {
            e.med
                .refresh(&mut e.app, e.native_draw && !e.display_refused, step.now_ms);
        }
        #[cfg(feature = "usb-mtp")]
        if e.usb.registered {
            usb_refresh(e, step.now_ms);
        }
        let live_cam = live_camera_step(e, step.now_ms);
        if e.native_draw && !e.display_refused {
            let dirty = e.app.take_dirty();
            if !dirty.is_empty() || e.med.footer_dirty {
                draw(&e.app, &mut e.med, &dirty);
            }
        }
        // One whole-screen live picture going straight to the screen: the
        // next frames are shown HERE, without the doze, the return to the
        // script and the input read between two of them (2026-12-19, owner:
        // "camera stream does great, I want the same experience"; each of
        // those cost time inside a 16.7 ms frame).  Ends after 30 ms (the
        // script's idle callback and the service pump get their turn), at a
        // key, a button or a pointer the hardware does not move.
        if live_cam
            && e.native_draw
            && !e.display_refused
            && !step.had_input
            && e.queue.is_empty()
            && e.live.len() == 1
            && e.med.widgets.is_empty()
            && !e.usb.registered
            && live_dma::direct()
        {
            let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
            let deadline = crate::arch::aarch64::counter_value().wrapping_add(freq / 1000 * 30);
            let mut seen = live_input_pack(step.mouse.0, step.mouse.1, step.mouse.2);
            while !live_input_wake(&mut seen)
                && crate::arch::aarch64::counter_value() < deadline
                && live_camera_step(e, step.now_ms)
                && live_dma::direct()
            {
                let dirty = e.app.take_dirty();
                if dirty.is_empty() {
                    break;
                }
                draw(&e.app, &mut e.med, &dirty);
            }
        }
        let event = e.queue.pop_front();
        let busy = step.had_input || event.is_some() || !e.queue.is_empty();
        // A running stream ends the doze at its next frame deadline.
        let stream_wait_ms = super::demo_stream_hd::wait_us(super::demo_stream_hd::now_us())
            .map(super::demo_stream_fmt::doze_ms);
        // A live camera picture: the read above already waited for the
        // source's next frame, so the doze is only the 1 ms that lets
        // `idle_wait` run the service pump.
        let stream_wait_ms = if live_cam {
            super::live_content::mark(super::live_content::Kind::Video);
            Some(stream_wait_ms.map_or(1, |w| w.min(1)))
        } else {
            stream_wait_ms
        };
        // Live content (cert-sync fix round 3, 2026-11-26, review I-A):
        // stamped every frame, so a scheduled background job that would hold
        // core 0 (the cert check-in) never starts over a watched screen.
        if !e.med.widgets.is_empty() {
            super::live_content::mark(super::live_content::Kind::Medical);
        }
        if stream_wait_ms.is_some() {
            super::live_content::mark(super::live_content::Kind::Video);
        }
        if e.usb.registered {
            super::live_content::mark(super::live_content::Kind::UsbShare);
        }
        (
            event,
            (
                idle_budget_stream_ms(busy, step.now_ms, stream_wait_ms),
                step.mouse,
                e.usb.registered,
            ),
        )
    })
    .ok_or(())?;
    let (budget, (x, y, buttons), usb_window) = doze;
    // USB read-only drive final review (2026-11-21, critical): the sign-in
    // window holds the console for the whole session (`run_native` loops
    // until quit), so the main loop - the only caller of
    // `usb_export::tick` - is parked and an encrypted drive session stayed
    // at "Preparing files 0%" until `prepare_timeout`.  The window's own
    // loop drives it: the 1 s automatic-logoff check plus one AE-2
    // preparation slice per step.  After the table lock is released and
    // outside the doze's `service_pump` (no USB pump runs here), with the
    // usb_export lock taken only inside `tick` (lock order gadget ->
    // transport -> usb_export is untouched).
    #[cfg(feature = "usb-mtp")]
    if usb_window {
        super::usb_export::tick();
    }
    #[cfg(not(feature = "usb-mtp"))]
    let _ = usb_window;
    if budget > 0 {
        // SAFETY: plain value call; no pointers.
        unsafe { mp_ffi::nexusai_gui_idle_wait(budget, x, y, buttons) };
    }
    Ok(event)
}

/// Run a native-draw window from Rust until it quits (ESC, an `on=quit`
/// widget, an `error` event, or a stale handle) and close it — the loop
/// `ui.App.run` performs for `renderer='native'` (poll, `advance_frame` when
/// idle), with no interpreter involved (2026-11-16, USB MTP final-review
/// Important 3: the USB sign-in window must not import `ui` from the shared
/// console Python env, where earlier code could have replaced `ui.load` /
/// `App.run` and read the keys).  Python-handler events are dropped: a
/// window run this way has none.  `poll`'s idle doze drives
/// `service_pump` (SSH, listeners, the watchdog checkpoint) as before.
pub fn run_native(src: &str) -> Result<(), String> {
    let h = load(src, true)?;
    loop {
        match poll(h) {
            Err(()) => break,
            Ok(None) => {
                // SAFETY: plain call, no pointers (the `_gui.advance_frame`
                // native).
                unsafe { mp_ffi::nexusai_gui_advance_frame() };
            }
            Ok(Some(ev)) if ev.kind == "quit" || ev.kind == "error" => break,
            Ok(Some(_)) => {}
        }
    }
    close(h);
    Ok(())
}

/// A medical widget returns what it displays (`---` included), so a test or
/// a script reads exactly the screen (2026-11-04, Task 7).
pub fn get(h: u32, id: &str) -> Result<Option<String>, ()> {
    with_engine(h, |e| {
        // The USB window's secrets never reach Python (2026-11-16).
        if e.usb.registered && usb_secret_id(id) {
            return None;
        }
        let shown = e.app.doc().find(id).and_then(|idx| e.med.shown(idx));
        shown.or_else(|| e.app.get(id))
    })
    .ok_or(())
}

pub fn set(h: u32, id: &str, value: &str) -> Result<Result<(), &'static str>, ()> {
    with_engine(h, |e| {
        if let Some(r) = e.med.set_fluid(&mut e.app, id, value) {
            return r;
        }
        e.app.set(id, value)
    })
    .ok_or(())
}

/// Push camera pixels into `camera` widget `id` (`App.frame` in `ui.py`).
pub fn set_frame(
    h: u32,
    id: &str,
    data: &[u8],
    w: usize,
    hgt: usize,
    channels: usize,
) -> Result<Result<(), &'static str>, ()> {
    with_engine(h, |e| e.app.set_frame(id, data, w, hgt, channels)).ok_or(())
}

/// Move keyboard focus to widget `id` (`App.focus` in `ui.py`).
pub fn focus(h: u32, id: &str) -> Result<Result<(), &'static str>, ()> {
    with_engine(h, |e| e.app.focus_id(id)).ok_or(())
}

/// Dirty nodes for a Python renderer (empty when drawing natively).  A
/// monitoring window's footer is the synthetic node one past the last
/// (`node`): it follows a full redraw, and is queued when `SIMULATED` flips.
pub fn dirty(h: u32) -> Result<Vec<usize>, ()> {
    with_engine(h, |e| {
        if e.native_draw || e.display_refused {
            return Vec::new();
        }
        let mut out = e.app.take_dirty();
        if e.med.monitoring && e.med.footer_dirty && out != [0] {
            // Review N-1 (2026-11-27): the footer fill also covers the
            // storage-OFF labels, so repaint those after it.
            out.extend(super::ui_layout::footer_dirty_nodes(
                e.app.doc().nodes.len(),
                &e.med.chrome,
            ));
        }
        e.med.footer_dirty = false;
        out
    })
    .ok_or(())
}

/// Draw barcode widget `id` natively for a Python renderer: the node tuple
/// carries no attributes, and one drawing path keeps both renderers'
/// barcodes identical (2026-11-03).  `Ok(false)` = no barcode with that id.
pub fn draw_barcode(h: u32, id: &str) -> Result<bool, ()> {
    with_engine(h, |e| {
        let app = &e.app;
        let Some(idx) = app.doc().find(id) else {
            return false;
        };
        let node = &app.doc().nodes[idx];
        if !matches!(node.kind, Kind::Barcode | Kind::View3d | Kind::Camera) {
            return false;
        }
        let r = app.layout().rects.get(idx).copied().unwrap_or_default();
        let s = scale_of(node.attr("size"));
        let cap = if node.text.is_empty() {
            0
        } else {
            metrics().char_h * i32::try_from(s).unwrap_or(2) + 8
        };
        // `view3d` (2026-11-28) rides the same entry point, for the same
        // reason: the Python renderer has no mesh and no rasterizer, and one
        // drawing path keeps both renderers' pictures identical.  The FFI
        // name stays `ui_draw_barcode` (frozen `_gui` surface).
        if node.kind == Kind::View3d {
            draw_view3d_widget(app, idx, r, cap, s);
        } else if node.kind == Kind::Camera {
            draw_camera_widget(app, idx, r, cap, s, false);
        } else {
            draw_barcode_widget(node, &app.display_value(idx), r, cap, s);
        }
        true
    })
    .ok_or(())
}

/// What a renderer needs to draw node `idx`.
pub struct NodeView {
    pub kind: &'static str,
    pub id: String,
    pub text: String,
    pub rect: Rect,
    pub value: String,
    pub focused: bool,
    pub on: bool,
}

pub fn node(h: u32, idx: usize) -> Result<Option<NodeView>, ()> {
    with_engine(h, |e| {
        let app = &e.app;
        let count = app.doc().nodes.len();
        if idx == count && e.med.monitoring {
            // The monitoring footer as a synthetic last node, so the Python
            // renderer draws it too: no document - and no renderer that walks
            // the node list - can drop it (spec §4 widget rules).
            return Some(NodeView {
                kind: "footer",
                id: String::new(),
                text: String::new(),
                rect: e.med.chrome.footer.unwrap_or_default(),
                value: e.med.footer_text(),
                focused: false,
                on: e.med.simulated,
            });
        }
        // The storage-OFF labels (I-1, 2026-11-27) as synthetic nodes after
        // the footer: the Python renderer draws them where the chrome
        // reserved them.  None exist on a healthy device (zero cost).
        let first_label = count + usize::from(e.med.monitoring);
        if idx >= first_label {
            let (t, r) = e.med.chrome.labels.get(idx - first_label)?;
            return Some(NodeView {
                kind: "status",
                id: String::new(),
                text: String::new(),
                rect: *r,
                value: String::from(*t),
                focused: false,
                on: false,
            });
        }
        let n = app.doc().nodes.get(idx)?;
        // The registered USB window's secrets never reach Python (T6 minor,
        // final review 2026-11-16): `display_value` masks only
        // `kind=password`, so `#code` and the `#passphrase` label would
        // come back in clear — same ids as `get`.
        let secret = e.usb.registered && usb_secret_id(&n.id);
        Some(NodeView {
            kind: n.kind.name(),
            id: n.id.clone(),
            // The document's own text (captions) is static, never secret.
            text: n.text.clone(),
            rect: app.layout().rects.get(idx).copied().unwrap_or_default(),
            value: if secret {
                String::new()
            } else {
                e.med
                    .view_value(idx)
                    .unwrap_or_else(|| app.display_value(idx))
            },
            focused: app.focus() == Some(idx),
            on: app.is_on(idx),
        })
    })
    .ok_or(())
}

// ── Native drawing ──────────────────────────────────────────────────────────

fn theme(field: u32) -> u32 {
    if MONITOR_SURFACE.load(core::sync::atomic::Ordering::Relaxed) {
        let role = match field {
            TH_WINDOW_BG => Some(SurfaceRole::WindowBg),
            TH_INPUT_BG => Some(SurfaceRole::InputBg),
            TH_TEXT => Some(SurfaceRole::Text),
            TH_HINT => Some(SurfaceRole::Hint),
            TH_BORDER => Some(SurfaceRole::Border),
            TH_ACCENT => Some(SurfaceRole::Accent),
            _ => None,
        };
        if let Some(r) = role {
            return monitor_surface_color(r);
        }
    }
    crate::kernel::wm::get_theme_color(field)
}

/// True while a monitoring document is being drawn: the desktop theme is
/// ignored and everything sits on black (`monitor_surface_color`).  One
/// foreground GUI draws at a time; `draw` sets it once per frame.
static MONITOR_SURFACE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Perceived brightness 0..255 of an ARGB colour (integer Rec. 601 luma).
fn luma(c: u32) -> u32 {
    let (r, g, b) = ((c >> 16) & 0xFF, (c >> 8) & 0xFF, c & 0xFF);
    (299 * r + 587 * g + 114 * b) / 1000
}

/// Text colour that stays readable on a filled `bg` (accent buttons).
fn on_color(bg: u32) -> u32 {
    if luma(bg) >= 128 {
        0xFF10_1418
    } else {
        0xFFFF_FFFF
    }
}

fn accent_of(token: Option<&str>) -> u32 {
    // The accent tokens were tuned for the dark themes.  On a light client
    // background (the Geist theme) amber and gray text fell under 2:1, so a
    // light background gets the darker variant of each token (design review
    // 2026-11-27; WCAG 1.4.3 needs 4.5:1 for text).
    let light = luma(theme(TH_WINDOW_BG)) >= 160;
    match (token, light) {
        (Some("blue"), false) => 0xFF4C_A0FF,
        (Some("green"), false) => 0xFF4C_AF50,
        (Some("red"), false) => 0xFFEF_5350,
        (Some("amber"), false) => 0xFFFF_B300,
        (Some("gray"), false) => 0xFF9E_9E9E,
        (Some("blue"), true) => 0xFF15_65C0,
        (Some("green"), true) => 0xFF2E_7D32,
        (Some("red"), true) => 0xFFC6_2828,
        (Some("amber"), true) => 0xFF8A_5A00,
        (Some("gray"), true) => 0xFF61_6161,
        _ => theme(TH_ACCENT),
    }
}

/// Left edge of `t` in `r` for the node's `align=` (left when absent).  Text
/// wider than the box starts at the left and is cut by `text`.
fn align_x(node: &Node, r: Rect, t: &str, scale: usize) -> i32 {
    let tw = i32::try_from(crate::kernel::font::ambient_width(t, scale)).unwrap_or(r.w);
    match node.attr("align") {
        // Inset by the bold smear (one source pixel = `scale` px, drawn
        // past the glyph cell): flush right it painted outside the box,
        // where a partial redraw never clears it (QEMU 2026-11-27).
        Some("right") => r.x + (r.w - tw - 2 * i32::try_from(scale).unwrap_or(1)).max(0),
        Some("center") => r.x + ((r.w - tw) / 2).max(0),
        _ => r.x,
    }
}

fn scale_of(size: Option<&str>) -> usize {
    match size {
        Some("s") => 1,
        Some("l") => 3,
        _ => 2,
    }
}

fn u(v: i32) -> usize {
    usize::try_from(v.max(0)).unwrap_or(0)
}

/// `text` for the medical widgets: through `display_safe` first, so a glyph
/// the font lacks (`°`, `µ`, `·`) never paints a notdef box (final review I5).
fn med_text(x: i32, y: i32, s: &str, fg: u32, scale: usize, max_w: i32) {
    text(x, y, &display_safe(s), fg, scale, max_w);
}

/// Draw `s` cut to `max_w` px (the font has no clip rectangle; phase-2
/// review 2026-11-03: long values painted over neighbouring widgets).
fn text(x: i32, y: i32, s: &str, fg: u32, scale: usize, max_w: i32) {
    // Ambient face (font library, 2026-11-28): builtin Edge Neo unless
    // `draw_node` selected a font pack for this node — so the cut below is
    // measured with the widths that are actually drawn.
    let width =
        |t: &str| i32::try_from(crate::kernel::font::ambient_width(t, scale)).unwrap_or(i32::MAX);
    let shown = fit_text(s, max_w, width);
    if !shown.is_empty() {
        crate::kernel::font::draw_ambient(u(x), u(y), shown, fg, None, scale);
    }
}

/// Caption (if any), then the symbol in the rest of the box; an encoder
/// error (value not valid for the format, box too small) is drawn in the
/// box instead of a symbol a scanner would misread.
fn draw_barcode_widget(node: &Node, value: &str, r: Rect, cap: i32, s: usize) {
    use crate::kernel::barcode_draw;
    if cap > 0 {
        text(r.x, r.y + 4, &node.text, theme(TH_HINT), s, r.w);
    }
    if value.is_empty() {
        return;
    }
    let format = node.attr("format").unwrap_or("qr");
    let (bx, by, bw, bh) = (r.x, r.y + cap, r.w, (r.h - cap).max(0));
    // Partly off-screen (scrolled past the top/left): skip rather than let
    // `u()` clamp the origin to 0 and paint a full-size symbol over other
    // widgets (review 2026-11-03).  A cut-off symbol would not scan anyway.
    if bx < 0 || by < 0 {
        return;
    }
    if let Err(e) = barcode_draw::draw(format, value.as_bytes(), u(bx), u(by), u(bw), u(bh)) {
        let msg = alloc::format!("barcode {}: {}", e.code(), e.message());
        text(bx, by + 4, &msg, accent_of(Some("red")), 1, bw);
    }
}

/// Caption (if any), then the model in a bordered box that takes the rest:
/// the border is the accent while the view has focus, so the operator sees
/// where the arrow keys go.  The model takes the node's `accent=` colour.
fn draw_view3d_widget(app: &App, idx: usize, r: Rect, cap: i32, s: usize) {
    let Some(node) = app.doc().nodes.get(idx) else {
        return;
    };
    if cap > 0 {
        text(r.x, r.y + 4, &node.text, theme(TH_HINT), s, r.w);
    }
    let frame = Rect {
        y: r.y + cap,
        h: (r.h - cap).max(0),
        ..r
    };
    // Same rule as the barcode: a box scrolled past the top/left edge is
    // skipped, not clamped to 0 and painted over other widgets.
    if frame.x < 0 || frame.y < 0 || frame.w < 8 || frame.h < 8 {
        return;
    }
    let border = if app.focus() == Some(idx) {
        theme(TH_ACCENT)
    } else {
        theme(TH_BORDER)
    };
    fill(frame, theme(TH_INPUT_BG));
    outline(frame, border);
    let Some((view, mesh)) = app.view3d(idx) else {
        return;
    };
    let (bx, by) = (frame.x + 2, frame.y + 2);
    // The models with a generated surface (colon, bladder) are drawn from
    // a baked atlas in whole rows (2026-12-13); a flat model, a wireframe
    // and a script mesh keep the span path below, pixel for pixel.
    let surface = app.view3d_surface(idx);
    if surface != super::ui_view3d::Surface::Flat && !view.wire {
        if let Some(name) = app.view3d_model_name(idx) {
            if super::view3d_draw::draw(name, view, surface, bx, by, frame.w - 4, frame.h - 4) {
                return;
            }
        }
    }
    super::ui_view3d::render_surface(
        mesh,
        view,
        frame.w - 4,
        frame.h - 4,
        // Blue unless the document names an accent: the theme's own accent
        // is near black on the light theme, where no shading would show.
        accent_of(Some(node.attr("accent").unwrap_or("blue"))),
        surface,
        |y, x0, x1, color| {
            crate::drivers::vga::fill_rect(u(bx + x0), u(by + y), u(x1 - x0), 1, color);
        },
    );
}

/// The open camera is what a `camera src=<src>` node shows.
fn live_source_open(src: &str) -> bool {
    crate::drivers::camera::info().is_some_and(|i| {
        src != "hdmi" || i.backend == crate::drivers::camera::CameraBackend::Rk3588HdmiRx
    })
}

/// `camera src=` nodes (2026-12-18, owner: an overlay over the HDMI input
/// stream from Python / NXUI): once per step, take the open camera's next
/// frame and queue the nodes for redraw when there is new content.  The
/// kernel never OPENS a camera here - the script (`camera.open_hdmi()`) or
/// the operator (`camera hdmi`) does; a window only shows what is open.
///
/// A script that reads frames itself (`cap.read()` in its idle function, to
/// analyse them) is not raced: when the frame count moved since the last
/// draw, that frame is shown and no second one is read, so the boxes the
/// script set belong to the picture under them as closely as its own loop
/// allows.  Returns whether a live picture is being shown.
fn live_camera_step(e: &mut Engine, now_ms: u32) -> bool {
    use crate::drivers::camera;
    if e.live.is_empty() {
        return false;
    }
    let wanted = e.live.iter().any(|&i| {
        e.app
            .doc()
            .nodes
            .get(i)
            .and_then(|n| n.attr("src"))
            .is_some_and(live_source_open)
    });
    if wanted && camera::content_frames() == e.live_seen.1 {
        // `wrapping_sub` < 2^31 = the retry time has come.
        let due = e
            .live_retry_ms
            .is_none_or(|t| now_ms.wrapping_sub(t) < 0x8000_0000);
        // One un-mirrored live picture: the receiver's buffer goes to RGA2.
        let dma = due
            && e.live.len() == 1
            && e.app
                .doc()
                .nodes
                .get(e.live[0])
                .is_some_and(|n| n.attr("mirror") != Some("on"))
            && live_dma::read();
        if dma {
            e.live_retry_ms = None;
            e.app.mark_dirty(e.live[0]);
            return wanted;
        }
        if due {
            e.live_retry_ms = None;
            // HDMI: waits for the source's next frame (at most 250 ms when
            // the signal went away, then the driver's test pattern).
            let got = camera::read_frame_fresh().is_some();
            if !got || camera::last_frame_synthetic() {
                e.live_retry_ms = Some(now_ms.wrapping_add(500));
            }
        }
    }
    let cur = (wanted, camera::content_frames());
    if cur != e.live_seen {
        e.live_seen = cur;
        live_dma::cpu_frame();
        for i in 0..e.live.len() {
            e.app.mark_dirty(e.live[i]);
        }
    }
    wanted
}

/// Rows of one band of a camera picture (scratch = 32 rows, whatever the
/// picture's size).
const CAMERA_BAND_ROWS: usize = 32;

/// Caption (if any), then the picture in a bordered box (2026-11-30).
/// `fit=contain` (default) shows the whole frame centred with its aspect
/// kept; `fit=cover` fills the box and crops; `mirror=on` flips it
/// left-right.  The picture is the latest frame a script pushed, or with
/// `src=` the open camera's own latest frame (2026-12-18); until there is
/// one the box says so.  The script's overlay (`ui_overlay`) is painted
/// into the scaled rows before they are drawn, so picture and drawing
/// reach the screen as one frame.
fn draw_camera_widget(app: &App, idx: usize, r: Rect, cap: i32, s: usize, partial: bool) {
    use super::{ui_frame, ui_overlay};
    use crate::drivers::camera;
    let Some(node) = app.doc().nodes.get(idx) else {
        return;
    };
    // `full=on`: the box is the screen - no caption, no border, black bars.
    let full = super::ui_layout::full_camera(app.doc()) == Some(idx);
    let cap = if full { 0 } else { cap };
    // The caption is drawn with the full frame only: a partial redraw (a
    // new picture) has not cleared under it, and blended glyphs drawn over
    // themselves grow heavier.
    if cap > 0 && !partial {
        text(r.x, r.y + 4, &node.text, theme(TH_HINT), s, r.w);
    }
    let frame = Rect {
        y: r.y + cap,
        h: (r.h - cap).max(0),
        ..r
    };
    // Scrolled past the top/left edge: skipped, not clamped (see view3d).
    if frame.x < 0 || frame.y < 0 || frame.w < 8 || frame.h < 8 {
        return;
    }
    let inner = if full {
        frame
    } else {
        outline(frame, theme(TH_BORDER));
        Rect {
            x: frame.x + 2,
            y: frame.y + 2,
            w: frame.w - 4,
            h: frame.h - 4,
        }
    };
    let placard = |what: &str| {
        fill(inner, theme(TH_INPUT_BG));
        text(
            inner.x + 6,
            inner.y + 6,
            what,
            theme(TH_HINT),
            1,
            inner.w - 12,
        );
    };
    // The pixels: packed RGB888, `fw` to a row.
    let (rgb, fw, fh, synthetic): (&[u8], usize, usize, bool) = match node.attr("src") {
        None => match app.frame(idx) {
            Some(pic) => (pic.rgb(), pic.w, pic.h, false),
            None => return placard("No picture yet"),
        },
        Some(src) => {
            let Some(info) = camera::info().filter(|_| live_source_open(src)) else {
                return placard(if src == "hdmi" {
                    "HDMI input is not open (camera.open_hdmi() or: camera hdmi)"
                } else {
                    "No camera is open (camera.open() or: camera hdmi | camera usb)"
                });
            };
            if node.attr("mirror") != Some("on") {
                if let Some((phys, pitch, w, h)) = live_dma::take() {
                    let pic = Picture {
                        rgb: &[],
                        w,
                        h,
                        synthetic: false,
                        dma: Some((phys, pitch)),
                    };
                    let cover = node.attr("fit") == Some("cover");
                    let bg = if full {
                        0xFF00_0000
                    } else {
                        theme(TH_INPUT_BG)
                    };
                    paint_picture(inner, &pic, cover, false, app.overlay(idx), bg);
                    return;
                }
                if live_dma::keep() {
                    // Nothing new to show: what is on screen stays, and a
                    // direct frame is not replaced by the pixel buffer.
                    if live_dma::direct() {
                        crate::drivers::vga::hold_gui_present();
                    }
                    return;
                }
            }
            if camera::content_frames() == 0 {
                return placard("Waiting for the first picture");
            }
            // A numbered-camera read decoded over the shared buffer: keep
            // what is on screen, the next frame of the open camera redraws.
            if !camera::main_frame_intact() {
                return;
            }
            let n = info.width * info.height * 3;
            match camera::frame_buf().get(..n) {
                Some(px) => (px, info.width, info.height, camera::last_frame_synthetic()),
                None => return placard("No picture yet"),
            }
        }
    };
    let cover = node.attr("fit") == Some("cover");
    let mirror = node.attr("mirror") == Some("on");
    let bg = if full {
        0xFF00_0000
    } else {
        theme(TH_INPUT_BG)
    };
    let pic = Picture {
        rgb,
        w: fw,
        h: fh,
        synthetic,
        dma: None,
    };
    if !paint_picture(inner, &pic, cover, mirror, app.overlay(idx), bg) {
        placard("Not enough memory for the picture");
    }
}

/// What one band of a picture needs: the source frame, the column map, the
/// overlay and where the rows go in the window's pixel buffer (`buf` = its
/// address, `stride` pixels a row; the picture's top-left at (`x`, `y`)).
struct PictureBands<'a> {
    rgb: &'a [u8],
    fw: usize,
    cols: &'a [usize],
    map: &'a super::ui_overlay::Map,
    overlay: Option<&'a super::ui_overlay::Overlay>,
    buf: usize,
    stride: usize,
    x: usize,
    y: usize,
}

/// Band `tile` of the picture: each row scaled from the camera frame
/// straight into its place, then the overlay's shapes over it.
fn picture_band(b: &PictureBands, tile: usize) {
    let (dw, dh) = (b.map.dst_w, b.map.dst_h);
    let y0 = tile * CAMERA_BAND_ROWS;
    let y1 = (y0 + CAMERA_BAND_ROWS).min(dh);
    for y in y0..y1 {
        // SAFETY: `paint_picture` checked that the picture's box lies inside
        // the buffer (`x + dw <= stride`, `y + dh <= rows`); tiles are
        // disjoint row ranges and the buffer outlives the dispatch.
        let row = unsafe {
            core::slice::from_raw_parts_mut((b.buf as *mut u32).add((b.y + y) * b.stride + b.x), dw)
        };
        // No column map = RGA2 put the picture there already.
        if !b.cols.is_empty() {
            super::ui_frame::scale_rows(b.rgb, b.fw, b.map.win, dh, b.cols, y, 1, row);
        }
        if let Some(ov) = b.overlay {
            super::ui_overlay::paint(ov, b.map, y, 1, row);
        }
    }
}

/// One camera picture: packed RGB888, `w` to a row; `synthetic` = the
/// driver's generated pattern, not a camera picture.
struct Picture<'a> {
    rgb: &'a [u8],
    w: usize,
    h: usize,
    synthetic: bool,
    /// The HDMI receiver's own buffer (address, row pitch; packed B,G,R)
    /// for the RGA2 path - then `rgb` is empty.
    dma: Option<(usize, usize)>,
}

/// Where a live picture's time goes, for `camera status` (board
/// 2026-12-19: the picture lagged and nothing said why).  Sums since the
/// last read; microseconds.
pub mod live_stats {
    use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// Frames by route: 0 straight to the screen, 1 RGA2 into the window,
    /// 2 CPU bands.
    static FRAMES: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
    /// Waiting for the receiver's next frame.
    static WAIT_US: AtomicU64 = AtomicU64::new(0);
    /// Scaling, drawing, and (route 0) the flip.
    static DRAW_US: AtomicU64 = AtomicU64::new(0);
    static SINCE_US: AtomicU64 = AtomicU64::new(0);

    pub fn us() -> u64 {
        let f = crate::arch::aarch64::counter_frequency_hz();
        if f == 0 {
            return 0;
        }
        ((u128::from(crate::arch::aarch64::counter_value()) * 1_000_000) / u128::from(f)) as u64
    }

    pub fn waited(us: u64) {
        WAIT_US.fetch_add(us, Relaxed);
    }

    pub fn drew(route: usize, us: u64) {
        FRAMES[route.min(2)].fetch_add(1, Relaxed);
        DRAW_US.fetch_add(us, Relaxed);
    }

    pub struct Snapshot {
        pub frames: [u64; 3],
        pub wait_us: u64,
        pub draw_us: u64,
        /// Time the sums cover.
        pub span_us: u64,
    }

    pub fn take() -> Snapshot {
        let now = us();
        let since = SINCE_US.swap(now, Relaxed);
        Snapshot {
            frames: [
                FRAMES[0].swap(0, Relaxed),
                FRAMES[1].swap(0, Relaxed),
                FRAMES[2].swap(0, Relaxed),
            ],
            wait_us: WAIT_US.swap(0, Relaxed),
            draw_us: DRAW_US.swap(0, Relaxed),
            span_us: now.saturating_sub(since),
        }
    }
}

/// The HDMI path with no CPU pass over the picture (2026-12-18, owner: a
/// live picture with a drawing over it must run at 4K; BOARD-UNVERIFIED).
/// The receiver's buffer is scaled by RGA2 straight into the window's pixel
/// buffer (`vga::blit_bgr888_dma_into_pixels`), the overlay is painted over
/// it there, and the frame's ordinary present shows both.  The CPU path
/// costs a copy + R/B swap of the frame (23 ms at 4K, measured for `camera
/// stream` 2026-12-17) and a scale of 8 million pixels; this one costs
/// neither.  Only at the source's own size, never mirrored, one live
/// picture per window; the first refusal by RGA2 keeps the CPU path for
/// the boot.
mod live_dma {
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

    static PHYS: AtomicUsize = AtomicUsize::new(0);
    static PITCH: AtomicUsize = AtomicUsize::new(0);
    static W: AtomicUsize = AtomicUsize::new(0);
    static H: AtomicUsize = AtomicUsize::new(0);
    /// A slot read this poll and not drawn yet.
    static FRESH: AtomicBool = AtomicBool::new(false);
    /// The picture on screen came from a slot and no CPU frame is newer:
    /// a redraw with no new slot (the script changed the drawing between
    /// two frames) keeps the pixels instead of showing the camera buffer,
    /// which this path never filled.
    static KEEP: AtomicBool = AtomicBool::new(false);
    static REFUSED: AtomicBool = AtomicBool::new(false);
    /// The frame on screen went straight to the screen (`paint_direct`):
    /// the pixel buffer does not hold it.
    static DIRECT: AtomicBool = AtomicBool::new(false);

    pub fn set_direct(on: bool) {
        DIRECT.store(on, Relaxed);
    }

    pub fn direct() -> bool {
        DIRECT.load(Relaxed)
    }

    /// The next HDMI frame as a slot, when this path may be used.
    pub fn read() -> bool {
        use crate::drivers::camera;
        if REFUSED.load(Relaxed) || !camera::hdmi_at_source_size() {
            return false;
        }
        let t0 = super::live_stats::us();
        let slot = camera::read_hdmi_slot();
        super::live_stats::waited(super::live_stats::us().saturating_sub(t0));
        let Some(slot) = slot else {
            return false;
        };
        PHYS.store(slot.phys, Relaxed);
        PITCH.store(slot.pitch, Relaxed);
        W.store(slot.width, Relaxed);
        H.store(slot.height, Relaxed);
        FRESH.store(true, Relaxed);
        KEEP.store(true, Relaxed);
        true
    }

    /// The slot of this poll, once: (address, pitch, width, height).
    pub fn take() -> Option<(usize, usize, usize, usize)> {
        FRESH.swap(false, Relaxed).then(|| {
            (
                PHYS.load(Relaxed),
                PITCH.load(Relaxed),
                W.load(Relaxed),
                H.load(Relaxed),
            )
        })
    }

    pub fn keep() -> bool {
        KEEP.load(Relaxed)
    }

    /// A CPU frame is the newest picture now.
    pub fn cpu_frame() {
        FRESH.store(false, Relaxed);
        KEEP.store(false, Relaxed);
        DIRECT.store(false, Relaxed);
    }

    pub fn refused() -> bool {
        REFUSED.load(Relaxed)
    }

    pub fn refuse() {
        REFUSED.store(true, Relaxed);
        cpu_frame();
    }
}

/// The picture fitted into `inner` (bars in `bg`), the overlay's shapes
/// painted into its rows, its words over them.  One painter for the NXUI
/// `camera` widget and the `gui` toolkit's `LiveView` (`draw_live_camera`), so both
/// show the same pixels.  `false` = no memory for the one band of scratch.
fn paint_picture(
    inner: Rect,
    pic: &Picture,
    cover: bool,
    mirror: bool,
    overlay: Option<&super::ui_overlay::Overlay>,
    bg: u32,
) -> bool {
    let t0 = live_stats::us();
    let was_refused = live_dma::refused();
    let ok = paint_picture_inner(inner, pic, cover, mirror, overlay, bg);
    let route = if pic.dma.is_none() || was_refused != live_dma::refused() {
        2
    } else if live_dma::direct() {
        0
    } else {
        1
    };
    live_stats::drew(route, live_stats::us().saturating_sub(t0));
    ok
}

fn paint_picture_inner(
    inner: Rect,
    pic: &Picture,
    cover: bool,
    mirror: bool,
    overlay: Option<&super::ui_overlay::Overlay>,
    bg: u32,
) -> bool {
    use super::{ui_frame, ui_overlay};
    let (rgb, fw, fh, synthetic) = (pic.rgb, pic.w, pic.h, pic.synthetic);
    let Some(f) = ui_frame::fit(fw, fh, u(inner.w), u(inner.h), cover) else {
        return true;
    };
    // The whole screen, HDMI at its own size: straight to the screen.
    if let Some((phys, pitch)) = pic.dma {
        if paint_direct(inner, pic, (phys, pitch), f, cover, overlay) {
            live_dma::set_direct(true);
            return true;
        }
        live_dma::set_direct(false);
    }
    // Every other route paints the drawing into the picture itself.
    layer_off();
    let (dw, dh) = (f.dst_w, f.dst_h);
    let (px0, py0) = (u(inner.x) + f.off_x, u(inner.y) + f.off_y);
    // Only the bars beside the picture are filled: a fill of the whole box
    // under a 30 or 60 fps picture would flash between the two.
    let (off_x, off_y) = (
        i32::try_from(f.off_x).unwrap_or(0),
        i32::try_from(f.off_y).unwrap_or(0),
    );
    let (dw_i, dh_i) = (
        i32::try_from(dw).unwrap_or(0),
        i32::try_from(dh).unwrap_or(0),
    );
    fill(Rect { h: off_y, ..inner }, bg);
    fill(
        Rect {
            y: inner.y + off_y + dh_i,
            h: inner.h - off_y - dh_i,
            ..inner
        },
        bg,
    );
    fill(
        Rect {
            y: inner.y + off_y,
            w: off_x,
            h: dh_i,
            ..inner
        },
        bg,
    );
    fill(
        Rect {
            x: inner.x + off_x + dw_i,
            y: inner.y + off_y,
            w: inner.w - off_x - dw_i,
            h: dh_i,
        },
        bg,
    );
    let mut win = ui_frame::window(fw, fh, f, cover);
    if pic.dma.is_some() {
        // RGA2 reads 24-bit rows from a word-aligned address.
        win.0 &= !3;
    }
    let map = ui_overlay::Map {
        frame_w: fw,
        frame_h: fh,
        win,
        dst_w: dw,
        dst_h: dh,
        mirror,
    };
    let mut by_rga2 = false;
    if let Some((phys, pitch)) = pic.dma {
        let r = super::img_ops::FitRect {
            sx: win.0,
            sy: win.1,
            sw: win.2,
            sh: win.3,
            x: px0,
            y: py0,
            w: dw,
            h: dh,
        };
        if !crate::drivers::vga::blit_bgr888_dma_into_pixels(phys, pitch, &r) {
            // RGA2 does not take this: the CPU path from the next frame on
            // (this one is skipped - the camera buffer was not filled).
            live_dma::refuse();
            return true;
        }
        by_rga2 = true;
        // The drawing over RGA2's pixels, row by row in place.
        if let Some(ov) = overlay {
            crate::drivers::vga::shade_rows(py0, dh, |buf, mode_w, mode_h| {
                if px0 + dw > mode_w || py0 + dh > mode_h {
                    return false;
                }
                let b = PictureBands {
                    rgb: &[],
                    fw,
                    cols: &[],
                    map: &map,
                    overlay: Some(ov),
                    buf,
                    stride: mode_w,
                    x: px0,
                    y: py0,
                };
                for t in 0..dh.div_ceil(CAMERA_BAND_ROWS) {
                    picture_band(&b, t);
                }
                true
            });
        }
    }
    if !by_rga2 {
        // A failed reservation draws nothing (never an aborting allocation for
        // a picture).
        let mut cols: Vec<usize> = Vec::new();
        if cols.try_reserve_exact(dw).is_err() {
            return false;
        }
        ui_frame::col_map(win, dw, mirror, &mut cols);
        // Into the window's own pixel buffer, like every fill and glyph of this
        // frame, so picture, drawing and words are presented together.  Board
        // 2026-12-18: `draw_argb_buffer` writes the scanned buffer directly on
        // the RK3588 path, and the frame's flush then copied the pixel buffer
        // (the box's background) over it - the picture flickered against the
        // background at the frame rate.
        //
        // Rows are scaled and painted in place, as 32-row bands on the
        // `llm_workers` pool (owner 2026-12-18: a 4K picture is 8 million
        // pixels a frame for one core otherwise); the pool refuses while an
        // inference holds it, and the bands then run here one after another.
        // Any split gives the same pixels (`ui_frame::scale_rows`,
        // `ui_overlay::paint`).
        let wrote = crate::drivers::vga::shade_rows(py0, dh, |buf, mode_w, mode_h| {
            if px0 + dw > mode_w || py0 + dh > mode_h {
                return false;
            }
            let b = PictureBands {
                rgb,
                fw,
                cols: &cols,
                map: &map,
                overlay,
                buf,
                stride: mode_w,
                x: px0,
                y: py0,
            };
            let tiles = dh.div_ceil(CAMERA_BAND_ROWS);
            if crate::kernel::llm_workers::parallel_for_each(tiles, 1, 2, &b, picture_band).is_err()
            {
                for t in 0..tiles {
                    picture_band(&b, t);
                }
            }
            true
        });
        if !wrote {
            // A box that reaches past the screen: one clipped band at a time.
            let band_rows = CAMERA_BAND_ROWS.min(dh);
            let mut band: Vec<u32> = Vec::new();
            if band.try_reserve_exact(band_rows * dw).is_err() {
                return false;
            }
            band.resize(band_rows * dw, 0xFF00_0000);
            let mut y = 0;
            while y < dh {
                let rows = band_rows.min(dh - y);
                let part = &mut band[..rows * dw];
                ui_frame::scale_rows(rgb, fw, win, dh, &cols, y, rows, part);
                if let Some(ov) = overlay {
                    ui_overlay::paint(ov, &map, y, rows, part);
                }
                crate::drivers::vga::write_rows(px0, py0 + y, dw, part);
                y += rows;
            }
        }
    }
    // Words: glyphs over the finished rows, a dark copy one step down-right
    // first so they read on any picture.  Cut at the picture's right edge;
    // a line that starts near the bottom edge is moved up to fit (a small
    // widget must not lose its caption); a start outside the picture is
    // not drawn.
    let label = |x: i64, y: i64, words: &str, color: u32, size: usize| {
        let line_h = i64::from(metrics().char_h) * size as i64 + size as i64;
        if x < 0 || y < 0 || x >= dw as i64 || y >= dh as i64 || line_h > dh as i64 {
            return;
        }
        let y = y.min(dh as i64 - line_h);
        let (sx, sy) = (
            i32::try_from(px0 as i64 + x).unwrap_or(0),
            i32::try_from(py0 as i64 + y).unwrap_or(0),
        );
        let room = i32::try_from(dw as i64 - x).unwrap_or(0);
        let d = i32::try_from(size).unwrap_or(1);
        text(sx + d, sy + d, words, 0xFF00_0000, size, room - d);
        text(sx, sy, words, color, size, room - d);
    };
    if let Some(ov) = overlay {
        for sh in &ov.shapes {
            if let ui_overlay::Shape::Text {
                x,
                y,
                color,
                size,
                text: words,
            } = sh
            {
                let (px, py) = map.point(*x, *y);
                label(px, py, words, *color, usize::from(*size));
            }
        }
    }
    if synthetic {
        // The driver's generated pattern, not a camera picture: say so.
        label(8, 8, "NO SIGNAL - test pattern", 0xFFFF_5757, 2);
    }
    true
}

/// Background the words of a direct frame are rasterised on; never copied
/// to the screen.  Not black: the words' shadow is.
const WORD_KEY: u32 = 0xFF01_0101;

/// The words of `overlay`, each rasterised into its own small box of the
/// window's pixel buffer on [`WORD_KEY`]; the boxes as (x, y, w, h) on the
/// screen.  The caller copies every pixel that is not the key.
/// Where a text shape is drawn: screen x, y, the box's width and height,
/// the shadow offset and the room to the picture's right edge.  `None` =
/// not a text, or outside the picture.
fn word_geom(
    sh: &super::ui_overlay::Shape,
    map: &super::ui_overlay::Map,
    at: (usize, usize, usize, usize),
) -> Option<(i32, i32, i32, i32, i32, i32)> {
    let super::ui_overlay::Shape::Text {
        x,
        y,
        size,
        text: words,
        ..
    } = sh
    else {
        return None;
    };
    let (px0, py0, dw, dh) = at;
    let size = usize::from(*size);
    let (tx, ty) = map.point(*x, *y);
    let line_h = i64::from(metrics().char_h) * size as i64 + size as i64;
    if tx < 0 || ty < 0 || tx >= dw as i64 || ty >= dh as i64 || line_h > dh as i64 {
        return None;
    }
    let ty = ty.min(dh as i64 - line_h);
    let d = i32::try_from(size).unwrap_or(1);
    let (sx, sy) = (
        i32::try_from(px0 as i64 + tx).unwrap_or(0),
        i32::try_from(py0 as i64 + ty).unwrap_or(0),
    );
    let room = i32::try_from(dw as i64 - tx).unwrap_or(0);
    let tw = i32::try_from(crate::kernel::font::ambient_width(words, size))
        .unwrap_or(i32::MAX)
        .saturating_add(d + 2)
        .min(room);
    let bh = i32::try_from(line_h)
        .unwrap_or(0)
        .saturating_add(d + 2)
        .min(i32::try_from(py0 + dh).unwrap_or(0) - sy);
    if tw <= 0 || bh <= 0 {
        return None;
    }
    Some((sx, sy, tw, bh, d, room))
}

fn raster_words(
    overlay: Option<&super::ui_overlay::Overlay>,
    map: &super::ui_overlay::Map,
    at: (usize, usize, usize, usize),
) -> Vec<(usize, usize, usize, usize)> {
    use super::ui_overlay;
    const KEY: u32 = WORD_KEY;
    let mut boxes: Vec<(usize, usize, usize, usize)> = Vec::new();
    for sh in overlay.map_or(&[][..], |ov| &ov.shapes[..]) {
        let ui_overlay::Shape::Text {
            color,
            size,
            text: words,
            ..
        } = sh
        else {
            continue;
        };
        let size = usize::from(*size);
        let Some((sx, sy, tw, bh, d, room)) = word_geom(sh, map, at) else {
            continue;
        };
        if boxes.try_reserve(1).is_err() {
            continue;
        }
        fill(
            Rect {
                x: sx,
                y: sy,
                w: tw,
                h: bh,
            },
            KEY,
        );
        text(sx + d, sy + d, words, 0xFF00_0000, size, room - d);
        text(sx, sy, words, *color, size, room - d);
        boxes.push((u(sx), u(sy), u(tw), u(bh)));
    }
    boxes
}

/// What the Python VM hook needs to show the next frame of a whole-screen
/// direct picture by itself (`live_hook_frame`).
struct LiveKeep {
    inner: Rect,
    overlay: Option<super::ui_overlay::Overlay>,
    cover: bool,
    /// Counter value after which the hook stops (the app did not come back
    /// to `_gui.live_run`: something else is on screen now).
    until: u64,
}

static LIVE_KEEP: spin::Mutex<Option<LiveKeep>> = spin::Mutex::new(None);
static LIVE_KEEP_ON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// `_gui.live_run` is about to return to the app's script with a
/// whole-screen direct picture on screen: keep that picture moving from
/// the VM hook for up to 150 ms (2026-12-20, owner: the picture still
/// lagged behind `camera stream` - every 100 ms it stood still while the
/// app's timer callback, the GUI step and the call back into the kernel
/// ran, and a gap longer than one source frame loses two).
pub fn live_keep(inner: Rect, overlay: Option<&super::ui_overlay::Overlay>, cover: bool) {
    let f = crate::arch::aarch64::counter_frequency_hz();
    let until = crate::arch::aarch64::counter_value().wrapping_add(f * 150 / 1000);
    let mut g = LIVE_KEEP.lock();
    drop_live_keep(&mut g);
    *g = Some(LiveKeep {
        inner,
        overlay: overlay.cloned(),
        cover,
        until,
    });
    drop(g);
    LIVE_KEEP_ON.store(true, core::sync::atomic::Ordering::Release);
}

/// The script's time is over (`_gui.live_run` runs again) or the picture
/// is gone.
pub fn live_keep_off() {
    if LIVE_KEEP_ON.swap(false, core::sync::atomic::Ordering::AcqRel) {
        forget_live_keep();
    }
}

fn forget_live_keep() {
    drop_live_keep(&mut LIVE_KEEP.lock());
}

/// The one way a kept picture ends: the words of its drawing (one can be a
/// patient's name) are overwritten, also when the VM hook gives up or the
/// next picture takes its place (2026-12-24).
fn drop_live_keep(keep: &mut Option<LiveKeep>) {
    LIVE_KEEP_ON.store(false, core::sync::atomic::Ordering::Release);
    if let Some(mut o) = keep.take().and_then(|k| k.overlay) {
        o.forget();
    }
}

/// Python VM hook: one status read of the HDMI stream and, when it hands a
/// frame out, that frame on screen by the direct route - read, RGA2 blit,
/// flip, the path of `camera stream`.  Never waits for a frame, never
/// touches the window's pixel buffer or the script's state, and draws
/// nothing when the direct route refuses (the hook then stops).  One
/// atomic load when no picture is kept.
pub fn live_hook_frame() {
    use crate::drivers::camera;
    use core::sync::atomic::Ordering;
    if !LIVE_KEEP_ON.load(Ordering::Acquire) {
        return;
    }
    let Some(mut g) = LIVE_KEEP.try_lock() else {
        return;
    };
    let Some(k) = g.as_ref() else {
        return;
    };
    let stop = crate::arch::aarch64::counter_value() > k.until || !live_dma::direct();
    if stop {
        drop_live_keep(&mut g);
        return;
    }
    let Some(slot) = camera::read_hdmi_slot_nowait() else {
        return;
    };
    let t0 = live_stats::us();
    let pic = Picture {
        rgb: &[],
        w: slot.width,
        h: slot.height,
        synthetic: false,
        dma: Some((slot.phys, slot.pitch)),
    };
    let shown = super::ui_frame::fit(slot.width, slot.height, u(k.inner.w), u(k.inner.h), k.cover)
        .is_some_and(|f| {
            paint_direct(
                k.inner,
                &pic,
                (slot.phys, slot.pitch),
                f,
                k.cover,
                k.overlay.as_ref(),
            )
        });
    if shown {
        live_stats::drew(0, live_stats::us().saturating_sub(t0));
    } else {
        drop_live_keep(&mut g);
    }
}

/// The toolkit's live widget is gone: the screen is the GUI's again.
pub fn live_camera_closed() {
    live_keep_off();
    crate::drivers::vga::release_gui_present();
    layer_off();
}

/// What [`layer_route`] did with the drawing.
enum LayerRoute {
    /// It is on the overlay plane, current.
    Shown,
    /// No plane on this display (or no memory): the caller paints it.
    No,
}

/// The drawing on the overlay plane, as last painted.
struct LayerState {
    shown: Option<(super::ui_overlay::Overlay, [usize; 8])>,
    /// What each of the plane's two buffers holds: (x0, x1, y0, y1).
    boxes: [Vec<(usize, usize, usize, usize)>; 2],
    /// The buffer's content is not known to `boxes` (never painted, or the
    /// plane was given up since): cleared whole before its next painting.
    /// Board 2026-12-19: `layer_off` forgot the boxes while the buffers
    /// kept the old drawing, and the next start of the app showed it.
    wipe: [bool; 2],
    /// A drawing a worker core is painting into the hidden buffer
    /// (`layer_job_entry`).  Its content is the worker's until
    /// `bg_job::poll_done_on(SLOT_OVERLAY)`.
    job: Option<alloc::boxed::Box<LayerJob>>,
    /// The plane went off while `job` ran: its result is thrown away.
    job_dead: bool,
    /// A painted buffer waiting to be put on screen right after the
    /// picture's own flip (`layer_commit`).
    to_show: Option<usize>,
    /// Counter value when a buffer was last put on screen.  The display
    /// takes the new address only at its next frame boundary, so until
    /// then the OTHER buffer - the one a new drawing would be painted
    /// into - is still being scanned.
    shown_at: u64,
}

/// One drawing for the worker: everything by value or by address, nothing
/// of the engine's state.
struct LayerJob {
    buf: usize,
    idx: usize,
    stride: usize,
    rows: usize,
    wipe: bool,
    dirty: Vec<(usize, usize, usize, usize)>,
    overlay: super::ui_overlay::Overlay,
    map: super::ui_overlay::Map,
    at: (usize, usize, usize, usize),
    key: [usize; 8],
    /// The drawing's texts, already rasterised (core 0, `WORD_CACHE`).
    words: Vec<PlacedWord>,
    /// Result: the boxes painted.
    now: Vec<(usize, usize, usize, usize)>,
}

static LAYER: spin::Mutex<LayerState> = spin::Mutex::new(LayerState {
    shown: None,
    boxes: [Vec::new(), Vec::new()],
    wipe: [true, true],
    job: None,
    job_dead: false,
    to_show: None,
    shown_at: 0,
});

/// The plane refused a drawing for this picture (`paint_direct`): the
/// painted route is used until the plane is given up (`layer_off`).
static LAYER_REFUSED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The plane is not used (any more): off, and painted afresh next time.
fn layer_off() {
    LAYER_REFUSED.store(false, core::sync::atomic::Ordering::Relaxed);
    let mut st = LAYER.lock();
    if let Some((mut o, _)) = st.shown.take() {
        o.forget();
    }
    st.boxes = [Vec::new(), Vec::new()];
    st.wipe = [true, true];
    st.to_show = None;
    if st.job.is_some() {
        st.job_dead = true;
    }
    drop(st);
    crate::drivers::vga::overlay_layer_off();
}

/// Erase what `buf` still holds (`dirty`, or all of it for `wipe`), paint
/// the shapes of `overlay` and clean the cache of every pixel touched (the
/// display reads the buffer by DMA).  The boxes painted.  No words.  Pure
/// pixel work on a buffer nobody else touches: runs on core 0 or a worker.
#[allow(clippy::too_many_arguments)]
fn layer_pixels(
    buf: usize,
    stride: usize,
    rows: usize,
    wipe: bool,
    dirty: &[(usize, usize, usize, usize)],
    overlay: &super::ui_overlay::Overlay,
    map: &super::ui_overlay::Map,
    at: (usize, usize, usize, usize),
) -> Vec<(usize, usize, usize, usize)> {
    use super::ui_overlay;
    let (px0, py0, dw, dh) = at;
    if wipe {
        // SAFETY: the plane's buffer holds `rows` rows of `stride` ARGB
        // pixels (`overlay_layer_hidden`) and is not the one on screen.
        unsafe {
            core::slice::from_raw_parts_mut(buf as *mut u32, stride * rows).fill(0);
        }
        crate::arch::aarch64::flush_data_cache_range(buf, buf + stride * rows * 4);
    } else {
        for &(x0, x1, y0, y1) in dirty {
            for y in y0..y1.min(rows) {
                if x0 < x1 && x1 <= stride {
                    // SAFETY: as above; the box is inside the buffer
                    // (checked here).
                    unsafe {
                        core::slice::from_raw_parts_mut(
                            (buf as *mut u32).add(y * stride + x0),
                            x1 - x0,
                        )
                        .fill(0);
                    }
                }
            }
        }
    }
    let mut now: Vec<(usize, usize, usize, usize)> = Vec::new();
    if px0 + dw <= stride && py0 + dh <= rows {
        // Every row once: a second pass would tint a tinted row again.
        if let Some((a, b)) = ui_overlay::rows(overlay, map) {
            for y in a..b.min(dh) {
                // SAFETY: as above; the picture's box is inside the buffer
                // (checked just above).
                let row = unsafe {
                    core::slice::from_raw_parts_mut(
                        (buf as *mut u32).add((py0 + y) * stride + px0),
                        dw,
                    )
                };
                ui_overlay::paint_layer(overlay, map, y, 1, row);
            }
        }
        ui_overlay::boxes(overlay, map, &mut now);
        for d in &mut now {
            *d = (px0 + d.0, px0 + d.1, py0 + d.2, py0 + d.3);
        }
    }
    let erased: &[(usize, usize, usize, usize)] = if wipe { &[] } else { dirty };
    for &(x0, x1, y0, y1) in erased.iter().chain(now.iter()) {
        let x1 = x1.min(stride);
        for y in y0..y1.min(rows) {
            if x0 < x1 {
                let row = buf + y * stride * 4;
                crate::arch::aarch64::flush_data_cache_range(row + x0 * 4, row + x1 * 4);
            }
        }
    }
    now
}

/// One rasterised text of a drawing: `w` x `h` ARGB pixels, 0 = nothing
/// there (the tinted area or the picture shows through).
struct WordBmp {
    w: usize,
    h: usize,
    px: Vec<u32>,
}

/// A text placed in the layer: screen x, y and its pixels.
type PlacedWord = (usize, usize, alloc::sync::Arc<WordBmp>);

/// Rasterised texts kept between drawings (2026-12-19, owner: an overlay
/// update must cost the stream nothing).  The font draws only into the
/// window's pixel buffer on core 0; a label that was drawn once ("class 1
/// 94%", the strip's fixed words) is not drawn again - the painter's core
/// copies its pixels.  Key: the words, colour, size and the clipped box.
struct WordCache {
    items: Vec<(
        (alloc::string::String, u32, u8, usize, usize),
        alloc::sync::Arc<WordBmp>,
    )>,
}

const WORD_CACHE_MAX: usize = 96;

static WORD_CACHE: spin::Mutex<WordCache> = spin::Mutex::new(WordCache { items: Vec::new() });

/// The texts of `overlay` as placed bitmaps: from the cache, or rasterised
/// now in the window's pixel buffer and kept.  Core 0 only (font, `vga`).
fn layer_word_bitmaps(
    overlay: &super::ui_overlay::Overlay,
    map: &super::ui_overlay::Map,
    at: (usize, usize, usize, usize),
) -> Vec<PlacedWord> {
    use super::ui_overlay::{Overlay, Shape};
    use crate::drivers::vga;
    let mut out: Vec<PlacedWord> = Vec::new();
    let mut cache = WORD_CACHE.lock();
    for sh in &overlay.shapes {
        let Shape::Text {
            color, size, text, ..
        } = sh
        else {
            continue;
        };
        let Some((sx, sy, tw, bh, _, _)) = word_geom(sh, map, at) else {
            continue;
        };
        let (bx, by, bw, bhh) = (u(sx), u(sy), u(tw), u(bh));
        let hit = cache.items.iter().position(|(k, _)| {
            k.0 == *text && k.1 == *color && k.2 == *size && k.3 == bw && k.4 == bhh
        });
        if let Some(i) = hit {
            // Most recently used at the end.
            let e = cache.items.remove(i);
            out.push((bx, by, e.1.clone()));
            cache.items.push(e);
            continue;
        }
        // Not seen before: draw this one text on its key colour and take
        // the pixels.
        let one = Overlay {
            shapes: alloc::vec![sh.clone()],
        };
        if raster_words(Some(&one), map, at).is_empty() {
            continue;
        }
        let mut px: Vec<u32> = Vec::new();
        if px.try_reserve_exact(bw * bhh).is_err() {
            continue;
        }
        // Read only: `false` = nothing written, nothing flushed.
        vga::shade_rows(by, bhh, |pixels, mode_w, mode_h| {
            if bx + bw <= mode_w && by + bhh <= mode_h {
                for y in by..by + bhh {
                    // SAFETY: the pixel buffer holds `mode_h` rows of
                    // `mode_w` pixels (`shade_rows`); the box is inside.
                    let row = unsafe {
                        core::slice::from_raw_parts((pixels as *const u32).add(y * mode_w + bx), bw)
                    };
                    px.extend(
                        row.iter()
                            .map(|&p| if p == WORD_KEY { 0 } else { p | 0xFF00_0000 }),
                    );
                }
            }
            false
        });
        if px.len() != bw * bhh {
            continue;
        }
        let bmp = alloc::sync::Arc::new(WordBmp { w: bw, h: bhh, px });
        if cache.items.len() >= WORD_CACHE_MAX {
            cache.items.remove(0);
        }
        cache
            .items
            .push(((text.clone(), *color, *size, bw, bhh), bmp.clone()));
        out.push((bx, by, bmp));
    }
    out
}

/// Copy placed texts into the layer buffer and clean the cache of their
/// rows; their boxes are added to `now`.  Pure pixel work: any core.
fn layer_blit_words(
    buf: usize,
    stride: usize,
    rows: usize,
    words: &[PlacedWord],
    now: &mut Vec<(usize, usize, usize, usize)>,
) {
    for (bx, by, bmp) in words {
        let (bx, by) = (*bx, *by);
        if bx + bmp.w > stride || by + bmp.h > rows {
            continue;
        }
        for y in 0..bmp.h {
            // SAFETY: the layer holds `rows` rows of `stride` ARGB pixels
            // and is not on screen; the box is inside it (checked above).
            let to = unsafe {
                core::slice::from_raw_parts_mut(
                    (buf as *mut u32).add((by + y) * stride + bx),
                    bmp.w,
                )
            };
            for (d, s) in to.iter_mut().zip(&bmp.px[y * bmp.w..(y + 1) * bmp.w]) {
                if *s != 0 {
                    *d = *s;
                }
            }
            let row = buf + (by + y) * stride * 4;
            crate::arch::aarch64::flush_data_cache_range(row + bx * 4, row + (bx + bmp.w) * 4);
        }
        now.push((bx, bx + bmp.w, by, by + bmp.h));
    }
}

/// Worker entry (`bg_job`, `SLOT_OVERLAY`).
///
/// # Safety
/// `ctx` is the `LayerJob` boxed in `LAYER.job`, which core 0 leaves alone
/// until `poll_done_on`; its `buf` is the HIDDEN overlay buffer, which
/// nothing scans or writes while the job is in flight (`layer_route` asks
/// for no buffer and shows none then).
unsafe fn layer_job_entry(ctx: *mut ()) {
    // SAFETY: see above.
    let j = unsafe { &mut *(ctx as *mut LayerJob) };
    j.now = layer_pixels(
        j.buf, j.stride, j.rows, j.wipe, &j.dirty, &j.overlay, &j.map, j.at,
    );
    layer_blit_words(j.buf, j.stride, j.rows, &j.words, &mut j.now);
    // The bitmaps are shared with the cache; let go of them here.
    j.words = Vec::new();
}

/// Put a buffer `layer_route` finished on screen.  Called right AFTER the
/// picture's own flip was committed, so both latch at the same frame
/// boundary and the picture's next latch wait is not lengthened by the
/// drawing's (they share one pending bit).
fn layer_commit() {
    let mut st = LAYER.lock();
    if let Some(idx) = st.to_show.take() {
        if !crate::drivers::vga::overlay_layer_show(idx) {
            st.shown = None;
        }
        st.shown_at = crate::arch::aarch64::counter_value();
    }
}

/// Hardware route for the drawing over a whole-screen direct picture
/// (2026-12-19, owner: "use hardware acceleration for overlay"; the painted
/// route lagged behind `camera stream` on the board).  The shapes and words
/// go into a transparent ARGB buffer that a display plane blends over the
/// picture (`vop2_rk3588::OwnPlane::Overlay`).  The buffer is painted only
/// when the drawing CHANGES - a script's ten updates a second, not the
/// picture's sixty frames - into the hidden one of two buffers, then
/// flipped.  A frame costs the drawing nothing.  BOARD-UNVERIFIED.
fn layer_route(
    overlay: Option<&super::ui_overlay::Overlay>,
    map: &super::ui_overlay::Map,
    at: (usize, usize, usize, usize),
    mode: (usize, usize),
) -> LayerRoute {
    use super::bg_job;
    use crate::drivers::vga;
    if !vga::overlay_layer_available() {
        return LayerRoute::No;
    }
    let (px0, py0, dw, dh) = at;
    let key = [px0, py0, dw, dh, map.win.0, map.win.1, map.win.2, map.win.3];
    let mut st = LAYER.lock();
    // A drawing on a worker core: the picture never waits for it.  Until
    // it ends the last drawing stays on screen and no buffer is asked for
    // (the hidden one is the worker's).
    if st.job.is_some() {
        if !bg_job::poll_done_on(bg_job::SLOT_OVERLAY) {
            return LayerRoute::Shown;
        }
        let Some(mut job) = st.job.take() else {
            return LayerRoute::Shown;
        };
        let dead = core::mem::take(&mut st.job_dead);
        if dead || job.key != key || job.stride != mode.0 || job.rows != mode.1 {
            // Painted for a plane or a geometry that is gone.
            st.wipe[job.idx] = true;
        } else {
            let now = core::mem::take(&mut job.now);
            st.boxes[job.idx] = now;
            st.shown = Some((core::mem::take(&mut job.overlay), key));
            st.to_show = Some(job.idx);
            // Shown after this frame's flip; the next drawing starts at
            // the next frame (the hidden buffer changes with the show).
            return LayerRoute::Shown;
        }
    }
    if st.to_show.is_some() {
        return LayerRoute::Shown;
    }
    // Nothing to draw: no plane (and no 66 MiB of buffers for one).
    let Some(ov) = overlay.filter(|ov| !ov.shapes.is_empty()) else {
        st.shown = None;
        drop(st);
        vga::overlay_layer_off();
        return LayerRoute::Shown;
    };
    let current =
        vga::overlay_layer_on() && st.shown.as_ref().is_some_and(|(o, k)| *k == key && o == ov);
    if current {
        return LayerRoute::Shown;
    }
    // The buffer that would be painted now was on screen until the last
    // show, and the display leaves it only at its next frame boundary:
    // erasing and painting it earlier is seen (board 2026-12-19: lines of
    // the drawing vanished for a moment where the tinted areas are).  Two
    // display periods after the show it is certainly free; the old drawing
    // stays until then.
    if vga::overlay_layer_on() {
        let hz = u64::from(vga::display_refresh_hz().max(24));
        let wait = crate::arch::aarch64::counter_frequency_hz() * 2 / hz;
        if crate::arch::aarch64::counter_value().wrapping_sub(st.shown_at) < wait {
            return LayerRoute::Shown;
        }
    }
    let Some((buf, idx)) = vga::overlay_layer_hidden(mode.0, mode.1) else {
        st.shown = None;
        return LayerRoute::No;
    };
    let (stride, rows) = mode;
    let wipe = core::mem::take(&mut st.wipe[idx]);
    let dirty = core::mem::take(&mut st.boxes[idx]);
    // The painter's own core when there is one (2026-12-19, owner: the
    // drawing gets dedicated resources and the stream is not touched; a
    // repaint on this core stood between two frames of the picture, ten
    // times a second).  The first drawing is painted here, so a picture
    // never starts without it.
    if bg_job::available() && vga::overlay_layer_on() {
        let mut job = alloc::boxed::Box::new(LayerJob {
            buf,
            idx,
            stride,
            rows,
            wipe,
            dirty,
            overlay: ov.clone(),
            map: *map,
            at,
            key,
            words: layer_word_bitmaps(ov, map, at),
            now: Vec::new(),
        });
        let ctx = core::ptr::addr_of_mut!(*job).cast::<()>();
        // SAFETY: the job is boxed (stable address) and kept in `LAYER`
        // until `poll_done_on`; core 0 does not touch it or its buffer
        // meanwhile (the branch at the top of this function).
        if unsafe { bg_job::post_on(bg_job::SLOT_OVERLAY, layer_job_entry, ctx) } {
            st.job = Some(job);
            st.job_dead = false;
            return LayerRoute::Shown;
        }
        // Not posted: paint here with what the job was given.
        let j = *job;
        let mut now = layer_pixels(buf, stride, rows, j.wipe, &j.dirty, ov, map, at);
        layer_blit_words(buf, stride, rows, &j.words, &mut now);
        return layer_show_now(&mut st, idx, now, ov, key);
    }
    let mut now = layer_pixels(buf, stride, rows, wipe, &dirty, ov, map, at);
    let words = layer_word_bitmaps(ov, map, at);
    layer_blit_words(buf, stride, rows, &words, &mut now);
    layer_show_now(&mut st, idx, now, ov, key)
}

fn layer_show_now(
    st: &mut LayerState,
    idx: usize,
    now: Vec<(usize, usize, usize, usize)>,
    ov: &super::ui_overlay::Overlay,
    key: [usize; 8],
) -> LayerRoute {
    if !crate::drivers::vga::overlay_layer_show(idx) {
        st.shown = None;
        return LayerRoute::No;
    }
    st.shown_at = crate::arch::aarch64::counter_value();
    st.boxes[idx] = now;
    st.shown = Some((ov.clone(), key));
    LayerRoute::Shown
}

/// A whole-screen HDMI picture with a drawing over it, with no copy of the
/// frame for the drawing (2026-12-18, owner: "overlay should have
/// transparent background and should not copy the frame"; BOARD-UNVERIFIED).
/// The frame takes the path of `camera stream`: RGA2 scales the receiver's
/// buffer once into the HIDDEN flip buffer.  The drawing is then painted
/// there - only the pixels of its shapes, everything else stays the
/// picture - and the flip shows both.  The window's pixel buffer is not
/// presented for this frame (`vga::hold_gui_present`); it serves only as
/// the place the words are rasterised, on a key colour, before their
/// pixels are copied over the picture.  False = not the whole screen, no
/// live flip chain or RGA2 refused: the caller takes the next route.
fn paint_direct(
    inner: Rect,
    pic: &Picture,
    src: (usize, usize),
    f: super::ui_frame::Fit,
    cover: bool,
    overlay: Option<&super::ui_overlay::Overlay>,
) -> bool {
    use super::{ui_frame, ui_overlay};
    use crate::drivers::vga;
    const KEY: u32 = WORD_KEY;
    let (mw, mh) = vga::mode_dims();
    if (inner.x, inner.y) != (0, 0) || u(inner.w) != mw || u(inner.h) != mh {
        return false;
    }
    let (dw, dh) = (f.dst_w, f.dst_h);
    let (px0, py0) = (f.off_x, f.off_y);
    let mut win = ui_frame::window(pic.w, pic.h, f, cover);
    win.0 &= !3;
    let map = ui_overlay::Map {
        frame_w: pic.w,
        frame_h: pic.h,
        win,
        dst_w: dw,
        dst_h: dh,
        mirror: false,
    };
    // The drawing as a plane of its own when the display can blend one:
    // the frame path is then `camera stream`'s, untouched - read, blit,
    // flip - and everything the drawing needs on this core (collecting the
    // painter's job, the words, showing the buffer, posting the next job)
    // comes AFTER the picture's flip was committed, in the time this core
    // would otherwise wait for the next source frame (2026-12-19, owner:
    // an overlay update still delayed the stream slightly - that work
    // stood between a frame's read and its blit).
    if vga::overlay_layer_available() && !LAYER_REFUSED.load(core::sync::atomic::Ordering::Relaxed)
    {
        let r = super::img_ops::FitRect {
            sx: win.0,
            sy: win.1,
            sw: win.2,
            sh: win.3,
            x: px0,
            y: py0,
            w: dw,
            h: dh,
        };
        if vga::draw_bgr888_dma_fit(src.0, src.1, &r) {
            if matches!(
                layer_route(overlay, &map, (px0, py0, dw, dh), (mw, mh)),
                LayerRoute::No
            ) {
                // No plane after all: the painted route from the next
                // frame on, until the picture is closed.
                layer_off();
                LAYER_REFUSED.store(true, core::sync::atomic::Ordering::Relaxed);
            }
            layer_commit();
            vga::hold_gui_present();
            return true;
        }
        layer_off();
        return false;
    }
    let boxes = raster_words(overlay, &map, (px0, py0, dw, dh));
    let shape_rows = overlay.and_then(|ov| ui_overlay::rows(ov, &map));
    // What the cache is cleaned for after painting: each shape's own box and
    // each word box, never the row span of all of them - one line from top
    // to bottom made that the whole 4K buffer, every frame (board
    // 2026-12-19: the picture lagged).
    let mut dirty: Vec<(usize, usize, usize, usize)> = Vec::new();
    if let Some(ov) = overlay {
        ui_overlay::boxes(ov, &map, &mut dirty);
    }
    for d in &mut dirty {
        *d = (px0 + d.0, px0 + d.1, py0 + d.2, py0 + d.3);
    }
    for b in &boxes {
        dirty.push((b.0, b.0 + b.2, b.1, b.1 + b.3));
    }
    let r = super::img_ops::FitRect {
        sx: win.0,
        sy: win.1,
        sw: win.2,
        sh: win.3,
        x: px0,
        y: py0,
        w: dw,
        h: dh,
    };
    let mut paint = |fr: &vga::DirectFrame| -> Option<(usize, usize)> {
        if px0 + dw > fr.stride || py0 + dh > fr.rows {
            return None;
        }
        if let (Some(ov), Some((a, b))) = (overlay, shape_rows) {
            let bands = PictureBands {
                rgb: &[],
                fw: pic.w,
                cols: &[],
                map: &map,
                overlay: Some(ov),
                buf: fr.hidden,
                stride: fr.stride,
                x: px0,
                y: py0,
            };
            for t in a / CAMERA_BAND_ROWS..=(b - 1) / CAMERA_BAND_ROWS {
                picture_band(&bands, t);
            }
        }
        for &(bx, by, bw, bh) in &boxes {
            if bx + bw > fr.stride || by + bh > fr.rows {
                continue;
            }
            for y in by..by + bh {
                // SAFETY: both buffers hold `fr.rows` rows of `fr.stride`
                // pixels (the display driver's contract for `DirectFrame`)
                // and the box lies inside them (checked above); they are
                // two different buffers.
                let (from, to) = unsafe {
                    (
                        core::slice::from_raw_parts(
                            (fr.pixels as *const u32).add(y * fr.stride + bx),
                            bw,
                        ),
                        core::slice::from_raw_parts_mut(
                            (fr.hidden as *mut u32).add(y * fr.stride + bx),
                            bw,
                        ),
                    )
                };
                for (d, s) in to.iter_mut().zip(from) {
                    if *s != KEY {
                        *d = *s;
                    }
                }
            }
        }
        for &(x0, x1, y0, y1) in &dirty {
            let (x1, y1) = (x1.min(fr.stride), y1.min(fr.rows));
            for y in y0..y1 {
                if x0 < x1 {
                    let row = fr.hidden + y * fr.stride * 4;
                    crate::arch::aarch64::flush_data_cache_range(row + x0 * 4, row + x1 * 4);
                }
            }
        }
        // Cleaned above, box by box.
        None
    };
    if !vga::draw_bgr888_dma_fit_painted(src.0, src.1, &r, &mut paint) {
        return false;
    }
    vga::hold_gui_present();
    true
}

/// `gui.LiveView` (2026-12-18, owner: the Python toolkit shows the live
/// input with a drawing over it as NXUI does): the OPEN camera's newest
/// frame fitted into the box at (`x`, `y`), `shapes` (the `ui_overlay` text
/// form) over it.  Reads one frame per call when the camera has no newer
/// one; never opens a camera.  `Ok(true)` = a picture was drawn,
/// `Ok(false)` = none yet or no camera (the box is filled black),
/// `Err(())` = `shapes` is not a drawing (nothing is drawn).
pub fn draw_live_camera(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shapes: &str,
    cover: bool,
    mirror: bool,
) -> Result<bool, ()> {
    let overlay = live_overlay(shapes)?;
    Ok(draw_live_parsed(
        Rect { x, y, w, h },
        overlay.as_ref(),
        cover,
        mirror,
    ))
}

/// The last live picture went straight to the screen (the flip-chain
/// route), not through the window's pixel buffer.
pub fn live_direct() -> bool {
    live_dma::direct()
}

/// Mouse state as one word (the form `_gui.idle_wait` compares).
pub fn live_input_pack(x: u32, y: u32, buttons: u32) -> u64 {
    (u64::from(x) << 32) | (u64::from(y) << 8) | u64::from(buttons)
}

/// Between two frames of a native frame loop: has the user done something
/// the app has to see?  A key, a button, or pointer motion that only the
/// app can draw.  Pure motion with the hardware pointer on is handled here
/// (the plane is moved, `seen` follows) and is not a wake.
pub fn live_input_wake(seen: &mut u64) -> bool {
    use crate::drivers::virtio_input as input;
    // A detector on a worker core is collected per shown frame, not per
    // pump tick (board 2026-12-19, AI PAUSED under a live view).
    super::det_svc::tick_core();
    input::poll_all_foreground_gui();
    let m = input::mouse_state();
    let cur = live_input_pack(m.x as u32, m.y as u32, m.buttons as u32);
    if cur != *seen {
        #[cfg(feature = "soc-rk3588")]
        let moved_here = (cur & 0xFF) == (*seen & 0xFF) && crate::kernel::wm::hw_cursor_active();
        #[cfg(not(feature = "soc-rk3588"))]
        let moved_here = false;
        if !moved_here {
            return true;
        }
        #[cfg(feature = "soc-rk3588")]
        crate::kernel::wm::hw_cursor_move(m.x, m.y);
        *seen = cur;
    }
    input::key_event_pending()
}

/// The box of a `draw_live` / `live_run` call.
pub fn live_rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect { x, y, w, h }
}

/// The drawing of a `draw_live` call: `None` for no shapes, `Err` for text
/// that is not a drawing.
pub fn live_overlay(shapes: &str) -> Result<Option<super::ui_overlay::Overlay>, ()> {
    if shapes.is_empty() {
        Ok(None)
    } else {
        Ok(Some(super::ui_overlay::parse(shapes)?))
    }
}

/// One frame of [`draw_live_camera`] with the drawing already parsed (the
/// native frame loop `_gui.live_run` parses once, not once per frame).
pub fn draw_live_parsed(
    inner: Rect,
    overlay: Option<&super::ui_overlay::Overlay>,
    cover: bool,
    mirror: bool,
) -> bool {
    use crate::drivers::camera;
    use core::sync::atomic::{AtomicU64, Ordering};
    /// The frame count at the last draw: a script that read a frame itself
    /// since then is shown that frame, not raced with a second read.
    static SEEN: AtomicU64 = AtomicU64::new(u64::MAX);
    let (x, y, w, h) = (inner.x, inner.y, inner.w, inner.h);
    if x < 0 || y < 0 || w < 8 || h < 8 {
        return false;
    }
    let Some(info) = camera::info() else {
        fill(inner, 0xFF00_0000);
        return false;
    };
    // The RGA2 path first (`live_dma`): no CPU pass over the picture.
    if !mirror && live_dma::read() {
        if let Some((phys, pitch, pw, ph)) = live_dma::take() {
            let pic = Picture {
                rgb: &[],
                w: pw,
                h: ph,
                synthetic: false,
                dma: Some((phys, pitch)),
            };
            paint_picture(inner, &pic, cover, false, overlay, 0xFF00_0000);
            return true;
        }
    }
    live_dma::cpu_frame();
    if camera::content_frames() as u64 == SEEN.load(Ordering::Relaxed) {
        let _ = camera::read_frame_fresh();
    }
    SEEN.store(camera::content_frames() as u64, Ordering::Relaxed);
    let n = info.width * info.height * 3;
    let px = camera::frame_buf().get(..n);
    let (Some(rgb), true) = (
        px,
        camera::content_frames() != 0 && camera::main_frame_intact(),
    ) else {
        fill(inner, 0xFF00_0000);
        return false;
    };
    let pic = Picture {
        rgb,
        w: info.width,
        h: info.height,
        synthetic: camera::last_frame_synthetic(),
        dma: None,
    };
    paint_picture(inner, &pic, cover, mirror, overlay, 0xFF00_0000)
}

fn fill(r: Rect, color: u32) {
    crate::drivers::vga::fill_rect(u(r.x), u(r.y), u(r.w), u(r.h), color);
}

fn outline(r: Rect, color: u32) {
    let t = 2;
    fill(Rect { h: t, ..r }, color);
    fill(
        Rect {
            y: r.y + r.h - t,
            h: t,
            ..r
        },
        color,
    );
    fill(Rect { w: t, ..r }, color);
    fill(
        Rect {
            x: r.x + r.w - t,
            w: t,
            ..r
        },
        color,
    );
}

fn sunken(r: Rect) {
    // SAFETY: plain value call into the `_gui` painter.
    unsafe { mp_ffi::nexusai_gui_draw_sunken(p32(r.x), p32(r.y), p32(r.w), p32(r.h)) };
}

/// Non-negative pixel coordinate for the `_gui` painters' u32 ABI.
fn p32(v: i32) -> u32 {
    u32::try_from(v.max(0)).unwrap_or(0)
}

fn len32(s: &str) -> u32 {
    u32::try_from(s.len()).unwrap_or(0)
}

/// The scroll viewport above `idx`, if any, for clipping.
fn clip_of(app: &App, idx: usize) -> Option<Rect> {
    let doc = app.doc();
    let mut at = idx;
    loop {
        let parent = doc.nodes.iter().position(|n| n.children.contains(&at))?;
        if doc.nodes[parent].kind == Kind::Scroll {
            return app.layout().rects.get(parent).copied();
        }
        at = parent;
    }
}

fn inside_panel(app: &App, idx: usize) -> bool {
    let doc = app.doc();
    let mut at = idx;
    while let Some(parent) = doc.nodes.iter().position(|n| n.children.contains(&at)) {
        if doc.nodes[parent].kind == Kind::Panel {
            return true;
        }
        at = parent;
    }
    false
}

/// The font-library face `node` is drawn with.
///
/// A window holding ANY medical widget is drawn wholly in the builtin Edge
/// Neo font, whatever `font=` or `font default` say: the never-cut value
/// logic and the clinical sign-off are tied to those glyphs, and a signed-off
/// screen must neither change nor mix typefaces around its readings
/// (`ui_markup::window_is_medical`).  Otherwise: the node's own `font=`,
/// else the window's, else the UI font.  A family that is not installed
/// resolves to builtin.
fn node_face(app: &App, node: &Node) -> crate::kernel::font_lib::FaceId {
    use crate::kernel::font_lib;
    let doc = app.doc();
    if super::ui_markup::window_is_medical(doc) {
        return font_lib::FaceId::BUILTIN;
    }
    let window_font = doc.nodes.first().and_then(|w| w.attr("font"));
    match node.attr("font").or(window_font) {
        Some(name) => font_lib::face(name),
        None => font_lib::ui_face(),
    }
}

#[allow(clippy::too_many_lines)]
fn draw_node(app: &App, idx: usize, partial: bool) {
    let Some(node) = app.doc().nodes.get(idx) else {
        return;
    };
    let Some(&r) = app.layout().rects.get(idx) else {
        return;
    };
    if let Some(clip) = clip_of(app, idx) {
        if r.y < clip.y || r.y + r.h > clip.y + clip.h {
            return;
        }
    }
    // `camera full=on`: the picture is the whole screen; the window draws
    // only its background (shown until the first frame) and no other node
    // is drawn - their boxes are empty.
    let full_cam = super::ui_layout::full_camera(app.doc());
    if full_cam.is_some_and(|c| c != idx) {
        if node.kind == Kind::Window {
            crate::drivers::vga::clear(0xFF00_0000);
        }
        return;
    }
    // Typeface for everything this node draws, including the shared
    // button/check painters (font library, 2026-11-28).  Headings and the
    // window title take the family's bold weight.
    let _font = crate::kernel::font_lib::ambient_scope(
        node_face(app, node),
        matches!(node.kind, Kind::Heading | Kind::Window),
    );
    let s = scale_of(node.attr("size"));
    let ch = metrics().char_h;
    let line = ch * i32::try_from(s).unwrap_or(2) + 8;
    let fg = theme(TH_TEXT);
    let hint = theme(TH_HINT);
    let accent = accent_of(node.attr("accent"));
    let focused = app.focus() == Some(idx);
    // Masked for password inputs: what is drawn never shows the secret.
    let value = app.display_value(idx);
    let clip = |x: i32, y: i32, t: &str, color: u32, sc: usize| {
        text(x, y, t, color, sc, r.x + r.w - x);
    };
    // A camera repaints its whole box itself (bars, picture, placard): a
    // background fill under a 30 or 60 fps picture is a 4K fill per frame
    // for nothing.
    if partial && !matches!(node.kind, Kind::Window | Kind::Camera) {
        let bg = if inside_panel(app, idx) {
            theme(TH_INPUT_BG)
        } else {
            theme(TH_WINDOW_BG)
        };
        fill(r, bg);
    }
    let cap = if node.text.is_empty() { 0 } else { line };
    match node.kind {
        Kind::Window => {
            crate::drivers::vga::clear(theme(TH_WINDOW_BG));
            if !node.text.is_empty() {
                // Same left edge as the (possibly centred) content column.
                let (cx, _) = super::ui_layout::content_span(app.doc(), r.w);
                clip(cx, 8, &node.text, accent, 3);
            }
            // The storage-OFF indicator is NOT drawn here (degraded final
            // review I-1, 2026-11-27): `draw` paints the chrome labels where
            // `ui_layout::chrome` reserved them, after every full frame.
        }
        // A label takes its colour from `accent=` only when the document
        // sets one (2026-11-27): that is how a window shows an error or a
        // warning line differently from ordinary text.
        Kind::Label => {
            let color = if node.attr("accent").is_some() {
                accent
            } else {
                fg
            };
            // Wrapped into the box the layout sized from the document text;
            // a longer value set at run time fills the lines there are.
            let si = i32::try_from(s).unwrap_or(2);
            // Builtin text wraps exactly as the layout sized it.  A font
            // pack is re-wrapped with its own widths (final review
            // 2026-11-28): cell-wrapped lines cut to the box lost words in
            // the middle of a paragraph when the pack was wider.  If that
            // needs more lines than the box has, the END of the text is what
            // does not fit, as for any value longer than the layout planned.
            let lines = if crate::kernel::font_lib::ambient().0.is_builtin() {
                super::ui_layout::wrap_text(&value, r.w, si, metrics())
            } else {
                super::ui_layout::wrap_text_by(&value, r.w, |t| {
                    i32::try_from(crate::kernel::font::ambient_width(t, s)).unwrap_or(i32::MAX)
                })
            };
            let room = usize::try_from(((r.h - 8) / (ch * si)).max(1)).unwrap_or(1);
            let mut y = r.y + 4;
            for l in lines.iter().take(room) {
                clip(align_x(node, r, l, s), y, l, color, s);
                y += ch * si;
            }
        }
        Kind::Heading => clip(
            align_x(node, r, &value, s + 1),
            r.y + 4,
            &value,
            accent,
            s + 1,
        ),
        Kind::Input | Kind::Select | Kind::Textarea => {
            if cap > 0 {
                clip(r.x, r.y + 4, &node.text, hint, s);
            }
            let bx = Rect {
                y: r.y + cap,
                h: r.h - cap,
                ..r
            };
            sunken(bx);
            let shown = match node.kind {
                Kind::Select => alloc::format!("< {value} >"),
                _ => value,
            };
            let mut y = bx.y + 4;
            let lines: Vec<&str> = shown.split('\n').collect();
            for (i, l) in lines.iter().enumerate() {
                let caret = focused && node.kind != Kind::Select && i + 1 == lines.len();
                if caret {
                    clip(r.x + 8, y, &alloc::format!("{l}_"), fg, s);
                } else {
                    clip(r.x + 8, y, l, fg, s);
                }
                y += line;
                if y + line > bx.y + bx.h {
                    break;
                }
            }
            if focused {
                outline(bx, accent);
            }
        }
        // `accent=` on a button fills it (2026-11-27): the one primary
        // action of a window (`accent=blue`) or a destructive one
        // (`accent=red`) no longer looks like every other button.  The
        // label colour follows the fill; focus is a ring in the text colour
        // because a ring in the fill colour would not show.
        Kind::Button if node.attr("accent").is_some() => {
            // The shared painter: same label size, hover and press as a
            // plain button.  Focus is the ring below, never the pressed look
            // (a pressed fill would hide which colour the button has).
            crate::kernel::wm::draw_button_filled(
                u(r.x),
                u(r.y),
                u(r.w),
                u(r.h),
                &value,
                false,
                accent,
                accent,
                on_color(accent),
            );
            if focused {
                outline(r, fg);
                outline(
                    Rect {
                        x: r.x + 2,
                        y: r.y + 2,
                        w: r.w - 4,
                        h: r.h - 4,
                    },
                    theme(TH_WINDOW_BG),
                );
            }
        }
        Kind::Button => {
            // SAFETY: label pointer/length from a live `String`.
            unsafe {
                mp_ffi::nexusai_gui_draw_button(
                    p32(r.x),
                    p32(r.y),
                    p32(r.w),
                    p32(r.h),
                    value.as_ptr(),
                    len32(&value),
                    u32::from(focused),
                );
            }
        }
        Kind::Toggle | Kind::Check => {
            let flags = 1 | (u32::from(app.is_on(idx)) << 1) | (u32::from(focused) << 2);
            let bx = u32::try_from((r.h - 12).max(8)).unwrap_or(8);
            // The check painter takes its colours from the `gui.py` theme
            // store, which only a `gui.py` app fills.  In an NXUI window the
            // store was all zero: the box was solid black on or off and the
            // tick was black on black (QEMU 2026-11-28).  Lend it this
            // window's colours for the one call and put the old ones back,
            // so a `gui.py` app drawn later keeps its own theme.
            // Slots (gui.py THEME_*): 0 window bg, 8 accent, 9 border,
            // 11 input bg, 12 disabled bg, 13 disabled ink, 14 text, 15 tick.
            let lend = [
                (0, theme(TH_WINDOW_BG)),
                (8, accent),
                (9, theme(TH_BORDER)),
                (11, theme(TH_INPUT_BG)),
                (12, theme(TH_INPUT_BG)),
                (13, hint),
                (14, theme(TH_TEXT)),
                (15, 0xFFFF_FFFF),
            ];
            // SAFETY: single GUI thread; label pointer/length from the live
            // document; every slot index is inside the 32-entry store.
            unsafe {
                let saved = lend.map(|(slot, _)| mp_ffi::gui_theme_get(slot));
                for (slot, color) in lend {
                    mp_ffi::nexusai_gui_theme_set(slot, color);
                }
                mp_ffi::nexusai_gui_draw_check(
                    p32(r.x),
                    p32(r.y),
                    p32(r.h),
                    bx,
                    1,
                    u32::try_from(s).unwrap_or(2),
                    flags,
                    node.text.as_ptr(),
                    len32(&node.text),
                );
                for ((slot, _), color) in lend.into_iter().zip(saved) {
                    mp_ffi::nexusai_gui_theme_set(slot, color);
                }
            }
        }
        Kind::Progress => {
            if cap > 0 {
                clip(r.x, r.y + 4, &node.text, hint, s);
            }
            let v = value.parse::<u32>().unwrap_or(0);
            // SAFETY: plain value call into the `_gui` painter.
            unsafe {
                mp_ffi::nexusai_gui_draw_progress(
                    p32(r.x),
                    p32(r.y + cap),
                    p32(r.w),
                    20,
                    1,
                    3,
                    v,
                    theme(TH_INPUT_BG),
                    accent,
                );
            }
        }
        Kind::Gauge | Kind::Metric => {
            crate::drivers::vga::fill_rounded_rect(
                u(r.x),
                u(r.y),
                u(r.w),
                u(r.h),
                8,
                theme(TH_INPUT_BG),
            );
            if cap > 0 {
                clip(r.x + 8, r.y + 4, &node.text, hint, s);
            }
            let warn = node.attr("warn").and_then(|w| w.parse::<i32>().ok());
            let hot = warn
                .zip(value.parse::<i32>().ok())
                .is_some_and(|(w, v)| v >= w);
            let color = if hot { accent_of(Some("red")) } else { accent };
            let unit = node.attr("unit").unwrap_or("");
            let shown = if unit.is_empty() {
                value
            } else {
                alloc::format!("{value} {unit}")
            };
            clip(r.x + 8, r.y + cap + 4, &shown, color, s + 1);
        }
        Kind::List => {
            let rows = app.rows_at(idx);
            let mut y = r.y;
            for row in &rows[tail_start(rows.len(), r.h, line)..] {
                clip(r.x, y + 4, row, fg, s);
                y += line;
            }
            if focused {
                outline(r, accent);
            }
        }
        Kind::Table => {
            let cols: Vec<&str> = node
                .attr("cols")
                .map(|c| c.split(',').collect())
                .unwrap_or_default();
            let n = i32::try_from(cols.len().max(1)).unwrap_or(1);
            let cw = r.w / n;
            for (i, c) in cols.iter().enumerate() {
                let cx = r.x + cw * i32::try_from(i).unwrap_or(0);
                text(cx, r.y + 4, c.trim(), accent, s, cw - 4);
            }
            let rows = app.rows_at(idx);
            let mut y = r.y + line;
            for row in &rows[tail_start(rows.len(), r.h - line, line)..] {
                for (i, cell) in row.split(',').enumerate().take(cols.len().max(1)) {
                    let cx = r.x + cw * i32::try_from(i).unwrap_or(0);
                    text(cx, y + 4, cell.trim(), fg, s, cw - 4);
                }
                y += line;
            }
        }
        // Scale 3 unless the document sets `size=` (matches `ui_layout`).
        Kind::Clock | Kind::Timer => {
            let cs = if node.attr("size").is_some() { s } else { 3 };
            clip(align_x(node, r, &value, cs), r.y + 8, &value, accent, cs);
        }
        Kind::Barcode => draw_barcode_widget(node, &value, r, cap, s),
        Kind::View3d => draw_view3d_widget(app, idx, r, cap, s),
        Kind::Camera => draw_camera_widget(app, idx, r, cap, s, partial),
        Kind::Panel => {
            crate::drivers::vga::fill_rounded_rect(
                u(r.x),
                u(r.y),
                u(r.w),
                u(r.h),
                8,
                theme(TH_BORDER),
            );
            crate::drivers::vga::fill_rounded_rect(
                u(r.x + 1),
                u(r.y + 1),
                u(r.w - 2),
                u(r.h - 2),
                8,
                theme(TH_INPUT_BG),
            );
            if cap > 0 {
                clip(r.x + 8, r.y + 4, &node.text, accent, s);
            }
        }
        // Layout-only containers, spacers, and Python-drawn canvases.
        _ => {}
    }
}

/// Draw dirty nodes; `[0]` means the whole window.  A redrawn panel takes
/// its children with it, since its fill covers them.  A monitoring window's
/// footer is painted last on every full redraw (and when `SIMULATED` flips),
/// so nothing a document draws can cover it.
fn draw(app: &App, med: &mut Medical, dirty: &[usize]) {
    MONITOR_SURFACE.store(med.monitoring, core::sync::atomic::Ordering::Relaxed);
    // SAFETY: frame bracketing calls with no arguments.
    unsafe { mp_ffi::nexusai_gui_begin_frame() };
    let full = dirty == [0];
    if full {
        for idx in 0..app.doc().nodes.len() {
            draw_one(app, med, idx, false);
        }
    } else {
        for &idx in dirty {
            draw_one(app, med, idx, true);
            if app
                .doc()
                .nodes
                .get(idx)
                .is_some_and(|n| n.kind == Kind::Panel)
            {
                let end = subtree_end(app, idx);
                for child in idx + 1..end {
                    draw_one(app, med, child, false);
                }
            }
        }
    }
    if med.monitoring && (full || med.footer_dirty) {
        med.draw_footer(app);
    } else if full && !med.monitoring {
        // Status labels of a non-monitoring window (title row or the
        // reserved band; nothing else draws there).  Empty when healthy.
        draw_status_labels(&med.chrome);
    }
    med.footer_dirty = false;
    // SAFETY: as above.
    unsafe { mp_ffi::nexusai_gui_end_frame() };
    // This draw's own GUI-plane writes are not foreign (path A gate).
    super::live_pane_svc::plane_settled(full);
}

/// Persistence chrome text colour (red on the dark and light themes).
const STATUS_RED: u32 = 0xFF_FF_57_57;

/// The chrome's status labels at their reserved places (I-1, 2026-11-27).
fn draw_status_labels(c: &Chrome) {
    for (t, r) in &c.labels {
        text(r.x, r.y, t, STATUS_RED, 1, r.w);
    }
}

/// Medical widgets draw from their bus binding; everything else as before.
fn draw_one(app: &App, med: &mut Medical, idx: usize, partial: bool) {
    if !med.draw(app, idx, partial) {
        draw_node(app, idx, partial);
    }
}

/// One past the last pre-order index in `idx`'s subtree.
fn subtree_end(app: &App, idx: usize) -> usize {
    let nodes = &app.doc().nodes;
    let depth = nodes.get(idx).map_or(0, |n| n.depth);
    (idx + 1..nodes.len())
        .find(|&i| nodes[i].depth <= depth)
        .unwrap_or(nodes.len())
}

// ── Medical monitoring widgets (2026-11-04, medical GUI phase 1, Task 7) ────
//
// `wave`, `vital`, `vital_group` and `alarm_bar` draw from the live signal
// bus (`vitals.rs`).  Each poll `Medical::refresh` copies what changed out
// of the bus under the vitals lock and marks those widgets dirty; drawing
// happens afterwards without the lock.  Spec §4 / §4a rules enforced here:
// a non-`Ok` reading shows `---` plus `NO SIGNAL` / `LEAD OFF`, never the
// last value; an out-of-range value shows its limit in text, not only in
// colour; a wave redraws only the columns of its new samples plus a 12 px
// erase gap ahead of the sweep (partial redraw - Global Constraint); and the
// footer `NOT FOR PRIMARY MONITORING · SECONDARY DISPLAY` (+ ` · SIMULATED`)
// is painted by the engine into the band `ui_layout` reserved, not by a node.
//
// Colours are fixed for a dark monitor surface rather than taken from the
// desktop theme: the clinical tokens (white resp/temp, yellow pap/co2) are
// defined against black and would vanish on a light theme.

/// Wave sweep scale: pixels per millimetre of trace (a theme metric; 4 px/mm
/// puts one second of 25 mm/s on 100 px).
const WAVE_PX_PER_MM: u16 = 4;
/// Columns cleared ahead of the sweep cursor, so the newest trace is always
/// separated from the oldest by a visible gap (bedside-monitor convention).
const WAVE_ERASE_GAP: i32 = 12;
/// Samples copied out of the bus per wave per poll; a backlog drains over the
/// next polls instead of one long frame (a 2 s stall at 250 Hz is 500).
const WAVE_READ_MAX: usize = 1024;
const MED_BG: u32 = 0xFF00_0000;
const MED_PANEL: u32 = 0xFF16_1B22;
const MED_HINT: u32 = 0xFF9E_9E9E;
const MED_TEXT: u32 = 0xFFEE_EEEE;
// FOOTER_TEXT / FOOTER_DEMO / FOOTER_SIM live in `ui_layout` (2026-11-27),
// which places them.
use super::ui_layout::{FOOTER_DEMO, FOOTER_SIM, FOOTER_TEXT, FOOTER_UNVERIFIED};

/// Alarm colours (spec §4): high red, medium yellow, low cyan.
fn prio_color(p: Prio) -> u32 {
    match p {
        Prio::High => 0xFFFF_5252,
        Prio::Med => 0xFFFF_EB3B,
        Prio::Low => 0xFF00_E5FF,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MedKind {
    Wave,
    Vital,
    Group,
    AlarmBar,
    // Phase 2a (Task 6, 2026-11-04): refreshed from `vitals::with_beds`.
    Trend,
    TrendTable,
    Events,
    CaseTimer,
    NibpCycle,
    Infusion,
    FluidBalance,
    BedGrid,
    // Phase 3 (2026-11-05): montage/spectral/loop displays (wave-backed),
    // target/delta/distribution numerics, categorical chips, results table,
    // and event-log displays.
    WaveStack,
    TwelveLead,
    Strip,
    Spectrogram,
    LoopXY,
    Scatter,
    Histogram,
    BarRange,
    Delta,
    StateChip,
    Results,
    StateTimeline,
    Timeline,
    EventCounter,
    // Phase 4 (2026-11-05): frame-backed imaging/video views.
    Image,
    Cine,
    MMode,
    Caliper,
    Annotate,
    Thumbs,
    Video,
    // Phase 5 (2026-11-05): the MAR grid (medication administration record).
    MarGrid,
}

impl MedKind {
    /// Kinds the phase-1 bus pass skips (they read trends / event logs /
    /// several beds, in the second pass).
    fn is_p2a(self) -> bool {
        !matches!(
            self,
            MedKind::Wave | MedKind::Vital | MedKind::Group | MedKind::AlarmBar
        )
    }

    /// Phase-3 wave-backed kinds: they refresh per poll (their displays move
    /// at sweep rate), unlike the per-second text/trend kinds.
    fn is_wave_view(self) -> bool {
        matches!(
            self,
            MedKind::WaveStack | MedKind::TwelveLead | MedKind::Strip | MedKind::LoopXY
        )
    }
}

struct MedWidget {
    idx: usize,
    kind: MedKind,
    /// Bed the `src` names (phase 2a Task 3, 2026-11-04): 0 = local,
    /// `bedN.` = N.  Read from that bed's bus only - `bed2.hr` with no bed-2
    /// source reads Disconnected, never the local `hr`.
    bed: usize,
    /// Signal slot in the bed's bus (every bed's bus is built from the one
    /// catalog, so the index is the same on all of them); `None` for an
    /// unknown signal.
    bus: Option<usize>,
    /// Catalog entry copied at load, so drawing needs no lock.
    sig: Option<Signal>,
    label: String,
    color: u32,
    /// Resolved display unit (label + decimals + conversion), fixed at bind.
    view: UnitView,
    /// `display.text=large`: the large-value scale list, as `size=l`.
    large: bool,
    /// Document limits merged with the operator's tightening, x10
    /// (`medical_policy` already refused a widening document).
    doc_lo: Option<i32>,
    doc_hi: Option<i32>,
    /// A group's per-part operator tightening, in `parts` order.
    part_over: Vec<(Option<i32>, Option<i32>)>,
    group_layout: &'static str,
    // Last displayed state (what `ui.get` returns, what was drawn).
    seq: u32,
    quality: Quality,
    shown: String,
    note: String,
    value_color: u32,
    note_color: u32,
    // Wave sweep.
    speed_x100: u16,
    last_abs: u64,
    drawn: u64,
    col_abs: u64,
    cursor: i32,
    last_y: i32,
    buf: Vec<i16>,
    pending: usize,
    wave_full: bool,
    /// Phase-2a widget state (empty for the phase-1 kinds).
    ext: Ext,
}

struct Medical {
    widgets: Vec<MedWidget>,
    monitoring: bool,
    simulated: bool,
    /// An operator-connected sensor feeds a bed: footer `UNVERIFIED SOURCE`.
    unverified: bool,
    footer_dirty: bool,
    /// Active alarm-bar entries, most severe first.
    alarms: Vec<(Prio, String)>,
    /// Safety link (2026-11-21): per widget (same order as `widgets`), the
    /// safety MCU's unit string when the tile is device-driven.  Empty
    /// without the `safety-link` feature.
    dev_units: Vec<Option<String>>,
    /// Refreshes reported to the safety MCU (`Heartbeat.frame_counter`).
    dev_frame: u32,
    /// This window's id as a report owner (0 until it first reports).
    dev_owner: u32,
    /// Where the footer and the storage-OFF labels go (I-1, 2026-11-27).
    chrome: Chrome,
}

/// One device-driven tile (safety link): the MCU's strings and what colours
/// they are drawn in.  `mask` = the numerics-block entries it covers.
struct DevTile {
    shown: String,
    note: String,
    vcolor: u32,
    ncolor: u32,
    quality: Quality,
    unit: Option<String>,
    mask: u16,
}

/// The device tile for `w`, or `None` when the widget is not device-driven:
/// no session yet this boot, another bed, or a signal the safety MCU does not
/// carry.  From the first session on, a `vital` / `vital_group` tile of a
/// device signal is never drawn from the bus or judged against host limits:
/// its value, unit and alarm are the MCU's, and the host evaluates nothing
/// (design 2026-11-21 section 4.4).  Other widgets (trends, tables, bar
/// ranges, deltas) still read the bus, where the MCU's values are published;
/// they are host-formatted, are not part of the render report, and go stale
/// by the bus's own timing.
#[cfg(feature = "safety-link")]
fn dev_tile_for(
    view: Option<&super::safety_host::DeviceView>,
    w: &MedWidget,
    sig: &Signal,
) -> Option<DevTile> {
    use nxsafe_link::msg::{QUALITY_LEAD_OFF, QUALITY_OK, QUALITY_STALE};
    let view = view?;
    if w.bed != 0 {
        return None;
    }
    let signal_idx = nxsafe_link::table::index_of(&sig.id)?;
    let parts = if w.kind == MedKind::Group {
        sig.parts.len()
    } else {
        0
    };
    let t = super::safety_host::tile(view, signal_idx, parts, w.group_layout);
    let quality = match t.quality {
        QUALITY_OK => Quality::Ok,
        QUALITY_STALE => Quality::Stale,
        QUALITY_LEAD_OFF => Quality::LeadOff,
        _ => Quality::Disconnected,
    };
    let alarm_color = t.alarm.as_ref().map(|(p, _)| {
        prio_color(match p {
            3 => Prio::High,
            2 => Prio::Med,
            _ => Prio::Low,
        })
    });
    let (note, ncolor) = match (&t.alarm, t.current) {
        (_, false) => (
            String::from(super::safety_host::NO_LINK_NOTE),
            prio_color(Prio::High),
        ),
        (Some((_, text)), true) => (text.clone(), alarm_color.unwrap_or(MED_TEXT)),
        (None, true) if quality == Quality::Ok => (String::new(), MED_TEXT),
        (None, true) => (String::from(quality_tag(quality)), MED_TEXT),
    };
    let vcolor = if !t.current || quality != Quality::Ok {
        MED_HINT
    } else {
        alarm_color.unwrap_or(w.color)
    };
    Some(DevTile {
        shown: t.shown,
        note,
        vcolor,
        ncolor,
        quality,
        unit: t.unit,
        mask: t.mask,
    })
}

fn speed_x100(v: Option<&str>) -> u16 {
    match v {
        Some("50") => 5000,
        Some("12.5") => 1250,
        Some("6.25") => 625,
        _ => 2500,
    }
}

/// Wave sample -> pixel row in `plot` (top = range high).
fn wave_y(plot: Rect, s: i16) -> i32 {
    let pos = i64::from(s) + 32768;
    let span = i64::from((plot.h - 1).max(0));
    plot.y + plot.h - 1 - i32::try_from(pos * span / 65535).unwrap_or(0)
}

/// Plot area of a wave box: a label line on top, the scale bar on the left.
fn wave_plot(r: Rect) -> Rect {
    let label_h = metrics().char_h + 6;
    Rect {
        x: r.x + 10,
        y: r.y + label_h,
        w: (r.w - 12).max(0),
        h: (r.h - label_h - 2).max(0),
    }
}

/// Vertical 1 px trace span in column `x` between rows `a` and `b`.
fn span(x: i32, a: i32, b: i32, color: u32) {
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    fill(
        Rect {
            x,
            y: lo,
            w: 1,
            h: (hi - lo + 1).max(2),
        },
        color,
    );
}

impl Medical {
    /// Bind every medical widget of a freshly loaded document.  `load` has
    /// already refused a monitoring document without a catalog (I6, fail
    /// closed); a signal the bus does not carry stays unbound and shows `---`
    /// / `NO SIGNAL`, which is the truth.
    fn bind(app: &App) -> Medical {
        let doc = app.doc();
        let monitoring = has_monitoring(doc);
        let mut widgets = Vec::new();
        if monitoring {
            let _ = super::vitals::ensure_loaded();
        }
        // Unit table + this device's unit picks, read once (settings design
        // 2026-11-06): a window never re-reads them, so a screen's units
        // cannot change under the operator mid-case.
        // Monitoring documents only: a badge or chat GUI must not pay for the
        // settings load (file read + parse + catalog) it never uses.
        let (settings, schema) = if monitoring {
            super::medical_config::snapshot().unwrap_or_default()
        } else {
            Default::default()
        };
        let du = DisplayUnits::new(super::vitals::units_table(), settings.unit_choice(&schema));
        let opts = DisplayOpts::from_settings(&settings, &schema);
        let ctx = BindCtx {
            du: &du,
            settings: &settings,
            opts: &opts,
        };
        for (idx, n) in doc.nodes.iter().enumerate() {
            let kind = match n.kind {
                Kind::Wave => MedKind::Wave,
                Kind::Vital => MedKind::Vital,
                Kind::VitalGroup => MedKind::Group,
                Kind::AlarmBar => MedKind::AlarmBar,
                Kind::Trend => MedKind::Trend,
                Kind::TrendTable => MedKind::TrendTable,
                Kind::Events => MedKind::Events,
                Kind::CaseTimer => MedKind::CaseTimer,
                Kind::NibpCycle => MedKind::NibpCycle,
                Kind::Infusion => MedKind::Infusion,
                Kind::FluidBalance => MedKind::FluidBalance,
                Kind::BedGrid => MedKind::BedGrid,
                Kind::WaveStack => MedKind::WaveStack,
                Kind::TwelveLead => MedKind::TwelveLead,
                Kind::Strip => MedKind::Strip,
                Kind::Spectrogram => MedKind::Spectrogram,
                Kind::LoopXY => MedKind::LoopXY,
                Kind::Scatter => MedKind::Scatter,
                Kind::Histogram => MedKind::Histogram,
                Kind::BarRange => MedKind::BarRange,
                Kind::Delta => MedKind::Delta,
                Kind::StateChip => MedKind::StateChip,
                Kind::Results => MedKind::Results,
                Kind::StateTimeline => MedKind::StateTimeline,
                Kind::Timeline => MedKind::Timeline,
                Kind::EventCounter => MedKind::EventCounter,
                Kind::ImageW => MedKind::Image,
                Kind::Cine => MedKind::Cine,
                Kind::MMode => MedKind::MMode,
                Kind::Caliper => MedKind::Caliper,
                Kind::Annotate => MedKind::Annotate,
                Kind::Thumbs => MedKind::Thumbs,
                Kind::VideoW => MedKind::Video,
                Kind::MarGrid => MedKind::MarGrid,
                _ => continue,
            };
            let src = n.attr("src").unwrap_or("");
            let parsed = super::medical_policy::parse_src(src)
                .map(|r| (super::medical_policy::bed_index(&r), String::from(r.id)));
            let bed = parsed.as_ref().map_or(0, |(b, _)| *b);
            // Index and catalog entry from the catalog itself (a bed with no
            // slot yet still binds, and lights up when its sim starts); the
            // wave head from the bed's own bus when it has one.
            let (bus, sig, head) = parsed
                .and_then(|(bed, id)| {
                    super::vitals::with_buses(|buses, c| {
                        let i = c.signals.iter().position(|s| s.id == id)?;
                        let head = buses
                            .get(bed)
                            .copied()
                            .flatten()
                            .map_or(0, |b| b.wave_head(i));
                        Some((Some(i), c.signals.get(i).cloned(), head))
                    })
                    .flatten()
                })
                .unwrap_or((None, None, 0));
            // `video` with the det layer: `label=` is the box label fields,
            // never the pane title (Task 11 fix round 1).
            let label = n
                .attr("label")
                .filter(|_| !(kind == MedKind::Video && video_det_layer(n)))
                .map(String::from)
                .or_else(|| sig.as_ref().map(|s| s.label.clone()))
                .unwrap_or_else(|| {
                    String::from(if kind == MedKind::Video && src == DETECT_SRC {
                        "Detector input"
                    } else if kind == MedKind::Video && src == LIVE_SRC {
                        "Live picture (analysed frames)"
                    } else {
                        src
                    })
                });
            let color = clinical_color(
                n.attr("color")
                    .or_else(|| sig.as_ref().map(|s| s.color.as_str()))
                    .unwrap_or("gray"),
                opts.high_contrast,
            );
            let mut view = sig.as_ref().map_or_else(UnitView::default, |s| du.view(s));
            if let Some(d) = n.attr("digits").and_then(|d| d.parse::<u8>().ok()) {
                view = view.with_doc_digits(d);
            }
            // Same reader the policy check used; `load` already refused a
            // document whose limits it could not read (I1).
            let x10 = |k: &str| doc_limit_x10(n, k).ok().flatten();
            // The operator's tightening for this signal (settings design):
            // a merge input, never a rewrite of the catalog or the document.
            let ov = match (&sig, kind) {
                (Some(s), MedKind::Vital) => settings.limit_override(&s.id, None),
                _ => (None, None),
            };
            // ECG leads may be forced to 50 mm/s by the operator; any other
            // wave keeps the document's speed.
            let wave_speed = effective_wave_speed(
                speed_x100(n.attr("speed")),
                sig.as_ref().map_or("", |s| s.color.as_str()),
                opts.ecg_speed_force_x100,
            );
            let part_over: Vec<(Option<i32>, Option<i32>)> = match (&sig, kind) {
                (Some(s), MedKind::Group) => s
                    .parts
                    .iter()
                    .map(|p| settings.limit_override(&s.id, Some(p)))
                    .collect(),
                _ => Vec::new(),
            };
            let group_layout = match n.attr("layout") {
                Some("bp") => "bp",
                Some("pair") => "pair",
                Some("triple") => "triple",
                _ => sig.as_ref().map_or("triple", |s| {
                    super::vitals_bus::default_group_layout(&s.parts)
                }),
            };
            let is_wave = kind == MedKind::Wave;
            let rect = app.layout().rects.get(idx).copied().unwrap_or_default();
            let ext = if kind.is_p2a() {
                super::vitals::with_buses(|_, c| bind_ext(n, kind, c, &ctx, rect))
                    .unwrap_or_default()
            } else {
                Ext::default()
            };
            let initial = ext.lines.join("\n");
            widgets.push(MedWidget {
                idx,
                kind,
                bed,
                bus,
                sig,
                label,
                color,
                view,
                large: opts.text_large,
                doc_lo: merge_lo(x10("lo"), ov.0),
                doc_hi: merge_hi(x10("hi"), ov.1),
                part_over,
                group_layout,
                seq: 0,
                quality: Quality::Disconnected,
                shown: String::from("---"),
                note: String::from(quality_tag(Quality::Disconnected)),
                value_color: MED_HINT,
                note_color: MED_TEXT,
                speed_x100: wave_speed,
                last_abs: head,
                drawn: 0,
                col_abs: 0,
                cursor: 0,
                last_y: 0,
                buf: if is_wave {
                    vec![0; WAVE_READ_MAX]
                } else {
                    Vec::new()
                },
                pending: 0,
                wave_full: false,
                ext,
            });
            if kind.is_p2a() {
                if let Some(w) = widgets.last_mut() {
                    // What the widget shows before its first refresh: the
                    // table header / `---`, never a blank.
                    w.shown = initial;
                    w.note = String::new();
                }
            }
        }
        Medical {
            widgets,
            monitoring,
            simulated: false,
            unverified: false,
            footer_dirty: false,
            chrome: Chrome::default(),
            alarms: Vec::new(),
            dev_units: Vec::new(),
            dev_frame: 0,
            dev_owner: 0,
        }
    }

    fn find(&self, idx: usize) -> Option<usize> {
        self.widgets.iter().position(|w| w.idx == idx)
    }

    /// What a bound widget displays (`ui.get`); `None` for other nodes and
    /// for `alarm_bar` (it has no id and no single value).
    fn shown(&self, idx: usize) -> Option<String> {
        let w = &self.widgets[self.find(idx)?];
        (w.kind != MedKind::AlarmBar).then(|| w.shown.clone())
    }

    /// What the Python renderer shows for medical node `idx`: `shown`, then
    /// for `vital`/`vital_group` the note line after a `\n` - the quality
    /// tag (`NO SIGNAL` / `LEAD OFF`) or the limit in text (final review E2,
    /// 2026-11-04: `---` alone, or a colour-only alarm, broke the Global
    /// Constraints on that renderer).  `alarm_bar`: the active entries
    /// joined by `; `.  All through `display_safe`, like the native draw.
    fn view_value(&self, idx: usize) -> Option<String> {
        let w = &self.widgets[self.find(idx)?];
        if w.kind == MedKind::AlarmBar {
            let texts: Vec<&str> = self.alarms.iter().map(|(_, t)| t.as_str()).collect();
            return Some(display_safe(&texts.join("; ")));
        }
        if w.kind != MedKind::Wave && !w.note.is_empty() {
            return Some(display_safe(&alloc::format!("{}\n{}", w.shown, w.note)));
        }
        Some(w.shown.clone())
    }

    /// The footer line both renderers draw.  The middle dot comes from the
    /// Unifont blob; an image without it painted a notdef box (QEMU
    /// screenshot 2026-11-04), so it goes through the same `display_safe`
    /// mapping as every other medical text (final review I5) rather than an
    /// ad-hoc per-glyph lookup here.
    fn footer_text(&self) -> String {
        let mut t = String::from(FOOTER_TEXT);
        if self.simulated {
            if super::vitals::demo_active() {
                t.push_str(FOOTER_DEMO);
            }
            t.push_str(FOOTER_SIM);
        }
        if self.unverified {
            t.push_str(FOOTER_UNVERIFIED);
        }
        display_safe(&t)
    }

    /// Advance the simulator, then copy what changed out of the bus and mark
    /// those widgets dirty in `app`.  Waves copy their new samples only when
    /// drawing natively (the Python renderer does not draw traces).
    #[allow(clippy::too_many_lines)]
    fn refresh(&mut self, app: &mut App, native: bool, now: u32) {
        super::vitals::advance(now);
        // Demo video stream (2026-11-21): driven here, on the GUI thread,
        // right after the simulator moved the script clock.  Never from a
        // second core (SP1), and outside the vitals lock.
        // Only a window that SHOWS the stream produces it (final review I8):
        // a vitals-only preset over an endoscopy scenario must not take the
        // stream buffers or spend render and RGA2 time beside the vitals.
        let src = super::vitals::stream_source().filter(|s| {
            self.widgets.iter().any(|w| {
                w.kind == MedKind::Video
                    && w.ext
                        .cols
                        .first()
                        .is_some_and(|c| c.bed == s.bed && c.sig == Some(s.cat_idx))
            })
        });
        super::demo_stream_hd::tick(super::demo_stream_hd::now_us(), src);
        let mut dirty: Vec<usize> = Vec::new();
        // Safety link: what the safety MCU last said, copied BEFORE the
        // vitals lock (lock order: link service, then VITALS).
        #[cfg(feature = "safety-link")]
        let dev = super::safety_link_svc::view_snapshot();
        // (widget position, numerics-block entries its tile covers).
        let mut dev_marks: Vec<(usize, u16)> = Vec::new();
        let mut dev_units: Vec<Option<String>> = core::mem::take(&mut self.dev_units);
        dev_units.resize(self.widgets.len(), None);
        let widgets = &mut self.widgets;
        let res = super::vitals::with_buses(|buses, _cat| {
            let mut sim = false;
            let mut alarms: Vec<(Prio, String)> = Vec::new();
            for (k, w) in widgets.iter_mut().enumerate() {
                if w.kind.is_p2a() {
                    continue;
                }
                let (Some(i), Some(sig)) = (w.bus, w.sig.as_ref()) else {
                    continue;
                };
                // No slot for this bed (never had a source): the widget keeps
                // its bound Disconnected state (`---` / NO SIGNAL).
                let Some(bus) = buses.get(w.bed).copied().flatten() else {
                    continue;
                };
                if bus.origin(i) == Some(Origin::Sim) {
                    sim = true;
                }
                match w.kind {
                    // Phase-2a kinds were skipped above.
                    MedKind::AlarmBar
                    | MedKind::Trend
                    | MedKind::TrendTable
                    | MedKind::Events
                    | MedKind::CaseTimer
                    | MedKind::NibpCycle
                    | MedKind::Infusion
                    | MedKind::FluidBalance
                    | MedKind::BedGrid
                    // Phase 3: refreshed in the second pass (`refresh_p2a`).
                    | MedKind::WaveStack
                    | MedKind::TwelveLead
                    | MedKind::Strip
                    | MedKind::Spectrogram
                    | MedKind::LoopXY
                    | MedKind::Scatter
                    | MedKind::Histogram
                    | MedKind::BarRange
                    | MedKind::Delta
                    | MedKind::StateChip
                    | MedKind::Results
                    | MedKind::StateTimeline
                    | MedKind::Timeline
                    | MedKind::EventCounter
                    // Phase 4: refreshed in the second pass.
                    | MedKind::Image
                    | MedKind::Cine
                    | MedKind::MMode
                    | MedKind::Caliper
                    | MedKind::Annotate
                    | MedKind::Thumbs
                    | MedKind::Video
                    | MedKind::MarGrid => {}
                    MedKind::Vital | MedKind::Group => {
                        let mut vals = [0i32; 8];
                        let r = if w.kind == MedKind::Vital {
                            bus.numeric(i, now)
                        } else {
                            bus.group(i, now, &mut vals)
                        };
                        #[cfg(feature = "safety-link")]
                        let dev_tile = dev_tile_for(dev.as_ref(), w, sig);
                        #[cfg(not(feature = "safety-link"))]
                        let dev_tile: Option<DevTile> = None;
                        let mut quality = r.quality;
                        let mut unit: Option<String> = None;
                        let (shown, note, vcolor, ncolor);
                        if let Some(t) = dev_tile {
                            // The MCU's strings, verbatim; no host limit
                            // evaluation, no host formatting.
                            dev_marks.push((k, t.mask));
                            shown = t.shown;
                            note = t.note;
                            vcolor = t.vcolor;
                            ncolor = t.ncolor;
                            quality = t.quality;
                            unit = t.unit;
                        } else if r.quality == Quality::Ok {
                            // Most severe violation across the value (vital)
                            // or each named part (group).
                            let mut worst: Option<(Violation, String, i32)> = None;
                            let mut consider = |v: Option<Violation>, name: String, val: i32| {
                                if let Some(v) = v {
                                    if worst.as_ref().is_none_or(|(b, _, _)| v.prio > b.prio) {
                                        worst = Some((v, name, val));
                                    }
                                }
                            };
                            if w.kind == MedKind::Vital {
                                consider(
                                    violation_from(
                                        r.origin, &sig.limits, None, r.value, w.doc_lo, w.doc_hi,
                                    ),
                                    w.label.clone(),
                                    r.value,
                                );
                                shown = fmt_view(r.value, &w.view);
                            } else {
                                for (k, part) in sig.parts.iter().enumerate().take(vals.len()) {
                                    let name =
                                        alloc::format!("{} {}", w.label, part.to_ascii_uppercase());
                                    consider(
                                        violation_from(
                                            r.origin,
                                            &sig.limits,
                                            Some(part),
                                            vals[k],
                                            w.part_over.get(k).and_then(|o| o.0),
                                            w.part_over.get(k).and_then(|o| o.1),
                                        ),
                                        name,
                                        vals[k],
                                    );
                                }
                                shown =
                                    super::vitals_bus::group_text(w.group_layout, &vals, &w.view);
                            }
                            if let Some((v, name, val)) = worst {
                                note = limit_note(&name, val, &w.view, v);
                                vcolor = prio_color(v.prio);
                                ncolor = prio_color(v.prio);
                                alarms.push((v.prio, alarm_text(&name, val, &w.view, v)));
                            } else {
                                note = String::new();
                                vcolor = w.color;
                                ncolor = MED_TEXT;
                            }
                        } else {
                            shown = String::from("---");
                            note = String::from(quality_tag(r.quality));
                            vcolor = MED_HINT;
                            ncolor = MED_TEXT;
                        }
                        let seq = bus.seq(i);
                        let unit_changed = dev_units.get(k).is_some_and(|u| *u != unit);
                        if unit_changed {
                            if let Some(slot) = dev_units.get_mut(k) {
                                *slot = unit;
                            }
                        }
                        if shown != w.shown
                            || note != w.note
                            || vcolor != w.value_color
                            || unit_changed
                        {
                            w.shown = shown;
                            w.note = note;
                            w.value_color = vcolor;
                            w.note_color = ncolor;
                            dirty.push(w.idx);
                        }
                        w.seq = seq;
                        w.quality = quality;
                    }
                    MedKind::Wave => {
                        let q = bus.wave_quality(i, now);
                        let head = bus.wave_head(i);
                        if head < w.last_abs {
                            // The bus was re-allocated (`vitals sim start`):
                            // restart the sweep from the new stream.
                            w.last_abs = head;
                            w.wave_full = true;
                        }
                        if q != w.quality {
                            w.quality = q;
                            w.wave_full = true;
                        }
                        let shown = if q == Quality::Ok && head > 0 {
                            let mut one = [0i16; 1];
                            let r = bus.wave_read(i, head - 1, &mut one);
                            if r.n == 1 {
                                wave_shown_text(one[0], sig.range, &w.view)
                            } else {
                                String::from("---")
                            }
                        } else {
                            String::from("---")
                        };
                        w.shown = shown;
                        if native && q == Quality::Ok && !w.wave_full && head > w.last_abs {
                            let r = bus.wave_read(i, w.last_abs, &mut w.buf);
                            w.pending = r.n;
                            w.last_abs += r.skipped + r.n as u64;
                            if r.n > 0 {
                                dirty.push(w.idx);
                            }
                        } else {
                            w.pending = 0;
                            w.last_abs = head;
                        }
                        if w.wave_full {
                            dirty.push(w.idx);
                            // Only the native box draw consumes the flag; the
                            // Python renderer repaints its static box once
                            // per change, not on every poll (fix round 1).
                            if !native {
                                w.wave_full = false;
                            }
                        }
                        w.seq = bus.seq(i);
                    }
                }
            }
            (sim, alarms)
        });
        self.dev_units = dev_units;
        let Some((sim1, mut alarms)) = res else {
            return;
        };
        let sim = refresh_p2a(&mut self.widgets, &mut dirty) || sim1;
        // Most severe first; equal priorities keep document order.
        alarms.sort_by_key(|a| core::cmp::Reverse(a.0));
        // Safety link: the MCU's alarm list goes FIRST and in the MCU's
        // order (the display token is defined over that order); the host
        // adds, sorts and drops nothing in it.  A list that is not current
        // is replaced by one host status line, never shown as if current.
        // Only on a screen that shows the local bed: the MCU's alarms are
        // the local patient's and carry no bed label, so a screen of other
        // beds (a central station) must not show them (final review I4).
        #[cfg(feature = "safety-link")]
        let local_bed = self.widgets.iter().any(|w| w.bus.is_some() && w.bed == 0);
        #[cfg(feature = "safety-link")]
        let dev_alarm_count = match dev.as_ref().filter(|_| local_bed) {
            Some(view) if view.alarms_current() => {
                let mcu: Vec<(Prio, String)> = view
                    .alarms
                    .iter()
                    .map(|a| {
                        let prio = match a.priority {
                            3 => Prio::High,
                            2 => Prio::Med,
                            _ => Prio::Low,
                        };
                        (prio, a.text.clone())
                    })
                    .collect();
                let n = mcu.len();
                alarms.splice(0..0, mcu);
                n
            }
            Some(_) => {
                alarms.insert(
                    0,
                    (Prio::High, String::from(super::safety_host::NO_DATA_TEXT)),
                );
                0
            }
            None => 0,
        };
        if alarms != self.alarms {
            self.alarms = alarms;
            dirty.extend(
                self.widgets
                    .iter()
                    .filter(|w| w.kind == MedKind::AlarmBar)
                    .map(|w| w.idx),
            );
        }
        if sim != self.simulated {
            self.simulated = sim;
            self.footer_dirty = true;
        }
        // Operator-connected sensor on ANY bed (not only the beds this window
        // binds, on purpose: the tag errs towards showing).
        let unverified = super::vitals::with_buses(|buses, _| {
            buses
                .iter()
                .flatten()
                .any(|b| super::vitals_bus::Bus::has_sensor(b))
        })
        .unwrap_or(false);
        if unverified != self.unverified {
            self.unverified = unverified;
            self.footer_dirty = true;
        }
        // Safety link: tell the MCU what this refresh hands the renderer.
        #[cfg(feature = "safety-link")]
        if let Some(view) = dev.as_ref() {
            self.report_to_mcu(app, native, view, &dev_marks, dev_alarm_count);
        }
        #[cfg(not(feature = "safety-link"))]
        let _ = (&dev_marks, native);
        for idx in dirty {
            app.mark_dirty(idx);
        }
    }

    /// The render report for the safety MCU's host watch (design 2026-11-21
    /// section 4.5).  It claims an entry only when the SAME fit functions the
    /// draw uses say it is drawn whole: a value that falls back to `###`, a
    /// tile or alarm bar scrolled out of its clip, or an alarm that does not
    /// fit the bar is not claimed, and the MCU then raises its
    /// display-failure alarm instead of trusting a screen that differs from
    /// the token.  Nothing is reported from a window a Python renderer draws
    /// (this engine cannot vouch for it), so its frame counter stands still.
    /// A screen with no device tile and no alarm bar reports nothing either,
    /// and one window owns the report at a time (`HostLink::set_report`), so
    /// a second window cannot overwrite a monitoring window's report or keep
    /// the frame counter moving for it.  When this window stops refreshing
    /// (closed, frozen) its report lapses after `REPORT_FRESH_MS`.
    ///
    /// Not covered: another window drawn over this one (the window manager's
    /// occlusion is not tracked), and pixels after the renderer (system
    /// design section 9; bounded by the MCU's own trusted display).
    #[cfg(feature = "safety-link")]
    fn report_to_mcu(
        &mut self,
        app: &App,
        native: bool,
        view: &super::safety_host::DeviceView,
        dev_marks: &[(usize, u16)],
        dev_alarm_count: usize,
    ) {
        let bar = self.widgets.iter().find(|w| w.kind == MedKind::AlarmBar);
        if !native || (dev_marks.is_empty() && bar.is_none()) {
            return;
        }
        let visible = |idx: usize| -> Option<Rect> {
            let r = *app.layout().rects.get(idx)?;
            match clip_of(app, idx) {
                Some(clip) if r.y < clip.y || r.y + r.h > clip.y + clip.h => None,
                _ => Some(r),
            }
        };
        let tiles: Vec<super::safety_host::TileFit> = dev_marks
            .iter()
            .map(|&(k, mask)| super::safety_host::TileFit {
                mask,
                drawn_whole: self.widgets.get(k).is_some_and(|w| {
                    visible(w.idx).is_some_and(|r| vital_scale(w, r, app).is_some())
                }),
            })
            .collect();
        // `dev_alarm_count` is 0 when the MCU's list is not on this bar.
        let bar_fitted = bar
            .and_then(|b| visible(b.idx))
            .map(|r| alarm_bar_shown(&self.alarms, r).min(dev_alarm_count));
        self.dev_frame = self.dev_frame.wrapping_add(1);
        if self.dev_owner == 0 {
            self.dev_owner = super::safety_link_svc::new_report_owner();
        }
        super::safety_link_svc::set_report(
            self.dev_owner,
            super::safety_host::build_report(view, &tiles, bar_fitted, self.dev_frame),
        );
    }

    /// Draw medical node `idx`; `false` when it is not one (caller draws it).
    fn draw(&mut self, app: &App, idx: usize, partial: bool) -> bool {
        let Some(k) = self.find(idx) else {
            return false;
        };
        let Some(&r) = app.layout().rects.get(idx) else {
            return true;
        };
        if let Some(clip) = clip_of(app, idx) {
            if r.y < clip.y || r.y + r.h > clip.y + clip.h {
                return true;
            }
        }
        let alarms = &self.alarms;
        let w = &mut self.widgets[k];
        match w.kind {
            MedKind::Wave => {
                if partial && !w.wave_full {
                    draw_wave_columns(w, wave_plot(r));
                } else {
                    draw_wave_box(w, r);
                }
            }
            MedKind::Vital | MedKind::Group => {
                draw_vital(w, r, app, self.dev_units.get(k).and_then(|u| u.as_deref()));
            }
            MedKind::AlarmBar => draw_alarm_bar(alarms, r),
            MedKind::Trend => draw_trend(w, r),
            MedKind::TrendTable => draw_table(w, r),
            MedKind::Events => draw_events(w, r),
            MedKind::CaseTimer => draw_case_timer(w, r),
            MedKind::NibpCycle => draw_nibp_cycle(w, r),
            MedKind::Infusion => draw_infusion(w, r),
            MedKind::FluidBalance => draw_fluid(w, r),
            MedKind::BedGrid => draw_bed_grid(w, r),
            // Phase 3.
            MedKind::WaveStack => draw_wave_stack(w, r, partial),
            MedKind::TwelveLead => draw_twelve_lead(w, r),
            MedKind::Strip => draw_strip(w, r),
            MedKind::Spectrogram => draw_spectrogram(w, r),
            MedKind::LoopXY => draw_loop_xy(w, r),
            MedKind::Scatter => draw_scatter(w, r),
            MedKind::Histogram => draw_histogram(w, r),
            MedKind::BarRange => draw_bar_range(w, r),
            MedKind::Delta => draw_delta(w, r, app),
            MedKind::StateChip => draw_state_chip(w, r),
            MedKind::Results => draw_results(w, r),
            MedKind::StateTimeline => draw_state_timeline(w, r),
            MedKind::Timeline => draw_timeline(w, r),
            MedKind::EventCounter => draw_event_counter(w, r),
            // Phase 4.
            MedKind::Video if w.ext.live.is_some() => draw_live(w, r, partial),
            MedKind::Image | MedKind::Cine | MedKind::Video => draw_image(w, r),
            MedKind::MMode => draw_mmode(w, r),
            MedKind::Caliper => draw_caliper(w, r),
            MedKind::Annotate => draw_annotate(w, r, app),
            MedKind::Thumbs => draw_thumbs(w, r),
            MedKind::MarGrid => draw_mar_grid(w, r),
        }
        true
    }

    fn draw_footer(&self, _app: &App) {
        // Degraded final review I-1 (2026-11-27): the footer band and the
        // places of its text and of the storage-OFF / alarm-limit labels
        // come from `ui_layout::chrome`, planned for the worst-case text
        // (DEMO + SIMULATED): the fixed text — the DEMO/SIMULATED tag above
        // all — is never cut or covered; the labels go beside it, right of
        // the title, or onto a second footer row.
        let Some(f) = self.chrome.footer else {
            return;
        };
        fill(f, MED_BG);
        if let Some(r) = self.chrome.footer_text {
            text(r.x, r.y, &self.footer_text(), MED_HINT, 1, r.w);
        }
        draw_status_labels(&self.chrome);
    }
}

/// Whole wave box: background, label line (label, range, unit, speed), the
/// scale bar, and either an empty plot (sweep restarts at the left) or
/// `---` plus the quality tag.
fn draw_wave_box(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    let plot = wave_plot(r);
    let range = w.sig.as_ref().map_or((0, 0), |s| s.range);
    let speed = match w.speed_x100 {
        5000 => "50",
        1250 => "12.5",
        625 => "6.25",
        _ => "25",
    };
    let head = alloc::format!(
        "{}  {}  {} mm/s",
        w.label,
        wave_range_text(range, &w.view),
        speed
    );
    med_text(r.x + 4, r.y + 2, &head, w.color, 1, r.w - 8);
    // Scale bar: the full catalog range, with end ticks.
    fill(
        Rect {
            x: r.x + 3,
            y: plot.y,
            w: 2,
            h: plot.h,
        },
        MED_HINT,
    );
    for y in [plot.y, plot.y + plot.h - 2] {
        fill(
            Rect {
                x: r.x + 3,
                y,
                w: 6,
                h: 2,
            },
            MED_HINT,
        );
    }
    w.drawn = 0;
    w.col_abs = 0;
    w.cursor = 0;
    w.last_y = plot.y + plot.h / 2;
    w.pending = 0;
    w.wave_full = false;
    if w.quality != Quality::Ok {
        let tag = alloc::format!("---  {}", quality_tag(w.quality));
        let ch = metrics().char_h;
        med_text(
            plot.x + 8,
            plot.y + (plot.h - 2 * ch) / 2,
            &tag,
            MED_TEXT,
            2,
            plot.w - 16,
        );
    }
}

/// The new samples only: each sample advances the sweep by
/// `wave_px(drawn) - col_abs` columns (fractional columns accumulate
/// exactly); every column entered is cleared together with the column
/// `WAVE_ERASE_GAP` ahead of it, then the trace segment is drawn into it.
fn draw_wave_columns(w: &mut MedWidget, plot: Rect) {
    let n = core::mem::take(&mut w.pending);
    if plot.w <= 0 || plot.h <= 0 || n == 0 {
        return;
    }
    let rate = w.sig.as_ref().map_or(1, |s| s.rate_hz).max(1);
    let gap = WAVE_ERASE_GAP.min(plot.w - 1);
    // `wave_px` is exact every `100 * rate` samples (`speed * px_per_mm`
    // columns): rebase there so the counters never overflow.
    let period = 100 * u64::from(rate);
    let period_px = u64::from(w.speed_x100) * u64::from(WAVE_PX_PER_MM);
    for k in 0..n {
        let y = wave_y(plot, w.buf[k]);
        w.drawn += 1;
        let target = u64::from(wave_px(w.drawn, rate, w.speed_x100, WAVE_PX_PER_MM));
        if target <= w.col_abs {
            if w.col_abs > 0 {
                let c = (w.cursor + plot.w - 1) % plot.w;
                span(plot.x + c, w.last_y, y, w.color);
            }
            w.last_y = y;
        } else {
            let steps = target - w.col_abs;
            let y0 = w.last_y;
            let mut prev = y0;
            for j in 0..steps {
                let c = w.cursor;
                let col = |cx: i32| Rect {
                    x: plot.x + cx,
                    y: plot.y,
                    w: 1,
                    h: plot.h,
                };
                fill(col(c), MED_BG);
                if gap > 0 {
                    fill(col((c + gap) % plot.w), MED_BG);
                }
                let frac = i64::try_from(j + 1).unwrap_or(1);
                let tot = i64::try_from(steps).unwrap_or(1);
                let yc = i64::from(y0) + i64::from(y - y0) * frac / tot;
                let yc = i32::try_from(yc).unwrap_or(y);
                span(plot.x + c, prev, yc, w.color);
                prev = yc;
                w.cursor = (c + 1) % plot.w;
            }
            w.col_abs = target;
            w.last_y = y;
        }
        if w.drawn >= period && w.col_abs >= period_px {
            w.drawn -= period;
            w.col_abs -= period_px;
        }
    }
}

/// `vital` / `vital_group` box: label (top left), unit (top right), the value
/// large in the signal's colour (alarm colour when out of range, `---` when
/// not `Ok`), and the note line: the limit in text, or the quality tag.
/// The value is never cut (final review I3): its scale steps down
/// (`value_scales`) until the whole text fits, and `###` stands in when not
/// even scale 1 does - a partial `120/80 (9` would misreport the MAP.
/// The scale a tile's value is drawn at, or `None` when not even scale 1
/// fits and `###` stands in.  One function for the draw and for the safety
/// link's render report, so the report cannot claim a value the draw cut.
fn vital_scale(w: &MedWidget, r: Rect, app: &App) -> Option<usize> {
    let big = app
        .doc()
        .nodes
        .get(w.idx)
        .is_some_and(|n| n.attr("size") == Some("l"))
        || w.large;
    let width = |t: &str, sc: usize| {
        i32::try_from(crate::kernel::font::str_width(t, sc)).unwrap_or(i32::MAX)
    };
    fit_scale(&w.shown, r.w - 16, &value_scales_for(big, r.h), width)
}

/// `dev_unit`: the safety MCU's unit string for a device-driven tile (drawn
/// instead of the host's display unit: the MCU formatted the value).
fn draw_vital(w: &MedWidget, r: Rect, app: &App, dev_unit: Option<&str>) {
    crate::drivers::vga::fill_rounded_rect(u(r.x), u(r.y), u(r.w), u(r.h), 8, MED_PANEL);
    let ch = metrics().char_h;
    med_text(r.x + 8, r.y + 4, &w.label, w.color, 2, r.w - 16);
    let unit = match dev_unit {
        Some(unit) => Some(display_safe(unit)),
        None => w.sig.as_ref().map(|_| display_safe(w.view.label())),
    };
    if let Some(unit) = unit {
        let uw = i32::try_from(crate::kernel::font::str_width(&unit, 1)).unwrap_or(0);
        text(r.x + r.w - 8 - uw, r.y + 8, &unit, MED_HINT, 1, uw);
    }
    let max_w = r.w - 16;
    let (shown, scale) = match vital_scale(w, r, app) {
        Some(sc) => (w.shown.as_str(), sc),
        None => ("###", 1),
    };
    let vy = r.y + 2 * ch + 12;
    text(r.x + 8, vy, shown, w.value_color, scale, max_w);
    let value_bottom = vy + ch * i32::try_from(scale).unwrap_or(1) + 2;
    draw_note_below(
        &w.note,
        w.note_color,
        r.x + 8,
        value_bottom,
        r.y + r.h - 6,
        max_w,
    );
}

/// The note line under a value, never cut and never over it (phase-2a Task
/// 1 + Task 6 carry-in: in a 120 px box a scale-3 value and a scale-2 note
/// overlapped by 10 px): the largest scale (2, 1) whose whole text fits both
/// the width and the rows between `top` and `bottom`, else `LIMIT` (the
/// alarm bar, or the tile's own colour, has the full text), else nothing.
fn draw_note_below(note: &str, color: u32, x: i32, top: i32, bottom: i32, max_w: i32) {
    if note.is_empty() {
        return;
    }
    let ch = metrics().char_h;
    let width = |t: &str, sc: usize| {
        i32::try_from(crate::kernel::font::str_width(t, sc)).unwrap_or(i32::MAX)
    };
    let safe = display_safe(note);
    let pick = |t: &str| super::vitals_bus::note_below(top, bottom, ch, |sc| width(t, sc) <= max_w);
    let (t, sc) = match pick(&safe) {
        Some(sc) => (safe.as_str(), sc),
        None => match pick("LIMIT") {
            Some(_) => ("LIMIT", 1),
            None => return,
        },
    };
    let nh = ch * i32::try_from(sc).unwrap_or(1);
    text(x, bottom - nh, t, color, sc, max_w);
}

/// Banner: active limit violations, most severe first, in their colours,
/// `SpO2 LOW 86 < 90` style; a quiet bar says so in grey.  An entry is drawn
/// whole or not at all and the rest are counted in `+N more` (final review
/// I4: a clipped entry misquoted its limit).
/// Gap between alarm-bar entries, px.
const ALARM_GAP: i32 = 32;

/// How many of `alarms` the bar in `r` draws whole.  One function for the
/// draw and for the safety link's render report.
fn alarm_bar_shown(alarms: &[(Prio, String)], r: Rect) -> usize {
    let texts: Vec<String> = alarms.iter().map(|(_, t)| display_safe(t)).collect();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    let width = |t: &str| i32::try_from(crate::kernel::font::str_width(t, 2)).unwrap_or(i32::MAX);
    alarm_fit(&refs, r.w - 16, ALARM_GAP, width)
}

fn draw_alarm_bar(alarms: &[(Prio, String)], r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    if alarms.is_empty() {
        text(
            r.x + 8,
            r.y + (r.h - ch) / 2,
            "no limit violations",
            MED_HINT,
            1,
            r.w - 16,
        );
        return;
    }
    let texts: Vec<String> = alarms.iter().map(|(_, t)| display_safe(t)).collect();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    let width = |t: &str| i32::try_from(crate::kernel::font::str_width(t, 2)).unwrap_or(i32::MAX);
    let shown = alarm_bar_shown(alarms, r);
    let mut x = r.x + 8;
    let y = r.y + (r.h - 2 * ch) / 2;
    for (k, t) in refs.iter().enumerate().take(shown) {
        text(x, y, t, prio_color(alarms[k].0), 2, width(t));
        x += width(t) + ALARM_GAP;
    }
    if shown < refs.len() {
        let more = more_text(refs.len() - shown);
        text(x, y, &more, MED_TEXT, 2, r.x + r.w - 8 - x);
    }
}

// ── Phase 2a monitoring widgets (2026-11-04, medical GUI phase 2a, Task 6) ──
//
// `trend`, `trend_table`, `events`, `case_timer`, `nibp_cycle`, `infusion`,
// `fluid_balance` and `bed_grid` read the per-bed trend, event log and bus
// through ONE `vitals::with_beds` lock per poll (`refresh_p2a`); drawing runs
// after it, without the lock (SP1).  Partial redraw: a trend / table is
// re-copied and redrawn only when its trend head advanced (every 5 s) or an
// event was pushed; the text widgets recompute at most once per second and
// redraw only when their text changed.  Pure strings and geometry live in
// `vitals_bus` / `vitals_events` (host-tested).

use super::medical_catalog::{Catalog, SignalKind};
use super::ui_markup::{list_items, Handler};
use super::ui_runtime::{KEY_BACKSPACE, KEY_ENTER, KEY_ESC, KEY_TAB};
use super::vitals::{BedRef, MAX_BEDS};
use super::vitals_bus::{
    bed_tile_lines, fluid_line, infusion_text, table_head, trend_columns, trend_points,
    trend_row_text, trend_scale, trend_time_label, Reading,
};
use super::vitals_events::{countdown_text, elapsed_text, nibp_next_text, timer_start};
use super::vitals_trend::{GAP, TREND_PERIOD_MS};

/// Dim fill of a trend's limit band.
const MED_BAND: u32 = 0xFF1C_2A38;
const MED_BUTTON: u32 = 0xFF26_3240;
const MED_FOCUS: u32 = 0xFF44_8AFF;
/// Gap between event buttons and between bed tiles.
const P2A_GAP: i32 = 8;
/// Typed intake digits (`fluid_balance` IN mL): up to 999 999 mL.
const FLUID_IN_MAX: usize = 6;

type Beds<'a> = [Option<BedRef<'a>>; MAX_BEDS];

/// One signal a phase-2a widget binds.
#[derive(Clone, Default)]
struct Col {
    bed: usize,
    /// Catalog / bus index; `None` = unknown signal (reads `---`).
    sig: Option<usize>,
    /// Trend series part: a group trends its last part (MAP).
    part: usize,
    /// Resolved display unit of the bound signal.
    view: UnitView,
    label: String,
    /// Group signal (read with `Bus::group`; trended by its last part).
    group: bool,
    /// `fluid_balance`: the unit is a volume (`mL`), so the value sums into
    /// OUT.  A rate (`uo`, mL/h) is shown beside it, never summed: adding a
    /// rate to a volume would misreport the balance.
    volume: bool,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Tile {
    lines: [String; 3],
    phase: String,
    note_color: u32,
}

#[derive(Default)]
struct Ext {
    cols: Vec<Col>,
    label: String,
    /// trend: samples in the window, and its name for the header.
    window: usize,
    window_name: &'static str,
    /// trend_table: samples between rows, rows, minutes per row.
    every: usize,
    rows: usize,
    minutes: usize,
    /// Trend head (max over columns) at the last copy; `None` = never.
    head: Option<u64>,
    events_seen: usize,
    /// trend: the window, GAP-padded at the front, oldest first.
    /// trend_table: rows x cols, newest row first.
    buf: Vec<i32>,
    scratch: Vec<i32>,
    /// trend: (index into `buf`, first letter) per event in the window.
    marks: Vec<(usize, char)>,
    band: (Option<i32>, Option<i32>),
    cat_range: Option<(i32, i32)>,
    options: Vec<String>,
    timer: &'static str,
    seconds: Option<u32>,
    cycle_s: u32,
    fluid_in: String,
    focused: bool,
    beds: usize,
    grid_cols: usize,
    case_mode: bool,
    /// bed_grid: catalog indices of hr, spo2, nibp.
    grid_sigs: [Option<usize>; 3],
    /// Display units of the tile's hr / spo2 / nibp signals.
    grid_views: [UnitView; 3],
    /// Operator tightening: [hr, spo2, nibp parts in order].
    grid_over: Vec<(Option<i32>, Option<i32>)>,
    tiles: Vec<Tile>,
    last_sec: Option<u32>,
    force: bool,
    /// Initial display text (`shown` before the first refresh).
    lines: Vec<String>,
    due: bool,
    /// trend: the quality tag shown in the header while the newest sample
    /// is a gap or the signal is not `Ok` now (fix round 1: older data on
    /// screen with no text cue read as live); empty otherwise.
    tag: &'static str,
    // ── Phase 3 (2026-11-05) ──
    /// wave_stack / twelve_lead / loop: per-channel sweep state (strip uses
    /// `cols[0]` + `buf`).  Buffers are allocated at bind, never on the
    /// refresh hot path.
    ch_state: Vec<ChState>,
    /// scatter: the y series (x stays in `buf`).
    buf2: Vec<i32>,
    /// histogram: bin counts; state_timeline reuses `buf` (codes).
    bins: Vec<i32>,
    /// spectrogram: intensity ring, `bins` columns-then-bins; `spec_bins`
    /// rows per column; one column appended per second.
    spec: Vec<u8>,
    spec_bins: usize,
    spec_fmax: u16,
    spec_heat: bool,
    /// The bound wave's catalog rate (Hz), copied at bind.
    spec_rate: u32,
    /// results: the bus table copied at refresh (drawing never locks).
    table_rows: Vec<(String, String, String)>,
    /// bar_range: the target zone, x10.
    target: (Option<i32>, Option<i32>),
    /// timeline: (age s, first letter) per event in the window.
    tl: Vec<(u32, char)>,
    /// bar_range / state / results: the current value (x10) and its quality.
    num: i32,
    q: Quality,
    // ── Phase 4 (2026-11-05): frame-backed widgets ──
    /// The copied frame pixels (w*h grayscale), its geometry and seq.
    frame: Vec<u8>,
    frame_wh: (u16, u16),
    frame_seq: u32,
    /// cine: the last 8 frames (newest last); `cine_idx` replays them.
    cine_ring: Vec<Vec<u8>>,
    cine_idx: usize,
    /// cine replay cadence.
    fps_ms: u32,
    next_frame_ms: u32,
    /// thumbs: up to 6 recent frames.
    thumb_ring: Vec<Vec<u8>>,
    /// mmode: column history (each `frame_h` bytes), newest last, cap 300.
    mmode_ring: Vec<u8>,
    mmode_line: u8,
    /// annotate: the widget id it overlays and the note.
    annotate_target: String,
    annotate_note: String,
    /// caliper: (x1,y1,x2,y2) in percent + unit label.
    cal: (i32, i32, i32, i32),
    cal_unit: String,
    /// mar_grid (phase 5): per option, the ages (s) of matching events.
    mar: Vec<Vec<u32>>,
    /// Frame widgets (2026-11-07, endoscopy demos): colour map and the
    /// scripted AI-style overlay (`palette=gi|uro`, `ai=on`).  The overlay
    /// reads the frame number from the frame's seq, so it only exists for
    /// widgets that show the latest frame (video / image).
    palette: crate::kernel::endo_demo::Palette,
    ai: bool,
    /// Demo video stream (2026-11-21): what this `video` pane last drew of
    /// the stream - its frame counter, title text, whether the pane was
    /// clear, the plot rectangle (known only at draw time) and the mechanism
    /// and geometry used, so a redraw happens only when one of them changes.
    stream_on: bool,
    stream_seq: u32,
    stream_title: String,
    stream_clear: bool,
    stream_plot: Option<Rect>,
    stream_last: Option<(super::demo_stream_fmt::PaneKind, Rect)>,
    /// `fit=cover` (default contain); honoured only while a stream runs.
    stream_cover: bool,
    /// Real-time detection layers (`video ai=det,seg,txt`, 2026-12-09):
    /// config + every buffer the overlay needs, allocated once at bind.
    ai_ov: Option<alloc::boxed::Box<AiOverlay>>,
    /// `video src=detect` (Task 11 fix rounds 1-2): the picture is the frame
    /// the detection service's newest result was computed on, read together
    /// with that result (`det_svc::pair_into`), not a bus signal.
    det_src: bool,
    /// (seq, capture ms) of the picture + boxes pair on screen.
    det_held: Option<(u64, u64)>,
    /// `video src=live` (2026-12-10): the colour analysed frame with its own
    /// results (`live_pane_svc`); boxed, allocated at bind.
    live: Option<alloc::boxed::Box<super::live_pane_svc::LiveView>>,
}

/// Pointer position as the engine last read it (x << 16 | y); the demo
/// video pane uses it to keep the VOP2 overlay window - which sits above
/// the pointer - off while the pointer crosses the picture.
static POINTER_XY: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Size of the hardware cursor image (`vop2_rk3588::HWCURSOR_W/H`); the
/// hotspot is its top-left.
const POINTER_W: i32 = 64;
const POINTER_H: i32 = 128;

fn place_of(r: Rect) -> super::demo_stream_fmt::Place {
    super::demo_stream_fmt::Place {
        x: r.x,
        y: r.y,
        w: u32::try_from(r.w.max(0)).unwrap_or(0),
        h: u32::try_from(r.h.max(0)).unwrap_or(0),
    }
}

fn rect_of(p: super::demo_stream_fmt::Place) -> Rect {
    Rect {
        x: p.x,
        y: p.y,
        w: i32::try_from(p.w).unwrap_or(0),
        h: i32::try_from(p.h).unwrap_or(0),
    }
}

/// The stream this `video` widget is bound to, if one is running.
fn stream_view(w: &MedWidget) -> Option<super::demo_stream_hd::View> {
    if w.kind != MedKind::Video {
        return None;
    }
    let c = w.ext.cols.first()?;
    super::demo_stream_hd::running_for(c.bed, c.sig?)
}

fn stream_title(w: &MedWidget, v: &super::demo_stream_hd::View) -> String {
    use super::demo_stream_fmt as sf;
    let labels = if w.ext.ai {
        crate::kernel::endo_demo::finding_labels(v.style, v.frame_no)
    } else {
        [None; crate::kernel::endo_demo::MAX_FINDINGS]
    };
    // Tag first: truncation must never remove the rate or `DEMO`.
    sf::title(
        &sf::tag(v.format, v.shown_x10, v.path, v.source_1080),
        &w.label,
        &labels,
    )
}

fn stream_pane_clear(plot: Rect) -> bool {
    let xy = POINTER_XY.load(core::sync::atomic::Ordering::Relaxed);
    !super::demo_stream_fmt::pointer_over(
        (xy >> 16) as i32,
        (xy & 0xffff) as i32,
        POINTER_W,
        POINTER_H,
        place_of(plot),
    )
}

/// Does the stream give this `video` widget a reason to redraw?  On the
/// overlay path the display hardware shows the frames, so only a changed
/// title (rate, lesion labels) or the pointer entering / leaving the pane
/// does; on the blit paths every new stream frame does.
fn refresh_stream(w: &mut MedWidget) -> bool {
    let Some(v) = stream_view(w) else {
        if w.ext.stream_on {
            // The stream ended: back to the 10 fps bus frame, full repaint.
            w.ext.stream_on = false;
            w.ext.stream_last = None;
            return true;
        }
        return false;
    };
    let title = stream_title(w, &v);
    let clear = w.ext.stream_plot.is_none_or(stream_pane_clear);
    let on_overlay = matches!(
        w.ext.stream_last,
        Some((super::demo_stream_fmt::PaneKind::Overlay, _))
    ) && super::demo_stream_hd::ovl::on();
    let dirty = !w.ext.stream_on
        || title != w.ext.stream_title
        || clear != w.ext.stream_clear
        || (!on_overlay && v.seq != w.ext.stream_seq);
    w.ext.stream_on = true;
    w.ext.stream_seq = v.seq;
    w.ext.stream_clear = clear;
    dirty
}

/// Draw a `video` widget that shows the demo video stream (2026-11-21).
/// The mechanism is chosen per draw by `demo_stream_fmt::pane`; each one
/// falls back to the next when its hardware declines, ending at the CPU
/// upscale, so the pane always shows a picture.
fn draw_stream(w: &mut MedWidget, r: Rect, v: &super::demo_stream_hd::View) {
    use super::demo_stream_fmt::{self as sf, PaneKind};
    use super::demo_stream_hd as hd;
    let ch = metrics().char_h;
    let title = stream_title(w, v);
    fill(
        Rect {
            x: r.x,
            y: r.y,
            w: r.w,
            h: (ch + 4).min(r.h),
        },
        MED_BG,
    );
    med_text(r.x + 4, r.y + 2, &title, w.color, 1, r.w - 8);
    w.ext.stream_title = title;
    let plot = Rect {
        x: r.x + 4,
        y: r.y + ch + 4,
        w: (r.w - 8).max(0),
        h: (r.h - ch - 6).max(0),
    };
    w.ext.stream_plot = Some(plot);
    if plot.w < 2 || plot.h < 2 {
        return;
    }
    let clear = stream_pane_clear(plot);
    w.ext.stream_clear = clear;
    // No frame of this run / format is on a stream buffer yet (start, or a
    // format switch): black, never the buffer's previous content.
    if v.path != sf::Path::Simulated && v.front_pa == 0 {
        hd::ovl::hide();
        fill(plot, 0xFF00_0000);
        w.ext.stream_last = None;
        return;
    }
    let stream = v.format.res.dims();
    let overlay_ok = |s: sf::Place, d: sf::Place| hd::ovl::scale_ok(s.w, s.h, d.w, d.h);
    #[cfg(all(target_os = "none", feature = "rga-2d"))]
    let rga_ok =
        |s: sf::Place, d: sf::Place| crate::drivers::rga_rk3588::geometry_ok(s.w, s.h, d.w, d.h);
    #[cfg(not(all(target_os = "none", feature = "rga-2d")))]
    let rga_ok = |_: sf::Place, _: sf::Place| false;
    let cover = w.ext.stream_cover;
    let p = sf::pane(
        v.path,
        clear,
        stream,
        place_of(plot),
        cover,
        &overlay_ok,
        &rga_ok,
    );
    let mut kind = p.kind;
    let dst = rect_of(p.dst);
    // The picture's own rectangle inside a contained frame (the two
    // picture-only mechanisms and the lesion boxes use it).
    let whole = sf::pane(
        sf::Path::Simulated,
        false,
        stream,
        place_of(plot),
        false,
        &overlay_ok,
        &rga_ok,
    );
    let pic = rect_of(sf::inner(whole.dst, stream.0, stream.1, v.pic));

    if kind == PaneKind::Overlay && !hd::overlay_place(v, p.src, p.dst) {
        kind = PaneKind::Blit;
    }
    if kind != PaneKind::Overlay {
        hd::ovl::hide();
    }
    // Background: once per change of mechanism or geometry, not per frame
    // (a 4K pane is 8 million pixels of CPU fill).
    let key = (
        kind,
        if kind == PaneKind::Blit || kind == PaneKind::Overlay {
            dst
        } else {
            pic
        },
    );
    if w.ext.stream_last != Some(key) {
        fill(plot, 0xFF00_0000);
    }
    if kind == PaneKind::Blit {
        let off = u(p.src.y) * hd::STREAM_STRIDE_BYTES + u(p.src.x) * 4;
        if !crate::drivers::vga::blit_scaled_phys(
            v.front_pa + off,
            hd::STREAM_STRIDE_BYTES,
            p.src.w,
            p.src.h,
            u(dst.x),
            u(dst.y),
            u(dst.w),
            u(dst.h),
        ) {
            // The geometry was inside RGA2's range (`pane` checked), so the
            // device or the shadow buffer refused.  The pane cannot show the
            // stream at its rate: say so in the tag instead of printing a
            // stream rate over a 10 fps stand-in (final review I3).
            hd::latch_simulated("RGA2 could not blit the stream into the pane");
            kind = PaneKind::Cpu;
            fill(plot, 0xFF00_0000);
        }
    }
    if kind == PaneKind::BlitSmall
        && !(v.small_pa != 0
            && crate::drivers::vga::blit_scaled_phys(
                v.small_pa,
                hd::SMALL_W * 4,
                hd::SMALL_W as u32,
                hd::SMALL_H as u32,
                u(pic.x),
                u(pic.y),
                u(pic.w),
                u(pic.h),
            ))
    {
        kind = PaneKind::Cpu;
    }
    if kind == PaneKind::Cpu {
        // The script picture, upscaled on the CPU exactly as the 10 fps
        // widget does it; on a hardware path that could not blit, the bus
        // frame already in `ext.frame` stands in.
        let mut x2 = Ext {
            palette: w.ext.palette,
            ai: w.ext.ai,
            frame_wh: (
                crate::kernel::endo_demo::W as u16,
                crate::kernel::endo_demo::H as u16,
            ),
            frame_seq: v.frame_no.wrapping_add(1),
            ..Ext::default()
        };
        if !hd::copy_lum(&mut x2.frame) {
            x2.frame.extend_from_slice(&w.ext.frame);
            x2.frame_wh = w.ext.frame_wh;
        }
        blit_frame(&x2, pic);
        draw_ai_overlay(&x2, pic);
    }
    w.ext.stream_last = Some((
        kind,
        if kind == PaneKind::Blit || kind == PaneKind::Overlay {
            dst
        } else {
            pic
        },
    ));
}

/// One wave_stack / twelve_lead / loop / strip channel (phase 3): the sweep
/// state (same fields the phase-1 wave keeps on MedWidget) plus the per-
/// channel rate and colour from the catalog.
/// `last_y` of a channel with no point drawn since the last reset: the first
/// sample starts at its own row instead of joining from screen row 0 (the CTG
/// stray line from the top of the screen, 2026-11-16).
const NO_PREV_Y: i32 = i32::MIN;

struct ChState {
    last_abs: u64,
    cursor: i32,
    last_y: i32,
    drawn: u64,
    col_abs: u64,
    rate: u16,
    color: u32,
    q: Quality,
    pending: usize,
    buf: Vec<i16>,
}

impl Default for ChState {
    fn default() -> Self {
        ChState {
            last_abs: 0,
            cursor: 0,
            last_y: NO_PREV_Y,
            drawn: 0,
            col_abs: 0,
            rate: 1,
            color: 0xFF9E_9E9E,
            q: Quality::Disconnected,
            pending: 0,
            buf: Vec::new(),
        }
    }
}

fn dead_reading() -> Reading {
    Reading {
        value: 0,
        quality: Quality::Disconnected,
        origin: Origin::Sim,
        age_ms: 0,
    }
}

fn resolve(cat: &Catalog, du: &DisplayUnits, src: &str) -> Col {
    let parsed = super::medical_policy::parse_src(src);
    let bed = parsed.as_ref().map_or(0, super::medical_policy::bed_index);
    let i = parsed.and_then(|r| cat.signals.iter().position(|s| s.id == r.id));
    let Some(sig) = i.and_then(|i| cat.signals.get(i)) else {
        return Col {
            bed,
            label: String::from(src),
            ..Col::default()
        };
    };
    let group = sig.kind == SignalKind::Group;
    let part = if group {
        sig.parts.len().saturating_sub(1)
    } else {
        0
    };
    let mut label = if group {
        let p = sig
            .parts
            .get(part)
            .map_or(String::new(), |p| p.to_ascii_uppercase());
        alloc::format!("{} {p}", sig.label)
    } else {
        sig.label.clone()
    };
    // A remote bed names itself, so two beds' values are never mixed.
    if bed > 0 {
        label = alloc::format!("B{bed} {label}");
    }
    Col {
        bed,
        sig: i,
        part,
        view: du.view(sig),
        label,
        group,
        volume: sig.unit == "mL",
    }
}

fn int_of(n: &Node, key: &str) -> Option<u32> {
    n.attr(key).and_then(|v| v.parse().ok())
}

/// Phase-2a binding of node `n` (catalog under the vitals lock; no drawing).
#[allow(clippy::too_many_lines)]
/// What `bind_ext` needs from the settings snapshot taken at bind.
struct BindCtx<'a> {
    du: &'a DisplayUnits,
    settings: &'a Settings,
    opts: &'a DisplayOpts,
}

fn bind_ext(n: &Node, kind: MedKind, cat: &Catalog, ctx: &BindCtx<'_>, rect: Rect) -> Ext {
    let du = ctx.du;
    let src = n.attr("src").unwrap_or("");
    let list = || -> Vec<Col> {
        list_items(src)
            .unwrap_or_default()
            .into_iter()
            .map(|s| resolve(cat, du, s))
            .collect()
    };
    let mut x = Ext::default();
    match kind {
        MedKind::Trend => {
            let c = resolve(cat, du, src);
            let (window, name) = window_samples(Some(ctx.opts.window(n.attr("window"))));
            x.window = window;
            x.window_name = name;
            x.buf = vec![GAP; window];
            x.scratch = Vec::with_capacity(2 * u(rect.w) + 2);
            let sig = c.sig.and_then(|i| cat.signals.get(i));
            let doc = |k: &str| doc_limit_x10(n, k).ok().flatten();
            let part_name = sig
                .filter(|s| s.kind == SignalKind::Group)
                .and_then(|s| s.parts.get(c.part).map(String::as_str));
            // The band the policy checked the document against (fix round 1).
            let cb = sig.map_or((None, None), |s| {
                super::medical_policy::least_severe_part(s, part_name)
            });
            let ov = sig.map_or((None, None), |s| {
                ctx.settings.limit_override(&s.id, part_name)
            });
            x.band = (
                merge_lo(doc("lo").or(cb.0), ov.0),
                merge_hi(doc("hi").or(cb.1), ov.1),
            );
            x.cat_range = sig.map(|s| s.range).filter(|r| r.0 < r.1);
            x.label = n
                .attr("label")
                .map_or_else(|| c.label.clone(), String::from);
            x.cols = vec![c];
            x.lines = vec![String::from("---")];
        }
        MedKind::TrendTable => {
            x.cols = list();
            let (every, minutes) = match n.attr("interval") {
                Some("1m") => (12, 1),
                Some("15m") => (180, 15),
                _ => (60, 5),
            };
            x.every = every;
            x.minutes = minutes;
            x.rows = int_of(n, "rows").map_or(8, |r| r as usize).clamp(1, 20);
            x.buf = vec![GAP; x.rows * x.cols.len()];
            x.scratch = vec![GAP; x.rows];
            let labels: Vec<&str> = x.cols.iter().map(|c| c.label.as_str()).collect();
            let dashes = vec![None; x.cols.len()];
            let views: Vec<UnitView> = x.cols.iter().map(|c| c.view.clone()).collect();
            x.lines = table_head(&labels, &views);
            x.lines.push(trend_row_text(
                &trend_time_label(0, minutes),
                &dashes,
                &views,
            ));
        }
        MedKind::Events => {
            x.options = n
                .attr("options")
                .and_then(list_items)
                .unwrap_or_default()
                .into_iter()
                .map(String::from)
                .collect();
            x.lines = vec![String::new()];
        }
        MedKind::CaseTimer => {
            let (timer, default_label) = match n.attr("kind") {
                Some("tourniquet") => ("tourniquet", "Tourniquet"),
                Some("redose") => ("redose", "Redose"),
                _ => ("case", "Case"),
            };
            x.timer = timer;
            x.seconds = int_of(n, "seconds");
            x.label = n.attr("label").unwrap_or(default_label).into();
            x.cols = vec![Col {
                bed: int_of(n, "bed").map_or(0, |b| b as usize),
                ..Col::default()
            }];
            x.lines = vec![String::from("--:--")];
        }
        MedKind::NibpCycle => {
            let mut c = resolve(cat, du, if src.is_empty() { "nibp" } else { src });
            if let Some(b) = int_of(n, "bed") {
                c.bed = b as usize;
            }
            x.cycle_s = c
                .sig
                .and_then(|i| cat.signals.get(i))
                .map_or(0, |s| s.cycle_s);
            x.label = c
                .sig
                .and_then(|i| cat.signals.get(i))
                .map_or_else(|| String::from("NIBP"), |s| s.label.clone());
            if c.bed > 0 {
                x.label = alloc::format!("B{} {}", c.bed, x.label);
            }
            x.cols = vec![c];
            x.lines = vec![nibp_next_text(None, x.cycle_s)];
        }
        MedKind::Infusion => {
            let c = resolve(cat, du, src);
            x.label = n.attr("label").map_or_else(
                || {
                    c.sig
                        .and_then(|i| cat.signals.get(i))
                        .map_or_else(|| String::from(src), |s| s.label.clone())
                },
                String::from,
            );
            x.cols = vec![c];
            x.lines = vec![alloc::format!(
                "{}  {}",
                infusion_text(&x.label, None),
                quality_tag(Quality::Disconnected)
            )];
        }
        MedKind::FluidBalance => {
            x.cols = list();
            x.label = n.attr("label").unwrap_or("Fluid balance").into();
            x.lines = vec![fluid_line(None, None)];
        }
        MedKind::BedGrid => {
            x.beds = int_of(n, "beds")
                .map_or(1, |b| b as usize)
                .clamp(1, MAX_BEDS - 1);
            x.grid_cols = int_of(n, "cols").map_or(4, |c| c as usize).clamp(1, 4);
            x.case_mode = n.attr("mode") == Some("case");
            let at = |id: &str| cat.signals.iter().position(|s| s.id == id);
            x.grid_sigs = [at("hr"), at("spo2"), at("nibp")];
            let sig_of = |i: Option<usize>| i.and_then(|i| cat.signals.get(i));
            x.grid_over = x
                .grid_sigs
                .iter()
                .take(2)
                .map(|&i| {
                    sig_of(i).map_or((None, None), |s| ctx.settings.limit_override(&s.id, None))
                })
                .chain(sig_of(x.grid_sigs[2]).into_iter().flat_map(|s| {
                    s.parts
                        .iter()
                        .take(3)
                        .map(|p| ctx.settings.limit_override(&s.id, Some(p)))
                        .collect::<Vec<_>>()
                }))
                .collect();
            x.grid_views = x.grid_sigs.map(|i| {
                i.and_then(|i| cat.signals.get(i))
                    .map_or_else(UnitView::default, |s| du.view(s))
            });
            let d = dead_reading();
            x.tiles = (1..=x.beds)
                .map(|b| Tile {
                    lines: bed_tile_lines(b, d, d, (d, [0; 3]), &x.grid_views[2], None),
                    phase: String::from("--:--"),
                    note_color: MED_TEXT,
                })
                .collect();
            x.lines = vec![grid_text(&x.tiles)];
        }
        MedKind::Wave | MedKind::Vital | MedKind::Group | MedKind::AlarmBar => {}
        // ── Phase 3 (2026-11-05) ──
        MedKind::WaveStack | MedKind::TwelveLead | MedKind::LoopXY => {
            x.cols = wide_cols(cat, du, src);
            x.ch_state = x
                .cols
                .iter()
                .map(|c| {
                    let sig = c.sig.and_then(|i| cat.signals.get(i));
                    let (rate, color) = sig.map_or((1, 0xFF9E_9E9E), |s| {
                        (
                            s.rate_hz.max(1),
                            clinical_color(&s.color, ctx.opts.high_contrast),
                        )
                    });
                    // One ring's worth (10 s, vitals WAVE_SECONDS) caps the copy.
                    let cap = (usize::from(rate) * 10).min(WAVE_READ_MAX * 4);
                    ChState {
                        rate,
                        color,
                        // strip/loop read their window at refresh; wave_stack
                        // keeps a poll chunk.  Size for the larger use.
                        buf: vec![0; cap.max(WAVE_READ_MAX)],
                        ..ChState::default()
                    }
                })
                .collect();
            x.lines = vec![String::from("---")];
        }
        MedKind::Strip => {
            let c = resolve(cat, du, src);
            let secs = int_of(n, "seconds").unwrap_or(10).clamp(1, 30);
            let sig = c.sig.and_then(|i| cat.signals.get(i));
            let rate = sig.map_or(1, |s| s.rate_hz.max(1));
            let color = clinical_color(
                n.attr("color")
                    .or(sig.map(|s| s.color.as_str()))
                    .unwrap_or("gray"),
                ctx.opts.high_contrast,
            );
            x.ch_state = alloc::vec![ChState {
                rate,
                color,
                buf: vec![0; (usize::from(rate) * secs as usize).min(16_000)],
                ..ChState::default()
            }];
            x.cols = alloc::vec![c];
            x.lines = vec![String::from("---")];
        }
        MedKind::Spectrogram => {
            let c = resolve(cat, du, src);
            let rate = c
                .sig
                .and_then(|i| cat.signals.get(i))
                .map_or(1, |s| s.rate_hz.max(1));
            x.spec_rate = u32::from(rate);
            x.spec_bins = 16;
            x.spec_fmax = int_of(n, "fmax").map_or(30, |f| f as u16);
            x.spec_heat = n.attr("palette") != Some("gray");
            x.cols = alloc::vec![c];
            x.ch_state = alloc::vec![ChState {
                rate,
                color: 0xFFB3_88FF,
                buf: vec![0; (usize::from(rate)).min(WAVE_READ_MAX)],
                ..ChState::default()
            }];
            x.lines = vec![String::from("---")];
        }
        MedKind::Scatter => {
            let cx = resolve(cat, du, n.attr("x").unwrap_or(""));
            let cy = resolve(cat, du, n.attr("y").unwrap_or(""));
            let (window, name) = window_samples(n.attr("window"));
            x.window = window;
            x.window_name = name;
            x.buf = vec![GAP; window];
            x.buf2 = vec![GAP; window];
            x.cols = alloc::vec![cx, cy];
            x.label = n.attr("label").unwrap_or("").into();
            x.lines = vec![String::from("---")];
        }
        MedKind::Histogram => {
            let c = resolve(cat, du, src);
            let (window, name) = window_samples(n.attr("window"));
            x.window = window;
            x.window_name = name;
            x.buf = vec![GAP; window];
            x.bins = alloc::vec![0; int_of(n, "bins").map_or(8, |b| b as usize).clamp(4, 20)];
            x.cols = alloc::vec![c];
            x.label = n
                .attr("label")
                .map_or_else(|| String::from(src), String::from);
            x.lines = vec![String::from("---")];
        }
        MedKind::BarRange | MedKind::Delta => {
            let c = resolve(cat, du, src);
            let (window, _) = window_samples(n.attr("window"));
            x.window = window;
            x.buf = vec![GAP; window];
            x.options = n
                .attr("baseline")
                .map(|b| alloc::vec![String::from(b)])
                .unwrap_or_default();
            x.target = (
                doc_limit_x10(n, "target_lo").ok().flatten(),
                doc_limit_x10(n, "target_hi").ok().flatten(),
            );
            x.cols = alloc::vec![c];
            x.lines = vec![String::from("---")];
        }
        MedKind::StateTimeline => {
            let c = resolve(cat, du, src);
            let (window, name) = window_samples(n.attr("window"));
            x.window = window;
            x.window_name = name;
            x.buf = vec![GAP; window];
            x.cols = alloc::vec![c];
            x.label = n
                .attr("label")
                .map_or_else(|| String::from(src), String::from);
            x.lines = vec![String::from("---")];
        }
        MedKind::StateChip | MedKind::Results => {
            let c = resolve(cat, du, src);
            x.label = n.attr("label").map_or_else(
                || {
                    c.sig
                        .and_then(|i| cat.signals.get(i))
                        .map_or_else(|| String::from(src), |s| s.label.clone())
                },
                String::from,
            );
            x.cols = alloc::vec![c];
            x.lines = vec![String::from("---")];
        }
        MedKind::Timeline => {
            let (window, name) = window_samples(n.attr("window"));
            x.window = window;
            x.window_name = name;
            x.lines = vec![String::from("no events")];
        }
        MedKind::EventCounter => {
            let (window, name) = window_samples(n.attr("window"));
            x.window = window;
            x.window_name = name;
            x.options = n
                .attr("options")
                .and_then(list_items)
                .unwrap_or_default()
                .into_iter()
                .map(String::from)
                .collect();
            x.lines = vec![String::from("---")];
        }
        // ── Phase 4 (2026-11-05) ──
        MedKind::Image
        | MedKind::Cine
        | MedKind::MMode
        | MedKind::Caliper
        | MedKind::Thumbs
        | MedKind::Video => {
            let c = resolve(cat, du, src);
            // With the `det` layer, `label=` lists the box label fields and
            // is never the pane title (Task 11 fix round 1).
            let det_layer = kind == MedKind::Video && video_det_layer(n);
            x.label = match n.attr("label") {
                Some(l) if !det_layer => String::from(l),
                _ if kind == MedKind::Video && src == DETECT_SRC => String::from("Detector input"),
                _ if kind == MedKind::Video && src == LIVE_SRC => {
                    String::from("Live picture (analysed frames)")
                }
                _ => c.label.clone(),
            };
            if kind == MedKind::Video && src == DETECT_SRC {
                x.det_src = true;
            }
            if kind == MedKind::Video && src == LIVE_SRC {
                x.live = Some(alloc::boxed::Box::default());
            }
            x.fps_ms = 1000 / int_of(n, "fps").unwrap_or(10).clamp(1, 30);
            x.palette = match n.attr("palette") {
                Some("gi") => crate::kernel::endo_demo::Palette::Gi,
                Some("uro") => crate::kernel::endo_demo::Palette::Uro,
                Some("gastro") => crate::kernel::endo_demo::Palette::Gastro,
                Some("colon") => crate::kernel::endo_demo::Palette::Colon,
                Some("cysto") => crate::kernel::endo_demo::Palette::Cysto,
                Some("turbt") => crate::kernel::endo_demo::Palette::Turbt,
                Some("turp") => crate::kernel::endo_demo::Palette::Turp,
                _ => crate::kernel::endo_demo::Palette::Gray,
            };
            x.ai = n.attr("ai") == Some("on");
            if kind == MedKind::Video {
                x.ai_ov = AiOverlay::from_node(n);
                if let Some(ov) = x.ai_ov.as_mut() {
                    // Live panes are paired too: only analysed frames, each
                    // with its own results (owner correction 2026-12-10).
                    ov.paired = src == DETECT_SRC || src == LIVE_SRC;
                }
            }
            x.stream_cover = n.attr("fit") == Some("cover");
            x.mmode_line = int_of(n, "line").unwrap_or(50).clamp(0, 100) as u8;
            x.grid_cols = int_of(n, "cols").unwrap_or(3).clamp(2, 6) as usize;
            let num = |k: &str| int_of(n, k).map_or(0, |v| v as i32);
            x.cal = (num("x1"), num("y1"), num("x2").max(100), num("y2").max(100));
            x.cal_unit = n.attr("unit").unwrap_or("cm").into();
            x.cols = alloc::vec![c];
            x.lines = vec![String::from("---")];
        }
        MedKind::Annotate => {
            x.annotate_target = n.attr("target").unwrap_or("").into();
            x.annotate_note = n.attr("note").unwrap_or("").into();
            x.lines = vec![String::new()];
        }
        MedKind::MarGrid => {
            x.options = n
                .attr("options")
                .and_then(list_items)
                .unwrap_or_default()
                .into_iter()
                .map(String::from)
                .collect();
            x.rows = int_of(n, "hours").map_or(6, |h| h as usize).clamp(1, 24);
            x.mar = x.options.iter().map(|_| Vec::new()).collect();
            x.lines = vec![String::from("---")];
        }
    }
    x
}

/// `ui.get` / Python view of a bed grid: one line per tile.
fn grid_text(tiles: &[Tile]) -> String {
    let rows: Vec<String> = tiles
        .iter()
        .map(|t| {
            let mut l = alloc::format!("{}: {}", t.lines[0], t.lines[1]);
            if !t.lines[2].is_empty() {
                l.push_str("  ");
                l.push_str(&t.lines[2]);
            }
            l
        })
        .collect();
    rows.join("\n")
}

/// x10 -> whole mL, rounded half away from zero (as `fmt_x10` digits 0).
fn x10_whole(v: i32) -> i32 {
    let r = i32::try_from((v.unsigned_abs() + 5) / 10).unwrap_or(i32::MAX);
    if v < 0 {
        -r
    } else {
        r
    }
}

/// Second pass of `Medical::refresh`: the phase-2a widgets, one vitals lock.
/// Returns whether any bound signal is simulated (the footer's SIMULATED).
fn refresh_p2a(widgets: &mut [MedWidget], dirty: &mut Vec<usize>) -> bool {
    if !widgets.iter().any(|w| w.kind.is_p2a()) {
        return false;
    }
    // A fresh clock, not the poll's: an event the operator pushed earlier in
    // this poll is stamped after the poll's sample, and timers must not see
    // it in the future (vitals_events::since_ms also guards).
    let now = super::vitals::now_ms();
    let sec = now / 1000;
    super::vitals::with_beds(|beds, cat| {
        let mut sim = false;
        for w in widgets.iter_mut().filter(|w| w.kind.is_p2a()) {
            for c in &w.ext.cols {
                let b = beds.get(c.bed).and_then(Option::as_ref);
                if let (Some(b), Some(i)) = (b, c.sig) {
                    sim |= b.bus.origin(i) == Some(Origin::Sim);
                }
            }
            let changed = match w.kind {
                MedKind::Trend => refresh_trend(w, beds, now),
                MedKind::TrendTable => refresh_table(w, beds),
                // Phase 3: the wave-backed kinds refresh per poll (their
                // displays move at sweep rate); everything else per second.
                MedKind::WaveStack => refresh_wave_stack(w, beds),
                // Phase 4: frame-backed kinds refresh per poll (5 fps frames).
                MedKind::Image
                | MedKind::Cine
                | MedKind::MMode
                | MedKind::Caliper
                | MedKind::Thumbs
                | MedKind::Video => refresh_frames(w, beds, now),
                MedKind::Annotate => false,
                MedKind::TwelveLead | MedKind::Strip | MedKind::LoopXY | MedKind::Spectrogram => {
                    if w.ext.last_sec == Some(sec) && !w.ext.force {
                        false
                    } else {
                        w.ext.last_sec = Some(sec);
                        refresh_wave_view(w, beds, now)
                    }
                }
                _ => {
                    if w.ext.last_sec == Some(sec) && !w.ext.force {
                        false
                    } else {
                        w.ext.last_sec = Some(sec);
                        refresh_text(w, beds, cat, now, &mut sim)
                    }
                }
            };
            w.ext.force = false;
            if changed {
                dirty.push(w.idx);
            }
        }
        sim
    })
    .unwrap_or(false)
}

fn bed_of<'a>(beds: &'a Beds<'a>, bed: usize) -> Option<&'a BedRef<'a>> {
    beds.get(bed).and_then(Option::as_ref)
}

/// Trend header tag: the live quality tag when the signal is not `Ok`, else
/// `NO SIGNAL` while the newest sample is a gap; empty when live.
fn trend_tag(q: Quality, newest: i32) -> &'static str {
    if q != Quality::Ok {
        quality_tag(q)
    } else if newest == GAP {
        quality_tag(Quality::Stale)
    } else {
        ""
    }
}

fn refresh_trend(w: &mut MedWidget, beds: &Beds<'_>, now: u32) -> bool {
    let x = &mut w.ext;
    let Some(c) = x.cols.first() else {
        return false;
    };
    let b = bed_of(beds, c.bed);
    let series = b
        .and_then(|b| b.trend)
        .zip(c.sig)
        .and_then(|(t, i)| t.series(i, c.part));
    let head = series.map_or(0, super::vitals_trend::Series::head);
    let nev = b.map_or(0, |b| b.events.events().len());
    // Live quality, read every poll: a stopped source stops the trend head,
    // so the head alone would never reveal that the line is old.
    let q = match (b, c.sig) {
        (Some(b), Some(i)) if c.group => b.bus.group(i, now, &mut [0i32; 8]).quality,
        (Some(b), Some(i)) => b.bus.numeric(i, now).quality,
        _ => Quality::Disconnected,
    };
    let tag = trend_tag(q, x.buf.last().copied().unwrap_or(GAP));
    if x.head == Some(head) && x.events_seen == nev && !x.force && tag == x.tag {
        return false;
    }
    x.head = Some(head);
    x.events_seen = nev;
    let n = x.buf.len();
    let got = series.map_or(0, |s| s.window(n, &mut x.buf));
    x.buf.copy_within(0..got, n - got);
    x.buf[..n - got].fill(GAP);
    x.marks.clear();
    if let Some(b) = b {
        for e in b.events.events() {
            let d = now.wrapping_sub(e.t_ms);
            let back = if d > u32::MAX / 2 {
                0
            } else {
                (d / TREND_PERIOD_MS) as usize
            };
            if back < n {
                x.marks
                    .push((n - 1 - back, e.label.chars().next().unwrap_or('?')));
            }
        }
    }
    let newest = x.buf.last().copied().unwrap_or(GAP);
    x.tag = trend_tag(q, newest);
    w.shown = if newest == GAP {
        String::from("---")
    } else {
        fmt_view(newest, &c.view)
    };
    true
}

fn refresh_table(w: &mut MedWidget, beds: &Beds<'_>) -> bool {
    let x = &mut w.ext;
    let nc = x.cols.len();
    let series: Vec<_> = x
        .cols
        .iter()
        .map(|c| {
            bed_of(beds, c.bed)
                .and_then(|b| b.trend)
                .zip(c.sig)
                .and_then(|(t, i)| t.series(i, c.part))
        })
        .collect();
    let head = series.iter().flatten().map(|s| s.head()).max().unwrap_or(0);
    if x.head == Some(head) && !x.force {
        return false;
    }
    x.head = Some(head);
    x.buf.fill(GAP);
    let mut held = 0;
    for (ci, s) in series.iter().enumerate() {
        let Some(s) = s else { continue };
        let got = s.at_interval(x.every, x.rows, &mut x.scratch);
        for k in 0..got {
            x.buf[(got - 1 - k) * nc + ci] = x.scratch[k];
        }
        held = held.max(got);
    }
    let labels: Vec<&str> = x.cols.iter().map(|c| c.label.as_str()).collect();
    let views: Vec<UnitView> = x.cols.iter().map(|c| c.view.clone()).collect();
    let mut lines = table_head(&labels, &views);
    for r in 0..held.max(1) {
        let vals: Vec<Option<i32>> = (0..nc)
            .map(|ci| Some(x.buf[r * nc + ci]).filter(|&v| v != GAP))
            .collect();
        lines.push(trend_row_text(
            &trend_time_label(r, x.minutes),
            &vals,
            &views,
        ));
    }
    w.shown = lines.join("\n");
    true
}

/// The once-a-second text widgets; true when what they show changed.
#[allow(clippy::too_many_lines)]
fn refresh_text(
    w: &mut MedWidget,
    beds: &Beds<'_>,
    cat: &Catalog,
    now: u32,
    sim: &mut bool,
) -> bool {
    let x = &mut w.ext;
    let mut note = String::new();
    let shown = match w.kind {
        MedKind::Events => bed_of(beds, 0)
            .and_then(|b| b.events.events().last())
            .map_or_else(String::new, |e| e.label.clone()),
        MedKind::CaseTimer => {
            let bed = x.cols.first().map_or(0, |c| c.bed);
            let start = bed_of(beds, bed).and_then(|b| timer_start(b.events, x.timer));
            let t = match x.seconds {
                Some(s) => countdown_text(start, s, now),
                None => elapsed_text(start, now),
            };
            x.due = t == "DUE";
            t
        }
        MedKind::NibpCycle => {
            let age = x.cols.first().and_then(|c| {
                let b = bed_of(beds, c.bed)?;
                let mut v = [0i32; 8];
                let r = b.bus.group(c.sig?, now, &mut v);
                (r.quality != Quality::Disconnected).then_some(r.age_ms)
            });
            nibp_next_text(age, x.cycle_s)
        }
        MedKind::Infusion => {
            let mut q = Quality::Disconnected;
            let rt = x.cols.first().and_then(|c| {
                let b = bed_of(beds, c.bed)?;
                let mut v = [0i32; 2];
                let r = b.bus.group(c.sig?, now, &mut v);
                q = r.quality;
                (r.quality == Quality::Ok).then_some((v[0], v[1]))
            });
            let mut t = infusion_text(&x.label, rt);
            if rt.is_none() {
                t.push_str("  ");
                t.push_str(quality_tag(q));
            }
            t
        }
        MedKind::FluidBalance => {
            let mut out: Option<i32> = None;
            let mut known = true;
            let mut rates: Vec<String> = Vec::new();
            for c in &x.cols {
                let r = bed_of(beds, c.bed)
                    .zip(c.sig)
                    .map_or_else(dead_reading, |(b, i)| b.bus.numeric(i, now));
                let ok = r.quality == Quality::Ok;
                if c.volume {
                    if ok {
                        out = Some(out.unwrap_or(0).saturating_add(x10_whole(r.value)));
                    } else {
                        known = false;
                    }
                } else {
                    let v = if ok {
                        fmt_view(r.value, &c.view)
                    } else {
                        String::from("---")
                    };
                    rates.push(alloc::format!(
                        "{} {v} {} not in OUT",
                        c.label,
                        c.view.label()
                    ));
                }
            }
            if !known {
                out = None;
            }
            note = rates.join("  ");
            let inp = if x.fluid_in.is_empty() {
                None
            } else {
                x.fluid_in.parse::<i32>().ok()
            };
            fluid_line(inp, out)
        }
        MedKind::BedGrid => {
            let [hr_i, spo2_i, nibp_i] = x.grid_sigs;
            let mut tiles = Vec::with_capacity(x.tiles.len());
            for bed in 1..=x.beds {
                let b = bed_of(beds, bed);
                let num = |i: Option<usize>| {
                    b.zip(i)
                        .map_or_else(dead_reading, |(b, i)| b.bus.numeric(i, now))
                };
                let (hr, spo2) = (num(hr_i), num(spo2_i));
                let mut bp = [0i32; 3];
                let nibp = b
                    .zip(nibp_i)
                    .map_or_else(dead_reading, |(b, i)| b.bus.group(i, now, &mut bp));
                for (r, i) in [(hr, hr_i), (spo2, spo2_i), (nibp, nibp_i)] {
                    if let (Some(b), Some(i)) = (b, i) {
                        *sim |= r.quality != Quality::Disconnected
                            && b.bus.origin(i) == Some(Origin::Sim);
                    }
                }
                // Most severe catalog violation on this bed.
                let mut worst: Option<(Violation, String)> = None;
                // The catalog's own digits (fix round 1: hard-coded 0 printed
                // a 37.5 temperature-style value as 38).
                let mut offer = |v: Option<Violation>, name: String, val: i32, view: &UnitView| {
                    if let Some(v) = v {
                        if worst.as_ref().is_none_or(|(b, _)| v.prio > b.prio) {
                            worst = Some((v, limit_note(&name, val, view, v)));
                        }
                    }
                };
                for (k, (r, i)) in [(hr, hr_i), (spo2, spo2_i)].into_iter().enumerate() {
                    if let (true, Some(sig)) =
                        (r.quality == Quality::Ok, i.and_then(|i| cat.signals.get(i)))
                    {
                        offer(
                            violation_from(
                                r.origin,
                                &sig.limits,
                                None,
                                r.value,
                                x.grid_over.get(k).and_then(|o| o.0),
                                x.grid_over.get(k).and_then(|o| o.1),
                            ),
                            sig.label.clone(),
                            r.value,
                            &x.grid_views[k],
                        );
                    }
                }
                if let (true, Some(sig)) = (
                    nibp.quality == Quality::Ok,
                    nibp_i.and_then(|i| cat.signals.get(i)),
                ) {
                    for (k, part) in sig.parts.iter().enumerate().take(3) {
                        offer(
                            violation_from(
                                nibp.origin,
                                &sig.limits,
                                Some(part),
                                bp[k],
                                x.grid_over.get(2 + k).and_then(|o| o.0),
                                x.grid_over.get(2 + k).and_then(|o| o.1),
                            ),
                            alloc::format!("{} {}", sig.label, part.to_ascii_uppercase()),
                            bp[k],
                            &x.grid_views[2],
                        );
                    }
                }
                let note_color = worst.as_ref().map_or(MED_TEXT, |(v, _)| prio_color(v.prio));
                let lines = bed_tile_lines(
                    bed,
                    hr,
                    spo2,
                    (nibp, bp),
                    &x.grid_views[2],
                    worst.as_ref().map(|(_, t)| t.as_str()),
                );
                let phase = if x.case_mode {
                    b.and_then(|b| {
                        let last = b.events.events().last()?;
                        Some(alloc::format!(
                            "{}  {}",
                            last.label,
                            elapsed_text(b.events.case_start(), now)
                        ))
                    })
                    .unwrap_or_else(|| String::from("--:--"))
                } else {
                    String::new()
                };
                tiles.push(Tile {
                    lines,
                    phase,
                    note_color,
                });
            }
            if tiles == x.tiles && !x.force {
                return false;
            }
            x.tiles = tiles;
            grid_text(&x.tiles)
        }
        MedKind::Wave
        | MedKind::Vital
        | MedKind::Group
        | MedKind::AlarmBar
        | MedKind::Trend
        | MedKind::TrendTable => return false,
        // Phase 3 text-ish kinds (bar_range, delta, state, results,
        // timeline, event_counter, histogram, scatter, state_timeline).
        _ => return refresh_p3_text(w, beds, cat, now),
    };
    if shown == w.shown && note == w.note && !x.force {
        return false;
    }
    w.shown = shown;
    w.note = note;
    true
}

// ── Phase 2a input: event buttons, Start BP, the intake box ────────────────

fn hit(r: Rect, x: i32, y: i32) -> bool {
    r.w > 0 && r.h > 0 && x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

/// `n` equal buttons across `r` (the events bar), shared by draw and press.
fn button_slots(r: Rect, n: usize) -> Vec<Rect> {
    let Ok(ni) = i32::try_from(n) else {
        return Vec::new();
    };
    if ni == 0 {
        return Vec::new();
    }
    let bw = ((r.w - P2A_GAP * (ni - 1)) / ni).max(0);
    (0..ni)
        .map(|k| Rect {
            x: r.x + k * (bw + P2A_GAP),
            y: r.y + 4,
            w: bw,
            h: (r.h - 8).max(0),
        })
        .collect()
}

fn nibp_button(r: Rect) -> Rect {
    let bw = (r.w / 2).min(160);
    Rect {
        x: r.x + r.w - bw - 8,
        y: r.y + 16,
        w: bw,
        h: (r.h - 32).max(0),
    }
}

fn fluid_input(r: Rect) -> Rect {
    Rect {
        x: r.x + 8,
        y: r.y + 24,
        w: (r.w - 16).min(280).max(0),
        h: 36,
    }
}

/// The action a widget's `on=` resolves to for a native press (the runtime
/// does this for its own widgets; `clear` has no meaning on an event bar).
fn press_action(app: &App, idx: usize) -> Option<Action> {
    match app.doc().handler(idx)? {
        Handler::Python(h) => Some(Action::Python {
            event: "click",
            id: app.doc().nodes[idx].id.clone(),
            handler: String::from(h),
        }),
        Handler::Quit => Some(Action::Quit),
        Handler::Export => Some(Action::Export),
        Handler::MedConfig => Some(Action::MedConfig),
        Handler::MedReset => Some(Action::MedReset),
        Handler::UsbSignIn => Some(Action::UsbSignIn),
        Handler::UsbStop => Some(Action::UsbStop),
        Handler::Save(p) => Some(Action::Save(String::from(p))),
        Handler::Append(p) => Some(Action::Append(String::from(p))),
        Handler::Say(t) => Some(Action::Say(String::from(t))),
        Handler::Listen(t) => Some(Action::Listen(String::from(t))),
        // `set:` is executed by the runtime for its own widgets, like `clear`.
        Handler::Clear | Handler::Set { .. } => None,
    }
}

impl Medical {
    /// A press or key the phase-2a widgets own; `None` = not theirs (the
    /// app's state machine gets it).  Calls into `vitals` take its lock
    /// themselves; nothing is drawn here.
    fn take_input(&mut self, app: &mut App, input: &Input) -> Option<Vec<Action>> {
        match *input {
            Input::Press { x, y } => self.press(app, x, y),
            Input::Key { code, ch } => self.key(app, code, ch),
            Input::Drag { .. } | Input::Release | Input::Tick { .. } => None,
        }
    }

    fn press(&mut self, app: &mut App, x: i32, y: i32) -> Option<Vec<Action>> {
        let mut taken: Option<Vec<Action>> = None;
        let mut pushed = false;
        for k in 0..self.widgets.len() {
            let idx = self.widgets[k].idx;
            let Some(&r) = app.layout().rects.get(idx) else {
                continue;
            };
            // A widget scrolled out of view takes no press, but a press
            // anywhere still ends intake entry (fix round 1: the clip check
            // used to skip the fluid arm, leaving a hidden box focused).
            let visible = clip_of(app, idx).is_none_or(|c| hit(c, x, y));
            let w = &mut self.widgets[k];
            match w.kind {
                MedKind::Events if visible && taken.is_none() && hit(r, x, y) => {
                    let slot = button_slots(r, w.ext.options.len())
                        .iter()
                        .position(|s| hit(*s, x, y));
                    if let Some(label) = slot.and_then(|s| w.ext.options.get(s)).cloned() {
                        // A refused label (bad-label) or an unloaded catalog
                        // simply does not mark; the handler still runs.
                        pushed = super::vitals::push_event(0, &label).is_ok();
                        taken = Some(press_action(app, idx).into_iter().collect());
                    } else {
                        taken = Some(Vec::new());
                    }
                }
                MedKind::NibpCycle if visible && taken.is_none() && hit(nibp_button(r), x, y) => {
                    super::vitals::request_nibp(w.ext.cols.first().map_or(0, |c| c.bed));
                    w.ext.force = true;
                    taken = Some(Vec::new());
                }
                MedKind::FluidBalance => {
                    let on = visible && taken.is_none() && hit(fluid_input(r), x, y);
                    if on != w.ext.focused {
                        w.ext.focused = on;
                        app.mark_dirty(idx);
                    }
                    if on {
                        taken = Some(Vec::new());
                    }
                }
                _ => {}
            }
        }
        if pushed {
            // Event markers on every trend, timers and the case board now.
            for w in &mut self.widgets {
                if matches!(
                    w.kind,
                    MedKind::Trend | MedKind::Events | MedKind::CaseTimer | MedKind::BedGrid
                ) {
                    w.ext.force = true;
                }
            }
        }
        taken
    }

    /// Typing into a focused intake box: digits, backspace; ENTER / TAB /
    /// ESC end the entry (ESC leaves the window open - the operator was
    /// typing, not closing the monitor).  Every key is consumed while
    /// focused, so it never also lands in another input.
    fn key(&mut self, app: &mut App, code: u16, ch: Option<char>) -> Option<Vec<Action>> {
        let w = self
            .widgets
            .iter_mut()
            .find(|w| w.kind == MedKind::FluidBalance && w.ext.focused)?;
        match (code, ch) {
            (_, Some(c)) if c.is_ascii_digit() => {
                if w.ext.fluid_in.len() < FLUID_IN_MAX {
                    w.ext.fluid_in.push(c);
                }
            }
            (KEY_BACKSPACE, _) => {
                w.ext.fluid_in.pop();
            }
            (KEY_ENTER | KEY_TAB | KEY_ESC, _) => w.ext.focused = false,
            _ => {}
        }
        w.ext.force = true;
        app.mark_dirty(w.idx);
        Some(Vec::new())
    }

    /// `ui.set` on a `fluid_balance`: the IN mL value (digits, at most
    /// `FLUID_IN_MAX`; empty clears it).  `None` = not a fluid balance.
    fn set_fluid(
        &mut self,
        app: &mut App,
        id: &str,
        value: &str,
    ) -> Option<Result<(), &'static str>> {
        let idx = app.doc().find(id)?;
        let k = self.find(idx)?;
        let w = &mut self.widgets[k];
        if w.kind != MedKind::FluidBalance {
            return None;
        }
        if value.len() > FLUID_IN_MAX || !value.bytes().all(|b| b.is_ascii_digit()) {
            return Some(Err("bad-value"));
        }
        w.ext.fluid_in = String::from(value);
        w.ext.force = true;
        app.mark_dirty(idx);
        Some(Ok(()))
    }
}

// ── Phase 2a drawing ────────────────────────────────────────────────────────

fn px(t: &str, sc: usize) -> i32 {
    i32::try_from(crate::kernel::font::str_width(t, sc)).unwrap_or(i32::MAX)
}

/// Draw `t` only if it fits whole in `max_w` (clinical numbers are never
/// cut); returns whether it was drawn.
fn whole(x: i32, y: i32, t: &str, color: u32, sc: usize, max_w: i32) -> bool {
    let safe = display_safe(t);
    if px(&safe, sc) > max_w {
        return false;
    }
    text(x, y, &safe, color, sc, max_w);
    true
}

/// Largest of `scales` at which `t` fits `max_w`.
fn fit(t: &str, max_w: i32, scales: &[usize]) -> Option<usize> {
    fit_scale(&display_safe(t), max_w, scales, px)
}

fn panel(r: Rect) {
    crate::drivers::vga::fill_rounded_rect(u(r.x), u(r.y), u(r.w), u(r.h), 8, MED_PANEL);
}

/// Trend box: header (label, unit, window), axis labels at the scale's
/// min/max, the limit band as a dim fill, the line broken at every gap, and
/// a tick plus first letter at each event.
fn draw_trend(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    let x = &mut w.ext;
    let view = x
        .cols
        .first()
        .map_or_else(UnitView::default, |c| c.view.clone());
    let mut head = alloc::format!("{}  {}  {}", x.label, view.label(), x.window_name);
    if !x.tag.is_empty() {
        head.push_str("  ");
        head.push_str(x.tag);
    }
    med_text(r.x + 4, r.y + 2, &head, w.color, 1, r.w - 8);
    let axis_w = 6 * metrics().char_w + 4;
    let plot = Rect {
        x: r.x + axis_w,
        y: r.y + ch + 6,
        w: (r.w - axis_w - 4).max(0),
        h: (r.h - ch - 10).max(0),
    };
    if plot.w < 2 || plot.h < 2 {
        return;
    }
    let (lo, hi) = trend_scale(&x.buf, x.cat_range, x.band);
    whole(
        r.x + 4,
        plot.y,
        &fmt_view(hi, &view),
        MED_HINT,
        1,
        axis_w - 6,
    );
    whole(
        r.x + 4,
        plot.y + plot.h - ch,
        &fmt_view(lo, &view),
        MED_HINT,
        1,
        axis_w - 6,
    );
    let yof = |v: i32| {
        trend_points(&[v], 1, plot.h, lo, hi)
            .first()
            .copied()
            .flatten()
            .map_or(0, |p| p.1)
    };
    if x.band != (None, None) {
        let top = x.band.1.map_or(0, yof);
        let bot = x.band.0.map_or(plot.h - 1, yof);
        if bot > top {
            fill(
                Rect {
                    x: plot.x,
                    y: plot.y + top,
                    w: plot.w,
                    h: bot - top + 1,
                },
                MED_BAND,
            );
        }
    }
    trend_columns(&x.buf, u(plot.w), &mut x.scratch);
    let pts = trend_points(&x.scratch, plot.w, plot.h, lo, hi);
    let mut prev: Option<(i32, i32)> = None;
    let mut any = false;
    for p in &pts {
        let Some((cx, cy)) = *p else {
            prev = None;
            continue;
        };
        any = true;
        match prev {
            None => span(plot.x + cx, plot.y + cy, plot.y + cy, w.color),
            Some((qx, qy)) if cx <= qx => span(plot.x + cx, plot.y + qy, plot.y + cy, w.color),
            Some((qx, qy)) => {
                let mut py = qy;
                for sx in qx + 1..=cx {
                    let yc = qy + (cy - qy) * (sx - qx) / (cx - qx);
                    span(plot.x + sx, plot.y + py, plot.y + yc, w.color);
                    py = yc;
                }
            }
        }
        prev = Some((cx, cy));
    }
    let n = x.buf.len();
    for &(i, letter) in &x.marks {
        let off = if n <= 1 {
            i64::from(plot.w - 1)
        } else {
            i64::try_from(i).unwrap_or(0) * i64::from(plot.w - 1)
                / i64::try_from(n - 1).unwrap_or(1)
        };
        let mx = plot.x + i32::try_from(off).unwrap_or(0);
        fill(
            Rect {
                x: mx,
                y: plot.y,
                w: 1,
                h: 8,
            },
            MED_TEXT,
        );
        let mut buf = [0u8; 4];
        text(
            mx + 2,
            plot.y,
            letter.encode_utf8(&mut buf),
            MED_TEXT,
            1,
            r.x + r.w - mx - 2,
        );
    }
    if !any {
        let tag = alloc::format!("---  {}", quality_tag(Quality::Disconnected));
        whole(
            plot.x + 8,
            plot.y + (plot.h - ch) / 2,
            &tag,
            MED_TEXT,
            1,
            plot.w - 16,
        );
    }
}

/// Trend table: header then rows, one scale for every line so the cells
/// line up; a table too narrow even at scale 1 says so instead of cutting.
fn draw_table(w: &MedWidget, r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    let max_w = r.w - 16;
    let sc = [2usize, 1]
        .into_iter()
        .find(|&sc| w.shown.lines().all(|l| px(l, sc) <= max_w));
    let Some(sc) = sc else {
        whole(r.x + 8, r.y + 8, "table too narrow", MED_HINT, 1, max_w);
        return;
    };
    let lh = ch * i32::try_from(sc).unwrap_or(1);
    for (i, line) in w.shown.lines().enumerate() {
        let y = r.y + i32::try_from(i).unwrap_or(0) * 40 + (40 - lh) / 2;
        if y + lh > r.y + r.h {
            break;
        }
        let color = if i == 0 { MED_HINT } else { MED_TEXT };
        text(r.x + 8, y, line, color, sc, max_w);
    }
}

fn draw_button_box(b: Rect, label: &str) {
    fill(b, MED_BUTTON);
    outline(b, MED_HINT);
    let ch = metrics().char_h;
    let sc = fit(label, b.w - 12, &[2, 1]).unwrap_or(1);
    let lw = px(&display_safe(label), sc).min(b.w - 12);
    let lh = ch * i32::try_from(sc).unwrap_or(1);
    med_text(
        b.x + (b.w - lw) / 2,
        b.y + (b.h - lh) / 2,
        label,
        MED_TEXT,
        sc,
        b.w - 12,
    );
}

fn draw_events(w: &MedWidget, r: Rect) {
    fill(r, MED_BG);
    for (b, label) in button_slots(r, w.ext.options.len())
        .into_iter()
        .zip(&w.ext.options)
    {
        draw_button_box(b, label);
    }
}

fn draw_case_timer(w: &MedWidget, r: Rect) {
    fill(r, MED_BG);
    panel(r);
    med_text(r.x + 8, r.y + 6, &w.ext.label, MED_HINT, 1, r.w - 16);
    let color = if w.ext.due {
        prio_color(Prio::Med)
    } else if w.shown == "--:--" {
        MED_HINT
    } else {
        MED_TEXT
    };
    if let Some(sc) = fit(&w.shown, r.w - 16, &[3, 2, 1]) {
        text(r.x + 8, r.y + 26, &w.shown, color, sc, r.w - 16);
    }
}

fn draw_nibp_cycle(w: &MedWidget, r: Rect) {
    fill(r, MED_BG);
    panel(r);
    let b = nibp_button(r);
    let avail = b.x - r.x - 16;
    med_text(r.x + 8, r.y + 6, &w.ext.label, MED_HINT, 1, avail);
    if let Some(sc) = fit(&w.shown, avail, &[2, 1]) {
        let color = if w.shown.ends_with("DUE") {
            prio_color(Prio::Med)
        } else {
            MED_TEXT
        };
        text(r.x + 8, r.y + 30, &w.shown, color, sc, avail);
    }
    draw_button_box(b, "Start BP");
}

fn draw_infusion(w: &MedWidget, r: Rect) {
    fill(r, MED_BG);
    panel(r);
    let ch = metrics().char_h;
    let ok = !w.shown.contains("---");
    let color = if ok { w.color } else { MED_HINT };
    match fit(&w.shown, r.w - 16, &[2, 1]) {
        Some(sc) => {
            let lh = ch * i32::try_from(sc).unwrap_or(1);
            text(r.x + 8, r.y + (r.h - lh) / 2, &w.shown, color, sc, r.w - 16);
        }
        None => {
            whole(r.x + 8, r.y + (r.h - ch) / 2, "###", color, 1, r.w - 16);
        }
    }
}

fn draw_fluid(w: &MedWidget, r: Rect) {
    fill(r, MED_BG);
    panel(r);
    let ch = metrics().char_h;
    med_text(r.x + 8, r.y + 4, &w.ext.label, MED_HINT, 1, r.w - 16);
    let b = fluid_input(r);
    fill(b, MED_BG);
    outline(b, if w.ext.focused { MED_FOCUS } else { MED_HINT });
    let (entry, color) = if w.ext.fluid_in.is_empty() && !w.ext.focused {
        (String::from("IN mL: tap to enter"), MED_HINT)
    } else {
        let caret = if w.ext.focused { "_" } else { "" };
        (alloc::format!("IN mL: {}{caret}", w.ext.fluid_in), MED_TEXT)
    };
    let sc = fit(&entry, b.w - 12, &[2, 1]).unwrap_or(1);
    let lh = ch * i32::try_from(sc).unwrap_or(1);
    text(b.x + 6, b.y + (b.h - lh) / 2, &entry, color, sc, b.w - 12);
    let line_y = b.y + b.h + 4;
    let mut bottom = line_y;
    if let Some(sc) = fit(&w.shown, r.w - 16, &[2, 1]) {
        text(r.x + 8, line_y, &w.shown, MED_TEXT, sc, r.w - 16);
        bottom = line_y + ch * i32::try_from(sc).unwrap_or(1);
    } else {
        whole(r.x + 8, line_y, "###", MED_TEXT, 1, r.w - 16);
    }
    // Rates beside the balance, whole or not at all (their values are on
    // their own vital tiles; a cut rate would misreport).
    if !w.note.is_empty() && bottom + 2 + ch <= r.y + r.h - 2 {
        whole(r.x + 8, bottom + 2, &w.note, MED_HINT, 1, r.w - 16);
    }
}

/// Bed grid: one tile per bed - name, (case mode) phase, the values line
/// (stacked one reading per row when the line does not fit), and the note
/// below the values or `LIMIT` (never over a value; Task 1 carry-in).
fn draw_bed_grid(w: &MedWidget, r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    let x = &w.ext;
    let Ok(cols) = i32::try_from(x.grid_cols.min(x.beds).max(1)) else {
        return;
    };
    let tw = ((r.w - P2A_GAP * (cols - 1)) / cols).max(0);
    for (k, tile) in x.tiles.iter().enumerate() {
        let k = i32::try_from(k).unwrap_or(0);
        let t = Rect {
            x: r.x + (k % cols) * (tw + P2A_GAP),
            y: r.y + (k / cols) * 140,
            w: tw,
            h: 140 - P2A_GAP,
        };
        panel(t);
        let max_w = t.w - 16;
        whole(t.x + 8, t.y + 4, &tile.lines[0], MED_TEXT, 2, max_w);
        let mut y = t.y + 2 * ch + 8;
        if x.case_mode {
            whole(t.x + 8, y, &tile.phase, MED_HINT, 1, max_w);
            y += ch + 4;
        }
        if let Some(sc) = fit(&tile.lines[1], max_w, &[2, 1]) {
            text(t.x + 8, y, &tile.lines[1], MED_TEXT, sc, max_w);
            y += ch * i32::try_from(sc).unwrap_or(1);
        } else {
            for item in tile.lines[1].split("  ") {
                if y + ch > t.y + t.h - 6 || !whole(t.x + 8, y, item, MED_TEXT, 1, max_w) {
                    whole(t.x + 8, y, "###", MED_TEXT, 1, max_w);
                    break;
                }
                y += ch + 2;
            }
        }
        draw_note_below(
            &tile.lines[2],
            tile.note_color,
            t.x + 8,
            y + 2,
            t.y + t.h - 6,
            max_w,
        );
    }
}

// ── Phase 3 (2026-11-05) ────────────────────────────────────────────────────
// Montage / spectral / loop / distribution / categorical / results widgets.
// Same rules as phase 1/2a: the refresh pass copies out of the bus under one
// vitals lock, the draw fns read only the widget's own state, and a signal
// that is not Ok shows `---` plus the quality tag, never a stale value.

/// `window=` attr -> (trend samples, name) — the same mapping as the
/// phase-2a trend arm.
fn window_samples(attr: Option<&str>) -> (usize, &'static str) {
    match attr {
        Some("15m") => (180, "15m"),
        Some("4h") => (2_880, "4h"),
        Some("8h") => (5_760, "8h"),
        Some("24h") => (super::vitals_trend::TREND_SAMPLES, "24h"),
        _ => (720, "1h"),
    }
}

/// A `src` list of up to 12 signals (montage kinds), each resolved.
fn wide_cols(cat: &Catalog, du: &DisplayUnits, src: &str) -> Vec<Col> {
    src.split(',')
        .map(|s| s.trim_matches(' '))
        .filter(|s| !s.is_empty())
        .map(|s| resolve(cat, du, s))
        .collect()
}

/// The newest `buf.len()` samples of wave slot `i` (oldest first), and the
/// head seen.  Reads the tail of the ring (a window opened late gets what the
/// ring holds, never invented samples).
fn wave_tail(bus: &super::vitals_bus::Bus, i: usize, out: &mut [i16]) -> (u64, usize) {
    let head = bus.wave_head(i);
    let want = out.len().min(head as usize);
    if want == 0 {
        return (head, 0);
    }
    let r = bus.wave_read(i, head - want as u64, out);
    (head, r.n)
}

/// Copy each channel's newest samples into its buffer (full refresh per
/// second for the diagnostic views — 12-lead, strip, loop).
fn refresh_wave_view(w: &mut MedWidget, beds: &Beds<'_>, now: u32) -> bool {
    let mut changed = false;
    let mut any_ok = false;
    for (k, c) in w.ext.cols.iter().enumerate() {
        let Some(st) = w.ext.ch_state.get_mut(k) else {
            break;
        };
        let Some((b, i)) = bed_of(beds, c.bed).zip(c.sig) else {
            continue;
        };
        let q = b.bus.wave_quality(i, now);
        let (head, n) = wave_tail(&b.bus, i, &mut st.buf);
        if head != st.last_abs || n != st.pending {
            st.last_abs = head;
            st.pending = n;
            changed = true;
        }
        if q == Quality::Ok {
            any_ok = true;
        }
        st.q = q;
    }
    // Spectrogram appends a column per refresh instead of copying a window.
    if w.kind == MedKind::Spectrogram {
        return refresh_spectrogram(w, beds, now) || changed;
    }
    let tag = if any_ok {
        Quality::Ok
    } else {
        Quality::Disconnected
    };
    if tag != w.ext.q {
        w.ext.q = tag;
        changed = true;
    }
    changed
}

/// Per-poll refresh of a wave_stack: copy only the NEW samples per channel
/// (partial draw like the phase-1 wave sweep).
fn refresh_wave_stack(w: &mut MedWidget, beds: &Beds<'_>) -> bool {
    let now = super::vitals::now_ms();
    let mut changed = false;
    for (k, c) in w.ext.cols.iter().enumerate() {
        let Some(st) = w.ext.ch_state.get_mut(k) else {
            break;
        };
        let Some((b, i)) = bed_of(beds, c.bed).zip(c.sig) else {
            continue;
        };
        let head = b.bus.wave_head(i);
        let q = b.bus.wave_quality(i, now);
        if head < st.last_abs || q != st.q {
            // Bus re-allocated or a lead came on/off: restart the channel.
            st.last_abs = head;
            st.pending = 0;
            st.q = q;
            w.wave_full = true;
            changed = true;
            continue;
        }
        if q != Quality::Ok || head <= st.last_abs {
            continue;
        }
        let r = b.bus.wave_read(i, st.last_abs, &mut st.buf);
        st.pending = r.n;
        st.last_abs += r.skipped + r.n as u64;
        if r.n > 0 {
            changed = true;
        }
    }
    changed
}

/// Spectrogram column: integer energy per bin over the last `n` samples of
/// the bound wave (Goertzel-free: DFT magnitude per bin via libm trig at
/// 16 bins x 1 s — bounded and per-second).
fn refresh_spectrogram(w: &mut MedWidget, beds: &Beds<'_>, _now: u32) -> bool {
    let Some(c) = w.ext.cols.first() else {
        return false;
    };
    let Some((b, i)) = bed_of(beds, c.bed).zip(c.sig) else {
        return false;
    };
    let rate = w.ext.spec_rate.max(1);
    let n = (rate as usize).min(WAVE_READ_MAX);
    let Some(st) = w.ext.ch_state.first_mut() else {
        return false;
    };
    let cap = st.buf.len().min(n);
    let (_, got) = wave_tail(&b.bus, i, &mut st.buf[..cap]);
    let col = spectrogram_column(&st.buf[..got], rate, w.ext.spec_fmax, w.ext.spec_bins);
    if w.ext.spec.len() >= w.ext.spec_bins * SPEC_MAX_COLS {
        let drop = w.ext.spec_bins;
        w.ext.spec.drain(..drop);
    }
    w.ext.spec.extend_from_slice(&col);
    true
}

/// One spectrogram column: `bins` intensities 0..=255, low bin first.
fn spectrogram_column(samples: &[i16], rate: u32, fmax: u16, bins: usize) -> Vec<u8> {
    let n = samples.len();
    let mut col = Vec::with_capacity(bins);
    if n < 8 || rate == 0 {
        return alloc::vec![0; bins];
    }
    for b in 1..=bins {
        // bin b covers f = b * fmax / bins Hz; Goertzel via direct DFT sum.
        let f = b as f32 * fmax as f32 / bins as f32;
        let step = 2.0 * core::f32::consts::PI * f / rate as f32;
        let (mut re, mut im) = (0.0f32, 0.0f32);
        for (k, &s) in samples.iter().enumerate() {
            let a = step * k as f32;
            let v = f32::from(s) / 32768.0;
            re += v * libm::cosf(a);
            im += v * libm::sinf(a);
        }
        let mag = libm::sqrtf(re * re + im * im) / n as f32;
        col.push((mag * 600.0).clamp(0.0, 255.0) as u8);
    }
    col
}

/// Cap of stored spectrogram columns (2 px per column at a 640 px plot).
const SPEC_MAX_COLS: usize = 320;

/// Heat/gray intensity -> ARGB.
fn spec_color(v: u8, heat: bool) -> u32 {
    let v = u32::from(v);
    if heat {
        // black -> red -> yellow -> white
        let (r, g, b) = if v < 85 {
            (v * 3, 0, 0)
        } else if v < 170 {
            (255, (v - 85) * 3, 0)
        } else {
            (255, 255, (v - 170) * 3)
        };
        0xFF00_0000 | (r << 16) | (g << 8) | b
    } else {
        0xFF00_0000 | (v << 16) | (v << 8) | v
    }
}

/// The phase-3 text-ish widgets' refresh (per second, from refresh_text's
/// catch-all): copies into ext + `shown`/`note`.
fn refresh_p3_text(w: &mut MedWidget, beds: &Beds<'_>, cat: &Catalog, now: u32) -> bool {
    let x = &mut w.ext;
    let numeric = |beds: &Beds<'_>, c: &Col| {
        bed_of(beds, c.bed)
            .zip(c.sig)
            .map_or_else(dead_reading, |(b, i)| b.bus.numeric(i, now))
    };
    match w.kind {
        MedKind::BarRange => {
            let Some(c) = x.cols.first() else {
                return false;
            };
            let r = numeric(beds, c);
            let changed = r.value != x.num || r.quality != x.q;
            x.num = r.value;
            x.q = r.quality;
            w.shown = if r.quality == Quality::Ok {
                fmt_view(r.value, &c.view)
            } else {
                String::from("---")
            };
            w.note = if r.quality == Quality::Ok {
                String::new()
            } else {
                String::from(quality_tag(r.quality))
            };
            changed
        }
        MedKind::Delta => {
            let Some(c) = x.cols.first() else {
                return false;
            };
            let r = numeric(beds, c);
            let base = if x.options.first().is_some_and(|o| o == "start") || x.cycle_s == 0 {
                // baseline=start: the first non-gap sample in the window.
                x.buf.iter().copied().find(|&v| v != GAP)
            } else {
                x.options.first().and_then(|s| s.parse::<i32>().ok())
            };
            // Refresh the window copy (5 s cadence trend store).
            let series = bed_of(beds, c.bed)
                .and_then(|b| b.trend)
                .zip(c.sig)
                .and_then(|(t, i)| t.series(i, c.part));
            if let Some(s) = series {
                let n = x.buf.len();
                let got = s.window(n, &mut x.buf);
                x.buf.copy_within(0..got, n - got);
                x.buf[..n - got].fill(GAP);
            }
            let cur_ok = r.quality == Quality::Ok;
            w.shown = match (cur_ok, base) {
                (true, Some(b)) => {
                    let d = r.value - b;
                    let arrow = if d > 5 {
                        "^"
                    } else if d < -5 {
                        "v"
                    } else {
                        "="
                    };
                    alloc::format!(
                        "{} {} ({})",
                        fmt_view(r.value, &c.view),
                        arrow,
                        fmt_x10(c.view.convert_delta(d), c.view.digits())
                    )
                }
                (false, _) => alloc::format!("---  {}", quality_tag(r.quality)),
                _ => String::from("---"),
            };
            true
        }
        MedKind::Histogram | MedKind::StateTimeline | MedKind::Scatter => {
            // Trend-window kinds: copy the window(s), then draw reads ext.
            let series_of = |k: usize| {
                let c = x.cols.get(k)?;
                bed_of(beds, c.bed)
                    .and_then(|b| b.trend)
                    .zip(c.sig)
                    .and_then(|(t, i)| t.series(i, c.part))
            };
            let copy = |buf: &mut Vec<i32>, s: Option<&super::vitals_trend::Series>| {
                let n = buf.len();
                let got = s.map_or(0, |s| s.window(n, buf));
                buf.copy_within(0..got, n - got);
                buf[..n - got].fill(GAP);
            };
            copy(&mut x.buf, series_of(0));
            if w.kind == MedKind::Scatter {
                copy(&mut x.buf2, series_of(1));
            }
            if w.kind == MedKind::Histogram {
                histogram_bins(x);
            }
            true
        }
        MedKind::StateChip => {
            let Some(c) = x.cols.first() else {
                return false;
            };
            let r = numeric(beds, c);
            let label = if r.quality == Quality::Ok {
                c.sig
                    .and_then(|i| cat.signals.get(i))
                    .and_then(|s| {
                        s.map
                            .iter()
                            .find(|(code, _)| *code == r.value)
                            .map(|(_, l)| l.clone())
                    })
                    .unwrap_or_else(|| alloc::format!("code {}", r.value))
            } else {
                alloc::format!("---  {}", quality_tag(r.quality))
            };
            let changed = label != w.shown;
            w.shown = label;
            changed
        }
        MedKind::Results => {
            let Some(c) = x.cols.first() else {
                return false;
            };
            let Some((rows, q)) = bed_of(beds, c.bed)
                .zip(c.sig)
                .and_then(|(b, i)| b.bus.table(i, now))
            else {
                return false;
            };
            let changed =
                rows != x.table_rows.as_slice() || (q != Quality::Ok) != (x.q != Quality::Ok);
            x.table_rows.clear();
            x.table_rows.extend_from_slice(rows);
            x.q = q;
            w.shown = alloc::format!("{} rows", rows.len());
            changed
        }
        MedKind::Timeline => {
            let Some(b) = bed_of(beds, 0) else {
                return false;
            };
            let mut tl: Vec<(u32, char)> = Vec::new();
            let win_s = x.window as u32 * (TREND_PERIOD_MS / 1000);
            for e in b.events.events() {
                let age = now.wrapping_sub(e.t_ms) / 1000;
                if age <= win_s {
                    tl.push((age, e.label.chars().next().unwrap_or('?')));
                }
            }
            let changed = tl != x.tl;
            x.tl = tl;
            w.shown = alloc::format!("{} events", x.tl.len());
            changed
        }
        MedKind::EventCounter => {
            let Some(b) = bed_of(beds, 0) else {
                return false;
            };
            let win_s = x.window as u32 * (TREND_PERIOD_MS / 1000);
            let mut parts: Vec<String> = Vec::new();
            for opt in &x.options {
                let n = b
                    .events
                    .events()
                    .iter()
                    .filter(|e| &e.label == opt && now.wrapping_sub(e.t_ms) / 1000 <= win_s)
                    .count();
                parts.push(alloc::format!("{opt} x{n}"));
            }
            let line = parts.join("  ");
            let changed = line != w.shown;
            w.shown = line;
            changed
        }
        _ => false,
    }
}

/// Histogram of the trend window into `ext.bins` (GAPs skipped).
fn histogram_bins(x: &mut Ext) {
    let vals: Vec<i32> = x.buf.iter().copied().filter(|&v| v != GAP).collect();
    let n = x.bins.len().max(1);
    for b in x.bins.iter_mut() {
        *b = 0;
    }
    let (Some(&lo), Some(&hi)) = (vals.iter().min(), vals.iter().max()) else {
        return;
    };
    let span = (hi - lo).max(1);
    for v in vals {
        let bin = (((v - lo) * n as i32) / (span + 1)) as usize;
        x.bins[bin.min(n - 1)] += 1;
    }
}

// ── Phase 3 drawing ─────────────────────────────────────────────────────────

/// Wave-stack header: label + channel names + speed.
fn stack_head(w: &MedWidget) -> String {
    let names: Vec<&str> = w.ext.cols.iter().map(|c| c.label.as_str()).collect();
    let speed = match w.speed_x100 {
        5000 => "50",
        1250 => "12.5",
        625 => "6.25",
        _ => "25",
    };
    alloc::format!("{}  {}  {} mm/s", w.label, names.join(" "), speed)
}

/// wave_stack: one strip per channel, each swept with its own cursor; only
/// the new columns are drawn (same partial discipline as the phase-1 wave).
fn draw_wave_stack(w: &mut MedWidget, r: Rect, partial: bool) {
    let ch = metrics().char_h;
    if !partial || w.wave_full {
        fill(r, MED_BG);
        med_text(r.x + 4, r.y + 2, &stack_head(w), w.color, 1, r.w - 8);
        w.wave_full = false;
        for st in w.ext.ch_state.iter_mut() {
            st.cursor = 0;
            st.last_y = NO_PREV_Y;
            st.drawn = 0;
            st.col_abs = 0;
        }
    }
    let n_ch = w.ext.cols.len().max(1) as i32;
    let strip_h = ((r.h - ch - 6) / n_ch).max(8);
    for (k, c) in w.ext.cols.iter().enumerate() {
        let plot = Rect {
            x: r.x + 10,
            y: r.y + ch + 4 + k as i32 * strip_h,
            w: (r.w - 14).max(0),
            h: strip_h - 2,
        };
        let Some(st) = w.ext.ch_state.get_mut(k) else {
            break;
        };
        if st.q != Quality::Ok {
            whole(
                plot.x + 8,
                plot.y,
                &alloc::format!("{} ---  {}", c.label, quality_tag(st.q)),
                MED_HINT,
                1,
                plot.w - 8,
            );
            continue;
        }
        // Same column sweep as draw_wave_columns, per channel.
        let n = core::mem::take(&mut st.pending);
        if plot.w <= 0 || plot.h <= 0 || n == 0 {
            continue;
        }
        let rate = st.rate.max(1);
        let gap = WAVE_ERASE_GAP.min(plot.w - 1);
        let period = 100 * u64::from(rate);
        let period_px = u64::from(w.speed_x100) * u64::from(WAVE_PX_PER_MM);
        for k in 0..n {
            let y = wave_y(plot, st.buf[k]);
            if st.last_y == NO_PREV_Y {
                st.last_y = y;
            }
            st.drawn += 1;
            let target = u64::from(wave_px(st.drawn, rate, w.speed_x100, WAVE_PX_PER_MM));
            if target <= st.col_abs {
                if st.col_abs > 0 {
                    let c = (st.cursor + plot.w - 1) % plot.w;
                    span(plot.x + c, st.last_y, y, st.color);
                }
                st.last_y = y;
            } else {
                let steps = target - st.col_abs;
                let y0 = st.last_y;
                let mut prev = y0;
                for j in 0..steps {
                    let cx = st.cursor;
                    let col = |cxi: i32| Rect {
                        x: plot.x + cxi,
                        y: plot.y,
                        w: 1,
                        h: plot.h,
                    };
                    fill(col(cx), MED_BG);
                    if gap > 0 {
                        fill(col((cx + gap) % plot.w), MED_BG);
                    }
                    let frac = i64::try_from(j + 1).unwrap_or(1);
                    let tot = i64::try_from(steps).unwrap_or(1);
                    let yc =
                        i32::try_from(i64::from(y0) + i64::from(y - y0) * frac / tot).unwrap_or(y);
                    span(plot.x + cx, prev, yc, st.color);
                    prev = yc;
                    st.cursor = (cx + 1) % plot.w;
                }
                st.col_abs = target;
                st.last_y = y;
            }
            if st.drawn >= period && st.col_abs >= period_px {
                st.drawn -= period;
                st.col_abs -= period_px;
            }
        }
    }
}

/// A frozen mini-trace of `buf` (oldest first) into `plot`, whole (these
/// views refresh once per second, so a full redraw of the small area is
/// fine).
fn trace(plot: Rect, buf: &[i16], color: u32) {
    if plot.w < 2 || plot.h < 2 || buf.is_empty() {
        return;
    }
    let n = buf.len();
    let mut prev: Option<(i32, i32)> = None;
    for cx in 0..plot.w {
        let s = buf[cx as usize * n / plot.w as usize];
        let y = wave_y(plot, s);
        match prev {
            None => span(plot.x + cx, y, y, color),
            Some((_, py)) => span(plot.x + cx, py, y, color),
        }
        prev = Some((cx, y));
    }
}

/// twelve_lead: 3x4 grid of 2.5 s segments + a full-width rhythm strip of
/// the second channel (II by convention), refreshed once per second.
fn draw_twelve_lead(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    med_text(r.x + 4, r.y + 2, &w.label, w.color, 1, r.w - 8);
    if w.ext.q != Quality::Ok {
        whole(
            r.x + 8,
            r.y + r.h / 2,
            &alloc::format!("---  {}", quality_tag(w.ext.q)),
            MED_TEXT,
            2,
            r.w - 16,
        );
        return;
    }
    let strip_h = r.h / 4;
    let cell_h = (r.h - ch - 8 - strip_h) / 3;
    let cell_w = r.w / 4;
    for k in 0..w.ext.cols.len().min(12) {
        let (row, col) = (k as i32 / 4, k as i32 % 4);
        let cell = Rect {
            x: r.x + col * cell_w,
            y: r.y + ch + 4 + row * cell_h,
            w: cell_w - 2,
            h: cell_h - 2,
        };
        let name = &w.ext.cols[k].label;
        whole(cell.x + 2, cell.y, name, MED_HINT, 1, cell.w - 4);
        if let Some(st) = w.ext.ch_state.get(k) {
            let plot = Rect {
                x: cell.x,
                y: cell.y + ch,
                w: cell.w,
                h: (cell.h - ch).max(0),
            };
            trace(plot, &st.buf[..st.pending.min(st.buf.len())], st.color);
        }
    }
    if let Some(st) = w.ext.ch_state.get(1) {
        let plot = Rect {
            x: r.x + 4,
            y: r.y + ch + 6 + 3 * cell_h,
            w: r.w - 8,
            h: strip_h - 4,
        };
        trace(plot, &st.buf[..st.pending.min(st.buf.len())], st.color);
    }
}

/// strip: the last `seconds` of one wave, full width (a capture-style view).
fn draw_strip(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    med_text(r.x + 4, r.y + 2, &w.label, w.color, 1, r.w - 8);
    let plot = Rect {
        x: r.x + 4,
        y: r.y + ch + 4,
        w: (r.w - 8).max(0),
        h: (r.h - ch - 6).max(0),
    };
    let Some(st) = w.ext.ch_state.first() else {
        return;
    };
    if st.q != Quality::Ok {
        whole(
            plot.x + 8,
            plot.y + (plot.h - ch) / 2,
            &alloc::format!("---  {}", quality_tag(st.q)),
            MED_TEXT,
            1,
            plot.w - 16,
        );
        return;
    }
    trace(plot, &st.buf[..st.pending.min(st.buf.len())], st.color);
}

/// spectrogram: time columns x frequency bins, one new column per second.
fn draw_spectrogram(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    med_text(
        r.x + 4,
        r.y + 2,
        &alloc::format!("{}  DSA 0..{} Hz", w.label, w.ext.spec_fmax),
        w.color,
        1,
        r.w - 8,
    );
    let plot = Rect {
        x: r.x + 4,
        y: r.y + ch + 4,
        w: (r.w - 8).max(0),
        h: (r.h - ch - 6).max(0),
    };
    let bins = w.ext.spec_bins.max(1);
    let bin_h = (plot.h / bins as i32).max(1);
    let cols = w.ext.spec.len() / bins;
    // Draw right-aligned (newest last), 2 px per column.
    for cx in 0..cols {
        let x = plot.x + plot.w - 2 * (cols - cx) as i32;
        if x < plot.x {
            continue;
        }
        for b in 0..bins {
            let v = w.ext.spec[cx * bins + b];
            // Low frequencies at the bottom.
            let y = plot.y + plot.h - (b as i32 + 1) * bin_h;
            fill(
                Rect {
                    x,
                    y,
                    w: 2,
                    h: bin_h,
                },
                spec_color(v, w.ext.spec_heat),
            );
        }
    }
}

/// loop: x/y of the last cycle as a connected polyline (P-V / F-V style).
fn draw_loop_xy(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    let head = alloc::format!(
        "{}  {} vs {}",
        w.label,
        w.ext.cols.first().map_or("", |c| c.label.as_str()),
        w.ext.cols.get(1).map_or("", |c| c.label.as_str())
    );
    med_text(r.x + 4, r.y + 2, &head, w.color, 1, r.w - 8);
    let plot = Rect {
        x: r.x + 8,
        y: r.y + ch + 6,
        w: (r.w - 16).max(0),
        h: (r.h - ch - 10).max(0),
    };
    let (Some(sx), Some(sy)) = (w.ext.ch_state.first(), w.ext.ch_state.get(1)) else {
        return;
    };
    if sx.q != Quality::Ok || sy.q != Quality::Ok {
        whole(
            plot.x + 8,
            plot.y + (plot.h - ch) / 2,
            &alloc::format!("---  {}", quality_tag(Quality::Disconnected)),
            MED_TEXT,
            1,
            plot.w - 16,
        );
        return;
    }
    let (xs, ys) = (
        &sx.buf[..sx.pending.min(sx.buf.len())],
        &sy.buf[..sy.pending.min(sy.buf.len())],
    );
    let n = xs.len().min(ys.len());
    if n < 4 || plot.w < 2 || plot.h < 2 {
        return;
    }
    let (xmin, xmax) = xs[..n]
        .iter()
        .fold((i16::MAX, i16::MIN), |(a, b), &v| (a.min(v), b.max(v)));
    let (ymin, ymax) = ys[..n]
        .iter()
        .fold((i16::MAX, i16::MIN), |(a, b), &v| (a.min(v), b.max(v)));
    // Widened BEFORE subtracting (2026-11-27): a bipolar wave such as flow
    // spans more than i16::MAX peak to peak, so `ymax - ymin` in i16
    // overflowed - a panic in the debug build (QEMU, the flow-volume loop of
    // `vent_loops`) and a wrapped, garbage scale in release.
    let xspan = (i32::from(xmax) - i32::from(xmin)).max(1);
    let yspan = (i32::from(ymax) - i32::from(ymin)).max(1);
    let map = |x: i16, y: i16| {
        (
            plot.x + (i32::from(x) - i32::from(xmin)) * (plot.w - 1) / xspan,
            plot.y + plot.h - 1 - (i32::from(y) - i32::from(ymin)) * (plot.h - 1) / yspan,
        )
    };
    let mut prev: Option<(i32, i32)> = None;
    // Decimate to at most 2 points per column.
    let step = (n / (plot.w as usize * 2).max(1)).max(1);
    for k in (0..n).step_by(step) {
        let (cx, cy) = map(xs[k], ys[k]);
        match prev {
            None => span(cx, cy, cy, w.color),
            Some((qx, qy)) => {
                // Vertical-ish spans + horizontal steps between points.
                let steps = (cx - qx).abs().max(1);
                for j in 1..=steps {
                    let x = qx + (cx - qx) * j / steps;
                    let y = qy + (cy - qy) * j / steps;
                    span(x, y, y, w.color);
                }
            }
        }
        prev = Some((cx, cy));
    }
}

/// scatter: trend pairs (x, y) as dots, latest brightest.
fn draw_scatter(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    let head = alloc::format!(
        "{}  {} vs {}  {}",
        w.label,
        w.ext.cols.first().map_or("", |c| c.label.as_str()),
        w.ext.cols.get(1).map_or("", |c| c.label.as_str()),
        w.ext.window_name
    );
    med_text(r.x + 4, r.y + 2, &head, w.color, 1, r.w - 8);
    let plot = Rect {
        x: r.x + 8,
        y: r.y + ch + 6,
        w: (r.w - 16).max(0),
        h: (r.h - ch - 10).max(0),
    };
    let pts: Vec<(i32, i32)> = w
        .ext
        .buf
        .iter()
        .zip(w.ext.buf2.iter())
        .filter(|(a, b)| **a != GAP && **b != GAP)
        .map(|(a, b)| (*a, *b))
        .collect();
    if pts.len() < 2 || plot.w < 2 || plot.h < 2 {
        whole(plot.x + 8, plot.y + 4, "---", MED_HINT, 1, plot.w - 16);
        return;
    }
    let (xmin, xmax) = pts
        .iter()
        .fold((i32::MAX, i32::MIN), |(a, b), &p| (a.min(p.0), b.max(p.0)));
    let (ymin, ymax) = pts
        .iter()
        .fold((i32::MAX, i32::MIN), |(a, b), &p| (a.min(p.1), b.max(p.1)));
    let xspan = (xmax - xmin).max(1);
    let yspan = (ymax - ymin).max(1);
    for &(x, y) in &pts {
        let cx = plot.x + (x - xmin) * (plot.w - 1) / xspan;
        let cy = plot.y + plot.h - 1 - (y - ymin) * (plot.h - 1) / yspan;
        fill(
            Rect {
                x: cx,
                y: cy,
                w: 2,
                h: 2,
            },
            w.color,
        );
    }
}

/// histogram: bin bars of the window (time-in-range views).
fn draw_histogram(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    med_text(
        r.x + 4,
        r.y + 2,
        &alloc::format!("{}  {}", w.label, w.ext.window_name),
        w.color,
        1,
        r.w - 8,
    );
    let plot = Rect {
        x: r.x + 8,
        y: r.y + ch + 6,
        w: (r.w - 16).max(0),
        h: (r.h - ch - 10).max(0),
    };
    let n = w.ext.bins.len();
    if n == 0 || plot.w < 2 || plot.h < 2 {
        return;
    }
    let max = w.ext.bins.iter().copied().max().unwrap_or(0).max(1);
    let bw = (plot.w / n as i32).max(1);
    for (k, &c) in w.ext.bins.iter().enumerate() {
        let h = c * (plot.h - 1) / max;
        fill(
            Rect {
                x: plot.x + k as i32 * bw,
                y: plot.y + plot.h - h,
                w: (bw - 1).max(1),
                h: h.max(1),
            },
            w.color,
        );
    }
}

/// bar_range: the catalog range as a track, the target zone, and the value
/// marker; the number repeats (colour is never the only cue).
fn draw_bar_range(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    panel(r);
    let ch = metrics().char_h;
    med_text(r.x + 8, r.y + 4, &w.label, MED_HINT, 1, r.w / 2);
    let (lo, hi) = match (w.doc_lo, w.doc_hi) {
        (Some(lo), Some(hi)) if lo < hi => (lo, hi),
        _ => (0, 1000),
    };
    let bar = Rect {
        x: r.x + 8,
        y: r.y + r.h - ch - 12,
        w: (r.w - 16).max(0),
        h: 8,
    };
    fill(bar, MED_BAND);
    if let (Some(tlo), Some(thi)) = w.ext.target {
        let x0 = bar.x + (tlo - lo).clamp(0, hi - lo) * (bar.w - 1) / (hi - lo);
        let x1 = bar.x + (thi - lo).clamp(0, hi - lo) * (bar.w - 1) / (hi - lo);
        fill(
            Rect {
                x: x0,
                y: bar.y,
                w: (x1 - x0).max(1),
                h: bar.h,
            },
            0xFF1C_4A_38,
        );
    }
    if w.ext.q == Quality::Ok {
        let cx = bar.x + (w.ext.num - lo).clamp(0, hi - lo) * (bar.w - 1) / (hi - lo);
        fill(
            Rect {
                x: cx - 1,
                y: bar.y - 4,
                w: 3,
                h: bar.h + 8,
            },
            w.color,
        );
    }
    let shown_color = if w.ext.q == Quality::Ok {
        w.color
    } else {
        MED_HINT
    };
    let _ = whole(r.x + 8, r.y + 4 + ch, &w.shown, shown_color, 2, r.w / 2);
    if !w.note.is_empty() {
        whole(r.x + 8, r.y + 4 + 3 * ch, &w.note, MED_HINT, 1, r.w - 16);
    }
}

/// delta: big current value plus the change arrow and amount.
fn draw_delta(w: &mut MedWidget, r: Rect, app: &App) {
    let _ = app;
    fill(r, MED_BG);
    panel(r);
    let ch = metrics().char_h;
    med_text(r.x + 8, r.y + 4, &w.label, MED_HINT, 1, r.w - 16);
    let color = if w.shown.starts_with("---") {
        MED_HINT
    } else {
        w.color
    };
    let _ = whole(r.x + 8, r.y + 4 + ch + 2, &w.shown, color, 1, r.w - 16);
}

/// state chip: the mapped categorical label in the catalog colour.
fn draw_state_chip(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    panel(r);
    let ch = metrics().char_h;
    med_text(r.x + 8, r.y + 4, &w.label, MED_HINT, 1, r.w / 2);
    let color = if w.shown.starts_with("---") {
        MED_HINT
    } else {
        w.color
    };
    let _ = whole(r.x + 8, r.y + 4 + ch + 2, &w.shown, color, 2, r.w - 16);
}

/// results: analyser rows with H/L/C flags (flag colour AND letter — colour
/// is never the only cue).
fn draw_results(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    let head = alloc::format!("{}  {}", w.label, w.shown);
    med_text(r.x + 4, r.y + 2, &head, w.color, 1, r.w - 8);
    let mut y = r.y + ch + 4;
    for (name, value, flag) in &w.ext.table_rows {
        if y + ch > r.y + r.h {
            break;
        }
        let fc = match flag.as_str() {
            "H" => 0xFFFF_EB3B,
            "L" => 0xFF00_E5FF,
            "C" => 0xFFFF_5252,
            _ => MED_TEXT,
        };
        let line = alloc::format!("{name}  {value}");
        let _ = whole(r.x + 8, y, &line, MED_TEXT, 1, r.w - 60);
        if flag != "ok" {
            let _ = whole(r.x + r.w - 40, y, flag, fc, 1, 36);
        }
        y += 20;
    }
}

/// state_timeline: categorical codes as colour bands over the window.
fn draw_state_timeline(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    med_text(
        r.x + 4,
        r.y + 2,
        &alloc::format!("{}  {}", w.label, w.ext.window_name),
        w.color,
        1,
        r.w - 8,
    );
    let plot = Rect {
        x: r.x + 8,
        y: r.y + ch + 6,
        w: (r.w - 16).max(0),
        h: (r.h - ch - 10).max(0),
    };
    let n = w.ext.buf.len();
    if n == 0 || plot.w < 2 {
        return;
    }
    let palette = [
        0xFFEE_EEEE,
        0xFF44_8AFF,
        0xFFB3_88FF,
        0xFF1C_4A_38,
        0xFFFF_EB3B,
        0xFFFF_5252,
    ];
    for cx in 0..plot.w {
        let v = w.ext.buf[cx as usize * n / plot.w as usize];
        if v == GAP {
            continue;
        }
        let color = palette[(v as usize) % palette.len()];
        fill(
            Rect {
                x: plot.x + cx,
                y: plot.y,
                w: 1,
                h: plot.h,
            },
            color,
        );
    }
}

/// timeline: event markers on a horizontal time axis (newest at the right).
fn draw_timeline(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    med_text(
        r.x + 4,
        r.y + 2,
        &alloc::format!(
            "Events  {}  ({} ago..now)",
            w.ext.window_name,
            w.ext.window_name
        ),
        w.color,
        1,
        r.w - 8,
    );
    let axis_y = r.y + r.h - ch - 6;
    fill(
        Rect {
            x: r.x + 8,
            y: axis_y,
            w: r.w - 16,
            h: 1,
        },
        MED_HINT,
    );
    let win_s = (w.ext.window as u32 * (TREND_PERIOD_MS / 1000)).max(1) as i32;
    for &(age, letter) in &w.ext.tl {
        let x = r.x + r.w - 16 - (age as i32) * (r.w - 24) / win_s;
        if x < r.x + 8 {
            continue;
        }
        fill(
            Rect {
                x,
                y: axis_y - 6,
                w: 2,
                h: 8,
            },
            w.color,
        );
        whole(
            x - 2,
            axis_y - 6 - ch,
            &alloc::format!("{letter}"),
            w.color,
            1,
            12,
        );
    }
}

/// event_counter: one "label xN" segment per option.
fn draw_event_counter(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    panel(r);
    let ch = metrics().char_h;
    let _ = whole(
        r.x + 8,
        r.y + (r.h - ch) / 2,
        &w.shown,
        w.color,
        1,
        r.w - 16,
    );
}

// ── Phase 4: imaging / video ────────────────────────────────────────────────

/// Grayscale byte -> ARGB.
fn gray(v: u8) -> u32 {
    0xFF00_0000 | (u32::from(v) << 16) | (u32::from(v) << 8) | u32::from(v)
}

/// Nearest-neighbor blit of the widget's frame into `plot`, through its
/// colour map.  Composed into row bands and drawn with one rect blit each
/// (2026-11-07: the old per-pixel `fill` cost one call per screen pixel, far
/// too slow for 10 fps video).
fn blit_frame(x: &Ext, plot: Rect) {
    let (fw, fh) = (usize::from(x.frame_wh.0), usize::from(x.frame_wh.1));
    if fw == 0 || fh == 0 || x.frame.len() != fw * fh || plot.w <= 0 || plot.h <= 0 {
        return;
    }
    const BAND: usize = 24;
    let pw = plot.w as usize;
    let ph = plot.h as usize;
    let mut band = vec![0u32; pw * BAND.min(ph)];
    let mut py0 = 0usize;
    while py0 < ph {
        let rows = BAND.min(ph - py0);
        for ry in 0..rows {
            let sy = (py0 + ry) * fh / ph;
            let src = &x.frame[sy * fw..sy * fw + fw];
            let dst = &mut band[ry * pw..ry * pw + pw];
            for (px_, d) in dst.iter_mut().enumerate() {
                *d = crate::kernel::endo_demo::colorize(x.palette, src[px_ * fw / pw]);
            }
        }
        crate::drivers::vga::restore_rect(u(plot.x), u(plot.y) + py0, pw, rows, &band[..pw * rows]);
        py0 += rows;
    }
}

/// The scripted AI-style overlay: a box and a label on each finding of the
/// frame just drawn, plus a standing "DEMO" tag.  Frame number = seq - 1
/// (the sim counts frames from 0, the bus numbers publishes from 1).
fn draw_ai_overlay(x: &Ext, plot: Rect) {
    use crate::kernel::endo_demo as ed;
    let Some(style) = x.palette.style() else {
        return;
    };
    if !x.ai || x.frame_seq == 0 || plot.w <= 0 || plot.h <= 0 {
        return;
    }
    let frame_no = x.frame_seq - 1;
    let (fw, fh) = (
        i32::from(x.frame_wh.0).max(1),
        i32::from(x.frame_wh.1).max(1),
    );
    let ch = metrics().char_h;
    for fi in ed::findings(style, frame_no).iter().flatten() {
        let bx = plot.x + (fi.cx - fi.r) * plot.w / fw;
        let by = plot.y + (fi.cy - fi.r) * plot.h / fh;
        let bw = (2 * fi.r * plot.w / fw).max(8);
        let bh = (2 * fi.r * plot.h / fh).max(8);
        let col = 0xFFFF_C400;
        for r in [
            Rect {
                x: bx,
                y: by,
                w: bw,
                h: 2,
            },
            Rect {
                x: bx,
                y: by + bh - 2,
                w: bw,
                h: 2,
            },
            Rect {
                x: bx,
                y: by,
                w: 2,
                h: bh,
            },
            Rect {
                x: bx + bw - 2,
                y: by,
                w: 2,
                h: bh,
            },
        ] {
            fill(r, col);
        }
        let tag = alloc::format!("{} {}%", fi.label, fi.conf);
        let ty = (by - ch - 2).max(plot.y);
        fill(
            Rect {
                x: bx,
                y: ty,
                w: (tag.len() as i32 * metrics().char_w + 6).min(plot.w),
                h: ch + 2,
            },
            0xFF20_1800,
        );
        whole(bx + 3, ty + 1, &tag, col, 1, plot.w - 6);
    }
    whole(
        plot.x + 4,
        plot.y + 3,
        &alloc::format!("Stage: {}", ed::stage(style, frame_no)),
        0xFFE8_E8E8,
        1,
        plot.w - 8,
    );
    whole(
        plot.x + 4,
        plot.y + plot.h - ch - 2,
        "AI DEMO · SIMULATED · NOT FOR DIAGNOSIS",
        0xFFFF_C400,
        1,
        plot.w - 8,
    );
}

/// Frame widgets' per-poll refresh: copy a new frame (by seq) and, for the
/// animated kinds, the replay cadence.
fn refresh_frames(w: &mut MedWidget, beds: &Beds<'_>, now: u32) -> bool {
    if let Some(lv) = w.ext.live.as_mut() {
        use super::live_pane_svc as ls;
        let (mut dirty, change) = ls::refresh(lv);
        match change {
            ls::Change::Take(d, wh) => {
                if let Some(ov) = w.ext.ai_ov.as_mut() {
                    ov.set_pair(d, wh);
                }
            }
            ls::Change::Withdraw => {
                if let Some(ov) = w.ext.ai_ov.as_mut() {
                    ov.clear_pair();
                }
            }
            ls::Change::Keep => {}
        }
        if let Some(ov) = w.ext.ai_ov.as_mut() {
            if ov.refresh() {
                // Box/mask ages are drawn over the picture: full redraw.
                ls::want_full(lv);
                dirty = true;
            }
        }
        // While a pair is shown the bar's lag/fps text ages: redraw at the
        // poll rate so the delay printed is the delay now.  Without a new
        // pair that redraw is the bar row only (`draw_live` partial).
        if ls::has_picture(lv) {
            dirty = true;
        }
        return dirty;
    }
    if w.ext.det_src {
        use super::det_pipeline::{pair_step, PairAction, PairRead};
        use super::det_svc as ds;
        let held_seq = w.ext.det_held.map_or(0, |h| h.0);
        let res = ds::pair_into(&mut w.ext.frame, held_seq);
        let read = match &res {
            Ok((d, _)) => PairRead::Fresh {
                seq: d.seq,
                t_ms: d.t_ms,
            },
            Err("busy") => PairRead::Busy,
            Err(_) => PairRead::Gone,
        };
        let mut dirty = false;
        match (
            pair_step(w.ext.det_held, read, ds::clock_ms(), ds::STALE_MS),
            res,
        ) {
            (PairAction::Take, Ok((d, wh))) => {
                w.ext.det_held = Some((d.seq, d.t_ms));
                w.ext.frame_wh = (ds::PREVIEW_W as u16, ds::PREVIEW_H as u16);
                if let Some(ov) = w.ext.ai_ov.as_mut() {
                    ov.set_pair(d, wh);
                }
                dirty = true;
            }
            (PairAction::Withdraw, _) => {
                w.ext.det_held = None;
                w.ext.frame.clear();
                if let Some(ov) = w.ext.ai_ov.as_mut() {
                    ov.clear_pair();
                }
                dirty = true;
            }
            _ => {}
        }
        if let Some(ov) = w.ext.ai_ov.as_mut() {
            if ov.refresh() {
                dirty = true;
            }
        }
        return dirty;
    }
    let Some(c) = w.ext.cols.first() else {
        return false;
    };
    let (bed, sig) = (c.bed, c.sig);
    let Some((b, i)) = bed_of(beds, bed).zip(sig) else {
        return false;
    };
    // Demo video stream (2026-11-21): while one runs for this pane, IT decides
    // when to redraw; the bus frame is still copied below (it is the stand-in
    // picture if every blit declines) but no longer triggers a repaint.
    let streaming =
        w.kind == MedKind::Video && super::demo_stream_hd::running_for(bed, i).is_some();
    let stream_dirty = if w.kind == MedKind::Video {
        refresh_stream(w)
    } else {
        false
    };
    let mut dirty = false;
    if let Some((f, q)) = b.bus.frame(i, now) {
        if w.ext.q != q {
            w.ext.q = q;
            dirty = true;
        }
        if f.seq != w.ext.frame_seq {
            w.ext.frame_seq = f.seq;
            w.ext.frame_wh = (f.w, f.h);
            w.ext.frame.clear();
            w.ext.frame.extend_from_slice(&f.data);
            match w.kind {
                MedKind::Cine | MedKind::Thumbs => {
                    let ring = if w.kind == MedKind::Cine {
                        &mut w.ext.cine_ring
                    } else {
                        &mut w.ext.thumb_ring
                    };
                    ring.push(f.data.clone());
                    let cap = if w.kind == MedKind::Cine { 8 } else { 6 };
                    while ring.len() > cap {
                        ring.remove(0);
                    }
                }
                MedKind::MMode => {
                    // M-mode: the frame's vertical line at `line`% becomes the
                    // newest time column.
                    let (fw, fh) = (usize::from(f.w), usize::from(f.h));
                    let lx = usize::from(w.ext.mmode_line) * fw / 100;
                    for y in 0..fh {
                        w.ext.mmode_ring.push(f.data[y * fw + lx]);
                    }
                    let cap = 300 * fh;
                    if w.ext.mmode_ring.len() > cap {
                        let drop = w.ext.mmode_ring.len() - cap;
                        w.ext.mmode_ring.drain(..drop);
                    }
                }
                _ => {}
            }
            dirty = true;
        }
    }
    // Cine replay cadence (independent of new frames arriving).
    if w.kind == MedKind::Cine && !w.ext.cine_ring.is_empty() && now >= w.ext.next_frame_ms {
        w.ext.next_frame_ms = now + w.ext.fps_ms.max(33);
        w.ext.cine_idx = (w.ext.cine_idx + 1) % w.ext.cine_ring.len();
        dirty = true;
    }
    if let Some(ov) = w.ext.ai_ov.as_mut() {
        if ov.refresh() {
            dirty = true;
        }
    }
    if streaming {
        stream_dirty
    } else {
        dirty || stream_dirty
    }
}

/// image / cine / video: the frame fit into the box (cine replays its ring).
fn draw_image(w: &mut MedWidget, r: Rect) {
    if w.ext.live.is_some() {
        draw_live(w, r, false);
        return;
    }
    // A `video` pane bound to a running demo video stream draws the stream.
    if let Some(v) = stream_view(w) {
        draw_stream(w, r, &v);
        return;
    }
    fill(r, MED_BG);
    let ch = metrics().char_h;
    let tag = if w.ext.q == Quality::Ok {
        String::new()
    } else {
        alloc::format!("  {}", quality_tag(w.ext.q))
    };
    med_text(
        r.x + 4,
        r.y + 2,
        &alloc::format!("{}{}", w.label, tag),
        w.color,
        1,
        r.w - 8,
    );
    let plot = Rect {
        x: r.x + 4,
        y: r.y + ch + 4,
        w: (r.w - 8).max(0),
        h: (r.h - ch - 6).max(0),
    };
    // `cine` replays its ring; the others show the latest frame.
    let view = if w.kind == MedKind::Cine && !w.ext.cine_ring.is_empty() {
        let frame = w.ext.cine_ring[w.ext.cine_idx].clone();
        let mut x2 = Ext {
            frame: frame,
            ..Ext::default()
        };
        x2.frame_wh = w.ext.frame_wh;
        x2.palette = w.ext.palette;
        blit_frame(&x2, plot);
        return;
    } else {
        blit_frame(&w.ext, plot);
        // No current picture: never draw AI layers over nothing (Task 11
        // fix round 1) - say so instead.
        if w.ext.frame.is_empty() {
            if w.ext.ai || w.ext.ai_ov.is_some() {
                // The service state too (fix round 2), so "no picture" never
                // hides that the AI is off or paused.
                let t = match w.ext.ai_ov.as_ref().map(|o| o.state) {
                    Some(0) => "NO PICTURE - AI OFF",
                    Some(2) => "NO PICTURE - AI PAUSED",
                    Some(3) => "NO PICTURE - AI STATE UNKNOWN",
                    _ => "NO PICTURE - AI layers hidden",
                };
                let bw = (px(t, 1) + 12).min(plot.w);
                let b = Rect {
                    x: plot.x + (plot.w - bw) / 2,
                    y: plot.y + 4,
                    w: bw,
                    h: ch + 4,
                };
                fill(b, AI_PAUSED_BG);
                med_text(b.x + 6, b.y + 2, t, MED_TEXT, 1, b.w - 6);
            }
        } else {
            draw_ai_overlay(&w.ext, plot);
            if let Some(ov) = w.ext.ai_ov.as_mut() {
                ov.draw(plot);
            }
        }
    };
    let _ = view;
    if w.ext.frame.is_empty() {
        whole(
            plot.x + 8,
            plot.y + (plot.h - ch) / 2,
            &alloc::format!("---  {}", quality_tag(w.ext.q)),
            MED_HINT,
            1,
            plot.w - 16,
        );
    }
}

/// Live pane banner fills: `NO SIGNAL` gets its own colour so an operator
/// (and the QEMU screendump check) can tell a dead source from a paused AI.
const LIVE_NO_SIGNAL_BG: u32 = 0xFF5A_005A;

/// `video src=live` (2026-12-10): the analysed colour frame with its own
/// results, the delay warning bar + tag row above the picture while AI is
/// on.  No pair = no picture and a banner (never AI layers over nothing).
/// Fix round 1: a partial redraw with no new pair repaints only the bar row
/// (the lag text ages); the picture is re-blitted only on a new pair, a
/// withdrawal, a banner or layer-age change, or a full window draw.
fn draw_live(w: &mut MedWidget, r: Rect, partial: bool) {
    use super::live_pane::{self as lp, Banner};
    use super::live_pane_svc as ls;
    let ch = metrics().char_h;
    let bar_h = ch + 4;
    let bar = Rect {
        x: r.x + 4,
        y: r.y + ch + 4,
        w: (r.w - 8).max(0),
        h: bar_h,
    };
    let plot = Rect {
        x: r.x + 4,
        y: r.y + ch + 4 + bar_h,
        w: (r.w - 8).max(0),
        h: (r.h - ch - 6 - bar_h).max(0),
    };
    let Some(lv) = w.ext.live.as_mut() else {
        return;
    };
    let banner = ls::current_banner(lv);
    let light = partial && !ls::needs_full(lv) && ls::has_picture(lv) && banner != Banner::AiOff;
    if light {
        ls::note_lag(lv);
        draw_live_bar(lv, bar);
        return;
    }
    fill(r, MED_BG);
    med_text(r.x + 4, r.y + 2, &w.label, w.color, 1, r.w - 8);
    let pane = lp::Rect {
        x: plot.x,
        y: plot.y,
        w: plot.w.max(0) as u32,
        h: plot.h.max(0) as u32,
    };
    let mapped = if banner == Banner::AiOff {
        ls::mark_none();
        None
    } else {
        ls::draw_pane(lv, pane)
    };
    if let Some(ov) = w.ext.ai_ov.as_mut() {
        ov.live_map = mapped;
    }
    match mapped {
        Some((dst, _)) => {
            draw_live_bar(lv, bar);
            let screen = Rect {
                x: dst.x,
                y: dst.y,
                w: dst.w as i32,
                h: dst.h as i32,
            };
            if let Some(ov) = w.ext.ai_ov.as_mut() {
                ov.draw(screen);
            }
            // Picture + its own layers are in the framebuffer now: path A
            // copies that one frame to the overlay (no-op when not usable).
            ls::overlay_commit(lv);
        }
        None if ls::out_of_memory(lv) => {
            ls::overlay_off(lv);
            banner_box(
                plot,
                "NO PICTURE - display buffer unavailable",
                AI_PAUSED_BG,
            );
        }
        None => {
            // No picture: the overlay must not keep showing the last one.
            ls::overlay_off(lv);
            live_banner(plot, banner);
        }
    }
}

/// The warning bar row: `AI ON - PICTURE DELAYED <n> ms` left, the tag
/// `AI <fps> fps  <lag> ms` right, in the bar's own colour.
fn draw_live_bar(lv: &super::live_pane_svc::LiveView, bar: Rect) {
    let Some(((warn, wc), tag)) = super::live_pane_svc::texts(lv) else {
        return;
    };
    fill(bar, wc);
    let tw = px(&tag, 1) + 8;
    med_text(bar.x + 6, bar.y + 2, &warn, 0xFF00_0000, 1, bar.w - tw - 18);
    med_text(bar.x + bar.w - tw, bar.y + 2, &tag, 0xFF00_0000, 1, tw - 4);
}

fn live_banner(plot: Rect, b: super::live_pane::Banner) {
    use super::live_pane::Banner;
    let (t, bg) = match b {
        Banner::NoSignal => ("NO SIGNAL", LIVE_NO_SIGNAL_BG),
        Banner::AiOff => ("NO PICTURE - AI OFF", AI_PAUSED_BG),
        Banner::Paused => ("NO PICTURE - AI PAUSED", AI_PAUSED_BG),
        Banner::None => ("NO PICTURE - waiting for an analysed frame", AI_PAUSED_BG),
    };
    banner_box(plot, t, bg);
}

fn banner_box(plot: Rect, t: &str, bg: u32) {
    let ch = metrics().char_h;
    let bw = (px(t, 1) + 12).min(plot.w);
    let b = Rect {
        x: plot.x + (plot.w - bw) / 2,
        y: plot.y + 4,
        w: bw,
        h: ch + 4,
    };
    fill(b, bg);
    med_text(b.x + 6, b.y + 2, t, MED_TEXT, 1, b.w - 6);
}

/// mmode: time columns (newest right) of the frame's `line`% vertical cut.
fn draw_mmode(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    med_text(
        r.x + 4,
        r.y + 2,
        &alloc::format!("{}  M-mode {}%", w.label, w.ext.mmode_line),
        w.color,
        1,
        r.w - 8,
    );
    let plot = Rect {
        x: r.x + 4,
        y: r.y + ch + 4,
        w: (r.w - 8).max(0),
        h: (r.h - ch - 6).max(0),
    };
    let fh = usize::from(w.ext.frame_wh.1);
    if fh == 0 || w.ext.mmode_ring.is_empty() {
        return;
    }
    let cols = w.ext.mmode_ring.len() / fh;
    // Stretch the column's frame-height onto the plot height.
    for cx in 0..cols.min(plot.w as usize) {
        let x = plot.x + plot.w - (cols - cx) as i32;
        if x < plot.x {
            continue;
        }
        for py in 0..plot.h {
            let sy = py as usize * fh / plot.h as usize;
            let v = w.ext.mmode_ring[cx * fh + sy];
            fill(
                Rect {
                    x,
                    y: plot.y + py,
                    w: 1,
                    h: 1,
                },
                gray(v),
            );
        }
    }
}

/// caliper: the frame plus the measurement line/ellipse and its value.
fn draw_caliper(w: &mut MedWidget, r: Rect) {
    draw_image(w, r);
    let (x1, y1, x2, y2) = w.ext.cal;
    let plot = Rect {
        x: r.x + 4,
        y: r.y + metrics().char_h + 4,
        w: (r.w - 8).max(0),
        h: (r.h - metrics().char_h - 6).max(0),
    };
    let (ax, ay) = (plot.x + x1 * plot.w / 100, plot.y + y1 * plot.h / 100);
    let (bx, by) = (plot.x + x2 * plot.w / 100, plot.y + y2 * plot.h / 100);
    // Marker line (Manhattan steps — cheap and visible).
    let steps = (bx - ax).abs().max((by - ay).abs()).max(1);
    for k in 0..=steps {
        let x = ax + (bx - ax) * k / steps;
        let y = ay + (by - ay) * k / steps;
        fill(Rect { x, y, w: 1, h: 1 }, 0xFFFF_5252);
    }
    // Distance in the frame's depth scale: the catalog `us_depth_cm` reading
    // maps the full height; percent distance x depth / 100.
    let dp = ((bx - ax) * (bx - ax) + (by - ay) * (by - ay)).isqrt();
    let dist = alloc::format!("{}.{:01} {}", dp / 10, (dp % 10).abs(), w.ext.cal_unit);
    whole(
        ax.min(r.x + r.w - 60),
        ay - metrics().char_h - 2,
        &dist,
        0xFFFF_5252,
        1,
        60,
    );
}

/// annotate: the note drawn over the TARGET widget's rect (bottom strip).
fn draw_annotate(w: &mut MedWidget, r: Rect, app: &App) {
    let _ = r;
    let Some(tidx) = app.doc().find(&w.ext.annotate_target) else {
        return;
    };
    let Some(tr) = app.layout().rects.get(tidx).copied() else {
        return;
    };
    let ch = metrics().char_h;
    let band = Rect {
        x: tr.x + 4,
        y: tr.y + tr.h - ch - 6,
        w: (tr.w - 8).max(0),
        h: ch + 4,
    };
    fill(band, MED_BG);
    let _ = whole(
        band.x + 4,
        band.y + 2,
        &w.ext.annotate_note,
        0xFFFF_EB3B,
        1,
        band.w - 8,
    );
}

/// thumbs: a grid of the most recent frames.
fn draw_thumbs(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    med_text(r.x + 4, r.y + 2, &w.label, w.color, 1, r.w - 8);
    let n = w.ext.thumb_ring.len();
    if n == 0 {
        whole(r.x + 8, r.y + ch + 4, "---", MED_HINT, 1, r.w - 16);
        return;
    }
    let nc = w.ext.grid_cols.max(2) as i32;
    let tw = (r.w - 8) / nc;
    let th_ = ((r.h - ch - 6) / 2).max(8);
    for (k, frame) in w.ext.thumb_ring.iter().enumerate() {
        let (row, col) = (k as i32 / nc, k as i32 % nc);
        let cell = Rect {
            x: r.x + 4 + col * tw,
            y: r.y + ch + 4 + row * th_,
            w: tw - 2,
            h: th_ - 2,
        };
        let x2 = Ext {
            frame: frame.clone(),
            frame_wh: w.ext.frame_wh,
            palette: w.ext.palette,
            ..Ext::default()
        };
        blit_frame(&x2, cell);
        outline(cell, MED_HINT);
    }
}

// ── Phase 5: the MAR grid ───────────────────────────────────────────────────

/// MAR grid: rows are the `options` (drugs), columns the last `hours`; a
/// matching event (staff logged it, or the sim scripted it) marks its cell.
/// Text-grid, not per-pixel: it is a record, not a trace.
fn draw_mar_grid(w: &mut MedWidget, r: Rect) {
    fill(r, MED_BG);
    let ch = metrics().char_h;
    let hours = w.ext.rows.max(1) as i32;
    med_text(
        r.x + 4,
        r.y + 2,
        &alloc::format!("MAR  last {}h", hours),
        w.color,
        1,
        r.w - 8,
    );
    let name_w = 12 * metrics().char_w;
    let col_w = ((r.w - 8 - name_w) / hours).max(8);
    for h in 0..hours {
        let _ = whole(
            r.x + 8 + name_w + h * col_w,
            r.y + 2 + ch,
            &alloc::format!("-{}", hours - h),
            MED_HINT,
            1,
            col_w,
        );
    }
    for (k, opt) in w.ext.options.iter().enumerate() {
        let y = r.y + 2 * ch + 6 + k as i32 * 28;
        if y + 20 > r.y + r.h {
            break;
        }
        let _ = whole(r.x + 8, y, opt, MED_TEXT, 1, name_w - 8);
        let ages = w.ext.mar.get(k);
        for h in 0..hours {
            let x = r.x + 8 + name_w + h * col_w;
            let marked =
                ages.is_some_and(|a| a.iter().any(|&age| (age as i32 / 3600) == (hours - 1 - h)));
            if marked {
                fill(
                    Rect {
                        x,
                        y: y + 2,
                        w: col_w - 4,
                        h: 16,
                    },
                    0xFF1C_4A_38,
                );
            }
            outline(
                Rect {
                    x,
                    y: y + 2,
                    w: col_w - 4,
                    h: 16,
                },
                MED_HINT,
            );
        }
    }
}

// ── Real-time detection layers on `video` (2026-12-09, M1 Task 10) ─────────
//
// `video ai=det,seg,txt mask= text= classes= label=` draws the detection
// service's published results over the pane.  Rules (spec addendum,
// medical timing): every read is `det_svc`'s try_lock accessor - on
// contention nothing new is drawn and the copy already held keeps ageing
// from ITS capture stamp, so it dashes and disappears on time (never
// stale-as-current); a result older than two measured frame periods is
// drawn DASHED, older than 500 ms it is removed; "AI PAUSED" while the
// service reports paused.  No heap per frame: every buffer is taken in
// `from_node` at bind.  The caption is drawn ONLY (never logged, teed or
// stored outside this fixed buffer) under the heading "Generated text".

use super::det_caption::{Caption, TEXT_CAP};
use super::det_pipeline::{
    overlay_age, overlay_period_ms, overlay_period_update, Detections, OverlayAge,
};
use super::det_seg::{MaskSet, Outlines, Point, OUTLINE_CAP};
use super::ui_markup::AiLayers;

/// Default box colour for a class `classes=` does not name.
const AI_DEFAULT: u32 = 0xFFFF_C400;
/// `video ai=` names the det layer.
fn video_det_layer(n: &super::ui_markup::Node) -> bool {
    n.attr("ai")
        .is_some_and(|a| a.split(',').any(|t| t.trim() == "det"))
}

/// `video src=detect`: the detection service's own frame (no catalog signal).
pub const DETECT_SRC: &str = "detect";
/// `video src=live`: the live picture pane (2026-12-10), one per window;
/// `ui_markup` refuses a second (`live-twice`).
pub const LIVE_SRC: &str = "live";
const AI_PAUSED_BG: u32 = 0xFFB0_3A00;
/// Blend scratch (pixels) for the segmentation fill.
const AI_BLEND_PX: usize = 4096;

struct AiClass {
    name: String,
    color: u32,
    min_x1000: u16,
}

struct AiOverlay {
    layers: AiLayers,
    mask_x100: u32,
    /// 0 top-left, 1 top-right, 2 bottom-center.
    text_pos: u8,
    classes: Vec<AiClass>,
    /// `label=` field bits (class, score, age, tile); default class+score.
    label_bits: u8,
    // Held copies (allocated once).
    det: alloc::boxed::Box<Detections>,
    has_det: bool,
    frame_wh: (u32, u32),
    period_ms: u64,
    /// Last known video source period (kept across contended reads).
    src_period: Option<u64>,
    /// `segclasses=`: entry i names seg class i+1 (class 0 = background).
    seg_classes: Vec<AiClass>,
    seg: alloc::boxed::Box<MaskSet>,
    has_seg: bool,
    pts: alloc::boxed::Box<[Point; OUTLINE_CAP]>,
    blend: Vec<u32>,
    cap: alloc::boxed::Box<Caption>,
    has_cap: bool,
    cap_limit: u64,
    /// det_svc::py_snapshot state: 0 off, 1 running, 2 paused, 3 unknown.
    state: u8,
    /// What the last draw showed: (det, seg, caption shown) for dirtiness.
    shown: (OverlayAge, OverlayAge, bool),
    /// `src=detect` pane: boxes come with the picture (`set_pair`), and
    /// det/seg are drawn only over the frame they describe.
    paired: bool,
    /// Seq and capture ms of the picture under the layers (paired panes).
    pic_seq: Option<u64>,
    pic_t: u64,
    /// Live pane (2026-12-10): `(dst, crop)` of the picture just drawn;
    /// boxes are placed with `live_pane::map_box` against it.
    live_map: Option<(super::live_pane::Rect, super::live_pane::Rect)>,
}

impl AiOverlay {
    fn from_node(n: &Node) -> Option<alloc::boxed::Box<AiOverlay>> {
        use super::ui_markup as m;
        let layers = n.attr("ai").and_then(m::ai_layers)?;
        if !(layers.det || layers.seg || layers.txt) {
            return None;
        }
        let class_list = |key: &str| -> Vec<AiClass> {
            n.attr(key)
                .map(|v| {
                    v.split(',')
                        .filter_map(m::ai_class_entry)
                        .map(|(name, rgb, min)| AiClass {
                            name: name.into(),
                            color: 0xFF00_0000 | rgb,
                            min_x1000: (min * 10) as u16,
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        // `classes=` = det only; `segclasses=` = seg (fix round 2).
        let classes = class_list("classes");
        let seg_classes = class_list("segclasses");
        let label_bits = if layers.det {
            n.attr("label").and_then(m::ai_label_fields).unwrap_or(0b11)
        } else {
            0b11
        };
        let text_pos = match n.attr("text") {
            Some("top-right") => 1,
            Some("bottom-center") => 2,
            _ => 0,
        };
        Some(alloc::boxed::Box::new(AiOverlay {
            layers,
            mask_x100: n.attr("mask").and_then(m::parse_unit_x100).unwrap_or(0),
            text_pos,
            classes,
            label_bits,
            det: alloc::boxed::Box::new(Detections::empty(0, 0)),
            has_det: false,
            frame_wh: (0, 0),
            period_ms: overlay_period_ms(None),
            src_period: None,
            seg_classes,
            seg: alloc::boxed::Box::new(MaskSet::empty()),
            has_seg: false,
            pts: alloc::boxed::Box::new([Point::default(); OUTLINE_CAP]),
            blend: alloc::vec![0u32; AI_BLEND_PX],
            cap: alloc::boxed::Box::new(Caption::empty()),
            has_cap: false,
            cap_limit: 0,
            state: 0,
            shown: (OverlayAge::Removed, OverlayAge::Removed, false),
            paired: false,
            pic_seq: None,
            pic_t: 0,
            live_map: None,
        }))
    }

    fn ages(&self, now: u64) -> (OverlayAge, OverlayAge, bool) {
        let a = |has: bool, t: u64| {
            if has {
                overlay_age(now.saturating_sub(t), self.period_ms)
            } else {
                OverlayAge::Removed
            }
        };
        (
            a(self.has_det, self.det.t_ms),
            a(self.has_seg, self.seg.t_ms),
            self.has_cap && now.saturating_sub(self.cap.t_ms) <= self.cap_limit,
        )
    }

    /// A matched picture + result pair (one locked read) for a paired pane.
    fn set_pair(&mut self, d: Detections, wh: (u32, u32)) {
        *self.det = d;
        self.has_det = true;
        self.frame_wh = wh;
        self.pic_seq = Some(d.seq);
        self.pic_t = d.t_ms;
    }

    fn clear_pair(&mut self) {
        self.has_det = false;
        self.pic_seq = None;
    }

    /// Paired panes draw a det/seg layer only over its own frame.
    fn matches(&self, seq: u64) -> bool {
        !self.paired || super::det_pipeline::layer_matches(self.pic_seq, seq)
    }

    /// Copy what det_svc published since the last call; true when the pane
    /// must be redrawn (new result, state change, or an age step).
    fn refresh(&mut self) -> bool {
        use super::det_svc as ds;
        let mut dirty = false;
        let state = ds::py_snapshot().0;
        if state != self.state {
            self.state = state;
            dirty = true;
        }
        if !self.paired {
            if let Some(wh) = ds::frame_size() {
                self.frame_wh = wh;
            }
        }
        // Dash against the VIDEO frame period (fix round 1), never the
        // spacing of detection results.
        self.src_period = overlay_period_update(self.src_period, ds::source_period_ms());
        self.period_ms = overlay_period_ms(self.src_period);
        if self.layers.det && !self.paired {
            match ds::latest_or_reason() {
                Ok(d) => {
                    if !self.has_det || d.seq != self.det.seq {
                        *self.det = d;
                        self.has_det = true;
                        dirty = true;
                    }
                }
                // Contended: keep the held copy (it ages on its own stamp).
                Err("busy") => {}
                Err(_) => {
                    if self.has_det {
                        self.has_det = false;
                        dirty = true;
                    }
                }
            }
        }
        if self.layers.seg {
            let before = self.seg.seq;
            match ds::seg_latest_into(&mut self.seg) {
                Ok(_) => {
                    if !self.has_seg || self.seg.seq != before {
                        self.has_seg = true;
                        dirty = true;
                    }
                }
                Err("busy") => {}
                Err(_) => {
                    if self.has_seg {
                        self.has_seg = false;
                        dirty = true;
                    }
                }
            }
        }
        if self.layers.txt {
            match ds::caption_latest() {
                Ok((c, _, limit)) => {
                    if !self.has_cap || c.seq != self.cap.seq {
                        *self.cap = c;
                        self.cap_limit = limit;
                        self.has_cap = true;
                        dirty = true;
                    }
                }
                Err("busy") => {}
                Err(_) => {
                    if self.has_cap {
                        self.has_cap = false;
                        dirty = true;
                    }
                }
            }
        }
        if self.ages(ds::clock_ms()) != self.shown {
            dirty = true;
        }
        dirty
    }

    /// det: entry i names class i (no background).
    fn class(&self, id: usize) -> Option<&AiClass> {
        self.classes.get(id)
    }

    /// seg: class 0 is background (never drawn); entry i names class i+1.
    /// Unlisted classes draw in `AI_DEFAULT`, outlines dashed.
    fn seg_style(&self, c: usize) -> Option<(u32, bool)> {
        let e = super::det_seg::seg_entry(u8::try_from(c).ok()?)?;
        Some(
            self.seg_classes
                .get(e)
                .map_or((AI_DEFAULT, true), |k| (k.color, false)),
        )
    }

    fn draw(&mut self, plot: Rect) {
        if plot.w <= 0 || plot.h <= 0 {
            return;
        }
        let now = super::det_svc::clock_ms();
        let ages = self.ages(now);
        self.shown = ages;
        let ch = metrics().char_h;
        // Paired pane (fix round 3): seg runs every `segevery` frames, so a
        // map of an EARLIER frame stays shown, aged (outline only, its lag
        // printed); a map of a newer frame is never drawn over the picture.
        let (seg_age, earlier) = match (self.paired, self.pic_seq) {
            (true, Some(p)) => {
                let rel = super::det_pipeline::paired_layer_age(
                    p,
                    self.pic_t,
                    self.seg.seq,
                    self.seg.t_ms,
                );
                (
                    super::det_pipeline::worse_age(ages.1, rel),
                    self.seg.seq < p,
                )
            }
            (true, None) => (OverlayAge::Removed, false),
            _ => (ages.1, false),
        };
        if self.layers.seg && seg_age != OverlayAge::Removed {
            self.draw_seg(plot, seg_age == OverlayAge::Dashed, earlier);
            if earlier {
                let mut t = FixedText::<40>::new();
                t.push("mask ");
                t.num(self.pic_t.saturating_sub(self.seg.t_ms));
                t.push(" ms earlier");
                let s = t.as_str();
                let r = Rect {
                    x: plot.x + plot.w - px(s, 1) - 12,
                    y: plot.y + plot.h - ch - 6,
                    w: px(s, 1) + 8,
                    h: ch + 4,
                };
                fill(r, MED_PANEL);
                med_text(r.x + 4, r.y + 2, s, MED_TEXT, 1, r.w - 4);
            }
        }
        if self.layers.det && ages.0 != OverlayAge::Removed && self.matches(self.det.seq) {
            self.draw_det(plot, ages.0 == OverlayAge::Dashed, now);
        }
        if self.layers.txt {
            self.draw_caption(plot, ages.2);
        }
        let banner = match self.state {
            2 => Some(("AI PAUSED", AI_PAUSED_BG)),
            3 => Some(("AI STATE UNKNOWN", AI_PAUSED_BG)),
            0 => Some(("AI OFF", MED_PANEL)),
            _ => None,
        };
        if let Some((t, bg)) = banner {
            let bw = px(t, 1) + 12;
            let b = Rect {
                x: plot.x + (plot.w - bw) / 2,
                y: plot.y + 4,
                w: bw.min(plot.w),
                h: ch + 4,
            };
            fill(b, bg);
            med_text(b.x + 6, b.y + 2, t, MED_TEXT, 1, b.w - 6);
        }
    }

    fn to_plot(&self, plot: Rect, fx: u32, fy: u32, fw: u32, fh: u32) -> (i32, i32) {
        let (fw, fh) = (i64::from(fw.max(1)), i64::from(fh.max(1)));
        (
            plot.x + (i64::from(fx) * i64::from(plot.w) / fw) as i32,
            plot.y + (i64::from(fy) * i64::from(plot.h) / fh) as i32,
        )
    }

    fn draw_det(&self, plot: Rect, dashed: bool, now: u64) {
        let (fw, fh) = self.frame_wh;
        if fw == 0 || fh == 0 {
            return;
        }
        let ch = metrics().char_h;
        let age = now.saturating_sub(self.det.t_ms);
        let n = self.det.n.min(self.det.boxes.len());
        for b in &self.det.boxes[..n] {
            let cls = self.class(usize::from(b.class));
            let (color, min) = cls.map_or((AI_DEFAULT, 0), |c| (c.color, c.min_x1000));
            if b.score_x1000 < min {
                continue;
            }
            let r = if let Some((dst, crop)) = self.live_map {
                // Live pane: source pixels -> screen through the fit's crop
                // (`live_pane::map_box`, host-pinned); invisible = skipped.
                let sb = super::live_pane::Rect {
                    x: i32::from(b.x),
                    y: i32::from(b.y),
                    w: u32::from(b.w),
                    h: u32::from(b.h),
                };
                let Some(m) = super::live_pane::map_box(sb, crop, dst) else {
                    continue;
                };
                clip_rect(
                    Rect {
                        x: m.x,
                        y: m.y,
                        w: (m.w as i32).max(4),
                        h: (m.h as i32).max(4),
                    },
                    plot,
                )
            } else {
                let (x0, y0) = self.to_plot(plot, b.x.into(), b.y.into(), fw, fh);
                let (x1, y1) = self.to_plot(
                    plot,
                    u32::from(b.x) + u32::from(b.w),
                    u32::from(b.y) + u32::from(b.h),
                    fw,
                    fh,
                );
                clip_rect(
                    Rect {
                        x: x0,
                        y: y0,
                        w: (x1 - x0).max(4),
                        h: (y1 - y0).max(4),
                    },
                    plot,
                )
            };
            if r.w <= 0 || r.h <= 0 {
                continue;
            }
            if dashed {
                dashed_outline(r, color);
            } else {
                outline(r, color);
            }
            // Label: fixed buffer, no heap.
            let mut lb = FixedText::<48>::new();
            let bits = self.label_bits;
            if bits & 1 != 0 {
                match cls {
                    Some(c) => lb.push(&c.name),
                    None => {
                        lb.push("c");
                        lb.num(u64::from(b.class));
                    }
                }
            }
            if bits & 2 != 0 {
                lb.sep();
                lb.num(u64::from(b.score_x1000 / 10));
                lb.push("%");
            }
            if bits & 4 != 0 {
                lb.sep();
                lb.num(age);
                lb.push("ms");
            }
            // `tile`: Box carries no tile index in M1 (merged across tiles).
            if bits & 8 != 0 {
                lb.sep();
                lb.push("tile -");
            }
            let t = lb.as_str();
            if !t.is_empty() {
                let ly = if r.y - ch - 2 >= plot.y {
                    r.y - ch - 2
                } else {
                    r.y + 2
                };
                let lw = (px(t, 1) + 4).min(plot.x + plot.w - r.x);
                if lw > 0 {
                    fill(
                        Rect {
                            x: r.x,
                            y: ly,
                            w: lw,
                            h: ch + 2,
                        },
                        MED_BG,
                    );
                    med_text(r.x + 2, ly + 1, t, color, 1, lw - 2);
                }
            }
        }
    }

    fn draw_seg(&mut self, plot: Rect, dashed: bool, no_fill: bool) {
        let set = &*self.seg;
        let (mw, mh) = (usize::from(set.w), usize::from(set.h));
        if mw == 0 || mh == 0 || set.frame_w == 0 || set.frame_h == 0 {
            return;
        }
        let n_cls = usize::from(set.n_classes);
        // Fill: blend each run of a drawn class at `mask` opacity (half
        // when the layer is aged).
        let a = if no_fill {
            0
        } else if dashed {
            self.mask_x100 / 2
        } else {
            self.mask_x100
        };
        if a > 0 {
            for my in 0..mh {
                let mut mx = 0;
                while mx < mw {
                    let c = usize::from(set.classes[my * mw + mx]);
                    let start = mx;
                    while mx < mw && usize::from(set.classes[my * mw + mx]) == c {
                        mx += 1;
                    }
                    let Some((color, _)) = self.seg_style(c) else {
                        continue;
                    };
                    let corner = |x: usize, y: usize| {
                        super::det_seg::to_frame(
                            set,
                            Point {
                                x: x as u16,
                                y: y as u16,
                            },
                        )
                    };
                    let (fx0, fy0) = corner(start, my);
                    let (fx1, fy1) = corner(mx, my + 1);
                    let (x0, y0) = self.to_plot(plot, fx0, fy0, set.frame_w, set.frame_h);
                    let (x1, y1) = self.to_plot(plot, fx1, fy1, set.frame_w, set.frame_h);
                    let r = clip_rect(
                        Rect {
                            x: x0,
                            y: y0,
                            w: x1 - x0,
                            h: y1 - y0,
                        },
                        plot,
                    );
                    blend_rect(r, color, a, &mut self.blend);
                }
            }
        }
        let mut omitted = 0u32;
        for c in 1..n_cls.min(256) {
            let Some((color, unlisted)) = self.seg_style(c) else {
                continue;
            };
            let o: Outlines = super::det_seg::outlines(&self.seg, c as u8, &mut self.pts);
            omitted += u32::from(o.omitted);
            let mut poly = 0usize;
            let mut prev: Option<(i32, i32)> = None;
            for p in &self.pts[..o.used] {
                if *p == Point::BREAK {
                    poly += 1;
                    prev = None;
                    continue;
                }
                let (fx, fy) = super::det_seg::to_frame(&self.seg, *p);
                let q = self.to_plot(plot, fx, fy, self.seg.frame_w, self.seg.frame_h);
                if let Some(a) = prev {
                    seg_line(a, q, color, dashed || unlisted || o.is_quad(poly), plot);
                }
                prev = Some(q);
            }
        }
        if omitted > 0 {
            let mut t = FixedText::<40>::new();
            t.num(u64::from(omitted));
            t.push(if omitted == 1 {
                " region not drawn"
            } else {
                " regions not drawn"
            });
            let ch = metrics().char_h;
            let s = t.as_str();
            let r = Rect {
                x: plot.x + 4,
                y: plot.y + plot.h - ch - 6,
                w: (px(s, 1) + 8).min(plot.w - 8),
                h: ch + 4,
            };
            fill(r, MED_PANEL);
            med_text(r.x + 4, r.y + 2, s, MED_TEXT, 1, r.w - 4);
        }
    }

    fn draw_caption(&self, plot: Rect, fresh: bool) {
        let ch = metrics().char_h;
        let cw = px("M", 1).max(1);
        let pw = (plot.w * 2 / 3).max(cw * 16).min(plot.w - 8);
        let cols = ((pw - 8) / cw).max(1) as usize;
        const LINES: usize = 3;
        let ph = ch * (LINES as i32 + 1) + 10;
        let x = match self.text_pos {
            1 => plot.x + plot.w - pw - 4,
            2 => plot.x + (plot.w - pw) / 2,
            _ => plot.x + 4,
        };
        let y = if self.text_pos == 2 {
            plot.y + plot.h - ph - 4
        } else {
            plot.y + ch + 12
        };
        let r = Rect { x, y, w: pw, h: ph };
        fill(r, MED_PANEL);
        med_text(x + 4, y + 3, "Generated text", MED_HINT, 1, pw - 8);
        if !fresh {
            med_text(x + 4, y + ch + 6, "unknown", MED_HINT, 1, pw - 8);
            return;
        }
        let len = usize::from(self.cap.len).min(TEXT_CAP);
        let Ok(body) = core::str::from_utf8(&self.cap.text[..len]) else {
            med_text(x + 4, y + ch + 6, "unknown", MED_HINT, 1, pw - 8);
            return;
        };
        // Word wrap into LINES lines of `cols` bytes (ASCII caption).
        let mut rest = body.trim();
        for i in 0..LINES {
            if rest.is_empty() {
                break;
            }
            let take = if rest.len() <= cols {
                rest.len()
            } else {
                let mut cut = cols;
                while cut > 0 && !rest.is_char_boundary(cut) {
                    cut -= 1;
                }
                rest[..cut].rfind(' ').filter(|&k| k > 0).unwrap_or(cut)
            };
            let (line, tail) = rest.split_at(take);
            med_text(
                x + 4,
                y + ch * (i as i32 + 1) + 6,
                line,
                MED_TEXT,
                1,
                pw - 8,
            );
            rest = tail.trim_start();
        }
    }
}

/// `r` cut to `bound` (w/h may come out <= 0 = nothing to draw).
fn clip_rect(r: Rect, bound: Rect) -> Rect {
    let x0 = r.x.max(bound.x);
    let y0 = r.y.max(bound.y);
    let x1 = (r.x + r.w).min(bound.x + bound.w);
    let y1 = (r.y + r.h).min(bound.y + bound.h);
    Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
}

/// Outline drawn as 6-on / 4-off dashes (an aged overlay).
fn dashed_outline(r: Rect, color: u32) {
    const ON: i32 = 6;
    const STEP: i32 = 10;
    let t = 2;
    let mut x = r.x;
    while x < r.x + r.w {
        let w = ON.min(r.x + r.w - x);
        fill(Rect { x, y: r.y, w, h: t }, color);
        fill(
            Rect {
                x,
                y: r.y + r.h - t,
                w,
                h: t,
            },
            color,
        );
        x += STEP;
    }
    let mut y = r.y;
    while y < r.y + r.h {
        let h = ON.min(r.y + r.h - y);
        fill(Rect { x: r.x, y, w: t, h }, color);
        fill(
            Rect {
                x: r.x + r.w - t,
                y,
                w: t,
                h,
            },
            color,
        );
        y += STEP;
    }
}

/// Polygon edge (2 px squares along the longer axis), dashed when asked.
fn seg_line(a: (i32, i32), b: (i32, i32), color: u32, dashed: bool, plot: Rect) {
    let steps = (b.0 - a.0).abs().max((b.1 - a.1).abs()).max(1);
    for k in 0..=steps {
        if dashed && (k % 10) >= 6 {
            continue;
        }
        let x = a.0 + (b.0 - a.0) * k / steps;
        let y = a.1 + (b.1 - a.1) * k / steps;
        if x < plot.x || y < plot.y || x + 2 > plot.x + plot.w || y + 2 > plot.y + plot.h {
            continue;
        }
        fill(Rect { x, y, w: 2, h: 2 }, color);
    }
}

/// Blend `color` over `r` at `a_x100`% using the fixed scratch (chunked by
/// rows; nothing allocated).
fn blend_rect(r: Rect, color: u32, a_x100: u32, scratch: &mut [u32]) {
    if r.w <= 0 || r.h <= 0 || scratch.is_empty() {
        return;
    }
    let w = r.w as usize;
    debug_assert!(w <= scratch.len(), "blend row wider than the scratch");
    if w > scratch.len() {
        return;
    }
    let rows_per = (scratch.len() / w).max(1);
    let mut y = 0usize;
    let h = r.h as usize;
    let a = a_x100.min(100);
    let mix = |d: u32, s: u32, sh: u32| {
        let dv = (d >> sh) & 0xFF;
        let sv = (s >> sh) & 0xFF;
        ((dv * (100 - a) + sv * a) / 100) << sh
    };
    while y < h {
        let rows = rows_per.min(h - y);
        let buf = &mut scratch[..w * rows];
        let got = crate::drivers::vga::save_rect(u(r.x), u(r.y) + y, w, rows, buf);
        if got == 0 {
            return;
        }
        for p in buf.iter_mut() {
            *p = 0xFF00_0000 | mix(*p, color, 16) | mix(*p, color, 8) | mix(*p, color, 0);
        }
        crate::drivers::vga::restore_rect(u(r.x), u(r.y) + y, w, rows, buf);
        y += rows;
    }
}

/// Small stack string builder (no heap) for overlay labels.
struct FixedText<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> FixedText<N> {
    fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }
    fn push(&mut self, s: &str) {
        for &b in s.as_bytes() {
            if self.len == N || !b.is_ascii() {
                return;
            }
            self.buf[self.len] = b;
            self.len += 1;
        }
    }
    fn sep(&mut self) {
        if self.len > 0 {
            self.push(" ");
        }
    }
    fn num(&mut self, mut v: u64) {
        let mut d = [0u8; 20];
        let mut i = d.len();
        loop {
            i -= 1;
            d[i] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        for &b in &d[i..] {
            if self.len == N {
                return;
            }
            self.buf[self.len] = b;
            self.len += 1;
        }
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}
